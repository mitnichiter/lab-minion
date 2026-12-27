#Requires -Version 5.1
[CmdletBinding()]
param()

$entryScriptPath = $PSCommandPath
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { $entryScriptPath = $MyInvocation.MyCommand.Path }
if ([string]::IsNullOrWhiteSpace($entryScriptPath)) { throw 'Cannot resolve deployment ownership regression script path.' }
. (Join-Path ([IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($entryScriptPath))) 'Deployment.Common.ps1')

[Flags()]
enum OwnershipTestProfile {
    Domain = 1
    Private = 2
    Public = 4
}

function New-OwnershipFixture {
    param([string]$RuleName = 'LabMinion.TlsLan')
    $tls = $RuleName -ceq 'LabMinion.TlsLan'
    return @{
        RuleName = $RuleName
        ExpectedProgram = 'C:\Program Files\Lab Minion\minion-agent.exe'
        Rule = [pscustomobject]@{ Name = $RuleName; Group = 'Lab Minion'; Direction = 'Inbound'; Action = 'Allow'; Profile = 'Domain, Private, Public' }
        Applications = [pscustomobject]@{ Program = 'C:\Program Files\Lab Minion\minion-agent.exe' }
        Ports = [pscustomobject]@{ LocalPort = $(if ($tls) { '48443' } else { '5353' }); Protocol = $(if ($tls) { 'TCP' } else { 'UDP' }) }
        Addresses = [pscustomobject]@{ RemoteAddress = 'LocalSubnet' }
    }
}

function Assert-OwnershipResult {
    param([hashtable]$Fixture, [bool]$ExpectedOwned, [string]$Name)
    $rejected = $false
    try { Assert-LabMinionFirewallOwnership @Fixture }
    catch {
        if (-not $_.Exception.Message.StartsWith('Firewall rule no longer matches this installation: ', [StringComparison]::Ordinal)) { throw }
        $rejected = $true
    }
    if ($rejected -eq $ExpectedOwned) { throw "Firewall ownership regression failed: $Name (expected owned: $ExpectedOwned)" }
}

