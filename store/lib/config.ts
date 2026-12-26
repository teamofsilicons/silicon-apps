/** Small helpers over the store's addresses (lib/endpoints.ts), all read at request time. */
import { APPS, appsUrl } from "./endpoints";

/** Cookies the store sets itself are Secure when the store is served over https. */
export function secureCookies(): boolean {
  return appsUrl().startsWith("https://");
}

/** An absolute URL on the store's official address: "/apps/ring" becomes https://apps.teamofsilicons.com/apps/ring. */
export function absolute(path: string): string {
  return path === "/" ? `${APPS}/` : `${APPS}${path.startsWith("/") ? path : `/${path}`}`;
}
