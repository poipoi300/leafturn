#!/usr/bin/env bash
# Builds the LGPL-only FFmpeg that Leafturn's media pack links: shared
# libraries, assembly on, and only the demuxers, decoders, parsers and
# filters lt-media-worker uses. Refuses to finish unless FFmpeg's own
# configure reports LGPL 2.1 or later, and writes a CycloneDX SBOM next to
# the libraries. See docs/media/ffmpeg-lgpl-recipe.md.
#
# Usage: packaging/ffmpeg/build-lgpl.sh [prefix]   (default: build/ffmpeg-lgpl)
#
#   FFMPEG_JOBS      parallel jobs (default: every CPU)
#   FFMPEG_CACHE     where the verified source tarball is kept
#                    (default: $XDG_CACHE_HOME/leafturn/ffmpeg)
#   FFMPEG_NO_ASM=1  build without nasm, to check the recipe only. Such a
#                    build decodes several times slower and must not ship.
set -euo pipefail

readonly VERSION="9.0.2"
readonly SHA256="8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e"
readonly URL="https://ffmpeg.org/releases/ffmpeg-${VERSION}.tar.xz"

# What lt-media-worker opens (ffmpeg.rs DEMUXERS) and decodes. Keep these in
# step with the worker; tests/test_ffmpeg_recipe.py checks the demuxers.
readonly DEMUXERS=(mov matroska avi asf mpegts mpegps flv ogg mp3 aac flac wav ac3 eac3)
readonly DECODERS=(
    h264 hevc vp8 vp9 mpeg4 msmpeg4v1 msmpeg4v2 msmpeg4v3 wmv1 wmv2 wmv3 vc1
    mpeg1video mpeg2video theora mjpeg ffv1 qtrle prores
    aac aac_latm mp3float mp3 mp2 opus vorbis flac ac3 eac3 wmav1 wmav2 alac
    pcm_s16le pcm_s24le pcm_f32le
    subrip srt ass ssa webvtt movtext dvdsub dvbsub pgssub
)
readonly PARSERS=(h264 hevc vp8 vp9 mpeg4video mpegvideo vc1 aac mpegaudio opus vorbis flac ac3 dvdsub dvbsub)
# The buffer sources and sinks are always built; atempo, aformat and their
# helpers make the pitch-preserving time stretch.
readonly FILTERS=(atempo aformat aresample anull null format scale)

die() {
    printf 'build-lgpl: %s\n' "$*" >&2
    exit 1
}

join() {
    local IFS=,
    printf '%s' "$*"
}

need() {
    command -v "$1" >/dev/null 2>&1 || die "$1 is required: $2"
}

# A random UUID for the SBOM's serial number: from the Linux kernel, else
# uuidgen (macOS and most BSDs), else Python.
uuid() {
    if [[ -r /proc/sys/kernel/random/uuid ]]; then
        cat /proc/sys/kernel/random/uuid
    elif command -v uuidgen >/dev/null 2>&1; then
        uuidgen | tr '[:upper:]' '[:lower:]'
    else
        python3 -c 'import uuid; print(uuid.uuid4())'
    fi
}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Made first, so `cd` can resolve it to an absolute path on any system.
mkdir -p "${1:-build/ffmpeg-lgpl}"
prefix="$(cd "${1:-build/ffmpeg-lgpl}" && pwd)"
jobs="${FFMPEG_JOBS:-$(getconf _NPROCESSORS_ONLN)}"
cache="${FFMPEG_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/leafturn/ffmpeg}"

need curl "to fetch the source"
# GNU coreutils, or the shasum macOS and the BSDs ship.
if command -v sha256sum >/dev/null 2>&1; then
    sha=(sha256sum)
elif command -v shasum >/dev/null 2>&1; then
    sha=(shasum -a 256)
else
    die "sha256sum or shasum is required: to verify the source"
fi
need tar "to unpack the source"
need make "to build"
need cc "to build"

