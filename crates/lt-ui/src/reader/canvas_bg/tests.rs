//! The canvas layer's geometry, and what it paints under a transparent page
//! in the headless renderer.

use std::{num::NonZeroUsize, path::PathBuf};

use gpui_kit::{AppContext as _, HeadlessAppContext, NoopTextSystem, WindowHandle};
use lt_command::CommandId;
use lt_raster::source::LevelSprites;
use lt_theme::{ColorToken, CustomBackground};

use super::*;
use crate::reader::{
    LoadedPage, ReaderOptions, ReaderView,
    token_inspector::{Inputs, Region, describe},
};

fn canvas(width: f32, height: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(10.0), px(20.0)), size(px(width), px(height)))
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
}

#[test]
fn stretched_images_fill_fit_or_cover_the_canvas_centred() {
    let bounds = canvas(400.0, 200.0);
    // A square image on a wide canvas.
    let image = (100.0, 100.0);
    assert_eq!(
        placements(BrushType::ImageFill, bounds, image, 2.0),
        [bounds]
    );
    assert_eq!(
        placements(BrushType::ImageUniform, bounds, image, 2.0),
        [rect(110.0, 20.0, 200.0, 200.0)]
    );
    assert_eq!(
        placements(BrushType::ImageUniformToFill, bounds, image, 2.0),
        [rect(10.0, -80.0, 400.0, 400.0)]
    );
    assert!(placements(BrushType::SolidColor, bounds, image, 1.0).is_empty());
    // Nothing to place, or nowhere to place it.
    assert!(placements(BrushType::ImageFill, bounds, (0.0, 10.0), 1.0).is_empty());
    assert!(placements(BrushType::ImageFill, canvas(0.0, 10.0), image, 1.0).is_empty());
}

#[test]
fn tiles_start_at_the_top_left_one_image_pixel_per_device_pixel() {
    // 100 × 50 device pixels at 2× are 50 × 25 logical pixels: a 120 × 60
    // canvas needs three columns and three rows, the last ones clipped.
    let tiles = placements(
        BrushType::ImageTile,
        canvas(120.0, 60.0),
        (100.0, 50.0),
        2.0,
    );
    assert_eq!(tiles.len(), 9);
    assert_eq!(tiles[0], rect(10.0, 20.0, 50.0, 25.0));
    assert_eq!(tiles[1], rect(60.0, 20.0, 50.0, 25.0));
    assert_eq!(tiles[8], rect(110.0, 70.0, 50.0, 25.0));
}

#[test]
fn a_tiny_tile_grows_in_whole_multiples_to_stay_under_the_tile_cap() {
    let tiles = placements(
        BrushType::ImageTile,
        canvas(1920.0, 1080.0),
        (1.0, 1.0),
        1.0,
    );
    assert!(
        tiles.len() <= MAX_TILES && tiles.len() > MAX_TILES / 4,
        "{}",
        tiles.len()
    );
    let side = tiles[0].size.width;
    assert_eq!(side, tiles[0].size.height);
    assert_eq!(
        f32::from(side).fract(),
        0.0,
        "a whole multiple of the image"
    );
    // The tiles still cover the canvas.
    let last = tiles.last().unwrap();
    assert!(last.right() >= px(1930.0) && last.bottom() >= px(1100.0));
}

/// A 320 × 240 reader at `scale` over one fully transparent page, drawn by
/// the headless renderer. Its slider is hidden, so the canvas fills the
/// window below the toolbar.
fn transparent_reader(
    options: ReaderOptions,
    scale: f32,
) -> (HeadlessAppContext, WindowHandle<ReaderView>) {
    let mut app =
        HeadlessAppContext::with_platform(Arc::new(NoopTextSystem::new()), Arc::new(()), || {
            if cfg!(target_os = "linux") {
                gpui_kit::platform::current_headless_renderer()
            } else {
                Ok(None)
            }
        });
    app.update(|cx| cx.set_reduce_motion(true));
    let window = app
        .open_window(size(px(320.0), px(240.0)), |window, cx| {
            window.set_scale_factor(scale);
            cx.new(|cx| {
                let mut view = ReaderView::with_options(
                    "Transparent".into(),
                    options,
                    || {
                        Ok((NonZeroUsize::MIN, |_| {
                            Ok(LoadedPage {
                                animation: None,
                                video: None,
                                vector: None,
                                pixel_aspect: 1.0,
                                name: "Clear".into(),
                                sprites: Arc::new(LevelSprites::from_rgba(
                                    64,
                                    48,
                                    vec![0; 64 * 48 * 4],
                                    1,
                                )),
                            })
                        }))
                    },
                    window,
                    cx,
                );
                view.page_slider.visible = false;
                view
            })
        })
        .unwrap();
    draw(&mut app, window);
    (app, window)
}

