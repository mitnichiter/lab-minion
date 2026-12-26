#Requires -Version 5.1
[CmdletBinding()]
param()

$entryScriptPath = $PSCommandPath
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { $entryScriptPath = $MyInvocation.MyCommand.Path }
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { throw 'Cannot resolve handoff regression script path.' }
$entryScriptPath = [IO.Path]::GetFullPath($entryScriptPath)
$entryScriptDirectory = [IO.Path]::GetDirectoryName($entryScriptPath)
. (Join-Path $entryScriptDirectory 'Deployment.Common.ps1')

function Assert-SetupHandoff {
    param([Parameter(Mandatory)][bool]$Condition, [Parameter(Mandatory)][string]$Message)
    if (-not $Condition) { throw $Message }
}

function Assert-NoInstallation {
    Assert-SetupHandoff (-not (Test-Path -LiteralPath $installTarget) -and -not (Test-Path -LiteralPath $dataTarget)) 'Preview must not create install or data destinations.'
}

function Invoke-PreviewWorker {
    param([string]$Case = 'valid payload')
    $startInfo = New-Object Diagnostics.ProcessStartInfo
    $startInfo.FileName = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $workerPath = Join-Path $payload 'scripts\Setup.Worker.ps1'
    # Windows PowerShell startup restores its platform ProgramFiles/ProgramData values.
    # Set fixture roots inside the child before invoking the real worker script.
    $bootstrap = '$ProgressPreference = ''SilentlyContinue''; $env:ProgramFiles = ''' + $env:ProgramFiles.Replace("'", "''") + '''; $env:ProgramData = ''' + $env:ProgramData.Replace("'", "''") + '''; & ''' + $workerPath.Replace("'", "''") + ''' -PayloadDirectory ''' + $payload.Replace("'", "''") + ''''
    $bootstrapPath = Join-Path $payload 'preview-worker-bootstrap.ps1'
    [IO.File]::WriteAllText($bootstrapPath, $bootstrap, (New-Object Text.UTF8Encoding($true)))
    $startInfo.Arguments = '-NoLogo -NoProfile -NonInteractive -File ' + (ConvertTo-LabMinionWindowsArgument $bootstrapPath)
    $startInfo.WorkingDirectory = $unrelatedWorkingDirectory
    $startInfo.UseShellExecute = $false; $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardInput = $true; $startInfo.RedirectStandardOutput = $true; $startInfo.RedirectStandardError = $true
    $startInfo.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
    $startInfo.StandardErrorEncoding = New-Object Text.UTF8Encoding($false)
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $startInfo
    try {
        if (-not $process.Start()) { throw 'Could not start preview worker regression.' }
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        $json = ConvertTo-Json -InputObject @{Operation='install';Preview=$true;Request=@{DeviceName='Test Device'}} -Compress
        $bytes = [Text.Encoding]::UTF8.GetBytes($json)
        $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
        $process.StandardInput.BaseStream.Close()
        if (-not $process.WaitForExit(30000)) {
            $process.Kill(); $process.WaitForExit()
            $partialOutput = $stdoutTask.GetAwaiter().GetResult()
            $partialError = $stderrTask.GetAwaiter().GetResult()
            throw "Preview worker exceeded the 30-second child-process deadline for $Case. Output: $partialOutput. Error: $partialError"
        }
        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        Assert-SetupHandoff ($process.ExitCode -eq 0 -and [string]::IsNullOrWhiteSpace($stderr)) ("Preview worker must return structured JSON, not a PowerShell host error: $stderr")
        $result = ConvertFrom-Json -InputObject $stdout
        return [pscustomobject]@{ Result=$result; Text=$stdout }
    } finally { $process.Dispose() }
}

function Assert-PreviewFailure {
    param([Parameter(Mandatory)][string]$ExpectedMessage)
    $response = Invoke-PreviewWorker -Case $ExpectedMessage
    $result = $response.Result
    Assert-SetupHandoff ($result.Success -is [bool] -and -not $result.Success -and (-not $result.PSObject.Properties['Validated'] -or -not $result.Validated)) 'A failed preflight must not report validation or installation success.'
    Assert-NoInstallation
    Assert-SetupHandoff ([string]$result.Message -like $ExpectedMessage) ("Expected the actual preflight failure '$ExpectedMessage', received '$($result.Message)'.")
    return $response
}

$payload = Join-Path ([IO.Path]::GetTempPath()) ('Lab Minion Bundle Root ' + [guid]::NewGuid().ToString('N'))
$unrelatedWorkingDirectory = Join-Path ([IO.Path]::GetTempPath()) ('Unrelated Working Directory ' + [guid]::NewGuid().ToString('N'))
$oldProgramFiles = $env:ProgramFiles
$oldProgramData = $env:ProgramData
$oldSetupExecutable = $env:LABMINION_SETUP_EXECUTABLE
$oldInputEncoding = [Console]::InputEncoding
$locationPushed = $false
try {
    [Console]::InputEncoding = [Text.Encoding]::UTF8
    $null = New-Item -ItemType Directory -Path $payload
    $null = New-Item -ItemType Directory -Path $unrelatedWorkingDirectory
    $env:ProgramFiles = Join-Path $payload 'Program Files'
    $env:ProgramData = Join-Path $payload 'Program Data'
    $null = New-Item -ItemType Directory -Path $env:ProgramFiles
    $null = New-Item -ItemType Directory -Path $env:ProgramData
    $installTarget = Join-Path $env:ProgramFiles 'Lab Minion'
    $dataTarget = Join-Path $env:ProgramData 'LabMinion'
    $setupExecutable = Join-Path $payload 'LabMinion Setup.exe'
    # Header/trailer fixture for the preflight file check only. It is never executed.
    $setupBytes = New-Object byte[] 80
    $setupBytes[0] = 0x4d; $setupBytes[1] = 0x5a
    [Text.Encoding]::ASCII.GetBytes('LABMINION_SETUP_BUNDLE_V1').CopyTo($setupBytes, 55)
    [IO.File]::WriteAllBytes($setupExecutable, $setupBytes)
    $env:LABMINION_SETUP_EXECUTABLE = $setupExecutable
    $null = New-Item -ItemType Directory -Path (Join-Path $payload 'scripts')
    $null = New-Item -ItemType Directory -Path (Join-Path $payload 'supabase')
    foreach ($relativePath in @('minion-agent.exe', 'minion-desktop.exe')) {
        $null = New-Item -ItemType File -Path (Join-Path $payload $relativePath)
    }
    foreach ($name in @('Install-LabMinion.ps1', 'Deployment.Common.ps1', 'Uninstall-LabMinion.ps1', 'Setup.Worker.ps1', 'Setup.Model.ps1')) {
        Copy-Item -LiteralPath (Join-Path $entryScriptDirectory $name) -Destination (Join-Path $payload "scripts\$name")
    }
    $project = @{url='https://example.supabase.co';registration_key=('A' * 43);publishable_key='public';lab_id='test';lab_name='Test Lab'}
    [IO.File]::WriteAllText((Join-Path $payload 'supabase\project.json'), (ConvertTo-Json $project), (New-Object Text.UTF8Encoding($false)))
    Assert-SetupHandoff (-not (Test-Path -LiteralPath (Join-Path $payload 'Deployment.Common.ps1'))) 'The fixture must retain the shipped bundle-root/scripts layout, without a root-level helper workaround.'

    Push-Location $unrelatedWorkingDirectory
    $locationPushed = $true
    $request = [pscustomobject]@{PayloadDirectory=$payload;DeviceName='Test Device';Preview=$true}
    $result = Invoke-LabMinionSetupRequest -Request $request -Preview:$false -Action Install
    Assert-SetupHandoff ($result.Success -is [bool] -and -not $result.Success -and $result.Preview -is [bool] -and $result.Preview -and $result.Validated -eq $true -and $null -eq $result.ServiceState -and $null -eq $result.AgentStatus) 'Function-scoped handoff must execute the actual installer preflight without reporting an installed device.'
    Assert-NoInstallation
    $response = Invoke-PreviewWorker
    Assert-SetupHandoff ($response.Result.PSObject.Properties['Preview'] -and $response.Result.PSObject.Properties['Validated'] -and $response.Result.Preview -eq $true -and $response.Result.Validated -eq $true -and -not $response.Result.Success -and $null -eq $response.Result.ServiceState -and $null -eq $response.Result.AgentStatus) ("The fresh worker process must reach the same installer preflight from an unrelated working directory. Actual response: " + $response.Text)

    Assert-NoInstallation
    foreach ($relativePath in @('scripts\Install-LabMinion.ps1', 'scripts\Deployment.Common.ps1', 'scripts\Uninstall-LabMinion.ps1', 'minion-desktop.exe')) {
        $path = Join-Path $payload $relativePath
        $heldPath = $path + '.held'
        Move-Item -LiteralPath $path -Destination $heldPath
        try { $null = Assert-PreviewFailure ('*' + [IO.Path]::GetFileName($relativePath) + '*') }
        finally { Move-Item -LiteralPath $heldPath -Destination $path }
    }

    $setupBytes[0] = 0
    [IO.File]::WriteAllBytes($setupExecutable, $setupBytes)
    try { $null = Assert-PreviewFailure '*not a complete bundled Lab Minion installer*' }
    finally { $setupBytes[0] = 0x4d; [IO.File]::WriteAllBytes($setupExecutable, $setupBytes) }

    $env:LABMINION_SETUP_EXECUTABLE = Join-Path $payload ($project.registration_key + ' missing setup.exe')
    try {
        $response = Assert-PreviewFailure '*Bundled setup executable is missing*'
        Assert-SetupHandoff (-not $response.Text.Contains($project.registration_key) -and $response.Result.Message.Contains('[redacted] missing setup.exe')) 'Worker failures must preserve the real setup path error while redacting the registration key.'
    } finally { $env:LABMINION_SETUP_EXECUTABLE = $setupExecutable }

    $null = New-Item -ItemType Directory -Path $installTarget
    try {
        $response = Invoke-PreviewWorker
        Assert-SetupHandoff (-not $response.Result.Success -and $response.Result.Message -like '*Install destination already exists*') 'Preview must reject an existing destination through the real installer preflight.'
    } finally { Move-Item -LiteralPath $installTarget -Destination (Join-Path $payload 'Retained Install Fixture') }
    Assert-NoInstallation

    $null = New-Item -ItemType Directory -Path $installTarget
    $null = New-Item -ItemType Directory -Path $dataTarget
    $partialAgent = Join-Path $installTarget 'minion-agent.exe'
    $partialDesktop = Join-Path $installTarget 'minion-desktop.exe'
    [IO.File]::WriteAllText($partialAgent, 'preserved partial agent')
    [IO.File]::WriteAllText($partialDesktop, 'preserved partial desktop')
    $recoveryRoot = Join-Path $env:ProgramData 'LabMinion-Recovery'
    try {
        $preflight = & (Join-Path $payload 'scripts\Install-LabMinion.ps1') -SourceDirectory $payload -DeviceName 'Test Device' -SetupExecutable $setupExecutable -ValidateOnly
        Assert-SetupHandoff ($preflight.Validated -eq $true -and $preflight.Recovery.Required -eq $true -and $preflight.Recovery.HostChecksPending -eq $true) 'Actual preflight must plan recovery of the reported two-binary partial install without claiming Windows resources have been checked.'
        $plan = $preflight.Recovery
        $validatedPlan = Invoke-LabMinionRecovery -Plan $plan -InstallDirectory $installTarget -DataDirectory $dataTarget -ValidateOnly
        Assert-SetupHandoff ($validatedPlan.ArchiveDirectory -ceq $plan.ArchiveDirectory -and [IO.Path]::GetDirectoryName($plan.ArchiveDirectory) -ceq $recoveryRoot) 'Recovery validation must preserve the exact source-to-private-archive plan without moving anything.'
        $response = Invoke-PreviewWorker
        Assert-SetupHandoff ($response.Result.Preview -eq $true -and $response.Result.Validated -eq $true -and -not $response.Result.Success -and $response.Result.Recovery.Required -eq $true -and $response.Result.Message -like '*checks are pending*') 'Worker preview must expose the real recovery plan, not report installed or archived files.'

        $mismatchError = ''
        try { $null = Invoke-LabMinionRecovery -Plan $plan -InstallDirectory (Join-Path $env:ProgramFiles 'Different Source') -DataDirectory $dataTarget -ValidateOnly } catch { $mismatchError = $_.Exception.Message }
        Assert-SetupHandoff ($mismatchError -like '*Recovery source paths changed*') 'Recovery application must reject source paths different from the validated plan before admin checks, Windows service calls, or moves.'
        foreach ($name in @('installation.json', 'config.toml', 'tls-key.pem')) {
            $protectedFile = Join-Path $dataTarget $name
            [IO.File]::WriteAllText($protectedFile, 'retained configuration or credential sentinel')
            try {
                $refusal = ''
                try { $null = Get-LabMinionRecoveryPlan -InstallDirectory $installTarget -DataDirectory $dataTarget } catch { $refusal = $_.Exception.Message }
                Assert-SetupHandoff ($refusal -like '*Data is not empty*' -and [IO.File]::ReadAllText($protectedFile) -ceq 'retained configuration or credential sentinel') 'Manifest, configuration, and credential files must each block automatic recovery and remain untouched.'
            } finally { Move-Item -LiteralPath $protectedFile -Destination (Join-Path $payload ('Preserved-' + $name)) }
        }
        $unknownFile = Join-Path $installTarget 'unrelated.txt'
        [IO.File]::WriteAllText($unknownFile, 'unrelated file sentinel')
        try {
            $refusal = ''
            try { $null = Get-LabMinionRecoveryPlan -InstallDirectory $installTarget -DataDirectory $dataTarget } catch { $refusal = $_.Exception.Message }
            Assert-SetupHandoff ($refusal -like '*known partial app files*' -and [IO.File]::ReadAllText($unknownFile) -ceq 'unrelated file sentinel') 'Unknown install files must block automatic recovery without losing their contents.'
        } finally { Move-Item -LiteralPath $unknownFile -Destination (Join-Path $payload 'Preserved-unrelated.txt') }
        Assert-SetupHandoff ([IO.File]::ReadAllText($partialAgent) -ceq 'preserved partial agent' -and [IO.File]::ReadAllText($partialDesktop) -ceq 'preserved partial desktop' -and @(Get-ChildItem -LiteralPath $dataTarget -Force).Count -eq 0 -and -not (Test-Path -LiteralPath $recoveryRoot)) 'Every ValidateOnly recovery path must leave both original directories and binary contents untouched and must not create an archive.'
    } finally {
        Move-Item -LiteralPath $installTarget -Destination (Join-Path $payload 'Preserved Partial Install')
        Move-Item -LiteralPath $dataTarget -Destination (Join-Path $payload 'Preserved Empty Data')
    }
    Assert-NoInstallation

    $request.DeviceName = "bad`nname"
    Assert-SetupHandoff (@(Test-LabMinionSetupRequest $request).Count -gt 0) 'Control characters in a device name must be rejected.'
    $request.DeviceName = ([string][char]0x00e9) * 129
    Assert-SetupHandoff (@(Test-LabMinionSetupRequest $request).Count -gt 0) 'Names over 256 UTF-8 bytes must be rejected.'
    $request.DeviceName = 'Test Device'; $request.Preview = 'true'
    Assert-SetupHandoff (@(Test-LabMinionSetupRequest $request).Count -gt 0) 'Preview must be a Boolean, not a coercible string.'
    Assert-SetupHandoff ((ConvertTo-LabMinionWindowsArgument 'C:\Lab Minion\agent.exe') -ceq '"C:\Lab Minion\agent.exe"') 'Windows arguments with spaces must be quoted.'
    Assert-SetupHandoff ((ConvertTo-LabMinionWindowsArgument 'a"b') -ceq '"a\"b"') 'Embedded quotes must use Windows command-line escaping.'
    Assert-SetupHandoff ((ConvertTo-LabMinionWindowsArgument 'C:\tail\') -ceq '"C:\tail\\"') 'Trailing backslashes inside quoted arguments must be doubled.'
    Write-Output 'Setup handoff regression passed: real installer preflight, child worker paths, safe partial-recovery planning, preserved unknown data, payload failures, and redacted errors; no installation performed.'
} finally {
    [Console]::InputEncoding = $oldInputEncoding
    if ($locationPushed) { Pop-Location }
    $env:ProgramFiles = $oldProgramFiles
    $env:ProgramData = $oldProgramData
    $env:LABMINION_SETUP_EXECUTABLE = $oldSetupExecutable
    foreach ($temporaryDirectory in @($payload, $unrelatedWorkingDirectory)) {
        if (Test-Path -LiteralPath $temporaryDirectory) { Remove-Item -LiteralPath $temporaryDirectory -Recurse -Force }
    }
}
