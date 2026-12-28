/** Small helpers over the store's addresses (lib/endpoints.ts), all read at request time. */
import { APPS } from "./endpoints";

/** An absolute URL on the store's official address: "/apps/ring" becomes https://apps.teamofsilicons.com/apps/ring. */
export function absolute(path: string): string {
  return path === "/" ? `${APPS}/` : `${APPS}${path.startsWith("/") ? path : `/${path}`}`;
}
