import { deepStrictEqual, throws, rejects } from "node:assert/strict";
import { rootCertificates } from "node:tls";
import { InvalidInput, MAX_BYTES, readJson, validateGrant, validateIngest, validateRegisterDevice, validateSync } from "./validation.ts";

const device = "11111111-1111-4111-8111-111111111111";
const boot = "22222222-2222-4222-8222-222222222222";
const now = Date.parse("2026-12-26T10:00:00Z");
function fixture() {
  return {
    schema_version: 1,
    latest: { schema_version: 1, device_id: device, boot_id: boot, sequence: 30, observed_at: "2026-12-26T10:00:00Z", uptime_secs: 120, cpu_percent: 20, memory_used_bytes: 500, memory_total_bytes: 1000, disks: [{ mount: "C:\\", total_bytes: 10000, available_bytes: 5000 }], networks: [{ interface: "Ethernet", received_bytes_per_sec: null as number | null, transmitted_bytes_per_sec: 0 }], processes: [{ pid: 1, name: "system", cpu_percent: 1, memory_bytes: 10 }], capabilities: { screen_capture: true, input_lock: true, temperatures: false, website_policy: true } },
    history: [{ schema_version: 1, device_id: device, boot_id: boot, bucket_start: "2026-12-26T09:59:00Z", bucket_end: "2026-12-26T10:00:00Z", first_sequence: 1, last_sequence: 30, sample_count: 30, cpu_avg_percent: 15 as number | null, cpu_peak_percent: 20 as number | null, memory_avg_bytes: 450, memory_peak_bytes: 500, memory_total_bytes: 1000, min_disk_available_bytes: 5000 }],
  };
}
Deno.test("accepts exact Rust telemetry and nullable unsupported metrics", () => {
  const payload = fixture(); deepStrictEqual(validateIngest(payload, now), payload);
  payload.latest.networks[0].received_bytes_per_sec = null;
  payload.history[0].cpu_avg_percent = null; payload.history[0].cpu_peak_percent = null;
  validateIngest(payload, now);
});
Deno.test("rejects ownership mixing, unknown fields and unsupported versions", () => {
  const other = "33333333-3333-4333-8333-333333333333";
  const mixed = fixture(); mixed.history[0].device_id = other;
  throws(() => validateIngest(mixed, now), InvalidInput);
  throws(() => validateIngest({ ...fixture(), extra: true }, now), InvalidInput);
  throws(() => validateIngest({ ...fixture(), schema_version: 2 }, now), InvalidInput);
  const version = fixture(); version.latest.schema_version = 2;
  throws(() => validateIngest(version, now), InvalidInput);
});
Deno.test("rejects nonfinite, negative and impossible metric bounds", () => {
  for (const value of [NaN, Infinity, -1, 101]) {
    const payload = fixture(); payload.latest.cpu_percent = value;
    throws(() => validateIngest(payload, now), InvalidInput);
  }
  const memory = fixture(); memory.latest.memory_used_bytes = 1001;
  throws(() => validateIngest(memory, now), InvalidInput);
  const sequence = fixture(); sequence.latest.sequence = Number.MAX_SAFE_INTEGER + 1;
  throws(() => validateIngest(sequence, now), InvalidInput);
  const rate = fixture(); rate.latest.networks[0].received_bytes_per_sec = Infinity;
  throws(() => validateIngest(rate, now), InvalidInput);
});
Deno.test("bounds history count, aggregate units and sample times", () => {
  const count = fixture(); count.history = Array(101).fill(count.history[0]);
  throws(() => validateIngest(count, now), InvalidInput);
  const reversed = fixture(); reversed.history[0].first_sequence = 31;
  throws(() => validateIngest(reversed, now), InvalidInput);
  const peak = fixture(); peak.history[0].cpu_avg_percent = 21;
  throws(() => validateIngest(peak, now), InvalidInput);
  const future = fixture(); future.latest.observed_at = "2026-12-26T10:00:31Z";
  throws(() => validateIngest(future, now), InvalidInput);
  const old = fixture(); old.history[0].bucket_start = "2026-12-18T10:00:00Z";
  throws(() => validateIngest(old, now), InvalidInput);
});
Deno.test("grant scope and TTL are explicit and bounded", () => {
  deepStrictEqual(validateGrant({ device_id: device, scopes: ["telemetry:read"], ttl_secs: 3600 }).scopes, ["telemetry:read"]);
  for (const ttl_secs of [0, 3601, Infinity, 0.5]) throws(() => validateGrant({ device_id: device, scopes: ["screen:view"], ttl_secs }), InvalidInput);
  throws(() => validateGrant({ device_id: device, scopes: ["admin"], ttl_secs: 60 }), InvalidInput);
  throws(() => validateGrant({ device_id: device, scopes: ["screen:view", "screen:view"], ttl_secs: 60 }), InvalidInput);
});
Deno.test("fixed registration bounds UTF-8 device names and canonical 32-byte LAN secrets", () => {
  const base = { device_id: device, device_name: "  Lab PC  ", lan_secret_base64: btoa("a".repeat(32)), tls_certificate_pem: rootCertificates[0].trim() };
  deepStrictEqual(validateRegisterDevice(base), { ...base, device_name: "Lab PC" });
  throws(() => validateRegisterDevice({ ...base, device_name: "é".repeat(129) }), InvalidInput);
  throws(() => validateRegisterDevice({ ...base, device_name: " \t " }), InvalidInput);
  throws(() => validateRegisterDevice({ ...base, device_name: "bad\nname" }), InvalidInput);
  throws(() => validateRegisterDevice({ ...base, lan_secret_base64: btoa("a".repeat(31)) }), InvalidInput);
  throws(() => validateRegisterDevice({ ...base, lan_secret_base64: `${btoa("a".repeat(32)).slice(0, 43)}A` }), InvalidInput);
  throws(() => validateRegisterDevice({ ...base, extra: true }), InvalidInput);
  throws(() => validateRegisterDevice({ ...base, device_id: "00000000-0000-0000-0000-000000000000" }), InvalidInput);
  for (const cert of ["", "-----BEGIN PRIVATE KEY-----\nYWJj\n-----END PRIVATE KEY-----", "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----", rootCertificates[0] + rootCertificates[1], "x".repeat(16385)]) {
    throws(() => validateRegisterDevice({ ...base, tls_certificate_pem: cert }), InvalidInput);
  }
  const { tls_certificate_pem: _cert, ...oldRequest } = base;
  throws(() => validateRegisterDevice(oldRequest), InvalidInput);
});
Deno.test("fixed setup request body can be capped at 16 KiB", async () => {
  const request = new Request("http://localhost", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ data: "x".repeat(16 * 1024) }) });
  await rejects(() => readJson(request, 16 * 1024), InvalidInput);
});
Deno.test("device sync v2 is explicit while v1 results remain valid and bounded", () => {
  for (const schema_version of [1, 2]) {
    for (const status of ["applied", "failed", "expired"]) {
      const payload = { schema_version, audit: [], command_results: [{ command_id: boot, status, error: null }] };
      deepStrictEqual(validateSync(payload, now), payload);
    }
    throws(() => validateSync({ schema_version, audit: [], command_results: [{ command_id: boot, status: "queued", error: null }] }, now), InvalidInput);
    throws(() => validateSync({ schema_version, audit: [{ event_id: boot, device_id: device, actor: "admin", action: "session.lock", occurred_at: "2026-12-26T10:00:00Z", command_id: null, outcome: "applied", details: "x".repeat(8193) }], command_results: [] }, now), InvalidInput);
  }
  for (const schema_version of [0, 3, "2", null]) {
    throws(() => validateSync({ schema_version, audit: [], command_results: [] }, now), InvalidInput);
  }
});
Deno.test("streamed body limit counts UTF-8 bytes without trusting Content-Length", async () => {
  const body = JSON.stringify({ value: "é".repeat(MAX_BYTES / 2) });
  await rejects(() => readJson(new Request("http://localhost", { method: "POST", headers: { "content-type": "application/json" }, body })), InvalidInput);
  await rejects(() => readJson(new Request("http://localhost", { method: "POST", headers: { "content-type": "application/json", "content-length": String(MAX_BYTES + 1) }, body: "{}" })), InvalidInput);
});
