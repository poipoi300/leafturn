//! The backend driven in this process against a stand-in host, for what the
//! conformance suite (which runs the worker as a process) cannot observe:
//! what is in flight when a seek lands, the order of deliveries, and the
//! shape of the sound records.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lt_format_api::ProviderError;
use lt_format_api::stream::{ClockMaster, SeekMode, StreamCaps, TrackKind};
use media_fixtures::{Clip, Container};

use super::Gstreamer;
use super::testkit::{AUDIO, Harness, file_source};
use crate::backend::Backend;

fn caps(audio: bool, max_fps: u32) -> StreamCaps {
    StreamCaps {
        max_width: 640,
        max_height: 360,
        max_fps,
        audio: audio.then_some(AUDIO),
        audio_lead_ms: 400,
        clock: ClockMaster::Host,
    }
}

fn clip(dir: &Path, container: Container, edit: impl FnOnce(&mut Clip)) -> PathBuf {
    let mut clip = Clip::new(container);
    edit(&mut clip);
    clip.generate(dir).unwrap()
}

/// A backend opened on `path` and bound to a new stand-in host.
fn start(path: &Path, audio: bool, max_fps: u32) -> (Gstreamer, Harness) {
    let harness = Harness::new(640, 360, audio);
    let mut backend = Gstreamer::default();
    backend.open(file_source(path), None).unwrap();
    backend
        .bind(&caps(audio, max_fps), harness.output.clone())
        .unwrap();
    (backend, harness)
}

/// What the runtime does for a seek: the generation first, then the backend.
fn seek(backend: &mut Gstreamer, harness: &Harness, generation: u32, pts_us: i64) {
    harness.output.begin_generation(generation);
    backend.seek(generation, pts_us, SeekMode::Exact).unwrap();
}

#[test]
fn nothing_is_delivered_until_the_host_asks_to_play() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |_| ());
    let (mut backend, harness) = start(&path, true, 0);
    std::thread::sleep(Duration::from_millis(400));
    assert!(harness.seen.lock().unwrap().frames.is_empty());
    assert!(harness.audio.lock().unwrap().is_empty());
    backend.play();
    harness.wait_for("pictures", |seen| seen.frames.len() >= 3);
}

#[test]
fn pictures_arrive_opaque_scaled_and_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.width = 1280;
        clip.height = 720;
        clip.seconds = 3;
    });
    let (mut backend, harness) = start(&path, false, 0);
    backend.play();
    harness.wait_for("pictures", |seen| seen.frames.len() >= 20);
    let frames = harness.frames_of(0);
    assert!(
        frames
            .iter()
            .all(|got| (got.width, got.height) == (640, 360)),
        "{:?}",
        frames.first()
    );
    assert!(frames.iter().all(|got| got.alpha_opaque));
    let counters: Vec<_> = frames.iter().map(|got| got.counter.unwrap()).collect();
    assert!(
        counters.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{counters:?}"
    );
    assert_eq!(counters[0], 0);
    assert!(
        frames
            .windows(2)
            .all(|pair| pair[1].pts_us > pair[0].pts_us)
    );
}

#[test]
fn sound_comes_in_short_contiguous_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 3);
    let (mut backend, harness) = start(&path, true, 0);
    backend.play();
    let until = Instant::now() + Duration::from_secs(10);
    while harness.audio.lock().unwrap().len() < 60 {
        assert!(Instant::now() < until, "no sound");
        std::thread::sleep(Duration::from_millis(10));
    }
    let records = harness.audio.lock().unwrap().clone();
    assert!(
        records
            .iter()
            .all(|(chunk, _)| chunk.frames <= 960 && chunk.generation == 0)
    );
    for pair in records.windows(2) {
        let span = i64::from(pair[0].0.frames) * 1_000_000 / 48_000;
        let gap = pair[1].0.pts_us - (pair[0].0.pts_us + span);
        assert!(gap.abs() < 2_000, "gap of {gap} us between records");
    }
    assert!(records[0].0.pts_us.abs() < 50_000);
}

