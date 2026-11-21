//! What only the FFmpeg backend does: keyframe seeks, the frame-rate cap,
//! audio-only and alpha sources, rate conversion, damaged data and restarts
//! after the end.
#![cfg(all(target_os = "linux", feature = "ffmpeg"))]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{AUDIO, Under, clip, counter, play_for, plays_tone, present};
use lt_format_api::ProviderError;
use lt_format_api::stream::{BackendKind, ClockMaster, SeekMode, StreamCaps, pattern};
use lt_format_host::stream::{MediaSession, StreamSource};
use media_fixtures::Container;

const UNDER: Under = Under {
    kind: BackendKind::Ffmpeg,
    master: ClockMaster::Host,
};

/// Runs `ffmpeg` to make a clip the fixtures crate cannot.
fn ffmpeg(dir: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(&out)
        .status()
        .expect("ffmpeg must be installed to run the media suite");
    assert!(status.success(), "ffmpeg {args:?}");
    out
}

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
    session.set_rate(1500).unwrap();
    assert_eq!(wait_for_error(&session), ProviderError::Unsupported);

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
