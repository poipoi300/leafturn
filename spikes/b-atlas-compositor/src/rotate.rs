//! The drag-rotate workload shared by the rung 2 and rung 3 benchmarks: a
//! 24k × 16k page fitted to a 2560 × 1440 viewport and turned about the
//! viewport centre, rendered at a fraction of the viewport resolution.

use std::collections::HashMap;
use std::time::Duration;

use lt_core::geom::{Affine, Rect, ceil_clamped};
use lt_core::pyramid::{Pyramid, TileGrid, TileKey};
use lt_raster::image::Bgra8Image;
use lt_raster::source::{Pattern, SpriteSource as _, TestCard};

/// The page, viewport and fit scale of the workload.
#[derive(Clone, Debug)]
pub struct Workload {
    /// The 24k × 16k page.
    pub pyramid: Pyramid,
    /// Device viewport.
    pub viewport: Rect,
    /// Fit-to-viewport scale in device pixels per source pixel.
    pub fit: f64,
}

impl Workload {
    /// The 24k × 16k page in a 2560 × 1440 viewport.
    #[must_use]
    pub fn huge_in_1440p() -> Self {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        let viewport = Rect::from_size(2560.0, 1440.0);
        let fit = (viewport.width() / f64::from(pyramid.width()))
            .min(viewport.height() / f64::from(pyramid.height()));
        Self {
            pyramid,
            viewport,
            fit,
        }
    }

    /// Output size at `scale` of the viewport resolution.
    #[must_use]
    pub fn output_size(&self, scale: f64) -> (u32, u32) {
        (
            ceil_clamped(self.viewport.width() * scale, u32::MAX),
            ceil_clamped(self.viewport.height() * scale, u32::MAX),
        )
    }

    /// The level sampled at `scale`: the coarsest not magnified.
    #[must_use]
    pub fn level(&self, scale: f64) -> u8 {
        self.pyramid
            .select_level(1.0 / (self.fit * scale), None, 0.0)
    }

    /// Maps output pixels at `scale` to texels of the level for `scale`
    /// with the page turned by `angle` about the viewport centre.
    #[must_use]
    pub fn device_to_level(&self, angle: f64, scale: f64) -> Affine {
        let centre = self.viewport.center();
        let page = self.pyramid.bounds().center();
        let texels = self.pyramid.level_scale(self.level(scale));
        Affine::scale(1.0 / scale, 1.0 / scale)
            .then(Affine::translate(-centre.x, -centre.y))
            .then(Affine::rotate(-angle))
            .then(Affine::scale(1.0 / self.fit, 1.0 / self.fit))
            .then(Affine::translate(page.x, page.y))
            .then(Affine::scale(1.0 / texels, 1.0 / texels))
    }

    /// Every sprite of `level`, produced by the test card.
    #[must_use]
    pub fn sprites(&self, level: u8) -> HashMap<TileKey, Bgra8Image> {
        let card = TestCard::new(self.pyramid.clone(), Pattern::Scene, Duration::ZERO);
        let dims = self.pyramid.level(level);
        (0..dims.rows)
            .flat_map(|row| (0..dims.cols).map(move |col| TileKey { level, col, row }))
            .map(|key| (key, card.sprite(key)))
            .collect()
    }

    /// One whole level as an image, for a GPU texture.
    #[must_use]
    pub fn level_image(&self, level: u8) -> Bgra8Image {
        let card = TestCard::new(self.pyramid.clone(), Pattern::Scene, Duration::ZERO);
        let dims = self.pyramid.level(level);
        let (w, h) = (self.pyramid.width(), self.pyramid.height());
        Bgra8Image::from_fn(dims.width, dims.height, |x, y| {
            let (sx, sy) = card.source_pixel(level, x, y);
            Pattern::Scene.sample(sx, sy, w, h)
        })
    }
}

/// Drag angles for `frames` frames: a quarter turn per 60 frames.
#[must_use]
pub fn drag_angles(frames: u32) -> Vec<f64> {
    (0..frames)
        .map(|i| f64::from(i) * std::f64::consts::FRAC_PI_2 / 60.0)
        .collect()
}

#[cfg(test)]
mod tests {
    use lt_core::geom::Point;

    use super::*;

    #[test]
    fn the_page_centre_lands_on_the_viewport_centre_at_any_angle() {
        let work = Workload::huge_in_1440p();
        assert!((work.fit - 0.09).abs() < 1e-12);
        for scale in [1.0, 0.5] {
            let level = work.level(scale);
            let texels = work.pyramid.level_scale(level);
            for angle in drag_angles(120) {
                let map = work.device_to_level(angle, scale);
                let centre = map.apply(Point::new(1280.0 * scale, 720.0 * scale));
                assert!(
                    (centre.x - 12_000.0 / texels).abs() < 1e-6
                        && (centre.y - 8_000.0 / texels).abs() < 1e-6
                );
            }
        }
        assert_eq!(work.output_size(0.5), (1280, 720));
        assert_eq!((work.level(1.0), work.level(0.5)), (3, 4));
    }

    #[test]
    fn sprites_and_level_images_agree() {
        let work = Workload::huge_in_1440p();
        let top = work.pyramid.top_level();
        let sprites = work.sprites(top);
        assert_eq!(sprites.len(), 1);
        let image = work.level_image(top);
        let sprite = &sprites[&TileKey {
            level: top,
            col: 0,
            row: 0,
        }];
        assert_eq!(sprite.pixel(1 + 40, 1 + 30), image.pixel(40, 30));
    }
}
