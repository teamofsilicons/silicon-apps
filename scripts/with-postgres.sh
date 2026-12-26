#!/bin/bash
# Runs a command with an empty Postgres that exists only for it:
#   scripts/with-postgres.sh cargo test -p silicon-apps-server --locked
# The command finds it in TEST_DATABASE_URL. Needs Docker. Everything is removed at the end.
set -euo pipefail
name="silicon-apps-postgres-$$-$RANDOM"
trap 'docker rm -f -v "$name" >/dev/null 2>&1 || true' EXIT
docker run -d --name "$name" -e POSTGRES_PASSWORD=test -p 127.0.0.1::5432 --tmpfs /var/lib/postgresql/data \
  postgres:17-alpine -c max_connections=500 -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
port="$(docker port "$name" 5432/tcp | head -1 | sed 's/.*://')"
for _ in $(seq 1 60); do
  docker exec "$name" pg_isready -q -h 127.0.0.1 -U postgres 2>/dev/null && ready=1 && break
  sleep 0.5
done
[ "${ready:-}" = 1 ] || { echo "Postgres did not start" >&2; docker logs "$name" >&2; exit 1; }
TEST_DATABASE_URL="postgres://postgres:test@127.0.0.1:$port/postgres" "$@"
