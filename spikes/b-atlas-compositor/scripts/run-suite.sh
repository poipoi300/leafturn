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
run pan-amd "$amd" 0x13c0 wayland 1 none --scenario pan --windows 1 --seconds 60 --sprite-work-us "$work"
run open-huge-nvidia "$nvidia" 0x2b85 wayland 1 none --scenario open-huge --windows 1 --seconds 60 --sprite-work-us "$work"
run open-pages-nvidia "$nvidia" 0x2b85 wayland 1 none --scenario open-pages --windows 1 --seconds 60 --sprite-work-us "$work"
run rotate-half-amd "$amd" 0x13c0 wayland 1 20 --scenario rotate --preview 0.5 --windows 1 --seconds 60 --threads 4
run rotate-third-amd "$amd" 0x13c0 wayland 1 none --scenario rotate --preview 0.333 --windows 1 --seconds 30 --threads 4
run scale125-amd "$amd" 0x13c0 wayland 1.25 12 --scenario open-huge --windows 1 --seconds 20 --width 2048 --height 1152
run scale150-amd "$amd" 0x13c0 wayland 1.5 12 --scenario open-huge --windows 1 --seconds 20 --width 1707 --height 960
run churn-wayland-amd "$amd" 0x13c0 wayland 1 60,300,590 --scenario churn --seconds 600 --sprite-work-us "$work"
run churn-wayland-nvidia "$nvidia" 0x2b85 wayland 1 60,300,590 --scenario churn --seconds 600 --sprite-work-us "$work"
run churn-x11-amd "$amd" 0x13c0 x11 1 60,300,590 --scenario churn --seconds 600 --sprite-work-us "$work"
echo "== done $(date -Is)"
