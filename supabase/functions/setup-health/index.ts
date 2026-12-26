import { bearer, handler, HttpError, rpc, sha256 } from "../_shared/runtime.ts";
import { object, readJson } from "../_shared/validation.ts";

const REGISTRATION_KEY = /^[A-Za-z0-9_-]{43}$/;
Deno.serve(handler(async (request) => {
  object(await readJson(request, 16 * 1024), []);
  const key = bearer(request);
  if (!REGISTRATION_KEY.test(key)) throw new HttpError(401, "Invalid registration credential");
  return await rpc("minion_setup_health", { p_key_hash: await sha256(key) });
}));
