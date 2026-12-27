//! Worker-side still page composition in physical viewport pixels.

use std::{cell::RefCell, collections::VecDeque, num::NonZeroUsize, ops::Range, sync::Arc};

use lt_core::{
    atlas_budget::level_within_share,
    geom::{Affine, Point, Rect, ceil_clamped, floor_clamped},
    pyramid::{Level, Pyramid, TileKey},
};

use crate::{
    compose::{Filter, SampleBounds, Samples, bands, over, sample},
    image::{Bgra8Image, pixel_offset},
    levels::unpremultiply_encode,
    source::SpriteSource,
};

/// A layer with its display transform and an optional divided-page crop.
#[derive(Clone)]
pub struct Layer {
    /// The oriented image pyramid in sRGB.
    pub source: Arc<dyn SpriteSource>,
    /// The portion visible in level-0 coordinates.
    pub crop: Rect,
    /// Level-0 to physical device pixel coordinates.
    pub source_to_device: Affine,
}

/// Raster resolution relative to the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Preview at one third of device resolution on each axis.
    Preview,
    /// One output sample at each physical pixel centre.
    Full,
}

/// Samples the visible layers in back-to-front order. The resulting straight
/// BGRA is sRGB for the atlas, with transparent pixels outside the frame.
/// `extent` is the device-pixel-aligned destination.
#[must_use]
pub fn render(
    layers: &[Layer],
    extent: Rect,
    filter: Filter,
    resolution: Resolution,
    threads: NonZeroUsize,
) -> Bgra8Image {
    let divisor = match resolution {
        Resolution::Preview => 3,
        Resolution::Full => 1,
    };
    let width = ceil_clamped(extent.width(), u32::MAX).div_ceil(divisor);
    let height = ceil_clamped(extent.height(), u32::MAX).div_ceil(divisor);
    let mut image = Bgra8Image::filled(width, height, [0; 4]);
    if image.as_bytes().is_empty() {
        return image;
    }
    let to_device = Affine::scale(
        extent.width() / f64::from(width),
        extent.height() / f64::from(height),
    )
    .then(Affine::translate(extent.min.x, extent.min.y));
    let layers: Vec<_> = layers
        .iter()
        .filter_map(|layer| SamplingLayer::new(layer, extent, to_device, filter))
        .collect();
    // Work in blocks small enough to keep the neighbouring source tiles
    // hot even when an exact-nearest scanline crosses hundreds of tiles.
    let block_edge = layers
        .iter()
        .map(SamplingLayer::block_edge)
        .min()
        .unwrap_or(64);
    bands(&mut image, threads, |band, width, first_row| {
        let sources: Vec<_> = layers.iter().map(SamplingLayer::sprites).collect();
        let stride = pixel_offset(width, 0, 1);
        for (block_row, rows) in band.chunks_mut(block_edge * stride).enumerate() {
            let start_y = first_row + u32::try_from(block_row * block_edge).expect("row fits u32");
            for start_x in (0..width).step_by(block_edge) {
                let columns =
                    (width - start_x).min(u32::try_from(block_edge).expect("block fits u32"));
                let pixels =
                    pixel_offset(width, start_x, 0)..pixel_offset(width, start_x + columns, 0);
                for (row, bytes) in (start_y..).zip(rows.chunks_exact_mut(stride)) {
                    let y = f64::from(row) + 0.5;
                    for (column, out) in
                        (start_x..).zip(bytes[pixels.clone()].as_chunks_mut::<4>().0)
                    {
                        let p = Point::new(f64::from(column) + 0.5, y);
                        let mixed = layers
                            .iter()
                            .zip(&sources)
                            .fold([0.0; 4], |bg, (layer, sprites)| {
                                over(layer.sample(sprites, p, filter), bg)
                            });
                        out.copy_from_slice(&unpremultiply_encode(mixed));
                    }
                }
            }
        }
        0
    });
    image
}

