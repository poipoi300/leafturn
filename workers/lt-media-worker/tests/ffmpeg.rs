//! What only the FFmpeg backend does: keyframe seeks, the frame-rate cap,
//! audio-only and alpha sources, rate conversion, damaged data and restarts
//! after the end.
#![cfg(all(target_os = "linux", feature = "ffmpeg"))]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{AUDIO, Under, clip, counter, ffmpeg, play_for, plays_tone, present};
use lt_format_api::ProviderError;
use lt_format_api::stream::{BackendKind, ClockMaster, SeekMode, StreamCaps, pattern};
use lt_format_host::stream::{MediaSession, StreamSource};
use media_fixtures::Container;

const UNDER: Under = Under {
    kind: BackendKind::Ffmpeg,
    master: ClockMaster::Host,
};

/// A picture-only clip whose keyframes are exactly `gop` frames apart: the
/// fixture clips let the encoder add one at every flash.
fn sparse_keyframes(dir: &Path, seconds: u32, gop: u32) -> PathBuf {
    let filters = pattern::lavfi_filters(640, 360, 30);
    ffmpeg(
        dir,
        "sparse.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=640x360:rate=30:duration={seconds}"),
            "-vf",
            &filters,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-bf",
            "0",
            "-x264-params",
            &format!("keyint={gop}:min-keyint={gop}:scenecut=0"),
        ],
    )
}

fn wait_for_error(session: &MediaSession) -> ProviderError {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(error) = session.error() {
            return error;
        }
        assert!(Instant::now() < until, "the stream never failed");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn keyframe_seeks_start_at_the_keyframe_before_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let path = sparse_keyframes(dir.path(), 20, 60);
    let (session, _) = UNDER.start_file(&path, 640, 360, false);
    session.play().unwrap();
    present(&session, |_| true);
    session.pause().unwrap();
    session.seek(7_000_000, SeekMode::Keyframe).unwrap();
    let mut first = None;
    present(&session, |lease| {
        first = Some(counter(lease));
        true
    });
    // Keyframes are every 2 s, so the one at or before 7 s is frame 180.
    assert_eq!(first, Some(180));
    assert_eq!(session.clock_us(), 6_000_000);
}

#[test]
fn exact_seeks_decode_forward_from_a_distant_keyframe() {
    let dir = tempfile::tempdir().unwrap();
    let path = sparse_keyframes(dir.path(), 20, 250);
    let (session, _) = UNDER.start_file(&path, 640, 360, false);
    // Keep the target due even if the presenter is scheduled late.
    session.seek(17_300_000, SeekMode::Exact).unwrap();
    let mut first = None;
    present(&session, |lease| {
        first = Some(counter(lease));
        true
    });
    assert_eq!(first, Some(519));
    // The keyframe at frame 500 is 19 pictures before the target.
    let worker = session.worker_stats(Duration::from_secs(2)).unwrap();
    assert!(
        worker.skipped >= 19,
        "the frames before the target were discarded: {worker:?}"
    );
}

#[test]
fn the_frame_rate_cap_thins_a_faster_clip() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| {
        clip.fps = 60;
        clip.seconds = 4;
        clip.gop = 60;
    });
    let caps = StreamCaps {
        max_fps: 30,
        ..UNDER.caps(640, 360, false)
    };
    let source = StreamSource::from_path(&path).unwrap();
    let session = MediaSession::start(&UNDER.spec(), &source, caps, None).unwrap();
    session.play().unwrap();
    let mut seen = Vec::new();
    present(&session, |lease| {
        let frame = counter(lease);
        seen.push(frame);
        frame >= 60
    });
    assert!(
        seen.iter().all(|frame| frame.is_multiple_of(2))
            && seen.windows(2).all(|pair| pair[0] < pair[1]),
        "every second frame: {seen:?}"
    );
    // The decoder emits every second picture. A late presenter can skip
    // some of those pictures, which are still counted by the scheduler.
    let last = seen.last().unwrap();
    let (scheduler, _) = session.stats();
    assert_eq!(
        scheduler.presented + scheduler.late_dropped,
        u64::from(last / 2 + 1),
        "{seen:?}, {scheduler:?}"
    );
}

#[test]
fn unsupported_requests_end_the_stream_with_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| clip.seconds = 4);
    let (session, _) = UNDER.start_file(&path, 640, 360, true);
    session
        .select_track(lt_format_api::stream::TrackKind::Audio, Some(77))
        .unwrap();
    assert_eq!(wait_for_error(&session), ProviderError::Unsupported);

    // The video track cannot be switched off or swapped.
    let (session, _) = UNDER.start_file(&path, 640, 360, true);
    session
        .select_track(lt_format_api::stream::TrackKind::Video, None)
        .unwrap();
    assert_eq!(wait_for_error(&session), ProviderError::Unsupported);
}

