//! Producers of pyramid sprites.

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use lt_core::{
    pyramid::{Pyramid, TileGrid, TileKey},
    read_guard::ReadGuard,
};
use lt_format_api::RegionChunks;

use crate::color::ColorDiagnostics;
use crate::image::Bgra8Image;
use crate::levels::{build_levels, cut_sprite, sprite_from_fn};

/// Produces the sprites of one pyramid on demand, from any thread.
pub trait SpriteSource: Send + Sync {
    /// The pyramid the sprites belong to.
    fn pyramid(&self) -> &Pyramid;

    /// Logical 100% display size when the pyramid extends beyond it for crisp
    /// vector/document zoom rendering. `None` for fixed-resolution bitmaps.
    fn layout_size(&self) -> Option<(u32, u32)> {
        None
    }

    /// Renders the sprite of `key`: the interior plus the gutter, edge pixels
    /// replicated beyond the level. A source-backed pyramid returns its
    /// in-memory preview here, including the coarse tile used at first paint.
    fn sprite(&self, key: TileKey) -> Bgra8Image;

    /// Whether synchronous bitmap sprites are enlarged from a lower-resolution
    /// preview. The display can use these while asking for decoded regions.
    fn uses_bitmap_preview(&self) -> bool {
        false
    }

    /// Read and scratch reservations for a source-backed tile.
    fn tile_read(&self, _key: TileKey) -> Option<TileRead> {
        None
    }

    /// What a watchdog sees of the reads behind source-backed tiles, if a
    /// mount can stop answering them.
    fn read_guard(&self) -> Option<Arc<dyn ReadGuard>> {
        None
    }

    /// Colour management diagnostics for this page, when decoded through the
    /// colour pipeline.
    fn color_diagnostics(&self) -> Option<&ColorDiagnostics> {
        None
    }

    /// Produces a requested tile while holding its decode reservation.
    ///
    /// # Errors
    ///
    /// Returns a source, codec or cancellation failure for a source-backed tile.
    fn decode_sprite(
        &self,
        key: TileKey,
        _cancelled: &Arc<AtomicBool>,
    ) -> Result<Bgra8Image, String> {
        Ok(self.sprite(key))
    }
}

/// The staging and IO permit required to produce a source-backed sprite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileRead {
    /// Input memory, including provider-open metadata.
    pub input: u64,
    /// Working bytes, including the decoded region before conversion.
    pub scratch: u64,
    /// Source device for scheduler read permits.
    pub volume: u64,
    /// Whether an archive reader shares a single cursor.
    pub serial: bool,
}

/// Sprites cut from fully decoded levels, for pages small enough to hold.
#[derive(Clone, Debug)]
pub struct LevelSprites {
    pyramid: Pyramid,
    levels: Vec<Bgra8Image>,
    color: Option<ColorDiagnostics>,
}

impl LevelSprites {
    /// Builds every level from the level-0 image.
    #[must_use]
    pub fn new(level0: Bgra8Image, pyramid: Pyramid) -> Self {
        let levels = build_levels(level0, &pyramid);
        Self {
            pyramid,
            levels,
            color: None,
        }
    }

    /// Wraps pre-built pyramid levels (e.g. downsampled in premultiplied linear
    /// light before a single presentation encode).
    ///
    /// # Panics
    ///
    /// Panics if `levels` does not match every level of `pyramid`.
    #[must_use]
    pub fn from_levels(pyramid: Pyramid, levels: Vec<Bgra8Image>) -> Self {
        assert_eq!(
            levels.len(),
            usize::from(pyramid.top_level()) + 1,
            "level count must match pyramid"
        );
        for (level, image) in levels.iter().enumerate() {
            let dims = pyramid.level(u8::try_from(level).expect("level fits u8"));
            assert_eq!(
                (image.width(), image.height()),
                (dims.width, dims.height),
                "level {level} dimensions must match pyramid"
            );
        }
        Self {
            pyramid,
            levels,
            color: None,
        }
    }

