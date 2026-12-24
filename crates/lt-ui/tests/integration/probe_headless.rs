//! The renderer probe on GPUI's headless platform: scenarios open, draw and
//! report valid per-second records.

use std::cell::RefCell;
use std::io::Write;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{AnyWindowHandle, HeadlessAppContext, NoopTextSystem};
use lt_core::geom::Rect;
use lt_raster::source::Pattern;
use lt_ui::probe::{
    Probe, ProbeConfig, Scenario, Summary, churn_camera, drag_angle, fit, huge_page, pan_camera,
    seam_page, seam_reference, seam_scene, sixteen_mp_page,
};

#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Shared {
    fn records(&self) -> Vec<serde_json::Value> {
        String::from_utf8(self.0.borrow().clone())
            .expect("utf-8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("each line is one JSON object"))
            .collect()
    }
}

fn args(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

fn small(scenario: &str) -> ProbeConfig {
    ProbeConfig::parse(args(&format!(
        "--scenario {scenario} --windows 2 --width 200 --height 120 --seconds 1"
    )))
    .expect("valid flags")
}

fn draw(cx: &mut HeadlessAppContext, windows: &[AnyWindowHandle], frames: usize) {
    for _ in 0..frames {
        for &window in windows {
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .expect("window is open");
        }
        cx.run_until_parked();
    }
}

#[test]
fn flags_override_defaults_and_reject_mistakes() {
    let config = ProbeConfig::parse(args(
        "--scenario rotate --preview 0.25 --seconds 30 --windows 3 --width 800 --height 600 --sprite-work-us 1500 \
         --upload-mib 4 --atlas-mib 64 --cache-mib 96 --threads 2 --no-snap",
    ))
    .expect("valid flags");
    assert_eq!(config.scenario, Scenario::Rotate { preview: 0.25 });
    assert_eq!(
        (config.seconds, config.windows, config.window_size),
        (30.0, 3, (800.0, 600.0))
    );
    assert_eq!(config.sprite_work, Duration::from_micros(1500));
    assert_eq!(config.settings.upload_bytes_per_frame, 4 << 20);
    assert_eq!(config.settings.atlas_bytes, 64 << 20);
    assert_eq!(config.settings.cpu_bytes, 96 << 20);
    assert_eq!(config.compose_threads, NonZeroUsize::new(2).unwrap());
    assert!(!config.settings.snap_to_tiles);
    for scenario in ["churn", "open-huge", "open-pages", "pan"] {
        assert!(ProbeConfig::parse(args(&format!("--scenario {scenario}"))).is_ok());
    }
    for bad in [
        "--scenario nope",
        "--seconds",
        "--seconds soon",
        "--windows 0",
        "--windows many",
        "--threads 0",
        "--atlas-mib 1.5",
        "--preview 0.5",
        "--zoom 1.25",
        "--scenario seams --windows 1",
        "--colour red",
    ] {
        assert!(ProbeConfig::parse(args(bad)).is_err(), "{bad} was accepted");
    }
}

#[test]
fn summaries_use_nearest_rank_percentiles() {
    let summary = Summary::of((1..=100).map(f64::from).collect());
    assert_eq!(
        (
            summary.count,
            summary.p50,
            summary.p95,
            summary.p99,
            summary.max
        ),
        (100, 50.0, 95.0, 99.0, 100.0)
    );
    assert_eq!(Summary::of(Vec::new()), Summary::default());
}

#[test]
fn camera_paths_stay_on_the_page() {
    let page = huge_page();
    let viewport = Rect::from_size(2560.0, 1440.0);
    let whole = fit(&page, viewport);
    // 24k × 16k is height-bound in 2560 × 1440.
    assert!((whole.device_per_source - 1440.0 / 16_000.0).abs() < 1e-12);
    for step in 0..400 {
        let t = f64::from(step) * 0.37;
        let camera = churn_camera(&page, viewport, t, usize::try_from(step % 2).unwrap());
        assert!(camera.device_per_source >= whole.device_per_source * 0.999);
        assert!(camera.device_per_source <= 1.5001);
        assert!(
            (0.0..=24_000.0).contains(&camera.center.x)
                && (0.0..=16_000.0).contains(&camera.center.y)
        );
        let pan = pan_camera(&page, viewport, t, 1500.0);
        assert!(pan.center.x >= 1280.0 && pan.center.x <= 24_000.0 - 1280.0);
        assert!(pan.center.y >= 720.0 && pan.center.y <= 16_000.0 - 720.0);
    }
    assert_eq!(drag_angle(0.0), (0.0, true));
    assert_eq!(drag_angle(4.5), (std::f64::consts::TAU, false));
    let (angle, dragging) = drag_angle(6.0);
    assert!(dragging && (angle - 450f64.to_radians()).abs() < 1e-9);
    assert_eq!(
        sixteen_mp_page().width() * sixteen_mp_page().height(),
        15_980_544
    );
}

#[test]
fn every_scenario_draws_and_records_one_line_per_window_per_second() {
    for scenario in ["churn", "pan", "open-pages", "open-huge", "rotate", "seams"] {
        let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
        let sink = Shared::default();
        let config = small(scenario);
        let mut probe = cx
            .update(|cx| Probe::open(&config, Box::new(sink.clone()), cx))
            .expect("windows open");
        let windows = probe.windows();
        draw(&mut cx, &windows, 60);
        cx.update(|cx| probe.tick(cx)).expect("sink accepts");
        let records = sink.records();
        assert_eq!(records.len(), 2, "{scenario}");
        for record in &records {
            assert_eq!(record["t"], 1);
            assert!(
                record["draw_ms"]["n"].as_u64() > Some(0),
                "{scenario}: {record}"
            );
            // Rotate windows and the unsplit seams window draw no page.
            let draws_page =
                scenario != "rotate" && !(scenario == "seams" && record["window"] == 1);
            if draws_page {
                assert!(
                    record["page_frames"].as_u64() > Some(0),
                    "{scenario}: {record}"
                );
            }
            for summary in [
                "paint_ms",
                "draw_ms",
                "present_ms",
                "interval_ms",
                "exposure_ms",
                "compose_ms",
            ] {
                assert!(
                    record[summary]["p95"].is_number(),
                    "{scenario} lacks {summary}"
                );
            }
        }
        if scenario.starts_with("open") {
            assert!(
                records
                    .iter()
                    .any(|r| !r["opens"].as_array().expect("opens").is_empty()),
                "{scenario} never finished an open"
            );
        }
        assert!(
            records
                .iter()
                .all(|r| r["retained_mib"].as_f64() >= r["cache_mib"].as_f64()),
            "{scenario}: what the cache holds is retained"
        );
        if scenario == "seams" {
            assert!(records[0]["seam_scene"].is_object());
            assert_eq!(records[0]["seam_scene"]["pattern"], "checker1px");
            assert_eq!(
                records[0]["seam_scene"], records[1]["seam_scene"],
                "both windows draw one scene"
            );
        } else {
            assert!(records.iter().all(|r| r["seam_scene"].is_null()));
        }
        if scenario == "rotate" {
            assert!(
                records
                    .iter()
                    .all(|r| r["compose_ms"]["n"].as_u64() > Some(0)),
                "rotate composed nothing"
            );
        }
    }
}

#[test]
fn run_ticks_until_the_duration_then_quits() {
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let sink = Shared::default();
    let config = small("churn");
    let task = cx
        .update(|cx| Probe::run(&config, Box::new(sink.clone()), cx))
        .expect("windows open");
    for _ in 0..3 {
        cx.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
    drop(task);
    assert!(!sink.records().is_empty());
}

#[test]
fn the_pan_sweeps_every_row_at_constant_speed() {
    let page = huge_page();
    let viewport = Rect::from_size(2560.0, 1440.0);
    let mut rows = std::collections::BTreeSet::new();
    let mut previous = pan_camera(&page, viewport, 0.0, 1500.0).center;
    let mut jumps = 0;
    for step in 1..=20_000 {
        let t = f64::from(step) * 0.01;
        let here = pan_camera(&page, viewport, t, 1500.0).center;
        let moved = (here.x - previous.x).abs() + (here.y - previous.y).abs();
        if moved > 15.0 + 1e-6 {
            jumps += 1;
        }
        rows.insert(lt_core::geom::floor_clamped(here.y, 16_000));
        previous = here;
    }
    // 16000 px of page in 1440 px rows: ten rows, then back to the top once.
    assert!(rows.len() > 10, "the pan visited {} heights", rows.len());
    assert_eq!(jumps, 1, "only the return to the top row jumps");
}

#[test]
fn the_seam_scene_snaps_and_pads_its_reference_to_whole_tiles() {
    let viewport = Rect::from_size(2560.0, 1440.0);
    let page = seam_page();
    assert!(
        !page.width().is_multiple_of(510) && !page.height().is_multiple_of(510),
        "the page has partial tiles"
    );
    for (zoom, level) in [(1.37, 0), (0.4, 1)] {
        let scene = seam_scene(viewport, zoom, 0.15, Pattern::Checker2px);
        assert_eq!(scene.level, level);
        let m = scene.view.source_to_device;
        let span = 510.0 * page.level_scale(level) * m.a;
        assert!((span - span.round()).abs() < 1e-9 && (m.e - m.e.round()).abs() < 1e-9);
        assert!(scene.clip.min.x >= 0.0 && scene.clip.max.x <= 2560.0);
        assert!(scene.dest.min.x <= scene.clip.min.x && scene.dest.max.x >= scene.clip.max.x);
        let reference = seam_reference(level, Pattern::Checker2px);
        let dims = page.level(level);
        assert_eq!(
            (reference.width(), reference.height()),
            (dims.cols * 510, dims.rows * 510)
        );
        // Level pixels point-sample level-0 centres: at level 1 the 2 px
        // checkerboard is a 1 px one, where the 1 px one is flat.
        let row = |pattern| -> Vec<_> {
            let reference = seam_reference(level, pattern);
            (0..4).map(|x| reference.pixel(x, 0)).collect()
        };
        let alternates = |pixels: &[[u8; 4]]| pixels.windows(2).all(|pair| pair[0] != pair[1]);
        assert!(
            alternates(&row(Pattern::Checker2px)) == (level == 1),
            "level {level}"
        );
        assert!(
            alternates(&row(Pattern::Checker1px)) == (level == 0),
            "level {level}"
        );
    }
    assert_eq!(
        ProbeConfig::parse(args("--scenario seams --zoom 1.25 --windows 2")).map(|c| c.scenario),
        Ok(Scenario::Seams { zoom: 1.25 })
    );
    let level_one = ProbeConfig::parse(args("--scenario seams --zoom 0.4 --pattern checker2px"))
        .expect("valid flags");
    assert_eq!(level_one.seam_pattern, Pattern::Checker2px);
    for bad in [
        "--scenario seams --pattern scene",
        "--scenario churn --pattern checker2px",
        "--scenario churn --pattern checker1px",
    ] {
        assert!(ProbeConfig::parse(args(bad)).is_err(), "{bad} was accepted");
    }
}
