#Requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'High')]
param(
    [Parameter(Mandatory)][string]$SourceDirectory,
    [Parameter(Mandatory)][ValidateNotNullOrEmpty()][string]$DeviceName,
    [string]$SetupExecutable = $env:LABMINION_SETUP_EXECUTABLE,
    [string]$InstallDirectory = (Join-Path $env:ProgramFiles 'Lab Minion'),
    [string]$DataDirectory = (Join-Path $env:ProgramData 'LabMinion'),
    [string]$ConfigPath,
    [switch]$ValidateOnly
)

$entryScriptPath = $PSCommandPath
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { $entryScriptPath = $MyInvocation.MyCommand.Path }
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { throw 'Cannot resolve the installer entry script path.' }
$entryScriptPath = [IO.Path]::GetFullPath($entryScriptPath)
$entryScriptDirectory = [IO.Path]::GetDirectoryName($entryScriptPath)
$commonScriptPath = Join-Path $entryScriptDirectory 'Deployment.Common.ps1'
if (-not (Test-Path -LiteralPath $commonScriptPath -PathType Leaf)) { throw "Required deployment helper is missing beside the installer: $commonScriptPath" }
. $commonScriptPath
$SourceDirectory = Get-LabMinionFullPath $SourceDirectory
$InstallDirectory = Get-LabMinionFullPath $InstallDirectory
$DataDirectory = Get-LabMinionFullPath $DataDirectory
if ([string]::IsNullOrWhiteSpace($SetupExecutable)) { throw 'The full self-contained setup executable is required for Windows Apps & features removal.' }
$SetupExecutable = Get-LabMinionFullPath $SetupExecutable
$programFilesRoot = (Get-LabMinionFullPath $env:ProgramFiles) + '\'
$programDataRoot = (Get-LabMinionFullPath $env:ProgramData) + '\'
if (-not $InstallDirectory.StartsWith($programFilesRoot, [StringComparison]::OrdinalIgnoreCase)) { throw 'InstallDirectory must be a dedicated child of Program Files.' }
if (-not $DataDirectory.StartsWith($programDataRoot, [StringComparison]::OrdinalIgnoreCase)) { throw 'DataDirectory must be a dedicated child of ProgramData.' }
if ($ConfigPath -and (Get-LabMinionFullPath $ConfigPath) -ne (Join-Path $DataDirectory 'config.toml')) { throw 'ConfigPath must be DataDirectory\config.toml.' }
$ConfigPath = Join-Path $DataDirectory 'config.toml'
foreach ($path in @($SourceDirectory, $InstallDirectory, $DataDirectory, $SetupExecutable)) { Assert-LabMinionNoReparsePoint $path }
$metadata = Get-LabMinionProjectMetadata $SourceDirectory
foreach ($name in @('minion-agent.exe', 'minion-desktop.exe', 'scripts\Deployment.Common.ps1', 'scripts\Uninstall-LabMinion.ps1')) {
    if (-not (Test-Path -LiteralPath (Join-Path $SourceDirectory $name) -PathType Leaf)) { throw "Missing release file: $name" }
}
if (-not (Test-Path -LiteralPath $SetupExecutable -PathType Leaf)) { throw "Bundled setup executable is missing: $SetupExecutable" }
$setupStream = [IO.File]::OpenRead($SetupExecutable)
try {
    $marker = [Text.Encoding]::ASCII.GetBytes('LABMINION_SETUP_BUNDLE_V1')
    $trailer = New-Object byte[] $marker.Length
    if ($setupStream.Length -lt 65 -or $setupStream.ReadByte() -ne 0x4d -or $setupStream.ReadByte() -ne 0x5a) { throw 'SetupExecutable is not a complete bundled Lab Minion installer.' }
    [void]$setupStream.Seek(-$marker.Length, [IO.SeekOrigin]::End)
    if ($setupStream.Read($trailer, 0, $trailer.Length) -ne $trailer.Length -or [Text.Encoding]::ASCII.GetString($trailer) -cne 'LABMINION_SETUP_BUNDLE_V1') { throw 'SetupExecutable is not a complete bundled Lab Minion installer.' }
} finally { $setupStream.Dispose() }
$recoveryPlan = Get-LabMinionRecoveryPlan -InstallDirectory $InstallDirectory -DataDirectory $DataDirectory
if ($ValidateOnly) {
    [pscustomobject]@{
        Success = $true; Preview = $true; Validated = $true
        SourceDirectory = $SourceDirectory; InstallDirectory = $InstallDirectory
        DataDirectory = $DataDirectory; SetupExecutable = $SetupExecutable
        Recovery = $recoveryPlan
        Plan = @($(if ($recoveryPlan) { 'After UAC and Windows resource checks, privately archive both partial-install directories without deleting files' }), 'Create protected install and data directories', 'Write ownership manifest before copying release files', 'Copy validated release files and bundled setup executable', 'Register service, session task, firewall rules, and uninstall entry') | Where-Object { $_ }
    }
    return
}
Assert-LabMinionAdministrator
Assert-LabMinionNoRegisteredResources
$null = Invoke-LabMinionSetupHealth $metadata
$installAction = 'Install disclosed Lab Minion service, interactive-user task, local-subnet firewall rules, and Apps & features entry'
if ($recoveryPlan) { $installAction = 'Archive the verified incomplete copy and empty data privately, then ' + $installAction }
if (-not $PSCmdlet.ShouldProcess("$InstallDirectory; $DataDirectory", $installAction)) { return }
$recoveryArchive = $null
if ($recoveryPlan) { $recoveryArchive = Invoke-LabMinionRecovery -Plan $recoveryPlan -InstallDirectory $InstallDirectory -DataDirectory $DataDirectory }

