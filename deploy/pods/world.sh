# What the tests with real containers share: Postgres, an S3 service, stand-ins for the neighbours, and copies of the server.
# Read by two-copies.sh and old-to-new.sh. They set `run`, a name for this run, before.
#
# All containers share one network, so that the server's development sign-in works: it answers on loopback only.
finish() {
  code=$?
  names="$(docker ps -a --filter "name=^$run-" --format '{{.Names}}')"
  if [ "$code" != 0 ]; then
    for name in $names; do
      case "$name" in *-postgres|*-files|*-client) ;; *) echo "--- $name"; docker logs --tail 40 "$name" 2>&1 ;; esac
    done
  fi
  [ -z "$names" ] || docker rm -f -v $names >/dev/null 2>&1
  [ -z "${built:-}" ] || docker rmi $built >/dev/null 2>&1
  [ -z "${volume:-}" ] || docker volume rm "$volume" >/dev/null 2>&1
  [ -z "${scratch:-}" ] || rm -rf "$scratch"
  exit "$code"
}
trap finish EXIT
trap 'exit 130' INT TERM HUP
must() { "$@" || { echo "FAIL could not run: $1 $2 ${3:-}"; exit 1; }; }
client() { docker exec "$run-client" python /two_copies.py "$@"; }

must docker run -d --name "$run-postgres" -e POSTGRES_PASSWORD=test --tmpfs /var/lib/postgresql postgres:18-alpine >/dev/null
network="container:$run-postgres"
must docker run -d --name "$run-files" --network "$network" adobe/s3mock:5.2.3 >/dev/null
must docker run -d --name "$run-client" --network "$network" python:3.13-alpine sleep infinity >/dev/null
must docker cp deploy/pods/two_copies.py "$run-client:/two_copies.py" >/dev/null
must docker exec -d "$run-client" python /two_copies.py neighbours
for _ in $(seq 1 60); do docker exec "$run-postgres" pg_isready -q -h 127.0.0.1 -U postgres && break; sleep 0.5; done
must client bucket

# Made up for this run.
key="test:$(head -c 32 /dev/urandom | base64)"
places=(
  -e "DATABASE_URL=postgres://postgres:test@127.0.0.1:5432/postgres"
  -e APPS_FILES_BUCKET=apps -e APPS_FILES_ENDPOINT=http://127.0.0.1:9090
  -e AWS_ACCESS_KEY_ID=test -e AWS_SECRET_ACCESS_KEY=test -e AWS_REGION=us-east-1 -e AWS_EC2_METADATA_DISABLED=true
)
settings=(
  -e "APPS_SIGNING_KEYS=$key"
  -e SILICON_ACCOUNTS_BACKEND_URL=http://127.0.0.1:8090 -e SILICON_ORGANIZATIONS_BACKEND_URL=http://127.0.0.1:8090  # never the real ones
  -e APPS_RATE_LIMIT_READS_PER_MINUTE=0 -e APPS_RATE_LIMIT_WRITES_PER_MINUTE=0
)
development=(
  -e APPS_DEV_AUTH=1 -e APPS_ACCOUNTS_APP_SECRET=test
  -e SILICON_APPS_BACKEND_URL=http://127.0.0.1:8081 -e SILICON_APPS_URL=http://127.0.0.1:8081
)
tmp="$(sed -n 's/^size:.* tmp: \([0-9]*\)Mi .*/\1/p' deploy/pod.yaml)"  # as much as a real pod gets
[ -n "$tmp" ] || { echo "FAIL deploy/pod.yaml does not say how large /tmp is"; exit 1; }
box=(--network "$network" --read-only --tmpfs "/tmp:size=${tmp}m" --user 65532:65532 --cap-drop ALL --security-opt no-new-privileges --memory 1g)
copy() { # copy NUMBER
  must docker run -d --name "$run-$1" "${box[@]}" "${places[@]}" "${settings[@]}" "${development[@]}" -e "APPS_BIND=127.0.0.1:808$1" "$image" serve >/dev/null
}
migrate() { docker run --rm "${box[@]}" "${places[@]}" "${settings[@]}" "${development[@]}" "$image" migrate; }
point() { # point NUMBER WORDS COMMAND...
  local number="$1" words="$2"; shift 2
  if "$@"; then echo "PASS $number. $words"; else echo "FAIL $number. $words"; failed=1; fi
}
