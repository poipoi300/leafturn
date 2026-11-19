#!/usr/bin/env bash
# Shared helpers for the spike A lanes. Source this file; do not run it.
#
# A lane is one private headless sway, one private D-Bus, one input driver and
# one probe process. Nothing here may touch the user's own session: every
# process is started from the environment `session.sh` wrote, and
# `assert_isolated` proves it from /proc before any screenshot is taken.

# Nothing inherited from a real session may leak into a lane.
unset WAYLAND_DISPLAY WAYLAND_SOCKET DISPLAY SWAYSOCK NIRI_SOCKET I3SOCK DBUS_SESSION_BUS_ADDRESS

SCRIPTS=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd "$SCRIPTS/../../.." && pwd)

# verify_private_session: refuse to continue unless every endpoint is this lane's.
verify_private_session() {
  [[ ${XDG_RUNTIME_DIR:-} == "$LANE_DIR/session/"* ]] || { echo "runtime dir is not private" >&2; return 1; }
  local runtime socket
  runtime=$(realpath "$XDG_RUNTIME_DIR")
  # Every endpoint must be a real socket that canonicalises into the runtime dir.
  for socket in "$XDG_RUNTIME_DIR/${WAYLAND_DISPLAY:-none}" "${SWAYSOCK:-/nonexistent}" "$XDG_RUNTIME_DIR/bus"; do
    [[ -S $socket && $(dirname "$(realpath "$socket")") == "$runtime" ]] ||
      { echo "endpoint $socket is not a socket inside the private runtime dir" >&2; return 1; }
  done
  [[ ${DBUS_SESSION_BUS_ADDRESS:-} == "unix:path=$XDG_RUNTIME_DIR/bus" ]] || { echo "D-Bus is not private" >&2; return 1; }
  [[ -z ${DISPLAY:-} && -z ${WAYLAND_SOCKET:-} ]] || { echo "DISPLAY or WAYLAND_SOCKET is set" >&2; return 1; }
}

# lane_up <wayland|x11> <dir> [probe args...]
lane_up() {
  LANE_BACKEND=$1
  LANE_DIR=$2
  shift 2
  # Claim a directory that does not exist yet; mkdir is atomic, so two launches
  # cannot share a lane and pid files from an earlier run are never signalled.
  if ! mkdir "$LANE_DIR" 2>/dev/null; then
    echo "$LANE_DIR already exists or cannot be created; use a fresh lane directory" >&2
    LANE_DIR=/nonexistent-lane
    return 1
  fi
  export LANE_DIR LANE_BACKEND
  bash "$SCRIPTS/session.sh" up "$LANE_DIR/session" || { echo "session did not start" >&2; return 1; }
  [[ -s $LANE_DIR/session/env ]] || { echo "session wrote no environment" >&2; return 1; }
  # shellcheck disable=SC1091
  source "$LANE_DIR/session/env"
  verify_private_session || return 1

  mkfifo "$LANE_DIR/driver.fifo" "$LANE_DIR/control.fifo"
  # The driver must exist before the probe: a Wayland client that binds
  # wl_keyboard before the seat has a keymap is sent `modifiers` first, and
  # GPUI 0.3.12 unwraps its missing keymap state.
  python3 "$SCRIPTS/wl_input.py" --fifo "$LANE_DIR/driver.fifo" --log "$LANE_DIR/driver.log" \
    >"$LANE_DIR/driver.out" 2>&1 &
  echo $! >"$LANE_DIR/driver.pid"
  for _ in $(seq 50); do grep -q ready "$LANE_DIR/driver.log" 2>/dev/null && break; sleep 0.1; done

  probe_start "$@"
}

# xim_start: a fresh stand-in XIM server (no fcitx5 or ibus here); see src/engine.rs.
xim_start() {
  [[ -s $LANE_DIR/xim.pid ]] && kill "$(cat "$LANE_DIR/xim.pid")" 2>/dev/null || true
  (
    unset WAYLAND_DISPLAY
    export DISPLAY=$LEAFTURN_X_DISPLAY
    "${XIM_BIN:-$REPO/target/release/xim-fake}" >"$LANE_DIR/xim-fake.log" 2>&1 &
    echo $! >"$LANE_DIR/xim.pid"
  )
  sleep 1
}

probe_start() {
  local opened_before
  opened_before=$(python3 "$SCRIPTS/analyze.py" count "$LANE_DIR/events.jsonl" window.opened)
  local binary=${PROBE_BIN:-$REPO/target/release/spike-a}
  if [[ $LANE_BACKEND == x11 ]]; then
    (
      unset WAYLAND_DISPLAY
      export DISPLAY=$LEAFTURN_X_DISPLAY
      # Only the IME scenario engages the stand-in XIM server; with it active
      # every key press becomes composition, so key scenarios run without it.
      [[ ${PROBE_XIM:-0} == 1 ]] && export XMODIFIERS=@im=spike_a_xim
      "$binary" --events "$LANE_DIR/events.jsonl" --control "$LANE_DIR/control.fifo" \
        --fixtures "$LANE_DIR/fixtures" "$@" >"$LANE_DIR/probe.log" 2>&1 &
      echo $! >"$LANE_DIR/probe.pid"
    )
  else
    (
      unset DISPLAY
      "$binary" --events "$LANE_DIR/events.jsonl" --control "$LANE_DIR/control.fifo" \
        --fixtures "$LANE_DIR/fixtures" "$@" >"$LANE_DIR/probe.log" 2>&1 &
      echo $! >"$LANE_DIR/probe.pid"
    )
  fi
  python3 "$SCRIPTS/analyze.py" wait "$LANE_DIR/events.jsonl" window.opened $((opened_before + 1)) 20 >/dev/null ||
    { echo "the probe did not open a window" >&2; return 1; }
  sleep 1
  assert_isolated "$(cat "$LANE_DIR/probe.pid")"
}

