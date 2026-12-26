#!/bin/bash
# Runs a command with an empty S3 service that exists only for it:
#   scripts/with-postgres.sh scripts/with-files.sh cargo test -p silicon-apps-storage --locked
# The command finds it in TEST_FILES_ENDPOINT. Needs Docker. Everything is removed at the end.
set -euo pipefail
name="silicon-apps-files-$$-$RANDOM"
trap 'docker rm -f -v "$name" >/dev/null 2>&1 || true' EXIT
docker run -d --name "$name" -p 127.0.0.1::9090 adobe/s3mock:4.11.0 >/dev/null
port="$(docker port "$name" 9090/tcp | head -1 | sed 's/.*://')"
for _ in $(seq 1 120); do
  curl -fsS -o /dev/null "http://127.0.0.1:$port/" 2>/dev/null && ready=1 && break
  sleep 0.5
done
[ "${ready:-}" = 1 ] || { echo "The S3 service did not start" >&2; docker logs "$name" >&2; exit 1; }
TEST_FILES_ENDPOINT="http://127.0.0.1:$port" TEST_NEEDS_FILES=1 \
  AWS_ACCESS_KEY_ID=test AWS_SECRET_ACCESS_KEY=test AWS_REGION=us-east-1 AWS_EC2_METADATA_DISABLED=true "$@"
