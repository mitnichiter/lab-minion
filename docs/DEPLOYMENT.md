# Deploy and operate a managed Windows PC

This guide is for authorized IT administrators deploying Lab Minion on college-owned Windows 10/11 x64 PCs. It covers explicit installation, trust, recovery, and removal—not silent deployment or student-side administration.

## Before you begin

Run the self-contained `LabMinion-Setup.exe` on an authorized college-owned
Windows 10/11 x64 PC. The setup checks the fixed lab backend, then asks for one
device name. It always enables cloud monitoring and LAN/mDNS discovery.
Installation and removal require Windows administrator approval. The preview
checks backend availability without registering a device or changing the PC.

Before you start, prepare an approved, disclosed monitoring policy and an
authorized administrator account for the Windows prompt. The setup does not
need a Supabase account or enrollment code.

The appended payload checksum detects corruption; it does not establish
publisher identity. Follow your organization's publisher and SmartScreen
policy. Do not bypass security warnings.

The command-line scripts remain available for advanced IT deployment and
automation. They require the matching loose release binaries and scripts in a
source directory. Use Windows PowerShell 5.1 or PowerShell 7 in an elevated
64-bit console. Scripts support `-WhatIf` and `-Confirm`; `-WhatIf` is
read-only. Don't use `Set-ExecutionPolicy` or disable security controls to
bypass your organization's deployment rules. Distribute approved/signed
scripts through your normal IT channel.

## Configured cloud project

The configured Supabase project is `college-lab-monitor`, reference
`iwalfddmnedhnkflzsog`, in Mumbai (`ap-south-1`). Its URL, public API key,
fixed lab ID, and registration-only key are in `supabase/project.json`. The
public API key identifies the project. The registration key can register a
device in this one lab but cannot read telemetry or issue controls. It is
embedded in the installer and can be extracted, so treat the installer as
public and keep the server-side rate and device limits enabled.

The setup performs a real `setup-health` request before it offers installation.
The installer sends the registration key only through standard input to the
agent. The backend returns a per-device token, which Windows protects with
machine Data Protection API (DPAPI) and restrictive file permissions.

For a separate project, deploy the SQL migrations and Edge Functions with your
approved Supabase tooling. Configure the functions with `SUPABASE_URL` and the
server-only `SUPABASE_SERVICE_ROLE_KEY`. Never put the service-role key in a
Windows config, Android app, installer, or source control.

Cloud account and lab administration remain authenticated backend operations.
They aren't part of the Windows setup flow. See [cloud endpoints](API.md#cloud-endpoints)
for the request and response shapes.

## Install a managed PC

The GUI is the normal setup path:

1. Run `LabMinion-Setup.exe` on the managed PC.
2. Wait for the fixed backend check to succeed.
3. Enter the device name and select **Install**.
4. Approve the Windows administrator prompt.

The wizard doesn't expose account, lab, cloud/local, LAN, or port choices.
Installation binds to `0.0.0.0:48443` and starts mDNS. Firewall rules permit
only Domain and Private profiles on `LocalSubnet`.

For advanced IT automation, use the PowerShell installer with the loose release
files, fixed `supabase/project.json`, and the complete self-contained setup
executable:

```powershell
.\scripts\Install-LabMinion.ps1 `
  -SourceDirectory 'D:\LabMinionRelease' `
  -DeviceName 'LAB-A-01' `
  -SetupExecutable 'D:\LabMinion-Setup.exe' -WhatIf
