#!/usr/bin/env bash
# Hold the ledger's Rust test IDs to the tests the harness registers on this
# lane. The listing is made first, outside any test run, so nothing is built
# from inside a running test.
set -euo pipefail

mkdir -p target
cargo nextest list --locked --workspace --message-format json > target/nextest-list.json
cargo run --locked --quiet -p xtask -- ledger registered target/nextest-list.json
