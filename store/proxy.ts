/**
 * Next 16 proxy, run before every page and route of the store.
 *
 * - Old store addresses keep working: /store and /store?q= go to / and /search, /store/{app_id} to /apps/{app_id},
 *   /apps/apps to /apps/silicon-apps, /developer/* and /docs/* to the shared developer portal, and so does everything
 *   on that portal's earlier host.
 * - A fresh CSP nonce per request, as on the developer site: script-src 'self' 'nonce-…' 'strict-dynamic'. Next puts
 *   the nonce on its own scripts; the root layout puts it on the theme boot script and the JSON-LD.
 *   No other inline script runs.
 * - x-store-path tells the layout which page it is rendering (the header marks it, and sign-in comes back to it).
 * - An app or author page the visitor cannot see is answered by the root not-found page (a 404 rendered in full on the
 *   server): one quick read of the API first, with the visitor's own session. A page that calls notFound() itself
 *   would only send an empty document for script to fill in, and the store must work without script.
 * - No telemetry: the store sends no page view events, and its quick reads tell the API not to record them
 *   (X-Apps-Telemetry: off).
 * - The four things a page needs from the API in the browser itself come through here, because they use the sign-in
 *   cookie, which belongs to this address: app pictures and videos, live events, and the start and end of signing in.
 *   The backend is told which visitor each request is for (lib/visitor.ts).
 * - Installed programs know only this address and update themselves through it: every other /v1 path, /openapi.json and
 *   the files under /.well-known (the signing keys) are passed on to the backend, and its answer comes back as it is.
 *   They sign in with a token, so the browser's cookie never goes along: no other site can act for a signed-in visitor.
 *   Every other /api path is a 404 that names the backend.
 */
import { NextResponse, type NextRequest } from "next/server";
import { appsBackendUrl, appsUrl, developersUrl, OLD_DEVELOPERS_HOST } from "./lib/endpoints";
import { PAGES_KEY_HEADER, VISITOR_HEADER, visitorHeaders } from "./lib/visitor";

const isDev = process.env.NODE_ENV === "development";
/** What browsers read from the API through this site. /v1/auth/callback is the return address Silicon Accounts knows. */
const BROWSER_PATH = /^(?:\/api(\/v1\/(?:events\/stream|auth\/login|apps\/[^/]+\/media\/[^/]+))|(\/v1\/auth\/callback))$/;
/** What installed programs call at this address. /.well-known/security.txt is this site's own page. */
const PROGRAM_PATH = /^\/(?:v1(?:\/|$)|openapi\.json$|\.well-known\/(?!security\.txt$))/;

function contentSecurityPolicy(nonce: string): string {
  return [
    "default-src 'self'",
    `script-src 'self' 'nonce-${nonce}' 'strict-dynamic'${isDev ? " 'unsafe-eval'" : ""}`,
    "style-src 'self' 'unsafe-inline'",
    "img-src 'self' https: data: blob:",
    "media-src 'self' https: blob:",
    "font-src 'self' data:",
    "connect-src 'self'",
    "object-src 'none'",
    "frame-ancestors 'none'",
    "form-action 'self'",
    "base-uri 'none'",
    "manifest-src 'self'",
  ].join("; ");
}

function redirect(request: NextRequest, location: string): NextResponse {
  return NextResponse.redirect(new URL(location, request.url), 308);
}

/** The redirects for addresses the old single-page store answered. */
function legacy(request: NextRequest): NextResponse | null {
  const { pathname, search, searchParams } = request.nextUrl;
  if (pathname === "/store" || pathname === "/store/") {
    const params = new URLSearchParams();
    for (const key of ["q", "visibility", "tag", "target", "min_level"]) {
      const value = searchParams.get(key);
      if (value && !(key === "visibility" && value === "all")) params.set(key, value);
    }
    const query = params.toString();
    return redirect(request, query ? `/?${query}` : "/");
  }
  if (pathname === "/store/apps" || pathname === "/store/apps/") return redirect(request, "/apps/silicon-apps");
  const storeApp = /^\/store\/([^/]+)\/?$/.exec(pathname);
  if (storeApp) return redirect(request, `/apps/${storeApp[1]}${search}`);
  // /apps is the All Apps gallery (2026-11-14); an old /apps?… search link still goes to the home page's search.
  if ((pathname === "/apps" || pathname === "/apps/") && search && [...searchParams.keys()].some(key => key !== "min_level")) return redirect(request, `/${search}`);
  // Search and the store's list are one page now: /search?… keeps working.
  if (pathname === "/search" || pathname === "/search/") return redirect(request, `/${search}`);
  if (/^\/apps\/apps(\/|$)/.test(pathname)) return redirect(request, pathname.replace(/^\/apps\/apps/, "/apps/silicon-apps") + search);
  if (pathname === "/developer" || pathname.startsWith("/developer/")) {
    const rest = pathname.replace(/^\/developer\/?/, "");
    const app = /^apps\/([a-z0-9_-]+)\/?$/.exec(rest);
    if (app) {
      const params = new URLSearchParams(search);
      const tab = params.get("tab");
      const section = tab && ["releases", "authors", "history"].includes(tab) ? tab : "publishing";
      params.delete("tab");
      const query = params.toString();
      return NextResponse.redirect(`${developersUrl()}/apps/${app[1]}/${section}${query ? `?${query}` : ""}`, 308);
    }
    return NextResponse.redirect(`${developersUrl()}/${rest}${search}`, 308);
  }
  if (pathname === "/docs" || pathname.startsWith("/docs/")) {
    const rest = pathname.replace(/^\/docs\/?/, "");
    return NextResponse.redirect(`${developersUrl()}/docs/apps${rest ? `/${rest}` : ""}${search}`, 308);
  }
  return null;
}

