# Reader theme verification

The goldens show the same original page from `fixtures/kill-test/sample.cbz`
with keyboard focus on the **System** icon of the theme toggle. The checked
theme is a filled ink tile with its icon in the surface colour. The toolbar
holds the title and position, the theme toggle, the page order, **Pages** and
**Settings**; the canvas is chosen in the settings window or with
`view.background.set` (#94). The page slider (#44) runs along the bottom, as
NeeView shows it by default. The sample book reads right to left, so its
first page puts the thumb at the right end, beside the page number. The reader starts in Dark, NeeView's default
`Theme.ThemeType`. **T** then moves to System and Light. The private sway has
no desktop portal, so GPUI reports a light OS appearance and System paints
the light theme.

![Dark reader theme](dark.png)

![System reader theme, following a light OS](system.png)

![Light reader theme](light.png)

A third reader starts in Dark with a `--settings` file that selects the Auto
canvas (`Background.BackgroundType = "Auto"`). The page's top-left pixel is
its paper colour, `#FFEDCA`. At the default intensity the canvas would take
it whole, but the Dark ink drawn on the canvas, such as the small loading
icon, would then fall below 3:1, so the clamp stops at `#8C8575`, the paper
hue at the darkest tone that still reads.

![Auto canvas under the Dark theme](auto.png)

The [page list goldens](../page-list/) come from the same session, plus a
second reader started with `--safe-theme`. **P** opens the list with keyboard
focus on page 1, the current page. Two **Down** presses move the keyboard
cursor to page 3, and the pointer rests on page 2. Each capture shows the
three row states side by side.

![Light page list](../page-list/light.png)

![Dark page list](../page-list/dark.png)

![Safe page list](../page-list/safe.png)

## Palette

Dark is a neutral slate with a slight cool tint. Light uses soft neutral
surfaces and never pure white. Canvases and surfaces have an OKLCH chroma of
0.0075 or less, and no colour exceeds 0.011.

| Token | Light | Dark |
| --- | --- | --- |
| Canvas (`colors.background`) | `#E2E4E7` | `#121417` |
| Surface (`osd.background`) | `#F3F4F6` | `#1D2023` |
| Ink (`colors.foreground`) | `#22262B` | `#E6E9EC` |

Toolbar borders, focus rings and fills use the ink at the fixed opacities in
`crates/lt-ui/src/reader/theme.rs`. The `chrome_contrast` test checks the
built-in themes on the themed canvas and on black and white. The Auto canvas
holds every one of these pairs, the page list's below and the ink on the bare
canvas at 3:1 for whatever page it follows (`crates/lt-ui/src/reader/canvas.rs`).
Configured Black and White colours are painted as chosen. It requires 4.5:1 for text and muted text
and 3:1 for focus outlines, hover outlines, the underline that marks the
open Pages button and the checked theme tile. The tile's icon is the surface
colour on the ink, the same pair as the text, so it reaches the text's ratio.
A one-pixel surface gap separates the tile from the focus or hover ring. Each pair is measured on the surface and the open-button
fill. Dividers, the diagnostic outline and the fills themselves are not
measured. The dividers and the outline are decorative.

Page list rows paint from the `list.*` tokens in
[RFC 92](../rfcs/0092-list-row-state-tokens.md). Each built-in theme sets
them as ink opacities:

| Row state | Paint | Light | Dark | Safe |
| --- | --- | ---: | ---: | ---: |
| Current page | fill | 0.09 | 0.10 | 0.20 |
| Current page | 3 px bar | 1 | 1 | 1 |
| Keyboard focus | 2 px outline | 0.60 | 0.50 | 0.60 |
| Hover | fill | 0.06 | 0.06 | 0.14 |
| Pressed | fill | 0.12 | 0.12 | 0.26 |

The page slider paints its thumb, focus outline and track fills from the
same tokens; RFC 92 lists them.

The current page's name is also medium weight. The resolver rejects a theme
whose bar or focus outline falls below 3:1 on the surface. The
`page_list_row_states_resolve_from_theme_tokens` test also requires 3:1 for
both on every row fill, and 4.5:1 for text and page numbers on every fill. The
fills need no 3:1 of their own. The bar marks the current page, and WCAG
1.4.11 does not cover hover or press.

## Reproduce the captures

With the repository's dev dependencies installed, build `lt-app` and run the
checker from the repository root. It requires sway, grim, xkbcli and an
available GL/Vulkan renderer.

```sh
cargo build --locked -p lt-app
uv run --locked python scripts/check-reader-themes-wayland.py \
  "${CARGO_TARGET_DIR:-target}/debug/lt-app" /tmp/leafturn-theme-captures \
  --goldens docs
```

The checker starts a private headless sway and verifies the reader's process
environment and window ownership. It then captures seven 1280×800 compositions:
the reader in Dark, System and Light, the page list in Light, Dark and Safe, and
the Auto canvas. Before each capture it waits until
the frame stops changing for half a second, so the focus ring and the fine
page level are on screen. The comparison allows a per-channel delta of 12,
with at most 0.3% of pixels outside that tolerance for font rasterization and
resampling.

To measure warm interactions at the PLAN §12 viewport, replace the
`--goldens` argument with `--size 2560x1440 --samples 30`. The checker
times a virtual keyboard event or atomic file replacement through the first
matching canvas pixel returned by grim. **T** steps from Light to Dark to
System; it times each step that changes the canvas and skips System to Light,
which repaints only the toggle. Each measurement includes compositor
and capture time. Raw samples and summary statistics go to `timings.json`.

## Recorded results

Linux Wayland, sway 1.12, Radeon 610M integrated graphics, Ryzen 9 9950X3D
restricted to four physical cores and a 16 GiB process-group memory limit.
The app ran from SSD at 2560×1440 and 60 Hz for timings. This is a local
approximation of the PLAN §12 reference profile.

| Interaction | Samples | p95 | Maximum | Budget |
| --- | ---: | ---: | ---: | ---: |
| Built-in switch | 30 | 33.27 ms | 33.41 ms | ≤50 ms |
| Hot reload | 30 | 50.51 ms | 50.72 ms | <100 ms |

All four 1280×800 goldens of that run passed, with the earlier two-way **T**
toggle. The safe page list golden was added later, with #92, and the System
golden with #93. The light ink and surface reach 13.83:1, dark reaches
13.43:1 and safe mode reaches 21:1. The resolver checks the same
combinations with each canvas override. The sample CBZ SHA-256 is
`28316de48c7ac03c1e6c927e7a2ab47d082d2dd34d3e5684b93cc3c70c47705b`.