asm=()
case "$(uname -m)" in
    x86_64 | i?86)
        if [[ "${FFMPEG_NO_ASM:-0}" == 1 ]]; then
            printf 'build-lgpl: FFMPEG_NO_ASM=1: building without assembly; do not ship this build\n' >&2
            asm=(--disable-x86asm)
        else
            need nasm "FFmpeg's x86 assembly is what makes software decoding fast"
        fi
        ;;
esac

tarball="${cache}/ffmpeg-${VERSION}.tar.xz"
mkdir -p "$cache"
if [[ ! -f "$tarball" ]]; then
    curl --fail --location --silent --show-error --output "${tarball}.part" "$URL"
    mv "${tarball}.part" "$tarball"
fi
# Hashed from inside the cache under its plain name, so no unusual path
# reaches the tool's escaping of file names.
actual="$(cd "$cache" && "${sha[@]}" "ffmpeg-${VERSION}.tar.xz" | cut -d ' ' -f 1)"
[[ "$actual" == "$SHA256" ]] ||
    die "ffmpeg-${VERSION}.tar.xz does not match its pinned checksum; delete ${tarball} to fetch it again"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
tar -xf "$tarball" -C "$work"
source_dir="${work}/ffmpeg-${VERSION}"

# The prefix comes first, so the SBOM can record the rest without the
# build machine's paths.
flags=(
    --prefix="$prefix"
    --enable-shared
    --disable-static
    --enable-pic
    --disable-gpl
    --disable-nonfree
    --disable-version3
    --disable-autodetect
    --disable-everything
    --disable-programs
    --disable-doc
    --disable-network
    --disable-avdevice
    --disable-debug
    --enable-avcodec
    --enable-avformat
    --enable-avutil
    --enable-avfilter
    --enable-swscale
    --enable-swresample
    --enable-demuxer="$(join "${DEMUXERS[@]}")"
    --enable-decoder="$(join "${DECODERS[@]}")"
    --enable-parser="$(join "${PARSERS[@]}")"
    --enable-filter="$(join "${FILTERS[@]}")"
    "${asm[@]}"
)

(cd "$source_dir" && ./configure "${flags[@]}") >"${work}/configure.log" 2>&1 ||
    die "configure failed; its log was ${work}/configure.log: $(tail -n 5 "${work}/configure.log")"

config="${source_dir}/config.h"
grep -q '^#define FFMPEG_LICENSE "LGPL version 2.1 or later"$' "$config" ||
    die "configure did not settle on LGPL 2.1 or later: $(grep FFMPEG_LICENSE "$config")"
for licence in GPL NONFREE VERSION3; do
    grep -q "^#define CONFIG_${licence} 0$" "$config" || die "CONFIG_${licence} is enabled"
done

make -C "$source_dir" -j"$jobs" >"${work}/make.log" 2>&1 ||
    die "the build failed: $(tail -n 20 "${work}/make.log")"
make -C "$source_dir" install >"${work}/install.log" 2>&1 ||
    die "the install failed: $(tail -n 20 "${work}/install.log")"

sbom="${prefix}/share/leafturn/ffmpeg.cdx.json"
mkdir -p "$(dirname "$sbom")"
sed \
    -e "s|@VERSION@|${VERSION}|g" \
    -e "s|@SHA256@|${SHA256}|g" \
    -e "s|@URL@|${URL}|g" \
    -e "s|@SERIAL@|$(uuid)|g" \
    -e "s|@TIMESTAMP@|$(date -u +%Y-%m-%dT%H:%M:%SZ)|g" \
    -e "s|@CONFIGURE@|$(printf '%s ' "${flags[@]:1}" | sed 's/ $//')|g" \
    "${here}/sbom.cdx.json" >"$sbom"

printf 'FFmpeg %s (LGPL 2.1 or later) installed in %s\nSBOM: %s\n' "$VERSION" "$prefix" "$sbom"
