//! The conformance suite every media backend must pass.
//!
//! `backend_suite!` expands to one test per behaviour, so a failing backend
//! says what it cannot do. The suite drives the real worker process through
//! [`MediaSession`], with clips from `media-fixtures`, and reads results off
//! the pictures themselves (the frame counter of `pattern`) and the PCM the
//! host's sink received, not off any timestamp a backend reports.
#![allow(dead_code, unreachable_pub, missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lt_format_api::stream::{
    AudioFormat, BackendKind, ClockMaster, SeekMode, StreamCaps, TrackKind, pattern,
};
use lt_format_host::stream::{
    CaptureSink, FrameLease, MediaSession, PcmSink, StreamError, StreamSource, StreamSpec,
};
use media_fixtures::{Clip, Container};

/// The PCM the host's sink received.
pub type Captured = Arc<Mutex<Vec<u8>>>;

pub const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

/// What a backend under test is, and which contract rules it can meet.
#[derive(Clone, Copy)]
pub struct Under {
    pub kind: BackendKind,
    /// Whether the host plays the worker's PCM. A backend that insists on its
    /// own audio output runs with [`ClockMaster::Worker`].
    pub master: ClockMaster,
}

impl Under {
    pub fn spec(self) -> StreamSpec {
        StreamSpec::new(
            PathBuf::from(env!("CARGO_BIN_EXE_lt-media-worker")),
            self.kind,
        )
    }

    pub fn caps(self, width: u32, height: u32, audio: bool) -> StreamCaps {
        StreamCaps {
            max_width: width,
            max_height: height,
            max_fps: 0,
            audio: (audio && self.master == ClockMaster::Host).then_some(AUDIO),
            audio_lead_ms: 400,
            clock: self.master,
        }
    }

    /// Starts a session on `source`; the second value is what the host's
    /// sink received, when the host plays audio.
    pub fn start(
        self,
        source: &StreamSource,
        width: u32,
        height: u32,
        audio: bool,
    ) -> Result<(MediaSession, Captured), StreamError> {
        let (sink, captured) = CaptureSink::new(AUDIO, Duration::from_millis(80));
        let sink: Option<Box<dyn PcmSink>> =
            (audio && self.master == ClockMaster::Host).then(|| Box::new(sink) as Box<dyn PcmSink>);
        let session =
            MediaSession::start(&self.spec(), source, self.caps(width, height, audio), sink)?;
        Ok((session, captured))
    }

    pub fn start_file(
        self,
        path: &Path,
        width: u32,
        height: u32,
        audio: bool,
    ) -> (MediaSession, Captured) {
        let source = StreamSource::from_path(path).unwrap();
        self.start(&source, width, height, audio)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }
}

/// Runs `ffmpeg` to make a clip the fixtures crate cannot.
pub fn ffmpeg(dir: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let status = std::process::Command::new("ffmpeg")
        .env_remove("LD_LIBRARY_PATH")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(&out)
        .status()
        .expect("ffmpeg must be installed to run the media suite");
    assert!(status.success(), "ffmpeg {args:?}");
    out
}

pub fn clip(dir: &Path, container: Container, edit: impl FnOnce(&mut Clip)) -> PathBuf {
    let mut clip = Clip::new(container);
    edit(&mut clip);
    clip.generate(dir)
        .unwrap_or_else(|error| panic!("ffmpeg must be installed to run the media suite: {error}"))
}

pub fn counter(lease: &FrameLease) -> u32 {
    pattern::frame_index(
        lease.pixels(),
        lease.stride(),
        lease.width(),
        lease.height(),
    )
    .unwrap_or_else(|| {
        panic!(
            "a {}x{} fixture frame at {} us carries no counter",
            lease.width(),
            lease.height(),
            lease.pts_us()
        )
    })
}

/// [`present_until`] for any frame `done` accepts.
pub fn present(session: &MediaSession, done: impl FnMut(&FrameLease) -> bool) {
    present_until(session, "a frame", done);
}

