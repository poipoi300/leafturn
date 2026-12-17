#!/usr/bin/env bash
# Reads the reader's live AT-SPI tree through content redraws, page turns and
# focus moves in a private headless sway, D-Bus session and accessibility bus.
# Nothing reaches the user's display, session bus, screen reader or speakers.
#
#   scripts/check-accessibility-atspi.sh <lt-app> <out-dir>
#
# Run from the repository root after building the app and its workers. The
# trace goes to <out-dir>/trace.txt; the script fails if a named control or
# the page's name leaves the tree, or a page change is not announced once.
set -euo pipefail

if [[ ${1:-} == --inner ]]; then
    shift
    inner=1
else
    inner=0
fi
bin=$(realpath "${1:?path to lt-app}")
out=$(realpath -m "${2:?output directory}")

if ((inner == 0)); then
    mkdir -p "$out"
    runtime=$(mktemp -d /dev/shm/lt-atspi.XXXXXXXX)
    chmod 700 "$runtime"
    trap 'rm -rf "$runtime"' EXIT
    # The session bus listens only inside the private runtime dir.
    cat > "$runtime/session.conf" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path=$runtime/bus</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
CONF
    # Every process gets a home of its own, so the app's library and settings,
    # and anything the session tools write, stay out of the user's.
    mkdir -m 700 "$runtime/home" "$runtime/config"
    env -i PATH="$PATH" HOME="$runtime/home" LANG=C.UTF-8 XDG_RUNTIME_DIR="$runtime" \
        XDG_CONFIG_HOME="$runtime/config" ${VK_DRIVER_FILES+"VK_DRIVER_FILES=$VK_DRIVER_FILES"} \
        dbus-run-session --config-file="$runtime/session.conf" -- \
        bash "$0" --inner "$bin" "$out"
    exit
fi

