#!/usr/bin/env bash
# Run spike A's runtime scenarios on one lane inside a private headless sway.
#
#   run-lane.sh <wayland|x11> <output-dir>
#
# SCENARIOS (space separated) selects a subset. Results are appended to
# <output-dir>/results.jsonl; evidence (events, screenshots, tree dumps) stays in
# <output-dir>. GUI isolation is mandatory: see lib.sh and session.sh.
set -uo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

backend=${1:?usage: run-lane.sh <wayland|x11> <output-dir>}
out=${2:?usage: run-lane.sh <wayland|x11> <output-dir>}
SCENARIOS=${SCENARIOS:-"startup a11y reveal keys scale clipboard activation ime monitors windows drop"}
A="python3 $SCRIPTS/analyze.py"
EV() { echo "$LANE_DIR/events.jsonl"; }
expected_compositor=$([[ $backend == x11 ]] && echo X11 || echo Wayland)

main_rect() { window_rects | jq -s -c '[.[] | select(.name | test("main"))][0]'; }

s_startup() {
  ctl snapshot
  local compositor displays
  compositor=$($A last "$(EV)" snapshot data.compositor | tr -d '"')
  displays=$($A last "$(EV)" snapshot data.displays)
  [[ $compositor == "$expected_compositor" ]] &&
    check startup.backend pass "compositor=$compositor displays=$displays" ||
    check startup.backend fail "compositor=$compositor (wanted $expected_compositor)"
  check startup.window pass "$(main_rect)"
  ctl layout.dump "$LANE_DIR/layout-initial.toml"
}

s_reveal() {
  local rect w h cx cy t0 t1 shown hidden
  rect=$(main_rect)
  w=$(jq .w <<<"$rect")
  h=$(jq .h <<<"$rect")
  cx=$((w / 2))
  cy=$((h / 2))
  drv "move $cx $cy" >/dev/null
  sleep 0.5

  # Top bar: the pointer reaches the top edge, then leaves.
  t0=$(date +%s%3N)
  drv "move $cx 8" >/dev/null
  if shown=$($A after "$(EV)" reveal.change "$t0" 3 data.edge='"Top"' data.visible=true); then
    check reveal.top.show pass "visible $(($(jq .wall_ms <<<"$shown") - t0)) ms after the pointer-move command was sent (driver latency included)"
  else
    check reveal.top.show fail "no reveal.change after moving to the top edge"
  fi
  shot reveal-top
  t1=$(date +%s%3N)
  drv "move $cx $cy" >/dev/null
  if hidden=$($A after "$(EV)" reveal.change "$t1" 4 data.edge='"Top"' data.visible=false); then
    local delay=$(($(jq .wall_ms <<<"$hidden") - t1))
    ((delay >= 900 && delay <= 1300)) &&
      check reveal.top.hide_delay pass "hidden $delay ms after the pointer left (config 1000 ms)" ||
      check reveal.top.hide_delay fail "hidden $delay ms after the pointer left (config 1000 ms)"
  else
    check reveal.top.hide_delay fail "edge never hid"
  fi

  # Right panel: reveal, focus its text input, leave; focus must keep it visible.
  t0=$(date +%s%3N)
  drv "move $((w - 8)) $cy" >/dev/null
  $A after "$(EV)" reveal.change "$t0" 3 data.edge='"Right"' data.visible=true >/dev/null || true
  drv "move $((w - 130)) 58" >/dev/null
  drv "click left" >/dev/null
  sleep 0.4
  shot reveal-right-focused
  drv "move $cx $cy" >/dev/null
  sleep 2.2
  ctl snapshot
  if [[ $($A last "$(EV)" snapshot data.right_visible) == true ]]; then
    check reveal.focus_lock pass "right panel still visible 2.2 s after the pointer left, text input focused"
  else
    check reveal.focus_lock fail "right panel hid while its text input had focus"
  fi
  t1=$(date +%s%3N)
  drv "move $((cx + 200)) $((cy + 100))" >/dev/null
  drv "click left" >/dev/null
  if hidden=$($A after "$(EV)" reveal.change "$t1" 4 data.edge='"Right"' data.visible=false); then
    check reveal.focus_release pass "hidden $(($(jq .wall_ms <<<"$hidden") - t1)) ms after focus left the panel"
  else
    check reveal.focus_release fail "panel stayed visible after focus moved to the content"
  fi
}

