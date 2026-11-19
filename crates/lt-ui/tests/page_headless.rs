//! Drive the page element through GPUI's headless test platform, whose atlas
//! records uploads and removals without a GPU.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{AppContext as _, HeadlessAppContext, NoopTextSystem, Rgba, WindowHandle, px, size};
use lt_core::frame::{Layer, PlanOptions, plan_frame};
use lt_core::geom::{Point, Rect};
use lt_core::pyramid::{Pyramid, TileGrid, TileKey};
use lt_raster::source::{Pattern, TestCard};
use lt_ui::page::{Camera, FrameReport, PageModel, PageSettings, PageView};

const MAGENTA: Rgba = Rgba {
    r: 1.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};

fn open(
    cx: &mut HeadlessAppContext,
    settings: PageSettings,
    camera: Camera,
) -> (WindowHandle<PageView>, gpui_kit::Entity<PageModel>) {
    let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
    let source = Arc::new(TestCard::new(pyramid, Pattern::Scene, Duration::ZERO));
    let model = cx.new(|_| PageModel::new(source, settings));
    let window = cx
        .open_window(size(px(1280.0), px(720.0)), |_, cx| {
            cx.new(|cx| PageView::new(model.clone(), 0, camera, MAGENTA, cx))
        })
        .expect("headless window opens");
    (window, model)
}

/// Draws one frame, then lets sprite jobs finish.
fn frame(cx: &mut HeadlessAppContext, window: WindowHandle<PageView>) {
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        .expect("window is open");
    cx.run_until_parked();
}

fn frames(cx: &mut HeadlessAppContext, window: WindowHandle<PageView>) -> Vec<FrameReport> {
    window
        .read_with(cx, |view, _| view.atlas().borrow_mut().take_frames())
        .expect("window is open")
}

fn centre_camera(device_per_source: f64) -> Camera {
    Camera {
        center: Point::new(12_000.0, 8_000.0),
        device_per_source,
    }
}

#[test]
fn a_cold_page_fills_from_preview_to_detail_within_the_upload_cap() {
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let settings = PageSettings::default();
    let (window, _model) = open(&mut cx, settings, centre_camera(0.37));
    let mut reports = Vec::new();
    for _ in 0..100 {
        frame(&mut cx, window);
        reports.extend(frames(&mut cx, window));
        if reports.last().is_some_and(|r| r.missing_detail == 0) {
            break;
        }
    }
    let last = reports.last().expect("frames were painted");
    assert_eq!(last.missing_detail, 0, "detail never completed");
    assert_eq!(
        last.level, 1,
        "0.37 device px per source px selects level 1"
    );
    for report in &reports {
        assert!(
            report.uploads <= 1 || report.upload_bytes <= settings.upload_bytes_per_frame,
            "{report:?} exceeded the upload cap"
        );
    }
    let first_covered = reports
        .iter()
        .position(|r| r.uncovered_detail == 0)
        .expect("coverage arrived");
    assert!(
        reports[first_covered].missing_detail > 0,
        "previews cover the page before detail does"
    );
    let (preview, complete) = window
        .read_with(&cx, |view, _| {
            let atlas = view.atlas();
            let atlas = atlas.borrow();
            (atlas.first_preview(), atlas.first_complete())
        })
        .expect("window is open");
    assert!(preview.expect("preview recorded") <= complete.expect("completion recorded"));
    let latencies = window
        .read_with(&cx, |view, _| view.atlas().borrow_mut().take_latencies())
        .expect("window is open");
    assert_eq!(
        latencies.len(),
        last.draws,
        "every visible detail tile reports its exposure latency"
    );
}

#[test]
fn evicted_sprites_leave_the_window_atlas() {
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let settings = PageSettings {
        atlas_bytes: 24 << 20,
        ..PageSettings::default()
    };
    let start = centre_camera(1.0);
    let (window, model) = open(&mut cx, settings, start);
    for _ in 0..40 {
        frame(&mut cx, window);
    }
    let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
    let first_view = start.view(Rect::from_size(2560.0, 1440.0));
    let first_tiles: Vec<TileKey> =
        plan_frame(&pyramid, &first_view, 0, PlanOptions::default(), |_| true)
            .expect("axis aligned")
            .draws
            .iter()
            .filter(|d| d.layer == Layer::Detail)
            .map(|d| d.key)
            .collect();
    let images: Vec<_> = first_tiles
        .iter()
        .map(|&key| {
            model
                .read_with(&cx, |m, _| m.sprite(key).cloned())
                .expect("first view decoded")
        })
        .collect();
    let resident = |cx: &mut HeadlessAppContext| {
        cx.update_window(window.into(), |_, window, _| {
            images
                .iter()
                .filter(|image| window.has_image_atlas_entry(image))
                .count()
        })
        .expect("window is open")
    };
    assert_eq!(resident(&mut cx), images.len());

    window
        .update(&mut cx, |view, _, cx| {
            view.set_camera(Camera {
                center: Point::new(3_000.0, 2_000.0),
                ..start
            });
            cx.notify();
        })
        .expect("window is open");
    for _ in 0..40 {
        frame(&mut cx, window);
    }
    let reports = frames(&mut cx, window);
    assert!(reports.iter().map(|r| r.evicted).sum::<usize>() >= images.len());
    assert!(
        reports
            .iter()
            .all(|r| r.atlas_bytes <= settings.atlas_bytes)
    );
    assert_eq!(
        resident(&mut cx),
        0,
        "evicted sprites must be dropped from the atlas"
    );
    assert_eq!(reports.last().map(|r| r.missing_detail), Some(0));
}

#[test]
fn an_unchanged_view_uploads_nothing() {
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let (window, model) = open(&mut cx, PageSettings::default(), centre_camera(0.5));
    for _ in 0..40 {
        frame(&mut cx, window);
    }
    let _ = frames(&mut cx, window);
    for _ in 0..3 {
        frame(&mut cx, window);
    }
    let steady = frames(&mut cx, window);
    assert_eq!(steady.len(), 3);
    assert!(
        steady
            .iter()
            .all(|r| r.uploads == 0 && r.evicted == 0 && r.missing_detail == 0)
    );
    assert_eq!(model.read_with(&cx, |m, _| m.in_flight()), 0);
    let timings = model.update(&mut cx, |m, _| m.take_timings());
    assert!(timings.iter().all(|t| t.produce <= t.total));
}
