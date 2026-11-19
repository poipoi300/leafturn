//! The CPU reference compositor.
//!
//! Every output pixel centre is inverse-mapped into one source level, so the
//! result depends only on the transform, never on how the output is split
//! into bands or tiles. Bilinear reconstruction runs in premultiplied linear
//! light; nearest is exact at any scale.

use std::num::NonZeroUsize;

use lt_core::geom::{Affine, Point};
use lt_core::pyramid::{Pyramid, TileKey};

use crate::image::{Bgra8Image, pixel_offset};
use crate::levels::unpremultiply_encode;
use crate::srgb;

/// How source texels are reconstructed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// The texel under the pixel centre, exactly.
    Nearest,
    /// Bilinear interpolation in premultiplied linear light, edges clamped.
    Bilinear,
}

/// Random access to one source level's texels.
pub trait Texels: Sync {
    /// Level width in texels.
    fn width(&self) -> u32;

    /// Level height in texels.
    fn height(&self) -> u32;

    /// The texel at `(x, y)` followed by its right, lower and lower-right
    /// neighbours, each clamped to the level edge. `None` when the texel's
    /// tile is not resident.
    fn quad(&self, x: u32, y: u32) -> Option<[[u8; 4]; 4]>;
}

impl Texels for Bgra8Image {
    fn width(&self) -> u32 {
        Self::width(self)
    }

    fn height(&self) -> u32 {
        Self::height(self)
    }

    fn quad(&self, x: u32, y: u32) -> Option<[[u8; 4]; 4]> {
        let right = (x + 1).min(Self::width(self) - 1);
        let below = (y + 1).min(Self::height(self) - 1);
        Some([
            self.pixel(x, y),
            self.pixel(right, y),
            self.pixel(x, below),
            self.pixel(right, below),
        ])
    }
}

/// One pyramid level read straight from resident gutter sprites.
///
/// Because every sprite carries at least a 1 px gutter, all four bilinear
/// taps come from the sprite holding the top-left tap.
#[derive(Debug)]
pub struct SpriteLevel<'a> {
    width: u32,
    height: u32,
    interior: u32,
    gutter: u32,
    cols: u32,
    sprites: Vec<Option<&'a Bgra8Image>>,
}

impl<'a> SpriteLevel<'a> {
    /// Gathers the resident sprites of `level`.
    ///
    /// # Panics
    ///
    /// Panics when the pyramid's grid has no gutter, since bilinear taps would
    /// then cross sprites.
    pub fn new(
        pyramid: &Pyramid,
        level: u8,
        mut sprite: impl FnMut(TileKey) -> Option<&'a Bgra8Image>,
    ) -> Self {
        let grid = pyramid.grid();
        assert!(grid.gutter() >= 1, "sprite sampling needs a gutter");
        let dims = pyramid.level(level);
        let sprites = (0..dims.rows)
            .flat_map(|row| (0..dims.cols).map(move |col| TileKey { level, col, row }))
            .map(&mut sprite)
            .collect();
        Self {
            width: dims.width,
            height: dims.height,
            interior: grid.interior(),
            gutter: grid.gutter(),
            cols: dims.cols,
            sprites,
        }
    }
}

impl Texels for SpriteLevel<'_> {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn quad(&self, x: u32, y: u32) -> Option<[[u8; 4]; 4]> {
        let (col, row) = (x / self.interior, y / self.interior);
        let index = usize::try_from(row * self.cols + col).expect("tile index fits usize");
        let sprite = self.sprites[index]?;
        let lx = x - col * self.interior + self.gutter;
        let ly = y - row * self.interior + self.gutter;
        // The gutter replicates the level edge, so +1 is the clamped neighbour.
        Some([
            sprite.pixel(lx, ly),
            sprite.pixel(lx + 1, ly),
            sprite.pixel(lx, ly + 1),
            sprite.pixel(lx + 1, ly + 1),
        ])
    }
}

