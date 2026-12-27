$script:DeploymentCommonPath = $PSCommandPath
if ([string]::IsNullOrWhiteSpace($script:DeploymentCommonPath)) { $script:DeploymentCommonPath = $MyInvocation.MyCommand.Path }
if ([string]::IsNullOrWhiteSpace($script:DeploymentCommonPath)) { throw 'Cannot resolve Deployment.Common.ps1 entry path.' }
$script:DeploymentCommonPath = [IO.Path]::GetFullPath($script:DeploymentCommonPath)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-LabMinionAdministrator {
    if ($env:OS -ne 'Windows_NT') { throw 'Lab Minion deployment requires Windows.' }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Open PowerShell as Administrator before deploying or uninstalling Lab Minion.'
    }
    if (-not [Environment]::Is64BitOperatingSystem -or -not [Environment]::Is64BitProcess) {
        throw 'Use 64-bit PowerShell on Windows 10/11 x64.'
    }
}

function Invoke-LabMinionNative {
    param([Parameter(Mandatory)][string]$FilePath, [string[]]$Arguments = @())
    $startInfo = New-Object Diagnostics.ProcessStartInfo
    $startInfo.FileName = $FilePath
    $startInfo.Arguments = ($Arguments | ForEach-Object { ConvertTo-LabMinionWindowsArgument $_ }) -join ' '
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $startInfo.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
    $startInfo.StandardErrorEncoding = New-Object Text.UTF8Encoding($false)
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $startInfo
    try {
        if (-not $process.Start()) { throw "Could not start native command: $([IO.Path]::GetFileName($FilePath))" }
        $deadline = [Diagnostics.Stopwatch]::StartNew()
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        # Drain both pipes concurrently, but never forward stderr: it can contain credentials.
        $stderrTask = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(60000)) {
            try { $process.Kill() } catch [InvalidOperationException] { }
            throw "Native command exceeded 60 seconds: $([IO.Path]::GetFileName($FilePath))"
        }
        foreach ($readTask in @($stdoutTask, $stderrTask)) {
            $remaining = [int][Math]::Max(0, 60000 - $deadline.ElapsedMilliseconds)
            if (-not $readTask.Wait($remaining)) { throw "Native command output did not close within 60 seconds: $([IO.Path]::GetFileName($FilePath))" }
        }
        $reader = New-Object IO.StringReader($stdoutTask.GetAwaiter().GetResult())
        try {
            while ($null -ne ($line = $reader.ReadLine())) { Write-Output $line }
        } finally { $reader.Dispose() }
        if ($process.ExitCode -ne 0) {
            throw "Native command failed (exit $($process.ExitCode)): $([IO.Path]::GetFileName($FilePath))"
        }
    } finally { $process.Dispose() }
}

