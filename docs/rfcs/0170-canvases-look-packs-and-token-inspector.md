# RFC 170 · Canvases, look packs and the token inspector

Issue #170 · Extends [RFC 47](0047-reader-theme-tokens.md),
[RFC 92](0092-list-row-state-tokens.md), the
[command IDs](0001-command-ids.md), the
[native settings](0001-native-reader-settings.md) and the
[keymap file](0095-keymap-file.md).

The reader gains NeeView's three remaining canvases, density presets, icon
and look packs, NeeView theme import and a live token inspector. This RFC
records the public contracts: command IDs, settings keys, theme file syntax
and the look pack layout.

## Canvases

`Background.BackgroundType` and `view.background.set` accept NeeView 46.3's
`Check`, `CheckDark` and `Custom`.

| Canvas | Paints | NeeView source |
| --- | --- | --- |
| `Check` | `#F0F0F0` squares on `#F8F8F8`, 8 device pixels a side | `Styles/CheckBrushes.xaml` |
| `CheckDark` | `#181818` squares on `#1C1C1C`, 8 device pixels a side | `Styles/CheckBrushes.xaml` |
| `Custom` | its colour, and its image over it as its brush places it | `ContentCanvas/BrushSource.cs` |

A checkerboard counts squares in device pixels from the canvas's top-left
corner, so its squares stay 8 pixels at every display scale, as NeeView's
brush does once it undoes the DPI scale. The top-left square is the darker
one. The chrome is composited over the darker colour, which is the colour the
reader reports for the canvas.

The custom canvas paints `CustomBackground.Color` and then, for an image
brush, the image at `CustomBackground.ImageFileName`:

| `Type` | Image |
| --- | --- |
| `SolidColor` | none |
| `ImageTile` | repeated from the top-left corner, one image pixel per device pixel |
| `ImageFill` | stretched to the canvas |
| `ImageUniform` | the largest size that fits, centred |
| `ImageUniformToFill` | the smallest size that covers the canvas, centred and clipped |

An image brush without a file paints the colour alone. An image that cannot
be read or decoded paints light grey, `#D3D3D3`, as NeeView's
`CreateImageBrush` does, and the inspector says why. A tile image smaller than
256 pixels on a side is first repeated into one at least that large, so a
window holds a few hundred tiles at most. Each tile still shows one image
pixel per device pixel.

The theme lint of RFC 47 also measures the status text over both squares of
each checkerboard. The custom colour, like `BlackColor` and `WhiteColor`, is
the user's choice and is not clamped.

## Commands

| ID | NeeView names | Argument |
| --- | --- | --- |
| `view.background.set` | adds `SetBackgroundCheck`, `SetBackgroundCheckDark`, `SetBackgroundCustom` | `Check`, `CheckDark`, `Custom` |
| `view.background.toggle` | `ToggleBackground` | none |
| `app.token-inspector` | none, Leafturn's | none |

`view.background.toggle` steps through `Themed`, `Black`, `White`, `Auto`,
`Check`, `CheckDark` and `Custom`, then wraps. NeeView steps through
`BackgroundType` in declaration order, which is this order without
Leafturn's `Themed`. Both background commands write
`Background.BackgroundType`. The palette offers the new arguments as
**Checkerboard**, **Dark checkerboard** and **Custom**.
`app.token-inspector` opens and closes the inspector, and the palette marks it
while it is open. It has no default shortcut.

## Settings

`settings.toml` reads NeeView's nested `Background.CustomBackground` table.
Each key is optional, and the writer leaves out a value equal to its default.

| Key | Value | Default |
| --- | --- | --- |
| `Type` | `SolidColor`, `ImageTile`, `ImageFill`, `ImageUniform`, `ImageUniformToFill` | `SolidColor` |
| `Color` | `#RRGGBB` | `#D3D3D3` |
| `ImageFileName` | path, empty for none | empty |

A new optional `Look` table has the source `leafturn-1-look-config`:

| Key | Value | Default |
| --- | --- | --- |
| `Density` | `Compact`, `Comfortable`, `Touch` | `Comfortable` |
| `Pack` | look pack folder, empty for none | empty |
| `ApplyLayout` | boolean | `false` |
| `ApplyKeymap` | boolean | `false` |

The settings window edits the custom canvas's type and colour, the density
and both opt-ins. It has no file or folder control yet, so `ImageFileName`
and `Pack` are edited in `settings.toml`.

## Density

| Size, logical pixels | Compact | Comfortable | Touch |
| --- | --- | --- | --- |
| Toolbar | 40 | 48 | 56 |
| Square toolbar button | 26 | 30 | 44 |
| Text toolbar button | 28 | 32 | 44 |
| Icon | 14 | 16 | 20 |
| Page list row | 26 | 32 | 44 |
| Palette row | 30 | 36 | 44 |
| Palette search field | 36 | 36 | 44 |
| Recent books row | 40 | 48 | 56 |
| Least slider target | `Slider.Thickness` | `Slider.Thickness` | 44 |

`Comfortable` keeps the sizes the reader had before. `Touch` holds every
pointer target to 44 × 44, WCAG 2.2's 2.5.5 Target Size (Enhanced). `Compact`
keeps every target at 2.5.8's 24-pixel minimum.

## Theme files

RFC 47's variants gain two optional members.

