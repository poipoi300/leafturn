//! Tile, stride and pyramid arithmetic at adversarial sizes, and cached
//! thumbnails read back.
//!
//! Image sizes reach this code from providers, including worker and Wasm
//! providers the host does not trust, so every dimension from 1 to
//! `u32::MAX` is fair. The harness plans a pyramid for such a size with the
//! reader's tile grid and checks its levels and tiles, then asks the
//! questions the compositor asks: which tiles cover a rectangle, which level
//! to sample, which level fits a budget share, and what a lazily decoded tile
//! samples from its native source. It honours the documented preconditions
//! (non-empty images, finite geometry, EXIF orientations, frames the output
//! contract already validated) and nothing else.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lt_core::atlas_budget::level_within_share;
use lt_core::geom::Rect;
use lt_core::pyramid::{Pyramid, TileGrid, TileKey};
use lt_format_api::RegionChunks;
use lt_format_api::stream::{FrameLayout, SLOTS};
use lt_raster::image::{Bgra8Image, byte_len};
use lt_raster::source::{RegionSprites, SpriteSource, TileRead, oriented_size};
use lt_raster::thumbnail::{MAX_LONG_EDGE, Thumbnail, ThumbnailPolicy, render};

use crate::Verdict;
use crate::input::Input;

/// Questions asked per input.
const STEPS: usize = 32;
/// Lazily decoded tiles per input; each is a 512 × 512 sprite.
const DECODES: usize = 1;
/// The largest preview edge drawn; the reader's previews are at most 256.
const PREVIEW_EDGE: u32 = 16;

/// A dimension of at least 1: often small, often near a power of two or the
/// top of the range.
fn dimension(input: &mut Input<'_>) -> u32 {
    let raw = input.u32();
    match raw >> 30 {
        0 => raw % 4096,
        1 => (1_u32 << (raw % 32))
            .wrapping_add((raw >> 8) % 3)
            .wrapping_sub(1),
        2 => u32::MAX - raw % 1024,
        _ => raw,
    }
    .max(1)
}

/// A finite coordinate, or an infinity: anything but NaN.
fn coordinate(input: &mut Input<'_>, extent: u32) -> f64 {
    let raw = input.u32();
    match raw % 8 {
        0 => f64::NEG_INFINITY,
        1 => f64::INFINITY,
        2 => -f64::from(raw >> 3),
        _ => f64::from(raw >> 3) / 1024.0 * f64::from(extent) / f64::from(1_u32 << 19),
    }
}

fn rect(input: &mut Input<'_>, pyramid: &Pyramid) -> Rect {
    let (width, height) = (pyramid.width(), pyramid.height());
    Rect::new(
        coordinate(input, width),
        coordinate(input, height),
        coordinate(input, width),
        coordinate(input, height),
    )
}

pub(crate) fn run(data: &[u8]) -> Verdict {
    let mut input = Input::new(data);
    let (width, height) = (dimension(&mut input), dimension(&mut input));
    let pyramid = Pyramid::new(width, height, TileGrid::DEFAULT);
    check_pyramid(&pyramid);
    let mut decodes = 0;
    for _ in 0..STEPS {
        if input.is_empty() {
            break;
        }
        let level = input.u8() % (pyramid.top_level() + 1);
        match input.u8() % 6 {
            0 => covering(&pyramid, level, &rect(&mut input, &pyramid)),
            1 => {
                let current = input.bool().then(|| input.u8());
                let hysteresis = f64::from(input.u8()) / 64.0;
                let selected = pyramid.select_level(input.scale(), current, hysteresis);
                assert!(selected <= pyramid.top_level());
            }
            2 => {
                let visible = rect(&mut input, &pyramid);
                let held = input.bool().then(|| input.u8());
                let chosen = level_within_share(&pyramid, &visible, level, input.u64(), held);
                assert!(chosen >= level.min(pyramid.top_level()) && chosen <= pyramid.top_level());
            }
            3 if decodes < DECODES => {
                decodes += 1;
                sampled_tile(&mut input, (width, height), level);
            }
            4 => layout(&mut input),
            _ => {
                let policy = ThumbnailPolicy::new(input.u32(), input.u8());
                let (w, h) = policy.fit(width, height);
                assert_eq!(w.max(h), policy.long_edge().min(width.max(height)));
                assert!(w >= 1 && h >= 1 && w <= width && h <= height);
                let (ow, oh) = oriented_size((width, height), input.u8() % 9);
                assert_eq!(
                    u64::from(ow) * u64::from(oh),
                    u64::from(width) * u64::from(height)
                );
            }
        }
    }
    Verdict::Accepted
}

