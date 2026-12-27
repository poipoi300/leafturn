//! Pixel-accuracy, hostile-input, and end-to-end decoder tests for the
//! `lt-raster` ICC / CICP colour management pipeline (issue #179).

use std::borrow::Cow;
use std::io::Cursor;

use lt_format_api::{
    AlphaMode, ByteSource, Cicp, ColorInfo, ColorModel, DecodeRequest, DecodeTarget,
    FormatProvider, FrameBuf, MAX_ICC_PROFILE_BYTES, OutputContract, PixelFormat,
    READER_MAX_ICC_PROFILE_BYTES, ReadError,
};
use lt_image::ImageProvider;
use lt_png::PngProvider;
use lt_raster::color::{
    ColorMetadata, ColorPipeline, ColorWarning, ConflictResolution, PresentationSurface,
    SourceTagKind,
};
use lt_raster::source::SpriteSource;
use lt_raster::srgb;
use lt_raster::thumbnail::{ThumbnailPolicy, render_color_managed};
use moxcms::{
    ColorProfile, DataColorSpace, LocalizableString, LutMultidimensionalType, LutStore,
    LutWarehouse, Matrix3d, ProfileClass, ProfileText, RenderingIntent, Vector3d, WHITE_POINT_D50,
    curve_from_gamma,
};

struct MemorySource(Vec<u8>);

impl ByteSource for MemorySource {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let start = usize::try_from(offset).unwrap().min(self.0.len());
        let count = buf.len().min(self.0.len() - start);
        buf[..count].copy_from_slice(&self.0[start..start + count]);
        Ok(count)
    }
}