```

Remove `-WhatIf` only on the intended managed PC. The installer checks the
backend before creating files, registers the device with the fixed
registration-only key, and starts the service only after registration succeeds.
The setup executable is copied to Program Files for Apps & features removal;
the release packager doesn't add that full executable to its own ZIP.

## Pair TLS and issue grants

Copy only `tls-cert.pem` to an authorized client through your trusted device-pairing channel. Never copy `tls-key.pem`, `lan-secret.dpapi`, or `device-token.dpapi` to a client. The certificate pins this PC; no public certificate authority or automatic trust-on-first-discovery is implied.

To display a SHA-256 fingerprint over the certificate's DER bytes in an elevated operator console, run:

```powershell
$path = "$env:ProgramData\LabMinion\tls-cert.pem"
$pem = [IO.File]::ReadAllText($path)
$base64 = $pem -replace '-----BEGIN CERTIFICATE-----|-----END CERTIFICATE-----|\s', ''
$der = [Convert]::FromBase64String($base64)
$sha256 = [Security.Cryptography.SHA256]::Create()
try {
  [BitConverter]::ToString($sha256.ComputeHash($der)).Replace('-', '')
} finally {
  $sha256.Dispose()
}
```

Compare the fingerprint through a separate trusted IT channel when pairing. A file hash of the PEM text is not the TLS certificate's DER fingerprint.

Use the `grant` command shown in the [README authorization procedure](../README.md#authorize-an-operator), or use authenticated cloud `control-grant`. Request only the needed scopes and a short lifetime. Losing or replacing a PC's grant secret invalidates the signing relationship with the enrolled cloud device; treat re-enrollment as an identity operation, not a config-file copy.

## Understand accounts and files

The installed resources use these identities:

| Resource | Identity or permission |
| --- | --- |
| `LabMinion` service | LocalSystem; automatic startup; SCM restart delays 5, 15, and 60 seconds, reset after 24 hours |
| `LabMinion.SessionHelper` task | Built-in Users group SID `S-1-5-32-545`, limited privileges, any-user logon trigger |
| Program Files installation | SYSTEM/Administrators full control; Users read/execute, not write |
| ProgramData directory | SYSTEM/Administrators full control inherited by private children; Users directory traversal only |
| `config.toml`, `tls-cert.pem`, `helper-token.json` | SYSTEM/Administrators full control; Users read only |
| DPAPI credentials, TLS key, SQLite data, installation manifest | SYSTEM/Administrators only; no inherited student read access |

The helper token contains only a random credential for loopback session IPC. It is deliberately available to interactive Users, unlike LAN grant and cloud credentials. The service rejects that credential on public APIs. Do not broaden the entire data directory ACL recursively to make the helper work.

## Confirm operational readiness

After installation, sign out and sign in as a standard student account. The scheduled helper displays the monitoring notice in that user's interactive session. Acknowledge it there. Do not launch the helper as SYSTEM, enable service interaction with the desktop, or substitute an administrator acknowledgment for the student's session.

The service starts automatically at boot even before anyone signs in. Standard users cannot stop it through the normal Windows service permissions. The helper is a standard-user process, not a tamper-proof component: a student can terminate their own helper. Its task requests restart on failure after one minute, up to three attempts, and the logon trigger starts it on a subsequent sign-in. Don't equate this bounded recovery with uninterrupted screen availability; use health readiness instead.

From the elevated IT console, check the installed service and its TLS health endpoint:

```powershell
Get-Service LabMinion
Get-ScheduledTask -TaskName 'LabMinion.SessionHelper' -TaskPath '\'
& "$env:ProgramFiles\Lab Minion\minion-agent.exe" status `
  --config "$env:ProgramData\LabMinion\config.toml"
```

Confirm the service is running, `session_connected` and `notice_acknowledged` are true for an active user, and authenticated requests use the intended scopes. After a failed installation, inspect the actual error rather than assuming the service exists. The protected ownership manifest remains for cleanup; run the matching uninstaller with the same data directory.

If the helper is unavailable, inspect the task result in Task Scheduler and the user's notice window. The helper starts at sign-in, not merely when an administrator installs the package. Session switching can invalidate the previous helper. Unauthenticated health alone does not authorize or prove screen capture.

## Apply and restore browser policy

Preview a policy without registry writes:

```powershell
& "$env:ProgramFiles\Lab Minion\minion-desktop.exe" policy-plan `
  --file 'D:\ApprovedPolicy.json'
```

Use the authenticated LAN website-policy command with `policy:write` scope to apply a validated versioned policy through the privileged service. The standard-user helper does not receive administrator privileges to write HKLM. Policies affect managed Edge and Chrome only; see the [policy payload reference](API.md#website-policy).

To restore only the application's recorded changes, use an elevated console:

```powershell
& "$env:ProgramFiles\Lab Minion\minion-desktop.exe" policy-remove
```

If an administrator or another management product changed an owned value after application, restoration refuses the conflict instead of overwriting it. Resolve the conflict with your IT policy owner and retry. Don't delete the `HKLM\SOFTWARE\LabMinion\WebsitePolicy` rollback snapshot to hide an error.

## Uninstall and retire a PC

Run the installed `LabMinion-Setup.exe --uninstall` or choose **Uninstall** in
Apps & features. The GUI restores app-owned browser policy, attempts cloud
retirement with the device's own token, stops and removes its service and
session task, removes owned firewall rules and files, and deletes its
Apps & features entry. The uninstaller checks every resource against the
protected ownership manifest.

If cloud retirement is unavailable or rejected, the GUI reports that fact and
continues local removal. The cloud record remains for an authorized
administrator to retire; local removal never claims the server revoked it.
Cloud audit/history records are preserved. Local app data and history are
archived under `ProgramData\\LabMinion-Retired` by default so the normal
`ProgramData\\LabMinion` path is available for a fresh install. Use the
advanced `-RemoveData` switch only when you intend to permanently delete local
data. If the installed setup executable is locked by Windows, removal defers
only that executable and its empty install directory until reboot and reports
that a restart is required.
