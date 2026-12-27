#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$BinaryDirectory,
    [string]$SetupExecutable
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
    throw 'Real installation smoke is restricted to disposable GitHub-hosted Actions runners.'
}
if ($env:GITHUB_RUN_ID -notmatch '^\d+$') { throw 'A GitHub Actions run ID is required.' }

$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'Deployment.Common.ps1')
Assert-LabMinionAdministrator
$installDirectory = Join-Path $env:ProgramFiles 'Lab Minion'
$dataDirectory = Join-Path $env:ProgramData 'LabMinion'
$archiveRoot = Join-Path $env:ProgramData 'LabMinion-Retired'
$configPath = Join-Path $dataDirectory 'config.toml'
$deviceName = 'CI-' + $env:GITHUB_RUN_ID

function Assert-SmokeGuiHelper {
    param([Parameter(Mandatory)][string]$Path)
    $stream = [IO.File]::OpenRead($Path)
    $reader = New-Object IO.BinaryReader($stream)
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw 'The installed helper is not a Windows executable.' }
        $stream.Position = 0x3c
        $pe = $reader.ReadInt32()
        if ($pe -lt 64 -or $pe -gt $stream.Length - 96) { throw 'The installed helper has an invalid PE header.' }
        $stream.Position = $pe
        if ($reader.ReadUInt32() -ne 0x4550) { throw 'The installed helper has an invalid PE signature.' }
        $stream.Position = $pe + 24
        if ($reader.ReadUInt16() -notin @(0x10b, 0x20b)) { throw 'The installed helper has an unsupported optional header.' }
        $stream.Position = $pe + 24 + 68
        if ($reader.ReadUInt16() -ne 2) { throw 'The installed interactive helper must use the Windows GUI subsystem, not a console.' }
    } finally { $reader.Dispose() }
}

function Assert-SmokeSessionAndFirewall {
    param([Parameter(Mandatory)]$Installation)
    $desktop = Join-Path $installDirectory 'minion-desktop.exe'
    Assert-SmokeGuiHelper $desktop
    $task = Get-ScheduledTask -TaskName LabMinion.SessionHelper -TaskPath '\' -ErrorAction Stop
    Assert-LabMinionSessionTaskOwnership -Task $task -Desktop $desktop -ConfigPath $configPath
    $sessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $expectedState = if ($sessionId -eq 0) { 'NoInteractiveSession' } else { 'LaunchedNoticePending' }
    if (-not $Installation.PSObject.Properties['HelperLaunch'] -or $Installation.HelperLaunch.State -cne $expectedState -or
        $Installation.HelperLaunch.SessionId -ne $sessionId -or
        $Installation.HelperLaunch.NoticeAcknowledged -isnot [bool] -or $Installation.HelperLaunch.NoticeAcknowledged) {
        throw 'Real setup did not report honest current-session helper activation and pending monitoring notice.'
    }
    if ($sessionId -gt 0) {
        $helpers = @(Get-CimInstance -ClassName Win32_Process -Filter ("Name='minion-desktop.exe' AND SessionId=" + $sessionId) |
            Where-Object { [string]::Equals([string]$_.ExecutablePath, $desktop, [StringComparison]::OrdinalIgnoreCase) })
        if ($helpers.Count -ne 1) { throw 'The installed helper was not launched exactly once in the current interactive session.' }
    }
    foreach ($name in @('LabMinion.TlsLan', 'LabMinion.Mdns')) {
        $rule = @(Get-NetFirewallRule -Name $name -ErrorAction Stop)
        Assert-LabMinionFirewallOwnership -RuleName $name -ExpectedProgram (Join-Path $installDirectory 'minion-agent.exe') -Rule $rule -Applications @($rule | Get-NetFirewallApplicationFilter) -Ports @($rule | Get-NetFirewallPortFilter) -Addresses @($rule | Get-NetFirewallAddressFilter)
        if ([int]$rule[0].Profile -ne 7 -or [string]$rule[0].Enabled -ne 'True') { throw 'Fresh setup must explicitly enable Domain, Private and Public on only the app-owned LocalSubnet rules.' }
    }
}
function Assert-NoSmokeInstallation {
    foreach ($path in @($installDirectory, $dataDirectory)) {
        if (Test-Path -LiteralPath $path) { throw 'Real installation smoke requires absent install and data directories.' }
    }
    Assert-LabMinionNoRegisteredResources
    if (Test-Path -LiteralPath 'HKLM:\SOFTWARE\LabMinion\WebsitePolicy') {
        throw 'Real installation smoke requires no existing Lab Minion browser-policy ownership.'
    }
}

