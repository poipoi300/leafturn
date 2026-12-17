use std::cell::RefCell;
use std::rc::Rc;

use super::*;

/// Everything the fakes did, shared with the test.
#[derive(Debug, Default)]
struct World {
    started: u32,
    live_streams: i32,
    live_ticks: i32,
    calls: Vec<String>,
    /// The next start fails with this.
    refuse_start: Option<String>,
    /// The next stream call that can fail does, with this.
    break_next: Option<String>,
    clock_us: i64,
    ended: bool,
    failure: Option<String>,
}

type Shared = Rc<RefCell<World>>;

struct FakeStream(Shared);

impl FakeStream {
    fn call(&self, what: String) -> Result<(), String> {
        let mut world = self.0.borrow_mut();
        world.calls.push(what);
        world.break_next.take().map_or(Ok(()), Err)
    }
}

impl Drop for FakeStream {
    fn drop(&mut self) {
        let mut world = self.0.borrow_mut();
        world.live_streams -= 1;
        world.calls.push("stream stopped".into());
    }
}

impl Stream for FakeStream {
    fn play(&self) -> Result<(), String> {
        self.call("play".into())
    }

    fn pause(&self) -> Result<(), String> {
        self.call("pause".into())
    }

    fn seek(&self, pts_us: i64) -> Result<(), String> {
        self.call(format!("seek {pts_us}"))
    }

    fn set_rate(&self, milli: u32) -> Result<(), String> {
        self.call(format!("rate {milli}"))
    }

    fn set_volume(&self, volume: f32) {
        self.0.borrow_mut().calls.push(format!("volume {volume}"));
    }

    fn set_muted(&self, muted: bool) {
        self.0.borrow_mut().calls.push(format!("muted {muted}"));
    }

    fn select(&self, kind: TrackKind, id: Option<u32>) -> Result<(), String> {
        self.call(format!("select {kind:?} {id:?}"))
    }

    fn clock_us(&self) -> i64 {
        self.0.borrow().clock_us
    }

    fn ended(&self) -> bool {
        self.0.borrow().ended
    }

    fn failure(&self) -> Option<String> {
        self.0.borrow().failure.clone()
    }
}

struct FakeStreams(Shared);

impl Streams for FakeStreams {
    type Stream = FakeStream;

    fn start(&mut self) -> Result<FakeStream, String> {
        let mut world = self.0.borrow_mut();
        if let Some(reason) = world.refuse_start.take() {
            return Err(reason);
        }
        world.started += 1;
        world.live_streams += 1;
        world.calls.push("stream started".into());
        Ok(FakeStream(Rc::clone(&self.0)))
    }
}

struct Tick(Shared);

impl Drop for Tick {
    fn drop(&mut self) {
        let mut world = self.0.borrow_mut();
        world.live_ticks -= 1;
        world.calls.push("tick cancelled".into());
    }
}

struct FakeTicks(Shared);

impl Ticks for FakeTicks {
    type Ticking = Tick;

    fn start(&mut self) -> Tick {
        self.0.borrow_mut().live_ticks += 1;
        Tick(Rc::clone(&self.0))
    }
}

fn fresh() -> (VideoPage<FakeStreams, FakeTicks>, Shared) {
    let world = Shared::default();
    (
        VideoPage::new(FakeStreams(Rc::clone(&world)), FakeTicks(Rc::clone(&world))),
        world,
    )
}

/// Live streams and ticks.
fn live(world: &Shared) -> (i32, i32) {
    let world = world.borrow();
    (world.live_streams, world.live_ticks)
}

fn calls(world: &Shared) -> Vec<String> {
    std::mem::take(&mut world.borrow_mut().calls)
}

#[test]
fn a_page_shows_its_poster_and_starts_nothing_until_played() {
    let (mut page, world) = fresh();
    assert_eq!(page.phase(), &Phase::Poster);
    assert_eq!(page.choices(), Choices::default());
    page.pause();
    page.tick();
    page.seek(-5);
    assert_eq!(page.position_us(), 0);
    page.seek(2_000_000);
    page.set_volume(0.5);
    page.select_subtitle(Some(3));
    assert_eq!(page.phase(), &Phase::Poster);
    assert_eq!(page.position_us(), 2_000_000);
    assert!(page.stream().is_none() && !page.ticking());
    assert_eq!(world.borrow().started, 0);
    assert!(calls(&world).is_empty(), "nothing reached a stream");
    assert!(format!("{page:?}").contains("Poster"));
}

