#Requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$BinaryDirectory,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($BinaryDirectory)) {
    $BinaryDirectory = Join-Path $root 'target\x86_64-pc-windows-msvc\release'
}
$BinaryDirectory = [IO.Path]::GetFullPath($BinaryDirectory)
$baseInstaller = Join-Path $BinaryDirectory 'minion-setup.exe'
$installerPath = Join-Path $root 'dist\LabMinion-Setup.exe'
$files = @(
    @{ Source = (Join-Path $BinaryDirectory 'minion-agent.exe'); Relative = 'minion-agent.exe' },
    @{ Source = (Join-Path $BinaryDirectory 'minion-desktop.exe'); Relative = 'minion-desktop.exe' },
    @{ Source = (Join-Path $PSScriptRoot 'Setup-Wizard.ps1'); Relative = 'scripts\Setup-Wizard.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Setup.Model.ps1'); Relative = 'scripts\Setup.Model.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Setup.Worker.ps1'); Relative = 'scripts\Setup.Worker.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Install-LabMinion.ps1'); Relative = 'scripts\Install-LabMinion.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Deployment.Common.ps1'); Relative = 'scripts\Deployment.Common.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Uninstall-LabMinion.ps1'); Relative = 'scripts\Uninstall-LabMinion.ps1' },
    @{ Source = (Join-Path $root 'supabase\project.json'); Relative = 'supabase\project.json' },
    @{ Source = (Join-Path $root 'README.md'); Relative = 'README.md' },
    @{ Source = (Join-Path $root 'docs\DEPLOYMENT.md'); Relative = 'docs\DEPLOYMENT.md' },
    @{ Source = (Join-Path $root 'docs\API.md'); Relative = 'docs\API.md' }
)

foreach ($path in @($baseInstaller) + @($files | ForEach-Object { $_.Source })) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Missing release input: $path. Build the release binaries before packaging."
    }
}
if ($files.Count -gt 32) { throw 'Payload has too many files.' }
$uncompressedBytes = [int64]0
foreach ($file in $files) {
    $uncompressedBytes += (Get-Item -LiteralPath $file.Source).Length
}
if ($uncompressedBytes -gt 128MB) { throw 'Payload exceeds the 128 MiB uncompressed limit.' }
if ((Test-Path -LiteralPath $installerPath) -and -not $Force) {
    throw "Installer already exists: $installerPath. Use -Force to replace it explicitly."
}
if (-not $PSCmdlet.ShouldProcess($installerPath, 'Append the allowlisted setup payload to the compiled installer; do not install')) {
    return
}

$distDirectory = Split-Path -Parent $installerPath
$stagedInstaller = $null
$staging = Join-Path $root ('.temp\package-' + [Guid]::NewGuid().ToString('N'))
try {
    $null = New-Item -ItemType Directory -Path $staging -Force
    $payloadZip = Join-Path $staging 'payload.zip'
    Add-Type -AssemblyName System.IO.Compression
    $zipStream = [IO.File]::Open($payloadZip, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    $archive = $null
    try {
        $archive = New-Object System.IO.Compression.ZipArchive($zipStream, [System.IO.Compression.ZipArchiveMode]::Create, $false)
        foreach ($file in $files) {
            $entryName = $file.Relative.Replace('\', '/')
            $entry = $archive.CreateEntry($entryName, [System.IO.Compression.CompressionLevel]::Optimal)
            $input = [IO.File]::OpenRead($file.Source)
            $entryStream = $null
            try {
                $entryStream = $entry.Open()
                $input.CopyTo($entryStream)
            } finally {
                if ($entryStream) { $entryStream.Dispose() }
                $input.Dispose()
            }
        }
    } finally {
        if ($archive) { $archive.Dispose() }
        else { $zipStream.Dispose() }
    }
    $payloadInfo = Get-Item -LiteralPath $payloadZip
    if ($payloadInfo.Length -gt 64MB) { throw 'Payload ZIP exceeds the 64 MiB compressed limit.' }
    [byte[]]$payloadBytes = [IO.File]::ReadAllBytes($payloadZip)
    $sha256 = [Security.Cryptography.SHA256]::Create()
    try {
        [byte[]]$payloadHash = $sha256.ComputeHash($payloadBytes)
    } finally {
        $sha256.Dispose()
    }
    [byte[]]$payloadLength = [BitConverter]::GetBytes([uint64]$payloadBytes.LongLength)
    [byte[]]$magic = [Text.Encoding]::ASCII.GetBytes('LABMINION_SETUP_BUNDLE_V1')
    if ($magic.Length -ne 25) { throw 'Unexpected setup bundle footer magic length.' }

    if (-not (Test-Path -LiteralPath $distDirectory -PathType Container)) {
        $null = New-Item -ItemType Directory -Path $distDirectory -Force
    }
    $stagedInstaller = Join-Path $distDirectory ('.LabMinion-Setup-' + [Guid]::NewGuid().ToString('N') + '.tmp')
    $inputStream = [IO.File]::OpenRead($baseInstaller)
    $outputStream = $null
    try {
        $outputStream = New-Object IO.FileStream($stagedInstaller, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        $inputStream.CopyTo($outputStream)
        $outputStream.Write($payloadBytes, 0, $payloadBytes.Length)
        $outputStream.Write($payloadHash, 0, $payloadHash.Length)
        $outputStream.Write($payloadLength, 0, $payloadLength.Length)
        $outputStream.Write($magic, 0, $magic.Length)
        $outputStream.Flush($true)
    } finally {
        if ($outputStream) { $outputStream.Dispose() }
        $inputStream.Dispose()
    }
    if (Test-Path -LiteralPath $installerPath -PathType Leaf) {
        [IO.File]::Replace($stagedInstaller, $installerPath, [NullString]::Value)
    } else {
        Move-Item -LiteralPath $stagedInstaller -Destination $installerPath
    }
    Write-Output $installerPath
} finally {
    if ($stagedInstaller -and (Test-Path -LiteralPath $stagedInstaller)) {
        Remove-Item -LiteralPath $stagedInstaller -Force
    }
    if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
}
