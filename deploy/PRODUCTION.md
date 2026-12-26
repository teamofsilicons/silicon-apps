# Native production deployment

**The API moved.** Since 26 December 2026 it runs in pods in AWS `ap-south-1` (Mumbai), see
[pods/README.md](pods/README.md). What this page says about the API host, Caddy, its secret and its backups describes the
old server in `us-east-2`.

**The package checker is still installed as described here**, on its own server. Since 27 December 2026 that server is
in Mumbai too: only the pods can reach its port, and it can only reach the internet, over HTTPS.

The API runs on one ARM64 host at `backend.apps.teamofsilicons.com`, beside one
separate x86_64 validation host, both in AWS `us-east-2`. The store's pages run
on Vercel at `apps.teamofsilicons.com` and are not part of this deployment; see
[store/README.md](../store/README.md). `stack.json` provisions the hosts, a stable
public address, private versioned artifact storage, scoped instance roles and
SSM administration. There are no inbound SSH rules. Only the API host can reach
the worker port. The worker cannot read the API's Accounts credentials.

The API host runs two services:

| service | listens on | runs |
|---|---|---|
| `silicon-apps-api` | `127.0.0.1:4310` | `bin/apps-server` as `silicon-apps`, data in `/var/lib/silicon-apps` |
| `caddy` | `:80`, `:443` | `bin/caddy` with `deploy/Caddyfile` as `caddy` |

Caddy answers only for `backend.apps.teamofsilicons.com` and sends every path to
the API: the event streams (`/v1/events/stream`,
`/v1/apps/{app_id}/events/stream`) unbuffered, everything else compressed and
with request bodies of at most 180 MB. A path the API does not know is its JSON
404. No page or redirect is served here. `/install.sh` and `/install.ps1` are,
for programs that install the CLI. Caddy leaves the store's key
(`X-Apps-Pages-Key`) out of its logs.

The common Apps and Accounts developer frontend remains in
`silicon-accounts/developer` and runs on the Accounts host at
`developers.teamofsilicons.com`. It does not serve store discovery. The
Accounts service owns sign-in, email delivery and account updates. Register the
`apps` application against an existing, verified Carbon owner, including both
callback URLs in the operations guide. Do not create an account or verify an
email as a shortcut to registration. An authenticated owner is also required to
publish the CLI in the Apps catalog; publishing GitHub archives alone does not
publish a catalog app.

## Build and stage

1. Run the repository checks (the Rust workspace and `python3 -m unittest discover -s deploy -p 'test_*.py'`).
   Build the API for `aarch64-unknown-linux-gnu.2.34` with `cargo zigbuild --release --locked
   --target aarch64-unknown-linux-gnu.2.34 -p silicon-apps-server --bin apps-server`.
2. Commit reviewed changes. Run
   `python3 deploy/package.py --caddy /path/to/caddy_2.11.7_linux_arm64.tar.gz`.
   The packager refuses a dirty tree or untracked files under `deploy/` and
   `runner/`, checks Caddy's pinned checksum, and bundles the API, Caddy, the
   worker and these tools.

   It writes an immutable archive and a receipt in `.dev/production`. The
   archive's `build.json` lists every file's hash and every symlink's target. It
   contains no runtime credentials or development databases. Pass `--api` when
   the executable was built into another target directory.
3. Upload that archive under `releases/<revision>.tar.gz` in the stack's private
   artifact bucket. Retain its receipt, full source revision and checksum.
4. Through SSM, download the archive on the intended host, verify its checksum
   **before** extracting or running its installer, then invoke `deploy/install.py`
   with `--archive`, `--sha256`, `--revision`, `--role`, `--secret`,
   `--secret-version-id` and `--bucket`. Pin the reviewed `AWSCURRENT` version;
   the installer refuses a version no longer current when it fetches it. Recheck
   that version after cutover as well. The secret argument is an ARN; never put
   secret values in SSM command text.
   `deploy/ssm.py INSTANCE SCRIPT` executes a reviewed, secret-free command file.

