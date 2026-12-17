#!/usr/bin/env bash
# Type-check the shared reader libraries for the mobile target matrix.
set -euo pipefail

for target in aarch64-apple-ios aarch64-apple-ios-sim \
              aarch64-linux-android x86_64-linux-android; do
    printf 'Checking mobile reader libraries for %s\n' "$target"
    cargo check --locked --lib --no-default-features --target "$target" \
        -p lt-format-host -p lt-source -p lt-provider-zip -p lt-core \
        -p lt-raster -p lt-command -p lt-i18n -p lt-input -p lt-png -p lt-image
done
