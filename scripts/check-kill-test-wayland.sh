#!/usr/bin/env bash
# Replays four key presses in each fixture and captures both opening pages.
# Run from the repository root after building the app and archive worker.
set -euo pipefail

bin=$(realpath "${1:?path to lt-app}")
out=${2:?screenshot directory}
mkdir -p "$out"
runtime=$(mktemp -d /dev/shm/lt-wayland.XXXXXXXX)
chmod 700 "$runtime"
export XDG_RUNTIME_DIR=$runtime
unset WAYLAND_DISPLAY DISPLAY NIRI_SOCKET SWAYSOCK I3SOCK DBUS_SESSION_BUS_ADDRESS XAUTHORITY
sway_pid= keyboard_pid= app_pid=
cleanup() {
    for pid in "$app_pid" "$keyboard_pid" "$sway_pid"; do
        if [[ -n $pid ]]; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    rm -rf "$runtime"
}
trap cleanup EXIT

cat > "$runtime/sway.conf" <<'CONF'
xwayland disable
default_border normal 1
swaybg_command -
output HEADLESS-1 mode 960x720 scale 1
CONF
allow=(PATH="$PATH" HOME="$HOME" LANG=C.UTF-8 XDG_RUNTIME_DIR="$runtime")
env -i "${allow[@]}" WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_LIBINPUT_NO_DEVICES=1 \
    sway -c "$runtime/sway.conf" > "$out/sway.log" 2>&1 &
sway_pid=$!
shopt -s nullglob
for ((attempt=0; attempt<100; ++attempt)); do
    wayland=("$runtime"/wayland-*[0-9])
    ipc=("$runtime"/sway-ipc.*.sock)
    if ((${#wayland[@]} == 1 && ${#ipc[@]} == 1)) && [[ -S ${wayland[0]} && -S ${ipc[0]} ]]; then
        break
    fi
    sleep 0.05
done
export WAYLAND_DISPLAY=${wayland[0]##*/}
export SWAYSOCK=${ipc[0]}
allow+=(WAYLAND_DISPLAY="$WAYLAND_DISPLAY")
mkfifo "$runtime/keyboard"
env -i "${allow[@]}" python3 spikes/a-windows-input/scripts/wl_input.py \
    --fifo "$runtime/keyboard" --log "$runtime/keyboard.log" > "$out/keyboard-error.log" 2>&1 &
keyboard_pid=$!
for ((attempt=0; attempt<100; ++attempt)); do
    if grep -q '^ready$' "$runtime/keyboard.log" 2>/dev/null; then break; fi
    kill -0 "$keyboard_pid"
    sleep 0.05
done
grep -q '^ready$' "$runtime/keyboard.log"

verify_page() {
    local expected=$1 color=$2 target=$3 titles
    for ((attempt=0; attempt<100; ++attempt)); do
        kill -0 "$app_pid"
        titles=$(swaymsg -rt get_tree | jq -r --argjson pid "$app_pid" '.. | objects | select(.pid? == $pid) | .name')
        if grep -Fq -- "$expected" <<< "$titles"; then
            env -i "${allow[@]}" grim -o HEADLESS-1 "$runtime/shot.png"
            if uv run --locked python - "$runtime/shot.png" "$color" <<'PY'
from collections import Counter
from sys import argv
from PIL import Image
paper = tuple(bytes.fromhex(argv[2]))
with Image.open(argv[1]) as image:
    if Counter(image.convert("RGB").get_flattened_data())[paper] < 10_000:
        raise SystemExit(1)
PY
            then
                if [[ -n $target ]]; then cp "$runtime/shot.png" "$target"; fi
                printf '%s %s\n' "$expected" "$color"
                return 0
            fi
        fi
        sleep 0.05
    done
    printf 'Page never appeared: %s\nTitles: %s\n' "$expected" "$titles" >&2
    return 1
}
key() { timeout 3s bash -c 'printf "key %s\n" "$1" > "$2"' _ "$1" "$runtime/keyboard"; }

for archive in cbz cbr; do
    env -i "${allow[@]}" "$bin" "fixtures/kill-test/sample.$archive" > "$out/$archive.log" 2>&1 &
    app_pid=$!
    # Check exec has happened before reading /proc; a fork initially has bash's environment.
    for ((attempt=0; attempt<100; ++attempt)); do
        if [[ $(readlink "/proc/$app_pid/exe") == "$bin" ]]; then break; fi
        sleep 0.02
    done
    process_env=$(tr '\0' '\n' < "/proc/$app_pid/environ")
    grep -Fx "XDG_RUNTIME_DIR=$runtime" <<< "$process_env"
    grep -Fx "WAYLAND_DISPLAY=$WAYLAND_DISPLAY" <<< "$process_env"
    if grep -Eq '^(DISPLAY|NIRI_SOCKET|DBUS_SESSION_BUS_ADDRESS|XAUTHORITY)=' <<< "$process_env"; then
        echo "Unexpected session variable" >&2
        exit 1
    fi
    verify_page "sample.$archive — 1/3 — page 10.png" ffedca "$out/$archive.png"
    key Right
    verify_page "sample.$archive — 2/3 — chapter/page 2.PNG" d9e9ef ""
    key PageDown
    verify_page "sample.$archive — 3/3 — page 10.png" eddccf ""
    key Left
    verify_page "sample.$archive — 2/3 — chapter/page 2.PNG" d9e9ef ""
    key PageUp
    verify_page "sample.$archive — 1/3 — page 10.png" ffedca ""
    swaymsg "[pid=$app_pid] kill" >/dev/null
    timeout 4s tail --pid="$app_pid" -f /dev/null
    wait "$app_pid"
    app_pid=
done
