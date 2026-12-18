#!/usr/bin/env bash
# Release smoke for the signed Linux tarball: package the built programs,
# verify the signatures and checksums with xtask and again with gpg,
# sha256sum and tar, install into a clean prefix, then run the installed
# reader on a private headless sway (native Wayland at a fractional scale,
# then Xwayland at a fixed scale) and hand a second launch to it.
#
# The signing key is a throwaway one made here: the smoke proves the chain
# from build to installed reader, not the project's release identity.
#
# Usage, from the repository root after a release build:
#   scripts/check-linux-release.sh target/release <empty output directory>
set -euo pipefail

bin=$(realpath "${1:?directory holding lt-app, lt-archive-worker, lt-svg-worker and lt-wasm-worker}")
out=$(realpath -m "${2:?output directory}")
mkdir -p "$out"
if [[ -n $(ls -A "$out") ]]; then
    echo "$out is not empty" >&2
    exit 1
fi
id=io.github.poipoi300.Leafturn
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -r '.packages[] | select(.name == "lt-app") | .version')
tarball=leafturn-$version-x86_64-linux.tar.gz
runtime=$(mktemp -d /dev/shm/lt-release.XXXXXXXX)
chmod 700 "$runtime"
sway_pid= app_pid=
cleanup() {
    for pid in "$app_pid" "$sway_pid"; do
        if [[ -n $pid ]]; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    gpgconf --homedir "$runtime/gnupg" --kill all 2>/dev/null || true
    rm -rf "$runtime"
}
trap cleanup EXIT
step() { printf '\n== %s\n' "$*"; }

step "Sign with a throwaway key"
mkdir -m 700 "$runtime/gnupg"
gpg=(gpg --homedir "$runtime/gnupg" --batch --no-tty)
"${gpg[@]}" --passphrase '' --quick-gen-key 'Leafturn release smoke <smoke@invalid>' ed25519 sign never 2> /dev/null
fingerprint=$("${gpg[@]}" --with-colons --list-secret-keys | awk -F: '/^fpr/ { print $10; exit }')
echo "key $fingerprint"
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
cargo run -q --locked -p xtask -- linux-package --bin-dir "$bin" --out "$out/release" \
    --gpg-home "$runtime/gnupg" --key "$fingerprint"

step "Verify and install with xtask"
cargo run -q --locked -p xtask -- linux-verify "$out/release" --gpg-home "$runtime/gnupg" \
    --fingerprint "$fingerprint" --install "$out/xtask-prefix"

step "Verify and install with gpg, sha256sum and tar"
# Accepts exactly one good, valid signature whose primary key is the
# expected one, and nothing revoked, expired or erroneous, as xtask does.
check_signature() {
    local signed=$1 status valid primary
    status=$("${gpg[@]}" --status-fd 1 --verify -- "$signed.asc" "$signed" 2> /dev/null) ||
        { echo "gpg refused the signature on $signed" >&2; return 1; }
    if grep -Eq '^\[GNUPG:\] (REVKEYSIG|KEYREVOKED|EXPKEYSIG|KEYEXPIRED|EXPSIG|SIGEXPIRED|BADSIG|ERRSIG|NODATA|UNEXPECTED)( |$)' <<< "$status"; then
        echo "gpg reported a revoked, expired or bad signature on $signed" >&2
        return 1
    fi
    if (($(grep -c '^\[GNUPG:\] NEWSIG' <<< "$status") != 1 || $(grep -c '^\[GNUPG:\] GOODSIG ' <<< "$status") != 1)); then
        echo "$signed does not carry exactly one good signature" >&2
        return 1
    fi
    valid=$(grep '^\[GNUPG:\] VALIDSIG ' <<< "$status" || true)
    primary=$(awk 'NF >= 12 { print $12 }' <<< "$valid")
    if [[ $(wc -l <<< "$valid") != 1 || $primary != "$fingerprint" ]]; then
        echo "$signed is not validly signed by primary key $fingerprint" >&2
        return 1
    fi
    echo "good signature on $signed by $primary"
}
(
    cd "$out/release"
    for signed in SHA256SUMS "$tarball"; do
        check_signature "$signed"
    done
    sha256sum --check --strict SHA256SUMS
)
prefix=$out/prefix
mkdir "$prefix"
tar -xzf "$out/release/$tarball" --strip-components=1 -C "$prefix"
diff -r "$prefix" "$out/xtask-prefix"
(cd "$prefix" && find . -type f -printf '%m %p\n' | sort)
while read -r mode path; do
    actual=$(stat -c %a "$prefix/$path")
    [[ $actual == "$mode" ]] || { echo "$path has mode $actual, not $mode" >&2; exit 1; }