/// Polls like a presenter until `done` accepts a frame, failing after 15 s
/// with `what` the frames never showed.
pub fn present_until(
    session: &MediaSession,
    what: &str,
    mut done: impl FnMut(&FrameLease) -> bool,
) {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < until,
            "timed out waiting for {what}; error: {:?}",
            session.error()
        );
        assert!(session.error().is_none(), "{:?}", session.error());
        if let Some(lease) = session.next_frame()
            && done(&lease)
        {
            return;
        }
        session.wait_activity(Duration::from_millis(3));
    }
}

/// Counters of every frame shown in the next `span` of wall time.
pub fn play_for(session: &MediaSession, span: Duration) -> Vec<u32> {
    let began = Instant::now();
    let mut seen = Vec::new();
    while began.elapsed() < span {
        assert!(session.error().is_none(), "{:?}", session.error());
        if let Some(lease) = session.next_frame() {
            seen.push(counter(&lease));
        }
        session.wait_activity(Duration::from_millis(3));
    }
    seen
}

/// Spectral energy of the left channel of `pcm` at `hz`, by Goertzel.
fn energy_at(pcm: &[u8], hz: f64) -> f64 {
    let samples: Vec<f64> = pcm
        .as_chunks::<4>()
        .0
        .iter()
        .map(|frame| f64::from(i16::from_le_bytes([frame[0], frame[1]])) / 32768.0)
        .collect();
    let rate = f64::from(AUDIO.sample_rate);
    let coefficient = 2.0 * (std::f64::consts::TAU * hz / rate).cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    for sample in &samples {
        let s0 = sample + coefficient * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - coefficient * s1 * s2) / (samples.len().max(1) as f64)
}

/// Whether the tone in `pcm` is `hz` rather than the other fixture tone.
pub fn plays_tone(pcm: &[u8], hz: f64) -> bool {
    let other = if hz < 600.0 { hz * 2.0 } else { hz / 2.0 };
    energy_at(pcm, hz) > 10.0 * energy_at(pcm, other)
}

fn track_of(session: &MediaSession, kind: TrackKind, nth: usize) -> u32 {
    session
        .info()
        .tracks
        .iter()
        .filter(|track| track.kind == kind)
        .nth(nth)
        .unwrap_or_else(|| panic!("no {kind:?} track number {nth}: {:?}", session.info()))
        .id
}

/// Whether `tag` names the language, as ISO 639-2 or ISO 639-1: the track
/// table promises "BCP 47 or ISO 639", and libraries differ in which form
/// they read out of a container.
fn is_language(tag: Option<&str>, iso_639_2: &str, iso_639_1: &str) -> bool {
    tag.is_some_and(|tag| {
        tag.eq_ignore_ascii_case(iso_639_2) || tag.eq_ignore_ascii_case(iso_639_1)
    })
}

fn captured_len(captured: &Captured) -> usize {
    captured.lock().unwrap().len()
}

/// Whether the backend has a demuxer for `container` on this machine.
///
/// GStreamer's ASF demuxer lives in gst-plugins-ugly (patent and licence
/// review), which a base/good/libav install lacks; there a missing demuxer
/// must be reported as a typed, named dependency, not as a broken stream.
#[cfg(feature = "gstreamer")]
fn can_demux(under: Under, container: Container) -> bool {
    if under.kind != BackendKind::Gstreamer || !matches!(container, Container::Asf | Container::Wmv)
    {
        return true;
    }
    gstreamer::init().expect("GStreamer starts");
    gstreamer::ElementFactory::find("asfdemux").is_some()
}

#[cfg(not(feature = "gstreamer"))]
fn can_demux(_under: Under, _container: Container) -> bool {
    true
}