#[test]
fn play_starts_one_stream_with_the_choices_and_ticks_while_it_plays() {
    let (mut page, world) = fresh();
    assert_eq!(page.set_rate(2000), 2000);
    page.set_volume(0.5);
    page.set_muted(true);
    page.select_audio(1);
    page.select_subtitle(Some(3));
    page.seek(1_500_000);
    page.play();
    assert_eq!(page.phase(), &Phase::Playing);
    assert!(page.ticking());
    assert_eq!(
        calls(&world),
        [
            "stream started",
            "rate 2000",
            "volume 0.5",
            "muted true",
            "select Audio Some(1)",
            "select Subtitle Some(3)",
            "seek 1500000",
            "play",
        ]
    );
    page.play();
    assert_eq!(world.borrow().started, 1, "playing again starts nothing");
    assert_eq!(live(&world), (1, 1));
    world.borrow_mut().clock_us = 1_700_000;
    assert_eq!(page.position_us(), 1_700_000, "the stream's clock");
    page.set_volume(0.25);
    page.set_muted(false);
    page.select_subtitle(None);
    page.select_audio(2);
    assert_eq!(
        calls(&world),
        [
            "volume 0.25",
            "muted false",
            "select Subtitle None",
            "select Audio Some(2)",
        ]
    );
    assert_eq!(page.choices().audio, Some(2));
}

#[test]
fn a_plain_stream_gets_only_its_volume_and_mute() {
    let (mut page, world) = fresh();
    page.play();
    assert_eq!(
        calls(&world),
        ["stream started", "volume 1", "muted false", "play"]
    );
}

#[test]
fn pause_and_toggle_keep_one_stream_and_tick_only_while_playing() {
    let (mut page, world) = fresh();
    page.toggle();
    assert_eq!(page.phase(), &Phase::Playing);
    world.borrow_mut().clock_us = 900_000;
    page.pause();
    assert_eq!(page.phase(), &Phase::Paused);
    assert_eq!(live(&world), (1, 0));
    page.pause();
    page.tick();
    assert_eq!(page.phase(), &Phase::Paused, "a paused page does not tick");
    page.toggle();
    assert_eq!((page.phase(), live(&world)), (&Phase::Playing, (1, 1)));
    page.toggle();
    assert_eq!((page.phase(), live(&world)), (&Phase::Paused, (1, 0)));
    assert_eq!(world.borrow().started, 1);
}

#[test]
fn an_ended_stream_stops_ticking_holds_its_picture_and_replays_from_the_start() {
    let (mut page, world) = fresh();
    page.play();
    page.tick();
    assert_eq!(page.phase(), &Phase::Playing);
    {
        let mut world = world.borrow_mut();
        world.ended = true;
        world.clock_us = 4_000_000;
    }
    page.tick();
    assert_eq!(page.phase(), &Phase::Ended);
    assert_eq!(live(&world), (1, 0), "the stream stays for a replay");
    assert!(calls(&world).contains(&"pause".to_owned()));
    world.borrow_mut().clock_us = 5_000_000;
    assert_eq!(page.position_us(), 4_000_000, "the end position holds");
    world.borrow_mut().ended = false;
    page.play();
    assert_eq!(page.phase(), &Phase::Playing);
    assert_eq!(calls(&world), ["seek 0", "play"]);
    world.borrow_mut().ended = true;
    page.tick();
    page.seek(1_000_000);
    assert_eq!(
        page.phase(),
        &Phase::Paused,
        "a seek after the end holds there"
    );
    assert_eq!(live(&world), (1, 0));
}

#[test]
fn a_failure_tears_the_stream_down_and_play_starts_afresh_where_it_stopped() {
    let (mut page, world) = fresh();
    page.play();
    world.borrow_mut().clock_us = 2_000_000;
    world.borrow_mut().failure = Some("the decoder crashed".into());
    page.tick();
    assert_eq!(page.phase(), &Phase::Failed("the decoder crashed".into()));
    assert_eq!(live(&world), (0, 0));
    assert_eq!(page.position_us(), 2_000_000);
    world.borrow_mut().failure = None;
    calls(&world);
    page.play();
    assert_eq!(page.phase(), &Phase::Playing);
    assert_eq!(world.borrow().started, 2);
    assert!(calls(&world).contains(&"seek 2000000".to_owned()));

    world.borrow_mut().break_next = Some("gone".into());
    page.pause();
    assert_eq!(page.phase(), &Phase::Failed("gone".into()));
    assert_eq!(live(&world), (0, 0));
}

