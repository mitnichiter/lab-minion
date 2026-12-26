#Requires -Version 5.1
[CmdletBinding()]
param([Parameter(Mandatory)][string]$PayloadDirectory)
$entryScriptPath = $PSCommandPath
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { $entryScriptPath = $MyInvocation.MyCommand.Path }
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = New-Object Text.UTF8Encoding($false)
[Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
$script:MaxRequestBytes = 16384
$script:MaxResponseBytes = 1048576
$operation = ''
$script:Secrets = @()
function Write-Result($Value) {
    $json = ConvertTo-Json -InputObject $Value -Depth 8 -Compress
    if ([Text.Encoding]::UTF8.GetByteCount($json) -gt $script:MaxResponseBytes) { $json = '{"Success":false,"Message":"Worker response exceeded the allowed size."}' }
    [Console]::Out.WriteLine($json)
}
function Read-Project {
    $path = Join-Path (Join-Path $PayloadDirectory 'supabase') 'project.json'
    $text = Get-Content -LiteralPath $path -Raw
    $script:Secrets = @([regex]::Matches($text, '"registration_key"\s*:\s*"([^"]+)"') | ForEach-Object { $_.Groups[1].Value })
    try { $config = $text | ConvertFrom-Json } catch { throw 'Bundled fixed project configuration is not valid JSON.' }
    $uri = $null
    if (-not [Uri]::TryCreate([string]$config.url,[UriKind]::Absolute,[ref]$uri) -or $uri.Scheme -cne 'https' -or -not $uri.Host -or $uri.AbsolutePath -ne '/' -or $uri.UserInfo -or $uri.Query -or $uri.Fragment) { throw 'Fixed lab project URL is invalid.' }
    $key = [string]$config.registration_key
    $publicKey = [string]$config.publishable_key
    if (-not $publicKey) { $publicKey = [string]$config.anon_key }
    if ($key -cnotmatch '^[A-Za-z0-9_-]{43}$' -or -not $config.lab_id -or -not $config.lab_name) { throw 'Fixed lab metadata is missing or invalid.' }
    if (-not $publicKey -or $publicKey.Length -gt 4096) { throw 'Fixed lab public project key is missing or invalid.' }
    $script:Secrets = @($key)
    return [pscustomobject]@{Url=$uri.AbsoluteUri.TrimEnd('/');Key=$key;PublicKey=$publicKey;LabId=[string]$config.lab_id;LabName=[string]$config.lab_name}
}
function Invoke-Health($Project) {
    $request = [Net.HttpWebRequest]::Create($Project.Url + '/functions/v1/setup-health')
    $request.Method = 'POST'; $request.Timeout = 15000; $request.ReadWriteTimeout = 15000; $request.AllowAutoRedirect = $false
    $request.Accept = 'application/json'; $request.ContentType = 'application/json'; $request.Headers['Authorization'] = 'Bearer ' + $Project.Key; $request.Headers['apikey'] = $Project.PublicKey
    $body = [Text.Encoding]::UTF8.GetBytes('{}'); $request.ContentLength = $body.Length
    $stream = $request.GetRequestStream(); try { $stream.Write($body,0,$body.Length) } finally { $stream.Dispose() }
    $response = $null
    try { $response = $request.GetResponse() } catch [Net.WebException] { $response = $_.Exception.Response; if (-not $response) { throw "Could not reach the fixed lab service: $($_.Exception.Message)" } }
    try {
        if ([int]$response.StatusCode -ge 300) { throw "Lab connection check returned HTTP $([int]$response.StatusCode)." }
        if ($response.ContentLength -gt $script:MaxResponseBytes) { throw 'Lab health response exceeds 1 MiB.' }
$stream=$response.GetResponseStream(); $memory=New-Object IO.MemoryStream; $buffer=New-Object byte[] 4096
        try {
            while (($read=$stream.Read($buffer,0,$buffer.Length)) -gt 0) {
                if ($memory.Length + $read -gt $script:MaxResponseBytes) { throw 'Lab health response exceeds 1 MiB.' }
                $memory.Write($buffer,0,$read)
            }
            $text=[Text.Encoding]::UTF8.GetString($memory.ToArray())
        } finally { $stream.Dispose(); $memory.Dispose() }
        $health = ConvertFrom-Json $text
        if ($health.available -ne $true -or [string]$health.lab_id -cne $Project.LabId) { throw 'The configured lab is unavailable or does not match this installer.' }
        return [pscustomobject]@{Available=$true;LabName=$Project.LabName}
    } finally { if ($response) { $response.Dispose() } }
}
try {
    if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { throw 'Cannot resolve setup worker entry script path.' }
    $entryScriptPath = [IO.Path]::GetFullPath($entryScriptPath)
    $script:WorkerDirectory = [IO.Path]::GetDirectoryName($entryScriptPath)
    $PayloadDirectory = [IO.Path]::GetFullPath($PayloadDirectory)
    $commonScriptPath = Join-Path $script:WorkerDirectory 'Deployment.Common.ps1'
    if (-not (Test-Path -LiteralPath $commonScriptPath -PathType Leaf)) { throw "Bundled deployment helper is missing: $commonScriptPath" }
    $builder = New-Object Text.StringBuilder; $buffer = New-Object char[] 4096
    while (($count = [Console]::In.Read($buffer,0,$buffer.Length)) -gt 0) {
        [void]$builder.Append($buffer,0,$count)
        if ($builder.Length -gt $script:MaxRequestBytes) { throw 'Worker input exceeds 16 KiB.' }
    }
    # Process.StandardInput may emit its parent's UTF-8 preamble; Console.In retains it.
    $json = $builder.ToString().TrimStart([char]0xFEFF)
    if ([Text.Encoding]::UTF8.GetByteCount($json) -gt $script:MaxRequestBytes) { throw 'Worker input exceeds 16 KiB.' }
    try { $inputData = ConvertFrom-Json -InputObject $json } catch { throw 'Setup worker received an invalid JSON request.' }
    $operation = [string]$inputData.Operation
    $project = Read-Project
    switch ($operation) {
        'health' { $health = Invoke-Health $project; Write-Result @{Success=$true;Available=$true;LabName=$health.LabName} }
        'install' {
            if (-not $inputData.Request) { throw 'Install request is missing.' }
            . (Join-Path $script:WorkerDirectory 'Setup.Model.ps1')
            $request = New-LabMinionSetupRequest -PayloadDirectory $PayloadDirectory -DeviceName ([string]$inputData.Request.DeviceName) -Preview:([bool]$inputData.Preview)
            . $commonScriptPath
            $result = Invoke-LabMinionSetupRequest -Request $request -Action Install -Preview:([bool]$inputData.Preview)
            Write-Result $result
        }
        'uninstall' {
            . $commonScriptPath
            $result = Invoke-LabMinionUninstallRequest -PayloadDirectory $PayloadDirectory -Preview:([bool]$inputData.Preview)
            Write-Result $result
        }
        default { throw 'Unsupported setup worker operation.' }
    }
} catch {
    $message = $_.Exception.Message
    foreach ($secret in @($script:Secrets)) { if ($secret) { $message = $message.Replace($secret,'[redacted]') } }
    $retryable = $operation -eq 'install' -and -not (Test-Path -LiteralPath (Join-Path $env:ProgramFiles 'Lab Minion')) -and -not (Test-Path -LiteralPath (Join-Path $env:ProgramData 'LabMinion'))
    Write-Result @{Success=$false;Message=$message;Retryable=$retryable}
}
