#Requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or -not [Environment]::Is64BitProcess) {
    throw 'Build the Windows distribution in 64-bit PowerShell on Windows 10/11 x64 with Rust and MSVC C++ build tools installed.'
}
$root = Split-Path -Parent $PSScriptRoot
if (-not $PSCmdlet.ShouldProcess($root, 'Run cargo build --release for the Windows workspace')) { return }
Push-Location $root
try {
    & cargo build --release --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "Release build failed (exit $LASTEXITCODE)." }
    Write-Output (Join-Path $root 'target\x86_64-pc-windows-msvc\release')
} finally {
    Pop-Location
}
