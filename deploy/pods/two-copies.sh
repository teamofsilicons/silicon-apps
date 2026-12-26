#!/bin/bash
# The two copies test: bash deploy/pods/two-copies.sh [IMAGE]
#
# Starts Postgres, an S3 service and two copies of the server with a read-only disk, and checks that nothing is kept in
# one copy only. Builds the image first when no IMAGE is given. Needs Docker. Everything is removed at the end.
set -uo pipefail
cd "$(dirname "$0")/../.."
run="silicon-apps-two-$$"
image="${1:-}"
failed=0
if [ -z "$image" ]; then
  built="$run"; image="$run"
  docker build -q -t "$image" . >/dev/null || { echo "FAIL the image could not be built"; exit 1; }
fi
. deploy/pods/world.sh

migrate && migrate || { echo "FAIL 0. migrate prepares an empty database, and a second run is harmless"; exit 1; }
echo "PASS 0. migrate prepares an empty database, and a second run is harmless"
copy 1
copy 2
must client ready 8081 8082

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
must docker run -d --name "$run-open" "${box[@]}" "${places[@]}" "${settings[@]}" -e APPS_BIND=0.0.0.0:8080 -e APPS_IMPORT_ACCOUNTS=0 \
  -e SILICON_APPS_BACKEND_URL=https://backend.example.com -e SILICON_APPS_URL=https://example.com \
  -e APPS_ACCOUNTS_APP_SECRET=test "$image" serve >/dev/null
point 6 "It is ready with the settings of a real pod" client ready 8080
[ "$failed" = 0 ] || docker logs --tail 20 "$run-open"

echo "Image: $(( $(docker image inspect -f '{{.Size}}' "$image") / 1000000 )) MB. Memory of a copy after points 1 to 3: ${idle:-?}"
exit $failed
