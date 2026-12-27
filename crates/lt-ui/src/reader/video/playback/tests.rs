use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::thread::JoinHandle;

use gpui_kit::{KeyUpEvent, MouseButton, TestApp, point, size};
use lt_command::CommandId;
use lt_format_api::stream::{BackendKind, pattern};
use lt_format_host::stream::testing::{Script, VirtualClock, scripted_worker};
use lt_format_host::stream::{PcmSink, PreparedStream, StreamSource, StreamSpec};

use super::*;
use crate::reader::tests::picture;

/// A video page served by in-process scripted workers on a virtual clock.
struct Scripted {
    script: Script,
    clock: Arc<VirtualClock>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    prepared: AtomicUsize,
    refuse: Option<String>,
}

impl Scripted {
    fn new(script: Script) -> Arc<Self> {
        Arc::new(Self {
            script,
            clock: Arc::new(VirtualClock::new()),
            workers: Mutex::default(),
            prepared: AtomicUsize::new(0),
            refuse: None,
        })
    }

    /// Waits for every worker this page started to end.
    fn join_workers(&self) {
        for worker in self.workers.lock().unwrap().drain(..) {
            worker.join().expect("the worker ends with its stream");
        }
    }
}

impl PageVideo for Scripted {
    fn prepare(&self, cancel: &StreamCancel) -> Result<PreparedStream, String> {
        self.prepared.fetch_add(1, Ordering::SeqCst);
        if let Some(reason) = &self.refuse {
            return Err(reason.clone());
        }
        assert!(!cancel.flag().load(Ordering::Acquire));
        let (ours, theirs) = UnixStream::pair().unwrap();
        self.workers
            .lock()
            .unwrap()
            .push(scripted_worker(theirs, self.script));
        let source =
            StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None).unwrap();
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        PreparedStream::attach_with_clock(&spec, ours, &source, Arc::clone(&self.clock) as _)
            .map_err(message)
    }

    fn sink(&self, _: AudioFormat) -> Option<Box<dyn PcmSink>> {
        None
    }
}

/// A two-page book: a video's poster, then a still.
fn open(app: &mut TestApp, video: &Arc<Scripted>) -> gpui_kit::TestAppWindow<ReaderView> {
    let video = Arc::clone(video);
    let mut window = app.open_window(move |window, cx| {
        ReaderView::new(
            "Video".into(),
            move || {
                let video = Arc::clone(&video);
                Ok((2.try_into().unwrap(), move |index| {
                    let mut page = picture(index, 64, 36);
                    if index == 0 {
                        page.video = Some(Arc::clone(&video) as Arc<dyn PageVideo>);
                    }
                    Ok(page)
                }))
            },
            window,
            cx,
        )
    });
    app.run_until_parked();
    window.draw();
    window
}

/// The scripted clip's frame the atlas draws on the first page, if any.
fn drawn_index(view: &ReaderView) -> Option<u32> {
    let atlas = view.visible_page(0)?.atlas.borrow();
    let image = atlas.drawn_frame()?;
    let size = image.size(0);
    let (width, height) = (
        u32::try_from(size.width.0).unwrap(),
        u32::try_from(size.height.0).unwrap(),
    );
    pattern::frame_index(image.as_bytes(0)?, width as usize * 4, width, height)
}

fn phase(view: &ReaderView) -> Option<Phase> {
    view.visible_page(0)?
        .video
        .as_ref()
        .map(|video| video.phase().clone())
}

/// How many times `run_until` looks before it gives up.
const LOOKS: u32 = 1000;

/// The longest a look waits for the real threads: the scripted worker and
/// a stopping stream. The wait ends early when a frame comes in or the
/// stream ends or fails. A stall fails after `LOOKS` such waits plus the
/// looks themselves.
const WAIT: Duration = Duration::from_millis(5);

/// The first page's running stream, if any.
fn player(window: &mut gpui_kit::TestAppWindow<ReaderView>) -> Option<Arc<Player>> {
    window.read(|view, _| view.visible_page(0)?.video.as_ref()?.page.stream().cloned())
}