/// The tiles a document layer samples over `extent` at full resolution that
/// its source reads through the worker (`tile_read` is `Some`), most central
/// first. They are on the display level, or the finest coarser one whose
/// tiles over the view fit `budget_bytes`. `held` is what the last call
/// returned in [`DocumentTiles::held`], so a pan at the edge of the budget
/// cannot flip the level (see [`level_within_share`]). `None` for bitmaps,
/// which the compositor samples from memory.
#[must_use]
pub fn document_tiles(
    layer: &Layer,
    extent: Rect,
    filter: Filter,
    budget_bytes: u64,
    held: Option<u8>,
) -> Option<DocumentTiles> {
    let source = layer.source.as_ref();
    let pyramid = source.pyramid();
    let crop = layer.crop.intersect(&pyramid.bounds());
    if !renders_at_any_size(source) || crop.is_empty() || extent.is_empty() {
        return None;
    }
    let device_to_source = layer.source_to_device.invert()?;
    let visible = device_to_source.map_rect_bounds(&extent).intersect(&crop);
    let display = display_level(layer, crop, device_to_source.mean_scale(), filter);
    let level = level_within_share(pyramid, &visible, display, budget_bytes, held);
    let centre = visible.center();
    let mut tiles: Vec<_> = pyramid
        .tiles_covering(level, &visible)
        .iter()
        .filter(|&key| source.tile_read(key).is_some())
        .filter_map(|key| {
            let area = pyramid.tile_source_rect(key);
            let (dx, dy) = (area.center().x - centre.x, area.center().y - centre.y);
            // A rotated view covers only part of its bounding box.
            meets(&layer.source_to_device, &area, &extent).then_some((dx * dx + dy * dy, key))
        })
        .collect();
    tiles.sort_by(|(left, a), (right, b)| left.total_cmp(right).then(a.cmp(b)));
    Some(DocumentTiles {
        level,
        held: (level > display).then_some(level),
        tiles: tiles.into_iter().map(|(_, key)| key).collect(),
    })
}

/// What [`document_tiles`] chose for one document layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentTiles {
    /// The level the tiles are on.
    pub level: u8,
    /// The level, when the budget held it coarser than the display level.
    pub held: Option<u8>,
    /// The tiles, most central first.
    pub tiles: Vec<TileKey>,
}

/// Whether the source is a vector or document page, rendered on request at
/// any level up to a zoom ceiling rather than decoded at one resolution.
#[must_use]
pub fn renders_at_any_size(source: &dyn SpriteSource) -> bool {
    source.layout_size().is_some()
}

/// Whether `area` (source) mapped by `to_device` overlaps `extent`. Both are
/// parallelograms, so their edge normals separate them if anything does.
fn meets(to_device: &Affine, area: &Rect, extent: &Rect) -> bool {
    let corners = [
        area.min,
        Point::new(area.max.x, area.min.y),
        area.max,
        Point::new(area.min.x, area.max.y),
    ]
    .map(|corner| to_device.apply(corner));
    let view = [
        extent.min,
        Point::new(extent.max.x, extent.min.y),
        extent.max,
        Point::new(extent.min.x, extent.max.y),
    ];
    // The page's x and y edges run along (a, b) and (c, d) on the device.
    let axes = [
        (1.0, 0.0),
        (0.0, 1.0),
        (-to_device.b, to_device.a),
        (to_device.d, -to_device.c),
    ];
    axes.iter().all(|&(nx, ny)| {
        let span = |points: &[Point; 4]| {
            points
                .iter()
                .map(|p| p.x * nx + p.y * ny)
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), v| {
                    (low.min(v), high.max(v))
                })
        };
        let (a0, a1) = span(&corners);
        let (b0, b1) = span(&view);
        a0 < b1 && b0 < a1
    })
}

