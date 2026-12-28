/**
 * Who a call to the Apps API is for, so the API counts each visitor's requests and not this server's. The API believes
 * it only next to the secret both sides share (SILICON_APPS_PAGES_KEY, at least 32 random characters); on one computer
 * the loopback address is enough. The key goes to the backend and nowhere else.
 */
/** The API sets it (HttpOnly) for this host and its own, so this server can draw pages for a signed-in visitor. */
export const SESSION_COOKIE = "silicon_apps_session";
export const PAGES_KEY_HEADER = "X-Apps-Pages-Key";
export const VISITOR_HEADER = "X-Apps-Visitor";

export function visitorHeaders(incoming: Headers): Record<string, string> {
  const out: Record<string, string> = {};
  const key = process.env.SILICON_APPS_PAGES_KEY?.trim();
  if (key) out[PAGES_KEY_HEADER] = key;
  // The host in front of this server (Vercel, or a local proxy) sets X-Forwarded-For to the visitor's address.
  const address = incoming.get("x-forwarded-for")?.split(",")[0]?.trim();
  if (address && /^[0-9a-fA-F:.]{2,45}$/.test(address)) {
    out["X-Forwarded-For"] = address;
    if (key) out[VISITOR_HEADER] = address;
  }
  return out;
}
