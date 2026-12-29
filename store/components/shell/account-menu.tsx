/**
 * The signed-in account at the foot of the sidebar: Silicon UI's AccountMenu (0.7.1) in the Switcher layout Anil picked
 * for Accounts and the store (2026-11-28). A native popover, so it opens without script. No head: the first row says
 * who is signed in.
 *
 * The store knows only its own session's account (the Apps API's /v1/session), not every account signed in on this
 * browser (that list is Silicon Accounts' own), so the switcher lists the current account alone, ticked. Add another
 * account opens Accounts' sign-in asking for a fresh sign-in (prompt=login), Your accounts opens Accounts' Your accounts
 * page, both in a new tab, and Sign Out is a form post to the Apps API (`signOut`), which ends the session and comes back
 * to this page.
 */
import { LogOut, UserRoundPlus, UsersRound } from "lucide-react";
import { AccountMenu as Menu, AccountMenuAvatar, AccountMenuItem, AccountMenuSeparator } from "@teamofsilicons/silicon-ui/account-menu";
import { safeImage } from "@/lib/format";
import { LINKS } from "@/lib/site";
import type { Account } from "@/lib/types";
import styles from "./sidebar.module.css";

const ICON = { size: 16, strokeWidth: 2, "aria-hidden": true } as const;

export function AccountMenu({ account, path, signOut, id, presentation }: { account: Account; path: string; signOut: string; id: string; presentation: "menu" | "list" }) {
  const name = account.display_name || account.id;
  const photo = safeImage(account.pfp_url);
  return (
    <Menu id={`${id}-account`} name={name} avatarSrc={photo} showIdentity={false} presentation={presentation}>
      <AccountMenuItem icon={<AccountMenuAvatar name={name} src={photo} />} description={account.id} current>{name}</AccountMenuItem>
      <AccountMenuSeparator />
      <AccountMenuItem href={`${LINKS.accounts}/sign-in?prompt=login`} target="_blank" rel="noopener noreferrer" icon={<UserRoundPlus {...ICON} />}>Add another account</AccountMenuItem>
      <AccountMenuItem href={`${LINKS.accounts}/linked-accounts`} target="_blank" rel="noopener noreferrer" icon={<UsersRound {...ICON} />}>Your accounts</AccountMenuItem>
      <form method="post" action={signOut} className={styles.signOut}>
        {/* eslint-disable-next-line no-restricted-syntax -- this posts to the API, not to a server action, so where to come back is a plain field */}
        <input type="hidden" name="return_to" value={path} />
        <AccountMenuItem type="submit" icon={<LogOut {...ICON} />}>Sign Out</AccountMenuItem>
      </form>
    </Menu>
  );
}
