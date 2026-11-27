#!/usr/bin/env bash
# Runs the reader probe in a private headless sway, never on the user's screens.
#
# usage: reader-session.sh RENDER_NODE DEVICE_ID MODE WINDOWS OUT_DIR -- COMMAND...
#   RENDER_NODE  DRM render node sway renders with, e.g. /dev/dri/renderD129
#   DEVICE_ID    GPUI's ZED_DEVICE_ID for the same adapter, e.g. 0x13c0
#   MODE         both outputs' size, e.g. 2560x1440 or 3840x2160, at scale 1
#   WINDOWS      reader windows the command opens (1 or 2): the first is
#                fullscreen on HEADLESS-1, the second on HEADLESS-2
#   OUT_DIR      receives sway.log, memwatch.jsonl and outputs.json
#
# Like spikes/b-atlas-compositor/scripts/headless-session.sh, the command
# starts from an empty environment plus an allow-list, and its
# /proc/<pid>/environ and window placement are checked against this sway
# before the run counts. MEMWATCH names the memwatch binary, sampling every
# MEMWATCH_INTERVAL seconds (default 5), and PIN the cpu list for taskset
# (default: four cores and their SMT siblings).
#
# The command gets a HOME of its own, empty unless APP_HOME names one, so it
# never reads or writes the user's profile, library or caches.
# MESA_SHADER_CACHE_DIR, when set, is passed on so a series of runs can share
# one shader cache. OUT_DIR/launch.json records the Unix time in milliseconds
# just before the command starts.
set -euo pipefail

node=$1 device=$2 mode=$3 windows=$4 out=$5
shift 5
[[ $1 == -- ]] && shift
memwatch=${MEMWATCH:-memwatch}
pin=${PIN:-0-3,16-19}
mkdir -p "$out"

runtime=$(mktemp -d /tmp/ltr.XXXXXX)
chmod 700 "$runtime"
export XDG_RUNTIME_DIR=$runtime
home=${APP_HOME:-$runtime/home}
[[ $(realpath -m "$home") != $(realpath -m "$HOME") ]] || { echo "isolation: APP_HOME is the user's HOME" >&2; exit 1; }
mkdir -p "$home"
unset WAYLAND_DISPLAY DISPLAY NIRI_SOCKET SWAYSOCK

cat >"$runtime/sway.conf" <<EOF
output HEADLESS-1 mode $mode@60Hz position 0 0 scale 1
output HEADLESS-2 mode $mode@60Hz position ${mode%x*} 0 scale 1
xwayland disable
default_border none
workspace 1 output HEADLESS-1
workspace 2 output HEADLESS-2
for_window [app_id=".*"] fullscreen enable
EOF

WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_RENDER_DRM_DEVICE=$node WLR_HEADLESS_OUTPUTS=2 \
  sway -c "$runtime/sway.conf" >"$out/sway.log" 2>&1 &
sway_pid=$!
app_pid=
watch_pid=
cleanup() {
  [[ -n $app_pid ]] && kill "$app_pid" 2>/dev/null || true
  [[ -n $watch_pid ]] && kill "$watch_pid" 2>/dev/null || true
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

shader=()
[[ -n ${MESA_SHADER_CACHE_DIR:-} ]] && shader=(MESA_SHADER_CACHE_DIR="$MESA_SHADER_CACHE_DIR")
printf '{"exec_unix_ms":%s}\n' "$(date +%s%3N)" >"$out/launch.json"
env -i PATH="$PATH" HOME="$home" LANG="${LANG:-C.UTF-8}" XDG_RUNTIME_DIR="$runtime" \
  WAYLAND_DISPLAY="$socket" ZED_DEVICE_ID="$device" "${shader[@]}" taskset -c "$pin" "$@" &
app_pid=$!
# Watch from the start, so an open's decode peaks are seen. A run that fails
# its isolation checks below still aborts, and the watcher ends with it.
"$memwatch" "$app_pid" "$out/memwatch.jsonl" "${MEMWATCH_INTERVAL:-5}" &
watch_pid=$!
sleep 1

environ=$(tr '\0' '\n' <"/proc/$app_pid/environ")
grep -qx "XDG_RUNTIME_DIR=$runtime" <<<"$environ" || { echo "isolation: runtime dir differs" >&2; exit 1; }
grep -qx "HOME=$home" <<<"$environ" || { echo "isolation: HOME differs" >&2; exit 1; }
grep -qx "WAYLAND_DISPLAY=$socket" <<<"$environ" || { echo "isolation: WAYLAND_DISPLAY missing" >&2; exit 1; }
for leak in DISPLAY DBUS_SESSION_BUS_ADDRESS XAUTHORITY NIRI_SOCKET; do
  if grep -q "^$leak=" <<<"$environ"; then
    echo "isolation: $leak leaked into the command" >&2
    exit 1
  fi
done

ids() { swaymsg -t get_tree | python3 -I -c '
import json, sys
def walk(n):
    if n.get("pid") and n.get("type") == "con": yield n["id"]
    for c in n.get("nodes", []) + n.get("floating_nodes", []): yield from walk(c)
print(*sorted(walk(json.load(sys.stdin))))'; }
for _ in $(seq 100); do
  read -ra found <<<"$(ids)"
  ((${#found[@]} >= windows)) && break
  sleep 0.2
done
((${#found[@]} >= windows)) || { echo "isolation: reader windows not in this sway" >&2; exit 1; }
# Windows open on whichever workspace has focus: place each one explicitly.
for ((i = 0; i < windows; i++)); do
  swaymsg "[con_id=${found[i]}] move container to workspace $((i + 1))" >/dev/null
  swaymsg "[con_id=${found[i]}] fullscreen enable" >/dev/null
done
sleep 1
swaymsg -t get_tree >"$out/tree.json"
shown=$(python3 -I -c '
import json, sys
def walk(n):
    if n.get("pid") and n.get("type") == "con": yield n.get("visible")
    for c in n.get("nodes", []) + n.get("floating_nodes", []): yield from walk(c)
print(sum(1 for v in walk(json.load(sys.stdin)) if v))' <"$out/tree.json")
((shown == windows)) || { echo "isolation: $shown of $windows windows visible" >&2; exit 1; }
echo "isolated: pid $app_pid on $runtime ($mode, $windows window(s), $node)"

# SHOT_AT=seconds takes one grim capture of each output, for a look at the run.
if [[ -n ${SHOT_AT:-} ]]; then
  sleep "$SHOT_AT"
  for ((i = 1; i <= windows; i++)); do grim -o "HEADLESS-$i" "$out/shot-$i.png" || true; done
fi

status=0
wait "$app_pid" || status=$?
app_pid=
wait "$watch_pid" || { echo "memwatch failed" >&2; status=1; }
watch_pid=
swaymsg -t get_outputs >"$out/outputs.json" 2>/dev/null || true
echo "command exited with $status"
exit "$status"