function Get-LabMinionFullPath {
    param([Parameter(Mandatory)][string]$Path)
    if ($Path -notmatch '^[A-Za-z]:[\\/]' -or $Path.StartsWith('\\')) {
        throw 'Deployment paths must be absolute local paths, not network shares.'
    }
    $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    if ($full -match '["\r\n]' -or $full.Substring(2).Contains(':') -or $full -eq [IO.Path]::GetPathRoot($full).TrimEnd('\')) {
        throw 'A drive root, alternate data stream, quotation mark, or newline is not a deployment path.'
    }
    return $full
}

function Assert-LabMinionFirewallOwnership {
    param(
        [Parameter(Mandatory)][string]$RuleName,
        [Parameter(Mandatory)][string]$ExpectedProgram,
        [Parameter(Mandatory)][AllowNull()][AllowEmptyCollection()][object[]]$Rule,
        [Parameter(Mandatory)][AllowNull()][AllowEmptyCollection()][object[]]$Applications,
        [Parameter(Mandatory)][AllowNull()][AllowEmptyCollection()][object[]]$Ports,
        [Parameter(Mandatory)][AllowNull()][AllowEmptyCollection()][object[]]$Addresses
    )
    $mismatch = $null
    if ($RuleName -cnotin @('LabMinion.TlsLan', 'LabMinion.Mdns')) { $mismatch = 'rule ID' }
    elseif (@($Rule).Count -ne 1 -or @($Applications).Count -ne 1 -or @($Ports).Count -ne 1 -or @($Addresses).Count -ne 1) { $mismatch = 'rule/filter count' }
    else {
        $name = @($Rule[0].Name)
        $group = @($Rule[0].Group)
        $direction = @($Rule[0].Direction)
        $action = @($Rule[0].Action)
        $program = @($Applications[0].Program)
        $localPort = @($Ports[0].LocalPort)
        $protocol = @($Ports[0].Protocol)
        $remoteAddress = @($Addresses[0].RemoteAddress)
        $expectedPort = if ($RuleName -ceq 'LabMinion.TlsLan') { '48443' } else { '5353' }
        $expectedProtocol = if ($RuleName -ceq 'LabMinion.TlsLan') { @('TCP', '6') } else { @('UDP', '17') }
        if ($name.Count -ne 1 -or [string]$name[0] -cne $RuleName) { $mismatch = 'rule ID' }
        elseif ($group.Count -ne 1 -or [string]$group[0] -cne 'Lab Minion') { $mismatch = 'group' }
        elseif ($direction.Count -ne 1 -or [string]$direction[0] -ne 'Inbound') { $mismatch = 'direction' }
        elseif ($action.Count -ne 1 -or [string]$action[0] -ne 'Allow') { $mismatch = 'action' }
        elseif ($program.Count -ne 1 -or -not [string]::Equals([string]$program[0], $ExpectedProgram, [StringComparison]::OrdinalIgnoreCase)) { $mismatch = 'program' }
        elseif ($localPort.Count -ne 1 -or [string]$localPort[0] -cne $expectedPort) { $mismatch = 'local port' }
        elseif ($protocol.Count -ne 1 -or [string]$protocol[0] -cnotin $expectedProtocol) { $mismatch = 'protocol' }
        elseif ($remoteAddress.Count -ne 1 -or [string]$remoteAddress[0] -cne 'LocalSubnet') { $mismatch = 'remote address' }
        else {
            # NetSecurity can expose profiles as enum flags, text, or arrays.
            $profileFlags = 0
            foreach ($profile in @($Rule[0].Profile)) {
                foreach ($part in ([string]$profile).Split(',')) {
                    $flag = 0
                    switch ($part.Trim()) {
                        'Domain' { $flag = 1 }
                        'Private' { $flag = 2 }
                        'Public' { $flag = 4 }
                        default { $null = [int]::TryParse($part.Trim(), [ref]$flag) }
                    }
                    if ($flag -notin @(1, 2, 3, 4, 7) -or ($profileFlags -band $flag) -ne 0) {
                        $mismatch = 'profiles'
                        break
                    }
                    $profileFlags = $profileFlags -bor $flag
                }
                if ($mismatch) { break }
            }
            if ($profileFlags -notin @(3, 7)) { $mismatch = 'profiles' }
        }
    }
    if ($mismatch) { throw "Firewall rule no longer matches this installation: $RuleName ($mismatch)" }
}

function Assert-LabMinionSessionTaskOwnership {
    param([Parameter(Mandatory)]$Task, [Parameter(Mandatory)][string]$Desktop, [Parameter(Mandatory)][string]$ConfigPath)
    $actions = @($Task.Actions)
    $triggers = @($Task.Triggers)
    $settings = $Task.Settings
    $groupName = [string]$Task.Principal.GroupId
    try {
        if ($groupName -match '^S-\d-') {
            $groupSid = (New-Object Security.Principal.SecurityIdentifier($groupName)).Value
        } else {
            $groupSid = (New-Object Security.Principal.NTAccount($groupName)).Translate([Security.Principal.SecurityIdentifier]).Value
        }
    } catch {
        throw 'Session helper task principal cannot be resolved to the built-in Users SID; refusing to use or remove it.'
    }
    if ($Task.TaskName -cne 'LabMinion.SessionHelper' -or $Task.TaskPath -cne '\' -or
        $actions.Count -ne 1 -or $actions[0].Execute -cne $Desktop -or
        $actions[0].Arguments -cne ('run --config "' + $ConfigPath + '"') -or
        $actions[0].WorkingDirectory -cne [IO.Path]::GetDirectoryName($Desktop) -or
        $groupSid -cne 'S-1-5-32-545' -or
        [string]$Task.Principal.RunLevel -notin @('Limited', '0') -or
        [string]$Task.Principal.LogonType -notin @('Group', '4') -or
        $triggers.Count -ne 1 -or $triggers[0].CimClass.CimClassName -cne 'MSFT_TaskLogonTrigger' -or
        -not $triggers[0].Enabled -or -not [string]::IsNullOrEmpty([string]$triggers[0].UserId) -or
        -not $settings.Enabled -or [string]$settings.MultipleInstances -notin @('Parallel', '0') -or
        $settings.ExecutionTimeLimit -cne 'PT0S' -or $settings.RestartCount -ne 3 -or
        $settings.RestartInterval -cne 'PT1M' -or $settings.DisallowStartIfOnBatteries -or
        $settings.StopIfGoingOnBatteries) {
        throw 'Session helper task does not match this installation; refusing to use or remove it.'
    }
}

function Start-LabMinionSessionHelper {
    param(
        [Parameter(Mandatory)]$RegisteredTask,
        [Parameter(Mandatory)][int]$SessionId,
        [Parameter(Mandatory)][string]$Desktop
    )
    if ($SessionId -eq 0) {
        return [pscustomobject]@{ State = 'NoInteractiveSession'; SessionId = 0; NoticeAcknowledged = $false }
    }
    if ($SessionId -lt 0) { throw 'Cannot determine the interactive Windows session for the monitoring notice.' }
    $recovery = "Lab Minion service and files are installed, but the interactive helper could not start in session $SessionId. No screen/input readiness is claimed. Open Task Scheduler, inspect LabMinion.SessionHelper history and its Limited Users principal, then sign out and back in to retry the normal logon task. Do not run the helper as administrator or bypass the monitoring notice. Use Apps & features to remove the installation if recovery fails."
    $running = $null
    try {
        # TASK_RUN_USE_SESSION_ID selects the caller's interactive session without
        # inheriting setup's elevated token. The registered Limited group principal wins.
        $running = $RegisteredTask.RunEx($null, 4, $SessionId, $null)
        if ($null -eq $running) { throw 'Task Scheduler did not return a running task instance.' }
        $deadline = [Diagnostics.Stopwatch]::StartNew()
        do {
            $running.Refresh()
            if ([int]$running.State -notin @(2, 4)) { throw 'The helper task exited before its monitoring notice could be displayed.' }
            $processes = @(Get-CimInstance -ClassName Win32_Process -Filter ("Name='minion-desktop.exe' AND SessionId=" + $SessionId) |
                Where-Object { [string]::Equals([string]$_.ExecutablePath, $Desktop, [StringComparison]::OrdinalIgnoreCase) })
            if ([int]$running.State -eq 4 -and $processes.Count -gt 0) {
                return [pscustomobject]@{ State = 'LaunchedNoticePending'; SessionId = $SessionId; NoticeAcknowledged = $false }
            }
            Start-Sleep -Milliseconds 100
        } while ($deadline.ElapsedMilliseconds -lt 10000)
        throw 'The registered task did not produce the installed helper in the selected session within 10 seconds.'
    } catch { throw "$recovery Detail: $($_.Exception.Message)" }
    finally {
        if ($null -ne $running -and [Runtime.InteropServices.Marshal]::IsComObject($running)) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($running) }
    }
}