function Invoke-SmokeProcess {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [Parameter(Mandatory)][string[]]$Arguments,
        [Parameter(Mandatory)][string]$Stage,
        [int]$TimeoutSeconds = 120,
        [string]$InputJson,
        [hashtable]$Environment = @{}
    )
    $startInfo = New-Object Diagnostics.ProcessStartInfo
    $startInfo.FileName = $FilePath
    $startInfo.Arguments = ($Arguments | ForEach-Object { ConvertTo-LabMinionWindowsArgument $_ }) -join ' '
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $startInfo.RedirectStandardInput = $PSBoundParameters.ContainsKey('InputJson')
    $startInfo.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
    $startInfo.StandardErrorEncoding = New-Object Text.UTF8Encoding($false)
    foreach ($name in $Environment.Keys) { $startInfo.EnvironmentVariables[$name] = [string]$Environment[$name] }
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $startInfo
    try {
        if (-not $process.Start()) { throw "$Stage could not start." }
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        if ($startInfo.RedirectStandardInput) {
            $inputBytes = [Text.Encoding]::UTF8.GetBytes($InputJson)
            $process.StandardInput.BaseStream.Write($inputBytes, 0, $inputBytes.Length)
            $process.StandardInput.BaseStream.Close()
        }
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            # Kill descendants too: a timed-out installer may be waiting on registration.
            # Killing only PowerShell could leave that child mutating data during cleanup.
            $killInfo = New-Object Diagnostics.ProcessStartInfo
            $killInfo.FileName = Join-Path $env:SystemRoot 'System32\taskkill.exe'
            $killInfo.Arguments = '/PID ' + $process.Id + ' /T /F'
            $killInfo.UseShellExecute = $false
            $killInfo.CreateNoWindow = $true
            $killInfo.RedirectStandardOutput = $true
            $killInfo.RedirectStandardError = $true
            $killer = New-Object Diagnostics.Process
            $killer.StartInfo = $killInfo
            try {
                if (-not $killer.Start()) { throw "$Stage timed out and its process tree could not be terminated." }
                $killOutput = $killer.StandardOutput.ReadToEndAsync()
                $killError = $killer.StandardError.ReadToEndAsync()
                if (-not $killer.WaitForExit(10000)) {
                    $killer.Kill()
                    throw "$Stage timed out and process-tree termination exceeded its deadline."
                }
                $null = $killOutput.GetAwaiter().GetResult()
                $null = $killError.GetAwaiter().GetResult()
                if ($killer.ExitCode -ne 0 -or -not $process.WaitForExit(10000)) {
                    throw "$Stage timed out and process-tree termination could not be confirmed."
                }
            } finally { $killer.Dispose() }
            throw "$Stage exceeded its deadline; captured child output is withheld to protect credentials."
        }
        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        # Never forward raw native/script diagnostics: they may contain privileged material.
        return [pscustomobject]@{ ExitCode = $process.ExitCode; Output = $stdout; HasStandardError = -not [string]::IsNullOrWhiteSpace($stderr) }
    } finally { $process.Dispose() }
}

function Invoke-SmokeDeployment {
    param(
        [Parameter(Mandatory)][ValidateSet('install', 'uninstall')][string]$Operation,
        [Parameter(Mandatory)][string]$Stage
    )
    $request = @{ Operation = $Operation; Preview = $false; Request = @{ DeviceName = $deviceName } } | ConvertTo-Json -Depth 3 -Compress
    $worker = Join-Path $payload 'scripts\Setup.Worker.ps1'
    $response = Invoke-SmokeProcess -FilePath (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') -Arguments @('-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $worker, '-PayloadDirectory', $payload) -Stage $Stage -InputJson $request -Environment @{ LABMINION_SETUP_EXECUTABLE = $SetupExecutable }
    if ([Text.Encoding]::UTF8.GetByteCount($response.Output) -gt 1048576 -or
        -not $response.Output.Trim().StartsWith('{') -or -not $response.Output.Trim().EndsWith('}')) {
        throw "$Stage violated the single-JSON-object worker protocol; raw child output is withheld to protect credentials."
    }
    try { $result = ConvertFrom-Json -InputObject $response.Output -ErrorAction Stop }
    catch { throw "$Stage did not return valid worker JSON; raw child output is withheld to protect credentials." }
    if ($result -isnot [pscustomobject] -or -not $result.PSObject.Properties['Success'] -or $result.Success -isnot [bool]) {
        throw "$Stage did not return exactly one structured worker result with Boolean Success."
    }
    if (-not $result.Success) {
        # Only structured, worker-redacted diagnostics may leave the capture boundary.
        if (-not $result.PSObject.Properties['Message'] -or $result.Message -isnot [string] -or $result.Message.Length -gt 8192) {
            throw "$Stage returned an invalid failure diagnostic; raw child output is withheld to protect credentials."
        }
        $diagnostic = [string]$result.Message
        if ($result.PSObject.Properties['Warnings']) {
            $warnings = @($result.Warnings)
            if ($warnings.Count -gt 8 -or @($warnings | Where-Object { $_ -isnot [string] -or $_.Length -gt 512 }).Count -gt 0) {
                throw "$Stage returned invalid worker warning diagnostics; raw child output is withheld to protect credentials."
            }
            if ($warnings.Count) { $diagnostic += ' Warnings: ' + ($warnings -join ' | ') }
        }
        throw "${Stage}: $diagnostic"
    }
    if ($response.ExitCode -ne 0 -or $response.HasStandardError) {
        throw "$Stage returned worker success with an unsuccessful process exit or unexpected stderr; raw child output is withheld to protect credentials."
    }
    if (-not $result.PSObject.Properties['Preview'] -or $result.Preview -isnot [bool] -or $result.Preview) {
        throw "$Stage did not confirm a real successful operation."
    }
    return $result
}