fn srgb_eotf(code: u8) -> f64 {
    let v = f64::from(code) / 255.0;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_oetf(linear: f64) -> u8 {
    let l = linear.clamp(0.0, 1.0);
    let e = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let code = (e * 255.0).round().clamp(0.0, 255.0) as u8;
    code
}

/// Exact analytic Display P3 (D65) -> linear sRGB (D65) 3x3 matrix.
fn analytic_p3_to_srgb([r, g, b]: [u8; 3]) -> [u8; 3] {
    let lr = srgb_eotf(r);
    let lg = srgb_eotf(g);
    let lb = srgb_eotf(b);
    let sr = 1.224_940_2 * lr - 0.224_940_2 * lg;
    let sg = -0.042_057_0 * lr + 1.042_057_0 * lg;
    let sb = -0.019_637_6 * lr - 0.078_636_0 * lg + 1.098_273_6 * lb;
    [srgb_oetf(sr), srgb_oetf(sg), srgb_oetf(sb)]
}

/// Exact analytic Adobe RGB 1998 (D65, gamma 563/256) -> linear sRGB (D65) 3x3 matrix.
fn analytic_adobe_rgb_to_srgb([r, g, b]: [u8; 3]) -> [u8; 3] {
    const GAMMA: f64 = 563.0 / 256.0;
    let lr = (f64::from(r) / 255.0).powf(GAMMA);
    let lg = (f64::from(g) / 255.0).powf(GAMMA);
    let lb = (f64::from(b) / 255.0).powf(GAMMA);
    let sr = 1.398_355_5 * lr - 0.398_355_5 * lg;
    let sg = 1.000_000_0 * lg;
    let sb = -0.042_938_3 * lg + 1.042_938_3 * lb;
    [srgb_oetf(sr), srgb_oetf(sg), srgb_oetf(sb)]
}

fn assert_rgb_close(actual_bgra: [u8; 4], expected_rgb: [u8; 3], tolerance: u8, label: &str) {
    let actual_rgb = [actual_bgra[2], actual_bgra[1], actual_bgra[0]];
    for ch in 0..3 {
        let diff = actual_rgb[ch].abs_diff(expected_rgb[ch]);
        assert!(
            diff <= tolerance,
            "{label}: channel {ch} actual={actual_rgb:?} expected={expected_rgb:?} (diff {diff} > {tolerance})"
        );
    }
}

/// Builds a synthetic ICC v4 CMYK profile whose 4D CLUT encodes a calibrated
/// press model (distinct from naive `(1-C)(1-K)` so tests prove the LUT runs).
fn synthetic_cmyk_icc_bytes() -> Vec<u8> {
    let mut profile = ColorProfile::default();
    profile.pcs = DataColorSpace::Xyz;
    profile.color_space = DataColorSpace::Cmyk;
    profile.profile_class = ProfileClass::OutputDevice;
    profile.rendering_intent = RenderingIntent::Perceptual;
    profile.white_point = WHITE_POINT_D50.to_xyzd();
    profile.description = Some(ProfileText::Localizable(vec![LocalizableString::new(
        "en".into(),
        "US".into(),
        "Synthetic Press CMYK".into(),
    )]));

    // Build a 2x2x2x2 4D CLUT mapping CMYK corners -> XYZ D50 (u16 encoded with
    // ICC PCS XYZ scale 32768.0). Apply a calibrated press tint (dot-gain + warm
    // cyan) that differs visibly from naive CMYK->sRGB.
    let srgb_to_d50 = ColorProfile::new_srgb().rgb_to_xyz_matrix();
    let mut clut = Vec::with_capacity(16 * 3);
    for c in 0..2u8 {
        for m in 0..2u8 {
            for y in 0..2u8 {
                for k in 0..2u8 {
                    let cf = f64::from(c);
                    let mf = f64::from(m);
                    let yf = f64::from(y);
                    let kf = f64::from(k);
                    // Calibrated ink absorption matrix (press cyan retains ~20% red,
                    // press magenta retains ~15% green, black reaches 0.02 floor).
                    let inv_k = 1.0 - 0.98 * kf;
                    let lr = ((1.0 - 0.80 * cf) * (1.0 - 0.10 * mf) * inv_k).clamp(0.0, 1.0);
                    let lg = ((1.0 - 0.12 * cf) * (1.0 - 0.85 * mf) * inv_k).clamp(0.0, 1.0);
                    let lb = ((1.0 - 0.15 * mf) * (1.0 - 0.88 * yf) * inv_k).clamp(0.0, 1.0);
                    let x = srgb_to_d50.v[0][0] * lr
                        + srgb_to_d50.v[0][1] * lg
                        + srgb_to_d50.v[0][2] * lb;
                    let yz = srgb_to_d50.v[1][0] * lr
                        + srgb_to_d50.v[1][1] * lg
                        + srgb_to_d50.v[1][2] * lb;
                    let z = srgb_to_d50.v[2][0] * lr
                        + srgb_to_d50.v[2][1] * lg
                        + srgb_to_d50.v[2][2] * lb;
                    let enc = |v: f64| {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let u = (v * 32768.0).round().clamp(0.0, 65535.0) as u16;
                        u
                    };
                    clut.extend_from_slice(&[enc(x), enc(yz), enc(z)]);
                }
            }
        }
    }
    let mba = LutMultidimensionalType {
        num_input_channels: 4,
        num_output_channels: 3,
        grid_points: [2, 2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        clut: Some(LutStore::Store16(clut)),
        b_curves: vec![curve_from_gamma(1.0); 3],
        m_curves: vec![curve_from_gamma(1.0); 3],
        a_curves: vec![curve_from_gamma(1.0); 4],
        matrix: Matrix3d::IDENTITY,
        bias: Vector3d::default(),
    };
    let warehouse = LutWarehouse::Multidimensional(mba);
    profile.lut_a_to_b_perceptual = Some(warehouse.clone());
    profile.lut_a_to_b_colorimetric = Some(warehouse);
    profile.encode().expect("synthetic CMYK ICC encodes")
}

fn encode_png_with_tags(
    width: u32,
    height: u32,
    color_type: png::ColorType,
    pixels: &[u8],
    icc: Option<Vec<u8>>,
    cicp: Option<[u8; 4]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut info = png::Info::with_size(width, height);
    info.color_type = color_type;
    info.bit_depth = png::BitDepth::Eight;
    info.icc_profile = icc.map(Cow::Owned);
    let mut writer = png::Encoder::with_info(&mut out, info)
        .unwrap()
        .write_header()
        .unwrap();
    if let Some(tag) = cicp {
        writer.write_chunk(png::chunk::cICP, &tag).unwrap();
    }
    writer.write_image_data(pixels).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn display_p3_and_adobe_rgb_icc_profiles_match_analytic_reference_without_double_conversion() {
    let p3_icc = ColorProfile::new_display_p3().encode().unwrap();
    let p3_pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Opaque,
        icc_profile: Some(&p3_icc),
    });
    assert!(!p3_pipeline.diagnostics().has_warnings());
    assert_eq!(
        p3_pipeline.diagnostics().icc_description.as_deref(),
        Some("Display P3")
    );
    assert_eq!(
        p3_pipeline.diagnostics().presentation_surface,
        PresentationSurface::CompositorManagedSrgb
    );

    let p3_swatches: [[u8; 3]; 5] = [
        [255, 0, 0],
        [0, 255, 0],
        [180, 90, 70],
        [90, 180, 70],
        [128, 128, 128],
    ];
    let p3_rgba: Vec<u8> = p3_swatches
        .iter()
        .flat_map(|&[r, g, b]| [r, g, b, 255])
        .collect();
    let p3_bgra = p3_pipeline
        .convert_to_oriented_bgra(5, 1, PixelFormat::Rgba8, p3_rgba, 0)
        .unwrap();
    for (x, &swatch) in p3_swatches.iter().enumerate() {
        let expected = analytic_p3_to_srgb(swatch);
        assert_rgb_close(
            p3_bgra.pixel(u32::try_from(x).unwrap(), 0),
            expected,
            2,
            &format!("Display P3 {swatch:?}"),
        );
    }
    // Verify wide-gamut in-gamut red-orange visibly increases saturation in sRGB
    // relative to raw untagged values (confirming the P3->sRGB transform ran).
    assert!(
        p3_bgra.pixel(2, 0)[2] > 180,
        "P3 red channel expands into sRGB"
    );

    // Verify no double conversion: encoding to LinearSrgb vs CompositorManagedSrgb
    // differs by exactly one sRGB OETF.
    let p3_linear = ColorPipeline::new(
        ColorMetadata {
            info: ColorInfo::default(),
            alpha: AlphaMode::Opaque,
            icc_profile: Some(&p3_icc),
        },
        PresentationSurface::LinearSrgb,
    )
    .to_linear(1, 1, PixelFormat::Rgba8, &[180, 90, 70, 255])
    .unwrap();
    let single_encoded =
        p3_linear.encode_to_presentation(PresentationSurface::CompositorManagedSrgb);
    assert_eq!(single_encoded.pixel(0, 0), p3_bgra.pixel(2, 0));
    let expected_mid_grey = [128, 128, 128];
    assert_rgb_close(p3_bgra.pixel(4, 0), expected_mid_grey, 1, "P3 mid-grey");

    // Adobe RGB (1998)
    let adobe_icc = ColorProfile::new_adobe_rgb().encode().unwrap();
    let adobe_pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Opaque,
        icc_profile: Some(&adobe_icc),
    });
    assert!(!adobe_pipeline.diagnostics().has_warnings());
    assert_eq!(
        adobe_pipeline.diagnostics().icc_description.as_deref(),
        Some("Adobe RGB 1998")
    );
    let adobe_swatches: [[u8; 3]; 4] =
        [[0, 255, 0], [180, 120, 60], [60, 180, 80], [128, 128, 128]];
    let adobe_rgba: Vec<u8> = adobe_swatches
        .iter()
        .flat_map(|&[r, g, b]| [r, g, b, 255])
        .collect();
    let adobe_bgra = adobe_pipeline
        .convert_to_oriented_bgra(4, 1, PixelFormat::Rgba8, adobe_rgba, 0)
        .unwrap();
    for (x, &swatch) in adobe_swatches.iter().enumerate() {
        let expected = analytic_adobe_rgb_to_srgb(swatch);
        assert_rgb_close(
            adobe_bgra.pixel(u32::try_from(x).unwrap(), 0),
            expected,
            2,
            &format!("Adobe RGB {swatch:?}"),
        );
    }
    // Adobe RGB (180, 120, 60) has wider red/green primaries: red shifts noticeably
    // higher in sRGB than 180.
    assert!(adobe_bgra.pixel(1, 0)[2] > 190);
}