    /// Attaches colour management diagnostics to this sprite pyramid.
    #[must_use]
    pub fn with_color_diagnostics(mut self, diagnostics: ColorDiagnostics) -> Self {
        self.color = Some(diagnostics);
        self
    }

    /// One decoded level.
    #[must_use]
    pub fn level(&self, level: u8) -> &Bgra8Image {
        &self.levels[usize::from(level)]
    }
}

impl SpriteSource for LevelSprites {
    fn pyramid(&self) -> &Pyramid {
        &self.pyramid
    }

    fn sprite(&self, key: TileKey) -> Bgra8Image {
        cut_sprite(self.level(key.level), &self.pyramid, key)
    }

    fn color_diagnostics(&self) -> Option<&ColorDiagnostics> {
        self.color.as_ref()
    }
}

/// Source-backed tiles over a resident preview. The nominal pyramid uses
/// the reader's source size limit, and each tile maps back to native samples.
pub struct RegionSprites {
    pyramid: Pyramid,
    preview: Bgra8Image,
    native: (u32, u32),
    orientation: u8,
    read: TileRead,
    chunks: Option<RegionChunks>,
    decode: Box<DecodeRegion>,
    guard: Option<Arc<dyn ReadGuard>>,
    color: Option<ColorDiagnostics>,
}

type DecodeRegion =
    dyn Fn(&[u32], &[u32], &Arc<AtomicBool>) -> Result<Vec<u8>, String> + Send + Sync;

impl RegionSprites {
    /// Creates a lazy pyramid from the already validated preview.
    #[must_use]
    pub fn new(
        native: (u32, u32),
        detail: (u32, u32),
        preview: Bgra8Image,
        orientation: u8,
        read: TileRead,
        chunks: Option<RegionChunks>,
        decode: Box<DecodeRegion>,
    ) -> Self {
        let (w, h) = oriented_size(detail, orientation);
        Self {
            pyramid: Pyramid::new(w, h, TileGrid::DEFAULT),
            preview,
            native,
            orientation,
            read,
            chunks,
            decode,
            guard: None,
            color: None,
        }
    }

    /// Attaches colour management diagnostics to this lazy tile source.
    #[must_use]
    pub fn with_color_diagnostics(mut self, diagnostics: ColorDiagnostics) -> Self {
        self.color = Some(diagnostics);
        self
    }

    /// Reports the reads behind the tiles to `guard`, so a watchdog can tell
    /// a tile stuck in a mount from one busy decoding.
    #[must_use]
    pub fn with_guard(mut self, guard: Option<Arc<dyn ReadGuard>>) -> Self {
        self.guard = guard;
        self
    }

    fn preview_covers(&self, key: TileKey) -> bool {
        let size = self.pyramid.level(key.level);
        key.level == self.pyramid.top_level()
            || (size.width <= self.preview.width() && size.height <= self.preview.height())
    }

    fn axis(&self, start: u32, level: u8, extent: u32, native: u32) -> Vec<u32> {
        let scale = 1_u64 << level;
        let grid = self.pyramid.grid();
        (0..grid.sprite_edge())
            .map(|local| {
                // A tile at the far edge of a level near `u32::MAX` wide
                // reaches past `u32` once its gutter is added.
                let point = (u64::from(start) + u64::from(local))
                    .saturating_sub(u64::from(grid.gutter()))
                    .min(u64::from(extent).div_ceil(scale) - 1);
                let centre = (point * scale + scale / 2).min(u64::from(extent - 1));
                centre_sample(centre, extent, native)
            })
            .collect()
    }
}

/// Dimensions after applying the EXIF orientation.
#[must_use]
pub const fn oriented_size((width, height): (u32, u32), orientation: u8) -> (u32, u32) {
    if matches!(orientation, 5..=8) {
        (height, width)
    } else {
        (width, height)
    }
}

fn centre_sample(index: u64, extent: u32, source: u32) -> u32 {
    // u128 holds the doubled centre times any u32 source.
    let sample = (2 * u128::from(index) + 1) * u128::from(source) / (2 * u128::from(extent));
    u32::try_from(sample).expect("sample is within source")
}