function Assert-LabMinionNoReparsePoint {
    param([Parameter(Mandatory)][string]$Path)
    $item = $Path
    while ($item) {
        if (Test-Path -LiteralPath $item) {
            if ((Get-Item -LiteralPath $item -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Deployment paths must not contain junctions or symbolic links: $item"
            }
        }
        $parent = [IO.Path]::GetDirectoryName($item)
        if ($parent -eq $item) { break }
        $item = $parent
    }
}

function Set-LabMinionPrivateDirectory {
    param([Parameter(Mandatory)][string]$Path, [switch]$AllowUserTraversal)
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    $admin = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')
    $system = New-Object Security.Principal.SecurityIdentifier('S-1-5-18')
    $acl.SetOwner($admin)
    foreach ($sid in @($admin, $system)) {
        $rule = New-Object Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
        $acl.AddAccessRule($rule)
    }
    if ($AllowUserTraversal) {
        $users = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-545')
        $rule = New-Object Security.AccessControl.FileSystemAccessRule($users, 'Traverse,ReadAttributes,ReadPermissions', 'None', 'None', 'Allow')
        $acl.AddAccessRule($rule)
    }
    Set-Acl -LiteralPath $Path -AclObject $acl
}

function Set-LabMinionPublicFile {
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Required public file is missing: $Path" }
    $acl = New-Object Security.AccessControl.FileSecurity
    $acl.SetAccessRuleProtection($true, $false)
    $admin = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')
    $acl.SetOwner($admin)
    foreach ($sidText in @('S-1-5-32-544', 'S-1-5-18')) {
        $sid = New-Object Security.Principal.SecurityIdentifier($sidText)
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'Allow')))
    }
    $users = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-545')
    $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($users, 'Read', 'Allow')))
    Set-Acl -LiteralPath $Path -AclObject $acl
}

function Write-LabMinionJson {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)]$Value)
    $json = ConvertTo-Json -InputObject $Value -Depth 8
    [IO.File]::WriteAllText($Path, $json, (New-Object Text.UTF8Encoding($false)))
}

