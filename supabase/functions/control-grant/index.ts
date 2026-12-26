import { SignJWT } from "npm:jose@6.0.11";
import { handler, rpc, userId } from "../_shared/runtime.ts";
import { readJson, validateGrant } from "../_shared/validation.ts";

Deno.serve(handler(async (request) => {
  const actor = await userId(request);
  const input = validateGrant(await readJson(request));
  const jti = crypto.randomUUID();
  const material = await rpc("minion_grant_material", { p_actor: actor, p_device: input.device_id, p_scopes: input.scopes, p_ttl: input.ttl_secs, p_jti: jti }) as { lan_secret_base64: string };
  const key = Uint8Array.from(atob(material.lan_secret_base64), (c) => c.charCodeAt(0));
  if (key.byteLength !== 32) throw new Error("Invalid signing key configuration");
  const now = Math.floor(Date.now() / 1000);
  const token = await new SignJWT({ scopes: input.scopes }).setProtectedHeader({ alg: "HS256", typ: "JWT" }).setIssuer("lab-minion").setSubject(actor).setAudience(input.device_id).setIssuedAt(now).setExpirationTime(now + input.ttl_secs).setJti(jti).sign(key);
  key.fill(0);
  return { token, expires_at: new Date((now + input.ttl_secs) * 1000).toISOString(), jti };
}));
