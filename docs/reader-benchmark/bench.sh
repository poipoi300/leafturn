#!/usr/bin/env bash
# The reader benchmark (#54): opens of a 200-page JPEG CBZ, app-cold and
# OS-cold, and warm spread turns, on the default and the --low-memory
# profile, each launch in a private headless sway with a private HOME
# (../atlas-budget/reader-session.sh), never on the user's screens.
#
# usage: bench.sh RENDER_NODE DEVICE_ID MODE OUT_DIR BOOK
#   RENDER_NODE, DEVICE_ID, MODE  as for reader-session.sh, e.g.
#                                 /dev/dri/renderD128 0x13c0 2560x1440
#   OUT_DIR  receives meta.json, runs/<name>/ and summary.{json,md}
#   BOOK     the CBZ from make-cbz.py, on a disk filesystem: the OS-cold
#            runs drop it, and the program, from the page cache
#
# Environment: LT_APP (default target/release/lt-app, copied to OUT_DIR/bin
# so a rebuild cannot change it mid-series), OPEN_RUNS (20 app-cold opens per
# profile), COLD_RUNS (10 OS-cold opens per profile), TURN_RUNS (5 turns runs
# per profile), TURN_SECONDS (130), PIN (reader-session.sh's cpu list).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
node=$1 device=$2 mode=$3 out=$4 book=$5
open_runs=${OPEN_RUNS:-20}
cold_runs=${COLD_RUNS:-10}
turn_runs=${TURN_RUNS:-5}
turn_seconds=${TURN_SECONDS:-130}
session=$root/docs/atlas-budget/reader-session.sh

[[ $(stat -f -c %T "$book") != tmpfs ]] || {
  echo "$book is on tmpfs, which cannot be OS-cold" >&2
  exit 2
}
mkdir -p "$out/bin" "$out/runs"
# OUT_DIR holds the program the OS-cold runs evict, so it needs a disk too.
[[ $(stat -f -c %T "$out") != tmpfs ]] || {
  echo "$out is on tmpfs, which cannot be OS-cold" >&2
  exit 2
}
app=$out/bin/lt-app
cp "${LT_APP:-$root/target/release/lt-app}" "$app"
export MESA_SHADER_CACHE_DIR=$out/mesa-cache MEMWATCH=$here/treewatch.py MEMWATCH_INTERVAL=0.5

resident() { fincore --bytes --noheadings --output RES "$1"; }

# Drops clean pages of the files from the page cache; a page still mapped
# elsewhere would stay, so residency is checked, not assumed.
evict() {
  python3 -I -c '
import os, sys
for path in sys.argv[1:]:
    fd = os.open(path, os.O_RDONLY)
    os.fsync(fd)
    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
    os.close(fd)' "$@"
  for file in "$@"; do
    [[ $(resident "$file") == 0 ]] || { echo "could not evict $file" >&2; return 1; }
  done
}

warm() {
  for file in "$@"; do
    cat "$file" >/dev/null
    # Residency counts whole pages, so a warm file shows at least its size.
    (($(resident "$file") >= $(stat -c %s "$file"))) || { echo "could not warm $file" >&2; return 1; }
  done
}

flags() { [[ $1 == low ]] && echo --low-memory || true; }

run() { # NAME SCENARIO CACHE PROFILE
  local name=$1 scenario=$2 cache=$3 profile=$4
  local dir=$out/runs/$name
  mkdir -p "$dir"
  if [[ $cache == os ]]; then evict "$book" "$app"; else warm "$book" "$app"; fi
  printf '{"name":"%s","scenario":"%s","cache":"%s","profile":"%s","book_resident":%s,"app_resident":%s,"load":"%s"}\n' \
    "$name" "$scenario" "$cache" "$profile" "$(resident "$book")" "$(resident "$app")" \
    "$(cut -d' ' -f1-3 /proc/loadavg)" >"$dir/run.json"
  # shellcheck disable=SC2046 # the profile's flag is one word or none
  if ! PROBE_OUT=$dir/probe.jsonl "$session" "$node" "$device" "$mode" 1 "$dir" -- \
    "$app" "$book" --probe "$scenario" --probe-out "$dir/probe.jsonl" $(flags "$profile") \
    >"$dir/session.log" 2>&1; then
    echo "run $name failed:" >&2
    tail -5 "$dir/session.log" >&2
    return 1
  fi
  echo "$name done"
}

python3 -I "$here/meta.py" "$node" "$mode" "$app" "$book" "$root" >"$out/meta.json"

# The first launch of a series fills the shader cache: not a sample.
for profile in default low; do run "prime-$profile" open:6 app "$profile"; done
for ((i = 1; i <= open_runs; i++)); do
  if ((i % 2)); then order=(default low); else order=(low default); fi
  for profile in "${order[@]}"; do run "open-app-$profile-$i" open:6 app "$profile"; done
  if ((i <= cold_runs)); then
    for profile in "${order[@]}"; do run "open-os-$profile-$i" open:6 os "$profile"; done
  fi
done
for ((i = 1; i <= turn_runs; i++)); do
  if ((i % 2)); then order=(default low); else order=(low default); fi
  for profile in "${order[@]}"; do
    run "turns-$profile-$i" "turns:$turn_seconds" app "$profile"
  done
done
python3 -I "$here/summarize.py" "$out"