/// Levels halve with round-up until one tile holds the level, and every
/// tile's rectangle and footprint stay inside the level and the image.
fn check_pyramid(pyramid: &Pyramid) {
    let interior = pyramid.grid().interior();
    let levels = pyramid.levels();
    assert!(levels.len() <= 33, "at most 33 levels exist for u32 sizes");
    assert_eq!(
        (levels[0].width, levels[0].height),
        (pyramid.width(), pyramid.height())
    );
    for pair in levels.windows(2) {
        assert_eq!(pair[1].width, pair[0].width.div_ceil(2));
        assert_eq!(pair[1].height, pair[0].height.div_ceil(2));
    }
    let top = levels[levels.len() - 1];
    assert!(top.width <= interior && top.height <= interior);
    for (index, level) in levels.iter().enumerate() {
        let index = u8::try_from(index).expect("at most 33 levels");
        assert_eq!(level.cols, level.width.div_ceil(interior));
        assert_eq!(level.rows, level.height.div_ceil(interior));
        for (col, row) in [
            (0, 0),
            (level.cols - 1, level.rows - 1),
            (level.cols / 2, 0),
        ] {
            let key = TileKey {
                level: index,
                col,
                row,
            };
            let tile = pyramid.tile_rect(key);
            assert!(tile.width >= 1 && tile.height >= 1);
            assert!(u64::from(tile.x) + u64::from(tile.width) <= u64::from(level.width));
            assert!(u64::from(tile.y) + u64::from(tile.height) <= u64::from(level.height));
            let source = pyramid.tile_source_rect(key);
            assert!(!source.is_empty(), "tile {key:?} shows nothing");
            let bounds = pyramid.bounds();
            assert!(source.min.x >= 0.0 && source.max.x <= bounds.max.x);
            assert!(source.min.y >= 0.0 && source.max.y <= bounds.max.y);
        }
    }
}

/// The covering block lies inside the level, leaves out no tile whose
/// source area meets the rectangle, and takes in none that stays clear of
/// it. Edges are compared with a tolerance of a billionth of a tile, as the
/// block is computed by floating-point division.
fn covering(pyramid: &Pyramid, level: u8, source: &Rect) {
    let range = pyramid.tiles_covering(level, source);
    let dims = pyramid.level(level);
    assert!(range.cols.end <= dims.cols && range.rows.end <= dims.rows);
    let clipped = source.intersect(&pyramid.bounds());
    if clipped.is_empty() {
        assert!(range.is_empty(), "an empty rectangle is covered by tiles");
        return;
    }
    assert!(
        !range.is_empty(),
        "a visible rectangle is covered by no tile"
    );
    let span = f64::from(pyramid.grid().interior()) * pyramid.level_scale(level);
    let tolerance = span * 1e-9;
    for (axis, low, high, count, start, end) in [
        (
            "columns",
            clipped.min.x,
            clipped.max.x,
            dims.cols,
            range.cols.start,
            range.cols.end,
        ),
        (
            "rows",
            clipped.min.y,
            clipped.max.y,
            dims.rows,
            range.rows.start,
            range.rows.end,
        ),
    ] {
        let edge = |index: u32| f64::from(index) * span;
        assert!(
            start == 0 || edge(start) <= low + tolerance,
            "{axis} before {start} meet the rectangle from {low}"
        );
        assert!(
            end == count || edge(end) >= high - tolerance,
            "{axis} from {end} meet the rectangle up to {high}"
        );
        assert!(
            edge(start + 1) >= low - tolerance,
            "{axis} start at a tile clear of {low}"
        );
        assert!(
            edge(end - 1) <= high + tolerance,
            "{axis} end at a tile clear of {high}"
        );
    }
}