# Inside the private session: dbus-run-session owns the bus and stops it.
runtime=$XDG_RUNTIME_DIR
[[ $DBUS_SESSION_BUS_ADDRESS == "unix:path=$runtime/bus"* ]] || {
    echo "the session bus is not private: $DBUS_SESSION_BUS_ADDRESS" >&2
    exit 1
}
export DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime/bus"
scripts=spikes/a-windows-input/scripts
trace=$out/trace.txt
: > "$trace"
pids=()
cleanup() {
    for ((i = ${#pids[@]} - 1; i >= 0; --i)); do
        kill "${pids[i]}" 2>/dev/null || true
        wait "${pids[i]}" 2>/dev/null || true
    done
}
trap cleanup EXIT

cat > "$runtime/sway.conf" <<'CONF'
xwayland disable
default_border normal 1
swaybg_command -
output HEADLESS-1 mode 1280x800 scale 1
CONF
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
    sway -c "$runtime/sway.conf" > "$out/sway.log" 2>&1 &
pids+=($!)
shopt -s nullglob
for ((attempt = 0; attempt < 100; ++attempt)); do
    wayland=("$runtime"/wayland-*[0-9])
    ipc=("$runtime"/sway-ipc.*.sock)
    if ((${#wayland[@]} == 1 && ${#ipc[@]} == 1)) && [[ -S ${wayland[0]} && -S ${ipc[0]} ]]; then
        break
    fi
    sleep 0.05
done
export WAYLAND_DISPLAY=${wayland[0]##*/}
sway_ipc=${ipc[0]}

# The accessibility bus, its registry, and the flag Orca sets when it starts,
# which wakes AccessKit's AT-SPI adapter.
export ATSPI_DBUS_IMPLEMENTATION=dbus-daemon
/usr/lib/at-spi-bus-launcher --launch-immediately > "$out/atspi-bus.log" 2>&1 &
pids+=($!)
for ((attempt = 0; attempt < 100; ++attempt)); do
    busctl --user call org.a11y.Bus /org/a11y/bus org.a11y.Bus GetAddress > /dev/null 2>&1 && break
    sleep 0.05
done
a11y_bus=$(busctl --user call org.a11y.Bus /org/a11y/bus org.a11y.Bus GetAddress | sed 's/^s "\(.*\)"$/\1/')
busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true
/usr/lib/at-spi2-registryd > "$out/atspi-registry.log" 2>&1 &
pids+=($!)
sleep 0.5

mkfifo "$runtime/keyboard"
python3 "$scripts/wl_input.py" --fifo "$runtime/keyboard" --log "$runtime/keyboard.log" \
    > "$out/keyboard-error.log" 2>&1 &
pids+=($!)
for ((attempt = 0; attempt < 100; ++attempt)); do
    grep -q '^ready$' "$runtime/keyboard.log" 2>/dev/null && break
    sleep 0.05
done
grep -q '^ready$' "$runtime/keyboard.log"
key() { timeout 3s bash -c 'printf "key %s\n" "$1" > "$2"' _ "$1" "$runtime/keyboard"; }

# A screen reader's ears: every announcement and name change, in order.
python3 - "$out/events.txt" "$out/announcements.txt" > "$out/listener.log" 2>&1 <<'PY' &
import sys

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

log = open(sys.argv[1], "w", buffering=1)
announcements = open(sys.argv[2], "w", buffering=1)


def heard(event):
    if event.source.get_role_name() != "frame":
        print(event.type, event.source.get_role_name(), repr(event.any_data), file=log)
    if event.type == "object:announcement":
        print(event.detail1, event.any_data, sep="\t", file=announcements)


listener = Atspi.EventListener.new(heard)
listener.register("object:announcement")
listener.register("object:property-change:accessible-name")
print("listening", file=log)
Atspi.event_main()
PY
pids+=($!)
for ((attempt = 0; attempt < 100; ++attempt)); do
    grep -q '^listening$' "$out/events.txt" 2>/dev/null && break
    sleep 0.05
done

# Dismiss the first-run wizard for this synthetic profile.
mkdir -p "$HOME/.local/share/leafturn"
touch "$HOME/.local/share/leafturn/neeview-import-skipped"
# The app sees only the private session: no inherited display, sound server
# or bus can be reached from this environment.
env -i PATH="$PATH" HOME="$HOME" LANG=C.UTF-8 XDG_RUNTIME_DIR="$runtime" \
    XDG_CONFIG_HOME="$XDG_CONFIG_HOME" ${VK_DRIVER_FILES+"VK_DRIVER_FILES=$VK_DRIVER_FILES"} \
    WAYLAND_DISPLAY="$WAYLAND_DISPLAY" DBUS_SESSION_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" \
    "$bin" fixtures/kill-test/sample.cbz > "$out/app.log" 2>&1 &
app_pid=$!
pids+=("$app_pid")
for ((attempt = 0; attempt < 100; ++attempt)); do
    [[ $(readlink "/proc/$app_pid/exe") == "$bin" ]] && break
    sleep 0.02
done
app_env=$(tr '\0' '\n' < "/proc/$app_pid/environ")
{
    echo "## lt-app environment (/proc/$app_pid/environ)"
    grep -E '^(HOME|XDG_CONFIG_HOME|XDG_RUNTIME_DIR|WAYLAND_DISPLAY|DBUS_SESSION_BUS_ADDRESS|VK_DRIVER_FILES)=' <<< "$app_env"
    echo "accessibility bus: $a11y_bus"
} >> "$trace"
grep -Fx "HOME=$runtime/home" <<< "$app_env" > /dev/null
grep -Fx "XDG_CONFIG_HOME=$runtime/config" <<< "$app_env" > /dev/null
grep -Fx "XDG_RUNTIME_DIR=$runtime" <<< "$app_env" > /dev/null
grep -Fx "DBUS_SESSION_BUS_ADDRESS=unix:path=$runtime/bus" <<< "$app_env" > /dev/null
grep -Fx "WAYLAND_DISPLAY=$WAYLAND_DISPLAY" <<< "$app_env" > /dev/null
if [[ -v VK_DRIVER_FILES ]]; then
    grep -Fx "VK_DRIVER_FILES=$VK_DRIVER_FILES" <<< "$app_env" > /dev/null
fi
[[ -S $runtime/$WAYLAND_DISPLAY ]]
if grep -Eq '^(DISPLAY|NIRI_SOCKET|SWAYSOCK|I3SOCK|PULSE_SERVER|XAUTHORITY|WAYLAND_SOCKET|XDG_(DATA|STATE|CACHE)_HOME)=' <<< "$app_env"; then
    echo "lt-app inherited a session variable" >&2
    exit 1
fi
[[ $a11y_bus == unix:path=$runtime/* ]] || { echo "the accessibility bus is not private: $a11y_bus" >&2; exit 1; }

title() {
    SWAYSOCK=$sway_ipc swaymsg -rt get_tree |
        jq -r --argjson pid "$app_pid" '.. | objects | select(.pid? == $pid) | .name'
}
wait_title() {
    for ((attempt = 0; attempt < 200; ++attempt)); do
        kill -0 "$app_pid"
        [[ $(title) == *"$1" ]] && return 0
        sleep 0.05
    done
    echo "window never showed $1; it shows $(title)" >&2
    exit 1
}

# One line per accessible node: role, name and states, in tree order.
dump() {
    local name=$1
    sleep 0.3
    python3 -I "$scripts/atspi_dump.py" > "$out/$name.json"
    jq -r '.applications[] | select(any(.. | objects; .role? == "frame")) |
        .. | objects | select(has("role")) |
        "\(.role)\t\(.name)\t\(.states | map(select(. == "focused")) | join(","))"' \
        "$out/$name.json" | sed 's/[[:space:]]*$//' > "$out/$name.tsv"
    cp "$out/announcements.txt" "$out/$name.announcements"
    {
        echo
        echo "## $name"
        cat "$out/$name.tsv"
    } >> "$trace"
}

# Named controls: everything but what says where the reader is: the window,
# the page, the live region and the slider's preview while it has the keyboard.
controls() {
    grep -Ev '^(application|frame|image|status bar|tool tip)(	|$)' "$out/$1.tsv" | cut -f1,2
}

palette_results() {
    awk -F '\t' '$1 == "list item" { print $2 }' "$out/$1.tsv"
}

wait_title "sample.cbz — 1/3 — page 10.png"
dump opened
key Ctrl+Shift+P
dump palette-open
key x
dump palette-typed
key Escape
dump palette-closed
key PageDown
wait_title "sample.cbz — 2/3 — chapter/page 2.PNG"
dump turned
key F6
dump focus-moved
key Escape
dump focus-returned
key PageDown
wait_title "sample.cbz — 3/3 — page 10.png"
dump turned-again
sleep 0.5

status=0
for control in \
    $'tool bar\tToolbar' $'panel\tTheme' \
    $'toggle button\tSystem theme' $'toggle button\tLight theme' $'toggle button\tDark theme' \
    $'button\tEntry order. Switch to Filename.' $'button\tPage list' $'button\tSettings' \
    $'slider\tPage'; do
    if ! grep -Fxq "$control" "$out/opened.tsv"; then
        echo "missing reader control: $control" >&2
        status=1
    fi
done
grep -Fxq $'image\tPage 1 of 3, page 10.png\tfocused' "$out/opened.tsv" || status=1
for state in palette-open palette-typed; do
    grep -Fxq $'image\tPage 1 of 3, page 10.png' "$out/$state.tsv" || status=1
    grep -Fxq $'entry\tSearch commands\tfocused' "$out/$state.tsv" || status=1
    if [[ -z $(palette_results "$state") ]]; then
        echo "no command results in $state" >&2
        status=1
    fi
    comm -23 <(controls opened | sort) <(controls "$state" | sort) > "$out/$state.diff"
    if [[ -s $out/$state.diff ]]; then
        echo "controls left the tree in $state:" >&2
        cat "$out/$state.diff" >&2
        status=1
    fi
done
grep -Fxq $'image\tPage 1 of 3, page 10.png\tfocused' "$out/palette-closed.tsv" || status=1
grep -Fxq $'image\tPage 2 of 3, chapter/page 2.PNG\tfocused' "$out/turned.tsv" || status=1
grep -Fxq $'image\tPage 2 of 3, chapter/page 2.PNG' "$out/focus-moved.tsv" || status=1
grep -Fxq $'slider\tPage\tfocused' "$out/focus-moved.tsv" || status=1
grep -Fxq $'image\tPage 2 of 3, chapter/page 2.PNG\tfocused' "$out/focus-returned.tsv" || status=1
grep -Fxq $'image\tPage 3 of 3, page 10.png\tfocused' "$out/turned-again.tsv" || status=1
if [[ $(palette_results palette-open) == "$(palette_results palette-typed)" ]]; then
    echo "typing did not change the command results" >&2
    status=1
fi
for state in palette-closed turned focus-moved focus-returned turned-again; do
    if ! diff <(controls opened) <(controls "$state") > "$out/$state.diff"; then
        echo "controls changed after $state:" >&2
        cat "$out/$state.diff" >&2
        status=1
    fi
done
if grep -Pq '^(?!(application|status bar)\t)[^\t]*\t(\t|$)' "$out"/*.tsv; then
    echo "an accessible node has no name" >&2
    status=1
fi
{
    echo
    echo "## AT-SPI events heard"
    grep -v '^listening$' "$out/events.txt" || true
} >> "$trace"
# The AT-SPI announcement priority is 1 for polite delivery.
first_turn=$'1\tPage 2 of 3, chapter/page 2.PNG'
second_turn=$'1\tPage 3 of 3, page 10.png'
cp "$out/announcements.txt" "$out/final.announcements"
for state in opened palette-open palette-typed palette-closed turned focus-moved focus-returned turned-again final; do
    case "$state" in
        turned|focus-moved|focus-returned) expected=$first_turn ;;
        turned-again|final) expected=$first_turn$'\n'$second_turn ;;
        *) expected= ;;
    esac
    if [[ $(cat "$out/$state.announcements") != "$expected" ]]; then
        echo "unexpected announcements in $state:" >&2
        cat "$out/$state.announcements" >&2
        status=1
    fi
done
SWAYSOCK=$sway_ipc swaymsg "[pid=$app_pid] kill" > /dev/null
timeout 4s tail --pid="$app_pid" -f /dev/null
echo
cat "$trace"
exit "$status"