impl SpriteSource for RegionSprites {
    fn pyramid(&self) -> &Pyramid {
        &self.pyramid
    }

    fn sprite(&self, key: TileKey) -> Bgra8Image {
        let size = self.pyramid.level(key.level);
        sprite_from_fn(&self.pyramid, key, |x, y| {
            self.preview.pixel(
                centre_sample(u64::from(x), size.width, self.preview.width()),
                centre_sample(u64::from(y), size.height, self.preview.height()),
            )
        })
    }

    fn uses_bitmap_preview(&self) -> bool {
        self.preview.width() < self.pyramid.width() || self.preview.height() < self.pyramid.height()
    }

    fn tile_read(&self, key: TileKey) -> Option<TileRead> {
        (!self.preview_covers(key)).then_some(self.read)
    }

    fn read_guard(&self) -> Option<Arc<dyn ReadGuard>> {
        self.guard.clone()
    }

    fn color_diagnostics(&self) -> Option<&ColorDiagnostics> {
        self.color.as_ref()
    }

    fn decode_sprite(
        &self,
        key: TileKey,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Bgra8Image, String> {
        if self.preview_covers(key) {
            return Ok(self.sprite(key));
        }
        let tile = self.pyramid.tile_rect(key);
        let native = oriented_size(self.native, self.orientation);
        let mut xs = self.axis(tile.x, key.level, self.pyramid.width(), native.0);
        let mut ys = self.axis(tile.y, key.level, self.pyramid.height(), native.1);
        if (5..=8).contains(&self.orientation) {
            std::mem::swap(&mut xs, &mut ys);
        }
        // Map oriented display coordinates back to native axes. Reversing
        // before reflection keeps each provider sampling axis nondecreasing.
        for (samples, extent, reflected) in [
            (
                &mut xs,
                self.native.0,
                matches!(self.orientation, 2 | 3 | 7 | 8),
            ),
            (
                &mut ys,
                self.native.1,
                matches!(self.orientation, 3 | 4 | 6 | 7),
            ),
        ] {
            if reflected {
                samples.reverse();
                for sample in samples {
                    *sample = extent - 1 - *sample;
                }
            }
        }
        let edge = self.pyramid.grid().sprite_edge();
        let Some(chunks) = self.chunks.filter(|limit| !limit.fits(&xs, &ys)) else {
            return (self.decode)(&xs, &ys, cancelled)
                .map(|rgba| oriented_bgra(edge, edge, rgba, self.orientation));
        };
        // Thin the expensive interior. Adjacent sprites still share exact
        // samples along all four edges and their gutters.
        let (sample_x, sample_y) = reduce_samples(&xs, &ys, chunks);
        let rgba = (self.decode)(&sample_x.samples, &sample_y.samples, cancelled)?;
        let width = sample_x.samples.len();
        let mut pixels: Vec<_> = sample_y
            .nearest
            .iter()
            .flat_map(|&y| {
                sample_x.nearest.iter().flat_map(move |&x| {
                    let i = (y * width + x) * 4;
                    i..i + 4
                })
            })
            .map(|i| rgba[i])
            .collect();
        self.decode_perimeter(&xs, &ys, chunks, cancelled, &mut pixels)?;
        Ok(oriented_bgra(edge, edge, pixels, self.orientation))
    }
}

impl RegionSprites {
    fn decode_perimeter(
        &self,
        xs: &[u32],
        ys: &[u32],
        chunks: RegionChunks,
        cancelled: &Arc<AtomicBool>,
        pixels: &mut [u8],
    ) -> Result<(), String> {
        let width = xs.len();
        let height = ys.len();
        let mut pending = vec![
            (0..2, 0..height),
            (width - 2..width, 0..height),
            (2..width - 2, 0..2),
            (2..width - 2, height - 2..height),
        ];
        while let Some((x, y)) = pending.pop() {
            if !chunks.fits(&xs[x.clone()], &ys[y.clone()]) {
                // Bound each strip decode even when the perimeter crosses
                // more native chunks than one provider call can expand.
                if x.len() >= y.len() {
                    if x.len() == 1 {
                        return Err("The provider cannot decode a single tile sample".into());
                    }
                    let split = x.start + x.len() / 2;
                    pending.push((split..x.end, y.clone()));
                    pending.push((x.start..split, y));
                } else {
                    let split = y.start + y.len() / 2;
                    pending.push((x.clone(), split..y.end));
                    pending.push((x, y.start..split));
                }
                continue;
            }
            let rgba = (self.decode)(&xs[x.clone()], &ys[y.clone()], cancelled)?;
            let row_bytes = x.len() * 4;
            for (line, row) in y.zip(rgba.chunks_exact(row_bytes)) {
                let offset = (line * width + x.start) * 4;
                pixels[offset..offset + row_bytes].copy_from_slice(row);
            }
        }
        Ok(())
    }
}

struct ReducedAxis {
    samples: Vec<u32>,
    nearest: Vec<usize>,
}

fn reduce_samples(xs: &[u32], ys: &[u32], limit: RegionChunks) -> (ReducedAxis, ReducedAxis) {
    let thin = |axis: &[u32], step: usize| {
        let indices: Vec<_> = (0..axis.len()).step_by(step).collect();
        let samples: Vec<_> = indices.iter().map(|&i| axis[i]).collect();
        (indices, samples)
    };
    let nearest = |indices: &[usize], length| {
        (0..length)
            .map(|i| {
                let right = indices.partition_point(|&j| j < i);
                if right == indices.len()
                    || (right > 0 && i - indices[right - 1] <= indices[right] - i)
                {
                    right - 1
                } else {
                    right
                }
            })
            .collect()
    };
    let mut step = 2;
    loop {
        let (x_indices, x_samples) = thin(xs, step);
        let (y_indices, y_samples) = thin(ys, step);
        if limit.fits(&x_samples, &y_samples) || step >= xs.len().max(ys.len()) {
            return (
                ReducedAxis {
                    samples: x_samples,
                    nearest: nearest(&x_indices, xs.len()),
                },
                ReducedAxis {
                    samples: y_samples,
                    nearest: nearest(&y_indices, ys.len()),
                },
            );
        }
        step *= 2;
    }
}

/// Deterministic procedural content addressed in level-0 pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// A 1 px black and white checkerboard, the hardest seam case.
    Checker1px,
    /// A 2 px checkerboard. Level pixels point-sample level-0 centres, so
    /// level 1 sees a 1 px checkerboard here, where [`Self::Checker1px`] is
    /// flat: the hardest seam case at the first reduced level.
    Checker2px,
    /// Alternating 1 px black and white columns.
    Columns1px,
    /// Smooth ramps with a 32 px and 256 px grid, for watching tiles arrive.
    Scene,
}

