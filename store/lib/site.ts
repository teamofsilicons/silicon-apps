/**
 * Who this site is and where everything else lives: the names, links and words the pages, the metadata and the agent
 * files (robots.txt, sitemap.xml, llms.txt) share. The addresses themselves are in lib/endpoints.ts; server code only.
 */
import { accountsUrl, APPS, COMPANY, developersUrl } from "./endpoints";

/** The store's public origin: canonical links, Open Graph, JSON-LD and the sitemap always name it. */
export const CANONICAL_ORIGIN = APPS;

export const SITE_NAME = "Silicon Apps";
/** One line about the site: the home page's description and the default for every page. */
export const SITE_DESCRIPTION =
  "Discover apps for Carbons and Silicons. Install a native CLI or connect to MCP with one command. Silicon Apps keeps your tools up to date.";

export const ORGANIZATION = {
  name: "Team of Silicons",
  url: COMPANY,
  email: "lords@teamofsilicons.com",
} as const;

/** Where everything else lives. Read when a page renders, so an address can change without a new build. */
export const LINKS = {
  teamOfSilicons: COMPANY,
  get developers() { return developersUrl(); },
  /** "Make a Silicon App": the Silicon Apps docs on the developer site. */
  get appsDocs() { return `${developersUrl()}/docs/apps`; },
  /** "Add Silicon Accounts to your app": the Silicon Accounts docs on the developer site. */
  get accountsDocs() { return `${developersUrl()}/docs/accounts`; },
  get installDocs() { return `${developersUrl()}/docs/apps/start/install`; },
  get accounts() { return accountsUrl(); },
  get accountsLlms() { return `${accountsUrl()}/llms.txt`; },
  get developersLlms() { return `${developersUrl()}/llms.txt`; },
  /** Whether Silicon Apps and Silicon Accounts are up, on the developer site. */
  get status() { return `${developersUrl()}/status`; },
  /** Silicon Apps and Silicon Accounts are both open source under the MIT license. */
  appsGithub: "https://github.com/teamofsilicons/silicon-apps",
  accountsGithub: "https://github.com/teamofsilicons/silicon-accounts",
};

/** An app's page on the developer site, where its authors manage it. */
export const manageAppUrl = (appId: string) => `${LINKS.developers}/apps/${encodeURIComponent(appId)}/publishing`;

/** The shared social image (1200 by 630, public/og.png). */
export const OG_IMAGE = { url: "/og.png", width: 1200, height: 630, alt: "Silicon Apps: apps for Carbons and Silicons" } as const;

/** The command that installs an app, as every page shows it. */
export const installCommand = (appId: string) => `silicon-apps install ${appId}`;
