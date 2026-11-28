"use client";
/**
 * The search field: Silicon UI's SearchField (its glass, its clear button), holding what is typed so the form can send
 * it as `q`. Its label is read, not shown. Server-rendered with the current search, so without script it is a plain
 * search field in a GET form. Without script AppShell draws the sidebar twice (beside the page and in the phone menu),
 * so the field's id follows where it is drawn.
 */
import { useState } from "react";
import { useAppShell } from "@teamofsilicons/silicon-ui/app-shell";
import { SearchField } from "@teamofsilicons/silicon-ui/search-field";

export function SearchInput({ defaultValue = "", label = "Search apps" }: { defaultValue?: string; label?: string }) {
  const { place } = useAppShell();
  const [value, setValue] = useState(defaultValue);
  return (
    <SearchField
      id={`${place}-q`}
      name="q"
      label={label}
      hideLabel
      value={value}
      onValueChange={setValue}
      placeholder="Search apps"
      autoComplete="off"
      spellCheck={false}
      enterKeyHint="search"
      maxLength={200}
      aria-keyshortcuts="/"
    />
  );
}
