import { deviceHash, handler, rpc } from "../_shared/runtime.ts";
import { readJson, validateSync } from "../_shared/validation.ts";

Deno.serve(handler(async (request) => {
  const hash = await deviceHash(request);
  const payload = validateSync(await readJson(request));
  return await rpc("minion_device_sync", { p_token_hash: hash, p_payload: payload });
}));
