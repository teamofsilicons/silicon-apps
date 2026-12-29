# Operate Silicon Apps

Last updated: 2026-12-26

The API keeps its records in Postgres and its files in S3, or in a folder on your own computer. Parts marked **Old server** describe the server that kept everything in SQLite on its own disk. Its data moved on 26 December 2026, see [deploy/pods/README.md](../deploy/pods/README.md). The live API runs in pods and answers at `https://backend.apps.teamofsilicons.com`.

The `silicon-apps` commands here belong to version 0.4.2 and later. Up to 0.4.1 the settings `apps-backend-url` and `accounts-backend-url` are called `server` and `accounts`, and `--apps-backend-url` is called `--server`.

The repository provides application code and local development tooling. A deployment still needs Accounts registration and the corresponding Accounts server integration, a Postgres 18 database, an S3 bucket, HTTPS for both websites, authenticated isolated Linux workers and mail delivery. The example configuration does not provision those services.

## Start the full stack

1. Build the workspace with Rust 1.98 or newer and a C compiler: `cargo build --workspace --locked`.
2. Run Silicon Accounts using that service’s own deployment instructions, database migrations, and mail configuration. Its server must include the registry export/sync, accepted-author authorization, private Apps mail bridge, and webhook configuration methods used by this Apps version.
3. Register the `silicon-apps` application and its callback in Accounts, then copy `deploy/local.env.example` to `.env` and set the Accounts URL, app secret, and internal service token. Use a separate local Accounts environment when developing locally.
4. Set `SILICON_APPS_URL` to the address of the store you open: `http://127.0.0.1:8710` for [the store](../store/README.md), `http://127.0.0.1:4311` for the earlier frontend in `web/`, whose Vite server passes `/v1` on to the API. The Rust API listens on 4310. For browser sign-in, register that address with `/v1/auth/callback` in the local Accounts app.
5. Configure an isolated runner and a random runner token if Linux package uploads are needed. Windows and macOS uploads require explicit uploader confirmation of the three discovery commands, via `--confirm-platform-checks` or `X-Apps-Platform-Confirmed: true`; Apps inspects these archives without executing them. Set `APPS_RUNNER_TARGETS` only to targets this worker or gateway can execute. On an Apple Silicon Mac, the bundled native target is `macos-aarch64`; an Intel Mac has `macos-x86_64`.
6. Run `bash scripts/dev.sh`. It builds the workspace, installs the dependencies of `web/` if needed, starts a Postgres 18 in Docker, runs `apps-server migrate`, starts the API and `web/`, and starts the Python runner when a runner token exists. The database stays in a Docker volume for the next time, uploads are in `.dev/files`, logs in `.dev/logs/`. With `DATABASE_URL` set it uses that database and needs no Docker. It stops everything it started when interrupted.
7. Run `pnpm install` and `pnpm dev` in `store/` and open port 8710, or open `/store` on port 4311. Run the common frontend, the `silicon-developers` repository, for authoring, setting its `SILICON_APPS_BACKEND_URL` to this API and the store's `SILICON_DEVELOPERS_URL` (`VITE_DEVELOPERS_URL` in `web/`) to that frontend. Sign in through Accounts, create a draft, upload a real package, create a development release, promote it, and publish. Empty catalog data is expected before authors publish.

To run the processes separately, source your reviewed environment file, with `DATABASE_URL` set, in the appropriate shell and run:

```sh
cargo run -p silicon-apps-server --bin apps-server -- migrate
cargo run -p silicon-apps-server --bin apps-server -- serve
```

`migrate` creates or updates the tables and may run any number of times. Run it before the first start, after every update of the code, and after a change of `APPS_SIGNING_KEYS`. `serve` never changes tables and stops with a clear message when `migrate` is missing.

```sh
python3 -m venv .dev/runner-venv
.dev/runner-venv/bin/pip install -r runner/requirements.txt
.dev/runner-venv/bin/python runner/server.py
```

```sh
cd store
pnpm install
pnpm dev
```

The API reads environment variables; it does not load `.env` itself. The development helper loads `.env` as shell syntax. Do not source an untrusted environment file.

## Connect Silicon Accounts

The Apps backend authenticates app-scoped Accounts access tokens through the official client, verifies signature/issuer/audience, and reads the current account. Carbons and Silicons are stored by immutable UUID; public account IDs are display names for those identities.

The backend needs two distinct credentials:

| Credential                    | Purpose                                                                                                                                                                 |
| ----------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `APPS_ACCOUNTS_APP_SECRET`    | Secret for the Accounts app whose ID is exactly `silicon-apps`. Used for browser code exchange, one-use token exchange, refresh, user information, account resolution, and deriving the key that seals browser sessions and pending sign-ins in Postgres (rotating it signs browser sessions out once). |
| `APPS_ACCOUNTS_SERVICE_TOKEN` | Private Accounts integration credential, matching that deployment’s `ACCOUNTS_INTERNAL_TOKEN`. Used for registry availability/import/sync and the private email bridge. |