/// How many frames the first page's running stream has received.
fn received(window: &mut gpui_kit::TestAppWindow<ReaderView>) -> Option<u64> {
    player(window).map(|player| player.session().stats().1.frames_received)
}

/// Runs the reader, the virtual clocks and the scripted worker's real
/// thread until `done` holds, looking at most `LOOKS` times.
///
/// Each look moves the scripted clock and the reader's clock by `step`. A
/// zero step holds the scripted clock still and moves the reader's as far
/// as the frame loop's longest sleep, so a picture that comes in after one
/// look shows at the next.
#[track_caller]
fn run_until(
    app: &mut TestApp,
    window: &mut gpui_kit::TestAppWindow<ReaderView>,
    video: &Scripted,
    step: Duration,
    done: impl Fn(&ReaderView) -> bool,
) {
    for _ in 0..LOOKS {
        let before = received(window).unwrap_or(0);
        app.run_until_parked();
        window.draw();
        if window.read(|view, _| done(view)) {
            return;
        }
        // Returns as soon as a frame came in, or the stream ended or failed.
        match player(window) {
            Some(player) => {
                let _ = player.session().wait_frames_received(before + 1, WAIT);
            }
            None => std::thread::sleep(WAIT),
        }
        video.clock.advance(step);
        let reader_step = if step.is_zero() {
            SETTLE.max(LATEST)
        } else {
            step
        };
        app.background_executor().advance_clock(reader_step);
    }
    let (phase, drawn) = window.read(|view, _| (phase(view), drawn_index(view)));
    let received = received(window);
    panic!(
        "not done after {LOOKS} looks: phase {phase:?}, drawn frame {drawn:?}, \
         frames received {received:?}"
    );
}

/// Presses and releases `key`, as activating the focused control does.
fn press(window: &mut gpui_kit::TestAppWindow<ReaderView>, key: &'static str) {
    window.simulate_keystroke(key);
    window.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse(key).unwrap(),
    });
    window.draw();
}

fn toggle(window: &mut gpui_kit::TestAppWindow<ReaderView>) {
    window.update(|view, window, cx| view.toggle_video(0, window, cx));
}

#[test]
fn boxes_charges_clock_text_and_seek_targets() {
    assert_eq!(frame_box(1920, 1080), (1920, 1080));
    assert_eq!(frame_box(3840, 2160), (2048, 1152));
    assert_eq!(frame_box(1080, 4096), (540, 2048));
    assert_eq!(frame_box(0, 0), (1, 1));
    let slots = FrameLayout::new(64, 36, SLOTS).unwrap().total_bytes();
    assert_eq!(stream_bytes((64, 36)), slots + 64 * 36 * 4);
    assert_eq!(clock_text(-5), "0:00");
    assert_eq!(clock_text(61_500_000), "1:01");
    assert_eq!(clock_text(3_723_000_000), "1:02:03");
    let track = Bounds::new(point(px(100.0), px(0.0)), size(px(200.0), px(10.0)));
    assert_eq!(seek_target(track, px(200.0), 10_000_000), 5_000_000);
    assert_eq!(seek_target(track, px(50.0), 10_000_000), 0);
    assert_eq!(seek_target(track, px(900.0), 10_000_000), 10_000_000);
    let flat = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(10.0)));
    assert_eq!(seek_target(flat, px(5.0), 10_000_000), 0);
    assert_eq!(seek_target(track, px(200.0), 0), 0);
    assert_eq!(failure_text(&DecodeFailure::Page("gone".into())), "gone");
}