#[test]
fn srgb_and_grayscale_icc_profiles_convert_accurately() {
    let srgb_icc = ColorProfile::new_srgb().encode().unwrap();
    let srgb_pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Opaque,
        icc_profile: Some(&srgb_icc),
    });
    assert!(!srgb_pipeline.diagnostics().has_warnings());
    let srgb_bgra = srgb_pipeline
        .convert_to_oriented_bgra(
            2,
            1,
            PixelFormat::Rgba8,
            vec![255, 128, 64, 255, 10, 200, 30, 255],
            0,
        )
        .unwrap();
    assert_rgb_close(srgb_bgra.pixel(0, 0), [255, 128, 64], 1, "sRGB swatch 0");
    assert_rgb_close(srgb_bgra.pixel(1, 0), [10, 200, 30], 1, "sRGB swatch 1");

    // Linear grayscale ICC (gamma = 1.0): code 128 (~0.502 linear) maps to sRGB 188!
    let linear_gray_icc = ColorProfile::new_gray_with_gamma(1.0).encode().unwrap();
    let gray_pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo {
            model: ColorModel::Gray,
            bit_depth: 8,
            cicp: None,
            icc_oversized: false,
            icc_cap_bytes: None,
        },
        alpha: AlphaMode::Opaque,
        icc_profile: Some(&linear_gray_icc),
    });
    assert!(!gray_pipeline.diagnostics().has_warnings());
    let gray_bgra = gray_pipeline
        .convert_to_oriented_bgra(1, 1, PixelFormat::Rgba8, vec![128, 128, 128, 255], 0)
        .unwrap();
    assert_rgb_close(
        gray_bgra.pixel(0, 0),
        [188, 188, 188],
        1,
        "Linear gray 128 -> sRGB 188",
    );
}