fn draw(app: &mut HeadlessAppContext, window: WindowHandle<ReaderView>) {
    for _ in 0..12 {
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }
}

/// The device pixels below the toolbar, every few pixels, with their colour.
fn canvas_pixels(
    app: &mut HeadlessAppContext,
    window: WindowHandle<ReaderView>,
    scale: f32,
) -> Vec<(u32, u32, [u8; 4])> {
    let shot = app.capture_screenshot(window.into()).unwrap();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the toolbar is a few dozen device pixels"
    )]
    let (top, width, height) = (
        (crate::reader::TOOLBAR_HEIGHT * scale).ceil() as u32 + 1,
        (320.0 * scale) as u32,
        (240.0 * scale) as u32,
    );
    // The headless framebuffer can be larger than the window.
    let mut pixels = Vec::new();
    for y in (top..height.min(shot.height())).step_by(3) {
        for x in (0..width.min(shot.width())).step_by(5) {
            pixels.push((x, y, shot.get_pixel(x, y).0));
        }
    }
    pixels
}

fn options(background: BackgroundMode, canvas: CanvasColors) -> ReaderOptions {
    ReaderOptions {
        background,
        canvas,
        ..ReaderOptions::default()
    }
}

#[test]
fn checkerboards_show_through_a_transparent_page_in_device_pixel_squares() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let square = |x: u32, y: u32| usize::from(!(x / 8 + y / 8).is_multiple_of(2));
    for scale in [1.0, 2.0] {
        let (mut app, window) = transparent_reader(
            options(BackgroundMode::Check, CanvasColors::default()),
            scale,
        );
        for (x, y, color) in canvas_pixels(&mut app, window, scale) {
            let shade = [0xF0, 0xF8][square(x, y)];
            assert_eq!(
                color,
                [shade, shade, shade, 0xFF],
                "Check at {scale}×, ({x}, {y})"
            );
        }
        // NeeView's ToggleBackground moves on to the dark pattern.
        window
            .update(&mut app, |view, _, cx| {
                let toggle = CommandId::ToggleBackground.spec().invocation(None).unwrap();
                assert!(view.dispatch_background(toggle, cx));
                assert_eq!(view.appearance.background, BackgroundMode::CheckDark);
                assert_eq!(view.appearance.canvas(), [0x18, 0x18, 0x18, 0xFF]);
            })
            .unwrap();
        draw(&mut app, window);
        for (x, y, color) in canvas_pixels(&mut app, window, scale) {
            let shade = [0x18, 0x1C][square(x, y)];
            assert_eq!(
                color,
                [shade, shade, shade, 0xFF],
                "CheckDark at {scale}×, ({x}, {y})"
            );
        }
    }
}

/// Eight distinct opaque colours: a 4 × 2 tile, row by row.
const TILE: [[u8; 4]; 8] = [
    [200, 30, 30, 255],
    [30, 200, 30, 255],
    [30, 30, 200, 255],
    [200, 200, 30, 255],
    [30, 200, 200, 255],
    [200, 30, 200, 255],
    [90, 90, 90, 255],
    [250, 250, 250, 255],
];

/// Writes a 4 × 2 PNG of [`TILE`] into `folder`.
fn tile_png(folder: &Path) -> PathBuf {
    let path = folder.join("tile.png");
    image::RgbaImage::from_fn(4, 2, |x, y| image::Rgba(TILE[(y * 4 + x) as usize]))
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    path
}

