#Requires -Version 5.1
Set-StrictMode -Version Latest

function Test-LabMinionWizardRequest {
    [CmdletBinding()]
    param([Parameter(Mandatory)][object]$Request)
    $errors = [Collections.Generic.List[string]]::new()
    $name = [string]$Request.DeviceName
    if ([string]::IsNullOrWhiteSpace($name)) { $errors.Add('Enter a device name.') }
    elseif ([Text.Encoding]::UTF8.GetByteCount($name.Trim()) -gt 256 -or $name.Trim() -match '[\x00-\x1F\x7F]') { $errors.Add('Device name must be printable and no more than 256 UTF-8 bytes.') }
    if ([string]::IsNullOrWhiteSpace([string]$Request.PayloadDirectory) -or -not [IO.Path]::IsPathRooted([string]$Request.PayloadDirectory)) { $errors.Add('Payload directory must be an absolute path.') }
    if ($Request.PSObject.Properties['Preview'] -and $Request.Preview -isnot [bool]) { $errors.Add('Preview must be a boolean.') }
    return $errors.ToArray()
}

function New-LabMinionSetupRequest {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$PayloadDirectory,
        [Parameter(Mandatory)][string]$DeviceName,
        [bool]$Preview = $false
    )
    $request = [pscustomobject][ordered]@{
        PayloadDirectory = $PayloadDirectory
        DeviceName = $DeviceName.Trim()
        Preview = $Preview
    }
    $errors = @(Test-LabMinionWizardRequest $request)
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
    return $request
}
