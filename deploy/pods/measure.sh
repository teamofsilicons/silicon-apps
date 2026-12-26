#!/bin/bash
# How much one small copy of the server needs, and how fast it is: bash deploy/pods/measure.sh IMAGE
#
# Gives one copy a quarter of a processor and 128 MB, and a made-up catalog. Run it with the images of two commits on the
# same machine to compare them: the numbers of different machines say nothing about each other. Not a test and not part
# of test.sh. Needs Docker and curl, and takes about four minutes. Everything is removed at the end.
set -uo pipefail
cd "$(dirname "$0")/../.."
run="silicon-apps-measure-$$"
image="${1:-}"
[ -n "$image" ] || { echo "Say which image: bash deploy/pods/measure.sh IMAGE" >&2; exit 2; }
. deploy/pods/world.sh
must docker cp deploy/pods/measure.py "$run-client:/measure.py" >/dev/null
measure() { docker exec -i "$run-client" python /measure.py "$@"; }
sql() { docker exec -i "$run-postgres" psql -U postgres -qAt -v ON_ERROR_STOP=1 "$@"; }

# One app comes in through the server. The catalog is made of copies of it, and `migrate` signs them.
migrate >/dev/null || { echo "FAIL migrate"; exit 1; }
copy 1
must client ready 8081
must measure one_app
must docker rm -f "$run-1" >/dev/null
sql -c 'SELECT document FROM catalog' | measure many_apps | sql || { echo "FAIL the catalog could not be made"; exit 1; }
migrate >/dev/null || { echo "FAIL migrate"; exit 1; }

must docker run -d --name "$run-1" "${box[@]}" --cpus 0.25 --memory 128m --memory-swap 128m "${places[@]}" "${settings[@]}" "${development[@]}" \
  -e APPS_BIND=127.0.0.1:8081 "$image" serve >/dev/null
must client ready 8081

docker_socket="$(docker context inspect -f '{{.Endpoints.docker.Host}}')"
used() { # nanoseconds of processor time since the start, and bytes of memory now
  curl -sf --unix-socket "${docker_socket#unix://}" "http://docker/containers/$run-1/stats?stream=false&one-shot=true" | measure used
}
echo "Image: $(( $(docker image inspect -f '{{.Size}}' "$image") / 1000000 )) MB"
sleep 60
before="$(used)" || { echo "FAIL Docker does not say what the copy uses"; exit 1; }
sleep 30
after="$(used)" || { echo "FAIL Docker does not say what the copy uses"; exit 1; }
must measure idle 30 $before $after
must measure requests
after="$(used)" || { echo "FAIL the copy did not live through the requests"; exit 1; }
echo "Memory after all requests: $(( ${after#* } / 1000000 )) MB"
