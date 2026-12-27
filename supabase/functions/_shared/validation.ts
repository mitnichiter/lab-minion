import { X509Certificate } from "node:crypto";

export class InvalidInput extends Error {}
export type ObjectValue = Record<string, unknown>;
export const MAX_BYTES = 1_048_576;
export function object(value: unknown, keys: string[]): ObjectValue {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new InvalidInput("Expected object");
  const v = value as ObjectValue;
  if (Object.keys(v).length !== keys.length || keys.some((k) => !Object.hasOwn(v, k))) throw new InvalidInput("Unexpected or missing field");
  return v;
}
export function text(value: unknown, max: number, min = 1): string {
  if (typeof value !== "string" || value.length < min || value.length > max || /[\u0000-\u001f\u007f]/u.test(value)) throw new InvalidInput("Invalid string");
  return value;
}
export function validateRegisterDevice(value: unknown): { device_id: string; device_name: string; lan_secret_base64: string; tls_certificate_pem: string } {
  const v = object(value, ["device_id", "device_name", "lan_secret_base64", "tls_certificate_pem"]);
  const device_name = text(v.device_name, 16 * 1024).trim();
  if (!device_name || /[\p{Cc}]/u.test(device_name) || new TextEncoder().encode(device_name).length > 256) throw new InvalidInput("Invalid device name");
  const lan_secret_base64 = text(v.lan_secret_base64, 44);
  if (!/^[A-Za-z0-9+/]{43}=$/.test(lan_secret_base64)) throw new InvalidInput("Invalid LAN secret");
  let bytes: string;
  try { bytes = atob(lan_secret_base64); } catch { throw new InvalidInput("Invalid LAN secret"); }
  if (bytes.length !== 32 || btoa(bytes) !== lan_secret_base64) throw new InvalidInput("Invalid LAN secret");
  const device_id = uuid(v.device_id);
  if (device_id === "00000000-0000-0000-0000-000000000000") throw new InvalidInput("Invalid device ID");
  if (typeof v.tls_certificate_pem !== "string" || new TextEncoder().encode(v.tls_certificate_pem).length > 16 * 1024) throw new InvalidInput("Invalid public certificate");
  const tls_certificate_pem = v.tls_certificate_pem.trim();
  if (!/^-----BEGIN CERTIFICATE-----\r?\n[A-Za-z0-9+/=\r\n]+-----END CERTIFICATE-----$/.test(tls_certificate_pem)) throw new InvalidInput("Expected one public X509 certificate, never a private key");
  try { new X509Certificate(tls_certificate_pem); } catch { throw new InvalidInput("Invalid X509 certificate"); }
  return { device_id, device_name, lan_secret_base64, tls_certificate_pem };
}
export function uuid(value: unknown): string {
  if (typeof value !== "string" || !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value)) throw new InvalidInput("Invalid UUID");
  return value.toLowerCase();
}
export function uint(value: unknown, max = Number.MAX_SAFE_INTEGER, min = 0): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < min || value > max) throw new InvalidInput("Invalid integer");
  return value;
}
function number(value: unknown, max: number, nullable = false): number | null {
  if (nullable && value === null) return null;
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > max) throw new InvalidInput("Invalid metric");
  return value;
}
export function array(value: unknown, max: number): unknown[] {
  if (!Array.isArray(value) || value.length > max) throw new InvalidInput("Invalid array");
  return value;
}
function timestamp(value: unknown, now: number, oldest: number): number {
  if (typeof value !== "string" || !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,9})?(?:Z|[+-]\d\d:\d\d)$/.test(value)) throw new InvalidInput("Invalid timestamp");
  const time = Date.parse(value);
  if (!Number.isFinite(time) || time < oldest || time > now + 30_000) throw new InvalidInput("Invalid timestamp range");
  return time;
}
function sameDevice(value: unknown, device: string): void {
  if (uuid(value) !== device) throw new InvalidInput("Device mismatch");
}
function sample(value: unknown, now: number): string {
  const s = object(value, ["schema_version", "device_id", "boot_id", "sequence", "observed_at", "uptime_secs", "cpu_percent", "memory_used_bytes", "memory_total_bytes", "disks", "networks", "processes", "capabilities"]);
  if (s.schema_version !== 1) throw new InvalidInput("Unsupported schema");
  const device = uuid(s.device_id); uuid(s.boot_id); uint(s.sequence); uint(s.uptime_secs, 315_576_000);
  timestamp(s.observed_at, now, now - 7 * 86400_000);
  number(s.cpu_percent, 100, true);
  const total = uint(s.memory_total_bytes); uint(s.memory_used_bytes, total);
  for (const d of array(s.disks, 128)) {
    const disk = object(d, ["mount", "total_bytes", "available_bytes"]);
    text(disk.mount, 256); const total = uint(disk.total_bytes); uint(disk.available_bytes, total);
  }
  for (const n of array(s.networks, 128)) {
    const net = object(n, ["interface", "received_bytes_per_sec", "transmitted_bytes_per_sec"]);
    text(net.interface, 256); number(net.received_bytes_per_sec, 1e15, true); number(net.transmitted_bytes_per_sec, 1e15, true);
  }
  for (const p of array(s.processes, 30)) {
    const process = object(p, ["pid", "name", "cpu_percent", "memory_bytes"]);
    uint(process.pid, 0xffff_ffff); text(process.name, 256); number(process.cpu_percent, 100); uint(process.memory_bytes);
  }
  const caps = object(s.capabilities, ["screen_capture", "input_lock", "temperatures", "website_policy"]);
  if (Object.values(caps).some((v) => typeof v !== "boolean")) throw new InvalidInput("Invalid capability");
  return device;
}
export function validateIngest(value: unknown, now = Date.now()): ObjectValue {
  const input = object(value, ["schema_version", "latest", "history"]);
  if (input.schema_version !== 1) throw new InvalidInput("Unsupported schema");
  const device = sample(input.latest, now);
  for (const value of array(input.history, 100)) {
    const h = object(value, ["schema_version", "device_id", "boot_id", "bucket_start", "bucket_end", "first_sequence", "last_sequence", "sample_count", "cpu_avg_percent", "cpu_peak_percent", "memory_avg_bytes", "memory_peak_bytes", "memory_total_bytes", "min_disk_available_bytes"]);
    if (h.schema_version !== 1) throw new InvalidInput("Unsupported schema");
    sameDevice(h.device_id, device); uuid(h.boot_id);
    const start = timestamp(h.bucket_start, now, now - 7 * 86400_000);
    const end = timestamp(h.bucket_end, now, now - 7 * 86400_000);
    if (end <= start || end - start > 300_000) throw new InvalidInput("Invalid bucket duration");
    const last = uint(h.last_sequence); uint(h.first_sequence, last); uint(h.sample_count, 10000, 1);
    const avg = number(h.cpu_avg_percent, 100, true); const peak = number(h.cpu_peak_percent, 100, true);
    if ((avg === null) !== (peak === null) || (avg !== null && peak !== null && avg > peak)) throw new InvalidInput("Invalid CPU aggregate");
    const total = uint(h.memory_total_bytes); const peakMemory = uint(h.memory_peak_bytes, total); uint(h.memory_avg_bytes, peakMemory);
    if (h.min_disk_available_bytes !== null) uint(h.min_disk_available_bytes);
  }
  return input;
}
export const SCOPES = ["telemetry:read", "screen:view", "session:lock", "policy:write", "audit:read"] as const;
export function validateGrant(value: unknown): { device_id: string; scopes: string[]; ttl_secs: number } {
  const v = object(value, ["device_id", "scopes", "ttl_secs"]);
  const device_id = uuid(v.device_id); const scopes = array(v.scopes, 5);
  if (scopes.length === 0 || new Set(scopes).size !== scopes.length || scopes.some((s) => typeof s !== "string" || !(SCOPES as readonly unknown[]).includes(s))) throw new InvalidInput("Invalid scopes");
  return { device_id, scopes: scopes as string[], ttl_secs: uint(v.ttl_secs, 3600, 1) };
}
export function validateSync(value: unknown, now = Date.now()): ObjectValue {
  const v = object(value, ["schema_version", "audit", "command_results"]);
  if (v.schema_version !== 1 && v.schema_version !== 2) throw new InvalidInput("Unsupported schema");
  for (const value of array(v.audit, 100)) {
    const e = object(value, ["event_id", "device_id", "actor", "action", "occurred_at", "command_id", "outcome", "details"]);
    uuid(e.event_id); uuid(e.device_id); text(e.actor, 200); text(e.action, 100); text(e.outcome, 100);
    timestamp(e.occurred_at, now, now - 7 * 86400_000); if (e.command_id !== null) uuid(e.command_id);
    if (new TextEncoder().encode(JSON.stringify(e.details)).length > 8192) throw new InvalidInput("Audit details too large");
  }
  for (const value of array(v.command_results, 100)) {
    const r = object(value, ["command_id", "status", "error"]); uuid(r.command_id);
    if (r.status !== "applied" && r.status !== "failed" && r.status !== "expired") throw new InvalidInput("Invalid result status");
    if (r.error !== null) text(r.error, 2000, 0);
  }
  return v;
}
export async function readJson(request: Request, maxBytes = MAX_BYTES, timeoutMs = 10_000): Promise<unknown> {
  if (request.headers.get("content-type")?.split(";")[0].trim() !== "application/json") throw new InvalidInput("Expected application/json");
  const length = request.headers.get("content-length");
  if (length && (!/^\d+$/.test(length) || Number(length) > maxBytes)) throw new InvalidInput("Payload too large");
  if (!request.body) throw new InvalidInput("Missing body");
  const reader = request.body.getReader(); const decoder = new TextDecoder("utf-8", { fatal: true }); const parts: string[] = []; let size = 0;
  let timedOut = false;
  const timer = setTimeout(() => { timedOut = true; void reader.cancel("Request body timed out"); }, timeoutMs);
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (timedOut) throw new InvalidInput("Request body timed out");
      if (done) break;
      size += value.byteLength; if (size > maxBytes) { await reader.cancel(); throw new InvalidInput("Payload too large"); }
      parts.push(decoder.decode(value, { stream: true }));
    }
    parts.push(decoder.decode());
    return JSON.parse(parts.join(""));
  } catch (error) {
    if (error instanceof InvalidInput) throw error;
    throw new InvalidInput("Invalid JSON");
  } finally { clearTimeout(timer); reader.releaseLock(); }
}