function Get-LabMinionRecoveryPlan {
    param([Parameter(Mandatory)][string]$InstallDirectory, [Parameter(Mandatory)][string]$DataDirectory)
    $installPath = Get-LabMinionFullPath $InstallDirectory
    $dataPath = Get-LabMinionFullPath $DataDirectory
    Assert-LabMinionNoReparsePoint $installPath
    Assert-LabMinionNoReparsePoint $dataPath
    $hasInstall = Test-Path -LiteralPath $installPath
    $hasData = Test-Path -LiteralPath $dataPath
    if (-not $hasInstall -and -not $hasData) { return }
    $refusal = "Install destination already exists or retained data was found. Automatic recovery requires exactly the known partial app files and an empty data directory. Nothing was changed. Preserve $installPath and $dataPath; ask an administrator to inspect them or use the existing installation's uninstaller."
    if (-not $hasInstall -or -not $hasData -or -not (Test-Path -LiteralPath $installPath -PathType Container) -or -not (Test-Path -LiteralPath $dataPath -PathType Container)) { throw $refusal }
    try {
        $dataEntries = @(Get-ChildItem -LiteralPath $dataPath -Force -ErrorAction Stop)
        $installEntries = @(Get-ChildItem -LiteralPath $installPath -Force -ErrorAction Stop)
    } catch { throw "$refusal Recovery could not verify directory contents: $($_.Exception.Message)" }
    if ($dataEntries.Count -ne 0) { throw "$refusal Data is not empty; configuration, credentials, manifests, and unrelated data are never auto-archived." }
    $knownFiles = @('minion-agent.exe', 'minion-desktop.exe', 'Deployment.Common.ps1', 'Uninstall-LabMinion.ps1', 'LabMinion-Setup.exe')
    $installNames = @($installEntries | ForEach-Object { $_.Name })
    if (@($installEntries | Where-Object { $_.PSIsContainer -or $_.Name -notin $knownFiles -or ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) }).Count -gt 0 -or
        'minion-agent.exe' -notin $installNames -or 'minion-desktop.exe' -notin $installNames) { throw $refusal }
    $recoveryRoot = Join-Path (Get-LabMinionFullPath $env:ProgramData) 'LabMinion-Recovery'
    Assert-LabMinionNoReparsePoint $recoveryRoot
    return [pscustomobject]@{
        Required = $true; HostChecksPending = $true
        InstallDirectory = $installPath; DataDirectory = $dataPath
        Files = @($installEntries.Name | Sort-Object)
        RecoveryRoot = $recoveryRoot
        ArchiveDirectory = Join-Path $recoveryRoot ([guid]::NewGuid().ToString('N'))
        Message = 'An incomplete copy with empty data can be recovered. After administrator approval and Windows resource checks, both directories will be archived privately before installation. Nothing will be deleted.'
    }
}