#[test]
fn tagged_and_untagged_cmyk_tiff_end_to_end_follow_icc_and_fallback_policies() {
    let cmyk_icc = synthetic_cmyk_icc_bytes();

    // 1. Tagged CMYK TIFF decoded through ImageProvider::reader()
    let mut tagged_tiff = Cursor::new(Vec::new());
    {
        let mut encoder = tiff::encoder::TiffEncoder::new(&mut tagged_tiff).unwrap();
        let mut img = encoder
            .new_image::<tiff::encoder::colortype::CMYK8>(2, 1)
            .unwrap();
        img.encoder()
            .write_tag(tiff::tags::Tag::IccProfile, cmyk_icc.as_slice())
            .unwrap();
        // Pure cyan (255, 0, 0, 0) and pure white (0, 0, 0, 0)
        img.write_data(&[255, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    }
    let mut session = ImageProvider::reader()
        .open(Box::new(MemorySource(tagged_tiff.into_inner())))
        .unwrap();
    let desc = session.describe().unwrap();
    assert_eq!(desc.format, PixelFormat::Cmyk8);
    assert_eq!(desc.color.model, ColorModel::Cmyk);
    let contract = OutputContract::for_request(&desc, 0, DecodeTarget::Full, 16).unwrap();
    let mut sink = FrameBuf::new(contract);
    session
        .decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut sink,
        )
        .unwrap();
    let frame = sink.finish().unwrap();

    let tagged_pipeline = ColorPipeline::sdr_srgb(ColorMetadata::from_description(&desc));
    assert!(!tagged_pipeline.diagnostics().has_warnings());
    assert_eq!(
        tagged_pipeline.diagnostics().icc_description.as_deref(),
        Some("Synthetic Press CMYK")
    );
    let tagged_bgra = tagged_pipeline
        .convert_to_oriented_bgra(2, 1, frame.shape.format, frame.pixels, 0)
        .unwrap();
    // Calibrated press cyan retains ~20% linear red -> sRGB red ~124 (whereas naive CMYK gives 0!).
    let cyan_rgb = [
        tagged_bgra.pixel(0, 0)[2],
        tagged_bgra.pixel(0, 0)[1],
        tagged_bgra.pixel(0, 0)[0],
    ];
    let expected_cyan_r = srgb::encode(0.20);
    assert!(
        cyan_rgb[0].abs_diff(expected_cyan_r) <= 4,
        "CMYK ICC cyan red channel should reflect LUT (~{expected_cyan_r}), got {cyan_rgb:?}"
    );
    assert_rgb_close(
        tagged_bgra.pixel(1, 0),
        [255, 255, 255],
        2,
        "CMYK ICC white",
    );

    // 2. Untagged CMYK TIFF -> explicit fallback + UntaggedCmykFallback warning
    let mut untagged_tiff = Cursor::new(Vec::new());
    {
        let mut encoder = tiff::encoder::TiffEncoder::new(&mut untagged_tiff).unwrap();
        let img = encoder
            .new_image::<tiff::encoder::colortype::CMYK8>(2, 1)
            .unwrap();
        img.write_data(&[255, 0, 0, 0, 0, 0, 0, 128]).unwrap();
    }
    let mut session = ImageProvider::reader()
        .open(Box::new(MemorySource(untagged_tiff.into_inner())))
        .unwrap();
    let desc = session.describe().unwrap();
    let contract = OutputContract::for_request(&desc, 0, DecodeTarget::Full, 16).unwrap();
    let mut sink = FrameBuf::new(contract);
    session
        .decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut sink,
        )
        .unwrap();
    let frame = sink.finish().unwrap();

    let untagged_pipeline = ColorPipeline::sdr_srgb(ColorMetadata::from_description(&desc));
    assert_eq!(
        untagged_pipeline.diagnostics().warnings,
        vec![ColorWarning::UntaggedCmykFallback]
    );
    let untagged_bgra = untagged_pipeline
        .convert_to_oriented_bgra(2, 1, frame.shape.format, frame.pixels, 0)
        .unwrap();
    // Fallback pure cyan -> (0, 255, 255); 50% K -> ~(127, 127, 127).
    assert_rgb_close(
        untagged_bgra.pixel(0, 0),
        [0, 255, 255],
        1,
        "Untagged CMYK cyan",
    );
    assert_rgb_close(
        untagged_bgra.pixel(1, 0),
        [127, 127, 127],
        1,
        "Untagged CMYK 50% K",
    );

    // 3. CMYK ICC + CICP prefers ICC over CICP and rejects non-Cmyk8 buffers cleanly.
    let cmyk_with_cicp = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo {
            model: ColorModel::Cmyk,
            bit_depth: 8,
            cicp: Some(Cicp::DISPLAY_P3),
            icc_oversized: false,
            icc_cap_bytes: None,
        },
        alpha: AlphaMode::Opaque,
        icc_profile: Some(&cmyk_icc),
    });
    assert!(cmyk_with_cicp.diagnostics().warnings.iter().any(|w| {
        matches!(
            w,
            ColorWarning::ConflictingIccAndCicp {
                chosen: ConflictResolution::Icc,
                ..
            }
        )
    }));
    assert!(
        cmyk_with_cicp
            .to_linear(1, 1, PixelFormat::Rgba8, &[0, 0, 0, 255])
            .is_err()
    );
}