$accepted = @(
    @{ Name = 'unchanged TLS rule with scalar scope'; Change = {} },
    @{ Name = 'lowercased Windows executable path'; Change = { param($f) $f.Applications.Program = $f.ExpectedProgram.ToLowerInvariant() } },
    @{ Name = 'reordered profile text'; Change = { param($f) $f.Rule.Profile = 'Private,Domain' } },
    @{ Name = 'profile whitespace'; Change = { param($f) $f.Rule.Profile = ' Domain , Private ' } },
    @{ Name = 'typed profile flags'; Change = { param($f) $f.Rule.Profile = [OwnershipTestProfile]3 } },
    @{ Name = 'numeric profile flags'; Change = { param($f) $f.Rule.Profile = 3 } },
    @{ Name = 'textual numeric profile flags'; Change = { param($f) $f.Rule.Profile = '3' } },
    @{ Name = 'profile name array'; Change = { param($f) $f.Rule.Profile = @('Private', 'Domain') } },
    @{ Name = 'profile flag array'; Change = { param($f) $f.Rule.Profile = @(1, 2) } },
    @{ Name = 'current reordered profiles'; Change = { param($f) $f.Rule.Profile = 'Public,Private,Domain' } },
    @{ Name = 'current typed flags'; Change = { param($f) $f.Rule.Profile = [OwnershipTestProfile]7 } },
    @{ Name = 'current numeric flags'; Change = { param($f) $f.Rule.Profile = 7 } },
    @{ Name = 'current textual numeric flags'; Change = { param($f) $f.Rule.Profile = '7' } },
    @{ Name = 'current profile array'; Change = { param($f) $f.Rule.Profile = @('Domain', 'Private', 'Public') } },
    @{ Name = 'current flag array'; Change = { param($f) $f.Rule.Profile = @(1, 2, 4) } },
    @{ Name = 'legacy profile text'; Change = { param($f) $f.Rule.Profile = 'Domain,Private' } },
    @{ Name = 'numeric TCP protocol'; Change = { param($f) $f.Ports.Protocol = 6 } },
    @{ Name = 'single-element filter properties'; Change = { param($f) $f.Applications.Program = @($f.ExpectedProgram); $f.Ports.LocalPort = @('48443'); $f.Ports.Protocol = @('TCP'); $f.Addresses.RemoteAddress = @('LocalSubnet') } },
    @{ Name = 'single-element rule properties'; Change = { param($f) $f.Rule.Name = @('LabMinion.TlsLan'); $f.Rule.Group = @('Lab Minion'); $f.Rule.Direction = @('Inbound'); $f.Rule.Action = @('Allow') } },
    @{ Name = 'single-element filter collections'; Change = { param($f) $f.Rule = @($f.Rule); $f.Applications = @($f.Applications); $f.Ports = @($f.Ports); $f.Addresses = @($f.Addresses) } }
)
$rejected = @(
    @{ Name = 'unknown requested rule ID'; Change = { param($f) $f.RuleName = 'Other.Rule'; $f.Rule.Name = 'Other.Rule' } },
    @{ Name = 'changed returned rule ID'; Change = { param($f) $f.Rule.Name = 'Other.Rule' } },
    @{ Name = 'changed rule ID case'; Change = { param($f) $f.Rule.Name = 'labminion.tlslan' } },
    @{ Name = 'changed group'; Change = { param($f) $f.Rule.Group = 'Other Product' } },
    @{ Name = 'changed direction'; Change = { param($f) $f.Rule.Direction = 'Outbound' } },
    @{ Name = 'changed action'; Change = { param($f) $f.Rule.Action = 'Block' } },
    @{ Name = 'another executable'; Change = { param($f) $f.Applications.Program = 'C:\Program Files\Lab Minion\minion-desktop.exe' } },
    @{ Name = 'another installation'; Change = { param($f) $f.Applications.Program = 'C:\Other\minion-agent.exe' } },
    @{ Name = 'wildcard executable'; Change = { param($f) $f.Applications.Program = 'Any' } },
    @{ Name = 'executable suffix'; Change = { param($f) $f.Applications.Program += '.other.exe' } },
    @{ Name = 'changed port'; Change = { param($f) $f.Ports.LocalPort = '5353' } },
    @{ Name = 'all ports'; Change = { param($f) $f.Ports.LocalPort = 'Any' } },
    @{ Name = 'port range'; Change = { param($f) $f.Ports.LocalPort = '48443-48444' } },
    @{ Name = 'changed protocol'; Change = { param($f) $f.Ports.Protocol = 'UDP' } },
    @{ Name = 'changed numeric protocol'; Change = { param($f) $f.Ports.Protocol = 17 } },
    @{ Name = 'all protocols'; Change = { param($f) $f.Ports.Protocol = 'Any' } },
    @{ Name = 'all remote addresses'; Change = { param($f) $f.Addresses.RemoteAddress = 'Any' } },
    @{ Name = 'specific remote address'; Change = { param($f) $f.Addresses.RemoteAddress = '192.168.1.1' } },
    @{ Name = 'remote subnet'; Change = { param($f) $f.Addresses.RemoteAddress = '192.168.1.0/24' } },
    @{ Name = 'public profile only'; Change = { param($f) $f.Rule.Profile = 'Public' } },
    @{ Name = 'any profile'; Change = { param($f) $f.Rule.Profile = 'Any' } },
    @{ Name = 'zero profile'; Change = { param($f) $f.Rule.Profile = 0 } },
    @{ Name = 'unknown profile flags'; Change = { param($f) $f.Rule.Profile = 11 } },
    @{ Name = 'domain and public only'; Change = { param($f) $f.Rule.Profile = 5 } },
    @{ Name = 'private and public only'; Change = { param($f) $f.Rule.Profile = 6 } },
    @{ Name = 'all numeric profiles wildcard'; Change = { param($f) $f.Rule.Profile = 2147483647 } },
    @{ Name = 'duplicate combined profiles'; Change = { param($f) $f.Rule.Profile = @(3, 4, 1) } },
    @{ Name = 'unknown profile name'; Change = { param($f) $f.Rule.Profile = 'Domain,Private,Work' } },
    @{ Name = 'negative profile flags'; Change = { param($f) $f.Rule.Profile = -1 } },
    @{ Name = 'missing private profile'; Change = { param($f) $f.Rule.Profile = 'Domain' } },
    @{ Name = 'missing domain profile'; Change = { param($f) $f.Rule.Profile = 'Private' } },
    @{ Name = 'empty profiles'; Change = { param($f) $f.Rule.Profile = @() } },
    @{ Name = 'null profile'; Change = { param($f) $f.Rule.Profile = $null } },
    @{ Name = 'trailing profile separator'; Change = { param($f) $f.Rule.Profile = 'Domain,Private,' } },
    @{ Name = 'duplicate profiles'; Change = { param($f) $f.Rule.Profile = @('Domain', 'Private', 'Private') } },
    @{ Name = 'duplicate rules'; Change = { param($f) $f.Rule = @($f.Rule, $f.Rule) } },
    @{ Name = 'missing rule'; Change = { param($f) $f.Rule = @() } },
    @{ Name = 'duplicate application filters'; Change = { param($f) $f.Applications = @($f.Applications, $f.Applications) } },
    @{ Name = 'missing application filter'; Change = { param($f) $f.Applications = @() } },
    @{ Name = 'duplicate port filters'; Change = { param($f) $f.Ports = @($f.Ports, $f.Ports) } },
    @{ Name = 'missing port filter'; Change = { param($f) $f.Ports = @() } },
    @{ Name = 'duplicate address filters'; Change = { param($f) $f.Addresses = @($f.Addresses, $f.Addresses) } },
    @{ Name = 'missing address filter'; Change = { param($f) $f.Addresses = @() } },
    @{ Name = 'multiple rule IDs'; Change = { param($f) $f.Rule.Name = @('LabMinion.TlsLan', 'Other.Rule') } },
    @{ Name = 'multiple groups'; Change = { param($f) $f.Rule.Group = @('Lab Minion', 'Other Product') } },
    @{ Name = 'multiple directions'; Change = { param($f) $f.Rule.Direction = @('Inbound', 'Outbound') } },
    @{ Name = 'multiple actions'; Change = { param($f) $f.Rule.Action = @('Allow', 'Block') } },
    @{ Name = 'multiple executable paths'; Change = { param($f) $f.Applications.Program = @($f.ExpectedProgram, 'C:\Other.exe') } },
    @{ Name = 'duplicate executable paths'; Change = { param($f) $f.Applications.Program = @($f.ExpectedProgram, $f.ExpectedProgram) } },
    @{ Name = 'multiple ports'; Change = { param($f) $f.Ports.LocalPort = @('48443', '5353') } },
    @{ Name = 'duplicate ports'; Change = { param($f) $f.Ports.LocalPort = @('48443', '48443') } },
    @{ Name = 'multiple protocols'; Change = { param($f) $f.Ports.Protocol = @('TCP', 'UDP') } },
    @{ Name = 'multiple remote scopes'; Change = { param($f) $f.Addresses.RemoteAddress = @('LocalSubnet', 'Any') } },
    @{ Name = 'duplicate remote scopes'; Change = { param($f) $f.Addresses.RemoteAddress = @('LocalSubnet', 'LocalSubnet') } },
    @{ Name = 'empty remote scope'; Change = { param($f) $f.Addresses.RemoteAddress = @() } }
)

