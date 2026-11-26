#!/usr/bin/env bash
# The spike B real-window suite. Every run goes through headless-session.sh.
#
# usage: run-suite.sh BIN_DIR OUT_DIR [SPRITE_WORK_US]
#   BIN_DIR         release binaries: lt-render-probe and memwatch
#   OUT_DIR         one subdirectory per run, plus loadavg.txt; keep it off a
#                   quota-limited tmpfs
#   SPRITE_WORK_US  injected per-sprite decode cost (default 1500, the
#                   measured p95 JPEG q90 decode of a grainy 512² sprite)
#
# The probe is pinned to four cores and their SMT siblings to approximate
# the 4-core reference machine of PLAN §12. Writes are flushed each second.
set -euo pipefail

bin=$1 out=$2 work=${3:-1500}
session=$(cd "$(dirname "$0")" && pwd)/headless-session.sh
amd=/dev/dri/renderD129 nvidia=/dev/dri/renderD128
cores=0-3,16-19
mkdir -p "$out"
export MEMWATCH=$bin/memwatch

( while sleep 5; do printf '%s %s\n' "$(date +%s)" "$(cat /proc/loadavg)"; done ) >>"$out/loadavg.txt" &
load_pid=$!
trap 'kill $load_pid 2>/dev/null || true' EXIT

run() {
  local name=$1 node=$2 device=$3 lane=$4 scale=$5 shots=$6
  shift 6
  echo "== $name $(date -Is)"
  "$session" "$node" "$lane" "$scale" "$out/$name" "$shots" -- \
    env ZED_DEVICE_ID="$device" taskset -c "$cores" "$bin/lt-render-probe" "$out/$name/probe.jsonl" "$@" ||
    echo "!! $name failed"
}

# Short scenarios first, so a late failure cannot cost them.
run open-huge-amd "$amd" 0x13c0 wayland 1 none --scenario open-huge --windows 1 --seconds 90 --sprite-work-us "$work"
run open-pages-amd "$amd" 0x13c0 wayland 1 none --scenario open-pages --windows 1 --seconds 90 --sprite-work-us "$work"
run pan-amd "$amd" 0x13c0 wayland 1 none --scenario pan --windows 1 --seconds 90 --sprite-work-us "$work"
run open-huge-nvidia "$nvidia" 0x2b85 wayland 1 none --scenario open-huge --windows 1 --seconds 60 --sprite-work-us "$work"
run open-pages-nvidia "$nvidia" 0x2b85 wayland 1 none --scenario open-pages --windows 1 --seconds 60 --sprite-work-us "$work"
run rotate-half-amd "$amd" 0x13c0 wayland 1 none --scenario rotate --preview 0.5 --windows 1 --seconds 60 --threads 4
run rotate-third-amd "$amd" 0x13c0 wayland 1 none --scenario rotate --preview 0.333 --windows 1 --seconds 30 --threads 4
# Live seams: tiles in window 0, one unsplit image in window 1, real output scales.
# Zoom 0.4 draws level 1, which point-samples the 1 px checkerboard into one
# colour; the 2 px checkerboard is a 1 px one there.
for scale in 1.25 1.5; do
  size=$(awk -v s="$scale" 'BEGIN { printf "%d %d", 2560 / s + 0.5, 1440 / s + 0.5 }')
  for zoom in 1.37 0.4; do
    if [[ $zoom == 0.4 ]]; then pattern=checker2px; else pattern=checker1px; fi
    run "seams-$scale-$zoom-amd" "$amd" 0x13c0 wayland "$scale" 4 --scenario seams --zoom "$zoom" \
      --pattern "$pattern" --windows 2 --seconds 6 --width "${size% *}" --height "${size#* }"
  done
done
run seams-1.25-1.37-nvidia "$nvidia" 0x2b85 wayland 1.25 4 --scenario seams --zoom 1.37 --windows 2 \
  --seconds 6 --width 2048 --height 1152
run churn-wayland-amd "$amd" 0x13c0 wayland 1 60,900,1790 --scenario churn --seconds 1800 --sprite-work-us "$work"
run churn-wayland-nvidia "$nvidia" 0x2b85 wayland 1 60,300,590 --scenario churn --seconds 600 --sprite-work-us "$work"
run churn-x11-amd "$amd" 0x13c0 x11 1 60,300,590 --scenario churn --seconds 600 --sprite-work-us "$work"
# PLAN §13 asks for two 4K windows.
OUTPUT_MODE=3840x2160 run churn-4k-wayland-amd "$amd" 0x13c0 wayland 1 60,300,590 --scenario churn --seconds 600 \
  --sprite-work-us "$work" --width 3840 --height 2160
echo "== done $(date -Is)"
