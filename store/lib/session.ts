/**
 * The visitor's session. The API's browser sign-in (/v1/auth/login, reached through /sign-in) sets the HttpOnly
 * session cookie (lib/visitor.ts) for its own host and this one; the store sends it along when it reads the API to draw
 * a page for the visitor, and never shows it to page scripts.
 */
import { cache } from "react";
import { cookies } from "next/headers";
import { api, ApiError } from "./api";
import type { Account, Session } from "./types";
import { SESSION_COOKIE } from "./visitor";

/**
 * Who this request is from: the signed-in Carbon or Silicon, or null. One API call per request at most.
 *
 * `unchecked`: the browser has a session, but the API or Silicon Accounts could not confirm it just now. That is no
 * evidence that this browser signed out, so the cookie stays. The page opens as for a signed-out visitor, with a notice
 * (components/shell/session-notice.tsx). It must never throw: the root layout asks, and no error page can catch that.
 */
export const getVisitor = cache(async (): Promise<{ account: Account | null; unchecked: boolean }> => {
  const jar = await cookies();
  if (!jar.get(SESSION_COOKIE)?.value) return { account: null, unchecked: false };
  try {
    const session = await api<Session>("/v1/session", { timeoutMs: 25_000 });
    return { account: session.authenticated ? session.account : null, unchecked: false };
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) return { account: null, unchecked: false };
    console.error("The visitor's session could not be checked:", error instanceof ApiError ? `${error.status} ${error.code}` : "unexpected answer");
    return { account: null, unchecked: true };
  }
});

/** The signed-in Carbon or Silicon for this request, or null when nobody is or it could not be checked. */
export const getAccount = async (): Promise<Account | null> => (await getVisitor()).account;

/** Sign in through Silicon Accounts and come back to `returnTo` (a local path) on this store. */
export function signInHref(returnTo = "/"): string {
  const local = returnTo.startsWith("/") && !returnTo.startsWith("//") ? returnTo : "/";
  return `/sign-in?return_to=${encodeURIComponent(local)}`;
}
