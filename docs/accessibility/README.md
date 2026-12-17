# Reader accessibility through partial redraws

Spike A found the AccessKit tree losing the viewer and dock nodes after one
partial redraw ([decision](../spikes/a-windows-input.md#decision), C6). This
note records the cause, the reproduction and a trace of the reader's tree on a
live AT-SPI bus.

## Cause

GPUI 0.3.12 (`gpui-pre`, under GPUI Kit 0.10.0) rebuilds the AccessKit tree in
prepaint on every frame and sends the whole tree. A cached view
(`Entity::cached`, `AnyView::cached`) that nothing invalidated reuses its last
prepaint through `Window::reuse_prepaint`, which replays its hitboxes, tooltips
and dispatch nodes but not its accessibility nodes. Its parent no longer lists
them, so the adapter removes them. Kit's `TabPanel` caches every docked panel,
so typing in one panel's field took the other panels and the viewer out of the
tree. Focus and accessibility actions inside such a view are lost the same way.

`reader::accessibility::tests::gpui_drops_a_cached_views_nodes_on_a_partial_redraw`
is the minimal reproduction: two views side by side, one cached; a redraw of
the other drops the cached view's button and keeps the uncached one. It runs on
a test platform whose windows start the accessibility adapter, as Orca does,
and record each `TreeUpdate`. GPUI's own test window never starts it, so Kit's
test queries cannot see the loss. When the test fails, GPUI has fixed the
defect.

## The reader

The reader caches no view, so every frame re-emits every node. Its tests read
the tree GPUI sends:

- `reader_controls_keep_accessible_names_after_partial_redraw`: every control
  stays named and present through a tile refinement, typing in the palette, a
  page turn and focus moves.
- `a_turn_to_a_page_that_fails_is_named_and_announced`: a failed page keeps the
  last pixels up and is named and announced as not loaded.
- `reader_announces_each_completed_page_change_once`: a polite live region
  speaks once per completed change; stale frames, refinements, an edge turn and
  the pages a slider drag passes say nothing.
- `f6_visits_the_regions_on_screen_and_escape_returns_to_the_page`: F6,
  Shift+F6, Escape and `window.focus.reader`.

## Live AT-SPI trace

`scripts/check-accessibility-atspi.sh target/debug/lt-app <out>` runs the app on
`fixtures/kill-test/sample.cbz` in a private headless sway, `dbus-run-session`
and accessibility bus, with a home of its own, and reads the tree with
libatspi. Orca was not installed on the machine that made this trace, so the
events below are what libatspi heard, not speech.

```text
## lt-app environment (/proc/<pid>/environ)
HOME=/dev/shm/lt-atspi.XXXXXXXX/home
XDG_RUNTIME_DIR=/dev/shm/lt-atspi.XXXXXXXX
WAYLAND_DISPLAY=wayland-1
DBUS_SESSION_BUS_ADDRESS=unix:path=/dev/shm/lt-atspi.XXXXXXXX/bus
accessibility bus: unix:path=/dev/shm/lt-atspi.XXXXXXXX/at-spi/bus

## opened
application	lt-app
frame	Leafturn — sample.cbz — 1/3 — page 10.png
image	Page 1 of 3, page 10.png	focused
tool bar	Toolbar
panel	Theme
toggle button	System theme
toggle button	Light theme
toggle button	Dark theme
button	Entry order. Switch to Filename.
button	Page list
button	Settings
slider	Page
status bar

## turned
application	lt-app
frame	Leafturn — sample.cbz — 2/3 — chapter/page 2.PNG
image	Page 2 of 3, chapter/page 2.PNG	focused
tool bar	Toolbar
panel	Theme
toggle button	System theme
toggle button	Light theme
toggle button	Dark theme
button	Entry order. Switch to Filename.
button	Page list
button	Settings
slider	Page
status bar	Page 2 of 3, chapter/page 2.PNG

## focus-moved
application	lt-app
frame	Leafturn — sample.cbz — 2/3 — chapter/page 2.PNG
image	Page 2 of 3, chapter/page 2.PNG
tool bar	Toolbar
panel	Theme
toggle button	System theme
toggle button	Light theme
toggle button	Dark theme
button	Entry order. Switch to Filename.
button	Page list
button	Settings
slider	Page	focused
tool tip	Page 2 of 3, chapter/page 2.PNG
status bar	Page 2 of 3, chapter/page 2.PNG

## turned-again
application	lt-app
frame	Leafturn — sample.cbz — 3/3 — page 10.png
image	Page 3 of 3, page 10.png	focused
tool bar	Toolbar
panel	Theme
toggle button	System theme
toggle button	Light theme
toggle button	Dark theme
button	Entry order. Switch to Filename.
button	Page list
button	Settings
slider	Page
status bar	Page 3 of 3, page 10.png

## AT-SPI events heard
object:property-change:accessible-name image 'Page 1 of 3, page 10.png'
object:property-change:accessible-name status bar 'Page 2 of 3, chapter/page 2.PNG'
object:announcement status bar 'Page 2 of 3, chapter/page 2.PNG'
object:property-change:accessible-name image 'Page 2 of 3, chapter/page 2.PNG'
object:property-change:accessible-name status bar 'Page 3 of 3, page 10.png'
object:announcement status bar 'Page 3 of 3, page 10.png'
object:property-change:accessible-name image 'Page 3 of 3, page 10.png'
```

## Orca on Wayland

Orca 51.2 opened the synthetic three-page CBZ in headless sway, with private
Wayland, D-Bus, AT-SPI and Speech Dispatcher 0.12.1 sockets. Speech Dispatcher
sent synthesis to files in the isolated runtime. The speech trace records
requests accepted by the private server and synthesis completion.

| Action | AT-SPI tree | Orca |
| --- | --- | --- |
| Open the book | Image named `Page 1 of 3, page 10.png` has focus. | Reads the first page name. |
| Type in the command palette | The search field keeps focus, the command results change, and the image and named reader controls stay in the tree. | Continues to read the palette. |
| Close the palette and turn to page 2 | The image has focus. One polite announcement names page 2. | Submits the page name twice during the turn. |
| Press F6, then Escape | F6 focuses the named page slider. Escape restores focus to the same page image. | Reads the slider, then reads the page image when focus returns. |
| Turn to page 3 | The image keeps focus. One polite announcement names page 3. | Submits the page name twice during the turn. |

Orca handles both the polite AT-SPI announcement and the focused image's
accessible-name change. The first turn generated two accepted requests for
`Page 2 of 3, chapter/page 2.PNG`, 22 ms and 37 ms after Page Down. The second
generated two for `Page 3 of 3, page 10.png`, 19 ms and 32 ms after Page Down.
Escape's separate reading of the focused image occurred between the two turns.
The first turn's trace excerpt uses times relative to the synthetic keypress
and strips the SSML word markers:

```text
+14 ms  Orca receives object:announcement from status bar
+22 ms  SPEAK Page 2 of 3, chapter/page 2.PNG → 225 OK MESSAGE QUEUED
+26 ms  Orca processes object:property-change:accessible-name from focused image
+37 ms  SPEAK Page 2 of 3, chapter/page 2.PNG → 225 OK MESSAGE QUEUED
```

The two speech paths leave the once-per-turn speech criterion open in #20.
