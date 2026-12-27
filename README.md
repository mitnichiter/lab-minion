# Lab Minion for Windows

Lab Minion helps college IT staff monitor disclosed, managed lab PCs on Windows 10/11 x64. This repository contains the Rust Windows agent, graphical installer, Supabase backend, and native Android administrator app in `android/`. GitHub Actions builds the APK and Windows setup; see the [client API reference](docs/API.md) for transport and authorization.

This is not remote desktop: it has no remote keyboard/mouse control, secure-desktop capture, hidden installation, or custom anti-removal mechanism. Administrator access remains the recovery and uninstall path.

The target platform is Windows 10/11 x64; validate Windows 10 runtime compatibility on your managed image before rollout. The installed service starts at boot independently of student sign-in. Setup starts the background session helper for an available signed-in session and registers automatic startup at future sign-ins. The helper has no console window, but it displays the monitoring notice; screen viewing and input pause require acknowledgment in the active user's session.

Authorized screen viewing uses a LAN-only H.264 video stream with Android Surface rendering. The target is up to 1920 × 1080 at 60 frames per second (fps), not a guaranteed frame rate. Actual throughput depends on the PC's encoder, display, network, and phone. Lab Minion does not capture or stream audio.

## Build the Android admin APK

GitHub Actions builds and tests the Android admin app on pushes to `main` or
when you run **Android admin APK** from the **Actions** tab. The workflow
requires the repository secret `LABMINION_ADMIN_PROVISIONING_JSON`, containing
the private one-time provisioning JSON with non-empty `base_url`, `public_key`,
and `bootstrap_code` fields. Add it under **Settings → Secrets and variables →
Actions** before running a build. The workflow fails if the secret is missing
or invalid; it does not create fallback credentials.

After a successful run, download the `LabMinion-Admin-APK` artifact from the
workflow run. It contains `LabMinion-Admin.apk`; test reports are a separate artifact.
Install this APK on the dedicated administrator phone for its one-time
bootstrap. The app does not use an administrator login; treat the APK as a
credential, distribute it only to the authorized administrator, and do not
publish or reuse it as a general client build.

