# RFC 95 · The keymap file and the shortcut editor

Issues [#95](https://github.com/poipoi300/leafturn/issues/95) and
[#167](https://github.com/poipoi300/leafturn/issues/167) · Extends
[RFC 0001 · Stable command IDs](0001-command-ids.md) and the config schema
of [RFC 0001 · Native reader settings](0001-native-reader-settings.md) under
PLAN §§8.3 and 11.

A reader who cannot see or change what a key, drag, gesture or tap does cannot
use the reader every day. The settings window gets a Shortcuts page, and the
user's changes are saved in `keymap.toml`, a file of the config schema.

## `keymap.toml`

The file sits beside `settings.toml`, in the same directory as the
`--settings` file. Without `--settings`, shortcut changes last for the
session, like other settings edits. It holds the user's sparse changes to one
preset and nothing else:

```toml
schema_version = 1

[Command]
PresetInputScheme = "TypeA"
PresetPageReadOrder = "RightToLeft"

[Shortcuts]
"view.rotate.right" = ["Shift+r", "r"]
"view.refit" = []

[Shortcuts."view.pan"]
ViewScrollUp = ["w"]

[DragActions]
Move = "MiddleButton"
Angle = ""
MarqueeZoom = "Shift+LeftButton"

[Gestures]
"page.next" = ["L", "RL"]
"book.reload" = []

[Gestures."view.pan"]
ViewScrollUp = ["U"]

[TapZones]
"page.first" = ["TouchCenter"]
"page.previous" = ["TouchR1"]

[TapGrid]
column_split = 0.35
row_split = 0.5
mirror_rtl = true

[TapGrid.center]
left = 0.33
top = 0.0
right = 0.66
bottom = 0.75
```

- `schema_version` is the integer `1`. Any other value, or none, fails. Every
  table after `Command` is optional and omitted when nothing in it differs
  from the defaults, so `schema_version = 1` files written before `[DragActions]`,
  `[Gestures]`, `[TapZones]` and `[TapGrid]` load unchanged.
- `Command` names the preset the changes are from, with NeeView 46.3's
  config names and spellings: `PresetInputScheme` is `TypeA`, `TypeB` or
  `TypeC`, or one of Leafturn's own, `Modern`, `Vim` or `Mpv` (case matters;
  anything else, `TypeD` and `vim` included, fails), and `PresetPageReadOrder`
  is `RightToLeft` or `LeftToRight`. A missing key is NeeView's default,
  `TypeA` and `RightToLeft`. The writer always writes both. NeeView's own
  settings import knows only its three schemes.
  Leafturn's schemes start from Type A's mouse, wheel, gesture and tap-zone
  bindings and change keys: `Modern` adds Space and Shift+Space for the next
  and previous page, Ctrl with the wheel to zoom, Alt+Enter for fullscreen and
  Shift+H to flip horizontally; `Vim` gives `h` and `l` the left and right
  turn, `j` and `k` the pan down and up, `g` and Shift+G the first and last
  page, `n` and Shift+N the next and previous book, `/` quick open and Shift+F
  fullscreen, and moves the history panel to Ctrl+H; `Mpv` adds Space, `.` and
  `,` to turn and step, Backspace to reset the view, `f` for fullscreen, `r`
  and Shift+R to rotate, `m` for the loupe, and moves fit to window to Shift+F
  and reapply stretch mode to Ctrl+R. Keys that name a side (Shift+Left and
  Shift+Right in `Modern` and `Mpv`, Shift+H and Shift+L in `Vim`) trade
  places under `LeftToRight`, as NeeView's do; keys that name a place or a
  step do not. Every scheme binds each trigger to one command in both orders. Until `settings.toml` carries the `Command` settings,
  this table is also where the reader's preset comes from.
- `Shortcuts` maps a command ID to the complete list of triggers it now
  answers to. An empty list unbinds it. A command whose shortcuts NeeView
  stores under several upstream names, such as `view.pan` with
  `ViewScrollUp`, `ViewScrollDown`, `ViewScrollLeft` and `ViewScrollRight`,
  takes a table keyed by those names instead, one list each. A command with
  one name takes a list, and a table for it fails, as a list for a command
  with several does.
- A trigger is spelled in the grammar of RFC 0001's input routing: keys such
  as `Shift+r`, `Ctrl+OemComma` or `PageDown`, and mouse triggers such as
  `LeftClick`, `MiddleDoubleClick` or `RightButton+WheelUp`. Spellings are
  read in any case and written canonically. A trigger twice in one list
  fails.
- A trigger carries no parameter. One that the preset gives the same slot
  keeps the preset's parameter, so `Home` on `page.first` still never
  reverses. Any other trigger runs with its upstream name's parameter. The
  writer refuses a change it could not read back this way rather than
  changing what a binding does.
- `DragActions` maps a canonical `DragActionId` name (`Angle`, `AngleSlider`,
  `Scale`, `ScaleSlider`, `BaseScale`, `BaseScaleSlider`, `FlipHorizontal`,
  `FlipVertical`, `Move`, `MoveScale`, `MarqueeZoom`, `WindowMove`, `Gesture`)
  to its `DragKey` string (`"LeftButton"`, `"Ctrl+MiddleButton"`, or `""` to
  unbind). Values are parsed case-insensitively and written canonically. Any
  action matching NeeView's default key is omitted, and an unknown action name
  fails.
- `Gestures` maps command slots to lists of mouse gesture strings (`"L"`,
  `"UD"`, `"RLC"`, or `[]` to unbind), using the same single-slot list and
  multi-slot upstream-name subtable addressing as `Shortcuts`. Gesture strings
  are parsed case-insensitively and written canonically (`U`, `D`, `L`, `R`,
  `C`). Every bound gesture must be drawable by the reader: it holds 1 to 16
  strokes, starts with a directional stroke (`U`, `D`, `L` or `R`), never
  repeats the same stroke twice in a row (continuous motion extends one
  stroke), and uses `C` at most once, as the final stroke (clicking submits the
  gesture at once). Undrawable gestures (`"UU"`, `"C"`, `"UCD"`) and duplicate
  gestures in one list fail both decoding and encoding. Slots whose gestures
  equal the preset's, in any order, are omitted.
- `TapZones` maps command slots to lists of tap-zone names (`"TouchL1"`,
  `"TouchL2"`, `"TouchR1"`, `"TouchR2"`, `"TouchCenter"`, or `[]` to unbind),
  with the same slot addressing as `Shortcuts` and `Gestures`. Zone names are
  parsed case-insensitively and written canonically, duplicate zones in one
  list fail decoding and encoding, and slots matching the preset's touch zones
  are omitted.
- `TapGrid` configures the tap-zone geometry (`TapZoneGrid`):
  - `column_split`: finite float strictly in `(0.0, 1.0)`, defaulting to `0.5`
    (`TapZoneGrid::neeview().column()`) when omitted.
  - `row_split`: finite float strictly in `(0.0, 1.0)`, defaulting to `0.5`
    (`TapZoneGrid::neeview().row()`) when omitted.
  - `mirror_rtl`: boolean, defaulting to `true` when omitted inside `TapGrid`.
  - `mirrored`: optional boolean, defaulting to `false` when omitted (and
    omitted by the writer when `false`), preserving an explicitly mirrored grid
    losslessly alongside its validated coordinates.
  - `center`: either `false` (disables `TouchCenter`) or a `{ left, top, right,
    bottom }` table of finite floats in `[0.0, 1.0]` with `left < right` and
    `top < bottom`, defaulting to NeeView's centre rectangle when omitted.
  When the resulting grid equals `TapZoneGrid::neeview()`, `TapGrid` is
  omitted; otherwise the writer writes `column_split`, `row_split`,
  `mirror_rtl`, `center` (and `mirrored = true` when mirrored) deterministically
  so saving and reading back always reproduces the pruned overrides.
- An unknown table, key, action name, command ID or upstream name, or a non-finite
  or out-of-bounds `TapGrid` value, fails.

The writer leaves out every slot or action whose bindings equal the defaults,
so removing a binding and adding it back, or resetting a row, removes it from
the file. With no changes across `Shortcuts`, `DragActions`, `Gestures`,
`TapZones` and `TapGrid`, all five tables are absent. A file whose `Command`
table names a preset applies its changes on top of that preset.

Loading and saving follow `settings.toml`. A failed load leaves the file in
place and reads `keymap.toml.previous` when it is valid, reporting the
primary's failure. With neither readable, the reader does not start. A save
stages and syncs complete files beside the primary under `keymap.toml.lock`,
replaces the previous copy with the readable primary, then replaces the
primary. A primary that does not load is never overwritten.

## The Shortcuts page

The settings window gains a last page, Shortcuts, with four sub-tabs, one for
each kind of binding `keymap.toml` holds: Keys & Clicks (`[Shortcuts]`, shown
first), Drag Actions (`[DragActions]`), Mouse Gestures (`[Gestures]`) and Tap
Zones (`[TapZones]` and `[TapGrid]`). The sub-tabs are tabs: Left, Right, Home
and End move between them, Right on the page's own tab enters them, and Tab
leaves for the rows. They share the window's search, the status line and the
rule that nothing changes without a visible choice; each has a Reset all that
touches only its own section. The heading, the sub-tabs and the status line stay
in view, with the status held to two lines that scroll when a notice is longer;
the page's summary and the rows scroll in a tab panel named for the kind shown.
Whatever has the keyboard is scrolled into view once laid out, down to the
smallest window. A search that
matches only another kind opens that kind: the one shown keeps the search while
it has a match, then the kind the query names (`Gesture:`, `Touch`), then the
first with a match, and the tab count, the status line and Enter agree on it,
even after another kind was shown by hand.
Switching sub-tab, or leaving the page, ends any recording in progress. The sections below describe Keys & Clicks; the others
follow after them.

Keys & Clicks lists every slot of
every registered command, in roster order: the command's title, with the
upstream name when the command has several slots, its ID, its triggers, and
whether it differs from the preset ("Changed from the preset" or "Preset").

The window's search filters it. A query that spells a trigger lists the slots
bound to it first, the one that runs first: `Shift+R` answers "what does
Shift+R do?". Then come the slots whose title, ID, upstream or retired names,
or trigger spellings contain every term. A key with a modifier, a named key
or a mouse trigger that a slot uses opens the Shortcuts page from any page.
A bare letter does not, because it is more likely the start of a word. The
search box is a text field in the settings window, so typing never reaches a
reader.

**Recording.** Add shortcut on a row starts recording, in a field that says
so. The next key, click, double click or wheel turn there is the trigger,
with the modifiers and other buttons held. A click waits out the double-click
time (0.5 s) so that a second press can make it a double click. Escape or
Cancel stops recording without a change, so Escape itself cannot be recorded.
A trigger the row already has changes nothing and says so.

**Conflicts.** All Phase 1 bindings share the `viewer` context, so a trigger
belongs to one slot. When a recorded trigger is held by other slots, the page
names them with titles and IDs and offers two choices: use it for this
command, which removes it from them, or cancel, which changes nothing.
Nothing is reassigned without that choice. A preset trigger that a user
binding has taken stays listed on its own row with the command that runs it
instead, as RFC 0001 says the editor lists the keymap's conflicts.

**Preset.** At the top of Keys & Clicks, above the rows and scrolling with
them, two radio groups choose the preset: the input scheme (Type A, Type B,
Type C, Modern, Vim, mpv) and the reading order its page keys assume. Each
group is one Tab stop that enters at its choice. The arrows move the choice,
wrapping at the ends, Home and End jump to the first and the last, and Enter
or Space choose what is chosen again; a click chooses too. A choice applies at
once to every open reader, is written to `[Command]`, ends any recording in
progress and says "Preset set to Vim, left to right." in the status line. A
search hides the groups, so that the page shows only what answers it.

*What a switch keeps.* Changing the preset keeps the user's changes: a slot
they changed keeps their triggers and wins over the new preset's keys wherever
the two meet, with the key the preset gives to another command listed as run
instead; a change that equals what the new preset gives is dropped as
redundant. A trigger's parameter is the new preset's own for it, or the slot's
when the preset does not bind it, because that is all `keymap.toml` can say:
Modern's Space on `page.next` never reverses, a user's Space under Type A
reverses with the book. The editor checks that what it holds can be written
before it takes the switch. Everything else is kept as saved: drag actions,
tap-zone grid geometry, and the tap zones and gestures the user changed.

*What a reading order changes.* The reading order a preset assumes gives each
command of a pair the other's directional keys, clicks and mouse-gesture
defaults: the left and right clicks, Ctrl+Left and Ctrl+Right, and the side
keys of Leafturn's schemes (Shift+Left and Shift+Right, Shift+H and Shift+L).
Plain Left and Right stay on `page.left` and `page.right`, and Type A's plain
wheel bindings stay with their commands, because the swap of the pair and the
swap of the wheel's direction cancel. Keys that name a place or a step stay
with their commands too, among them the native Page Up and Page Down and the
non-directional Space and Shift+Space. A saved gesture change that equals the
other order's default is dropped as redundant, as a key is. Tap-zone defaults
stay with their commands in both orders; tap assignments and the grid's
geometry stay as saved. A zone bound to a reversible command, `page.next` for
one, runs the opposite page command on a book that reads the other way when
reversal is on, from the book's order at the time of the tap, as every
reversible key does.

*A look pack's keymap.* While a look pack's keymap is on (RFC 0170's
`Look.ApplyKeymap`), readers build their keymap on one preset: the pack's
reading order, and the scheme chosen here unless it is Type A, which is what a
file with no choice means, in which case the pack's scheme. Three layers then
decide a key, strongest first: the user's own entries, the pack's entries,
and the preset's keys, whatever order the commands come in. A scheme's key
never takes a trigger from a slot the pack's keymap or the user lists. The
binding inspector credits a scheme's key to the preset, never to a file. The
Settings page says so while the pack's keymap is on.

*A choice the pack would take back.* A user entry that a preset switch makes
equal to the new preset's keys is kept, as an entry of its own in
`[Shortcuts]`, when dropping it would change what readers run for it: the
pack's keymap lists the slot, or lists one of the entry's triggers for another
command, or the pack's reading order gives the preset other keys. Dropping
would hand the slot, or the trigger, to the pack. The settings window decides
this against the pack keymap the readers parsed, not the file on disk. A
`[Shortcuts]` slot a file lists stays as listed when it is read and written,
even when it equals the preset's keys, and a reader opened afterwards starts
with it; `[DragActions]`, `[Gestures]`, `[TapZones]` and `[TapGrid]` still
leave out what matches the defaults. Among the slots a keymap lists, those
that list the preset's own keys rank with the others when two claim a trigger,
by roster order, and the binding inspector still calls such keys the preset's.
Editing or switching drops an entry that equals the preset's keys when nothing
shadows it, and Reset or Reset all removes a kept entry, which gives the slot
to the pack. The row says "Saved, matches the preset (kept over a look pack)",
not "Changed from the preset", and the binding inspector credits the listed
slot's keys to the user's `keymap.toml` and the line that lists them.

*Saving.* A write of `keymap.toml` that fails is reported in the footer, which
then says "Not saved to" the file and why, instead of "Saved to". Choosing the
preset again, or any change that changes nothing, writes again, and a write that
succeeds clears the report.

The binding inspector credits a key to "NeeView's preset (Type A, right to
left)" or, for Leafturn's schemes, "Leafturn's preset (Vim, left to right)".
Reset all is how the changes are discarded.

