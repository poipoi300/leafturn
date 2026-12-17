//! The synthetic backend through a real worker process and the host session.
#![cfg(target_os = "linux")]

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lt_format_api::ProviderError;
use lt_format_api::stream::{AudioFormat, BackendKind, ClockMaster, SeekMode, StreamCaps, pattern};
use lt_format_host::stream::{
    ClockedSink, FrameLease, MediaSession, PcmSink, StreamError, StreamSource, StreamSpec,
};

const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

fn spec() -> StreamSpec {
    StreamSpec::new(
        PathBuf::from(env!("CARGO_BIN_EXE_lt-media-worker")),
        BackendKind::Synthetic,
    )
}

/// `text` in a file the worker gets read-only, as every stream source is.
fn source(text: &str) -> StreamSource {
    let mut named = tempfile::NamedTempFile::new().unwrap();
    named.write_all(text.as_bytes()).unwrap();
    let file = std::fs::File::open(named.path()).unwrap();
    StreamSource::from_span(file, 0, text.len() as u64, None).unwrap()
}

fn caps(audio: bool) -> StreamCaps {
    StreamCaps {
        max_width: 640,
        max_height: 360,
        max_fps: 0,
        audio: audio.then_some(AUDIO),
        audio_lead_ms: 300,
        clock: ClockMaster::Host,
    }
}

fn sink() -> Option<Box<dyn PcmSink>> {
    Some(Box::new(ClockedSink::new(AUDIO, Duration::from_millis(60))))
}

fn counter(lease: &FrameLease) -> u32 {
    pattern::frame_index(
        lease.pixels(),
        lease.stride(),
        lease.width(),
        lease.height(),
    )
    .unwrap()
}

/// Polls the session like a presenter at 240 Hz until `done`.
fn present(session: &MediaSession, mut done: impl FnMut(&FrameLease) -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < until, "timed out waiting for a frame");
        if let Some(lease) = session.next_frame()
            && done(&lease)
        {
            return;
        }
        session.wait_activity(Duration::from_millis(4));
    }
}

const CLIP: &str = "size=640x360 fps=30 duration=20 audio=48000x2";

/// `.config/nextest.toml` runs this test alone so parallel workspace tests
/// cannot starve the presenter loop and skew its 5% due-drop check.
#[test]
fn frames_arrive_in_order_and_the_audio_clock_paces_them() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(true), sink()).unwrap();
    assert_eq!(session.info().container, "synthetic");
    assert_eq!(session.library(), "synthetic");
    session.play().unwrap();
    let began = Instant::now();
    let mut seen = Vec::new();
    while began.elapsed() < Duration::from_millis(1500) {
        if let Some(lease) = session.next_frame() {
            assert_eq!(lease.generation(), 0);
            seen.push(counter(&lease));
        }
        session.wait_activity(Duration::from_millis(3));
    }
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
    assert!((20..=50).contains(&seen.len()), "{} frames", seen.len());
    // Audio started the clock, so media time tracks wall time less the
    // start-up, which is a few milliseconds for a worker with no codec.
    let clock = session.clock_us();
    assert!((1_100_000..=1_700_000).contains(&clock), "clock {clock}");
    let (scheduler, host) = session.stats();
    assert!(host.audio_chunks > 50, "{host:?}");
    assert!(scheduler.due_drop_ratio() < 0.05, "{scheduler:?}");
    let worker = session.worker_stats(Duration::from_secs(2)).unwrap();
    assert!(worker.delivered >= worker.decoded.min(3));
    let stderr = session.close();
    assert!(stderr.is_empty(), "{stderr:?}");
}

#[test]
fn an_exact_seek_shows_the_target_frame_first_and_never_an_older_one_after() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(false), None).unwrap();
    session.play().unwrap();
    present(&session, |lease| counter(lease) >= 3);
    let generation = session.seek(10_000_000, SeekMode::Exact).unwrap();
    // The seek flushed the host's queue, so nothing older can come out now.
    let mut first = None;
    present(&session, |lease| {
        assert_eq!(lease.generation(), generation, "an old frame after a seek");
        first = Some(counter(lease));
        true
    });
    assert_eq!(first, Some(300));
    present(&session, |lease| counter(lease) > 300);
    let (_, seeks) = session.take_records();
    assert_eq!(seeks.len(), 1);
    let seek = seeks[0];
    assert!(seek.flushed_us.unwrap() >= seek.issued_us);
    assert!(seek.first_frame_us.unwrap() >= seek.flushed_us.unwrap());
    assert!(seek.presented_us.unwrap() >= seek.first_frame_us.unwrap());
}