`palette` is an object of primitive colours. A name is one or more parts of
`[A-Za-z0-9_-]` joined by dots. An entry is a colour, or `$palette.<name>`
with RFC 47's optional ` / alpha`. Tokens refer to an entry as
`$palette.<name>` and entries refer to each other the same way. A missing
entry or a cycle fails the variant, and the diagnostic names the chain.

`font.family` is Kit's font family. The reader's chrome uses it when the
active variant names one.

The [reader schema](../../crates/lt-theme/data/reader-theme.schema.json) is
generated from the token enums, including each token's description, and a
test fails when the checked-in file drifts.

### NeeView themes

A theme file whose `Format` is `NeeView.Theme/1.0.0` imports. Every NeeView
key becomes a palette entry of the same name, so `Key` and `Key/0.5` stay
references, written `$palette.Key` and `$palette.Key / 0.5`. Opacity
truncates the alpha byte as NeeView's `ThemeColor` does. A key the file leaves
out falls back as `ThemeProfile.GetColor` does: through its `BasedOn` themes,
then NeeView's defaults.

`BasedOn` names one of NeeView's five bundled themes as `themes://<file>`, or
a file in the theme's own folder. A path with `..`, an absolute path or a
link is refused. A chain deeper than 16 themes, or one that comes back to a
theme, fails with the chain in the diagnostic. The bundled themes are copied
from NeeView 46.3 under `crates/lt-theme/data/neeview/`.

| Token | NeeView key |
| --- | --- |
| `viewer.background` | `Window.Background` |
| `osd.background` | `Panel.Background` |
| `osd.foreground` | `Panel.Foreground` |
| `list.current.background` | `Item.Selected.Background` |
| `list.current.indicator` | `Control.Accent` |
| `list.focus.border` | `Control.Focus` |
| `list.hover.background` | `Item.MouseOver.Background` |
| `list.pressed.background` | `Item.Selected.Background` |

The imported theme passes the same lint as any other.

## Icon packs

An icon pack is a folder of SVG files. The reader paints `system`, `light`,
`dark` and `file` in the theme toggle, `settings` on the Settings button and
`loading` in the loading placeholder. An icon is `<name>.svg`, unless the
folder has an `icons.json`:

```json
{"icons": {"settings": "gear.svg", "loading": {"file": "spin.svg", "tint": "list.current.indicator"}}}
```

The reader paints an icon as a mask in its tint, `osd.foreground` unless the
manifest names another colour token, so a pack follows every theme. An icon
must be a self-contained SVG of at most 64 KiB: no DTD or entities, no script,
`foreignObject`, `image` or `iframe`, no `@import`, and no reference other
than to a fragment of itself. An icon that is missing or refused falls back
to the bundled one, and the reason is listed.

## Look packs

A look pack is a folder:

```text
my-look/
  theme.json     a Leafturn theme set, or a NeeView theme
  icons/         an icon pack
  fonts/         TrueType or OpenType files, at most 16 of 32 MiB each
  layout.toml    optional: the panels a book opens with
  keymap.toml    optional: shortcut changes, in RFC 95's format
```

Every file is read as a path relative to the folder: no absolute path, no
`.` or `..` part, no link, and nothing that resolves outside the folder. The
theme is at most 1 MiB, each icon at most 64 KiB, and each TOML file at most
64 KiB. A font must start with a TrueType, OpenType or collection signature.
A missing or invalid theme fails the pack, and the reader keeps its current
look with a diagnostic. Any other problem leaves that part out and is listed
in the inspector.

The pack's first `light` variant replaces the built-in Light theme and its
first `dark` variant the built-in Dark theme, which System follows. A theme
file chosen for the session and safe mode are unchanged. The reader registers
the pack's fonts once per process.

```toml
schema_version = 1

[panels]
page_list = true
page_slider = false
filmstrip = true
```

The layout and the keymap change how the reader behaves, so they apply only
while `Look.ApplyLayout` and `Look.ApplyKeymap` are on. The layout applies when
its opt-in turns on, or when a pack loads with it on. Turning it off leaves the
panels as they are. A layout never writes the panel settings. While
`ApplyKeymap` is on, the pack's keymap is the base and the user's own shortcut
changes apply over it. Readers build their keymap on one preset: the pack's reading order and the
user's scheme, or the pack's when the user's is Type A. A key is decided by the
user's changes first, the pack's keymap second and the preset's own keys last,
as RFC 95 says, and the Shortcuts page says so while the pack's keymap is on. Turning it off restores the user's keymap. A keymap the
reader cannot read is reported and leaves the user's keymap in place.

## Token inspector

The inspector is a panel over the canvas. It describes the canvas, the
toolbar, the theme toggle, the page list, the recent books, the page slider or
the filmstrip: the part under the pointer, or the one chosen with **Up** and
**Down** among those on screen. For each colour the part paints it lists:

- the token, or the setting or pattern that sets it;
- the colour as resolved, with its alpha, and as painted on its base;
- the WCAG contrast of each pair the built-in themes are held to, with the
  minimum: 4.5:1 for text, 3:1 for marks, outlines and icons;
- the file and line that set the token, then each reference it follows to the
  colour it ends in, such as
  `$palette.Ink (paper.json:8) → palette.Ink = #2B2A27 (paper.json:6)`.

A token a file leaves out reads `Leafturn default`. An imported NeeView key
names the bundled or `BasedOn` file it came from, or `NeeView defaults`. The
inspector also lists the look pack's problems. **Escape** closes it and gives
the keyboard back to what had it before it opened.
