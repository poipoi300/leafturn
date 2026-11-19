# Spike A · Build, windows and input

Status: **Linux runtime measured on Wayland and X11; macOS and Windows are CI builds plus a written
manual plan.** Measured results and assumptions are kept apart below. Evidence files are under
[a-windows-input/evidence/](a-windows-input/evidence/) and screenshots under
[a-windows-input/screenshots/](a-windows-input/screenshots/).

## Question

Does GPUI Kit 0.10.0 (`gpui-pre =0.3.12`) give a NeeView-class app the desktop behaviour it needs:
a repeatable build, several windows, detachable and auto-hiding panels, scale changes, clipboard,
open-files, drop, keyboard focus routing, IME and accessibility, on real window systems?

This informs PLAN §13's go/no-go on the stack before Phase 1, and PLAN §8.2's claim that floating
panels are "a second GPUI window hosting a one-panel dock".

The first-week CBZ/CBR kill test (PLAN §13) is **not part of this report**: this spike's brief did
not include a decoder. Record it in spike B or the Phase 0 kickoff.

## Setup

| Item | Value |
| --- | --- |
| Revision | branch `spike/a-windows-input`, rebased on `origin/main` `ef261a7`; the PR head is the revision measured |
| Kit, GPUI | `gpui-kit =0.10.0`, `gpui-pre 0.3.12` (default `gpui-pre` backend, features Kit enables), AccessKit 0.22 AT-SPI adapter |
| Toolchain | rustc 1.100.0 (2026-11-09), `cargo build --locked --release` |
| OS, kernel | Arch Linux, 7.3.4-zen2-2-zen |
| Compositor | sway 1.12 (headless backend, `gles2` renderer), Xwayland 24.1.15 for the X11 lane |
| CPU, RAM | AMD Ryzen 9 9950X3D, 32 threads, 91 GiB |
| GPU, driver | NVIDIA RTX 5090 (620.70.06) and AMD Radeon 610M (RADV, Mesa 26.2.7) both expose Vulkan; **the adapter wgpu chose was not recorded** |
| Display | one virtual 1920 × 1080 output (`HEADLESS-1`), refresh not recorded; a second output was created for the hot-plug case |
| Input | none from hardware. `scripts/wl_input.py` supplies a virtual keyboard, a virtual pointer and a fake input method over the Wayland wire protocol |
| IME engines | **none installed**: no fcitx5, ibus or Mozc; the Wayland lane uses a synthetic `input-method-v2` client and the X11 lane a stand-in XIM server |
| Screen readers | none: no Orca, NVDA or VoiceOver here |
| Fixture | none (no decode in this spike); the probe draws a 256 × 128 px checkerboard of 4 px cells |
| Command | `bash spikes/a-windows-input/scripts/run-lane.sh <wayland\|x11> <dir>` (all scenarios) |
| Run count | **one recorded run per scenario per lane**; each lane was run several times while developing, so timings below are single samples |
| Cache state | not applicable (no decode, no disk reads of note). App-cold start each lane |

**Isolation.** Every lane runs in a fresh `XDG_RUNTIME_DIR`, a private D-Bus and a private
accessibility bus; `assert_isolated` checks `/proc/<pid>/environ` before any screenshot and appends
the result to `evidence/<lane>/isolation.log`. The input driver refuses to run outside a private
runtime dir.

## Pass criteria

From PLAN §13 row A, split into checks. Thresholds are stated before the data; "lane" is where it
can be measured here.

| # | Criterion | Threshold | Lanes |
| --- | --- | --- | --- |
| C1 | Kit 0.10.0 builds from the lockfile in release mode | CI green on Linux, macOS, Windows; two clean builds give the same bytes | CI, Linux |
| C2 | Two windows; dock tab detached into its own GPUI window and re-attached; auto-hide/overlay edge; layout dump/restore, including a missing monitor | every step observed in the compositor, the model and Kit's live dock agree after each | Wayland, X11 |
| C3 | Scale 100 → 125 → 150 → 200 % | GPUI scale equals the output scale; no grey pixels in a checkerboard whose cell is whole device pixels; text unblurred; focus kept | Wayland, X11 |
| C4 | Clipboard text and image, open-files, drop in and out, focus routing | round trips byte-exact; `F6` focus ring equals real GPUI focus | Wayland, X11 |
| C5 | Japanese IME commit and cancel in a text field | field holds the committed text and no marked text after commit, and after cancel | Wayland (text-input-v3), X11 (XIM) |
| C6 | Accessibility: tree exposed, named, navigable | viewport node named "page N of M, filename"; every control named | AT-SPI over a private bus |
| C7 | macOS, Windows | CI build + manual plan | CI |

