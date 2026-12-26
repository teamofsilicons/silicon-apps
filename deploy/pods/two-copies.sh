#!/bin/bash
# The two copies test: bash deploy/pods/two-copies.sh [IMAGE]
#
# Starts Postgres, an S3 service and two copies of the server with a read-only disk, and checks that nothing is kept in
# one copy only. Builds the image first when no IMAGE is given. Needs Docker. Everything is removed at the end.
#
# All containers share one network, so that the server's development sign-in works: it answers on loopback only.
set -uo pipefail
cd "$(dirname "$0")/../.."
run="silicon-apps-two-$$"
image="${1:-}"
failed=0
logs() { for n in 1 2; do echo "--- copy $n"; docker logs --tail 40 "$run-$n" 2>&1; done; }
finish() {
  code=$?
  [ "$code" = 0 ] || logs
  docker rm -f -v "$run-1" "$run-2" "$run-open" "$run-client" "$run-files" "$run-postgres" >/dev/null 2>&1
  [ -z "${built:-}" ] || docker rmi "$built" >/dev/null 2>&1
  exit "$code"
}
trap finish EXIT
trap 'exit 130' INT TERM HUP
must() { "$@" || { echo "FAIL could not run: $1 $2 ${3:-}"; exit 1; }; }
if [ -z "$image" ]; then
  built="$run"; image="$run"
  must docker build -q -t "$image" . >/dev/null
fi

must docker run -d --name "$run-postgres" -e POSTGRES_PASSWORD=test --tmpfs /var/lib/postgresql postgres:18-alpine >/dev/null
network="container:$run-postgres"
must docker run -d --name "$run-files" --network "$network" adobe/s3mock:5.2.3 >/dev/null
must docker run -d --name "$run-client" --network "$network" python:3.13-alpine sleep infinity >/dev/null
must docker cp deploy/pods/two_copies.py "$run-client:/two_copies.py" >/dev/null
client() { docker exec "$run-client" python /two_copies.py "$@"; }
must docker exec -d "$run-client" python /two_copies.py neighbours
for _ in $(seq 1 60); do docker exec "$run-postgres" pg_isready -q -h 127.0.0.1 -U postgres && break; sleep 0.5; done
must client bucket

# Made up for this run.
key="test:$(head -c 32 /dev/urandom | base64)"
settings=(
  -e "DATABASE_URL=postgres://postgres:test@127.0.0.1:5432/postgres"
  -e APPS_FILES_BUCKET=apps -e APPS_FILES_ENDPOINT=http://127.0.0.1:9090
  -e AWS_ACCESS_KEY_ID=test -e AWS_SECRET_ACCESS_KEY=test -e AWS_REGION=us-east-1 -e AWS_EC2_METADATA_DISABLED=true
  -e "APPS_SIGNING_KEYS=$key"
  -e SILICON_ACCOUNTS_BACKEND_URL=http://127.0.0.1:8090 -e SILICON_ORGANIZATIONS_BACKEND_URL=http://127.0.0.1:8090  # never the real ones
  -e APPS_RATE_LIMIT_READS_PER_MINUTE=0 -e APPS_RATE_LIMIT_WRITES_PER_MINUTE=0
)
development=(
  -e APPS_DEV_AUTH=1 -e APPS_ACCOUNTS_APP_SECRET=test
  -e SILICON_APPS_BACKEND_URL=http://127.0.0.1:8081 -e SILICON_APPS_URL=http://127.0.0.1:8081
)
box=(--network "$network" --read-only --tmpfs /tmp:size=64m --user 65532:65532 --cap-drop ALL --security-opt no-new-privileges --memory 1g)
copy() { # copy NUMBER
  must docker run -d --name "$run-$1" "${box[@]}" "${settings[@]}" "${development[@]}" -e "APPS_BIND=127.0.0.1:808$1" "$image" serve >/dev/null
}
migrate() { docker run --rm "${box[@]}" "${settings[@]}" "${development[@]}" "$image" migrate; }
migrate && migrate || { echo "FAIL 0. migrate prepares an empty database, and a second run is harmless"; exit 1; }
echo "PASS 0. migrate prepares an empty database, and a second run is harmless"
copy 1
copy 2
must client ready 8081 8082

point() { # point NUMBER WORDS COMMAND...
  local number="$1" words="$2"; shift 2
  if "$@"; then echo "PASS $number. $words"; else echo "FAIL $number. $words"; failed=1; fi
}
stop_in_the_middle() {
  docker exec "$run-client" rm -f /tmp/started
  docker exec "$run-client" python /two_copies.py stopping & local requests=$!
  for _ in $(seq 1 100); do docker exec "$run-client" test -e /tmp/started && break; sleep 0.1; done
  local before; before=$(date +%s)
  docker exec "$run-client" touch /tmp/stopping
  docker stop -t 30 "$run-1" >/dev/null || return 1
  echo "  copy 1 needed $(( $(date +%s) - before )) s to stop"
  local good=0
  wait "$requests" || good=1
  local code; code=$(docker inspect -f '{{.State.ExitCode}}' "$run-1")
  [ "$code" = 0 ] || { echo "  copy 1 ended with code $code"; good=1; }
  return $good
}
start_again() {
  docker rm -f "$run-1" "$run-2" >/dev/null || return 1
  copy 1; copy 2
  client ready 8081 8082 && client again
}
point 1 "What copy 1 saves, copy 2 reads at once, sign-in too" client share
point 2 "A live stream on one copy gets what happens on the other" client live
point 3 "Every webhook arrives once" client once
idle="$(docker stats --no-stream --format '{{.MemUsage}}' "$run-1" | cut -d/ -f1)"
point 4 "Copy 1 stops in the middle of work: nothing is lost, nothing happens twice" stop_in_the_middle
point 5 "Both start again with nothing kept, and everything is there" start_again

# The settings of a real pod: port 8080 on every address, no development sign-in.
must docker run -d --name "$run-open" "${box[@]}" "${settings[@]}" -e APPS_BIND=0.0.0.0:8080 -e APPS_IMPORT_ACCOUNTS=0 \
  -e SILICON_APPS_BACKEND_URL=https://backend.example.com -e SILICON_APPS_URL=https://example.com \
  -e APPS_ACCOUNTS_APP_SECRET=test "$image" serve >/dev/null
point 6 "It is ready with the settings of a real pod" client ready 8080
[ "$failed" = 0 ] || docker logs --tail 20 "$run-open"

echo "Image: $(( $(docker image inspect -f '{{.Size}}' "$image") / 1000000 )) MB. Memory of a copy after points 1 to 3: ${idle:-?}"
exit $failed