#[test]
fn selecting_the_video_track_it_already_plays_restarts_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| clip.seconds = 6);
    let (session, _) = UNDER.start_file(&path, 640, 360, true);
    let video = session
        .info()
        .tracks
        .iter()
        .find(|track| track.kind == lt_format_api::stream::TrackKind::Video)
        .unwrap()
        .id;
    session.play().unwrap();
    play_for(&session, Duration::from_millis(300));
    session
        .select_track(lt_format_api::stream::TrackKind::Video, Some(video))
        .unwrap();
    assert!(!play_for(&session, Duration::from_millis(500)).is_empty());
    assert!(session.error().is_none(), "{:?}", session.error());
}

#[test]
fn an_audio_only_source_at_another_rate_and_layout_plays_converted() {
    let dir = tempfile::tempdir().unwrap();
    let path = ffmpeg(
        dir.path(),
        "tone.mka",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2",
            "-ac",
            "1",
            "-c:a",
            "flac",
        ],
    );
    let (session, captured) = UNDER.start_file(&path, 640, 360, true);
    assert_eq!((session.info().width, session.info().height), (0, 0));
    assert_eq!(session.info().frame_rate_milli, 0);
    session.play().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !session.ended() {
        assert!(Instant::now() < until, "the audio never ended");
        assert!(session.error().is_none(), "{:?}", session.error());
        session.wait_activity(Duration::from_millis(5));
    }
    // The host's pump may still be playing out the ring.
    let until = Instant::now() + Duration::from_secs(5);
    while captured.lock().unwrap().len() / 4 < 95_000 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    let pcm = captured.lock().unwrap().clone();
    // Two seconds at 48 kHz stereo s16, give or take the resampler's edges.
    let frames = pcm.len() / 4;
    assert!(
        (95_000..=97_000).contains(&frames),
        "{frames} sample frames"
    );
    assert!(plays_tone(&pcm[4_000..], 440.0));
    assert_eq!(AUDIO.channels, 2);
}

/// Generated lavfi geometry and a sine wave, licensed MIT OR Apache-2.0.
#[test]
fn video_crosses_gaps_and_resumes_pcm_when_audio_duration_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    // More than VIDEO_BOUNDS packets follow the seek: a frozen clock fills
    // the video queue and prevents the demuxer from reaching EOF.
    let path = ffmpeg(
        dir.path(),
        "short-audio.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=300:duration=9",
            "-itsoffset",
            "3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-c:v",
            "mpeg4",
            "-g",
            "30",
            "-c:a",
            "pcm_s16le",
        ],
    );
    let probe = Command::new("ffprobe")
        .env_remove("LD_LIBRARY_PATH")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=duration",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    assert_eq!(String::from_utf8(probe.stdout).unwrap().trim(), "N/A");

    let (session, captured) = UNDER.start_file(&path, 160, 96, true);
    let generation = session.seek(5_000_000, SeekMode::Exact).unwrap();
    session.play().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(frame) = session.next_frame() {
            assert_eq!(frame.generation(), generation);
            if frame.pts_us() >= 5_200_000 {
                break;
            }
        }
        assert!(session.error().is_none(), "{:?}", session.error());
        assert!(
            Instant::now() < deadline,
            "video stalled at {} us",
            session.clock_us()
        );
        session.wait_activity(Duration::from_millis(3));
    }
    assert!(captured.lock().unwrap().is_empty());
    // The same track has a gap at the start. Later PCM must still play in
    // this generation, even after backpressure let the video advance.
    session.seek(0, SeekMode::Exact).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while captured.lock().unwrap().len() < 48_000 {
        assert!(
            Instant::now() < deadline,
            "audio did not resume after seeking back"
        );
        drop(session.next_frame());
        session.wait_activity(Duration::from_millis(3));
    }
    assert!(plays_tone(&captured.lock().unwrap(), 440.0));
    session.seek(8_500_000, SeekMode::Exact).unwrap();
    play_to_the_end(&session);
}

#[test]
fn pictures_with_alpha_come_out_opaque() {
    let dir = tempfile::tempdir().unwrap();
    let path = ffmpeg(
        dir.path(),
        "alpha.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red@0.4:s=321x181:r=10:d=1,format=bgra",
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "bgra",
        ],
    );
    let (session, _) = UNDER.start_file(&path, 640, 360, false);
    session.play().unwrap();
    let mut checked = 0;
    present(&session, |lease| {
        assert_eq!((lease.width(), lease.height()), (321, 181));
        for row in lease.pixels().chunks(lease.stride()).take(181) {
            for pixel in row[..321 * 4].chunks(4) {
                assert_eq!(pixel[3], 255, "alpha must be forced opaque");
            }
        }
        checked += 1;
        true
    });
    assert_eq!(checked, 1);
}

