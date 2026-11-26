//! ICC and CICP colour conversion through premultiplied linear sRGB light.

use std::sync::{Arc, LazyLock};

use lt_core::pyramid::{Pyramid, TileGrid};
use lt_format_api::{
    AlphaMode, Cicp, ColorInfo, ColorModel, Description, MAX_ICC_PROFILE_BYTES, PixelFormat,
};
use moxcms::{
    CicpColorPrimaries, CicpProfile, ColorProfile, DataColorSpace, Layout, MatrixCoefficients,
    ParsingOptions, ProfileText, RenderingIntent, TransferCharacteristics, TransformF32Executor,
    TransformOptions, curve_from_gamma,
};

use super::diagnostics::{
    ColorDiagnostics, ColorWarning, ConflictResolution, PresentationSurface, SourceTagKind,
    cicp_label,
};
use crate::image::{Bgra8Image, byte_len};
use crate::source::{LevelSprites, oriented_bgra};
use crate::srgb;

/// Strict ICC parser limits so hostile CLUT or TRC bombs fail fast without OOM.
const MAX_CLUT_BYTES: usize = 4_000_000;
const MAX_TRC_ENTRIES: usize = 16_384;
/// Encoded-sRGB channel difference above which ICC and CICP are treated as conflicting.
const CONFLICT_THRESHOLD_SRGB: f32 = 0.025;

/// Linear-light sRGB destination profile (D65 colorants adapted to D50 PCS, gamma 1.0).
static LINEAR_SRGB_PROFILE: LazyLock<ColorProfile> = LazyLock::new(|| {
    let mut profile = ColorProfile::new_srgb();
    let linear = curve_from_gamma(1.0);
    profile.red_trc = Some(linear.clone());
    profile.green_trc = Some(linear.clone());
    profile.blue_trc = Some(linear);
    profile.cicp = None;
    profile
});

/// Source colour metadata handed to [`ColorPipeline::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorMetadata<'a> {
    /// Colour model, native bit depth, CICP tag, and oversized-ICC flag.
    pub info: ColorInfo,
    /// Alpha interpretation of the decoded frame.
    pub alpha: AlphaMode,
    /// Embedded ICC profile bytes when present and within cap.
    pub icc_profile: Option<&'a [u8]>,
}

impl<'a> ColorMetadata<'a> {
    /// Extracts colour metadata from a validated provider [`Description`].
    #[must_use]
    pub fn from_description(description: &'a Description) -> Self {
        Self {
            info: description.color,
            alpha: description.alpha,
            icc_profile: description.icc_profile.as_deref(),
        }
    }

    /// Untagged 8-bit sRGB metadata with the given alpha mode.
    #[must_use]
    pub const fn untagged_srgb(alpha: AlphaMode) -> Self {
        Self {
            info: ColorInfo {
                model: ColorModel::Rgb,
                bit_depth: 8,
                cicp: None,
                icc_oversized: false,
                icc_cap_bytes: None,
            },
            alpha,
            icc_profile: None,
        }
    }
}

/// Premultiplied linear-light sRGB image (`[r * a, g * a, b * a, a]`).
///
/// Resampling, orientation, and effects operate in this space before encoding
/// once to the presentation surface contract.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearRgbaImage {
    width: u32,
    height: u32,
    pixels: Vec<[f32; 4]>,
}

impl LinearRgbaImage {
    /// Creates a premultiplied linear sRGB buffer from raw pixels.
    ///
    /// # Panics
    ///
    /// Panics when `pixels.len() != width * height`.
    #[must_use]
    pub fn from_raw(width: u32, height: u32, pixels: Vec<[f32; 4]>) -> Self {
        let expected = usize::try_from(u64::from(width) * u64::from(height))
            .expect("image pixel count fits usize");
        assert_eq!(pixels.len(), expected, "linear pixel count mismatch");
        Self {
            width,
            height,
            pixels,
        }
    }

    /// Width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Packed premultiplied linear-light `[r*a, g*a, b*a, a]` pixels.
    #[must_use]
    pub fn pixels(&self) -> &[[f32; 4]] {
        &self.pixels
    }

