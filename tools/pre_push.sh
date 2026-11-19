#!/usr/bin/env bash
# Git lists every outgoing ref on stdin, but pre-commit's pre-push shim
# reads only the first. Gate each non-deleted ref's tip in its own run.
set -euo pipefail
status=0
while read -r _ local_sha _ _; do
  [[ "$local_sha" =~ ^0+$ ]] && continue  # A deletion has no commit to gate.
  PRE_COMMIT_TO_REF="$local_sha" \
    uv run --locked pre-commit run --hook-stage pre-push --all-files || status=1
done
exit "$status"