The installer reads runtime values with the instance's own role and writes
root-readable environment files. Complete releases live at
`/opt/silicon-apps/releases/<revision>`; an atomic `current` link chooses the live
version. The installer records the exact archive hash and revision in
`/opt/silicon-apps/deployment.json`. A healthy version endpoint alone is not proof
that the intended revision was deployed.

On the API host the installer, in order:

1. validates the runtime secret, including `APPS_SIGNING_KEYS` (below), and
   stops with a clear message before anything is installed if it is unusable;
2. extracts the archive and verifies every file hash and symlink target;
3. validates the candidate Caddyfile;
4. stops and disables the backup timer, refuses if its backup service is still
   running, then stops and disables public Caddy and the API (and the store that
   releases before the move to Vercel ran here). It uploads
   a catalog/package backup before writing units or switching `current`;
5. writes a durable `cutover-recovery.json` phase before starting the candidate,
   starts the API and waits up to five minutes for `/health`, checks its signing
   key, then records the new deployment;
6. clears the durable Caddy start fence only after the API is ready,
   and starts Caddy and the backup timer. The generated Caddy unit refuses to
   start while `/opt/silicon-apps/cutover-recovery.json` exists.

An error before the candidate may have started restores the old pointer, units
and prior service states. Once candidate startup is attempted, its startup may
already have written the catalog. On any subsequent error, the installer stops
and disables the API, Caddy and backup timer and leaves the recovery
receipt, previous release and backup in place. It **does not** automatically
restart the old binary or restore database bytes. The receipt is root-only and
contains public release metadata, not secret or catalog values. An interrupted
process or reboot may leave a receipt: the Caddy start condition keeps public
ingress fenced. Inspect actual unit state, executable and symlink, catalog and
backup, and resolve recovery under the deployment lock before starting anything.
The API's loopback listener and other host-local processes require separate
operator control; Caddy's fence is not a firewall for local clients.

Older Apps binaries do not preserve Interface metadata they do not recognize.
After a candidate may have written, starting old code against the new catalog
can erase those fields even on a later unrelated catalog write; do not restart
it or restore a backup blindly. Keep public writes stopped while deciding how to
preserve or recover all post-backup data. A stale recovery receipt blocks another
install and must not be removed merely to retry.

Upgrading a host that ran the store stops and disables `silicon-apps-store`
with the other public services and removes its unit once the new release is
live. Its system user stays. A failure before the candidate starts brings it
back with the rest.

## Required runtime configuration

The API secret requires `APPS_ACCOUNTS_APP_SECRET`,
`APPS_ACCOUNTS_SERVICE_TOKEN`, `APPS_RUNNER_URL`, `APPS_RUNNER_TOKEN`,
`APPS_DEV_AUTH=0`, `APPS_SIGNING_KEYS`, and the addresses:
`SILICON_APPS_BACKEND_URL=https://backend.apps.teamofsilicons.com`,
`SILICON_APPS_URL=https://apps.teamofsilicons.com` and
`SILICON_ACCOUNTS_BACKEND_URL=https://backend.accounts.teamofsilicons.com`.
Remove `APPS_PUBLIC_URL`, `APPS_ACCOUNTS_URL`, `APPS_ORGANIZATIONS_URL` and
`APPS_TING_URL`: the installer refuses a secret that still has one, and the API
does not start with it. Going back to a release from before December 2026 needs
the secret version from before too. It also requires
`SILICON_APPS_PAGES_KEY`, at least 32 random characters and the same value as on
Vercel: the store's server calls the API for every visitor from Vercel's
addresses, and only with this key does the API count each visitor separately.
The installer refuses a secret without it. Its data directory is `/var/lib/silicon-apps`.
The worker secret requires `APPS_RUNNER_TOKEN`. A Linux worker that also acts as
a gateway may include `APPS_RUNNER_WORKERS`, a single-line JSON object mapping
supported targets to exactly `url` and `token` fields. Each downstream token must
contain at least 32 ASCII characters without spaces. Remote URLs require verified
HTTPS; plain HTTP is limited to loopback. URL credentials, queries, fragments,
arbitrary paths, invalid ports and unsupported target names are rejected before
release preparation or host changes. See `deploy/runner-gateway.env.example`.

