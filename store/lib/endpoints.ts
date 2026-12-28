/**
 * Every teamofsilicons.com address the store calls or links to. `backend.<app>` is a service, called by this server
 * and by its pages; `<app>` is a website, opened by people. Each is read from the environment when it is used, never baked into the
 * build:
 *
 *   SILICON_APPS_BACKEND_URL   the Silicon Apps backend   [https://backend.apps.teamofsilicons.com;
 *                              http://127.0.0.1:4310 under `next dev`]
 *   SILICON_APPS_URL           this store, as browsers reach it   [https://apps.teamofsilicons.com]
 *   SILICON_ACCOUNTS_URL       the Silicon Accounts website   [https://accounts.teamofsilicons.com]
 *   SILICON_DEVELOPERS_URL     the developer website   [https://developers.teamofsilicons.com]
 *
 * Only https is accepted, except on this computer. Imports nothing, so proxy.ts can use it too.
 */
export const APPS_BACKEND = "https://backend.apps.teamofsilicons.com";
/** The store's official address: canonical links, Open Graph, JSON-LD and the sitemap always name it. */
export const APPS = "https://apps.teamofsilicons.com";
const ACCOUNTS = "https://accounts.teamofsilicons.com";
const DEVELOPERS = "https://developers.teamofsilicons.com";
export const COMPANY = "https://teamofsilicons.com";
/** The developer website's earlier host. It only redirects. */
export const OLD_DEVELOPERS_HOST = "developer.teamofsilicons.com";

const LOCAL = /^(localhost|127(\.\d{1,3}){3}|\[::1\]|[a-z0-9-]+\.localhost)$/;

function address(name: string, fallback: string): string {
  const value = process.env[name]?.trim();
  if (!value) return fallback;
  let url: URL | null = null;
  try {
    url = new URL(value);
  } catch {
    // Reported below.
  }
  if (!url || !(url.protocol === "https:" || (url.protocol === "http:" && LOCAL.test(url.hostname))) || url.username || url.password || url.search || url.hash) {
    throw new Error(`${name} must be an https:// address (http:// only on this computer) without credentials, a query or a fragment.`);
  }
  return url.href.replace(/\/+$/, "");
}

/** Where this server and its pages call the Apps API. */
export const appsBackendUrl = () => address("SILICON_APPS_BACKEND_URL", process.env.NODE_ENV === "development" ? "http://127.0.0.1:4310" : APPS_BACKEND);
export const appsUrl = () => new URL(address("SILICON_APPS_URL", APPS)).origin;
export const accountsUrl = () => address("SILICON_ACCOUNTS_URL", ACCOUNTS);
export const developersUrl = () => address("SILICON_DEVELOPERS_URL", DEVELOPERS);
