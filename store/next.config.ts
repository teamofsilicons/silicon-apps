/**
 * Next.js config for apps.teamofsilicons.com, the Silicon Apps store.
 *
 * It runs on Vercel. The store server calls the Apps API at its own address (lib/endpoints.ts, read at request time).
 *
 * Elsewhere, `output: "standalone"` builds a self-contained server: `pnpm build` copies public/ and .next/static into
 * .next/standalone (scripts/standalone.mjs), which then runs with `node server.js` (PORT, HOSTNAME).
 */
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
import type { NextConfig } from "next";

const root = dirname(fileURLToPath(import.meta.url));


const nextConfig: NextConfig = {
  output: process.env.VERCEL ? undefined : "standalone",
  reactStrictMode: true,
  poweredByHeader: false,
  // Keep the listener's exact origin when the proxy rewrites (127.0.0.1 is otherwise normalized to localhost).
  skipProxyUrlNormalize: true,
  devIndicators: false,
  // AGENTS.md is written by hand; `next dev` must not create one.
  agentRules: false,
  turbopack: { root },
  outputFileTracingRoot: root,
  // Read from disk at run time by the Open Graph image routes (the llms files are bundled at build time instead).
  outputFileTracingIncludes: { "/*": ["./assets/og/*"] },
  // App logos and media are shown as they are, never fetched or resized by this server.
  images: { unoptimized: true },
  allowedDevOrigins: ["127.0.0.1"],
  // Report a problem posts a screenshot of up to 3.5 MB through a server action (components/shell/report-action.ts);
  // the default limit is 1 MB.
  experimental: { serverActions: { bodySizeLimit: "6mb" } },
};

export default nextConfig;
