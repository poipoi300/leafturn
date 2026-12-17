//! Tile seams through GPUI's real wgpu renderer, read back pixel for pixel.
//!
//! Each configuration is drawn twice in the same headless GPU context: once
//! as tiles through the page element and once as a single unsplit image of
//! the same level texels with the same transform and clip. Both share the
//! sampler and the atlas format, so every difference is an artefact of
//! tiling. The page is not a whole number of tiles, so partial edge tiles
//! and their overhang are covered, and zooms below 0.5 draw level 1. Level
//! pixels point-sample level-0 centres, so the 1 px checkerboard is flat at
//! level 1; there only the scene pattern exercises seams. Set
//! `LT_SPIKE_SEAMS_OUT` to a file path to append one JSON object per
//! configuration.
#![cfg(target_os = "linux")]

use std::io::Write as _;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    AppContext as _, Corners, HeadlessAppContext, IntoElement, NoopTextSystem, ParentElement as _,
    Render, RenderImage, Rgba, Styled as _, Window, WindowHandle, canvas, div, point, px, size,
};
use lt_core::frame::View;
use lt_core::geom::{Affine, Point, Rect};
use lt_core::pyramid::{Pyramid, TileGrid};
use lt_raster::compose::{Composition, Filter, compose};
use lt_raster::image::Bgra8Image;
use lt_raster::source::{Pattern, TestCard};
use lt_ui::page::{Camera, PageModel, PageSettings, PageView, render_image};

const MAGENTA: Rgba = Rgba {
    r: 1.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};
/// The headless test window's fixed scale factor.
const SCALE: f64 = 2.0;
const DEVICE: (u32, u32) = (1280, 720);

fn context() -> HeadlessAppContext {
    HeadlessAppContext::with_platform(Arc::new(NoopTextSystem::new()), Arc::new(()), || {
        gpui_kit::platform::current_headless_renderer()
    })
}

#[allow(clippy::cast_possible_truncation)] // Halves of whole device pixels are exact in f32.
fn logical(v: f64) -> gpui_kit::Pixels {
    px((v / SCALE) as f32)
}

fn window_size() -> gpui_kit::Size<gpui_kit::Pixels> {
    size(logical(f64::from(DEVICE.0)), logical(f64::from(DEVICE.1)))
}

/// One image painted whole at a device rectangle, clipped like the page.
struct Whole {
    image: Arc<RenderImage>,
    dest: Rect,
    clip: Rect,
}

fn device_bounds(rect: Rect) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    gpui_kit::Bounds::from_corners(
        point(logical(rect.min.x), logical(rect.min.y)),
        point(logical(rect.max.x), logical(rect.max.y)),
    )
}

impl Render for Whole {
    fn render(&mut self, _: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl IntoElement {
        let image = self.image.clone();
        let (dest, clip) = (self.dest, self.clip);
        div().size_full().bg(MAGENTA).child(
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    // Inset like the page element's masks, so GPUI's outward
                    // rounding lands on the same device pixels.
                    let mask = gpui_kit::ContentMask {
                        bounds: device_bounds(clip.inflate(-1.0 / 64.0)),
                    };
                    window.with_content_mask(Some(mask), |window| {
                        let bounds = device_bounds(dest);
                        window
                            .paint_image(bounds, bounds, Corners::default(), image, 0, false)
                            .expect("frame 0 exists");
                    });
                },
            )
            .size_full(),
        )
    }
}

fn capture<V: 'static>(cx: &mut HeadlessAppContext, window: WindowHandle<V>) -> image::RgbaImage {
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        .expect("window is open");
    cx.capture_screenshot(window.into())
        .expect("headless renderer reads back")
}

#[derive(Clone, Copy, Debug)]
struct Case {
    gutter: u32,
    pattern: Pattern,
    zoom: f64,
    snap: bool,
}

#[derive(Debug, Default)]
struct Report {
    seam_pixels: u64,
    seam_max: u8,
    seam_sum: u64,
    interior_pixels: u64,
    interior_max: u8,
    interior_sum: u64,
    cracks: u64,
    /// Largest minus smallest red value of the unsplit reference inside the
    /// clip: how much pattern the comparison actually sees.
    contrast: u8,
}

