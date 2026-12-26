# Client API reference

Use this reference to implement an authorized Android or other native client. It describes TLS LAN control and authenticated Supabase access. The Windows helper's `/internal/session/*` routes are loopback-only implementation interfaces, not mobile APIs.

## Transport and credentials

LAN base URL: `https://DEVICE_HOST:48443`. WebSockets use `wss://` at the
same host and port. Lab Minion binds to `0.0.0.0:48443` and mDNS is enabled.
The firewall permits only Domain and Private profiles on `LocalSubnet`.
Pin the device's IT-distributed public certificate and verify its hostname.
A discovery advertisement does not establish trust.

Except for `/health`, send `Authorization: Bearer CONTROL_GRANT` in the HTTP request or WebSocket upgrade headers. Do not use query-string tokens. The grant is an HS256 JWT issued locally by IT or through `control-grant`: issuer `lab-minion`, audience equal to the device UUID, subject equal to the accountable actor, `iat`, `exp`, UUID `jti`, and an array of scopes. Maximum lifetime is 3,600 seconds. Connections close when their grant expires; obtain a fresh grant before reconnecting.

Never distribute the per-device signing key, TLS private key, raw upload token, or Supabase service role key to Android. A Supabase user access token authenticates cloud requests, not LAN requests. The helper token never authorizes LAN access.

UUIDs are strings, timestamps are RFC 3339 UTC strings, and unavailable optional values are JSON `null`. Byte counts and sequence numbers are unsigned integers; preserve their integer precision rather than converting them through floating point. Rust LAN models use `u64`; the JavaScript cloud boundary rejects values greater than `9,007,199,254,740,991` instead of silently rounding them. `schema_version` is `1` for telemetry, history, and ingestion.

## LAN routes

The following routes use the indicated scopes:

| Method and path | Required scope | Success response |
| --- | --- | --- |
| `GET /health` | None | `200` health object |
| `GET /v1/telemetry` | `telemetry:read` | `200` telemetry object; `503` during warmup |
| `GET /v1/telemetry/stream` | `telemetry:read` | WebSocket JSON text messages, one telemetry object each |
| `GET /v1/screen` | `screen:view` | WebSocket session-status text and binary JPEG messages |
| `POST /v1/commands/lock` | `session:lock` | `202 {"command_id":"UUID","status":"queued"}` |
| `POST /v1/commands/unlock` | `session:lock` | `202` with the same queued response shape |
| `GET /v1/commands/COMMAND_ID` | `session:lock` or `policy:write` | Command status object |
| `POST /v1/policies/website` | `policy:write` | Website policy result object; inspect `status`, not only HTTP success |
| `GET /v1/audit` | `audit:read` | Array of at most 100 audit events |

Missing, invalid, or expired credentials return `401`; a valid grant without the required scope returns `403`. Invalid commands return `400`, reused command IDs and unavailable acknowledged helpers return `409`, unknown command IDs return `404`, and rate/capacity limits return `429`. Handler errors use `{"error":"MESSAGE"}`; framework-level malformed-body errors need not use that shape. Don't treat network loss as a successful command.

### Health

Health fields are `status` (`warming_up`, `local_only`, `pending_enrollment`, or `enrolled`), `device_id`, `agent_version`, `session_connected`, `notice_acknowledged`, `cloud_configured`, `pending_uploads`, `dropped_history`, and `dropped_audit`. `warming_up` means no collected sample yet; the other statuses describe operating configuration. In particular, `enrolled` is not proof that the latest upstream request succeeded. The drop counters report bounded-queue losses. Health is not authorization, and a live service is not proof of an available interactive desktop.

### Telemetry and history

A telemetry object contains these fields:

- Identity/order: `schema_version`, `device_id`, `boot_id`, `sequence`, `observed_at`.
- Resource values: `uptime_secs`, nullable `cpu_percent`, `memory_used_bytes`, `memory_total_bytes`.
- `disks`: objects with `mount`, `total_bytes`, and `available_bytes`.
- `networks`: objects with `interface`, nullable `received_bytes_per_sec`, and nullable `transmitted_bytes_per_sec`.
- `processes`: up to 30 objects with `pid`, `name`, `cpu_percent`, and `memory_bytes`. No process command lines or file contents.
- `capabilities`: booleans `screen_capture`, `input_lock`, `temperatures`, and `website_policy`.

CPU percentages use a 0–100 scale; memory/disk use bytes; network rates use bytes per second, not cumulative counters. A null CPU or transfer rate is unavailable, not zero. Use `(device_id, boot_id, sequence)` to order/deduplicate samples within a boot; don't order different boots by sequence alone.

History buckets contain `schema_version`, `device_id`, `boot_id`, `bucket_start`, `bucket_end`, `first_sequence`, `last_sequence`, `sample_count`, nullable `cpu_avg_percent`, nullable `cpu_peak_percent`, `memory_avg_bytes`, `memory_peak_bytes`, `memory_total_bytes`, and nullable `min_disk_available_bytes`.

Cloud `latest_metrics` records separate `observed_at` (device time) from `received_at` (server time). A retransmitted old sample doesn't prove current liveness. Cloud history is available through RLS-protected tables, not a separate LAN history route.

### Screen stream

The first text message has this shape:

```json
{"type":"session","session_ready":false,"format":"image/jpeg","max_width":1280,"max_fps":2}
```

Readiness changes produce `{"type":"session","session_ready":true}` or `false`. Treat each binary WebSocket message as one complete JPEG after reassembling transport fragments. Do not decode text messages as images. The server sends no frame without an authenticated viewer and an acknowledged active Windows helper. No screenshot appears automatically merely because telemetry is available. Secure desktop, sign-out, workstation lock, or helper disconnection can interrupt viewing. This API has no remote keyboard/mouse injection.

### Command envelope

Lock, unlock, and website-policy POST bodies share this envelope:

```json
{
  "command_id": "6a6daf17-c7d8-4b4c-a937-61a89e58a776",
  "issued_at": "2026-12-26T10:00:00Z",
  "expires_at": "2026-12-26T10:01:00Z",
  "payload": {"duration_secs":30,"message":"Lab maintenance"}
}
```

Generate a new non-nil UUID and current timestamps for each action; the dates shown are illustrative, not reusable requests. Command lifetime must be positive and at most 300 seconds; the agent rejects expired commands and issue times more than 30 seconds in the future. The actor comes from the grant, never a payload field. Replaying an already-reserved ID does not repeat the action.

For lock, `duration_secs` is 1–300. For cross-cloud/LAN compatibility, use a nonempty message of at most 500 characters and at most 1,024 UTF-8 bytes. For unlock, `payload` is JSON `null`. Queued is not applied: poll the command status endpoint. Its object contains `command_id`, `status` (`queued`, `applied`, `failed`, or `expired`), nullable `error`, and `expires_at`.

The lock endpoint requires an acknowledged active helper; it never makes session 0 interactive. Input restriction can fail due to Windows rights. Ctrl+Alt+Delete and administrator recovery remain available. Don't infer successful input restriction from an overlay or a `202` response.

### Website policy

The envelope's `payload` is a policy object:

```json
{
  "policy_id": "f8f9d21b-72eb-4fd3-9cb3-e3831bdb0a1a",
  "version": 1,
  "blocked_urls": ["example.com"],
  "allowed_urls": ["https://example.com/approved"]
}
```

Versions must be positive and increase for updates; don't reuse a lower version to undo changes. Each list supports up to 1,000 filters, each at most 2,048 characters. Duplicates and identical allow/block filters are rejected after host normalization. Hosts are case-insensitive; path prefixes are case-sensitive.

The supported Chromium filter subset is:

- `*` as the entire rule.
- A host such as `example.com`, which includes subdomains.
- A leading-dot exact host such as `.example.com`, which excludes subdomains.
- An HTTP/HTTPS host with an optional literal path prefix, such as `https://example.com/course`.

IPv4 hosts are accepted; IPv6 filter authorities aren't. Partial-host wildcards (`*.example.com`), path wildcards, explicit ports, credentials, query strings, fragments, whitespace, and non-HTTP(S) schemes aren't supported. This is managed Edge/Chrome policy, not DNS or universal network blocking.

The result contains `policy_id`, `version`, `status` (`applied` or `failed`), `browsers`, and nullable `error`. Registry/policy conflicts are real failures even if HTTP returns `200`. Policy application runs through the privileged service, not the student helper. Authorized IT restores app-owned changes with `minion-desktop policy-remove` during removal.

### Audit event

An event has `event_id`, `device_id`, `actor`, `action`, `occurred_at`, nullable `command_id`, `outcome`, and JSON `details`. Grant issuance, viewing, notice acknowledgment, and command outcomes are distinct events. Audit records do not contain credentials or screen images.

Process-start/process-exit events compare the full sampled inventory by PID and process start time and synchronize to cloud audit through `device-sync`; they are separate from the latest sample's top-30 resource list. An initial `process.inventory` event records the baseline count. At the default two-second interval, a process that exists entirely between snapshots can be missed. These events describe observation, not a misconduct conclusion.

Cloud ingestion attributes device-uploaded audit records to `device:DEVICE_UUID`, not an unverified actor name supplied by the device. Cloud user/RPC actions retain server-verified user attribution. Don't treat an arbitrary device-supplied actor string as proof of a Supabase user's action.

## Cloud endpoints

Cloud base URL: `https://PROJECT_REF.supabase.co/functions/v1`. All routes use POST with JSON. The dedicated Android app uses its separately provisioned admin-client bearer. Device routes use a per-device bearer; neither receives a service-role key. Legacy authenticated user integrations can still use Supabase Auth for user-facing RPCs and `/control-grant`.

### Dedicated Android authorization

The app has no login screen. Its privately distributed APK contains a one-use bootstrap code, injected through the GitHub Actions provisioning secret rather than committed to source. On first launch, `/admin-bootstrap` accepts `{code,instance_id,recovery_secret}` and returns `{admin_token,client_id,lab_id,lab_name}`. A second installation cannot claim a consumed code. Response-loss recovery requires the same persisted instance and independent recovery proof.

Android encrypts the admin token with Android Keystore and disables app-data backup. Reinstalling after data loss requires a newly provisioned APK. Do not distribute the administrator APK to students or embed installer registration, management, or service-role credentials as administrator authority.

`/admin-api` requires `Authorization: Bearer ADMIN_TOKEN` and `{action,payload}`. Supported actions are `snapshot`, `history`, `grant`, `command`, `command_status`, `policy_get`, `policy_set`, `retire`, `acknowledge_alert`, `create_fault`, `resolve_fault`, `schedule_maintenance`, and `complete_maintenance`. The server derives the lab and accountable actor from the client credential, rejects cross-lab identifiers, and audits changes. A saved policy or queued command is not proof that the Windows agent applied it.

Authorized snapshots include each computer's public TLS certificate. LAN clients verify that exact certificate and its hostname before using a short-lived scoped grant; they never trust discovery alone.

The following device setup routes are separate from administrator APIs:

| Route | Caller/authentication | Request | Response |
| --- | --- | --- | --- |
| `/setup-health` | Installer registration key as bearer | `{}` | `{available,lab_id,lab_name}`; returned only when the configured lab and key are active |
| `/register-device` | Installer registration key as bearer | `{device_id,device_name,lan_secret_base64,tls_certificate_pem}` | `{device_id,lab_id,device_token}` |
| `/device-retire` | Device's own device-token bearer | `{}` | `{retired:true}` |
| `/control-grant` | Authenticated lab member; scopes depend on role | `{device_id,scopes,ttl_secs}`; TTL 1–3,600 | `{token,expires_at,jti}` |
| `/ingest` | PC raw device bearer token | `{schema_version:1,latest:TelemetrySample,history:HistoryBucket[]}` | `{accepted,latest_advanced,history_accepted,server_received_at}` |
| `/device-sync` | PC raw device bearer token | Sync object described next | Sync acknowledgment and desired state |

