#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PayloadDirectory,
    [ValidateSet('Install','Uninstall')][string]$Action = 'Install',
    [switch]$Preview
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$entryScriptPath = $PSCommandPath
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { $entryScriptPath = $MyInvocation.MyCommand.Path }
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { throw 'Cannot resolve setup wizard entry script path.' }
$entryScriptPath = [IO.Path]::GetFullPath($entryScriptPath)
$script:WizardDirectory = [IO.Path]::GetDirectoryName($entryScriptPath)
$payload = [IO.Path]::GetFullPath($PayloadDirectory)
if (-not (Test-Path -LiteralPath (Join-Path $script:WizardDirectory 'Setup.Model.ps1') -PathType Leaf) -or -not (Test-Path -LiteralPath (Join-Path $script:WizardDirectory 'Setup.Worker.ps1') -PathType Leaf)) { throw 'Bundled setup scripts are incomplete.' }
. (Join-Path $script:WizardDirectory 'Setup.Model.ps1')
Add-Type -AssemblyName PresentationFramework,PresentationCore,WindowsBase,UIAutomationTypes
$script:activeProcess = $null
$script:activeOperation = ''
$script:healthReady = $false
$script:isUninstall = $Action -eq 'Uninstall'
$script:installManifest = Join-Path $env:ProgramData 'LabMinion\installation.json'
$script:uninstallAvailable = Test-Path -LiteralPath $script:installManifest -PathType Leaf
if (-not $script:isUninstall -and $script:uninstallAvailable) { $script:isUninstall=$true }
function Set-Id($Control,[string]$Name) { $Control.Name=$Name; [System.Windows.Automation.AutomationProperties]::SetAutomationId($Control,$Name) }
function Set-Status([string]$Text,[bool]$IsError=$false) { $script:status.Text=$Text; $script:status.Foreground=if($IsError){[System.Windows.Media.Brushes]::Firebrick}else{[System.Windows.Media.Brushes]::DimGray} }
function New-Button([string]$Name,[string]$Text) { $c=New-Object System.Windows.Controls.Button; Set-Id $c $Name; $c.Content=$Text; $c.Padding='14,8'; $c.Margin='4'; $c.MinWidth=96; return $c }
function Add-Child($Parent,$Child) { [void]$Parent.Children.Add($Child) }
function Show-WorkerWarnings($Result) {
    if ($Result -and $Result.PSObject.Properties['Warnings']) {
        foreach ($warning in @($Result.Warnings)) { $script:result.AppendText("`nWarning: " + [string]$warning) }
    }
}
function Add-Worker([string]$Operation,[string]$DeviceName='') {
    if ($script:activeProcess) { Set-Status 'A request is already running.' $true; return }
    $data = @{Operation=$Operation;Preview=[bool]$Preview}
    if ($Operation -eq 'install') { $data.Request = @{DeviceName=$DeviceName} }
    $json = ConvertTo-Json -InputObject $data -Depth 5 -Compress
    if ([Text.Encoding]::UTF8.GetByteCount($json) -gt 16384) { Set-Status 'Request exceeds the allowed size.' $true; return }
    $workerPath = Join-Path $script:WizardDirectory 'Setup.Worker.ps1'
    $startInfo = New-Object Diagnostics.ProcessStartInfo
    $startInfo.FileName = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $startInfo.Arguments = '-NoLogo -NoProfile -NonInteractive -File "' + $workerPath.Replace('"','\"') + '" -PayloadDirectory "' + $payload.Replace('"','\"') + '"'
    $startInfo.UseShellExecute=$false; $startInfo.CreateNoWindow=$true
    $startInfo.RedirectStandardInput=$true; $startInfo.RedirectStandardOutput=$true; $startInfo.RedirectStandardError=$true
    $startInfo.StandardOutputEncoding=New-Object Text.UTF8Encoding($false); $startInfo.StandardErrorEncoding=New-Object Text.UTF8Encoding($false)
    $process=New-Object Diagnostics.Process; $process.StartInfo=$startInfo; $started=$false
    try {
        $started=$process.Start()
        if (-not $started) { throw 'Could not start the setup worker.' }
        $script:workerOutput=$process.StandardOutput.ReadToEndAsync(); $script:workerError=$process.StandardError.ReadToEndAsync()
        $bytes=[Text.Encoding]::UTF8.GetBytes($json)
        $process.StandardInput.BaseStream.Write($bytes,0,$bytes.Length); $process.StandardInput.BaseStream.Close()
    } catch {
        $message=$_.Exception.Message
        if ($started -and -not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
        $process.Dispose()
        $script:result.Text="Setup worker could not start.`n$message"
        Set-Status 'Setup could not start. See the details above.' $true
        return
    } finally { $json=$null; $bytes=$null }
    $script:activeProcess=$process; $script:activeOperation=$Operation
    $script:actionButton.IsEnabled=$false
    $script:retryButton.IsEnabled=$false
    $script:closeButton.IsEnabled=$false
    $script:progress.Visibility='Visible'; $script:progress.IsIndeterminate=$true
    Set-Status $(if($Operation -eq 'health'){'Checking lab connection…'}elseif($Operation -eq 'install'){'Installing Lab Minion…'}else{'Removing Lab Minion…'})
    $script:pollTimer.Start()
}
function Finish-Worker {
    if (-not $script:activeProcess -or -not $script:activeProcess.HasExited) { return }
    $script:pollTimer.Stop()
    $stdout=''; $stderr=''; $readError=''
    try { $stdout=$script:workerOutput.GetAwaiter().GetResult(); $stderr=$script:workerError.GetAwaiter().GetResult() } catch { $readError=$_.Exception.Message }
    try { $result=ConvertFrom-Json -InputObject $stdout } catch { $result=$null; $readError=$_.Exception.Message }
    $exitCode=$script:activeProcess.ExitCode
    $operation=$script:activeOperation
    $process=$script:activeProcess
    $script:activeProcess=$null
    $script:activeOperation=''
    $process.Dispose()
    $script:progress.IsIndeterminate=$false; $script:progress.Visibility='Collapsed'
    $script:closeButton.IsEnabled=$true
    if ($exitCode -eq 0 -and $result -and $result.PSObject.Properties['Preview'] -and $result.PSObject.Properties['Validated'] -and $result.Preview -eq $true -and $result.Validated -eq $true) {
        if ($operation -eq 'install') {
            $script:result.Text = "Preview validated only. No device was registered or installed.`n$($result.Message)"
            Set-Status 'Preview validation complete; nothing was installed.'
            $script:actionButton.Visibility='Collapsed'
        } elseif ($operation -eq 'uninstall') {
            $script:result.Text = [string]$result.Message
            Set-Status 'Preview validation complete; nothing was removed.'
            $script:actionButton.Visibility='Collapsed'
        }
        Show-WorkerWarnings $result
        return
    }
    $validSuccess = $exitCode -eq 0 -and $result -and $result.PSObject.Properties['Success'] -and $result.Success -eq $true
    if ($validSuccess -and $operation -eq 'health') {
        $validSuccess = $result.PSObject.Properties['Available'] -and $result.Available -is [bool] -and $result.Available -and $result.PSObject.Properties['LabName'] -and -not [string]::IsNullOrWhiteSpace([string]$result.LabName)
    }
    if ($validSuccess -and $operation -eq 'install') {
        $validSuccess = $result.PSObject.Properties['ServiceState'] -and $result.ServiceState -ceq 'Running' -and $result.PSObject.Properties['AgentStatus'] -and $result.AgentStatus -and $result.AgentStatus.PSObject.Properties['status'] -and [string]$result.AgentStatus.status -ceq 'enrolled'
    }
    if (-not $validSuccess) {
        $message = "Setup worker failed (exit $exitCode)."
        if ($result -and $result.PSObject.Properties['Message'] -and $result.Message) { $message=[string]$result.Message }
        elseif (-not [string]::IsNullOrWhiteSpace($stderr)) { $message += "`n" + $stderr.Trim() }
        elseif ($readError) { $message += "`n" + $readError }
        $script:result.Text="Setup did not complete.`n$message`nNo success is reported."
        Show-WorkerWarnings $result
        Set-Status 'Setup did not complete. See the details above; select the text to copy it.' $true
        if ($operation -eq 'health') {
            $script:healthReady=$false
            $script:retryButton.Visibility='Visible'; $script:retryButton.IsEnabled=$true; $script:deviceInput.IsEnabled=$false; $script:actionButton.IsEnabled=$false
        } elseif ($operation -eq 'install') {
            if ($result -and $result.PSObject.Properties['Retryable'] -and $result.Retryable -eq $true) {
                $script:actionButton.Content='Retry install'; $script:actionButton.IsEnabled=$true; $script:deviceInput.IsEnabled=$true
            } else { $script:actionButton.Visibility='Collapsed' }
        } else { $script:actionButton.IsEnabled=$script:uninstallAvailable -or [bool]$Preview }
        return
    }
    switch ($operation) {
        'health' {
            $script:healthReady=$true; $script:retryButton.Visibility='Collapsed'; $script:deviceInput.IsEnabled=$true; $script:actionButton.IsEnabled=$true
            $script:result.Text=''
            Set-Status "Connected to $($result.LabName)."
        }
        'install' {
            $script:result.Text="Lab Minion is installed and running.`n$($result.Message)"
            Set-Status 'Setup completed.'
            $script:actionButton.Visibility='Collapsed'
        }
        'uninstall' {
            $script:result.Text=[string]$result.Message
            if ($result.CloudRetired -eq $false) { $script:result.Text += "`nCloud retirement was not confirmed; the lab record remains for administrator review." }
            if ($result.RestartRequired) { $script:result.Text += "`nWindows will finish removing the running setup file after restart; no restart was forced." }
            Set-Status 'Removal completed.'
            $script:actionButton.Visibility='Collapsed'
        }
    }
    Show-WorkerWarnings $result
}
$window=New-Object System.Windows.Window; $window.Title='Lab Minion Setup'; $window.Width=620; $window.Height=440; $window.MinWidth=500; $window.MinHeight=360; $window.WindowStartupLocation='CenterScreen'; $window.FontFamily='Segoe UI'; $window.FontSize=14; $window.Background=[System.Windows.Media.Brushes]::White
$grid=New-Object System.Windows.Controls.Grid; $grid.Margin='30'; foreach($height in @('Auto','*','Auto')){$row=New-Object System.Windows.Controls.RowDefinition;$row.Height=$height;[void]$grid.RowDefinitions.Add($row)}
$head=New-Object System.Windows.Controls.StackPanel; $title=New-Object System.Windows.Controls.TextBlock; $title.Text=if($script:isUninstall){'Remove Lab Minion'}else{'Set up Lab Minion'}; $title.FontSize=26; $title.FontWeight='SemiBold'; Add-Child $head $title
$subtitle=New-Object System.Windows.Controls.TextBlock; $subtitle.Margin='0,6,0,14'; $subtitle.TextWrapping='Wrap'; Add-Child $head $subtitle
if ($Preview) { $banner=New-Object System.Windows.Controls.TextBlock; $banner.Text='PREVIEW ONLY — no device will be installed or removed'; $banner.Foreground=[System.Windows.Media.Brushes]::DarkOrange; $banner.Margin='0,0,0,10'; Add-Child $head $banner }
[System.Windows.Controls.Grid]::SetRow($head,0); [void]$grid.Children.Add($head)
$body=New-Object System.Windows.Controls.Grid; foreach($height in @('Auto','Auto','Auto','*')){$row=New-Object System.Windows.Controls.RowDefinition;$row.Height=$height;[void]$body.RowDefinitions.Add($row)}; [System.Windows.Controls.Grid]::SetRow($body,1); [void]$grid.Children.Add($body)
$script:status=New-Object System.Windows.Controls.TextBlock; Set-Id $script:status 'SetupStatus'; $script:status.TextWrapping='Wrap'; $script:status.Margin='0,10,12,0'; $script:status.VerticalAlignment='Center'
$script:progress=New-Object System.Windows.Controls.ProgressBar; Set-Id $script:progress 'SetupProgress'; $script:progress.Height=8; $script:progress.Visibility='Collapsed'; Add-Child $body $script:progress
$footer=New-Object System.Windows.Controls.StackPanel; Add-Child $footer $script:status
$buttons=New-Object System.Windows.Controls.StackPanel; $buttons.Orientation='Horizontal'; $buttons.HorizontalAlignment='Right'; Add-Child $footer $buttons
$script:actionButton=New-Button $(if($script:isUninstall){'RemoveButton'}else{'InstallButton'}) $(if($script:isUninstall){'Remove'}elseif($Preview){'Validate preview'}else{'Install'})
$script:retryButton=New-Button 'RetryButton' 'Retry connection'; $script:retryButton.Visibility='Collapsed'
$script:closeButton=New-Button 'CloseButton' 'Close'
Add-Child $buttons $script:retryButton; Add-Child $buttons $script:actionButton; Add-Child $buttons $script:closeButton
[System.Windows.Controls.Grid]::SetRow($footer,2); [void]$grid.Children.Add($footer)
$script:pollTimer=New-Object Windows.Threading.DispatcherTimer; $script:pollTimer.Interval=[TimeSpan]::FromMilliseconds(150); $script:pollTimer.Add_Tick({Finish-Worker})
if ($script:isUninstall) {
    $subtitle.Text='Removes Lab Minion and its owned Windows components. Cloud history and lab data are preserved.'
    $description=New-Object System.Windows.Controls.TextBlock; $description.TextWrapping='Wrap'
    if ($script:uninstallAvailable) { $description.Text='The installation manifest was found. Removal will stop and remove only Lab Minion-owned components; cloud history is preserved.' }
    elseif ($Preview) { $description.Text='Preview only: removal request validation can be shown without an installed manifest. Nothing will be changed.' }
    else { $description.Text='Lab Minion is not installed on this device.' }
    [System.Windows.Controls.Grid]::SetRow($description,1); Add-Child $body $description
    $script:actionButton.IsEnabled=$script:uninstallAvailable -or [bool]$Preview
    $script:actionButton.Add_Click({Add-Worker 'uninstall'})
} else {
    $subtitle.Text='Connect this device to the lab and choose its name. If only an incomplete app copy and empty data remain, Install preserves both in a private recovery archive first. Existing configuration and unknown files are never auto-recovered.'
    $label=New-Object System.Windows.Controls.TextBlock; $label.Text='Device name'; $label.Margin='0,4,0,5'; Add-Child $body $label
    [System.Windows.Controls.Grid]::SetRow($label,1)
    $script:deviceInput=New-Object System.Windows.Controls.TextBox; Set-Id $script:deviceInput 'DeviceNameInput'; $script:deviceInput.Text=$env:COMPUTERNAME; $script:deviceInput.Height=36; $script:deviceInput.Padding='9,6'; $script:deviceInput.IsEnabled=$false; [System.Windows.Controls.Grid]::SetRow($script:deviceInput,2); Add-Child $body $script:deviceInput
    $script:deviceInput.Add_TextChanged({ if ($script:healthReady -and -not [string]::IsNullOrWhiteSpace($script:deviceInput.Text)) { Set-Status '' } })
    $script:retryButton.Add_Click({Add-Worker 'health'})
    $script:actionButton.Add_Click({
        if (-not $script:healthReady) { Set-Status 'Connect to the lab before continuing.' $true; return }
        if ([string]::IsNullOrWhiteSpace($script:deviceInput.Text)) { Set-Status 'Enter a device name.' $true; return }
        try { $request=New-LabMinionSetupRequest -PayloadDirectory $payload -DeviceName $script:deviceInput.Text -Preview:([bool]$Preview) } catch { Set-Status $_.Exception.Message $true; return }
        if ($Preview) { Add-Worker 'install' $request.DeviceName; return }
        $script:result.Text=''; $script:deviceInput.IsEnabled=$false; Add-Worker 'install' $request.DeviceName
    })
}
$script:result=New-Object System.Windows.Controls.TextBox; Set-Id $script:result 'SetupResult'; $script:result.IsReadOnly=$true; $script:result.AcceptsReturn=$true; $script:result.TextWrapping='Wrap'; $script:result.VerticalScrollBarVisibility='Auto'; $script:result.HorizontalScrollBarVisibility='Disabled'; $script:result.Margin='0,12,0,0'; $script:result.Padding='6'; $script:result.MinHeight=0; $script:result.VerticalAlignment='Stretch'; [System.Windows.Controls.Grid]::SetRow($script:result,3); Add-Child $body $script:result
if (-not $script:isUninstall) { Add-Worker 'health' }
$script:closeButton.Add_Click({$window.Close()})
$window.Add_Closing({param($sender,$eventArgs) if($script:activeProcess -and -not $script:activeProcess.HasExited){$eventArgs.Cancel=$true;Set-Status 'Setup is still working. Please wait before closing.' $true}})
$window.Add_Closed({if($script:activeProcess){$script:activeProcess.Dispose();$script:activeProcess=$null}})
$window.Content=$grid; $null=$window.ShowDialog()
