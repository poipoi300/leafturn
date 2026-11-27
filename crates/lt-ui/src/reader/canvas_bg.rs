//! What the canvas paints over its colour: NeeView's checkerboards and the
//! custom canvas's image.
//!
//! The reader's root paints the canvas colour, [`Appearance::canvas`]. For a
//! checkerboard that is the colour of its even squares, and this layer paints
//! the odd ones with GPUI's checkerboard pattern. The pattern counts squares
//! in device pixels from the layer's top-left corner, as NeeView's brush does
//! once it undoes the DPI scale. For the custom canvas the root paints the
//! colour beneath the image, and this layer places the image as its brush
//! asks: tiled from the top left at one image pixel per device pixel,
//! stretched, fitted inside or covering the canvas, centred.
//!
//! [`Appearance::canvas`]: super::theme::Appearance::canvas

use std::{path::Path, sync::Arc};

use gpui_kit::{
    AnyElement, App, Bounds, Corners, ImageAssetLoader, ImageId, IntoElement, Pixels, RenderImage,
    Resource, Styled as _, Window, canvas, checkerboard, div, point, px, size,
};
use lt_theme::{BackgroundMode, BrushType, CanvasColors, LIGHT_GRAY};

use super::theme::paint;

/// The least side, in pixels, of the tile an image tile canvas paints. A
/// smaller image is repeated into a tile this large first, so that a window
/// holds a few hundred tiles at most and each still shows one image pixel per
/// device pixel.
const MIN_TILE: u32 = 256;

/// The most tiles one canvas paints. With tiles of at least [`MIN_TILE`]
/// device pixels, only a canvas some sixteen thousand device pixels across and
/// down reaches it; its tiles then grow in whole multiples.
pub(super) const MAX_TILES: usize = 4096;

/// The tile an image tile canvas paints, kept across frames so that the
/// sprite atlas holds one copy.
#[derive(Default)]
pub(super) struct TileCache {
    /// The loaded image the tile repeats, and the tile.
    tile: Option<(ImageId, Arc<RenderImage>)>,
}

impl TileCache {
    /// The tile for `image`, repeating it to at least [`MIN_TILE`] pixels a
    /// side. A tile made for another image leaves the atlas.
    fn tile(&mut self, image: &Arc<RenderImage>, window: &mut Window) -> Arc<RenderImage> {
        if let Some((source, tile)) = &self.tile
            && *source == image.id
        {
            return Arc::clone(tile);
        }
        self.release(window);
        let tile = repeated(image).map_or_else(|| Arc::clone(image), Arc::new);
        self.tile = Some((image.id, Arc::clone(&tile)));
        tile
    }

    /// Takes a tile the canvas no longer paints out of the atlas.
    pub(in crate::reader) fn release(&mut self, window: &mut Window) {
        if let Some((source, tile)) = self.tile.take()
            && source != tile.id
        {
            let _ = window.drop_image(tile);
        }
    }
}

/// The longest side, in pixels, of a tile made by repeating an image.
const MAX_REPEAT_SIDE: u32 = 2048;

/// The most bytes a tile made by repeating an image holds.
const MAX_REPEAT_BYTES: usize = 1024 * 1024;

/// How often an image `width` × `height` pixels repeats across and down to
/// make a tile at least [`MIN_TILE`] pixels a side, or `None` when it is that
/// large already or the tile would pass [`MAX_REPEAT_SIDE`] or
/// [`MAX_REPEAT_BYTES`]. The image is then painted as it is.
fn repeat_counts(width: u32, height: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let (across, down) = (MIN_TILE.div_ceil(width), MIN_TILE.div_ceil(height));
    if across == 1 && down == 1 {
        return None;
    }
    let (tile_width, tile_height) = (width.checked_mul(across)?, height.checked_mul(down)?);
    let bytes = usize::try_from(tile_width)
        .ok()?
        .checked_mul(usize::try_from(tile_height).ok()?)?
        .checked_mul(4)?;
    (tile_width <= MAX_REPEAT_SIDE && tile_height <= MAX_REPEAT_SIDE && bytes <= MAX_REPEAT_BYTES)
        .then_some((across, down))
}

/// `image` repeated across and down to at least [`MIN_TILE`] pixels a side,
/// or `None` when [`repeat_counts`] leaves it as it is.
fn repeated(image: &RenderImage) -> Option<RenderImage> {
    let pixels = image.size(0);
    let width = u32::try_from(pixels.width.0).ok()?;
    let height = u32::try_from(pixels.height.0).ok()?;
    let (across, down) = repeat_counts(width, height)?;
    let bytes = image.as_bytes(0)?;
    let row = usize::try_from(width).ok()?.checked_mul(4)?;
    let mut tiled = Vec::with_capacity(
        bytes
            .len()
            .checked_mul(usize::try_from(across.checked_mul(down)?).ok()?)?,
    );
    for _ in 0..down {
        for line in bytes.chunks_exact(row) {
            for _ in 0..across {
                tiled.extend_from_slice(line);
            }
        }
    }
    // The bytes stay in GPUI's BGRA order; the buffer type only carries them.
    let buffer = image::RgbaImage::from_raw(width * across, height * down, tiled)?;
    Some(RenderImage::new([image::Frame::new(buffer)]))
}

/// What paints over the canvas colour.
#[derive(Clone)]
pub(super) enum Layer {
    /// A checkerboard's odd squares, `cell` device pixels wide.
    Checker { odd: [u8; 4], cell: f32 },
    /// The custom canvas's image, placed by its brush.
    Image {
        image: Arc<RenderImage>,
        brush: BrushType,
    },
    /// An image that could not load. NeeView paints light grey instead.
    Failed,
}