#[test]
fn a_video_page_plays_pauses_seeks_and_stops_its_worker_when_left() {
    let video = Scripted::new(Script::new(300));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    window.read(|view, _| {
        assert_eq!(phase(view), None, "nothing plays before the press");
        assert_eq!(drawn_index(view), None, "the poster shows");
        assert!(view.video_can_show(0, false));
    });
    assert_eq!(video.prepared.load(Ordering::SeqCst), 0);

    window.update(|view, window, cx| {
        view.toggle_video(0, window, cx);
        let playback = view.visible_page(0).unwrap().video.as_ref().unwrap();
        assert!(
            playback.is_starting(),
            "the press starts the stream in the background"
        );
    });
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some_and(|index| index >= 3),
    );
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Playing)));
    assert_eq!(video.prepared.load(Ordering::SeqCst), 1);

    // Paused, a seek still shows its picture, then the loop rests.
    toggle(&mut window);
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Paused)));
    window.update(|view, window, cx| view.seek_video(0, 5_000_000, window, cx));
    run_until(&mut app, &mut window, &video, Duration::ZERO, |view| {
        drawn_index(view) == Some(150)
    });
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(60),
        |view| {
            view.visible_page(0)
                .and_then(|page| page.video.as_ref())
                .and_then(|video| video.page.stream())
                .is_some_and(|player| !player.settling())
        },
    );
    app.background_executor()
        .advance_clock(Duration::from_secs(2));
    app.run_until_parked();
    window.read(|view, _| assert_eq!(drawn_index(view), Some(150)));

    // Playing on, then leaving for the still page stops the worker.
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some_and(|index| index > 152),
    );
    window.simulate_keystroke("pagedown");
    app.run_until_parked();
    window.draw();
    window.read(|view, _| {
        assert_eq!(crate::reader::tests::indices(view), [1]);
        assert_eq!(phase(view), None);
        assert!(view.video_transport_slot().is_none());
    });
    video.join_workers();
}

#[test]
fn a_press_while_starting_gives_the_start_up() {
    let video = Scripted::new(Script::new(30));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    window.update(|view, window, cx| {
        view.toggle_video(0, window, cx);
        view.toggle_video(0, window, cx);
    });
    app.run_until_parked();
    window.draw();
    window.read(|view, _| {
        let playback = view.visible_page(0).unwrap().video.as_ref().unwrap();
        assert!(!playback.is_starting());
        assert_eq!(playback.phase(), &Phase::Poster);
    });
    assert_eq!(video.prepared.load(Ordering::SeqCst), 0, "nothing started");
}

#[test]
fn a_failure_shows_the_poster_and_its_reason_and_play_starts_afresh() {
    let video = Scripted::new(Script::new(90).failing_at(3));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| matches!(phase(view), Some(Phase::Failed(_))),
    );
    window.read(|view, _| {
        assert_eq!(drawn_index(view), None, "the poster shows again");
        let Some(Phase::Failed(reason)) = phase(view) else {
            unreachable!();
        };
        assert!(reason.contains("scripted"), "{reason}");
    });
    video.join_workers();

    let refused = Arc::new(Scripted {
        refuse: Some("The page changed".into()),
        ..Arc::into_inner(Scripted::new(Script::new(30))).unwrap()
    });
    let mut window = open(&mut app, &refused);
    toggle(&mut window);
    app.run_until_parked();
    window.read(|view, _| {
        assert_eq!(phase(view), Some(Phase::Failed("The page changed".into())));
    });
    toggle(&mut window);
    app.run_until_parked();
    assert_eq!(
        refused.prepared.load(Ordering::SeqCst),
        2,
        "play tries again"
    );
}

#[test]
fn the_strip_or_closing_the_window_ends_playback_and_its_worker() {
    let video = Scripted::new(Script::new(300));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some(),
    );
    window.update(|view, window, cx| view.set_strip_enabled(true, window, cx));
    app.run_until_parked();
    window.draw();
    window.read(|view, _| {
        assert!(
            view.visible
                .iter()
                .flatten()
                .all(|page| page.video.is_none())
        );
    });
    video.join_workers();

    let video = Scripted::new(Script::new(300));
    let mut window = open(&mut app, &video);
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some(),
    );
    window.update(|_, window, _| window.remove_window());
    app.run_until_parked();
    video.join_workers();
}