**Removing and resetting.** Each trigger is a button that removes it. Reset
on a changed row returns it to the preset's triggers; when another command
has taken one of them, the status says which. Reset all returns every
command's shortcuts on the page to the preset, leaving `[DragActions]`,
`[Gestures]`, `[TapZones]` and `[TapGrid]` as they are.

Every command the page lists runs from the keymap: the reader runs the
page, page-mode, view, rotate, flip and panel commands, and hands the book,
bookmark and application commands to the application, which acts on that
reader's window. Three book and view keys stay fixed because no command
stands behind them:

- Opening a folder has Ctrl+Shift+O (Cmd+Shift+O on macOS).
- A quarter turn, which NeeView's navigator makes, is Shift with a square
  bracket (the window system may name the key by the brace instead).
- N and Shift+S switch between nearest-neighbour and bilinear sampling. Vim
  gives N to the next book, so Shift+S is the key there. No preset binds
  Shift+S, and the keymap, which answers first, can still bind either key.

Flip horizontally has no key in NeeView's presets: NeeView gives H to the
history panel in every one, and V flips vertically. Modern flips horizontally
on Shift+H.

Every accepted change applies to every open reader at once and is written to
`keymap.toml` off the UI thread, the latest of a burst once. The page is
keyboard operable: Tab moves through each row's triggers, Add shortcut and
Reset, every control names itself, and the status line announces each
change. It uses the window's tokens, so it follows the Dark, Light and safe
themes and their contrast checks.

