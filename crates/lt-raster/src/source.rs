//! Producers of pyramid sprites.

use std::time::{Duration, Instant};

use lt_core::pyramid::{Pyramid, TileKey};

use crate::image::Bgra8Image;
use crate::levels::{build_levels, cut_sprite, sprite_from_fn};

/// Produces the sprites of one pyramid on demand, from any thread.
pub trait SpriteSource: Send + Sync {
    /// The pyramid the sprites belong to.
    fn pyramid(&self) -> &Pyramid;

    /// Renders the sprite of `key`: the interior plus the gutter, edge pixels
    /// replicated beyond the level.
    fn sprite(&self, key: TileKey) -> Bgra8Image;
}

/// Sprites cut from fully decoded levels, for pages small enough to hold.
#[derive(Clone, Debug)]
pub struct LevelSprites {
    pyramid: Pyramid,
    levels: Vec<Bgra8Image>,
}

impl LevelSprites {
    /// Builds every level from the level-0 image.
    #[must_use]
    pub fn new(level0: Bgra8Image, pyramid: Pyramid) -> Self {
        let levels = build_levels(level0, &pyramid);
        Self { pyramid, levels }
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
}

/// Deterministic procedural content addressed in level-0 pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// A 1 px black and white checkerboard, the hardest seam case.
    Checker1px,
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
        Self::new(
            Bgra8Image::from_raw(width, height, bytes),
            Pyramid::new(width, height, lt_core::pyramid::TileGrid::DEFAULT),
        )
    }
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
