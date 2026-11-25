#!/usr/bin/env bash
# Reusable private PipeWire + PulseAudio server helper for spike E scripts.
#
# Starts a private `pipewire` instance (with `libpipewire-module-protocol-pulse`,
# zero hardware SPA libraries, zero device factories, `support.dbus = false`,
# `pulse.allow-module-loading = false`, and only one `support.null-audio-sink`)
# paired with a strictly policy-only, stateless, hardware-disabled `wireplumber`
# profile (`leafturn-test`) so dynamic PulseAudio playback and monitor capture
# streams link to the null sink without exposing any hardware audio device.
#
# Usage (source from another script):
#   source "$here/private-audio.sh"
#   private_audio_start "$runtime_dir" [sink_name]
#   # Sets PRIVATE_AUDIO_DIR, PRIVATE_AUDIO_SINK, PRIVATE_AUDIO_PULSE_SERVER,
#   # PRIVATE_AUDIO_PW_PID, PRIVATE_AUDIO_WP_PID.
#   private_audio_stop

# Do not clobber a caller-provided PRIVATE_AUDIO_DIR on source (e.g. headless-session.sh).
PRIVATE_AUDIO_DIR=${PRIVATE_AUDIO_DIR:-}
PRIVATE_AUDIO_SINK=
PRIVATE_AUDIO_PULSE_SERVER=
PRIVATE_AUDIO_PW_PID=
PRIVATE_AUDIO_WP_PID=

_private_audio_stop_pid() {
  local pid=$1
  [[ -n $pid ]] || return 0
  if kill -0 "$pid" 2>/dev/null; then
    kill -TERM "$pid" 2>/dev/null || true
    for _ in $(seq 25); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.02
    done
    if kill -0 "$pid" 2>/dev/null; then
      kill -KILL "$pid" 2>/dev/null || true
    fi
  fi
  wait "$pid" 2>/dev/null || true
}

private_audio_stop() {
  _private_audio_stop_pid "$PRIVATE_AUDIO_WP_PID"
  PRIVATE_AUDIO_WP_PID=
  _private_audio_stop_pid "$PRIVATE_AUDIO_PW_PID"
  PRIVATE_AUDIO_PW_PID=
}