The installer carries these validated routes from the worker secret into
root-readable `worker.env`, alongside all four pinned Linux images. Keep the
routes in the secret: manual edits to `worker.env` are replaced on installation;
omitting the key or setting it to `{}` removes downstream routes. A failed
cutover restores the previous routes, credentials and environment-file mode.
Routes do not enable API targets or prove worker execution; verify each native
worker before changing `APPS_RUNNER_TARGETS`.

For workers using a private certificate authority, install that CA certificate in
the gateway host's system trust store before configuring the route. On the
Amazon Linux gateway, place the CA certificate in
`/etc/pki/ca-trust/source/anchors/` and run `update-ca-trust extract`. The worker
certificate must match the route's hostname or IP address in its subject
alternative names. The gateway uses Python's verified default TLS context;
there is no insecure verification option or per-route trust override. Keep
native worker ingress limited to the gateway and use separate downstream bearer
tokens. The CA certificate is public trust material; private keys stay on their
respective worker hosts.

Mail defaults to the official Accounts integration.

Silicon Apps records no telemetry. The API ignores the retired `APPS_TELEMETRY`,
`APPS_TELEMETRY_*`, `SPACE_STATION_URL` and `SPACE_STATION_HOME` keys and names
any still set when it starts (`Ignoring retired settings: …`), so they can be
removed from the secret.

`APPS_HISTORICAL_APP_IDS` is optional. It reserves historical Silicon Accounts
app IDs of 1 or 2 characters, which new apps cannot use, for the one account
allowed to create each: comma-separated `app_id:owner_uuid` entries, with the
owner's case-sensitive Accounts UUID. Only that account, signed in, sees the ID
as available and can create it (`silicon-apps create dm --name DM`); to everyone
else it is an invalid ID, so the list is never revealed. The ID must not be in
the Accounts registry, or it is taken. For DM the value is `dm:zQo`, reserving
`dm` for the account with UUID `zQo`. The installer writes every key of the
secret to `/etc/silicon-apps/api.env` during an install, so add the key before
installing the release that reads it; the API in service ignores keys it does
not know. Add it without printing the other values:

```sh
python3 - <<'PY'
import json, subprocess
arn = 'arn:aws:secretsmanager:us-east-2:234951665042:secret:silicon-apps/production/runtime-XDvPON'
aws = ['aws', '--profile', 'silicon-production', '--region', 'us-east-2', 'secretsmanager']
current = json.loads(subprocess.run(aws + ['get-secret-value', '--secret-id', arn, '--output', 'json'],
                                    check=True, capture_output=True, text=True).stdout)['SecretString']
secret = json.loads(current)
secret['APPS_HISTORICAL_APP_IDS'] = 'dm:zQo'
subprocess.run(aws + ['put-secret-value', '--secret-id', arn, '--secret-string', 'file:///dev/stdin'],
               input=json.dumps(secret), check=True, capture_output=True, text=True)
print('APPS_HISTORICAL_APP_IDS set; keys now:', ', '.join(sorted(secret)))
PY
```

