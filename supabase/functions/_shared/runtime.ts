import { createClient } from "npm:@supabase/supabase-js@2.49.8";
import { InvalidInput } from "./validation.ts";

export class HttpError extends Error {
  constructor(public status: number, message: string) { super(message); }
}
export function backend() {
  const url = Deno.env.get("SUPABASE_URL"); const key = Deno.env.get("SUPABASE_SERVICE_ROLE_KEY");
  if (!url || !key) throw new HttpError(503, "Backend configuration unavailable");
  return createClient(url, key, {
    auth: { persistSession: false, autoRefreshToken: false },
    global: { fetch: (input, init) => fetch(input, { ...init, signal: init?.signal ?? AbortSignal.timeout(10_000) }) },
  });
}
export function bearer(request: Request): string {
  const header = request.headers.get("authorization");
  if (!header || !/^Bearer [A-Za-z0-9_.-]+$/.test(header) || header.length > 8192) throw new HttpError(401, "Authentication required");
  return header.slice(7);
}
export async function userId(request: Request): Promise<string> {
  const token = bearer(request);
  const { data, error } = await backend().auth.getUser(token);
  if (error || !data.user) throw new HttpError(401, "Invalid user session");
  return data.user.id;
}
export async function sha256(value: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value)));
  return Array.from(digest, (b) => b.toString(16).padStart(2, "0")).join("");
}
export async function deviceHash(request: Request): Promise<string> {
  const token = bearer(request);
  if (!/^[A-Za-z0-9_-]{43}$/.test(token)) throw new HttpError(401, "Invalid device credential");
  // No secret comparisons in JavaScript: a fixed-length SHA-256 digest is an indexed database lookup.
  return await sha256(token);
}
export function randomToken(bytes: number): string {
  return btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(bytes)))).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}
export async function rpc(name: string, args: Record<string, unknown>, registration = false, signal?: AbortSignal): Promise<unknown> {
  const { data, error } = await backend().rpc(name, args).abortSignal(signal ?? AbortSignal.timeout(10_000));
  if (error) {
    if (error.code === "28000") throw new HttpError(401, "Invalid or expired credential");
    if (error.code === "42501") throw new HttpError(403, "Forbidden");
    if (error.code === "54000") throw new HttpError(429, "Rate limit exceeded");
    if (error.code === "P0002") throw new HttpError(404, "Not found");
    if (error.code === "LM409") throw new HttpError(409, "Command identity conflict");
    if (registration && error.code === "23505") throw new HttpError(409, "Device name already in use");
    if (["P0001", "23505", "23514", "22P02", "22007", "22008", "22003"].includes(error.code)) throw new HttpError(400, "Request rejected");
    throw new HttpError(503, "Database operation unavailable");
  }
  return data;
}
export function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff" } });
}
export function handler(action: (request: Request) => Promise<unknown>): (request: Request) => Promise<Response> {
  return async (request) => {
    if (request.method !== "POST") return new Response(null, { status: 405, headers: { Allow: "POST" } });
    try { return json(await action(request)); }
    catch (error) {
      if (error instanceof HttpError) return json({ error: error.message }, error.status);
      if (error instanceof InvalidInput) return json({ error: error.message }, 400);
      // Never echo database diagnostics, bearer tokens, enrollment codes, or grant keys.
      return json({ error: "Internal operation failed" }, 500);
    }
  };
}