/// A source-backed tile over a small preview, decoded through a stand-in for
/// the provider call that returns exactly the samples asked for, as the
/// output contract guarantees. The decode fails only when the stand-in
/// does, or when the provider's chunk budget holds no sample at all: a zero
/// chunk side or count, for which the source refuses the tile.
fn sampled_tile(input: &mut Input<'_>, (width, height): (u32, u32), level: u8) {
    let orientation = input.u8() % 9;
    let detail = (width.min(dimension(input)), height.min(dimension(input)));
    let preview = (
        1 + u32::from(input.u8()) % PREVIEW_EDGE,
        1 + u32::from(input.u8()) % PREVIEW_EDGE,
    );
    let chunks = input.bool().then(|| RegionChunks {
        width: input.u32() % 2048,
        height: input.u32() % 2048,
        count: u64::from(input.u16()),
    });
    let starved =
        chunks.is_some_and(|chunks| chunks.width == 0 || chunks.height == 0 || chunks.count == 0);
    let fails = input.u8().is_multiple_of(8);
    let sprites = RegionSprites::new(
        (width, height),
        detail,
        Bgra8Image::filled(preview.0, preview.1, [9, 8, 7, 255]),
        orientation,
        TileRead {
            input: 1,
            scratch: 1,
            volume: 0,
            serial: false,
        },
        chunks,
        Box::new(move |xs: &[u32], ys: &[u32], _: &Arc<AtomicBool>| {
            assert!(
                xs.windows(2).all(|pair| pair[0] <= pair[1]),
                "x samples decrease"
            );
            assert!(
                ys.windows(2).all(|pair| pair[0] <= pair[1]),
                "y samples decrease"
            );
            // The source samples native, unrotated coordinates.
            assert!(
                xs.iter().all(|&x| x < width),
                "an x sample lies outside the source"
            );
            assert!(
                ys.iter().all(|&y| y < height),
                "a y sample lies outside the source"
            );
            if fails {
                return Err("the provider failed".into());
            }
            Ok(vec![0x5a; xs.len() * ys.len() * 4])
        }),
    );
    let pyramid = sprites.pyramid();
    let level = level.min(pyramid.top_level());
    let dims = pyramid.level(level);
    let key = TileKey {
        level,
        col: if input.bool() {
            dims.cols - 1
        } else {
            input.u32() % dims.cols
        },
        row: if input.bool() {
            dims.rows - 1
        } else {
            input.u32() % dims.rows
        },
    };
    let _ = sprites.tile_read(key);
    let edge = pyramid.grid().sprite_edge();
    match sprites.decode_sprite(key, &Arc::new(AtomicBool::new(false))) {
        Ok(sprite) => assert_eq!((sprite.width(), sprite.height()), (edge, edge)),
        Err(error) => assert!(fails || starved, "an unfailing provider failed: {error}"),
    }
}

/// The stream arena layout a `Bind` asks for, and frames placed in it.
fn layout(input: &mut Input<'_>) {
    let (width, height) = (dimension(input), dimension(input));
    let slots = match input.u8() % 4 {
        0 => SLOTS,
        _ => u32::from(input.u8()),
    };
    let Ok(layout) = FrameLayout::new(width, height, slots) else {
        return;
    };
    assert!(u64::from(layout.row_stride()) >= u64::from(width) * 4);
    let slot = input.u32() % (slots + 1);
    let (w, h) = (
        dimension(input).min(width + 1),
        dimension(input).min(height + 1),
    );
    if let Ok(range) = layout.check_frame(slot, w, h) {
        let slot_range = layout.slot_range(slot).expect("an admitted slot");
        assert!(range.start == slot_range.start && range.end <= slot_range.end);
    }
    let chunks = RegionChunks {
        width: input.u32(),
        height: input.u32(),
        count: input.u64(),
    };
    let xs: Vec<u32> = (0..8).map(|i| width / 8 * i).collect();
    let _ = chunks.fits(&xs, &xs);
}

pub(crate) fn thumbnail(data: &[u8]) -> Verdict {
    let Ok(thumbnail) = Thumbnail::from_jpeg(data.to_vec()) else {
        return Verdict::Rejected;
    };
    let (width, height) = (thumbnail.image.width(), thumbnail.image.height());
    assert!(width >= 1 && height >= 1 && width.max(height) <= MAX_LONG_EDGE);
    assert_eq!(thumbnail.resident_bytes(), byte_len(width, height) as u64);
    let policy = ThumbnailPolicy::new(0, 0);
    let rendered = render(&thumbnail.image, policy).expect("a page with pixels renders");
    let fitted = policy.fit(width, height);
    assert_eq!((rendered.image.width(), rendered.image.height()), fitted);
    let back = Thumbnail::from_jpeg(rendered.jpeg).expect("a rendered thumbnail reads back");
    assert_eq!((back.image.width(), back.image.height()), fitted);
    Verdict::Accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimensions_cover_small_powers_of_two_and_the_top_of_the_range() {
        let pick = |raw: u32| dimension(&mut Input::new(&raw.to_le_bytes()));
        assert_eq!(pick(0), 1);
        assert_eq!(pick(5000), 5000 % 4096);
        assert_eq!(pick(0x8000_0000), u32::MAX);
        assert_eq!(pick(0xC000_0001), 0xC000_0001);
        assert!(pick(0x4000_0000 | 31).is_power_of_two() || pick(0x4000_0000 | 31) > 1 << 30);
    }

    #[test]
    fn coordinates_are_never_nan() {
        for raw in [0_u32, 1, 2, 3, u32::MAX] {
            assert!(!coordinate(&mut Input::new(&raw.to_le_bytes()), u32::MAX).is_nan());
        }
    }

    #[test]
    fn a_page_sized_image_answers_every_question() {
        let mut data = Vec::new();
        for raw in [2000_u32, 1500] {
            data.extend(raw.to_le_bytes());
        }
        for op in 0..6_u8 {
            data.extend([1, op]);
            data.extend([7; 40]);
        }
        assert_eq!(run(&data), Verdict::Accepted);
        assert_eq!(thumbnail(b"not a jpeg"), Verdict::Rejected);
    }
}