done <<MODES
755 bin/lt-app
755 bin/lt-archive-worker
755 bin/lt-svg-worker
755 bin/lt-wasm-worker
644 share/applications/$id.desktop
644 share/metainfo/$id.metainfo.xml
644 share/icons/hicolor/scalable/apps/$id.svg
644 share/licenses/$id/NOTICE
644 share/licenses/$id/LICENSE-MIT
644 share/licenses/$id/LICENSE-APACHE
644 share/licenses/$id/THIRD-PARTY-NOTICES.txt
MODES
for notice in NOTICE LICENSE-MIT LICENSE-APACHE; do
    cmp "$notice" "$prefix/share/licenses/$id/$notice"
done
desktop-file-validate "$prefix/share/applications/$id.desktop"
appstreamcli validate --no-net "$prefix/share/metainfo/$id.metainfo.xml"
programs=(lt-app lt-archive-worker lt-svg-worker lt-wasm-worker)
ldd "${programs[@]/#/$prefix/bin/}" | tee "$out/ldd.txt"
if grep -q 'not found' "$out/ldd.txt"; then
    echo "a shared library is missing" >&2
    exit 1
fi
objdump -T "${programs[@]/#/$prefix/bin/}" |
    grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1 | tee "$out/glibc-floor.txt"
# The installed Wasm worker runs and refuses a launch it was not built for.
# The reader starts it only in a capped systemd user scope or under an
# address-space limit.
status=0
refusal=$("$prefix/bin/lt-wasm-worker" 1 2 2>&1 < /dev/null) || status=$?
if [[ $status != 1 || $refusal != "Wasm worker: expected guest and worker limits and five deadlines" ]]; then
    echo "the installed lt-wasm-worker answered $status: $refusal" >&2
    exit 1
fi
echo "lt-wasm-worker refuses a malformed launch"

step "Start a private headless sway with Xwayland"
books=$out/books
folder_title="folder — 1/12 — "
cbz_title="pages.cbz — 1/12 — "
mkdir -p "$books/folder"
cp fixtures/baseline-stills/pages.cbz "$books/pages.cbz"
python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' \
    "$books/pages.cbz" "$books/folder"
mkdir -m 700 "$runtime/home"
# Start with the disposable profile's import wizard dismissed. The X11
# first_run_dismissal_opens_the_book_and_is_remembered test drives the wizard.
mkdir -p "$runtime/data/leafturn"
: > "$runtime/data/leafturn/neeview-import-skipped"
cat > "$runtime/sway.conf" <<'CONF'
xwayland force
default_border none
swaybg_command -
output HEADLESS-1 mode 2560x1440 scale 1.5
for_window [app_id=".*"] floating enable
for_window [class=".*"] floating enable
CONF
unset WAYLAND_DISPLAY WAYLAND_SOCKET DISPLAY NIRI_SOCKET SWAYSOCK I3SOCK DBUS_SESSION_BUS_ADDRESS XAUTHORITY
export XDG_RUNTIME_DIR=$runtime
allow=(PATH="$PATH" HOME="$runtime/home" LANG=C.UTF-8 XDG_RUNTIME_DIR="$runtime"
    XDG_DATA_HOME="$runtime/data" PULSE_SERVER="unix:$runtime/no-pulse"
    PIPEWIRE_REMOTE="$runtime/no-pipewire" ALSA_CONFIG_PATH=/dev/null)
for variable in WLR_RENDER_DRM_DEVICE VK_DRIVER_FILES ZED_DEVICE_ID; do
    if [[ -v $variable ]]; then allow+=("$variable=${!variable}"); fi
done
ulimit -f 1048576
env -i "${allow[@]}" WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_LIBINPUT_NO_DEVICES=1 \
    sway -c "$runtime/sway.conf" > "$out/sway.log" 2>&1 &
