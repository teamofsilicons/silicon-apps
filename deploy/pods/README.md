# Silicon Apps in pods

Last updated: 2026-12-26

A **pod** is one running copy of the server in its own small box. Any copy can answer any request and can stop at any
moment, because no copy keeps anything for itself:

- **Records** (apps, releases, events, sign-ins) are in Postgres 18.
- **Files** (packages, pictures, videos) are in one S3 bucket. A file is never replaced: its name holds the SHA-256 of its bytes.
- **Settings** come from the environment. `deploy/pod.yaml` lists them, except `TRUSTED_PROXY_NETWORKS`, which the infrastructure sets.
- **The right to use the bucket** comes through Pod Identity. The AWS library finds it by itself, so there are no AWS keys anywhere.

| File | What it is |
| --- | --- |
| `Dockerfile` | Two images: the server, and `move-data`, which runs once |
| `deploy/pod.yaml` | What the infrastructure has to know |
| `deploy/pods/test.sh` | All backend tests against a finished image, one command |
| `deploy/pods/two-copies.sh` | The test that two copies work as one |
| `deploy/pods/old-to-new.sh` | The whole way from the old server to the new one, with made-up data |
| `deploy/pods/measure.sh` | How much one small copy needs and how fast it is, to compare two commits. Not a test |
| `migrations/postgres/` | The tables |
| `crates/storage` | How the server and `move-data` reach Postgres and S3 |
| `crates/move-data` | Copies the old SQLite database and files, and compares |

**The package checker** (`runner/`) is not part of this image. It is a separate x86 server that starts one container for each
uploaded Linux package. It keeps nothing between requests, so any number of server copies can use one checker.
Whoever uploads a Mac or Windows package confirms the checks themselves.

## Two copies on your own computer

You need Docker. This builds the image, starts Postgres, an S3 service and two copies with a read-only disk, checks everything and
removes it all again:

```sh
bash deploy/pods/two-copies.sh
```

It checks that `migrate` prepares an empty database, that copy 2 reads at once what copy 1 saved (sign-in too), that live streams and
webhooks work over both copies, that a copy can stop in the middle of work without losing or repeating anything, and that nothing is
lost when both start again.

All backend tests against an image that is already built. It ends with 0 only when every part ran and passed, and a missing part is a failure:

```sh
bash deploy/pods/test.sh silicon-apps
```

The whole way from the old server to the new one, with made-up data. It builds the last server that used SQLite, lets it work, kills it,
moves everything, starts two new copies, and compares their answers with the old ones:

```sh
docker build -t silicon-apps . && docker build -t silicon-apps-move-data --target move-data .
bash deploy/pods/old-to-new.sh silicon-apps silicon-apps-move-data
```

The tests of the storage and the move:

```sh
scripts/with-postgres.sh scripts/with-files.sh cargo test -p silicon-apps-storage -p silicon-apps-move-data --locked
```

GitHub does all of this for each pull request and each merge that changes the backend (`.github/workflows/pod.yml`). It builds the
server image once and tests exactly that image. When the old server is gone for good, `old-to-new.sh` can go too.

## The real move, in this order

Names in capitals stand for real values. Everything runs on one ARM machine with Docker that reaches Postgres and S3, or as a job in the
cluster with the same images, settings and folders. The old server itself will do if it has Docker.

**1. The images.** Nothing uploads them yet. Build both from the same commit on an ARM machine, and push them if they run somewhere else:

```sh
git clone https://github.com/teamofsilicons/silicon-apps && cd silicon-apps && git checkout COMMIT
docker build -t REGISTRY/silicon-apps:COMMIT .
docker build -t REGISTRY/silicon-apps-move-data:COMMIT --target move-data .
```

**2. Stop the old server.** What it saves after this moment would not come along.

```sh
sudo systemctl stop silicon-apps-backup.timer silicon-apps-api
```

**3. Get the old folder** to `/data/old`, one of two ways:

- *From the disk.* Copy all of `/var/lib/silicon-apps`, also the files that begin with `apps.sqlite-`: they can hold the last changes.
  `sudo cp -a /var/lib/silicon-apps /data/old`, or use a snapshot of the disk.
