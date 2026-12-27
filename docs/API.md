# Client API reference

Use this reference to implement an authorized Android or other native client. It describes TLS LAN control and authenticated Supabase access. The Windows helper's `/internal/session/*` routes are loopback-only implementation interfaces, not mobile APIs.

## Transport and credentials

LAN base URL: `https://DEVICE_HOST:48443`. WebSockets use `wss://` at the
same host and port. Lab Minion binds to `0.0.0.0:48443` and mDNS is enabled.
App-specific firewall rules permit TCP 48443 and UDP 5353 on Domain, Private,
and Public profiles, restricted to `LocalSubnet`. These are Windows network
profiles, not an Internet relay or permission to expose the service publicly.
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
| `GET /v2/screen` | `screen:view` | WebSocket session-status text and binary H.264 video packets |
| `POST /v1/commands/lock` | `session:lock` | `202` queued receipt or `200` terminal receipt |
| `POST /v1/commands/unlock` | `session:lock` | `202` queued receipt or `200` terminal receipt |
| `GET /v1/commands/COMMAND_ID` | `session:lock` or `policy:write` | Command status object |
| `POST /v1/policies/website` | `policy:write` | Website policy result object; inspect `status`, not only HTTP success |
| `GET /v1/audit` | `audit:read` | Array of at most 100 audit events |

Missing, invalid, or expired credentials return `401`; a valid grant without the required scope returns `403`. Invalid commands return `400`, conflicting reuse of a command ID returns `409`, unknown command IDs return `404`, and rate/capacity limits return `429`. An exact retry returns the existing receipt instead of repeating the action. An unavailable helper produces a persisted `failed` command receipt with HTTP `200`, not an applied pause. Handler errors use `{"error":"MESSAGE"}`; framework-level malformed-body errors need not use that shape. Don't treat network loss or HTTP success alone as a successful command.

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

Connect to `wss://DEVICE_HOST:48443/v2/screen` with a `screen:view` grant
in the upgrade headers. Pin the registered certificate and verify the
hostname as for other LAN requests. The v1 JPEG endpoint is removed; there is
no JPEG fallback, audio track, Internet relay, or remote input injection.

The first text message describes the stream:

```json
{
  "type": "session_status",
  "protocol_version": 2,
  "device_id": "DEVICE_UUID",
  "session_ready": false,
  "format": "video/avc",
  "framing": "annex-b",
  "max_width": 1920,
  "max_height": 1080,
  "max_fps": 60,
  "bitrate_bps": 6000000,
  "stream_id": "STREAM_UUID"
}
```

`DEVICE_UUID` identifies the enrolled PC; `STREAM_UUID` identifies this stream.
Readiness changes and capture/encoder errors arrive as additional text status
messages. Don't pass text messages to the video decoder. The limits describe
a target of up to 1920 × 1080 at 60 fps and 6 Mbps, not guaranteed throughput.
Hardware encoding is preferred; available encoder mode and actual frame rate
depend on the PC, display, LAN, and receiving phone.

Each binary WebSocket message contains one complete H.264 Annex-B access
unit after a 32-byte header. Reassemble WebSocket fragments before parsing.
All multibyte header integers use big-endian byte order:

| Bytes | Field | Value or meaning |
| --- | --- | --- |
| 0–3 | Magic | ASCII `LMV2` |
| 4 | Protocol version | `2` |
| 5 | Flags | Bit 0 marks a keyframe; other bits are zero |
| 6–7 | Reserved | Zero |
| 8–15 | Sequence | Unsigned 64-bit sequence number |
| 16–23 | Presentation time | Unsigned 64-bit microseconds relative to stream start |
| 24–25 | Width | Unsigned 16-bit pixels |
| 26–27 | Height | Unsigned 16-bit pixels |
| 28–31 | Payload length | Unsigned 32-bit byte count, excluding the header |

The payload is at most 2 MiB. Dimensions must be positive and even, no larger
than 1920 × 1080 or 2,073,600 pixels. Sequence and presentation time increase
within a stream. Keyframes include the H.264 sequence/picture parameter sets
(SPS/PPS) and an instantaneous decoder refresh (IDR) picture. Start decoding
only at a self-contained keyframe. Android decodes to a `MediaCodec` Surface,
not a sequence of bitmap images.

To resynchronize, send this text message:

```json
{"type":"request_keyframe"}
```

Requests are rate-limited. After a sequence gap, queue overflow, or decoder
reset, discard dependent frames and wait for SPS/PPS plus an IDR. Keep queues
bounded; don't drop an interdependent frame and decode its later dependents.
A stalled connection closes rather than accumulating seconds of video.
Reset decoder state when the stream ID changes.

The server sends no video without an authenticated foreground viewer and an
acknowledged active Windows helper. Telemetry availability doesn't imply
capture readiness. Secure desktop, workstation lock, sign-out, helper
disconnection, grant expiry, or device retirement can end viewing. Stop
playback and release the decoder/Surface when leaving the viewer or losing
readiness. No audio is captured or streamed.

### Input pause and release

For one explicit action, generate one non-nil UUID `command_id`. Send the LAN
request and cloud `command` action concurrently with that same identity.
Retries reuse the same ID and canonical device, actor, action, and payload.
Generate a different ID for a different action, including release.

For `POST /v1/commands/lock`, send:

```json
{
  "command_id": "6a6daf17-c7d8-4b4c-a937-61a89e58a776",
  "duration_secs": 30,
  "message": "Lab maintenance"
}
```

`duration_secs` is 1–300. Use a nonempty message of at most 500 characters
and at most 1,024 UTF-8 bytes. For `POST /v1/commands/unlock`, send:

```json
{"command_id":"109586f2-0704-44f0-9b5f-cee9175d50d3"}
```

The actor comes from the scoped grant, never a request field. A cached grant
is usable only while it remains valid and scoped to this device and actor;
LAN delivery doesn't bypass authorization when cloud access is unavailable.
The direct LAN request has a 60-second command lifetime. This delivery
deadline is separate from the requested 1–300-second pause duration.

Receipts contain `command_id`, `status` (`queued`, `applied`, `failed`, or
`expired`), nullable `error`, and `expires_at`. HTTP `202` with `queued` means
pending, not applied; HTTP `200` carries a terminal receipt, including failures.
Poll `GET /v1/commands/COMMAND_ID` or cloud `command_status` for the result.
The PC's actual terminal receipt takes precedence over a merely queued cloud
receipt; later cloud queue expiry doesn't undo an already applied command.
Report LAN-only or cloud-only delivery honestly; don't turn an unavailable
route into a success.

The PC durably claims one command identity across both transports. Exact
duplicates return the existing receipt and neither reapply nor extend a
pause. Conflicting device, actor, action, or payload reuse is rejected.
Cloud delivery after LAN application acknowledges the existing actual
result without executing again. Replay protection survives a PC restart;
an expired command or failed helper application isn't silently retried as a
fresh pause.

Cloud terminal command identities and receipts are retained for replay
protection. Telemetry-history retention doesn't make an old command UUID
reusable. Always generate a fresh ID for a different explicit action.

An acknowledged active helper is required. Standard-user input pause uses a
disclosed timed overlay and low-level keyboard/mouse hooks rather than
privileged `BlockInput`. `applied` is reported only after the overlay and
hooks are established. Timeout, release, disconnection, secure-desktop switch,
and helper shutdown remove the restriction. Ctrl+Alt+Delete and administrator
recovery remain available; no automatic elevation is required.

### Website policy

The website-policy POST uses a command envelope:

```json
{
  "command_id": "2d054ce9-0033-4012-a690-745e6fd50883",
  "issued_at": "2026-12-26T10:00:00Z",
  "expires_at": "2026-12-26T10:01:00Z",
  "payload": {
    "policy_id": "f8f9d21b-72eb-4fd3-9cb3-e3831bdb0a1a",
    "version": 1,
    "blocked_urls": ["example.com"],
    "allowed_urls": ["https://example.com/approved"]
  }
}
```

Generate a fresh UUID and current timestamps; the dates are illustrative,
not reusable requests. Command lifetime must be positive and at most 300
seconds. The agent rejects expired commands and issue times more than 30
seconds in the future. The actor comes from the grant. Replaying a reserved
ID doesn't repeat the action.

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

For the `command` action, Android supplies the same `command_id` UUID as its
concurrent LAN request. The field is optional for older clients; omission
lets the server generate an ID, which doesn't provide cross-route identity.
Exact retries return the original command receipt. Reusing an ID with a
different device, actor, action, or payload is rejected; retries still require
valid, unrevoked authority for the same lab. Cloud queue acceptance isn't
proof of Windows application.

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

This is a Windows device protocol, not a mobile command endpoint. Version 0.2 sends `schema_version:2`; version `1` remains supported for live-command delivery. Telemetry and ingestion stay at schema version `1`. The sync request also contains `audit` (up to 100 audit events) and `command_results` (up to 100 `{command_id,status,error}` objects; status `applied`, `failed`, or `expired`).

The response contains `accepted`, `audit_accepted`, `command_results_accepted`, `policies` (policy objects), `commands` (at most 100 objects with `kind`, `actor`, and `envelope`), and `server_received_at`. Kinds are `lock` or `unlock`; `actor` is the server-verified requesting actor. ACK counts include valid retransmitted items. Schema version `2` also reconciles recent, unconfirmed expired commands: report a matching durable LAN result, or record expiry without executing an unseen expired command. A queued database row isn't proof of execution. Never execute the same command ID again or extend its recorded deadline.

### Supabase tables and RPCs

Use your authenticated Supabase client with Row Level Security (RLS). Reads are limited to the caller's lab memberships. Read `computers`, `latest_metrics`, `metric_history`, `metric_hourly`, `device_commands`, `website_policies`, `audit_events`, `alerts`, `faults`, `repairs`, and `maintenance` as needed. No client reads private device signing material.

Use these public RPCs rather than writing device command/policy rows directly:

- `minion_create_lab({p_name})` returns a lab UUID and makes the authenticated caller its administrator.
- `minion_queue_command({p_device,p_kind,p_payload,p_ttl})` returns a command UUID. Admin/technician only; `p_kind` is `lock` or `unlock`, `p_ttl` defaults to 60 and is limited to 1–300 seconds. Payload matches the LAN lock object or JSON null for unlock.
- `minion_set_website_policy({p_device,p_policy})` writes versioned desired browser policy. Admin/technician only. Read audit/device state to distinguish desired state from application.

- `minion_revoke_device({p_device})` revokes cloud device authentication and future cloud grant issuance and expires queued cloud commands. Lab admin only. Existing LAN grants remain valid until expiry because LAN verification is offline.

Membership changes require a lab admin. Fault/repair/maintenance writes require admin or technician. Minute buckets have seven-day retention and hourly aggregates have 30-day retention when the maintenance job runs. A `missed_checkin` alert means no accepted recent report, not confirmed power-off. Configure and verify maintenance scheduling in your deployed database; don't assume the optional scheduler extension is installed.
