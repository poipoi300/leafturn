//! The video view and the probe window on GPUI's headless platform, fed by a
//! scripted worker thread instead of a codec.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use gpui_kit::{AppContext as _, HeadlessAppContext, NoopTextSystem, px, size};
use lt_format_api::stream::{BackendKind, ClockMaster, SLOTS, StreamCaps};
use lt_format_host::stream::testing::{Script, VirtualClock, scripted_worker};
use lt_format_host::stream::{HostClock, MediaSession, StreamSource, StreamSpec};
use lt_ui::media_probe::{MediaProbe, ProbeConfig, UiLoad};
use lt_ui::video::{FrameFeed, Picture, VideoLog, VideoView};

const DRAW_STEP: Duration = Duration::from_millis(12);
const WORKER_TIMEOUT: Duration = Duration::from_secs(10);

fn session(frames: u32) -> (Arc<MediaSession>, Arc<VirtualClock>, JoinHandle<()>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let worker = scripted_worker(theirs, Script::new(frames));
    let caps = StreamCaps {
        max_width: 640,
        max_height: 360,
        max_fps: 0,
        audio: None,
        audio_lead_ms: 0,
        clock: ClockMaster::Host,
    };
    let source =
        StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None).unwrap();
    let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
    let clock = Arc::new(VirtualClock::new());
    let session = MediaSession::attach_with_clock(
        &spec,
        ours,
        &source,
        caps,
        None,
        Arc::clone(&clock) as Arc<dyn HostClock>,
    )
    .unwrap();
    (Arc::new(session), clock, worker)
}

/// Waits until the scripted worker has filled every free arena slot (up to
/// `total_frames`) so advancing virtual time never races the worker thread.
fn wait_worker_slots(session: &MediaSession, total_frames: u32) {
    let (scheduler, _) = session.stats();
    let consumed = scheduler.presented + scheduler.late_dropped;
    let wanted = (consumed + u64::from(SLOTS)).min(u64::from(total_frames));
    assert!(
        session.wait_frames_received(wanted, WORKER_TIMEOUT),
        "worker did not deliver frame {wanted} in time (error: {:?}, stats: {:?})",
        session.error(),
        session.stats(),
    );
}

fn draw_once(cx: &mut HeadlessAppContext, window: gpui_kit::AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    cx.run_until_parked();
}

fn draw_paced(
    cx: &mut HeadlessAppContext,
    window: gpui_kit::AnyWindowHandle,
    session: &MediaSession,
    clock: &VirtualClock,
    total_frames: u32,
    frames: usize,
    step: Duration,
) {
    for _ in 0..frames {
        wait_worker_slots(session, total_frames);
        draw_once(cx, window);
        clock.advance(step);
    }
}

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

#[test]
fn the_video_view_shows_each_due_picture_once_and_times_what_it_costs() {
    let total_frames = 30;
    let (session, clock, worker) = session(total_frames);
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let log = Rc::new(RefCell::new(VideoLog::default()));
    let shown_log = Rc::clone(&log);
    let view_session = Arc::clone(&session);
    let window = cx
        .open_window(size(px(640.0), px(360.0)), move |_, cx| {
            cx.new(|_| VideoView::new(view_session, shown_log))
        })
        .unwrap();
    session.play().unwrap();
    draw_paced(
        &mut cx,
        window.into(),
        &session,
        &clock,
        total_frames,
        40,
        DRAW_STEP,
    );
    let log = log.borrow();
    assert!(log.renders >= 40);
    let counters: Vec<u32> = log.shown.iter().filter_map(|s| s.counter).collect();
    assert!(counters.len() >= 5, "{counters:?}");
    assert_eq!(counters[0], 0);
    assert!(
        counters.windows(2).all(|pair| pair[0] < pair[1]),
        "{counters:?}"
    );
    assert!(
        log.shown
            .iter()
            .all(|s| s.painted_ns > 0 && s.bytes == 640 * 360 * 4)
    );
    assert!(log.shown.iter().all(|s| s.copy > Duration::ZERO));
    assert!(log.shown[0].flash, "frame 0 is a flash frame");
    drop(log);
    drop(cx);
    drop(session);
    worker.join().unwrap();
}

struct Still(Vec<u8>);

impl Picture for Still {
    fn pts_us(&self) -> i64 {
        0
    }

    fn generation(&self) -> u32 {
        0
    }

    fn width(&self) -> u32 {
        4
    }

    fn height(&self) -> u32 {
        2
    }

    fn stride(&self) -> usize {
        20
    }

    fn pixels(&self) -> &[u8] {
        &self.0
    }
}

struct Feed(RefCell<Option<Vec<u8>>>);

impl FrameFeed for Feed {
    type Picture = Still;

    fn next_picture(&self) -> Option<Still> {
        self.0.borrow_mut().take().map(Still)
    }

    fn subtitle(&self) -> Option<String> {
        Some("hello".into())
    }

    fn clock_us(&self) -> i64 {
        0
    }
}

#[test]
fn rows_padded_past_the_picture_width_are_repacked_and_a_cue_renders() {
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let log = Rc::new(RefCell::new(VideoLog::default()));
    let shown = Rc::clone(&log);
    // Rows are padded to 20 bytes, so the view must repack them.
    let window = cx
        .open_window(size(px(64.0), px(32.0)), move |_, cx| {
            cx.new(|_| VideoView::new(Feed(RefCell::new(Some(vec![255; 40]))), shown))
        })
        .unwrap();
    for _ in 0..4 {
        draw_once(&mut cx, window.into());
    }
    let log = log.borrow();
    assert_eq!(log.shown.len(), 1);
    assert_eq!(log.shown[0].bytes, 4 * 2 * 4);
    assert_eq!(log.shown[0].counter, None);
}

