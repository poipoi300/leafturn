#!/usr/bin/env bash
# The spike E measurement suite. Every windowed run goes through
# headless-session.sh, so nothing reaches the user's screens or speakers.
#
# usage: run-suite.sh BIN_DIR MEDIA_DIR OUT_DIR [BACKENDS]
#   BIN_DIR    release binaries: e-media, lt-media-worker, lt-media-probe
#   MEDIA_DIR  scratch directory for the generated clips (deleted by the caller)
#   OUT_DIR    one subdirectory per run, plus loadavg.txt
#   BACKENDS   space-separated, default "ffmpeg gstreamer mpv"
#
# Runs pin the worker and the app to four cores with their SMT siblings
# (`taskset -c 0-3,16-19`) to approximate PLAN §12's 4-core reference
# machine, and repeat the heavy ones unpinned. Each windowed gate run
# starts its own private PipeWire/PulseAudio server (exposing only the
# `agent-test` null sink) so nothing touches the user's audio daemon.
set -euo pipefail

bin=$1 media=$2 out=$3 backends=${4:-"ffmpeg gstreamer mpv"}
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=private-audio.sh
source "$here/private-audio.sh"
amd=/dev/dri/renderD129
cores=0-3,16-19
worker=$bin/lt-media-worker
mkdir -p "$out" "$media"
export EMEDIA=$bin/e-media ZED_DEVICE_ID=0x13c0

( while sleep 5; do printf '%s %s\n' "$(date +%s)" "$(cat /proc/loadavg)"; done ) >>"$out/loadavg.txt" &
load_pid=$!
record_pid=
gate_audio=
cleanup() {
  [[ -n $record_pid ]] && kill "$record_pid" 2>/dev/null || true
  [[ -n $record_pid ]] && wait "$record_pid" 2>/dev/null || true
  private_audio_stop
  [[ -n $gate_audio ]] && rm -rf "$gate_audio"
  kill "$load_pid" 2>/dev/null || true
}
trap cleanup EXIT

clip() { # name width height fps seconds gop
  [[ -e $media/$1.mp4 ]] && return
  local made
  made=$("$EMEDIA" clips --dir "$media/gen" --width "$2" --height "$3" --fps "$4" --seconds "$5" --gop "$6" --crf 28)
  mv "$(sed -n 's/.*"clip":"\([^"]*\)".*/\1/p' <<<"$made")" "$media/$1.mp4"
}

mkdir -p "$media/gen"
clip c1080 1920 1080 30 600 60
clip c1080s 1920 1080 30 120 30
clip c2160p30 3840 2160 30 60 60
clip c2160p60 3840 2160 60 60 120

clock() { [[ $1 == mpv ]] && echo "--clock worker" || echo "--clock host"; }
sink() { [[ $1 == mpv ]] && echo "" || echo "--sink agent-test"; }

for backend in $backends; do
  echo "== $backend $(date -Is)"
  d=$out/$backend; mkdir -p "$d"
  # Container matrix.
  "$EMEDIA" matrix --worker "$worker" --backend "$backend" --dir "$media/gen" $(clock "$backend") >"$d/matrix.json" || echo "!! matrix"
  # Seeks and storms on local indexed files, pinned and not.
  for pin in pinned free; do
    cpus=(); [[ $pin == pinned ]] && cpus=(--cpus "$cores")
    "$EMEDIA" seek --worker "$worker" --backend "$backend" --clip "$media/c1080.mp4" --count 100 --seed 3 \
      "${cpus[@]}" $(clock "$backend") >"$d/seek-$pin.json"
  done
  "$EMEDIA" storm --worker "$worker" --backend "$backend" --clip "$media/c1080.mp4" --rounds 200 --seed 5 \
    $(clock "$backend") >"$d/storm.json" || echo "!! storm"
  # Archive member: a stored ZIP member (read in place) and a deflated one (spooled).
  for storage in stored deflated; do
    zip=$media/book-$storage.zip
    [[ -e $zip ]] || "$EMEDIA" zip --clip "$media/c1080s.mp4" --out "$zip" --storage "$storage" --member clips/video.mp4 >/dev/null
    "$EMEDIA" playback --worker "$worker" --backend "$backend" --clip "$zip" --member clips/video.mp4 --box 1920x1080 \
      --seconds 20 --hz 60 --out "$d/zip-$storage.jsonl" --cpus "$cores" $(clock "$backend") \
      $(sink "$backend" | sed 's/agent-test/clocked/') >"$d/zip-$storage.json" || echo "!! zip $storage"
    "$EMEDIA" seek --worker "$worker" --backend "$backend" --clip "$zip" --member clips/video.mp4 --count 30 --seed 4 \
      --cpus "$cores" $(clock "$backend") >"$d/zip-$storage-seek.json" || echo "!! zip $storage seek"
  done
  # 4K ceilings, window-less: native 4K box and a 1080p box the worker scales into.
  for clipname in c2160p30 c2160p60; do
    for box in 3840x2160 1920x1080; do
      for pin in pinned free; do
        cpus=(); [[ $pin == pinned ]] && cpus=(--cpus "$cores")
        "$EMEDIA" playback --worker "$worker" --backend "$backend" --clip "$media/$clipname.mp4" --box "$box" \
          --seconds 30 --hz 60 --out "$d/$clipname-$box-$pin.jsonl" "${cpus[@]}" $(clock "$backend") \
          $(sink "$backend" | sed 's/agent-test/clocked/') >"$d/$clipname-$box-$pin.json" || echo "!! $clipname $box $pin"
      done
    done
  done
  # The gate: 1080p30 with audio for 10 minutes, a real window, the UI scrolling
  # and the settings panel opening, with the private null sink's monitor recorded for A/V.
  gate_audio=$(mktemp -d "${TMPDIR:-/tmp}/lte-audio.XXXXXX")
  private_audio_start "$gate_audio" agent-test
  env -i PATH="$PATH" HOME="$gate_audio/home" XDG_RUNTIME_DIR="$gate_audio" \
    PIPEWIRE_RUNTIME_DIR="$gate_audio" PULSE_SERVER="$PRIVATE_AUDIO_PULSE_SERVER" \
    "$EMEDIA" avsync-record --source agent-test.monitor --out "$d/clicks.jsonl" --seconds 640 >"$d/avsync-record.json" &
  record_pid=$!
  PRIVATE_AUDIO_DIR="$gate_audio" "$here/headless-session.sh" "$amd" 2560x1440 "$d/gate" 60,300,590 -- \
    taskset -c "$cores" "$bin/lt-media-probe" "$d/gate/probe.jsonl" --worker "$worker" --backend "$backend" \
      --clip "$media/c1080.mp4" --box 1920x1080 --window 2560x1440 --seconds 600 $(sink "$backend") --ui-load \
      --cpus "$cores" $(clock "$backend") || echo "!! gate"
  wait "$record_pid" || echo "!! avsync-record"
  record_pid=
  private_audio_stop
  rm -rf "$gate_audio"
  gate_audio=
  "$EMEDIA" avsync-match --probe "$d/gate/probe.jsonl" --clicks "$d/clicks.jsonl" >"$d/avsync.json" || echo "!! avsync-match"
  "$EMEDIA" summarize "$d/gate/probe.jsonl" >"$d/gate/summary.json" || echo "!! summarize"
done
echo "== done $(date -Is)"
