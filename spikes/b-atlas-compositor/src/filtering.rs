//! Gamma-space against linear-light filtering of high-contrast fine detail.
//!
//! GPUI's wgpu atlas stores sprites as `Bgra8Unorm`, so its bilinear sampler
//! mixes sRGB codes; an `Bgra8UnormSrgb` atlas would decode each tap to
//! linear light before mixing. Leafturn's pyramid levels are built by a
//! linear-light 2× box filter, and the rung-2 compositor samples the level
//! the pyramid selects with linear-light bilinear. This module draws the same
//! source each way at a fractional zoom and measures each against the exact
//! linear-light area average of level 0 (#156).
//!
//! The two atlas methods model the sampler, with the output pixel centre
//! mapped to texel coordinates exactly as GPUI maps a sprite drawn at the
//! level's residual scale. `gpu-filter` checks the model against real GPUs.

use std::num::NonZeroUsize;
use std::sync::Arc;

use lt_core::geom::{Affine, Rect};
use lt_core::pyramid::{Pyramid, TileGrid};
use lt_raster::compose::Filter;
use lt_raster::image::Bgra8Image;
use lt_raster::source::{LevelSprites, Pattern};
use lt_raster::srgb;
use lt_raster::viewport::{self, Layer, Resolution};
use serde_json::{Value, json};

/// Output pixels left out at each edge, where clamping and the rung-2
/// transparent surround differ from the reference for reasons other than
/// the filter.
const MARGIN: u32 = 8;

/// A high-contrast test page at level 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixture {
    /// The 2 px checkerboard the seam checks use.
    Checker2px,
    /// Alternating 1 px black and white columns: fine hatching.
    Lines1px,
    /// A binarised 45° dot screen, 5 px period, 34% black: a manga screentone
    /// as a 600 dpi scan leaves it.
    Screentone,
}

impl Fixture {
    /// Every fixture.
    pub const ALL: [Self; 3] = [Self::Checker2px, Self::Lines1px, Self::Screentone];

    /// The fixture's name in reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Checker2px => "checker2px",
            Self::Lines1px => "lines1px",
            Self::Screentone => "screentone",
        }
    }

    /// The fixture as a `width × height` level-0 image.
    #[must_use]
    pub fn image(self, width: u32, height: u32) -> Bgra8Image {
        Bgra8Image::from_fn(width, height, |x, y| match self {
            Self::Checker2px => Pattern::Checker2px.sample(x, y, width, height),
            Self::Lines1px => Pattern::Columns1px.sample(x, y, width, height),
            Self::Screentone => {
                const PERIOD: f64 = 5.0;
                const RADIUS: f64 = 0.33;
                let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let cell = |v: f64| v.rem_euclid(PERIOD) / PERIOD - 0.5;
                let (u, v) = (
                    cell((cx + cy) * std::f64::consts::FRAC_1_SQRT_2),
                    cell((cx - cy) * std::f64::consts::FRAC_1_SQRT_2),
                );
                let code = if u * u + v * v < RADIUS * RADIUS {
                    0
                } else {
                    255
                };
                [code, code, code, 255]
            }
        })
    }
}

/// How the page is drawn at a fractional zoom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The stock atlas: bilinear over sRGB codes of the selected level.
    AtlasGamma,
    /// An sRGB atlas: bilinear over linear light of the selected level.
    AtlasLinear,
    /// The rung-2 compositor, `lt_raster::viewport::render`, as it refines a
    /// still at rest.
    Rung2,
}

impl Method {
    /// Every method.
    pub const ALL: [Self; 3] = [Self::AtlasGamma, Self::AtlasLinear, Self::Rung2];

    /// The method's name in reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AtlasGamma => "atlas_gamma",
            Self::AtlasLinear => "atlas_linear",
            Self::Rung2 => "rung2_linear",
        }
    }
}

/// A page and its pyramid, ready to draw at any zoom.
pub struct Page {
    level0: Bgra8Image,
    source: Arc<LevelSprites>,
}

