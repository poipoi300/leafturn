#!/usr/bin/env bash
# pre-commit supplies only LOCAL_BRANCH when pushing a history with a new root.
set -euo pipefail
ref="${PRE_COMMIT_TO_REF:-${PRE_COMMIT_LOCAL_BRANCH:-}}"
if [[ -z "$ref" ]]; then
  exec "$@"  # Manual --all-files and CI operate on the current checkout.
fi

# A hook's inherited Git environment must not pin commands to the outer index.
unset $(git rev-parse --local-env-vars)
tree=$(mktemp -d)
cleanup() {
  if [[ -f "$tree/.git" ]]; then
    git worktree remove --force "$tree"
  else
    rmdir "$tree"
  fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
git worktree add --quiet --detach "$tree" "$ref"
(cd "$tree" && "$@")
