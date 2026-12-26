#!/bin/bash
# The complete API test: bash deploy/pods/api-test/run.sh IMAGE
#
# Starts Postgres, an S3 service, stand-ins for every other service and the finished image as a pod runs it, and calls every
# route over HTTP. First everything with one copy, then the same cases again with two copies, as a part of its own.
# Ends with 0 when all cases passed, 1 when something failed with one copy, 2 when only the part with two copies failed.
# A case that could not run ("not covered") counts as failed.
#
# Needs Docker and openssl. The network has no way out, so nothing reaches a real service. Everything is removed at the end.
set -uo pipefail
cd "$(dirname "$0")" || exit 1
image="${1:-}"
[ -n "$image" ] || { echo "Say which image: bash deploy/pods/api-test/run.sh IMAGE" >&2; exit 1; }
run="silicon-apps-api-$$"
python="python:3.13-alpine"
postgres="postgres://postgres:test@postgres:5432"
root="$(cd ../../.. && pwd)"
bad=1  # the code for a failure in the part that runs
work="$(mktemp -d)" || exit 1
mkdir "$work/shared" "$work/secret"

finish() {
  code=$?
  trap - EXIT
  docker ps -aq --filter "name=$run-" | xargs docker rm -f -v >/dev/null 2>&1
  # shellcheck disable=SC2046
  kill $(jobs -p) 2>/dev/null
  docker network rm "$run" >/dev/null 2>&1
  rm -rf "$work"
  exit "$code"
}
trap finish EXIT
trap 'exit 130' INT TERM HUP
must() { "$@" || { echo "FAIL could not run: $1 $2 ${3:-}"; exit "$bad"; }; }
box() { # box NAME DOCKER_OPTIONS... starts a container in the background
  local name="$1"; shift
  must docker run -d --name "$run-$name" "$@" >/dev/null
}

# Webhooks go only to public addresses, so this closed network uses some from a block that nobody uses on the internet.
for start in 0 32 64 96 128 160 192 224; do
  net="192.88.99"
  docker network create --internal --subnet "$net.$start/27" --ip-range "$net.$((start + 16))/28" "$run" >/dev/null 2>&1 && break
done
must docker network inspect "$run" >/dev/null
tester="$net.$((start + 4))" stand_ins="$net.$((start + 5))"

