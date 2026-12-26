# Silicon Apps in pods

Last updated: 2026-12-26

A **pod** is one running copy of the server in its own small box. Any copy can answer any request and can stop at any
moment, because no copy keeps anything for itself:

- **Records** (apps, releases, events, sign-ins) are in Postgres.
- **Files** (packages, pictures, videos) are in one S3 bucket. A file is never replaced: its name holds the SHA-256 of its bytes.
- **Settings** come from the environment. `deploy/pod.yaml` lists them all.

| File | What it is |
| --- | --- |
| `Dockerfile` | Two images: the server, and `move-data`, which runs once |
| `deploy/pod.yaml` | What the infrastructure has to know |
| `deploy/pods/two-copies.sh` | The test that two copies work as one |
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

It checks that copy 2 reads at once what copy 1 saved (sign-in too), that live streams and webhooks work over both copies, that a
copy can stop in the middle of requests, and that nothing is lost when both start again.

The tests of the storage and the move:

```sh
scripts/with-postgres.sh scripts/with-files.sh cargo test -p silicon-apps-storage -p silicon-apps-move-data --locked
```

## The real move, in this order

1. **Try it first.** Build with `docker build -t silicon-apps-move-data --target move-data .` and run steps 3 and 4 with a backup copy and
   a test database. The old server can keep running for that.
2. **Stop the old server.** What it saves after this moment would not come along.
3. `apps-server migrate` creates the tables.
4. Copy, compare, and read what it prints:

   ```sh
   docker run --rm --user "$(stat -c %u:%g OLD_FOLDER)" -v OLD_FOLDER:/old:ro -v SCRATCH_FOLDER:/tmp \
     -e DATABASE_URL -e APPS_FILES_BUCKET -e AWS_REGION silicon-apps-move-data --from /old
   ```

   It ends with "Everything is the same on both sides", or with STOPPED and the place of the problem. After a stop, no row was
   changed. Start it again when the reason is gone: it goes on where it was, and nothing is there twice.
5. `apps-server migrate` again. It adds the server's signing keys and signs releases that have no signature yet.
6. Start the new server.

Steps 3 and 5 are the same command. Run `move-data` for the last time before step 5 and before the new server starts: afterwards
the two sides are different on purpose, and it stops instead of writing over new data.

**Going back:** `move-data` only reads the old folder. Stop the new server and start the old one on the old folder. What people saved in
the new one in between is only there.

## What `move-data` does

- It makes a private copy of the SQLite database in `TMPDIR` and opens only this copy, because opening a SQLite database can create files
  next to it. The scratch folder needs room for the whole database. Changes that a killed server left in `apps.sqlite-wal` come along.
- It copies the files first, then all rows in one transaction, then reads both sides again and compares every value and every byte.
- `--check-only` copies nothing and only compares. `--database-file` names a database outside the folder, such as one from a backup.
- It ends with an error when it finds a table, a column or a file in `packages` or `media` that it does not know, a damaged file, or a
  text that Postgres cannot hold. It never repairs or changes a value.
- It lists what it leaves out: private signing keys (they come from the settings), uploads that never finished, a picture without its
  type and a type without its picture (the old server could not show them either), and everything unknown in the top folder.

## What surprises people

- **The first `migrate` may already write the signing keys.** `move-data` puts the old rows of the same keys in their place, but only while no
  server has worked with the new data.
- **Saved links are not rewritten.** Old addresses stay in the records as they are, and the server translates them when it reads them.
- **The order of rows.** Postgres sorts text by language, SQLite by bytes. The comparison asks Postgres for the order by bytes.
- **An upload cut off by a stop is safe to send again** with the same `Idempotency-Key`.
- **Development sign-in answers only on loopback.** That is why all containers of the two copies test share one network.
- **Extra files in the bucket are not reported.** `move-data` checks that every old file is there and the same. It does not list the bucket.