const APP_PAGE = /^\/apps\/([^/]+)\/?$/;
const AUTHOR_PAGE = /^\/authors\/([^/]+)\/?$/;

/** True when the API says this app or author page has nothing the visitor may see (404). Anything else renders. */
async function hidden(request: NextRequest): Promise<boolean> {
  if ((request.method !== "GET" && request.method !== "HEAD") || request.headers.get("rsc")) return false;
  const { pathname } = request.nextUrl;
  const app = APP_PAGE.exec(pathname);
  const author = app ? null : AUTHOR_PAGE.exec(pathname);
  if (!app && !author) return false;
  let id: string;
  try {
    id = decodeURIComponent((app ?? author)![1]);
  } catch {
    return true;
  }
  if (!/^[A-Za-z0-9_.:-]{1,100}$/.test(id)) return true;
  const headers: Record<string, string> = { Accept: "application/json", "User-Agent": "silicon-apps-store" };
  const session = request.cookies.get("apps_session")?.value;
  if (session && /^[A-Za-z0-9_-]{8,200}$/.test(session)) headers.Cookie = `apps_session=${session}`;
  Object.assign(headers, visitorHeaders(request.headers), { "X-Apps-Telemetry": "off" });
  try {
    const path = app ? `/v1/apps/${encodeURIComponent(id)}` : `/v1/authors/${encodeURIComponent(id)}?limit=1`;
    const response = await fetch(`${appsBackendUrl()}${path}`, { headers, cache: "no-store", redirect: "manual", signal: AbortSignal.timeout(5_000) });
    await response.body?.cancel();
    return response.status === 404;
  } catch {
    return false;
  }
}

export async function proxy(request: NextRequest) {
  const { pathname, search } = request.nextUrl;

  if (request.headers.get("host") === OLD_DEVELOPERS_HOST) {
    return (pathname.startsWith("/developer") && legacy(request)) || NextResponse.redirect(`${developersUrl()}${pathname}${search}`, 308);
  }

  const browserPath = BROWSER_PATH.exec(pathname);
  if (browserPath && (request.method === "GET" || request.method === "HEAD")) {
    const headers = new Headers(request.headers);
    // Only this server may say who a request is for, and a browser's sign-in is its cookie.
    for (const name of [PAGES_KEY_HEADER, VISITOR_HEADER, "Authorization"]) headers.delete(name);
    for (const [name, value] of Object.entries(visitorHeaders(request.headers))) headers.set(name, value);
    return NextResponse.rewrite(new URL(`${appsBackendUrl()}${browserPath[1] ?? browserPath[2]}${search}`), { request: { headers } });
  }
  if (PROGRAM_PATH.test(pathname)) {
    const headers = new Headers(request.headers);
    for (const name of [PAGES_KEY_HEADER, VISITOR_HEADER, "Cookie"]) headers.delete(name);
    for (const [name, value] of Object.entries(visitorHeaders(request.headers))) headers.set(name, value);
    return NextResponse.rewrite(new URL(`${appsBackendUrl()}${pathname}${search}`), { request: { headers } });
  }
  if (/^\/api(\/|$)/.test(pathname)) {
    return NextResponse.json({ error: { code: "not_found", message: `The Silicon Apps API is at ${appsBackendUrl()}.`, hint: "Update silicon-apps, or call that address." } }, { status: 404, headers: { "Cache-Control": "no-store" } });
  }

  const moved = legacy(request);
  if (moved) return moved;

  const nonce = btoa(crypto.randomUUID());
  const csp = contentSecurityPolicy(nonce);
  const requestHeaders = new Headers(request.headers);
  requestHeaders.set("x-nonce", nonce);
  requestHeaders.set("x-store-path", `${pathname}${search}`);
  requestHeaders.set("Content-Security-Policy", csp);

  // An unmatched address renders the root not-found page in full, with a 404; the visitor keeps the URL they asked for.
  const response = (await hidden(request))
    ? NextResponse.rewrite(new URL(`/__not-found${pathname}`, request.url), { request: { headers: requestHeaders } })
    : NextResponse.next({ request: { headers: requestHeaders } });
  response.headers.set("Content-Security-Policy", csp);
  response.headers.set("X-Frame-Options", "DENY");
  response.headers.set("X-Content-Type-Options", "nosniff");
  response.headers.set("Referrer-Policy", "strict-origin-when-cross-origin");
  response.headers.set("Permissions-Policy", "camera=(), microphone=(), geolocation=()");
  if (appsUrl().startsWith("https://")) response.headers.set("Strict-Transport-Security", "max-age=31536000");
  return response;
}

export const config = {
  matcher: [
    {
      // Static files set their own headers; every page and route handler comes here.
      source: "/((?!_next/static|_next/image|fonts/|favicon\\.ico|icon|apple-touch-icon|og\\.png).*)",
      missing: [
        { type: "header", key: "next-router-prefetch" },
        { type: "header", key: "purpose", value: "prefetch" },
      ],
    },
    // Always, a browser's prefetch included.
    "/v1/:path*",
    "/.well-known/:path*",
    "/openapi.json",
    "/api/:path*",
  ],
};
