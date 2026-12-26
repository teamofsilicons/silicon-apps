#!/bin/bash
# All backend tests against a finished image: bash deploy/pods/test.sh IMAGE
# Ends with 0 only when every part ran and passed. A part that is missing counts as failed.
set -uo pipefail
cd "$(dirname "$0")" || exit 1
image="${1:-}"
[ -n "$image" ] || { echo "Say which image: bash deploy/pods/test.sh IMAGE" >&2; exit 2; }
docker image inspect "$image" >/dev/null || { echo "FAIL there is no image $image" >&2; exit 1; }
failed=0
for part in two-copies.sh api-test/run.sh; do
  echo "== $part"
  if [ ! -f "$part" ]; then echo "FAIL $part is missing"; failed=1
  elif bash "$part" "$image"; then echo "PASS $part"
  else echo "FAIL $part"; failed=1
  fi
done
exit "$failed"
