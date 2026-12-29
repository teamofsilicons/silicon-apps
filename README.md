# Silicon Apps

Live event feeds support Ting 0.4 receiver sessions with cursor recovery and direct-delivery fallback. See [Ting session integration](docs/ting-sessions.md) for the API, CLI, privacy model and deployment setup.

Create, publish, discover, and install native CLIs and hosted MCP tools for Carbons and Silicons. This repository contains the Apps service, its primary Rust client, package tooling, the `silicon-apps` CLI and updater, and the store frontend. The shared Apps and Accounts developer frontend lives in the `silicon-developers` repository and is served at `developers.teamofsilicons.com`.

The requirements live in [understanding/UNDERSTANDING.md](understanding/UNDERSTANDING.md). Authors can publish a CLI, an MCP endpoint, or both. Publication is immediate. The team reviews each newly published app separately for a Silicon Friendly level.

Apps can optionally define [per-user settings storage](docs/user-storage.md): a shared schema, independent values per account, and a shared `anon` record per app. User verification permits scoped reads; the owning app must also prove its identity for writes. Run `silicon-apps docs storage` for the CLI and API guide.

## Run locally

Requirements: Rust 1.98 or newer, a C compiler, Docker or a Postgres 18 of your own, Node.js 24 or newer, npm, pnpm 10 for the store, and Python 3.11 or newer for the package runner. The official Silicon Accounts Rust client comes from crates.io (`silicon-accounts-client`); building Apps does not require a sibling checkout. Real sign-in and authoring require a running Silicon Accounts deployment with the Apps integration described in [operations](docs/operations.md#connect-silicon-accounts).

From this directory:

```sh
cp deploy/local.env.example .env
# Configure the Accounts URL, Apps secret, and private service token in .env.
bash scripts/dev.sh
```

The API listens at `127.0.0.1:4310`. The helper also starts the earlier frontend, [`web/`](web/README.md), at [127.0.0.1:4311](http://127.0.0.1:4311/store). With a runner token configured, it starts the isolated runner at `127.0.0.1:4312` too. Service logs are under `.dev/logs/`.

The store itself is [`store/`](store/README.md). Start it against that API in another terminal:

```sh
cd store
pnpm install
pnpm dev
```

Open [the store](http://127.0.0.1:8710). Its server and its pages call the API at the API's own address. To sign in there, set `SILICON_APPS_URL=http://127.0.0.1:8710` in `.env`. Creation and management links open [the shared developer portal](https://developers.teamofsilicons.com); set `SILICON_DEVELOPERS_URL` for the store to use a local one.

Without configured Accounts or runners, public browsing still works, but there are initially no published apps. Sign-in, global app creation, and package validation report their missing dependencies. The frontend does not insert demo listings. For a CLI-only isolated fixture environment, see [development authentication](docs/operations.md#isolated-development-authentication).

## Use the CLI

For the latest prebuilt CLI and Accounts, use the [combined installation commands](https://developers.teamofsilicons.com/docs/apps/start/install#install-apps-and-accounts-together). Accounts installs with `silicon-apps install silicon-accounts` and receives updates through Apps.

To build and install the CLI from this checkout:

```sh
cargo install --path crates/cli
silicon-apps --help
silicon-apps accounts --json
silicon-apps login status --json
```

Point the CLI at a local stack explicitly. Up to version 0.4.1 these two settings are called `server` and `accounts`:

```sh
silicon-apps config apps-backend-url http://127.0.0.1:4310
silicon-apps config accounts-backend-url http://127.0.0.1:YOUR_ACCOUNTS_PORT
silicon-apps login --slt TOKEN
silicon-apps search
```

Public search and public production installs work without login. Installed commands live in the selected home’s `.apps/bin`; add that directory to your shell’s `PATH`.

```sh
silicon-apps install ring
silicon-apps install 'ring>dev'
silicon-apps install 'ring@1.2.3'
silicon-apps install 'ring>dev@0.4.0'
silicon-apps installed
silicon-apps daemon install
silicon-apps daemon status --json
```

`ring` is an example identifier; use an app that exists on your configured service. Exact versions choose the initial release, and subsequent updates follow the installed channel. `silicon-apps daemon install` configures launchd, systemd user services, or Windows Task Scheduler. See [state and updates](docs/operations.md#cli-state-and-updates) before using multiple homes or moving a CLI executable.

## Install through Silicon MCP

```sh
silicon-apps search productivity --min-level L2
silicon-apps show ring
silicon-apps install ring --mcp
silicon-apps mcp-auth ring login
ring --help
```

The default install prefers the current production CLI on your platform. When there is no matching build it uses the listed MCP endpoint, if available. `--mcp` explicitly chooses the server. Use it with an unversioned app ID. A failed package validation or signature check stops installation.

Silicon Apps installs the latest signed `silicon-mcp` production package from the selected registry. It creates a command in the usual `.apps/bin` directory, already on PATH after the standard Apps install. Use the name in the receipt (for example `ring1` if `ring` is taken). For OAuth, log in as shown above. Skip that step for public tools. To check or clear credentials use `silicon-apps mcp-auth ring status` or `silicon-apps mcp-auth ring logout`. The endpoint connects on first use.

The Apps updater follows the runtime's production channel. Installing a new CLI release never changes the variant you selected. If the publisher changes the endpoint, inspect it with `show` and explicitly reinstall to start a new profile. To switch back to the CLI, rerun `silicon-apps install ring` when a production package is available.

## Publish an app

```sh
silicon-apps login --slt TOKEN
silicon-apps create ring --name Ring
# Save the app_secret immediately; it is shown once.
silicon-apps setup ring details --tagline "Voice calls for Carbons and Silicons" --description-file description.txt --tags tools,productivity
silicon-apps setup ring access --visibility public
silicon-apps setup ring interface --api-docs https://example.org/docs
# Option A. Use your real Streamable HTTP URL. Omit --oauth for public servers.
silicon-apps setup ring mcp --url https://example.org/mcp --oauth
# Option B. For CLI distribution, prepare ./package with apps.yaml and binaries.
# For MCP alone skip to readiness. To offer both, complete both options.
silicon-apps validate ./package
silicon-apps pack ./package --output ./ring.tar.gz
silicon-apps upload ring --target linux-x86_64 ./ring.tar.gz
silicon-apps upload ring --target windows-x86_64 --confirm-platform-checks ./ring.tar.gz
silicon-apps upload ring --target macos-aarch64 --confirm-platform-checks ./ring.tar.gz
silicon-apps release ring --version 0.1.0 --package LINUX_PACKAGE_ID --package WINDOWS_PACKAGE_ID --package MACOS_PACKAGE_ID
# Or leave a required target out with a public 200–1000 character reason:
# silicon-apps release ring --version 0.1.0 --package LINUX_PACKAGE_ID --package MACOS_PACKAGE_ID --unsupported-file windows-x86_64=why.txt
silicon-apps promote ring DEVELOPMENT_RELEASE_ID --version 1.0.0
silicon-apps readiness ring
silicon-apps publish ring
```

Use the actual package and release IDs returned by the preceding commands. The description must contain 200–600 characters. New app IDs contain 3–30 lowercase letters, digits, hyphens or underscores and cannot change. CLI releases need validated packages for `linux-x86_64`, `windows-x86_64` and `macos-aarch64`, or a public reason for each required target they omit. Promote a release for default native installs. MCP-only apps need no archive or release. Use an HTTPS endpoint without credentials, a query string or a fragment. Local executable commands are never accepted as endpoint metadata.

Every target’s binary must provide `--help`, `accounts --json` containing its `app_id`, and `login status --json`. Local validation checks manifest, file and archive safety. Linux uploads use an isolated runner. Check Windows and macOS packages on the target OS before passing `--confirm-platform-checks`.

The developer website exposes the same operations through seven saved setup steps. Optional links, media, Accounts webhook updates, co-authors and private access can be configured through either interface. Explore each command with `--help` or read `silicon-apps docs publish`.

## Silicon Friendly

An independent team reviewer assigns the highest cumulative level the app meets. Unreviewed apps have no level. The badge is separate from customer ratings.

| Level | Evidence |
| --- | --- |
| L1 · Discoverable | Install and discover tools from help. |
| L2 · Scriptable | Finish a task with structured results and actionable errors. |
| L3 · Silicon sign-in | Use native Silicon authentication to sign in, verify identity and sign out. |

First publication queues a review and emails the team. Authors can request another check in **Publishing → Review and publish** or with `silicon-apps friendliness request ring`. Repeated requests while pending are combined.

Search and categories include published apps without a badge by default, even while a review is pending. Higher awards rank first in categories and discovery. Exact IDs, names and prefixes retain priority. A minimum level excludes apps without a badge. Choose a minimum in the store or use `--min-level L2` for L2 and L3. See [review operations](docs/operations.md#silicon-friendly-reviews).

## Packages and interfaces

| Path                                         | Responsibility                                                                                                                                                                                |
| -------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [`crates/package`](crates/package/README.md) | Manifest validation, deterministic `.tar.gz` packing, checksums and bounded extraction; never executes archive contents.                                                                      |
| [`crates/client`](crates/client/README.md)   | Stateless HTTP interface; authentication and installation adapters take explicit local state.                                                                                                 |
| `crates/cli`                                 | Stateful `silicon-apps` CLI built on the client package; bundled command tree and instructive docs.                                                                                                   |
| `crates/server`                              | Accounts authorization, catalog/access/reviews/history, records in Postgres, packages and media in S3, idempotency and delivery outbox.                                                                  |
| [`runner`](runner/README.md)                 | Authenticated target-routing gateway and isolated worker: native macOS, Linux Docker and a Windows Hyper-V container command path. Provisioning and target verification remain operator work. |
| `crates/storage`                             | How the server and `crates/move-data` reach Postgres and S3.                                                                                                                                  |
| `crates/move-data`                           | Copies the SQLite database and files of the old server to Postgres and S3, and compares them. See [the move](deploy/pods/README.md).                                                          |
| [`store`](store/README.md)                   | The store at `apps.teamofsilicons.com`: a Next.js site on Vercel that calls the API at `backend.apps.teamofsilicons.com`.                                                                     |
| [`web`](web/README.md)                       | The earlier Vite store, which `scripts/dev.sh` starts. It is not deployed. [Source provenance](web/vendor/silicon-ui/PROVENANCE.md) and the MIT notices are retained.                         |
| [`API_CONTRACT.md`](API_CONTRACT.md)         | User-facing HTTP contract, payloads, authentication and error semantics.                                                                                                                      |
| [`docs/operations.md`](docs/operations.md)   | Accounts integration, environment variables, nine-target runner provisioning, mail, deployment and recovery.                                                                                  |
| [`deploy`](deploy/README.md)                 | The pods of the live API, example environment files, Caddy routing and systemd units.                                                                                                                                   |

## Verify

The [requirements audit](docs/requirements-coverage.md) maps each capability to its implementation and evidence. [Local verification](docs/verification.md) records the initial service flows. [Deployment status](docs/deployment-status.md) is the record of 8 October 2026.

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
scripts/with-postgres.sh scripts/with-files.sh cargo test --workspace --locked
python3 -m venv .dev/runner-venv
.dev/runner-venv/bin/pip install -r runner/requirements.txt
.dev/runner-venv/bin/python -m unittest discover -s runner -v
npm --prefix web ci
npm --prefix web run build
cd web
npx playwright install --with-deps chrome
npm test
```

`scripts/with-postgres.sh` and `scripts/with-files.sh` start a Postgres and an S3 service in Docker for the tests. The store's checks are in [store/README.md](store/README.md#check-it).

Browser tests use API fixtures to verify contract behavior, private views, one-time secrets, review writes, upload failures, save failure recovery, keyboard focus and responsive layouts. They do not prove a deployed Accounts flow or a provisioned native runner. macOS runner isolation tests execute only on supported macOS hosts; native Windows and all Linux target execution need their own provisioned validation evidence.

CI runs these checks. A manually triggered package-artifact workflow builds all nine native targets and retains archives/checksums as workflow artifacts. It can stage them on a draft GitHub release. It does not publish an app, a GitHub release or crates, or deploy either domain. See [release delivery](docs/operations.md#build-and-deliver-releases) for the remaining operations and external integration checks.
