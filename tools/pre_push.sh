#!/usr/bin/env bash
# Installed as a copy at .git/hooks/pre-push (see README), so it cannot read
# anything from the checked-out tree: that tree may be any branch, or dirty.
# Git lists every outgoing ref on stdin, but pre-commit's pre-push shim reads
# only the first. Gate each non-deleted tip in a detached worktree of its own,
# with that tip's own pre-commit configuration and gate scripts.
set -euo pipefail

# A hook's inherited Git environment must not pin commands to the outer checkout.
unset $(git rev-parse --local-env-vars)

tree=
cleanup() {
  [[ -n "$tree" ]] || return 0
  if [[ -f "$tree/.git" ]]; then
    git worktree remove --force "$tree"
  else
    rmdir "$tree"
  fi
  tree=
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

status=0
while read -r _ tip _ _; do
  [[ "$tip" =~ ^0+$ ]] && continue  # A deletion has no commit to gate.
  tree=$(mktemp -d)
  git worktree add --quiet --detach "$tree" "$tip"
  if [[ ! -f "$tree/.pre-commit-config.yaml" ]]; then
    echo "pre-push: $tip has no .pre-commit-config.yaml, so nothing gates it" >&2
    status=1
  else
    (cd "$tree" && uv run --locked pre-commit run --hook-stage pre-push --all-files) || status=1
  fi
  cleanup
done
exit "$status"