    /// Reads the premultiplied linear pixel at `(x, y)`.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        let index = usize::try_from(u64::from(y) * u64::from(self.width) + u64::from(x))
            .expect("pixel index fits usize");
        self.pixels[index]
    }

    /// Applies an EXIF orientation (1..=8; 0 or 1 is identity) directly in
    /// premultiplied linear light without an sRGB roundtrip.
    #[must_use]
    pub fn orient(self, orientation: u8) -> Self {
        let (w, h) = (self.width, self.height);
        if matches!(orientation, 0 | 1) || w == 0 || h == 0 {
            return self;
        }
        let (out_w, out_h) = if matches!(orientation, 5..=8) {
            (h, w)
        } else {
            (w, h)
        };
        let total =
            usize::try_from(u64::from(out_w) * u64::from(out_h)).expect("oriented count fits");
        let mut out = Vec::with_capacity(total);
        for dy in 0..out_h {
            for dx in 0..out_w {
                let (sx, sy) = match orientation {
                    2 => (w - 1 - dx, dy),
                    3 => (w - 1 - dx, h - 1 - dy),
                    4 => (dx, h - 1 - dy),
                    5 => (dy, dx),
                    6 => (dy, h - 1 - dx),
                    7 => (w - 1 - dy, h - 1 - dx),
                    8 => (w - 1 - dy, dx),
                    _ => (dx, dy),
                };
                out.push(self.pixel(sx, sy));
            }
        }
        Self {
            width: out_w,
            height: out_h,
            pixels: out,
        }
    }

    /// Halves the image with a 2×2 box filter directly in premultiplied linear light.
    #[must_use]
    pub fn downsample_2x(&self) -> Self {
        let width = self.width.div_ceil(2);
        let height = self.height.div_ceil(2);
        let total =
            usize::try_from(u64::from(width) * u64::from(height)).expect("downsampled count fits");
        let mut out = Vec::with_capacity(total);
        for y in 0..height {
            let rows = [2 * y, (2 * y + 1).min(self.height - 1)];
            for x in 0..width {
                let cols = [2 * x, (2 * x + 1).min(self.width - 1)];
                let mut sum = [0.0f32; 4];
                for &r in &rows {
                    for &c in &cols {
                        let p = self.pixel(c, r);
                        for ch in 0..4 {
                            sum[ch] += p[ch];
                        }
                    }
                }
                out.push(sum.map(|v| v * 0.25));
            }
        }
        Self {
            width,
            height,
            pixels: out,
        }
    }

    /// Encodes once from premultiplied linear sRGB to the requested presentation
    /// surface contract.
    #[must_use]
    pub fn encode_to_presentation(&self, surface: PresentationSurface) -> Bgra8Image {
        let mut bytes = Vec::with_capacity(byte_len(self.width, self.height));
        for &[r, g, b, a] in &self.pixels {
            if a <= 0.0 {
                bytes.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let inv = 1.0 / a;
            let sr = (r * inv).clamp(0.0, 1.0);
            let sg = (g * inv).clamp(0.0, 1.0);
            let sb = (b * inv).clamp(0.0, 1.0);
            let alpha_u8 = quantize_unit(a);
            match surface {
                PresentationSurface::CompositorManagedSrgb => {
                    bytes.extend_from_slice(&[
                        srgb::encode(sb),
                        srgb::encode(sg),
                        srgb::encode(sr),
                        alpha_u8,
                    ]);
                }
                PresentationSurface::LinearSrgb => {
                    bytes.extend_from_slice(&[
                        quantize_unit(sb),
                        quantize_unit(sg),
                        quantize_unit(sr),
                        alpha_u8,
                    ]);
                }
            }
        }
        Bgra8Image::from_raw(self.width, self.height, bytes)
    }
}

enum ActiveTransform {
    /// Source channels are already sRGB; decode via exact sRGB EOTF table.
    SrgbIdentity,
    /// `moxcms` f32 transform from RGB (3 channels) into linear sRGB (3 channels).
    RgbToLinearSrgb {
        executor: Arc<TransformF32Executor>,
        narrow_range: bool,
        hdr_tone_map: bool,
    },
    /// `moxcms` f32 transform from Gray (1 channel) into linear sRGB (3 channels).
    GrayToLinearSrgb(Arc<TransformF32Executor>),
    /// `moxcms` f32 transform from CMYK (4 channels) into linear sRGB (3 channels).
    CmykToLinearSrgb(Arc<TransformF32Executor>),
    /// Explicit subtractive fallback for untagged CMYK sources.
    UntaggedCmykFallback,
}

/// Resolved colour-management pipeline for one page or asset.
///
/// Thread-safe (`Send + Sync`) so tiled decoders (`RegionSprites`) can share
/// one resolved transform across worker threads.
pub struct ColorPipeline {
    alpha: AlphaMode,
    surface: PresentationSurface,
    transform: ActiveTransform,
    diagnostics: ColorDiagnostics,
}

impl std::fmt::Debug for ColorPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColorPipeline")
            .field("diagnostics", &self.diagnostics)
            .finish_non_exhaustive()
    }
}

impl ColorPipeline {
    /// Builds a colour pipeline targeting [`PresentationSurface::CompositorManagedSrgb`].
    #[must_use]
    pub fn sdr_srgb(metadata: ColorMetadata<'_>) -> Self {
        Self::new(metadata, PresentationSurface::CompositorManagedSrgb)
    }

