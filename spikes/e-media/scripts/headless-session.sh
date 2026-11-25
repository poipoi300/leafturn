#!/usr/bin/env bash
# Runs one command inside a private headless sway and a private PipeWire/PulseAudio
# server (exposing only a virtual null sink, zero hardware devices), never on the
# user's screens or speakers. Adapted from spike B's script.
#
# usage: headless-session.sh RENDER_NODE OUTPUT_MODE OUT_DIR SHOT_SECONDS -- COMMAND...
#   RENDER_NODE   DRM render node sway renders with, e.g. /dev/dri/renderD129
#   OUTPUT_MODE   e.g. 2560x1440 or 3840x2160 (60 Hz)
#   OUT_DIR       receives sway.log, outputs.json, audio-check.json, grim captures
#   SHOT_SECONDS  comma-separated capture times, or "none"
#
# Optional environment:
#   AUDIO_SINK         name of the private null sink (default: agent-test)
#   EMEDIA             path to the e-media binary (default: e-media)
#   PRIVATE_AUDIO_DIR  re-use an already-running private audio server directory
#                      (must not be under /run/user/); otherwise a fresh private
#                      audio server is started inside this session's runtime dir.
#
# Isolation, checked before the run is trusted:
#   display: a private XDG_RUNTIME_DIR and HOME, an allow-listed environment for
#            the command, and its window found in this sway's own tree;
#   audio:   a private PipeWire/PulseAudio server with zero hardware devices and
#            only the virtual null sink (`e-media check-sink` verifies every sink
#            on the server is a null sink), PULSE_SERVER pointing only to that
#            private socket (never /run/user/), and `e-media check-audio` proving
#            every stream of the command's process tree sits on that sink.
set -euo pipefail

node=$1 mode=$2 out=$3 shots=$4
shift 4
[[ $1 == -- ]] && shift
sink=${AUDIO_SINK:-agent-test}
emedia=${EMEDIA:-e-media}
external_audio_dir=${PRIVATE_AUDIO_DIR:-}
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=private-audio.sh
source "$here/private-audio.sh"
mkdir -p "$out"

runtime=$(mktemp -d "${TMPDIR:-/tmp}/lte.XXXXXX")
chmod 700 "$runtime"
mkdir -p "$runtime/home" "$runtime/config" "$runtime/state" "$runtime/cache"
export XDG_RUNTIME_DIR=$runtime
unset WAYLAND_DISPLAY DISPLAY NIRI_SOCKET SWAYSOCK DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS PULSE_SERVER

owns_audio=0
sway_pid=
app_pid=
guard_pid=
watch_pid=
cleanup() {
  [[ -n $app_pid ]] && kill "$app_pid" 2>/dev/null || true
  [[ -n $guard_pid ]] && kill "$guard_pid" 2>/dev/null || true
  [[ -n $watch_pid ]] && kill "$watch_pid" 2>/dev/null || true
  [[ -n $sway_pid ]] && kill "$sway_pid" 2>/dev/null || true
  [[ -n $app_pid ]] && wait "$app_pid" 2>/dev/null || true
  [[ -n $guard_pid ]] && wait "$guard_pid" 2>/dev/null || true
  [[ -n $watch_pid ]] && wait "$watch_pid" 2>/dev/null || true
  [[ -n $sway_pid ]] && wait "$sway_pid" 2>/dev/null || true
  if (( owns_audio )); then
    private_audio_stop
  fi
  rm -rf "$runtime"
}
trap cleanup EXIT

