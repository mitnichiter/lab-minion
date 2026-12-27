#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[1-9][0-9]*$')][string]$RunId,
    [string]$Repository = $env:GITHUB_REPOSITORY,
    [string]$Commit = $env:GITHUB_SHA,
    [string]$BinaryDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($Repository -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { throw 'A GitHub owner/repository is required.' }
if ($Commit -notmatch '^[a-fA-F0-9]{40}$') { throw 'The current full Git commit SHA is required.' }
if ([string]::IsNullOrWhiteSpace($env:GH_TOKEN)) { throw 'GH_TOKEN with contents:read and actions:read is required.' }
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($BinaryDirectory)) {
    $BinaryDirectory = Join-Path $root 'target\x86_64-pc-windows-msvc\release'
}
$BinaryDirectory = [IO.Path]::GetFullPath($BinaryDirectory)

function Get-GitHubMetadata {
    param([Parameter(Mandatory)][string]$Path)
    $json = & gh api --method GET -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' $Path
    if ($LASTEXITCODE -ne 0) { throw "GitHub metadata request failed: $Path" }
    return (($json -join "`n") | ConvertFrom-Json)
}

function Get-NativeManifest {
    param([Parameter(Mandatory)][string]$SourceCommit)
    $commitMetadata = Get-GitHubMetadata "repos/$Repository/git/commits/$SourceCommit"
    $tree = Get-GitHubMetadata "repos/$Repository/git/trees/$($commitMetadata.tree.sha)?recursive=1"
    if ($tree.truncated -ne $false) { throw "Refusing incomplete Git tree metadata for $SourceCommit." }
    $manifest = New-Object 'System.Collections.Generic.List[string]'
    foreach ($entry in $tree.tree) {
        if ($entry.type -ceq 'blob' -and $entry.path -cmatch '^(crates/|\.cargo/)|^(Cargo\.toml|Cargo\.lock|build\.rs|rust-toolchain[^/]*|supabase/project\.json)$') {
            $manifest.Add($entry.path + "`t" + $entry.sha)
        }
    }
    if ($manifest.Count -eq 0) { throw "No native inputs found in Git tree metadata for $SourceCommit." }
    $manifest.Sort([StringComparer]::Ordinal)
    return ,$manifest
}

function Read-Exactly {
    param([IO.Stream]$Stream, [byte[]]$Buffer)
    $offset = 0
    while ($offset -lt $Buffer.Length) {
        $read = $Stream.Read($Buffer, $offset, $Buffer.Length - $offset)
        if ($read -eq 0) { throw 'Unexpected end of setup bundle.' }
        $offset += $read
    }
}

function Copy-Exactly {
    param([IO.Stream]$Source, [string]$Destination, [int64]$Length, [byte[]]$Buffer)
    $output = [IO.File]::Open($Destination, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        $remaining = $Length
        while ($remaining -gt 0) {
            $read = $Source.Read($Buffer, 0, [int][Math]::Min($remaining, $Buffer.Length))
            if ($read -eq 0) { throw 'Unexpected end of native executable.' }
            $output.Write($Buffer, 0, $read)
            $remaining -= $read
        }
    } finally { $output.Dispose() }
}

