/** GET /install.sh: the bootstrap script for Unix, exactly as scripts/install.sh at the repository's root. */
import { INSTALL_SH } from "@/lib/agent/generated/installers";
import { publicResponse } from "@/lib/server/public-response";

export function GET(request: Request) {
  return publicResponse(request, INSTALL_SH, { type: "text/plain; charset=utf-8", headers: { "Cache-Control": "no-cache" } });
}

export const HEAD = GET;