#[test]
fn damaged_pictures_are_skipped_and_the_clip_still_ends() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| {
        clip.seconds = 4;
        clip.audio_tracks = 0;
    });
    let damaged = damage(&path, "damaged.mp4", 4000);
    let (session, _) = UNDER.start_file(&damaged, 640, 360, false);
    session.play().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !session.ended() {
        assert!(Instant::now() < until, "the damaged clip never ended");
        assert!(session.error().is_none(), "{:?}", session.error());
        let _ = session.next_frame();
        session.wait_activity(Duration::from_millis(5));
    }
    let worker = session.worker_stats(Duration::from_secs(2)).unwrap();
    assert!(worker.skipped > 0, "{worker:?}");
}

#[test]
fn a_clip_that_has_ended_plays_again_after_a_seek_to_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| clip.seconds = 1);
    let (session, _) = UNDER.start_file(&path, 640, 360, true);
    session.play().unwrap();
    play_to_the_end(&session);

    // Inspect the first picture with the playhead held on the seek target.
    session.pause().unwrap();
    let generation = session.seek(0, SeekMode::Exact).unwrap();
    assert!(!session.ended());
    present(&session, |lease| {
        assert_eq!(lease.generation(), generation);
        assert_eq!(counter(lease), 0);
        true
    });

    session.play().unwrap();
    present(&session, |lease| {
        assert_eq!(lease.generation(), generation);
        counter(lease) >= 15
    });
    play_to_the_end(&session);
}

#[test]
fn a_track_the_container_does_not_have_for_a_muted_stream_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 4;
        clip.audio_tracks = 2;
    });
    let (session, _) = UNDER.start_file(&path, 640, 360, false);
    let second = session
        .info()
        .tracks
        .iter()
        .filter(|track| track.kind == lt_format_api::stream::TrackKind::Audio)
        .nth(1)
        .unwrap()
        .id;
    session.play().unwrap();
    session
        .select_track(lt_format_api::stream::TrackKind::Audio, Some(second))
        .unwrap();
    assert!(!play_for(&session, Duration::from_millis(600)).is_empty());
    assert!(session.error().is_none(), "{:?}", session.error());
}

#[test]
fn turning_the_audio_track_off_keeps_the_picture_running_on_host_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 6);
    let (session, captured) = UNDER.start_file(&path, 640, 360, true);
    let audio = session
        .info()
        .tracks
        .iter()
        .find(|track| track.kind == lt_format_api::stream::TrackKind::Audio)
        .unwrap()
        .id;
    session.play().unwrap();
    play_for(&session, Duration::from_millis(500));
    session
        .select_track(lt_format_api::stream::TrackKind::Audio, None)
        .unwrap();
    let seen = play_for(&session, Duration::from_millis(1000));
    // Thirty frames a second for a second, give or take the restart.
    assert!(seen.len() >= 20, "{} frames: {seen:?}", seen.len());
    let before = captured.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(captured.lock().unwrap().len(), before, "audio kept coming");
    // And on again: the clock waits for the first chunk, then plays.
    session
        .select_track(lt_format_api::stream::TrackKind::Audio, Some(audio))
        .unwrap();
    assert!(play_for(&session, Duration::from_millis(1000)).len() >= 20);
    assert!(captured.lock().unwrap().len() > before);
}

/// A copy of `path` with `len` bytes in the middle replaced by noise.
fn damage(path: &Path, name: &str, len: usize) -> PathBuf {
    let mut bytes = std::fs::read(path).unwrap();
    let from = bytes.len() / 2;
    for (offset, byte) in bytes[from..from + len].iter_mut().enumerate() {
        *byte = u8::try_from(offset * 37 % 251).unwrap();
    }
    let damaged = path.with_file_name(name);
    std::fs::write(&damaged, bytes).unwrap();
    damaged
}

fn play_to_the_end(session: &MediaSession) {
    let until = Instant::now() + Duration::from_secs(10);
    while !session.ended() {
        assert!(Instant::now() < until, "the clip never ended");
        assert!(session.error().is_none(), "{:?}", session.error());
        let _ = session.next_frame();
        session.wait_activity(Duration::from_millis(5));
    }
}