Failure disposition from the plan: native Wayland, IME, basic accessibility and redraw problems are
release blockers; try a small upstream patch, then another Kit pin or backend. Time box 2–3
engineer-weeks.

## Results

Raw per-check records: `evidence/wayland/results.jsonl`, `evidence/x11/results.jsonl`; the event
stream of each lane is `events.jsonl` beside them.

### Measured

| Scenario and lane | Runs | Raw | Measured | Threshold | Pass/fail |
| --- | --- | --- | --- | --- | --- |
| Build, Linux, release `--locked` | 2 clean builds | [see C1 below](#c1-build) | 48 s and 52 s on 32 threads; binaries **differ** (61 571 592 and 61 571 656 bytes) | identical bytes | **fail** (reproducibility); CI green is [reported in the PR](#c1-build) |
| Two reader windows, Wayland / X11 | 1 each | `windows.two` | 2 toplevels in sway on both | 2 | pass / pass |
| Detach `page-list` into its own OS window | 1 each | `windows.detach` | 3 toplevels; model and Kit dock agree | agree | pass / pass |
| Re-attach | 1 each | `windows.attach` | back to 2 toplevels; panel in the same dock, active tab; agree | agree | pass / pass |
| Layout dump, change, restore | 1 each | `windows.dump_restore` | 3 windows in `layout.toml`; after attaching `float-2` the live layout had 2; the restore brought back 3 including `float-2` | saved windows return | pass / pass |
| Missing monitor on restore | 1 each | `windows.missing_monitor` | 3/3 windows report `MonitorMissing`; Wayland origin withheld, X11 origin chosen | fallback named | pass / pass |
| Monitor hot-plug, Wayland | 1 | `monitors.hotplug` | 2 displays, window on a scale-2 output reported 2.0, after unplug 1 display and scale 1.0, no crash | no crash | pass; see the `display()` finding |
| Auto-hide top bar: show | 1 each | `reveal.top.show` | visible 2 ms after the pointer-move command (driver latency included) | ≤ 100 ms | pass / pass |
| Auto-hide top bar: hide delay | 1 each | `reveal.top.hide_delay` | 1001 ms (config 1000 ms) | 900–1300 ms | pass / pass |
| Focus lock by a text input in the right panel | 1 each | `reveal.focus_lock`, `reveal.focus_release` | still visible 2.2 s after the pointer left; hides 1108 ms (Wayland) and 1117 ms (X11) after focus left | stays; then hides | pass / pass |
| Key chords normalised (`Ctrl+Shift+Right`, `F6`) | 1 each | `keys.chords` | identical strings on both backends | equal | pass / pass |
| `F6` ring against real focus | 1 each | `keys.f6_focus_routing` | ring region equals the region holding GPUI focus at each of 4 steps | equal | pass / pass |
| Typed text; `Ctrl+a` types nothing | 1 each | `keys.text_entry` | field holds `abc` | `abc` | pass / pass |
| Scale 1 → 1.25 → 1.5 → 2 → 1, Wayland | 1 | `scale.transitions` | GPUI scale 1.0, 1.25, 1.5, 2.0, 1.0; logical size = device size / scale; checkerboard at an aligned and a 1-logical-px-offset origin: **0 grey pixels and 0 cell mismatches against the painted pattern** over the first 24 cell rows at every scale (final analyzer, re-run in `evidence/wayland/scale-rerun/`; the full-lane run used a weaker predicate) | equals; 0 grey | pass |
| Scale, X11 (under Xwayland) | 1 | `scale.transitions` | GPUI scale stays **1.0**; sway upscales the surface; the checkerboard is not found at the new scales | follows | **fail** |
| Focus across scale changes | 1 each | `scale.focus` | focus region unchanged | unchanged | pass / pass |
| Clipboard text out (`wl-paste`) | 1 each | `clipboard.write_text` | `日本語 clipboard ✓` exact | exact | pass / pass |
| Clipboard image out | 1 each | `clipboard.write_image` | no `image/png` offered on either lane | offered | **fail / fail** |
| Clipboard text and PNG in (`wl-copy`) | 1 each | `clipboard.read_*` | text exact; PNG digest `1cad5678068cc0d5` equal | equal | pass / pass |
| Open-files activation queue | 1 each | `activation.queue` | `file://` with percent-escapes decoded, `-x.cbz` kept as a file, duplicate dropped, `https:` and `%00` rejected with reasons | as specified | pass / pass |
| Drag out of one window and into another | 1 | `drop.in_and_out` | `drop.received` with the file path (Wayland data-device, real pointer drag) | received | pass |
| Drag, X11 | – | – | not measured | – | not measured |
| IME, Wayland: `にほん` → commit `日本`; `かな` → cancel | 1 | `ime.commit_and_cancel` | field `ab日本`, marked none; calls in `evidence/wayland/ime-calls.jsonl` | commit kept, cancel clears | pass (synthetic input method) |
| IME, Wayland, Kit `Input` | 1 | `ime.kit_input` | final text `xy日本` after commit, a second composition and a cancel; Kit's marked state was not captured, only the value | commit kept, cancel removes preedit text | pass on the value (synthetic) |
| IME, X11 XIM | 1 | `ime.x11_xim_commit_and_cancel` | `にほん` → `日本`, then `にほ` → cancel; field `日本`, marked none | same | pass (stand-in server) |
| AT-SPI tree, Wayland | 1 | `a11y.atspi_tree` | 24 nodes; `image` named "page 1 of 3, sample.cbz"; `frame` "Reader"; tabs, entry | named viewport | pass |
| AT-SPI tree, X11 | 1 | `a11y.atspi_tree` | 17 nodes; **no viewport image** | named viewport | **fail** |
| Controls named | 1 each | `a11y.buttons_named` | **7 of 11** buttons unnamed (Kit's dock zoom and ellipsis-menu buttons) on both lanes | all named | **fail / fail** |
| Tree after one partial redraw | 1 each | `a11y.tree_after_partial_redraw` | Wayland: 24 → 19 nodes, 5 named nodes lost including the **viewport image**, after typing in one field; X11: 17 → 19, viewport missing before and after | every named node kept | **fail / fail** |

Tests: the probe has GPUI headless-platform tests for every command, the reveal timings (on the
test clock), key routing, drops and the accessibility tree; `tools/rust_coverage_gate.sh` reported
95 % of changed lines covered locally (gate 90 %).

### Assumed or source-verified only (not measured at runtime)

| Claim | Basis |
| --- | --- |
| `App::on_open_urls` never fires on Linux or Windows; only macOS has an open-URLs delegate | the callback is stored in `gpui-pre-linux-0.3.12` and `-windows-0.3.12` and no code calls it |
| Drag *out* exists on Wayland and macOS only; X11 and Windows return `false` from `can_start_external_drag` | trait default plus implementations in `gpui-pre-{linux,macos}-0.3.12` |
| X11 reads the scale once at connect from `Xft.dpi` and never updates it | `x11/client.rs`: `scale_factor` is set in the constructor only |
| The X11 clipboard code can write images (`set_image`) | source; not observed — the Xwayland bridge showed no image offer (cause not isolated) |
| Wayland clipboard writes need a *recent* input serial; a stale one is ignored silently | observed once interactively (selection stayed with an older owner until an input event refreshed the serial), not scripted |
| GPUI's Wayland client unwraps a missing keymap when `wl_keyboard.modifiers` arrives first | panic seen with a late virtual-keyboard keymap; a compositor with a real keyboard does not do this, so risk is low |
| macOS and Windows behaviour | not run; see the manual plan |

## Findings

**C1 build.** `cargo build --locked --release -p spike-a-windows-input` takes 48–52 s clean on 32
threads and links against only `libxcb`, `libxkbcommon(-x11)` and libc (Wayland, Vulkan and
fontconfig are loaded at run time). Two clean builds in the same directory differ in 61 571 592
versus 61 571 656 bytes. `strings` shows the difference is confined to LLVM-renamed local symbols
(`….llvm.<hash>`, a 64-bit hash that changes per build) plus the ELF build-id. So the build is
repeatable but **not bit-reproducible** by default. Untested remedies, for the packaging spike:
`-C codegen-units=1`, `lto = "fat"`, and `--remap-path-prefix` for cross-directory builds. CI runs
a `spike-a` job on `ubuntu-latest`, `macos-latest` and `windows-latest` and uploads each binary with
its SHA-256.

**C2 windows and docks.**
- A detached dock tab is a second OS window hosting a one-panel `DockArea`. Moving the same
  `Entity` out of one area (`remove_panel`) and into another (`add_panel_view`) works; the model
  (`lt-layout`) and Kit's `DockArea::dump` agree after every operation (`layout.consistent`).
- Panels must be wrapped with `panel_handle(entity)` and added through `panel_view`; a bare
  `DockLayout::panel(entity)` loses the titles because the skin cannot recover its handle.
- Kit has **no tab-drag-out**. The prototype detaches by a toolbar button and a command; a drop
  outside the window is not delivered to the dock.
- GPUI **quits when the last window closes**. Restoring a layout must open the new windows before
  closing the old ones; the first version closed first and the process exited.
- On Wayland the compositor owns placement: sway tiled the windows and ignored the requested size.
  `PlacementPolicy::SizeOnly` withholds the origin there, as PLAN §10 says.
- After the output a window sat on is unplugged, `Window::display()` returns `None` although the
  window moved. A layout saved at that moment must keep the previous monitor id; `sync` does.

**C2 reveal layer.** `EdgeReveal` (a port of NeeView's `AutoHideBehavior` and `DelayValue`) drives a
top bar and a right panel from pointer, focus and key events with one timer set to the earliest
wakeup. The hide delay measured 1001 ms against 1000 ms configured; a focused text input keeps the
panel up and releases it about one delay after focus leaves. Pinned and overlay modes render and
survive a dump (tested).

**C3 scale.** Wayland follows the output scale through fractional-scale (1.25 and 1.5 included). The
checkerboard had zero grey pixels at every scale, even when its origin is one logical pixel off the
device grid, so GPUI snaps quad edges to device pixels. Text stays sharp with sub-pixel
anti-aliasing ([screenshot](a-windows-input/screenshots/text-at-1-1.25-1.5-2.png)). X11 does not follow scale changes at runtime (the value comes from
`Xft.dpi` at start-up), so under Xwayland the compositor scales a 1.0 surface and the result is
soft. A Wayland window moved to a scale-2 output reported 2.0 and returned to 1.0 after the output
was removed.

**C4 input and data.**
- Key names normalise to the same chord strings on both backends. `F6` cycles a ring that always
  matched the focus GPUI really holds.
- Clipboard text round-trips on both lanes. **Image write is not offered on Wayland**: GPUI's Wayland
  data source offers only text MIME types. Image read works. The X11 lane also showed no image offer.
- The activation queue handles `file://`, percent-escapes, leading dashes, duplicates, NUL and
  foreign schemes (`lt-platform`), but on Linux and Windows nothing in GPUI delivers file-manager
  activations. They must arrive through argv and the single-instance socket PLAN §10 already plans.
- A real pointer drag of the file tile out of one window and onto another delivered a `FileDrop`
  with the path on Wayland. X11 has no drag-out and no XDND source was available to test drop-in.

**C5 IME.** Wayland: GPUI answers `text-input-v3` with `replace_and_mark_text_in_range` for each
preedit update, `replace_text_in_range` for the commit and an empty marked replace for a cancel.
The probe's instrumented field ends with the committed text and no marked range; Kit's `Input`
ends with the committed text (its marked state was not captured). X11: with the stand-in XIM server the same sequence holds. **These tests used synthetic
engines.** No real Japanese engine (fcitx5 or ibus with Mozc or Anthy) is installed here, so
candidate windows, conversion keys, surrounding text and cursor placement of a real engine are
untested; see the manual plan.

**C6 accessibility.** AccessKit's AT-SPI adapter stays dormant until an assistive technology sets
`org.a11y.Status.IsEnabled`; the lane does that, as Orca would. Once on, the tree has the frame,
tab list, tabs, panels and the Kit entry, and the viewport node reads "page 1 of 3, sample.cbz".
Problems:
1. Seven of eleven buttons have no name: Kit's per-group zoom and ellipsis-menu icon buttons.
2. After one partial redraw (typing in the text field) the Wayland tree lost the viewer and dock
   nodes (24 → 19 nodes). The X11 tree never contained them. Nodes of unchanged views seem to drop
   from the exported tree; this needs a minimal upstream reproduction.
3. The custom IME field exposes no role. A text input must use Kit's `Input` or declare one.

Orca, NVDA and VoiceOver runs were not possible; the manual plan is below.

**Other findings.** Kit's dock tab bars use `PanelHandle`; `ElementExt::on_prepaint` supplies element
bounds for scripts. `gpui_kit::open_window` wraps the view in a `Root`. Two `xim` versions coexist
in the lockfile (`zed-xim 0.4.0-zed` for GPUI, `xim 0.6.0` for the stand-in server); the old
versions' `server` feature does not compile against `xim-parser 0.2.2`, so a fake XIM server needs
the newer crate. The stand-in server first exited on an unclean client disconnect, which made the
X11 IME check fail in one of four full lane runs; it now logs the error and keeps serving, and the
check passes with a fresh server per scenario.

## Decision

| Criterion | Result | Fallback |
| --- | --- | --- |
| C1 build | **Pass** for repeatable and locked; **fail** for bit-reproducibility | Try codegen-units 1, fat LTO and path remapping in the packaging spike; do not claim reproducible builds before it passes |
| C2 windows, floating panel, dock dump/restore, reveal layer | **Pass** on Wayland and X11 | Keep "second window with a one-panel dock". Add the drag-out gesture ourselves, or ship the command and button first (PLAN risk 7) |
| C3 scale | **Pass** on Wayland; **fail** on X11 | Treat X11 as fixed-scale until restart, or read `Xft.dpi` changes and call `Window::set_scale_factor`; document |
| C4 clipboard, activation, drop, focus | **Partial**: text, image read, drop in and out and focus routing pass on Wayland; image write fails on both lanes; activations need argv/IPC; X11 drop not measured | Own the image-write path (patch the Wayland data source, small and local) or offer "save to file" until then |
| C5 IME | **Inconclusive for release**: protocol path passes on both lanes with synthetic engines; no real engine tested | Blocker until L2 and L3 of the manual plan pass; escalate with a minimal upstream patch if they fail |
| C6 accessibility | **Fail** for the plan's criteria: unnamed controls, tree loses nodes after partial redraws, no screen-reader run | Release blocker per PLAN §13. Name Kit's buttons through our skin, reproduce the lost-node bug upstream, and run Orca before Phase 1 exits |
| C7 macOS, Windows | **Not run**; builds are in CI | Execute the manual plan before relying on either lane |

What Phase 1 may start: the reader window, dock, floating-panel, reveal and layout-persistence work,
and key and focus routing, all on `lt-layout`, `lt-input` and `lt-platform` as written. What it may
not assume: IME with a real engine, screen-reader support, image copy, X11 HiDPI, or Windows and
macOS behaviour.

Overall: **go with conditions**. The stack provides the window, docking and input mechanisms the plan
needs on Linux; accessibility and real-IME gaps are the open release blockers.

## Follow-ups

| Owner | Item | Close when |
| --- | --- | --- |
| Spike A (next pass) | Run the manual plan on macOS, Windows, GNOME, KDE with fcitx5, ibus, Orca, NVDA, VoiceOver | each row has a result and an event log |
| UI crates | Name Kit icon buttons through our skin; minimal reproduction of the lost-node bug | tree stays complete after redraws; CI asserts every control has a name (Kit `TestQueryExt`) |
| Platform | Wayland image clipboard write; stale-serial handling for programmatic copy | `wl-paste --type image/png` returns the bytes |
| Packaging | bit-reproducible build | two clean builds hash equal |
| Layout | tab drag-out gesture | dropping a tab outside the window opens a floating window |
| X11 | runtime scale updates; XDND drop test | scale changes follow `Xft.dpi` |
| Probe | refresh the F6 ring when Kit selects another tab; open the sample file with no-follow, non-blocking flags | selecting a tab moves the F6 target; no race on a hostile fixtures directory |
| Gates | decide whether manual-evidence Python under `spikes/` joins the 90 % Python gate (today only `tools/` is measured) | coordinator decision |

**Repeat on every Kit upgrade:** all lane scenarios, the X11 XIM stand-in, the AT-SPI tree and
unnamed-control counts, and the two clean builds.

## Manual test plan

Run the probe from a CI artifact (`spike-a-<OS>` holds the binary and `SHA256SUMS`), with
`--events events.jsonl --control <fifo>` (Linux/macOS) so the same log format comes out. Each row
needs a pass/fail line and the event log attached. Do not run on a machine with confidential
windows open: the probe opens full windows and writes to the clipboard.

| # | Lane | Steps | Pass when |
| --- | --- | --- | --- |
| M1 | macOS, Retina | Launch; drag the window between a Retina and a non-Retina display | `window.bounds` events show scale 2.0 and 1.0; `pattern.painted` follows; text and checkerboard stay crisp; focus stays |
| M2 | macOS | `open -a` the app with two files; then again while running | `app.open_urls` event lists both URLs on cold and warm launch |
| M3 | macOS | Copy text and a PNG from Preview; send `clipboard.read`; send `clipboard.write-image`, paste into Preview | text and image digests match both ways |
| M4 | macOS | Drag `sample.cbz` from the bookshelf tile to Finder, and a Finder file onto the viewer | Finder receives the file; `drop.received` logs the path |
| M5 | macOS | Detach and attach a panel; full-screen the main window | floating window opens on the same display; layout dump restores it |
| M6 | macOS, VoiceOver | VO+Right through the main window; focus the Kit input and type | VoiceOver reads "page 1 of 3, sample.cbz" for the viewport, every tab and button has a name, and the field announces its content |
| M7 | macOS, Japanese input | Switch to Hiragana; focus the probe field; type "nihon", Space, Return; then type "kana" and press Escape | one `replace_and_mark` per keystroke, a `replace` of the chosen text on Return, and an empty `replace_and_mark` on Escape |
| W1 | Windows, per-monitor DPI | Drag the window across monitors at 100 and 150 percent while dragging | no crash; `window.bounds` scale follows; no blur in the checkerboard |
| W2 | Windows | `spike-a.exe "C:\path with space\a.cbz" -- -x.cbz "\\server\share\b.cbz"` | `activation.queue` lists all three, with the UNC path kept |
| W3 | Windows | Copy and paste text and a PNG as for M3 | digests match |
| W4 | Windows | Drag a file from Explorer onto the viewer; try to drag the tile out | `drop.received` logs the path; record whether drag-out works (source: no `start_external_drag` on Windows) |
| W5 | Windows, NVDA | Browse the window with NVDA; tab through the dock | same names as M6; record unnamed buttons |
| W6 | Windows, Microsoft IME | Hiragana; compose and cancel as in M7 | same call sequence as M7 |
| L1 | Linux, Orca (GNOME and KDE) | Start the probe and Orca; Tab and arrow through the window | same names as M6; record whether the tree survives typing in one field (see the partial-redraw finding) |
| L2 | Linux, fcitx5 + Mozc | `XMODIFIERS=@im=fcitx GTK_IM_MODULE=fcitx` on X11; on Wayland run with the text-input-v3 frontend; compose and cancel as in M7 | same call sequence as M7 on both |
| L3 | Linux, ibus + Anthy | As L2 with ibus | same call sequence as M7 |
| L4 | Linux, GNOME and KDE Wayland | Drag a file from Files or Dolphin onto the viewer, and the tile onto them | drop logged; tile reaches the file manager |

## Reproducing the measurements

```sh
cargo build --locked --release -p spike-a-windows-input
bash spikes/a-windows-input/scripts/run-lane.sh wayland /tmp/lane-wayland
bash spikes/a-windows-input/scripts/run-lane.sh x11 /tmp/lane-x11
```

Requirements: `sway`, `Xwayland`, `grim`, `wl-clipboard`, `jq`, Python 3 with PyGObject (Atspi) and
Pillow, `xkbcli`, `at-spi-bus-launcher`. The scripts start and stop everything privately; nothing
touches a real session. The input driver is covered by `tests/test_spike_a_driver.py`.
