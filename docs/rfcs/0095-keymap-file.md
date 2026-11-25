# RFC 95 · The keymap file and the shortcut editor

Issue [#95](https://github.com/poipoi300/leafturn/issues/95) · Extends
[RFC 0001 · Stable command IDs](0001-command-ids.md) and the config schema
of [RFC 0001 · Native reader settings](0001-native-reader-settings.md) under
PLAN §§8.3 and 11.

A reader who cannot see or change what a key does cannot use the reader every
day. The settings window gets a Shortcuts page, and the user's changes are
saved in `keymap.toml`, a new file of the config schema.

## `keymap.toml`

The file sits beside `settings.toml`, in the same directory as the
`--settings` file. Without `--settings`, shortcut changes last for the
session, like other settings edits. It holds the user's changes to one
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
```

- `schema_version` is the integer `1`. Any other value, or none, fails.
- `Command` names the preset the changes are from, with NeeView 46.3's
  config names and spellings: `PresetInputScheme` is `TypeA`, `TypeB` or
  `TypeC`, and `PresetPageReadOrder` is `RightToLeft` or `LeftToRight`. A
  missing key is NeeView's default, `TypeA` and `RightToLeft`. The writer
  always writes both. Until `settings.toml` carries the `Command` settings,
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
- An unknown table, key, command ID or upstream name fails.

The writer leaves out every slot whose triggers equal the preset's, in any
order, so removing a key and adding it back, or resetting a command, removes
the command from the file. With no changes, `Shortcuts` is absent. A change
of preset is not offered yet. A file whose `Command` table names a preset
applies its lists on top of that preset.

Loading and saving follow `settings.toml`. A failed load leaves the file in
place and reads `keymap.toml.previous` when it is valid, reporting the
primary's failure. With neither readable, the reader does not start. A save
stages and syncs complete files beside the primary under `keymap.toml.lock`,
replaces the previous copy with the readable primary, then replaces the
primary. A primary that does not load is never overwritten.

## The Shortcuts page

The settings window gains a last page, Shortcuts. It lists every slot of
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

**Removing and resetting.** Each trigger is a button that removes it. Reset
on a changed row returns it to the preset's triggers; when another command
has taken one of them, the status says which. Reset all returns every
command to the preset and leaves the file with only the preset.

Every command the page lists runs from the keymap: the reader runs the
page, page-mode, view, rotate, flip and panel commands, and hands the book,
bookmark and application commands to the application, which acts on that
reader's window. Three book and view keys stay fixed because no command
stands behind them:

- Opening a folder has Ctrl+Shift+O (Cmd+Shift+O on macOS).
- A quarter turn, which NeeView's navigator makes, is Shift with a square
  bracket (the window system may name the key by the brace instead).
- N switches between nearest-neighbour and bilinear sampling.

Flip horizontally has no key by default: NeeView gives H to the history panel
in every preset, and V flips vertically.

Every accepted change applies to every open reader at once and is written to
`keymap.toml` off the UI thread, the latest of a burst once. The page is
keyboard operable: Tab moves through each row's triggers, Add shortcut and
Reset, every control names itself, and the status line announces each
change. It uses the window's tokens, so it follows the Dark, Light and safe
themes and their contrast checks.
