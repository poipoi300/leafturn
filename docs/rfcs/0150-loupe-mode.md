# RFC 0150 · Magnifying glass (loupe) mode

Issue [#150](https://github.com/poipoi300/leafturn/issues/150) · Applies to the
command ID, input context and config schema contracts in PLAN §11.

## Motivation

NeeView 46.3 (`MouseInputLoupe.cs`, `MouseInputNormal.cs`, `LoupeConfig.cs`,
`MouseConfig.cs`, `LoupeContext.cs`, `LoupeDragTransformContext.cs`,
`MainView.xaml`) provides a temporary magnifying glass mode for inspecting page
details without mutating the page's underlying zoom or pan position. Readers
either hold a mouse button past the long-press delay (hold-to-zoom) or invoke a
loupe toggle command, pan with pointer motion, step magnification live with the
scroll wheel, observe the current factor in an upper-right `×` badge, and snap
cleanly back to the prior view on release or exit.

## Command IDs

Five built-in commands join [RFC 0001](0001-command-ids.md):

| Leafturn ID | NeeView 46.3 name | Availability | Parameter | Checked |
| --- | --- | --- | --- | --- |
| `view.loupe.toggle` | `ToggleIsLoupe` | `Pages` | Optional `Toggle` (default `Toggle`) | Active loupe state |
| `view.loupe.on` | `LoupeOn` | `Pages` | None | Active loupe state |
| `view.loupe.off` | `LoupeOff` | `Pages` | None | None |
| `view.loupe.zoom.in` | `LoupeScaleUp` | `LoupeActive` | None | None |
| `view.loupe.zoom.out` | `LoupeScaleDown` | `LoupeActive` | None | None |

None of the five carries a default shortcut in NeeView 46.3's presets. All five
are bindable in the shortcut editor and executable from the command palette.
`view.loupe.zoom.in` and `view.loupe.zoom.out` require an active loupe (failing
with `DisabledReason::LoupeInactive` when inactive) and repeat when held.

## Input context (`viewer.loupe`)

While loupe mode is active over the reader viewport (and no text field or IME
composition holds focus), the input router runs in `Context::ViewerLoupe {
wheel_scaling }` (scope name `"viewer.loupe"`):

- When `Loupe.IsWheelScalingEnabled` is `true`, vertical wheel notches preempt
  normal wheel page-turn, scroll, pan and held-button wheel chord bindings and
  emit `view.loupe.zoom.in` (wheel up) or `view.loupe.zoom.out` (wheel down),
  cancelling any pending mouse click.
- When `Loupe.IsWheelScalingEnabled` is `false`, vertical wheel events fall
  through to the normal keymap bindings.
- Horizontal tilt wheel events continue to use normal keymap bindings.
- Pressing Escape (without modifiers, if not bound in the keymap) exits loupe
  mode before fullscreen exit when `Loupe.IsEscapeKeyEnabled` is `true`.

## Configuration schema (`[Loupe]` and `[Mouse]`)

`settings.toml` (version 1) gains two optional tables, written sparsely with
their upstream baseline sources:

### `[Loupe]` (`default_source = "neeview-46.3-loupe-config"`)

| Key | Type | Default | Validation |
| --- | --- | --- | --- |
| `IsLoupeCenter` | bool | `false` | boolean |
| `MinimumScale` | float | `1.0` | `1.0..=20.0`, `<= MaximumScale` |
| `MaximumScale` | float | `10.0` | `1.0..=20.0`, `>= MinimumScale` |
| `DefaultScale` | float | `2.0` | `MinimumScale..=MaximumScale` |
| `ScaleStep` | float | `1.0` | `0.1..=5.0` |
| `IsResetByRestart` | bool | `false` | boolean |
| `IsResetByPageChanged` | bool | `true` | boolean |
| `IsWheelScalingEnabled` | bool | `true` | boolean |
| `Speed` | float | `1.0` | `0.0..=10.0` |
| `IsEscapeKeyEnabled` | bool | `true` | boolean |
| `IsVisibleLoupeInfo` | bool | `true` | boolean |
| `IsBaseOnOriginal` | bool | `false` | boolean |

### `[Mouse]` (`default_source = "neeview-46.3-mouse-config"`)

| Key | Type | Default | Validation |
| --- | --- | --- | --- |
| `LongButtonDownMode` | enum | `Loupe` | `None` or `Loupe` |
| `LongButtonDownTime` | float (s) | `1.0` | `0.1..=2.0` |

In `settings.toml`, unimplemented upstream `LongButtonDownMode` values
(`AutoScroll`, `Repeat`) fail validation; during NeeView `UserSetting.json`
import (`StagedSettings::mouse`), they map to `None`. Every key is catalogued
on the Settings window's **Loupe** page and applies live to open readers.

## Transform, tile detail and OSD indicator

- The loupe overlay computes a pure device-space scale-and-translation affine
  map on top of the page's current view without mutating `ViewTransform` or
  `PanZoom`. Exiting restores the underlying zoom and pan verbatim.
- With `IsLoupeCenter = false`, the point under the cursor stays anchored under
  the cursor on entry; with `IsLoupeCenter = true`, it moves to the viewport
  centre. Pointer motion pans the magnified view scaled by `Speed`.
- With `IsBaseOnOriginal = true`, the displayed magnification `S` targets `S`
  relative to the page's original pixel size (`S / base_display_scale` relative
  to the current fitted view).
- In the direct tile path, applying the loupe transform directly to each page's
  `FittedPage` scales `View::source_to_device`, so `plan_frame` requests finer
  pyramid tiles (down to level 0) for crisp high-resolution inspection.
- While loupe is active and `IsVisibleLoupeInfo` is `true`, an upper-right OSD
  badge displays the current magnification formatted as `×{scale:.1}` (e.g.,
  `×2.0`) using `ColorToken::OsdForeground` over `theme.osd_over(canvas)`,
  satisfying WCAG 1.4.3 contrast across all built-in themes and canvas modes.