pub fn opens_every_container_family(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    for container in Container::ALL {
        let path = clip(dir.path(), container, |clip| {
            clip.width = 320;
            clip.height = 180;
            clip.seconds = 2;
        });
        if !can_demux(under, container) {
            let source = StreamSource::from_path(&path).unwrap();
            match under.start(&source, 320, 180, true) {
                Err(StreamError::Worker(lt_format_api::ProviderError::DependencyMissing(
                    named,
                ))) => assert!(named.to_ascii_lowercase().contains("asf"), "{named}"),
                Err(other) => panic!("{container:?}: {other}"),
                Ok(_) => panic!("{container:?} opened without a demuxer"),
            }
            continue;
        }
        let (session, _) = under.start_file(&path, 320, 180, true);
        let info = session.info();
        let what = format!("{container:?}: {info:?}");
        assert_eq!((info.width, info.height), (320, 180), "{what}");
        assert!((29_000..=31_000).contains(&info.frame_rate_milli), "{what}");
        let duration = info.duration_us.unwrap_or_else(|| panic!("{what}"));
        assert!((1_800_000..=2_400_000).contains(&duration), "{what}");
        assert_eq!(
            info.tracks
                .iter()
                .filter(|track| track.kind == TrackKind::Video)
                .count(),
            1,
            "{what}"
        );
        assert_eq!(
            info.tracks
                .iter()
                .filter(|track| track.kind == TrackKind::Audio)
                .count(),
            1,
            "{what}"
        );
        assert!(info.seekable, "{what}");
        assert!(!info.container.is_empty(), "{what}");
    }
}

pub fn plays_frames_in_order_with_audio(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 6);
    let (session, captured) = under.start_file(&path, 640, 360, true);
    session.play().unwrap();
    let seen = play_for(&session, Duration::from_millis(2500));
    assert!(
        seen.windows(2).all(|pair| pair[0] < pair[1]),
        "frames out of order: {seen:?}"
    );
    assert!((50..=90).contains(&seen.len()), "{} frames", seen.len());
    let clock = session.clock_us();
    assert!((1_800_000..=2_700_000).contains(&clock), "clock {clock}");
    let (scheduler, _) = session.stats();
    assert!(scheduler.due_drop_ratio() < 0.1, "{scheduler:?}");
    if under.master == ClockMaster::Host {
        let pcm = captured.lock().unwrap().clone();
        // 2.5 s played less the sink's buffer and start-up.
        assert!(pcm.len() >= 48_000 * 4, "{} PCM bytes", pcm.len());
        assert!(plays_tone(&pcm[48_000..], 440.0), "wrong tone");
    }
}

pub fn exact_seeks_land_on_the_target_frame(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| clip.seconds = 20);
    let (session, _) = under.start_file(&path, 640, 360, true);
    session.play().unwrap();
    present(&session, |lease| counter(lease) >= 2);
    // Paused, the clock holds at the target, so the first picture is the one
    // that covers it however late the presenter polls. A presenter that
    // stalls while playing may legitimately drop a due frame for a newer one,
    // which is what the seek storm below covers instead.
    session.pause().unwrap();
    for (target_s, expected) in [(10, 300), (2, 60), (17, 510), (0, 0)] {
        let generation = session
            .seek(i64::from(target_s) * 1_000_000, SeekMode::Exact)
            .unwrap();
        let mut first = None;
        present(&session, |lease| {
            assert_eq!(lease.generation(), generation);
            first = Some(counter(lease));
            true
        });
        assert_eq!(first, Some(expected), "seek to {target_s} s");
    }
    let (_, seeks) = session.take_records();
    assert_eq!(seeks.len(), 4);
}