/// The level whose texels are closest to, and no coarser than, one per
/// output sample, kept on its own side of a divided page's cut.
fn display_level(layer: &Layer, crop: Rect, source_per_output: f64, filter: Filter) -> u8 {
    let pyramid = layer.source.pyramid();
    let bounds = pyramid.bounds();
    // A bitmap's exact nearest samples its own pixels. A document has no
    // pixels of its own, so nearest samples it at the displayed size.
    let mut level = match filter {
        Filter::Nearest if !renders_at_any_size(layer.source.as_ref()) => 0,
        Filter::Nearest | Filter::Bilinear => pyramid.select_level(source_per_output, None, 0.0),
    };
    // The footprint of a coarse sample must stay on its own side of a
    // divide. Full-image edges already replicate inside the pyramid.
    let internal_edges = [
        (crop.min.x, bounds.min.x),
        (crop.min.y, bounds.min.y),
        (crop.max.x, bounds.max.x),
        (crop.max.y, bounds.max.y),
    ];
    while level > 0
        && internal_edges
            .iter()
            .any(|&(cut, edge)| cut != edge && cut % pyramid.level_scale(level) != 0.0)
    {
        level -= 1;
    }
    level
}

/// One level of a layer as the compositor samples it.
#[derive(Clone, Copy)]
struct LevelSampling {
    level: u8,
    crop: SampleBounds,
    output_to_level: Affine,
}

impl LevelSampling {
    fn new(pyramid: &Pyramid, level: u8, crop: Rect, output_to_source: Affine) -> Self {
        let scale = 1.0 / pyramid.level_scale(level);
        let to_level = Affine::scale(scale, scale);
        let dimensions = pyramid.level(level);
        Self {
            level,
            crop: SampleBounds::new(
                to_level.map_rect_bounds(&crop),
                to_level.map_rect_bounds(&pyramid.bounds()),
                dimensions.width,
                dimensions.height,
            ),
            output_to_level: output_to_source.then(to_level),
        }
    }
}

/// The tiles of the sampled level that are in memory, over the visible
/// columns and rows. Samples elsewhere come from the fallback level.
struct Resident {
    cols: Range<u32>,
    rows: Range<u32>,
    tiles: Vec<bool>,
}

impl Resident {
    fn contains(&self, key: TileKey) -> bool {
        if !(self.cols.contains(&key.col) && self.rows.contains(&key.row)) {
            return false;
        }
        let row = (key.row - self.rows.start) as usize;
        let col = (key.col - self.cols.start) as usize;
        self.tiles[row * self.cols.len() + col]
    }
}

struct SamplingLayer<'a> {
    source: &'a dyn SpriteSource,
    sampled: LevelSampling,
    /// For a document whose worker has rendered only some tiles of the
    /// sampled level: those tiles, and the level the rest comes from.
    fallback: Option<(Resident, LevelSampling)>,
}

impl<'a> SamplingLayer<'a> {
    fn new(layer: &'a Layer, extent: Rect, to_device: Affine, filter: Filter) -> Option<Self> {
        let source = layer.source.as_ref();
        let pyramid = source.pyramid();
        let crop = layer.crop.intersect(&pyramid.bounds());
        if crop.is_empty() {
            return None;
        }
        let output_to_source = to_device.then(layer.source_to_device.invert()?);
        let level = display_level(layer, crop, output_to_source.mean_scale(), filter);
        if !renders_at_any_size(source) {
            return Some(Self {
                source,
                sampled: LevelSampling::new(pyramid, level, crop, output_to_source),
                fallback: None,
            });
        }
        // A document's finer levels are rendered by its worker on request,
        // and the compositor cannot wait for them. It samples the finest
        // level with any visible tile in memory, as sharp as the worker has
        // made it so far, and the rest of the view from the finest level
        // whose visible tiles are all in memory: at worst the resident
        // whole-page raster. A coarse sample at a divide can cross the cut,
        // which beats synthesizing fine sprites from the coarse raster.
        let visible = layer
            .source_to_device
            .invert()?
            .map_rect_bounds(&extent)
            .intersect(&crop);
        let top = pyramid.top_level();
        let in_memory = |level: u8| {
            pyramid
                .tiles_covering(level, &visible)
                .iter()
                .map(|key| source.tile_read(key).is_none())
                .collect::<Vec<_>>()
        };
        let whole = (level..top)
            .find(|&candidate| in_memory(candidate).iter().all(|&tile| tile))
            .unwrap_or(top);
        let partial = (level..whole).find_map(|candidate| {
            let tiles = in_memory(candidate);
            tiles.iter().any(|&tile| tile).then(|| {
                let range = pyramid.tiles_covering(candidate, &visible);
                (
                    candidate,
                    Resident {
                        cols: range.cols,
                        rows: range.rows,
                        tiles,
                    },
                )
            })
        });
        let whole_sampling = LevelSampling::new(pyramid, whole, crop, output_to_source);
        Some(match partial {
            Some((level, resident)) => Self {
                source,
                sampled: LevelSampling::new(pyramid, level, crop, output_to_source),
                fallback: Some((resident, whole_sampling)),
            },
            None => Self {
                source,
                sampled: whole_sampling,
                fallback: None,
            },
        })
    }