fn open_probe(
    cx: &mut HeadlessAppContext,
    session: &Arc<MediaSession>,
    out: &Shared,
    ui_load: Option<UiLoad>,
) -> MediaProbe {
    let config = ProbeConfig {
        window: (640.0, 360.0),
        seconds: 1.0,
        ui_load,
    };
    let session = Arc::clone(session);
    let sink = Box::new(out.clone());
    cx.update(|app| MediaProbe::open(&config, session, sink, app))
        .unwrap()
}

fn open_probe_with_clock(
    cx: &mut HeadlessAppContext,
    session: &Arc<MediaSession>,
    out: &Shared,
    ui_load: Option<UiLoad>,
    clock: Arc<dyn HostClock>,
) -> MediaProbe {
    let config = ProbeConfig {
        window: (640.0, 360.0),
        seconds: 1.0,
        ui_load,
    };
    let session = Arc::clone(session);
    let sink = Box::new(out.clone());
    cx.update(|app| MediaProbe::open_with_clock(&config, session, sink, clock, app))
        .unwrap()
}

#[test]
fn the_probe_window_records_a_line_per_second_under_ui_load() {
    let total_frames = 60;
    let (session, clock, worker) = session(total_frames);
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let out = Shared::default();
    let load = UiLoad {
        rows: 500,
        rows_per_second: 200.0,
        panel_every: Duration::from_millis(100),
        panel_open_for: Duration::from_millis(60),
    };
    let mut probe = open_probe_with_clock(
        &mut cx,
        &session,
        &out,
        Some(load),
        Arc::clone(&clock) as Arc<dyn HostClock>,
    );
    session.play().unwrap();
    draw_paced(
        &mut cx,
        probe.window(),
        &session,
        &clock,
        total_frames,
        30,
        DRAW_STEP,
    );
    assert_eq!(probe.elapsed(), DRAW_STEP * 30);
    probe.tick().unwrap();
    let text = String::from_utf8(out.0.borrow().clone()).unwrap();
    let record: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(record["t"], 1);
    assert!(record["shown"].as_u64().unwrap() >= 3, "{record}");
    assert!(record["renders"].as_u64().unwrap() >= 30);
    assert_eq!(record["missing"], 0);
    assert!(record["panel_opens"].as_u64().unwrap() >= 1, "{record}");
    assert!(record["presented"].as_u64().unwrap() >= 3);
    drop(probe);
    drop(cx);
    drop(session);
    worker.join().unwrap();
}

#[test]
fn a_probe_without_ui_load_still_plays() {
    let total_frames = 20;
    let (session, clock, worker) = session(total_frames);
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let out = Shared::default();
    let mut probe = open_probe(&mut cx, &session, &out, None);
    session.play().unwrap();
    draw_paced(
        &mut cx,
        probe.window(),
        &session,
        &clock,
        total_frames,
        20,
        DRAW_STEP,
    );
    probe.tick().unwrap();
    let text = String::from_utf8(out.0.borrow().clone()).unwrap();
    assert!(!text.is_empty());
    let record: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(record["missing"], 0);
    assert!(record["shown"].as_u64().unwrap() >= 3, "{record}");
    drop(probe);
    drop(cx);
    drop(session);
    worker.join().unwrap();
}

#[test]
fn advancing_the_virtual_clock_past_a_due_frame_reports_missing_frames() {
    let total_frames = 20;
    let (session, clock, worker) = session(total_frames);
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let out = Shared::default();
    let mut probe = open_probe_with_clock(
        &mut cx,
        &session,
        &out,
        None,
        Arc::clone(&clock) as Arc<dyn HostClock>,
    );
    session.play().unwrap();
    // Show frame 0 at t = 0.
    wait_worker_slots(&session, total_frames);
    draw_once(&mut cx, probe.window());
    // Wait until frames 1, 2, 3 are queued, then jump past frame 1 (33.3 ms) to 80 ms.
    wait_worker_slots(&session, total_frames);
    clock.advance(Duration::from_millis(80));
    draw_once(&mut cx, probe.window());
    probe.tick().unwrap();
    let text = String::from_utf8(out.0.borrow().clone()).unwrap();
    let record: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(record["shown"], 2, "{record}");
    assert_eq!(record["missing"], 1, "{record}");
    assert_eq!(record["late_dropped"], 1, "{record}");
    assert_eq!(record["counters"], serde_json::json!([0, 2]), "{record}");
    drop(probe);
    drop(cx);
    drop(session);
    worker.join().unwrap();
}

#[test]
fn advancing_the_virtual_clock_past_frame_zero_drops_the_flash_frame() {
    let total_frames = 10;
    let (session, clock, worker) = session(total_frames);
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let log = Rc::new(RefCell::new(VideoLog::default()));
    let shown_log = Rc::clone(&log);
    let view_session = Arc::clone(&session);
    let window = cx
        .open_window(size(px(640.0), px(360.0)), move |_, cx| {
            cx.new(|_| VideoView::new(view_session, shown_log))
        })
        .unwrap();
    session.play().unwrap();
    wait_worker_slots(&session, total_frames);
    // Jump past frame 0 (pts 0) so frame 1 (pts 33.3 ms) is already due.
    clock.advance(Duration::from_millis(40));
    draw_once(&mut cx, window.into());
    let log = log.borrow();
    assert_eq!(log.shown.len(), 1);
    assert_eq!(log.shown[0].counter, Some(1));
    assert!(!log.shown[0].flash);
    assert_eq!(session.stats().0.late_dropped, 1);
    drop(log);
    drop(cx);
    drop(session);
    worker.join().unwrap();
}
