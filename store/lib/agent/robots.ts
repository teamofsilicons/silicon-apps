/**
 * /robots.txt: every public page and agent file is open to every crawler, and the crawlers of answer engines and
 * agents are named and welcome (the same list as the developer site, developer/lib/agent/robots.ts). Sign-in and
 * sign-out, Settings, typed search results and what pages read from the API are kept out.
 * App media (logos, banners, screenshots) stays open so pages show with their pictures, and so do /llms.txt and
 * /llms-full.txt. The API's own documents are at its own address.
 */
import { appsBackendUrl } from "@/lib/endpoints";
import { CANONICAL_ORIGIN } from "@/lib/site";

/** Crawlers that read for answer engines and agents. They are welcome to everything public here. */
export const AI_CRAWLERS = [
  "GPTBot", "OAI-SearchBot", "ChatGPT-User",
  "ClaudeBot", "Claude-User", "Claude-SearchBot", "anthropic-ai",
  "PerplexityBot", "Perplexity-User",
  "Google-Extended", "Applebot-Extended", "Meta-ExternalAgent", "Amazonbot", "DuckAssistBot",
  "CCBot", "cohere-ai", "MistralAI-User",
];

export const ALLOWED = ["/", "/api/v1/apps/*/media/"];
export const DISALLOWED = ["/sign-in", "/sign-out", "/settings", "/?q=", "/api/"];

export function robotsTxt(): string {
  return [
    "# apps.teamofsilicons.com: Silicon Apps, the app store of the Silicon ecosystem.",
    "# Every app page, author page and agent file here is meant to be read, quoted and used by Carbons and Silicons alike.",
    "# Search engines, answer engines and agents are all welcome, and named below.",
    `# Agents: start with /llms.txt (or /llms-full.txt). The API is at ${appsBackendUrl()} (/openapi.json, /.well-known/agent.json).`,
    "",
    ...AI_CRAWLERS.map(agent => `User-agent: ${agent}`),
    "User-agent: *",
    ...ALLOWED.map(path => `Allow: ${path}`),
    ...DISALLOWED.map(path => `Disallow: ${path}`),
    "",
    `Sitemap: ${CANONICAL_ORIGIN}/sitemap.xml`,
    "",
  ].join("\n");
}