impl Pattern {
    /// The BGRA value of level-0 pixel `(x, y)` in a `width × height` image.
    #[must_use]
    pub fn sample(self, x: u32, y: u32, width: u32, height: u32) -> [u8; 4] {
        const BLACK: [u8; 4] = [0, 0, 0, 255];
        const WHITE: [u8; 4] = [255, 255, 255, 255];
        match self {
            Self::Checker1px => {
                if (x ^ y) & 1 == 0 {
                    BLACK
                } else {
                    WHITE
                }
            }
            Self::Checker2px => {
                if ((x >> 1) ^ (y >> 1)) & 1 == 0 {
                    BLACK
                } else {
                    WHITE
                }
            }
            Self::Columns1px => {
                if x & 1 == 0 {
                    BLACK
                } else {
                    WHITE
                }
            }
            Self::Scene => {
                if x.is_multiple_of(256) || y.is_multiple_of(256) {
                    return [32, 32, 32, 255];
                }
                if x.is_multiple_of(32) || y.is_multiple_of(32) {
                    return [96, 96, 96, 255];
                }
                let ramp = |v: u32, extent: u32| {
                    u8::try_from(u64::from(v) * 255 / u64::from(extent.max(1)))
                        .expect("ramp stays within u8")
                };
                let texture = u8::try_from(((x ^ y) >> 3) & 0x3f).expect("masked to six bits");
                [ramp(x, width), ramp(y, height), 96 + texture, 255]
            }
        }
    }
}

