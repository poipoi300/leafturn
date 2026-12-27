# RFC 0178 · Image effects

Issue [#178](https://github.com/poipoi300/leafturn/issues/178) adds NeeView
46.3's 14 image effects: one parameter schema and effect graph, a CPU
reference in `lt-raster`, an offscreen WGSL pipeline in `lt-fx`, the
`EffectProfiles` settings table, five commands and the Effects panel. The
upstream reference is NeeView 46.3 at
`686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa`: `NeeView/Effects/`, the shaders
under `NeeView/Effects/Shaders/`, `EffectProfileCollection.cs`,
`PageFrames/EffectPanel.cs` and the Blend SDK effects the units bind, with
WPF's `BlurEffect` for blur.

## Schema

`lt_core::effect` holds the schema, which has no dependencies. Every
consumer starts from it:

- `EffectType` lists the 14 effects in upstream order, numbered 1 to 14 as
  upstream stores them. Upstream's `None` (0) is a layer without an effect.
- `Effect` holds one effect and its typed parameters. Each parameter keeps
  upstream's property name, range and default. `Effect::set` accepts a value
  as a settings file holds it, and `Effect::edit` applies it as upstream's
  setters do: clamped to its range and rounded to five decimal places
  (`AppMath.Round`). Moving Level's black or white point keeps its centre at
  the same relative position, as upstream's setter does.
- `EffectStack` (`ImageEffectConfig`) holds a master switch, off by default,
  and one to ten layers, listed top first. A new layer goes on top. Each
  layer has its own switch, on by default, and an effect or none.
- `EffectStack::chain` resolves a stack into an `EffectChain`, the passes to
  run in order. A stack that is off gives an empty chain; otherwise every
  enabled layer with an effect runs, bottom layer first, because upstream
  nests each layer's WPF effect around the next (`EffectPanel`). Every pass
  is sanitized: a number is clamped, a non-finite one takes its default and
  Colorize keeps two to ten points, so no value reaches a renderer outside
  this contract.
- `EffectCache` (`EffectUnitCache`) remembers the parameters an effect type
  last had in a layer. Switching a layer to a type restores them, unless
  another layer shows that type, which starts it from its defaults.
  Changing the type switches the layer on. The cache lasts for a reader
  window's session.

Display, export and print evaluate the same `EffectChain` with a
`RenderScale`: the device pixels per logical pixel, which blur radii follow
as WPF scales them by the transform to the device, and the output pixels per
device pixel, which is 1 at full resolution and a third for the reader's
preview. Export and print at the source's size use `RenderScale::UNIT`.

| Effect | Parameter (label) | Range, panel step | Default |
| --- | --- | --- | --- |
| Level | `Black`, `White` | 0 to 1, 0.01 | 0, 1 |
| | `Center` | 0 to 1, 0.01 | 0.5 |
| | `Minimum` (Min), `Maximum` (Max) | 0 to 1, 0.01 | 0, 1 |
| Hsv | `Hue` | 0 to 360, 1 | 0 |
| | `Saturation`, `Value` (Brightness) | −1 to 1, 0.01 | 0, 0 |
| ColorSelect | `Hue` | 0 to 360, 1 | 15 |
| | `Range` | 0 to 1, 0.01 | 0.1 |
| | `Curve` | 0 to 0.2, 0.005 | 0.1 |
| Colorize | `Points` (Control points) | 2 to 10 points of `{Color, Strength}`, strength 0 to 10, 0.1 | `#FF000000` 3, `#FF4B0082` 1, `#FFCD5C5C` 1, `#FFF5DEB3` 1, `#FFF0F8FF` 1 |
| | `LuminanceWeight` | 0 to 1, 0.01 | 1 |
| Blur | `Radius` | 0 to 100, 1 | 5 |
| Bloom | `BaseIntensity`, `BaseSaturation` | 0 to 4, 0.05 | 1, 1 |
| | `BloomIntensity`, `BloomSaturation` | 0 to 4, 0.05 | 1.25, 1 |
| | `Threshold` | 0 to 1, 0.01 | 0.25 |
| Monochrome | `Color` | `#AARRGGBB` | `#FFFFFFFF` |
| ColorTone | `DarkColor`, `LightColor` | `#AARRGGBB` | `#FF338000`, `#FFFFE580` |
| | `ToneAmount`, `Desaturation` | 0 to 1, 0.01 | 0.5, 0.5 |
| Sharpen | `Amount` | 0 to 4, 0.05 | 2 |
| | `Height` | 0 to 2, 0.05 | 0.5 |
| Embossed | `Color` | `#AARRGGBB` | `#FF808080` |
| | `Amount` | −5 to 5, 0.1 | 3 |
| | `Height` | 0 to 5, 0.1 | 1 |
| Pixelate | `Pixelation` | 0 to 1, 0.01 | 0.75 |
| Magnify | `Center` | point, each coordinate 0 to 1, 0.01 | (0.5, 0.5) |
| | `Amount`, `InnerRadius`, `OuterRadius` | 0 to 1, 0.01 | 0.5, 0.2, 0.4 |
| Ripple | `Center` | point, 0 to 1, 0.01 | (0.5, 0.5) |
| | `Frequency`, `Phase` | 0 to 100, 1 | 40, 10 |
| | `Magnitude` | 0 to 1, 0.01 | 0.1 |
| Swirl | `Center` | point, 0 to 1, 0.01 | (0.5, 0.5) |
| | `TwistAmount` | −50 to 50, 1 | 10 |

The ranges are upstream's `PropertyRange` attributes. The steps are the
panel's.

## Profiles

`EffectProfiles` (`EffectProfileCollection`) keeps the profiles in the order
they were made and `IdCounter`, the last id handed out, modulo 65535. The
profile with id 0 is the default profile; it has no name of its own (a
collection that names it is invalid), shows as "Default" and can be neither
renamed nor deleted, and a collection is never empty. A new profile gets the
first free id after the counter, from 1 to 65535 and starting over past it,
so it never takes id 0; a counter below 0 counts as 0. A collection keeps at
most 64 profiles, a limit upstream lacks: the panel lists every profile at
once, and a settings file is untrusted. A file with more fails the load
before its entries are read, and the panel's New and Duplicate buttons are
unavailable at the limit. A new profile is called "Profile 1", and a copy
takes its source's name; either is numbered upward until no profile shows it
(`CreateUniqueName`). Deleting the profile in use moves to the next profile,
or the previous one when it was last. Stepping through profiles wraps at
either end (`GetNext`).

A book selects its profile by `BookSetting.EffectProfileId`, with the
policies RFC 0001 gives that key. A book whose profile no longer exists uses
the first, as `ResolveSelectedProfile` does, and records it. Upstream copies
the selected profile into a live `ImageEffect` configuration and back on
every switch and save. Leafturn edits the selected profile in place, so the
profiles are the only copy, and an edit shows at once in every window whose
book uses that profile. Upstream's profiles also carry custom size, trim,
dot keeping, resize filter and grid settings, which their own ledger rows
track.

### `settings.toml`

The `EffectProfiles` table (`default_source =
"neeview-46.3-effect-profile-collection-config"`) keeps NeeView's property
names. Its baseline is one default profile with the default stack, and the
writer leaves out the keys that match it:

```toml
[EffectProfiles]
default_source = "neeview-46.3-effect-profile-collection-config"
IdCounter = 1

[[EffectProfiles.Profiles]]
Id = 0
Name = ""

[EffectProfiles.Profiles.ImageEffect]
IsEnabled = false

[[EffectProfiles.Profiles.ImageEffect.Layers]]
IsEnabled = true
EffectType = "None"

[[EffectProfiles.Profiles]]
Id = 1
Name = "Profile 1"

[EffectProfiles.Profiles.ImageEffect]
IsEnabled = true

[[EffectProfiles.Profiles.ImageEffect.Layers]]
IsEnabled = true
EffectType = "Swirl"
Effect = { Center = { X = 0.5, Y = 0.5 }, TwistAmount = 10.0 }
```

`EffectType` is an effect's upstream name or `"None"`, and a layer without an
effect has no `Effect`. Numbers may be written as integers or floats.
Colours are `#AARRGGBB` strings, points `{ X, Y }` tables and Colorize's
control points `{ Color, Strength }` tables. A key the effect lacks, a value
of the wrong kind or out of its range, a duplicate id, or a stack without one
to ten layers is a settings issue, reported as RFC 0001's validation
describes, and the table falls back to its baseline. The settings window
does not list the table; the Effects panel edits it.

## Commands

| ID | NeeView name | Default key | Argument | Message |
| --- | --- | --- | --- | --- |
| `effect.toggle` | `ToggleEffect` | Ctrl+E | toggle | "Effects on" or "Effects off" |
| `effect.profile.next` | `NextEffectProfile` | | | "Effect profile: name" |
| `effect.profile.previous` | `PrevEffectProfile` | | | "Effect profile: name" |
| `effect.profile.set` | `SetEffectProfile` | | profile id, default 0 | "Effect profile: name" |
| `panel.effects.toggle` | `ToggleVisibleEffectInfo` | E | toggle | |

`effect.toggle` switches the master switch of the book's profile, and its
checkmark follows it. `effect.profile.set` is available only for an id that
exists, as upstream's `CanExecute` asks. RFC 0001 lists the IDs.

## The Effects panel

`panel.effects.toggle` docks the panel beside the history panel; in a window
too narrow for every open panel, as the 570 px minimum is for two of them,
a panel that would pass the left edge slides back to it over its neighbours,
so each stays on screen and the canvas is never negative. F6 visits the
panel after the history panel, and `window.focus.reader` with its panels
closed closes it too. It shows
the profile's switch; the profiles as a radio group, with buttons that add,
copy and delete one; the layers, top first, as a list box, each with a check
that switches it, and buttons that add, move and remove one; and the
selected layer's switch, its effect as a radio group of None and the 14
types, a Reset button and a control per parameter. A number is a spin button
between steppers: the arrows step it, Page Up and Page Down take ten steps,
and Home and End go to its ends. A colour is a radio group of 16 named
swatches, with an imported colour no swatch shows listed after them, and
the arrows, Home and End reach that colour as the group's last choice. The
checked swatch has a heavy edge; the keyboard's ring is drawn around the
checked swatch of the focused group, and around the group itself only when
none is checked. A point
is two numbers, X and Y. Colorize shows each control point's colour and
strength, and buttons that add a point after the last or remove the last.
Escape closes the panel and gives the page the keyboard; Enter and Space
activate the focused control and never reach the viewer's bindings.

## Working space and sampling

Effects work on sRGB-encoded values from 0 to 1, as WPF hands them to its
pixel shaders; nothing is linearized. Colour effects read straight colour and
keep the source's alpha, except where the upstream shader works otherwise:
Colorize multiplies in its gradient's alpha, Monochrome its colour's, and
Bloom reads and writes premultiplied colour, running its formula on alpha
too. Spatial effects sample premultiplied
colour bilinearly at texel centres with edges clamped; Blur reads
transparent black beyond the edges. Every pass writes straight BGRA8, each
channel rounded as `floor(clamp(v, 0, 1) × 255 + 0.5)`. Spatial passes and
Bloom, which work in premultiplied colour, leave a pixel without coverage
transparent black; the other colour passes keep the colour under zero alpha.
Constants are computed once in `f64` and narrowed to `f32`, as WPF narrows
every double it passes to a shader. Both renderers evaluate in `f32`,
interpolate bilinearly by hand, and read sine, cosine and the exponential
from the same definitions (`libm` on the CPU).
An angle is reduced to `fract(a / 2π + 0.5) × 2π − π` before its sine and
cosine. The spatial offsets of Magnify, Ripple and Swirl are measured from a
centre in pixels, so they are exact at the centre on every device. A render
scale component that is not a positive finite number counts as 1.

In the reader, a book whose profile has passes is drawn through the CPU
compositor, and the chain runs over the whole view, margins included, as
NeeView's `EffectPanel` wraps the scroll viewer: effect coordinates span the
view, and a blur spreads into the margins. The compositor shows a third-
resolution preview at once and the full resolution once the view rests.

## Formulas

`c` is a pixel's colour, `a` its alpha, `(u, v)` its centre in image
fractions, `(w, h)` the image size and `S(u, v)` a premultiplied bilinear
sample. `grey(c) = 0.3r + 0.59g + 0.11b`, the Blend SDK's weights.
`rgb_to_hsv` and `hsv_to_rgb` are lolengine's branch-free conversions, which
NeeView's shaders use.

1. **Level** (`LevelEffect.fx`): `t = saturate((c − Black) / (White −
   Black))`, then the bias `t × (1 − p) / p` below the centre `p` and
   `(t − p) × p / (1 − p) + (1 − p)` above it, then `Min + (Max − Min) ×
   bias`, per channel. When the points meet, values above them are white and
   the rest black, as the shader's infinities saturate. At centre 1 the
   point at White is white, the curve's continuous limit, where the shader
   divides zero by zero.
2. **HSV** (`HsvEffect.fx`): the hue turns by `Hue / 360`. Saturation and
   value move towards 0 by `−amount` when the amount is negative, and towards
   1 by `amount × x` otherwise, clamped.
3. **Color select** (`ColorSelectEffect.fx`): with the hue distance `d` from
   `Hue / 360` on the colour wheel, saturation is multiplied by
   `cos(θ) × 0.5 + 0.5`, where `θ = clamp((d − Range / 2) × 3.14 / Curve, 0,
   3.14)`, with the shaders' own 3.14. A zero curve is a hard edge.
4. **Colorize** (`Colorize.fx`): the BT.709 luma `y` looks up a 256 × 1
   gradient baked from the points (`CreateLutBrush`: each pair of stops owns a
   span proportional to the mean of their strengths, at least 0.01, and eases
   along a quadratic through (0, 0), (0.5, s1 / (s0 + s1)) and (1, 1)),
   sampled bilinearly with edges clamped. The result moves towards the
   colour with the gradient's chroma and the source's luma by
   `LuminanceWeight`, and the gradient's alpha multiplies the source's. A
   strength outside 0 to 10 counts as the nearest end, and one that is not a
   number as 1.
5. **Blur** (WPF `BlurEffect`): the radius is `Radius` truncated, scaled in
   `f32` by the render scale, truncated again and capped at 100. A radius of
   0 copies the image. The weights are Gaussian with a standard deviation of
   radius / 3, each narrowed to `f32`; the narrowed weights of all 2r + 1
   taps are summed in `f64` and the remainder to 1 is shared equally among
   them. The image is blurred across each row and then down each column, in
   premultiplied colour.
6. **Bloom** (Blend SDK `Bloom.ps`): the bloom is `saturate((c − Threshold) /
   (1 − Threshold))`. Bloom and base each take their saturation, `grey + (x −
   grey) × saturation`, and intensity, and the result is `base × (1 −
   saturate(bloom)) + bloom`. A threshold of 1 leaves no bloom. The shader
   runs every step on alpha as well, with `grey` taken from the colour. It
   reads the premultiplied sample WPF hands it, and WPF reads its result as
   premultiplied with each channel clamped to 0..1. So a base intensity below
   1, or a saturation that lowers alpha, fades the page as well as darkening
   it, as in NeeView.
7. **Monochrome** (Blend SDK `Monochrome.ps`): `grey(c) × Color` with alpha
   `a × Color.a`. WPF works premultiplied, so the colour's alpha cancels out
   of the straight result, and a colour with no alpha leaves nothing.
8. **Color tone** (Blend SDK `ColorTone.ps`): the colour lit by
   `LightColor` is desaturated by `Desaturation` towards its grey, then moved
   by `ToneAmount` towards `lerp(DarkColor, LightColor, grey)`.
9. **Sharpen** (NeeView's `Sharpen.fx`): `c + (S(uv − o) − S(uv + o)) ×
   Amount`, with the diagonal offset `o = Height × 0.001` in image fractions,
   NeeView's binding coefficient. The centre keeps its alpha.
10. **Embossed** (`Embossed.fx`): `Color − relief(S(uv − o)) + relief(S(uv +
    o))`, with `relief(p) = Amount × (g + r) + Amount × b / 3` (the shipped
    shader divides only blue) and `o = Height × 0.001`. The centre keeps its
    alpha, and a pixel without coverage is transparent black: the shader's
    result is premultiplied, so the base colour does not show there.
11. **Pixelate** (`Pixelate.fx`): bricks are square in image fractions and
    span `1 / (1 − p)` device pixels of the image's larger side at any render
    resolution, with `p = Pixelation`, or 0.999 when Pixelation is 1 or
    more. Odd rows shift by half a brick, an upstream quirk Leafturn keeps,
    and a brick shows the sample at its centre.
12. **Magnify** (Blend SDK `Magnify.ps`): within `InnerRadius` of the
    centre the image is magnified by `1 / (1 − Amount)`; across the ring to
    `OuterRadius` the sample blends back to the pixel along `(cos(π t) + 1) /
    2`. Radii at or below zero become 0.0001, and an outer radius inside the
    inner one moves just outside it, as the shader's guards do.
13. **Ripple** (Blend SDK `Ripple.ps`): with the distance `d` from the
    centre and the angle `Frequency × d + Phase`, the sample moves along the
    radius by `Magnitude × sin × (1 − d)²`, and its colour is shaded by
    `saturate(cos × (1 − d)²) × 0.2 + 0.8`. The shader's direction is
    undefined at the centre itself; Leafturn points it along +x.
14. **Swirl** (Blend SDK `Swirl.ps`): the offset from the centre turns by
    `TwistAmount × d`.

### Deviations from NeeView

- WPF hands its pixel shaders premultiplied colour, and the colour shaders of
  NeeView and the Blend SDK read it as if it were straight; Level, for one,
  multiplies alpha in a second time. Leafturn's colour effects read straight
  colour, so a partly transparent pixel, a scaled page's anti-aliased edge
  among them, keeps the hue and brightness NeeView darkens or shifts. Opaque
  pixels come out the same. Bloom is the exception: its result is
  premultiplied, so it reads the premultiplied sample as upstream does, and
  colour hidden under zero alpha stays hidden.
- Bloom's premultiplied result can be brighter than its alpha allows, which
  WPF composites as added light. Straight BGRA8 cannot hold that, so the
  straight colour stops at 1.
- WPF's default Performance bias, which NeeView keeps, adds each group of
  blur taps into an 8-bit target. Leafturn keeps the row pass in `f32`, as
  WPF's Quality bias does, and rounds once at the end. Upstream's result
  scatters around Leafturn's by a few codes.
- The degenerate cases Level, Color select, Bloom, Monochrome and Ripple
  define above follow the limit the shader's infinities or saturation reach,
  where upstream's pixel is undefined.

## Tolerance contract

The CPU reference is the oracle. Its goldens are the 14
`*_effect_matches_golden` tests in `lt-raster`, whose pixels come from an
independent `float32` NumPy port of the formulas above, written from the
upstream shaders rather than from Leafturn's code. The WGSL pipeline must
match it on every adapter within these bounds, measured as the largest
difference over all pixels in 8-bit codes between premultiplied channels
(`code × alpha / 255`) and between alphas. `effect_gpu.rs` checks each
effect on two images, a hashed one with every pixel unlike its neighbours
and alphas from opaque to transparent, and a smooth scene with an alpha
ramp, at default and edge parameters.

| Effect | Tolerance | RTX 5090 | Ryzen iGPU |
| --- | --- | --- | --- |
| Level | 1 | 0.00 | 0.00 |
| HSV | 1 | 0.00 | 0.00 |
| Color select | 1 | 0.75 | 0.00 |
| Colorize | 1 | 0.72 | 0.72 |
| Blur | 1 | 0.85 | 0.85 |
| Bloom | 1 | 0.35 | 0.77 |
| Monochrome | 1 | 1.00 | 1.00 |
| Color tone | 1 | 0.00 | 0.00 |
| Sharpen | 1 | 1.00 | 1.00 |
| Embossed | 1 | 1.00 | 1.00 |
| Pixelate | 1 | 0.98 | 0.98 |
| Magnify | 2 | 0.74 | 1.00 |
| Ripple | 2 | 1.00 | 1.00 |
| Swirl | 2 | 1.00 | 1.00 |

One code covers the last rounding of values both renderers compute in
`f32`. The warps get two because a GPU's sine, cosine and square root are not
correctly rounded: a sample coordinate one ulp away moves bilinear weights
between neighbours that the hashed image makes unlike. A chain of passes
stays within 2 codes of the reference when each pass starts from the
reference's previous output, and a chain of 12 blurs within 3.

## Offscreen pipeline and budget

`lt_fx::effect::EffectRenderer` runs a chain on the GPU in `Bgra8Unorm`
textures. Each effect is one fragment pass; blur is two, across into an
`Rgba32Float` target and then down. The source is uploaded once and passes
ping-pong between two targets. The last target is copied with padded rows
into a ring of mapped staging buffers, and `finish` copies the rows into the
caller's image. Passes are finished in submission order; a full ring, an
out-of-order ticket and a target in use are errors. A failed wait or mapping
retires its pass, so the passes after it still finish, and `apply_chain`,
which waits for its own pass, needs no other pass pending. Without an
adapter `EffectRenderer::new` fails.

The reader does not draw through `lt-fx` yet. It runs the CPU reference over
the view on four threads, so the budget below binds the GPU path, not what
the reader shows today. Moving the display onto `EffectRenderer`, with the
CPU reference as its fallback, is a follow-up.

The budget is one effect pass with its readback at 2560 × 1440, from
submission until the pixels are in CPU memory: p95 at most 4 ms on a
discrete GPU. Integrated GPUs share memory bandwidth with the CPU; their
timings are recorded and do not bind. The two tests below upload a 1440p
scene once and time each effect at its defaults, and Blur at radius 100, over
5 warm-up and 120 measured passes. On a discrete adapter,
`effect_passes_take_the_gpu_under_the_1440p_budget` holds the GPU's own time
for a pass, read from timestamp queries, to the budget on every run. The
time until the pixels are in CPU memory also counts the host's mapping,
copying and scheduling, which a debug build, coverage instrumentation or a
busy machine stretch whatever the GPU does. So
`effect_passes_meet_the_1440p_budget`, which holds that time to the budget,
is ignored by default and run as a release benchmark:
`cargo test --release -p lt-fx --test integration -- effect_gpu:: --ignored --nocapture`.
A software adapter runs the same passes at 160 × 90 and records nothing.

### Measurements

Release build, wgpu 30.0.1, Vulkan, Linux 7.3 on a 32-thread Ryzen 9 9950X3D,
five runs per adapter, interleaved, with the one-minute load average between
4.4 and 9.0 at the start of each run. Times are milliseconds; each cell gives
the median of the five runs' statistic, with the five runs' range for the
p95. An earlier set at a load near 1.5, before Bloom read premultiplied
colour, gave the same GPU times and p50s within 0.02 ms on the RTX 5090.

**NVIDIA GeForce RTX 5090** (`DiscreteGpu`, PCI 0x2B85, driver 620.70.06):

| Effect | GPU pass p95 | Pass + readback p50 | Pass + readback p95 (range) |
| --- | --- | --- | --- |
| Level | 0.010 | 0.82 | 0.94 (0.87–1.62) |
| HSV | 0.010 | 0.82 | 0.91 (0.85–1.84) |
| Color select | 0.011 | 0.82 | 0.90 (0.85–1.41) |
| Colorize | 0.011 | 0.83 | 0.94 (0.83–2.37) |
| Blur, radius 5 | 0.064 | 0.87 | 1.02 (0.92–1.49) |
| Bloom | 0.010 | 0.82 | 0.92 (0.88–1.20) |
| Monochrome | 0.009 | 0.82 | 0.89 (0.86–1.36) |
| Color tone | 0.010 | 0.82 | 0.90 (0.84–1.83) |
| Sharpen | 0.022 | 0.83 | 0.90 (0.88–1.46) |
| Embossed | 0.016 | 0.82 | 0.89 (0.89–1.64) |
| Pixelate | 0.012 | 0.82 | 0.88 (0.86–1.54) |
| Magnify | 0.011 | 0.82 | 0.95 (0.88–2.68) |
| Ripple | 0.013 | 0.84 | 0.97 (0.86–1.46) |
| Swirl | 0.012 | 0.83 | 1.05 (0.89–1.84) |
| Blur, radius 100 | 0.83 | 1.66 | 1.85 (1.76–2.53) |

Every effect meets the budget in every run; the worst p95 of any run is
2.68 ms. The readback of 14.7 MB bounds the pass: at about 0.8 ms, it is more
than 90% of every default effect's time.

**AMD Radeon Graphics of the Ryzen 9 9950X3D** (`IntegratedGpu`, RADV
RAPHAEL_MENDOCINO, PCI 0x13C0, Mesa 26.2.7):

| Effect | GPU pass p95 | Pass + readback p50 | Pass + readback p95 (range) |
| --- | --- | --- | --- |
| Level | 0.91 | 2.23 | 2.58 (2.43–4.68) |
| HSV | 1.07 | 2.42 | 2.71 (2.60–6.08) |
| Color select | 1.16 | 2.58 | 2.91 (2.68–5.26) |
| Colorize | 1.03 | 2.34 | 2.64 (2.56–4.96) |
| Blur, radius 5 | 8.29 | 9.26 | 10.32 (9.06–14.47) |
| Bloom | 1.27 | 2.68 | 3.37 (2.79–4.89) |
| Monochrome | 0.62 | 1.95 | 2.28 (2.06–5.27) |
| Color tone | 0.72 | 2.09 | 2.49 (2.31–4.51) |
| Sharpen | 1.99 | 3.35 | 3.74 (3.58–6.22) |
| Embossed | 1.98 | 3.37 | 3.63 (3.52–5.45) |
| Pixelate | 1.27 | 2.67 | 2.89 (2.81–4.86) |
| Magnify | 1.36 | 2.69 | 2.97 (2.93–5.87) |
| Ripple | 2.25 | 3.06 | 4.49 (3.18–5.00) |
| Swirl | 2.18 | 3.02 | 4.19 (2.98–4.97) |
| Blur, radius 100 | 116.32 | 109.28 | 118.35 (110.62–125.29) |

The integrated GPU meets the budget for the colour effects and for Sharpen,
Embossed, Pixelate and Magnify. Ripple and Swirl go just over, at 4.49 and
4.19 ms, with GPU times 38% and 51% above the quieter set's, a sign that the
GPU was shared. Its blur, one fragment pass per direction reading 2r + 1
texels, is over even at radius 5 and far over at large radii. A
compute-shader blur that shares loaded rows across a workgroup is the
follow-up for integrated GPUs.

## Ledger rows

Each `effect.<Type>` row is to be held by the CPU golden that pins its
formula: `effect.Level` by `test:lt-raster::level_effect_matches_golden`, and
in the same way `effect.Hsv`, `effect.ColorSelect`, `effect.Colorize`,
`effect.Blur`, `effect.Bloom`, `effect.Monochrome`, `effect.ColorTone`,
`effect.Sharpen`, `effect.Embossed`, `effect.Pixelate`, `effect.Magnify`,
`effect.Ripple` and `effect.Swirl` by `hsv_`, `color_select_`, `colorize_`,
`blur_`, `bloom_`, `monochrome_`, `color_tone_`, `sharpen_`, `embossed_`,
`pixelate_`, `magnify_`, `ripple_` and `swirl_effect_matches_golden`. The
ledger change that lists these tests on the rows is separate from this RFC;
until it lands, the rows list no tests.
