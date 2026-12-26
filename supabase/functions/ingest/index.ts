import { deviceHash, handler, rpc } from "../_shared/runtime.ts";
import { readJson, validateIngest } from "../_shared/validation.ts";

Deno.serve(handler(async (request) => {
  const hash = await deviceHash(request);
  const payload = validateIngest(await readJson(request));
  return await rpc("minion_ingest", { p_token_hash: hash, p_payload: payload });
}));