    /// Resolves source colour tags against `surface` with deterministic fallback
    /// and conflict-resolution policies. Never panics on hostile or corrupt tags.
    #[must_use]
    pub fn new(metadata: ColorMetadata<'_>, surface: PresentationSurface) -> Self {
        let model = metadata.info.model;
        let alpha = metadata.alpha;
        let cicp = metadata.info.cicp;
        let icc_bytes = metadata.icc_profile.map(<[u8]>::len);
        let has_icc_tag = metadata.icc_profile.is_some() || metadata.info.icc_oversized;
        let source_tag = match (has_icc_tag, cicp.is_some()) {
            (false, false) => SourceTagKind::Untagged,
            (true, false) => SourceTagKind::Icc,
            (false, true) => SourceTagKind::Cicp,
            (true, true) => SourceTagKind::IccAndCicp,
        };

        let mut warnings = Vec::new();
        let mut icc_description = None;

        // 1. Validate & parse embedded ICC profile under strict resource bounds.
        let active_icc_cap = metadata
            .info
            .icc_cap_bytes
            .and_then(|cap| usize::try_from(cap).ok())
            .filter(|&cap| cap > 0)
            .map_or(MAX_ICC_PROFILE_BYTES, |cap| cap.min(MAX_ICC_PROFILE_BYTES));
        let mut parsed_icc: Option<(ColorProfile, String)> = None;
        if metadata.info.icc_oversized {
            warnings.push(ColorWarning::OversizedIccProfile {
                bytes: icc_bytes,
                max_bytes: active_icc_cap,
            });
        } else if let Some(bytes) = metadata.icc_profile {
            if bytes.len() > active_icc_cap {
                warnings.push(ColorWarning::OversizedIccProfile {
                    bytes: Some(bytes.len()),
                    max_bytes: active_icc_cap,
                });
            } else {
                let options = ParsingOptions {
                    max_profile_size: MAX_ICC_PROFILE_BYTES + 1,
                    max_allowed_clut_size: MAX_CLUT_BYTES,
                    max_allowed_trc_size: MAX_TRC_ENTRIES,
                };
                match ColorProfile::new_from_slice_with_options(bytes, options) {
                    Ok(profile) => {
                        let desc = extract_description(&profile)
                            .unwrap_or_else(|| "Unnamed ICC profile".into());
                        icc_description = Some(desc.clone());
                        if icc_matches_model(profile.color_space, model) {
                            parsed_icc = Some((profile, desc));
                        } else {
                            warnings.push(ColorWarning::IncompatibleIccColorSpace {
                                profile_space: format!("{:?}", profile.color_space),
                                source_model: model,
                            });
                        }
                    }
                    Err(error) => {
                        warnings.push(ColorWarning::CorruptIccProfile {
                            reason: format!("{error:?}"),
                        });
                    }
                }
            }
        }

        // 2. Build candidate ICC executor if we have a compatible ICC profile.
        let icc_candidate =
            parsed_icc.and_then(
                |(profile, desc)| match build_icc_transform(&profile, model) {
                    Ok(exec) => Some((exec, desc, profile.color_space)),
                    Err(reason) => {
                        warnings.push(ColorWarning::CorruptIccProfile { reason });
                        None
                    }
                },
            );

        // 3. Build candidate CICP executor when CICP is present.
        let cicp_candidate = cicp.and_then(|tag| match build_cicp_transform(tag) {
            Ok(built) => Some((built, tag)),
            Err(reason) => {
                warnings.push(ColorWarning::UnsupportedCicp { cicp: tag, reason });
                None
            }
        });

        // 4. Resolve authority (ICC vs CICP vs untagged fallback).
        let (transform, active_transform) = match (icc_candidate, cicp_candidate) {
            (Some((icc_exec, icc_desc, icc_space)), Some((cicp_built, tag))) => {
                if model == ColorModel::Cmyk {
                    warnings.push(ColorWarning::ConflictingIccAndCicp {
                        icc_summary: icc_desc.clone(),
                        cicp_summary: cicp_label(tag),
                        chosen: ConflictResolution::Icc,
                    });
                    (
                        icc_exec,
                        format!(
                            "ICC ({icc_desc}) → Premultiplied Linear sRGB → {}",
                            surface_short(surface)
                        ),
                    )
                } else {
                    let agrees =
                        transforms_agree(&icc_exec, cicp_built.executor.as_ref(), icc_space);
                    if !agrees {
                        warnings.push(ColorWarning::ConflictingIccAndCicp {
                            icc_summary: icc_desc,
                            cicp_summary: cicp_label(tag),
                            chosen: ConflictResolution::Cicp,
                        });
                    }
                    if cicp_built.hdr_tone_map {
                        warnings.push(ColorWarning::HdrToneMappedToSdr {
                            transfer: tag.transfer,
                        });
                    }
                    let summary = format!(
                        "CICP ({}) → Premultiplied Linear sRGB → {}",
                        cicp_label(tag),
                        surface_short(surface)
                    );
                    (
                        ActiveTransform::RgbToLinearSrgb {
                            executor: cicp_built.executor,
                            narrow_range: !tag.full_range,
                            hdr_tone_map: cicp_built.hdr_tone_map,
                        },
                        summary,
                    )
                }
            }
            (Some((icc_exec, icc_desc, _)), None) => {
                let summary = format!(
                    "ICC ({icc_desc}) → Premultiplied Linear sRGB → {}",
                    surface_short(surface)
                );
                (icc_exec, summary)
            }
            (None, Some((cicp_built, tag))) => {
                if model == ColorModel::Cmyk {
                    warnings.push(ColorWarning::UntaggedCmykFallback);
                    (
                        ActiveTransform::UntaggedCmykFallback,
                        format!(
                            "Fallback untagged CMYK → Premultiplied Linear sRGB → {}",
                            surface_short(surface)
                        ),
                    )
                } else {
                    if cicp_built.hdr_tone_map {
                        warnings.push(ColorWarning::HdrToneMappedToSdr {
                            transfer: tag.transfer,
                        });
                    }
                    if is_canonical_srgb_cicp(tag) {
                        (
                            ActiveTransform::SrgbIdentity,
                            format!(
                                "CICP sRGB → Premultiplied Linear sRGB → {}",
                                surface_short(surface)
                            ),
                        )
                    } else {
                        (
                            ActiveTransform::RgbToLinearSrgb {
                                executor: cicp_built.executor,
                                narrow_range: !tag.full_range,
                                hdr_tone_map: cicp_built.hdr_tone_map,
                            },
                            format!(
                                "CICP ({}) → Premultiplied Linear sRGB → {}",
                                cicp_label(tag),
                                surface_short(surface)
                            ),
                        )
                    }
                }
            }
            (None, None) => match model {
                ColorModel::Cmyk => {
                    warnings.push(ColorWarning::UntaggedCmykFallback);
                    (
                        ActiveTransform::UntaggedCmykFallback,
                        format!(
                            "Fallback untagged CMYK → Premultiplied Linear sRGB → {}",
                            surface_short(surface)
                        ),
                    )
                }
                ColorModel::Rgb | ColorModel::Gray => (
                    ActiveTransform::SrgbIdentity,
                    format!(
                        "sRGB default → Premultiplied Linear sRGB → {}",
                        surface_short(surface)
                    ),
                ),
            },
        };

        let diagnostics = ColorDiagnostics {
            source_model: model,
            bit_depth: metadata.info.bit_depth,
            alpha_mode: alpha,
            source_tag,
            icc_description,
            icc_bytes,
            cicp,
            active_transform,
            presentation_surface: surface,
            warnings,
        };

        Self {
            alpha,
            surface,
            transform,
            diagnostics,
        }
    }

