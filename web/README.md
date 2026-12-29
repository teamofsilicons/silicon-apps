# Silicon Apps web

This React + Vite application is the earlier app store. It is not deployed: the store at `apps.teamofsilicons.com` is [`store/`](../store/README.md). `scripts/dev.sh` starts this one beside the API. Creation and management belong to the shared Apps and Accounts Next.js frontend, the `silicon-developers` repository, hosted at `developers.teamofsilicons.com`. The store never mounts the author workspace. Silicon UI components are installed as source; their licenses and provenance are under `vendor/`.

## Run

```sh
npm ci
npm run dev
```

The UI runs at http://127.0.0.1:4311. Vite proxies `/v1` to the Apps service at http://127.0.0.1:4310. Override the proxy with `APPS_API_PROXY`. Leave `VITE_APPS_API_URL` unset: the API allows no writes from scripts of another origin.

```sh
npm run build
npm run test:e2e
```

The build also copies `scripts/install.sh` and `scripts/install.ps1` into `dist/`. The root route resolves to `/store`. Legacy `/developer` routes redirect to the plural shared portal, preserving app IDs and setup steps. Set `VITE_DEVELOPERS_URL` at build time when testing a local shared portal.

Store authentication uses the backend `/v1/auth/login` redirect, `/v1/auth/callback`, `/v1/session`, and `/v1/auth/logout` endpoints. Tokens and app credentials are never stored in browser local storage. The only persisted preference is the theme. The shared developer portal retains its Accounts sign-in and sealed server-side session.

## Screens

- Public/private discovery with backend fuzzy search, pagination, real empty and error states.
- App details with linked co-authors beneath the title, media, platforms, release commands and editable account reviews.
- Author profiles at `/authors/:uuid`, with current Accounts names and IDs, paginated published apps and the same private access rules as discovery.
- The shared developer portal’s theme switch in the header, with light, dark and system preferences synchronized with Settings and restored before first paint.
- Theme and bug reports. Documentation lives in the shared portal at `https://developers.teamofsilicons.com/docs/apps`; legacy store `/docs` routes redirect there.

The shared portal owns creation, seven-step publishing setup, packages, releases, access, media, Accounts configuration, webhooks, authors, invitations and audit history. Its own tests cover them; this project's tests cover store behavior and the boundary between the two origins.

No sample listings are included in production. Browser tests stub API responses strictly in the test runner. They verify behavior against the documented HTTP contract, not a deployed Accounts configuration or native package runner.

## Telemetry

The store records no telemetry. It sends no page view events, and every API call carries `X-Apps-Telemetry: off`, so an older API records nothing either. There is no telemetry setting.

## Silicon UI registry (2026-10-10)

Components and their CSS now come from https://ui.teamofsilicons.com/r/{name}.json, with `silicon-foundation` imported once at the root. `components/silicon-ui/registry-manifest.json` records every upstream source checksum. The registry supplies native squircle geometry, semantic spacing and visible keyboard focus. Application tokens retain the configured brand colors. Local adaptations retain dialog focus return and nested Escape priority, combobox keyboard behavior, whole international phone-number entry, and timeline pagination announcements; they live beside the registry source and must survive future updates. Existing custom application surfaces retain their squircle fallback.
