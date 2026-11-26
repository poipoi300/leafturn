#!/usr/bin/env bash
# Runs one command inside a private headless sway, never on the user's screens.
#
# usage: headless-session.sh RENDER_NODE LANE SCALE OUT_DIR SHOT_SECONDS -- COMMAND...
#   RENDER_NODE   DRM render node sway renders with, e.g. /dev/dri/renderD129
#   LANE          wayland, or x11 for sway's own Xwayland
#   SCALE         output scale for both outputs, e.g. 1 or 1.25; OUTPUT_MODE
#                 sets their size (default 2560x1440)
#   OUT_DIR       receives sway.log, memwatch.jsonl, grim captures and the
#                 command's verified environment (environ.txt)
#   SHOT_SECONDS  comma-separated capture times, or "none"
#
# The command starts from an empty environment plus an allow-list, so it
# inherits no display, session bus or X authority of the user's session; its
# environment is checked through /proc before anything is captured. The
# session gets a private HOME inside its private runtime dir, removed with it,
# so nothing reads or writes the user's configuration or caches; SESSION_HOME
# names another directory to use instead, which is kept.
set -euo pipefail

node=$1 lane=$2 scale=$3 out=$4 shots=$5
shift 5
[[ $1 == -- ]] && shift
memwatch=${MEMWATCH:-memwatch}
mkdir -p "$out"

# A short private runtime dir: Unix socket paths are limited to 108 bytes.
runtime=$(mktemp -d /tmp/ltb.XXXXXX)
chmod 700 "$runtime"
export XDG_RUNTIME_DIR=$runtime
unset WAYLAND_DISPLAY DISPLAY NIRI_SOCKET SWAYSOCK
home=${SESSION_HOME:-$runtime/home}
mkdir -p "$home"
export HOME=$home

mode=${OUTPUT_MODE:-2560x1440}
cat >"$runtime/sway.conf" <<EOF
output HEADLESS-1 mode $mode@60Hz position 0 0 scale $scale
output HEADLESS-2 mode $mode@60Hz position ${mode%x*} 0 scale $scale
xwayland $([[ $lane == x11 ]] && echo force || echo disable)
default_border none
workspace 1 output HEADLESS-1
workspace 2 output HEADLESS-2
for_window [title="lt-probe-0"] move container to workspace 1, fullscreen enable
for_window [title="lt-probe-1"] move container to workspace 2, fullscreen enable
EOF

WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_RENDER_DRM_DEVICE=$node WLR_HEADLESS_OUTPUTS=2 \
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

allowed=(PATH="$PATH" HOME="$HOME" LANG="${LANG:-C.UTF-8}" XDG_RUNTIME_DIR="$runtime")
if [[ $lane == x11 ]]; then
  # Xwayland's display number is only known to sway; ask a child of it.
  swaymsg exec "printf %s \"\$DISPLAY\" > $runtime/display" >/dev/null
  for _ in $(seq 100); do [[ -s $runtime/display ]] && break; sleep 0.1; done
  x_display=$(cat "$runtime/display")
  [[ -n $x_display ]] || { echo "Xwayland did not start" >&2; exit 1; }
  env -i "${allowed[@]}" DISPLAY="$x_display" "$@" &
  expected=("DISPLAY=$x_display")
else
  env -i "${allowed[@]}" WAYLAND_DISPLAY="$socket" "$@" &
  expected=("WAYLAND_DISPLAY=$socket")
fi
app_pid=$!
sleep 1

environ=$(tr '\0' '\n' <"/proc/$app_pid/environ")
grep -qx "XDG_RUNTIME_DIR=$runtime" <<<"$environ" || { echo "isolation: runtime dir differs" >&2; exit 1; }
grep -qx "HOME=$home" <<<"$environ" || { echo "isolation: HOME differs" >&2; exit 1; }
for line in "${expected[@]}"; do
  grep -qx "$line" <<<"$environ" || { echo "isolation: $line missing" >&2; exit 1; }
done
for leak in WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS XAUTHORITY; do
  [[ " ${expected[*]} " == *" $leak="* ]] && continue
  if grep -q "^$leak=" <<<"$environ"; then
    echo "isolation: $leak leaked into the command" >&2
    exit 1
  fi
done
for _ in $(seq 50); do
  swaymsg -t get_tree | grep -q '"name": "lt-probe-0"' && break
  sleep 0.2
done
swaymsg -t get_tree | grep -q '"name": "lt-probe-0"' || { echo "isolation: probe window not in this sway" >&2; exit 1; }
echo "isolated: pid $app_pid on $runtime, HOME $home ($lane, scale $scale, $node)"
printf '%s\n' "$environ" >"$out/environ.txt"

"$memwatch" "$app_pid" "$out/memwatch.jsonl" 5 &
watch_pid=$!

if [[ $shots != none ]]; then
  started=$SECONDS
  for at in ${shots//,/ }; do
    while ((SECONDS - started < at)); do
      kill -0 "$app_pid" 2>/dev/null || break 2
      sleep 0.5
    done
    for output in HEADLESS-1 HEADLESS-2; do
      grim -o "$output" "$out/shot-${at}s-$output.png"
    done
  done
fi

status=0
wait "$app_pid" || status=$?
app_pid=
wait "$watch_pid" || { echo "memwatch failed" >&2; status=1; }
swaymsg -t get_outputs >"$out/outputs.json" 2>/dev/null || true
echo "command exited with $status"
exit "$status"