function Assert-LabMinionNoRegisteredResources {
    $service = $null; $task = $null
    try { $service = Get-Service -Name LabMinion -ErrorAction Stop } catch {
        if ($_.CategoryInfo.Category -ne 'ObjectNotFound' -or $_.Exception -is [Management.Automation.CommandNotFoundException]) { throw }
    }
    if ($service) { throw 'Service LabMinion already exists; automatic partial-install recovery is not allowed. Use the installed uninstaller or ask an administrator to inspect it.' }
    try { $task = Get-ScheduledTask -TaskName 'LabMinion.SessionHelper' -TaskPath '\' -ErrorAction Stop } catch {
        if ($_.CategoryInfo.Category -ne 'ObjectNotFound' -or $_.Exception -is [Management.Automation.CommandNotFoundException]) { throw }
    }
    if ($task) { throw 'Scheduled task LabMinion.SessionHelper already exists; automatic recovery is not allowed.' }
    foreach ($ruleName in @('LabMinion.TlsLan', 'LabMinion.Mdns')) {
        $rule = $null
        try { $rule = Get-NetFirewallRule -Name $ruleName -ErrorAction Stop } catch {
            if ($_.CategoryInfo.Category -ne 'ObjectNotFound' -or $_.Exception -is [Management.Automation.CommandNotFoundException]) { throw }
        }
        if ($rule) { throw "Firewall rule already exists: $ruleName. Automatic recovery is not allowed." }
    }
    if (Test-Path -LiteralPath 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\LabMinion') { throw 'A Lab Minion Apps & features entry already exists; use its uninstaller instead of automatic recovery.' }
}

function Invoke-LabMinionRecovery {
    param(
        [Parameter(Mandatory)]$Plan,
        [Parameter(Mandatory)][string]$InstallDirectory,
        [Parameter(Mandatory)][string]$DataDirectory,
        [switch]$ValidateOnly
    )
    $installPath = Get-LabMinionFullPath $InstallDirectory
    $dataPath = Get-LabMinionFullPath $DataDirectory
    if ($Plan.InstallDirectory -cne $installPath -or $Plan.DataDirectory -cne $dataPath) { throw 'Recovery source paths changed; nothing was moved. Run setup again against the original installation directories.' }
    if (-not $installPath.StartsWith((Get-LabMinionFullPath $env:ProgramFiles) + '\', [StringComparison]::OrdinalIgnoreCase) -or
        -not $dataPath.StartsWith((Get-LabMinionFullPath $env:ProgramData) + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Recovery sources must be dedicated children of Program Files and ProgramData.' }
    $currentPlan = Get-LabMinionRecoveryPlan -InstallDirectory $installPath -DataDirectory $dataPath
    if (-not $currentPlan -or (@($currentPlan.Files) -join "`n") -cne (@($Plan.Files) -join "`n")) { throw 'Recovery contents changed; nothing was moved. Run setup again.' }
    $archivePath = Get-LabMinionFullPath ([string]$Plan.ArchiveDirectory)
    $recoveryRoot = $currentPlan.RecoveryRoot
    if ($Plan.RecoveryRoot -cne $recoveryRoot -or [IO.Path]::GetDirectoryName($archivePath) -cne $recoveryRoot -or [IO.Path]::GetFileName($archivePath) -cnotmatch '^[0-9a-f]{32}$') { throw 'Recovery archive path does not match the protected recovery root.' }
    Assert-LabMinionNoReparsePoint $archivePath
    if (Test-Path -LiteralPath $archivePath) { throw "Recovery archive already exists; nothing was moved: $archivePath" }
    if ($ValidateOnly) { return $Plan }
    Assert-LabMinionAdministrator
    Assert-LabMinionNoRegisteredResources
    $rootMarker = Join-Path $recoveryRoot 'recovery-root.json'
    if (Test-Path -LiteralPath $recoveryRoot) {
        $rootAcl = Get-Acl -LiteralPath $recoveryRoot
        $rootOwner = $rootAcl.GetOwner([Security.Principal.SecurityIdentifier]).Value
        $rootAccess = @($rootAcl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
        if ($rootOwner -notin @('S-1-5-32-544', 'S-1-5-18') -or -not $rootAcl.AreAccessRulesProtected -or
            @($rootAccess | Where-Object { $_.IdentityReference.Value -notin @('S-1-5-32-544', 'S-1-5-18') -or $_.AccessControlType -ne 'Allow' }).Count -gt 0 -or
            -not (Test-Path -LiteralPath $rootMarker -PathType Leaf)) { throw "Recovery root is not a verified private Lab Minion archive; nothing was moved. Ask an administrator to inspect $recoveryRoot." }
        $marker = Get-Content -LiteralPath $rootMarker -Raw | ConvertFrom-Json
        if ($marker.product -cne 'Lab Minion' -or $marker.recovery_version -ne 1) { throw "Recovery root ownership marker is invalid; nothing was moved: $recoveryRoot" }
    } else {
        $null = New-Item -ItemType Directory -Path $recoveryRoot
        Set-LabMinionPrivateDirectory $recoveryRoot
        Write-LabMinionJson $rootMarker @{product='Lab Minion';recovery_version=1}
    }
    $null = New-Item -ItemType Directory -Path $archivePath
    Set-LabMinionPrivateDirectory $archivePath
    $recordPath = Join-Path $archivePath 'recovery.json'
    Write-LabMinionJson $recordPath @{product='Lab Minion';recovery_version=1;install_directory=$installPath;data_directory=$dataPath;files=@($Plan.Files);state='prepared'}
    $archivedInstall = Join-Path $archivePath 'Install'
    $archivedData = Join-Path $archivePath 'Data'
    $installMoved = $false; $dataMoved = $false
    try {
        # Directory.Move never falls back to copying/deleting across volumes.
        [IO.Directory]::Move($installPath, $archivedInstall); $installMoved = $true
        [IO.Directory]::Move($dataPath, $archivedData); $dataMoved = $true
        Set-LabMinionPrivateDirectory $archivedInstall
        Set-LabMinionPrivateDirectory $archivedData
        foreach ($name in @($Plan.Files)) {
            $fileAcl = New-Object Security.AccessControl.FileSecurity
            $fileAcl.SetAccessRuleProtection($true, $false)
            $fileAcl.SetOwner((New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')))
            foreach ($sidText in @('S-1-5-32-544', 'S-1-5-18')) {
                $sid = New-Object Security.Principal.SecurityIdentifier($sidText)
                $fileAcl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'Allow')))
            }
            Set-Acl -LiteralPath (Join-Path $archivedInstall $name) -AclObject $fileAcl
        }
        Write-LabMinionJson $recordPath @{product='Lab Minion';recovery_version=1;install_directory=$installPath;data_directory=$dataPath;files=@($Plan.Files);state='archived'}
    } catch {
        $failure = $_.Exception.Message
        $rollbackFailures = @()
        if ($dataMoved) { try { [IO.Directory]::Move($archivedData, $dataPath) } catch { $rollbackFailures += $_.Exception.Message } }
        if ($installMoved) { try { [IO.Directory]::Move($archivedInstall, $installPath) } catch { $rollbackFailures += $_.Exception.Message } }
        if ($rollbackFailures.Count) { throw "Recovery stopped: $failure. Rollback could not fully restore the sources: $($rollbackFailures -join '; '). Files were not deleted; inspect $archivePath, $installPath, and $dataPath before retrying." }
        throw "Recovery stopped and the original directories were restored without deleting files: $failure. Archive record: $archivePath"
    }
    return $archivePath
}
function ConvertTo-LabMinionWindowsArgument {
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Value)
    $builder = New-Object Text.StringBuilder
    [void]$builder.Append('"')
    $backslashes = 0
    foreach ($character in $Value.ToCharArray()) {
        if ($character -eq '\') {
            $backslashes++
        } elseif ($character -eq '"') {
            [void]$builder.Append(('\' * (2 * $backslashes + 1)) + '"')
            $backslashes = 0
        } else {
            if ($backslashes) { [void]$builder.Append('\' * $backslashes) }
            [void]$builder.Append($character)
            $backslashes = 0
        }
    }
    if ($backslashes) { [void]$builder.Append('\' * (2 * $backslashes)) }
    [void]$builder.Append('"')
    return $builder.ToString()
}


function Get-LabMinionProjectMetadata {
    param([Parameter(Mandatory)][string]$PayloadDirectory)
    $metadataPath = Join-Path $PayloadDirectory 'supabase\project.json'
    if (-not (Test-Path -LiteralPath $metadataPath -PathType Leaf)) { throw 'Bundled fixed project metadata is missing.' }
    try { $metadata = Get-Content -LiteralPath $metadataPath -Raw | ConvertFrom-Json } catch { throw 'Bundled installer project metadata is not valid JSON.' }
    if (-not $metadata.url -or -not $metadata.registration_key -or [string]$metadata.registration_key -cnotmatch '^[A-Za-z0-9_-]{43}$') {
        throw 'Bundled fixed project metadata is invalid.'
    }
    $uri = $null
    if (-not [uri]::TryCreate([string]$metadata.url, [UriKind]::Absolute, [ref]$uri) -or
        $uri.Scheme -ne 'https' -or -not $uri.Host -or $uri.AbsolutePath -ne '/' -or $uri.UserInfo -or $uri.Query -or $uri.Fragment) {
        throw 'Bundled backend URL must be an HTTPS project origin.'
    }
    return $metadata
}

function Test-LabMinionSetupRequest {
    param([Parameter(Mandatory)]$Request)
    $errors = New-Object 'System.Collections.Generic.List[string]'
    foreach ($property in @('PayloadDirectory', 'DeviceName', 'Preview')) {
        if ($null -eq $Request.PSObject.Properties[$property]) { $errors.Add("Missing request field: $property") }
    }
    if ($errors.Count) { return @($errors) }
    if ($Request.Preview -isnot [bool]) { $errors.Add('Preview must be Boolean.') }
    $name = [string]$Request.DeviceName
    if ([string]::IsNullOrWhiteSpace($name) -or $name -ne $name.Trim() -or [Text.Encoding]::UTF8.GetByteCount($name) -gt 256 -or $name -match '\p{C}') {
        $errors.Add('DeviceName must be printable, nonempty, trimmed, and at most 256 UTF-8 bytes.')
    }
    $payload = [string]$Request.PayloadDirectory
    if (-not [IO.Path]::IsPathRooted($payload) -or $payload -match '["\r\n]' -or -not (Test-Path -LiteralPath $payload -PathType Container)) {
        $errors.Add('PayloadDirectory must be an existing absolute directory.')
    } else {
        foreach ($relativePath in @('minion-agent.exe', 'minion-desktop.exe', 'scripts\Install-LabMinion.ps1', 'scripts\Deployment.Common.ps1', 'scripts\Uninstall-LabMinion.ps1', 'supabase\project.json')) {
            if (-not (Test-Path -LiteralPath (Join-Path $payload $relativePath) -PathType Leaf)) { $errors.Add("Payload is missing $relativePath.") }
        }
    }
    return @($errors)
}

function Invoke-LabMinionSetupHealth {
    param([Parameter(Mandatory)]$Metadata)
    $uri = [uri](([string]$Metadata.url).TrimEnd('/') + '/functions/v1/setup-health')
    $request = [Net.HttpWebRequest]::Create($uri)
    $request.Method = 'POST'
    $request.ContentType = 'application/json'
    $request.Accept = 'application/json'
    $request.AllowAutoRedirect = $false
    $request.Timeout = 15000
    $request.ReadWriteTimeout = 15000
    $request.Headers['Authorization'] = 'Bearer ' + [string]$Metadata.registration_key
    if ($Metadata.publishable_key) { $request.Headers['apikey'] = [string]$Metadata.publishable_key }
    $body = [Text.Encoding]::UTF8.GetBytes('{}')
    $request.ContentLength = $body.Length
    $stream = $request.GetRequestStream()
    try { $stream.Write($body, 0, $body.Length) } finally { $stream.Dispose() }
    $response = $request.GetResponse()
    try {
        if ($response.StatusCode -ne [Net.HttpStatusCode]::OK) { throw "Lab health request returned HTTP $([int]$response.StatusCode)." }
        if ($response.ContentLength -gt 1048576) { throw 'Lab health response exceeds 1 MiB.' }
        $inputStream = $response.GetResponseStream()
        $memory = New-Object IO.MemoryStream
        $buffer = New-Object byte[] 4096
        try {
            while (($count = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                if ($memory.Length + $count -gt 1048576) { throw 'Lab health response exceeds 1 MiB.' }
                $memory.Write($buffer, 0, $count)
            }
            $text = (New-Object Text.UTF8Encoding($false, $true)).GetString($memory.ToArray())
        } finally {
            $memory.Dispose()
            $inputStream.Dispose()
        }
        $health = $text | ConvertFrom-Json
        if ($health.available -isnot [bool] -or -not $health.available -or [string]$health.lab_id -cne [string]$Metadata.lab_id) {
            throw 'The configured lab is unavailable or does not match this installer.'
        }
        return $health
    } finally { $response.Dispose() }
}


function Invoke-LabMinionSetupRequest {
    param([Parameter(Mandatory)]$Request, [ValidateSet('Install', 'Uninstall')][string]$Action = 'Install', [bool]$Preview = $false)
    $errors = @(Test-LabMinionSetupRequest $Request)
    if ($errors.Count) { throw ($errors -join ' ') }
    $json = ConvertTo-Json -InputObject $Request -Depth 3 -Compress
    if ([Text.Encoding]::UTF8.GetByteCount($json) -gt 16384) { throw 'Setup request exceeds 16 KiB.' }
    $previewRequested = $Preview -or [bool]$Request.Preview
    if ($Action -eq 'Install') {
        $payloadDirectory = [IO.Path]::GetFullPath([string]$Request.PayloadDirectory)
        $installer = Join-Path (Join-Path $payloadDirectory 'scripts') 'Install-LabMinion.ps1'
        if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) { throw "Bundled installer is missing: $installer" }
        $preflightResults = @(& $installer -SourceDirectory $payloadDirectory -DeviceName ([string]$Request.DeviceName) -SetupExecutable $env:LABMINION_SETUP_EXECUTABLE -ValidateOnly)
        if ($preflightResults.Count -ne 1 -or $null -eq $preflightResults[0] -or
            -not $preflightResults[0].PSObject.Properties['Validated'] -or
            $preflightResults[0].Validated -isnot [bool] -or -not $preflightResults[0].Validated) {
            throw 'Installer preflight did not return a single validated command plan.'
        }
        $preflight = $preflightResults[0]
        if ($previewRequested) {
            $message = 'Installer preflight validated payload, destinations, setup executable, and command plan. No system changes were made.'
            if ($preflight.Recovery) { $message += ' ' + $preflight.Recovery.Message + ' Windows service, task, firewall, and uninstall-entry checks are pending administrator-approved installation.' }
            return [pscustomobject]@{ Success = $false; Preview = $true; Validated = $true; ServiceState = $null; AgentStatus = $null; Recovery = $preflight.Recovery; Message = $message }
        }
        $installationResults = @(& $installer -SourceDirectory $payloadDirectory -DeviceName $Request.DeviceName -SetupExecutable $env:LABMINION_SETUP_EXECUTABLE -Confirm:$false)
        if ($installationResults.Count -ne 1 -or $null -eq $installationResults[0] -or
            -not $installationResults[0].PSObject.Properties['Success'] -or $installationResults[0].Success -isnot [bool]) {
            throw 'Installer did not return a single structured installation result.'
        }
        $installation = $installationResults[0]
        if (-not $installation.Success) {
            if ($installation.PSObject.Properties['Message'] -and $installation.Message) { throw ([string]$installation.Message) }
            throw 'Installer did not report a successful installation.'
        }
        if (-not $installation.PSObject.Properties['HelperLaunch'] -or -not $installation.HelperLaunch -or
            $installation.HelperLaunch.State -cnotin @('LaunchedNoticePending', 'NoInteractiveSession') -or
            $installation.HelperLaunch.NoticeAcknowledged -isnot [bool] -or $installation.HelperLaunch.NoticeAcknowledged -or
            ($installation.HelperLaunch.State -ceq 'NoInteractiveSession' -and $installation.HelperLaunch.SessionId -ne 0) -or
            ($installation.HelperLaunch.State -ceq 'LaunchedNoticePending' -and $installation.HelperLaunch.SessionId -le 0)) {
            throw 'Installer did not confirm automatic helper launch or a noninteractive installation. Inspect LabMinion.SessionHelper in Task Scheduler; do not launch the helper elevated or bypass its notice.'
        }
        $agent = Join-Path $payloadDirectory 'minion-agent.exe'
        $config = Join-Path $env:ProgramData 'LabMinion\config.toml'
        $service = Get-Service -Name LabMinion -ErrorAction Stop
        if ($service.Status -ne [ServiceProcess.ServiceControllerStatus]::Running) { throw "LabMinion service state is $($service.Status), not Running." }
        $statusText = & $agent status --config $config
        if ($LASTEXITCODE -ne 0) { throw "Agent status failed with exit code $LASTEXITCODE." }
        $status = $statusText | ConvertFrom-Json
        if ($status.status -ceq 'warming_up') {
            $deadline = [Diagnostics.Stopwatch]::StartNew()
            while ($deadline.ElapsedMilliseconds -lt 5000 -and $status.status -ceq 'warming_up') {
                Start-Sleep -Milliseconds 250
                $statusText = & $agent status --config $config
                if ($LASTEXITCODE -ne 0) { throw "Agent status failed with exit code $LASTEXITCODE." }
                $status = $statusText | ConvertFrom-Json
            }
        }
        if ($status.status -cne 'enrolled' -or $status.cloud_configured -isnot [bool] -or -not $status.cloud_configured) {
            throw 'Agent status did not confirm an enrolled cloud device.'
        }
        $message = 'Lab Minion is installed, its service is running, and cloud registration is confirmed. '
        if ($installation.HelperLaunch.State -ceq 'LaunchedNoticePending') {
            $message += 'The standard-user helper was started in this Windows session. Its disclosed monitoring notice still requires acknowledgement before screen viewing or input pause can become ready.'
        } else {
            $message += 'Setup ran outside an interactive session. The Limited Users task will display the monitoring notice at the next user logon; screen viewing and input pause are not ready.'
        }
        if ($installation.RecoveryArchiveDirectory) { $message += " The prior incomplete copy was preserved at $($installation.RecoveryArchiveDirectory)." }
        return [pscustomobject]@{ Success = $true; Preview = $false; ServiceState = [string]$service.Status; AgentStatus = $status; HelperLaunch = $installation.HelperLaunch; RecoveryArchiveDirectory = $installation.RecoveryArchiveDirectory; Message = $message }
    }
    if ($previewRequested) {
        return [pscustomobject]@{ Success = $false; Preview = $true; Validated = $true; Message = 'Uninstall request validated only. No system changes were made.'; CloudRetired = $false; RestartRequired = $false }
    }
    $uninstaller = Join-Path (Join-Path ([IO.Path]::GetFullPath([string]$Request.PayloadDirectory)) 'scripts') 'Uninstall-LabMinion.ps1'
    if (-not (Test-Path -LiteralPath $uninstaller -PathType Leaf)) { throw "Bundled uninstaller is missing: $uninstaller" }
    $output = @(& $uninstaller -DataDirectory (Join-Path $env:ProgramData 'LabMinion') -Confirm:$false)
    $result = ConvertFrom-Json -InputObject ($output -join [Environment]::NewLine)
    if ($null -eq $result -or $result -is [array] -or
        -not $result.PSObject.Properties['Success'] -or $result.Success -isnot [bool]) {
        throw 'Uninstaller did not return a single structured removal result.'
    }
    return $result
}

function Invoke-LabMinionUninstallRequest {
    param([Parameter(Mandatory)][string]$PayloadDirectory, [bool]$Preview = $false)
    $request = [pscustomobject]@{
        PayloadDirectory = $PayloadDirectory
        DeviceName = [string]$env:COMPUTERNAME
        Preview = $Preview
    }
    return Invoke-LabMinionSetupRequest -Request $request -Action Uninstall -Preview:$Preview
}
