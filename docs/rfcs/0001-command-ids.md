# RFC 0001 · Stable command IDs

Issue #24 · Applies to the command ID API in PLAN §11.

## Identity and compatibility

Leafturn serializes built-in command IDs as case-sensitive dotted names such as
`page.next`. Each registered ID has a Rust enum variant. Bindings, the palette
and replay share that ID. A published spelling keeps its meaning across
releases. A rename keeps the old spelling readable and writes the canonical
one. New IDs and changes in meaning require an RFC.

A saved command reference can also carry a clone number or a script reference.
These fields stay separate from the dotted ID. The NeeView replay resolver
reads the original PascalCase names, the actual colon clone spelling
(`Name:N`), and the `Script_<file stem>` family, including script clones.
Retired names keep their upstream successor when one exists. The empty string
used by NeeView binding editors is an unbound slot. It has no command ID.

The Phase 1 registry defines the actions their owning features can dispatch,
with parameters, pair links, default binding metadata, availability, checked
state and on-screen display policy. The resolver also identifies names slated
for a later phase and names with no supported action. Clone and script
references are recorded as metadata in Phase 1. An invocation needs a
registered action and an enabled result from the current reader state.

## Binding defaults

Leafturn's default arrows turn toward the indicated screen edge. Logical IDs
such as `page.next` and `page.previous` continue to follow reading order.
The NeeView preset retains upstream's logical page IDs, three input schemes and
two read-order variants. Its source is NeeView 46.3 at
`686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa`, especially
`NeeView/Command/CommandTable.cs`, `CommandNameSource.cs` and the constructors
under `NeeView/Command/Commands/`. Retired-name evidence also comes from
`NeeView/SaveData/UserSettingValidator.cs`. Script names and event stems come
from `NeeView/Script/ScriptCommandSource.cs`.

## Phase 1 roster

The roster covers opening and leaving a book, changing spreads or direction,
stepping and scrolling, browsing by page or thumbnail, adjusting the viewport,
returning through history, marking a book and working without window chrome.
Issues #17, #27–30, #35 and #38–48 supply these workflows. The Type A wheel
defaults and the Type B and C overrides determined which scroll and pan
actions to keep. Home and End give keyboard users direct access to the page
slider endpoints. The recorded NeeView bindings stay intact for replay.

Pan directions, reading-order selections, fullscreen changes and canvas
colors each share one ID. Their upstream names supply a typed argument,
so replay can still distinguish in/out, left/right and black/white. This
gives the MVP 50 IDs while retaining the entry points for those workflows.
The two physical page turns have Leafturn IDs of their own. The Phase 1
stretch cycle covers actual size and fit. Fill, fit by one axis, slideshow,
file operations, richer library actions, effects and media keep their
later-phase dispositions. The compatibility table also records the commands
superseded by OS window switching or tap zones and the retired names without
a usable successor.

The pure queries consume the reader's current snapshot. Loading, missing
books or windows, boundary conditions and unavailable folder grants have
distinct observable reasons. The owning feature checks availability again
with the effective arguments before dispatch. Page jumps use the one-based
number shown to the reader and accepted by NeeView replay. The native OSD confirms a
bookmark change even with chrome visible. Reader setting changes display
a message when chrome is hidden. The other commands keep the OSD quiet.

The stretch cycle takes a wrap flag and one enable flag per preset. It
advances in NeeView order through actual size, fit, fill, match area, fit
height and fit width. Each explicit stretch command selects its preset even
if the cycle excludes it. The native keyboard defaults are **0** for actual
size, **F** for fit, **Z** for the cycle and **R** to reapply stretch.

