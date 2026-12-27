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
Installation binds to `0.0.0.0:48443` and starts mDNS. App-specific inbound
firewall rules permit TCP 48443 and UDP 5353 on Domain, Private, and Public
profiles, restricted to `LocalSubnet`. Setup doesn't change the PC's network
category or open ports for unrelated applications. Public is a Windows
network profile, not Internet screen access or a relay. The phone must be on
the same reachable lab network; cloud telemetry/control doesn't relay video.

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
| `LabMinion.SessionHelper` task | Built-in Users group SID `S-1-5-32-545`, limited privileges, any-user logon trigger; setup also activates the helper for an available signed-in session |
| Program Files installation | SYSTEM/Administrators full control; Users read/execute, not write |
| ProgramData directory | SYSTEM/Administrators full control inherited by private children; Users directory traversal only |
| `config.toml`, `tls-cert.pem`, `helper-token.json` | SYSTEM/Administrators full control; Users read only |
| DPAPI credentials, TLS key, SQLite data, installation manifest | SYSTEM/Administrators only; no inherited student read access |

The helper token contains only a random credential for loopback session IPC. It is deliberately available to interactive Users, unlike LAN grant and cloud credentials. The service rejects that credential on public APIs. Do not broaden the entire data directory ACL recursively to make the helper work.

## Confirm operational readiness

Setup starts the helper for an available signed-in interactive session and
registers automatic startup at future sign-ins. You don't need to open a
terminal or manually start it on an installed PC. The helper runs without a
console window; the monitoring notice remains visible and must be acknowledged
in that user's session. Don't launch it as SYSTEM, enable service interaction
with the desktop, or substitute an administrator acknowledgment for a
student's session.

Confirm the notice and readiness in the active standard student account,
then confirm automatic startup at its next sign-in. The service starts at
boot before anyone signs in. Standard users cannot stop it through normal
Windows service permissions. The helper is a standard-user process, not a
tamper-proof component: a student can terminate their own helper. Its task
requests bounded restart after failure, and the logon trigger starts it at
subsequent sign-ins. Use health readiness rather than assuming uninterrupted
screen availability. Administrators retain normal control of the service,
scheduled task, and uninstaller.

From the elevated IT console, check the installed service and its TLS health endpoint:

```powershell
Get-Service LabMinion
Get-ScheduledTask -TaskName 'LabMinion.SessionHelper' -TaskPath '\'
& "$env:ProgramFiles\Lab Minion\minion-agent.exe" status `
  --config "$env:ProgramData\LabMinion\config.toml"
```

Confirm the service is running, `session_connected` and `notice_acknowledged` are true for an active user, and authenticated requests use the intended scopes. After a failed installation, inspect the actual error rather than assuming the service exists. The protected ownership manifest remains for cleanup; run the matching uninstaller with the same data directory.

If the helper is unavailable, inspect the task result in Task Scheduler and
the active user's notice window. No signed-in user means no interactive
helper. Session switching can invalidate the previous helper. Don't treat a
console window's absence as a failure or launch a second helper to bypass
notice acknowledgment. Unauthenticated health alone doesn't authorize or
prove screen capture.

For helper startup or runtime failures, inspect
`%LOCALAPPDATA%\LabMinion\diagnostics\helper.log` in the affected user's
profile. Diagnostics are bounded and rotate one previous 64 KiB log. The
helper's lack of a console window doesn't remove the monitoring notice or
administrator access to diagnostics.

## Verify screen viewing and input pause

Use the authorized administrator phone on the same reachable lab network.
Open the PC's viewer only after its helper is connected and the notice is
acknowledged. The v2 H.264 stream decodes to an Android Surface and has no
audio. Its target is up to 1920 × 1080 at 60 fps, not a guaranteed result.
Evaluate actual frame rate and encoder mode on your managed PC/phone
combination; display resolution, encoder availability, network conditions,
and phone decoding affect throughput. There is no JPEG fallback or Internet
video relay. Leaving the viewer or losing authorization stops viewing.

During an approved supervised check, request a short input pause and inspect
the terminal receipt. The standard-user helper uses a visible timed overlay
and keyboard/mouse hooks, not privileged `BlockInput`; don't elevate the
student helper to work around the earlier `BlockInput` OS error. A queued
receipt or overlay alone isn't proof of application. Test release and timeout
with an administrator present. Pauses are limited to 1–300 seconds and release
on disconnection, secure-desktop switch, or helper shutdown. Ctrl+Alt+Delete
and administrator recovery remain available.

Android sends each pause/release over LAN and cloud concurrently with the
same command ID. A single reachable route can deliver the action. Exact
duplicates, including a later cloud arrival or replay after restart, return
the recorded result without extending a pause. Distinguish `queued` from
terminal `applied`, `failed`, or `expired` results. Don't repeat an uncertain
action with a different ID to simulate a retry; check its existing receipt.

For a finite encoder check without saving desktop contents, run the
authorized QA benchmark in the signed-in user's session:

```powershell
& "$env:ProgramFiles\Lab Minion\minion-desktop.exe" video-benchmark `
  --report 'NEW_JSON_PATH'
```

