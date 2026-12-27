#Requires -Version 5.1
[CmdletBinding()]
param(
    [switch]$PublishGitHubSecrets,
    [switch]$ExportEnvironment,
    [string]$Repository = 'mitnichiter/lab-minion'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Signing setup requires Windows user-scoped DPAPI.' }
$root = Split-Path -Parent $PSScriptRoot
$directory = Join-Path $root '.local\android-signing'
$keystore = Join-Path $directory 'admin-release.p12'
$credentials = Join-Path $directory 'credentials.dpapi'
$keytool = Join-Path $root '.local\jdk\temurin-21\bin\keytool.exe'
if (-not (Test-Path -LiteralPath $keytool -PathType Leaf)) { throw 'The isolated Temurin JDK keytool is missing.' }
if ($Repository -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { throw 'Repository must be owner/name.' }
if ($PublishGitHubSecrets) { $gh = (Get-Command gh -CommandType Application -ErrorAction Stop).Source }

function Invoke-PrivateProcess {
    param([string]$Executable, [string]$Arguments, [string]$InputValue, [hashtable]$PrivateEnvironment = @{})
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $Executable
    $info.Arguments = $Arguments
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($name in $PrivateEnvironment.Keys) { $info.EnvironmentVariables[$name] = $PrivateEnvironment[$name] }
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $info
    try {
        if (-not $process.Start()) { throw 'Private credential process could not start.' }
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if ($null -ne $InputValue) { $process.StandardInput.Write($InputValue) }
        $process.StandardInput.Close()
        if (-not $process.WaitForExit(60000)) {
            $process.Kill()
            throw 'Private credential process exceeded its deadline.'
        }
        $null = $stdout.GetAwaiter().GetResult()
        $null = $stderr.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) { throw 'Private credential process failed; diagnostic output is withheld.' }
    } finally { $process.Dispose() }
}

Add-Type -AssemblyName System.Security
$null = New-Item -ItemType Directory -Path $directory -Force
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
$acl = New-Object Security.AccessControl.DirectorySecurity
$acl.SetOwner($sid)
$acl.SetAccessRuleProtection($true, $false)
$rule = New-Object Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
$acl.AddAccessRule($rule)
Set-Acl -LiteralPath $directory -AclObject $acl
$hasKeystore = Test-Path -LiteralPath $keystore -PathType Leaf
$hasCredentials = Test-Path -LiteralPath $credentials -PathType Leaf
if ($hasKeystore -ne $hasCredentials) { throw 'Signing backup is incomplete. Restore both private files; never replace a published signing identity.' }

if ($hasCredentials) {
    $clear = [Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($credentials), $null, [Security.Cryptography.DataProtectionScope]::CurrentUser)
    try { $config = [Text.Encoding]::UTF8.GetString($clear) | ConvertFrom-Json }
    finally { [Array]::Clear($clear, 0, $clear.Length) }
} else {
    $random = New-Object byte[] 48
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    try { $rng.GetBytes($random); $password = [Convert]::ToBase64String($random) }
    finally { $rng.Dispose(); [Array]::Clear($random, 0, $random.Length) }
    $config = [pscustomobject]@{ alias = 'labminion-admin'; storePassword = $password; keyPassword = $password }
    $clear = [Text.Encoding]::UTF8.GetBytes(($config | ConvertTo-Json -Compress))
    try {
        $protected = [Security.Cryptography.ProtectedData]::Protect($clear, $null, [Security.Cryptography.DataProtectionScope]::CurrentUser)
        [IO.File]::WriteAllBytes($credentials, $protected)
    } finally { [Array]::Clear($clear, 0, $clear.Length) }
    # Passwords are child-private environment values, never command-line arguments.
    $arguments = '-genkeypair -noprompt -storetype PKCS12 -keystore "' + $keystore + '" -alias labminion-admin -keyalg RSA -keysize 3072 -sigalg SHA256withRSA -validity 10000 -dname "CN=LabMinion Admin, O=LabMinion" -storepass:env LABMINION_SIGNING_STORE -keypass:env LABMINION_SIGNING_KEY'
    Invoke-PrivateProcess -Executable $keytool -Arguments $arguments -PrivateEnvironment @{ LABMINION_SIGNING_STORE = $config.storePassword; LABMINION_SIGNING_KEY = $config.keyPassword }
}
if ([string]::IsNullOrWhiteSpace($config.alias) -or [string]::IsNullOrWhiteSpace($config.storePassword) -or [string]::IsNullOrWhiteSpace($config.keyPassword)) { throw 'The private signing backup is invalid.' }
# Confirm the existing key is readable before publishing anything; no certificate/password output is forwarded.
$arguments = '-list -storetype PKCS12 -keystore "' + $keystore + '" -alias ' + $config.alias + ' -storepass:env LABMINION_SIGNING_STORE'
Invoke-PrivateProcess -Executable $keytool -Arguments $arguments -PrivateEnvironment @{ LABMINION_SIGNING_STORE = $config.storePassword }
if ($PublishGitHubSecrets) {
    $values = @{
        LABMINION_ANDROID_KEYSTORE_BASE64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes($keystore))
        LABMINION_ANDROID_STORE_PASSWORD = $config.storePassword
        LABMINION_ANDROID_KEY_ALIAS = $config.alias
        LABMINION_ANDROID_KEY_PASSWORD = $config.keyPassword
    }
    foreach ($name in $values.Keys) {
        Invoke-PrivateProcess -Executable $gh -Arguments ('secret set ' + $name + ' --repo ' + $Repository) -InputValue $values[$name]
    }
    Write-Output 'Published the four Android signing secrets without exposing their values.'
}
if ($ExportEnvironment) {
    $env:LABMINION_ANDROID_KEYSTORE_PATH = $keystore
    $env:LABMINION_ANDROID_STORE_PASSWORD = $config.storePassword
    $env:LABMINION_ANDROID_KEY_ALIAS = $config.alias
    $env:LABMINION_ANDROID_KEY_PASSWORD = $config.keyPassword
}
Write-Output 'Stable Android signing identity is available in .local/android-signing (keystore plus user-scoped DPAPI credentials). Preserve both private files; no APK was compiled.'