impl Page {
    /// Builds every level of `level0` with the pyramid's linear-light box
    /// filter.
    #[must_use]
    pub fn new(level0: Bgra8Image) -> Self {
        let pyramid = Pyramid::new(level0.width(), level0.height(), TileGrid::DEFAULT);
        let source = Arc::new(LevelSprites::new(level0.clone(), pyramid));
        Self { level0, source }
    }

    /// The output size at `zoom`: the page's extent, floored to whole pixels.
    #[must_use]
    pub fn size(&self, zoom: f64) -> (u32, u32) {
        let edge = |v: u32| lt_core::geom::floor_clamped(f64::from(v) * zoom, u32::MAX);
        (edge(self.level0.width()), edge(self.level0.height()))
    }

    /// The level the reader draws at `zoom` device pixels per source pixel.
    #[must_use]
    pub fn level(&self, zoom: f64) -> u8 {
        lt_raster::source::SpriteSource::pyramid(self.source.as_ref()).select_level(
            1.0 / zoom,
            None,
            0.0,
        )
    }

    /// What an atlas draws at `zoom`: the selected level and the device
    /// pixels per level texel.
    #[must_use]
    pub fn atlas_input(&self, zoom: f64) -> (&Bgra8Image, f64) {
        let level = self.level(zoom);
        (self.source.level(level), zoom * f64::from(1u32 << level))
    }

    /// The page drawn by `method` at `zoom`, one output pixel per device
    /// pixel, the page's origin on a device pixel corner.
    #[must_use]
    pub fn draw(&self, method: Method, zoom: f64) -> Bgra8Image {
        let (width, height) = self.size(zoom);
        match method {
            Method::Rung2 => {
                let layer = Layer {
                    source: self.source.clone(),
                    crop: lt_raster::source::SpriteSource::pyramid(self.source.as_ref()).bounds(),
                    source_to_device: Affine::scale(zoom, zoom),
                };
                let extent = Rect::from_size(f64::from(width), f64::from(height));
                viewport::render(
                    &[layer],
                    extent,
                    Filter::Bilinear,
                    Resolution::Full,
                    NonZeroUsize::new(4).expect("non-zero"),
                )
            }
            Method::AtlasGamma | Method::AtlasLinear => {
                let (level, scale) = self.atlas_input(zoom);
                bilinear(level, scale, (width, height), method == Method::AtlasLinear)
            }
        }
    }

    /// The exact linear-light area average of level 0 over each output
    /// pixel at `zoom`: what a perfect box prefilter would show.
    #[must_use]
    pub fn reference(&self, zoom: f64) -> Bgra8Image {
        let (width, height) = self.size(zoom);
        let weights = |out: u32, extent: u32| -> Vec<Vec<(u32, f64)>> {
            (0..out)
                .map(|i| {
                    let (lo, hi) = (f64::from(i) / zoom, f64::from(i + 1) / zoom);
                    let first = lt_core::geom::floor_clamped(lo, extent - 1);
                    let last = lt_core::geom::floor_clamped(hi, extent - 1);
                    (first..=last)
                        .map(|t| {
                            let t0 = f64::from(t).max(lo);
                            let t1 = f64::from(t + 1).min(hi);
                            (t, (t1 - t0).max(0.0) * zoom)
                        })
                        .filter(|&(_, w)| w > 0.0)
                        .collect()
                })
                .collect()
        };
        let (columns, rows) = (
            weights(width, self.level0.width()),
            weights(height, self.level0.height()),
        );
        Bgra8Image::from_fn(width, height, |x, y| {
            let mut sum = [0.0f64; 3];
            for &(sy, wy) in &rows[y as usize] {
                for &(sx, wx) in &columns[x as usize] {
                    let texel = self.level0.pixel(sx, sy);
                    for (channel, total) in sum.iter_mut().enumerate() {
                        *total += f64::from(srgb::decode(texel[channel])) * wx * wy;
                    }
                }
            }
            #[allow(clippy::cast_possible_truncation)] // Linear light is in [0, 1].
            let code = |v: f64| srgb::encode(v as f32);
            [code(sum[0]), code(sum[1]), code(sum[2]), 255]
        })
    }
}