pub fn a_seek_storm_never_shows_a_superseded_frame(under: Under) {
    const SEEKS: usize = 45;
    const SEEK_INTERVAL_US: u64 = 28_000;
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 30);
    let (session, _) = under.start_file(&path, 640, 360, true);
    session.play().unwrap();
    present(&session, |_| true);
    let targets = [24, 5, 17, 2, 28, 11, 20, 7, 14];
    for round in 0..SEEKS - 1 {
        let seconds = i64::from(targets[round % targets.len()]);
        let generation = session.seek(seconds * 1_000_000, SeekMode::Exact).unwrap();
        let wanted = seconds * 30;
        // Keep issuing seeks faster than the 30 fps frame interval. Worker
        // activity or a due picture can wake the presenter between seeks.
        let next_seek = session.mono_us() + SEEK_INTERVAL_US;
        while session.mono_us() < next_seek {
            if let Some(lease) = session.next_frame() {
                assert_eq!(lease.generation(), generation, "round {round}");
                let index = i64::from(counter(&lease));
                assert!(
                    (wanted..wanted + 120).contains(&index),
                    "round {round}: {index}"
                );
            }
            let remaining = Duration::from_micros(next_seek.saturating_sub(session.mono_us()));
            let wait = session
                .until_next_frame()
                .map_or(remaining, |due| due.min(remaining));
            if !wait.is_zero() {
                session.wait_activity(wait);
            }
        }
    }
    session.pause().unwrap();
    let last_seconds = u32::try_from(targets[(SEEKS - 1) % targets.len()]).unwrap();
    let target_us = i64::from(last_seconds) * 1_000_000;
    let generation = session.seek(target_us, SeekMode::Exact).unwrap();
    present(&session, |lease| {
        assert_eq!(lease.generation(), generation);
        assert_eq!(counter(lease), last_seconds * 30);
        true
    });

    session.play().unwrap();
    let deadline = session.mono_us() + 3_000_000;
    while session.clock_us() <= target_us + 200_000 {
        assert!(
            session.mono_us() < deadline,
            "the clock stopped after the storm"
        );
        assert!(session.error().is_none(), "{:?}", session.error());
        drop(session.next_frame());
        session.wait_activity(Duration::from_millis(5));
    }
    assert_eq!(session.stats().1.seeks, SEEKS as u64);
}

pub fn audio_tracks_switch(under: Under) {
    const PCM_SECOND: usize = 48_000 * 4;
    let dir = tempfile::tempdir().unwrap();
    // Long enough to outlast a stall at every step.
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 30;
        clip.audio_tracks = 2;
    });
    let (session, captured) = under.start_file(&path, 640, 360, true);
    let audio: Vec<_> = session
        .info()
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .collect();
    assert_eq!(audio.len(), 2, "{:?}", session.info());
    assert!(
        is_language(audio[0].language.as_deref(), "eng", "en"),
        "{:?}",
        audio[0]
    );
    assert!(
        is_language(audio[1].language.as_deref(), "jpn", "ja"),
        "{:?}",
        audio[1]
    );
    // Each step waits on what the stream shows, not on wall time, so a busy
    // machine only slows the test, up to 15 s a step.
    session.play().unwrap();
    present_until(&session, "1.5 s of pictures", |lease| counter(lease) >= 45);
    if under.master == ClockMaster::Host {
        let pcm = captured.lock().unwrap().clone();
        assert!(
            plays_tone(&pcm[pcm.len() / 3..], 440.0),
            "first track is not 440 Hz"
        );
    }
    let before = captured_len(&captured);
    let generation = session
        .select_track(
            TrackKind::Audio,
            Some(track_of(&session, TrackKind::Audio, 1)),
        )
        .unwrap();
    let mut first = None;
    present_until(&session, "1.5 s of video after the track change", |lease| {
        let shown = counter(lease);
        shown >= *first.get_or_insert(shown) + 45
    });
    if under.master == ClockMaster::Host {
        // The first half second may still be the old track's.
        present_until(&session, "2 s of audio after the track change", |_| {
            captured_len(&captured) >= before + 2 * PCM_SECOND
        });
    }
    assert!(session.error().is_none(), "{:?}", session.error());
    assert!(generation >= 1);
    if under.master == ClockMaster::Host {
        let pcm = captured.lock().unwrap().clone();
        let after = &pcm[before + PCM_SECOND / 2..];
        assert!(plays_tone(after, 880.0), "second track is not 880 Hz");
    }
    // Turning audio off keeps the picture going.
    session.select_track(TrackKind::Audio, None).unwrap();
    let mut first = None;
    present_until(
        &session,
        "pictures to keep coming with audio off",
        |lease| {
            let shown = counter(lease);
            shown >= *first.get_or_insert(shown) + 10
        },
    );
}