fn run(cx: &mut HeadlessAppContext, case: Case) -> Report {
    let grid = if case.gutter == 0 {
        TileGrid::new(512, 0)
    } else {
        TileGrid::new(510, case.gutter)
    };
    // Not a whole number of tiles: the last column and row are partial.
    let (width, height) = (grid.interior() * 4 + 223, grid.interior() * 3 + 97);
    let pyramid = Pyramid::new(width, height, grid);
    let card = TestCard::new(pyramid.clone(), case.pattern, Duration::ZERO);
    let camera = Camera {
        center: Point::new(f64::from(width) / 2.0 + 0.3, f64::from(height) / 2.0 + 0.7),
        device_per_source: case.zoom,
    };
    let viewport = Rect::from_size(f64::from(DEVICE.0), f64::from(DEVICE.1));
    let level = pyramid.select_level(
        camera.view(viewport).source_per_device(),
        None,
        PageSettings::default().hysteresis,
    );
    let view = if case.snap {
        camera
            .view(viewport)
            .snapped_to_tiles(&pyramid, level)
            .expect("axis aligned")
    } else {
        camera.view(viewport)
    };
    let settings = PageSettings {
        snap_to_tiles: case.snap,
        ..PageSettings::default()
    };
    let model = cx.new(|_| PageModel::new(Arc::new(card.clone()), settings));
    let tiled = cx
        .open_window(window_size(), |_, cx| {
            cx.new(|cx| PageView::new(model.clone(), 0, camera, MAGENTA, cx))
        })
        .expect("window opens");
    for _ in 0..30 {
        cx.update_window(tiled.into(), |_, window, cx| window.draw(cx).clear(cx))
            .expect("window is open");
        cx.run_until_parked();
    }
    let complete = tiled
        .read_with(cx, |view, _| view.atlas().borrow().first_complete())
        .expect("window is open");
    assert!(complete.is_some(), "{case:?} never completed");
    let tiles = capture(cx, tiled);

    // The same level texels the sprites hold, padded to whole tiles by
    // repeating the level edge, as the sprites are.
    let dims = pyramid.level(level);
    let interior = grid.interior();
    let padded = Bgra8Image::from_fn(dims.cols * interior, dims.rows * interior, |x, y| {
        let (sx, sy) = card.source_pixel(level, x.min(dims.width - 1), y.min(dims.height - 1));
        case.pattern.sample(sx, sy, width, height)
    });
    let scale = pyramid.level_scale(level);
    let footprint = Rect::from_size(
        f64::from(padded.width()) * scale,
        f64::from(padded.height()) * scale,
    );
    let dest = view.source_to_device.map_rect_bounds(&footprint);
    let clip = view
        .source_to_device
        .map_rect_bounds(&pyramid.bounds())
        .round_edges()
        .intersect(&viewport);
    let image = Arc::new(render_image(padded));
    let whole = cx
        .open_window(window_size(), |_, cx| {
            cx.new(|_| Whole { image, dest, clip })
        })
        .expect("window opens");
    let reference = capture(cx, whole);
    measure(&tiles, &reference, &view, &pyramid, level, &clip)
}

fn measure(
    tiles: &image::RgbaImage,
    reference: &image::RgbaImage,
    view: &View,
    pyramid: &Pyramid,
    level: u8,
    clip: &Rect,
) -> Report {
    let span = f64::from(pyramid.grid().interior()) * pyramid.level_scale(level);
    let map = view.source_to_device;
    let edges = |origin: f64, scale: f64, count: u32| -> Vec<f64> {
        (1..count)
            .map(|i| origin + scale * span * f64::from(i))
            .collect()
    };
    let x_edges = edges(map.e, map.a, pyramid.level(level).cols);
    let y_edges = edges(map.f, map.d, pyramid.level(level).rows);
    let near = |v: f64, edges: &[f64]| edges.iter().any(|&e| (v - e).abs() < 1.0);
    let mut report = Report::default();
    let (mut lowest, mut highest) = (u8::MAX, u8::MIN);
    for (x, y, pixel) in tiles.enumerate_pixels() {
        let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        if cx < clip.min.x || cy < clip.min.y || cx >= clip.max.x || cy >= clip.max.y {
            continue;
        }
        let expected = reference.get_pixel(x, y);
        lowest = lowest.min(expected.0[0]);
        highest = highest.max(expected.0[0]);
        let magenta = |p: &image::Rgba<u8>| p.0[..3] == [255, 0, 255];
        if magenta(pixel) && !magenta(expected) {
            report.cracks += 1;
        }
        let diff = pixel.0[..3]
            .iter()
            .zip(&expected.0[..3])
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        if near(cx, &x_edges) || near(cy, &y_edges) {
            report.seam_pixels += 1;
            report.seam_max = report.seam_max.max(diff);
            report.seam_sum += u64::from(diff);
        } else {
            report.interior_pixels += 1;
            report.interior_max = report.interior_max.max(diff);
            report.interior_sum += u64::from(diff);
        }
    }
    report.contrast = highest.saturating_sub(lowest);
    report
}