/// Bilinear sampling of `level` drawn at `scale` output pixels per texel,
/// edges clamped, mixing either sRGB codes or linear light.
fn bilinear(
    level: &Bgra8Image,
    scale: f64,
    (width, height): (u32, u32),
    linear: bool,
) -> Bgra8Image {
    let decode = |code: u8| {
        if linear {
            f64::from(srgb::decode(code))
        } else {
            f64::from(code) / 255.0
        }
    };
    let encode = |v: f64| {
        if linear {
            #[allow(clippy::cast_possible_truncation)] // Linear light is in [0, 1].
            let code = srgb::encode(v as f32);
            code
        } else {
            u8::try_from(lt_core::geom::floor_clamped(v * 255.0 + 0.5, 255)).expect("clamped")
        }
    };
    let taps = |p: u32, extent: u32| {
        let t = (f64::from(p) + 0.5) / scale - 0.5;
        let floor = t.floor();
        let clamp = |v: f64| lt_core::geom::floor_clamped(v.max(0.0), extent - 1);
        (clamp(floor), clamp(floor + 1.0), t - floor)
    };
    Bgra8Image::from_fn(width, height, |x, y| {
        let (x0, x1, fx) = taps(x, level.width());
        let (y0, y1, fy) = taps(y, level.height());
        let mut out = [0, 0, 0, 255];
        for (channel, value) in out.iter_mut().take(3).enumerate() {
            let at = |sx, sy| decode(level.pixel(sx, sy)[channel]);
            let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
            let bottom = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
            *value = encode(top * (1.0 - fy) + bottom * fy);
        }
        out
    })
}

/// How far `image` is from `reference`, inside the margin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Error {
    /// Root-mean-square difference in 8-bit sRGB codes, over every colour
    /// channel: roughly perceptual, and dominated by the filter kernel.
    pub rmse: f64,
    /// Root-mean-square difference in linear light, scaled to 0–255.
    pub rmse_linear: f64,
    /// Largest difference in 8-bit codes.
    pub max: u8,
    /// Mean linear light against the reference's, in percent: negative is
    /// darker. Energy conservation of the filter.
    pub energy_percent: f64,
}

/// Compares two equally sized images away from their edges.
///
/// # Panics
///
/// Panics when the sizes differ or leave nothing inside the margin.
#[must_use]
pub fn error(image: &Bgra8Image, reference: &Bgra8Image) -> Error {
    assert_eq!(
        (image.width(), image.height()),
        (reference.width(), reference.height()),
        "sizes differ"
    );
    assert!(
        image.width() > 2 * MARGIN && image.height() > 2 * MARGIN,
        "nothing inside the margin"
    );
    let (mut squares, mut linear_squares, mut max) = (0.0, 0.0, 0u8);
    let (mut light, mut expected, mut samples) = (0.0, 0.0, 0u32);
    for y in MARGIN..image.height() - MARGIN {
        for x in MARGIN..image.width() - MARGIN {
            let (got, want) = (image.pixel(x, y), reference.pixel(x, y));
            for channel in 0..3 {
                let diff = got[channel].abs_diff(want[channel]);
                squares += f64::from(diff) * f64::from(diff);
                max = max.max(diff);
                let (got, want) = (
                    f64::from(srgb::decode(got[channel])),
                    f64::from(srgb::decode(want[channel])),
                );
                linear_squares += (got - want) * (got - want);
                light += got;
                expected += want;
                samples += 1;
            }
        }
    }
    Error {
        rmse: (squares / f64::from(samples)).sqrt(),
        rmse_linear: (linear_squares / f64::from(samples)).sqrt() * 255.0,
        max,
        energy_percent: (light / expected - 1.0) * 100.0,
    }
}

