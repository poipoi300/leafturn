#!/usr/bin/env bash
# Start or stop a private headless sway + D-Bus session for GUI spikes.
#
#   session.sh up <state-dir>    create <state-dir>/env with the session variables
#   session.sh down <state-dir>  stop everything started by `up` and delete the dir
#
# Nothing here may reach the user's own compositor: the runtime dir is fresh, and
# every inherited display, D-Bus and sway socket variable is cleared first.
set -euo pipefail

usage() { echo "usage: $0 up|down <state-dir>" >&2; exit 2; }
[[ $# -eq 2 ]] || usage
action=$1
state=$2

case $action in
up)
  mkdir -p "$state"
  runtime=$(mktemp -d "$state/rt.XXXXXX")
  chmod 700 "$runtime"
  unset WAYLAND_DISPLAY DISPLAY NIRI_SOCKET SWAYSOCK I3SOCK DBUS_SESSION_BUS_ADDRESS \
    XDG_SESSION_ID XDG_SEAT HYPRLAND_INSTANCE_SIGNATURE
  export XDG_RUNTIME_DIR=$runtime

  dbus-daemon --session --fork --print-pid --address="unix:path=$runtime/bus" \
    >"$state/dbus.pid"
  export DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime/bus"

  cat >"$state/sway.conf" <<CONF
xwayland enable
default_border none
default_floating_border none
output HEADLESS-1 mode 1920x1080 scale 1
CONF
  WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=${WLR_RENDERER:-gles2} \
    sway -c "$state/sway.conf" >"$state/sway.log" 2>&1 &
  echo $! >"$state/sway.pid"

  for _ in $(seq 100); do
    compgen -G "$runtime/wayland-*[0-9]" >/dev/null && compgen -G "$runtime/sway-ipc.*.sock" >/dev/null && break
    sleep 0.1
  done
  wayland_socket=$(basename "$(compgen -G "$runtime/wayland-*[0-9]" | head -n1)")
  swaysock=$(compgen -G "$runtime/sway-ipc.*.sock" | head -n1)
  [[ -n $wayland_socket && -n $swaysock ]] || { echo "sway did not start; see $state/sway.log" >&2; exit 1; }

  # The accessibility bus lives on the private session bus too, so AccessKit
  # registers with a registry that no real screen reader can see.
  if [[ -x /usr/lib/at-spi-bus-launcher ]]; then
    /usr/lib/at-spi-bus-launcher --launch-immediately >"$state/atspi-bus.log" 2>&1 &
    echo $! >"$state/atspi-bus.pid"
    for _ in $(seq 50); do
      busctl --user call org.a11y.Bus /org/a11y/bus org.a11y.Bus GetAddress >/dev/null 2>&1 && break
      sleep 0.1
    done
    # AccessKit's AT-SPI adapter stays dormant until an assistive technology
    # announces itself by setting IsEnabled, which is what Orca does on start.
    busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true >/dev/null 2>&1 || true
    if [[ -x /usr/lib/at-spi2-registryd ]]; then
      /usr/lib/at-spi2-registryd >"$state/atspi-registry.log" 2>&1 &
      echo $! >"$state/atspi-registry.pid"
      sleep 0.5
    fi
  fi

  # Xwayland starts lazily; ask sway for the display it advertises to its own children.
  SWAYSOCK=$swaysock swaymsg "exec sh -c 'echo \$DISPLAY > $state/x-display'" >/dev/null
  for _ in $(seq 50); do [[ -s $state/x-display ]] && break; sleep 0.1; done

  cat >"$state/env" <<ENV
export XDG_RUNTIME_DIR=$runtime
export WAYLAND_DISPLAY=$wayland_socket
export SWAYSOCK=$swaysock
export DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS
export LEAFTURN_X_DISPLAY=$(cat "$state/x-display")
unset DISPLAY NIRI_SOCKET I3SOCK HYPRLAND_INSTANCE_SIGNATURE
ENV
  ;;
down)
  [[ -d $state ]] || exit 0
  for name in sway atspi-registry atspi-bus dbus; do
    [[ -s $state/$name.pid ]] && kill "$(cat "$state/$name.pid")" 2>/dev/null || true
  done
  sleep 0.5
  rm -rf "$state"
  ;;
*) usage ;;
esac