    /// Structured diagnostics describing the source tags, active transform,
    /// presentation contract, and any fallback/conflict warnings.
    #[must_use]
    pub const fn diagnostics(&self) -> &ColorDiagnostics {
        &self.diagnostics
    }

    /// Whether this pipeline is an exact sRGB pass-through for straight/opaque RGBA8.
    #[must_use]
    pub const fn is_srgb_passthrough(&self, format: PixelFormat) -> bool {
        matches!(self.transform, ActiveTransform::SrgbIdentity)
            && matches!(self.surface, PresentationSurface::CompositorManagedSrgb)
            && matches!(format, PixelFormat::Rgba8)
            && !matches!(self.alpha, AlphaMode::Premultiplied)
    }

    /// Converts packed decoded pixels into a premultiplied linear-light sRGB image.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer length does not match `width * height` for
    /// `format`, or if `moxcms` rejects a row transform.
    pub fn to_linear(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: &[u8],
    ) -> Result<LinearRgbaImage, String> {
        let count = usize::try_from(u64::from(width) * u64::from(height))
            .map_err(|_| "image dimensions overflow usize".to_owned())?;
        let bpp = usize::try_from(format.bytes_per_pixel()).expect("bpp fits usize");
        let expected = count
            .checked_mul(bpp)
            .ok_or_else(|| "pixel byte count overflow".to_owned())?;
        if pixels.len() != expected {
            return Err(format!(
                "pixel buffer length {} does not match {}x{} {format:?} ({expected} bytes)",
                pixels.len(),
                width,
                height
            ));
        }

        let mut out = Vec::with_capacity(count);
        if count == 0 {
            return Ok(LinearRgbaImage {
                width,
                height,
                pixels: out,
            });
        }

        // Decode input format to normalized straight channels + linear alpha.
        let mut alphas = Vec::with_capacity(count);
        match &self.transform {
            ActiveTransform::SrgbIdentity => {
                decode_to_srgb_linear(format, self.alpha, pixels, &mut out);
                return Ok(LinearRgbaImage {
                    width,
                    height,
                    pixels: out,
                });
            }
            ActiveTransform::UntaggedCmykFallback => {
                if format != PixelFormat::Cmyk8 {
                    return Err(format!("expected Cmyk8 for CMYK fallback, got {format:?}"));
                }
                for &[c, m, y, k] in pixels.as_chunks::<4>().0 {
                    let cf = f32::from(c) / 255.0;
                    let mf = f32::from(m) / 255.0;
                    let yf = f32::from(y) / 255.0;
                    let kf = f32::from(k) / 255.0;
                    let inv_k = 1.0 - kf;
                    let sr = ((1.0 - cf) * inv_k).clamp(0.0, 1.0);
                    let sg = ((1.0 - mf) * inv_k).clamp(0.0, 1.0);
                    let sb = ((1.0 - yf) * inv_k).clamp(0.0, 1.0);
                    out.push([
                        srgb_to_linear_f32(sr),
                        srgb_to_linear_f32(sg),
                        srgb_to_linear_f32(sb),
                        1.0,
                    ]);
                }
                return Ok(LinearRgbaImage {
                    width,
                    height,
                    pixels: out,
                });
            }
            ActiveTransform::CmykToLinearSrgb(executor) => {
                if format != PixelFormat::Cmyk8 {
                    return Err(format!(
                        "expected Cmyk8 for CMYK ICC transform, got {format:?}"
                    ));
                }
                let mut src = Vec::with_capacity(count * 4);
                for &v in pixels {
                    src.push(f32::from(v) / 255.0);
                }
                let mut dst = vec![0.0f32; count * 3];
                executor
                    .transform(&src, &mut dst)
                    .map_err(|error| format!("CMYK ICC transform failed: {error:?}"))?;
                for rgb in dst.as_chunks::<3>().0 {
                    out.push([
                        sanitize_linear(rgb[0]),
                        sanitize_linear(rgb[1]),
                        sanitize_linear(rgb[2]),
                        1.0,
                    ]);
                }
                return Ok(LinearRgbaImage {
                    width,
                    height,
                    pixels: out,
                });
            }
            ActiveTransform::GrayToLinearSrgb(executor) => {
                let mut src = Vec::with_capacity(count);
                extract_gray_and_alpha(format, self.alpha, pixels, &mut src, &mut alphas);
                let mut dst = vec![0.0f32; count * 3];
                executor
                    .transform(&src, &mut dst)
                    .map_err(|error| format!("grayscale ICC transform failed: {error:?}"))?;
                for (rgb, alpha) in dst.as_chunks::<3>().0.iter().zip(alphas) {
                    out.push([
                        sanitize_linear(rgb[0]) * alpha,
                        sanitize_linear(rgb[1]) * alpha,
                        sanitize_linear(rgb[2]) * alpha,
                        alpha,
                    ]);
                }
                return Ok(LinearRgbaImage {
                    width,
                    height,
                    pixels: out,
                });
            }
            ActiveTransform::RgbToLinearSrgb {
                executor,
                narrow_range,
                hdr_tone_map,
            } => {
                let mut src = Vec::with_capacity(count * 3);
                extract_rgb_and_alpha(
                    format,
                    self.alpha,
                    *narrow_range,
                    pixels,
                    &mut src,
                    &mut alphas,
                );
                let mut dst = vec![0.0f32; count * 3];
                executor
                    .transform(&src, &mut dst)
                    .map_err(|error| format!("RGB colour transform failed: {error:?}"))?;
                for (rgb, alpha) in dst.as_chunks::<3>().0.iter().zip(alphas) {
                    let (r, g, b) = if *hdr_tone_map {
                        tone_map_hdr_to_sdr(rgb[0], rgb[1], rgb[2])
                    } else {
                        (
                            sanitize_linear(rgb[0]),
                            sanitize_linear(rgb[1]),
                            sanitize_linear(rgb[2]),
                        )
                    };
                    out.push([r * alpha, g * alpha, b * alpha, alpha]);
                }
            }
        }

        Ok(LinearRgbaImage {
            width,
            height,
            pixels: out,
        })
    }