foreach ($case in $accepted) {
    $fixture = New-OwnershipFixture
    & $case.Change $fixture
    Assert-OwnershipResult $fixture $true $case.Name
}
foreach ($case in $rejected) {
    $fixture = New-OwnershipFixture
    & $case.Change $fixture
    Assert-OwnershipResult $fixture $false $case.Name
}
$fixture = New-OwnershipFixture 'LabMinion.Mdns'
Assert-OwnershipResult $fixture $true 'unchanged mDNS rule'
$fixture.Ports.Protocol = 17
Assert-OwnershipResult $fixture $true 'numeric UDP protocol'
$fixture.Ports.LocalPort = '48443'
Assert-OwnershipResult $fixture $false 'mDNS with TLS port'
$fixture.Ports.LocalPort = '5353'
$fixture.Ports.Protocol = 'TCP'
Assert-OwnershipResult $fixture $false 'mDNS with TCP protocol'
Write-Output 'Deployment firewall ownership regressions passed.'

function New-SessionTaskFixture {
    return [pscustomobject]@{
        TaskName = 'LabMinion.SessionHelper'; TaskPath = '\'
        Actions = @([pscustomobject]@{ Execute = 'C:\Program Files\Lab Minion\minion-desktop.exe'; Arguments = 'run --config "C:\ProgramData\LabMinion\config.toml"'; WorkingDirectory = 'C:\Program Files\Lab Minion' })
        Principal = [pscustomobject]@{ GroupId = 'S-1-5-32-545'; RunLevel = 'Limited'; LogonType = 'Group' }
        Triggers = @([pscustomobject]@{ CimClass = [pscustomobject]@{ CimClassName = 'MSFT_TaskLogonTrigger' }; Enabled = $true; UserId = '' })
        Settings = [pscustomobject]@{ Enabled = $true; MultipleInstances = 'Parallel'; ExecutionTimeLimit = 'PT0S'; RestartCount = 3; RestartInterval = 'PT1M'; DisallowStartIfOnBatteries = $false; StopIfGoingOnBatteries = $false }
    }
}
$builtinUsersAccount = (New-Object Security.Principal.SecurityIdentifier('S-1-5-32-545')).Translate([Security.Principal.NTAccount]).Value
$builtinUsersName = $builtinUsersAccount.Substring($builtinUsersAccount.LastIndexOf('\') + 1)
$builtinAdministratorsAccount = (New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')).Translate([Security.Principal.NTAccount]).Value
$taskCases = @(
    @{ Name = 'limited group logon with bounded recovery'; Owned = $true; Change = {} },
    @{ Name = 'numeric task scheduler enums'; Owned = $true; Change = { param($t) $t.Principal.RunLevel = 0; $t.Principal.LogonType = 4; $t.Settings.MultipleInstances = 0 } },
    @{ Name = 'localized qualified built-in Users provider name'; Owned = $true; Change = { param($t) $t.Principal.GroupId = $builtinUsersAccount } },
    @{ Name = 'localized unqualified Users provider name'; Owned = $true; Change = { param($t) $t.Principal.GroupId = $builtinUsersName } },
    @{ Name = 'resolved unrelated built-in group'; Owned = $false; Change = { param($t) $t.Principal.GroupId = $builtinAdministratorsAccount } },
    @{ Name = 'malformed principal SID'; Owned = $false; Change = { param($t) $t.Principal.GroupId = 'S-1-invalid' } },
    @{ Name = 'elevated helper'; Owned = $false; Change = { param($t) $t.Principal.RunLevel = 'Highest' } },
    @{ Name = 'system principal'; Owned = $false; Change = { param($t) $t.Principal.GroupId = 'S-1-5-18' } },
    @{ Name = 'service logon'; Owned = $false; Change = { param($t) $t.Principal.LogonType = 'ServiceAccount' } },
    @{ Name = 'changed helper'; Owned = $false; Change = { param($t) $t.Actions[0].Execute += '.other.exe' } },
    @{ Name = 'notice bypass'; Owned = $false; Change = { param($t) $t.Actions[0].Arguments += ' --acknowledged' } },
    @{ Name = 'changed working directory'; Owned = $false; Change = { param($t) $t.Actions[0].WorkingDirectory = 'C:\Other' } },
    @{ Name = 'extra action'; Owned = $false; Change = { param($t) $t.Actions += $t.Actions[0] } },
    @{ Name = 'disabled logon trigger'; Owned = $false; Change = { param($t) $t.Triggers[0].Enabled = $false } },
    @{ Name = 'single-user trigger'; Owned = $false; Change = { param($t) $t.Triggers[0].UserId = 'OtherUser' } },
    @{ Name = 'startup trigger'; Owned = $false; Change = { param($t) $t.Triggers[0].CimClass.CimClassName = 'MSFT_TaskBootTrigger' } },
    @{ Name = 'disabled task'; Owned = $false; Change = { param($t) $t.Settings.Enabled = $false } },
    @{ Name = 'missing recovery'; Owned = $false; Change = { param($t) $t.Settings.RestartCount = 0 } },
    @{ Name = 'excessive recovery'; Owned = $false; Change = { param($t) $t.Settings.RestartCount = 999 } },
    @{ Name = 'tight recovery loop'; Owned = $false; Change = { param($t) $t.Settings.RestartInterval = 'PT1S' } },
    @{ Name = 'single session only'; Owned = $false; Change = { param($t) $t.Settings.MultipleInstances = 'IgnoreNew' } },
    @{ Name = 'unexpected time limit'; Owned = $false; Change = { param($t) $t.Settings.ExecutionTimeLimit = 'PT1H' } },
    @{ Name = 'battery termination'; Owned = $false; Change = { param($t) $t.Settings.StopIfGoingOnBatteries = $true } }
)
foreach ($case in $taskCases) {
    $fixture = New-SessionTaskFixture
    & $case.Change $fixture
    $owned = $true
    try { Assert-LabMinionSessionTaskOwnership -Task $fixture -Desktop 'C:\Program Files\Lab Minion\minion-desktop.exe' -ConfigPath 'C:\ProgramData\LabMinion\config.toml' }
    catch { $owned = $false }
    if ($owned -ne $case.Owned) { throw "Session task ownership regression failed: $($case.Name)" }
}
Write-Output 'Deployment task ownership regressions passed.'
