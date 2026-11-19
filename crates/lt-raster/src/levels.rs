//! Pyramid levels and the sprites cut from them.

use lt_core::pyramid::{Pyramid, TileKey};

use crate::image::{Bgra8Image, byte_len, pixel_offset};
use crate::srgb;

/// Halves an image with a 2×2 box filter in premultiplied linear light.
///
/// Odd sizes round up; the missing row or column replicates the edge, which
/// matches [`Pyramid`]'s round-up level sizes.
#[must_use]
pub fn downsample_2x(src: &Bgra8Image) -> Bgra8Image {
    let width = src.width().div_ceil(2);
    let height = src.height().div_ceil(2);
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(byte_len(width, height));
    for y in 0..height {
        let rows = [2 * y, (2 * y + 1).min(src.height() - 1)];
        for x in 0..width {
            let cols = [2 * x, (2 * x + 1).min(src.width() - 1)];
            let mut sum = [0.0f32; 4];
            for &row in &rows {
                for &col in &cols {
                    let at = pixel_offset(src.width(), col, row);
                    let alpha = f32::from(bytes[at + 3]) / 255.0;
                    for channel in 0..3 {
                        sum[channel] += srgb::decode(bytes[at + channel]) * alpha;
                    }
                    sum[3] += alpha;
                }
            }
            out.extend_from_slice(&unpremultiply_encode(sum.map(|v| v / 4.0)));
        }
    }
    Bgra8Image::from_raw(width, height, out)
}

/// Encodes a premultiplied linear-light BGRA sample to straight sRGB bytes.
pub(crate) fn unpremultiply_encode(premultiplied: [f32; 4]) -> [u8; 4] {
    let alpha = premultiplied[3];
    if alpha <= 0.0 {
        return [0; 4];
    }
    let colour = |v: f32| srgb::encode(v / alpha);
    [
        colour(premultiplied[0]),
        colour(premultiplied[1]),
        colour(premultiplied[2]),
        quantize_alpha(alpha),
    ]
}

fn quantize_alpha(alpha: f32) -> u8 {
    let scaled = (alpha * 255.0).round().clamp(0.0, 255.0);
    // The clamp bounds the value to the u8 range.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let code = scaled as u8;
    code
}

/// Builds every level of `pyramid` from the level-0 image.
///
/// # Panics
///
/// Panics when the image size differs from the pyramid's level 0.
#[must_use]
pub fn build_levels(level0: Bgra8Image, pyramid: &Pyramid) -> Vec<Bgra8Image> {
    assert_eq!(
        (level0.width(), level0.height()),
        (pyramid.width(), pyramid.height()),
        "level 0 must match the pyramid"
    );
    let mut levels = vec![level0];
    for level in 1..=pyramid.top_level() {
        let next = downsample_2x(levels.last().expect("level 0 exists"));
        let dims = pyramid.level(level);
        debug_assert_eq!((next.width(), next.height()), (dims.width, dims.height));
        levels.push(next);
    }
    levels
}

/// Cuts the sprite of `key` from its level image: the interior plus the
/// gutter, with level-edge pixels replicated beyond the level.
///
/// # Panics
///
/// Panics when the image is not the size of the key's level.
#[must_use]
pub fn cut_sprite(level: &Bgra8Image, pyramid: &Pyramid, key: TileKey) -> Bgra8Image {
    let dims = pyramid.level(key.level);
    assert_eq!(
        (level.width(), level.height()),
        (dims.width, dims.height),
        "wrong level image"
    );
    sprite_from_fn(pyramid, key, |x, y| level.pixel(x, y))
}

/// Builds the sprite of `key` from a level-pixel function, clamping gutter
/// coordinates to the level.
pub(crate) fn sprite_from_fn(
    pyramid: &Pyramid,
    key: TileKey,
    mut pixel: impl FnMut(u32, u32) -> [u8; 4],
) -> Bgra8Image {
    let dims = pyramid.level(key.level);
    let rect = pyramid.tile_rect(key);
    let gutter = pyramid.grid().gutter();
    let clamp = |origin: u32, local: u32, extent: u32| {
        (i64::from(origin) + i64::from(local) - i64::from(gutter)).clamp(0, i64::from(extent) - 1)
    };
    let to_u32 = |v: i64| u32::try_from(v).expect("clamped into the level");
    // Every sprite is a whole span, so partial tiles keep the level's scale.
    let edge = pyramid.grid().sprite_edge();
    Bgra8Image::from_fn(edge, edge, |lx, ly| {
        pixel(
            to_u32(clamp(rect.x, lx, dims.width)),
            to_u32(clamp(rect.y, ly, dims.height)),
        )
    })
}