The v0.2.0 APK uses a persistent private release-signing key configured through
GitHub Actions secrets. Keep that key for subsequent updates. Replacing the
earlier ephemeral-debug-signed APK requires a one-time uninstall and fresh
provisioning; see [Migrate the Android administrator app](docs/DEPLOYMENT.md#migrate-the-android-administrator-app-to-v02).
The optional **Android UI smoke** workflow runs its emulator entirely on
GitHub and requires a fresh, separate `LABMINION_QA_PROVISIONING_JSON` secret
with the same fields. Never use the administrator phone's bootstrap code for
emulator tests. Revoke the test client and remove its secret after the run.

## Build without deploying

Install the Rust MSVC x64 toolchain and Visual Studio C++ build tools with a Windows SDK. Use 64-bit PowerShell. From the repository root, explicitly build the release binaries:

```powershell
.\scripts\Build-Release.ps1
```

The binaries are `target\x86_64-pc-windows-msvc\release\minion-agent.exe`, `minion-desktop.exe`, and `minion-setup.exe`. The packager appends an integrity-checked payload to the compiled setup launcher and writes the self-contained installer to `dist\LabMinion-Setup.exe`. The workspace uses the static C runtime (`crt-static`), so deployment doesn't require a separate Visual C++ Redistributable installation; development still requires the C++ build tools. Building does not install a service, add startup tasks, open firewall ports, or change browser policy.

To package the already-built binaries without rebuilding or installing, run:

```powershell
.\scripts\Package-Release.ps1
```

The self-contained installer is `dist\LabMinion-Setup.exe`. Use `-Force` only to replace an existing installer. It contains the two agent executables, setup and deployment scripts, public project metadata, and README/API/deployment docs. It does not contain device state or administrator credentials.

## Set up a managed PC

Use the self-contained setup executable on an authorized college-owned
Windows 10/11 x64 PC:

1. Copy `LabMinion-Setup.exe` to the PC and double-click it.
2. Wait for the fixed lab connection check to succeed.
3. Enter the device name and select **Install**. The setup always enables cloud
   monitoring and local-network discovery; it has no account or mode choices.
4. Approve the standard Windows User Account Control (UAC) prompt.

The wizard's **Preview** action is read-only. It checks the configured lab but
does not register a device or change the PC. Run `LabMinion-Setup.exe
--preview` for a preview without UAC. To remove an installed copy, run
`LabMinion-Setup.exe --uninstall`; Windows requires administrator approval.
Apps & features uses the same setup executable for removal. Setup never asks
for an administrator account, service-role key, or personal access token.

The appended payload checksum detects corruption; it does not establish publisher identity. Follow your organization's publisher and SmartScreen policy. Do not bypass security warnings.


For development checks, run the scoped commands you need:

```powershell
cargo check --workspace --target x86_64-pc-windows-msvc
cargo test -p minion-core
cargo test -p minion-agent
cargo test -p minion-desktop
```

These commands are separate from installation. Authenticated cloud administration requires an authorized Supabase account. See the [configured cloud project](docs/DEPLOYMENT.md#configured-cloud-project) and the [client API reference](docs/API.md#cloud-endpoints).

For a finite local integration check, run the safe harness in PowerShell 7:

```powershell
pwsh -File .\scripts\smoke-windows.ps1
```

This finite harness uses a temporary loopback console agent and exact certificate pinning to exercise authorized client behavior. It cleans up its temporary device credentials and stores artifacts under `.artifacts`. It does not install services/tasks, open firewall rules, apply browser policy, or pause input. Run it only in an authorized interactive desktop; it is not an unattended deployment check. Notice acknowledgment, automatic helper startup, and standard-user input pause need a separate approved real-user check.

## Cloud project

The configured backend is `college-lab-monitor` in Mumbai (`ap-south-1`): `https://iwalfddmnedhnkflzsog.supabase.co`. Public connection metadata and the publishable client key are in `supabase/project.json`; neither is an administrator credential. The Windows installer uses its fixed-lab registration-only key and a per-device token. The registration key can't read telemetry or issue controls. Follow the separate scoped checks and interactive-session procedure before relying on cloud reporting.

## Run locally

Use an empty, dedicated data directory. The default bind address is loopback, not the lab network. Run these commands in separate consoles from the repository root:

```powershell
$bin = '.\target\x86_64-pc-windows-msvc\release'
& "$bin\minion-agent.exe" init --data-dir "$PWD\.local\minion" `
  --name 'Development PC' --local-only
& "$bin\minion-agent.exe" run --config "$PWD\.local\minion\config.toml"
```

For this uninstalled development configuration only, start the session helper manually in the signed-in Windows user's console:

```powershell
& '.\target\x86_64-pc-windows-msvc\release\minion-desktop.exe' run `
  --config "$PWD\.local\minion\config.toml"
```

Acknowledge the monitoring notice in that session. The helper runs without a console window; this does not hide the notice. Without a connected, acknowledged helper, the service is not ready for screen viewing or input pause. The service itself runs in session 0 and cannot capture an interactive desktop. Installed PCs start the helper automatically; they don't require this manual development command.

Check health or collect finite real telemetry without installing anything:

```powershell
& '.\target\x86_64-pc-windows-msvc\release\minion-agent.exe' status `
  --config "$PWD\.local\minion\config.toml"
& '.\target\x86_64-pc-windows-msvc\release\minion-agent.exe' sample `
  --count 2 --interval-ms 250
```

Stop the console service with Ctrl+C. Local-only mode does not upload to Supabase. Do not run two service instances against the same data directory.

For visual inspection without restricting input, use these explicit commands:

```powershell
& '.\target\x86_64-pc-windows-msvc\release\minion-desktop.exe' `
  preview-notice --seconds 3
& '.\target\x86_64-pc-windows-msvc\release\minion-desktop.exe' `
  preview-overlay --seconds 3
```

## Deploy a managed PC

For the standard graphical workflow, run the self-contained
`LabMinion-Setup.exe` on the managed PC. It checks the configured lab, asks
only for a device name, and installs with cloud and local-network monitoring
enabled. It doesn't ask the operator to create an account, select a lab, or
choose a monitoring mode.

The PowerShell installer remains available for advanced IT deployment. It
requires the matching release files, the full bundled setup executable, and
fixed project metadata. `-WhatIf` is read-only:

```powershell
.\scripts\Install-LabMinion.ps1 `
  -SourceDirectory 'D:\LabMinionRelease' `
  -DeviceName 'LAB-A-01' `
  -SetupExecutable 'D:\LabMinion-Setup.exe' -WhatIf
```

The installer always binds to `0.0.0.0:48443` and starts mDNS. App-specific
inbound firewall rules permit TCP 48443 and UDP 5353 on Domain, Private, and
Public profiles, restricted to `LocalSubnet`. Public here means the Windows
network profile, not Internet access or a screen relay. Setup doesn't change
the PC's network category or open unrelated applications or ports. It copies
the setup executable into Program Files for Apps & features removal.

The installer protects ProgramData credentials, registers the `LabMinion`
service, and registers a logon task for the built-in Users group. It also
activates the helper for an available signed-in session. Standard student
accounts receive the notice in their own session, including at future
sign-ins. The helper runs with that user's limited privileges, not as SYSTEM
or as the installing administrator. Administrators can inspect and manage the
service and task through normal Windows tools.

## Authorize an operator

TLS and authorization are separate checks:

1. Pair the device's public `tls-cert.pem` with your authorized client through a trusted IT channel. Validate the certificate or its SHA-256 DER fingerprint; don't disable certificate verification or trust a certificate learned only from discovery.
2. Obtain a short-lived, device-specific scoped grant. On an installed PC, run `grant` from an elevated IT console:

   ```powershell
   & "$env:ProgramFiles\Lab Minion\minion-agent.exe" grant `
     --config "$env:ProgramData\LabMinion\config.toml" `
     --actor 'IT_OPERATOR' --scope telemetry:read --scope screen:view --ttl 900
   ```

   Replace `IT_OPERATOR` with the accountable operator identifier. The command writes the bearer JWT to standard output. Treat it as a credential; don't save it in logs or screenshots. Cloud clients instead request a grant from the authenticated Supabase `control-grant` function.
3. Send the grant in the `Authorization: Bearer TOKEN` header over HTTPS/WSS. Never put it in a URL. A telemetry/screen grant does not authorize lock or policy changes.

A public certificate is not a grant. The Users-readable helper token is only a loopback session credential; it does not authorize LAN APIs. Neither a Supabase publishable key nor a Supabase user JWT is a LAN control grant.

## Collection and limitations

Telemetry includes CPU, memory, disk capacity, per-interface transfer rates, uptime, and up to 30 process names with resource use in each latest sample. Separate persisted process-start/process-exit audit events compare the full sampled process inventory using PID and process start time, not just the top 30. An initial `process.inventory` event records the baseline count. With the default two-second sampling, a process that starts and exits entirely between snapshots can be missed; an event is not an automatic misconduct finding. Collection does not include process command lines, passwords, or file contents. CPU/network rates can be unavailable until successive samples exist. Temperature data is not inferred when unavailable.

Screen video is transient and on demand for authenticated foreground viewers after the interactive notice is acknowledged. The v2 stream carries H.264 video, not JPEG screenshots, and has no audio. Its 1080p/60 fps target is not a measured or guaranteed result. After the sign-in notice, authorized views have no per-view prompt or active-view indicator. A locked workstation, sign-in screen, disconnected session, or secure desktop can make capture unavailable. Health exposes `session_connected` and `notice_acknowledged`; confirm both before viewing. Only one helper session is active at a time; this is not a multi-session RDS monitoring solution.

Input pause uses a disclosed timed overlay and keyboard/mouse hooks in the standard user's interactive session; it doesn't require the privileged Windows `BlockInput` API or automatic elevation. A pause lasts 1–300 seconds. Ctrl+Alt+Delete and administrator recovery remain available. Release, timeout, disconnection, secure-desktop changes, or helper shutdown remove the restriction. An overlay or queued receipt alone isn't proof that the pause was applied.

For each pause or release, Android sends LAN and cloud requests concurrently with one shared command ID. The PC applies that identity at most once, including after a restart; duplicate delivery doesn't extend a pause. LAN-only or cloud-only delivery can succeed, but a queued cloud receipt isn't an applied result. Inspect the terminal command receipt rather than assuming both routes succeeded.

Website blocking uses machine-managed Microsoft Edge and Google Chrome URLBlocklist/URLAllowlist policy. It is not a network firewall or DNS filter; Firefox, other browsers, VPNs, and non-browser traffic are not covered. Only the documented URL filter subset is accepted. Existing conflicting IT policy causes an error rather than silent replacement. Browser policy refresh or restart can be required before enforcement.

Local history is a bounded SQLite queue, not unlimited archival storage. The configured spool byte limit budgets queued JSON payloads: 75% for history and 25% for audit, with audit also limited to 10,000 rows and the configured maximum age. SQLite pages, indexes, and temporary DELETE-journal overhead are additional; the payload budget is not an exact filesystem-size cap. Upload failure leaves data queued within these limits; health exposes `dropped_history` and `dropped_audit`. Health status `enrolled` means cloud configuration exists, not that the latest upstream request succeeded. A missed cloud check-in indicates unavailable reporting, not proof that a PC is powered off.

## Uninstall

Run the installed setup executable with `--uninstall`, or use its entry in
Windows Apps & features. The GUI restores app-owned browser changes, retires
the cloud device when the network is available, and removes the owned service,
task, firewall rules, files, and uninstall entry. It archives protected local
data by default and preserves cloud history. If cloud retirement cannot be
confirmed, local removal continues with a warning and the cloud record remains
for administrator retirement. An explicitly requested `-RemoveData` option in
the advanced PowerShell uninstaller permanently deletes local data.