#[test]
fn conflicting_and_agreeing_icc_cicp_tags_in_png_follow_documented_precedence() {
    let p3_icc = ColorProfile::new_display_p3().encode().unwrap();

    // Conflicting: Display P3 ICC + sRGB CICP (1, 13, 0, full) in a real PNG.
    let conflict_png = encode_png_with_tags(
        1,
        1,
        png::ColorType::Rgb,
        &[180, 90, 70],
        Some(p3_icc.clone()),
        Some([1, 13, 0, 1]),
    );
    let mut session = PngProvider::reader()
        .open(Box::new(MemorySource(conflict_png)))
        .unwrap();
    let desc = session.describe().unwrap();
    assert_eq!(desc.color.cicp, Some(Cicp::SRGB));
    let contract = OutputContract::for_request(&desc, 0, DecodeTarget::Full, 16).unwrap();
    let mut sink = FrameBuf::new(contract);
    session
        .decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut sink,
        )
        .unwrap();
    let frame = sink.finish().unwrap();

    let pipeline = ColorPipeline::sdr_srgb(ColorMetadata::from_description(&desc));
    assert_eq!(pipeline.diagnostics().source_tag, SourceTagKind::IccAndCicp);
    assert!(
        pipeline.diagnostics().warnings.iter().any(|w| matches!(
            w,
            ColorWarning::ConflictingIccAndCicp {
                chosen: ConflictResolution::Cicp,
                ..
            }
        )),
        "expected ICC/CICP conflict warning, got {:?}",
        pipeline.diagnostics().warnings
    );
    let bgra = pipeline
        .convert_to_oriented_bgra(1, 1, frame.shape.format, frame.pixels, 0)
        .unwrap();
    // Because CICP (sRGB) won, pixel remains sRGB (180, 90, 70), NOT expanded P3!
    assert_rgb_close(
        bgra.pixel(0, 0),
        [180, 90, 70],
        1,
        "Conflict CICP sRGB wins",
    );

    // Agreeing: Display P3 ICC + Display P3 CICP (12, 13, 0, full) -> zero warnings!
    let agreeing_png = encode_png_with_tags(
        1,
        1,
        png::ColorType::Rgb,
        &[180, 90, 70],
        Some(p3_icc),
        Some([12, 13, 0, 1]),
    );
    let mut session = PngProvider::reader()
        .open(Box::new(MemorySource(agreeing_png)))
        .unwrap();
    let desc = session.describe().unwrap();
    let pipeline = ColorPipeline::sdr_srgb(ColorMetadata::from_description(&desc));
    assert!(
        !pipeline.diagnostics().has_warnings(),
        "agreeing P3 ICC + CICP should emit no warnings: {:?}",
        pipeline.diagnostics().warnings
    );
}