# All ownership and privilege preconditions precede even temporary payload creation.
Assert-NoSmokeInstallation
Assert-LabMinionNoReparsePoint $archiveRoot
if ([string]::IsNullOrWhiteSpace($env:RUNNER_TEMP) -or -not (Test-Path -LiteralPath $env:RUNNER_TEMP -PathType Container)) {
    throw 'The hosted runner temporary directory is required.'
}
Assert-LabMinionNoReparsePoint $env:RUNNER_TEMP
if ([string]::IsNullOrWhiteSpace($BinaryDirectory)) { $BinaryDirectory = Join-Path $root 'target\x86_64-pc-windows-msvc\release' }
if ([string]::IsNullOrWhiteSpace($SetupExecutable)) { $SetupExecutable = Join-Path $root 'dist\LabMinion-Setup.exe' }
$BinaryDirectory = Get-LabMinionFullPath $BinaryDirectory
$SetupExecutable = Get-LabMinionFullPath $SetupExecutable
$files = @(
    @{ Source = (Join-Path $BinaryDirectory 'minion-agent.exe'); Relative = 'minion-agent.exe' },
    @{ Source = (Join-Path $BinaryDirectory 'minion-desktop.exe'); Relative = 'minion-desktop.exe' },
    @{ Source = (Join-Path $PSScriptRoot 'Setup.Worker.ps1'); Relative = 'scripts\Setup.Worker.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Setup.Model.ps1'); Relative = 'scripts\Setup.Model.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Install-LabMinion.ps1'); Relative = 'scripts\Install-LabMinion.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Deployment.Common.ps1'); Relative = 'scripts\Deployment.Common.ps1' },
    @{ Source = (Join-Path $PSScriptRoot 'Uninstall-LabMinion.ps1'); Relative = 'scripts\Uninstall-LabMinion.ps1' },
    @{ Source = (Join-Path $root 'supabase\project.json'); Relative = 'supabase\project.json' }
)
foreach ($path in @($SetupExecutable) + @($files | ForEach-Object { $_.Source })) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw 'A built native binary, current deployment file, or bundled installer is missing.' }
    Assert-LabMinionNoReparsePoint $path
}
$previousArchives = @()
if (Test-Path -LiteralPath $archiveRoot) { $previousArchives = @(Get-ChildItem -LiteralPath $archiveRoot -Force | ForEach-Object { $_.FullName }) }
$payload = Join-Path $env:RUNNER_TEMP ('LabMinion-InstallSmoke-' + [guid]::NewGuid().ToString('N'))
$payloadCreated = $false
$installationAttempted = $false
$enrolled = $false
$failure = $null
$cleanupFailure = $null
try {
    $null = New-Item -ItemType Directory -Path $payload
    $payloadCreated = $true
    foreach ($directory in @('scripts', 'supabase')) { $null = New-Item -ItemType Directory -Path (Join-Path $payload $directory) }
    foreach ($file in $files) { Copy-Item -LiteralPath $file.Source -Destination (Join-Path $payload $file.Relative) }
    # Refuse to take over anything that appeared during staging.
    Assert-NoSmokeInstallation
    $installationAttempted = $true
    $installation = Invoke-SmokeDeployment -Operation install -Stage 'Real worker install and enrollment'
    Assert-SmokeSessionAndFirewall $installation
    $service = Get-Service -Name LabMinion -ErrorAction Stop
    try { $service.WaitForStatus([ServiceProcess.ServiceControllerStatus]::Running, (New-TimeSpan -Seconds 30)) }
    finally { $service.Dispose() }

    # The native status command validates HTTPS against this installation's certificate.
    # A short warming-up interval is expected before the first collected sample exists.
    $deadline = [DateTime]::UtcNow.AddSeconds(60)
    $agent = Join-Path $installDirectory 'minion-agent.exe'
    do {
        $response = Invoke-SmokeProcess -FilePath $agent -Arguments @('status', '--config', $configPath) -Stage 'Native certificate-authenticated status' -TimeoutSeconds 10
        if ($response.ExitCode -eq 0) {
            try { $status = ConvertFrom-Json -InputObject $response.Output -ErrorAction Stop }
            catch { throw 'Native status returned invalid JSON; captured child output is withheld to protect credentials.' }
            if (-not $status.PSObject.Properties['cloud_configured'] -or $status.cloud_configured -isnot [bool] -or -not $status.cloud_configured) {
                throw 'Native status did not confirm cloud configuration.'
            }
            if (-not $status.PSObject.Properties['status']) { throw 'Native status omitted its enrollment state.' }
            if ($status.status -ceq 'enrolled') { $enrolled = $true; break }
            if ($status.status -cne 'warming_up') { throw 'Native status did not confirm enrollment.' }
        }
        if ([DateTime]::UtcNow -ge $deadline) { throw 'Native status did not become enrolled within 60 seconds.' }
        Start-Sleep -Seconds 2
    } while ($true)
    $service = Get-Service -Name LabMinion -ErrorAction Stop
    try { if ($service.Status -ne [ServiceProcess.ServiceControllerStatus]::Running) { throw 'The enrolled service is no longer Running.' } }
    finally { $service.Dispose() }
} catch { $failure = $_ }
finally {
    if ($installationAttempted) {
        try {
            if (Test-Path -LiteralPath $dataDirectory) {
                # Only the installation created after our fresh-machine guard is eligible.
                # The real uninstaller independently checks the manifest and every resource.
                $result = Invoke-SmokeDeployment -Operation uninstall -Stage 'Real worker uninstall and cloud retirement'
                if (-not $result.PSObject.Properties['CloudRetired'] -or $result.CloudRetired -isnot [bool] -or -not $result.CloudRetired) {
                    throw 'The real uninstaller did not confirm cloud retirement.'
                }
                if (-not $result.PSObject.Properties['RestartRequired'] -or $result.RestartRequired -isnot [bool] -or $result.RestartRequired) {
                    throw 'The real uninstaller did not confirm immediate removal without a restart.'
                }
                $archives = @(Get-ChildItem -LiteralPath $archiveRoot -Directory -Force | Where-Object { $_.FullName -notin $previousArchives })
                if ($archives.Count -ne 1) { throw 'The real uninstaller did not create exactly one protected data archive.' }
                $manifest = Get-Content -LiteralPath (Join-Path $archives[0].FullName 'installation.json') -Raw | ConvertFrom-Json
                if ($manifest.product -cne 'Lab Minion' -or $manifest.data_directory -cne $dataDirectory -or $manifest.install_directory -cne $installDirectory) {
                    throw 'The protected data archive does not match this smoke installation.'
                }
                if (-not (Test-Path -LiteralPath (Join-Path $archives[0].FullName 'config.toml') -PathType Leaf)) {
                    throw 'The real uninstaller did not preserve the installed configuration in its archive.'
                }
            } elseif ($enrolled) { throw 'Enrolled installation data disappeared before cloud retirement could be confirmed.' }
            Assert-NoSmokeInstallation
        } catch { $cleanupFailure = $_ }
    }
    if ($payloadCreated) {
        try { Remove-Item -LiteralPath $payload -Recurse -Force }
        catch { if (-not $cleanupFailure) { $cleanupFailure = $_ } }
    }
}

if ($failure) {
    if ($cleanupFailure) { Write-Warning 'Cleanup also failed; the original installation/status failure is preserved. No raw child output is logged.' -WarningAction Continue }
    throw $failure
}
if ($cleanupFailure) { throw $cleanupFailure }
Write-Output 'Real hosted-runner smoke passed: install, Limited logon task with bounded recovery, honest current-session helper activation, GUI subsystem, app-bound LocalSubnet profile7 firewall, cloud enrollment, Running service, certificate-authenticated enrolled status, confirmed cloud retirement, resource removal, and protected data archival.'
