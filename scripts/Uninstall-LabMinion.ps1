#Requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'High')]
param(
    [Parameter(Mandatory)][string]$DataDirectory,
    [switch]$RemoveData
)

$entryScriptPath = $PSCommandPath
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { $entryScriptPath = $MyInvocation.MyCommand.Path }
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { throw 'Cannot resolve the uninstaller entry script path.' }
$entryScriptPath = [IO.Path]::GetFullPath($entryScriptPath)
$entryScriptDirectory = [IO.Path]::GetDirectoryName($entryScriptPath)
$commonScriptPath = Join-Path $entryScriptDirectory 'Deployment.Common.ps1'
if (-not (Test-Path -LiteralPath $commonScriptPath -PathType Leaf)) { throw "Required deployment helper is missing beside the uninstaller: $commonScriptPath" }
. $commonScriptPath
Assert-LabMinionAdministrator
$DataDirectory = Get-LabMinionFullPath $DataDirectory
$programDataRoot = (Get-LabMinionFullPath $env:ProgramData) + '\'
if (-not $DataDirectory.StartsWith($programDataRoot, [StringComparison]::OrdinalIgnoreCase)) { throw 'DataDirectory must be a dedicated child of ProgramData.' }
Assert-LabMinionNoReparsePoint $DataDirectory
$manifestPath = Join-Path $DataDirectory 'installation.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
if ($manifest.product -cne 'Lab Minion' -or $manifest.manifest_version -ne 1 -or $manifest.data_directory -cne $DataDirectory) { throw 'The directory does not have a matching Lab Minion installation manifest.' }
$installDirectory = Get-LabMinionFullPath $manifest.install_directory
$programFilesRoot = (Get-LabMinionFullPath $env:ProgramFiles) + '\'
if (-not $installDirectory.StartsWith($programFilesRoot, [StringComparison]::OrdinalIgnoreCase)) { throw 'Manifest installation directory is outside Program Files.' }
Assert-LabMinionNoReparsePoint $installDirectory
$configPath = Join-Path $DataDirectory 'config.toml'
if ($manifest.config_path -cne $configPath -or $manifest.service_name -cne 'LabMinion' -or $manifest.task_name -cne 'LabMinion.SessionHelper' -or $manifest.task_path -cne '\' -or $manifest.uninstall_registry_key -cne 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\LabMinion') { throw 'Unexpected owned-resource identifiers in the installation manifest.' }
$expectedFiles = @('minion-agent.exe', 'minion-desktop.exe', 'Deployment.Common.ps1', 'Uninstall-LabMinion.ps1', 'LabMinion-Setup.exe')
if (@($manifest.installed_files).Count -ne $expectedFiles.Count -or @($manifest.installed_files | Where-Object { $_ -notin $expectedFiles }).Count -gt 0) { throw 'Unexpected installed-file ownership in the manifest.' }
$agent = Join-Path $installDirectory 'minion-agent.exe'
$desktop = Join-Path $installDirectory 'minion-desktop.exe'
$setup = Join-Path $installDirectory 'LabMinion-Setup.exe'
$service = Get-CimInstance -ClassName Win32_Service -Filter "Name='LabMinion'"
$expectedServiceCommand = '"' + $agent + '" service --config "' + $configPath + '" --mdns'
if ($service -and $service.PathName -cne $expectedServiceCommand) { throw 'LabMinion service image does not match this installation; refusing to remove it.' }
$task = Get-ScheduledTask -TaskName LabMinion.SessionHelper -TaskPath '\' -ErrorAction SilentlyContinue
if ($task) {
    $actions = @($task.Actions)
    if ($actions.Count -ne 1 -or $actions[0].Execute -cne $desktop -or $actions[0].Arguments -cne ('run --config "' + $configPath + '"')) { throw 'Session helper task does not match this installation; refusing to remove it.' }
}
$firewallNames = @($manifest.firewall_names)
if (@($firewallNames | Where-Object { $_ -notin @('LabMinion.TlsLan', 'LabMinion.Mdns') }).Count -gt 0 -or @($firewallNames | Select-Object -Unique).Count -ne 2) { throw 'Unexpected firewall rules in the installation manifest.' }
foreach ($name in $firewallNames) {
    $rule = Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue
    if ($rule) {
        $applications = @($rule | Get-NetFirewallApplicationFilter)
        $ports = @($rule | Get-NetFirewallPortFilter)
        $addresses = @($rule | Get-NetFirewallAddressFilter)
        $port = if ($name -ceq 'LabMinion.TlsLan') { '48443' } else { '5353' }
        $protocol = if ($name -ceq 'LabMinion.TlsLan') { 'TCP' } else { 'UDP' }
        if ($rule.Group -cne 'Lab Minion' -or $rule.Direction -ne 'Inbound' -or $rule.Action -ne 'Allow' -or
            [string]$rule.Profile -cne 'Domain, Private' -or $applications.Count -ne 1 -or $applications[0].Program -cne $agent -or
            $ports.Count -ne 1 -or [string]$ports[0].LocalPort -cne $port -or
            ([string]$ports[0].Protocol -cne $protocol -and [string]$ports[0].Protocol -cne $(if ($protocol -eq 'TCP') { '6' } else { '17' })) -or
            $addresses.Count -ne 1 -or @($addresses[0].RemoteAddress).Count -ne 1 -or [string]$addresses[0].RemoteAddress[0] -cne 'LocalSubnet') {
            throw "Firewall rule no longer matches this installation: $name"
        }
    }
}
$uninstallKey = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\LabMinion'
if (Test-Path -LiteralPath $uninstallKey) {
    $entry = Get-ItemProperty -LiteralPath $uninstallKey
    if ($entry.InstallLocation -cne $installDirectory -or $entry.UninstallString -cne ('"' + $setup + '" --uninstall')) { throw 'Apps & features entry no longer matches this installation; refusing to remove it.' }
}
if ($RemoveData) {
    $links = @(Get-ChildItem -LiteralPath $DataDirectory -Recurse -Force | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint })
    if ($links.Count -gt 0) { throw 'Data contains a junction or symbolic link; remove it explicitly before recursive app-data removal.' }
}
$action = 'Restore app-owned browser policy, retire cloud identity, remove owned resources, and archive protected local history'
if ($RemoveData) { $action = 'Restore app-owned browser policy, retire cloud identity, remove owned resources, and permanently delete local app data' }
if (-not $PSCmdlet.ShouldProcess("$installDirectory; $DataDirectory", $action)) { return }