#[test]
fn damaged_audio_is_skipped_and_the_clip_still_ends() {
    let dir = tempfile::tempdir().unwrap();
    let path = ffmpeg(
        dir.path(),
        "noise.mka",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=330:sample_rate=48000:duration=3",
            "-c:a",
            "flac",
        ],
    );
    let damaged = damage(&path, "damaged.mka", 3000);
    let (session, _captured) = UNDER.start_file(&damaged, 640, 360, true);
    session.play().unwrap();
    play_to_the_end(&session);
    let worker = session.worker_stats(Duration::from_secs(2)).unwrap();
    assert!(worker.skipped > 0, "{worker:?}");
}

#[test]
fn a_damaged_container_resynchronises_or_ends_with_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Avi, |clip| clip.seconds = 4);
    let damaged = damage(&path, "damaged.avi", 6000);
    let (session, _captured) = UNDER.start_file(&damaged, 640, 360, true);
    session.play().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !session.ended() && session.error().is_none() {
        assert!(Instant::now() < until, "neither ended nor failed");
        let _ = session.next_frame();
        session.wait_activity(Duration::from_millis(5));
    }
    if let Some(error) = session.error() {
        assert!(matches!(error, ProviderError::Corrupt(_)), "{error:?}");
    }
}

#[test]
fn subtitles_carry_on_after_a_seek_and_drop_cues_that_ended_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 10;
        clip.subtitles = true;
    });
    let (session, _) = UNDER.start_file(&path, 640, 360, true);
    let subtitle = session
        .info()
        .tracks
        .iter()
        .find(|track| track.kind == lt_format_api::stream::TrackKind::Subtitle)
        .unwrap()
        .id;
    session
        .select_track(lt_format_api::stream::TrackKind::Subtitle, Some(subtitle))
        .unwrap();
    session.play().unwrap();
    play_for(&session, Duration::from_millis(400));
    // The cue of second 5 runs from 5.1 s to 5.9 s; the seek lands inside it.
    session.seek(5_500_000, SeekMode::Exact).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let mut texts = Vec::new();
    while texts.len() < 3 && Instant::now() < until {
        let _ = session.next_frame();
        if let Some(text) = session.subtitle() {
            texts.push((session.clock_us() / 1_000_000, text));
        }
        session.wait_activity(Duration::from_millis(5));
    }
    assert!(!texts.is_empty(), "no cue after the seek");
    for (second, text) in texts {
        assert_eq!(
            text,
            media_fixtures::Clip::cue_text(u32::try_from(second).unwrap())
        );
        assert!(second >= 5, "a cue from before the seek: {text}");
    }
}

/// A hostile file can be a playlist: FFmpeg's concat and HLS demuxers open the
/// files it names, which would let an untrusted source read any file this
/// worker can reach. The source descriptor must be the only thing opened.
#[test]
fn a_playlist_cannot_make_the_worker_open_another_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 2);
    let target = target.display();
    let playlists = [
        (
            "list.ffconcat",
            format!("ffconcat version 1.0\nfile '{target}'\n"),
        ),
        (
            "list.m3u8",
            format!(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\nfile://{target}\n#EXT-X-ENDLIST\n"
            ),
        ),
    ];
    for (name, text) in playlists {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        let source = StreamSource::from_path(&path).unwrap();
        match UNDER.start(&source, 640, 360, true) {
            Ok(_) => panic!("{name} opened the file it names"),
            Err(error) => assert!(
                matches!(
                    error,
                    lt_format_host::stream::StreamError::Worker(
                        ProviderError::Unsupported
                            | ProviderError::Corrupt(_)
                            | ProviderError::Truncated
                    )
                ),
                "{name}: {error}"
            ),
        }
    }
}

/// Runs an in-process FFmpeg stream worker with `policy` on `path`, returning
/// the bound session, a handle to inspect the final [`lt_media_worker::HwStatus`]
/// and the worker thread join handle.
fn start_in_process_with_policy(
    path: &Path,
    policy: lt_media_worker::HwPolicy,
    width: u32,
    height: u32,
) -> (
    MediaSession,
    std::sync::Arc<std::sync::Mutex<Option<lt_media_worker::HwStatus>>>,
    std::thread::JoinHandle<()>,
) {
    start_in_process_inner(path, policy, width, height, false)
}