/// One JSON line per method for `fixture` at `zoom`, on a `size`² page.
#[must_use]
pub fn measure(fixture: Fixture, size: u32, zoom: f64) -> Vec<Value> {
    let page = Page::new(fixture.image(size, size));
    let reference = page.reference(zoom);
    Method::ALL
        .iter()
        .map(|&method| {
            let found = error(&page.draw(method, zoom), &reference);
            json!({
                "fixture": fixture.name(), "zoom": zoom, "level": page.level(zoom),
                "method": method.name(), "rmse": found.rmse,
                "rmse_linear": found.rmse_linear, "max": found.max,
                "energy_percent": found.energy_percent,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZOOMS: [f64; 4] = [1.25, 1.5, 0.75, 0.4];

    fn errors(fixture: Fixture, size: u32, zoom: f64) -> [Error; 3] {
        let page = Page::new(fixture.image(size, size));
        let reference = page.reference(zoom);
        Method::ALL.map(|method| error(&page.draw(method, zoom), &reference))
    }

    #[test]
    fn the_reference_conserves_energy_and_flat_pages_have_no_error() {
        let page = Page::new(Bgra8Image::filled(64, 64, [90, 90, 90, 255]));
        for zoom in ZOOMS {
            let reference = page.reference(zoom);
            for method in Method::ALL {
                let found = error(&page.draw(method, zoom), &reference);
                assert_eq!(found.max, 0, "{method:?} at {zoom}");
                assert!(found.energy_percent.abs() < 1e-9);
            }
        }
        // A 2 px checkerboard averages to half of white's light at any zoom.
        let checker = Page::new(Fixture::Checker2px.image(256, 256));
        for zoom in ZOOMS {
            let found = error(
                &checker.reference(zoom),
                &Bgra8Image::filled(
                    lt_core::geom::floor_clamped(256.0 * zoom, 1024),
                    lt_core::geom::floor_clamped(256.0 * zoom, 1024),
                    [188, 188, 188, 255],
                ),
            );
            assert!(found.energy_percent.abs() < 1.0, "{zoom}: {found:?}");
        }
    }

    #[test]
    fn the_srgb_atlas_model_matches_the_rung_2_compositor() {
        // Both are linear-light bilinear over the same level: the model's
        // texel mapping is the compositor's.
        for fixture in Fixture::ALL {
            for zoom in ZOOMS {
                let page = Page::new(fixture.image(256, 256));
                let found = error(
                    &page.draw(Method::AtlasLinear, zoom),
                    &page.draw(Method::Rung2, zoom),
                );
                assert!(found.max <= 1, "{fixture:?} at {zoom}: {found:?}");
            }
        }
    }

    #[test]
    fn gamma_space_filtering_darkens_fine_detail_and_linear_light_does_not() {
        // Level 0 at fractional zooms: the stock atlas loses 14–40% of the
        // light of every fixture; linear light keeps it within 1%. The sRGB
        // code error is not compared: magnified, it measures the bilinear
        // kernel against the box reference more than the colour space.
        for fixture in Fixture::ALL {
            for zoom in [1.25, 1.5, 0.75] {
                let [gamma, linear, rung2] = errors(fixture, 256, zoom);
                assert!(
                    gamma.energy_percent < -12.0,
                    "{fixture:?} at {zoom}: gamma {gamma:?}"
                );
                for found in [linear, rung2] {
                    assert!(
                        found.energy_percent.abs() < 1.0 && found.rmse_linear < gamma.rmse_linear,
                        "{fixture:?} at {zoom}: {found:?} against gamma {gamma:?}"
                    );
                }
            }
        }
        // At 0.4 a page wider than one tile draws level 1 of the linear-light
        // pyramid: 1 px lines average to flat grey there, so the colour space
        // no longer matters, but the 2 px checkerboard becomes a 1 px one and
        // the gamma error grows.
        let [gamma, linear, _] = errors(Fixture::Lines1px, 768, 0.4);
        assert_eq!((gamma.max, gamma.rmse), (linear.max, linear.rmse));
        let [gamma, linear, _] = errors(Fixture::Checker2px, 768, 0.4);
        assert!(gamma.energy_percent < -45.0 && linear.energy_percent.abs() < 1.0);
    }

    #[test]
    fn measurements_name_their_case() {
        let rows = measure(Fixture::Screentone, 64, 1.25);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["method"], "atlas_gamma");
        assert_eq!(rows[2]["fixture"], "screentone");
        assert_eq!(rows[1]["level"], 0);
        assert!(rows.iter().all(|row| row["rmse"].is_number()));
    }
}