    /// Converts decoded pixels through premultiplied linear light and encodes
    /// once to straight RGBA8 for tile sources that apply orientation separately.
    ///
    /// # Errors
    ///
    /// Returns an error when pixel byte length or transform execution fails.
    pub fn convert_to_rgba8(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        if self.is_srgb_passthrough(format) {
            return Ok(pixels);
        }
        let bgra = self
            .to_linear(width, height, format, &pixels)?
            .encode_to_presentation(self.surface);
        let mut rgba = bgra.into_raw();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        Ok(rgba)
    }

    /// Converts decoded pixels through premultiplied linear light, applies EXIF
    /// orientation, and encodes once to the presentation surface contract.
    ///
    /// # Errors
    ///
    /// Returns an error when pixel byte length or transform execution fails.
    pub fn convert_to_oriented_bgra(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: Vec<u8>,
        orientation: u8,
    ) -> Result<Bgra8Image, String> {
        if self.is_srgb_passthrough(format) {
            return Ok(oriented_bgra(width, height, pixels, orientation));
        }
        let linear = self.to_linear(width, height, format, &pixels)?;
        let oriented = linear.orient(orientation);
        Ok(oriented.encode_to_presentation(self.surface))
    }

    /// Converts decoded pixels and builds a full mipmap pyramid in premultiplied
    /// linear light, encoding each level once to the presentation surface.
    ///
    /// # Errors
    ///
    /// Returns an error when pixel byte length or transform execution fails.
    pub fn build_level_sprites(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: Vec<u8>,
        orientation: u8,
    ) -> Result<LevelSprites, String> {
        if self.is_srgb_passthrough(format) {
            return Ok(LevelSprites::from_rgba(width, height, pixels, orientation)
                .with_color_diagnostics(self.diagnostics.clone()));
        }
        let linear0 = self
            .to_linear(width, height, format, &pixels)?
            .orient(orientation);
        let pyramid = Pyramid::new(linear0.width(), linear0.height(), TileGrid::DEFAULT);
        let mut levels = Vec::with_capacity(usize::from(pyramid.top_level()) + 1);
        let mut current = linear0;
        for level in 0..=pyramid.top_level() {
            levels.push(current.encode_to_presentation(self.surface));
            if level < pyramid.top_level() {
                current = current.downsample_2x();
            }
        }
        Ok(LevelSprites::from_levels(pyramid, levels)
            .with_color_diagnostics(self.diagnostics.clone()))
    }
}

struct BuiltCicp {
    executor: Arc<TransformF32Executor>,
    hdr_tone_map: bool,
}

fn surface_short(surface: PresentationSurface) -> &'static str {
    match surface {
        PresentationSurface::CompositorManagedSrgb => "SDR sRGB",
        PresentationSurface::LinearSrgb => "Linear sRGB",
    }
}

fn is_canonical_srgb_cicp(cicp: Cicp) -> bool {
    cicp.primaries == 1 && cicp.transfer == 13 && cicp.full_range
}

fn icc_matches_model(space: DataColorSpace, model: ColorModel) -> bool {
    match model {
        ColorModel::Rgb => space == DataColorSpace::Rgb,
        ColorModel::Gray => matches!(space, DataColorSpace::Gray | DataColorSpace::Rgb),
        ColorModel::Cmyk => space == DataColorSpace::Cmyk,
    }
}

fn build_icc_transform(
    profile: &ColorProfile,
    model: ColorModel,
) -> Result<ActiveTransform, String> {
    let options = TransformOptions {
        rendering_intent: RenderingIntent::RelativeColorimetric,
        allow_use_cicp_transfer: false,
        prefer_fixed_point: false,
        ..TransformOptions::default()
    };
    let dst = &*LINEAR_SRGB_PROFILE;
    match profile.color_space {
        DataColorSpace::Rgb => {
            let executor = profile
                .create_transform_f32(Layout::Rgb, dst, Layout::Rgb, options)
                .map_err(|error| format!("{error:?}"))?;
            Ok(ActiveTransform::RgbToLinearSrgb {
                executor,
                narrow_range: false,
                hdr_tone_map: false,
            })
        }
        DataColorSpace::Gray => {
            let executor = profile
                .create_transform_f32(Layout::Gray, dst, Layout::Rgb, options)
                .map_err(|error| format!("{error:?}"))?;
            Ok(ActiveTransform::GrayToLinearSrgb(executor))
        }
        DataColorSpace::Cmyk if model == ColorModel::Cmyk => {
            // In moxcms, 4-channel CMYK uses Layout::Rgba.
            let executor = profile
                .create_transform_f32(Layout::Rgba, dst, Layout::Rgb, options)
                .map_err(|error| format!("{error:?}"))?;
            Ok(ActiveTransform::CmykToLinearSrgb(executor))
        }
        other => Err(format!("unsupported ICC colour space {other:?}")),
    }
}