Neither credential belongs in frontend configuration, JavaScript, a CLI installation, a package runner, or an application package. The browser receives an opaque server-side session cookie. The CLI stores its own user session under its explicit `.apps` home and exchanges one-use Accounts tokens through the Apps backend.

For the production store, register this callback on the `silicon-apps` Accounts application:

```text
https://apps.teamofsilicons.com/v1/auth/callback
```

The store redirects it to the same path of the backend, which ends the sign-in.

The shared developer frontend retains the first-party `developer` application and uses `https://developers.teamofsilicons.com/auth/callback`. It keeps its session sealed on the server and forwards the verified developer bearer token through its Apps proxy. The Apps API accepts that exact audience only on authoring routes, checks live token-family/account state and still enforces app author/admin UUIDs. Store reviews, install accounting and reports require Apps-scoped authorization.

The store's own origin (`SILICON_APPS_URL`) is always allowed. Add any other website that calls the API from a browser to `APPS_ALLOWED_ORIGINS`. Store OAuth attempts bind the selected allowed origin to their browser state. Unlisted origins cannot perform cookie-authenticated mutations.

Cookies are HttpOnly, SameSite=Lax and Secure when `SILICON_APPS_URL` is HTTPS. Each open sign-in gets its own cookie holding a random browser secret (`__Host-apps_login_*` over HTTPS, `apps_login_*` over HTTP, Path `/`, no `Domain`, up to 3 open attempts); the API finishes each sign-in once and stores only digests and sealed values in `oauth_pending` and `sessions`. The API sets the session cookie, `silicon_apps_session`. When its own host is below the store's, as `backend.apps.teamofsilicons.com` is below `apps.teamofsilicons.com`, the cookie gets the store's host as its `Domain`, so the browser sends it to both: the API serves the pages' own requests, and the store's server draws pages for the visitor. Otherwise, as on this computer, it has no `Domain`. Every host below the store's receives this cookie, so never serve pages there that other people write. Only the store's origin may read answers in a browser with the cookie (CORS); a change with the cookie also needs an allowed `Origin`. The API names uploaded media `/v1/apps/.../media/...`, and pages load it from the API's address, so private and draft images use the visitor's session. Do not place a shared public CDN cache in front of authenticated API or private artifact responses.

OAuth codes, SLTs and rotating refresh tokens are one-use credentials. Catalog idempotency does not make an already consumed auth credential reusable. If an auth exchange has an unknown outcome, use the appropriate new sign-in/refresh flow rather than repeatedly submitting the consumed credential.

### Import existing Accounts apps

`APPS_IMPORT_ACCOUNTS=1` fetches the private Accounts app registry in the background after the start and imports missing apps. It tries again until it worked once. It defaults to enabled when real authentication and a service token are configured. `APPS_IMPORT_ACCOUNTS=0` explicitly disables startup import.

The import preserves app IDs, Accounts users and sign-in configuration. It brings names, descriptions, logos, website links and accepted author UUIDs into Apps. Existing short legacy IDs, such as `dm`, remain addressable even though **new** Apps IDs require 3–30 characters. To create one such app without the import, reserve its ID for its owner (below). Imported apps start as unpublished setup drafts with no fabricated packages or releases. Already imported Apps records are skipped on subsequent starts; import does not overwrite their app-store edits.

Before the first production import:

1. Back up the Accounts database and the Apps database and files.
2. Confirm the Accounts registry export returns accepted authors and valid permanent account UUIDs for every existing app.
3. Start Apps with the private service credential and startup import enabled. Invalid/unsafe IDs or missing authors stop the import, not the API, and the log says why.
4. Verify original IDs and authors through `silicon-apps list --mine`, `silicon-apps show APP`, the developer UI and the import history entries.
5. Test existing Accounts sign-in for a migrated app. Import keeps its existing users and secret in Accounts; it does not reveal an old secret to Apps. If an author chooses to rotate the app secret later, save the replacement and update the consuming app immediately.
6. Add real release packages and publish each app when ready. Migration itself is not store publication.

Creates, explicit secret rotations, and accepted authorship changes synchronize through the official Accounts integration. The durable `accounts.sync` outbox retries metadata/author reconciliation. Operator registry migration is a service startup operation, not an end-user CLI command.

### Reserve a historical app ID for its owner

`APPS_HISTORICAL_APP_IDS` lets one account create an app under a historical Silicon Accounts ID that is shorter than a new ID may be, such as `dm`, without importing the Accounts registry. It is for an ID that the Accounts registry does not hold, so there is nothing to import; an ID still in the registry stays taken and is brought in by the import instead. The value is comma-separated `app_id:owner_uuid` entries, for example `dm:zQo`:

- `app_id` is 1 or 2 of `a-z`, `0-9`, `-` and `_`: a valid existing-app ID that is not a valid new ID (3 to 30 characters) and not reserved. Each ID appears once.
- `owner_uuid` is the permanent Silicon Accounts UUID of the one Carbon or Silicon allowed to create the app, not their c:id or si:id. It is a UUID in lower case, or a legacy ID of 3–12 letters and digits, and is compared exactly, so case matters. One owner may hold several IDs.
- Spaces around entries and parts, and empty entries, are ignored. Anything else that does not fit stops the API at startup with `invalid_historical_app_ids` and a message naming the entry. A valid value is logged at startup as `Historical app IDs, each creatable only by its configured owner`, with the IDs in `app_ids`.

