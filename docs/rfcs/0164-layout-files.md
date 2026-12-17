# RFC 0164 · Layout files and workspaces

Issue [#164](https://github.com/poipoi300/leafturn/issues/164) · Extends the
config schema of [RFC 0001 · Native reader settings](0001-native-reader-settings.md)
and the registry of [RFC 0001 · Stable command IDs](0001-command-ids.md).

Leafturn's windows have three layers. Bars are ordered item lists along the
window edges. Docks hold the panels in split and tab trees, in reader windows
and in floating windows. The reveal layer makes each edge pinned, overlaid or
auto-hidden. A workspace keeps one layout of all three for each window state,
and this RFC fixes the files they are kept in. `lt-layout` owns the model and
the files; `lt-ui`'s `DockHost` realises a layout with GPUI Kit's dock.

## The `layouts` directory

The directory sits in the config directory, beside `settings.toml`. A host
hands it to `LayoutStore`. It holds:

| File | Holds |
| --- | --- |
| `workspace.toml` | The workspace in use |
| `<workspace>.<state>.toml` | One workspace's layout in one window state |
| `*.bak` | A file that could not be used, kept aside |

The workspaces are `neeview-classic`, `reader`, `browser` and `organiser`. The
window states are `normal`, `maximized` and `fullscreen`, so
`reader.fullscreen.toml` is the Reader workspace's fullscreen layout. A state
with no file starts from the workspace's preset.

`workspace.toml` is:

```toml
schema = 1
workspace = "browser"
```

Without it the workspace defaults to *Reader*. The first import of a NeeView
profile writes `workspace = "neeview-classic"` when `layouts/workspace.toml`
is absent. An existing workspace file is preserved.

## A layout file

Version 1 has an integer `schema = 1`, the window's auto-hide mode and the
windows of the workspace in that state. The reader windows come first. This
is *NeeView Classic* in a normal window, with *History* floating and the right
edge set to auto-hide:

```toml
schema = 1
auto_hide = false

[[windows]]
id = "main"

[windows.placement]
monitor = "DP-1"
state = "normal"

[windows.placement.bounds.origin]
x = 0.0
y = 0.0

[windows.placement.bounds.size]
width = 1280.0
height = 800.0

[windows.content]
kind = "reader"

[windows.content.center]
kind = "tabs"
panels = ["viewer"]
active = 0

[windows.content.docks.left]
size = 300.0
open = true

[windows.content.docks.left.tree]
kind = "tabs"
panels = ["bookshelf", "folder-tree", "page-list"]
active = 0

[windows.content.docks.right]
size = 300.0
open = false

[windows.content.docks.right.tree]
kind = "tabs"
panels = ["file-info", "navigator", "bookmark-list", "playlists"]
active = 0

[windows.content.edges.right]
mode = "auto_hide"

[windows.content.edges.right.reveal]
show_delay_secs = 0.0
hide_delay_secs = 1.0
focus_lock = "logical_text_box_focus_lock"
key_down_delay = true
hit_margin_horizontal = 32.0
hit_margin_vertical = 32.0
conflict_top = "allow_pixel"
conflict_bottom = "allow"

[[windows.content.bars.left]]
id = "side-left"
items = ["panel:bookshelf", "panel:folder-tree", "panel:page-list", "panel:history"]

[[windows.content.bars.right]]
id = "side-right"
items = ["panel:file-info", "panel:navigator", "panel:bookmark-list", "panel:playlists"]

[[windows.content.bars.top]]
id = "menu"
items = ["workspaces"]

[[windows]]
id = "float-1"

[windows.placement]
monitor = "DP-1"
state = "normal"

[windows.placement.bounds.origin]
x = 900.0
y = 20.0

[windows.placement.bounds.size]
width = 420.0
height = 360.0

[windows.content]
kind = "panel"
panel = "history"

[windows.content.home]
window = "main"
region = "left"
```

The keys:

| Key | Value | Meaning |
| --- | --- | --- |
| `auto_hide` | boolean, `false` when absent | Whether the window is in auto-hide mode in this state: NeeView's `Window.IsAutoHideInNormal`, `IsAutoHideInMaximized` and `IsAutoHideInFullScreen`. The page slider's `IsHidePageSliderInAutoHideMode` reads it |
| `windows[].id` | identifier | The window. Reader windows and floating windows share the namespace |
| `windows[].placement` | `monitor`, `bounds`, `state` | Where the window was. A window whose monitor is gone opens on the primary monitor |
| `content.kind` | `reader` or `panel` | A reader window, or a floating window holding one panel |
| `content.center` | tree, optional | The content area. Absent while the page view floats |
| `content.docks.<side>` | `size`, `open`, `tree` | The `left`, `right` and `bottom` docks. `size` is in logical pixels |
| `tree.kind` | `tabs` or `split` | A tab group (`panels`, `active`) or a split (`axis`, `slots` of `weight` and `node`) |
| `content.edges.<edge>` | `mode`, `reveal` | Absent for a pinned edge with the default timing |
| `mode` | `pinned`, `overlay`, `auto_hide` | Pinned edges push the content aside; overlay edges lie over it and always show; auto-hide edges lie over it and show when asked for |
| `reveal` | the `AutoHideConfig` fields | Delays in seconds, hit margins in logical pixels, the focus lock and the conflict modes below |
| `content.bars.<edge>` | array of `id`, `items` | Bars from the outside in. An item is `workspaces` or `panel:<panel id>` |
| `content.panel`, `content.home` | panel id, window and region | A floating panel and where it docks back to |

`focus_lock` is `none`, `logical_focus_lock`, `logical_text_box_focus_lock`,
`focus_lock` or `text_box_focus_lock`. `conflict_top` and `conflict_bottom`
are `allow`, `allow_pixel` or `deny`. A split's `axis` is `horizontal` or
`vertical`. Weights are proportions: Kit measures slots in pixels, and the
smallest slot of a split weighs 1 when a layout is read back from it.

The panel ids are `viewer` (the page view), `bookshelf`, `folder-tree`,
`bookmark-list`, `playlists`, `page-list`, `history`, `file-info` and
`navigator`.

## Validation and recovery

A file is usable when it parses as schema 1 with no unknown key in any
table, when the layout keeps every invariant (unique window and panel ids,
valid identifiers, finite positive bounds and dock sizes, non-empty tab
groups with the `active` tab in range, splits of two or more slots with
positive weights, valid reveal timings, unique bars and bar items, and at
least one reader window), and when it is a workspace: every panel, docked,
floating or launched from a bar, is one this build knows, and the page view
has a place. A floating panel whose home window is gone docks back into the
first reader window.

A file that is not usable is renamed to `<name>.bak`, replacing an older
backup, and the preset takes its place. A file that cannot be renamed is left
where it is, and so is one that cannot be read at all. Either way the reader
opens. A save writes a temporary file beside the target, flushes it and
renames it over the target, so a crash leaves the old file or the new one.
Before replacing a file that is not usable, the save keeps it as `.bak` first.

## The built-in workspaces

Each preset fixes the layout of every window state. In fullscreen every edge
auto-hides and the window is in auto-hide mode; the Reader workspace
auto-hides every edge in every state.

| Workspace | Docks | Bars |
| --- | --- | --- |
| *NeeView Classic* | Left: *Bookshelf*, *Folder tree*, *Page list*, *History*, open. Right: *File info*, *Navigator*, *Bookmarks*, *Playlists*, closed. Both 300 px, NeeView's default side panels | Top: workspaces. Left and right: a launcher for each panel of that side |
| *Reader* | Right: *Page list*, *Navigator*, 280 px, closed | Top: workspaces. Right: *Page list*, *Navigator*, *History* |
| *Browser* | Left: *Folder tree* over *Bookshelf* (1:2), 360 px. Right: *File info*, *Navigator*, 280 px. Bottom: *History*, 180 px. All open | Top: workspaces. Left: *Folder tree*, *Bookshelf*, *History*. Right: *File info*, *Navigator* |
| *Organiser* | Left: *Bookshelf*, *Folder tree*, 320 px. Right: *Bookmarks* over *Playlists*, 320 px. Bottom: *Page list*, *History*, 200 px. All open | Top: workspaces. Left: *Bookshelf*, *Folder tree*. Right: *Bookmarks*, *Playlists*, *File info* |

## Behaviour

The host keeps the model as the only source of truth. Kit owns the live docks,
so before any edit or save the host reads them back. An edit is a model edit
followed by rebuilding the docks from it. Layout files are written on the
background executor, one after another, half a second after the last change
or the last move or resize of a window, and at once before the workspace or
the window state changes. An unchanged layout is not written: once a layout's
windows are open, where they opened is that layout, so a layout just loaded,
reset or saved is written again only when something changes.

- **Window states.** When the main window becomes maximized, fullscreen or
  normal, the host saves the layout in use and opens the state's own.
- **Placement.** A window in the normal state is saved where it is and with
  the monitor that shows it; a maximized or fullscreen window keeps the normal
  placement it returns to. A torn-off tab's window goes on the monitor that
  shows most of it.
- **Closing.** Closing a reader window saves the layout first, floating
  windows included. When it was the last reader window, its floating windows
  close with it; they open again with the layout.
- **Workspaces.** The menu bar's switcher saves the layout in use, remembers
  the new workspace in `workspace.toml` and opens its layout for the current
  state. A reset forgets the workspace's files and opens its preset; backups
  stay.
- **Floating windows.** A panel's *Float* button moves it into a window of its
  own beside the reader window, and *Dock*, or closing that window, docks it
  back where it came from. The page view floats the same way, leaving the
  content area empty until it comes back. A tab dragged more than 16 px out of
  its window tears off into a 420×360 window under the pointer, as browser
  tabs do, since Kit's dock has no drop target outside its window.
- **The reveal layer.** An edge in overlay or auto-hide mode keeps its Kit
  dock closed and draws its bars and the whole dock over the content: the
  slots of a split along its axis in proportion to their weights, each tab
  group as its shown tab. The layer takes clicks and the wheel from the
  content under it. An auto-hide edge follows `AutoHideBehavior`
  (`lt_layout::reveal`): it shows when the pointer enters its hit margin or
  the drawn edge, while the focus lock holds for any panel on it, or once for
  a command or `F6`, and hides after the hide delay, which a key press starts
  again when `key_down_delay` is on. Unlike NeeView, a lock or focus shows a
  hovered edge at once rather than after the show delay. The top and bottom
  edges defer to a revealed side panel under the pointer as their conflict
  modes say. When an edge hides around the keyboard, the keyboard goes back
  to the page view, if the window shows it.
- **Bars.** A bar's grip drags it to any edge. A launcher shows its panel, or
  hides it if it is shown; a panel shown on an auto-hide edge that is down
  comes up once instead.
- **`F6` and `Shift+F6`** cycle through the shown tab of every tab group of
  the content area, of each open dock and of each auto-hide dock, then each
  floating panel, across windows, and raise the window that takes the
  keyboard. A page view with regions of its own, as the reader has, cycles
  through them first: `F6` past its last open region and `Shift+F6` past its
  first go on to the next panel, and coming back in lands on its first region
  going forward and its last going back.

## Commands and settings

One command joins the registry: `panel.page-slider.hide-toggle`
(`ToggleHidePageSlider`), which flips and saves `Slider.IsHidePageSlider`.
Three settings join the `Slider` table: `IsHidePageSlider`,
`IsHidePageSliderInAutoHideMode` and `Opacity`
([RFC 0001](0001-native-reader-settings.md)).

The executable mounts the workspace in the first reader window for the profile.
Changing books replaces the reader inside the same dock. Additional book windows
and measurement windows have their own standalone readers. The workspace's mode
controls the hosted reader's slider in normal, maximized and fullscreen windows.
The dock host can float its generic viewer, while the executable's reader stays
in the main window because its loader and rendering resources belong to that
window.

In NeeView, the panel commands
(`ToggleVisibleBookshelf`, `ToggleVisibleFoldersTree`,
`ToggleVisibleBookmarkList`, `ToggleVisiblePlaylist`, `ToggleVisibleFileInfo`,
`ToggleVisibleNavigator`, `ToggleHidePanel`, `ToggleHideLeftPanel`,
`ToggleHideRightPanel`, `ShowHiddenPanels` and `ToggleMainViewFloating`) run
against the application's windows. Leafturn puts the workspace switcher and
panel launchers on the edge bars. Those legacy commands are pending. Layout
files and presets supply `auto_hide` for each
window state while native `Window.IsAutoHideIn*` settings are pending.
