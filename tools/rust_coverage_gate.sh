#!/usr/bin/env bash
# Run the workspace through nextest with LLVM coverage; compare only this branch's changes.
set -euo pipefail

compare_branch="${DIFF_COVER_COMPARE_BRANCH:-origin/main}"
if ! git rev-parse --verify --quiet "${compare_branch}^{commit}" >/dev/null; then
  git fetch origin "${compare_branch#origin/}"
fi

if [[ -n "${NATIVE_COVERAGE_DIR:-}" ]]; then
  reports=("$NATIVE_COVERAGE_DIR"/lcov-{Linux,macOS,Windows})
else
  bash tools/collect_rust_coverage.sh
  reports=(target/coverage)
fi
# A single trace adds hit counts for shared lines and retains target-only misses.
uv run --locked python tools/merge_lcov.py "${reports[@]}" > target/coverage/combined.info
uv run --locked diff-cover target/coverage/combined.info --compare-branch="$compare_branch" --fail-under=90

# Forge's companion gate exercises the Python tools against the same diff.
DIFF_COVER_FAIL_UNDER=90 bash tools/coverage_gate.sh