With the setting:

- `GET /v1/apps/availability/{app_id}` answers `available: true` for a listed ID only when the caller is signed in as its owner and the ID is free, both in Apps and in the Accounts registry. Signed out, or signed in as anyone else, the answer is `available: false`, the same as for any invalid ID, so the list is never revealed.
- `POST /v1/apps` (`silicon-apps create dm --name DM`) creates the app for its owner exactly like any other creation: the app secret is shown once, the app is registered with Silicon Accounts through the private sync, a retry with the same idempotency key replays the result, and the owner becomes the first author and admin. Its `app.created` history entry and event add `historical_app_id: true`. Anyone else gets the usual `400 invalid_input` answer for an invalid ID.
- Once created, the app is an ordinary app. Manifests, uploads, releases, installs, media and the store already accept existing 1 or 2 character IDs. The entry then has no further effect and may stay or be removed.

The setting imports nothing, does not create the app by itself and changes no existing app. The CLI has never checked an app ID before sending it, so released CLIs can already create such an app.

## Configure the API

Use [deploy/api.env.example](../deploy/api.env.example) as a starting point. Empty variables are treated as unset. Addresses must be `https://`, or `http://` on this computer. The API refuses to start while a name from before December 2026 is set (`APPS_PUBLIC_URL`, `APPS_ACCOUNTS_URL`, `APPS_ORGANIZATIONS_URL`, `APPS_TING_URL`) and says which one replaces it.

| Variable                      | Default                               | Meaning                                                                                                 |
| ----------------------------- | ------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `APPS_BIND`                   | `127.0.0.1:4310`                      | Rust HTTP listener. Use a reverse proxy for public TLS.                                                 |
| `DATABASE_URL`                | Required                              | The Postgres 18 with all records, shared by all copies. For Amazon's it ends with `?sslmode=verify-full&sslrootcert=/certificates/rds.pem`. |
| `APPS_DATABASE_CONNECTIONS`   | `5`                                   | Connections each copy opens at most, at least 3. |
| `APPS_FILES_BUCKET`           | Required, or `APPS_FILES_DIR`         | The S3 bucket with packages and media. The rights come from where the API runs, there is no key. They must include listing the bucket. |
| `APPS_FILES_ENDPOINT`         | Unset                                 | Address of an S3 service other than Amazon's. |
| `APPS_FILES_DIR`              | Unset                                 | A folder instead of the bucket. Only on a loopback address. |
| `APPS_DATA_DIR`               | `.data`                               | Only the signing key that local development makes for itself. A deployed API writes nothing to its disk. |
| `APPS_THREADS`                | `2`                                   | Threads that answer requests, 2 to 64. |
| `APPS_STOP_DELAY_SECONDS`     | `5`                                   | How long a stopping copy still takes requests while `/readyz` already says 503, at most 15. |
| `TRUSTED_PROXY_NETWORKS`      | Empty                                 | Networks of the load balancers whose `X-Forwarded-For` is believed. The infrastructure sets it. |
| `SILICON_APPS_BACKEND_URL`         | `http://<bind>`                       | This API's own public address. |
| `SILICON_APPS_URL`                 | The official store, or this API's address | The store's address: links, sign-in's return address, the session cookie's host and `Secure`, and the browser origin that may read with the cookie and write. |
| `SILICON_APPS_PAGES_KEY`           | Unset                                 | At least 32 random characters, the same on the store's server, so each visitor keeps their own request limit. |
| `APPS_ALLOWED_ORIGINS`             | Empty                                 | More comma-separated HTTP(S) origins whose requests may change something with the session cookie, with no path/query/fragment. They cannot read answers across origins; only `SILICON_APPS_URL` can. |
| `APPS_DEV_AUTH`               | Off                                   | `1` enables explicit loopback fixture bearer identities. Never expose this mode through a public proxy. |
| `SILICON_ACCOUNTS_BACKEND_URL`     | `https://backend.accounts.teamofsilicons.com` | Accounts' backend; its sign-in page, token issuer and keys are read from there. |
| `SILICON_ORGANIZATIONS_BACKEND_URL` | `https://backend.organizations.teamofsilicons.com` | Organizations' backend. |
| `SILICON_TING_BACKEND_URL`         | Unset                                 | Ting's backend; turns on [Ting sessions](ting-sessions.md). |
| `APPS_ACCOUNTS_APP_SECRET`    | Unset                                 | Apps app credential held only by the backend.                                                           |
| `APPS_ACCOUNTS_SERVICE_TOKEN` | Unset                                 | Private registry and mail bridge credential.                                                            |
| `APPS_IMPORT_ACCOUNTS`        | On with real auth + service token     | `1` imports existing registry entries on startup; `0` skips import.                                     |
| `APPS_HISTORICAL_APP_IDS`     | Empty                                 | Comma-separated `app_id:owner_uuid`: 1–2 character Accounts IDs only that owner may create.             |
| `APPS_SIGNING_KEYS`           | Required, made up locally             | Private release signing keys as `id:base64`, newest first. Make one with `apps-server signing-key generate`. |
| `APPS_REVOKED_SIGNING_KEYS`   | Empty                                 | IDs of signing keys that no longer count. |
| `APPS_RATE_LIMIT_READS_PER_MINUTE`, `APPS_RATE_LIMIT_WRITES_PER_MINUTE`, `APPS_RATE_LIMIT_STREAMS` | `600`, `120`, `10` | Limits for each caller, counted over all copies. `0` means none. |
| `APPS_RUNNER_URL`             | Unset                                 | Worker/gateway base URL; the API appends `/validate`.                                                   |
| `APPS_RUNNER_TOKEN`           | Unset                                 | Bearer credential shared with that worker/gateway.                                                      |
| `APPS_RUNNER_TARGETS`         | Empty                                 | Comma-separated targets for which an execution worker is actually configured.                           |
| `APPS_FRIENDLINESS_REVIEWERS` | Empty | Comma-separated permanent Accounts UUIDs for independent reviewers. Empty disables reviewer access. |
| `APPS_MAIL_URL`               | Unset                                 | Optional alternative mail adapter. Unset uses the Accounts private mail bridge.                         |
| `APPS_MAIL_TOKEN`             | Unset                                 | Optional bearer credential for the alternative mail adapter.                                            |