#[test]
fn the_transport_bar_plays_seeks_and_mutes_by_pointer() {
    let video = Scripted::new(Script::new(300));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    let track = |window: &mut gpui_kit::TestAppWindow<ReaderView>| {
        window.read(|view, _| view.visible_page(0)?.video.as_ref()?.track.get())
    };
    window.read(|view, _| assert_eq!(view.video_transport_slot(), Some(0)));
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some(),
    );
    let bar = track(&mut window).expect("a playing video has a seek bar");
    let middle = point(bar.center().x, bar.center().y);
    window.simulate_click(middle, MouseButton::Left);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some_and(|index| (140..170).contains(&index)),
    );
    window.simulate_click(point(bar.right() + px(14.0), middle.y), MouseButton::Left);
    window.read(|view, _| {
        let playback = view.visible_page(0).unwrap().video.as_ref().unwrap();
        assert!(playback.page.choices().muted);
    });
    // The play button starts the bar, at its margin and padding.
    window.simulate_click(point(px(18.0), middle.y), MouseButton::Left);
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Paused)));
}

#[test]
fn the_transport_bar_plays_seeks_and_mutes_from_the_keyboard() {
    let video = Scripted::new(Script::new(300));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    let play = window.read(|view, _| view.video_focus[0].clone());
    window.update(|_, window, cx| play.focus(window, cx));
    window.draw();
    press(&mut window, "enter");
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some(),
    );
    window.read(|view, _| {
        assert_eq!(phase(view), Some(Phase::Playing));
        assert_eq!(
            crate::reader::tests::indices(view),
            [0],
            "Enter pressed the button, not the page's key"
        );
    });

    press(&mut window, "tab");
    window.update(|view, window, _| {
        assert!(
            view.video_focus[1].is_focused(window),
            "Tab reaches the seek bar"
        );
    });
    press(&mut window, "space");
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Playing)));
    press(&mut window, "right");
    run_until(&mut app, &mut window, &video, Duration::ZERO, |view| {
        drawn_index(view).is_some_and(|index| index >= 150)
    });
    window.read(|view, _| assert_eq!(crate::reader::tests::indices(view), [0]));
    press(&mut window, "left");
    run_until(&mut app, &mut window, &video, Duration::ZERO, |view| {
        drawn_index(view).is_some_and(|index| index < 150)
    });

    press(&mut window, "tab");
    press(&mut window, "space");
    window.read(|view, _| {
        let playback = view.visible_page(0).unwrap().video.as_ref().unwrap();
        assert!(playback.page.choices().muted, "Space pressed Mute");
        assert_eq!(crate::reader::tests::indices(view), [0]);
    });

    // Leaving with a control focused hands the keys back to the reader.
    let play = window.read(|view, _| view.video_focus[0].clone());
    window.update(|_, window, cx| play.focus(window, cx));
    window.draw();
    press(&mut window, "pagedown");
    app.run_until_parked();
    window.draw();
    window.read(|view, _| assert_eq!(crate::reader::tests::indices(view), [1]));
    press(&mut window, "pageup");
    app.run_until_parked();
    window.draw();
    window.read(|view, _| assert_eq!(crate::reader::tests::indices(view), [0]));
    video.join_workers();
    assert_eq!(seek_step(&Keystroke::parse("shift-right").unwrap()), None);
    assert_eq!(seek_step(&Keystroke::parse("up").unwrap()), None);
}

/// A seek's picture that comes after the reader looked still shows, both
/// playing and paused, with the scripted clock holding still.
#[test]
fn a_seek_whose_picture_comes_late_still_shows() {
    let video = Scripted::new(Script::new(300).slow_to_seek(Duration::from_millis(100)));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some(),
    );
    window.update(|view, window, cx| view.seek_video(0, 5_000_000, window, cx));
    run_until(&mut app, &mut window, &video, Duration::ZERO, |view| {
        drawn_index(view) == Some(150)
    });
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Playing)));

    toggle(&mut window);
    window.update(|view, window, cx| view.seek_video(0, 2_000_000, window, cx));
    run_until(&mut app, &mut window, &video, Duration::ZERO, |view| {
        drawn_index(view) == Some(60)
    });
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Paused)));
    window.update(|_, window, _| window.remove_window());
    app.run_until_parked();
    video.join_workers();
}