fn start_in_process_inner(
    path: &Path,
    policy: lt_media_worker::HwPolicy,
    width: u32,
    height: u32,
    confine_thread: bool,
) -> (
    MediaSession,
    std::sync::Arc<std::sync::Mutex<Option<lt_media_worker::HwStatus>>>,
    std::thread::JoinHandle<()>,
) {
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};

    use lt_format_host::stream::{PreparedStream, SystemClock};
    use lt_media_worker::ffmpeg::Ffmpeg;

    let observed = Arc::new(Mutex::new(None));
    let observed_worker = Arc::clone(&observed);
    let (ours, theirs) = UnixStream::pair().unwrap();

    struct InspectingFfmpeg {
        inner: Ffmpeg,
        observed: Arc<Mutex<Option<lt_media_worker::HwStatus>>>,
        confine_thread: bool,
    }

    impl lt_media_worker::Backend for InspectingFfmpeg {
        fn library(&self) -> String {
            self.inner.library()
        }

        fn open(
            &mut self,
            source: Arc<dyn lt_source::ByteSource>,
            name_hint: Option<&str>,
        ) -> Result<lt_format_api::stream::MediaInfo, ProviderError> {
            self.inner.open(source, name_hint)
        }

        fn bind(
            &mut self,
            caps: &StreamCaps,
            output: lt_media_worker::Output,
        ) -> Result<(), ProviderError> {
            if self.confine_thread {
                let confinement =
                    lt_codec_worker::confine_with(lt_codec_worker::Allowances { duplicate: true })
                        .report;
                assert!(confinement.no_new_privs && confinement.seccomp);
            }
            let bound = self.inner.bind(caps, output);
            *self.observed.lock().unwrap() = self.inner.hw_status();
            bound
        }

        fn play(&mut self) {
            self.inner.play();
        }

        fn pause(&mut self) {
            self.inner.pause();
        }

        fn seek(
            &mut self,
            generation: u32,
            pts_us: i64,
            mode: SeekMode,
        ) -> Result<(), ProviderError> {
            self.inner.seek(generation, pts_us, mode)
        }

        fn set_rate(&mut self, milli: u32) -> Result<(), ProviderError> {
            self.inner.set_rate(milli)
        }

        fn confinable(&self) -> bool {
            self.inner.confinable()
        }

        fn details(&self) -> Result<lt_format_api::stream::MediaDetails, ProviderError> {
            self.inner.details()
        }

        fn set_colour(
            &mut self,
            target: lt_format_api::stream::ColourTarget,
        ) -> Result<lt_format_api::stream::ColourOutput, ProviderError> {
            self.inner.set_colour(target)
        }

        fn select_track(
            &mut self,
            generation: u32,
            kind: lt_format_api::stream::TrackKind,
            id: Option<u32>,
            pts_us: i64,
        ) -> Result<(), ProviderError> {
            self.inner.select_track(generation, kind, id, pts_us)
        }
    }

    impl Drop for InspectingFfmpeg {
        fn drop(&mut self) {
            *self.observed.lock().unwrap() = self.inner.hw_status();
        }
    }

    let worker = std::thread::spawn(move || {
        let _ = lt_media_worker::serve(theirs, move |_| {
            Ok(Box::new(InspectingFfmpeg {
                inner: Ffmpeg::new(policy),
                observed: observed_worker,
                confine_thread,
            }))
        });
    });

    let source = StreamSource::from_path(path).unwrap();
    let prepared = PreparedStream::attach_with_clock(
        &UNDER.spec(),
        ours,
        &source,
        Arc::new(SystemClock::new()),
    )
    .unwrap();
    let session = prepared
        .bind(UNDER.caps(width, height, false), None)
        .unwrap();
    (session, observed, worker)
}

/// Captures the tightly packed BGRA rows and frame counter of a seek target.
fn capture_frame_at(
    path: &Path,
    policy: lt_media_worker::HwPolicy,
    target_us: i64,
) -> (u32, Vec<u8>, lt_media_worker::HwStatus) {
    let (session, observed, worker) = start_in_process_with_policy(path, policy, 640, 360);
    let generation = session.seek(target_us, SeekMode::Exact).unwrap();
    let mut result = None;
    present(&session, |lease| {
        assert_eq!(lease.generation(), generation);
        let idx = counter(lease);
        let row_bytes = lease.width() as usize * 4;
        let mut packed = Vec::with_capacity(row_bytes * lease.height() as usize);
        for row in lease
            .pixels()
            .chunks(lease.stride())
            .take(lease.height() as usize)
        {
            packed.extend_from_slice(&row[..row_bytes]);
        }
        result = Some((idx, packed));
        true
    });
    let _ = session.close();
    worker.join().unwrap();
    let status = observed
        .lock()
        .unwrap()
        .clone()
        .expect("video session records hardware status");
    let (idx, pixels) = result.unwrap();
    (idx, pixels, status)
}

/// Mean absolute per-channel difference across BGRA pixels.
fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(&lhs, &rhs)| u64::from(lhs.abs_diff(rhs)))
        .sum();
    sum as f64 / a.len() as f64
}