Silicon Apps records no telemetry. The retired `APPS_TELEMETRY`, `APPS_TELEMETRY_ENABLED`, `APPS_TELEMETRY_KEY`, `APPS_TELEMETRY_TABLE_KEY`, `APPS_TELEMETRY_URL`, `SPACE_STATION_URL` and `SPACE_STATION_HOME` variables are ignored; the API names any that are set when it starts so they can be removed.

The API answers cross-origin reads only for `SILICON_APPS_URL` and allows no cross-origin writes from scripts. The store's settings are in [store/README.md](../store/README.md#environment). The earlier frontend (`web/`) needs same-origin requests: leave `VITE_APPS_API_URL` unset. `APPS_API_PROXY` changes the target of its Vite proxy.

### Isolated development authentication

Fixture authentication is useful for testing catalog and CLI behavior without real accounts. It is not an Accounts login or an email-verification substitute. The backend requires a loopback listener, loopback public URL and loopback allowed origins when this mode is enabled.

```sh
APPS_DEV_AUTH=1 \
APPS_BIND=127.0.0.1:4310 \
SILICON_APPS_BACKEND_URL=http://127.0.0.1:4310 \
SILICON_APPS_URL=http://127.0.0.1:4311 \
APPS_IMPORT_ACCOUNTS=0 \
APPS_DATA_DIR=.dev/fixture-data \
APPS_FILES_DIR=.dev/fixture-data/files \
scripts/with-postgres.sh sh -c 'export DATABASE_URL="$TEST_DATABASE_URL"
  cargo run -p silicon-apps-server --bin apps-server -- migrate &&
  cargo run -p silicon-apps-server --bin apps-server -- serve'
```

`scripts/with-postgres.sh` starts an empty Postgres in Docker and removes it at the end, so every start is a new catalog. Delete `.dev/fixture-data` with it.

In another terminal, use an isolated existing home and explicit fixture token:

```sh
mkdir -p .dev/fixture-home
APPS_TOKEN='dev:alice:c:alice' target/debug/silicon-apps \
  --home .dev/fixture-home --apps-backend-url http://127.0.0.1:4310 \
  create fixture-app --name 'Fixture app'
```

The UUID in this fixture is `alice`, and its display ID is `c:alice`. No verified email domains are inferred. Browser sign-in still uses Accounts; the frontend has no token-pasting login bypass. Use a database of its own for fixtures and do not point a public reverse proxy at this service.

## Provision target validation

The service recognizes nine package targets. Runtime support is determined by real workers, not by the target list in a manifest or `APPS_RUNNER_TARGETS` alone.

| Package target    | Worker needed                                    | Bundled support                                                              |
| ----------------- | ------------------------------------------------ | ---------------------------------------------------------------------------- |
| `linux-x86_64`    | Linux amd64 image/host                           | Docker image mapping to `linux/amd64`.                                       |
| `linux-i686`      | Linux 32-bit x86 image/host                      | Docker image mapping to `linux/386`; provision runtime compatibility.        |
| `linux-aarch64`   | Linux ARM64 image/host                           | Docker image mapping to `linux/arm64`; native host or operator emulator.     |
| `linux-armv7hf`   | Linux ARMv7 hard-float image/host                | Docker image mapping to `linux/arm/v7`; native host or operator emulator.    |
| `windows-x86_64`  | Windows x64 host with Hyper-V container support  | Bundled Docker Hyper-V command path; host/image must be provisioned.         |
| `windows-i686`    | Windows host/image supporting 32-bit executables | Hyper-V `windows/amd64` image with working WOW64; verify compatibility.      |
| `windows-aarch64` | Windows ARM64 host/image with Hyper-V support    | Hyper-V `windows/arm64` command path; runtime availability must be verified. |
| `macos-x86_64`    | Intel macOS worker with `sandbox-exec`           | Bundled native worker on a matching Intel Mac.                               |
| `macos-aarch64`   | Apple Silicon macOS worker with `sandbox-exec`   | Bundled native worker on a matching Apple Silicon Mac.                       |