if [[ -n $external_audio_dir ]]; then
  resolved_audio_dir=$(readlink -m "$external_audio_dir")
  if [[ $resolved_audio_dir == /run/user/* || $resolved_audio_dir == /run/user ]]; then
    echo "isolation: PRIVATE_AUDIO_DIR must not point into /run/user: $external_audio_dir" >&2
    exit 1
  fi
  audio_dir=$resolved_audio_dir
  pulse_server="unix:$audio_dir/pulse/native"
  [[ -S "$audio_dir/pulse/native" ]] || { echo "isolation: private audio socket missing in $audio_dir" >&2; exit 1; }
else
  audio_dir="$runtime/audio"
  private_audio_start "$audio_dir" "$sink"
  pulse_server=$PRIVATE_AUDIO_PULSE_SERVER
  owns_audio=1
fi

# Verify the private server exposes only null sink(s) and never points at /run/user/.
server_string=$(env -i PATH="$PATH" HOME="$runtime/home" XDG_RUNTIME_DIR="$audio_dir" \
  PULSE_SERVER="$pulse_server" pactl info | sed -n 's/^Server String: //p')
if [[ $server_string != "$pulse_server" || $server_string == */run/user/* ]]; then
  echo "isolation: unexpected audio server string: $server_string" >&2
  exit 1
fi
env -i PATH="$PATH" HOME="$runtime/home" XDG_RUNTIME_DIR="$audio_dir" PULSE_SERVER="$pulse_server" \
  "$emedia" check-sink --sink "$sink" >"$out/sink-check.json" ||
  { echo "audio sink $sink is missing, not null, or server exposes hardware sinks; refusing to run" >&2; exit 1; }

cat >"$runtime/sway.conf" <<CONF
output HEADLESS-1 mode $mode@60Hz position 0 0 scale 1
xwayland disable
default_border none
for_window [title="lt-probe-0"] fullscreen enable
CONF

env -i PATH="$PATH" HOME="$runtime/home" LANG="${LANG:-C.UTF-8}" \
  XDG_RUNTIME_DIR="$runtime" XDG_CONFIG_HOME="$runtime/config" \
  XDG_STATE_HOME="$runtime/state" XDG_CACHE_HOME="$runtime/cache" \
  WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_RENDER_DRM_DEVICE="$node" WLR_HEADLESS_OUTPUTS=1 \
  sway -c "$runtime/sway.conf" >"$out/sway.log" 2>&1 &
sway_pid=$!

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

allowed=(PATH="$PATH" HOME="$runtime/home" LANG="${LANG:-C.UTF-8}"
         XDG_RUNTIME_DIR="$runtime" XDG_CONFIG_HOME="$runtime/config"
         XDG_STATE_HOME="$runtime/state" XDG_CACHE_HOME="$runtime/cache"
         PIPEWIRE_RUNTIME_DIR="$audio_dir" PULSE_SERVER="$pulse_server"
         PULSE_SINK="$sink" WAYLAND_DISPLAY="$socket"
         LT_MPV_AUDIO_DEVICE="pulse/$sink" GST_REGISTRY="$runtime/gst-registry.bin")
[[ -n ${ZED_DEVICE_ID:-} ]] && allowed+=(ZED_DEVICE_ID="$ZED_DEVICE_ID")
env -i "${allowed[@]}" "$@" &
app_pid=$!
sleep 2

environ=$(tr '\0' '\n' <"/proc/$app_pid/environ")
grep -qx "HOME=$runtime/home" <<<"$environ" || { echo "isolation: HOME differs" >&2; exit 1; }
grep -qx "XDG_RUNTIME_DIR=$runtime" <<<"$environ" || { echo "isolation: runtime dir differs" >&2; exit 1; }
grep -qx "WAYLAND_DISPLAY=$socket" <<<"$environ" || { echo "isolation: WAYLAND_DISPLAY missing" >&2; exit 1; }
grep -qx "PULSE_SERVER=$pulse_server" <<<"$environ" || { echo "isolation: PULSE_SERVER differs" >&2; exit 1; }
grep -qx "PIPEWIRE_RUNTIME_DIR=$audio_dir" <<<"$environ" || { echo "isolation: PIPEWIRE_RUNTIME_DIR differs" >&2; exit 1; }
if grep -q '^PULSE_SERVER=.*/run/user/' <<<"$environ"; then
  echo "isolation: PULSE_SERVER points to user runtime dir" >&2
  exit 1
fi
for leak in DISPLAY DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS XAUTHORITY; do
  if grep -q "^$leak=" <<<"$environ"; then echo "isolation: $leak leaked into the command" >&2; exit 1; fi
done
for _ in $(seq 50); do
  swaymsg -t get_tree | grep -q '"name": "lt-probe-0"' && break
  sleep 0.2
done
swaymsg -t get_tree | grep -q '"name": "lt-probe-0"' || { echo "isolation: probe window not in this sway" >&2; exit 1; }
echo "isolated: pid $app_pid on $runtime (wayland, $mode, $node), private audio $pulse_server -> $sink"

# Streams exist once playback has begun.
sleep 3
env -i PATH="$PATH" HOME="$runtime/home" XDG_RUNTIME_DIR="$audio_dir" PULSE_SERVER="$pulse_server" \
  "$emedia" check-audio --sink "$sink" --pid "$app_pid" >"$out/audio-check.json" ||
  { echo "audio isolation failed" >&2; cat "$out/audio-check.json" >&2; exit 1; }

guard_failed=$out/audio-guard-failed
rm -f "$guard_failed"
(
  while kill -0 "$app_pid" 2>/dev/null; do
    env -i PATH="$PATH" HOME="$runtime/home" XDG_RUNTIME_DIR="$audio_dir" PULSE_SERVER="$pulse_server" \
      "$emedia" check-audio --sink "$sink" --pid "$app_pid" >"$out/audio-check-last.json" 2>&1 || {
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
# The streams must still be on the private null sink at the end of the run.
if [[ $shots != none ]] || kill -0 "$app_pid" 2>/dev/null; then
  env -i PATH="$PATH" HOME="$runtime/home" XDG_RUNTIME_DIR="$audio_dir" PULSE_SERVER="$pulse_server" \
    "$emedia" check-audio --sink "$sink" --pid "$app_pid" >"$out/audio-check-end.json" ||
    { echo "audio isolation failed at the end" >&2; cat "$out/audio-check-end.json" >&2; status=1; }
fi
wait "$app_pid" || status=$?
app_pid=
wait "$watch_pid" || true
watch_pid=
kill "$guard_pid" 2>/dev/null || true
wait "$guard_pid" 2>/dev/null || true
guard_pid=
if [[ -e $guard_failed ]]; then
  echo "audio isolation failed during the run" >&2
  cat "$guard_failed" >&2
  status=1
fi
swaymsg -t get_outputs >"$out/outputs.json" 2>/dev/null || true
echo "command exited with $status"
exit "$status"