$cloudRetired = $false
$cloudWarning = $null
if (Test-Path -LiteralPath $configPath -PathType Leaf) {
    try {
        $null = Invoke-LabMinionNative $agent @('retire', '--config', $configPath)
        $cloudRetired = $true
    } catch { $cloudWarning = 'Cloud retirement could not be confirmed; local removal continued. The cloud record remains for authorized administrator retirement.' }
}
if (Test-Path -LiteralPath $desktop -PathType Leaf) { $null = Invoke-LabMinionNative $desktop @('policy-remove') }
elseif (Test-Path -LiteralPath 'HKLM:\SOFTWARE\LabMinion\WebsitePolicy') { throw 'The policy rollback snapshot exists but minion-desktop.exe is missing. Restore the matching binary and rerun uninstall.' }
if ($service) {
    $controller = Get-Service -Name LabMinion
    if ($controller.Status -ne 'Stopped') {
        Stop-Service -Name LabMinion
        $controller.WaitForStatus([ServiceProcess.ServiceControllerStatus]::Stopped, (New-TimeSpan -Seconds 30))
    }
    $null = Invoke-LabMinionNative "$env:SystemRoot\System32\sc.exe" @('delete', 'LabMinion')
    $controller.Dispose()
}
if (Test-Path -LiteralPath $desktop -PathType Leaf) { $null = Invoke-LabMinionNative $desktop @('policy-remove') }
if ($task) {
    if ($task.State -eq 'Running') { Stop-ScheduledTask -TaskName LabMinion.SessionHelper -TaskPath '\' }
    Unregister-ScheduledTask -TaskName LabMinion.SessionHelper -TaskPath '\' -Confirm:$false
}
foreach ($name in $firewallNames) { if (Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue) { Remove-NetFirewallRule -Name $name } }
if (Test-Path -LiteralPath $uninstallKey) { Remove-Item -LiteralPath $uninstallKey -Force }
$restartRequired = $false
foreach ($name in @('minion-agent.exe', 'minion-desktop.exe', 'Deployment.Common.ps1', 'Uninstall-LabMinion.ps1', 'LabMinion-Setup.exe')) {
    $path = Join-Path $installDirectory $name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
    try { [IO.File]::Delete($path) }
    catch [IO.IOException] {
        $code = $_.Exception.HResult -band 0xffff
        if ($name -ne 'LabMinion-Setup.exe' -or $code -notin @(32, 33)) { throw }
        if (-not ('LabMinionFileRemoval' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class LabMinionFileRemoval {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    public static extern bool MoveFileEx(string existing, string destination, int flags);
}
'@
        }
        if (-not [LabMinionFileRemoval]::MoveFileEx($path, $null, 4)) { throw "Could not defer removal of the owned setup executable (Win32 $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))." }
        $restartRequired = $true
    }
}
if (Test-Path -LiteralPath $installDirectory) {
    $remaining = @(Get-ChildItem -LiteralPath $installDirectory -Force)
    $onlyDeferredSetupRemains = $restartRequired -and $remaining.Count -eq 1 -and $remaining[0].FullName -ceq $setup
    if ($remaining.Count -eq 0) {
        Remove-Item -LiteralPath $installDirectory
    } elseif ($onlyDeferredSetupRemains) {
        if (-not [LabMinionFileRemoval]::MoveFileEx($installDirectory, $null, 4)) { throw "Could not defer removal of the owned install directory (Win32 $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))." }
    }
}
if ($RemoveData) {
    Remove-Item -LiteralPath $DataDirectory -Recurse -Force
} else {
    $archiveRoot = Join-Path $env:ProgramData 'LabMinion-Retired'
    if (-not (Test-Path -LiteralPath $archiveRoot)) { $null = New-Item -ItemType Directory -Path $archiveRoot; Set-LabMinionPrivateDirectory $archiveRoot }
    Assert-LabMinionNoReparsePoint $archiveRoot
    $archivePath = Join-Path $archiveRoot ([guid]::NewGuid().ToString('N'))
    Move-Item -LiteralPath $DataDirectory -Destination $archivePath
}
$message = if ($RemoveData) { 'Lab Minion removed; local app data was explicitly deleted.' } else { "Lab Minion removed; protected local data and history archived at $archivePath." }
if ($cloudWarning) { $message += ' ' + $cloudWarning }
if ($restartRequired) { $message += ' Restart Windows to finish deleting the setup executable and empty install directory before reinstalling.' }
[pscustomobject]@{ Success = $true; Preview = $false; Message = $message; CloudRetired = $cloudRetired; RestartRequired = $restartRequired } | ConvertTo-Json -Compress