# A certificate authority for this run only. The server trusts it through SSL_CERT_FILE, like any other.
{
  cat > "$work/secret/settings" <<'END'
[req]
distinguished_name = name
prompt = no
[name]
CN = Test of Silicon Apps
[authority]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[server]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = DNS:hooks.example.com, DNS:inside.example.com
END
  cd "$work/secret" &&
  openssl ecparam -name prime256v1 -genkey -noout -out ca.key &&
  openssl req -x509 -new -key ca.key -config settings -extensions authority -days 2 -out ca.pem &&
  openssl ecparam -name prime256v1 -genkey -noout -out hooks.key &&
  openssl req -new -key hooks.key -config settings -out hooks.csr &&
  openssl x509 -req -in hooks.csr -CA ca.pem -CAkey ca.key -CAcreateserial -extfile settings -extensions server -days 2 -out hooks.pem &&
  chmod 755 "$work" "$work/secret" && chmod 644 ./*.pem hooks.key &&
  cd - >/dev/null
} 2>"$work/openssl.log" || { cat "$work/openssl.log"; echo "FAIL could not make a certificate"; exit 1; }

box postgres --network "$run" --network-alias postgres -e POSTGRES_PASSWORD=test --tmpfs /var/lib/postgresql postgres:18-alpine
box files --network "$run" --network-alias files adobe/s3mock:5.2.3
start_stand_ins() {
  box stand-ins --network "$run" --ip "$stand_ins" --network-alias neighbours --network-alias hooks.example.com \
    -v "$PWD:/test:ro" -v "$work/secret:/secret:ro" -e PYTHONDONTWRITEBYTECODE=1 "$python" python /test/neighbours.py /secret/hooks.pem /secret/hooks.key
}
start_stand_ins
uuid_of() { docker exec "$run-stand-ins" python -c "import sys; sys.path.insert(0, '/test'); import neighbours; print(neighbours.uuid_of('$1'))"; }
reviewer="$(uuid_of reviewer)" dm_owner="$(uuid_of dm-owner)"
[ -n "$reviewer" ] && [ -n "$dm_owner" ] || { docker logs "$run-stand-ins"; echo "FAIL the stand-ins did not start"; exit "$bad"; }
sql() { docker exec "$run-postgres" "$@"; }
for _ in $(seq 1 120); do sql pg_isready -q -h 127.0.0.1 -U postgres && break; sleep 0.5; done

# Every address of another service is set here: without one the server would use the real service.
settings=(
  -e APPS_BIND=0.0.0.0:8080 -e SILICON_APPS_BACKEND_URL=https://backend.example.com -e SILICON_APPS_URL=https://example.com
  -e SILICON_ACCOUNTS_BACKEND_URL=http://127.0.0.1:8090 -e SILICON_ORGANIZATIONS_BACKEND_URL=http://127.0.0.1:8091
  -e SILICON_TING_BACKEND_URL=http://127.0.0.1:8092 -e APPS_ACCOUNTS_APP_SECRET=app-secret -e APPS_ACCOUNTS_SERVICE_TOKEN=service-token
  -e APPS_RUNNER_URL=http://neighbours:8093 -e APPS_RUNNER_TOKEN=runner-token -e APPS_RUNNER_TARGETS=linux-x86_64
  -e APPS_MAIL_URL=http://neighbours:8094 -e APPS_MAIL_TOKEN=mail-token
  -e APPS_FILES_ENDPOINT=http://files:9090
  -e AWS_ACCESS_KEY_ID=test -e AWS_SECRET_ACCESS_KEY=test -e AWS_REGION=us-east-1 -e AWS_EC2_METADATA_DISABLED=true
  -e "APPS_SIGNING_KEYS=test-new:$(openssl rand -base64 32),test-old:$(openssl rand -base64 32)"
  -e "APPS_FRIENDLINESS_REVIEWERS=$reviewer" -e "APPS_HISTORICAL_APP_IDS=dm:$dm_owner"
  -e SSL_CERT_FILE=/ca.pem -v "$work/secret/ca.pem:/ca.pem:ro"
)
main=(-e APPS_IMPORT_ACCOUNTS=1 -e APPS_RATE_LIMIT_READS_PER_MINUTE=0 -e APPS_RATE_LIMIT_WRITES_PER_MINUTE=0 -e APPS_RATE_LIMIT_STREAMS=0)
small=(-e APPS_IMPORT_ACCOUNTS=0 -e APPS_RATE_LIMIT_READS_PER_MINUTE=6 -e APPS_RATE_LIMIT_WRITES_PER_MINUTE=3 -e APPS_RATE_LIMIT_STREAMS=2
  -e "TRUSTED_PROXY_NETWORKS=$tester/32")
tmp="$(sed -n 's/^size:.* tmp: \([0-9]*\)Mi .*/\1/p' "$root/deploy/pod.yaml")"  # as much as a real pod gets
[ -n "$tmp" ] || { echo "FAIL deploy/pod.yaml does not say how large /tmp is"; exit "$bad"; }
closed=(--read-only --tmpfs "/tmp:size=${tmp}m" --user 65532:65532 --cap-drop ALL --security-opt no-new-privileges --memory 1g)

pod() { # pod NAME starts what holds the network of one copy
  box "$1-net" --network "$run" --network-alias "$1" --add-host "inside.example.com:10.0.0.1" -v "$PWD:/test:ro" "$python" python /test/pod.py neighbours 8090 8091 8092
  for _ in $(seq 1 100); do docker logs "$run-$1-net" 2>&1 | grep ready >/dev/null && return; sleep 0.1; done
  docker logs "$run-$1-net"; echo "FAIL the network of $1 did not start"; exit "$bad"
}
server() { # server NAME starts the image in the network of its pod, and keeps what it says
  local name="$1" database="$part" limits=("${main[@]}")
  case "$name" in limited-*) database="${part}_limited" limits=("${small[@]}");; esac
  box "$name" --network "container:$run-$name-net" "${closed[@]}" "${settings[@]}" "${limits[@]}" \
    -e "DATABASE_URL=$postgres/$database" -e "APPS_FILES_BUCKET=files-$part" "$image" serve
  docker logs -f "$run-$name" >>"$work/shared/$name.log" 2>&1 &
}
tables() { sql pg_dump -U postgres --schema-only "$part" >"$work/shared/tables-$1.sql"; }