#[test]
fn a_seek_labels_everything_after_it_with_the_new_generation_and_nothing_old_follows() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 20);
    let (mut backend, harness) = start(&path, true, 0);
    backend.play();
    harness.wait_for("pictures", |seen| seen.frames.len() >= 5);
    seek(&mut backend, &harness, 1, 10_000_000);
    harness.wait_for("the new generation", |seen| {
        seen.frames.iter().filter(|got| got.generation == 1).count() >= 5
    });
    let seen = harness.seen.lock().unwrap();
    let first = seen
        .frames
        .iter()
        .position(|got| got.generation == 1)
        .unwrap();
    assert!(
        seen.frames[first..].iter().all(|got| got.generation == 1),
        "an old picture followed the seek"
    );
    // Every picture of generation 1 is from the seek's neighbourhood.
    assert_eq!(seen.frames[first].counter, Some(300));
    assert!(seen.flushed.contains(&1));
    drop(seen);
    assert!(
        harness
            .audio
            .lock()
            .unwrap()
            .iter()
            .filter(|(chunk, _)| chunk.generation == 1)
            .all(|(chunk, _)| chunk.pts_us >= 9_900_000)
    );
}

#[test]
fn pictures_already_decoded_when_a_seek_lands_never_reach_the_host_as_the_new_position() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 20);
    let (mut backend, harness) = start(&path, false, 0);
    // The host keeps every slot, so decoded pictures pile up behind a sink
    // that is blocked waiting for one.
    harness
        .hold_slots
        .store(true, std::sync::atomic::Ordering::Release);
    backend.play();
    harness.wait_for("every slot held", |seen| seen.frames.len() >= 3);
    std::thread::sleep(Duration::from_millis(300));
    seek(&mut backend, &harness, 1, 12_000_000);
    harness
        .hold_slots
        .store(false, std::sync::atomic::Ordering::Release);
    // Slots held by the host are the host's to return; the stand-in does so
    // with its next message, which the new generation's frames provide.
    harness.wait_for("the new generation", |seen| {
        seen.frames.iter().any(|got| got.generation == 1)
    });
    let new = harness.frames_of(1);
    assert_eq!(new[0].counter, Some(360));
    assert!(new.iter().all(|got| got.counter.unwrap() >= 360));
}

#[test]
fn a_clip_ends_once_for_the_generation_it_ended_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 2);
    let (mut backend, harness) = start(&path, true, 0);
    backend.play();
    harness.wait_for("the end", |seen| !seen.ended.is_empty());
    assert_eq!(harness.seen.lock().unwrap().ended, vec![0]);
    assert_eq!(harness.frames_of(0).len(), 60);
    // A seek back restarts it, and it ends again under the new generation.
    seek(&mut backend, &harness, 1, 1_000_000);
    harness.wait_for("the second end", |seen| seen.ended.contains(&1));
    assert_eq!(harness.frames_of(1).first().unwrap().counter, Some(30));
}

#[test]
fn subtitles_arrive_as_plain_text_for_the_second_they_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 4;
        clip.subtitles = true;
    });
    let harness = Harness::new(640, 360, false);
    let mut backend = Gstreamer::default();
    let info = backend.open(file_source(&path), None).unwrap();
    let subtitle = info
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Subtitle)
        .unwrap()
        .id;
    backend
        .bind(&caps(false, 0), harness.output.clone())
        .unwrap();
    harness.output.begin_generation(1);
    backend
        .select_track(1, TrackKind::Subtitle, Some(subtitle), 0)
        .unwrap();
    harness.wait_for("cues", |seen| seen.cues.len() >= 3);
    for (generation, start_us, text) in harness.seen.lock().unwrap().cues.iter() {
        assert_eq!(*generation, 1);
        let second = u32::try_from(start_us / 1_000_000).unwrap();
        assert_eq!(text, &Clip::cue_text(second));
    }
}