fn build_cicp_transform(cicp: Cicp) -> Result<BuiltCicp, String> {
    let primaries = CicpColorPrimaries::try_from(cicp.primaries)
        .map_err(|_| format!("unknown CICP primaries {}", cicp.primaries))?;
    if matches!(
        primaries,
        CicpColorPrimaries::Reserved | CicpColorPrimaries::Unspecified
    ) {
        return Err(format!("unspecified/reserved primaries {}", cicp.primaries));
    }
    let transfer = TransferCharacteristics::try_from(cicp.transfer)
        .map_err(|_| format!("unknown CICP transfer {}", cicp.transfer))?;
    if matches!(
        transfer,
        TransferCharacteristics::Reserved
            | TransferCharacteristics::Unspecified
            | TransferCharacteristics::Smpte240
            | TransferCharacteristics::Log100
            | TransferCharacteristics::Log100sqrt10
            | TransferCharacteristics::Iec61966
            | TransferCharacteristics::Bt1361
            | TransferCharacteristics::Smpte428
    ) {
        return Err(format!("unsupported CICP transfer {}", cicp.transfer));
    }
    let matrix = MatrixCoefficients::try_from(cicp.matrix).unwrap_or(MatrixCoefficients::Identity);
    let profile = ColorProfile::new_from_cicp(CicpProfile {
        color_primaries: primaries,
        transfer_characteristics: transfer,
        matrix_coefficients: matrix,
        full_range: cicp.full_range,
    });
    let options = TransformOptions {
        rendering_intent: RenderingIntent::RelativeColorimetric,
        allow_use_cicp_transfer: true,
        prefer_fixed_point: false,
        ..TransformOptions::default()
    };
    let executor = profile
        .create_transform_f32(Layout::Rgb, &LINEAR_SRGB_PROFILE, Layout::Rgb, options)
        .map_err(|error| format!("{error:?}"))?;
    let hdr_tone_map = matches!(
        transfer,
        TransferCharacteristics::Smpte2084 | TransferCharacteristics::Hlg
    );
    Ok(BuiltCicp {
        executor,
        hdr_tone_map,
    })
}

fn transforms_agree(
    icc: &ActiveTransform,
    cicp: &TransformF32Executor,
    icc_space: DataColorSpace,
) -> bool {
    // Include in-gamut chromatic probes (so gamut differences between sRGB,
    // Display P3, Adobe RGB, and BT.2020 stay unclipped) plus primaries and mid-grey.
    const PROBES_RGB: [f32; 21] = [
        1.0, 0.0, 0.0, // red
        0.0, 1.0, 0.0, // green
        0.0, 0.0, 1.0, // blue
        0.75, 0.25, 0.25, // in-gamut red-biased
        0.25, 0.75, 0.25, // in-gamut green-biased
        0.25, 0.25, 0.75, // in-gamut blue-biased
        0.5, 0.5, 0.5, // mid-grey (transfer curve check)
    ];
    let mut cicp_out = [0.0f32; 21];
    let mut icc_out = [0.0f32; 21];
    let count = match (icc, icc_space) {
        (ActiveTransform::RgbToLinearSrgb { executor, .. }, DataColorSpace::Rgb) => {
            if cicp.transform(&PROBES_RGB, &mut cicp_out).is_err()
                || executor.transform(&PROBES_RGB, &mut icc_out).is_err()
            {
                return false;
            }
            21
        }
        (ActiveTransform::GrayToLinearSrgb(executor), DataColorSpace::Gray) => {
            // Compare neutral luminance probes for a Gray ICC profile.
            let gray_probes = [0.25f32, 0.5, 0.75, 1.0];
            let gray_rgb = [
                0.25f32, 0.25, 0.25, 0.5, 0.5, 0.5, 0.75, 0.75, 0.75, 1.0, 1.0, 1.0,
            ];
            if cicp.transform(&gray_rgb, &mut cicp_out[..12]).is_err()
                || executor
                    .transform(&gray_probes, &mut icc_out[..12])
                    .is_err()
            {
                return false;
            }
            12
        }
        _ => return false,
    };
    icc_out[..count]
        .iter()
        .zip(cicp_out[..count].iter())
        .all(|(&a, &b)| {
            if !a.is_finite() || !b.is_finite() {
                return false;
            }
            // Check both unclamped linear difference (catches out-of-gamut primary
            // shifts) and perceptual encoded sRGB difference (catches gamma/TRC shifts).
            let linear_close = (a - b).abs() <= 0.04;
            let ea = linear_to_srgb_f32(a.clamp(0.0, 1.0));
            let eb = linear_to_srgb_f32(b.clamp(0.0, 1.0));
            let encoded_close = (ea - eb).abs() <= CONFLICT_THRESHOLD_SRGB;
            linear_close && encoded_close
        })
}

