#!/usr/bin/env bash
# Run the workspace through nextest with LLVM coverage; compare only this branch's changes.
set -euo pipefail

compare_branch="${DIFF_COVER_COMPARE_BRANCH:-origin/main}"
if ! git rev-parse --verify --quiet "${compare_branch}^{commit}" >/dev/null; then
  git fetch origin "${compare_branch#origin/}"
fi

mkdir -p target/coverage
cargo llvm-cov nextest --workspace --locked --lcov --output-path target/coverage/lcov.info
uv run --locked diff-cover target/coverage/lcov.info --compare-branch="$compare_branch" --fail-under=90

# Forge's companion gate exercises the Python tools against the same diff.
DIFF_COVER_FAIL_UNDER=90 bash tools/coverage_gate.sh