#[test]
fn every_stream_call_that_fails_fails_the_page() {
    type Act = fn(&mut VideoPage<FakeStreams, FakeTicks>);
    let acts: [(&str, Act); 5] = [
        ("seek", |page| page.seek(5)),
        ("rate", |page| {
            page.set_rate(500);
        }),
        ("subtitle", |page| page.select_subtitle(Some(2))),
        ("audio", |page| page.select_audio(1)),
        ("resume", |page| {
            page.pause();
            page.world_breaks_next();
            page.play();
        }),
    ];
    for (name, act) in acts {
        let (mut page, world) = fresh();
        page.play();
        if name != "resume" {
            world.borrow_mut().break_next = Some(name.into());
        }
        act(&mut page);
        assert!(
            matches!(page.phase(), Phase::Failed(_)),
            "{name}: {:?}",
            page.phase()
        );
        assert_eq!(live(&world), (0, 0), "{name}");
    }
    let (mut page, world) = fresh();
    page.play();
    world.borrow_mut().ended = true;
    page.tick();
    world.borrow_mut().break_next = Some("replay".into());
    page.play();
    assert_eq!(page.phase(), &Phase::Failed("replay".into()));
}

impl VideoPage<FakeStreams, FakeTicks> {
    fn world_breaks_next(&self) {
        self.streams.0.borrow_mut().break_next = Some("resume".into());
    }
}

#[test]
fn a_stream_that_cannot_start_or_take_the_choices_fails_the_page() {
    let (mut page, world) = fresh();
    world.borrow_mut().refuse_start = Some("no worker".into());
    page.play();
    assert_eq!(page.phase(), &Phase::Failed("no worker".into()));
    assert_eq!(live(&world), (0, 0));
    page.set_rate(1500);
    world.borrow_mut().break_next = Some("rate refused".into());
    page.play();
    assert_eq!(page.phase(), &Phase::Failed("rate refused".into()));
    assert_eq!(live(&world), (0, 0), "the stream that refused is stopped");
    page.play();
    assert_eq!(page.phase(), &Phase::Playing);
}

#[test]
fn rates_and_volumes_are_clamped() {
    let (mut page, _) = fresh();
    assert_eq!(page.set_rate(10), MIN_RATE_MILLI);
    assert_eq!(page.set_rate(9000), MAX_RATE_MILLI);
    page.set_volume(3.0);
    assert!((page.choices().volume - 1.0).abs() < f32::EPSILON);
    page.set_volume(-1.0);
    assert!(page.choices().volume.abs() < f32::EPSILON);
}

#[test]
fn a_volume_that_is_not_a_number_changes_nothing() {
    let (mut page, world) = fresh();
    page.set_volume(0.5);
    page.play();
    world.borrow_mut().calls.clear();
    for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        page.set_volume(odd);
        assert!((page.choices().volume - 0.5).abs() < f32::EPSILON, "{odd}");
    }
    assert!(
        world
            .borrow()
            .calls
            .iter()
            .all(|call| !call.starts_with("volume")),
        "{:?}",
        world.borrow().calls
    );
}

#[test]
fn leaving_the_page_cancels_the_tick_before_stopping_the_stream() {
    let (mut page, world) = fresh();
    page.play();
    calls(&world);
    page.close();
    assert_eq!(page.phase(), &Phase::Closed);
    assert_eq!(calls(&world), ["tick cancelled", "stream stopped"]);
    assert_eq!(live(&world), (0, 0));
    page.play();
    page.seek(10);
    page.tick();
    assert_eq!(page.phase(), &Phase::Closed);
    assert_eq!(world.borrow().started, 1, "a closed page starts nothing");

    // Dropping a playing page tears down in the same order.
    let (mut page, world) = fresh();
    page.play();
    calls(&world);
    drop(page);
    assert_eq!(calls(&world), ["tick cancelled", "stream stopped"]);
    assert_eq!(live(&world), (0, 0));
}