fn record(case: Case, report: &Report) {
    #[allow(clippy::cast_precision_loss)] // Means are reported, not compared exactly.
    let mean = |sum: u64, n: u64| if n == 0 { 0.0 } else { sum as f64 / n as f64 };
    let line = format!(
        "{{\"gutter\":{},\"pattern\":\"{:?}\",\"zoom\":{},\"snap\":{},\"seam_pixels\":{},\"seam_max\":{},\"seam_mean\":{:.3},\"interior_pixels\":{},\"interior_max\":{},\"interior_mean\":{:.3},\"cracks\":{}}}",
        case.gutter,
        case.pattern,
        case.zoom,
        case.snap,
        report.seam_pixels,
        report.seam_max,
        mean(report.seam_sum, report.seam_pixels),
        report.interior_pixels,
        report.interior_max,
        mean(report.interior_sum, report.interior_pixels),
        report.cracks,
    );
    println!("{line}");
    if let Ok(path) = std::env::var("LT_SPIKE_SEAMS_OUT") {
        // Tests run in parallel processes: one append per line keeps lines whole.
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("seam output opens")
            .write_all(format!("{line}\n").as_bytes())
            .expect("seam output writes");
    }
}

/// Level 0 at 125%, 150%, non-integer and minified zooms; level 1 below 0.5.
const ZOOMS: [f64; 9] = [1.0, 1.25, 1.5, 1.37, 2.0, 0.8, 0.6, 0.4, 0.3];
/// The largest channel difference the shipped configuration may show
/// anywhere: GPU interpolation precision, measured at 2 on two GPUs.
const TOLERANCE: u8 = 3;

#[test]
fn snapped_gutter_tiles_match_one_unsplit_image() {
    let mut cx = context();
    for pattern in [Pattern::Checker1px, Pattern::Scene, Pattern::Checker2px] {
        for zoom in ZOOMS {
            let case = Case {
                gutter: 1,
                pattern,
                zoom,
                snap: true,
            };
            let report = run(&mut cx, case);
            record(case, &report);
            if pattern == Pattern::Checker2px {
                // At zoom 0.4 and 0.3 the page draws level 1, and the seam
                // comparison there must see a pattern, not a flat colour (measured 143 at 0.4).
                assert!(
                    report.contrast >= 100,
                    "{case:?} compares flat pixels: {report:?}"
                );
            }
            assert_eq!(report.cracks, 0, "{case:?}");
            assert!(report.seam_pixels > 0, "{case:?} showed no seam");
            assert!(report.seam_max <= TOLERANCE, "{case:?}: {report:?}");
            assert!(report.interior_max <= TOLERANCE, "{case:?}: {report:?}");
        }
    }
}

#[test]
fn unsnapped_and_gutterless_tiles_never_crack() {
    let mut cx = context();
    for (gutter, snap) in [(1, false), (0, true), (0, false)] {
        for pattern in [Pattern::Checker1px, Pattern::Scene, Pattern::Checker2px] {
            for zoom in ZOOMS {
                let case = Case {
                    gutter,
                    pattern,
                    zoom,
                    snap,
                };
                let report = run(&mut cx, case);
                record(case, &report);
                assert_eq!(report.cracks, 0, "{case:?}");
            }
        }
    }
}

#[test]
fn compositor_nearest_drawn_one_to_one_is_exact_at_fractional_zoom() {
    let mut cx = context();
    let (width, height) = (700, 500);
    let source = Bgra8Image::from_fn(width, height, |x, y| {
        Pattern::Checker1px.sample(x, y, width, height)
    });
    let zoom = 1.37;
    let mut out = Bgra8Image::filled(DEVICE.0, DEVICE.1, [0; 4]);
    let job = Composition {
        device_to_level: Affine::translate(-3.3, -1.9).then(Affine::scale(1.0 / zoom, 1.0 / zoom)),
        filter: Filter::Nearest,
        background: [40, 40, 40, 255],
    };
    compose(
        &mut out,
        &source,
        &job,
        NonZeroUsize::new(4).expect("non-zero"),
    );
    let expected = out.clone();
    let image = Arc::new(render_image(out));
    let dest = Rect::from_size(f64::from(DEVICE.0), f64::from(DEVICE.1));
    let window = cx
        .open_window(window_size(), |_, cx| {
            cx.new(|_| Whole {
                image,
                dest,
                clip: dest,
            })
        })
        .expect("window opens");
    let shot = capture(&mut cx, window);
    let mut mismatches = 0;
    for (x, y, pixel) in shot.enumerate_pixels() {
        let [b, g, r, a] = expected.pixel(x, y);
        if pixel.0 != [r, g, b, a] {
            mismatches += 1;
        }
    }
    assert_eq!(mismatches, 0, "1:1 presentation altered compositor output");
}