/// Procedural sprites with an optional fixed CPU cost per sprite, standing in
/// for a measured decode cost.
#[derive(Clone, Debug)]
pub struct TestCard {
    pyramid: Pyramid,
    pattern: Pattern,
    work: Duration,
}

impl TestCard {
    /// Creates a test card; each sprite busy-spins for `work` after it is
    /// generated, so the two costs add.
    #[must_use]
    pub const fn new(pyramid: Pyramid, pattern: Pattern, work: Duration) -> Self {
        Self {
            pyramid,
            pattern,
            work,
        }
    }

    /// The level-0 pixel sampled for level pixel `(x, y)` of `level`: the one
    /// under the level pixel's centre.
    #[must_use]
    pub fn source_pixel(&self, level: u8, x: u32, y: u32) -> (u32, u32) {
        let scale = self.pyramid.level_scale(level);
        let centre = |v: u32, extent: u32| {
            lt_core::geom::floor_clamped((f64::from(v) + 0.5) * scale, extent - 1)
        };
        (
            centre(x, self.pyramid.width()),
            centre(y, self.pyramid.height()),
        )
    }
}

impl SpriteSource for TestCard {
    fn pyramid(&self) -> &Pyramid {
        &self.pyramid
    }

    fn sprite(&self, key: TileKey) -> Bgra8Image {
        let (width, height) = (self.pyramid.width(), self.pyramid.height());
        let sprite = sprite_from_fn(&self.pyramid, key, |x, y| {
            let (sx, sy) = self.source_pixel(key.level, x, y);
            self.pattern.sample(sx, sy, width, height)
        });
        spend(self.work, Instant::now);
        sprite
    }
}