    fn block_edge(&self) -> usize {
        let map = self.sampled.output_to_level;
        let footprint = (map.a.abs() + map.c.abs()).max(map.b.abs() + map.d.abs());
        let edge = f64::from(self.source.pyramid().grid().interior()) / footprint;
        usize::try_from(floor_clamped(edge, 64).max(1)).expect("block edge fits usize")
    }

    fn sprites(&self) -> LayerSprites<'a, '_> {
        LayerSprites {
            sampled: CachedSprites::new(
                self.source,
                self.sampled.level,
                self.fallback.as_ref().map(|(resident, _)| resident),
            ),
            fallback: self
                .fallback
                .as_ref()
                .map(|(_, whole)| CachedSprites::new(self.source, whole.level, None)),
        }
    }

    /// The premultiplied colour of the layer at output point `p`.
    fn sample(&self, sprites: &LayerSprites<'_, '_>, p: Point, filter: Filter) -> [f32; 4] {
        let at = |sampling: &LevelSampling, sprites: &CachedSprites<'_, '_>| {
            sample(
                sprites,
                sampling.crop,
                sampling.output_to_level.apply(p),
                filter,
            )
        };
        at(&self.sampled, &sprites.sampled)
            .or_else(|| {
                let (_, whole) = self.fallback.as_ref()?;
                at(whole, sprites.fallback.as_ref()?)
            })
            .expect("the sprite source produces each requested tile")
    }
}

/// One band's sprite caches for one layer.
struct LayerSprites<'a, 'r> {
    sampled: CachedSprites<'a, 'r>,
    fallback: Option<CachedSprites<'a, 'r>>,
}

/// Band-local bounded cache. Exact nearest can access level 0 even when the
/// visible source rectangle spans a much larger area than the viewport.
/// With `resident`, reads of other tiles answer `None`.
struct CachedSprites<'a, 'r> {
    source: &'a dyn SpriteSource,
    level: u8,
    dimensions: Level,
    interior: u32,
    gutter: u32,
    resident: Option<&'r Resident>,
    cache: RefCell<VecDeque<(TileKey, Bgra8Image)>>,
}

impl<'a, 'r> CachedSprites<'a, 'r> {
    fn new(source: &'a dyn SpriteSource, level: u8, resident: Option<&'r Resident>) -> Self {
        let pyramid = source.pyramid();
        Self {
            source,
            level,
            dimensions: pyramid.level(level),
            interior: pyramid.grid().interior(),
            gutter: pyramid.grid().gutter(),
            resident,
            cache: RefCell::default(),
        }
    }