#[test]
fn divided_reader_page_renders_only_the_selected_half() {
    use gpui_kit::Keystroke;
    use lt_core::book_setting::BookSetting;
    use lt_raster::source::LevelSprites;
    use lt_ui::reader::{LoadedPage, ReaderOptions, ReaderView};

    const RED: [u8; 4] = [231, 47, 66, 255];
    const BLUE: [u8; 4] = [46, 91, 210, 255];
    const BG: [u8; 4] = [18, 20, 23, 255];

    let mut cx = context();
    cx.update(|cx| cx.set_reduce_motion(true));
    let window = cx
        .open_window(window_size(), |window, cx| {
            cx.new(|cx| {
                ReaderView::with_options(
                    "Split".into(),
                    ReaderOptions {
                        book: BookSetting {
                            divide_page: true,
                            ..BookSetting::default()
                        },
                        ..ReaderOptions::default()
                    },
                    || {
                        Ok((NonZeroUsize::MIN, |_| {
                            let pixels = (0..560)
                                .flat_map(|_| {
                                    (0..801).flat_map(|x| if x < 400 { RED } else { BLUE })
                                })
                                .collect();
                            Ok(LoadedPage {
                                animation: None,
                                video: None,
                                vector: None,
                                pixel_aspect: 1.0,
                                name: "Spread".into(),
                                sprites: Arc::new(LevelSprites::from_rgba(801, 560, pixels, 1)),
                            })
                        }))
                    },
                    window,
                    cx,
                )
            })
        })
        .expect("headless window opens");
    for (key, color) in [
        (None, BLUE),
        (Some("pagedown"), RED),
        (Some("pageup"), BLUE),
    ] {
        if let Some(key) = key {
            cx.update_window(window.into(), |_, window, cx| {
                window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
            })
            .expect("window is open");
        }
        for _ in 0..20 {
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .expect("window is open");
        }
        let screenshot = capture(&mut cx, window);
        for x in [480, 640, 800] {
            assert_eq!(screenshot.get_pixel(x, 360).0, color, "{key:?} at {x}");
        }
        for x in [350, 930] {
            assert_eq!(screenshot.get_pixel(x, 360).0, BG, "{key:?} at {x}");
        }
    }
}

#[test]
fn a_failed_page_leaves_its_side_empty_in_a_facing_frame() {
    use gpui_kit::Keystroke;
    use lt_raster::source::LevelSprites;
    use lt_ui::reader::{LoadedPage, ReaderView};

    const PAPER: [u8; 4] = [231, 47, 66, 255];
    const BG: [u8; 4] = [18, 20, 23, 255];

    let mut cx = context();
    cx.update(|cx| cx.set_reduce_motion(true));
    for (failed, expected) in [(0, [PAPER, BG]), (1, [BG, PAPER])] {
        let window = cx
            .open_window(window_size(), |window, cx| {
                cx.new(|cx| {
                    ReaderView::new(
                        "Facing".into(),
                        move || {
                            Ok((2.try_into().unwrap(), move |index| {
                                if index == failed {
                                    return Err("damaged page".into());
                                }
                                Ok(LoadedPage {
                                    animation: None,
                                    video: None,
                                    vector: None,
                                    pixel_aspect: 1.0,
                                    name: "Facing page".into(),
                                    sprites: Arc::new(LevelSprites::from_rgba(
                                        400,
                                        560,
                                        PAPER.repeat(400 * 560),
                                        1,
                                    )),
                                })
                            }))
                        },
                        window,
                        cx,
                    )
                })
            })
            .expect("headless window opens");
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .expect("window is open");
        cx.update_window(window.into(), |_, window, cx| {
            window.dispatch_keystroke(Keystroke::parse("s").unwrap(), cx);
        })
        .expect("window is open");
        for _ in 0..20 {
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .expect("window is open");
        }
        let screenshot = capture(&mut cx, window);
        for (x, color) in [460, 820].into_iter().zip(expected) {
            assert_eq!(
                screenshot.get_pixel(x, 500).0,
                color,
                "failed {failed} at {x}"
            );
        }
    }
}
