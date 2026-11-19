#!/usr/bin/env bash
set -euo pipefail

mkdir -p target/coverage
cargo locate-project --workspace --message-format plain > target/coverage/manifest.txt
cargo llvm-cov nextest --workspace --locked --lcov --output-path target/coverage/lcov.info