$workflow = Get-GitHubMetadata "repos/$Repository/actions/workflows/windows-installer.yml"
$run = Get-GitHubMetadata "repos/$Repository/actions/runs/$RunId"
if ($workflow.path -cne '.github/workflows/windows-installer.yml' -or $run.workflow_id -ne $workflow.id -or
    $run.repository.full_name -ine $Repository -or $run.head_repository.full_name -ine $Repository -or
    $run.status -cne 'completed' -or $run.conclusion -cne 'success') {
    throw 'Native reuse requires a successful Windows installer workflow run from this repository.'
}
$currentManifest = Get-NativeManifest $Commit
$sourceManifest = Get-NativeManifest $run.head_sha
if ($currentManifest.Count -ne $sourceManifest.Count) { throw 'Native inputs differ from the requested run (added or removed files). Build fresh binaries instead.' }
for ($index = 0; $index -lt $currentManifest.Count; $index++) {
    if (-not [string]::Equals($currentManifest[$index], $sourceManifest[$index], [StringComparison]::Ordinal)) {
        throw "Native inputs differ from the requested run near $($currentManifest[$index].Split("`t")[0]). Build fresh binaries instead."
    }
}

$staging = Join-Path ([IO.Path]::GetTempPath()) ('LabMinion-Native-' + [Guid]::NewGuid().ToString('N'))
try {
    $null = New-Item -ItemType Directory -Path $staging
    & gh run download $RunId --repo $Repository --name 'LabMinion-Windows-Setup' --dir $staging
    if ($LASTEXITCODE -ne 0) { throw 'Cannot download the requested LabMinion-Windows-Setup artifact.' }
    $bundlePath = Join-Path $staging 'LabMinion-Setup.exe'
    $bundle = [IO.File]::OpenRead($bundlePath)
    try {
        # Package-Release.ps1 appends ZIP, SHA-256 (32), little-endian length (8), magic (25).
        $footerSize = 65
        if ($bundle.Length -le $footerSize) { throw 'Setup bundle has no native launcher or footer.' }
        $null = $bundle.Seek(-$footerSize, [IO.SeekOrigin]::End)
        [byte[]]$footer = New-Object byte[] $footerSize
        Read-Exactly $bundle $footer
        if ([Text.Encoding]::ASCII.GetString($footer, 40, 25) -cne 'LABMINION_SETUP_BUNDLE_V1') { throw 'Setup bundle footer magic is invalid.' }
        $payloadLength = [BitConverter]::ToUInt64($footer, 32)
        if ($payloadLength -eq 0 -or $payloadLength -gt 64MB -or $payloadLength -ge ($bundle.Length - $footerSize)) {
            throw 'Setup bundle payload exceeds its bounds or the 64 MiB compressed limit.'
        }
        $launcherLength = $bundle.Length - $footerSize - [int64]$payloadLength
        $null = $bundle.Seek($launcherLength, [IO.SeekOrigin]::Begin)
        [byte[]]$payload = New-Object byte[] ([int]$payloadLength)
        Read-Exactly $bundle $payload
        $sha256 = [Security.Cryptography.SHA256]::Create()
        try { [byte[]]$hash = $sha256.ComputeHash($payload) } finally { $sha256.Dispose() }
        for ($index = 0; $index -lt $hash.Length; $index++) {
            if ($hash[$index] -ne $footer[$index]) { throw 'Setup bundle payload SHA-256 does not match its footer.' }
        }

        $nativeDirectory = Join-Path $staging 'native'
        $null = New-Item -ItemType Directory -Path $nativeDirectory
        [byte[]]$buffer = New-Object byte[] 131072
        $null = $bundle.Seek(0, [IO.SeekOrigin]::Begin)
        Copy-Exactly $bundle (Join-Path $nativeDirectory 'minion-setup.exe') $launcherLength $buffer

        Add-Type -AssemblyName System.IO.Compression
        $payloadStream = [IO.MemoryStream]::new($payload, $false)
        $archive = $null
        try {
            $archive = [IO.Compression.ZipArchive]::new($payloadStream, [IO.Compression.ZipArchiveMode]::Read, $false)
            $uncompressedBytes = [int64]0
            $fileCount = 0
            foreach ($entry in $archive.Entries) {
                $uncompressedBytes += $entry.Length
                if (-not $entry.FullName.EndsWith('/')) { $fileCount++ }
                if ($uncompressedBytes -gt 128MB -or $fileCount -gt 32) { throw 'Setup bundle exceeds its uncompressed payload limits.' }
            }
            foreach ($name in @('minion-agent.exe', 'minion-desktop.exe')) {
                $entries = @($archive.Entries | Where-Object { $_.FullName -ceq $name })
                if ($entries.Count -ne 1 -or $entries[0].Length -le 0) { throw "Setup bundle must contain exactly one nonempty $name." }
                $input = $entries[0].Open()
                try {
                    Copy-Exactly $input (Join-Path $nativeDirectory $name) $entries[0].Length $buffer
                    if ($input.ReadByte() -ne -1) { throw "Setup bundle entry exceeds its declared length: $name" }
                } finally { $input.Dispose() }
            }
        } finally {
            if ($archive) { $archive.Dispose() } else { $payloadStream.Dispose() }
        }
    } finally { $bundle.Dispose() }

    # Copy native bytes only: no scripts from the old bundle are extracted or executed.
    $null = New-Item -ItemType Directory -Path $BinaryDirectory -Force
    foreach ($name in @('minion-setup.exe', 'minion-agent.exe', 'minion-desktop.exe')) {
        Copy-Item -LiteralPath (Join-Path $nativeDirectory $name) -Destination (Join-Path $BinaryDirectory $name) -Force
    }
    Write-Output "Verified native inputs and restored three executables from Windows installer run $RunId ($($run.head_sha))."
} finally {
    if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
}