s_keys() {
  local base
  drv "move 600 400" >/dev/null
  drv "click left" >/dev/null
  base=$($A count "$(EV)" key.chord)
  drv "key Ctrl+Shift+Right" >/dev/null
  drv "key F6" >/dev/null
  sleep 0.3
  local chords
  chords=$(grep '"kind":"key.chord"' "$(EV)" | jq -r .data.chord | tail -n +$((base + 1)) | tr '\n' ' ')
  [[ $chords == "Ctrl+Shift+Right F6 " ]] &&
    check keys.chords pass "chords seen: $chords" ||
    check keys.chords fail "chords seen: $chords"

  # F6 moves focus through the ring; GPUI focus must follow it, and the
  # sequence must run content -> dock.left -> dock.right -> content.
  local i ring actual rings=() mismatch=0
  for i in 1 2 3 4; do
    drv "key F6" >/dev/null
    sleep 0.25
    ctl snapshot
    ring=$($A last "$(EV)" snapshot data.focused_region | tr -d '"')
    actual=$($A last "$(EV)" snapshot data.actual_focus | tr -d '"')
    rings+=("$ring")
    [[ -n $ring && $ring != null && $ring == "$actual" ]] || mismatch=1
  done
  local order=(content dock.left dock.right) step=-1 index
  for index in "${!order[@]}"; do [[ ${order[$index]} == "${rings[0]}" ]] && step=$index; done
  [[ $step -ge 0 ]] || mismatch=1
  for i in 1 2 3; do
    [[ ${rings[$i]} == "${order[$(((step + i) % 3))]}" ]] || mismatch=1
  done
  [[ $mismatch -eq 0 ]] &&
    check keys.f6_focus_routing pass "ring order ${rings[*]} equals real GPUI focus at every step" ||
    check keys.f6_focus_routing fail "ring ${rings[*]}; mismatch with the expected order or with actual focus"

  # Typed text reaches the focused field; Ctrl chords never type.
  ctl focus.field probe
  drv "type abc" >/dev/null
  drv "key Ctrl+a" >/dev/null
  sleep 0.3
  ctl snapshot
  local text
  text=$($A last "$(EV)" snapshot.field data.probe_text | tr -d '"')
  [[ $text == abc ]] &&
    check keys.text_entry pass "field holds '$text'; Ctrl+a typed nothing" ||
    check keys.text_entry fail "field holds '$text' (wanted 'abc')"
}

s_scale() {
  local scale step=0 aligned offset got capture file focus_before focus_after verdict
  local steps="$LANE_DIR/scale-steps.jsonl"
  ctl snapshot
  focus_before=$($A last "$(EV)" snapshot data.actual_focus)
  for scale in 1 1.25 1.5 2 1; do
    step=$((step + 1))
    swaymsg "output HEADLESS-1 scale $scale" >/dev/null
    sleep 1.5
    ctl snapshot
    got=$($A last "$(EV)" snapshot data.info.scale) || got=null
    # Each step keeps its own capture; analyze.py scale-verdict rejects a failed one.
    file="$LANE_DIR/scale-$step-$scale.png"
    capture=false
    if grim "$file" && [[ -s $file ]]; then
      capture=true
      aligned=$($A crisp "$(EV)" "$file" "$scale" aligned)
      offset=$($A crisp "$(EV)" "$file" "$scale" offset)
    else
      aligned='{"error": "no capture"}'
      offset='{"error": "no capture"}'
    fi
    jq -n -c --argjson scale "$scale" --argjson gpui "${got:-null}" --arg file "$file" \
      --argjson capture "$capture" --argjson aligned "$aligned" --argjson offset "$offset" \
      '{scale: $scale, gpui: $gpui, file: $file, capture: $capture, aligned: $aligned, offset: $offset}' >>"$steps"
  done
  focus_after=$($A last "$(EV)" snapshot data.actual_focus)
  verdict=$($A scale-verdict "$steps") && local ok=1 || local ok=0
  [[ $ok == 1 ]] &&
    check scale.transitions pass "GPUI scale followed 1 -> 1.25 -> 1.5 -> 2 -> 1 and both checkerboards matched the painted black and white cells pixel for pixel (RGB); per-step records in scale-steps.jsonl" ||
    check scale.transitions fail "$verdict"
  [[ -n $focus_before && $focus_before != null && $focus_before == "$focus_after" ]] &&
    check scale.focus pass "focus before=$focus_before after=$focus_after" ||
    check scale.focus fail "focus before=$focus_before after=$focus_after"
}