### Drag Actions

The sub-tab lists NeeView's thirteen drag actions in `DragActionTable` order:
a plain-words title, the action's name and category, its drag key or
"Unbound", and whether it differs from NeeView's default. When another action
holds the same key, the row names it. The search matches the name, title,
category or the key's spelling, such as `Scale` or `Ctrl+LeftButton`.

Record drag key opens a pad. Press one or more mouse buttons there, with any
modifier keys held; a second button pressed before the first is released
joins the chord, and the key is committed when the last button comes up. The
key is the widest chord that was held at once, with the modifiers held as its
last button went down, so buttons and modifiers that were never held together
are not joined.
Escape or Cancel changes nothing; Escape belongs to a recorder only while the
keyboard is in it or its prompt. A key that other actions hold names them
and offers Reassign, which takes it from them, or Cancel. Clear unbinds the
action, Reset returns one row to NeeView's key, and Reset all returns every
drag action, leaving the other sections as they are.

### Mouse Gestures

In paged mode, directional bindings also apply to one-finger gestures on
platforms that deliver raw touch events. The reader shows the same live stroke,
match and continuations as for the mouse. The click stroke `C` requires a mouse button.
Tap zones and hold-to-zoom share the same page contact. Touchscreen input
follows the mouse bindings on platforms that deliver it as mouse input.
In strip mode, one-finger swipes scroll continuously and stationary taps use
the configured zones.