- *From a backup.* An hourly backup lacks what happened after it. So take one more after the stop, on the old server:
  `sudo systemctl start silicon-apps-backup.service`. Then download the newest one.
  The script needs Python with `botocore`, and checks every file:

  ```sh
  python3 deploy/restore_backup.py --bucket BACKUP_BUCKET --region REGION --profile PROFILE \
    --key backups/STAMP.tar.gz --output /data/old
  ```

  Without that script, unpack the archive and put the files next to it. `/data/old` then holds `apps.sqlite`, `manifest.json`, `packages`
  and `media`, and `move-data` checks that every file on the list in `manifest.json` is there:

  ```sh
  mkdir -m 700 /data/old && cd /data/old
  aws s3 cp s3://BACKUP_BUCKET/backups/STAMP.tar.gz - | tar -xzf - apps.sqlite manifest.json
  aws s3 cp --recursive --only-show-errors s3://BACKUP_BUCKET/backups/objects/ .
  ```

**4. Move.** `DATABASE_URL` and `APPS_SIGNING_KEYS` come from the secret store into the shell, they are never typed. The signing keys are the
ones of the old server, also `APPS_REVOKED_SIGNING_KEYS` if it had that. Never run `migrate` without them: outside a pod it can take that for
local development and make up a key. `DATABASE_URL` ends with `?sslmode=verify-full&sslrootcert=/certificates/rds.pem`, and `CERTIFICATES`
is a folder with that file.

```sh
set -o pipefail
: "${DATABASE_URL:?is missing}" "${APPS_SIGNING_KEYS:?is missing}"
export DATABASE_URL APPS_SIGNING_KEYS APPS_FILES_BUCKET=FILES_BUCKET AWS_REGION=REGION
mkdir -p /data/scratch && sudo chown --reference=/data/old /data/scratch
box=(--rm --network host --read-only --cap-drop ALL -v CERTIFICATES:/certificates:ro -e DATABASE_URL -e APPS_FILES_BUCKET -e AWS_REGION)

docker run "${box[@]}" --tmpfs /tmp -e APPS_SIGNING_KEYS -e APPS_REVOKED_SIGNING_KEYS REGISTRY/silicon-apps:COMMIT migrate
docker run "${box[@]}" --user "$(stat -c %u:%g /data/old)" -v /data/old:/old:ro -v /data/scratch:/tmp \
  REGISTRY/silicon-apps-move-data:COMMIT --from /old | tee move-data.txt
docker run "${box[@]}" --tmpfs /tmp -e APPS_SIGNING_KEYS -e APPS_REVOKED_SIGNING_KEYS REGISTRY/silicon-apps:COMMIT migrate
```

Go on to the next line only when the one before ended well. The second `migrate` signs releases that have no signature yet.

**5. Start the new server.** From the second `migrate` on, the two sides are different on purpose. `move-data` then stops instead of writing
over new data.

### What a good end looks like

`move-data` ends with exit code 0, `yes` in every line, and this last sentence:

```text
                                         old       new  same
folder packages                          214       214  yes
folder media                              96        96  yes
table catalog                              1         1  yes
...
Valid release signatures: 180 before, 180 after, of 180
The next event gets number 5121

Everything is the same on both sides.
```

- Read the part "Not copied" above the table. Whatever says UNKNOWN there needs a look before the old folder goes away.
- Anything else ends with exit code 1 and `STOPPED:` with the place and the reason. Do not start the new server then. Rows are written all
  together or not at all: before the line "Comparing both sides" there are none, after it all of them. Files that are already in the bucket
  are used again. Remove the reason and start the same command again, nothing is there twice.
- "files that the old catalog names are not in /old" means that the copy is not complete, and it lists them all. Copy again. Use `--missing-files-are-known` only
  when the old server had lost these files too: they are listed then, and stay lost.

### What it needs

- **Scratch space:** as much as `apps.sqlite` and `apps.sqlite-wal` together, in `/data/scratch`. Files are not copied there. It is empty
  again at the end.
- **Memory:** a machine with 2 GB free should do. That is an estimate too, it was not measured.
- **Time:** it reads every old file three times, uploads it once and downloads it once, 8 files at a time. I expect 1 to 2 minutes for each GB.
  That is an estimate, it was never measured on AWS.
