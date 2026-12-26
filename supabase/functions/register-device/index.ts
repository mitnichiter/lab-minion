import { bearer, handler, randomToken, rpc, sha256, HttpError } from "../_shared/runtime.ts";
import { validateRegisterDevice, readJson } from "../_shared/validation.ts";

const REGISTRATION_KEY = /^[A-Za-z0-9_-]{43}$/;
Deno.serve(handler(async (request) => {
  const key = bearer(request);
  if (!REGISTRATION_KEY.test(key)) throw new HttpError(401, "Invalid registration credential");
  const p_key_hash = await sha256(key);
  await rpc("minion_setup_health", { p_key_hash });
  const input = validateRegisterDevice(await readJson(request, 24 * 1024));
  const device_token = randomToken(32);
  const result = await rpc("minion_register_device", {
    p_key_hash, p_device: input.device_id, p_name: input.device_name,
    p_lan_secret: input.lan_secret_base64, p_token_hash: await sha256(device_token),
    p_tls_certificate_pem: input.tls_certificate_pem,
  }, true) as { device_id: string; lab_id: string };
  return { ...result, device_token };
}));
