#!/usr/bin/env bash
# Print the diff-cover --exclude patterns for spike binary entry points, one per line.
#
# diff-cover matches exclusions with fnmatch, whose `*` also matches `/`, so a pattern
# like `spikes/*/src/main.rs` would exempt nested paths such as
# `spikes/a/src/engine/src/main.rs`. Each spike directory is therefore named
# literally: only `spikes/<name>/src/main.rs` and files under `spikes/<name>/src/bin/`
# are exempt.
set -euo pipefail
shopt -s nullglob

# dotglob so a hidden directory is rejected below instead of silently skipped.
shopt -s dotglob

for dir in spikes/*/; do
  name=${dir#spikes/}
  name=${name%/}
  if [[ ! $name =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
    echo "spike directory '$name' must match [A-Za-z0-9][A-Za-z0-9._-]* to be exempted safely" >&2
    exit 1
  fi
  printf '%s\n' "spikes/$name/src/main.rs" "spikes/$name/src/bin/*"
done
