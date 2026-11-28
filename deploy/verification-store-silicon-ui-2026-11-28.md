# Store on Silicon UI 0.7.2 in production

On 28 November 2026 production moved to main at `389fa65`: Anil's teamofsilicons/silicon-apps#28 (the store on
Silicon UI 0.7.1's AppShell and AccountMenu, in the Switcher layout) and teamofsilicons/silicon-apps#29 (the category
pages' PageBar from Silicon UI 0.7.2). Both change only `store/`. #29 was stacked on #28; after #28 was squashed, main
was merged into #29's branch with the `ours` strategy (its tree unchanged from the reviewed `f567324`) and #29 was
squashed onto main.

## Release

| | |
| --- | --- |
| Revision | `389fa65e8343e2f13fb63b61e3198cc16f2e45c8` (main) |
| Archive | `releases/389fa65e8343e2f13fb63b61e3198cc16f2e45c8.tar.gz`, SHA-256 `30e29ffd0db57eefd4fbd0cbc098b56e07cf8710879b05106186ced0f6524820` |
| API binary | SHA-256 `b9c5e229541e0e4132c710cdfb84b551810aac644cf5b29b355dba31a2cf8393`, reused from the `ec4dd4c` archive (no change under `crates/`, `Cargo.*`, `deploy/`, `runner/` or `scripts/` since) |
| Store build | `EiW1oa5u5QjymQQ7mhmC8` |
| Runtime secret | version `afd95141-d19f-41f5-819e-907e7548c9e7` (`AWSCURRENT` before and after) |
| Installer | `deploy/install.py`, SSM command `df7da11e-7d54-4791-9135-1252e08e3d88` |
| Backup before cutover | `backups/20261128T102825Z.tar.gz` |
| Previous release | `ec4dd4cfefacd916d6883d50f88466f99b1f7c40` |
| New migration | none |

## Verification

- CI passed all seven jobs on both PRs. Locally, on the final tree: store `pnpm typecheck`, `pnpm lint` (ESLint and
  silicon-ui-check, 47 files on tokens), `pnpm build`, and the deploy tests.
- Before cutover the host was on `ec4dd4c` with the recorded binary, no recovery receipt, and 21 GB free.
- On the host: `current` is `389fa65`, `deployment.json` records it, and the API, store, Caddy and backup timer are
  active. The running API binary is the recorded one.
- Public: `/health`, `/openapi.json`, `/`, `/apps`, `/categories/communication`, `/.well-known/silicon-apps-keys.json`,
  `/v1/capabilities` and `/v1/apps` return 200, with 30 apps listed; an unknown path returns 404. Pages carry the new
  build id.
- In Chrome, signed in: the home page and /categories/communication rendered with no console errors. The category's
  PageBar shows All Apps over the title, with no current crumb. The account row opens the Switcher menu (the account
  ticked with its id, Add another account, Your accounts, Sign Out).

Not checked: the phone layout (390px) in production, and following Add another account and Your accounts through to
Accounts.

Rollback: point `current` at `previous-release` (`ec4dd4c`) and restart `silicon-apps-api`, `silicon-apps-store` and
`caddy`. Nothing in the catalog changed.