# The tests ask for these by name, because only this script may use Docker.
hand_stop() {
  local before code; before=$(date +%s)
  docker stop -t 30 "$run-copy-1" >/dev/null || return 1
  code=$(docker inspect -f '{{.State.ExitCode}}' "$run-copy-1")
  echo "the copy needed $(($(date +%s) - before)) seconds to stop and ended with code $code"
  docker rm "$run-copy-1" >/dev/null && [ "$code" = 0 ]
}
hand_kill() { echo "the copy was killed"; docker rm -f "$run-copy-1" >/dev/null; }
hand_start() { server copy-1; }
hand_pause() { docker pause "$run-postgres" >/dev/null; }
hand_unpause() { docker unpause "$run-postgres" >/dev/null; }
hand_tables() { tables after; }
hands() {
  local word
  while [ -d "$work" ]; do
    sleep 0.1
    [ -f "$work/shared/please" ] || continue
    read -r word <"$work/shared/please"; rm "$work/shared/please"
    { case "$word" in stop | kill | start | pause | unpause | tables) "hand_$word" ;; *) false ;; esac; echo $?; } >"$work/shared/done.new" 2>&1
    mv "$work/shared/done.new" "$work/shared/done"
  done
}

make_bucket() {
  cat <<END
import http.client, time
for _ in range(120):
    try:
        connection = http.client.HTTPConnection('files', 9090, timeout=5)
        connection.request('PUT', '/files-$part')
        assert connection.getresponse().status in (200, 409)
        break
    except OSError:
        time.sleep(0.5)
else:
    raise SystemExit('the S3 service does not answer')
END
}

run_part() { # run_part DATABASE COPY... with fresh tables and files
  part="$1"; shift
  local copies="$*" name database helper code
  rm -f "$work"/shared/*
  for database in "$part" "${part}_limited"; do
    must sql createdb -U postgres "$database"
  done
  for name in $copies ${copies//copy/limited}; do pod "$name"; done
  for database in "$part" "${part}_limited"; do
    must docker run --rm --network "container:$run-copy-1-net" "${closed[@]}" "${settings[@]}" \
      -e "DATABASE_URL=$postgres/$database" -e "APPS_FILES_BUCKET=files-$part" "$image" migrate
  done
  must tables before
  must docker run --rm --network "$run" -v "$PWD:/test:ro" "$python" python -c "$(make_bucket)"
  for name in $copies ${copies//copy/limited}; do server "$name"; done
  hands & helper=$!
  docker run --rm --name "$run-test-$part" --network "$run" --ip "$tester" --user "$(id -u):$(id -g)" -e "COPIES=$copies" -e PYTHONDONTWRITEBYTECODE=1 -e PYTHONUNBUFFERED=1 \
    -v "$PWD:/test:ro" -v "$work/shared:/work" -v "$root/crates/server/src/routes.rs:/routes.rs:ro" "$python" python /test/test.py
  code=$?
  { kill "$helper"; wait "$helper"; } 2>/dev/null
  return "$code"
}
echo "== One copy"
run_part one copy-1
one=$?
for name in copy-1 limited-1; do docker rm -f "$run-$name" "$run-$name-net" >/dev/null; done
docker rm -f "$run-stand-ins" >/dev/null
start_stand_ins

echo "== Two copies, the same cases with requests to both in turn"
[ $one = 0 ] && bad=2
run_part two copy-1 copy-2
two=$?
echo "== One copy: $([ $one = 0 ] && echo passed || echo FAILED). Two copies: $([ $two = 0 ] && echo passed || echo FAILED)."
[ $one = 0 ] || exit 1
[ $two = 0 ] || exit 2
