#!/usr/bin/env bash
# Fetch the pinned PDFium build for this platform into packaging/pdfium/out/.
#
# The PDF provider loads libpdfium at run time and falls back to its pure-Rust
# renderer without it, so nothing requires this. Run it to test or ship the
# PDFium backend: LT_PDFIUM_LIBRARY then names packaging/pdfium/out/lib/libpdfium.so
# (or lib/libpdfium.dylib, bin/pdfium.dll), and the provider's tests find it there.
#
# The pin file names the release and each asset's SHA-256; a download that does
# not match is deleted. PDFIUM_BASE_URL replaces the release host, for tests and mirrors.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PIN="$ROOT/packaging/pdfium/pin.txt"
OUT="$ROOT/packaging/pdfium/out"
BASE="${PDFIUM_BASE_URL:-https://github.com/bblanchon/pdfium-binaries/releases/download}"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) PLATFORM=linux-x64 ;;
  Linux-aarch64 | Linux-arm64) PLATFORM=linux-arm64 ;;
  Darwin-x86_64) PLATFORM=mac-x64 ;;
  Darwin-arm64) PLATFORM=mac-arm64 ;;
  MINGW*-x86_64 | MSYS*-x86_64 | CYGWIN*-x86_64) PLATFORM=win-x64 ;;
  *) echo "no pinned PDFium build for $(uname -s)-$(uname -m)" >&2; exit 2 ;;
esac
PLATFORM="${PDFIUM_PLATFORM:-$PLATFORM}"

RELEASE="$(awk '$1 == "release" { print $2 }' "$PIN")"
ASSET=""; WANT=""
read -r ASSET WANT < <(awk -v p="$PLATFORM" '$1 == p { print $2, $3 }' "$PIN") || true
if [[ -z "${ASSET:-}" || -z "${WANT:-}" ]]; then
  echo "$PIN has no entry for $PLATFORM" >&2; exit 2
fi

sha256() {
  if command -v sha256sum > /dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

if [[ -f "$OUT/.sha256" && "$(cat "$OUT/.sha256")" == "$WANT" ]]; then
  echo "PDFium ($PLATFORM) already present in $OUT"; exit 0
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
curl --fail --silent --show-error --location --output "$WORK/$ASSET" "$BASE/$RELEASE/$ASSET"
GOT="$(sha256 "$WORK/$ASSET")"
if [[ "$GOT" != "$WANT" ]]; then
  echo "checksum mismatch for $ASSET: expected $WANT, got $GOT" >&2; exit 1
fi
rm -rf "$OUT"
mkdir -p "$OUT"
# The archive is untrusted until its checksum matched; extract nothing outside OUT.
tar -xzf "$WORK/$ASSET" -C "$OUT" --no-same-owner
echo "$WANT" > "$OUT/.sha256"
echo "PDFium $(awk '$1 == "version" { print $2 }' "$PIN") ($PLATFORM) unpacked into $OUT"
