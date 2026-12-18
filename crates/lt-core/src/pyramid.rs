//! Resolution pyramids cut into gutter-padded tiles.
//!
//! Level `k + 1` halves level `k`, rounding odd sizes up, until one tile holds
//! the whole level. Pixel `i` of level `k` covers source pixels
//! `[i·2^k, (i + 1)·2^k)` exactly, so the last pixel of a level may overhang
//! the image edge; draws are clipped to the image. Exact power-of-two scales
//! let a view put every tile edge of a level on a whole device pixel.

use std::ops::Range;

use crate::geom::{Rect, ceil_clamped, floor_clamped};

/// The tile interior and the filter gutter around it, in level pixels.
///
/// A sprite is the interior plus a gutter on every side, filled from
/// neighbouring level pixels so bilinear filtering is continuous across
/// tile edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileGrid {
    interior: u32,
    gutter: u32,
}

impl TileGrid {
    /// 510 px interiors with a 1 px gutter make 512² sprites, so four sprites
    /// fill one 1024² page of GPUI's sprite atlas exactly.
    pub const DEFAULT: Self = Self::new(510, 1);

    /// Creates a grid.
    ///
    /// # Panics
    ///
    /// Panics when the interior is empty.
    #[must_use]
    pub const fn new(interior: u32, gutter: u32) -> Self {
        assert!(interior > 0, "tile interior must be non-empty");
        Self { interior, gutter }
    }

    /// Interior edge length in level pixels.
    #[must_use]
    pub const fn interior(self) -> u32 {
        self.interior
    }

    /// Gutter width on each side in level pixels.
    #[must_use]
    pub const fn gutter(self) -> u32 {
        self.gutter
    }

    /// Sprite edge length: the interior plus both gutters.
    #[must_use]
    pub const fn sprite_edge(self) -> u32 {
        self.interior + 2 * self.gutter
    }

    /// Pixels of one sprite.
    #[must_use]
    pub const fn sprite_pixels(self) -> u64 {
        let edge = self.sprite_edge() as u64;
        edge * edge
    }

    /// Bytes of one BGRA8 sprite.
    #[must_use]
    pub const fn sprite_bytes(self) -> u64 {
        self.sprite_pixels() * 4
    }
}

/// The size and tile counts of one pyramid level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    /// Width in level pixels.
    pub width: u32,
    /// Height in level pixels.
    pub height: u32,
    /// Tile columns.
    pub cols: u32,
    /// Tile rows.
    pub rows: u32,
}

/// Identifies one tile of one pyramid level.
///
/// The derived order (level, column, row) is the deterministic tie-break
/// wherever tiles are ranked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    /// Pyramid level; 0 is full resolution.
    pub level: u8,
    /// Column index.
    pub col: u32,
    /// Row index.
    pub row: u32,
}

/// A tile's interior in level pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width, smaller than the grid interior only in the last column.
    pub width: u32,
    /// Height, smaller than the grid interior only in the last row.
    pub height: u32,
}

/// A rectangular block of tiles on one level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileRange {
    /// The level the block belongs to.
    pub level: u8,
    /// Covered columns.
    pub cols: Range<u32>,
    /// Covered rows.
    pub rows: Range<u32>,
}

impl TileRange {
    /// Whether the block holds no tile.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cols.is_empty() || self.rows.is_empty()
    }

    /// Number of tiles in the block.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cols.len() * self.rows.len()
    }

    /// Tiles in row-major order.
    pub fn iter(&self) -> impl Iterator<Item = TileKey> + '_ {
        self.rows.clone().flat_map(move |row| {
            self.cols.clone().map(move |col| TileKey {
                level: self.level,
                col,
                row,
            })
        })
    }
}

/// A lazily populated resolution pyramid for one image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pyramid {
    width: u32,
    height: u32,
    grid: TileGrid,
    levels: Vec<Level>,
}