#[cfg(target_os = "linux")]
mod sessions {
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use lt_format_api::stream::{BackendKind, ClockMaster, StreamCaps};
    use lt_format_host::stream::testing::{Script, scripted_worker};
    use lt_format_host::stream::{PreparedStream, StreamSource, StreamSpec, SystemClock};

    use super::super::*;
    use super::{FakeTicks, Shared};

    const CAPS: StreamCaps = StreamCaps {
        max_width: 640,
        max_height: 360,
        max_fps: 0,
        audio: None,
        audio_lead_ms: 0,
        clock: ClockMaster::Host,
    };

    fn spec() -> StreamSpec {
        StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic)
    }

    /// Streams served by scripted in-process workers, whose threads are
    /// kept to be joined.
    fn scripted(script: Script) -> (MediaStreams, Arc<Mutex<Vec<JoinHandle<()>>>>) {
        let workers = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&workers);
        let prepare = Box::new(move || {
            let (ours, theirs) = UnixStream::pair().unwrap();
            kept.lock().unwrap().push(scripted_worker(theirs, script));
            let source =
                StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None)
                    .unwrap();
            PreparedStream::attach_with_clock(&spec(), ours, &source, Arc::new(SystemClock::new()))
        });
        (MediaStreams::new(prepare, CAPS, Box::new(|| None)), workers)
    }

    fn wait_for(page: &mut VideoPage<MediaStreams, FakeTicks>, phase: impl Fn(&Phase) -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !phase(page.phase()) {
            assert!(Instant::now() < until, "stuck at {:?}", page.phase());
            page.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_media_session_plays_the_page_and_its_worker_ends_when_the_page_closes() {
        let (streams, workers) = scripted(Script::new(300));
        assert!(format!("{streams:?}").contains("max_width"));
        let world = Shared::default();
        let mut page = VideoPage::new(streams, FakeTicks(Rc::clone(&world)));
        page.set_volume(0.25);
        page.set_muted(true);
        page.set_rate(1500);
        page.seek(1_000_000);
        page.play();
        assert_eq!(page.phase(), &Phase::Playing);
        let stream = page.stream().unwrap();
        assert_eq!(stream.rate_milli(), 1500);
        assert!(stream.muted());
        assert!((stream.volume() - 0.25).abs() < 1e-3);
        let until = Instant::now() + Duration::from_secs(5);
        while stream.next_frame().is_none() {
            assert!(Instant::now() < until, "no frame");
            stream.wait_activity(Duration::from_millis(5));
        }
        assert!(page.position_us() >= 1_000_000);
        page.tick();
        assert!(!Stream::ended(page.stream().unwrap()));
        assert!(Stream::failure(page.stream().unwrap()).is_none());
        page.pause();
        assert_eq!(page.phase(), &Phase::Paused);
        page.seek(500_000);
        page.select_subtitle(None);
        page.select_audio(1);
        page.play();
        assert_eq!(page.phase(), &Phase::Playing);
        page.close();
        assert_eq!(live_ticks(&world), 0);
        for worker in workers.lock().unwrap().drain(..) {
            worker
                .join()
                .expect("the worker ended when its stream closed");
        }
    }

    fn live_ticks(world: &Shared) -> i32 {
        world.borrow().live_ticks
    }

    #[test]
    fn a_failing_session_fails_the_page_and_a_missing_worker_never_starts() {
        let (streams, _) = scripted(Script::new(90).failing_at(3));
        let world = Shared::default();
        let mut page = VideoPage::new(streams, FakeTicks(Rc::clone(&world)));
        page.play();
        wait_for(&mut page, |phase| matches!(phase, Phase::Failed(_)));
        let Phase::Failed(reason) = page.phase() else {
            unreachable!();
        };
        assert!(reason.contains("scripted"), "{reason}");
        assert_eq!(live_ticks(&world), 0);

        let source =
            StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None).unwrap();
        let mut missing = spec();
        missing.program = PathBuf::from("/nonexistent/lt-media-worker");
        let streams = MediaStreams::of(missing, source, CAPS, Box::new(|| None));
        let mut page = VideoPage::new(streams, FakeTicks(Shared::default()));
        page.play();
        assert!(
            matches!(page.phase(), Phase::Failed(_)),
            "{:?}",
            page.phase()
        );
    }
}
