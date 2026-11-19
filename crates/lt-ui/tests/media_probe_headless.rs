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
use lt_format_api::stream::{
    BackendKind, BoundInfo, ClockMaster, FrameArena, FrameLayout, FrameMeta, MediaInfo, SLOTS,
    STREAM_PROTOCOL, StreamCaps, StreamHost, StreamWorker, pattern,
};
use lt_format_api::transport::Channel;
use lt_format_host::stream::{MediaSession, StreamSource, StreamSpec};
use lt_ui::media_probe::{MediaProbe, ProbeConfig, UiLoad};
use lt_ui::video::{FrameFeed, Picture, VideoLog, VideoView};

const BOX: (u32, u32) = (640, 360);

/// A worker that answers the handshake and then delivers frames 0, 1, 2, …
/// at 30 fps into whichever slots the host has released.
fn scripted_worker(theirs: UnixStream, frames: u32) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let channel = Channel::new(theirs);
        let (hello, _) = channel.recv::<StreamHost>(None).unwrap();
        let StreamHost::Hello { backend, .. } = hello else {
            panic!("hello expected");
        };
        let ack = StreamWorker::HelloAck {
            protocol: STREAM_PROTOCOL,
            backend,
            library: "scripted".into(),
        };
        channel.send(&ack, &[]).unwrap();
        let _ = channel.recv::<StreamHost>(None).unwrap();
        let info = MediaInfo {
            container: "scripted".into(),
            duration_us: Some(10_000_000),
            width: BOX.0,
            height: BOX.1,
            frame_rate_milli: 30_000,
            seekable: true,
            tracks: Vec::new(),
        };
        channel.send(&StreamWorker::Opened(Ok(info)), &[]).unwrap();
        let (bind, mut fds) = channel.recv::<StreamHost>(None).unwrap();
        let StreamHost::Bind(caps) = bind else {
            panic!("bind expected");
        };
        let layout = FrameLayout::new(caps.max_width, caps.max_height, SLOTS).unwrap();
        let arena = FrameArena::map(&fds.pop().unwrap(), layout).unwrap();
        let bound = BoundInfo {
            slots: SLOTS,
            row_stride: layout.row_stride(),
        };
        channel.send(&StreamWorker::Bound(Ok(bound)), &[]).unwrap();
        let stride = layout.row_stride() as usize;
        let mut next = 0_u32;
        let deliver = |slot: u32, next: &mut u32| {
            if *next >= frames {
                return;
            }
            arena
                .with_slot_mut(slot, |bytes| {
                    pattern::draw(bytes, stride, BOX.0, BOX.1, *next, next.is_multiple_of(30));
                })
                .unwrap();
            let meta = FrameMeta {
                generation: 0,
                slot,
                pts_us: i64::from(*next) * 33_333,
                duration_us: 33_333,
                width: BOX.0,
                height: BOX.1,
            };
            channel.send(&StreamWorker::FrameReady(meta), &[]).unwrap();
            *next += 1;
        };
        loop {
            match channel.recv::<StreamHost>(None) {
                Ok((StreamHost::Play, _)) => (0..SLOTS).for_each(|slot| deliver(slot, &mut next)),
                Ok((StreamHost::Release { slot }, _)) => deliver(slot, &mut next),
                Ok(_) => {}
                Err(_) => return,
            }
        }
    })
}

fn session(frames: u32) -> (Arc<MediaSession>, JoinHandle<()>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let worker = scripted_worker(theirs, frames);
    let caps = StreamCaps {
        max_width: BOX.0,
        max_height: BOX.1,
        max_fps: 0,
        audio: None,
        audio_lead_ms: 0,
        clock: ClockMaster::Host,
    };
    let source = StreamSource::from_span(tempfile::tempfile().unwrap(), 0, 0, None).unwrap();
    let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
    let session = MediaSession::attach(&spec, ours, &source, caps, None).unwrap();
    (Arc::new(session), worker)
}

fn draw(cx: &mut HeadlessAppContext, window: gpui_kit::AnyWindowHandle, frames: usize) {
    for _ in 0..frames {
        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(12));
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
    let (session, worker) = session(30);
    session.play().unwrap();
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let log = Rc::new(RefCell::new(VideoLog::default()));
    let shown_log = Rc::clone(&log);
    let view_session = Arc::clone(&session);
    let window = cx
        .open_window(size(px(640.0), px(360.0)), move |_, cx| {
            cx.new(|_| VideoView::new(view_session, shown_log))
        })
        .unwrap();
    draw(&mut cx, window.into(), 40);
    let log = log.borrow();
    assert!(log.renders >= 40);
    let counters: Vec<u32> = log.shown.iter().filter_map(|s| s.counter).collect();
    assert!(counters.len() >= 5, "{counters:?}");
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
    draw(&mut cx, window.into(), 4);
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

#[test]
fn the_probe_window_records_a_line_per_second_under_ui_load() {
    let (session, worker) = session(60);
    session.play().unwrap();
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let out = Shared::default();
    let load = UiLoad {
        rows: 500,
        rows_per_second: 200.0,
        panel_every: Duration::from_millis(100),
        panel_open_for: Duration::from_millis(60),
    };
    let mut probe = open_probe(&mut cx, &session, &out, Some(load));
    draw(&mut cx, probe.window(), 30);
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
    let (session, worker) = session(20);
    session.play().unwrap();
    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let out = Shared::default();
    let mut probe = open_probe(&mut cx, &session, &out, None);
    draw(&mut cx, probe.window(), 20);
    probe.tick().unwrap();
    assert!(!out.0.borrow().is_empty());
    drop(probe);
    drop(cx);
    drop(session);
    worker.join().unwrap();
}