    fn read<T>(&self, x: u32, y: u32, pixel: impl FnOnce(&Bgra8Image, u32, u32) -> T) -> Option<T> {
        let key = TileKey {
            level: self.level,
            col: x / self.interior,
            row: y / self.interior,
        };
        if self
            .resident
            .is_some_and(|resident| !resident.contains(key))
        {
            return None;
        }
        let mut cache = self.cache.borrow_mut();
        let index = match cache.iter().position(|&(cached, _)| cached == key) {
            Some(index) => index,
            None => {
                const TILES_PER_BAND: usize = 8;
                if cache.len() == TILES_PER_BAND {
                    cache.pop_back();
                }
                cache.push_front((key, self.source.sprite(key)));
                0
            }
        };
        cache.swap(0, index);
        let image = &cache[0].1;
        Some(pixel(
            image,
            x % self.interior + self.gutter,
            y % self.interior + self.gutter,
        ))
    }
}

impl Samples for CachedSprites<'_, '_> {
    fn sample_texel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        self.read(x, y, Bgra8Image::pixel)
    }

    fn sample_quad(&self, x: u32, y: u32) -> Option<[[u8; 4]; 4]> {
        if self.gutter == 0 {
            let right = (x + 1).min(self.dimensions.width - 1);
            let down = (y + 1).min(self.dimensions.height - 1);
            return Some([
                self.read(x, y, Bgra8Image::pixel)?,
                self.read(right, y, Bgra8Image::pixel)?,
                self.read(x, down, Bgra8Image::pixel)?,
                self.read(right, down, Bgra8Image::pixel)?,
            ]);
        }
        // All taps are in one sprite, including at the tile boundary.
        self.read(x, y, |image, sx, sy| {
            [
                image.pixel(sx, sy),
                image.pixel(sx + 1, sy),
                image.pixel(sx, sy + 1),
                image.pixel(sx + 1, sy + 1),
            ]
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    use lt_core::pyramid::{Pyramid, TileGrid, TileKey};

    use super::*;
    use crate::compose::Filter;
    use crate::source::TileRead;

    struct LazyDocSource {
        pyramid: Pyramid,
        resident_level: u8,
        sampled_min_level: Arc<AtomicU8>,
    }

    impl SpriteSource for LazyDocSource {
        fn pyramid(&self) -> &Pyramid {
            &self.pyramid
        }

        fn layout_size(&self) -> Option<(u32, u32)> {
            Some((512, 512))
        }

        fn tile_read(&self, key: TileKey) -> Option<TileRead> {
            (key.level < self.resident_level).then_some(TileRead {
                input: 1,
                scratch: 1,
                volume: 0,
                serial: true,
            })
        }

        fn sprite(&self, key: TileKey) -> Bgra8Image {
            self.sampled_min_level
                .fetch_min(key.level, Ordering::Relaxed);
            let edge = self.pyramid.grid().sprite_edge();
            Bgra8Image::filled(edge, edge, [20, 40, 200, 255])
        }
    }

    #[test]
    fn document_pyramid_without_resident_detail_samples_the_resident_level() {
        let pyramid = Pyramid::new(4096, 4096, TileGrid::DEFAULT);
        let resident_level = 2; // 1024x1024
        let sampled_min_level = Arc::new(AtomicU8::new(u8::MAX));
        let source: Arc<dyn SpriteSource> = Arc::new(LazyDocSource {
            pyramid,
            resident_level,
            sampled_min_level: Arc::clone(&sampled_min_level),
        });
        let layer = Layer {
            source,
            source_to_device: Affine::scale(1.0, 1.0),
            crop: Rect::from_size(4096.0, 4096.0),
        };
        let image = render(
            &[layer],
            Rect::from_size(64.0, 64.0),
            Filter::Nearest,
            Resolution::Full,
            NonZeroUsize::MIN,
        );
        assert_eq!(image.pixel(16, 16), [20, 40, 200, 255]);
        assert!(
            sampled_min_level.load(Ordering::Relaxed) >= resident_level,
            "synchronous render must not sample fine uncached levels below {resident_level}"
        );
    }

    /// A document page whose level-`n` sprites are a flat colour of their
    /// own: levels from `base` up are in memory, finer ones only in `rendered`.
    struct PatchedDoc {
        pyramid: Pyramid,
        base: u8,
        rendered: HashSet<TileKey>,
        layout: Option<(u32, u32)>,
    }

    impl PatchedDoc {
        fn new(edge: u32, base: u8, rendered: impl IntoIterator<Item = TileKey>) -> Self {
            Self {
                pyramid: Pyramid::new(edge, edge, TileGrid::DEFAULT),
                base,
                rendered: rendered.into_iter().collect(),
                layout: Some((edge / 4, edge / 4)),
            }
        }

        fn colour(level: u8) -> [u8; 4] {
            [40 * level, 255 - 40 * level, 90, 255]
        }
    }

    impl SpriteSource for PatchedDoc {
        fn pyramid(&self) -> &Pyramid {
            &self.pyramid
        }

        fn layout_size(&self) -> Option<(u32, u32)> {
            self.layout
        }

        fn sprite(&self, key: TileKey) -> Bgra8Image {
            let edge = self.pyramid.grid().sprite_edge();
            Bgra8Image::filled(edge, edge, Self::colour(key.level))
        }

        fn tile_read(&self, key: TileKey) -> Option<TileRead> {
            (key.level < self.base && !self.rendered.contains(&key)).then_some(TileRead {
                input: 1,
                scratch: 1,
                volume: 0,
                serial: true,
            })
        }
    }

    fn layer(source: PatchedDoc, source_to_device: Affine) -> Layer {
        let crop = source.pyramid.bounds();
        Layer {
            source: Arc::new(source),
            crop,
            source_to_device,
        }
    }

    fn key(level: u8, col: u32, row: u32) -> TileKey {
        TileKey { level, col, row }
    }

    fn full(layer: Layer, extent: Rect, filter: Filter) -> Bgra8Image {
        render(
            &[layer],
            extent,
            filter,
            Resolution::Full,
            NonZeroUsize::MIN,
        )
    }

    #[test]
    fn rendered_document_tiles_show_where_they_are_and_the_resident_level_elsewhere() {
        // At 1:1 the display level is 0. Only its first tile is rendered.
        let doc = PatchedDoc::new(2048, 2, [key(0, 0, 0)]);
        let image = full(
            layer(doc, Affine::IDENTITY),
            Rect::from_size(1024.0, 600.0),
            Filter::Bilinear,
        );
        assert_eq!(image.pixel(100, 100), PatchedDoc::colour(0));
        // The last centre whose bilinear taps stay in the rendered tile.
        assert_eq!(image.pixel(509, 100), PatchedDoc::colour(0));
        assert_eq!(image.pixel(510, 100), PatchedDoc::colour(2));
        assert_eq!(image.pixel(100, 520), PatchedDoc::colour(2));
        // Nearest switches at the tile edge too.
        let doc = PatchedDoc::new(2048, 2, [key(0, 0, 0)]);
        let image = full(
            layer(doc, Affine::IDENTITY),
            Rect::from_size(1024.0, 600.0),
            Filter::Nearest,
        );
        assert_eq!(image.pixel(509, 509), PatchedDoc::colour(0));
        assert_eq!(image.pixel(510, 509), PatchedDoc::colour(2));
    }

    #[test]
    fn a_fully_rendered_intermediate_level_is_the_fallback() {
        // Level 1 is all in memory, so tiles level 0 lacks come from it,
        // not from the coarser resident raster.
        let level_one = (0..3).flat_map(|row| (0..3).map(move |col| key(1, col, row)));
        let doc = PatchedDoc::new(2048, 3, level_one.chain([key(0, 0, 0)]));
        let image = full(
            layer(doc, Affine::IDENTITY),
            Rect::from_size(1024.0, 600.0),
            Filter::Bilinear,
        );
        assert_eq!(image.pixel(100, 100), PatchedDoc::colour(0));
        assert_eq!(image.pixel(800, 100), PatchedDoc::colour(1));
    }

    #[test]
    fn nearest_samples_a_document_at_its_displayed_size_and_a_bitmap_at_its_own() {
        // Everything is in memory; a quarter-size view of a document samples
        // level 2, where a bitmap's exact nearest stays on level 0.
        let doc = PatchedDoc::new(2048, 0, []);
        let image = full(
            layer(doc, Affine::scale(0.25, 0.25)),
            Rect::from_size(256.0, 256.0),
            Filter::Nearest,
        );
        assert_eq!(image.pixel(100, 100), PatchedDoc::colour(2));
        let mut bitmap = PatchedDoc::new(2048, 0, []);
        bitmap.layout = None;
        let image = full(
            layer(bitmap, Affine::scale(0.25, 0.25)),
            Rect::from_size(256.0, 256.0),
            Filter::Nearest,
        );
        assert_eq!(image.pixel(100, 100), PatchedDoc::colour(0));
    }

    #[test]
    fn document_tiles_are_the_unrendered_display_tiles_centre_first() {
        let view = Rect::from_size(1024.0, 1024.0);
        // A 4096 page at a quarter: display level 2, 3x3 tiles; one rendered.
        let doc = PatchedDoc::new(4096, 3, [key(2, 0, 0)]);
        let wanted = document_tiles(
            &layer(doc, Affine::scale(0.25, 0.25)),
            view,
            Filter::Bilinear,
            64 << 20,
            None,
        )
        .unwrap();
        assert_eq!(wanted.level, 2);
        assert_eq!(wanted.held, None);
        assert_eq!(wanted.tiles.len(), 8);
        assert_eq!(wanted.tiles[0], key(2, 1, 1), "the centre comes first");
        assert!(!wanted.tiles.contains(&key(2, 0, 0)), "rendered");
        // Nearest wants the same level.
        let doc = PatchedDoc::new(4096, 3, []);
        let nearest = document_tiles(
            &layer(doc, Affine::scale(0.25, 0.25)),
            view,
            Filter::Nearest,
            64 << 20,
            None,
        )
        .unwrap();
        assert_eq!(nearest.level, 2);
    }

    #[test]
    fn document_tiles_skip_bitmaps_and_views_with_nothing_to_show() {
        let view = Rect::from_size(1024.0, 1024.0);
        // A bitmap is sampled from memory.
        let mut bitmap = PatchedDoc::new(4096, 3, []);
        bitmap.layout = None;
        let bitmap = layer(bitmap, Affine::scale(0.25, 0.25));
        assert_eq!(
            document_tiles(&bitmap, view, Filter::Bilinear, 64 << 20, None),
            None
        );
        // An empty view, or one that flattens the page, wants nothing.
        let doc = layer(PatchedDoc::new(4096, 3, []), Affine::scale(0.25, 0.25));
        assert_eq!(
            document_tiles(
                &doc,
                Rect::from_size(0.0, 0.0),
                Filter::Bilinear,
                64 << 20,
                None
            ),
            None
        );
        let flat = layer(PatchedDoc::new(4096, 3, []), Affine::scale(0.0, 0.25));
        assert_eq!(
            document_tiles(&flat, view, Filter::Bilinear, 64 << 20, None),
            None
        );
    }

    #[test]
    fn samples_outside_the_visible_tiles_are_not_resident() {
        let resident = Resident {
            cols: 1..3,
            rows: 2..3,
            tiles: vec![true, false],
        };
        assert!(resident.contains(key(0, 1, 2)));
        assert!(!resident.contains(key(0, 2, 2)));
        assert!(!resident.contains(key(0, 0, 2)));
        assert!(!resident.contains(key(0, 1, 3)));
    }

    #[test]
    fn document_tiles_go_coarser_to_fit_the_budget() {
        let view = Rect::from_size(1024.0, 1024.0);
        let doc = layer(PatchedDoc::new(4096, 2, []), Affine::IDENTITY);
        // Display level 0 needs 9 tiles at 1 MiB; 8 MiB holds 6.4 of them.
        let wanted = document_tiles(&doc, view, Filter::Bilinear, 8 << 20, None).unwrap();
        assert_eq!(wanted.level, 1);
        assert_eq!(wanted.held, Some(1));
        assert_eq!(wanted.tiles.len(), 4);
        // Within the budget's margin a level it gave up stays given up.
        let held = document_tiles(&doc, view, Filter::Bilinear, 12 << 20, Some(1)).unwrap();
        assert_eq!(held.level, 1);
        let back = document_tiles(&doc, view, Filter::Bilinear, 16 << 20, Some(1)).unwrap();
        assert_eq!(back.level, 0);
        assert_eq!(back.held, None);
    }

    #[test]
    fn a_rotated_view_wants_only_the_tiles_it_covers() {
        let doc = PatchedDoc::new(4096, 4, []);
        // Choose level 1 away from a level boundary, then turn the image
        // 45 degrees about the view's centre.
        let view = Rect::from_size(1200.0, 1200.0);
        let turn = Affine::translate(-960.0, -960.0)
            .then(Affine::rotate(std::f64::consts::FRAC_PI_4))
            .then(Affine::translate(600.0, 600.0));
        let doc = layer(doc, Affine::scale(0.46875, 0.46875).then(turn));
        let wanted = document_tiles(&doc, view, Filter::Bilinear, 256 << 20, None).unwrap();
        assert_eq!(wanted.level, 1);
        let visible = doc
            .source_to_device
            .invert()
            .unwrap()
            .map_rect_bounds(&view)
            .intersect(&doc.crop);
        let boxed = doc.source.pyramid().tiles_covering(1, &visible);
        assert!(
            wanted.tiles.len() < boxed.len(),
            "{} of {}",
            wanted.tiles.len(),
            boxed.len()
        );
        // The corners of the bounding box are outside the turned view.
        assert!(boxed.iter().any(|key| !wanted.tiles.contains(&key)));
        assert!(!wanted.tiles.contains(&key(1, 0, 0)));
    }

    #[test]
    fn a_view_turned_off_the_diagonal_wants_exactly_the_tiles_it_covers() {
        // Level 0 at 1:1, turned 30 degrees: a tile is wanted exactly when
        // some point of it lands in the view.
        let turn = Affine::translate(-300.0, -550.0)
            .then(Affine::rotate(std::f64::consts::FRAC_PI_6))
            .then(Affine::translate(300.0, 300.0));
        let doc = layer(PatchedDoc::new(2048, 4, []), turn);
        let view = Rect::from_size(600.0, 600.0);
        let wanted = document_tiles(&doc, view, Filter::Bilinear, 256 << 20, None).unwrap();
        assert_eq!(wanted.level, 0);
        let pyramid = doc.source.pyramid();
        let to_source = turn.invert().unwrap();
        for key in pyramid.tiles_covering(0, &pyramid.bounds()).iter() {
            let area = pyramid.tile_source_rect(key);
            // Sample the view on a fine grid and look for a point in the tile.
            let covered = (0..=120).any(|i| {
                (0..=120).any(|j| {
                    let p = to_source.apply(Point::new(f64::from(i) * 5.0, f64::from(j) * 5.0));
                    p.x > area.min.x && p.x < area.max.x && p.y > area.min.y && p.y < area.max.y
                })
            });
            assert_eq!(wanted.tiles.contains(&key), covered, "{key:?}");
        }
    }

    #[test]
    fn a_turned_tile_beside_the_view_does_not_meet_it_though_its_bounds_do() {
        let square = Rect::from_size(100.0, 100.0);
        let turn = |x, y| Affine::rotate(std::f64::consts::FRAC_PI_6).then(Affine::translate(x, y));
        // Up and to the left of the view, the turned square's bounding box
        // overlaps the view's corner and its lower edge passes beside it.
        assert!(
            turn(-85.0, -105.0)
                .map_rect_bounds(&square)
                .intersect(&square)
                .width()
                > 0.0
        );
        assert!(!meets(&turn(-85.0, -105.0), &square, &square));
        assert!(meets(&turn(-60.0, -80.0), &square, &square));
    }
}
