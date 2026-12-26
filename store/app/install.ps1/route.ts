/** GET /install.ps1: the bootstrap script for Windows, exactly as scripts/install.ps1 at the repository's root. */
import { INSTALL_PS1 } from "@/lib/agent/generated/installers";
import { publicResponse } from "@/lib/server/public-response";

export function GET(request: Request) {
  return publicResponse(request, INSTALL_PS1, { type: "text/plain; charset=utf-8", headers: { "Cache-Control": "no-cache" } });
}

export const HEAD = GET;
