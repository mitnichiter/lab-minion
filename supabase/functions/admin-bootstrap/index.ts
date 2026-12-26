import { adminHandlers } from "../_shared/admin.ts";

Deno.serve(adminHandlers().bootstrap);