#[test]
fn hostile_corrupt_oversized_and_mismatched_icc_profiles_fail_safe_with_diagnostics() {
    // 1. Corrupt / truncated ICC bytes
    let corrupt = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Opaque,
        icc_profile: Some(b"not-an-icc-profile"),
    });
    assert!(
        corrupt
            .diagnostics()
            .warnings
            .iter()
            .any(|w| matches!(w, ColorWarning::CorruptIccProfile { .. }))
    );
    let out = corrupt
        .convert_to_oriented_bgra(1, 1, PixelFormat::Rgba8, vec![10, 20, 30, 255], 0)
        .unwrap();
    assert_eq!(out.pixel(0, 0), [30, 20, 10, 255]);

    // 2. Oversized ICC bytes (> MAX_ICC_PROFILE_BYTES)
    let huge = vec![0u8; MAX_ICC_PROFILE_BYTES + 1];
    let oversized = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Opaque,
        icc_profile: Some(&huge),
    });
    assert!(
        oversized
            .diagnostics()
            .warnings
            .iter()
            .any(|w| matches!(w, ColorWarning::OversizedIccProfile { .. }))
    );
    let out = oversized
        .convert_to_oriented_bgra(1, 1, PixelFormat::Rgba8, vec![40, 50, 60, 255], 0)
        .unwrap();
    assert_eq!(out.pixel(0, 0), [60, 50, 40, 255]);

    // 3. Incompatible ICC colour space (Gray ICC on RGB source)
    let gray_icc = ColorProfile::new_gray_with_gamma(2.2).encode().unwrap();
    let mismatched = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Opaque,
        icc_profile: Some(&gray_icc),
    });
    assert!(
        mismatched
            .diagnostics()
            .warnings
            .iter()
            .any(|w| matches!(w, ColorWarning::IncompatibleIccColorSpace { .. }))
    );

    // 4. Diagnostic summary rows are populated cleanly for file info panel
    let rows = oversized.diagnostics().summary_rows();
    assert!(rows.iter().any(|(k, _)| *k == "Presentation"));
    assert!(rows.iter().any(|(k, _)| *k == "Transform"));

    // 5. Oversized ICC warning reports the active cap (1 MiB reader vs 2 MiB default)
    let reader_png = encode_png_with_tags(
        1,
        1,
        png::ColorType::Rgba,
        &[10, 20, 30, 255],
        Some(vec![0u8; READER_MAX_ICC_PROFILE_BYTES + 1024]),
        None,
    );
    let mut reader_session = PngProvider::reader()
        .open(Box::new(MemorySource(reader_png)))
        .unwrap();
    let reader_desc = reader_session.describe().unwrap();
    let reader_pipeline = ColorPipeline::sdr_srgb(ColorMetadata::from_description(&reader_desc));
    assert_eq!(
        reader_pipeline.diagnostics().warnings,
        vec![ColorWarning::OversizedIccProfile {
            bytes: None,
            max_bytes: READER_MAX_ICC_PROFILE_BYTES,
        }]
    );

    let default_png = encode_png_with_tags(
        1,
        1,
        png::ColorType::Rgba,
        &[10, 20, 30, 255],
        Some(vec![0u8; MAX_ICC_PROFILE_BYTES + 1024]),
        None,
    );
    let mut default_session = PngProvider::default()
        .open(Box::new(MemorySource(default_png)))
        .unwrap();
    let default_desc = default_session.describe().unwrap();
    let default_pipeline = ColorPipeline::sdr_srgb(ColorMetadata::from_description(&default_desc));
    assert_eq!(
        default_pipeline.diagnostics().warnings,
        vec![ColorWarning::OversizedIccProfile {
            bytes: None,
            max_bytes: MAX_ICC_PROFILE_BYTES,
        }]
    );
}

