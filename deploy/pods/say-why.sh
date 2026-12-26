#!/bin/bash
# Runs a command, and when it fails, repeats the reason as one GitHub message, so that nobody has to look for it in the log:
#   deploy/pods/say-why.sh cargo test --workspace
set -uo pipefail
log="$(mktemp)"; trap 'rm -f "$log"' EXIT
"$@" 2>&1 | tee "$log"
code=${PIPESTATUS[0]}
[ "$code" = 0 ] && exit 0
why="$(sed $'s/\x1b\\[[0-9;]*m//g' "$log" | grep -vE '^ *(Compiling|Downloaded|Downloading) |\.\.\. ok$' | {
  lines="$(cat)"
  grep -E '^error|panicked at|\.\.\. FAILED|^ *(left|right):|^(FAIL|FAILED|STOPPED)|== .*FAILED|not covered' <<<"$lines" | head -40
  echo "--- the last lines:"; tail -30 <<<"$lines"; } | cut -c1-300)"
why="${why//'%'/%25}"; why="${why//$'\r'/}"; echo "::error::${why//$'\n'/%0A}"
exit "$code"
