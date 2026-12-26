#!/bin/bash
# The whole way from the old server to the new one, as on the day of the move:
#   bash deploy/pods/old-to-new.sh IMAGE MOVE_IMAGE [OLD_IMAGE]
# MOVE_IMAGE is the image with /move-data. The server's image has it too, and the cluster uses that one.
#
# Lets the last server with SQLite and local files work, kills it, runs `migrate`, `move-data` and `migrate`, starts two
# copies of the new server, and checks that they say the same as the old one did. All data is made up. Builds the old
# server when no OLD_IMAGE is given. Needs Docker. Everything is removed at the end.
set -uo pipefail
cd "$(dirname "$0")/../.."
run="silicon-apps-old-$$"
image="${1:-}"; move="${2:-}"; old="${3:-}"
failed=0
[ -n "$image" ] && [ -n "$move" ] || { echo "Say which images: bash deploy/pods/old-to-new.sh IMAGE MOVE_IMAGE [OLD_IMAGE]" >&2; exit 2; }
. deploy/pods/world.sh

if [ -z "$old" ]; then
  # The last server that kept its data on its own disk.
  commit=ad66841bd1aa1f501c283ba533978a7d67bdf26c
  git cat-file -e "$commit" 2>/dev/null || must git fetch -q --depth 1 origin "$commit"
  scratch="$(mktemp -d)"; built="$run"; old="$run"
  git archive "$commit" | tar -x -C "$scratch" || exit 1
  cat > "$scratch/Dockerfile" <<'END'
FROM rust:1.98-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p silicon-apps-server --bin apps-server && install -D target/release/apps-server /out/server
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /out/server /server
ENTRYPOINT ["/server"]
END
  must docker build -q -t "$old" "$scratch" >/dev/null
fi
volume="$run-data"
must docker volume create "$volume" >/dev/null
must docker run --rm -v "$volume:/data" python:3.13-alpine chown 65532:65532 /data
must docker run -d --name "$run-old" "${box[@]}" -v "$volume:/data" -e APPS_DATA_DIR=/data -e APPS_BIND=127.0.0.1:8081 -e "APPS_SIGNING_KEYS=$key" \
  -e APPS_DEV_AUTH=1 -e APPS_ACCOUNTS_APP_SECRET=test -e APPS_ACCOUNTS_URL=http://127.0.0.1:8090 -e APPS_ORGANIZATIONS_URL=http://127.0.0.1:8090 \
  -e APPS_PUBLIC_URL=http://127.0.0.1:8081 -e APPS_RATE_LIMIT_READS_PER_MINUTE=0 -e APPS_RATE_LIMIT_WRITES_PER_MINUTE=0 "$old" >/dev/null
for _ in $(seq 1 60); do docker exec "$run-client" python /two_copies.py old_ready 2>/dev/null && break; sleep 0.5; done

on_the_old_one() { docker exec -e ONE_COPY=1 "$run-client" python /two_copies.py "$@"; }
old_works() { on_the_old_one share && on_the_old_one once && on_the_old_one photograph && docker kill "$run-old" >/dev/null; }
# As in the cluster: the scratch copy of the old database is in the old folder's own volume, because /tmp is small there.
move_data() {
  docker run --rm "${box[@]}" -v "$volume:/old" "${places[@]}" -e TMPDIR=/old --entrypoint /move-data "$move" --from /old "$@"
}
moved() { migrate && move_data && move_data >/dev/null && move_data --check-only >/dev/null && migrate; }
new_knows() { copy 1; copy 2; client ready 8081 8082 && client compare && client again; }
refused() {
  if move_data > /dev/null 2>&1; then echo "  move-data ran over the new data"; return 1; fi
  client still
}
point 1 "The old server works, and is killed" old_works
[ "$failed" = 0 ] || exit 1
point 2 "migrate, move-data (three times) and migrate" moved
[ "$failed" = 0 ] || exit 1
point 3 "Both new copies say what the old server said, and people are still signed in" new_knows
point 4 "Old webhooks get new events" client carry_on
point 5 "move-data does not touch the new server's data" refused
exit $failed
