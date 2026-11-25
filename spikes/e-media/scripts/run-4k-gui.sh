#!/usr/bin/env bash
# Windowed 4K runs: the real atlas upload path at 33 MiB per frame, on a
# 3840x2160 headless output, with the UI load, pinned to four cores. Each run
# gets its own private PipeWire/PulseAudio server inside headless-session.sh.
#
# usage: run-4k-gui.sh BIN_DIR MEDIA_DIR OUT_DIR [BACKENDS]
# MEDIA_DIR must hold h2160p30.mp4 and h2160p60.mp4 from run-followup.sh.
set -euo pipefail

bin=$1 media=$2 out=$3 backends=${4:-"ffmpeg gstreamer mpv"}
here=$(cd "$(dirname "$0")" && pwd)
cores=0-3,16-19
export EMEDIA=$bin/e-media ZED_DEVICE_ID=0x13c0
unset PRIVATE_AUDIO_DIR
mkdir -p "$out"

for backend in $backends; do
  for clip in h2160p30 h2160p60; do
    d=$out/$backend-$clip
    sink=(--sink agent-test); clock=(--clock host)
    [[ $backend == mpv ]] && { sink=(); clock=(--clock worker); }
    echo "== $backend $clip $(date -Is)"
    "$here/headless-session.sh" /dev/dri/renderD129 3840x2160 "$d" 20,40 -- \
      taskset -c "$cores" "$bin/lt-media-probe" "$d/probe.jsonl" --worker "$bin/lt-media-worker" --backend "$backend" \
        --clip "$media/$clip.mp4" --box 3840x2160 --window 3840x2160 --seconds 50 "${sink[@]}" --ui-load \
        --cpus "$cores" "${clock[@]}" || echo "!! $backend $clip"
    "$EMEDIA" summarize "$d/probe.jsonl" >"$d/summary.json" || echo "!! summarize"
  done
done
echo "== done $(date -Is)"
