//! Worker-side still page composition in physical viewport pixels.

use std::{cell::RefCell, collections::VecDeque, num::NonZeroUsize, sync::Arc};

use lt_core::{
    geom::{Affine, Point, Rect, ceil_clamped, floor_clamped},
    pyramid::{Level, TileKey},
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
        .filter_map(|layer| SamplingLayer::new(layer, to_device, filter))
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
                        let mixed =
                            layers
                                .iter()
                                .zip(&sources)
                                .fold([0.0; 4], |bg, (layer, source)| {
                                    let fg = sample(
                                        source,
                                        layer.crop,
                                        layer.output_to_level.apply(p),
                                        filter,
                                    )
                                    .expect("the sprite source produces each requested tile");
                                    over(fg, bg)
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

struct SamplingLayer<'a> {
    source: &'a dyn SpriteSource,
    level: u8,
    crop: SampleBounds,
    output_to_level: Affine,
}

impl<'a> SamplingLayer<'a> {
    fn new(layer: &'a Layer, to_device: Affine, filter: Filter) -> Option<Self> {
        let pyramid = layer.source.pyramid();
        let bounds = pyramid.bounds();
        let crop = layer.crop.intersect(&bounds);
        if crop.is_empty() {
            return None;
        }
        let output_to_source = to_device.then(layer.source_to_device.invert()?);
        let mut level = match filter {
            Filter::Nearest => 0,
            Filter::Bilinear => pyramid.select_level(output_to_source.mean_scale(), None, 0.0),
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
        // Vector/document pyramids extend up to a high zoom ceiling whose fine
        // tiles require worker calls; the synchronous compositor samples from
        // the finest level covered by the resident base image instead of
        // synthesizing L0 sprites from it. Running this after the divide-cut
        // loop intentionally prefers the resident base level over L0 synthesis
        // on rotated or effected divided document pages.
        if layer.source.layout_size().is_some() {
            let top = pyramid.top_level();
            while level < top
                && layer
                    .source
                    .tile_read(TileKey {
                        level,
                        col: 0,
                        row: 0,
                    })
                    .is_some()
            {
                level += 1;
            }
        }
        let scale = 1.0 / pyramid.level_scale(level);
        let to_level = Affine::scale(scale, scale);
        let dimensions = pyramid.level(level);
        let crop = SampleBounds::new(
            to_level.map_rect_bounds(&crop),
            to_level.map_rect_bounds(&bounds),
            dimensions.width,
            dimensions.height,
        );
        Some(Self {
            source: layer.source.as_ref(),
            level,
            crop,
            output_to_level: output_to_source.then(to_level),
        })
    }

    fn block_edge(&self) -> usize {
        let map = self.output_to_level;
        let footprint = (map.a.abs() + map.c.abs()).max(map.b.abs() + map.d.abs());
        let edge = f64::from(self.source.pyramid().grid().interior()) / footprint;
        usize::try_from(floor_clamped(edge, 64).max(1)).expect("block edge fits usize")
    }

    fn sprites(&self) -> CachedSprites<'a> {
        let pyramid = self.source.pyramid();
        CachedSprites {
            source: self.source,
            level: self.level,
            dimensions: pyramid.level(self.level),
            interior: pyramid.grid().interior(),
            gutter: pyramid.grid().gutter(),
            cache: RefCell::default(),
        }
    }
}

/// Band-local bounded cache. Exact nearest can access level 0 even when the
/// visible source rectangle spans a much larger area than the viewport.
struct CachedSprites<'a> {
    source: &'a dyn SpriteSource,
    level: u8,
    dimensions: Level,
    interior: u32,
    gutter: u32,
    cache: RefCell<VecDeque<(TileKey, Bgra8Image)>>,
}

impl CachedSprites<'_> {
    fn read<T>(&self, x: u32, y: u32, pixel: impl FnOnce(&Bgra8Image, u32, u32) -> T) -> T {
        let key = TileKey {
            level: self.level,
            col: x / self.interior,
            row: y / self.interior,
        };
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
        pixel(
            image,
            x % self.interior + self.gutter,
            y % self.interior + self.gutter,
        )
    }
}

impl Samples for CachedSprites<'_> {
    fn sample_texel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        Some(self.read(x, y, Bgra8Image::pixel))
    }

    fn sample_quad(&self, x: u32, y: u32) -> Option<[[u8; 4]; 4]> {
        if self.gutter == 0 {
            let right = (x + 1).min(self.dimensions.width - 1);
            let down = (y + 1).min(self.dimensions.height - 1);
            return Some([
                self.read(x, y, Bgra8Image::pixel),
                self.read(right, y, Bgra8Image::pixel),
                self.read(x, down, Bgra8Image::pixel),
                self.read(right, down, Bgra8Image::pixel),
            ]);
        }
        // All taps are in one sprite, including at the tile boundary.
        Some(self.read(x, y, |image, sx, sy| {
            [
                image.pixel(sx, sy),
                image.pixel(sx + 1, sy),
                image.pixel(sx, sy + 1),
                image.pixel(sx + 1, sy + 1),
            ]
        }))
    }
}

#[cfg(test)]
mod tests {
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
    fn synchronous_viewport_render_clamps_document_pyramid_to_resident_level() {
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
}
