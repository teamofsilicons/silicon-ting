#!/bin/bash
# All backend tests against a finished image: one copy that stops and crashes, two copies, and every API call. Ends with 0 only if all pass.
#
#   bash deploy/pods/test.sh IMAGE
set -euo pipefail
[ $# = 1 ] || { echo "Usage: test.sh IMAGE"; exit 2; }
docker image inspect "$1" > /dev/null
unset PART KEEP_GOING
result=$(mktemp); trap 'rm -f "$result"' EXIT
bash "$(dirname "$0")/two-copies.sh" "$1" 2>&1 | tee "$result"
grep -q "^All checks passed" "$result"