The installer does not check this value. A malformed one stops the API at
startup with `invalid_historical_app_ids` and a message naming the entry, the
health wait of up to five minutes fails, and the installer rolls back to the
previous release and environment file. A valid one is logged at startup as
`Historical app IDs, each creatable only by its configured owner: dm.` Once the
app exists the entry has no further effect. See
[the operations guide](../docs/operations.md#reserve-a-historical-app-id-for-its-owner).

Set `APPS_RUNNER_TARGETS` only to execution environments that have actually
been deployed and verified (below). Other native release archives do not imply
other upload workers exist. macOS and Windows workers follow the isolation and
forwarding contracts in `runner/README.md`.

## Validation worker (four Linux targets)

The x86_64 worker validates `linux-x86_64`, `linux-i686`, `linux-aarch64` and
`linux-armv7hf` uploads. `deploy/install.py` pins one immutable per-platform
image for each (`WORKER_IMAGES`), all from the official
`python:3.14-slim-trixie` index the worker already used for `linux-x86_64`
(`python@sha256:f85c5697...55d2`, Python 3.14.8). The `linux-x86_64` image is
that index's `linux/amd64` manifest, so its bytes did not change. The runtime
includes CA certificates and a glibc compatible with Ubuntu 24.04 builds.

| target | Docker platform | how it runs on the x86_64 host |
|---|---|---|
| `linux-x86_64` | `linux/amd64` | natively |
| `linux-i686` | `linux/386` | natively, as a 32-bit process (the kernel needs 32-bit x86 support) |
| `linux-aarch64` | `linux/arm64` | QEMU user-mode emulation (`qemu-aarch64`) |
| `linux-armv7hf` | `linux/arm/v7` | QEMU user-mode emulation (`qemu-arm`) |

Emulation is registered for those two architectures only, by the official
`tonistiigi/binfmt` image pinned to the `linux/amd64` manifest of
`qemu-v10.2.3-68` (`BINFMT_IMAGE`). It registers each entry in
`/proc/sys/fs/binfmt_misc` with the F (fix binary) flag: the kernel opens the
emulator once, so every validation container can use it without the emulator
in its image, network or filesystem. Registrations are kernel state that a
reboot clears, so the installer adds `silicon-apps-binfmt.service`, a oneshot
unit that waits until `binfmt_misc` is really mounted, registers again at boot
from the local pinned image (`--pull=never`), checks that both entries are enabled with the F flag, and
runs before the worker. The worker unit requires it: if emulation cannot be
registered the worker stays down, and uploads get the retryable "worker
unavailable" answer instead of ARM packages failing validation.

On the worker host the installer, in order:

1. validates the runner token and optional downstream gateway routes, extracts
   and verifies the archive, and prepares the revision's Python environment;
2. pulls the four pinned images and the binfmt image, each with `--platform`;
3. registers `qemu-aarch64` and `qemu-arm` by running the binfmt image once,
   touching only those two entries, then requires both to be enabled with the
   F flag. Entries that already are (a live worker may be using them) are left
   until step 5;
4. self-checks every target: `python3` in each pinned image, under its platform
   and with the runner's container isolation, must report the expected
   `uname -m` (`x86_64`; `i686` or `x86_64`; `aarch64`; `armv7l` or `armv8l`)
   and word size (64, 32, 64, 32 bits). Any failure names the target, its exit
   code and error, and stops the install before any file or service changes;
5. writes `worker.env` with all four images in `APPS_RUNNER_IMAGES` and the
   secret's optional `APPS_RUNNER_WORKERS` routes, the worker
   and binfmt units and `/etc/silicon-apps/worker-image.json` (the four images,
   the index and the emulator image), switches `current`, enables and restarts
   `silicon-apps-binfmt` (proving the boot unit and registering from the pinned
   image; systemd stops the worker meanwhile), restarts the worker, waits
   for its 401 readiness answer, and runs the self-check again on the
   registrations the unit made. A failure here restores the previous files,
   `current` and service states; the two emulator registrations stay, since
   they only let ARM programs run under QEMU. The installer prints each
   target's result under `platforms`.

The worker needs neither the API's build nor a bucket. `deploy/package.py --worker` makes a small archive with the
installer, the runner and its test. On the server, as root:

```sh
python3 deploy/install.py --role worker --archive ARCHIVE --sha256 SHA256 --revision REVISION \
  --parameter PARAMETER_NAME --region REGION
```

`--parameter` names a Parameter Store parameter that holds only the runner token. The server's role may read that one
parameter and nothing else, because the server runs other people's programs.

Isolation flags, limits and tokens are unchanged. Keep the pinned images on the
host: the runner and the boot unit never pull, so `docker image prune -a` would
make validation fail. To move to a newer runtime, resolve the new index's four
per-platform digests (`docker buildx imagetools inspect` or the registry API),
update `WORKER_IMAGES` and its comment, and release the worker.

After a successful worker install, run `deploy/verify-worker.py --target T` on
the worker with a checksum-verified package for each Linux target, then add the
verified targets to the API's `APPS_RUNNER_TARGETS` (comma separated)
and restart the API. Restart the worker's server once as well and test again: the
emulation must come back by itself. A target the API lists but the worker has not verified
must not be enabled; `production.json` records the targets actually live.

## Release signing key

Every package Apps serves is signed with Ed25519, and the API refuses to start
without `APPS_SIGNING_KEYS` (`key_id:base64-seed` entries, comma separated,
newest first; `APPS_REVOKED_SIGNING_KEYS` lists key IDs CLIs must stop
trusting). The production key ID is `apps-2026-10`; its public key is pinned in
the CLI (`crates/client/src/signing.rs`) and mirrored in `deploy/install.py`,
which derives the public key from the seed in the secret and refuses a seed that
does not match. A wrong key would otherwise be recorded under that ID for good
and every install would fail verification.

The seed lives only in `~/.silicon-release/silicon-apps/release-signing-key.json`
on the operator's machine (the output of `apps-server signing-key generate
--key-id apps-2026-10`). Never print it, paste it into a terminal, commit it,
or put it in SSM command text. Add it to the runtime secret from that file
without displaying it:

```sh
python3 - <<'PY'
import json, pathlib, subprocess
arn = 'arn:aws:secretsmanager:us-east-2:234951665042:secret:silicon-apps/production/runtime-XDvPON'
aws = ['aws', '--profile', 'silicon-production', '--region', 'us-east-2', 'secretsmanager']
key = json.loads(pathlib.Path('~/.silicon-release/silicon-apps/release-signing-key.json').expanduser().read_text())
entry = key['env'].split('=', 1)[1]
assert entry.startswith('apps-2026-10:'), 'unexpected key file shape'
current = json.loads(subprocess.run(aws + ['get-secret-value', '--secret-id', arn, '--output', 'json'],
                                    check=True, capture_output=True, text=True).stdout)['SecretString']
secret = json.loads(current)
secret['APPS_SIGNING_KEYS'] = entry
subprocess.run(aws + ['put-secret-value', '--secret-id', arn, '--secret-string', 'file:///dev/stdin'],
               input=json.dumps(secret), check=True, capture_output=True, text=True)
print('APPS_SIGNING_KEYS set; keys now:', ', '.join(sorted(secret)))
PY
```

The first start of an API with a signing key reads every stored package's
install script and signs every existing release with the active key, then saves
the catalog (the journal shows `Release signing: read N package install scripts
and signed M release packages with apps-2026-10`). Take an on-demand backup
before installing, and note its key; the installer also uploads one after
stopping the API. After the release, `/.well-known/silicon-apps-keys.json`
must list `apps-2026-10` as active with the pinned public key, and a fresh
`silicon-apps install` must verify.

## DNS and verification

Point `backend.apps.teamofsilicons.com` to the API host, where Caddy obtains and
renews its certificate, and `apps.teamofsilicons.com` and the old
`developer.teamofsilicons.com` to the store's Vercel project.
`developers.teamofsilicons.com` is the common developer frontend. Preserve all
unrelated DNS records, including mail records. The store redirects
`developer.teamofsilicons.com`, its old `/developer` and `/docs` paths and the
old `/store` addresses.

Before accepting traffic:

- Verify the deployed executable hash, revision receipt, the two systemd
  services, local API health and public HTTPS responses for both addresses.
- Run `deploy/verify-worker.py` on the worker with a checksum-verified release
  archive, once per enabled Linux target (`--target`). It runs all three
  discovery commands inside the sandbox, retains their exact output and
  verifies unauthenticated requests return 401.
- Check the backend: `/health`, `/openapi.json`, `/.well-known/agent.json` and
  `/.well-known/silicon-apps-keys.json` answer with a strict CSP, `/install.sh`
  and `/install.ps1` are byte-identical to `scripts/`, and `/` and `/apps` are
  JSON 404s. Upload and download a package over 10 MB with an installed CLI, and
  check that app pictures and author photos in the catalog open. The first start
  points saved links at the backends' own addresses and logs how many it changed.
  `deploy/test_caddy.py` runs the routing
  against a local Caddy (`APPS_TEST_CADDY=/path/to/caddy`).
- Check the store: pages have a nonce CSP, the installers are byte-identical to
  `scripts/` as `text/plain` with `no-cache`, `/developer` and `/docs` answer
  308, signing in and out works, app pictures load, and `/v1/apps` is a JSON 404
  that names the backend.
- Check the common developer frontend and a real Accounts login.
- Publish via the authenticated author API/CLI, check anonymous public discovery
  and private access denial, and install from a fresh isolated client home.
- Verify hourly backups and a restore into a separate scratch directory before
  calling recovery tested.

## Backups and rollback

The installer configures an hourly systemd timer. Each `backups/<time>.tar.gz`
contains a consistent SQLite snapshot and a manifest with the SHA-256 and size
of every committed package, media file and MIME sidecar. The host checks the
catalog and its file references before publishing. It stages hard links to new
or changed files, verifies their hashes and uploads them under
`backups/objects/` before publishing the snapshot. Staging uploads are ignored.
The local `backup-objects.json` cache is scoped to one bucket and region. Removing
it forces a fresh upload. Never transfer the cache to a replacement host.

Keep bucket versioning enabled and preserve the stack's two lifecycle rules.
Hourly snapshots expire after 14 days. The writer refreshes shared objects
at least weekly while active. If a host stops or a file disappears just before
a refresh, S3 can hide that file behind an expiration marker before the last
snapshot expires. Its data version remains recoverable for 14 more days.
The shorter noncurrent rule applies only to `backups/20`, never to shared files.
An ordinary download of just the current objects can miss required data.
Check the timer and the age of the latest successful snapshot after every deploy.

Run a recovery drill from an authorized operator environment with Python 3 and
botocore installed. Use a private disk large enough for an uncompressed copy.
The operator needs GetObject for the snapshot plus ListBucketVersions and
GetObjectVersion for the shared prefix. Keep the production host write-only.
Select an hourly key and a new path outside live data and development fixtures.

```sh
umask 077
python3 deploy/restore_backup.py --profile silicon-deployment --region us-east-2 \
  --bucket "$BUCKET" --key "$HOURLY_KEY" --output "$NEW_PRIVATE_DIRECTORY"
```

The helper also reads the earlier full archives. Use `--version-id` for an
older snapshot version. It verifies the archive, the catalog, foreign keys,
file digests and referenced packages before exposing the recovered directory.
A failed check discards the partial copy. For an account move, recover a
complete copy or copy the required object versions too. Verify a fresh backup
and restore from the destination account before retiring the source.

A drill leaves the API online. For an actual cutover, stop the API, preserve
the current state, and restore the verified database, packages and media
together. Keep the files owned by `silicon-apps`, directories mode 0700 and
files mode 0600. Keep stale SQLite WAL and SHM files out of the restored
directory. Restart and verify catalog contents, package downloads and
authenticated behavior before restoring traffic.

Retain the prior release until live verification is complete. Code rollback
cannot undo a database migration by itself; restore a compatible backup when a
schema change is not backward compatible. The first signed release adds
signatures, event and subscription data to the catalog: to go back to a release
before it, restore the pre-deploy backup together with that release.
