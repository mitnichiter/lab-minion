#Requires -Version 5.1
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Setup.Model.ps1')
function Assert-Model([string]$Name,[object]$Request,[bool]$Valid) {
    $errors = @(Test-LabMinionWizardRequest $Request)
    if (($errors.Count -eq 0) -ne $Valid) { throw "$Name expected valid=$Valid; got: $($errors -join '; ')" }
}
function New-Case([string]$Name='LAB-PC-01',[string]$Directory='C:\LabMinion',[bool]$Preview=$false) {
    return [pscustomobject]@{PayloadDirectory=$Directory;DeviceName=$Name;Preview=$Preview}
}
Assert-Model 'valid install request' (New-Case) $true
Assert-Model 'valid preview request' (New-Case -Preview $true) $true
Assert-Model 'blank name' (New-Case -Name '  ') $false
Assert-Model 'oversized name' (New-Case -Name ('a' * 257)) $false
Assert-Model 'oversized UTF-8 name' (New-Case -Name ('é' * 129)) $false
Assert-Model 'control character name' (New-Case -Name "bad`nname") $false
Assert-Model 'relative payload path' (New-Case -Directory 'relative') $false
Assert-Model 'invalid preview type' ([pscustomobject]@{PayloadDirectory='C:\LabMinion';DeviceName='LAB-PC';Preview='true'}) $false
$normal = New-LabMinionSetupRequest -PayloadDirectory 'C:\LabMinion' -DeviceName ' lab-pc '
if ($normal.DeviceName -cne 'lab-pc' -or $normal.Preview) { throw 'Normal request did not normalize name or disable preview.' }
$preview = New-LabMinionSetupRequest -PayloadDirectory 'C:\LabMinion' -DeviceName 'lab-pc' -Preview $true
if (-not $preview.Preview -or $preview.DeviceName -cne 'lab-pc') { throw 'Preview request did not preserve validation state.' }
$before = ConvertTo-Json $preview -Compress
[void](Test-LabMinionWizardRequest $preview)
if ((ConvertTo-Json $preview -Compress) -cne $before) { throw 'Preview validation mutated its request.' }
Write-Output 'Setup model validation cases passed.'