The installer registration key is public, embedded release metadata. It can
register devices in the fixed lab but cannot read telemetry or issue controls.
It is not a user login or administrator credential. The backend limits new
registrations and active device count.

`/register-device` sends a standard-base64 32-byte per-device signing key only
from the managed PC to the HTTPS backend. Names are trimmed printable UTF-8,
at most 256 bytes. A duplicate active name is rejected rather than overwritten.
The backend returns a per-device token, which the PC stores through Windows
DPAPI. Android must never call registration with a key bundled in the app.
The private credentials schema is not exposed through the client API.

`/device-retire` revokes only the caller's own device token, marks the device
retired, and expires its queued commands. It preserves telemetry, audit, and
history records. A network failure is not retirement; retry or ask an
authorized lab administrator to retire the device.

For `control-grant`, viewers can request only `telemetry:read`. Admins and
technicians can request any of the five scopes: `telemetry:read`,
`screen:view`, `session:lock`, `policy:write`, and `audit:read`. A grant for
one device cannot control another.

Ingestion allows at most 100 history buckets per batch and a 1 MiB request.
The backend derives device/lab ownership from the token, validates schema and
values, deduplicates history, and only advances live metrics for a credible
newer active-boot report. `history_accepted` acknowledges accepted buckets,
including valid duplicates; it isn't necessarily a count of newly inserted
rows.

### Device synchronization

This is a Windows device protocol, not a mobile command endpoint. The request contains `schema_version:1`, `audit` (up to 100 audit events), and `command_results` (up to 100 `{command_id,status,error}` objects; status `applied` or `failed`).

The response contains `accepted`, `audit_accepted`, `command_results_accepted`, `policies` (policy objects), `commands` (objects with `kind`, `actor`, and `envelope`), and `server_received_at`. Kinds are `lock` or `unlock`; `actor` is the requesting Supabase user UUID string. ACK counts include valid retransmitted items. Cloud commands retain their expiration and can expire offline; a queued database row isn't proof of execution.

### Supabase tables and RPCs

Use your authenticated Supabase client with Row Level Security (RLS). Reads are limited to the caller's lab memberships. Read `computers`, `latest_metrics`, `metric_history`, `metric_hourly`, `device_commands`, `website_policies`, `audit_events`, `alerts`, `faults`, `repairs`, and `maintenance` as needed. No client reads private device signing material.

Use these public RPCs rather than writing device command/policy rows directly:

- `minion_create_lab({p_name})` returns a lab UUID and makes the authenticated caller its administrator.
- `minion_queue_command({p_device,p_kind,p_payload,p_ttl})` returns a command UUID. Admin/technician only; `p_kind` is `lock` or `unlock`, `p_ttl` defaults to 60 and is limited to 1–300 seconds. Payload matches the LAN lock object or JSON null for unlock.
- `minion_set_website_policy({p_device,p_policy})` writes versioned desired browser policy. Admin/technician only. Read audit/device state to distinguish desired state from application.

- `minion_revoke_device({p_device})` revokes cloud device authentication and future cloud grant issuance and expires queued cloud commands. Lab admin only. Existing LAN grants remain valid until expiry because LAN verification is offline.

Membership changes require a lab admin. Fault/repair/maintenance writes require admin or technician. Minute buckets have seven-day retention and hourly aggregates have 30-day retention when the maintenance job runs. A `missed_checkin` alert means no accepted recent report, not confirmed power-off. Configure and verify maintenance scheduling in your deployed database; don't assume the optional scheduler extension is installed.