fn check_long_gop_seek(dir: &Path, policy: lt_media_worker::HwPolicy) {
    use lt_media_worker::{HwPolicy, HwStatus};

    // Seek beyond the 64-packet replay window to the final frame. No later
    // frame can change the observed decode status before the worker exits.
    let path = sparse_keyframes(dir, 4, 250);
    let seek_us = 3_966_667;
    let expected_status = if matches!(policy, HwPolicy::Vaapi { device: Some(_) }) {
        HwStatus::Vaapi
    } else {
        let (_, _, status) = capture_frame_at(&path, policy.clone(), 0);
        status
    };
    let (index, pixels, status) = capture_frame_at(&path, policy, seek_us);
    let (software_index, software_pixels, _) = capture_frame_at(&path, HwPolicy::Software, seek_us);
    assert_eq!(index, 119);
    assert_eq!(index, software_index);
    assert_eq!(
        status, expected_status,
        "decode path at the long GOP seek target"
    );
    let diff = mean_abs_diff(&pixels, &software_pixels);
    assert!(diff < 2.5, "seek target differed by {diff} from software");
}

#[test]
fn hw_policy_software_is_default_and_missing_vaapi_device_falls_back_identically() {
    use lt_media_worker::{HwFallback, HwPolicy, HwStatus};

    assert_eq!(HwPolicy::default(), HwPolicy::Software);
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| {
        clip.seconds = 3;
        clip.audio_tracks = 0;
    });

    let (sw_idx_0, sw_frame_0, sw_status) = capture_frame_at(&path, HwPolicy::Software, 0);
    assert_eq!(sw_status, HwStatus::Software);
    assert_eq!(sw_idx_0, 0);

    let (sw_idx_45, sw_frame_45, _) = capture_frame_at(&path, HwPolicy::Software, 1_500_000);
    assert_eq!(sw_idx_45, 45);

    let bad_vaapi = HwPolicy::Vaapi {
        device: Some("/nonexistent/renderD999".into()),
    };
    let (fb_idx_0, fb_frame_0, fb_status) = capture_frame_at(&path, bad_vaapi.clone(), 0);
    assert!(
        matches!(
            fb_status,
            HwStatus::SoftwareFallback(HwFallback::DeviceOpenFailed {
                device: Some(ref dev),
                ..
            }) if dev == "/nonexistent/renderD999"
        ),
        "{fb_status:?}"
    );
    assert_eq!(fb_idx_0, sw_idx_0);
    assert_eq!(
        fb_frame_0, sw_frame_0,
        "software fallback matches bit-for-bit"
    );

    let (fb_idx_45, fb_frame_45, _) = capture_frame_at(&path, bad_vaapi, 1_500_000);
    assert_eq!(fb_idx_45, sw_idx_45);
    assert_eq!(fb_frame_45, sw_frame_45);
}

