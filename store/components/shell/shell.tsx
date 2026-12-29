/**
 * The store's frame: Silicon UI's AppShell (0.8.0), the account site's shell. From 900px, the full-height sidebar beside
 * the page box (the only thing that scrolls), its width in three steps by dragging the box's left edge; dragged narrower
 * than the first step, or with ⌘B (Ctrl B elsewhere), it folds into the rail, its icons alone with the words in a tip
 * (the docs site's sidebar, 2026-11-29); both remembered in this browser. Under 900px, a top bar with the wordmark and a menu button that opens the same sidebar in a sheet
 * from the bottom (a native popover until script runs, so it works without script).
 *
 * The sidebar: the wordmark, then search (a plain GET form to the home page, so Enter searches with or without script:
 * a content search, not a command palette), the sections (Home and All Apps, then the categories under a small label),
 * then at its foot the profile (the signed-in account, which opens the account menu, account-menu.tsx, with Sign Out;
 * or Sign In), over a hairline the other sites as small grey chips and Report a problem, which opens its dialog
 * (report.tsx). Server-rendered; links are plain links, so every page is a full HTML document.
 */
import type { ReactNode } from "react";
import { House, LayoutGrid } from "lucide-react";
import { AppShell } from "@teamofsilicons/silicon-ui/app-shell";
import { Button } from "@teamofsilicons/silicon-ui/button";
import { ButtonLink } from "@teamofsilicons/silicon-ui/button-link";
import { NavItem, NavList } from "@teamofsilicons/silicon-ui/nav-list";
import { CategoryIcon } from "@/components/parts/category-icon";
import { BrandGlyph } from "@/components/site/brand";
import { CATEGORIES } from "@/lib/categories";
import { appsBackendUrl } from "@/lib/endpoints";
import { signInHref } from "@/lib/session";
import { LINKS } from "@/lib/site";
import type { Account } from "@/lib/types";
import { AccountSlot } from "./account-slot";
import { StoreLinks } from "./links";
import { REPORT_ID, ReportDialog, ReportNotice } from "./report";
import { minimumLevel } from "@/lib/friendliness";
import { SearchInput } from "./search-field";
import { SessionNotice } from "./session-notice";
import styles from "./sidebar.module.css";

const ICON = { size: 16, strokeWidth: 2, "aria-hidden": true } as const;

/** What the visitor searched for, when the page is a search: the field keeps it. */
function queryOf(path: string): string {
  const [pathname, query = ""] = path.split("?");
  return pathname === "/" ? (new URLSearchParams(query).get("q") ?? "").slice(0, 200) : "";
}

function Brand() {
  return (
    <a href="/" data-sq="surface" className={styles.brand} aria-label="Team of Silicons Apps, home">
      <span className={styles.brandMark} aria-hidden="true"><BrandGlyph /></span>
      {/* The account site's wordmark (Team of Silicons Accounts), with this product's name. */}
      <span className={styles.brandText} aria-hidden="true">
        Team of Silicons <b className={styles.brandProduct}>Apps</b>
      </span>
    </a>
  );
}

/** The mark alone, for the rail's head: the same link home. */
function BrandMark() {
  return (
    <a href="/" data-sq="surface" className={styles.brand} aria-label="Team of Silicons Apps, home">
      <span className={styles.brandMark} aria-hidden="true"><BrandGlyph /></span>
    </a>
  );
}

function Sections({ path }: { path: string }) {
  const pathname = path.split("?")[0];
  return (
    <div className={styles.sections}>
      <NavList label="Store sections">
        <NavItem href="/" icon={<House {...ICON} />} active={pathname === "/"}>Home</NavItem>
        <NavItem href="/apps" icon={<LayoutGrid {...ICON} />} active={pathname === "/apps"}>All Apps</NavItem>
      </NavList>
      {/* The categories (lib/categories.ts), each its own page; the one open is marked. */}
      <div className={styles.group}>
        <span className={styles.groupLabel}>Categories</span>
        <NavList label="Categories">
          {CATEGORIES.map(category => (
            <NavItem key={category.id} href={`/categories/${category.id}`} icon={<CategoryIcon id={category.id} />} active={pathname === `/categories/${category.id}`}>{category.title}</NavItem>
          ))}
        </NavList>
      </div>
    </div>
  );
}

/** `unchecked`: the visitor has a session that could not be confirmed (lib/session.ts), which the page says at its top. */
export function Shell({ path, account, unchecked = false, children }: { path: string; account: Account | null; unchecked?: boolean; children: ReactNode }) {
  const minimum = minimumLevel(new URLSearchParams(path.split("?")[1]).get("min_level") ?? "");
  return (
    <StoreLinks>
      <AppShell
        className={styles.shell}
        brand={<Brand />}
        brandMark={<BrandMark />}
        rail
        search={
          <form method="get" action="/" role="search" aria-label="Search apps">
            {/* eslint-disable-next-line no-restricted-syntax -- preserve the selected level on a plain GET search without a visible field */}
            {minimum && <input type="hidden" name="min_level" value={minimum} />}
            <SearchInput defaultValue={queryOf(path)} />
          </form>
        }
        nav={<Sections path={path} />}
        account={account ? (
          <AccountSlot account={account} path={path} signOut={`${appsBackendUrl()}/v1/auth/logout`} />
        ) : (
          <ButtonLink href={signInHref(path)} variant="secondary" size="sm" rel="nofollow" className={styles.wide}>Sign In</ButtonLink>
        )}
        links={
          <>
            <ButtonLink href={LINKS.developers} variant="soft" size="xs" target="_blank" rel="noopener noreferrer">Developers</ButtonLink>
            <ButtonLink href={LINKS.appsDocs} variant="soft" size="xs" target="_blank" rel="noopener noreferrer">Docs</ButtonLink>
            <Button variant="soft" size="xs" popoverTarget={REPORT_ID} aria-haspopup="dialog">Report a problem</Button>
          </>
        }
        storageKey="store.sidebar-step"
      >
        {unchecked && <SessionNotice />}
        <ReportNotice path={path} />
        {children}
      </AppShell>
      <ReportDialog path={path} signedIn={Boolean(account)} />
    </StoreLinks>
  );
}
