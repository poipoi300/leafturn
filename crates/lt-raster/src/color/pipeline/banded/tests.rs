use lt_format_api::{AlphaMode, Cicp, ColorInfo, ColorModel};

use super::super::ColorMetadata;
use super::*;
use crate::color::PresentationSurface;
use crate::source::SpriteSource as _;

fn info(model: ColorModel, cicp: Option<Cicp>) -> ColorInfo {
    ColorInfo {
        model,
        bit_depth: 8,
        cicp,
        icc_oversized: false,
        icc_cap_bytes: None,
    }
}

/// A pipeline through each kind of transform, each needing linear light.
fn pipelines() -> Vec<(&'static str, ColorPipeline, PixelFormat)> {
    let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let gray_icc = moxcms::ColorProfile::new_gray_with_gamma(1.8)
        .encode()
        .unwrap();
    let tagged = |model, alpha, icc: Option<&[u8]>, cicp| {
        ColorPipeline::sdr_srgb(ColorMetadata {
            info: info(model, cicp),
            alpha,
            icc_profile: icc,
        })
    };
    let bt2020 = Cicp {
        primaries: 9,
        transfer: 13,
        matrix: 0,
        full_range: true,
    };
    vec![
        (
            "Display P3 RGBA8",
            tagged(ColorModel::Rgb, AlphaMode::Straight, Some(&p3), None),
            PixelFormat::Rgba8,
        ),
        (
            "Display P3 RGBA16",
            tagged(ColorModel::Rgb, AlphaMode::Straight, Some(&p3), None),
            PixelFormat::Rgba16,
        ),
        (
            "BT.2020 premultiplied BGRA8",
            tagged(
                ColorModel::Rgb,
                AlphaMode::Premultiplied,
                None,
                Some(bt2020),
            ),
            PixelFormat::Bgra8,
        ),
        (
            "untagged gray",
            tagged(ColorModel::Gray, AlphaMode::Opaque, None, None),
            PixelFormat::Gray8,
        ),
        (
            "gray ICC",
            tagged(ColorModel::Gray, AlphaMode::Opaque, Some(&gray_icc), None),
            PixelFormat::Gray8,
        ),
        (
            "untagged CMYK",
            tagged(ColorModel::Cmyk, AlphaMode::Opaque, None, None),
            PixelFormat::Cmyk8,
        ),
        (
            "linear surface",
            ColorPipeline::new(
                ColorMetadata {
                    info: info(ColorModel::Rgb, None),
                    alpha: AlphaMode::Straight,
                    icc_profile: Some(&p3),
                },
                PresentationSurface::LinearSrgb,
            ),
            PixelFormat::Rgba8,
        ),
    ]
}

fn frame(width: u32, height: u32, format: PixelFormat) -> Vec<u8> {
    let bytes = width * height * format.bytes_per_pixel();
    (0..bytes)
        .map(|index| u8::try_from((index * 37 + index / 7 + index / 4093) % 251).unwrap())
        .collect()
}

/// The whole-frame conversion the chunked one must match.
fn reference_levels(
    pipeline: &ColorPipeline,
    width: u32,
    height: u32,
    format: PixelFormat,
    pixels: &[u8],
    orientation: u8,
) -> Vec<Bgra8Image> {
    let mut current = pipeline
        .to_linear(width, height, format, pixels)
        .unwrap()
        .orient(orientation);
    let pyramid = Pyramid::new(current.width(), current.height(), TileGrid::DEFAULT);
    let mut levels = Vec::new();
    for level in 0..=pyramid.top_level() {
        levels.push(current.encode_to_presentation(pipeline.surface));
        if level < pyramid.top_level() {
            current = current.downsample_2x();
        }
    }
    levels
}