private_audio_start() {
  local dir=$1
  local sink=${2:-agent-test}

  if [[ ! $sink =~ ^[A-Za-z0-9._-]+$ ]]; then
    echo "private-audio: invalid sink name: $sink" >&2
    return 1
  fi
  local resolved_dir
  resolved_dir=$(readlink -m "$dir")
  if [[ $resolved_dir == /run/user/* || $resolved_dir == /run/user ]]; then
    echo "private-audio: refusing to use user runtime dir: $dir" >&2
    return 1
  fi
  if [[ -e $dir ]]; then
    if [[ ! -d $dir ]] || [[ -n $(find "$dir" -mindepth 1 -maxdepth 1 -print -quit) ]]; then
      echo "private-audio: runtime dir must be absent or empty: $dir" >&2
      return 1
    fi
  else
    mkdir -m 700 -p "$dir"
  fi
  chmod 700 "$dir"
  local pulse_socket="$dir/pulse/native"
  if (( ${#pulse_socket} >= 104 )); then
    echo "private-audio: socket path too long for AF_UNIX (${#pulse_socket} >= 104): $pulse_socket" >&2
    return 1
  fi

  mkdir -p "$dir/home" "$dir/config/pipewire" "$dir/config/wireplumber/wireplumber.conf.d" \
    "$dir/state" "$dir/cache"

  cat >"$dir/config/pipewire/private.conf" <<CONF
context.properties = {
    core.daemon = true
    core.name = pipewire-0
    support.dbus = false
    default.clock.rate = 48000
    default.clock.allowed-rates = [ 48000 ]
    default.clock.quantum = 1024
    settings.check-quantum = true
    settings.check-rate = true
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    audio.adapt = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-access }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
    { name = libpipewire-module-protocol-pulse }
]
pulse.properties = {
    server.address = [ "unix:native" ]
    pulse.allow-module-loading = false
}
stream.properties = {
    adapter.auto-port-config = { mode = dsp }
}
context.objects = [
    { factory = spa-node-factory
        args = {
            factory.name = support.node.driver
            node.name = Dummy-Driver
            node.group = pipewire.dummy
            priority.driver = 20000
        }
    }
    { factory = adapter
        args = {
            factory.name = support.null-audio-sink
            node.name = "$sink"
            node.description = "Leafturn private null sink"
            media.class = "Audio/Sink"
            audio.rate = 48000
            audio.channels = 2
            audio.position = [ FL FR ]
            monitor.channel-volumes = true
            monitor.passthrough = true
            adapter.auto-port-config = {
                mode = dsp
                monitor = true
                control = false
                position = preserve
            }
        }
    }
]
CONF

  cat >"$dir/config/wireplumber/wireplumber.conf.d/99-private-policy.conf" <<'CONF'
wireplumber.profiles = {
  leafturn-test = {
    inherits = [ policy, mixin.systemwide-session, mixin.stateless ]
    support.dbus = disabled
    support.system-dbus = disabled
    support.mpris = disabled
    support.logind = disabled
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
  }
}
CONF

  PRIVATE_AUDIO_DIR=$dir
  PRIVATE_AUDIO_SINK=$sink
  PRIVATE_AUDIO_PULSE_SERVER="unix:$dir/pulse/native"
  PRIVATE_AUDIO_PW_PID=
  PRIVATE_AUDIO_WP_PID=

  env -i PATH="$PATH" HOME="$dir/home" \
    XDG_RUNTIME_DIR="$dir" XDG_CONFIG_HOME="$dir/config" \
    XDG_STATE_HOME="$dir/state" XDG_CACHE_HOME="$dir/cache" \
    PIPEWIRE_RUNTIME_DIR="$dir" PIPEWIRE_CONFIG_DIR="$dir/config/pipewire" \
    pipewire -c "$dir/config/pipewire/private.conf" >"$dir/pipewire.log" 2>&1 &
  PRIVATE_AUDIO_PW_PID=$!

  local ready=0
  for _ in $(seq 100); do
    if ! kill -0 "$PRIVATE_AUDIO_PW_PID" 2>/dev/null; then
      echo "private-audio: pipewire exited early" >&2
      cat "$dir/pipewire.log" >&2 || true
      private_audio_stop
      return 1
    fi
    if [[ -S "$dir/pipewire-0" && -S "$dir/pulse/native" ]]; then
      ready=1
      break
    fi
    sleep 0.05
  done
  if (( ! ready )); then
    echo "private-audio: pipewire sockets did not appear in $dir" >&2
    cat "$dir/pipewire.log" >&2 || true
    private_audio_stop
    return 1
  fi

  env -i PATH="$PATH" HOME="$dir/home" \
    XDG_RUNTIME_DIR="$dir" XDG_CONFIG_HOME="$dir/config" \
    XDG_STATE_HOME="$dir/state" XDG_CACHE_HOME="$dir/cache" \
    PIPEWIRE_RUNTIME_DIR="$dir" \
    wireplumber -p leafturn-test >"$dir/wireplumber.log" 2>&1 &
  PRIVATE_AUDIO_WP_PID=$!

  ready=0
  local info=
  for _ in $(seq 100); do
    if ! kill -0 "$PRIVATE_AUDIO_PW_PID" 2>/dev/null || ! kill -0 "$PRIVATE_AUDIO_WP_PID" 2>/dev/null; then
      echo "private-audio: audio daemon exited while starting" >&2
      cat "$dir/pipewire.log" "$dir/wireplumber.log" >&2 || true
      private_audio_stop
      return 1
    fi
    if info=$(env -i PATH="$PATH" HOME="$dir/home" XDG_RUNTIME_DIR="$dir" \
        PULSE_SERVER="$PRIVATE_AUDIO_PULSE_SERVER" pactl info 2>/dev/null); then
      if grep -qx "Server String: $PRIVATE_AUDIO_PULSE_SERVER" <<<"$info" &&
         grep -qx "Default Sink: $sink" <<<"$info"; then
        ready=1
        break
      fi
    fi
    sleep 0.05
  done
  if (( ! ready )); then
    echo "private-audio: server in $dir did not become ready with sink $sink" >&2
    cat "$dir/pipewire.log" "$dir/wireplumber.log" >&2 || true
    private_audio_stop
    return 1
  fi
}