[#90](https://github.com/poipoi300/leafturn/issues/90) adds `app.settings`,
which opens the settings window as NeeView's `OpenOptionsWindow` does.
Upstream binds no key to it. Leafturn binds **Ctrl+,** (**Cmd+,** on macOS),
the platform convention for an application's settings. Its default shortcut
is spelled `Ctrl+OemComma`, NeeView's name for the key, because shortcut lists
are comma-separated.

[#94](https://github.com/poipoi300/leafturn/issues/94) widens the argument of
`view.background.set`, which keeps its ID. NeeView's `SetBackgroundAuto` now
resolves to it with the `Auto` canvas, which takes its colour from the page on
screen, where it was deferred before. A fourth value, `Themed`, selects the
theme's canvas and has no NeeView name. The toolbar no longer holds canvas
buttons, so the settings window and this command, through the palette, are
how a reader changes the canvas. `ToggleBackground`, `SetBackgroundCheck`,
`SetBackgroundCheckDark` and `SetBackgroundCustom` stay deferred.

[#38](https://github.com/poipoi300/leafturn/issues/38) gives `book.open`,
`book.reload` and `book.close` their behaviour, and keeps their IDs. Every way
of opening a book (the command line, a second launch's hand-off, a platform
open event, the picker and a drop) becomes one request of paths in order. The
first book replaces the window the source names, or the selected one, and each
other opens in a window of its own; `--new-window` sends all of them to new
windows. NeeView's `LoadAs` takes the path as `Args[0]`. A typed path argument
joins the roster when the command palette needs it, as a new `ArgumentKind`
and not a new ID, and until then a path reaches the same request. `book.reload`
asks only for an address, as `CanReload` does, so it also retries a window
whose open failed. That is a new availability, `Reload`, over a `retryable`
flag in the reader state. `book.close` asks for an open or a loading book, as
`CanUnload` does, which is the new availability `Close`. NeeView binds no key
to either, so Leafturn binds **F5** to reload and **Ctrl+Shift+W** (**Cmd+Shift+W**
on macOS) to close the book, which is not the shortcut for closing the window.

| Leafturn ID | NeeView 46.3 names |
| --- | --- |
| `book.open` | `LoadAs` |
| `book.reload` | `ReLoad` |
| `book.close` | `Unload` |
| `book.previous` | `PrevBook` |
| `book.next` | `NextBook` |
| `book.parent` | `MoveToParentBook` |
| `bookmark.toggle` | `ToggleBookmark` |
| `page.previous` | `PrevPage` |
| `page.next` | `NextPage` |
| `page.left` | Leafturn |
| `page.right` | Leafturn |
| `page.step.previous` | `PrevOnePage` |
| `page.step.next` | `NextOnePage` |
| `page.scroll.previous` | `PrevScrollPage` |
| `page.scroll.next` | `NextScrollPage` |
| `page.first` | `FirstPage` |
| `page.last` | `LastPage` |
| `page.jump` | `JumpPage` |
| `page.mode.toggle` | `TogglePageMode` |
| `page.mode.single` | `SetPageModeOne` |
| `page.mode.facing` | `SetPageModeTwo` |
| `reading.order.toggle` | `ToggleBookReadOrder` |
| `reading.order.set` | `SetBookReadOrderLeft`, `SetBookReadOrderRight` |
| `page.wide.toggle` | `ToggleIsSupportedWidePage` |
| `page.divide.toggle` | `ToggleIsSupportedDividePage` |
| `page.sort.toggle` | `ToggleSortMode` |
| `page.sort.entry` | `SetSortModeEntry` |
| `page.sort.filename` | `SetSortModeFileName` |
| `view.stretch.toggle` | `ToggleStretchMode` |
| `view.stretch.actual` | `SetStretchModeNone` |
| `view.stretch.fit` | `SetStretchModeUniform` |
| `view.stretch.fill` | `SetStretchModeUniformToFill` |
| `view.stretch.area` | `SetStretchModeUniformToSize` |
| `view.stretch.height` | `SetStretchModeUniformToVertical` |
| `view.stretch.width` | `SetStretchModeUniformToHorizontal` |
| `view.refit` | `ViewScaleStretch` |
| `view.pan` | `ViewScrollUp`, `ViewScrollDown`, `ViewScrollLeft`, `ViewScrollRight` |
| `view.zoom.in` | `ViewScaleUp` |
| `view.zoom.out` | `ViewScaleDown` |
| `view.reset` | `ViewReset` |
| `view.rotate.left` | `ViewRotateLeft` |
| `view.rotate.right` | `ViewRotateRight` |
| `view.flip.horizontal` | `ToggleViewFlipHorizontal` |
| `view.flip.vertical` | `ToggleViewFlipVertical` |
| `window.fullscreen` | `ToggleFullScreen`, `SetFullScreen`, `CancelFullScreen` |
| `window.maximize` | `ToggleWindowMaximize` |
| `window.focus.reader` | `FocusMainView` |
| `app.close` | `CloseApplication` |
| `app.settings` | `OpenOptionsWindow` |
| `panel.page-list.toggle` | `ToggleVisiblePageList` |
| `panel.page-slider.toggle` | `ToggleVisiblePageSlider` |
| `panel.history.toggle` | `ToggleVisibleHistoryList` |
| `panel.filmstrip.toggle` | `ToggleVisibleFilmStrip` |
| `panel.filmstrip.hide-toggle` | `ToggleHideFilmStrip` |
| `view.background.set` | `SetBackgroundBlack`, `SetBackgroundWhite`, `SetBackgroundAuto` |
