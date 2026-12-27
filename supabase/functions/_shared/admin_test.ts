import { deepStrictEqual, equal, notEqual, rejects, throws } from "node:assert/strict";
import { jwtVerify } from "npm:jose@6.0.11";
import { adminHandlers } from "./admin.ts";
import { validateAdminAction, validateBootstrap } from "./admin_validation.ts";
import { HttpError, sha256 } from "./runtime.ts";
import { InvalidInput, readJson } from "./validation.ts";

const device = "11111111-1111-4111-8111-111111111111";
const actor = "abcdefab-cdef-4abc-8abc-abcdefabcdef";
const bootstrap = { code: "a".repeat(43), instance_id: device, recovery_secret: "b".repeat(43) };
const request = (body: unknown, token?: string) => new Request("https://localhost/functions/v1/admin-api", {
  method: "POST", headers: { "content-type": "application/json", ...(token ? { authorization: `Bearer ${token}` } : {}) }, body: JSON.stringify(body),
});

Deno.test("bootstrap accepts only independent bounded code and durable recovery proof", () => {
  deepStrictEqual(validateBootstrap(bootstrap), bootstrap);
  for (const value of [{ ...bootstrap, recovery_secret: bootstrap.code }, { ...bootstrap, instance_id: "not-uuid" }, { ...bootstrap, code: "registration-key" }, { ...bootstrap, lab_id: device }]) {
    throws(() => validateBootstrap(value), InvalidInput);
  }
});
Deno.test("admin payloads reject scope escalation, lab overrides and unsafe lock durations", () => {
  const grant = { device_id: device, scopes: ["telemetry:read", "screen:view"], ttl_secs: 900 };
  deepStrictEqual(validateAdminAction({ action: "grant", payload: grant }).payload, grant);
  for (const payload of [{ ...grant, ttl_secs: 901 }, { ...grant, scopes: ["admin"] }, { ...grant, scopes: ["screen:read"] }, { ...grant, scopes: ["screen:view", "screen:view"] }, { ...grant, lab_id: device }]) {
    throws(() => validateAdminAction({ action: "grant", payload }), InvalidInput);
  }
  throws(() => validateAdminAction({ action: "command", payload: { device_id: device, kind: "lock", duration_secs: 301, message: "Pause" } }), InvalidInput);
  throws(() => validateAdminAction({ action: "command", payload: { device_id: device, kind: "unlock", duration_secs: 60 } }), InvalidInput);
  throws(() => validateAdminAction({ action: "history", payload: { device_id: device, range_hours: 2 } }), InvalidInput);
  throws(() => validateAdminAction({ action: "snapshot", payload: { actor_id: actor } }), InvalidInput);
  throws(() => validateAdminAction({ action: "schedule_maintenance", payload: { device_id: device, summary: "Fan inspection", due_at: "tomorrow" } }), InvalidInput);
});
Deno.test("command identity is optional for old clients and canonical for dual delivery", () => {
  const payload = { device_id: device, kind: "lock", duration_secs: 30, message: "Maintenance" };
  deepStrictEqual(validateAdminAction({ action: "command", payload }).payload, payload);
  deepStrictEqual(validateAdminAction({ action: "command", payload: { ...payload, command_id: actor.toUpperCase() } }).payload, { ...payload, command_id: actor });
  deepStrictEqual(validateAdminAction({ action: "command", payload: { device_id: device, kind: "unlock", command_id: actor } }).payload,
    { device_id: device, kind: "unlock", command_id: actor, duration_secs: null, message: null });
  for (const command_id of [null, "", "not-uuid", "00000000-0000-0000-0000-000000000000"]) {
    throws(() => validateAdminAction({ action: "command", payload: { ...payload, command_id } }), InvalidInput);
  }
  throws(() => validateAdminAction({ action: "command", payload: { ...payload, actor_id: actor } }), InvalidInput);
  throws(() => validateAdminAction({ action: "command", payload: { ...payload, message: "€".repeat(400) } }), InvalidInput);
  for (const message of ["😀".repeat(256), "a".repeat(488) + "😀".repeat(12), "  Maintenance €  "]) {
    deepStrictEqual(validateAdminAction({ action: "command", payload: { ...payload, message } }).payload, { ...payload, message });
  }
  for (const message of ["", " \u00A0\u2007\u202F", "Pause\u0085", "\uD800", "\uDC00", "a".repeat(501), "😀".repeat(257)]) {
    throws(() => validateAdminAction({ action: "command", payload: { ...payload, message } }), InvalidInput);
  }
});
Deno.test("dual command retries preserve client identity and never supply an actor override", async () => {
  const payload = { device_id: device, kind: "unlock", command_id: actor };
  let calls = 0;
  const handlers = adminHandlers(async (name, args) => {
    equal(name, "minion_admin_api");
    deepStrictEqual(args.p_payload, { ...payload, duration_secs: null, message: null });
    equal(args.p_jti, null);
    calls++;
    return { command_id: actor, status: "queued", expires_at: "2026-12-27T00:01:00Z" };
  });
  for (let i = 0; i < 2; i++) {
    const response = await handlers.api(request({ action: "command", payload }, "c".repeat(43)));
    equal(response.status, 200);
    equal((await response.json()).command_id, actor);
  }
  equal(calls, 2);
});
Deno.test("bootstrap passes only hashes to the service and returns a fresh separate client credential", async () => {
  let received: Record<string, unknown> = {};
  const handlers = adminHandlers(async (_name, args) => {
    received = args;
    return { client_id: actor, lab_id: device, lab_name: "Test Lab" };
  });
  const response = await handlers.bootstrap(request(bootstrap));
  equal(response.status, 200);
  const result = await response.json();
  equal(result.admin_token.length, 43);
  notEqual(result.admin_token, bootstrap.code);
  notEqual(result.admin_token, bootstrap.recovery_secret);
  deepStrictEqual(received, { p_code_hash: await sha256(bootstrap.code), p_instance: device, p_recovery_hash: await sha256(bootstrap.recovery_secret), p_token_hash: await sha256(result.admin_token) });
  equal(result.client_id, actor);
});
Deno.test("missing or malformed bearer never reaches service authority", async () => {
  let calls = 0;
  const handlers = adminHandlers(async () => { calls++; throw new Error("Must not call"); });
  for (const token of [undefined, "old.installer.jwt", "x".repeat(44)]) {
    const response = await handlers.api(request({ action: "snapshot", payload: {} }, token));
    equal(response.status, 401);
  }
  equal(calls, 0);
});
Deno.test("revoked and cross-lab RPC errors stay bounded and do not reveal credentials", async () => {
  for (const status of [401, 403, 404, 409, 429]) {
    const handlers = adminHandlers(async () => { throw new HttpError(status, status === 401 ? "Invalid or expired credential" : "Forbidden"); });
    const response = await handlers.api(request({ action: "snapshot", payload: {} }, "c".repeat(43)));
    equal(response.status, status);
    equal(Object.keys(await response.json()).join(), "error");
  }
});
Deno.test("admin grants are per-device scoped JWTs, never raw LAN signing keys", async () => {
  const key = crypto.getRandomValues(new Uint8Array(32));
  const secret = btoa(String.fromCharCode(...key));
  const handlers = adminHandlers(async (_name, args) => {
    equal(args.p_token_hash, await sha256("c".repeat(43)));
    return { lan_secret_base64: secret, actor_id: actor };
  });
  const response = await handlers.api(request({ action: "grant", payload: { device_id: device, scopes: ["screen:view"], ttl_secs: 120 } }, "c".repeat(43)));
  equal(response.status, 200);
  const grant = await response.json();
  deepStrictEqual(Object.keys(grant).sort(), ["expires_at", "token"]);
  const { payload } = await jwtVerify(grant.token, key, { issuer: "lab-minion", audience: device, algorithms: ["HS256"] });
  deepStrictEqual(payload.scopes, ["screen:view"]);
  equal(payload.sub, actor);
  equal(payload.exp! - payload.iat!, 120);
  await rejects(() => jwtVerify(grant.token, key, { audience: actor }));
});
Deno.test("admin JSON rejects over-limit UTF-8 and terminates stalled request bodies", async () => {
  await rejects(() => readJson(request({ action: "snapshot", payload: { data: "é".repeat(33 * 1024) } }), 64 * 1024), InvalidInput);
  const stream = new ReadableStream<Uint8Array>({ start(controller) { controller.enqueue(new TextEncoder().encode("{}")); } });
  const stalled = new Request("https://localhost", { method: "POST", headers: { "content-type": "application/json" }, body: stream });
  await rejects(() => readJson(stalled, 1024, 5), /timed out/);
});