fn assert_matches_reference(
    name: &str,
    pipeline: &ColorPipeline,
    (width, height): (u32, u32),
    format: PixelFormat,
    orientations: impl IntoIterator<Item = u8>,
) {
    let pixels = frame(width, height, format);
    for orientation in orientations {
        let case = format!("{name} {width}x{height} orientation {orientation}");
        let expected = reference_levels(pipeline, width, height, format, &pixels, orientation);
        let sprites = pipeline
            .banded_level_sprites(width, height, format, pixels.clone(), orientation)
            .unwrap();
        assert_eq!(
            usize::from(sprites.pyramid().top_level()) + 1,
            expected.len(),
            "{case}"
        );
        for (level, image) in expected.iter().enumerate() {
            let level = u8::try_from(level).unwrap();
            assert!(sprites.level(level) == image, "{case} level {level}");
        }
        let oriented = pipeline
            .banded_oriented_bgra(width, height, format, pixels.clone(), orientation)
            .unwrap();
        assert!(oriented == expected[0], "{case} oriented");
    }
    let mut rgba = reference_levels(pipeline, width, height, format, &pixels, 1)
        .swap_remove(0)
        .into_raw();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let banded = pipeline
        .banded_rgba8(width, height, format, pixels)
        .unwrap();
    assert!(banded == rgba, "{name} {width}x{height} RGBA8");
}

#[test]
fn chunked_conversion_matches_the_whole_frame_bit_for_bit() {
    for (name, pipeline, format) in pipelines() {
        assert!(!pipeline.is_srgb_passthrough(format), "{name}");
        // Odd sizes, one pixel, one row and one column; 600x40 crosses rows
        // within a chunk and has two levels.
        for size in [(1, 1), (5, 3), (1, 7), (9, 1), (600, 40)] {
            assert_matches_reference(name, &pipeline, size, format, 0..=8);
        }
    }
    // Several levels with odd sizes at each, in every orientation.
    let (name, pipeline, format) = pipelines().swap_remove(0);
    assert_matches_reference(name, &pipeline, (1031, 523), format, 0..=8);
}

#[test]
fn turns_match_the_linear_orientation() {
    // A 3x2 frame of distinct pixels, two bytes each.
    let pixels: Vec<u8> = (0..12).collect();
    for orientation in 0..=9 {
        let turn = Turn::of(orientation);
        let turned = turn.apply(pixels.clone(), 3, 2);
        let linear = LinearRgbaImage::from_raw(
            3,
            2,
            pixels
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[a, _]| [f32::from(a), 0.0, 0.0, 1.0])
                .collect(),
        )
        .orient(orientation);
        assert_eq!(
            (linear.width(), linear.height()),
            turn.oriented(3, 2),
            "orientation {orientation}"
        );
        let expected: Vec<u8> = linear
            .pixels()
            .iter()
            .flat_map(|pixel| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let value = pixel[0] as u8;
                [value, value + 1]
            })
            .collect();
        assert_eq!(turned, expected, "orientation {orientation}");
    }
    assert!(Turn::of(6).apply(Vec::new(), 0, 4).is_empty());
}

#[test]
fn a_large_frame_transposes_across_blocks() {
    let (width, height) = (131, 67);
    let pixels: Vec<u8> = (0..width * height)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect();
    let out = transposed(&pixels, width, height, 1);
    for y in 0..height {
        for x in 0..width {
            assert_eq!(out[x * height + y], pixels[y * width + x]);
        }
    }
}

#[test]
fn a_frame_of_the_wrong_length_or_without_pixels_is_refused() {
    let (_, pipeline, format) = pipelines().swap_remove(0);
    let short = pipeline
        .banded_level_sprites(2, 2, format, vec![0; 15], 1)
        .unwrap_err();
    assert!(short.contains("does not match 2x2"), "{short}");
    let empty = pipeline
        .banded_level_sprites(0, 3, format, Vec::new(), 1)
        .unwrap_err();
    assert!(empty.contains("without pixels"), "{empty}");
    assert_eq!(pipeline.level_sprites_workspace(0, 3, format, 1), 0);
    let image = pipeline
        .banded_oriented_bgra(0, 3, format, Vec::new(), 6)
        .unwrap();
    assert_eq!((image.width(), image.height()), (3, 0));
    assert!(
        pipeline
            .linear_chunks(1, 1, format, &[0; 3], |_, _| ())
            .is_err()
    );
}