#[test]
fn a_press_on_a_worker_that_died_while_paused_brings_the_poster_back() {
    for seek in [false, true] {
        let video = Scripted::new(Script::new(300).failing_at(150));
        let mut app = TestApp::new();
        let mut window = open(&mut app, &video);
        toggle(&mut window);
        run_until(
            &mut app,
            &mut window,
            &video,
            Duration::from_millis(10),
            |view| drawn_index(view).is_some_and(|index| index >= 3),
        );
        toggle(&mut window);
        app.run_until_parked();
        // The worker fails behind the paused reader's back.
        let player = player(&mut window).unwrap();
        player.session().seek(5_000_000, SeekMode::Exact).unwrap();
        // Returns as soon as the failure comes in.
        let _ = player
            .session()
            .wait_frames_received(u64::MAX, LOOKS * WAIT);
        assert!(player.failure().is_some(), "the worker did not fail");
        drop(player);
        window.read(|view, _| assert!(drawn_index(view).is_some()));

        if seek {
            // From the focused seek bar, which stays with its focus.
            let bar = window.read(|view, _| view.video_focus[1].clone());
            window.update(|_, window, cx| bar.focus(window, cx));
            window.draw();
            press(&mut window, "right");
        } else {
            toggle(&mut window);
        }
        app.run_until_parked();
        window.draw();
        window.read(|view, _| {
            assert!(matches!(phase(view), Some(Phase::Failed(_))), "{seek}");
            assert_eq!(drawn_index(view), None, "the poster shows again ({seek})");
        });
        press(&mut window, "pagedown");
        app.run_until_parked();
        window.draw();
        window.read(|view, _| {
            assert_eq!(
                crate::reader::tests::indices(view),
                [1],
                "the reader keeps its keys ({seek})"
            );
        });
        window.update(|_, window, _| window.remove_window());
        app.run_until_parked();
        video.join_workers();
    }
}

/// A seek past the last picture lets the paused loop rest.
#[test]
fn a_seek_past_the_end_stops_settling() {
    let video = Scripted::new(Script::new(30));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some(),
    );
    toggle(&mut window);
    window.update(|view, window, cx| view.seek_video(0, 60_000_000, window, cx));
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(60),
        |view| {
            view.visible_page(0)
                .and_then(|page| page.video.as_ref())
                .and_then(|video| video.page.stream())
                .is_some_and(|player| !player.settling())
        },
    );
    window.update(|_, window, _| window.remove_window());
    app.run_until_parked();
    video.join_workers();
}

const POSTER: (u32, u32) = (1280, 720);

/// The app's book: pages from the shared decode service, the video's
/// stream charged to its budget.
struct ScheduledVideo(Arc<Scripted>);

impl crate::reader::decode::ScheduledBook for ScheduledVideo {
    fn finish_listing(
        &mut self,
        _anchor: usize,
    ) -> Result<Option<(std::num::NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn job(
        &self,
        index: usize,
        quality: crate::reader::decode::Quality,
        _detail: Option<crate::reader::decode::DetailHint>,
        _urgency: crate::reader::decode::DecodeUrgency,
        _limits: lt_sched::still::Limits,
    ) -> Result<crate::reader::decode::DecodeJob, String> {
        use crate::reader::decode::{DecodeJob, DecodeKey, DecodeOutput};
        use lt_core::locator::{FileStamp, RootLocator};
        let video = (index == 0).then(|| Arc::clone(&self.0) as Arc<dyn PageVideo>);
        let sprites = lt_core::pyramid::TileGrid::DEFAULT.sprite_bytes();
        // The poster is large enough that its stream outweighs a page.
        let size = if index == 0 { POSTER } else { (64, 36) };
        Ok(DecodeJob {
            guard: None,
            key: DecodeKey {
                source: RootLocator {
                    path: PathBuf::from(format!("/stub/video/{index}")),
                    stamp: FileStamp {
                        id: None,
                        links: None,
                        size: 1,
                        modified: None,
                        changed: None,
                    },
                },
                member: None,
                provider: Arc::from("stub"),
                name: Arc::from(format!("page-{index}")),
                quality,
            },
            work: Work {
                device: Device::Local(0),
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input: 1024,
                    scratch: 1024,
                    output: sprites,
                },
                data: Arc::new(move |_, _| {
                    let mut page = picture(index, size.0, size.1);
                    page.video = video.clone();
                    Ok(DecodeOutput {
                        page,
                        bytes: 0,
                        display_size: (f64::from(size.0), f64::from(size.1)),
                        detail: None,
                    })
                }),
            },
        })
    }
}