fn custom(brush: BrushType, image: Option<PathBuf>) -> CanvasColors {
    CanvasColors {
        custom: CustomBackground {
            brush,
            color: [10, 20, 160, 255],
            image,
        },
        ..CanvasColors::default()
    }
}

#[test]
fn an_image_tile_repeats_one_image_pixel_per_device_pixel_from_the_top_left() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let tile = tile_png(folder.path());
    for scale in [1.0, 2.0] {
        let canvas = custom(BrushType::ImageTile, Some(tile.clone()));
        let (mut app, window) = transparent_reader(options(BackgroundMode::Custom, canvas), scale);
        for (x, y, color) in canvas_pixels(&mut app, window, scale) {
            assert_eq!(
                color,
                TILE[(y % 2 * 4 + x % 4) as usize],
                "tile at {scale}×, ({x}, {y})"
            );
        }
        // The repeated tile is made once and kept across frames.
        let tile = |app: &HeadlessAppContext| {
            window
                .read_with(app, |view, _| {
                    assert_eq!(view.appearance.canvas_note, None);
                    view.appearance.tiles.tile.as_ref().map(|(_, tile)| tile.id)
                })
                .unwrap()
        };
        let first = tile(&app);
        assert!(first.is_some());
        draw(&mut app, window);
        assert_eq!(tile(&app), first);
        // A canvas that stops tiling lets the tile go.
        window
            .update(&mut app, |view, _, cx| {
                view.appearance.colors.custom.brush = BrushType::ImageFill;
                cx.notify();
            })
            .unwrap();
        draw(&mut app, window);
        assert_eq!(tile(&app), None);
        // Closing the book lets the tile go with its pages.
        window
            .update(&mut app, |view, _, cx| {
                view.appearance.colors.custom.brush = BrushType::ImageTile;
                cx.notify();
            })
            .unwrap();
        draw(&mut app, window);
        assert!(tile(&app).is_some());
        window
            .update(&mut app, |view, window, cx| {
                let _ = view.release_book(window, cx);
            })
            .unwrap();
        assert_eq!(tile(&app), None);
    }
}

#[test]
fn a_small_tile_is_repeated_into_a_large_one_pixel_for_pixel() {
    let pixels: Vec<u8> = (0u8..6).flat_map(|index| [index, 0, 0, 255]).collect();
    let small = RenderImage::new([image::Frame::new(
        image::RgbaImage::from_raw(2, 3, pixels).unwrap(),
    )]);
    let tile = repeated(&small).unwrap();
    let pixels = tile.size(0);
    assert_eq!((pixels.width.0, pixels.height.0), (256, 258));
    let bytes = tile.as_bytes(0).unwrap();
    for (x, y) in [(0, 0), (1, 1), (255, 2), (254, 257), (31, 100)] {
        let at = (y * 256 + x) * 4;
        assert_eq!(usize::from(bytes[at]), (y % 3) * 2 + x % 2, "({x}, {y})");
    }
    // An image as large as a tile is painted as it is.
    let large = RenderImage::new([image::Frame::new(image::RgbaImage::new(256, 300))]);
    assert!(repeated(&large).is_none());
    let empty = RenderImage::new([image::Frame::new(image::RgbaImage::new(0, 0))]);
    assert!(repeated(&empty).is_none());
}

#[test]
fn a_long_thin_strip_is_painted_as_it_is() {
    // Repeated down to 256 rows, a 16384 × 1 strip would make a 16 MiB tile
    // wider than any tile the reader builds.
    let strip = RenderImage::new([image::Frame::new(image::RgbaImage::new(16_384, 1))]);
    assert!(repeated(&strip).is_none());
    assert_eq!(repeat_counts(16_384, 1), None);
    // A strip whose tile fits in 1 MiB is still repeated; one pixel wider
    // and it is not.
    assert_eq!(repeat_counts(1024, 1), Some((1, 256)));
    assert_eq!(repeat_counts(1025, 1), None);
    assert_eq!(repeat_counts(1, 1024), Some((256, 1)));
    assert_eq!(repeat_counts(1, 1025), None);
    assert_eq!(repeat_counts(1, 1), Some((256, 256)));
}