pub fn subtitle_cues_follow_the_clock(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    for container in [Container::Mkv, Container::Mp4] {
        let path = clip(dir.path(), container, |clip| {
            clip.seconds = 8;
            clip.subtitles = true;
        });
        let (session, _) = under.start_file(&path, 640, 360, true);
        let subtitle = track_of(&session, TrackKind::Subtitle, 0);
        session
            .select_track(TrackKind::Subtitle, Some(subtitle))
            .unwrap();
        session.play().unwrap();
        let mut texts = Vec::new();
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(3500) {
            let _ = session.next_frame();
            if let Some(text) = session.subtitle() {
                let second = session.clock_us() / 1_000_000;
                texts.push((second, text));
            }
            session.wait_activity(Duration::from_millis(5));
        }
        assert!(texts.len() >= 3, "{container:?}: {texts:?}");
        for (second, text) in &texts {
            let wanted = Clip::cue_text(u32::try_from(*second).unwrap());
            assert_eq!(text, &wanted, "{container:?}: cue at clock second {second}");
        }
    }
}

pub fn a_stored_archive_member_plays_in_place(under: Under) {
    use lt_provider_zip::builder::Storage;
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 4);
    let bytes = std::fs::read(&path).unwrap();
    for storage in [Storage::Stored, Storage::Deflated] {
        let zip = media_fixtures::archive::write_zip(
            dir.path(),
            &format!("book-{storage:?}.zip"),
            &[
                ("001.txt", b"a page", Storage::Stored),
                ("clips/intro.mp4", &bytes, storage),
            ],
        )
        .unwrap();
        let source = media_fixtures::archive::member_source(&zip, "clips/intro.mp4").unwrap();
        let (session, _) = under.start(&source, 640, 360, true).unwrap();
        session.play().unwrap();
        let mut previous = None;
        present(&session, |lease| {
            let frame = counter(lease);
            assert!(previous.is_none_or(|last| last < frame), "{storage:?}");
            previous = Some(frame);
            frame >= 20
        });
        session.pause().unwrap();
        let generation = session.seek(2_000_000, SeekMode::Exact).unwrap();
        let mut first = None;
        present(&session, |lease| {
            assert_eq!(lease.generation(), generation, "{storage:?}");
            first = Some(counter(lease));
            true
        });
        let log = session.close();
        assert_eq!(first, Some(60), "{storage:?}\n{log}");
    }
}

/// Seeking an archive member immediately after open, before playback has
/// started or initial preroll has finished, must land on the exact target
/// picture rather than presenting a pre-seek frame under the new generation.
pub fn an_exact_seek_before_playback_lands_on_the_target_frame(under: Under) {
    use lt_provider_zip::builder::Storage;
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 4);
    let bytes = std::fs::read(&path).unwrap();
    let zip = media_fixtures::archive::write_zip(
        dir.path(),
        "immediate-seek.zip",
        &[
            ("001.txt", b"a page", Storage::Stored),
            ("clips/intro.mp4", &bytes, Storage::Stored),
        ],
    )
    .unwrap();
    let source = media_fixtures::archive::member_source(&zip, "clips/intro.mp4").unwrap();
    let (session, _) = under.start(&source, 640, 360, true).unwrap();
    let generation = session.seek(2_000_000, SeekMode::Exact).unwrap();
    let mut first = None;
    present(&session, |lease| {
        assert_eq!(lease.generation(), generation);
        first = Some(counter(lease));
        true
    });
    let log = session.close();
    assert_eq!(first, Some(60), "{log}");
}