/// What to draw into the output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Composition {
    /// Maps output pixel coordinates to source level coordinates.
    pub device_to_level: Affine,
    /// Reconstruction filter.
    pub filter: Filter,
    /// Straight BGRA shown outside the source and under its transparency.
    pub background: [u8; 4],
}

/// Pixels the compositor could not source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComposeStats {
    /// Output pixels whose source tile was not resident.
    pub missing: u64,
}

/// Draws `source` into every pixel of `out`, splitting rows across `threads`.
pub fn compose(
    out: &mut Bgra8Image,
    source: &impl Texels,
    job: &Composition,
    threads: NonZeroUsize,
) -> ComposeStats {
    let width = out.width();
    let row_bytes = pixel_offset(width, 0, 1);
    if row_bytes == 0 || out.height() == 0 {
        return ComposeStats::default();
    }
    let rows_per_band = out
        .height()
        .div_ceil(u32::try_from(threads.get()).unwrap_or(u32::MAX));
    let band_bytes = row_bytes * usize::try_from(rows_per_band).expect("rows fit usize");
    let missing = std::thread::scope(|scope| {
        let bands: Vec<_> = out
            .as_bytes_mut()
            .chunks_mut(band_bytes)
            .zip((0..).step_by(usize::try_from(rows_per_band).expect("rows fit usize")))
            .map(|(band, first_row)| {
                scope.spawn(move || compose_band(band, width, first_row, source, job))
            })
            .collect();
        bands
            .into_iter()
            .map(|band| band.join().expect("compositor band panicked"))
            .sum()
    });
    ComposeStats { missing }
}

fn compose_band(
    band: &mut [u8],
    width: u32,
    first_row: u32,
    source: &impl Texels,
    job: &Composition,
) -> u64 {
    let decode = |c: u8| srgb::decode(c);
    let bg_alpha = f32::from(job.background[3]) / 255.0;
    let background = [
        decode(job.background[0]) * bg_alpha,
        decode(job.background[1]) * bg_alpha,
        decode(job.background[2]) * bg_alpha,
        bg_alpha,
    ];
    let (w, h) = (f64::from(source.width()), f64::from(source.height()));
    let map = job.device_to_level;
    let mut missing = 0;
    for (row, pixels) in (first_row..).zip(band.chunks_exact_mut(pixel_offset(width, 0, 1))) {
        let y = f64::from(row) + 0.5;
        for (column, out) in (0u32..).zip(pixels.as_chunks_mut::<4>().0) {
            // Direct evaluation, not accumulation, so ties resolve identically
            // however the output is split.
            let p = map.apply(Point::new(f64::from(column) + 0.5, y));
            let sample = if p.x >= 0.0 && p.y >= 0.0 && p.x < w && p.y < h {
                match job.filter {
                    Filter::Nearest => nearest(source, p),
                    Filter::Bilinear => bilinear(source, p),
                }
            } else {
                Some([0.0; 4])
            };
            let premultiplied = sample.unwrap_or_else(|| {
                missing += 1;
                [0.0; 4]
            });
            let cover = 1.0 - premultiplied[3];
            let mixed: [f32; 4] = std::array::from_fn(|i| premultiplied[i] + background[i] * cover);
            out.copy_from_slice(&unpremultiply_encode(mixed));
        }
    }
    missing
}

fn premultiply(texel: [u8; 4]) -> [f32; 4] {
    let alpha = f32::from(texel[3]) / 255.0;
    [
        srgb::decode(texel[0]) * alpha,
        srgb::decode(texel[1]) * alpha,
        srgb::decode(texel[2]) * alpha,
        alpha,
    ]
}

fn nearest(source: &impl Texels, p: Point) -> Option<[f32; 4]> {
    let x = lt_core::geom::floor_clamped(p.x, source.width() - 1);
    let y = lt_core::geom::floor_clamped(p.y, source.height() - 1);
    source.quad(x, y).map(|quad| premultiply(quad[0]))
}