For a native macOS worker, install `runner/requirements.txt`, generate a shared random token of at least 32 characters, and run `runner/server.py` under a supervisor. The runner executes only its matching native target. Rosetta or an ARM binary’s presence is not proof that another target is natively validated.

For Linux, provision a dedicated host with a container engine and operator-selected validation images. Pin images by digest and pull them before enabling uploads; the worker uses `--pull=never`. `APPS_RUNNER_IMAGES` is a JSON map such as:

```json
{
  "linux-x86_64": "registry.example/validator-amd64@sha256:YOUR_VERIFIED_DIGEST",
  "linux-aarch64": "registry.example/validator-arm64@sha256:YOUR_VERIFIED_DIGEST"
}
```

The image must provide the libraries and interpreter required by the uploaded binary. Cross-architecture execution also needs a separately provisioned emulator; selecting Docker’s `--platform` alone does not install one. A successful build or manifest check cannot replace executing the three required commands on the selected target.

Containers run without a network, as a non-root user, with a read-only package mount/filesystem, a bounded scratch filesystem, dropped capabilities, no-new-privileges and resource limits. Native macOS uses a deny-by-default sandbox. Workers must not receive Accounts secrets, service databases, cloud credentials or the API host’s filesystem. Container-engine access stays on the dedicated worker host. The Linux systemd example uses a shared host scratch directory because a Docker daemon must see the same package path the Python worker mounts.

The same Python process can route each target to a separate worker through `APPS_RUNNER_WORKERS`. Point the API's `APPS_RUNNER_URL` and `APPS_RUNNER_TOKEN` at this gateway, then configure each downstream worker's URL and its own bearer token in the gateway environment:

```json
{
  "macos-aarch64": {
    "url": "https://mac-arm.worker.example/validate",
    "token": "REPLACE_WITH_AT_LEAST_32_RANDOM_CHARACTERS"
  },
  "linux-x86_64": {
    "url": "https://linux-x64.worker.example/validate",
    "token": "REPLACE_WITH_ANOTHER_32_RANDOM_CHARACTERS"
  }
}
```

See [the gateway environment example](../deploy/runner-gateway.env.example). Worker tokens must be at least 32 ASCII characters without whitespace. Remote downstream URLs require HTTPS; only loopback addresses and `localhost` accept HTTP. Forwarding uses a 100-second deadline and a 1 MiB response limit. It does not follow redirects, use environment proxies, or execute locally after a downstream failure. This is a static target router, without a queue or worker autoscaling. Keep gateway and worker listeners on private networks; the bundled HTTP listener needs a TLS reverse proxy for remote access.

On Windows, install Python and the runner requirements on a dedicated Windows host with a compatible container engine and Hyper-V support. Use `APPS_RUNNER_IMAGES` for the Windows targets just as for Linux, with an immutable image digest. The worker requests Hyper-V isolation, no network, an unprivileged `ContainerUser`, a read-only package mount, 1 GiB memory and one CPU; it removes the container after each command. The host and image must support the actual executable architecture and needed runtime libraries. In particular, an ARM64 target mapping does not establish that an appropriate Windows ARM64 container runtime/image exists on the selected machine. A separately supplied worker can implement the protocol when the bundled container path is not available.

Native macOS sandbox execution has been exercised locally. Linux and Windows container command construction and gateway behavior have tests; actual Linux/Windows container execution and every target's runtime compatibility still require verification on the provisioned hosts. Do not advertise unverified targets through `APPS_RUNNER_TARGETS`.

A worker receives `app_id`, `target`, `package_sha256`, `package_base64` and `manifest` at authenticated `POST /validate`. It verifies the archive and returns:

```json
{
  "isolated": true,
  "target": "macos-aarch64",
  "validation": [
    {
      "command": "--help",
      "exit_code": 0,
      "stdout": "Example help",
      "stderr": "",
      "passed": true,
      "expected": "Exit 0 and nonempty help text."
    }
  ]
}
```

The example omits the other two entries for brevity; every real response must include `accounts --json` and `login status --json`. The Apps API independently checks the result, requires the matching `app_id`, and expects `authenticated:false` in the clean signed-out validation environment. It persists exact command output and failed validation history. Missing or unavailable workers fail Linux uploads. Windows and macOS uploads instead require an explicit uploader confirmation, recorded with the author identity and time; their command records have `source: uploader_confirmation`, `execution: not_run` and a null exit code. Installation scripts are not executed during upload validation.

