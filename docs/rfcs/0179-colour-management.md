# RFC 0179 · ICC/CICP colour management and SDR sRGB presentation pipeline

Issue [#179](https://github.com/poipoi300/leafturn/issues/179) · Implements
PLAN §5.3 tagged-source colour conversion to SDR sRGB for 1.0 without
double-converting on compositor-managed surfaces.

## Summary

Leafturn preserves embedded colour metadata (bounded ICC profiles, ITU-T H.273
CICP / NCLX tags, native bit depth, source colour model, and alpha mode) across
built-in, Wasm, and native-worker decoders, converts tagged pixels through
premultiplied linear sRGB light (`f32`) for orientation, resampling, and
effects, and encodes **once** to the presentation surface contract
(`PresentationSurface::CompositorManagedSrgb`).

Pure-Rust `moxcms` (`0.8.1`, `BSD-3-Clause OR Apache-2.0`) is adopted as the
colour management engine after accuracy and throughput evaluation against
Little CMS (`liblcms2 2.20`) and analytic reference transforms.

## Format provider contract (`wit/lt-format@1/format.wit` & `lt-format-api`)

`lt-format-api` and `wit/lt-format@1/format.wit` gain the following types and
limits (native worker wire `PROTOCOL_VERSION` bumped from `2` to `3`):

- `PixelFormat::Cmyk8` (`cmyk8`, 4 bytes/pixel, opaque): preserves raw
  `[C, M, Y, K]` ink channels from CMYK TIFF and CMYK/YCCK JPEG instead of
  destroying them with a decoder-side naive RGB approximation before ICC
  conversion.
- `ColorModel` (`rgb`, `gray`, `cmyk`): records the source colour model before
  any decoder RGBA expansion so grayscale ICC profiles apply accurately even
  when pixels travel as `Rgba8`.
- `Cicp { primaries: u8, transfer: u8, matrix: u8, full_range: bool }`:
  mirrors ITU-T H.273 / ISO/IEC 23091-2 code points (`cICP` in PNG, `nclx` in
  HEIF/AVIF).
- `ColorInfo { model, bit_depth, cicp, icc_oversized, icc_cap_bytes }`:
  attached to `Description.color`.
- **Bounded ICC byte caps**:
  - `MAX_ICC_PROFILE_BYTES = 2 MiB` (`2 << 20`): hard contract cap enforced in
    `Description::checked()`, `PngProvider::default()`, `ImageProvider::default()`,
    and `HeifProvider` (staying well under the 4 MiB wire ceiling).
  - `READER_MAX_ICC_PROFILE_BYTES = 1 MiB` (`1 << 20`): reader metadata cap in
    `PngProvider::reader()` and `ImageProvider::reader()`.
  - Every provider enforces its active cap **before** inflating or copying
    oversized ICC payloads (`png::Limits::bytes` in `lt-png`, bounded ISOBMFF
    `colr` box pre-scan + on-the-fly `free` masking in `lt-heif`, `Limits` in
    `lt-image`), drops oversized profiles safely without failing page decode,
    and records both `ColorInfo.icc_oversized = true` and `icc_cap_bytes` so
    `ColorWarning::OversizedIccProfile` reports the exact cap that fired.
- **HEIF/AVIF NCLX decoded-RGB normalization**: `libheif` (`v1_17`–`v1_23`)
  applies `matrix_coefficients` (YCbCr→RGB) and `full_range_flag`
  (narrow→full expansion) during `decode(..., RGB/RGBA, None)` while leaving
  `color_primaries` and `transfer_characteristics` unconverted. `HeifProvider`
  therefore emits `matrix = 0` (Identity) and `full_range = true` on decoded
  `Rgba8` frames so `lt-raster` converts primaries/transfer once without
  repeating narrow-range expansion.
- **CMYKA TIFF**: `PixelFormat::Rgba8` is never tagged with `ColorModel::Cmyk`;
  CMYKA TIFFs are rejected cleanly with `ProviderError::Unsupported`.

## SDR sRGB presentation pipeline (`lt-raster::color`)

1. **Unpremultiply before colour transform**: if `AlphaMode::Premultiplied`,
   straight channels are recovered before applying non-linear ICC/CICP curves
   or CLUTs, then re-multiplied in linear light.
2. **Working space**: pixels convert directly into `LinearRgbaImage`
   (premultiplied linear-light sRGB `[r * a, g * a, b * a, a]`, `f32`, D65
   primaries adapted to D50 PCS) using `RenderingIntent::RelativeColorimetric`.
   Resampling (mipmap pyramid generation, thumbnails) and EXIF orientation run
   in premultiplied linear light so transparent neighbours never introduce dark
   fringing and no intermediate 8-bit sRGB quantization occurs.
   Frames go through linear light a chunk at a time (#381), so no whole
   frame is ever held as `f32`. Each chunk is encoded as it arrives, and rows
   of linear light feed the pyramid's box filter. Orientation only moves
   pixels, so it is applied to whichever is smaller, the 8-bit output or the
   source frame, except that a pyramid's frame is turned upright before it is
   filtered. The thumbnail scaler averages in the frame's own orientation and
   turns its small result. `ColorPipeline::level_sprites_workspace` and its
   siblings give what a conversion holds beside the frame, and the reader
   reserves it.
3. **Single encode & double-conversion guard**: `LinearRgbaImage::encode_to_presentation`
   encodes **once** to `PresentationSurface::CompositorManagedSrgb` (straight
   sRGB BGRA8 for GPUI's `RenderImage` atlas). On compositor-managed SDR
   surfaces, Leafturn intentionally emits sRGB and lets the OS compositor apply
   the monitor profile so colours are never corrected twice.
4. **Fast path**: untagged RGB/Gray and canonical sRGB `Rgba8` sources without
   premultiplied alpha skip CMS overhead and use the exact `lt-raster::srgb`
   lookup/midpoint tables.

## Explicit fallback & conflict policy

All hostile, corrupt, oversized, untagged, and conflicting cases are handled
deterministically without panicking or OOMing:

| Condition | Policy | Diagnostic emitted |
| --- | --- | --- |
| Untagged RGB / Grayscale | Treat as sRGB (`srgb::decode` / identity) | None (`SourceTagKind::Untagged`) |
| Untagged CMYK | Subtractive fallback `R = (1-C)(1-K)` etc., converted into premultiplied linear sRGB | `ColorWarning::UntaggedCmykFallback` |
| ICC + CICP agree (within `0.04` linear & `0.025` sRGB across chromatic + mid-grey probes) | Apply CICP (RGB) / ICC with zero warning | None (`SourceTagKind::IccAndCicp`) |
| ICC + CICP disagree on RGB source (valid supported CICP) | **CICP takes precedence** (PNG 3rd Ed. §4.3.1 / ISO 23091-2) | `ColorWarning::ConflictingIccAndCicp { chosen: Cicp }` |
| ICC + CICP on CMYK source, or CICP unsupported/unspecified | **ICC takes precedence** (CICP does not describe CMYK) | `ColorWarning::ConflictingIccAndCicp { chosen: Icc }` or `UnsupportedCicp` |
| Oversized ICC (`> cap` or `icc_oversized = true`) | Drop ICC; fall back to CICP if valid, else untagged policy | `ColorWarning::OversizedIccProfile` |
| Corrupt / truncated ICC or CLUT/TRC bomb (`> 4 MB` CLUT or `> 16,384` TRC entries) | Reject via `moxcms::ParsingOptions`; fall back to CICP or untagged policy | `ColorWarning::CorruptIccProfile` |
| ICC colour space mismatches `ColorModel` (e.g. Gray ICC on RGB, RGB ICC on CMYK) | Ignore ICC; fall back to CICP or untagged policy | `ColorWarning::IncompatibleIccColorSpace` |
| CICP HDR transfer (PQ=16 or HLG=18) in 1.0 SDR | Luminance-preserving Reinhard SDR compression to `[0, 1]` | `ColorWarning::HdrToneMappedToSdr` |

## Engine evaluation: `moxcms 0.8.1` vs `liblcms2 2.20`

Evaluated on Linux x86_64 (release build, single-threaded, 1920×1080 = 2.07 MPix
full-gamut gradient ramp, mean of 5 iterations after warmup, converting into
linear sRGB `f32` under `RelativeColorimetric` intent):

| Profile | `moxcms 0.8.1` f32 | `moxcms 0.8.1` u8 | `liblcms2 2.20` (u8→f32) | Max linear diff vs `lcms2` | Max / mean 8-bit sRGB diff |
| --- | --- | --- | --- | --- | --- |
| sRGB IEC61966-2.1 | 10.77 ms (192.5 MP/s) | 1.95 ms (1063.8 MP/s) | 158.62 ms (13.1 MP/s) | 0.00011 | 0 / 0.0000 |
| Display P3 | 10.95 ms (189.4 MP/s) | 1.94 ms (1069.4 MP/s) | 170.34 ms (12.2 MP/s) | 0.00015 | 1 / 0.0075 |
| Adobe RGB (1998) | 11.02 ms (188.2 MP/s) | 1.96 ms (1059.3 MP/s) | 172.09 ms (12.0 MP/s) | 0.00015 | 1 / 0.0207 |
| Grayscale γ=2.2 | 1.53 ms (1352.8 MP/s) | 0.61 ms (3419.3 MP/s) | 143.44 ms (14.5 MP/s) | 0.00040 | 1 / 0.0443 |
| Grayscale γ=1.0 | 1.51 ms (1376.1 MP/s) | 0.61 ms (3410.9 MP/s) | 143.39 ms (14.5 MP/s) | 0.00040 | 1 / 0.0169 |
| Ghostscript `default_cmyk.icc` (187 KiB) | 14.83 ms (139.8 MP/s) | 9.48 ms (218.8 MP/s) | 297.73 ms (7.0 MP/s) | 0.02839 | 25 / 0.2080 |
| Krita `cmyk.icm` (962 KiB) | 15.23 ms (136.2 MP/s) | 9.44 ms (219.6 MP/s) | 298.42 ms (6.9 MP/s) | 0.04852 | 25 / 0.2754 |

*Note on CMYK tail error*: On primary and mid-tone CMYK swatches (`[0,0,0,0]`,
`[255,0,0,0]`, `[0,255,0,0]`, `[0,0,255,0]`, `[0,0,0,255]`, `[128,64,32,16]`)
`moxcms` matches `liblcms2` to 0–1 code value; the 0.21–0.28 mean error across
the 2M-pixel ramp reflects quadlinear vs tetrahedral 4D LUT interpolation, with
rare peak differences in deeply dark out-of-gamut corners amplified by the sRGB
toe slope.

**Decision: adopt `moxcms 0.8.1`**

- **Accuracy**: ≤1/255 max error vs `liblcms2 2.20` on all RGB and Grayscale
  matrix-shaper profiles, and 0.21–0.28/255 mean error on real-world CMYK LUT
  profiles; Display P3 and Adobe RGB match exact analytic Bradford D65→D50→D65
  matrices within ≤2/255.
- **Performance**: 15×–90× faster than `liblcms2` in float linear-light mode
  (136–1376 MP/s single-threaded), well inside Leafturn's still-page frame
  budgets.
- **Safety, licensing & packaging**: pure Rust (`BSD-3-Clause OR Apache-2.0`,
  already in `Cargo.lock` via `image` with zero new third-party crates, zero C
  FFI, and identical cross-platform builds on Linux, macOS, and Windows), plus
  built-in `ParsingOptions` resource caps (`max_profile_size`,
  `max_allowed_clut_size`, `max_allowed_trc_size`).

## File info diagnostics (`lt-ui::reader::file_info`)

`SpriteSource::color_diagnostics()` exposes `ColorDiagnostics` from every
decoded `LevelSprites` and `RegionSprites` pyramid. `ReaderView::file_info()`
and the right-docked `FileInfoPanel` — toggled via `panel.file-info.toggle`
(NeeView `ToggleVisibleFileInfo`, shortcut **I**), included in the **F6**
region focus ring with viewer key isolation, and clamped safely against narrow
viewports — present:

- File name, oriented dimensions, and non-square pixel aspect ratio.
- Colour format (`RGB` / `Grayscale` / `CMYK`, native bit depth, alpha mode).
- Source tag kind (`Untagged`, `ICC profile`, `CICP`, `ICC + CICP`), ICC
  profile description and byte size, and decoded CICP primaries / transfer /
  matrix / range.
- Active pipeline transform string and presentation surface contract.
- Accessible (`Role::Alert`) warning callouts for any fallback, conflict,
  corrupt, oversized, or mismatched colour metadata.