#[cfg(test)]
mod tests {
    use lt_core::pyramid::TileGrid;

    use super::*;

    #[test]
    fn halving_averages_in_linear_light() {
        let checker = Bgra8Image::from_fn(4, 2, |x, y| {
            if (x + y) % 2 == 0 {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            }
        });
        let half = downsample_2x(&checker);
        assert_eq!((half.width(), half.height()), (2, 1));
        // Black and white average to linear 0.5, which is sRGB 188.
        assert_eq!(half.pixel(0, 0), [188, 188, 188, 255]);
    }

    #[test]
    fn transparent_pixels_do_not_darken_their_neighbours() {
        let image = Bgra8Image::from_fn(2, 1, |x, _| {
            if x == 0 {
                [0, 0, 255, 255]
            } else {
                [0, 0, 0, 0]
            }
        });
        assert_eq!(downsample_2x(&image).pixel(0, 0), [0, 0, 255, 128]);
        assert_eq!(
            downsample_2x(&Bgra8Image::filled(1, 1, [9, 9, 9, 0])).pixel(0, 0),
            [0; 4]
        );
    }

    #[test]
    fn odd_edges_replicate_into_round_up_levels() {
        let image = Bgra8Image::from_fn(3, 3, |x, y| {
            if x == 2 || y == 2 {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 255]
            }
        });
        let half = downsample_2x(&image);
        assert_eq!((half.width(), half.height()), (2, 2));
        assert_eq!(half.pixel(1, 1), [255, 255, 255, 255]);
    }

    #[test]
    fn levels_match_the_pyramid_plan() {
        let pyramid = Pyramid::new(1100, 700, TileGrid::new(250, 1));
        let levels = build_levels(Bgra8Image::filled(1100, 700, [10, 20, 30, 255]), &pyramid);
        assert_eq!(levels.len(), usize::from(pyramid.top_level()) + 1);
        for (level, image) in levels.iter().enumerate() {
            let dims = pyramid.level(u8::try_from(level).unwrap());
            assert_eq!((image.width(), image.height()), (dims.width, dims.height));
            assert_eq!(image.pixel(0, 0), [10, 20, 30, 255]);
        }
    }

    #[test]
    #[should_panic(expected = "level 0 must match the pyramid")]
    fn mismatched_level_zero_fails_loudly() {
        let _ = build_levels(
            Bgra8Image::filled(2, 2, [0; 4]),
            &Pyramid::new(3, 3, TileGrid::DEFAULT),
        );
    }

    #[test]
    fn sprites_carry_neighbour_pixels_in_the_gutter_and_replicate_at_edges() {
        let pyramid = Pyramid::new(10, 6, TileGrid::new(4, 1));
        let level = Bgra8Image::from_fn(10, 6, |x, y| {
            [u8::try_from(x).unwrap(), u8::try_from(y).unwrap(), 0, 255]
        });
        let inner = cut_sprite(
            &level,
            &pyramid,
            TileKey {
                level: 0,
                col: 1,
                row: 1,
            },
        );
        assert_eq!(
            (inner.width(), inner.height()),
            (6, 6),
            "every sprite is a whole span"
        );
        assert_eq!(
            inner.pixel(0, 0),
            [3, 3, 0, 255],
            "gutter holds the left/top neighbour"
        );
        assert_eq!(
            inner.pixel(5, 3),
            [8, 6 - 1, 0, 255],
            "bottom gutter replicates the level edge"
        );
        let corner = cut_sprite(
            &level,
            &pyramid,
            TileKey {
                level: 0,
                col: 0,
                row: 0,
            },
        );
        assert_eq!(corner.pixel(0, 0), [0, 0, 0, 255]);
        let last = cut_sprite(
            &level,
            &pyramid,
            TileKey {
                level: 0,
                col: 2,
                row: 0,
            },
        );
        assert_eq!((last.width(), last.height()), (6, 6));
        assert_eq!(
            last.pixel(5, 1),
            [9, 0, 0, 255],
            "past the level the edge repeats"
        );
        assert_eq!(last.pixel(3, 1), [9, 0, 0, 255]);
    }

    #[test]
    #[should_panic(expected = "wrong level image")]
    fn sprites_need_their_own_level() {
        let pyramid = Pyramid::new(10, 6, TileGrid::new(4, 1));
        let _ = cut_sprite(
            &Bgra8Image::filled(5, 3, [0; 4]),
            &pyramid,
            TileKey {
                level: 0,
                col: 0,
                row: 0,
            },
        );
    }
}
