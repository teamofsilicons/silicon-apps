"use client";
/**
 * The account menu in AppShell's account slot. Without script AppShell draws the sidebar twice (beside the page and in
 * the phone menu), so the menu's popover id follows where it is drawn. The menu itself (account-menu.tsx) stays a
 * native popover, so it opens without script.
 */
import type { Account } from "@/lib/types";
import { useAppShell } from "@teamofsilicons/silicon-ui/app-shell";
import { AccountMenu } from "./account-menu";

export function AccountSlot({ account, path }: { account: Account; path: string }) {
  const { place } = useAppShell();
  return <AccountMenu account={account} path={path} id={place} />;
}