#[test]
fn the_workspace_counts_level_zero_only_where_it_cannot_reuse_the_frame() {
    let (_, tagged, _) = pipelines().swap_remove(0);
    let (width, height) = (1600, 1200);
    let plane = u64::from(width * height) * 4;
    let upper = upper_levels(width, height);
    let upright = tagged.level_sprites_workspace(width, height, PixelFormat::Rgba8, 1);
    let turned = tagged.level_sprites_workspace(width, height, PixelFormat::Rgba8, 6);
    // Two rows of linear light a level, each level's row half as long.
    let rows = 16 * 2 * (1600 + 800 + 400);
    assert_eq!(upright, upper + CONVERSION_CHUNK_BYTES + rows);
    // Turning copies the frame before anything else is held, which is the
    // most a turned 8-bit frame holds beside itself, as for an untagged one.
    assert_eq!(turned, plane);
    let turned_gray = tagged.level_sprites_workspace(width, height, PixelFormat::Gray8, 6);
    assert_eq!(
        turned_gray,
        plane + upper_levels(height, width) + 16 * 2 * (1200 + 600 + 300) + CONVERSION_CHUNK_BYTES
    );
    assert_eq!(
        tagged.oriented_bgra_workspace(width, height, PixelFormat::Gray8, 1),
        plane + CONVERSION_CHUNK_BYTES
    );
    assert_eq!(
        tagged.rgba8_workspace(width, height, PixelFormat::Rgba16),
        CONVERSION_CHUNK_BYTES
    );
    // A frame of at least 4 bytes a pixel is encoded where it lies and
    // shrinks to its output, which is then turned: a copy of the output,
    // which a 16-bit frame had already freed.
    assert_eq!(
        tagged.oriented_bgra_workspace(width, height, PixelFormat::Rgba16, 8),
        CONVERSION_CHUNK_BYTES
    );
    assert_eq!(
        tagged.oriented_bgra_workspace(width, height, PixelFormat::Rgba8, 6),
        plane
    );
    // A smaller frame is turned first, and encoded beside itself.
    assert_eq!(
        tagged.oriented_bgra_workspace(width, height, PixelFormat::Gray8, 6),
        plane + CONVERSION_CHUNK_BYTES
    );
    assert_eq!(
        tagged.oriented_bgra_workspace(0, height, PixelFormat::Gray8, 6),
        0
    );

    // The pass-through path narrows in place and copies only to turn.
    let srgb = ColorPipeline::sdr_srgb(ColorMetadata::untagged_srgb(AlphaMode::Straight));
    assert_eq!(
        srgb.level_sprites_workspace(width, height, PixelFormat::Rgba8, 1),
        upper
    );
    assert_eq!(
        srgb.level_sprites_workspace(width, height, PixelFormat::Rgba8, 8),
        plane
    );
    assert_eq!(
        srgb.level_sprites_workspace(width, height, PixelFormat::Rgba16, 1),
        0
    );
    assert_eq!(
        srgb.oriented_bgra_workspace(width, height, PixelFormat::Rgba8, 5),
        plane
    );
    assert_eq!(
        srgb.oriented_bgra_workspace(width, height, PixelFormat::Rgba8, 3),
        0
    );
    assert_eq!(srgb.rgba8_workspace(width, height, PixelFormat::Rgba16), 0);
}

#[test]
fn a_frame_too_large_to_hold_saturates_instead_of_wrapping() {
    let (_, tagged, _) = pipelines().swap_remove(0);
    let side = 1 << 31;
    for format in [PixelFormat::Rgba16, PixelFormat::Gray8] {
        let frame = frame_bytes(side, side, format);
        for orientation in [1, 6] {
            for workspace in [
                tagged.level_sprites_workspace(side, side, format, orientation),
                tagged.oriented_bgra_workspace(side, side, format, orientation),
            ] {
                assert_eq!(frame.saturating_add(workspace), u64::MAX, "{format:?}");
            }
        }
    }
}