fn extract_description(profile: &ColorProfile) -> Option<String> {
    let raw = match profile.description.as_ref()? {
        ProfileText::PlainString(s) => s.as_str(),
        ProfileText::Localizable(list) => list
            .iter()
            .find(|entry| entry.language.eq_ignore_ascii_case("en"))
            .or_else(|| list.first())
            .map(|entry| entry.value.as_str())?,
        ProfileText::Description(desc) => {
            if !desc.unicode_string.is_empty() {
                desc.unicode_string.as_str()
            } else if !desc.ascii_string.is_empty() {
                desc.ascii_string.as_str()
            } else {
                desc.mac_string.as_str()
            }
        }
    };
    let clean: String = raw.chars().filter(|c| !c.is_control()).take(120).collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn decode_to_srgb_linear(
    format: PixelFormat,
    alpha_mode: AlphaMode,
    pixels: &[u8],
    out: &mut Vec<[f32; 4]>,
) {
    match format {
        PixelFormat::Rgba8 => {
            for &[r, g, b, a_u8] in pixels.as_chunks::<4>().0 {
                let a = alpha_from_u8(a_u8, alpha_mode);
                let (sr, sg, sb) = unpremultiply_u8_if_needed(r, g, b, a, alpha_mode);
                out.push([
                    srgb_to_linear_f32(sr) * a,
                    srgb_to_linear_f32(sg) * a,
                    srgb_to_linear_f32(sb) * a,
                    a,
                ]);
            }
        }
        PixelFormat::Bgra8 => {
            for &[b, g, r, a_u8] in pixels.as_chunks::<4>().0 {
                let a = alpha_from_u8(a_u8, alpha_mode);
                let (sr, sg, sb) = unpremultiply_u8_if_needed(r, g, b, a, alpha_mode);
                out.push([
                    srgb_to_linear_f32(sr) * a,
                    srgb_to_linear_f32(sg) * a,
                    srgb_to_linear_f32(sb) * a,
                    a,
                ]);
            }
        }
        PixelFormat::Gray8 => {
            for &g in pixels {
                let lin = srgb::decode(g);
                out.push([lin, lin, lin, 1.0]);
            }
        }
        PixelFormat::Rgba16 => {
            for chunk in pixels.as_chunks::<8>().0 {
                let r = f32::from(u16::from_le_bytes([chunk[0], chunk[1]])) / 65535.0;
                let g = f32::from(u16::from_le_bytes([chunk[2], chunk[3]])) / 65535.0;
                let b = f32::from(u16::from_le_bytes([chunk[4], chunk[5]])) / 65535.0;
                let a = match alpha_mode {
                    AlphaMode::Opaque => 1.0,
                    _ => f32::from(u16::from_le_bytes([chunk[6], chunk[7]])) / 65535.0,
                };
                let (sr, sg, sb) = unpremultiply_f32_if_needed(r, g, b, a, alpha_mode);
                out.push([
                    srgb_to_linear_f32(sr) * a,
                    srgb_to_linear_f32(sg) * a,
                    srgb_to_linear_f32(sb) * a,
                    a,
                ]);
            }
        }
        PixelFormat::Cmyk8 => {
            for &[c, m, y, k] in pixels.as_chunks::<4>().0 {
                let inv_k = 1.0 - f32::from(k) / 255.0;
                let sr = ((1.0 - f32::from(c) / 255.0) * inv_k).clamp(0.0, 1.0);
                let sg = ((1.0 - f32::from(m) / 255.0) * inv_k).clamp(0.0, 1.0);
                let sb = ((1.0 - f32::from(y) / 255.0) * inv_k).clamp(0.0, 1.0);
                out.push([
                    srgb_to_linear_f32(sr),
                    srgb_to_linear_f32(sg),
                    srgb_to_linear_f32(sb),
                    1.0,
                ]);
            }
        }
    }
}

fn extract_rgb_and_alpha(
    format: PixelFormat,
    alpha_mode: AlphaMode,
    narrow_range: bool,
    pixels: &[u8],
    src_rgb: &mut Vec<f32>,
    alphas: &mut Vec<f32>,
) {
    let expand = |v: f32| {
        if narrow_range {
            ((v - 16.0 / 255.0) * (255.0 / 219.0)).clamp(0.0, 1.0)
        } else {
            v
        }
    };
    match format {
        PixelFormat::Rgba8 => {
            for &[r, g, b, a_u8] in pixels.as_chunks::<4>().0 {
                let a = alpha_from_u8(a_u8, alpha_mode);
                let (sr, sg, sb) = unpremultiply_u8_if_needed(r, g, b, a, alpha_mode);
                src_rgb.extend_from_slice(&[expand(sr), expand(sg), expand(sb)]);
                alphas.push(a);
            }
        }
        PixelFormat::Bgra8 => {
            for &[b, g, r, a_u8] in pixels.as_chunks::<4>().0 {
                let a = alpha_from_u8(a_u8, alpha_mode);
                let (sr, sg, sb) = unpremultiply_u8_if_needed(r, g, b, a, alpha_mode);
                src_rgb.extend_from_slice(&[expand(sr), expand(sg), expand(sb)]);
                alphas.push(a);
            }
        }
        PixelFormat::Gray8 => {
            for &g in pixels {
                let v = expand(f32::from(g) / 255.0);
                src_rgb.extend_from_slice(&[v, v, v]);
                alphas.push(1.0);
            }
        }
        PixelFormat::Rgba16 => {
            for chunk in pixels.as_chunks::<8>().0 {
                let r = f32::from(u16::from_le_bytes([chunk[0], chunk[1]])) / 65535.0;
                let g = f32::from(u16::from_le_bytes([chunk[2], chunk[3]])) / 65535.0;
                let b = f32::from(u16::from_le_bytes([chunk[4], chunk[5]])) / 65535.0;
                let a = match alpha_mode {
                    AlphaMode::Opaque => 1.0,
                    _ => f32::from(u16::from_le_bytes([chunk[6], chunk[7]])) / 65535.0,
                };
                let (sr, sg, sb) = unpremultiply_f32_if_needed(r, g, b, a, alpha_mode);
                src_rgb.extend_from_slice(&[expand(sr), expand(sg), expand(sb)]);
                alphas.push(a);
            }
        }
        PixelFormat::Cmyk8 => {
            for &[c, m, y, k] in pixels.as_chunks::<4>().0 {
                let inv_k = 1.0 - f32::from(k) / 255.0;
                src_rgb.extend_from_slice(&[
                    ((1.0 - f32::from(c) / 255.0) * inv_k).clamp(0.0, 1.0),
                    ((1.0 - f32::from(m) / 255.0) * inv_k).clamp(0.0, 1.0),
                    ((1.0 - f32::from(y) / 255.0) * inv_k).clamp(0.0, 1.0),
                ]);
                alphas.push(1.0);
            }
        }
    }
}

fn extract_gray_and_alpha(
    format: PixelFormat,
    alpha_mode: AlphaMode,
    pixels: &[u8],
    src_gray: &mut Vec<f32>,
    alphas: &mut Vec<f32>,
) {
    match format {
        PixelFormat::Gray8 => {
            for &g in pixels {
                src_gray.push(f32::from(g) / 255.0);
                alphas.push(1.0);
            }
        }
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => {
            for &[c0, _, _, a_u8] in pixels.as_chunks::<4>().0 {
                let a = alpha_from_u8(a_u8, alpha_mode);
                let g = f32::from(c0) / 255.0;
                let straight = if alpha_mode == AlphaMode::Premultiplied && a > 0.0 {
                    (g / a).clamp(0.0, 1.0)
                } else if alpha_mode == AlphaMode::Premultiplied {
                    0.0
                } else {
                    g
                };
                src_gray.push(straight);
                alphas.push(a);
            }
        }
        PixelFormat::Rgba16 => {
            for chunk in pixels.as_chunks::<8>().0 {
                let g = f32::from(u16::from_le_bytes([chunk[0], chunk[1]])) / 65535.0;
                let a = match alpha_mode {
                    AlphaMode::Opaque => 1.0,
                    _ => f32::from(u16::from_le_bytes([chunk[6], chunk[7]])) / 65535.0,
                };
                let straight = if alpha_mode == AlphaMode::Premultiplied && a > 0.0 {
                    (g / a).clamp(0.0, 1.0)
                } else if alpha_mode == AlphaMode::Premultiplied {
                    0.0
                } else {
                    g
                };
                src_gray.push(straight);
                alphas.push(a);
            }
        }
        PixelFormat::Cmyk8 => {
            for &[_, _, _, k] in pixels.as_chunks::<4>().0 {
                src_gray.push(1.0 - f32::from(k) / 255.0);
                alphas.push(1.0);
            }
        }
    }
}

fn alpha_from_u8(a: u8, mode: AlphaMode) -> f32 {
    match mode {
        AlphaMode::Opaque => 1.0,
        AlphaMode::Straight | AlphaMode::Premultiplied => f32::from(a) / 255.0,
    }
}

fn unpremultiply_u8_if_needed(r: u8, g: u8, b: u8, alpha: f32, mode: AlphaMode) -> (f32, f32, f32) {
    unpremultiply_f32_if_needed(
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        alpha,
        mode,
    )
}

fn unpremultiply_f32_if_needed(
    r: f32,
    g: f32,
    b: f32,
    alpha: f32,
    mode: AlphaMode,
) -> (f32, f32, f32) {
    if mode != AlphaMode::Premultiplied {
        return (r, g, b);
    }
    if alpha <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let inv = 1.0 / alpha;
    (
        (r * inv).clamp(0.0, 1.0),
        (g * inv).clamp(0.0, 1.0),
        (b * inv).clamp(0.0, 1.0),
    )
}

fn sanitize_linear(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Simple luminance-preserving Reinhard SDR compression for HDR transfers.
fn tone_map_hdr_to_sdr(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let r = if r.is_finite() { r.max(0.0) } else { 0.0 };
    let g = if g.is_finite() { g.max(0.0) } else { 0.0 };
    let b = if b.is_finite() { b.max(0.0) } else { 0.0 };
    let max_c = r.max(g).max(b);
    if max_c <= 1.0 {
        return (r, g, b);
    }
    let scale = 1.0 / (1.0 + max_c);
    (
        (r * scale).clamp(0.0, 1.0),
        (g * scale).clamp(0.0, 1.0),
        (b * scale).clamp(0.0, 1.0),
    )
}

#[allow(clippy::cast_possible_truncation)]
fn srgb_to_linear_f32(encoded: f32) -> f32 {
    let e = f64::from(encoded.clamp(0.0, 1.0));
    let linear = if e <= 0.040_45 {
        e / 12.92
    } else {
        ((e + 0.055) / 1.055).powf(2.4)
    };
    linear as f32
}

#[allow(clippy::cast_possible_truncation)]
fn linear_to_srgb_f32(linear: f32) -> f32 {
    let l = f64::from(linear.clamp(0.0, 1.0));
    let encoded = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    encoded as f32
}

fn quantize_unit(v: f32) -> u8 {
    let scaled = (v * 255.0).round().clamp(0.0, 255.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let code = scaled as u8;
    code
}
