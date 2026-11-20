#!/usr/bin/env bash
# Runs one command inside a private headless sway and a null audio sink,
# never on the user's screens or speakers. Adapted from spike B's script.
#
# usage: headless-session.sh RENDER_NODE OUTPUT_MODE OUT_DIR SHOT_SECONDS -- COMMAND...
#   RENDER_NODE   DRM render node sway renders with, e.g. /dev/dri/renderD129
#   OUTPUT_MODE   e.g. 2560x1440 or 3840x2160 (60 Hz)
#   OUT_DIR       receives sway.log, outputs.json, audio-check.json, grim captures
#   SHOT_SECONDS  comma-separated capture times, or "none"
#
# Isolation, checked before the run is trusted:
#   display: a private XDG_RUNTIME_DIR, an allow-listed environment for the
#            command, and its window found in this sway's own tree;
#   audio:   the sink named by AUDIO_SINK (default agent-test) must be a null
#            sink (`e-media check-sink`), the command gets PULSE_SERVER only to
#            reach it, and `e-media check-audio` proves every stream of the
#            command's process tree is on that sink at start, every 2 s during
#            the run (a stream that leaves it kills the command) and before
#            teardown. Residual risk: a stream can reach a device for up to 2 s
#            before the guard sees it; a private audio server would close that.
set -euo pipefail

node=$1 mode=$2 out=$3 shots=$4
shift 4
[[ $1 == -- ]] && shift
sink=${AUDIO_SINK:-agent-test}
emedia=${EMEDIA:-e-media}
mkdir -p "$out"

# A sink that exists is not enough: it must be a null sink, never a device.
"$emedia" check-sink --sink "$sink" >"$out/sink-check.json" ||
  { echo "audio sink $sink is missing or not a null sink; refusing to run" >&2; exit 1; }
pulse_server=$(pactl info | sed -n 's/^Server String: //p')

runtime=$(mktemp -d /tmp/lte.XXXXXX)
chmod 700 "$runtime"
export XDG_RUNTIME_DIR=$runtime
unset WAYLAND_DISPLAY DISPLAY NIRI_SOCKET SWAYSOCK

cat >"$runtime/sway.conf" <<CONF
output HEADLESS-1 mode $mode@60Hz position 0 0 scale 1
xwayland disable
default_border none
for_window [title="lt-probe-0"] fullscreen enable
CONF

WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_RENDER_DRM_DEVICE=$node WLR_HEADLESS_OUTPUTS=1 \
  sway -c "$runtime/sway.conf" >"$out/sway.log" 2>&1 &
sway_pid=$!
app_pid=
cleanup() {
  [[ -n $app_pid ]] && kill "$app_pid" 2>/dev/null || true
  kill "$sway_pid" 2>/dev/null || true
  wait "$sway_pid" 2>/dev/null || true
  rm -rf "$runtime"
}
trap cleanup EXIT

socket=
for _ in $(seq 100); do
  socket=$(find "$runtime" -maxdepth 1 -name 'wayland-[0-9]*' ! -name '*.lock' -printf '%f\n' | head -1)
  [[ -n $socket ]] && break
  sleep 0.1
done
[[ -n $socket ]] || { echo "sway created no socket" >&2; cat "$out/sway.log" >&2; exit 1; }
export WAYLAND_DISPLAY=$socket
SWAYSOCK=$(find "$runtime" -maxdepth 1 -name 'sway-ipc.*' | head -1)
export SWAYSOCK

allowed=(PATH="$PATH" HOME="$HOME" LANG="${LANG:-C.UTF-8}" XDG_RUNTIME_DIR="$runtime"
         PULSE_SERVER="$pulse_server" PULSE_SINK="$sink" WAYLAND_DISPLAY="$socket"
         LT_MPV_AUDIO_DEVICE="pulse/$sink" GST_REGISTRY="$runtime/gst-registry.bin")
[[ -n ${ZED_DEVICE_ID:-} ]] && allowed+=(ZED_DEVICE_ID="$ZED_DEVICE_ID")
env -i "${allowed[@]}" "$@" &
app_pid=$!
sleep 2

environ=$(tr '\0' '\n' <"/proc/$app_pid/environ")
grep -qx "XDG_RUNTIME_DIR=$runtime" <<<"$environ" || { echo "isolation: runtime dir differs" >&2; exit 1; }
grep -qx "WAYLAND_DISPLAY=$socket" <<<"$environ" || { echo "isolation: WAYLAND_DISPLAY missing" >&2; exit 1; }
for leak in DISPLAY DBUS_SESSION_BUS_ADDRESS XAUTHORITY; do
  if grep -q "^$leak=" <<<"$environ"; then echo "isolation: $leak leaked into the command" >&2; exit 1; fi
done
for _ in $(seq 50); do
  swaymsg -t get_tree | grep -q '"name": "lt-probe-0"' && break
  sleep 0.2
done
swaymsg -t get_tree | grep -q '"name": "lt-probe-0"' || { echo "isolation: probe window not in this sway" >&2; exit 1; }
echo "isolated: pid $app_pid on $runtime (wayland, $mode, $node), audio to $sink"

# Streams exist once playback has begun.
sleep 3
PULSE_SERVER="$pulse_server" "$emedia" check-audio --sink "$sink" --pid "$app_pid" >"$out/audio-check.json" ||
  { echo "audio isolation failed" >&2; cat "$out/audio-check.json" >&2; exit 1; }

guard_failed=$out/audio-guard-failed
rm -f "$guard_failed"
(
  while kill -0 "$app_pid" 2>/dev/null; do
    PULSE_SERVER="$pulse_server" "$emedia" check-audio --sink "$sink" --pid "$app_pid" >"$out/audio-check-last.json" 2>&1 || {
      cp "$out/audio-check-last.json" "$guard_failed"
      kill "$app_pid" 2>/dev/null
      exit 1
    }
    sleep 2
  done
) &
guard_pid=$!

"$emedia" memwatch "$app_pid" "$out/memwatch.jsonl" 5 >/dev/null &
watch_pid=$!

if [[ $shots != none ]]; then
  started=$SECONDS
  for at in ${shots//,/ }; do
    while ((SECONDS - started < at)); do
      kill -0 "$app_pid" 2>/dev/null || break 2
      sleep 0.5
    done
    grim -o HEADLESS-1 "$out/shot-${at}s.png"
  done
fi

status=0
# The streams must still be on the null sink at the end of the run, not just at the start.
if [[ $shots != none ]] || kill -0 "$app_pid" 2>/dev/null; then
  PULSE_SERVER="$pulse_server" "$emedia" check-audio --sink "$sink" --pid "$app_pid" >"$out/audio-check-end.json" ||
    { echo "audio isolation failed at the end" >&2; cat "$out/audio-check-end.json" >&2; status=1; }
fi
wait "$app_pid" || status=$?
app_pid=
wait "$watch_pid" || true
kill "$guard_pid" 2>/dev/null || true
wait "$guard_pid" 2>/dev/null || true
if [[ -e $guard_failed ]]; then
  echo "audio isolation failed during the run" >&2
  cat "$guard_failed" >&2
  status=1
fi
swaymsg -t get_outputs >"$out/outputs.json" 2>/dev/null || true
echo "command exited with $status"
exit "$status"
