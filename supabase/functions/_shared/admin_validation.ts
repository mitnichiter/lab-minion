import { array, InvalidInput, object, SCOPES, text, uint, uuid } from "./validation.ts";

export type WebsitePolicy = { policy_id: string; version: number; blocked_urls: string[]; allowed_urls: string[] };
export type AdminAction =
  | { action: "snapshot"; payload: Record<string, never> }
  | { action: "history"; payload: { device_id: string; range_hours: 1 | 6 | 24 } }
  | { action: "grant"; payload: { device_id: string; scopes: string[]; ttl_secs: number } }
  | { action: "command"; payload: { command_id?: string; device_id: string; kind: "lock" | "unlock"; duration_secs: number | null; message: string | null } }
  | { action: "command_status"; payload: { command_id: string } }
  | { action: "policy_get" | "retire"; payload: { device_id: string } }
  | { action: "policy_set"; payload: { device_id: string; policy: WebsitePolicy } }
  | { action: "acknowledge_alert"; payload: { alert_id: string } }
  | { action: "create_fault"; payload: { device_id: string; summary: string } }
  | { action: "resolve_fault"; payload: { fault_id: string; notes: string } }
  | { action: "schedule_maintenance"; payload: { device_id: string; summary: string; due_at: string } }
  | { action: "complete_maintenance"; payload: { maintenance_id: string } };

export function credential(value: unknown): string {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]{43}$/.test(value)) throw new InvalidInput("Invalid credential");
  return value;
}
export function validateBootstrap(value: unknown) {
  const v = object(value, ["code", "instance_id", "recovery_secret"]);
  const code = credential(v.code), recovery_secret = credential(v.recovery_secret);
  if (code === recovery_secret) throw new InvalidInput("Recovery proof must be independent");
  return { code, instance_id: uuid(v.instance_id), recovery_secret };
}
function policy(value: unknown): WebsitePolicy {
  const v = object(value, ["policy_id", "version", "blocked_urls", "allowed_urls"]);
  const rules = (value: unknown) => array(value, 1000).map((v) => text(v, 2048));
  return { policy_id: uuid(v.policy_id), version: uint(v.version, Number.MAX_SAFE_INTEGER, 1), blocked_urls: rules(v.blocked_urls), allowed_urls: rules(v.allowed_urls) };
}
function dueAt(value: unknown): string {
  const v = text(value, 40);
  if (!/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,9})?(?:Z|[+-]\d\d:\d\d)$/.test(v) || !Number.isFinite(Date.parse(v))) throw new InvalidInput("Invalid due date");
  return v;
}
export function validateAdminAction(value: unknown): AdminAction {
  const envelope = object(value, ["action", "payload"]);
  const action = text(envelope.action, 32);
  const p = (keys: string[]) => object(envelope.payload, keys);
  switch (action) {
    case "snapshot": p([]); return { action, payload: {} };
    case "history": {
      const v = p(["device_id", "range_hours"]), hours = uint(v.range_hours, 24, 1);
      if (![1, 6, 24].includes(hours)) throw new InvalidInput("Unsupported history window");
      return { action, payload: { device_id: uuid(v.device_id), range_hours: hours as 1 | 6 | 24 } };
    }
    case "grant": {
      const v = p(["device_id", "scopes", "ttl_secs"]), scopes = array(v.scopes, 5);
      if (!scopes.length || new Set(scopes).size !== scopes.length || scopes.some((s) => !(SCOPES as readonly unknown[]).includes(s))) throw new InvalidInput("Invalid scopes");
      return { action, payload: { device_id: uuid(v.device_id), scopes: scopes as string[], ttl_secs: uint(v.ttl_secs, 900, 1) } };
    }
    case "command": {
      const value = envelope.payload;
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new InvalidInput("Expected command");
      const v = value as Record<string, unknown>;
      if (Object.keys(v).some((k) => !["command_id", "device_id", "kind", "duration_secs", "message"].includes(k))) throw new InvalidInput("Unknown command field");
      const identity = Object.hasOwn(v, "command_id") ? { command_id: uuid(v.command_id) } : {};
      if (identity.command_id === "00000000-0000-0000-0000-000000000000") throw new InvalidInput("Invalid command ID");
      if (v.kind !== "lock" && v.kind !== "unlock") throw new InvalidInput("Invalid command kind");
      if (v.kind === "unlock") {
        if (v.duration_secs != null || v.message != null) throw new InvalidInput("Unlock takes no payload");
        return { action, payload: { ...identity, device_id: uuid(v.device_id), kind: "unlock", duration_secs: null, message: null } };
      }
      const message = text(v.message, 1024);
      let characters = 0;
      for (const _ of message) characters++;
      if (/[\p{Cc}\p{Cs}]/u.test(message) || !/[^\p{White_Space}]/u.test(message) ||
          characters > 500 || new TextEncoder().encode(message).length > 1024) throw new InvalidInput("Invalid lock message");
      return { action, payload: { ...identity, device_id: uuid(v.device_id), kind: "lock", duration_secs: uint(v.duration_secs, 300, 1), message } };
    }
    case "command_status": { const v = p(["command_id"]); return { action, payload: { command_id: uuid(v.command_id) } }; }
    case "policy_get": case "retire": { const v = p(["device_id"]); return { action, payload: { device_id: uuid(v.device_id) } }; }
    case "policy_set": { const v = p(["device_id", "policy"]); return { action, payload: { device_id: uuid(v.device_id), policy: policy(v.policy) } }; }
    case "acknowledge_alert": { const v = p(["alert_id"]); return { action, payload: { alert_id: uuid(v.alert_id) } }; }
    case "create_fault": { const v = p(["device_id", "summary"]); return { action, payload: { device_id: uuid(v.device_id), summary: text(v.summary, 2000) } }; }
    case "resolve_fault": { const v = p(["fault_id", "notes"]); return { action, payload: { fault_id: uuid(v.fault_id), notes: text(v.notes, 4000) } }; }
    case "schedule_maintenance": { const v = p(["device_id", "summary", "due_at"]); return { action, payload: { device_id: uuid(v.device_id), summary: text(v.summary, 2000), due_at: dueAt(v.due_at) } }; }
    case "complete_maintenance": { const v = p(["maintenance_id"]); return { action, payload: { maintenance_id: uuid(v.maintenance_id) } }; }
    default: throw new InvalidInput("Unsupported action");
  }
}
