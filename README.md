# Lab Minion

Lab Minion is a disclosed lab-management system for authorized college IT staff managing college-owned Windows 10/11 x64 PCs. This README explains how to obtain the Windows installer and Android administrator app, deploy a managed PC, understand the trust boundaries, and build the components. The repository contains a Rust Windows service and interactive-session helper, a graphical installer, a Supabase backend, and a native Kotlin/Jetpack Compose Android app.

The system provides resource telemetry, sampled application activity, on-demand LAN screen viewing, timed input pause/release, managed-browser website policy, and lab maintenance records. **Screen viewing is not remote desktop control.** There is no remote keyboard/mouse injection, audio capture, Internet video relay, secure-desktop capture, hidden installation, or custom anti-removal mechanism.

Use Lab Minion only under an approved monitoring, access, and retention policy. The sign-in notice discloses that authorized staff can view the screen without a separate prompt or active-view indicator. Notice acknowledgment confirms that the notice was read; it isn't an optional consent flow. Windows administrator access remains the recovery and uninstall path.

## Downloads and release compatibility

This repository and its releases are private. Sign in to GitHub with an account that has repository access, then open the [latest release](https://github.com/mitnichiter/lab-minion/releases/latest) from any authorized device. The [v0.2.1 release](https://github.com/mitnichiter/lab-minion/releases/tag/v0.2.1) contains the pinned Windows/Android combination:

| Component | Version in release v0.2.1 | Download |
| --- | --- | --- |
| Windows graphical installer | v0.2, unchanged in this release | [LabMinion-Setup-v0.2.exe](https://github.com/mitnichiter/lab-minion/releases/download/v0.2.1/LabMinion-Setup-v0.2.exe) |
| Android administrator app | v0.2.1, Android version code 3 | [LabMinion-Admin-v0.2.1.apk](https://github.com/mitnichiter/lab-minion/releases/download/v0.2.1/LabMinion-Admin-v0.2.1.apk) |

Compare downloaded binaries against [SHA256SUMS.txt](https://github.com/mitnichiter/lab-minion/releases/download/v0.2.1/SHA256SUMS.txt) before deployment.

The Windows installer contains the agent/helper and fixed-lab connection metadata, including registration-only authority. Any recipient can technically enroll a PC into that configured lab while the key remains active, subject to backend limits; this doesn't grant telemetry reads or control of other PCs. Share it only through your authorized IT channel. It isn't a generic multi-tenant installer or an administrator client.

The Android app has no login screen. The release APK is for the dedicated authorized administrator's installation and updates, not general distribution. Its one-use provisioning has already been claimed by that installation; a consumed bootstrap can't authorize another installation. Updating the existing phone with the same signer preserves its credentials. A fresh phone needs **separate private one-use provisioning** from the lab's authorized backend operator. Keep the APK restricted to the authorized administrator; see [Administrator provisioning](#administrator-provisioning) and [Update an existing deployment](#update-an-existing-deployment).

The installer payload checksum detects corruption; it does not establish publisher identity. Follow your organization's publisher, APK installation, and Windows SmartScreen policies. Don't bypass security warnings.

## Set up a managed PC

Before you begin, prepare an approved disclosure policy, Windows administrator approval, a unique device name, and access to the configured lab backend. Validate Windows 10 runtime compatibility on your managed image before rollout. For Android LAN viewing, the phone and PC must share a reachable lab network; Wi-Fi client isolation or VLAN boundaries can prevent direct access.

1. Copy the Windows setup download to the authorized PC and run it.
2. Wait for the fixed lab connection check to succeed.
3. Enter the device name and select **Install**. Setup always enables cloud monitoring and LAN discovery; it has no account, lab, or operating-mode choices.
4. Approve the standard Windows User Account Control (UAC) prompt.
5. In the active standard user's session, acknowledge the monitoring notice.
6. Confirm the service and session readiness using the [readiness procedure](#confirm-operational-readiness).

The wizard's **Preview** action is read-only: it checks the configured lab without registering a device or changing the PC. Run the setup executable with `--preview` for a preview without UAC. The installed copy is named `LabMinion-Setup.exe`; its `--uninstall` action and Windows Apps & features provide administrator-approved removal. Setup never asks for an administrator account for the backend, a service-role key, or a personal access token.

For deployment identities, trust pairing, and supervised real-user checks, see the [deployment guide](docs/DEPLOYMENT.md).

### Installed resources and permissions

Setup separates machine management from the signed-in desktop. It installs these resources:

| Resource | Behavior and ownership |
| --- | --- |
| `LabMinion` Windows service | Runs as LocalSystem in session 0; automatic startup at boot, independent of student sign-in. Service recovery uses 5-, 15-, and 60-second restart delays. |
| `LabMinion.SessionHelper` scheduled task | Any-user logon trigger for built-in Users (`S-1-5-32-545`), limited privileges. Setup also starts the helper for an available signed-in session. |
| `%ProgramFiles%\Lab Minion` | Executables, deployment helpers, and the full setup executable for removal. SYSTEM/Administrators can write; Users can read/execute. |
| `%ProgramData%\LabMinion` | Protected configuration, device identity, credentials, SQLite state, and ownership manifest. Users have directory traversal and read access only to the required public/helper files. |
| `LabMinion.TlsLan` firewall rule | Agent-specific inbound TCP 48443, Domain/Private/Public profiles, remote address `LocalSubnet`. |
| `LabMinion.Mdns` firewall rule | Agent-specific inbound UDP 5353 with the same profiles and local-subnet restriction. |

The installed agent binds to `0.0.0.0:48443` and advertises through multicast DNS (mDNS). **Public** is a Windows network profile, not Internet permission or a video relay. Setup doesn't change the network category or open unrelated applications or ports.

`config.toml`, `tls-cert.pem`, and `helper-token.json` are Users-readable. The helper token authenticates only loopback session communication; it never authorizes LAN APIs. TLS private keys, Windows Data Protection API (DPAPI)-protected secrets, SQLite data, and the installation manifest remain restricted to SYSTEM/Administrators. Don't broaden the data directory's permissions recursively.

### Advanced deployment

The PowerShell installer requires matching loose release files, the bundled setup executable, and fixed project metadata. Use an approved 64-bit Windows PowerShell 5.1 or PowerShell 7 console. To preview the operation without changes, run:

```powershell
.\scripts\Install-LabMinion.ps1 `
  -SourceDirectory 'D:\LabMinionRelease' `
  -DeviceName 'LAB-A-01' `
  -SetupExecutable 'D:\LabMinion-Setup.exe' -WhatIf
```

Remove `-WhatIf` only on the intended managed PC. The installer checks the backend, registers the device, and starts the service only after registration succeeds. It records ownership before creating managed resources and refuses conflicting existing installations. Don't use a fresh install as an in-place upgrade.

## Architecture and source map

The architecture has four execution/security boundaries. The diagram shows connections, not permission inheritance:

```mermaid
flowchart LR
  subgraph PC["Managed Windows PC"]
    subgraph Machine["Machine boundary - LocalSystem / session 0"]
      Setup["Graphical setup + deployment scripts"]
      Agent["minion-agent service\nTLS LAN API + collector + sync"]
      State["Protected ProgramData\nSQLite + DPAPI secrets + TLS identity"]
      Policy["HKLM managed Edge/Chrome policy"]
      Setup --> Agent
      Agent <--> State
      Agent --> Policy
    end
    subgraph Session["Interactive boundary - standard signed-in user"]
      Helper["minion-desktop helper\nNotice + hooks + H.264 capture"]
      Desktop["Active default desktop"]
      Helper <--> Desktop
    end
    Agent <-->|"Loopback authenticated session IPC"| Helper
  end
  subgraph Backend["Cloud boundary - Supabase"]
    Edge["Edge Functions\nDevice / admin / Auth adapters"]
    DB["PostgreSQL\nRLS + RPCs + private credentials"]
    Edge <--> DB
  end
  subgraph Phone["Administrator phone boundary"]
    App["Kotlin + Compose UI\nKeystore-backed identity"]
    Decoder["MediaCodec + Surface"]
    App --> Decoder
  end
  Agent <-->|"Outbound HTTPS ingest + device-sync"| Edge
  App <-->|"HTTPS admin API + scoped grants"| Edge
  App <-->|"Pinned HTTPS / WSS over LAN\nTelemetry, commands, H.264"| Agent
```

The service cannot capture the student's desktop from session 0. The limited-privilege helper owns the notice, video capture, and input hooks in the active session. The cloud stores telemetry and coordinates authorized commands; it doesn't relay screen video. The phone receives a scoped LAN grant rather than the PC's signing secret.

The main source responsibilities are:

| Component or path | Responsibility |
| --- | --- |
| [`crates/minion-core/src`](crates/minion-core/src) | Shared contracts and validation: `models.rs` for telemetry/commands/audit, `config.rs` for settings/notice, `history.rs` for aggregation, `grant.rs` for scoped JWTs, `policy.rs` for browser filters, and `screen.rs` for v2 video framing and recovery gates. |
| [`crates/minion-agent/src`](crates/minion-agent/src) | `main.rs` CLI, `service.rs` Windows service integration, `runtime.rs` sampling/upload lifecycle and discovery, `collector.rs` metrics/process observations, `server.rs` LAN APIs/session coordination, `spool.rs` durable queues/replay receipts, `cloud.rs` ingestion, `sync.rs` audit/commands/desired policy, and `secrets.rs` identity/TLS/DPAPI/ACL handling. |
| [`crates/minion-desktop/src`](crates/minion-desktop/src) | `main.rs` session-helper lifecycle and diagnostics, `native.rs` notice/overlay/hooks/DPAPI, `registry.rs` transactional browser-policy ownership, and `video*.rs` capture, conversion, encoding, transport, and finite benchmark. The agent also uses this crate's privileged policy operations. |
| [`crates/minion-setup/src/main.rs`](crates/minion-setup/src/main.rs) | Native no-console setup launcher: validates/extracts the allowlisted appended payload, handles elevation, and starts the graphical PowerShell workflow. |
| [`scripts`](scripts) | Release build/package, graphical setup model/worker, installation/removal/ownership, hosted prerequisites, and scoped QA entry points. `Deployment.Common.ps1` centralizes Windows resource checks. |
| [`android/app/src/main/java/dev/labminion/admin`](android/app/src/main/java/dev/labminion/admin) | `core/` models/contracts; `data/` cloud access, encrypted credential storage, discovery, pinned LAN sessions, and dual-route control; `video/` packet/SPS validation, bounded stream state, and Surface decoding; `ui/` Compose screens and viewer lifecycle. |
| [`supabase/migrations`](supabase/migrations) | PostgreSQL schema, lab membership/RLS, private credentials, registration, administrator clients, durable command identity, and retention functions. Apply migrations in filename order for an authorized deployment. |
| [`supabase/functions`](supabase/functions) | Deno Edge Function adapters for setup/enrollment, device ingestion/sync/retirement, grants, and Android administration; shared validation and credential handling live in `_shared/`. |

## Telemetry, storage, and delivery

The collector uses Windows system metrics to sample CPU, memory, disk capacity, interface transfer rates, uptime, and process resource use. The latest sample contains at most 30 ranked process names with PID, CPU, and memory—not command lines, passwords, or file contents. Temperature capability is false rather than inferred from unavailable sensors.

Process activity is a separate audit stream. The collector compares the full sampled process inventory using PID plus process start time, records an initial `process.inventory` baseline count, and emits `process.started`/`process.exited` observations. A process that starts and exits entirely between snapshots can be missed. An observation isn't an automatic misconduct finding.

Default timing and queue settings come from `crates/minion-core/src/config.rs`:

| Setting | Default | Meaning |
| --- | --- | --- |
| Sampling | 2 seconds | Updates latest metrics and sampled process observations. Initial CPU/interface rates can be unavailable until successive samples exist. |
| History bucket | 60 seconds | Aggregates resource samples into minute-scale history. |
| Cloud upload/sync baseline | 15 seconds | Sends latest/history ingestion and audit/command synchronization concurrently. This isn't an instantaneous cloud-control transport. |
| Local payload budget | 50 MiB | Splits queued JSON payloads 75% history / 25% audit. |
| Local maximum age | 24 hours | Prunes retained local history/audit; audit also has a 10,000-row limit. |

`spool.sqlite` stores the latest sample, bounded history/audit queues, command receipts/replay identities, and policy versions. The payload budget isn't an exact file-size cap: SQLite pages, indexes, command state, and temporary DELETE-journal overhead are additional. Queue eviction increments `dropped_history` or `dropped_audit`; this isn't unlimited archival storage.

An upload failure leaves unacknowledged data queued within those bounds. The worker doubles its retry delay up to a 300-second base plus zero–four seconds of jitter and resets to the baseline after both ingestion and synchronization succeed. Authorization/retirement responses can invalidate device authority rather than treating credential rejection as a successful connection.

Telemetry uses schema version 1. `(device_id, boot_id, sequence)` identifies ordered samples within a boot; sequence alone doesn't order different boots. Cloud `observed_at` is the device timestamp, while `received_at` is the server timestamp. Ingestion deduplicates history and rejects stale/invalid live-state advancement; an old retransmitted sample isn't proof of present liveness.

Cloud minute history has seven-day retention and hourly aggregates have 30-day retention when the deployed maintenance job runs. Verify scheduling in your database rather than assuming an optional scheduler extension exists. A `missed_checkin` alert means reporting is unavailable, not proof that the PC is powered off. Health status `enrolled` means cloud configuration exists, not that the latest upstream request succeeded.

## LAN trust and authorization

LAN APIs use HTTPS and WebSockets use WSS on port 48443. Discovery helps find an address; it doesn't establish identity or authorization. There are three independent credentials:

1. **TLS identity:** the PC generates a self-signed certificate. Pair its public `tls-cert.pem` or SHA-256 DER fingerprint through a trusted IT channel. Android's authorized cloud snapshot supplies the registered public certificate.
2. **LAN authorization:** a short-lived, device-specific HS256 JSON Web Token (JWT) grants named scopes. The service checks issuer `lab-minion`, device UUID audience, accountable actor subject, expiry, and scopes.
3. **Helper authentication:** the Users-readable helper token works only on loopback session interfaces. It isn't a LAN grant, a cloud credential, or administrator authority.

Android uses the stable certificate hostname `DEVICE_UUID.labminion.local`. Its bounded custom DNS resolver maps that canonical name to discovered addresses; normal hostname verification still checks the certificate's subject alternative name. The client also requires the exact registered leaf certificate, validates its validity period, disables proxies and redirects for these device endpoints, and doesn't trust a new certificate learned only from mDNS. A changed DHCP address doesn't justify disabling TLS verification.

### Authorize an operator

For an installed PC, use an elevated IT console to issue only the required scopes:

```powershell
& "$env:ProgramFiles\Lab Minion\minion-agent.exe" grant `
  --config "$env:ProgramData\LabMinion\config.toml" `
  --actor 'IT_OPERATOR' --scope telemetry:read --scope screen:view `
  --ttl 900
```

Replace `IT_OPERATOR` with the accountable operator identifier. The command writes a bearer JWT to standard output; don't save it in logs or screenshots. Cloud clients instead obtain grants through authenticated `control-grant` or the dedicated administrator API.

Send a grant in the `Authorization: Bearer TOKEN` HTTP or WebSocket upgrade header, never a URL. Replace `TOKEN` with the issued grant. Scopes are `telemetry:read`, `screen:view`, `session:lock`, `policy:write`, and `audit:read`; a telemetry/viewing grant doesn't authorize input pause or policy writes. Grant lifetime is at most 3,600 seconds, and long-lived streams close on expiry.

Only `/health` is unauthenticated. A public certificate, Supabase publishable key, or Supabase user access token is not a LAN control grant. Never distribute `tls-key.pem`, `lan-secret.dpapi`, `device-token.dpapi`, or the server service-role key to the phone. Local LAN verification is offline, so don't assume cloud revocation instantly invalidates every previously issued grant; use short lifetimes and the documented retirement behavior.

For certificate fingerprint commands, see [Pair TLS and issue grants](docs/DEPLOYMENT.md#pair-tls-and-issue-grants). For exact routes, scope/error behavior, and message schemas, see the [client API reference](docs/API.md).

## Session readiness, screen viewing, and input pause

The helper runs without a console window but displays the monitoring notice. A connected, acknowledged helper in the active default desktop is required for screen viewing and input pause. The service remains useful for machine telemetry before sign-in; service health alone doesn't prove interactive readiness.

Only one helper session is active at a time. A locked workstation, sign-in screen, disconnected/switched session, or secure desktop can make capture unavailable. This isn't a multi-session Remote Desktop Services monitoring solution. The helper is a standard-user process that a student can terminate, not a tamper-proof component; the task provides bounded failure restart and future logon startup.

### H.264 video pipeline

An authorized foreground viewer connects to `/v2/screen`. The pipeline is:

1. The acknowledged helper captures the active display using Windows Graphics Capture (WGC) into Direct3D 11 (D3D11) BGRA textures. Full-display startup can fall back to DXGI Desktop Duplication if WGC initialization fails.
2. A D3D11 video processor scales/rotates and converts BGRA to NV12 on the GPU with BT.709 color handling.
3. Media Foundation negotiates a low-latency H.264 encoder. D3D11-aware hardware encoding is preferred; a usable built-in software encoder is the fallback. The software path can require a CPU buffer copy, so the pipeline isn't an unconditional zero-copy guarantee.
4. The helper normalizes encoded output to Annex-B access units. The service relays bounded video packets over authenticated WSS on the LAN.
5. Android validates framing and H.264 configuration, then decodes with `MediaCodec` directly to a `Surface`. Decoded bitmaps don't pass through Compose.

The v2 target is up to **1920 × 1080 at 60 fps and 6 Mbps**, not a measured or guaranteed frame rate. Each binary message has an `LMV2` 32-byte big-endian header and one complete Annex-B access unit of at most 2 MiB. Text messages carry readiness/errors rather than decoder input.

Queues are bounded to avoid accumulating seconds of delay. After a sequence gap, overflow, or decoder reset, the receiver waits for a self-contained SPS/PPS plus IDR keyframe and can request a rate-limited recovery keyframe. Slow/stalled connections close. Leaving the viewer or losing authorization/readiness releases playback resources.

There is no v1 JPEG fallback, audio track, saved screen-recording archive, Internet video relay, or remote input injection. Actual performance depends on the managed image's display/capture drivers, encoder availability, PC load, LAN, and phone decoder. Validate the PC/phone combination before rollout; unit or hosted emulator results don't establish physical-phone end-to-end performance.

### Timed input pause and dual delivery

Input pause uses a visible timed overlay and low-level keyboard/mouse hooks in the standard user's session, not privileged `BlockInput` or automatic elevation. A pause lasts 1–300 seconds. Ctrl+Alt+Delete and administrator recovery remain available. Release, timeout, disconnection, secure-desktop changes, or helper shutdown remove the restriction.

For one explicit pause or release, Android generates one command UUID and sends LAN and cloud requests concurrently with that same ID. These are redundant delivery routes, not two separate actions:

- The PC durably claims the command identity across both routes. Exact retries return the recorded result, including after restart; they don't reapply or extend a pause.
- Reusing an ID with different device, actor, action, or payload is a conflict. A different explicit action, including release, needs a different ID.
- Cloud queue acceptance and LAN HTTP success aren't proof of application. Inspect `queued`, `applied`, `failed`, or `expired` in the receipt. `applied` requires actual helper overlay/hook readiness, not an overlay alone.
- A real terminal PC result takes precedence over a merely queued or expired cloud delivery. One reachable route can succeed; that doesn't mean both routes succeeded.
- Device-sync schema version 2 reconciles late/expired cloud delivery with durable PC results. It doesn't execute an unseen expired command or turn an uncertain restart outcome into a fresh pause.

The direct LAN command's 60-second delivery lifetime is separate from the requested pause duration. Cloud polling/retry delay also affects delivery. Check the existing command receipt before retrying; don't create a different ID to simulate delivery retry. See [Input pause and release](docs/API.md#input-pause-and-release) for payloads and receipt polling.

## Managed-browser policy

Website restrictions use machine-managed Microsoft Edge and Google Chrome `URLBlocklist`/`URLAllowlist` registry policy. They aren't a DNS filter or network firewall: Firefox, other browsers, VPNs, and non-browser traffic aren't covered. Browser policy refresh or restart can be required.

The accepted Chromium filter subset includes a whole-rule `*`, a host including subdomains, a leading-dot exact host, or an HTTP(S) host with an optional literal path prefix. Partial-host/path wildcards, explicit ports, credentials, query strings, fragments, whitespace, non-HTTP(S) schemes, and IPv6 filter authorities aren't accepted. See the [website-policy reference](docs/API.md#website-policy) for validation and list limits.

The privileged service applies validated versioned policies; the student helper doesn't receive HKLM write access. Registry transactions update all four managed lists and the ownership/version snapshot atomically. Existing nonempty institution-managed lists aren't silently adopted or overwritten. Updates/restoration fail on ownership conflicts rather than clobbering another administrator's changes.

To preview a policy without registry writes, run:

```powershell
& "$env:ProgramFiles\Lab Minion\minion-desktop.exe" policy-plan `
  --file 'D:\ApprovedPolicy.json'
```

Use the authenticated website-policy API with `policy:write` to apply it. A saved cloud desired policy isn't proof of Windows enforcement. Inspect application results and increment versions for updates.

To remove only app-owned policy values from an elevated console, run:

```powershell
& "$env:ProgramFiles\Lab Minion\minion-desktop.exe" policy-remove
```

Restoration preserves a version tombstone and refuses modified-value conflicts. Resolve those conflicts with the IT policy owner; don't delete `HKLM\SOFTWARE\LabMinion\WebsitePolicy` to hide an error.

## Backend and administrator provisioning

The bundled deployment targets `college-lab-monitor` in Mumbai (`ap-south-1`). Connection metadata is in `supabase/project.json`. The project URL and publishable client key identify the backend; they don't confer administrator privileges. The installer also contains an extractable **registration-only key**, which authorizes device registration into that fixed lab but cannot read telemetry or issue controls. Any installer recipient can technically use that registration capability, so repository/download access is part of the deployment's distribution boundary.

The backend limits new registrations to 30 per minute per registration key and caps the lab at 256 active devices. Keep those limits enabled, but don't treat them as a substitute for controlled distribution. Only enroll approved college-owned PCs. For a separate deployment, use your own authorized project and reviewed metadata. The migrations include deployment-specific lab/administrator seed data; this isn't an anonymous shared backend or a generic multi-tenant installer.

### Data and API boundaries

PostgreSQL Row Level Security (RLS) restricts authenticated table access by lab membership. Application data includes computers, latest metrics, minute/hourly history, command receipts, desired browser policies, audit events, alerts, faults/repairs, and maintenance. Private credential tables aren't exposed to clients. Server-verified lab/actor checks and RPCs control mutations rather than allowing arbitrary direct command-row writes.

The Edge Functions divide callers into these groups:

| Caller | Functions | Authority |
| --- | --- | --- |
| Fixed-lab Windows setup | `setup-health`, `register-device` | Registration-only bearer; backend checks lab/key state and registration bounds. Returns an independent per-device token. |
| Managed Windows device | `ingest`, `device-sync`, `device-retire` | Its own device bearer; backend derives device/lab ownership. Sends telemetry/audit/results, receives desired policy/commands, or retires itself. |
| Dedicated Android administrator | `admin-bootstrap`, `admin-api` | One-use private bootstrap followed by an independent revocable admin-client bearer bound to a lab and accountable administrator. |
| Supabase Auth integration | `control-grant`, authorized RPCs | Lab roles govern grants, command/policy changes, and administration. Legacy enrollment routes remain separate from fixed setup. |

For authenticated integrations, `minion_create_lab`, `minion_queue_command`, `minion_set_website_policy`, and `minion_revoke_device` enforce their documented role checks. Dedicated admin actions cover snapshot/history, scoped grants, command/status, browser policy, retirement, alert acknowledgment, fault handling, and maintenance. The backend rejects cross-lab identifiers and records administration events. Device-uploaded audit records use device attribution rather than trusting a device-supplied user identity.

Deploy SQL migrations and Edge Functions with approved Supabase tooling. Configure `SUPABASE_URL` and server-only `SUPABASE_SERVICE_ROLE_KEY` for the functions. Never put the service-role key in Windows configuration, an installer, an Android APK, or source control. The [cloud API reference](docs/API.md#cloud-endpoints) defines request shapes, RLS/RPC roles, size limits, and synchronization semantics.

### Administrator provisioning

Provisioning is a controlled backend operation, separate from GitHub access or downloading the private APK:

1. Have the authorized backend operator establish the intended lab administrator membership and create an independent, expiring one-use bootstrap through the server-only provisioning operation (`minion_create_admin_bootstrap`). Don't reuse installer or device credentials as administrator credentials.
2. Privately supply provisioning JSON with nonempty `base_url`, `public_key`, and `bootstrap_code` fields to the authorized build process.
3. Deliver that provisioned build only to the dedicated administrator phone and open it to claim the bootstrap.
4. Confirm that the expected lab snapshot loads, and revoke superseded administrator clients through the authorized backend process (`minion_revoke_admin_client`).

On first launch, `/admin-bootstrap` binds the claim to a persisted installation instance and independent recovery proof. A second installation can't claim a consumed code. Response-loss recovery requires that same persisted instance and proof; copying a consumed APK isn't account recovery.

Android encrypts the admin token, recovery identity, and cached grants using an Android Keystore-backed AES-GCM key. App-data backup is disabled. The app can retain a private last-snapshot cache for display, but cached state isn't evidence of fresh connectivity or successful control. Clearing app data or uninstalling deletes the authorization state; arrange fresh private provisioning before doing either.

For hosted builds, `LABMINION_ADMIN_PROVISIONING_JSON` supplies the private JSON. An optional hosted UI check uses a **different fresh** `LABMINION_QA_PROVISIONING_JSON`; never consume the administrator phone's code in an emulator. Revoke QA clients after use and remove their provisioning secret. Do not copy provisioning contents or bearer tokens into issues, screenshots, logs, or release notes.

## Build and check the components

Building is separate from installation. Choose the scoped checks relevant to your change; commands in this section don't constitute a claim that a particular phone, network, or managed Windows image has passed deployment validation.

### Windows Rust build

Install the stable Rust MSVC x64 toolchain, Visual Studio C++ build tools, and a Windows SDK. Use 64-bit PowerShell on Windows. The workspace defaults to `x86_64-pc-windows-msvc` and static C runtime linking through `.cargo/config.toml`, so deployed executables don't require a separate Visual C++ Redistributable; development still needs the C++ tools.

From the repository root, build the release executables:

```powershell
.\scripts\Build-Release.ps1
```

The output directory is `target\x86_64-pc-windows-msvc\release`, containing `minion-agent.exe`, `minion-desktop.exe`, and `minion-setup.exe`. To append the deployment payload and create the self-contained installer, run:

```powershell
.\scripts\Package-Release.ps1
```

The output is `dist\LabMinion-Setup.exe`. Packaging doesn't rebuild; use `-Force` only to replace an existing installer. It appends an allowlisted, integrity-checked payload containing both runtime executables, deployment scripts, fixed project metadata, and README/API/deployment documentation. It doesn't bundle per-device state or Android administrator credentials. The installer registration key is still present as the separate registration authority described in [Backend and administrator provisioning](#backend-and-administrator-provisioning).

Build/package operations don't install a service, register a task, open firewall rules, or apply browser policy.

### Android Kotlin build

The Android app requires Android 8.0/API 26 or later. Its build uses SDK/target 35, Android Gradle Plugin 8.9.2, Kotlin 2.1.20, Gradle 8.11.1, and Java/Kotlin bytecode target 17. The hosted pipeline uses Temurin JDK 21 and Android build-tools 35.0.0.

The supported delivery path is the **Android admin APK** GitHub Actions workflow. Before running it, configure these protected repository secrets:

| Secret | Purpose |
| --- | --- |
| `LABMINION_ADMIN_PROVISIONING_JSON` | Authorized private one-use provisioning JSON. |
| `LABMINION_ANDROID_KEYSTORE_BASE64` | Base64-encoded persistent private PKCS12 release keystore. |
| `LABMINION_ANDROID_STORE_PASSWORD` | Keystore password. |
| `LABMINION_ANDROID_KEY_ALIAS` | Signing-key alias. |
| `LABMINION_ANDROID_KEY_PASSWORD` | Signing-key password. |

The workflow fails on missing/invalid provisioning or signing inputs; it doesn't generate fallback authority or an ephemeral debug signer. Both debug/QA and release configurations use the stable private signer.

For an authorized local build, the Gradle configuration reads `.local/admin-provision.json` and defaults to `.local/android-signing/admin-release.p12` (or `LABMINION_ANDROID_KEYSTORE_PATH`). Supply the signing password/alias environment variables through the approved signing process; `scripts/Set-AndroidSigning.ps1 -ExportEnvironment` supports that workflow. Keep these private inputs out of source control and share provisioned artifacts only with their intended authorized administrator.

To run the same unit-test/build tasks used by the APK workflow from the repository root, use:

```powershell
.\android\gradlew.bat -p android --no-daemon `
  :app:testDebugUnitTest :app:testReleaseUnitTest :app:assembleRelease
```

The release APK is `android\app\build\outputs\apk\release\app-release.apk`. The hosted workflow verifies its signature and publishes the `LabMinion-Admin-APK` artifact containing `LabMinion-Admin.apk`; test reports are separate. Both workflow artifacts and private Release APKs are controlled administrator delivery files, not general-purpose clients.

### Automated checks

The repository workflows provide these distinct checks:

| Workflow | Checks and outputs |
| --- | --- |
| [Windows installer](.github/workflows/windows-installer.yml) | Setup model/handoff/ownership checks, hosted Media Foundation runtime preparation, Rust tests, release build/package, then real hosted install/enroll/service/helper verification and retire/uninstall. Produces `LabMinion-Windows-Setup`. |
| [Android admin APK](.github/workflows/android-apk.yml) | Debug/release JVM unit tests, signed release assembly, and signature verification. Produces APK and unit-test report artifacts. |
| [Android UI smoke](.github/workflows/android-ui-smoke.yml) | Explicit hosted-only API 35 emulator run with independent QA provisioning; checks MediaCodec Surface decoding using generated silent H.264 content and exercises cloud UI. Produces instrumentation reports and screenshots, not a physical-phone LAN certification. |

Build workflows run manually or on matching `main` changes. Android UI smoke is manual. No laptop emulator is required for the hosted workflow.

For local development, select the needed Rust check:

```powershell
cargo check --workspace --target x86_64-pc-windows-msvc
cargo test -p minion-core
cargo test -p minion-agent
cargo test -p minion-desktop
```

The finite loopback integration harness runs in PowerShell 7:

```powershell
pwsh -File .\scripts\smoke-windows.ps1
```

It uses a temporary console agent and exact certificate pinning, cleans up temporary device credentials, and writes `.artifacts`. It doesn't install services/tasks, open firewall rules, apply browser policy, or pause input. Run it only in an authorized interactive desktop. Notice acknowledgment, automatic helper startup, and standard-user input pause need separate approved real-user checks; see [Verify screen viewing and input pause](docs/DEPLOYMENT.md#verify-screen-viewing-and-input-pause).

## Run a local development instance

Use an empty, dedicated data directory; initialization refuses to overwrite an existing identity. The development default is loopback, not the lab network. From the repository root, initialize and run a local-only console agent:

```powershell
$bin = '.\target\x86_64-pc-windows-msvc\release'
& "$bin\minion-agent.exe" init --data-dir "$PWD\.local\minion" `
  --name 'Development PC' --local-only
& "$bin\minion-agent.exe" run --config "$PWD\.local\minion\config.toml"
```

For this uninstalled configuration only, run the helper in a separate console in the signed-in Windows user's session:

```powershell
& '.\target\x86_64-pc-windows-msvc\release\minion-desktop.exe' run `
  --config "$PWD\.local\minion\config.toml"
```

Acknowledge that session's monitoring notice. Installed PCs start the helper automatically and don't need this manual command.

To inspect health or collect finite real telemetry without installing, run:

```powershell
& '.\target\x86_64-pc-windows-msvc\release\minion-agent.exe' status `
  --config "$PWD\.local\minion\config.toml"
& '.\target\x86_64-pc-windows-msvc\release\minion-agent.exe' sample `
  --count 2 --interval-ms 250
```

The status command returns health fields; the sample command emits finite telemetry samples. Stop the console agent with Ctrl+C. Local-only mode doesn't upload to Supabase. Don't run two service instances against the same data directory.

For visual inspection without restricting input, use:

```powershell
& '.\target\x86_64-pc-windows-msvc\release\minion-desktop.exe' `
  preview-notice --seconds 3
& '.\target\x86_64-pc-windows-msvc\release\minion-desktop.exe' `
  preview-overlay --seconds 3
```

These are visual previews, not proof that real input hooks or an authorized end-to-end screen stream work.

## Confirm operational readiness

On an installed PC, use an elevated IT console:

```powershell
Get-Service LabMinion
Get-ScheduledTask -TaskName 'LabMinion.SessionHelper' -TaskPath '\'
& "$env:ProgramFiles\Lab Minion\minion-agent.exe" status `
  --config "$env:ProgramData\LabMinion\config.toml"
```

Confirm the service is running and `session_connected` and `notice_acknowledged` are true in the intended active standard user's session. Confirm automatic helper startup again at that account's next sign-in. Don't acknowledge a student's notice from an administrator's separate session or launch the helper as SYSTEM.

The deployment guide includes finite `video-benchmark` and supervised `input-smoke` commands. The benchmark uses its own generated-motion window and reports encoder mode, dimensions, frame rate, and latency without saving desktop contents. The input smoke performs a real one- or two-second pause, not a preview; keep an administrator present.

### Troubleshoot by boundary

Start with the failing boundary rather than weakening authentication or session checks:

| Symptom | Check and action |
| --- | --- |
| Setup backend check or registration fails | Inspect the actual error, backend availability, registration-key state, unique device name, and server registration/device limits. Don't substitute administrator credentials into setup. |
| Service absent after setup | Inspect the installation error and protected ownership manifest. Use the matching removal/recovery flow; don't assume a failed wizard created a working service. |
| Helper disconnected or notice not acknowledged | Check Task Scheduler's result and the active user's notice. Inspect `%LOCALAPPDATA%\LabMinion\diagnostics\helper.log` in that user's profile; diagnostics rotate one previous 64 KiB log. No signed-in user means no interactive capture. |
| PC discovered but TLS fails | Check the registered public certificate, validity, canonical UUID hostname, and trusted pairing. Don't trust discovery alone, disable hostname checks, or copy private keys to the phone. |
| Cloud metrics work but LAN screen fails | Check direct subnet/VLAN reachability, client isolation, mDNS, the app-specific firewall rules, helper readiness, and valid `screen:view` grant. Cloud connectivity doesn't relay video. |
| LAN `401` or `403` | Refresh the correct device/actor grant and scopes. A helper token, public key, or Supabase user JWT can't replace it. |
| Viewer unavailable or slow | Check session lock/secure desktop, display/capture drivers, D3D11/Media Foundation encoder availability, LAN conditions, and phone decoder. Inspect status/errors and the approved benchmark; don't infer 60 fps from the target. |
| Pause stays queued or reports failure | Inspect the same command ID's terminal receipt and helper readiness. A queued cloud row or overlay isn't proof of hooks being applied; don't resend under a different ID as a retry. |
| Browser policy fails or appears unchanged | Inspect application status, accepted filter syntax, version, ownership conflicts, and browser policy refresh. Don't overwrite institution-owned lists or remove the rollback snapshot. |
| Cloud history has gaps | Inspect reporting failures and `dropped_history`/`dropped_audit`. Local queues are bounded; `enrolled` alone isn't a successful-upstream indicator. |
| Android bootstrap fails after reinstall | A consumed code isn't reusable on another instance. Ask the authorized backend operator for fresh private provisioning and retire the superseded client. |
| Android rejects an update | Confirm package/signing identity and version. Keep the stable release signer; don't uninstall or clear data before arranging replacement provisioning. |

## Update an existing deployment

Release v0.2.1 pairs the unchanged Windows v0.2 installer with Android v0.2.1. **An existing Windows v0.2 installation doesn't need reinstalling for this Android update.** Leave its ProgramData identity, per-device credentials, TLS pairing, queues, and cloud records intact.

For a phone already using the stable-signed v0.2.0 app (version code 2):

1. Obtain the authorized v0.2.1 APK (version code 3) signed with the same persistent release key.
2. Install it as an update to `dev.labminion.admin`, without uninstalling or clearing app data.
3. Open the app and confirm its existing administrator identity loads the expected lab.
4. Check the relevant PC's readiness and the existing command receipts before issuing supervised actions.

An Android in-place update retains app data, including the Keystore-backed authorization state. It doesn't require claiming a fresh bootstrap just because the packaged code changed. Losing app data or changing signer is different: arrange fresh private provisioning, and revoke the superseded client through the authorized backend process.

Earlier ephemeral-debug-signed APKs can't update in place to the stable signer. That migration requires uninstall/reinstall and fresh provisioning; see [Migrate the Android administrator app](docs/DEPLOYMENT.md#migrate-the-android-administrator-app-to-v02). Keep the persistent signing key and protected backups for subsequent updates; generating a replacement key for each build breaks normal Android updates.

Windows setup is a fresh-install workflow, not a general in-place updater. Don't delete/copy ProgramData credentials to force reinstallation or reuse another PC's identity. Use matching Windows/Android v2-video releases; an older agent doesn't provide `/v2/screen`.

## Uninstall and retire a PC

Run the installed `LabMinion-Setup.exe --uninstall`, or use Windows Apps & features. Administrator approval is required. The GUI checks the protected ownership manifest, restores app-owned browser changes, attempts cloud retirement using the device's own token, and removes its owned service, task, firewall rules, files, and uninstall entry.

Local data is archived under `%ProgramData%\LabMinion-Retired` by default; cloud history is preserved. The advanced PowerShell uninstaller's explicit `-RemoveData` switch permanently deletes local data. A locked setup executable can require a reboot to finish removal.

If cloud retirement can't be confirmed, local removal continues with a warning and the cloud record remains for authorized administrator retirement. A network failure isn't proof that the server revoked the device. See [Uninstall and retire a PC](docs/DEPLOYMENT.md#uninstall-and-retire-a-pc) for the full recovery/removal procedure.

## Further documentation and licensing

Use these references for the next task:

- [Deployment guide](docs/DEPLOYMENT.md): managed-PC trust, resource ownership, real-user readiness checks, recovery, and removal.
- [Client API reference](docs/API.md): LAN routes/scopes, video wire format, command receipts, website-policy validation, cloud endpoints, and RLS/RPC behavior.
- [Private release downloads](https://github.com/mitnichiter/lab-minion/releases/latest): versioned installer and APK assets; sign in to GitHub with repository access and share files only with the intended authorized recipients.

The workspace declares `UNLICENSED` in `Cargo.toml`. Repository access isn't an open-source license or a grant of rights to use, modify, or redistribute this project. Third-party dependencies retain their own licenses.