/// The layer `mode` paints with `colors`, and why the custom image failed to
/// load if it did. Nothing paints over a plain colour, an image brush without
/// an image, or an image still loading; GPUI draws the window again once the
/// image has loaded.
pub(super) fn layer(
    mode: BackgroundMode,
    colors: &CanvasColors,
    tiles: &mut TileCache,
    window: &mut Window,
    cx: &mut App,
) -> (Option<Layer>, Option<String>) {
    let (layer, note) = loaded(mode, colors, window, cx);
    match layer {
        Some(Layer::Image {
            image,
            brush: BrushType::ImageTile,
        }) => {
            let image = tiles.tile(&image, window);
            let brush = BrushType::ImageTile;
            (Some(Layer::Image { image, brush }), note)
        }
        layer => {
            tiles.release(window);
            (layer, note)
        }
    }
}

fn loaded(
    mode: BackgroundMode,
    colors: &CanvasColors,
    window: &mut Window,
    cx: &mut App,
) -> (Option<Layer>, Option<String>) {
    if let Some(checker) = mode.checker() {
        let layer = Layer::Checker {
            odd: checker.odd,
            cell: checker.cell,
        };
        return (Some(layer), None);
    }
    let custom = &colors.custom;
    let image = custom
        .image
        .as_deref()
        .filter(|_| mode == BackgroundMode::Custom && custom.brush.paints_image());
    let Some(path) = image else {
        return (None, None);
    };
    match window.use_asset::<ImageAssetLoader>(&source(path), cx) {
        None => (None, None),
        Some(Ok(image)) => (
            Some(Layer::Image {
                image,
                brush: custom.brush,
            }),
            None,
        ),
        Some(Err(error)) => (
            Some(Layer::Failed),
            Some(format!("{}: {error}", path.display())),
        ),
    }
}

/// The asset a custom canvas image loads from.
fn source(path: &Path) -> Resource {
    Resource::Path(Arc::from(path))
}

impl Layer {
    /// The layer as an element that fills the canvas, to go beneath
    /// everything else the reader draws.
    pub(super) fn element(self) -> AnyElement {
        match self {
            Self::Checker { odd, cell } => div()
                .absolute()
                .inset_0()
                .bg(checkerboard(paint(odd), cell))
                .into_any_element(),
            Self::Failed => div()
                .absolute()
                .inset_0()
                .bg(paint(LIGHT_GRAY))
                .into_any_element(),
            Self::Image { image, brush } => canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    let pixels = image.size(0);
                    let pixels = (pixels.width.0 as f32, pixels.height.0 as f32);
                    for placed in placements(brush, bounds, pixels, window.scale_factor()) {
                        // Only what falls inside the canvas is drawn.
                        let _ = window.paint_image(
                            bounds,
                            placed,
                            Corners::default(),
                            Arc::clone(&image),
                            0,
                            false,
                        );
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        }
    }
}

/// Where `brush` puts an image `pixels` device pixels in size on a canvas
/// with `bounds`, at `scale` device pixels per logical pixel. A placement may
/// reach beyond the canvas, which clips it.
pub(super) fn placements(
    brush: BrushType,
    bounds: Bounds<Pixels>,
    (width, height): (f32, f32),
    scale: f32,
) -> Vec<Bounds<Pixels>> {
    if width < 1.0 || height < 1.0 || bounds.size.width <= px(0.0) || bounds.size.height <= px(0.0)
    {
        return Vec::new();
    }
    let canvas = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let centred = |fit: f32| {
        let placed = size(px(width * fit), px(height * fit));
        let origin = point(
            bounds.origin.x + (bounds.size.width - placed.width) / 2.0,
            bounds.origin.y + (bounds.size.height - placed.height) / 2.0,
        );
        vec![Bounds::new(origin, placed)]
    };
    match brush {
        BrushType::SolidColor => Vec::new(),
        BrushType::ImageFill => vec![bounds],
        BrushType::ImageUniform => centred((canvas.0 / width).min(canvas.1 / height)),
        BrushType::ImageUniformToFill => centred((canvas.0 / width).max(canvas.1 / height)),
        BrushType::ImageTile => tiles(bounds, (width, height), canvas, scale.max(f32::EPSILON)),
    }
}

/// The tiles of an image from the canvas's top-left corner, each one image
/// pixel per device pixel, or a whole multiple of that when the image is too
/// small for [`MAX_TILES`].
fn tiles(
    bounds: Bounds<Pixels>,
    (width, height): (f32, f32),
    canvas: (f32, f32),
    scale: f32,
) -> Vec<Bounds<Pixels>> {
    let count = |tile: (f32, f32)| {
        // Both counts are small positive whole numbers: the canvas is a
        // window and the tile at least a device pixel.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a window holds few tiles of at least a device pixel"
        )]
        let along = |extent: f32, side: f32| (extent / side).ceil().max(1.0) as usize;
        (along(canvas.0, tile.0), along(canvas.1, tile.1))
    };
    let mut multiple = 1.0;
    let mut tile = (width / scale, height / scale);
    while {
        let (columns, rows) = count(tile);
        columns.saturating_mul(rows) > MAX_TILES
    } {
        multiple += 1.0;
        tile = (width * multiple / scale, height * multiple / scale);
    }
    let (columns, rows) = count(tile);
    let side = size(px(tile.0), px(tile.1));
    (0..rows)
        .flat_map(|row| {
            (0..columns).map(move |column| {
                let offset = point(px(tile.0 * column as f32), px(tile.1 * row as f32));
                Bounds::new(bounds.origin + offset, side)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