The package library permits at most 512 MiB compressed and 1 GiB expanded archives. The bundled runner is stricter: 128 MiB compressed, 512 MiB expanded and 20,000 entries. The API takes 128 MiB for a Linux target and 512 MiB for Windows and macOS. The effective upload limit is the smallest configured proxy/API/worker limit. Media uploads accept PNG, JPEG, WebP, GIF, MP4 or WebM up to 100 MiB; new SVG uploads are rejected. Existing Accounts inline logos are handled by the migration path.

## Mail and invitations

Email and `c:id` author invitations use a durable outbox. The preferred transport is Accounts’ private `/v1/internal/apps/mail` bridge, authenticated with the service token. Accounts resolves a Carbon UUID to its verified email and sends the invitation; private contact data is not returned to Apps. A Carbon without a verified email cannot receive the corresponding email delivery until that is corrected. Silicon invitations remain account invitations and do not invent an email address.

Accounts must have its real mail provider configured and its delivery worker running. An Apps outbox acknowledgement or Accounts `queued` response is not proof of inbox delivery. Check the destination delivery state for an invitation and a test bug report before declaring mail operational. Bug reports go to the addresses in the Accounts service's `ACCOUNTS_REPORT_RECIPIENTS`.

Set `SILICON_APPS_URL` in the **Accounts service's** environment to the store people open: `http://127.0.0.1:8710` locally or `https://apps.teamofsilicons.com` in production. Set `SILICON_DEVELOPERS_URL` to the common developer frontend, `https://developers.teamofsilicons.com` in production. App invitation links use its `/invitations` page.

An optional `APPS_MAIL_URL` adapter receives `{id,kind,data}` with `Idempotency-Key: <outbox-id>` and the optional mail bearer token. It must implement idempotent processing for `mail.invite`, `mail.report` and `mail.friendliness`, including private Carbon contact resolution where needed. A `mail.report` with a screenshot carries `data.screenshot` `{name,content_type,size,url}` and already ends its `message` with that link; the image itself is kept in the `report_screenshots` table, served only to holders of the mailed key, and is never put in the outbox. The durable worker retries undelivered records every ten seconds. Inspect `outbox.attempts`, `last_error` and `delivered_at`; do not delete pending records to hide a delivery failure.

Registered platform counts are product data, not telemetry. The Packages step’s market counts describe distinct observed registered accounts, including deduplicated reach across selected targets; they do not estimate every ecosystem user.

## Silicon Friendly reviews

Deploy the Accounts mail handler before enabling the Apps API changes. Check `ACCOUNTS_REPORT_RECIPIENTS` and configure `APPS_FRIENDLINESS_REVIEWERS` with the team's permanent Accounts UUIDs. Then release the developer portal, store and CLI. For a custom mail adapter support `mail.friendliness` with `{app_id,request_id,reason}` and route to a fixed team address. Use the outbox idempotency key. Never accept recipient addresses from publishers.

Publication and review requests commit together in the catalog and outbox. An email failure leaves a retryable job and never blocks publication. Reasons are `published`, `manual` and `endpoint_changed`. Authors can request checks of previously published apps. The active queue is authoritative. A changed endpoint replaces a pending request ID without duplicating mail.

```sh
silicon-apps friendliness queue
silicon-apps friendliness decide ring --request-id REQUEST_UUID --level L3
# Or close a request without an award
silicon-apps friendliness decide ring --request-id REQUEST_UUID --decline
```