#[test]
fn alpha_premultiplication_and_linear_downsampling_preserve_edge_fidelity() {
    let p3_icc = ColorProfile::new_display_p3().encode().unwrap();
    let expected_opaque = analytic_p3_to_srgb([180, 90, 70]);

    // 600x2 image (wide enough for a multi-level pyramid): alternating opaque
    // Display P3 pixels beside fully transparent black (0, 0, 0, 0).
    // Downsampling in premultiplied linear light must keep the exact unfringed
    // colour at 50% alpha (128), never darkened by the transparent neighbour!
    let straight_pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Straight,
        icc_profile: Some(&p3_icc),
    });
    let linear_2x1 = straight_pipeline
        .to_linear(2, 1, PixelFormat::Rgba8, &[180, 90, 70, 255, 0, 0, 0, 0])
        .unwrap();
    let down_1x1 = linear_2x1
        .downsample_2x()
        .encode_to_presentation(PresentationSurface::CompositorManagedSrgb);
    assert_eq!(
        down_1x1.pixel(0, 0)[3],
        128,
        "downsampled alpha must be 50%"
    );
    assert_rgb_close(
        down_1x1.pixel(0, 0),
        expected_opaque,
        2,
        "linear downsample preserves colour without dark fringing",
    );

    let wide_rgba: Vec<u8> = (0..600 * 2)
        .flat_map(|i| {
            if i % 2 == 0 {
                [180, 90, 70, 255]
            } else {
                [0, 0, 0, 0]
            }
        })
        .collect();
    let sprites = straight_pipeline
        .build_level_sprites(600, 2, PixelFormat::Rgba8, wide_rgba, 0)
        .unwrap();
    assert!(sprites.color_diagnostics().is_some());
    assert_eq!(sprites.pyramid().top_level(), 1);
    let level1 = sprites.level(1).pixel(0, 0);
    assert_eq!(level1[3], 128, "pyramid level-1 alpha must be 50%");
    assert_rgb_close(
        level1,
        expected_opaque,
        2,
        "premultiplied linear pyramid downsample preserves colour without dark fringing",
    );

    // Premultiplied input at 50% alpha: encoded (90, 45, 35, 128) unpremultiplies
    // to straight (180, 90, 70) before P3->linear sRGB transform.
    let premul_pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo::default(),
        alpha: AlphaMode::Premultiplied,
        icc_profile: Some(&p3_icc),
    });
    let premul_bgra = premul_pipeline
        .convert_to_oriented_bgra(1, 1, PixelFormat::Rgba8, vec![90, 45, 35, 128], 0)
        .unwrap();
    assert_eq!(premul_bgra.pixel(0, 0)[3], 128);
    assert_rgb_close(
        premul_bgra.pixel(0, 0),
        expected_opaque,
        3,
        "premultiplied alpha unpremultiplies before ICC transform",
    );

    // Colour-managed thumbnail matches converted Display P3 colour.
    let thumb = render_color_managed(
        2,
        2,
        PixelFormat::Rgba8,
        [180, 90, 70, 255].repeat(4),
        0,
        &straight_pipeline,
        ThumbnailPolicy::default(),
    )
    .unwrap();
    assert_rgb_close(
        thumb.image.pixel(0, 0),
        expected_opaque,
        2,
        "colour-managed thumbnail",
    );
}