/// Busy-waits until `work` has passed on `clock`, measured from the clock's
/// first reading inside the call, so the cost adds to whatever ran before.
fn spend(work: Duration, mut clock: impl FnMut() -> Instant) {
    let started = clock();
    while clock().duration_since(started) < work {
        std::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use lt_core::pyramid::TileGrid;

    use super::*;

    #[test]
    fn source_tiles_of_the_widest_images_sample_inside_the_source() {
        let edge = u32::MAX;
        let sprites = RegionSprites::new(
            (edge, edge),
            (edge, edge),
            Bgra8Image::filled(1, 1, [0; 4]),
            6,
            TileRead {
                input: 1,
                scratch: 1,
                volume: 0,
                serial: false,
            },
            None,
            Box::new(move |xs, ys, _| {
                assert!(xs.iter().chain(ys).all(|&sample| sample < edge));
                Ok(vec![0; xs.len() * ys.len() * 4])
            }),
        );
        let level = sprites.pyramid().level(0);
        let corner = TileKey {
            level: 0,
            col: level.cols - 1,
            row: level.rows - 1,
        };
        let sprite = sprites
            .decode_sprite(corner, &Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(sprite.width(), TileGrid::DEFAULT.sprite_edge());
        assert_eq!(centre_sample(u64::from(edge - 1), edge, edge), edge - 1);
    }

    #[test]
    fn compressed_interior_can_fall_back_to_one_native_chunk() {
        let axis: Vec<_> = (0..512).map(|i| i * 8).collect();
        let chunks = RegionChunks {
            width: 64,
            height: 64,
            count: 1,
        };
        let (x, y) = reduce_samples(&axis, &axis, chunks);
        assert!(chunks.fits(&x.samples, &y.samples));
        assert_eq!(x.samples, [0]);
        assert_eq!(y.samples, [0]);
        assert_eq!(x.nearest[511], 0);
    }

    #[test]
    fn level_sprites_cut_from_their_levels() {
        let pyramid = Pyramid::new(600, 300, TileGrid::new(250, 1));
        let level0 = Bgra8Image::from_fn(600, 300, |x, _| {
            if x < 300 {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            }
        });
        let sprites = LevelSprites::new(level0, pyramid);
        let key = TileKey {
            level: 1,
            col: 0,
            row: 0,
        };
        let sprite = sprites.sprite(key);
        assert_eq!((sprite.width(), sprite.height()), (252, 252));
        assert_eq!(sprite.pixel(1, 1), [0, 0, 0, 255]);
        assert_eq!(sprite.pixel(250, 1), [255, 255, 255, 255]);
        assert_eq!(sprites.pyramid().top_level(), 2);
    }

    #[test]
    fn a_two_pixel_checkerboard_stays_visible_at_level_one_where_one_pixel_goes_flat() {
        let level_one_pixels = |pattern| {
            let card = TestCard::new(
                Pyramid::new(2000, 2000, TileGrid::DEFAULT),
                pattern,
                Duration::ZERO,
            );
            let sprite = card.sprite(TileKey {
                level: 1,
                col: 0,
                row: 0,
            });
            // Sprite pixel (1 + x, 1 + y) is level-1 pixel (x, y).
            (0..4)
                .flat_map(|y| (0..4).map(move |x| (x, y)))
                .map(|(x, y)| sprite.pixel(1 + x, 1 + y))
                .collect::<Vec<_>>()
        };
        let flat = level_one_pixels(Pattern::Checker1px);
        assert!(flat.iter().all(|pixel| *pixel == flat[0]), "{flat:?}");
        let visible = level_one_pixels(Pattern::Checker2px);
        for (i, pixel) in visible.iter().enumerate() {
            let (x, y) = (i % 4, i / 4);
            let black = (x ^ y) & 1 == 0;
            assert_eq!(
                *pixel,
                if black { [0, 0, 0, 255] } else { [255; 4] },
                "({x}, {y})"
            );
        }
    }

    #[test]
    fn test_card_level_zero_is_the_pattern_itself() {
        let card = TestCard::new(
            Pyramid::new(1000, 1000, TileGrid::DEFAULT),
            Pattern::Checker1px,
            Duration::ZERO,
        );
        let sprite = card.sprite(TileKey {
            level: 0,
            col: 1,
            row: 0,
        });
        // Sprite pixel (1, 1) is level pixel (510, 0).
        assert_eq!(
            sprite.pixel(1, 1),
            Pattern::Checker1px.sample(510, 0, 1000, 1000)
        );
        assert_eq!(
            sprite.pixel(2, 1),
            Pattern::Checker1px.sample(511, 0, 1000, 1000)
        );
        assert_eq!(card.pyramid().width(), 1000);
    }

    #[test]
    fn coarse_levels_point_sample_level_zero_centres() {
        let card = TestCard::new(
            Pyramid::new(1001, 9, TileGrid::new(250, 1)),
            Pattern::Scene,
            Duration::ZERO,
        );
        // Level 1 pixel 0 is centred on source (1, 1).
        assert_eq!(card.source_pixel(1, 0, 0), (1, 1));
        // Level 2's last pixels overhang the 1001×9 image and clamp to its edge.
        assert_eq!(card.source_pixel(2, 250, 2), (1000, 8));
    }

    #[test]
    fn work_is_spent_from_its_own_start_not_from_an_earlier_reading() {
        let epoch = Instant::now();
        let mut readings = Vec::new();
        // Each reading advances 3 ms; the first reading lands 100 ms after the
        // epoch, as if generation had already taken that long.
        let mut tick = Duration::from_millis(100);
        spend(Duration::from_millis(10), || {
            let now = tick;
            tick += Duration::from_millis(3);
            readings.push(now);
            epoch + now
        });
        let millis: Vec<_> = readings.iter().map(Duration::as_millis).collect();
        assert_eq!(millis, [100, 103, 106, 109, 112]);
    }

    #[test]
    fn patterns_follow_their_definitions() {
        assert_eq!(Pattern::Columns1px.sample(0, 5, 10, 10), [0, 0, 0, 255]);
        assert_eq!(
            Pattern::Columns1px.sample(1, 5, 10, 10),
            [255, 255, 255, 255]
        );
        assert_eq!(Pattern::Checker1px.sample(1, 1, 10, 10), [0, 0, 0, 255]);
        assert_eq!(Pattern::Scene.sample(256, 7, 1000, 1000), [32, 32, 32, 255]);
        assert_eq!(Pattern::Scene.sample(33, 64, 1000, 1000), [96, 96, 96, 255]);
        let pixel = Pattern::Scene.sample(500, 999, 1000, 1000);
        assert_eq!((pixel[0], pixel[1], pixel[3]), (127, 254, 255));
    }
}

impl LevelSprites {
    /// Builds a display pyramid from a validated tightly packed RGBA8 frame.
    ///
    /// Orientation is the EXIF value, or zero when absent. The reader's
    /// output contract validates the dimensions and byte count before use.
    ///
    /// # Panics
    ///
    /// Panics if the pixel count does not match the non-zero dimensions.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, pixels: Vec<u8>, orientation: u8) -> Self {
        let frame = oriented_bgra(width, height, pixels, orientation);
        let pyramid = Pyramid::new(frame.width(), frame.height(), TileGrid::DEFAULT);
        Self::new(frame, pyramid)
    }
}

/// Applies an EXIF orientation and swaps the channels of a packed RGBA frame.
///
/// # Panics
///
/// Panics when the pixel count differs from the dimensions.
#[must_use]
pub fn oriented_bgra(width: u32, height: u32, pixels: Vec<u8>, orientation: u8) -> Bgra8Image {
    let mut frame = image::DynamicImage::ImageRgba8(
        image::RgbaImage::from_raw(width, height, pixels).expect("validated RGBA frame"),
    );
    if let Some(orientation) = image::metadata::Orientation::from_exif(orientation) {
        frame.apply_orientation(orientation);
    }
    let frame = frame.into_rgba8();
    let (width, height) = frame.dimensions();
    let mut bytes = frame.into_raw();
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Bgra8Image::from_raw(width, height, bytes)
}

#[cfg(test)]
mod decoded_tests {
    use super::*;

    #[test]
    fn rgba_pages_are_reoriented_before_being_cut_into_bgra_sprites() {
        let page = LevelSprites::from_rgba(2, 1, vec![100, 50, 0, 255, 10, 20, 30, 128], 6);
        assert_eq!(page.pyramid().width(), 1);
        assert_eq!(page.pyramid().height(), 2);
        assert_eq!(page.level(0).pixel(0, 0), [0, 50, 100, 255]);
        assert_eq!(page.level(0).pixel(0, 1), [30, 20, 10, 128]);
        let unchanged = LevelSprites::from_rgba(2, 1, vec![100, 50, 0, 255, 10, 20, 30, 128], 0);
        assert_eq!(unchanged.pyramid().width(), 2);
        assert_eq!(unchanged.level(0).pixel(1, 0), [30, 20, 10, 128]);
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    #[derive(Debug)]
    struct Never;

    impl ReadGuard for Never {
        fn stalled_for(&self, _: Instant) -> Option<Duration> {
            None
        }

        fn abandon(&self) {}
    }

    fn lazy() -> RegionSprites {
        RegionSprites::new(
            (64, 64),
            (64, 64),
            Bgra8Image::from_raw(1, 1, vec![0; 4]),
            0,
            TileRead {
                input: 1,
                scratch: 1,
                volume: 0,
                serial: true,
            },
            None,
            Box::new(|_, _, _| Ok(Vec::new())),
        )
    }

    #[test]
    fn source_backed_tiles_name_the_guard_of_their_reads() {
        assert!(lazy().read_guard().is_none());
        let guard: Arc<dyn ReadGuard> = Arc::new(Never);
        let guarded = lazy().with_guard(Some(Arc::clone(&guard)));
        assert!(Arc::ptr_eq(&guarded.read_guard().unwrap(), &guard));
    }
}