pub fn unreadable_sources_fail_with_typed_errors(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let garbage = dir.path().join("noise.mp4");
    std::fs::write(
        &garbage,
        (0..4096_u32)
            .map(|n| (n * 7 % 251) as u8)
            .collect::<Vec<u8>>(),
    )
    .unwrap();
    let empty = dir.path().join("empty.mkv");
    std::fs::write(&empty, b"").unwrap();
    let good = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 2);
    let cut = dir.path().join("cut.mp4");
    std::fs::write(&cut, &std::fs::read(&good).unwrap()[..2000]).unwrap();
    for path in [garbage, empty, cut] {
        let source = StreamSource::from_path(&path).unwrap();
        match under.start(&source, 640, 360, true) {
            Ok(_) => panic!("{} opened", path.display()),
            Err(StreamError::Worker(error)) => {
                use lt_format_api::ProviderError::{Corrupt, Truncated, Unsupported};
                assert!(
                    matches!(error, Unsupported | Corrupt(_) | Truncated),
                    "{}: {error:?}",
                    path.display()
                );
            }
            Err(other) => panic!("{}: {other}", path.display()),
        }
    }
}

pub fn pictures_are_scaled_down_into_the_bound_box(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| {
        clip.width = 1280;
        clip.height = 720;
        clip.seconds = 3;
    });
    for (box_w, box_h, wanted) in [
        (640, 640, (640, 360)),
        (320, 180, (320, 180)),
        (1920, 1080, (1280, 720)),
    ] {
        let (session, _) = under.start_file(&path, box_w, box_h, false);
        session.play().unwrap();
        present(&session, |lease| {
            let got = (lease.width(), lease.height());
            // Up to a pixel of rounding either way, aspect kept, never larger
            // than the box, and never enlarged past the source.
            assert!(
                got.0.abs_diff(wanted.0) <= 1 && got.1.abs_diff(wanted.1) <= 1,
                "box {box_w}x{box_h}: got {got:?}, wanted {wanted:?}"
            );
            assert!(got.0 <= box_w && got.1 <= box_h);
            assert!(counter(lease) < 100_000, "the counter survives scaling");
            true
        });
    }
}

pub fn a_short_clip_plays_to_its_end_and_a_muted_one_plays_too(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 2);
    for audio in [true, false] {
        let (session, _) = under.start_file(&path, 640, 360, audio);
        session.play().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let mut last = 0;
        while !session.ended() {
            assert!(
                Instant::now() < until,
                "audio {audio}: never ended; last {last}"
            );
            assert!(session.error().is_none(), "{:?}", session.error());
            if let Some(lease) = session.next_frame() {
                last = counter(&lease);
            }
            session.wait_activity(Duration::from_millis(3));
        }
        assert!(
            (57..=59).contains(&last),
            "audio {audio}: last frame {last}"
        );
    }
}

/// A seek into the part of the clip after its audio ended must not leave the
/// host waiting for sound: the container has video packets only from there,
/// and with more of them than a demuxer queue holds the end of the file, where
/// a backend might otherwise notice the audio's end, is never reached while
/// the video waits for the clock.
pub fn a_seek_past_the_end_of_the_audio_keeps_the_clock_running(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("short-audio.mp4");
    let filters = pattern::lavfi_filters(640, 360, 30);
    let status = std::process::Command::new("ffmpeg")
        .env_remove("LD_LIBRARY_PATH")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=60",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=4"])
        .args(["-vf", &filters, "-c:v", "libx264", "-preset", "veryfast"])
        .args(["-pix_fmt", "yuv420p", "-g", "30", "-c:a", "aac"])
        .arg(&path)
        .status()
        .expect("ffmpeg must be installed to run the media suite");
    assert!(status.success());
    let (session, _) = under.start_file(&path, 640, 360, true);
    session.play().unwrap();
    present(&session, |_| true);
    session.seek(10_000_000, SeekMode::Exact).unwrap();
    present(&session, |lease| counter(lease) >= 300);
    let before = session.clock_us();
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        session.clock_us() > before + 200_000,
        "the clock stood still at {before} us after a seek past the audio"
    );
}