#[test]
fn hw_policy_auto_and_vaapi_decode_or_fall_back_cleanly_matching_software_frames() {
    use lt_media_worker::{HwFallback, HwPolicy, HwStatus};

    let dir = tempfile::tempdir().unwrap();
    if let Some(device) = std::env::var_os("LEAFTURN_TEST_VAAPI_DEVICE") {
        let device = device.into_string().expect("DRM render node must be UTF-8");
        check_long_gop_seek(
            dir.path(),
            HwPolicy::Vaapi {
                device: Some(device),
            },
        );
        return;
    }
    let h264_clip = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 4;
        clip.audio_tracks = 0;
    });

    let (_, sw_0, _) = capture_frame_at(&h264_clip, HwPolicy::Software, 0);
    let (_, sw_60, _) = capture_frame_at(&h264_clip, HwPolicy::Software, 2_000_000);

    for policy in [HwPolicy::Auto, HwPolicy::Vaapi { device: None }] {
        let (idx_0, frame_0, status_0) = capture_frame_at(&h264_clip, policy.clone(), 0);
        assert_eq!(idx_0, 0, "{policy:?} ({status_0:?})");
        match &status_0 {
            HwStatus::Vaapi => {
                // NV12 -> BGRA vs YUV420P -> BGRA agrees within swscale chroma rounding.
                let diff = mean_abs_diff(&frame_0, &sw_0);
                assert!(diff < 2.5, "VA-API differed by {diff} from software");
            }
            HwStatus::SoftwareFallback(_) => {
                assert_eq!(frame_0, sw_0, "CPU fallback matches software bit-for-bit");
            }
            HwStatus::Software => panic!("unexpected Software status for {policy:?}"),
        }

        let (idx_60, frame_60, status_60) = capture_frame_at(&h264_clip, policy.clone(), 2_000_000);
        assert_eq!(idx_60, 60, "{policy:?} ({status_60:?})");
        assert!(mean_abs_diff(&frame_60, &sw_60) < 2.5);
        assert_eq!(status_60, status_0);

        // Also play continuously to EOF under `policy` to exercise multiple packets
        // and clean teardown with zero leaked surfaces or descriptors.
        let (session, observed, worker) =
            start_in_process_with_policy(&h264_clip, policy, 640, 360);
        session.play().unwrap();
        play_to_the_end(&session);
        let _ = session.close();
        worker.join().unwrap();
        assert!(observed.lock().unwrap().is_some());
    }

    check_long_gop_seek(dir.path(), HwPolicy::Auto);

    // `HwPolicy::Auto` on a software-only codec (`ffv1`) deterministically
    // falls back to software on every machine, even when VA-API hardware is present.
    let ffv1_clip = ffmpeg(
        dir.path(),
        "ffv1.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=1",
            "-vf",
            &pattern::lavfi_filters(640, 360, 30),
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "yuv420p",
        ],
    );
    let (sw_ffv1_idx, sw_ffv1_pixels, _) = capture_frame_at(&ffv1_clip, HwPolicy::Software, 0);
    let (auto_ffv1_idx, auto_ffv1_pixels, auto_ffv1_status) =
        capture_frame_at(&ffv1_clip, HwPolicy::Auto, 0);
    assert!(
        matches!(
            auto_ffv1_status,
            HwStatus::SoftwareFallback(HwFallback::UnsupportedCodec { ref codec })
                if codec == "ffv1"
        ),
        "{auto_ffv1_status:?}"
    );
    assert_eq!(auto_ffv1_idx, sw_ffv1_idx);
    assert_eq!(auto_ffv1_pixels, sw_ffv1_pixels);

    // Inside Landlock + seccomp confinement, `HwPolicy::Auto` cannot open DRM
    // render nodes and must fall back cleanly to software without crashing or stalling.
    let (confined_session, confined_observed, confined_worker) =
        start_in_process_inner(&h264_clip, HwPolicy::Auto, 640, 360, true);
    let generation = confined_session.seek(0, SeekMode::Exact).unwrap();
    let mut confined_pixels = None;
    present(&confined_session, |lease| {
        assert_eq!(lease.generation(), generation);
        assert_eq!(counter(lease), 0);
        let row_bytes = lease.width() as usize * 4;
        let mut packed = Vec::with_capacity(row_bytes * lease.height() as usize);
        for row in lease
            .pixels()
            .chunks(lease.stride())
            .take(lease.height() as usize)
        {
            packed.extend_from_slice(&row[..row_bytes]);
        }
        confined_pixels = Some(packed);
        true
    });
    let _ = confined_session.close();
    confined_worker.join().unwrap();
    let confined_status = confined_observed.lock().unwrap().clone().unwrap();
    assert_eq!(
        confined_status,
        HwStatus::SoftwareFallback(HwFallback::DeviceOpenFailed {
            device: None,
            detail: match &confined_status {
                HwStatus::SoftwareFallback(HwFallback::DeviceOpenFailed { detail, .. }) =>
                    detail.clone(),
                _ => String::new(),
            },
        })
    );
    assert_eq!(confined_pixels.unwrap(), sw_0);
}