impl Pyramid {
    /// Plans the levels of a `width × height` image.
    ///
    /// # Panics
    ///
    /// Panics when either dimension is zero.
    #[must_use]
    pub fn new(width: u32, height: u32, grid: TileGrid) -> Self {
        assert!(width > 0 && height > 0, "image must have pixels");
        let interior = grid.interior();
        let (mut w, mut h) = (width, height);
        let mut levels = Vec::new();
        loop {
            levels.push(Level {
                width: w,
                height: h,
                cols: w.div_ceil(interior),
                rows: h.div_ceil(interior),
            });
            if w <= interior && h <= interior {
                break;
            }
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        Self {
            width,
            height,
            grid,
            levels,
        }
    }

    /// Level-0 width.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Level-0 height.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The tile grid shared by all levels.
    #[must_use]
    pub const fn grid(&self) -> TileGrid {
        self.grid
    }

    /// All levels, finest first.
    #[must_use]
    pub fn levels(&self) -> &[Level] {
        &self.levels
    }

    /// The coarsest level, which fits in one tile.
    #[must_use]
    pub fn top_level(&self) -> u8 {
        // At most 33 levels exist for u32 dimensions.
        u8::try_from(self.levels.len() - 1).expect("level count fits in u8")
    }

    /// One level's size and tile counts.
    ///
    /// # Panics
    ///
    /// Panics when the level does not exist.
    #[must_use]
    pub fn level(&self, level: u8) -> Level {
        self.levels[usize::from(level)]
    }

    /// Level-0 source pixels per level pixel: exactly `2^level`.
    ///
    /// # Panics
    ///
    /// Panics when the level does not exist.
    #[must_use]
    pub fn level_scale(&self, level: u8) -> f64 {
        assert!(level <= self.top_level(), "level {level} does not exist");
        2f64.powi(i32::from(level))
    }

    /// The level-0 extent as a rectangle.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        Rect::from_size(f64::from(self.width), f64::from(self.height))
    }

    /// A tile's interior in level pixels.
    ///
    /// # Panics
    ///
    /// Panics when the key lies outside its level.
    #[must_use]
    pub fn tile_rect(&self, key: TileKey) -> TileRect {
        let dims = self.level(key.level);
        assert!(
            key.col < dims.cols && key.row < dims.rows,
            "tile {key:?} outside its level"
        );
        let interior = self.grid.interior();
        let x = key.col * interior;
        let y = key.row * interior;
        TileRect {
            x,
            y,
            width: interior.min(dims.width - x),
            height: interior.min(dims.height - y),
        }
    }

    /// The source area a tile's sprite interior covers: always a whole
    /// interior span, so every tile edge of a level is a multiple of the span.
    /// Past the level's last pixel the sprite replicates the edge, and draws
    /// clip that overhang to the image.
    #[must_use]
    pub fn tile_footprint(&self, key: TileKey) -> Rect {
        let rect = self.tile_rect(key);
        let scale = self.level_scale(key.level);
        let span = f64::from(self.grid.interior()) * scale;
        let (x, y) = (f64::from(rect.x) * scale, f64::from(rect.y) * scale);
        Rect::new(x, y, x + span, y + span)
    }

    /// The part of the image a tile shows, in level-0 source coordinates.
    #[must_use]
    pub fn tile_source_rect(&self, key: TileKey) -> Rect {
        self.tile_footprint(key).intersect(&self.bounds())
    }

    /// The tiles of `level` whose interiors intersect a source rectangle.
    #[must_use]
    pub fn tiles_covering(&self, level: u8, source: &Rect) -> TileRange {
        let dims = self.level(level);
        let clipped = source.intersect(&self.bounds());
        if clipped.is_empty() {
            return TileRange {
                level,
                cols: 0..0,
                rows: 0..0,
            };
        }
        let span = f64::from(self.grid.interior()) * self.level_scale(level);
        TileRange {
            level,
            cols: floor_clamped(clipped.min.x / span, dims.cols)
                ..ceil_clamped(clipped.max.x / span, dims.cols),
            rows: floor_clamped(clipped.min.y / span, dims.rows)
                ..ceil_clamped(clipped.max.y / span, dims.rows),
        }
    }