/// Straight `Rgba16` samples and the `Rgba8` an identity transform rounds them to.
fn rgba16_and_rounded() -> (Vec<u8>, Vec<u8>) {
    // 128.498 and 128.502 of 255 straddle the rounding point; a translucent
    // pixel keeps straight alpha.
    let samples: [[u16; 4]; 3] = [
        [0, 65_535, 33_024, 65_535],
        [33_025, 257, 128, 65_535],
        [40_000, 20_000, 10_000, 32_768],
    ];
    let rounded = [[0, 255, 128, 255], [129, 1, 0, 255], [156, 78, 39, 128]];
    let deep = samples
        .iter()
        .flatten()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    (deep, rounded.concat())
}

fn untagged(alpha: AlphaMode) -> ColorPipeline {
    ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo {
            bit_depth: 16,
            ..ColorInfo::default()
        },
        alpha,
        icc_profile: None,
    })
}

#[test]
fn untagged_rgba16_rounds_once_to_rgba8_without_a_linear_plane() {
    let pipeline = untagged(AlphaMode::Straight);
    assert!(pipeline.is_srgb_passthrough(PixelFormat::Rgba16));
    assert!(!untagged(AlphaMode::Premultiplied).is_srgb_passthrough(PixelFormat::Rgba16));
    let (deep, rounded) = rgba16_and_rounded();
    assert_eq!(
        pipeline
            .convert_to_rgba8(3, 1, PixelFormat::Rgba16, deep.clone())
            .unwrap(),
        rounded
    );
    for orientation in [1, 6] {
        assert_eq!(
            pipeline
                .convert_to_oriented_bgra(3, 1, PixelFormat::Rgba16, deep.clone(), orientation)
                .unwrap()
                .as_bytes(),
            pipeline
                .convert_to_oriented_bgra(3, 1, PixelFormat::Rgba8, rounded.clone(), orientation)
                .unwrap()
                .as_bytes(),
        );
    }
    let deep_levels = pipeline
        .build_level_sprites(3, 1, PixelFormat::Rgba16, deep.clone(), 6)
        .unwrap();
    let levels = pipeline
        .build_level_sprites(3, 1, PixelFormat::Rgba8, rounded.clone(), 6)
        .unwrap();
    assert_eq!(deep_levels.level(0).as_bytes(), levels.level(0).as_bytes());
    let policy = ThumbnailPolicy::default();
    let render = |format, pixels| {
        render_color_managed(3, 1, format, pixels, 1, &pipeline, policy)
            .unwrap()
            .image
    };
    assert_eq!(
        render(PixelFormat::Rgba16, deep).as_bytes(),
        render(PixelFormat::Rgba8, rounded).as_bytes()
    );
}
