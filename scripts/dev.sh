#!/usr/bin/env bash
# Starts the API and the website on this computer: bash scripts/dev.sh
# Settings come from .env. Without DATABASE_URL it starts a Postgres in Docker and keeps its data for the next time.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -f .env ]]; then set -a; source .env; set +a; fi
mkdir -p .dev/logs
if [[ -z "${DATABASE_URL:-}" ]] && ! docker info >/dev/null 2>&1; then
  printf 'The API needs Postgres. Start Docker, or set DATABASE_URL in .env to the address of a Postgres 18.\n' >&2
  exit 1
fi
cargo build --workspace
if [[ ! -d web/node_modules ]]; then npm --prefix web ci; fi
pids=()
postgres=
stop() {
  trap - EXIT
  # The API first, so that it can finish what it writes.
  for pid in ${pids[@]+"${pids[@]}"}; do kill "$pid" 2>/dev/null || true; done
  for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" 2>/dev/null || true; done
  [[ -z "$postgres" ]] || docker stop "$postgres" >/dev/null 2>&1 || true
}
trap stop EXIT
trap 'exit 130' INT TERM
if [[ -z "${DATABASE_URL:-}" ]]; then
  # One name for each checkout, so two checkouts never share a database, and two runs never open the same one.
  name="silicon-apps-dev-$(pwd | cksum | cut -d' ' -f1)"
  if [[ -n "$(docker ps -aq --filter "name=^$name\$")" ]]; then
    printf 'The database of this checkout already runs. Stop the other scripts/dev.sh first. If there is none: docker stop %s\n' "$name" >&2
    exit 1
  fi
  docker run -d --rm --name "$name" -e POSTGRES_PASSWORD=local -p 127.0.0.1::5432 -v "$name:/var/lib/postgresql" postgres:18-alpine >/dev/null
  postgres="$name"
  port="$(docker port "$name" 5432/tcp | head -1 | sed 's/.*://')"
  ready=
  for _ in $(seq 1 120); do
    if docker exec "$name" pg_isready -q -h 127.0.0.1 -U postgres 2>/dev/null; then ready=1; break; fi
    sleep 0.5
  done
  if [[ -z "$ready" ]]; then docker logs "$name" >&2 || true; printf 'Postgres did not start.\n' >&2; exit 1; fi
  export DATABASE_URL="postgres://postgres:local@127.0.0.1:$port/postgres"
  printf 'Database: the Docker volume %s. To start from nothing: docker volume rm %s\n' "$name" "$name"
fi
if [[ -z "${APPS_FILES_BUCKET:-}" && -z "${APPS_FILES_DIR:-}" ]]; then export APPS_FILES_DIR=.dev/files; fi
export APPS_STOP_DELAY_SECONDS="${APPS_STOP_DELAY_SECONDS:-0}"
if ! target/debug/apps-server migrate >.dev/logs/migrate.log 2>&1; then
  cat .dev/logs/migrate.log >&2
  exit 1
fi
target/debug/apps-server serve >.dev/logs/server.log 2>&1 & pids+=("$!")
if [[ -n "${APPS_RUNNER_TOKEN:-}" ]]; then
  if [[ ! -x .dev/runner-venv/bin/python ]]; then
    python3 -m venv .dev/runner-venv
    .dev/runner-venv/bin/pip install -r runner/requirements.txt
  fi
  .dev/runner-venv/bin/python runner/server.py >.dev/logs/runner.log 2>&1 & pids+=("$!")
fi
npm --prefix web run dev >.dev/logs/web.log 2>&1 & pids+=("$!")
printf 'Silicon Apps: http://127.0.0.1:4311/store\nDeveloper: http://127.0.0.1:4311/developer\nLogs: .dev/logs/\n'
while true; do
  for pid in "${pids[@]}"; do
    if ! kill -0 "$pid" 2>/dev/null; then
      printf 'A service stopped; inspect .dev/logs/.\n' >&2
      exit 1
    fi
  done
  sleep 2
done