sway_pid=$!
shopt -s nullglob
for ((attempt=0; attempt<200; ++attempt)); do
    wayland=("$runtime"/wayland-*[0-9])
    ipc=("$runtime"/sway-ipc.*.sock)
    if ((${#wayland[@]} == 1 && ${#ipc[@]} == 1)) && [[ -S ${wayland[0]} && -S ${ipc[0]} ]]; then
        break
    fi
    sleep 0.05
done
if ((${#wayland[@]} != 1 || ${#ipc[@]} != 1)) || [[ ! -S ${wayland[0]} || ! -S ${ipc[0]} ]]; then
    echo "sway never opened its Wayland and IPC sockets; its log:" >&2
    cat "$out/sway.log" >&2
    exit 1
fi
export WAYLAND_DISPLAY=${wayland[0]##*/}
export SWAYSOCK=${ipc[0]}
for ((attempt=0; attempt<200; ++attempt)); do
    swaymsg -q exec "printenv DISPLAY > '$runtime/display'"
    sleep 0.1
    if [[ -s $runtime/display ]]; then break; fi
done
x_display=$(cat "$runtime/display")
echo "wayland $WAYLAND_DISPLAY, xwayland $x_display, sway $(sway --version)"

# X11 display numbers are shared across sessions. Verify the server that
# answers this display belongs to the private runtime before launching a client.
private_xwayland() {
    local command program display
    for command in /proc/[0-9]*/cmdline; do
        if { IFS= read -r -d '' program && IFS= read -r -d '' display; } 2>/dev/null < "$command" &&
            [[ ${program##*/} == Xwayland && $display == "$x_display" ]] &&
            grep -zFxq -- "XDG_RUNTIME_DIR=$runtime" "${command%/cmdline}/environ" 2>/dev/null; then
            return 0
        fi
    done
    return 1
}

# The reader's windows, as `<shell> <app_id or class> <width>x<height> <title>`.
windows() {
    swaymsg -rt get_tree | jq -r --arg id "$id" '.. | objects
        | select(.app_id? == $id or .window_properties?.class? == $id)
        | "\(.shell) \(.app_id // .window_properties.class) \(.window_rect.width)x\(.window_rect.height) \(.name)"'
}
# Waits for exactly `count` reader windows, one of them titled with `title`.
wait_windows() {
    local count=$1 title=$2 listed
    for ((attempt=0; attempt<200; ++attempt)); do
        listed=$(windows)
        if [[ -n $listed ]] && (($(wc -l <<< "$listed") == count)) && grep -Fq -- "$title" <<< "$listed"; then
            printf '%s\n' "$listed"
            return 0
        fi
        sleep 0.05
    done
    printf 'expected %s windows, one titled %s; have:\n%s\n' "$count" "$title" "$listed" >&2
    return 1
}
launch_primary() {
    local name=$1
    shift
    env -i "${allow[@]}" "$@" "$prefix/bin/lt-app" "$books/folder" > "$out/$name.log" 2>&1 &
    app_pid=$!
    for ((attempt=0; attempt<100; ++attempt)); do
        if [[ $(readlink "/proc/$app_pid/exe") == "$prefix/bin/lt-app" ]]; then break; fi
        sleep 0.02
    done
    tr '\0' '\n' < "/proc/$app_pid/environ" > "$out/$name.environ"
    grep -Fx "HOME=$runtime/home" "$out/$name.environ" > /dev/null
    grep -Fx "XDG_RUNTIME_DIR=$runtime" "$out/$name.environ" > /dev/null
}
# How many processes run the installed reader, matched by executable path.
readers() {
    local count=0 process
    for process in /proc/[0-9]*; do
        if [[ $(readlink "$process/exe" 2> /dev/null) == "$prefix/bin/lt-app" ]]; then
            count=$((count + 1))
        fi
    done
    echo "$count"
}
# A second launch hands its book to the running reader and exits at once.
warm_launch() {
    local name=$1 started status
    shift
    local -a variables=() arguments=()
    while [[ $1 != -- ]]; do variables+=("$1"); shift; done
    shift
    arguments=("$@")
    started=$(date +%s%N)
    status=0
    env -i "${allow[@]}" "${variables[@]}" timeout 10s "$prefix/bin/lt-app" "${arguments[@]}" > "$out/$name.log" 2>&1 || status=$?
    echo "$name: exit $status after $(( ($(date +%s%N) - started) / 1000000 )) ms, $(readers) reader process(es)"
    ((status == 0))
    (($(readers) == 1))
}
stop_primary() {
    kill "$app_pid"
    wait "$app_pid" 2>/dev/null || true
    app_pid=
}

step "Native Wayland at scale 1.5: open a folder, then hand over a CBZ"
launch_primary wayland WAYLAND_DISPLAY="$WAYLAND_DISPLAY" WAYLAND_DEBUG=1
grep -Fx "WAYLAND_DISPLAY=$WAYLAND_DISPLAY" "$out/wayland.environ" > /dev/null
if grep -Eq '^DISPLAY=' "$out/wayland.environ"; then echo "DISPLAY leaked" >&2; exit 1; fi
wait_windows 1 "$folder_title"
# A desktop entry's %U hands over file:// URIs; one book goes to the selected window.
cbz_uri=$(python3 -I -c 'import sys; from pathlib import Path; print(Path(sys.argv[1]).as_uri())' "$books/pages.cbz")
warm_launch wayland-warm WAYLAND_DISPLAY="$WAYLAND_DISPLAY" -- "$cbz_uri"
wait_windows 1 "$cbz_title"
sleep 1
grim -o HEADLESS-1 "$out/wayland.png"
warm_launch wayland-new-window WAYLAND_DISPLAY="$WAYLAND_DISPLAY" -- --new-window "$books/folder"
wait_windows 2 "$folder_title" | tee "$out/wayland-windows.txt"
grep -Fq -- "$cbz_title" "$out/wayland-windows.txt"
echo "fractional scale events (120ths):"
grep -Eo 'wp_fractional_scale_v1#[0-9]+\.preferred_scale\([0-9]+\)' "$out/wayland.log" | sort | uniq -c
grep -Eq 'preferred_scale\(180\)' "$out/wayland.log"
echo "buffers created (width, height):"
grep -Eo 'create_immed\(new id wl_buffer#[0-9]+, [0-9]+, [0-9]+' "$out/wayland.log" |
    awk -F', ' '{ print $2 "x" $3 }' | sort | uniq -c
stop_primary

step "Render an SVG with the installed codec worker"
cat > "$books/page.svg" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" width="96" height="64">
  <rect x="8" y="8" width="80" height="48" fill="#4468cf"/>
</svg>
SVG
env -i "${allow[@]}" WAYLAND_DISPLAY="$WAYLAND_DISPLAY" timeout 25s "$prefix/bin/lt-app" \
    --probe open:8 --probe-out "$out/svg.jsonl" "$books/page.svg" > "$out/svg.log" 2>&1
jq -es 'any(.[]; .summary == true and .open.pages == 1 and .open.full_ms != null)' "$out/svg.jsonl" > /dev/null

step "Xwayland with GPUI_X11_SCALE_FACTOR=1.5 on a scale-1 output: open a folder, then hand over a CBZ"
swaymsg -q output HEADLESS-1 scale 1
if ! private_xwayland; then
    echo "Xwayland $x_display does not belong to $runtime" >&2
    exit 1
fi
launch_primary x11 DISPLAY="$x_display" GPUI_X11_SCALE_FACTOR=1.5
grep -Fx "DISPLAY=$x_display" "$out/x11.environ" > /dev/null
if grep -Eq '^WAYLAND_DISPLAY=' "$out/x11.environ"; then echo "WAYLAND_DISPLAY leaked" >&2; exit 1; fi
wait_windows 1 "$folder_title"
warm_launch x11-warm DISPLAY="$x_display" -- "$books/pages.cbz"
wait_windows 1 "$cbz_title"
sleep 1
grim -o HEADLESS-1 "$out/x11.png"
warm_launch x11-new-window DISPLAY="$x_display" -- --new-window "$books/folder"
wait_windows 2 "$folder_title" | tee "$out/x11-windows.txt"
grep -Fq -- "$cbz_title" "$out/x11-windows.txt"
stop_primary

step "Done"
echo "release, prefix, logs and screenshots are in $out"
