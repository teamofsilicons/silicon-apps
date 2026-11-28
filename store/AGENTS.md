# The Silicon Apps store: notes for AI agents

What the store is and how to run it: [README.md](README.md).

## Silicon UI (the design system)

Build every screen with `@teamofsilicons/silicon-ui`. Rules: https://github.com/teamofsilicons/silicon-ui/blob/main/docs/rules.md

- Before writing UI, read `node_modules/@teamofsilicons/silicon-ui/components.json` (every component, its import
  path and exports) and the component's types in `node_modules/@teamofsilicons/silicon-ui/components/<name>/`.
  Live previews: https://ui.teamofsilicons.com/<name>.
- Import components from `@teamofsilicons/silicon-ui/<name>`. Never write a raw <button>, <input>, <select>,
  <textarea> or <dialog>; never copy, patch or restyle a component; never import its .module.css.
- In CSS, spacing, radius, colour and font-size come from tokens: var(--space-*), var(--radius-*), var(--…colour…),
  var(--text-*). No raw px, rem, hex, rgb() or oklch() for those. A z-index of 10 or more is a var(--layer-*) token;
  the app's own header, sidebar and toolbars stay below var(--layer-overlay).
- The frame holds still: wrap the app in AppShell (`@teamofsilicons/silicon-ui/app-shell`). The page's content
  goes in its page box (its children), the one thing that scrolls content; long sidebar lists go in its `nav` slot,
  which scrolls while the brand, search and account stay put. Never put overflow or a vh height on html, body,
  :root or a wrapper of your own; for a scroller inside a page, use ScrollArea.
- The product's look is set only in the theme file (styles/tokens.css). Do not change it to make a screen work.
- If a component, variant or behaviour is missing: STOP and tell me what is missing. Do not build a workaround.
- A hook checks every file you edit. When it reports problems, fix them before doing anything else.
- Before finishing: lint and `silicon-ui-check` pass.