    /// Picks the level to sample when one device pixel spans
    /// `source_per_device` level-0 pixels.
    ///
    /// The ideal level is the coarsest whose texels are still no larger than a
    /// device pixel. A `current` level is kept while its texel-to-pixel ratio
    /// stays within `hysteresis` of that band, so small zoom oscillations do
    /// not swap every visible tile.
    ///
    /// # Panics
    ///
    /// Panics when the scale is not positive and finite or the hysteresis is
    /// negative.
    #[must_use]
    pub fn select_level(&self, source_per_device: f64, current: Option<u8>, hysteresis: f64) -> u8 {
        assert!(
            source_per_device.is_finite() && source_per_device > 0.0,
            "scale must be positive and finite"
        );
        assert!(hysteresis >= 0.0, "hysteresis must be non-negative");
        let texels_per_pixel = |level: u8| source_per_device / self.level_scale(level);
        if let Some(level) = current.filter(|&level| level <= self.top_level()) {
            let ratio = texels_per_pixel(level);
            let finer_ok = level == 0 || ratio >= 1.0 / (1.0 + hysteresis);
            let coarser_ok = level == self.top_level() || ratio < 2.0 * (1.0 + hysteresis);
            if finer_ok && coarser_ok {
                return level;
            }
        }
        (0..=self.top_level())
            .rev()
            .find(|&level| texels_per_pixel(level) >= 1.0)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_sprites_pack_four_to_a_gpui_atlas_page() {
        assert_eq!(TileGrid::DEFAULT.sprite_edge(), 512);
        assert_eq!(TileGrid::DEFAULT.sprite_bytes(), 1 << 20);
    }

    #[test]
    #[should_panic(expected = "tile interior must be non-empty")]
    fn empty_interiors_are_rejected() {
        let _ = TileGrid::new(0, 1);
    }

    #[test]
    fn levels_halve_with_round_up_until_one_tile_remains() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        let dims: Vec<_> = pyramid
            .levels()
            .iter()
            .map(|l| (l.width, l.height))
            .collect();
        assert_eq!(
            dims,
            [
                (24_000, 16_000),
                (12_000, 8_000),
                (6_000, 4_000),
                (3_000, 2_000),
                (1_500, 1_000),
                (750, 500),
                (375, 250),
            ]
        );
        assert_eq!(pyramid.top_level(), 6);
        assert_eq!(pyramid.level(0).cols, 48);
        assert_eq!(pyramid.level(0).rows, 32);
        assert_eq!(pyramid.level(6).cols, 1);
        let odd = Pyramid::new(1021, 3, TileGrid::DEFAULT);
        assert_eq!(
            odd.levels().iter().map(|l| l.width).collect::<Vec<_>>(),
            [1021, 511, 256]
        );
    }

    #[test]
    fn small_images_are_a_single_level() {
        let pyramid = Pyramid::new(300, 510, TileGrid::DEFAULT);
        assert_eq!(pyramid.top_level(), 0);
        assert_eq!(pyramid.level(0).cols, 1);
    }

    #[test]
    #[should_panic(expected = "image must have pixels")]
    fn empty_images_are_rejected() {
        let _ = Pyramid::new(0, 5, TileGrid::DEFAULT);
    }

    #[test]
    fn last_tiles_are_clipped_to_the_level() {
        let pyramid = Pyramid::new(1021, 600, TileGrid::DEFAULT);
        let last = pyramid.tile_rect(TileKey {
            level: 0,
            col: 2,
            row: 1,
        });
        assert_eq!(
            last,
            TileRect {
                x: 1020,
                y: 510,
                width: 1,
                height: 90
            }
        );
        let top = TileKey {
            level: 2,
            col: 0,
            row: 0,
        };
        // Level 2 is 256×150 at exactly 4 source pixels per level pixel; the
        // footprint is still a whole 510-pixel span.
        assert_eq!(
            pyramid.tile_footprint(top),
            Rect::new(0.0, 0.0, 2040.0, 2040.0)
        );
        assert_eq!(
            pyramid.tile_source_rect(top),
            Rect::new(0.0, 0.0, 1021.0, 600.0)
        );
        assert_eq!(pyramid.level_scale(2), 4.0);
    }

