#!/bin/bash -eu
# Builds Leafturn's fuzz targets in OSS-Fuzz, whose cargo wrapper adds the
# sanitizer and coverage flags, and stages each target with its seed corpus
# and dictionary. The base image has no libheif, so probe_heif, the one target
# that links it, stays out: its heif feature is opt-in and never enabled here.
# It cannot be switched off with a flag instead, because OSS-Fuzz's coverage
# build replaces this command with a plain `cargo build --bins`.
set -euo pipefail

cd "$SRC/leafturn"
# The fuzz package is its own workspace, resolved from the main lockfile.
cp Cargo.lock fuzz/Cargo.lock
# rust-toolchain.toml pins a stable release; the fuzzers need the image's nightly.
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-nightly}"
cargo fuzz build -O --debug-assertions

release=fuzz/target/x86_64-unknown-linux-gnu/release
for source in fuzz/fuzz_targets/*.rs; do
  target=$(basename "$source" .rs)
  if [ "$target" = probe_heif ]; then
    continue
  fi
  cp "$release/$target" "$OUT/"
  (cd "fuzz/corpus/$target" && zip -q -r "$OUT/${target}_seed_corpus.zip" .)
  if [ -f "fuzz/dict/$target.dict" ]; then
    cp "fuzz/dict/$target.dict" "$OUT/$target.dict"
  fi
done