#[test]
fn vaapi_and_software_preserve_two_pixel_left_crop_and_open_av1_hardware_decoder() {
    use lt_media_worker::{HwFallback, HwPolicy, HwStatus};

    let dir = tempfile::tempdir().unwrap();

    // 1. 128x96 H.264 clip with a 2-pixel SPS left crop (`126x96` visible),
    // left 2 columns pure red and visible 126 columns pure green.
    let cropped_h264 = ffmpeg(
        dir.path(),
        "crop-left-2.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=128x96:r=30:d=0.5,drawbox=x=0:y=0:w=2:h=96:color=red:t=fill",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-bsf:v",
            "h264_metadata=crop_left=2",
        ],
    );
    let check_cropped = |policy: HwPolicy| -> (u32, u32, Vec<u8>, HwStatus) {
        let (session, observed, worker) =
            start_in_process_with_policy(&cropped_h264, policy, 1920, 1080);
        let generation = session.seek(0, SeekMode::Exact).unwrap();
        let mut got = None;
        present(&session, |lease| {
            assert_eq!(lease.generation(), generation);
            let w = lease.width();
            let h = lease.height();
            let row_bytes = w as usize * 4;
            let mut packed = Vec::with_capacity(row_bytes * h as usize);
            for row in lease.pixels().chunks(lease.stride()).take(h as usize) {
                packed.extend_from_slice(&row[..row_bytes]);
            }
            got = Some((w, h, packed));
            true
        });
        let _ = session.close();
        worker.join().unwrap();
        let (w, h, pixels) = got.unwrap();
        (w, h, pixels, observed.lock().unwrap().clone().unwrap())
    };
    let (sw_w, sw_h, sw_pixels, _) = check_cropped(HwPolicy::Software);
    let (hw_w, hw_h, hw_pixels, hw_status) = check_cropped(HwPolicy::Auto);
    assert_eq!((sw_w, sw_h), (126, 96));
    assert_eq!(
        (hw_w, hw_h),
        (126, 96),
        "2-pixel left crop kept on {hw_status:?}"
    );
    // Leftmost visible pixel is green (G high, R low), never the cropped red margin.
    assert!(
        hw_pixels[1] > 120 && hw_pixels[2] < 80,
        "{:?}",
        &hw_pixels[..4]
    );
    assert!(mean_abs_diff(&hw_pixels, &sw_pixels) < 3.0);

    // 1b. 10-bit HEVC (`yuv420p10le` -> `P010LE` on VA-API) with a 2-pixel left crop.
    let encoders = Command::new("ffmpeg")
        .env_remove("LD_LIBRARY_PATH")
        .args(["-hide_banner", "-encoders"])
        .output()
        .unwrap();
    let encoders_text = String::from_utf8_lossy(&encoders.stdout);
    if encoders_text.contains("libx265") {
        let cropped_hevc_10 = ffmpeg(
            dir.path(),
            "crop-left-2-p010.mkv",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=128x96:r=30:d=0.5,drawbox=x=0:y=0:w=2:h=96:color=red:t=fill",
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-bsf:v",
                "hevc_metadata=crop_left=2",
            ],
        );
        let check_p010 = |policy: HwPolicy| -> (u32, u32, Vec<u8>) {
            let (session, _, worker) =
                start_in_process_with_policy(&cropped_hevc_10, policy, 1920, 1080);
            let generation = session.seek(0, SeekMode::Exact).unwrap();
            let mut got = None;
            present(&session, |lease| {
                assert_eq!(lease.generation(), generation);
                let (w, h) = (lease.width(), lease.height());
                let row_bytes = w as usize * 4;
                let mut packed = Vec::with_capacity(row_bytes * h as usize);
                for row in lease.pixels().chunks(lease.stride()).take(h as usize) {
                    packed.extend_from_slice(&row[..row_bytes]);
                }
                got = Some((w, h, packed));
                true
            });
            let _ = session.close();
            worker.join().unwrap();
            got.unwrap()
        };
        let (sw10_w, sw10_h, sw10_pixels) = check_p010(HwPolicy::Software);
        let (hw10_w, hw10_h, hw10_pixels) = check_p010(HwPolicy::Auto);
        assert_eq!((sw10_w, sw10_h), (126, 96));
        assert_eq!((hw10_w, hw10_h), (126, 96));
        assert!(
            hw10_pixels[1] > 120 && hw10_pixels[2] < 80,
            "{:?}",
            &hw10_pixels[..4]
        );
        assert!(mean_abs_diff(&hw10_pixels, &sw10_pixels) < 3.0);
    }

    // 2. AV1 clip when `libsvtav1` is built into `ffmpeg`: `HwPolicy::Auto` must
    // iterate past `libdav1d` to FFmpeg's native `av1` VA-API decoder rather
    // than reporting `UnsupportedCodec` whenever native `av1` is compiled in.
    let has_svtav1 = encoders_text.contains("libsvtav1");
    let decoders = Command::new("ffmpeg")
        .env_remove("LD_LIBRARY_PATH")
        .args(["-hide_banner", "-decoders"])
        .output()
        .unwrap();
    let has_native_av1 = String::from_utf8_lossy(&decoders.stdout)
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some("av1"));
    if has_svtav1 && has_native_av1 {
        let av1_clip = ffmpeg(
            dir.path(),
            "av1.mkv",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30:duration=1",
                "-vf",
                &pattern::lavfi_filters(640, 360, 30),
                "-c:v",
                "libsvtav1",
                "-preset",
                "12",
                "-g",
                "30",
                "-pix_fmt",
                "yuv420p",
            ],
        );
        let (sw_idx, sw_av1, _) = capture_frame_at(&av1_clip, HwPolicy::Software, 0);
        let (hw_idx, hw_av1, av1_status) = capture_frame_at(&av1_clip, HwPolicy::Auto, 0);
        assert!(
            !matches!(
                av1_status,
                HwStatus::SoftwareFallback(HwFallback::UnsupportedCodec { .. })
            ),
            "AV1 must not fail with UnsupportedCodec when native av1 decoder exists: {av1_status:?}"
        );
        assert_eq!(hw_idx, sw_idx);
        assert!(mean_abs_diff(&hw_av1, &sw_av1) < 3.0);
    }
}