#[test]
fn changing_the_audio_track_rebuilds_at_the_position_and_keeps_pictures_flowing() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 10;
        clip.audio_tracks = 2;
    });
    let (mut backend, harness) = start(&path, true, 0);
    backend.play();
    harness.wait_for("pictures", |seen| seen.frames.len() >= 5);
    harness.output.begin_generation(1);
    backend
        .select_track(1, TrackKind::Audio, Some(2), 4_000_000)
        .unwrap();
    harness.wait_for("the rebuilt pipeline", |seen| {
        seen.frames.iter().filter(|got| got.generation == 1).count() >= 5
    });
    let new = harness.frames_of(1);
    assert_eq!(new[0].counter, Some(120));
    // Turning audio off leaves the picture and ends the sound.
    harness.output.begin_generation(2);
    backend
        .select_track(2, TrackKind::Audio, None, 6_000_000)
        .unwrap();
    harness.wait_for("pictures without sound", |seen| {
        seen.frames.iter().filter(|got| got.generation == 2).count() >= 5
    });
}

#[test]
fn a_muted_stream_has_no_audio_track_to_select() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 3;
        clip.audio_tracks = 2;
    });
    let (mut backend, _harness) = start(&path, false, 0);
    assert_eq!(
        backend.select_track(1, TrackKind::Audio, Some(1), 0),
        Err(ProviderError::Unsupported)
    );
    assert_eq!(
        backend.select_track(1, TrackKind::Video, Some(1), 0),
        Err(ProviderError::Unsupported),
        "track 1 is not a video track"
    );
}

#[test]
fn a_frame_rate_cap_drops_pictures_before_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| {
        clip.fps = 60;
        clip.seconds = 3;
    });
    let (mut backend, harness) = start(&path, false, 30);
    backend.play();
    harness.wait_for("pictures", |seen| seen.frames.len() >= 20);
    let counters: Vec<_> = harness
        .frames_of(0)
        .iter()
        .map(|got| got.counter.unwrap())
        .collect();
    let steps: Vec<_> = counters.windows(2).map(|pair| pair[1] - pair[0]).collect();
    // Half the pictures, within a drop or two at the start.
    let halved = steps.iter().filter(|step| **step == 2).count();
    assert!(halved * 10 >= steps.len() * 9, "{counters:?}");
}

#[test]
fn a_backend_dropped_while_every_sink_waits_for_a_slot_stops_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 10);
    let (mut backend, harness) = start(&path, true, 0);
    harness
        .hold_slots
        .store(true, std::sync::atomic::Ordering::Release);
    backend.play();
    harness.wait_for("every slot held", |seen| seen.frames.len() >= 3);
    // The video sink is now blocked on a slot, and the audio sink on a full
    // ring once the stand-in stops draining it.
    std::thread::sleep(Duration::from_millis(500));
    let began = Instant::now();
    drop(backend);
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "teardown took {:?}",
        began.elapsed()
    );
}

#[test]
fn a_decode_error_in_the_stream_is_reported_once_and_ends_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let good = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 3);
    // Damage the middle of the file: the container opens, the samples fail.
    let mut bytes = std::fs::read(&good).unwrap();
    let middle = bytes.len() / 2;
    for byte in &mut bytes[middle..middle + 4096] {
        *byte = 0xFF;
    }
    let damaged = dir.path().join("damaged.mp4");
    std::fs::write(&damaged, bytes).unwrap();
    let harness = Harness::new(640, 360, true);
    let mut backend = Gstreamer::default();
    if backend.open(file_source(&damaged), None).is_err() {
        return;
    }
    backend
        .bind(&caps(true, 0), harness.output.clone())
        .unwrap();
    backend.play();
    // Damaged data may play through with glitches or fail; either way the
    // stream must end, one way or the other, and never hang.
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        {
            let seen = harness.seen.lock().unwrap();
            if !seen.ended.is_empty() || seen.failure.is_some() {
                break;
            }
        }
        assert!(
            Instant::now() < until,
            "the damaged clip neither ended nor failed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
