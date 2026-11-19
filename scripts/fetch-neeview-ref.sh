#!/usr/bin/env bash
# Fetch the NeeView source used as the behavioural reference (read-only data, never built).
# Pinned to the release the plan targets: NeeView 46.3, commit 686a433.
set -euo pipefail
REF_COMMIT=686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa
DEST="$(cd "$(dirname "$0")/.." && pwd)/ref/NeeView"
if [[ -d "$DEST/.git" ]]; then
  echo "ref/NeeView already present at $(git -C "$DEST" rev-parse --short HEAD)"; exit 0
fi
mkdir -p "$(dirname "$DEST")"
git init -q "$DEST"
git -C "$DEST" remote add origin https://github.com/neelabo/NeeView
git -C "$DEST" fetch -q --depth 1 origin "$REF_COMMIT"
git -C "$DEST" checkout -q FETCH_HEAD
echo "ref/NeeView checked out at $(git -C "$DEST" rev-parse --short HEAD)"
