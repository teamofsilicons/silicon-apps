# Silicon Apps API v1

Base URL: `https://backend.apps.teamofsilicons.com`, or `http://127.0.0.1:4310` locally. Every endpoint below has the `/v1` prefix, except `/health`, `/healthz`, `/readyz`, `/openapi.json`, `/install.sh`, `/install.ps1` and the documents under `/.well-known/`. `/openapi.json` (`crates/server/openapi.json`) lists every route with its full schemas, also those that are not described here.
Authoring authorization: `Bearer <Silicon Accounts token for silicon-apps>`. Runtime user storage uses `Authorization: Proof` and, for signed-in writes, `X-App-Verification`, as described below. Production verifies issuer, signature, audience and current account via official Accounts client. Public browsing/downloads need no token. Interfaces read the catalog with a token for `silicon-apps-catalog`, see [integrating an interface](docs/organization-publishing.md#integrating-an-interface). Local-only mode `APPS_DEV_AUTH=1` accepts `Bearer dev:<uuid>:<c:id or si:id>` (example `dev:alice:c:alice`); no verified email domains are inferred from this string.

The common developer portal may send its sealed first-party `aud=developer` token through its server-side `/api/apps/*` proxy. Apps verifies that exact audience, signature, issuer and expiry, then checks live Accounts userinfo for account and token-family revocation on every request. This authoring-only bridge accepts the identity/session, targets, organizations, people, app list/availability/detail, authoring metadata/history, storage schema, package download/media, invitations, and app authoring mutations, including delete and restore. It does not create an Apps membership or accept developer tokens for reviews, install receipts, package resolution, platform registration, reports, or Apps OAuth token exchange. All existing UUID author/admin and private visibility rules still apply. The developer BFF enforces its sealed session and same-origin CSRF checks before forwarding a Bearer token; tokens and app credentials must never reach browser JavaScript.
For developer tokens, invitation matching uses currently verified contacts from the existing first-party `GET /v1/me` self-profile contract; its UUID must match both the signed token and userinfo. Apps-scoped tokens continue to receive verified emails only under their granted Email scope.
Every mutation except `/updates` and `/auth/*` requires `Idempotency-Key` (8–200 printable characters without spaces). Keys are scoped to account, method/path and request digest; conflicting reuse is HTTP 409. Replays have `Idempotent-Replayed: true`. JSON response always directly contains the object described. Errors: `{ "error": {"code":"…", "message":"…", "hint":"…", "details":null} }`.

## Optional app user storage

Apps may define optional `user_storage` during creation, mapping keys to `{type, default}`. Author-only `GET` and `PUT /v1/apps/{app_id}/storage-schema` read/define it or add keys. Existing keys, types and defaults are immutable. The definition is included in app views only for authors; user values are never catalog metadata.

Runtime `GET`/`PATCH /v1/apps/{app_id}/storage/users/{user_uuid}` and `POST .../reset` use live Accounts proofs, independently of author bearer/session authentication. Each app has separate records for each UUID and one shared `anon` record. Mutations require an `Idempotency-Key`; optional `if_revision` protects against stale writes. See [the storage contract and examples](docs/user-storage.md) for exact proof scopes, request/response bodies, limits, reset behavior and CLI/Rust methods. These proof routes do not accept developer tokens or author sessions.

## Accounts / discovery endpoints
- `GET /health` → `{status:"ok"}`, the same as `/healthz`. The version is in `GET /capabilities`.
- `GET /me` → `{uuid,id,display_name,pfp_url:string|null,verified_emails:[]}`. `pfp_url` comes from the consented Accounts profile and is nullable when unavailable.
- `GET /targets?targets=linux-x86_64,macos-aarch64` → `{items:[{target,population,runner_available}],total_population,total_reach,source:"registered_accounts"}`. Populations count observed authenticated accounts; total reach deduplicates accounts across selected targets.
- `GET /apps/availability/{app_id}` → `{available:boolean}` (invalid IDs false). A historical 1–2 character Accounts ID reserved by `APPS_HISTORICAL_APP_IDS` is true only for its signed-in owner, while free; for anyone else it is an invalid ID.
- `GET /apps?q=&min_level=2&visibility=public|private&mine=true&limit=50&offset=0` → `{items:[App],total:n}`. The answer also has `limit`, `offset`, `next_offset` and `sort`. `sort` is `relevance` (default), `rating`, `installs`, `name`, `updated` or `newest`; more filters are `target`, `deleted`, `organization_id`, `shared_with_me` and `shared_by`. `mine` requires auth and includes drafts. Otherwise published accessible apps only. `min_level` is an optional inclusive integer from 1 to 3. By default, results include apps without a badge. Setting a minimum excludes them before pagination. The default keeps exact ID, name and prefix matches first, then ranks by Silicon Friendly level, match quality and rating. Explicit sorts still apply. `target` can match the production Silicon MCP runtime for connected apps.
- `GET /apps/{app_id}` → App (drafts only visible to authors).
- `POST /apps` body `{app_id,name,description?:"",tagline?:"",logo?:"",user_storage?,organization_id?}` → `{app:App,app_secret:"…"}`. Without `organization_id` a work account publishes for its home organization; null means the account itself. `app_id` is a new 3–30 character ID, or a historical 1–2 character Accounts ID that `APPS_HISTORICAL_APP_IDS` reserves for the caller; anyone else gets 400 `invalid_input`, as for any invalid ID. Its `app.created` history then includes `historical_app_id:true`.
- `PATCH /apps/{app_id}` body any `{name,description,tagline,tags:[],logo,logo_alt,banner,banner_alt,carousel:[{url,kind:"image"|"video",alt}],links:{website,developer_docs,android,ios,custom:[{label,url,logo}]},setup_step:1..7}` or the [interface fields](#interface-integration-metadata) → App.
- `PUT /apps/{app_id}/access` body `{visibility:"public"|"private",domains:["example.com"],account_ids:["c:alice","si:bot"]}` → App. Admin only; identities are resolved to immutable UUIDs.
- `GET /apps/{app_id}/readiness` → `{ready:boolean,errors:[{field,message}],required_commands:["--help","accounts --json","login status --json"],required_targets:["linux-x86_64","windows-x86_64","macos-aarch64"]}`.
- `POST /apps/{app_id}/publish` body `{}` → App. Requires 200–600 character description, a tagline unless the app is already published, and a connected MCP endpoint or a validated CLI release. New listings must also provide interface documentation. Publication is immediate. The first publication requests a Silicon Friendly review. For MCP alone, readiness returns empty `required_commands` and `required_targets` arrays.
- `POST /apps/{app_id}/secret/rotate` body `{}` → `{app_secret:"…"}`. All authors.

## MCP and Silicon Friendly

- `PUT /apps/{app_id}/mcp` with `{"endpoint":{"url":"https://example.org/mcp","oauth":true}}` stores a hosted Streamable HTTP endpoint. Requires publish permission. OAuth defaults to false. Use `{"endpoint":null}` to remove the connection. A published app cannot remove its sole install option. `silicon-apps` and `silicon-mcp` must remain native. A change creates a new revision, clears the old level and requests review for a published listing.
- Catalog reads include `mcp` (null or `{id,endpoint}`), `mcp_targets` for connected apps, and `silicon_friendly_level` (null or 1 through 3). Only authors see the current `friendliness_request` in app details.
- `POST /apps/{app_id}/friendliness` with `{}` requests a check of a published app. Requires publish permission. Returns `{id,requested_at,reason}` and reuses an existing request.
- `GET /friendliness` returns `{items:[{app_id,request,silicon_friendly_level}]}` to authorized reviewers. `PUT /friendliness/{app_id}` with `{"request_id":"…","level":3}` awards a level. A null level closes the request without an award. Stale requests return 409. Self-review is forbidden.
- `GET /apps/{app_id}/resolve?target=macos-aarch64&variant=auto` prefers a native production package for the current platform, then the connected endpoint. `variant=mcp` requires an endpoint. The MCP result is `{app_id,variant:"mcp",target,mcp:{id,endpoint}}`. Omit `variant` or choose `cli` to preserve native resolution. Exact versions and development channels are native-only. Send the endpoint revision as `release_id` and `"mcp"` as `package_id` for the install receipt.

## Ownership and history
- `GET /authors/{uuid}?limit=24&offset=0` → `{uuid,id,display_name,pfp_url:string|null,items:[App],total:n}`. The stable profile URL uses the Accounts UUID; public ID, display name and consented profile photo are refreshed from Accounts. `pfp_url` is nullable; confirmed profile access removal or account deletion clears the saved photo. Lists published apps the caller may see, ordered by name then app ID, with a maximum page size of 100. Drafts never appear, even for their authors. Unknown authors and authors with no visible published apps return 404.
- `GET /apps/{app_id}/authors` → `{items:[{uuid,id,display_name,pfp_url:string|null,joined_at}],organizations}`; admin isn't marked publicly. Embedded `App.authors` use the same author shape and consented photo semantics.
- `POST /apps/{app_id}/invites` body `{to:"c:alice"|"si:bot"|"alice@example.com"|"org:studio"}` → Invite; author only.
- `GET /apps/{app_id}/invites` → `{items:[Invite]}`; author only.
- `GET /invites` → `{items:[Invite]}`; only invitations matching your UUID or verified email.
- `POST /invites/{invite_id}/accept` or `/decline` body `{}` → `{status:"accepted"|"declined"}`.
- `DELETE /apps/{app_id}/invites/{invite_id}` body `{}` → `{status:"cancelled"}`; author only.
- `POST /apps/{app_id}/authors/leave` body `{}` → `{status:"left"}`; the last author of a personal app cannot leave, admin passes to oldest remaining author.
- `POST /apps/{app_id}/admin` body `{uuid:"…"}` → `{status:"transferred"}`; admin of a personal app only, destination must already be an author.
- `DELETE /apps/{app_id}/authors/{uuid}` body `{}` → `{status:"removed"}`; admin only, cannot remove self.
- `GET /apps/{app_id}/history?limit=100&offset=0` → `{items:[{id,at,actor_uuid,kind,data}],total:n}`; author only.

## Packages and releases
- `POST /apps/{app_id}/packages/{target}` body raw `.tar.gz`, `Content-Type: application/gzip` → Package. Server validates the archive. Linux packages (up to 128 MiB) then run in the configured isolated runner. Failures return 422 with exact command results in `error.details`, and persist failed validation in history. Missing runner returns 503. Windows and macOS packages (up to 512 MiB) are inspected and not executed; they need `X-Apps-Platform-Confirmed: true`, which confirms that you checked the three commands there, or return 400 `platform_confirmation_required`. `X-Apps-Author-Key-Id` and `X-Apps-Author-Signature` add an author signature. Accepted object `{id,target,sha256,size,command,validation:[{command,exit_code,stdout,stderr,passed,expected}],install_script,author_signature,inspected,created_at}`. `apps.yaml` manifest format is shared with Rust package crate.
- `GET /apps/{app_id}/packages` → `{items:[Package]}`; authors only.
- `POST /apps/{app_id}/releases` body `{version:"1.2.3",package_ids:["…"],notes?:"",unsupported_targets?:{"windows-x86_64":"…"}}` → Release; channel always development, package IDs must all belong to this app, no duplicate targets, at least one package. Every release must include validated packages for `linux-x86_64`, `windows-x86_64`, and `macos-aarch64`, or a public reason in `unsupported_targets` for each one it leaves out; missing targets return 400 `required_targets_missing` with `details.required_targets`, `details.missing_targets` and `details.reason_chars`. A reason is trimmed and must be 200–1000 characters (400 `unsupported_reason_length`); only required targets take one, and not for a target the release includes. Promotion copies the reasons and enforces the same requirement, including for historical development releases. `GET /apps/{app_id}` returns the current release's `unsupported_targets`; resolving a left-out target returns 404 `target_unavailable` with the reason in the message and `details.reason`.
- `GET /apps/{app_id}/releases?channel=production|development` → `{items:[Release]}`; app visibility enforced.
- `POST /apps/{app_id}/releases/{release_id}/promote` body `{version:"2.0.0"}` → Release; creates immutable production release using development package bytes, versions independent per channel.
- `POST /apps/{app_id}/releases/{release_id}/withdraw` body `{reason:"…"}` (1–500 characters) stops serving a release for good; resolving it returns 410 `release_withdrawn`.
- `GET /apps/{app_id}/resolve?channel=production|development&version=1.2.3&target=macos-aarch64` → `{app_id,release:Release,package:Package,download_path:"/v1/apps/.../packages/.../download",signature,author_signature,install_script,withdrawn}`. Default channel production, optional version, target required.
- `POST /updates` asks once about up to 100 installed apps, instead of `resolve` for each of them. It changes nothing: no `Idempotency-Key`, and no sign-in for public apps. The answer names only the apps that need something; every app that is not named is current. `changed` holds the release that `resolve` would now install, `unavailable` the error that `resolve` would answer with. A private app the caller cannot see looks like a missing one. Each app counts as one read towards the rate limit.
  ```json
  {"items":[{"app_id":"ring","channel":"production","target":"macos-aarch64","release_id":"r1"},
            {"app_id":"remind","channel":"production","target":"macos-aarch64","release_id":"r7"}]}
  ```
  With a new release of `ring` and nothing new for `remind`:
  ```json
  {"changed":[{"app_id":"ring","channel":"production","target":"macos-aarch64","release_id":"r2","version":"1.4.0"}],"unavailable":[]}
  ```
- `GET /apps/{app_id}/packages/{package_id}/download` → raw gzip. Visibility is rechecked for every download.
- `POST /apps/{app_id}/installs` body `{release_id,package_id}` → `{installs:n}`. Anonymous allowed with Idempotency-Key. Count only after client completes install.

## Reviews and webhooks
- `GET /apps/{app_id}/reviews` → `{items:[{uuid,id,rating,text,updated_at}],rating:number|null,count:n}`.
- `PUT /apps/{app_id}/review` body `{rating:1..5,text?:""}` → Review; signed-in accessible app only, max 600 chars, one per UUID.
- `DELETE /apps/{app_id}/review` body `{}` → `{status:"removed"}`. The original reviewer may remove their own review after losing access to a private app; this does not grant access to app details or other reviews.
- `GET /apps/{app_id}/webhook` → Accounts-owned configuration; author only.
- `PUT /apps/{app_id}/webhook` body `{url,events:["id_change",...]}` → Accounts configuration (secret shown only when generated).
- `POST /apps/{app_id}/webhook/rotate` body `{}` → `{webhook_secret:"whsec_…"}`.
- `POST /reports` body `{message,pr?:"",screenshot?:{name,content_type,data}}` → `{id,status:"queued"}`; durable mail outbox for the recipients configured in Accounts. Unknown fields (top level or in `screenshot`) return 400. A screenshot requires a signed-in caller (401 otherwise); anyone may send a report without one. `screenshot.content_type` is `image/png`, `image/jpeg` or `image/webp`, `data` is standard base64 of at most 5 MiB decoded whose bytes match that type, and `name` is trimmed and cut to 120 characters; anything else returns 400. The request may be up to 8 MiB. Report mail is plain text, so the screenshot is stored in Apps and the mailed message ends with a link `GET /reports/{id}/screenshot?key=…`; only the key's SHA-256 is stored, the key reaches only the recipients, and a wrong key or missing screenshot is 404. The catalog keeps the screenshot's name, type and size, never its data or link. Requires configured delivery transport; unavailable transport returns 503.

`App`: `{app_id,name,description,tagline,logo,banner,tags,visibility,domains,account_ids,links,carousel,published,setup_step,created_at,updated_at,authors:[...],targets:[],latest_production:Release|null,latest_development:Release|null,rating:number|null,review_count,installs,is_author,is_admin}`; signatures, organization, MCP, review-level, storage and deletion fields are in `/openapi.json`. `tagline` is one line of plain text for store cards: trimmed on save, at most 60 characters, no line breaks, tabs or other control characters, and `""` when unset. Apps published before taglines existed keep publishing and editing without one; a new app needs one to publish. `domains` and `account_ids` only returned to authors. `is_admin` only indicates the caller's own capability, never marks an author. `Release`: `{id,app_id,channel,version,package_ids,notes,created_at,promoted_from?:id,unsupported_targets,signatures,signed_by_author,withdrawn}`. `Invite`: `{id,app_id,to,account_uuid?:uuid,status,created_at}`; only authors/invitees may inspect pending invites.

## Browser authentication and media

- `GET /session` returns `{authenticated,account:Identity|null}` from a secure server-side session. `Identity` is `{uuid,id,display_name,pfp_url:string|null,verified_emails:[]}`; its nullable `pfp_url` comes from the consented Accounts profile.
- `GET /auth/login?return_to=/` redirects to Silicon Accounts with PKCE, a random state, and a separate browser cookie (`__Host-apps_login_*` over HTTPS, `apps_login_*` over HTTP; Path `/`, HttpOnly, SameSite=Lax, 10 minutes, up to 3 open attempts per browser). `return_to` is a local path of the store up to 2,000 bytes, `/` by default. The callback registered in Accounts is `/v1/auth/callback` at the store's address (`SILICON_APPS_URL`), which redirects to `GET /auth/callback` here. That checks the browser cookie against the stored digest, exchanges the code once, sets the opaque cookie `silicon_apps_session` (HttpOnly, SameSite=Lax, Secure over HTTPS, 30 days) and redirects to the full address of the page. Repeating `/auth/callback` from the same browser redirects to that page without setting a new session cookie. The cookie's `Domain` is the store's host when this API's host is below it. The database stores only digests of identifiers and sealed tokens and sign-in fields.
- `POST /auth/exchange {slt}` and `POST /auth/refresh {refresh_token}` return the official Accounts `TokenResponse`. `POST /auth/logout {token?}` revokes the app token and clears the browser session. Sent as a form (`application/x-www-form-urlencoded`, optional `return_to`), it answers with a 303 to that page of the store. Auth endpoints follow Accounts one-use token semantics and are exempt from the catalog Idempotency-Key requirement; do not automatically retry consumed SLTs/codes/refresh tokens.
- Browser mutations require the `Origin` of `SILICON_APPS_URL` or one from `APPS_ALLOWED_ORIGINS` whenever an Apps session cookie is present. Bearer-only CLI requests need no Origin.
- Pages of the store (`SILICON_APPS_URL`), and of no other origin, may read `GET` answers across origins with the cookie: `Access-Control-Allow-Credentials: true`. Public documents such as `/openapi.json` stay readable for everybody, without a cookie.
- `POST /apps/{app_id}/media` accepts raw PNG/JPEG/WebP/GIF/MP4/WebM up to 100 MiB, with its matching Content-Type. Returns `{url,id,kind,size,content_type}`; save returned URL in the relevant app field. Reads at that URL recheck app visibility. SVG uploads are rejected. Package and media objects are atomically published without replacing existing bytes. Duplicate media retains its first Content-Type; conflicting types for the same bytes return 409. Existing Accounts base64 logos are preserved on import.
- App fields `logo_alt` and `banner_alt` support up to 10,000 characters, alongside each carousel item's `alt`.
- `POST /platforms {target}` records the authenticated account's observed platform. `/targets?targets=linux-x86_64,macos-aarch64` returns `source:"registered_accounts"`, per-target `population`, `total_population`, and distinct `total_reach` for selected targets. These are actual registered account counts, beginning at zero; they do not estimate unknown ecosystem users. Authenticated successful install receipts register their target too.
- Silicon Apps records no telemetry. Released CLIs and the store send `X-Apps-Telemetry`; any value, or none, is accepted and ignored. `POST /telemetry` was removed and returns 404.
- `POST /apps/{app_id}/webhook/rotate` generates or replaces a secret even before a URL is configured. `PUT /webhook` preserves an existing secret; it returns `{url,secret?}` with `secret` only if none existed. `GET /webhook` returns `{url:string|null,secret_set:boolean,events:string[]|null}`.
- Create/rotate/webhook secret responses can be replayed with the same key for 10 minutes. After that, plaintext is removed and retry returns `409 secret_replay_expired` without repeating the operation. Normal idempotency records remain durable. Every mutation history event includes its idempotency key; failed package validation is also durable and replayed without executing twice.
- Current author, reviewer and known-account invite labels refresh through Accounts using immutable UUIDs; an ID-only lookup cannot erase a saved display name. A renamed account cannot receive a duplicate pending invitation under its new ID.
- Unknown routes, extra path segments and unsupported mutation methods return 404 before any external webhook, package-runner or media side effect.

## Interface integration metadata

Authors may PATCH `/v1/apps/{app_id}` with any of the following fields. The app
view returns the same fields to everyone who can see the app. The existing
catalog entries have null metadata and remain eligible for publication and
releases. Apps created after this feature require an interface API documentation
URL before publishing; a published new app must retain it. Drafts can be saved
without one. This does not affect releases.

- `interface_api_documentation_url`: HTTPS URL up to 2048 bytes, or null.
- `interface_use_cases`: null or an array of up to 20 `{ "name": "...",
  "files": [{ "name": "understanding.md", "content": "Markdown..." }] }`
  groups. Each group has 1–10 `.md` files; each file contains nonempty UTF-8
  text of at most 100 KiB. File text across all groups is at most 1 MiB.
- `interface_license`: null, `{ "kind": "preset", "preset": "free" }`,
  `{ "kind": "link", "url": "https://..." }`, or `{ "kind": "file",
  "name": "LICENSE.txt", "content": "..." }`. Text files are at most
  100 KiB. Link URLs follow the same validation as documentation URLs.

Preset text (the selected text is the permission communicated by the author):

- `free`: You may use this app’s interface API to build, distribute and operate interfaces, including commercially, without payment or attribution.
- `attribution`: You may use this app’s interface API to build, distribute and operate interfaces, including commercially. Credit the app by name and link to its app page wherever you give interface credits.
- `attribution_unless_paid`: You may use this app’s interface API to build, distribute and operate interfaces, including commercially. Credit the app by name and link to its app page wherever you give interface credits. Attribution is not required if the app publisher has granted you a paid attribution waiver. Arrange its price and terms with the publisher.
- `permission_required`: Ask the app publisher for permission before using this app’s interface API in an interface.

Every preset also says: These terms do not grant rights to the app’s source code,
trademarks or user data, or waive other applicable terms.

The CLI provides `silicon-apps setup APP interface --help`. Its `--use-cases`
manifest accepts file paths relative to the manifest, such as
`[{"name":"Writing", "files":["writing.md"]}]`; it reads and uploads their
contents. `--license-file` likewise reads a local file. Fields not supplied are
left unchanged, and explicit clear flags remove optional values.

## Live event transport

`GET /v1/events/stream` and `GET /v1/apps/{app_id}/events/stream` accept `transport=auto|ting|direct` (default `auto`). When configured, auto uses a separate Ting 0.4 receiver for each authenticated watcher and falls back to direct Apps delivery on failure. Explicit `ting` returns `503 ting_unavailable` if opening fails and closes on later failure; reconnect using the Apps event sequence. `direct` never allocates a Ting receiver.

Only empty `silicon-apps.eventsAvailable` hints cross Ting. Apps sends the existing authorized event payloads over SSE, with unchanged filtering and `Last-Event-ID` replay. `X-Apps-Event-Transport` and optional `X-Apps-Ting-Session` describe the initial connection. The ready comment includes the initial resume cursor; an automatic downgrade is signalled by a `transport=direct reason=ting_unavailable` comment. Sessions disappear on disconnect and are never reused or broadcast to an account. See [session lifecycle and deployment](docs/ting-sessions.md).

## Organization publishing and app lifecycle

See [organization publishing](docs/organization-publishing.md) for the permission model, creator attribution, Contacts signals, private audiences, deletion/restore and interface authentication. The exact routes and schemas are in `crates/server/openapi.json`. Organization creation responses omit `app_secret`; managers can rotate it explicitly.
