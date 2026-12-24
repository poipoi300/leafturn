# X11: display scale and file drops

Spike A left two X11 gaps ([decision](../spikes/a-windows-input.md#decision),
C3 and C4): the window scale did not follow `Xft.dpi` changes, and XDND drops
were not measured. This note gives the platform disposition for the first, the
result for the second, and the GPUI 0.3.12 (`gpui-pre-linux`, under GPUI Kit
0.10.0) source behind both.

`crates/lt-app/tests/integration/x11.rs` measures everything below against the real
`lt-app` binary:

```sh
cargo nextest run --locked -p lt-app --test integration -E 'test(/^x11::/)' --no-capture
```

Each test starts a headless sway with Xwayland in a fresh runtime directory
under `/tmp`, launches `lt-app` with an environment built from nothing but
that X display, and checks from `/proc` that the reader and the X server
belong to the lane. A virtual pointer (`zwlr_virtual_pointer_v1`) moves
Xwayland's pointer, because headless sway has no input devices. CI installs
`sway` and `xwayland`; elsewhere the tests skip when either is not on `PATH`,
and under CI (`CI` set) they fail instead.

## Scale is fixed until restart

On X11 the reader's scale is chosen once, when the process starts, and kept
until it exits. GPUI takes the first of:

1. `GPUI_X11_SCALE_FACTOR`, a positive number or `randr`;
2. `Xft.dpi` from the root window's resource database, divided by 96;
3. the DPI of the primary RandR monitor;
4. 1.

To change the scale, change `Xft.dpi` (with `xrdb`) or the variable and
restart Leafturn. Windows the running process opens later keep the old scale
too. Wayland follows scale changes live (spike A, C3).

Leafturn cannot apply a change from its own code. In GPUI 0.3.12:

- `X11Client::new` reads the resource database and computes the scale once
  (`src/linux/x11/client.rs:478-480`, `get_scale_factor` at 2618; a comment
  at 2672 notes that XSETTINGS is not read yet). `open_window`
  passes that one value to every window (1706), and a window's
  `X11WindowState::scale_factor` (`window.rs:271`) is never assigned again.
- The client never watches the root window. `PropertyNotify` reaches only
  GPUI's own windows (`client.rs:1053`), so a `RESOURCE_MANAGER` or RandR
  change is never seen.
- `Window::set_scale_factor` exists only with the `test-support` feature
  (`gpui-pre` `src/window.rs:3332-3336`), and `Window::bounds_changed`
  resets the scale from the platform window on every resize (3003-3004).

An application watcher could notice an `Xft.dpi` change but has nothing to
apply it with; live rescaling needs GPUI to re-read the scale and resize its
X11 windows.

`the_x11_scale_is_fixed_until_restart` reads the size each window is created
with, before sway tiles it. GPUI creates the window at its logical size times
the scale (`window.rs:525`), and the reader asks for 900 × 720:

| Launch | Created at | Scale |
| --- | --- | --- |
| `Xft.dpi: 192` | 1800 × 1440 | 2 |
| `Xft.dpi` set to 96, then a second launch hands a new window to the running reader | 1800 × 1440 | 2, unchanged |
| restart with `Xft.dpi: 96` | 900 × 720 | 1 |
| `GPUI_X11_SCALE_FACTOR=1.5` with `Xft.dpi: 192` | 1350 × 1080 | 1.5 |

GPUI also writes the minimum window size hint without the scale
(`window.rs:787-790`, read in the source), so at scale 2 a window can shrink
to half the reader's 570 × 240 minimum.

## XDND drops open the book

At scale 1 a real XDND drop opens the book in the window it landed on.
`an_xdnd_drop_opens_the_book_in_the_window_it_landed_on` acts as a version 5
source, as a file manager does, and drops `dropped books/ページ.cbz` on a blank
reader:

```text
-> XdndEnter v5 [text/uri-list] to 0x400001
-> XdndPosition root (1280, 720) action copy
<- SelectionRequest TARGETS from 0x200003; -> SelectionNotify _WL_SELECTION
<- SelectionRequest text/uri-list from the reader; -> SelectionNotify XDND_DATA
<- XdndStatus accept=true action=0x130
-> XdndDrop
<- XdndFinished accepted=true action=copy
window title after the drop: Leafturn — ページ.cbz — 1/3 — page 10.png
```

The `TARGETS` request comes from sway's Xwayland window manager, which looks
at every new `XdndSelection` owner. GPUI turns the percent-escaped URI into a
path, the reader's `on_drop` reports it as `PathsDropped`, and the host opens
it through the activation queue as an `OpenSource::Drop` request. The title
shows the book's first page, so the book opened; no other window opened.

## GPUI defects in X11 drops

**At a scale other than 1, drops land in the wrong place and can be lost.**
GPUI places a drop where it finds the pointer, reading the window position from
`QueryPointer` in device pixels and using it as logical pixels
(`client.rs:951-957`). Its other pointer events divide by the scale (for
example `client.rs:1239`). At scale 2 a drop lands at twice its real position;
past half the window's width or height it lands outside the window, no element
receives it, and it is lost. GPUI has already told the source the drop was
accepted (`XdndFinished` before the drop is dispatched, 983-994), so the file
manager reports success. `at_scale_2_gpui_loses_an_xdnd_drop_past_half_the_window`
reproduces it: a drop three quarters of the way into the window opens nothing,
and a second drop a quarter of the way in opens its book. The reader cannot
correct the position, which arrives already wrong; the fix belongs in GPUI
(divide by `state.scale_factor`). Until then, at scale 2, drop on the upper
left of the window.

**XdndAware has a nonstandard type.** GPUI sets it with an interned atom
named `XA_ATOM` (`client.rs:1738`) instead of the predefined `ATOM`. A source
that reads the property with any type, as the test does, sees version 5; a
source that asks for type `ATOM` sees no property and treats the reader as
unable to take drops.

Read in the source, not measured:

- GPUI reads at most 4 KiB of the dropped URI list (`long_length` 1024 words,
  `client.rs:1008`). Paths past that are lost, and a cut last line fails to
  parse.
- GPUI takes the first type the source offers among `TEXT`, `STRING`,
  `UTF8_STRING`, `text/plain`, `text/plain;charset=utf-8` and
  `text/uri-list` (`client.rs:928-943`, 2374). A source that lists plain text
  before `text/uri-list` has its plain text parsed as URIs.