#[test]
fn a_seek_storm_never_presents_a_frame_of_a_superseded_seek() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(true), sink()).unwrap();
    session.play().unwrap();
    let targets = [
        12_000_000, 3_000_000, 17_500_000, 1_000_000, 9_000_000, 14_000_000, 6_500_000,
    ];
    let mut presented = 0;
    for round in 0..60 {
        let target = targets[round % targets.len()] + (round as i64) * 33_333;
        let generation = session.seek(target, SeekMode::Exact).unwrap();
        for _ in 0..3 {
            if let Some(lease) = session.next_frame() {
                assert_eq!(lease.generation(), generation, "round {round}");
                let expected = u32::try_from(target * 30 / 1_000_000).unwrap();
                // The picture and its timestamp agree, so no frame is
                // mislabelled with the newer generation.
                assert!(counter(&lease) >= expected, "round {round}");
                presented += 1;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    assert!(presented > 0);
    let (scheduler, host) = session.stats();
    assert_eq!(host.seeks, 60);
    // Whatever was in flight when each seek landed was dropped on arrival or
    // at the worker, never shown.
    assert!(scheduler.stale_dropped > 0 || host.stale_frames > 0);
}

#[test]
fn a_paused_seek_still_shows_the_frame_at_the_new_position() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(true), sink()).unwrap();
    session.play().unwrap();
    present(&session, |lease| counter(lease) >= 2);
    session.pause().unwrap();
    session.seek(4_000_000, SeekMode::Exact).unwrap();
    let mut shown = None;
    present(&session, |lease| {
        shown = Some(counter(lease));
        true
    });
    assert_eq!(shown, Some(120));
    // Paused: the clock holds, so no later frame becomes due.
    std::thread::sleep(Duration::from_millis(200));
    assert!(session.next_frame().is_none());
    assert_eq!(session.clock_us(), 4_000_000);
    session.play().unwrap();
    present(&session, |lease| counter(lease) > 120);
}

#[test]
fn keyframe_seeks_move_the_clock_to_the_first_frame_that_arrives() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(false), None).unwrap();
    session.seek(2_020_000, SeekMode::Keyframe).unwrap();
    present(&session, |_| true);
    // The synthetic worker lands on the frame covering the target.
    assert_eq!(session.clock_us(), 2_000_000);
}

#[test]
fn a_clip_plays_to_its_end_and_reports_it() {
    let session = MediaSession::start(
        &spec(),
        &source("size=64x36 fps=30 duration=1"),
        caps(false),
        None,
    )
    .unwrap();
    session.play().unwrap();
    let mut last = 0;
    let until = Instant::now() + Duration::from_secs(10);
    while !session.ended() {
        assert!(Instant::now() < until, "the clip never ended");
        if let Some(lease) = session.next_frame() {
            last = counter(&lease);
        }
        session.wait_activity(Duration::from_millis(4));
    }
    assert_eq!(last, 29);
}

#[test]
fn a_killed_worker_is_reported_instead_of_hanging_the_host() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(false), None).unwrap();
    session.play().unwrap();
    let pid = session.worker_id().unwrap();
    // SAFETY: signals the worker this test started.
    assert_eq!(
        unsafe { libc::kill(i32::try_from(pid).unwrap(), libc::SIGKILL) },
        0
    );
    let until = Instant::now() + Duration::from_secs(5);
    while session.error().is_none() {
        assert!(Instant::now() < until, "the host never noticed");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.error(), Some(ProviderError::WorkerGone));
    // Later calls say why the stream ended, not just that it did.
    assert!(matches!(
        session.play(),
        Err(StreamError::Worker(ProviderError::WorkerGone))
    ));
}

#[test]
fn a_source_the_backend_cannot_read_fails_the_open_with_a_typed_error() {
    let refused = MediaSession::start(&spec(), &source("not a spec"), caps(false), None);
    assert!(matches!(
        refused,
        Err(StreamError::Worker(ProviderError::Corrupt(_)))
    ));
}

#[cfg(not(feature = "mpv"))]
#[test]
fn a_backend_this_build_lacks_fails_the_start_naming_it() {
    let mut missing = spec();
    missing.backend = BackendKind::Mpv;
    let refused = MediaSession::start(&missing, &source(CLIP), caps(false), None);
    assert!(matches!(
        refused,
        Err(StreamError::Worker(ProviderError::DependencyMissing(text))) if text.contains("Mpv")
    ));
}

#[test]
fn a_playback_rate_speeds_the_clock_and_a_rate_out_of_range_is_clamped() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(false), None).unwrap();
    assert_eq!(session.set_playback_rate(2000).unwrap(), 2000);
    assert_eq!(session.rate_milli(), 2000);
    session.play().unwrap();
    let (start, began) = (session.clock_us(), Instant::now());
    std::thread::sleep(Duration::from_millis(300));
    let advanced = session.clock_us() - start;
    let wall = i64::try_from(began.elapsed().as_micros()).unwrap();
    assert!(
        (advanced - 2 * wall).abs() < 60_000,
        "{advanced} us of media in {wall} us"
    );
    assert_eq!(session.set_playback_rate(10_000).unwrap(), 4000);
    assert_eq!(session.set_playback_rate(1).unwrap(), 250);
    assert!(session.error().is_none(), "{:?}", session.error());
}

#[test]
fn a_raw_rate_outside_the_protocol_range_ends_the_worker() {
    let session = MediaSession::start(&spec(), &source(CLIP), caps(false), None).unwrap();
    session.set_rate(8000).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while session.error().is_none() {
        assert!(
            Instant::now() < until,
            "the violation never ended the stream"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.error(), Some(ProviderError::WorkerGone));
}
