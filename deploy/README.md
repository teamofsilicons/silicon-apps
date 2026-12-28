# Deployment examples

For optional Ting 0.4 live event delivery, follow [Ting session setup](../docs/ting-sessions.md#enable-on-a-deployment). Register the event type with the protected Apps service environment before enabling `SILICON_TING_BACKEND_URL`; the default without it remains direct event delivery.

The live API runs in pods: `pod.yaml` names what it needs, and [pods/README.md](pods/README.md) describes it.

These files are installation templates. No infrastructure, domains, credentials, mail transport, or native workers are provisioned by adding them to the repository.

- `local.env.example`: configuration consumed by `bash scripts/dev.sh` after copying to `.env`.
- `api.env.example`: API configuration; replace all credential and endpoint placeholders. The optional, commented `APPS_HISTORICAL_APP_IDS` lists comma-separated `app_id:owner_uuid` entries, such as `dm:zQo`: each reserves a historical Silicon Accounts app ID of 1 or 2 characters, which new apps cannot use, for the one account (by its case-sensitive Accounts UUID) allowed to create it. Only that account, signed in, sees the ID as available and can create it; to everyone else it is an invalid ID. The API refuses to start on a malformed value. See [Reserve a historical app ID for its owner](../docs/operations.md#reserve-a-historical-app-id-for-its-owner).
- `runner.env.example`: isolated Linux worker configuration. Replace image placeholders with pre-pulled immutable digests.
- `runner-gateway.env.example`: the same Python process routing selected targets to authenticated HTTPS workers on separate hosts.
- `Caddyfile`: the API at `backend.apps.teamofsilicons.com`, with unbuffered event streams and security headers. It serves no pages; the store is on Vercel ([store/README.md](../store/README.md)).
- `silicon-apps-api.service`: one API process under systemd. Its records and files are in Postgres and S3.
- `package.py` and `install.py`: build the auditable release archive and install it on a host; see [PRODUCTION.md](PRODUCTION.md).
- `silicon-apps-runner.service`: a dedicated Linux Docker worker. Its scratch path must be visible to the local container engine; Docker access must be provisioned separately.

Create the named service users and install reviewed environment files with restricted permissions. Each release at `/opt/silicon-apps/releases/<revision>` holds `bin/`, `deploy/` and `runner/`, and the `current` symlink selects one atomically; `install.py` does all of this. Use the corresponding release's API executable in the supervised service. Do not run a development server as the public web service. Linux units are examples for systemd; macOS validation hosts need their own supervised Python runner with `sandbox-exec` available. Windows hosts need compatible Hyper-V container infrastructure or a separate isolated protocol worker. These examples do not provision either. The user’s `silicon-apps daemon install` manages the client updater and is separate from these backend units.

Register the store callback on the `silicon-apps` Accounts application. It is on the store's address, and the store redirects it to the API, which ends the sign-in and sets the session cookie for both hosts:

```text
https://apps.teamofsilicons.com/v1/auth/callback
```

The first-party `developer` application uses `https://developers.teamofsilicons.com/auth/callback`. Its Next.js frontend, the `silicon-developers` repository on Vercel, hosts the common Apps and Accounts workspace. Its server-side Apps proxy uses the sealed developer session; the API verifies the developer audience only for authoring routes and still checks each immutable author UUID. The browser never receives its bearer token. The store redirects old `/developer` and `/docs` addresses and `developer.teamofsilicons.com` to `https://developers.teamofsilicons.com`.

Read [the operations guide](../docs/operations.md) before activating the examples. In particular, runner availability must correspond to native execution that actually exists; catalog support for a target does not provision a worker.

## First-party native releases

Release `silicon-apps` and `silicon-accounts` like every other app: upload the packages with the CLI, create a development release and promote it. See [Build and deliver releases](../docs/operations.md#build-and-deliver-releases).

**Old server:** `publish-first-party.py` and `publish-migrated-apps.py` write releases straight into the SQLite catalog in `/var/lib/silicon-apps`, and `backup.py` and `restore_backup.py` save and restore it. They do not reach the Postgres of the live API. `.github/workflows/package-artifacts.yml` uses the checks of `publish-first-party.py` when it stages a draft GitHub release.
