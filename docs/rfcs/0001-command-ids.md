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

## Input routing

[#35](https://github.com/poipoi300/leafturn/issues/35) routes keys, clicks and
the wheel through the registered commands. It adds no ID and changes no
parameter. It does change which shortcuts the page commands have, so the
rules are recorded here. The source is the same NeeView 46.3 commit:
`CommandTable.CreateDefaultMemento`, `CommandTools.ResolveCommand`,
`RoutedCommandTable`, `MouseInputNormal`, `MouseWheelDelta` and
`CommandConfig`.

**Presets.** A keymap is a function of `Command.PresetInputScheme`,
`Command.PresetPageReadOrder` and the user's changes. Upstream's shortcut for
the scheme applies first. For a left-to-right preset each command in a pair
takes its partner's shortcuts, and `WheelUp` and `WheelDown` trade places
inside them. Leafturn then removes the bare `Left` and `Right` keys from
`page.next` and `page.previous`, because `page.left` and `page.right` own them,
and adds shortcuts of its own that name a place and never swap or reverse:
`Home` and `End` for `page.first` and `page.last`, `PageUp` and `PageDown` for
`page.previous` and `page.next`. A test builds all six presets and fails if any
trigger has two commands.

**Reversal.** A command whose parameter is reversible runs as its partner when
`IsReversePageMove` is on and the open book's reading order is not the
preset's. Keys, clicks and touches always allow it. The vertical wheel allows
it only with `IsReversePageMoveWheel`, and the tilt wheel with
`IsReversePageMoveHorizontalWheel`. The arrows are `page.left` and
`page.right`, so they never reverse: they follow the screen in any book.

**Mouse.** A click fires when the button is released, with the buttons still
held as modifiers, and only if nothing else took the gesture: moving past the
drag distance (5 px), or a wheel turn that ran a command, ends it, so a right
click with no wheel and no drag runs its binding while a held right button
that zooms with the wheel does not also turn the page. The first release of a
chord fires and the rest are spent. A second press within the double-click
time fires its double click on the press. If a binding takes it, the release is
spent. If not, the release is an ordinary click, so rapid clicks keep turning
pages.
Triggers match key modifiers and held buttons exactly, and are spelled as
NeeView spells them: `LeftClick`, `RightButton+WheelUp`,
`Ctrl+LeftButton+WheelDown`, `Ctrl+OemComma`.

**Wheel.** Rotation adds up in 120-unit notches, a remainder older than a
second is dropped, and an event runs its binding once per notch, up to eight.
The tilt wheel is a trigger of its own (`WheelLeft`, `WheelRight`). With
`IsHorizontalWheelLimitedOnce` an event runs at most one command and a second
event in the same millisecond none. A wheel that no binding uses is not
consumed.

**Contexts.** A focused text field owns typing and navigation, the mouse and
the wheel. No viewer binding runs while one has focus. Only application
commands, on a chord that neither types nor moves the caret, reach past it.
With `IsAccessKeyEnabled` off, an unbound plain Alt chord is consumed and
Alt+F4 never is.

**User changes.** A change replaces everything one upstream name of a command
is bound to (`ViewScrollUp` and `ViewScrollDown` are two) and an empty list
unbinds it. The saved difference names the preset it is from. A trigger a user
binds beats the same trigger on a default, and the shortcut editor
([#95](https://github.com/poipoi300/leafturn/issues/95)) lists the pairs
the keymap reports as conflicts.
[RFC 95](0095-keymap-file.md) saves that difference as `keymap.toml` and
defines the editor, which never moves a trigger between commands without an
explicit choice.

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
file operations, richer library actions and media keep their later-phase
dispositions. The compatibility table also records the commands
superseded by OS window switching or tap zones and the retired names without
a usable successor.

The pure queries consume the reader's current snapshot. Loading, missing
books or windows, boundary conditions and unavailable folder grants have
distinct observable reasons. The owning feature checks availability again
with the effective arguments before dispatch. Page jumps use the one-based
number shown to the reader and accepted by NeeView replay. The native OSD confirms a
bookmark change even with chrome visible. Reader setting changes display
a message when chrome is hidden. The other commands keep the OSD quiet.

[#190](https://github.com/poipoi300/leafturn/issues/190) adds the scene
camera commands. They have no NeeView names. Each direction is its own ID,
the same way `view.zoom.in` and `view.zoom.out` are, because a binding has
to name the direction. They run when the open book has pages. The scene host
turns one ID into a single `Tick` and sends it only while that page is
current. [RFC 190](0190-3d-scene-worker.md) is the protocol.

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
how a reader changes the canvas. [#170](https://github.com/poipoi300/leafturn/issues/170)
adds the rest of NeeView's canvases to the same ID, as
[RFC 170](0170-canvases-look-packs-and-token-inspector.md) records.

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

[#49](https://github.com/poipoi300/leafturn/issues/49) adds `app.palette`,
the command palette PLAN §8.4 asks for. NeeView has no palette, so the ID
has no NeeView name. Leafturn binds **Ctrl+Shift+P**, the shortcut editors
and browsers use for a command palette, which no NeeView preset uses. It is
a window command: a focused text field keeps it from opening, and the
palette's own field closes it on the same chord, as the keymap binds it now.
The palette lists every other registered command and finds it by its title,
its dotted ID or any NeeView name, current or retired, ignoring case, spaces
and punctuation. An exact name ranks above a prefix, a prefix above a run of
letters inside a word, and that above letters spread through the name. Ties
keep roster order, so the order depends only on the query. Each row shows
the registry's checked state and enabled result for the reader's current
state, with its reason when it cannot run, and the triggers that run it in
the window's keymap, user changes included. A trigger that another command
has taken is left out. A command whose parameter has no default asks for it
in the same field. `page.jump` takes a one-based number, starting at the
page shown, as NeeView's page dialog does. `reading.order.set`,
`view.background.set` and `view.pan` take a named value: a label, or a
NeeView name that supplies it. A value the command cannot take is refused
with a reason, and the prompt stays open. Commands the reader window does not
dispatch itself (`book.*`, `bookmark.toggle` and `playlist.*`) are run by the
application through the same entry points as their shortcuts. Commands that
nothing runs yet are listed as unavailable. The prompts add no `ArgumentKind` and change
no parameter.

[#46](https://github.com/poipoi300/leafturn/issues/46) gives
`panel.filmstrip.toggle` and `panel.filmstrip.hide-toggle` their behaviour and
keeps their IDs. The second gains a new availability, `Filmstrip`, which asks
for a window whose filmstrip is shown and otherwise reports `NoFilmstrip`, as
NeeView's `ToggleHideFilmStrip.CanExecute` returns `IsEnabled`. Both report
their checked state from the reader's `filmstrip_visible` and
`filmstrip_hidden`, and the palette now runs both.

[#164](https://github.com/poipoi300/leafturn/issues/164) adds
`panel.page-slider.hide-toggle` for NeeView's `ToggleHidePageSlider`, with no
parameter, no shortcut and no message, as upstream registers it. It flips and
saves `Slider.IsHidePageSlider` ([RFC 0001](0001-native-reader-settings.md)),
which moves the page slider onto the bottom edge's auto-hide layer. A new
availability, `Slider`, asks for a window whose slider is shown and otherwise
reports `NoSlider`, as upstream's `CanExecute` returns `Slider.IsEnabled`. The
reader reports the setting as the command's checked state through a new
`slider_hidden` window fact, and the palette runs it. The layout commands the
workspace uses (switching presets, floating and docking panels) are not in the
registry yet; [RFC 0164](0164-layout-files.md) says why.

[#41](https://github.com/poipoi300/leafturn/issues/41) gives
`panel.history.toggle` its behaviour and keeps its ID, its NeeView name
`ToggleVisibleHistoryList`, its **H** shortcut and its toggle parameter. The
reader dispatches it and reports the panel as its checked state. It runs only
where the application has opened a library; elsewhere the palette lists it as
not available here.

[#178](https://github.com/poipoi300/leafturn/issues/178) adds the effect
commands, whose behaviour [RFC 0178](0178-image-effects.md) specifies.
`effect.toggle` (`ToggleEffect`, **Ctrl+E**) shows or hides the current
profile's effects and reports that as its checked state.
`effect.profile.next` and `effect.profile.previous` (`NextEffectProfile`,
`PrevEffectProfile`) step through the profiles and wrap, as NeeView's
`GetNext` does. `effect.profile.set` (`SetEffectProfile`) takes the new
argument kind `EffectProfile`, a profile id defaulting to 0, and the new
availability `EffectProfile`, which reports `NoEffectProfile` for an id no
profile has, as NeeView's `CanExecute` asks. The reader state gains the
profile ids and the window state whether effects and the Effects panel are
shown. `panel.effects.toggle` (`ToggleVisibleEffectInfo`, **E**) shows or
hides the Effects panel and reports it as its checked state. The four effect
commands confirm on the OSD whatever the chrome, as NeeView shows their
message; the panel toggle stays quiet.

[#179](https://github.com/poipoi300/leafturn/issues/179) registers
`panel.file-info.toggle` (`ToggleVisibleFileInfo`, **I** shortcut, toggle
parameter) for the right-docked file info and colour diagnostics panel. The
reader dispatches it in any reader window, reports the panel in `WindowState`
as `file_info_visible` (`Checked::FileInfo`), and includes the panel in the
**F6** region ring.

[#39](https://github.com/poipoi300/leafturn/issues/39) gives
`window.fullscreen`, `window.maximize`, `window.focus.reader` and `app.close`
their behaviour and keeps their IDs, parameters and availability. The source
is the same NeeView 46.3 commit: `ToggleFullScreenCommand`,
`SetFullScreenCommand`, `CancelFullScreenCommand`,
`ToggleWindowMaximizeCommand`, `FocusMainViewCommand`, `CloseApplicationCommand`,
`WindowStateManager`, `MainViewManager.FocusMainView` and
`FocusMainViewCommandParameter`. The window commands act on the reader window
that runs them and read their state back from it, so the checked and enabled
results the palette and a menu show are what the window is doing. The palette
no longer lists them as unavailable. A row the palette finds by a NeeView name
that fixes the argument (`SetFullScreen`, `CancelFullScreen`) is judged and
run with that argument, so `CancelFullScreen` is disabled in a window that is
not fullscreen, where the row found by the title toggles.

**Fullscreen.** The three upstream names share `window.fullscreen` with a
toggle argument: toggle, on or off. A request for the state the window is in
changes nothing, and the registry reports it as disabled with
`AlreadyInFullscreenState`, where NeeView only ignores it. The ID is checked
while the window is fullscreen, and `CancelFullScreen` is checked while it is
not. Fullscreen is a state of its own, as in NeeView's `WindowStateManager`,
so a fullscreen window is not maximized. **F11** toggles it, as in the NeeView
presets. **Escape** leaves fullscreen when nothing else has taken the key:
NeeView binds none, so Leafturn's reader does this itself, after the keymap
(a trigger a user binds to Escape runs first), and never while a text field,
a panel that has the keyboard, or the palette is open. The slider, page list
and filmstrip return the keyboard to the page on their first Escape, so the
second leaves fullscreen. A held key does not repeat it. The page the reader
shows and the place the keyboard is in are never touched by a transition: the
reader fits that page to the new size as it does for any resize.

**Maximize.** `ToggleWindowMaximize` maximizes a window that is not
maximized and restores one that is. From fullscreen it leaves fullscreen and
maximizes, as `ToggleMaximize` does when the state is not `Maximized`; the
maximize waits until the platform has left fullscreen, because leaving it is
asynchronous on Windows and macOS. GPUI's Windows `zoom` only maximizes, so
there the command cannot restore a maximized window until GPUI offers a
restore; the other platforms toggle.

**Focus.** `FocusMainView` takes the `FocusMainView` parameter that
`window.focus.reader` already carries: `IsToggle` (on by default) and
`NeedClosePanels`. With the toggle and the page already holding the keyboard,
it gives the keyboard back to what had it before, if that is still there;
otherwise the page takes the keyboard and the command remembers where it came
from. Without the toggle it only takes the keyboard. `NeedClosePanels` closes
the page list, the recent books and the Effects panel first. It runs from the
keymap and the palette, moves no page and needs a window and nothing else, as
NeeView's `CanExecute` is always true.

**Close.** `CloseApplication` has no key in NeeView and none here, but a user
can bind one, which the reader hands to the application as the palette does.
The application waits, up to three seconds, for each reader window to answer
the page commands it was given, so a turn still being prepared settles first.
The reader tells the book which page settled before it reports the turn
answered, so the library has the position when the wait ends. It then writes
the reading memory to the library and quits. The quit hook
that flushes the library stays, for a window closed by its title bar.

[#168](https://github.com/poipoi300/leafturn/issues/168) adds `app.quick-open`
and `app.binding-inspector`, which NeeView does not have, so their rows below
name Leafturn. Quick-open is a switcher over recent books, bookmarks,
playlists and the open book's pages. The binding inspector says what an input
does, and why, without doing it. Both take the keyboard like the palette, so no
viewer binding runs while one is open. Their defaults are `Ctrl+G` and
`Ctrl+K O` for quick-open and `Ctrl+K I` for the inspector; the palette and
settings also answer to `Ctrl+K P` and `Ctrl+K S`. Neither `Ctrl+P` (Print) nor
`Ctrl+E` (ToggleEffect) is used, as NeeView binds both. The key sequences,
the gestures and tap zones the inspector names, and the overlays are in
[RFC 0168](0168-discoverability.md).

[#151](https://github.com/poipoi300/leafturn/issues/151) gates `page.divide.toggle`
and `page.wide.toggle` on the active page mode, matching NeeView's
`CanPageModeSubSetting(SinglePage)` and `CanPageSizeSubSetting(2)`. Both keep
their IDs and toggle parameters, and gain `Availability::PageMode(PageMode)`,
reporting `DisabledReason::RequiresSinglePage` when divide is queried outside
single-page mode and `DisabledReason::RequiresFacingPages` when wide-page
pairing is queried outside facing mode.

[#150](https://github.com/poipoi300/leafturn/issues/150) adds magnifying glass
(loupe) mode and its five commands: `view.loupe.toggle` (`ToggleIsLoupe`, with
a toggle argument), `view.loupe.on` (`LoupeOn`), `view.loupe.off` (`LoupeOff`),
`view.loupe.zoom.in` (`LoupeScaleUp`) and `view.loupe.zoom.out`
(`LoupeScaleDown`). None has a preset shortcut in NeeView 46.3, and all five
are bindable in the shortcut editor and executable from the command palette.
`view.loupe.zoom.in` and `view.loupe.zoom.out` require an active loupe
(`Availability::LoupeActive`, reporting `DisabledReason::LoupeInactive` when
off) and repeat when their shortcut is held. While loupe mode is active the
reader enters the `viewer.loupe` input context; when
`Loupe.IsWheelScalingEnabled` is on, vertical wheel notches run
`view.loupe.zoom.in` and `view.loupe.zoom.out` directly, preempting normal
wheel page-turn, scroll or chord bindings. See [RFC 0150](0150-loupe-mode.md).
[#169](https://github.com/poipoi300/leafturn/issues/169) adds continuous strip
(panorama) mode, per-book spread alignment shifting, and slideshow playback
commands: `view.strip.toggle` (`ToggleIsPanorama`),
`view.strip.orientation.toggle` (`TogglePageOrientation`),
`view.strip.orientation.set` (`SetPageOrientationHorizontal`,
`SetPageOrientationVertical`), `spread.shift`
(`ToggleIsSupportedSingleFirstPage`), `slideshow.toggle` (`ToggleSlideShow`),
`slideshow.play` and `slideshow.pause`. `ToggleSlideShow` keeps NeeView's `F5`
metadata for replay but drops `F5` from Leafturn's presets because
`book.reload` owns `F5`. See [RFC 0169](0169-strip-overlap-slideshow.md).

[#172](https://github.com/poipoi300/leafturn/issues/172) adds the reverse page
and stretch cycles, the single-last-page toggle, the page settings reset,
the stretch limits, and per-book base-scale steps. The reverse cycles use
the same parameters and direction-independent bindings as their forward
counterparts. With looping off, a cycle stays at its endpoint. Reverse
stretch uses `LeftButton+WheelUp`. The stretch-limit toggles change the
current reader's stretch policy. Base-scale up and down share a relative
step (20% by default) and optional 100% snap. They use the same limits and
book memory as the base-scale drag. Page settings reset copies the
configured defaults into the open book, preserving the visible occurrence
when the supported sort order changes. It copies the folder recursion flag into
the book setting; open and reload do not yet scan folders recursively from that
flag.

`page.sort.filename-descending` (`SetSortModeFileNameDescending`) reverses
natural filename order for the open book while retaining the visible occurrence.
It is available on sortable books and has no preset shortcut. Filename
descending is also a default page-order choice. The quick toggle switches
between Entry and ascending Filename and switches from descending to Entry.

[#165](https://github.com/poipoi300/leafturn/issues/165) adds the playlist
page toggle and the in-book moves between playlist pages, with the
`Playlist` and `PlaylistMark` availabilities. RFC 0165 records them.

| Leafturn ID | NeeView 46.3 names |
| --- | --- |
| `book.open` | `LoadAs` |
| `file.export-image-as` | `ExportImageAs` |
| `file.export-view-as` | Leafturn |
| `book.reload` | `ReLoad` |
| `book.close` | `Unload` |
| `book.previous` | `PrevBook` |
| `book.next` | `NextBook` |
| `book.parent` | `MoveToParentBook` |
| `bookmark.toggle` | `ToggleBookmark` |
| `playlist.page.toggle` | `TogglePlaylistItem` |
| `playlist.mark.previous` | `PrevPlaylistItemInBook` |
| `playlist.mark.next` | `NextPlaylistItemInBook` |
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
| `page.mode.toggle-reverse` | `TogglePageModeReverse` |
| `page.settings.reset` | `SetDefaultPageSetting` |
| `page.mode.single` | `SetPageModeOne` |
| `page.mode.facing` | `SetPageModeTwo` |
| `reading.order.toggle` | `ToggleBookReadOrder` |
| `reading.order.set` | `SetBookReadOrderLeft`, `SetBookReadOrderRight` |
| `page.wide.toggle` | `ToggleIsSupportedWidePage` |
| `page.divide.toggle` | `ToggleIsSupportedDividePage` |
| `page.sort.toggle` | `ToggleSortMode` |
| `page.sort.entry` | `SetSortModeEntry` |
| `page.sort.filename` | `SetSortModeFileName` |
| `page.sort.filename-descending` | `SetSortModeFileNameDescending` |
| `view.stretch.toggle` | `ToggleStretchMode` |
| `view.stretch.toggle-reverse` | `ToggleStretchModeReverse` |
| `view.stretch.enlarge-toggle` | `ToggleStretchAllowScaleUp` |
| `view.stretch.reduce-toggle` | `ToggleStretchAllowScaleDown` |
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
| `view.base-scale.up` | `ViewBaseScaleUp` |
| `view.base-scale.down` | `ViewBaseScaleDown` |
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
| `app.palette` | Leafturn |
| `panel.page-list.toggle` | `ToggleVisiblePageList` |
| `panel.page-slider.toggle` | `ToggleVisiblePageSlider` |
| `panel.page-slider.hide-toggle` | `ToggleHidePageSlider` |
| `panel.history.toggle` | `ToggleVisibleHistoryList` |
| `panel.file-info.toggle` | `ToggleVisibleFileInfo` |
| `panel.filmstrip.toggle` | `ToggleVisibleFilmStrip` |
| `panel.filmstrip.hide-toggle` | `ToggleHideFilmStrip` |
| `view.background.set` | `SetBackgroundBlack`, `SetBackgroundWhite`, `SetBackgroundAuto`, `SetBackgroundCheck`, `SetBackgroundCheckDark`, `SetBackgroundCustom` |
| `view.background.toggle` | `ToggleBackground` |
| `app.token-inspector` | Leafturn |
| `effect.toggle` | `ToggleEffect` |
| `effect.profile.next` | `NextEffectProfile` |
| `effect.profile.previous` | `PrevEffectProfile` |
| `effect.profile.set` | `SetEffectProfile` |
| `panel.effects.toggle` | `ToggleVisibleEffectInfo` |
| `app.quick-open` | Leafturn |
| `app.binding-inspector` | Leafturn |
| `view.loupe.toggle` | `ToggleIsLoupe` |
| `view.loupe.on` | `LoupeOn` |
| `view.loupe.off` | `LoupeOff` |
| `view.loupe.zoom.in` | `LoupeScaleUp` |
| `view.loupe.zoom.out` | `LoupeScaleDown` |
| `scene.orbit.left` | Leafturn |
| `scene.orbit.right` | Leafturn |
| `scene.orbit.up` | Leafturn |
| `scene.orbit.down` | Leafturn |
| `scene.pan.left` | Leafturn |
| `scene.pan.right` | Leafturn |
| `scene.pan.up` | Leafturn |
| `scene.pan.down` | Leafturn |
| `scene.zoom.in` | Leafturn |
| `scene.zoom.out` | Leafturn |
| `scene.camera.reset` | Leafturn |
| `view.strip.toggle` | `ToggleIsPanorama` |
| `view.strip.orientation.toggle` | `TogglePageOrientation` |
| `view.strip.orientation.set` | `SetPageOrientationHorizontal`, `SetPageOrientationVertical` |
| `spread.shift` | `ToggleIsSupportedSingleFirstPage` |
| `spread.single-last.toggle` | `ToggleIsSupportedSingleLastPage` |
| `slideshow.toggle` | `ToggleSlideShow` |
| `slideshow.play` | Leafturn |
| `slideshow.pause` | Leafturn |
