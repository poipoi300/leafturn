#!/usr/bin/env bash
# The second spike E pass, run after run-suite.sh. It repeats the container
# matrix and every seek measurement with targets in the middle of a frame
# (the first pass aimed at frame starts rounded down to the microsecond, which
# GStreamer reads as the previous frame), and measures the CPU-path ceilings
# on noisy clips whose bitrate and decode cost are closer to real footage than
# the clean test card: about 31 Mbps at 1080p30 and 47 Mbps at 4K30 (4K60 is
# higher at the same quality).
#
# usage: run-followup.sh BIN_DIR MEDIA_DIR OUT_DIR [BACKENDS]
# MEDIA_DIR must already hold c1080.mp4 and c1080s.mp4 from run-suite.sh.
set -euo pipefail

bin=$1 media=$2 out=$3 backends=${4:-"ffmpeg gstreamer mpv"}
cores=0-3,16-19
worker=$bin/lt-media-worker
EMEDIA=$bin/e-media
mkdir -p "$out" "$media/gen"

( while sleep 5; do printf '%s %s\n' "$(date +%s)" "$(cat /proc/loadavg)"; done ) >>"$out/loadavg.txt" &
load_pid=$!
trap 'kill $load_pid 2>/dev/null || true' EXIT

hard() { # name width height fps seconds gop crf
  [[ -e $media/$1.mp4 ]] && return
  local made
  made=$("$EMEDIA" clips --dir "$media/gen" --width "$2" --height "$3" --fps "$4" --seconds "$5" --gop "$6" --crf "$7" --noise 8)
  mv "$(sed -n 's/.*"clip":"\([^"]*\)".*/\1/p' <<<"$made")" "$media/$1.mp4"
  printf '%s %s\n' "$1" "$made" >>"$out/hard-clips.txt"
}
hard h1080p30 1920 1080 30 60 60 22
hard h2160p30 3840 2160 30 60 60 24
hard h2160p60 3840 2160 60 60 120 24

clock() { [[ $1 == mpv ]] && echo "--clock worker" || echo "--clock host"; }

for backend in $backends; do
  echo "== $backend $(date -Is)"
  d=$out/$backend; mkdir -p "$d"
  "$EMEDIA" matrix --worker "$worker" --backend "$backend" --dir "$media/gen" $(clock "$backend") >"$d/matrix.json" || echo "!! matrix"
  for pin in pinned free; do
    cpus=(); [[ $pin == pinned ]] && cpus=(--cpus "$cores")
    "$EMEDIA" seek --worker "$worker" --backend "$backend" --clip "$media/c1080.mp4" --count 100 --seed 3 \
      "${cpus[@]}" $(clock "$backend") >"$d/seek-$pin.json" || echo "!! seek $pin"
  done
  "$EMEDIA" storm --worker "$worker" --backend "$backend" --clip "$media/c1080.mp4" --rounds 200 --seed 5 \
    $(clock "$backend") >"$d/storm.json" || echo "!! storm"
  for storage in stored deflated; do
    "$EMEDIA" seek --worker "$worker" --backend "$backend" --clip "$media/book-$storage.zip" --member clips/video.mp4 \
      --count 30 --seed 4 --cpus "$cores" $(clock "$backend") >"$d/zip-$storage-seek.json" || echo "!! zip $storage seek"
  done
  for spec in "h1080p30 1920x1080" "h2160p30 3840x2160" "h2160p30 1920x1080" "h2160p60 3840x2160" "h2160p60 1920x1080"; do
    name=${spec% *} box=${spec#* }
    for pin in pinned free; do
      cpus=(); [[ $pin == pinned ]] && cpus=(--cpus "$cores")
      "$EMEDIA" playback --worker "$worker" --backend "$backend" --clip "$media/$name.mp4" --box "$box" \
        --seconds 30 --hz 60 --out "$d/$name-$box-$pin.jsonl" "${cpus[@]}" $(clock "$backend") \
        $([[ $backend == mpv ]] || echo "--sink clocked") >"$d/$name-$box-$pin.json" || echo "!! $name $box $pin"
    done
  done
done
echo "== done $(date -Is)"