pub fn pausing_stops_the_pictures_and_resuming_continues(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 10);
    let (session, captured) = under.start_file(&path, 640, 360, true);
    session.play().unwrap();
    let seen = play_for(&session, Duration::from_millis(700));
    assert!(!seen.is_empty());
    session.pause().unwrap();
    // Frames already due may still come out; then nothing for a while.
    let _ = play_for(&session, Duration::from_millis(150));
    let held = session.clock_us();
    assert!(play_for(&session, Duration::from_millis(500)).is_empty());
    let drift = (session.clock_us() - held).abs();
    assert!(drift < 100_000, "the clock moved {drift} us while paused");
    if under.master == ClockMaster::Host {
        // The sink keeps its buffered tail, then nothing more is written: the
        // pump stops feeding it, so sound ends within the device's buffer.
        let settled = captured_len(&captured);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            captured_len(&captured),
            settled,
            "audio kept flowing to the sink while paused"
        );
    }
    session.play().unwrap();
    let more = play_for(&session, Duration::from_millis(700));
    assert!(!more.is_empty());
    assert!(
        more[0] > *seen.last().unwrap() - 6,
        "resumed far back: {more:?}"
    );
}

pub fn workers_exit_when_their_session_closes(under: Under) {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 2);
    for _ in 0..4 {
        let (session, _) = under.start_file(&path, 640, 360, true);
        session.play().unwrap();
        let pid = session.worker_id().unwrap();
        let _ = session.close();
        let alive = std::path::Path::new(&format!("/proc/{pid}")).exists();
        assert!(!alive, "worker {pid} outlived its session");
    }
}

/// Expands to the whole suite for one backend as `#[test]` functions.
#[macro_export]
macro_rules! backend_suite {
    ($under:expr) => {
        backend_suite!(@one $under, opens_every_container_family);
        backend_suite!(@one $under, plays_frames_in_order_with_audio);
        backend_suite!(@one $under, exact_seeks_land_on_the_target_frame);
        backend_suite!(@one $under, a_seek_storm_never_shows_a_superseded_frame);
        backend_suite!(@one $under, audio_tracks_switch);
        backend_suite!(@one $under, subtitle_cues_follow_the_clock);
        backend_suite!(@one $under, a_stored_archive_member_plays_in_place);
        backend_suite!(@one $under, an_exact_seek_before_playback_lands_on_the_target_frame);
        backend_suite!(@one $under, unreadable_sources_fail_with_typed_errors);
        backend_suite!(@one $under, pictures_are_scaled_down_into_the_bound_box);
        backend_suite!(@one $under, a_short_clip_plays_to_its_end_and_a_muted_one_plays_too);
        backend_suite!(@one $under, a_seek_past_the_end_of_the_audio_keeps_the_clock_running);
        backend_suite!(@one $under, pausing_stops_the_pictures_and_resuming_continues);
        backend_suite!(@one $under, workers_exit_when_their_session_closes);
    };
    (@one $under:expr, $name:ident) => {
        #[test]
        fn $name() {
            common::$name($under);
        }
    };
}

// The suite's own pieces are checked here so a broken helper cannot pass a
// broken backend.
#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Test tones are small.
    fn tone(hz: f64, seconds: f64) -> Vec<u8> {
        let frames = (seconds * 48_000.0) as usize;
        (0..frames)
            .flat_map(|n| {
                let value = (std::f64::consts::TAU * hz * n as f64 / 48_000.0).sin() * 0.3;
                let sample = ((value * 32767.0) as i16).to_le_bytes();
                [sample[0], sample[1], sample[0], sample[1]]
            })
            .collect()
    }

    #[test]
    fn the_tone_detector_tells_the_two_fixture_tones_apart() {
        assert!(plays_tone(&tone(440.0, 0.5), 440.0));
        assert!(!plays_tone(&tone(880.0, 0.5), 440.0));
        assert!(plays_tone(&tone(880.0, 0.5), 880.0));
        assert!(!plays_tone(&[0; 4096], 440.0));
    }
}