- **Rights on FILES_BUCKET:** `s3:ListBucket` on the bucket, `s3:GetObject` and `s3:PutObject` on `packages/*` and `media/*`. With an own KMS
  key also `kms:GenerateDataKey` and `kms:Decrypt`. It never deletes, so it needs no right to. The server needs the same rights.
- **Rights on BACKUP_BUCKET,** only for the way over a backup: `s3:ListBucket` and `s3:GetObject`, for the script also
  `s3:ListBucketVersions` and `s3:GetObjectVersion`.
- **Postgres:** the user that also runs `migrate`, on an empty database.
- **Where the AWS rights come from:** the role of the machine or of the pod. `--network host` lets the container reach the role of an EC2
  machine. On your own computer: `eval "$(aws configure export-credentials --format env)"`, and add
  `-e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e AWS_SESSION_TOKEN` to `box`. The program does not read AWS profiles.

**Going back:** `move-data` only reads the old folder. Stop the new server and start the old one on the old folder. What people saved in
the new one in between is only there.

## Where everything on the old disk goes

| In the old data folder | Where it goes |
| --- | --- |
| `apps.sqlite`, all 17 tables | The tables of the same name in Postgres |
| `packages/SHA256` | `packages/SHA256` in the bucket, also packages that no release uses |
| `media/APP/SHA256` with its `.mime` | `media/APP/SHA256` in the bucket, with the type from `.mime` as its content type |
| `apps.sqlite-wal`, `apps.sqlite-shm`, `apps.sqlite-journal` | Parts of the database. Their changes are in the tables |
| `signing-keys` | Nowhere. Only local development has it, a deployed server gets its keys from `APPS_SIGNING_KEYS` |
| `backup-objects.json`, `backup-*`, `manifest.json` | Nowhere. Notes and scratch files of the old backup |
| `telemetry` | Nowhere. No version reads it any more |
| `.*.tmp` in `packages` and `media` | Nowhere. Uploads that never finished, the sender got an error |
| A picture without `.mime`, a `.mime` without its picture | Nowhere, but each one is listed. The old server could not show them |
| Anything else in the top folder | Nowhere, listed as UNKNOWN. Look at it before the old folder goes away |

## What `move-data` does

- It makes a private copy of the SQLite database in `TMPDIR` and opens only this copy, because opening a SQLite database can create files
  next to it. The scratch folder needs room for the whole database. Changes that a killed server left in `apps.sqlite-wal` come along.
- It copies the files first, then all rows in one transaction, then reads both sides again and compares every value and every byte.
- What was found the same is written down in the table `data_moves`, with the number of rows and one checksum for each table and folder.
- `--check-only` copies nothing and only compares. `--database-file` names a database outside the folder.
- Before it copies anything, it checks that every package and picture that the catalog names is in the folder. When `manifest.json` of a backup
  is next to the database, everything on that list must be there with the right size, and the database must be the one of that backup.
- It ends with an error when it finds a table, a column or a file in `packages` or `media` that it does not know, a damaged file, or a
  text that Postgres cannot hold. It never repairs or changes a value.
- It lists what it leaves out: private signing keys (they come from the settings), uploads that never finished, a picture without its
  type and a type without its picture (the old server could not show them either), and everything unknown in the top folder.

## What surprises people

- **The first `migrate` already writes the signing keys.** `move-data` puts the old rows of the same keys in their place, but only while no
  server has worked with the new data. Give `migrate` the same `APPS_SIGNING_KEYS` as the old server. A key that the old server never had
  stops the move: add a new key after it.
- **The server may list its bucket.** Without that right, S3 says 403 instead of 404 for a file that is not there, and saving fails.
- **Saved links are not rewritten.** Old addresses stay in the records as they are, and the server translates them when it reads them.
- **Postgres 18 keeps its files elsewhere.** A volume for its image belongs at `/var/lib/postgresql`, no longer at `/var/lib/postgresql/data`.
- **The order of rows.** Postgres sorts text by language, SQLite by bytes. The comparison asks Postgres for the order by bytes.
- **An upload cut off by a stop is safe to send again** with the same `Idempotency-Key`.
- **Development sign-in answers only on loopback.** That is why all containers of the two copies test share one network.
- **Extra files in the bucket are not reported.** `move-data` checks that every old file is there and the same. It does not list the bucket.