probe_stop() {
  [[ -s $LANE_DIR/probe.pid ]] && kill "$(cat "$LANE_DIR/probe.pid")" 2>/dev/null || true
  sleep 0.3
}

lane_down() {
  probe_stop
  [[ -s $LANE_DIR/driver.pid ]] && kill "$(cat "$LANE_DIR/driver.pid")" 2>/dev/null || true
  [[ -s $LANE_DIR/xim.pid ]] && kill "$(cat "$LANE_DIR/xim.pid")" 2>/dev/null || true
  bash "$SCRIPTS/session.sh" down "$LANE_DIR/session"
}

# assert_isolated <pid>: fail unless the process sees only this lane's session.
assert_isolated() {
  local pid=$1 env runtime
  env=$(tr '\0' '\n' <"/proc/$pid/environ")
  runtime=$(sed -n 's/^XDG_RUNTIME_DIR=//p' <<<"$env")
  [[ $runtime == "$LANE_DIR/session/"* ]] || { echo "NOT ISOLATED: XDG_RUNTIME_DIR=$runtime" >&2; return 1; }
  [[ $(sed -n 's/^DBUS_SESSION_BUS_ADDRESS=//p' <<<"$env") == "unix:path=$runtime/bus" ]] ||
    { echo "NOT ISOLATED: DBUS_SESSION_BUS_ADDRESS" >&2; return 1; }
  if [[ $LANE_BACKEND == x11 ]]; then
    [[ -z $(sed -n 's/^WAYLAND_DISPLAY=//p' <<<"$env") ]] || { echo "X11 lane has WAYLAND_DISPLAY" >&2; return 1; }
    [[ $(sed -n 's/^DISPLAY=//p' <<<"$env") == "$LEAFTURN_X_DISPLAY" ]] ||
      { echo "NOT ISOLATED: DISPLAY" >&2; return 1; }
  else
    [[ -z $(sed -n 's/^DISPLAY=//p' <<<"$env") ]] || { echo "NOT ISOLATED: DISPLAY is set" >&2; return 1; }
    [[ -S $runtime/$(sed -n 's/^WAYLAND_DISPLAY=//p' <<<"$env") ]] ||
      { echo "NOT ISOLATED: WAYLAND_DISPLAY" >&2; return 1; }
  fi
  echo "isolated: pid $pid, runtime $runtime, backend $LANE_BACKEND" >>"$LANE_DIR/isolation.log"
}

# drv <driver command>: run one input-driver command and print its result.
drv() {
  local before
  before=$(wc -l <"$LANE_DIR/driver.log")
  echo "$*" >"$LANE_DIR/driver.fifo"
  for _ in $(seq 100); do
    [[ $(wc -l <"$LANE_DIR/driver.log") -gt $before ]] && break
    sleep 0.1
  done
  tail -n 1 "$LANE_DIR/driver.log"
}

# ctl <probe command>: send a control command to the probe.
ctl() {
  echo "$*" >"$LANE_DIR/control.fifo"
  sleep "${CTL_SETTLE:-0.5}"
}

# wait_event <kind> [seconds]: block until an event of that kind appears.
wait_event() {
  local kind=$1 limit=${2:-10} i
  for ((i = 0; i < limit * 10; i++)); do
    grep -q "\"kind\":\"$kind\"" "$LANE_DIR/events.jsonl" 2>/dev/null && return 0
    sleep 0.1
  done
  echo "timed out waiting for $kind" >&2
  return 1
}

# last_event <kind>: print the data of the newest event of that kind.
last_event() {
  grep "\"kind\":\"$1\"" "$LANE_DIR/events.jsonl" | tail -n 1
}

# shot <name>: a full-resolution screenshot of the private output.
shot() {
  grim "$LANE_DIR/$1.png"
}

# check <id> <pass|fail|blocked|not-measured> <measured> [detail]: record a result.
check() {
  python3 - "$LANE_DIR/results.jsonl" "$LANE_BACKEND" "$@" <<'PY'
import json, sys
path, backend, ident, status, measured, *rest = sys.argv[1:]
with open(path, "a") as out:
    out.write(json.dumps({"lane": backend, "id": ident, "status": status,
                          "measured": measured, "detail": rest[0] if rest else ""}) + "\n")
print(f"[{backend}] {ident}: {status} - {measured}")
PY
}

# window_rects: print each toplevel's app_id, name and rect from sway.
window_rects() {
  swaymsg -t get_tree | python3 -c '
import json, sys
tree = json.load(sys.stdin)
def walk(node):
    if node.get("app_id") or (node.get("window_properties") or {}).get("class"):
        name = node.get("name")
        rect = node["rect"]
        print(json.dumps({"name": name, "x": rect["x"], "y": rect["y"], "w": rect["width"], "h": rect["height"], "focused": node.get("focused")}))
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        walk(child)
walk(tree)'
}
