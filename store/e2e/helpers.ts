/**
 * Shared helpers for the store's e2e suite. The fixture catalog and accounts come from scripts/seed-fixture.mjs:
 * public apps (briefcase, dm, ring, remind, notes, orbit, ledgerly, silicon-accounts, silicon-apps), one private app
 * shared with c:mira (team-vault), one draft (draft-thing), fixture sessions for c:mira, si:nova and c:ada, and one
 * session that Silicon Accounts can't renew (stuck).
 * Authors who never sign in have Accounts UUIDs, so their pages (/authors/{uuid}) answer.
 */
import { expect, type APIRequestContext, type BrowserContext } from "@playwright/test";

/** The Apps API of this run, at its own address (playwright.config.ts). */
export const API = `http://127.0.0.1:${process.env.E2E_API_PORT || 4510}`;

export const SESSION_COOKIE = "silicon_apps_session";
export const SESSIONS = { mira: "e2e-mira-session", nova: "e2e-nova-session", ada: "e2e-ada-session", stuck: "e2e-stuck-session" } as const;

/** The fixture authors' UUIDs (scripts/seed-fixture.mjs). */
export const AUTHORS = {
  saket: "5a4e7c10-0000-4000-8000-000000000001",
  shubham: "5a4e7c10-0000-4000-8000-000000000002",
  growth: "5a4e7c10-0000-4000-8000-000000000003",
} as const;

/**
 * Signs a browser context in as a fixture account (APPS_DEV_AUTH=1 only), as the API's callback would. Cookies know no
 * ports, so on this computer the store and the API both receive it, as both hosts do in production.
 */
export async function signIn(context: BrowserContext, baseURL: string, who: keyof typeof SESSIONS): Promise<void> {
  await context.addCookies([{ name: SESSION_COOKIE, value: SESSIONS[who], url: baseURL, httpOnly: true, sameSite: "Lax" }]);
}

/** The page as curl sees it: server-rendered HTML, no script run. */
export async function html(request: APIRequestContext, path: string, headers: Record<string, string> = {}): Promise<string> {
  const response = await request.get(path, { headers: { Accept: "text/html", ...headers } });
  expect(response.status(), `${path} status`).toBe(200);
  expect(response.headers()["content-type"]).toContain("text/html");
  return response.text();
}

/** Visible text of <main>, tags stripped (what a reader or crawler gets without script). */
export function mainText(page: string): string {
  const main = /<main[\s\S]*?<\/main>/.exec(page)?.[0] ?? page;
  return decode(main.replace(/<script[\s\S]*?<\/script>/g, " ").replace(/<style[\s\S]*?<\/style>/g, " ").replace(/<[^>]+>/g, " ")).replace(/\s+/g, " ");
}

function decode(text: string): string {
  return text
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#x27;|&#39;/g, "'");
}

/** Every <meta> name or property with its content. */
export function metaOf(page: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const tag of page.match(/<meta\s[^>]*>/g) ?? []) {
    const key = /(?:name|property)="([^"]+)"/.exec(tag)?.[1];
    const content = /content="([^"]*)"/.exec(tag)?.[1];
    if (key && content !== undefined && !(key in out)) out[key] = decode(content);
  }
  const title = /<title>([^<]*)<\/title>/.exec(page)?.[1];
  if (title) out.title = decode(title);
  const canonical = /<link rel="canonical" href="([^"]+)"/.exec(page)?.[1];
  if (canonical) out.canonical = canonical;
  return out;
}

type Node = Record<string, unknown>;

/** Every JSON-LD node on the page; each script must parse as JSON. */
export function jsonLd(page: string): Node[] {
  const nodes: Node[] = [];
  for (const match of page.matchAll(/<script type="application\/ld\+json"[^>]*>([\s\S]*?)<\/script>/g)) {
    const data = JSON.parse(match[1]) as Node;
    expect(data["@context"]).toBe("https://schema.org");
    nodes.push(...((data["@graph"] as Node[]) ?? [data]));
  }
  return nodes;
}

export const typesOf = (nodes: Node[]) => nodes.map(node => String(node["@type"]));

/**
 * The checks every public page passes: the shell (the top bar, the sidebar with its search form and section list, one
 * <main>), one h1, the meta set and the site-wide JSON-LD. A page with a canonical address also names it as og:url.
 */
export function expectPageBasics(page: string, { canonical, indexed = true }: { canonical?: string; indexed?: boolean } = {}): Record<string, string> {
  expect(page).toMatch(/<html lang="en"/);
  expect(page.match(/<header[\s>]/g)?.length ?? 0).toBeGreaterThanOrEqual(1);
  expect(page).toMatch(/<aside [^>]*aria-label="Sidebar"/);
  expect(page).toMatch(/<nav [^>]*aria-label="Store sections"/);
  expect(page).toMatch(/<form [^>]*role="search"/);
  expect(page.match(/<main[\s>]/g)).toHaveLength(1);
  expect(page.match(/<h1[\s>]/g)).toHaveLength(1);
  const meta = metaOf(page);
  for (const key of ["title", "description", "og:title", "og:description", "og:image", "og:type", "og:site_name", "twitter:card"]) {
    expect(meta[key], `meta ${key}`).toBeTruthy();
  }
  expect(meta["twitter:card"]).toBe("summary_large_image");
  expect(meta.description.length).toBeLessThanOrEqual(200);
  if (canonical) {
    expect(meta.canonical).toBe(canonical);
    expect(meta["og:url"]).toBe(canonical);
  }
  expect(meta.robots ?? "index, follow").toContain(indexed ? "index" : "noindex");
  if (indexed) expect(meta.robots ?? "index").not.toContain("noindex");
  const types = typesOf(jsonLd(page));
  expect(types).toContain("Organization");
  expect(types).toContain("WebSite");
  // Never an em dash or en dash in what we write.
  expect(mainText(page)).not.toMatch(/[\u2013\u2014]/);
  return meta;
}
