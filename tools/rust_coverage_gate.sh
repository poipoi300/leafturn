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
diff_args=(--compare-branch="$compare_branch" --fail-under=90)
if [[ ${GITHUB_EVENT_NAME:-} == push && ${GITHUB_REF:-} == refs/heads/main ]]; then
  # A force push can replace history. Compare the two tips for both languages.
  diff_args+=(--diff-range-notation=..)
  uv run --locked coverage run -m pytest
  uv run --locked coverage xml -o coverage.xml
  uv run --locked diff-cover coverage.xml "${diff_args[@]}"
else
  DIFF_COVER_FAIL_UNDER=90 bash tools/coverage_gate.sh
fi
# Spike harnesses keep their logic in tested library modules, so only their
# binary entry points are exempt. Everything under crates/ stays covered.
# Bash 3.2 (macOS /bin/bash) lacks the Bash 4 array readers and treats an empty array as unset
# under `set -u`, so patterns are read line by line into the non-empty diff_args.
spike_patterns=$(bash tools/spike_coverage_excludes.sh)
if [[ -n $spike_patterns ]]; then
  diff_args+=(--exclude)
  while IFS= read -r pattern; do
    diff_args+=("$pattern")
  done <<<"$spike_patterns"
fi
uv run --locked diff-cover target/coverage/combined.info "${diff_args[@]}"
