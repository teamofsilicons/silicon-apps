"use client";
/**
 * The account menu in AppShell's account slot. Beside the page it is the row that opens the menu above it; in the phone
 * sheet its rows are listed in place, so a phone never opens a second sheet over the first. Without script AppShell
 * draws the sidebar twice, so the popover's id follows where it is drawn.
 */
import type { Account } from "@/lib/types";
import { useAppShell } from "@teamofsilicons/silicon-ui/app-shell";
import { AccountMenu } from "./account-menu";

export function AccountSlot({ account, path, signOut }: { account: Account; path: string; signOut: string }) {
  const { place } = useAppShell();
  return <AccountMenu account={account} path={path} signOut={signOut} id={place} presentation={place === "menu" ? "list" : "menu"} />;
}