Use [the cumulative checks](../README.md#silicon-friendly). A reviewer cannot decide on an app they author. Requests and decisions are recorded in author history. Publication and ratings remain independent of the award.

## Managed MCP installations

The selected registry needs a signed, public `silicon-mcp` production build for each supported target. The standard updater checks this package along with every other installed CLI. A selected MCP command keeps its own profile under `.apps/mcp/<uuid>`. Its next invocation refreshes the profile runtime from the verified install, preserving the original endpoint and authentication. With `SILICON_APPS_NO_DAEMON=1` run `silicon-apps update` explicitly. A publisher's endpoint edit requires explicit reinstallation and a new credential profile. Remove dependent commands with `silicon-apps uninstall APP` before removing `silicon-mcp`.

## Host both websites

The live store is the Next.js project in [store/](../store/README.md), hosted on Vercel at `apps.teamofsilicons.com`. It is no API: its server and its pages call `backend.apps.teamofsilicons.com`. It passes nothing on: `/v1` there is an error that names the backend and says how to update. [deploy/Caddyfile](../deploy/Caddyfile) serves only the API, there. The common Apps and Accounts developer frontend, the `silicon-developers` repository, is on Vercel at `developers.teamofsilicons.com`; the store redirects the singular hostname and its old management paths there. Configure both websites' distinct Accounts callbacks and use the values in [the API environment example](../deploy/api.env.example). Keep backend and runner listeners private. The API systemd unit is distinct from the per-user CLI updater service.

Any number of API copies may share one Postgres and one bucket. Changes, limits, webhooks and mail are coordinated through Postgres, so nothing happens twice, and a copy that stops loses nothing. [deploy/pods/README.md](../deploy/pods/README.md) has the test for it.

**Old server:** exactly one API for each data directory, never two.

## CLI state and updates

Home selection has this precedence:

1. `silicon-apps --home EXISTING_DIRECTORY ...`
2. `SILICON_HOME`
3. the location saved by `silicon-apps config home EXISTING_DIRECTORY`
4. the operating system’s normal home directory

The selected directory must already exist and be a directory. State is then under `<selected-home>/.apps`. The saved-home pointer is in the normal home’s `.apps/home`; setting it does not migrate another home’s sessions or installed files. Use the same explicit home for installation, login, update and daemon commands.

The primary Rust HTTP client does not discover a home or write state on construction. Its installation/authentication/updater adapters accept an explicit `LocalState`. CLI configuration is persisted in `config.json`; installed records in `installed.json`; commands in `bin/`; package trees in `installed/`; sessions, locks and delivery receipts remain under the same `.apps` root. Unix session/state files use owner-only permissions.

Since 0.1.1, a saved login session is scoped to the exact Apps and Accounts service URLs, including a tenant path. Changing either endpoint requires a matching session or a new login; credentials are not sent to a newly selected service. Installed app records are also bound to their registry source. The updater refuses to resolve an existing install against a different registry merely because `silicon-apps config apps-backend-url` changed. The official services moved from `apps.` and `accounts.teamofsilicons.com` to `backend.apps.` and `backend.accounts.teamofsilicons.com` in December 2026; the CLI treats each pair as the same service, so sessions and installed apps from before the move keep working.

For a 0.1.0 home, run `silicon-apps login` again after upgrading because the old session has no trusted service binding. For an old installed record without a registry source, select the intended server and explicitly reinstall that app with `silicon-apps install APP --yes` to bind it. Review the registry and channel before confirming. Keep a backup of the original state until fresh login, installation and an update check succeed.

A successful CLI install attempts to start the updater. For persistence across login/restart, review and install its native service:

```sh
silicon-apps --home /existing/home config apps-backend-url https://backend.apps.teamofsilicons.com
silicon-apps --home /existing/home daemon definition
silicon-apps --home /existing/home daemon install
silicon-apps --home /existing/home daemon status --json
```

The generated service embeds the exact executable and `--home` paths. Keep that executable installed, and reinstall the service definition if the executable or home is moved. Native service names are per operating-system user, so do not register competing startup services for multiple Apps homes. `daemon start` starts or reactivates the configured updater, `daemon stop` stops after the current installation, and `daemon remove` removes startup registration. `daemon run --once` is useful for a supervised verification pass.

The default interval is 60 seconds. `silicon-apps config set update_interval_seconds N` changes it, with a minimum of ten seconds. Each app follows its installed production or development channel, including `silicon-apps` itself when installed from the store. An exact-version install is not a permanent pin. `silicon-apps update [APP]` performs an immediate check; inspect per-app failures and `.apps/updater.json`/`updater.log` rather than treating a running daemon as proof every app updated.

Channel changes prompt before switching; `--yes` explicitly allows a noninteractive switch. Bundled install scripts run automatically during installs and updates. An install stages and verifies the archive, preserves a backup, checks command ownership and restores the previous installation on managed-file errors. A script’s external side effects cannot be undone by archive rollback.

On Windows, updater execution uses a separate copy so the installed executable can be replaced. Interactive self-install may return `scheduled`; inspect `silicon-apps installed` and `.apps/self-update.log` for completion. Native service activation and reboot persistence still need verification on the actual Windows host.

## Build and deliver releases

Development and production releases each use independent strict `x.y.z` versions. Upload validated packages, create a development release from their IDs, and promote that release with a production version. A new release reuses the app’s existing metadata, authorship and access. Publishing an app with only development releases is allowed; default production installs will explain that no production release exists until promotion.

The CLI artifact helper builds a target-specific `apps.yaml` archive and a SHA-256 sidecar:

```sh
bash scripts/build-release.sh --target macos-aarch64 --output dist --version 0.4.3
```

Use the version declared by the CLI package; its patch version may differ from the client and package libraries. A version argument does not rewrite Cargo package metadata. Cross compilation needs the matching Rust target, system linker/runtime and any native dependencies; a target name is not a provisioned toolchain.

A new version is part of an ordinary release. Raise the version and write its notes; a push to `staging` then builds and starts every package, and after a merge to `main`, once the backend was watched for 15 minutes, exactly these files are published. [`deploy/packages.toml`](../deploy/packages.toml) says what that is, and [DEPLOYS.md](https://github.com/teamofsilicons/silicon-infrastructure/blob/main/DEPLOYS.md#packages) how it works and what to do when it stops.

`.github/workflows/package-artifacts.yml` can also be started by hand. It builds all nine supported target archives using [GitHub's hosted runner labels](https://docs.github.com/en/actions/reference/runners/github-hosted-runners). Each archive is checked on a native or compatible host; Linux ARMv7 uses QEMU. Evidence records exact archive hashes, source revisions, arguments, exit codes and complete command output. The workflow can reverify existing bytes without rebuilding them. With `stage_release` it adds verified archives to an existing draft GitHub release. It does not upload to the store, promote releases, publish crates or create GitHub releases. CI artifact retention is not a permanent distribution channel; publish the reviewed archives and their evidence as immutable release assets.

To publish in the Apps catalog without the release flow, check the three discovery commands on the target platform, then upload (Linux runs in the server runner; Windows and macOS require `--confirm-platform-checks`) to the `silicon-apps` app, create a development release, test fresh install/update/uninstall and service behavior, promote it, and verify public resolution/download checksums. Only after artifacts are published at their real distribution URLs should bootstrap installers be advertised as a working network install. Their local-archive modes can be used before public artifact hosting exists.

The bootstrap installers verify the archive checksum before starting the bundled executable, then delegate installation and store registration to the Rust CLI. To inspect a local artifact without installing a startup service for the real operating-system user:

```sh
bash scripts/install.sh \
  --archive ./dist/apps-0.4.3-macos-aarch64.tar.gz \
  --sha256 TRUSTED_64_HEX_SHA256_DIGEST \
  --home /existing/test-home \
  --apps-backend-url http://127.0.0.1:4310 \
  --no-startup --no-path
```

Use the artifact for the current host and its trusted checksum. Windows uses `scripts/install.ps1 -Archive PATH -Sha256 DIGEST -HomeDirectory PATH -AppsBackendUrl URL -NoStartup -NoPath`. The home must already exist. `--no-startup` / `-NoStartup -NoPath` suppresses native startup registration; a successful installation may still start its updater process, which can be stopped with `silicon-apps --home PATH daemon stop`. Without this option, the installers also register the native updater service. A temporary `--home` does not isolate that service registration from the real operating-system user.

The website and the backend both serve the two installers, at `/install.sh` and `/install.ps1`. Network bootstrap mode selects a release by `--version` (PowerShell `-Version`) or the latest GitHub release and uses the published archive and `.sha256` sidecar. The POSIX installer accepts `APPS_RELEASES_URL` to override the HTTPS releases base; the PowerShell installer uses the project's GitHub releases. Do not use a checksum from an untrusted source to authorize executable bootstrap.

For crates.io distribution, publish dependency crates in order: a compatible official `silicon-accounts-client`, `silicon-apps-package`, `silicon-apps-client`, then `silicon-apps-cli`. Run `cargo package`/publish validation against the registry-resolvable versions first. A workspace path dependency or successful local build does not make its unpublished matching version available on crates.io. No registry publication is performed by the checked-in workflows.

## Back up, restore and diagnose

Postgres holds the catalog, author/invite/release/history records, events, subscriptions, app user storage, report screenshots, browser sessions, OAuth attempts, idempotency responses and the outbox. The bucket holds packages as `packages/SHA256` and media as `media/APP/SHA256`. Treat both as private service data: session tokens, webhook secrets and short-lived secret replay responses are present. The private signing keys are in neither, they come from `APPS_SIGNING_KEYS`. Keep them safe separately.

Back up Postgres with its own tools (snapshots, `pg_dump`), and keep old versions of the files in the bucket. Take the database first and the files afterwards: files are only ever added, so then every file that the database names is there. Restore to a separate database and bucket, and test catalog, private access and artifact downloads before switching traffic. Keep Accounts backups and deployment versions available because app registration, users and webhook delivery remain owned by Accounts.

**Old server:** everything is in `APPS_DATA_DIR`: `apps.sqlite`, `packages/`, and `media/` with the types in `.mime` files. A `telemetry/` directory left by an earlier release is no longer used. Take a consistent backup using SQLite's backup API, or stop the API and copy the entire directory. Copying only a live database file while ignoring WAL state is not a consistent backup.

Replays of ordinary catalog mutations are durable. Create/rotate/webhook responses containing a secret are replayable for ten minutes; then plaintext is removed and retry returns `secret_replay_expired` without executing the action again. Save one-time secrets promptly. Never log them in release notes, reports or CI output.

`GET /healthz` and `GET /health` prove the process responds, and `GET /readyz` that it reaches Postgres and takes requests. Neither proves that the bucket, Accounts, workers or mail are functioning. A complete deployment verification exercises:

- Accounts browser sign-in on each hostname, CLI login/refresh/logout, invalid-audience rejection, and sign-in return paths.
- Real app creation and Accounts registration, imported IDs/users, accepted authors and admin-only access changes.
- Public anonymous browsing/install and private account/domain filtering, including direct download/media access.
- Actual validation for every advertised target and exact three-command failure output.
- Development/production promotion, fresh installation, receipt counting, channel switching, update and uninstall.
- Incoming/cancelled/declined invitations, private email delivery, one review per account and persisted audit history.
- Accounts webhook generation before the endpoint, saved subscriptions without unexpected rotation, signed delivery, and explicit secret rotation.
- Persistent data recovery and the installed updater’s behavior after a host reboot.

These checks depend on operator-provisioned services and hardware. Local unit tests, fixture browser tests and a successful web build remain useful evidence, but do not substitute for these external outcomes.