    #[test]
    #[should_panic(expected = "does not exist")]
    fn scales_of_missing_levels_fail_loudly() {
        let _ = Pyramid::new(100, 100, TileGrid::DEFAULT).level_scale(1);
    }

    #[test]
    #[should_panic(expected = "outside its level")]
    fn keys_outside_a_level_fail_loudly() {
        let _ = Pyramid::new(100, 100, TileGrid::DEFAULT).tile_rect(TileKey {
            level: 0,
            col: 1,
            row: 0,
        });
    }

    #[test]
    fn covering_tiles_match_brute_force_intersection() {
        let pyramid = Pyramid::new(5_000, 3_333, TileGrid::new(500, 2));
        let queries = [
            Rect::new(0.0, 0.0, 1.0, 1.0),
            Rect::new(499.0, 499.0, 501.0, 501.0),
            Rect::new(-50.0, -50.0, 10_000.0, 10_000.0),
            Rect::new(1234.5, 2000.25, 3999.75, 3333.0),
            Rect::new(4999.5, 0.0, 6000.0, 1.0),
        ];
        for level in 0..=pyramid.top_level() {
            let dims = pyramid.level(level);
            for query in &queries {
                let expected: Vec<_> = (0..dims.rows)
                    .flat_map(|row| (0..dims.cols).map(move |col| TileKey { level, col, row }))
                    .filter(|&key| !pyramid.tile_source_rect(key).intersect(query).is_empty())
                    .collect();
                let range = pyramid.tiles_covering(level, query);
                assert_eq!(
                    range.iter().collect::<Vec<_>>(),
                    expected,
                    "{level} {query:?}"
                );
                assert_eq!(range.len(), expected.len());
            }
        }
        assert!(
            pyramid
                .tiles_covering(0, &Rect::new(-10.0, 0.0, -1.0, 5.0))
                .is_empty()
        );
    }

    #[test]
    fn level_selection_picks_the_coarsest_level_not_magnified() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        assert_eq!(pyramid.select_level(0.25, None, 0.0), 0);
        assert_eq!(pyramid.select_level(1.0, None, 0.0), 0);
        assert_eq!(pyramid.select_level(1.99, None, 0.0), 0);
        assert_eq!(pyramid.select_level(2.0, None, 0.0), 1);
        assert_eq!(pyramid.select_level(10.0, None, 0.0), 3);
        assert_eq!(pyramid.select_level(1e6, None, 0.0), 6);
    }

    #[test]
    fn hysteresis_keeps_the_current_level_near_a_crossover() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        // Just past the 1→2 crossover in either direction keeps the current level.
        assert_eq!(pyramid.select_level(2.05, Some(0), 0.1), 0);
        assert_eq!(pyramid.select_level(1.95, Some(1), 0.1), 1);
        // Far past it switches.
        assert_eq!(pyramid.select_level(2.5, Some(0), 0.1), 1);
        assert_eq!(pyramid.select_level(1.5, Some(1), 0.1), 0);
        // A level index beyond the pyramid is ignored rather than trusted.
        assert_eq!(pyramid.select_level(1.0, Some(40), 0.1), 0);
        // Level 0 tolerates any magnification and the top any minification.
        assert_eq!(pyramid.select_level(0.01, Some(0), 0.1), 0);
        assert_eq!(pyramid.select_level(1e6, Some(6), 0.1), 6);
    }

    #[test]
    #[should_panic(expected = "scale must be positive and finite")]
    fn non_positive_scales_fail_loudly() {
        let _ = Pyramid::new(10, 10, TileGrid::DEFAULT).select_level(0.0, None, 0.0);
    }
}
