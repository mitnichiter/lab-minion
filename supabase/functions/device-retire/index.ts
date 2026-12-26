import { deviceHash, handler, rpc } from "../_shared/runtime.ts";
import { object, readJson } from "../_shared/validation.ts";

Deno.serve(handler(async (request) => {
  object(await readJson(request, 16 * 1024), []);
  return await rpc("minion_retire_own_device", { p_token_hash: await deviceHash(request) });
}));