#[test]
fn the_scheduled_reader_charges_the_stream_and_turns_the_page_once_it_stopped() {
    let video = Scripted::new(Script::new(300));
    let mut app = TestApp::new();
    let book = Arc::clone(&video);
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_scheduled_loader(
            "Video".into(),
            crate::reader::ReaderOptions::default(),
            lt_sched::still::Limits {
                bytes: 92 << 20,
                decoded: 32 << 20,
                prefetch: 0,
                workers: 1,
                ..lt_sched::still::Limits::low_memory()
            },
            move || Ok((2.try_into().unwrap(), ScheduledVideo(book))),
            window,
            cx,
        )
    });
    run_until(&mut app, &mut window, &video, Duration::ZERO, |view| {
        view.video_can_show(0, false)
    });
    let service = app.update(|cx| cx.global::<DecodeService>().clone());
    service.take_charged_peak();
    let before = service.take_charged_peak();
    let stream = stream_bytes(frame_box(POSTER.0, POSTER.1));

    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some_and(|index| index >= 3),
    );
    let playing = service.take_charged_peak();
    assert!(
        playing >= before + stream,
        "the stream's memory is charged while it plays"
    );

    window.simulate_keystroke("pagedown");
    run_until(&mut app, &mut window, &video, Duration::ZERO, |view| {
        crate::reader::tests::indices(view) == [1]
            && view
                .visible_page(0)
                .is_some_and(|page| page.drawn.is_some())
    });
    // The turn waited for the session to stop and its charge to go.
    video.join_workers();
    service.take_charged_peak();
    let left = service.take_charged_peak();
    assert!(
        left + stream / 2 < playing,
        "the charge went with the stream: {left} left of {playing}"
    );
}

#[test]
fn a_video_page_exports_its_poster_but_not_a_shown_picture() {
    let video = Scripted::new(Script::new(300));
    let mut app = TestApp::new();
    let mut window = open(&mut app, &video);
    let exportable = |window: &mut gpui_kit::TestAppWindow<ReaderView>| {
        window.read(|view, _| {
            [CommandId::ExportImageAs, CommandId::ExportViewAs].map(|id| view.can_save_image(id))
        })
    };
    assert_eq!(exportable(&mut window), [true, true], "the poster saves");
    toggle(&mut window);
    run_until(
        &mut app,
        &mut window,
        &video,
        Duration::from_millis(10),
        |view| drawn_index(view).is_some(),
    );
    let blocked = |window: &mut gpui_kit::TestAppWindow<ReaderView>| {
        window.read(|view, _| assert!(drawn_index(view).is_some()));
        assert_eq!(
            exportable(window),
            [false, false],
            "a video picture is not the page's image"
        );
    };
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Playing)));
    blocked(&mut window);
    toggle(&mut window);
    app.run_until_parked();
    window.draw();
    window.read(|view, _| assert_eq!(phase(view), Some(Phase::Paused)));
    blocked(&mut window);
    window.update(|view, window, cx| view.set_strip_enabled(true, window, cx));
    window.update(|view, window, cx| view.set_strip_enabled(false, window, cx));
    app.run_until_parked();
    window.draw();
    window.read(|view, _| assert_eq!(drawn_index(view), None));
    assert_eq!(
        exportable(&mut window),
        [true, true],
        "the poster saves again"
    );
    video.join_workers();
}
