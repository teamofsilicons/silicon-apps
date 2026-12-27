/**
 * The store server's only way to the Apps API. Pages and server actions call it with the visitor's own session: the
 * browser's HttpOnly `apps_session` cookie (set by the API's /v1/auth/callback through this same site) is forwarded and
 * nothing else. Browser JavaScript never sees a token.
 *
 * Mutations carry the store's public Origin (the API checks it against APPS_ALLOWED_ORIGINS whenever a session cookie
 * is present) and an Idempotency-Key. Server actions are only reached after Next has checked that the form was posted
 * from this origin, so forwarding the Origin is not a way around the API's CSRF check.
 */
import { cookies, headers } from "next/headers";
import { appsBackendUrl, appsUrl } from "./endpoints";
import type { ApiErrorBody } from "./types";
import { visitorHeaders } from "./visitor";

export const SESSION_COOKIE = "apps_session";

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly hint?: string;
  constructor(status: number, body: ApiErrorBody | null, fallback?: string) {
    super(body?.error?.message || fallback || `The Apps service answered HTTP ${status}.`);
    this.status = status;
    this.code = body?.error?.code || (status === 0 ? "api_unavailable" : "request_failed");
    this.hint = body?.error?.hint;
  }
}

type Options = {
  method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  body?: unknown;
  idempotencyKey?: string;
  /** Leave the visitor's session out (public reads, sitemap). */
  anonymous?: boolean;
  timeoutMs?: number;
};

/** The store records no telemetry: every call tells the API not to (X-Apps-Telemetry: off). */
async function callerHeaders(anonymous: boolean): Promise<Record<string, string>> {
  const out: Record<string, string> = { "X-Apps-Telemetry": "off" };
  try {
    const jar = await cookies();
    if (!anonymous) {
      const session = jar.get(SESSION_COOKIE)?.value;
      if (session && /^[A-Za-z0-9_-]{8,200}$/.test(session)) out.Cookie = `${SESSION_COOKIE}=${session}`;
    }
    Object.assign(out, visitorHeaders(await headers()));
  } catch {
    // Outside a request (build time): no visitor to forward.
  }
  return out;
}

/** Why a call got no answer, for the log: ENOTFOUND, ECONNREFUSED, TimeoutError. Never an address or a header. */
function unreachable(error: unknown): string {
  if (!(error instanceof Error)) return "unknown";
  const code = (error.cause as { code?: unknown } | undefined)?.code;
  return typeof code === "string" ? code : error.name;
}

export async function api<T>(path: string, options: Options = {}): Promise<T> {
  const method = options.method || "GET";
  const headersOut: Record<string, string> = {
    Accept: "application/json",
    "User-Agent": "silicon-apps-store",
    ...(await callerHeaders(Boolean(options.anonymous))),
  };
  let body: string | undefined;
  if (method !== "GET") {
    headersOut.Origin = appsUrl();
    headersOut["Idempotency-Key"] = options.idempotencyKey || crypto.randomUUID();
    headersOut["Content-Type"] = "application/json";
    body = JSON.stringify(options.body ?? {});
  }
  const send = () =>
    fetch(`${appsBackendUrl()}${path}`, {
      method,
      headers: headersOut,
      body,
      cache: "no-store",
      redirect: "manual",
      signal: AbortSignal.timeout(options.timeoutMs ?? 10_000),
    });
  let response: Response;
  try {
    // A read that could not connect is tried once more. One that ran out of time is not: the visitor waited already.
    response = await send().catch(async (error: unknown) => {
      const reason = unreachable(error);
      if (method !== "GET" || reason === "TimeoutError") throw error;
      console.warn(`The Apps API could not be reached (${reason}), trying once more.`);
      await new Promise(done => setTimeout(done, 200));
      return send();
    });
  } catch (error) {
    console.error(`The Apps API could not be reached (${unreachable(error)}).`);
    throw new ApiError(0, null, "We could not reach the Apps service. Try again in a moment.");
  }
  const text = await response.text();
  let payload: unknown = null;
  try {
    payload = text ? JSON.parse(text) : null;
  } catch {
    payload = null;
  }
  if (response.ok) return payload as T;
  // While Silicon Accounts can't renew a session, the API refuses every call that carries it. What everybody may see is
  // still there without it. The session's own check must fail (lib/session.ts), and a change is never sent twice.
  if (method === "GET" && headersOut.Cookie && path !== "/v1/session" && [502, 503].includes(response.status)) {
    return api<T>(path, { ...options, anonymous: true });
  }
  throw new ApiError(response.status, payload as ApiErrorBody | null);
}

/** A read that answers null on 404 instead of throwing (missing or not visible to this visitor). */
export async function apiOrNull<T>(path: string, options: Options = {}): Promise<T | null> {
  try {
    return await api<T>(path, options);
  } catch (error) {
    if (error instanceof ApiError && error.status === 404) return null;
    throw error;
  }
}

/** Loose on purpose: the API owns the real rule and answers 404 for anything else. */
export const APP_ID_PATTERN = /^[A-Za-z0-9_.-]{1,100}$/;