#[test]
fn huge_sizes_never_overflow_the_repeat_arithmetic() {
    for (width, height) in [
        (u32::MAX, 1),
        (1, u32::MAX),
        (u32::MAX, u32::MAX),
        (u32::MAX / 2 + 1, 2),
        (0, u32::MAX),
        (u32::MAX, 0),
    ] {
        assert_eq!(repeat_counts(width, height), None, "{width} × {height}");
    }
}

#[test]
fn a_uniform_image_is_centred_over_the_custom_colour() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    // A 64 × 32 image, red on the left and green on the right, large enough
    // that the samples below fall between texels of one colour.
    let path = folder.path().join("wide.png");
    image::RgbaImage::from_fn(64, 32, |x, _| image::Rgba(TILE[usize::from(x >= 32)]))
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    let canvas = custom(BrushType::ImageUniform, Some(path));
    let (mut app, window) = transparent_reader(options(BackgroundMode::Custom, canvas), 1.0);
    let shot = app.capture_screenshot(window.into()).unwrap();
    // 320 × 160, from y = 40 to 200: two 160-pixel squares side by side.
    assert_eq!(shot.get_pixel(60, 100).0, TILE[0]);
    // Sample just inside and outside the lower edge. The toolbar covers the
    // upper edge, and a top-aligned image would end at y = 160.
    assert_eq!(shot.get_pixel(260, 196).0, TILE[1]);
    assert_eq!(shot.get_pixel(260, 204).0, [10, 20, 160, 255]);
    assert_eq!(shot.get_pixel(300, 236).0, [10, 20, 160, 255]);
}

#[test]
fn an_image_that_cannot_load_paints_light_grey_and_says_why() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let missing = folder.path().join("missing.png");
    let canvas = custom(BrushType::ImageFill, Some(missing));
    let (mut app, window) = transparent_reader(options(BackgroundMode::Custom, canvas), 1.0);
    for (x, y, color) in canvas_pixels(&mut app, window, 1.0) {
        assert_eq!(color, LIGHT_GRAY, "({x}, {y})");
    }
    window
        .read_with(&app, |view, _| {
            let note = view.appearance.canvas_note.as_deref().unwrap();
            assert!(note.contains("missing.png"), "{note}");
            // The inspector measures the chrome against the grey it paints,
            // not the custom colour the image covers.
            let inputs = Inputs::of(&view.appearance);
            assert_eq!(inputs.canvas, LIGHT_GRAY);
            let canvas = describe(Region::Canvas, &inputs);
            assert_eq!(
                (canvas[0].role, canvas[0].color),
                ("Custom colour", [10, 20, 160, 255])
            );
            assert_eq!(
                (canvas[1].role, canvas[1].color),
                ("Custom image", LIGHT_GRAY)
            );
            assert!(canvas[1].line().contains("#D3D3D3"), "{}", canvas[1].line());
            let theme = inputs.origin.theme();
            let surface = describe(Region::Toolbar, &inputs).remove(0);
            let painted = lt_theme::over(theme.color(ColorToken::OsdBackground), LIGHT_GRAY);
            assert_eq!(surface.painted, painted);
            let ink = lt_theme::over(theme.color(ColorToken::OsdForeground), painted);
            assert_eq!(
                surface.contrast,
                Some((lt_theme::contrast(ink, painted), 4.5))
            );
        })
        .unwrap();
    // A brush without an image, or the colour alone, paints the colour.
    for brush in [BrushType::SolidColor, BrushType::ImageTile] {
        let image = (brush == BrushType::SolidColor).then(|| folder.path().join("unused.png"));
        let (mut app, window) =
            transparent_reader(options(BackgroundMode::Custom, custom(brush, image)), 1.0);
        for (x, y, color) in canvas_pixels(&mut app, window, 1.0) {
            assert_eq!(color, [10, 20, 160, 255], "{brush:?} at ({x}, {y})");
        }
    }
}