The sub-tab lists every command slot with its gestures as chips that remove
themselves when activated, gestures a user binding has shadowed, and whether
the row differs from the preset. The search matches the title, ID, upstream
names, or stroke letters (`UD`, `Gesture:L`).

Add gesture opens a pad that takes strokes two ways. Press a button and move
to draw `U`, `D`, `L` and `R` with the reader's own recogniser; the pointer is
followed across the whole window, so a stroke may leave the pad, and so are
the other buttons pressed while it is drawn. The left mouse button, when it is
not the one drawing, ends the gesture with `C` at once, as it does in the
reader, so nothing can follow the `C`; a click before any direction, or past
sixteen strokes, is refused. Any other button cancels the stroke, even
before a direction is drawn, and leaves the pad open and empty, with no stray `C`; the
drawing button still held then draws nothing more. The gesture is recorded when the drawing
button is released or the click ends it. Or type `U`, `D`, `L`, `R` and `C`, Backspace
to take one away and Enter to confirm, so the keyboard alone can bind a
gesture. A gesture the reader cannot draw (`UU`, `C`, `UCD`) is refused with
the reason and the pad stays open. Conflicts, Reset and Reset all work as for
drag actions.

### Tap Zones

The sub-tab opens with the tap-zone grid: a preview of the four quarters,
`L1`, `L2`, `R1` and `R2`, and the centre rectangle; steppers in 5% steps for
the column split and row split (5% to 95%) and, while the centre zone is on,
its left, right, top and bottom edges; a switch that mirrors the grid for
right-to-left books; a switch that turns the centre zone off, and back on as
NeeView has it (33% to 66% across, 0% to 75% down); and an LTR / RTL preview
toggle that shows what a book read in each direction gets. The grid refuses
what `TapZoneGrid::new` refuses, such as a left edge at or past the right. A
grid saved as `mirrored = true` stays mirrored through every edit; only Reset
grid returns NeeView's orientation. A split saved outside 5% to 95% steps back
into range and never away from it.
Reset grid returns NeeView's grid and appears only when the grid differs.
Each edit applies at once to every reader and is saved.

Below the grid, each command slot lists its tap zones (`TouchL1` to
`TouchCenter`) as removable chips. Add tap zone offers one button per zone;
a zone another command holds names it and offers Reassign or Cancel. The
search matches the title, ID, upstream names or a bound zone's name. Reset and
Reset all tap zones touch only `[TapZones]`; the grid has its own reset.