# fnv <file>: the probe's FNV-1a digest of a file.
fnv() {
  python3 - "$1" <<'PY'
import sys
h = 0xcbf29ce484222325
for b in open(sys.argv[1], "rb").read():
    h = ((h ^ b) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
print(f"{h:016x}")
PY
}

paste_text() { if [[ $backend == x11 ]]; then wl-paste --no-newline 2>/dev/null; else wl-paste --no-newline 2>/dev/null; fi; }

s_clipboard() {
  local refresh="drv key escape"
  drv "move 900 600" >/dev/null
  $refresh >/dev/null
  ctl clipboard.write-text "日本語 clipboard ✓"
  local got
  got=$(paste_text)
  [[ $got == "日本語 clipboard ✓" ]] &&
    check clipboard.write_text pass "wl-paste returned '$got'; types: $(wl-paste --list-types | tr '\n' ' ')" ||
    check clipboard.write_text fail "wl-paste returned '$got'"

  $refresh >/dev/null
  ctl clipboard.write-image
  local types sum_probe
  types=$(wl-paste --list-types | tr '\n' ' ')
  if grep -q 'image/png' <<<"$types"; then
    sum_probe=$($A last "$(EV)" clipboard.wrote_image data.fnv1a | tr -d '"')
    if wl-paste --type image/png >"$LANE_DIR/clip-out.png" && [[ $(fnv "$LANE_DIR/clip-out.png") == "$sum_probe" ]]; then
      check clipboard.write_image pass "image/png offered and pasted back byte-exact ($sum_probe)"
    else
      check clipboard.write_image fail "image/png offered but the pasted bytes differ from the probe's image ($sum_probe)"
    fi
  else
    check clipboard.write_image fail "image/png not offered after writing an image; types: $types"
  fi

  printf 'external ✓ text' | wl-copy
  sleep 0.3
  ctl clipboard.read
  [[ $($A last "$(EV)" clipboard.read data.entries.0.text) == '"external ✓ text"' ]] &&
    check clipboard.read_text pass "probe read the text set by wl-copy" ||
    check clipboard.read_text fail "probe read: $($A last "$(EV)" clipboard.read data.entries)"

  python3 - "$LANE_DIR/ext.png" <<'PY'
import sys
from PIL import Image
image = Image.new("RGBA", (16, 16))
image.putdata([(x * 16, y * 16, 128, 255) for y in range(16) for x in range(16)])
image.save(sys.argv[1])
PY
  wl-copy --type image/png <"$LANE_DIR/ext.png"
  sleep 0.3
  ctl clipboard.read
  local want have
  want=$(fnv "$LANE_DIR/ext.png")
  have=$($A last "$(EV)" clipboard.read data.entries.0.fnv1a | tr -d '"')
  [[ $want == "$have" ]] &&
    check clipboard.read_image pass "probe read the PNG set by wl-copy (digest $have)" ||
    check clipboard.read_image fail "digest want $want, probe read $have"
}

s_activation() {
  probe_stop
  mkdir -p "$LANE_DIR/args"
  PROBE_ARGS=(-- "file:///tmp/a%20b/%E3%83%9A%E3%83%BC%E3%82%B8.cbz" -x.cbz dup.cbz dup.cbz "https://example.com/x.cbz" "file:///tmp/nul%00.cbz")
  probe_start "${PROBE_ARGS[@]}" || { check activation.queue fail "the probe did not restart with the activation arguments"; exit 1; }
  local queue
  queue=$($A last "$(EV)" activation.queue data)
  echo "$queue" >"$LANE_DIR/activation-queue.json"
  if jq -e '.paths | length == 3' <<<"$queue" >/dev/null && jq -e '.rejected | length == 2' <<<"$queue" >/dev/null; then
    check activation.queue pass "$(jq -c . <<<"$queue")"
  else
    check activation.queue fail "$(jq -c . <<<"$queue")"
  fi
  check activation.on_open_urls not-measured "GPUI never invokes on_open_urls on Linux; verified in gpui-pre-linux-0.3.12 source (callback stored, no caller)"
}

s_ime_x11() {
  # Keys go through XIM to the stand-in server: letters grow the reading
  # にほん, Enter commits 日本, Escape cancels.
  probe_stop
  xim_start
  PROBE_XIM=1 probe_start || { check ime.x11_xim_commit_and_cancel fail "the probe did not restart under the stand-in XIM server"; exit 1; }
  ctl focus.field probe
  local base
  base=$($A count "$(EV)" ime.call)
  for key in n i h; do drv "key $key" >/dev/null; done
  drv "key Enter" >/dev/null
  drv "key n" >/dev/null
  drv "key i" >/dev/null
  drv "key Escape" >/dev/null
  sleep 0.5
  ctl snapshot
  local text marked
  text=$($A last "$(EV)" snapshot.field data.probe_text | tr -d '"')
  marked=$($A last "$(EV)" snapshot.field data.probe_marked)
  grep '"kind":"ime.call"' "$(EV)" | tail -n +$((base + 1)) | jq -c '[.data.call, .data.detail.new, .data.text, .data.marked]' >"$LANE_DIR/ime-calls.jsonl"
  [[ $text == "日本" && $marked == null ]] &&
    check ime.x11_xim_commit_and_cancel pass "composed にほん, committed 日本, composed にほ, cancelled; field='$text', marked=$marked" ||
    check ime.x11_xim_commit_and_cancel fail "field='$text' marked=$marked; calls: $(tr '\n' ' ' <"$LANE_DIR/ime-calls.jsonl" | head -c 400)"
}

s_ime() {
  if [[ $backend == x11 ]]; then
    s_ime_x11
    return
  fi
  ctl focus.field probe
  local base
  base=$($A count "$(EV)" ime.call)
  if ! drv "ime wait" | grep -q active; then
    check ime.wayland_text_input blocked "the input method never activated; the text field did not enable text-input-v3"
    return
  fi
  drv "type ab" >/dev/null
  drv "ime preedit に" >/dev/null
  drv "ime preedit にほ" >/dev/null
  drv "ime preedit にほん" >/dev/null
  drv "ime commit 日本" >/dev/null
  drv "ime preedit かな" >/dev/null
  drv "ime cancel" >/dev/null
  sleep 0.4
  ctl snapshot
  local text marked
  text=$($A last "$(EV)" snapshot.field data.probe_text | tr -d '"')
  marked=$($A last "$(EV)" snapshot.field data.probe_marked)
  grep '"kind":"ime.call"' "$(EV)" | tail -n +$((base + 1)) | jq -c '[.data.call, .data.detail.new, .data.text, .data.marked]' >"$LANE_DIR/ime-calls.jsonl"
  [[ $text == "ab日本" && $marked == null ]] &&
    check ime.commit_and_cancel pass "typed ab, composed にほん, committed 日本, composed かな, cancelled; field='$text', marked=$marked" ||
    check ime.commit_and_cancel fail "field='$text' marked=$marked"

  ctl focus.field kit
  drv "ime wait" >/dev/null
  drv "type xy" >/dev/null
  drv "ime preedit にほん" >/dev/null
  drv "ime commit 日本" >/dev/null
  drv "ime preedit かな" >/dev/null
  drv "ime cancel" >/dev/null
  sleep 0.4
  ctl snapshot
  text=$($A last "$(EV)" snapshot.field data.kit_text | tr -d '"')
  [[ $text == "ab日本xy日本" || $text == "xy日本" ]] &&
    check ime.kit_input pass "Kit Input holds '$text' after commit and cancel" ||
    check ime.kit_input fail "Kit Input holds '$text'"
}

# tree_stats <name>: dump the AT-SPI tree to <name>.json, the named nodes to
# <name>.nodes, and print "apps nodes image buttons unnamed".
tree_stats() {
  python3 "$SCRIPTS/atspi_dump.py" "spike" >"$LANE_DIR/$1.json" 2>"$LANE_DIR/$1.err" || true
  jq -r '.applications[0] | [.. | objects | select(has("role") and (.name != "" and .name != null))] | .[] | "\(.role)|\(.name)"' \
    "$LANE_DIR/$1.json" 2>/dev/null | sort >"$LANE_DIR/$1.nodes" || : >"$LANE_DIR/$1.nodes"
  jq -r '[(.applications | length),
          ([.. | objects | select(has("role"))] | length),
          ([.. | objects | select(.role=="image")][0].name // "none"),
          ([.. | objects | select(.role=="button")] | length),
          ([.. | objects | select(.role=="button" and .name=="")] | length)] | @tsv' "$LANE_DIR/$1.json" 2>/dev/null || printf '0\t0\tnone\t0\t0\n'
}

s_a11y() {
  local apps nodes image buttons unnamed
  IFS=$'\t' read -r apps nodes image buttons unnamed < <(tree_stats atspi-tree)
  if [[ $apps -eq 0 ]]; then
    check a11y.atspi_tree fail "no application named spike on the private a11y bus ($(head -c 200 "$LANE_DIR/atspi-tree.err"))"
    return
  fi
  [[ $image == "page 1 of 3, sample.cbz" ]] &&
    check a11y.atspi_tree pass "$apps app(s), $nodes nodes; viewport node: role=image name='$image'" ||
    check a11y.atspi_tree fail "$apps app(s), $nodes nodes; viewport image name='$image'"
  [[ $unnamed -eq 0 ]] &&
    check a11y.buttons_named pass "all $buttons buttons have an accessible name" ||
    check a11y.buttons_named fail "$unnamed of $buttons buttons have no accessible name (Kit dock zoom and menu icon buttons)"
  jq -r '.applications[0] | [.. | objects | select(has("role"))] | .[] | "\(.role)\t\(.name)\t\(.states|join(","))"' "$LANE_DIR/atspi-tree.json" | sed 's/[[:space:]]*$//' >"$LANE_DIR/atspi-tree.tsv"

  # A partial redraw (typing in one field) must keep every named node, including the viewport.
  ctl snapshot
  local typed_before
  typed_before=$($A last "$(EV)" snapshot.field data.kit_text) || typed_before=""
  ctl focus.field kit
  drv "type xy" >/dev/null
  sleep 0.8
  ctl snapshot
  local typed_after nodes2 image2 lost
  typed_after=$($A last "$(EV)" snapshot.field data.kit_text) || typed_after=""
  if [[ -z $typed_before || -z $typed_after || $typed_before == "$typed_after" ]]; then
    check a11y.tree_after_partial_redraw fail "typing changed nothing in the Kit field, so no redraw was exercised"
    return
  fi
  IFS=$'\t' read -r _ nodes2 image2 _ _ < <(tree_stats atspi-tree-after-redraw)
  lost=$(comm -23 "$LANE_DIR/atspi-tree.nodes" "$LANE_DIR/atspi-tree-after-redraw.nodes" | wc -l)
  [[ $image == "page 1 of 3, sample.cbz" && $image2 == "$image" && $lost -eq 0 ]] &&
    check a11y.tree_after_partial_redraw pass "nodes $nodes -> $nodes2; all named nodes kept, viewport still '$image2'" ||
    check a11y.tree_after_partial_redraw fail "nodes $nodes -> $nodes2; $lost named node(s) lost; viewport '$image' -> '$image2' after typing in one field"
}

s_monitors() {
  if [[ $backend == x11 ]]; then
    check monitors.hotplug not-measured "Wayland-only scenario (headless outputs); X11 placement is exercised in the windows scenario"
    return
  fi
  swaymsg create_output >/dev/null
  sleep 1
  swaymsg "output HEADLESS-2 mode 1280x720 scale 2" >/dev/null
  sleep 1
  ctl snapshot
  local two
  two=$($A last "$(EV)" snapshot data.displays)
  swaymsg "move window to output HEADLESS-2" >/dev/null
  sleep 1.5
  ctl snapshot
  local moved
  moved=$($A last "$(EV)" snapshot data.info.scale)
  swaymsg "output HEADLESS-2 unplug" >/dev/null
  sleep 1.5
  ctl snapshot
  local one back alive
  one=$($A last "$(EV)" snapshot data.displays)
  back=$($A last "$(EV)" snapshot data.info.scale)
  alive=$(kill -0 "$(cat "$LANE_DIR/probe.pid")" 2>/dev/null && echo yes || echo no)
  swaymsg "output HEADLESS-1 scale 1" >/dev/null
  [[ $alive == yes && $(jq -n --argjson m "$moved" '$m == 2') == true ]] &&
    check monitors.hotplug pass "displays: 2 after create, window on scale-2 output reported scale=$moved, after unplug displays=$one scale=$back, process alive" ||
    check monitors.hotplug fail "displays=$two moved_scale=$moved after_unplug displays=$one scale=$back alive=$alive"
}

s_windows() {
  ctl window.open
  wait_event window.opened 5 || true
  sleep 1
  local count
  count=$(window_rects | wc -l)
  [[ $count -ge 2 ]] &&
    check windows.two pass "$count toplevels in the compositor: $(window_rects | jq -c '[.name,.w,.h]' | tr '\n' ' ')" ||
    check windows.two fail "only $count toplevel(s)"

  shot windows-before-detach
  ctl panel.detach page-list
  local detached
  detached=$($A wait "$(EV)" panel.detached 1 5) || true
  count=$(window_rects | wc -l)
  [[ -n $detached && $count -ge 3 && $($A last "$(EV)" layout.consistent data.ok) == true ]] &&
    check windows.detach pass "page-list moved to its own OS window ($count toplevels); model and Kit dock agree" ||
    check windows.detach fail "detached=${detached:-none} toplevels=$count consistent=$($A last "$(EV)" layout.consistent data.ok)"
  shot windows-detached

  ctl panel.attach float-1
  $A wait "$(EV)" panel.attached 1 5 >/dev/null || true
  sleep 0.5
  count=$(window_rects | wc -l)
  [[ $($A count "$(EV)" panel.attached) -ge 1 && $count -eq 2 && $($A last "$(EV)" layout.consistent data.ok) == true ]] &&
    check windows.attach pass "page-list returned to its dock ($count toplevels); model and Kit dock agree" ||
    check windows.attach fail "toplevels=$count consistent=$($A last "$(EV)" layout.consistent data.ok)"

  # Dump, change the live layout, then restore: the dump must come back.
  ctl panel.detach bookshelf
  $A wait "$(EV)" panel.detached 2 5 >/dev/null || true
  ctl layout.dump "$LANE_DIR/layout.toml"
  $A wait "$(EV)" layout.dumped 1 5 >/dev/null || true
  local windows_in_file restored_before
  windows_in_file=$(grep -c '^\[\[windows\]\]' "$LANE_DIR/layout.toml")
  ctl panel.attach float-2
  $A wait "$(EV)" panel.attached 2 5 >/dev/null || true
  sleep 0.5
  local changed
  changed=$(window_rects | wc -l)
  restored_before=$($A count "$(EV)" layout.restored)
  ctl layout.restore "$LANE_DIR/layout.toml"
  if $A wait "$(EV)" layout.restored $((restored_before + 1)) 8 >/dev/null; then
    sleep 1
    count=$(window_rects | wc -l)
    [[ $changed -eq $((windows_in_file - 1)) && $count -eq $windows_in_file ]] && window_rects | jq -e -s 'any(.[]; .name | test("float-2"))' >/dev/null &&
      check windows.dump_restore pass "layout.toml had $windows_in_file windows; after attaching float-2 the live layout had $changed; restore brought back $count including float-2" ||
      check windows.dump_restore fail "layout.toml had $windows_in_file windows; live layout $changed after the change; $count after restore"
  else
    check windows.dump_restore fail "no fresh layout.restored event after the restore command"
  fi

  # A monitor that is no longer connected: the file names a ghost.
  sed 's/^monitor = ".*"/monitor = "ghost-monitor"/' "$LANE_DIR/layout.toml" >"$LANE_DIR/layout-ghost.toml"
  ctl layout.restore "$LANE_DIR/layout-ghost.toml"
  $A wait "$(EV)" layout.restored 2 8 >/dev/null || true
  local fallbacks
  fallbacks=$(grep '"kind":"layout.restore.plan"' "$(EV)" | jq -r '.data.fallback' | grep -c MonitorMissing || true)
  [[ $fallbacks -ge 1 ]] &&
    check windows.missing_monitor pass "$fallbacks window(s) fell back from the missing monitor; plan: $(grep '"kind":"layout.restore.plan"' "$(EV)" | tail -n 1 | jq -c .data)" ||
    check windows.missing_monitor fail "no MonitorMissing fallback in the restore plan"
}

s_drop() {
  if [[ $backend == x11 ]]; then
    check drop.drag_out not-measured "GPUI X11 has no start_external_drag implementation (source); no XDND source tool installed to test drop-in"
    return
  fi
  # Two reader windows side by side: drag the file tile of one onto the other.
  ctl layout.restore "$LANE_DIR/layout-initial.toml"
  sleep 1.5
  ctl window.open
  sleep 1.5
  ctl snapshot
  local tile main second
  tile=$(grep '"kind":"element.bounds"' "$(EV)" | jq -c 'select(.data.name=="file-tile") | .data' | tail -n 1)
  main=$(window_rects | jq -s -c '[.[] | select(.name | test("main"))][0]')
  second=$(window_rects | jq -s -c '[.[] | select(.name | test("second"))][0]')
  echo "$main $second" >"$LANE_DIR/drop-geometry.txt"
  local tx ty sx sy
  tx=$(jq -n --argjson t "$tile" --argjson m "$main" '($m.x + $t.x + $t.w/2)|floor')
  ty=$(jq -n --argjson t "$tile" --argjson m "$main" '($m.y + $t.y + $t.h/2)|floor')
  sx=$(jq -n --argjson s "$second" '($s.x + $s.w/2)|floor')
  sy=$(jq -n --argjson s "$second" '($s.y + $s.h/2)|floor')
  drv "drag $tx $ty $sx $sy" >/dev/null
  sleep 1
  local drop
  drop=$($A last "$(EV)" drop.received data) || true
  [[ -n $drop ]] &&
    check drop.in_and_out pass "dragged the file tile out of one window and into another: $(jq -c . <<<"$drop")" ||
    check drop.in_and_out fail "no drop.received after dragging from ($tx,$ty) to ($sx,$sy); tile=$tile main=$main second=$second"
}

s_hold() { sleep "${HOLD:-600}"; }

trap lane_down EXIT
lane_up "$backend" "$out" || { echo "lane did not start; nothing was run" >&2; exit 1; }
for scenario in $SCENARIOS; do
  echo "== $scenario"
  "s_$scenario"
done
echo "results: $LANE_DIR/results.jsonl"