Replace `NEW_JSON_PATH` with a new JSON report path. The benchmark uses its own
generated-motion window for one second and reports actual dimensions, frame
rate, latency, and encoder mode. It doesn't stream audio or save screen
contents. A benchmark result isn't a guarantee of end-to-end LAN performance.

To check real standard-user hook application and automatic release, run this
only during an approved supervised check:

```powershell
& "$env:ProgramFiles\Lab Minion\minion-desktop.exe" input-smoke `
  --seconds 1 --report 'NEW_JSON_PATH'
```

Use a different new JSON report path. This command performs a real visible
one-second input pause, not an overlay preview; `--seconds` accepts only `1`
or `2`. Confirm `applied` and `released` in the report, and inspect
`input_method` and `elapsed_ms`. Keep an administrator present and preserve
the normal secure-attention recovery path.

## Migrate the Android administrator app to v0.2

The v0.2 administrator APK uses a persistent private release-signing key.
Earlier APKs used an ephemeral debug key, so Android may reject an in-place
update because the certificates differ. Keep the release key and its
passwords in protected GitHub Actions secrets for subsequent updates; don't
commit them or generate a replacement key for each build.

Before replacing the app, arrange fresh, separate one-use provisioning for
the administrator phone and any hosted QA run. Use the existing
`LABMINION_ADMIN_PROVISIONING_JSON` and `LABMINION_QA_PROVISIONING_JSON`
secrets with nonempty `base_url`, `public_key`, and `bootstrap_code` fields.
Obtain these values from the authorized provisioning process; don't reuse a
consumed bootstrap code or the administrator phone's code for QA.

Configure the stable signer through these repository secrets before building:

| Secret | Value |
| --- | --- |
| `LABMINION_ANDROID_KEYSTORE_BASE64` | Base64-encoded private release keystore |
| `LABMINION_ANDROID_STORE_PASSWORD` | Keystore password |
| `LABMINION_ANDROID_KEY_ALIAS` | Signing-key alias |
| `LABMINION_ANDROID_KEY_PASSWORD` | Signing-key password |

Both hosted debug/QA and release builds use this same stable private signer.
Version `0.2.0` uses Android version code `2`. Keep the key and passwords
private and retain a protected backup; replacing the key breaks normal
in-place updates.

1. Download the v0.2 APK from the authorized **Android admin APK** workflow's
   `LabMinion-Admin-APK` artifact.
2. Uninstall the earlier ephemeral-debug-signed administrator app from the
   dedicated phone. Its signing certificate differs from the stable v0.2
   certificate. Uninstalling deletes the local administrator token;
   backup/restore isn't a recovery method.
3. Install the privately delivered v0.2 APK containing the phone's fresh
   one-use provisioning.
4. Open the app on the authorized phone and confirm bootstrap succeeds and
   the expected lab snapshot loads.
5. Retire the superseded administrator client through the authorized backend
   process, and revoke hosted QA clients after their runs.

Changing Android signing doesn't change managed-PC identity or delete cloud
history. Use matching Windows and Android releases for v2 video; an older
agent doesn't provide the v2 stream. Keep the stable signing key for later
in-place Android updates. Returning to a differently signed APK also requires
uninstall and fresh provisioning; an old consumed bootstrap isn't a rollback
credential.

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