$null = New-Item -ItemType Directory -Path $DataDirectory
Set-LabMinionPrivateDirectory $DataDirectory -AllowUserTraversal
$manifest = [ordered]@{
    product = 'Lab Minion'; manifest_version = 1
    install_directory = $InstallDirectory; data_directory = $DataDirectory; config_path = $ConfigPath
    service_name = 'LabMinion'; task_name = 'LabMinion.SessionHelper'; task_path = '\'
    firewall_names = @('LabMinion.TlsLan', 'LabMinion.Mdns')
    installed_files = @('minion-agent.exe', 'minion-desktop.exe', 'Deployment.Common.ps1', 'Uninstall-LabMinion.ps1', 'LabMinion-Setup.exe')
    uninstall_registry_key = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\LabMinion'
}
Write-LabMinionJson (Join-Path $DataDirectory 'installation.json') $manifest
$null = New-Item -ItemType Directory -Path $InstallDirectory
Set-LabMinionPrivateDirectory $InstallDirectory
$installAcl = Get-Acl -LiteralPath $InstallDirectory
$users = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-545')
$installAcl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($users, 'ReadAndExecute', 'ContainerInherit,ObjectInherit', 'None', 'Allow')))
Set-Acl -LiteralPath $InstallDirectory -AclObject $installAcl
$agent = Join-Path $InstallDirectory 'minion-agent.exe'
$desktop = Join-Path $InstallDirectory 'minion-desktop.exe'
$setupDestination = Join-Path $InstallDirectory 'LabMinion-Setup.exe'
foreach ($name in @('minion-agent.exe', 'minion-desktop.exe')) { Copy-Item -LiteralPath (Join-Path $SourceDirectory $name) -Destination (Join-Path $InstallDirectory $name) }
Copy-Item -LiteralPath (Join-Path $SourceDirectory 'scripts\Deployment.Common.ps1') -Destination (Join-Path $InstallDirectory 'Deployment.Common.ps1')
Copy-Item -LiteralPath (Join-Path $SourceDirectory 'scripts\Uninstall-LabMinion.ps1') -Destination (Join-Path $InstallDirectory 'Uninstall-LabMinion.ps1')
Copy-Item -LiteralPath $SetupExecutable -Destination $setupDestination
try {
    $null = Invoke-LabMinionNative $agent @('init', '--data-dir', $DataDirectory, '--name', $DeviceName, '--bind', '0.0.0.0:48443')
    $registerInfo = New-Object Diagnostics.ProcessStartInfo
    $registerInfo.FileName = $agent
    $registerInfo.Arguments = 'register --config ' + (ConvertTo-LabMinionWindowsArgument $ConfigPath) + ' --registration-key-stdin'
    $registerInfo.UseShellExecute = $false
    $registerInfo.CreateNoWindow = $true
    $registerInfo.RedirectStandardInput = $true
    $registerInfo.RedirectStandardOutput = $true
    $registerInfo.RedirectStandardError = $true
    $registerInfo.EnvironmentVariables['LABMINION_SUPABASE_URL'] = ([string]$metadata.url).TrimEnd('/')
    $registerInfo.EnvironmentVariables['LABMINION_SUPABASE_ANON_KEY'] = [string]$metadata.publishable_key
    $register = New-Object Diagnostics.Process
    $register.StartInfo = $registerInfo
    if (-not $register.Start()) { throw 'Could not start fixed-lab registration.' }
    $stdoutTask = $register.StandardOutput.ReadToEndAsync()
    $stderrTask = $register.StandardError.ReadToEndAsync()
    $keyBytes = [Text.Encoding]::UTF8.GetBytes([string]$metadata.registration_key + "`n")
    $register.StandardInput.BaseStream.Write($keyBytes, 0, $keyBytes.Length)
    $register.StandardInput.BaseStream.Close()
    $register.WaitForExit()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    $null = $stdoutTask.GetAwaiter().GetResult()
    if ($register.ExitCode -ne 0) { throw "Fixed-lab registration failed (exit $($register.ExitCode)): $($stderr.Trim())" }
    Set-LabMinionPrivateDirectory $DataDirectory -AllowUserTraversal
    foreach ($name in @('config.toml', 'tls-cert.pem', 'helper-token.json')) { Set-LabMinionPublicFile (Join-Path $DataDirectory $name) }
    $serviceCommand = '"' + $agent + '" service --config "' + $ConfigPath + '" --mdns'
    $null = New-Service -Name LabMinion -DisplayName 'Lab Minion' -BinaryPathName $serviceCommand -StartupType Automatic -Description 'Disclosed managed-lab telemetry and authorized LAN screen viewing.'
    $null = Invoke-LabMinionNative "$env:SystemRoot\System32\sc.exe" @('failure', 'LabMinion', 'reset=', '86400', 'actions=', 'restart/5000/restart/15000/restart/60000')
    $null = Invoke-LabMinionNative "$env:SystemRoot\System32\sc.exe" @('failureflag', 'LabMinion', '1')
    $action = New-ScheduledTaskAction -Execute $desktop -Argument ('run --config "' + $ConfigPath + '"') -WorkingDirectory $InstallDirectory
    $trigger = New-ScheduledTaskTrigger -AtLogOn
    $principal = New-ScheduledTaskPrincipal -GroupId 'S-1-5-32-545' -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -MultipleInstances Parallel -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    $null = Register-ScheduledTask -TaskName LabMinion.SessionHelper -TaskPath '\' -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Description 'Displays the monitoring notice in each interactive user session before screen/lock readiness.'
    $null = New-NetFirewallRule -Name LabMinion.TlsLan -DisplayName 'Lab Minion TLS (local subnet)' -Group 'Lab Minion' -Direction Inbound -Action Allow -Enabled True -Profile Domain,Private,Public -RemoteAddress LocalSubnet -Protocol TCP -LocalPort 48443 -Program $agent
    $null = New-NetFirewallRule -Name LabMinion.Mdns -DisplayName 'Lab Minion mDNS (local subnet)' -Group 'Lab Minion' -Direction Inbound -Action Allow -Enabled True -Profile Domain,Private,Public -RemoteAddress LocalSubnet -Protocol UDP -LocalPort 5353 -Program $agent
    $uninstallKey = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\LabMinion'
    $null = New-Item -Path $uninstallKey -Force
    $uninstallCommand = '"' + $setupDestination + '" --uninstall'
    Set-ItemProperty -LiteralPath $uninstallKey -Name DisplayName -Value 'Lab Minion'
    Set-ItemProperty -LiteralPath $uninstallKey -Name InstallLocation -Value $InstallDirectory
    Set-ItemProperty -LiteralPath $uninstallKey -Name DisplayVersion -Value '0.2.0'
    Set-ItemProperty -LiteralPath $uninstallKey -Name UninstallString -Value $uninstallCommand
    Set-ItemProperty -LiteralPath $uninstallKey -Name NoModify -Value 1 -Type DWord
    Set-ItemProperty -LiteralPath $uninstallKey -Name NoRepair -Value 1 -Type DWord
    Set-ItemProperty -LiteralPath $uninstallKey -Name Publisher -Value 'Lab Minion'
    Start-Service -Name LabMinion
    $ownedTask = Get-ScheduledTask -TaskName LabMinion.SessionHelper -TaskPath '\' -ErrorAction Stop
    Assert-LabMinionSessionTaskOwnership -Task $ownedTask -Desktop $desktop -ConfigPath $ConfigPath
    $scheduler = $null; $folder = $null; $registeredTask = $null
    try {
        $scheduler = New-Object -ComObject 'Schedule.Service'
        $scheduler.Connect()
        $folder = $scheduler.GetFolder('\')
        $registeredTask = $folder.GetTask('LabMinion.SessionHelper')
        $helperLaunch = Start-LabMinionSessionHelper -RegisteredTask $registeredTask -SessionId ([Diagnostics.Process]::GetCurrentProcess().SessionId) -Desktop $desktop
    } catch {
        throw "Automatic standard-user helper launch failed. Inspect LabMinion.SessionHelper in Task Scheduler and sign out/back in to retry its normal logon trigger; do not run the helper elevated or bypass the notice. Screen viewing and input pause are not ready. Detail: $($_.Exception.Message)"
    } finally {
        foreach ($com in @($registeredTask, $folder, $scheduler)) {
            if ($null -ne $com -and [Runtime.InteropServices.Marshal]::IsComObject($com)) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($com) }
        }
    }
    [pscustomobject]@{ Success = $true; Preview = $false; RecoveryArchiveDirectory = $recoveryArchive; HelperLaunch = $helperLaunch; Message = "Installed Lab Minion. Config: $ConfigPath. Helper state: $($helperLaunch.State). The monitoring notice must be acknowledged by the interactive user before screen viewing or input pause becomes ready." }
} catch {
    Write-Warning "Installation did not complete. Protected app files remain at $InstallDirectory and $DataDirectory for owned-resource cleanup."
    throw
}
