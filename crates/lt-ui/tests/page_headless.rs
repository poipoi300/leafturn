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
    let model = cx.new(|_| {
        let mut model = PageModel::new(source, settings);
        model.record_timings();
        model
    });
    let window = open_on(cx, &model, 0, camera);
    (window, model)
}

/// Opens a recording window on an existing model.
fn open_on(
    cx: &mut HeadlessAppContext,
    model: &gpui_kit::Entity<PageModel>,
    key: u64,
    camera: Camera,
) -> WindowHandle<PageView> {
    let window = cx
        .open_window(size(px(1280.0), px(720.0)), |_, cx| {
            cx.new(|cx| PageView::new(model.clone(), key, camera, MAGENTA, cx))
        })
        .expect("headless window opens");
    window
        .read_with(cx, |view, _| view.atlas().borrow_mut().record())
        .expect("window is open");
    window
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
    // Room for one frame's 24 visible tiles plus the resident top tile; a
    // frame never evicts what it draws.
    let settings = PageSettings {
        atlas_bytes: 32 << 20,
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

    // Two far moves need 48 new tiles, more than the budget holds, so every
    // first-view tile is evicted.
    for center in [Point::new(3_000.0, 2_000.0), Point::new(20_000.0, 13_000.0)] {
        window
            .update(&mut cx, |view, _, cx| {
                view.set_camera(Camera { center, ..start });
                cx.notify();
            })
            .expect("window is open");
        for _ in 0..40 {
            frame(&mut cx, window);
        }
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

#[test]
fn windows_sharing_a_model_run_each_sprite_job_once_within_the_job_cap() {
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let settings = PageSettings::default();
    let (first, model) = open(&mut cx, settings, centre_camera(0.4));
    // The second window overlaps the first, so both want some tiles.
    let second = open_on(
        &mut cx,
        &model,
        1,
        Camera {
            center: Point::new(13_000.0, 8_500.0),
            device_per_source: 0.4,
        },
    );
    let mut most_in_flight = 0;
    for _ in 0..60 {
        for window in [first, second] {
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .expect("window is open");
            most_in_flight = most_in_flight.max(model.read_with(&cx, |m, _| m.in_flight()));
        }
        cx.run_until_parked();
    }
    assert!(most_in_flight <= settings.max_in_flight);
    let timings = model.update(&mut cx, |m, _| m.take_timings());
    let mut keys: Vec<_> = timings.iter().map(|t| t.key).collect();
    let jobs = keys.len();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(
        keys.len(),
        jobs,
        "a tile wanted by both windows was produced twice"
    );
    for window in [first, second] {
        let last = frames(&mut cx, window)
            .last()
            .copied()
            .expect("frames painted");
        assert_eq!(last.missing_detail, 0, "both windows complete");
    }

    // Released demand starts no further jobs: only those already running
    // finish.
    second
        .update(&mut cx, |view, _, cx| {
            view.set_camera(Camera {
                center: Point::new(2_000.0, 2_000.0),
                device_per_source: 1.0,
            });
            cx.notify();
        })
        .expect("window is open");
    cx.update_window(second.into(), |_, window, cx| window.draw(cx).clear(cx))
        .expect("window is open");
    let running = model.read_with(&cx, |m, _| m.in_flight());
    assert!(running > 0, "the move must leave work outstanding");
    // Closed windows never paint again, so nothing re-registers their demand.
    for window in [first, second] {
        cx.update_window(window.into(), |_, window, _| window.remove_window())
            .expect("window is open");
    }
    model.update(&mut cx, |m, _| {
        m.release_window(0);
        m.release_window(1);
    });
    cx.run_until_parked();
    let finished = model.update(&mut cx, |m, _| m.take_timings()).len();
    assert_eq!(finished, running, "only the jobs already running finished");
    assert_eq!(model.read_with(&cx, |m, _| m.in_flight()), 0);
}

#[test]
fn the_top_tile_stays_in_the_atlas_while_detail_evicts_everything_else() {
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let settings = PageSettings {
        atlas_bytes: 24 << 20,
        ..PageSettings::default()
    };
    let (window, model) = open(&mut cx, settings, centre_camera(0.09));
    for _ in 0..20 {
        frame(&mut cx, window);
    }
    let top = TileKey {
        level: 6,
        col: 0,
        row: 0,
    };
    let image = model
        .read_with(&cx, |m, _| m.sprite(top).cloned())
        .expect("the top tile loaded with the first preview");
    for step in 0..12u32 {
        window
            .update(&mut cx, |view, _, cx| {
                view.set_camera(Camera {
                    center: Point::new(
                        2_000.0 + 1_700.0 * f64::from(step),
                        3_000.0 + 900.0 * f64::from(step % 3),
                    ),
                    device_per_source: 1.0,
                });
                cx.notify();
            })
            .expect("window is open");
        for _ in 0..8 {
            frame(&mut cx, window);
            let resident = cx
                .update_window(window.into(), |_, window, _| {
                    window.has_image_atlas_entry(&image)
                })
                .expect("window is open");
            assert!(resident, "the top tile left the atlas at step {step}");
        }
    }
    let reports = frames(&mut cx, window);
    assert!(
        reports.iter().map(|r| r.evicted).sum::<usize>() > 24,
        "the sweep must churn the atlas"
    );
    assert!(
        reports.iter().skip(8).all(|r| r.uncovered_detail == 0),
        "a gap showed the background"
    );
}