#[allow(clippy::cast_possible_truncation)] // Weights narrow to the f32 working precision.
fn bilinear(source: &impl Texels, p: Point) -> Option<[f32; 4]> {
    let (sx, sy) = (p.x - 0.5, p.y - 0.5);
    let (fx0, fy0) = (sx.floor(), sy.floor());
    let x = lt_core::geom::floor_clamped(fx0, source.width() - 1);
    let y = lt_core::geom::floor_clamped(fy0, source.height() - 1);
    // Before the first texel centre the left/top tap is the edge itself.
    let fx = if fx0 < 0.0 { 0.0 } else { (sx - fx0) as f32 };
    let fy = if fy0 < 0.0 { 0.0 } else { (sy - fy0) as f32 };
    let quad = source.quad(x, y)?.map(premultiply);
    Some(std::array::from_fn(|i| {
        let top = quad[0][i] + (quad[1][i] - quad[0][i]) * fx;
        let bottom = quad[2][i] + (quad[3][i] - quad[2][i]) * fx;
        top + (bottom - top) * fy
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use lt_core::pyramid::TileGrid;

    use super::*;
    use crate::source::{Pattern, SpriteSource, TestCard};

    const ONE: NonZeroUsize = NonZeroUsize::MIN;

    fn job(map: Affine, filter: Filter) -> Composition {
        Composition {
            device_to_level: map,
            filter,
            background: [0, 0, 255, 255],
        }
    }

    #[test]
    fn identity_nearest_and_bilinear_copy_the_source() {
        let source =
            Bgra8Image::from_fn(7, 5, |x, y| Pattern::Scene.sample(x * 40, y * 40, 280, 200));
        for filter in [Filter::Nearest, Filter::Bilinear] {
            let mut out = Bgra8Image::filled(7, 5, [0; 4]);
            let stats = compose(&mut out, &source, &job(Affine::IDENTITY, filter), ONE);
            assert_eq!(out, source, "{filter:?}");
            assert_eq!(stats.missing, 0);
        }
    }

    #[test]
    fn nearest_is_exact_at_fractional_zoom() {
        let source = Bgra8Image::from_fn(64, 64, |x, y| Pattern::Checker1px.sample(x, y, 64, 64));
        let zoom = 1.37;
        let mut out = Bgra8Image::filled(80, 80, [0; 4]);
        let map = Affine::scale(1.0 / zoom, 1.0 / zoom);
        compose(&mut out, &source, &job(map, Filter::Nearest), ONE);
        for y in 0..80u32 {
            for x in 0..80u32 {
                let p = map.apply(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
                let (sx, sy) = (
                    lt_core::geom::floor_clamped(p.x, 63),
                    lt_core::geom::floor_clamped(p.y, 63),
                );
                assert_eq!(out.pixel(x, y), source.pixel(sx, sy));
            }
        }
    }

    #[test]
    fn bilinear_blends_in_linear_light() {
        let source = Bgra8Image::from_fn(2, 1, |x, _| {
            if x == 0 {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            }
        });
        let mut out = Bgra8Image::filled(1, 1, [0; 4]);
        // Output pixel centre (0.5, 0.5) maps to the midpoint of the two texel centres.
        compose(
            &mut out,
            &source,
            &job(Affine::translate(0.5, 0.0), Filter::Bilinear),
            ONE,
        );
        assert_eq!(out.pixel(0, 0), [188, 188, 188, 255]);
    }

    #[test]
    fn outside_the_source_shows_the_background() {
        let source = Bgra8Image::filled(4, 4, [10, 20, 30, 255]);
        let mut out = Bgra8Image::filled(8, 1, [0; 4]);
        compose(
            &mut out,
            &source,
            &job(Affine::IDENTITY, Filter::Bilinear),
            ONE,
        );
        assert_eq!(out.pixel(3, 0), [10, 20, 30, 255]);
        assert_eq!(out.pixel(4, 0), [0, 0, 255, 255]);
    }

    #[test]
    fn transparency_composites_over_the_background() {
        let source = Bgra8Image::filled(1, 1, [0, 0, 0, 0]);
        let mut out = Bgra8Image::filled(1, 1, [0; 4]);
        compose(
            &mut out,
            &source,
            &job(Affine::IDENTITY, Filter::Nearest),
            ONE,
        );
        assert_eq!(out.pixel(0, 0), [0, 0, 255, 255]);
    }

    #[test]
    fn banding_across_threads_does_not_change_the_result() {
        let source =
            Bgra8Image::from_fn(97, 61, |x, y| Pattern::Scene.sample(x * 3, y * 5, 300, 300));
        let map = Affine::translate(-50.0, -40.0)
            .then(Affine::rotate(0.4))
            .then(Affine::scale(0.8, 0.8))
            .then(Affine::translate(48.0, 30.0));
        let mut single = Bgra8Image::filled(83, 67, [0; 4]);
        compose(&mut single, &source, &job(map, Filter::Bilinear), ONE);
        for threads in [2, 3, 7, 200] {
            let mut banded = Bgra8Image::filled(83, 67, [0; 4]);
            compose(
                &mut banded,
                &source,
                &job(map, Filter::Bilinear),
                NonZeroUsize::new(threads).unwrap(),
            );
            assert_eq!(banded, single, "{threads} threads");
        }
        let mut empty = Bgra8Image::filled(0, 3, [0; 4]);
        assert_eq!(
            compose(&mut empty, &source, &job(map, Filter::Bilinear), ONE).missing,
            0
        );
    }

    #[test]
    fn sprite_levels_sample_exactly_like_the_whole_level() {
        let pyramid = Pyramid::new(1300, 700, TileGrid::new(250, 1));
        let card = TestCard::new(pyramid.clone(), Pattern::Scene, std::time::Duration::ZERO);
        let whole = Bgra8Image::from_fn(1300, 700, |x, y| Pattern::Scene.sample(x, y, 1300, 700));
        let sprites: HashMap<TileKey, Bgra8Image> = (0..pyramid.level(0).rows)
            .flat_map(|row| {
                (0..pyramid.level(0).cols).map(move |col| TileKey { level: 0, col, row })
            })
            .map(|key| (key, card.sprite(key)))
            .collect();
        let level = SpriteLevel::new(&pyramid, 0, |key| sprites.get(&key));
        let map = Affine::rotate(0.3)
            .then(Affine::scale(0.9, 0.9))
            .then(Affine::translate(100.0, -50.0));
        for filter in [Filter::Nearest, Filter::Bilinear] {
            let mut from_sprites = Bgra8Image::filled(400, 300, [0; 4]);
            let mut from_whole = Bgra8Image::filled(400, 300, [0; 4]);
            compose(&mut from_sprites, &level, &job(map, filter), ONE);
            compose(&mut from_whole, &whole, &job(map, filter), ONE);
            assert_eq!(from_sprites, from_whole, "{filter:?}");
        }
    }

    #[test]
    fn missing_sprites_are_counted_and_show_the_background() {
        let pyramid = Pyramid::new(600, 100, TileGrid::new(250, 1));
        let card = TestCard::new(pyramid.clone(), Pattern::Scene, std::time::Duration::ZERO);
        let first = card.sprite(TileKey {
            level: 0,
            col: 0,
            row: 0,
        });
        let level = SpriteLevel::new(&pyramid, 0, |key| (key.col == 0).then_some(&first));
        let mut out = Bgra8Image::filled(600, 1, [0; 4]);
        let stats = compose(
            &mut out,
            &level,
            &job(Affine::IDENTITY, Filter::Nearest),
            ONE,
        );
        assert_eq!(stats.missing, 350);
        assert_eq!(out.pixel(599, 0), [0, 0, 255, 255]);
    }

    #[test]
    #[should_panic(expected = "sprite sampling needs a gutter")]
    fn gutterless_grids_cannot_back_a_sprite_level() {
        let pyramid = Pyramid::new(10, 10, TileGrid::new(8, 0));
        let _ = SpriteLevel::new(&pyramid, 0, |_| None);
    }
}
