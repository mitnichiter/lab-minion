import { SignJWT } from "npm:jose@6.0.11";
import { validateAdminAction, validateBootstrap } from "./admin_validation.ts";
import { bearer, handler, HttpError, randomToken, rpc, sha256 } from "./runtime.ts";
import { readJson } from "./validation.ts";

type Rpc = (name: string, args: Record<string, unknown>, signal?: AbortSignal) => Promise<unknown>;

// A service-role RPC is the sole authority for the client's lab, actor, revocation and rate limits.
export function adminHandlers(call: Rpc = (name, args, signal) => rpc(name, args, false, signal)) {
  return {
    bootstrap: handler(async (request: Request) => {
      const deadline = AbortSignal.timeout(10_000);
      const input = validateBootstrap(await readJson(request, 1024, 10_000));
      const admin_token = randomToken(32);
      const result = await call("minion_admin_bootstrap", {
        p_code_hash: await sha256(input.code), p_instance: input.instance_id,
        p_recovery_hash: await sha256(input.recovery_secret), p_token_hash: await sha256(admin_token),
      }, deadline) as { client_id: string; lab_id: string; lab_name: string };
      return { ...result, admin_token };
    }),
    api: handler(async (request: Request) => {
      const deadline = AbortSignal.timeout(10_000);
      const token = bearer(request);
      if (!/^[A-Za-z0-9_-]{43}$/.test(token)) throw new HttpError(401, "Invalid admin credential");
      const input = validateAdminAction(await readJson(request, 64 * 1024, 10_000));
      const jti = input.action === "grant" ? crypto.randomUUID() : null;
      const result = await call("minion_admin_api", {
        p_token_hash: await sha256(token), p_action: input.action, p_payload: input.payload, p_jti: jti,
      }, deadline);
      if (input.action !== "grant") return result;
      const material = result as { lan_secret_base64: string; actor_id: string };
      const key = Uint8Array.from(atob(material.lan_secret_base64), (c) => c.charCodeAt(0));
      if (key.byteLength !== 32) throw new Error("Invalid signing key configuration");
      const now = Math.floor(Date.now() / 1000);
      try {
        const grant = await new SignJWT({ scopes: input.payload.scopes })
          .setProtectedHeader({ alg: "HS256", typ: "JWT" }).setIssuer("lab-minion")
          .setSubject(material.actor_id).setAudience(input.payload.device_id).setIssuedAt(now)
          .setExpirationTime(now + input.payload.ttl_secs).setJti(jti!).sign(key);
        return { token: grant, expires_at: new Date((now + input.payload.ttl_secs) * 1000).toISOString() };
      } finally { key.fill(0); }
    }),
  };
}
