//! Video pages and the playback features of the FFmpeg backend: posters over
//! `lt:format` in process, from the confined page worker and from books;
//! rates, turns, colour, subtitles, confinement and archive members over
//! `lt:stream@1`.
#![cfg(all(target_os = "linux", feature = "ffmpeg"))]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::{AUDIO, Under, clip, counter, ffmpeg, plays_tone, present};
use lt_format_api::FormatProvider as _;
use lt_format_api::stream::{
    BackendKind, ClockMaster, ColourInfo, ColourOutput, ColourTarget, DynamicRange,
    MATRIX_IDENTITY, Orientation, PRIMARIES_BT2020, SeekMode, StreamCaps, SubtitleForm,
    TRANSFER_PQ, ToneMap, TrackKind, pattern,
};
use lt_format_api::{
    AlphaMode, DecodeRequest, DecodeTarget, Frame, FrameBuf, MediaClass, OutputContract,
    PixelFormat, ProviderError, Region, Session,
};
use lt_format_host::book::{Book, BookError, FolderOptions, ZipOptions};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_format_host::source::{FileSource, MemorySource};
use lt_format_host::stream::{MediaSession, PreparedStream, StreamCancel, StreamSource};
use lt_format_host::worker::{WorkerProvider, WorkerSpec};
use lt_media_worker::ffmpeg::{PROVIDER_ID, VideoProvider};
use lt_provider_zip::builder::Storage;
use media_fixtures::archive::write_zip;
use media_fixtures::{Clip, Container};

const UNDER: Under = Under {
    kind: BackendKind::Ffmpeg,
    master: ClockMaster::Host,
};

/// A one-second, picture-only, 320×180 BT.709 H.264 clip of `source` with
/// a single keyframe.
fn h264(dir: &Path, name: &str, source: &str) -> PathBuf {
    ffmpeg(
        dir,
        name,
        &[
            "-f",
            "lavfi",
            "-i",
            source,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-x264-params",
            "keyint=30:min-keyint=30:scenecut=0",
            "-bf",
            "0",
        ],
    )
}

/// `base` with a display matrix added: `-display_rotation` turns counter-
/// clockwise, `-display_hflip` mirrors.
fn turned(dir: &Path, name: &str, base: &Path, matrix: &[&str]) -> PathBuf {
    let base = base.to_str().unwrap();
    let mut args = matrix.to_vec();
    args.extend(["-i", base, "-c", "copy"]);
    ffmpeg(dir, name, &args)
}

/// The first picture of `path` as the ffmpeg command line shows it, turned
/// upright, as RGBA.
fn shown_by_ffmpeg(path: &Path) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .env_remove("LD_LIBRARY_PATH")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .output()
        .expect("ffmpeg runs");
    assert!(output.status.success(), "{output:?}");
    output.stdout
}

/// Mean absolute difference per channel of two RGBA pictures.
fn difference(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len(), "pictures of different sizes");
    let colour = |pixels: &[u8]| -> Vec<u8> {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect()
    };
    let (a, b) = (colour(a), colour(b));
    let total: u64 = a
        .iter()
        .zip(&b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    total as f64 / a.len() as f64
}

fn page(path: &Path) -> Box<dyn Session> {
    let mut provider = VideoProvider::default();
    provider
        .open(Box::new(FileSource::open(path).unwrap()))
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn decode(session: &mut dyn Session, target: DecodeTarget) -> Result<Frame, ProviderError> {
    let description = session.describe()?;
    let contract = OutputContract::for_request(&description, 0, target, u64::MAX)?;
    let mut sink = FrameBuf::new(contract);
    session.decode(&DecodeRequest { index: 0, target }, &mut sink)?;
    sink.finish()
}

/// The conformance counter of an RGBA picture.
fn rgba_counter(frame: &Frame) -> Option<u32> {
    let mut bgra = frame.pixels.clone();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let (width, height) = (frame.shape.width, frame.shape.height);
    pattern::frame_index(&bgra, width as usize * 4, width, height)
}

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// A WebM with VP9, Opus and WebVTT cues saying which second they belong to.
fn webm(dir: &Path, seconds: u32) -> PathBuf {
    let cues = Clip {
        seconds,
        ..Clip::new(Container::Mkv)
    };
    let srt = dir.join("cues.srt");
    std::fs::write(&srt, cues.srt()).unwrap();
    ffmpeg(
        dir,
        "clip.webm",
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=640x360:rate=30:duration={seconds}"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:sample_rate=48000:duration={seconds}"),
            "-i",
            srt.to_str().unwrap(),
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:s",
            "-vf",
            &pattern::lavfi_filters(640, 360, 30),
            "-c:v",
            "libvpx-vp9",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-b:v",
            "400k",
            "-g",
            "30",
            "-c:a",
            "libopus",
            "-c:s",
            "webvtt",
            "-f",
            "webm",
        ],
    )
}

#[test]
fn videos_open_as_pages_showing_a_poster_and_start_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut clips: Vec<PathBuf> = [Container::Mp4, Container::Mkv]
        .into_iter()
        .map(|container| clip(dir.path(), container, |_| {}))
        .collect();
    clips.push(webm(dir.path(), 2));
    let mut provider = VideoProvider::default();
    for path in clips {
        let head = std::fs::read(&path).unwrap();
        let probed = provider
            .probe(&head[..head.len().min(64 << 10)], path.to_str())
            .unwrap();
        assert_eq!(probed.media, MediaClass::Video, "{}", path.display());
        assert!(probed.score >= 60, "{}", path.display());
        let before = threads();
        let mut session = page(&path);
        let description = session.describe().unwrap();
        assert_eq!((description.width, description.height), (640, 360));
        assert_eq!(
            (description.format, description.alpha),
            (PixelFormat::Rgba8, AlphaMode::Opaque)
        );
        assert_eq!((description.orientation, description.page_count), (0, 0));
        assert!(description.frames.is_empty() && description.icc_profile.is_none());
        assert!(description.modes.full && description.modes.scaled && !description.modes.region);
        assert!(description.peak_working_set < 128 << 20);
        let full = decode(&mut *session, DecodeTarget::Full).unwrap();
        assert_eq!((full.shape.width, full.shape.height), (640, 360));
        // A tenth of a short clip in: the keyframe there is the first picture.
        assert_eq!(rgba_counter(&full), Some(0), "{}", path.display());
        let scaled = decode(&mut *session, DecodeTarget::Scaled(160)).unwrap();
        assert_eq!((scaled.shape.width, scaled.shape.height), (160, 90));
        assert_eq!(
            threads(),
            before,
            "a page leaves no decoder or stream thread behind"
        );
        let region = Region {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        };
        let mut sink = FrameBuf::new(
            OutputContract::for_request(&description, 0, DecodeTarget::Full, u64::MAX).unwrap(),
        );
        assert_eq!(
            session.decode(
                &DecodeRequest {
                    index: 0,
                    target: DecodeTarget::Region(region)
                },
                &mut sink
            ),
            Err(ProviderError::Unsupported)
        );
        assert!(matches!(
            session.decode(
                &DecodeRequest {
                    index: 1,
                    target: DecodeTarget::Full
                },
                &mut sink
            ),
            Err(ProviderError::OutputRejected(_))
        ));
    }
}

#[test]
fn a_long_video_shows_the_keyframe_before_its_fifth_second() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| {
        clip.seconds = 60;
        clip.width = 320;
        clip.height = 180;
        clip.fps = 10;
        clip.gop = 20;
        clip.audio_tracks = 0;
    });
    let mut session = page(&path);
    let poster = decode(&mut *session, DecodeTarget::Full).unwrap();
    let shown = rgba_counter(&poster).expect("the poster carries its counter");
    // Five seconds in at 10 fps is frame 50; keyframes are at most 20 apart.
    assert!((30..=50).contains(&shown), "frame {shown}");
}

/// A file whose reads fail once `failing` is set, as a disk or share that
/// goes away under an open page.
struct Failing {
    file: FileSource,
    failing: Arc<AtomicBool>,
}

impl lt_format_api::ByteSource for Failing {
    fn len(&self) -> Option<u64> {
        lt_format_api::ByteSource::len(&self.file)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, lt_format_api::ReadError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(lt_format_api::ReadError::Io("the disk went away".into()));
        }
        lt_format_api::ByteSource::read_at(&self.file, offset, buf)
    }
}

#[test]
fn a_source_that_fails_after_opening_fails_the_poster_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    // Long enough that the poster, a second in, lies past what opening read.
    let path = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 10;
        clip.audio_tracks = 0;
    });
    let failing = Arc::new(AtomicBool::new(false));
    let source = Failing {
        file: FileSource::open(&path).unwrap(),
        failing: Arc::clone(&failing),
    };
    let mut session = VideoProvider::default().open(Box::new(source)).unwrap();
    failing.store(true, Ordering::SeqCst);
    let failed = decode(&mut *session, DecodeTarget::Scaled(64));
    assert!(
        matches!(failed, Err(ProviderError::Corrupt(_))),
        "{:?}",
        failed.map(|frame| frame.shape)
    );
    // The page recovers once the source does: the next decode opens again.
    failing.store(false, Ordering::SeqCst);
    let poster = decode(&mut *session, DecodeTarget::Scaled(64)).unwrap();
    assert_eq!(poster.shape.width, 64);
}

#[test]
fn files_without_a_picture_are_not_pages() {
    let dir = tempfile::tempdir().unwrap();
    let audio = clip(dir.path(), Container::Mkv, |clip| clip.seconds = 1);
    let sound = ffmpeg(
        dir.path(),
        "sound.mka",
        &["-i", audio.to_str().unwrap(), "-map", "0:a", "-c", "copy"],
    );
    let mut provider = VideoProvider::default();
    for path in [sound, dir.path().join("cues.txt")] {
        std::fs::write(dir.path().join("cues.txt"), "not a video").unwrap();
        let opened = provider.open(Box::new(FileSource::open(&path).unwrap()));
        assert_eq!(
            opened.err(),
            Some(ProviderError::Unsupported),
            "{}",
            path.display()
        );
    }
    // A Matroska file cut at its first cluster ends before its streams can
    // be read.
    let whole = std::fs::read(clip(dir.path(), Container::Mkv, |clip| clip.seconds = 1)).unwrap();
    let cluster = whole
        .windows(4)
        .position(|id| id == [0x1F, 0x43, 0xB6, 0x75])
        .expect("a Matroska file has clusters");
    let cut: std::sync::Arc<[u8]> = whole[..cluster].into();
    let opened = VideoProvider::default().open(Box::new(MemorySource(cut)));
    assert_eq!(opened.err(), Some(ProviderError::Truncated));
    // A video track whose every packet was dropped describes its picture
    // but has none to show.
    let empty = ffmpeg(
        dir.path(),
        "empty.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=1",
            "-c:v",
            "libx264",
            "-bsf:v",
            "noise=drop=1",
            "-c:a",
            "libopus",
        ],
    );
    let mut session = page(&empty);
    assert_eq!(session.describe().unwrap().width, 320);
    let decoded = decode(&mut *session, DecodeTarget::Full);
    assert!(
        matches!(decoded, Err(ProviderError::Corrupt(_))),
        "{decoded:?}"
    );
}

#[test]
fn turned_and_mirrored_videos_show_upright_as_ffmpeg_shows_them() {
    let dir = tempfile::tempdir().unwrap();
    // Every frame is the first one, held: the stream shows whichever frame
    // is due when the test looks, and a slow host has dropped the first by
    // then. testsrc2 moves about 4 levels a frame, past the tolerance, yet
    // its asymmetric picture still tells every turn apart.
    let base = h264(
        dir.path(),
        "base.mp4",
        "testsrc2=size=320x180:rate=30:duration=1,trim=end_frame=1,tpad=stop_mode=clone:stop=29",
    );
    let cases: [(&str, &[&str], (u32, u32)); 5] = [
        ("upright.mp4", &[], (320, 180)),
        ("ccw.mp4", &["-display_rotation", "90"], (180, 320)),
        ("cw.mp4", &["-display_rotation", "-90"], (180, 320)),
        ("half.mp4", &["-display_rotation", "180"], (320, 180)),
        ("mirror.mp4", &["-display_hflip"], (320, 180)),
    ];
    let mut upright = Vec::new();
    for (name, matrix, size) in cases {
        let path = turned(dir.path(), name, &base, matrix);
        let mut session = page(&path);
        let description = session.describe().unwrap();
        assert_eq!((description.width, description.height), size, "{name}");
        assert_eq!(description.orientation, 0, "{name}: turned by the worker");
        let poster = decode(&mut *session, DecodeTarget::Full).unwrap();
        let expected = shown_by_ffmpeg(&path);
        let off = difference(&poster.pixels, &expected);
        assert!(off < 4.0, "{name}: {off} levels from ffmpeg's picture");
        if name == "upright.mp4" {
            upright = poster.pixels;
        } else if size == (320, 180) {
            // A turn that went the wrong way would match the upright picture.
            assert!(difference(&upright, &poster.pixels) > 20.0, "{name}");
        }
        // The stream turns its pictures the same way.
        let source = StreamSource::from_path(&path).unwrap();
        let prepared = PreparedStream::start(&UNDER.spec(), &source).unwrap();
        let video = prepared.details().unwrap().video.unwrap();
        assert_eq!((video.display_width, video.display_height), size, "{name}");
        assert_eq!(video.orientation.display_size(320, 180), size);
        let session = prepared.bind(UNDER.caps(1920, 1080, false), None).unwrap();
        session.play().unwrap();
        present(&session, |lease| {
            assert_eq!((lease.width(), lease.height()), size, "{name}");
            let mut rgba: Vec<u8> = (0..lease.height() as usize)
                .flat_map(|row| {
                    let start = row * lease.stride();
                    lease.pixels()[start..start + lease.width() as usize * 4].to_vec()
                })
                .collect();
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            let off = difference(&rgba, &expected);
            assert!(
                off < 4.0,
                "{name}: stream {off} levels from ffmpeg's picture"
            );
            true
        });
    }
}

/// A one-second HDR10 clip of black, grey and white bands: PQ, BT.2020,
/// mastered at 1000 nits with a content light level of 1000 and 400. The
/// first encode writes the metadata into the bitstream; the second carries
/// it from the decoded frames into the container. The `color` source drops
/// the command line's colour options, so the frames are tagged by filter.
fn hdr10(dir: &Path) -> PathBuf {
    let bands = "color=c=black:s=320x180:r=30:d=1,\
        drawbox=x=107:y=0:w=107:h=180:color=gray:t=fill,\
        drawbox=x=214:y=0:w=106:h=180:color=white:t=fill,\
        setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv";
    let step = ffmpeg(
        dir,
        "step.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            bands,
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:\
             master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):\
             max-cll=1000,400",
        ],
    );
    ffmpeg(
        dir,
        "hdr.mkv",
        &[
            "-i",
            step.to_str().unwrap(),
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error",
        ],
    )
}

/// The red, green and blue of the pixel at `(x, y)` of a BGRA or RGBA row
/// set, as RGB.
fn rgb_at(pixels: &[u8], stride: usize, x: usize, y: usize, bgra: bool) -> [u8; 3] {
    let at = y * stride + x * 4;
    let pixel = &pixels[at..at + 4];
    if bgra {
        [pixel[2], pixel[1], pixel[0]]
    } else {
        [pixel[0], pixel[1], pixel[2]]
    }
}

#[test]
fn hdr_video_is_tone_mapped_to_srgb_unless_the_host_takes_its_own_colour() {
    let dir = tempfile::tempdir().unwrap();
    let path = hdr10(dir.path());
    let mut session = page(&path);
    let poster = decode(&mut *session, DecodeTarget::Full).unwrap();
    let mapped_grey = rgb_at(&poster.pixels, 320 * 4, 160, 90, false);
    assert!(
        rgb_at(&poster.pixels, 320 * 4, 50, 90, false)
            .iter()
            .all(|&v| v < 8)
    );
    assert!(
        rgb_at(&poster.pixels, 320 * 4, 270, 90, false)
            .iter()
            .all(|&v| v > 245)
    );

    let source = StreamSource::from_path(&path).unwrap();
    let prepared = PreparedStream::start(&UNDER.spec(), &source).unwrap();
    let details = prepared.details().unwrap().clone();
    let video = details.video.unwrap();
    assert_eq!(video.colour.primaries, PRIMARIES_BT2020);
    assert_eq!(video.colour.transfer, TRANSFER_PQ);
    assert!(!video.colour.full_range);
    assert_eq!(video.colour.dynamic_range(), DynamicRange::Pq);
    let hdr = video
        .hdr
        .expect("the container carries the mastering metadata");
    assert_eq!(hdr.mastering_max_nits, Some(1000));
    assert_eq!((hdr.max_cll, hdr.max_fall), (Some(1000), Some(400)));
    assert_eq!(
        prepared.colour(),
        Some(ColourOutput {
            colour: ColourInfo::SRGB,
            tone_map: Some(ToneMap::Bt2390),
        })
    );
    drop(prepared);

    let mut spec = UNDER.spec();
    spec.colour = ColourTarget::Source;
    let prepared = PreparedStream::start(&spec, &source).unwrap();
    assert_eq!(
        prepared.colour(),
        Some(ColourOutput {
            colour: ColourInfo {
                matrix: MATRIX_IDENTITY,
                full_range: true,
                ..video.colour
            },
            tone_map: None,
        })
    );
    let expected = prepared.colour();
    let stream = prepared.bind(UNDER.caps(320, 180, false), None).unwrap();
    assert_eq!(stream.colour(), expected);
    stream.play().unwrap();
    present(&stream, |lease| {
        let coded_grey = rgb_at(lease.pixels(), lease.stride(), 160, 90, true);
        for channel in 0..3 {
            assert!(
                (100..=150).contains(&coded_grey[channel]),
                "the source's own grey is its PQ code value: {coded_grey:?}"
            );
            assert!(
                mapped_grey[channel] > coded_grey[channel] + 25,
                "tone mapping lifts PQ mid-grey towards sRGB mid-grey: {mapped_grey:?} {coded_grey:?}"
            );
        }
        true
    });
}

fn page_worker(large_sources: bool) -> WorkerProvider {
    let mut spec = WorkerSpec::new(PathBuf::from(env!("CARGO_BIN_EXE_lt-media-format")));
    spec.large_sources = large_sources;
    WorkerProvider::start(spec).expect("the page worker starts")
}

fn proc_status(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap()
}

/// Whether the kernel shows `pid` with no new privileges and a seccomp
/// filter.
fn confined(pid: u32) -> bool {
    let status = proc_status(pid);
    let has = |line: [&str; 2]| {
        status
            .lines()
            .any(|shown| shown.split_whitespace().eq(line))
    };
    has(["NoNewPrivs:", "1"]) && has(["Seccomp:", "2"])
}

/// A still registry whose only provider is `worker`.
fn shown_by(worker: &WorkerProvider) -> Registry {
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(worker.clone()),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    registry
}

#[test]
fn the_confined_page_worker_shows_videos_in_folders_archives_and_alone() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    let path = clip(&folder, Container::Mp4, |_| {});
    std::fs::write(folder.join("notes.txt"), "not a page").unwrap();
    let worker = page_worker(true);
    let pid = worker.pid().unwrap();
    assert!(confined(pid), "{}", proc_status(pid));
    assert_eq!(worker.info().id, PROVIDER_ID);
    let shared = worker.clone();
    assert_eq!(shared.pid(), Some(pid), "a clone shares the process");
    assert!(shared.supports_large_source(&[]));
    assert!(!page_worker(false).supports_large_source(&[]));

    let mut book =
        Book::open_folder(&folder, shown_by(&worker), &FolderOptions::default()).unwrap();
    assert_eq!(book.count(), 1, "the video is a page and the notes are not");
    let poster = book.decode(0).unwrap();
    assert_eq!(
        (poster.frame.shape.width, poster.frame.shape.height),
        (640, 360)
    );
    assert_eq!(rgba_counter(&poster.frame), Some(0));

    let mut alone = Book::open(&path, &mut Registry::default(), shown_by(&worker)).unwrap();
    assert_eq!(alone.count(), 1);
    assert_eq!(rgba_counter(&alone.decode(0).unwrap().frame), Some(0));

    let bytes = std::fs::read(&path).unwrap();
    let zip = write_zip(
        dir.path(),
        "book.zip",
        &[
            ("a/clip.mp4", &bytes, Storage::Stored),
            ("readme.txt", b"hello", Storage::Stored),
            ("b/clip.mp4", &bytes, Storage::Deflated),
        ],
    )
    .unwrap();
    let mut archive = Book::open_zip(&zip, shown_by(&worker), &ZipOptions::default()).unwrap();
    assert_eq!(archive.count(), 2);
    for index in 0..2 {
        let poster = archive.decode(index).unwrap();
        assert_eq!(rgba_counter(&poster.frame), Some(0), "member {index}");
    }
    assert_eq!(worker.pid(), Some(pid), "one worker served every book");
}

#[test]
fn a_4k_hdr_poster_fits_the_page_workers_default_memory_cap() {
    let dir = tempfile::tempdir().unwrap();
    let path = ffmpeg(
        dir.path(),
        "hdr-4k.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=3840x2160:rate=30:duration=0.2,\
             setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv",
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        ],
    );
    let worker = page_worker(true);
    let mut session = worker
        .clone()
        .open(Box::new(FileSource::open(&path).unwrap()))
        .unwrap();
    // The reader's order: a preview first, then the detail.
    let preview = decode(&mut *session, DecodeTarget::Scaled(1024)).unwrap();
    assert_eq!((preview.shape.width, preview.shape.height), (1024, 576));
    let full = decode(&mut *session, DecodeTarget::Full).unwrap();
    assert_eq!((full.shape.width, full.shape.height), (3840, 2160));
    assert_eq!(worker.stats().spawns, 1, "the worker never restarted");
}

#[test]
fn the_stream_worker_runs_confined_and_describes_before_it_binds() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| clip.subtitles = true);
    let source = StreamSource::from_path(&path).unwrap();
    let prepared = PreparedStream::start(&UNDER.spec(), &source).unwrap();
    let pid = prepared.worker_id().unwrap();
    assert!(confined(pid), "{}", proc_status(pid));
    let reported = prepared.confinement();
    assert!(reported.no_new_privs && reported.seccomp, "{reported:?}");
    let duration = prepared.info().duration_us.unwrap();
    assert!((3_900_000..=4_100_000).contains(&duration), "{duration}");
    let details = prepared.details().unwrap().clone();
    let video = details.video.unwrap();
    assert_eq!((video.display_width, video.display_height), (640, 360));
    assert_eq!(video.orientation, Orientation::UPRIGHT);
    assert_eq!(video.colour.dynamic_range(), DynamicRange::Sdr);
    assert_eq!(details.subtitles.len(), 1);
    assert_eq!(details.subtitles[0].form, SubtitleForm::Text);
    assert_eq!(
        prepared.colour(),
        Some(ColourOutput {
            colour: ColourInfo::SRGB,
            tone_map: None,
        })
    );
    let session = prepared.bind(UNDER.caps(640, 360, false), None).unwrap();
    assert_eq!(session.confinement(), reported);
    assert_eq!(session.details().unwrap().video, Some(video));
    session.play().unwrap();
    // Any decoded fixture frame will do: a slow host drops the early ones as late.
    present(&session, |lease| {
        let _ = counter(lease);
        true
    });
    let pid = session.worker_id().unwrap();
    drop(session);
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "the worker is gone with its session"
    );
}

#[test]
fn rates_from_a_quarter_to_four_times_keep_the_pitch_and_the_pictures_in_step() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| clip.seconds = 20);
    for (milli, wall_ms) in [(2000, 1500_u32), (500, 2000), (4000, 1000), (250, 2400)] {
        let (session, captured) = UNDER.start_file(&path, 640, 360, true);
        session.play().unwrap();
        present(&session, |_| true);
        assert_eq!(session.set_playback_rate(milli).unwrap(), milli);
        assert_eq!(session.rate_milli(), milli);
        let mut first = None;
        present(&session, |lease| {
            first = Some((counter(lease), Instant::now()));
            true
        });
        let heard_from = captured.lock().unwrap().len();
        let (mut last, mut late) = (None, Vec::new());
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(u64::from(wall_ms)) {
            assert!(session.error().is_none(), "{:?}", session.error());
            if let Some(lease) = session.next_frame() {
                late.push((session.clock_us() - lease.pts_us()).abs());
                last = Some((counter(&lease), Instant::now()));
            }
            session.wait_activity(Duration::from_millis(3));
        }
        let ((from, at), (to, until)) = (first.unwrap(), last.unwrap());
        let per_second = f64::from(to - from) / (until - at).as_secs_f64();
        let expected = 30.0 * f64::from(milli) / 1000.0;
        assert!(
            (per_second - expected).abs() < expected * 0.15 + 1.0,
            "{milli}: {per_second} pictures a second instead of {expected}"
        );
        late.sort_unstable();
        let median = late[late.len() / 2];
        assert!(
            median < 50_000,
            "{milli}: pictures {median} us from the clock"
        );
        let pcm = captured.lock().unwrap()[heard_from..].to_vec();
        let heard = pcm.len() as f64 / f64::from(AUDIO.sample_rate * 4);
        assert!(
            heard > f64::from(wall_ms) / 2000.0,
            "{milli}: {heard} s heard"
        );
        assert!(
            plays_tone(&pcm, 440.0),
            "{milli}: the 440 Hz tone keeps its pitch"
        );
    }
}

#[test]
fn volume_and_mute_scale_what_the_sink_hears() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mkv, |clip| clip.seconds = 10);
    let (session, captured) = UNDER.start_file(&path, 640, 360, true);
    session.play().unwrap();
    let rms = |from: usize| {
        let pcm = captured.lock().unwrap()[from..].to_vec();
        let samples: Vec<f64> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|sample| f64::from(i16::from_le_bytes(*sample)))
            .collect();
        assert!(samples.len() > 48_000 / 2, "a quarter second or more");
        (samples.iter().map(|value| value * value).sum::<f64>() / samples.len() as f64).sqrt()
    };
    let settle = || {
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(700) {
            let _ = session.next_frame();
            session.wait_activity(Duration::from_millis(3));
        }
    };
    settle();
    let heard = captured.lock().unwrap().len();
    let full = rms(heard / 2);
    session.set_volume(0.5);
    assert!((session.volume() - 0.5).abs() < 1e-3);
    settle();
    let half_from = captured.lock().unwrap().len();
    settle();
    let half = rms(half_from);
    assert!((half / full - 0.5).abs() < 0.08, "{half} against {full}");
    session.set_muted(true);
    assert!(session.muted());
    settle();
    let muted_from = captured.lock().unwrap().len();
    settle();
    assert_eq!(rms(muted_from), 0.0);
    session.set_muted(false);
    session.set_volume(7.0);
    assert!((session.volume() - 1.0).abs() < 1e-3, "volume is clamped");
}

fn wait_for_cue(session: &MediaSession, text: &str) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            Instant::now() < until,
            "no cue {text:?}; error {:?}",
            session.error()
        );
        let _ = session.next_frame();
        if session.subtitle().as_deref() == Some(text) {
            return;
        }
        session.wait_activity(Duration::from_millis(3));
    }
}

#[test]
fn text_cues_arrive_from_subrip_ass_and_webvtt_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let subrip = clip(dir.path(), Container::Mkv, |clip| {
        clip.subtitles = true;
        clip.seconds = 3;
    });
    let ass = ffmpeg(
        dir.path(),
        "ass.mkv",
        &[
            "-i",
            subrip.to_str().unwrap(),
            "-map",
            "0",
            "-c:v",
            "copy",
            "-c:a",
            "copy",
            "-c:s",
            "ass",
        ],
    );
    for path in [subrip, ass, webm(dir.path(), 3)] {
        let source = StreamSource::from_path(&path).unwrap();
        let prepared = PreparedStream::start(&UNDER.spec(), &source).unwrap();
        let subtitles = prepared.details().unwrap().subtitles.clone();
        assert_eq!(subtitles.len(), 1, "{}", path.display());
        assert_eq!(subtitles[0].form, SubtitleForm::Text);
        let session = prepared.bind(UNDER.caps(640, 360, false), None).unwrap();
        session
            .select_track(TrackKind::Subtitle, Some(subtitles[0].track))
            .unwrap();
        session.play().unwrap();
        wait_for_cue(&session, &Clip::cue_text(1));
    }
}

/// A Matroska file holding only DVD subtitles for a 640×360 picture: an
/// opaque red 64×16 box at (100, 300) from 0.1 s to 0.9 s of every second.
/// The ffmpeg command line cannot turn text into bitmap subtitles, so this
/// encodes them with libavcodec.
fn dvd_subtitles(dir: &Path, seconds: u32) -> PathBuf {
    use ffmpeg_next::ffi;
    use ffmpeg_next::{Packet, Rational, codec, encoder, format};

    ffmpeg_next::init().unwrap();
    let path = dir.join("subs.mkv");
    let codec = encoder::find(codec::Id::DVD_SUBTITLE).expect("FFmpeg encodes DVD subtitles");
    let mut context = codec::Context::new_with_codec(codec);
    // SAFETY: the context is allocated and not yet opened.
    unsafe {
        let raw = context.as_mut_ptr();
        (*raw).width = 640;
        (*raw).height = 360;
        (*raw).time_base = ffi::AVRational { num: 1, den: 1000 };
    }
    let mut encoder = context
        .encoder()
        .subtitle()
        .unwrap()
        .open_as(codec)
        .unwrap();
    let mut output = format::output_as(&path, "matroska").unwrap();
    {
        let mut stream = output.add_stream(codec).unwrap();
        // SAFETY: both are valid; the parameters take the encoder's palette.
        let copied = unsafe {
            ffi::avcodec_parameters_from_context((*stream.as_mut_ptr()).codecpar, encoder.as_ptr())
        };
        assert!(copied >= 0);
        stream.set_time_base(Rational::new(1, 1000));
    }
    output.write_header().unwrap();
    let time_base = output.stream(0).unwrap().time_base();
    let mut buf = vec![0_u8; 1 << 20];
    for second in 0..seconds {
        let start_ms = i64::from(second) * 1000 + 100;
        // SAFETY: every allocation is FFmpeg's, and avsubtitle_free frees
        // the rectangles, their planes and the list.
        let size = unsafe {
            let mut subtitle: ffi::AVSubtitle = std::mem::zeroed();
            subtitle.pts = start_ms * 1000;
            subtitle.end_display_time = 800;
            subtitle.num_rects = 1;
            subtitle.rects = ffi::av_mallocz(size_of::<*mut ffi::AVSubtitleRect>()).cast();
            let rect: *mut ffi::AVSubtitleRect =
                ffi::av_mallocz(size_of::<ffi::AVSubtitleRect>()).cast();
            *subtitle.rects = rect;
            (*rect).type_ = ffi::AVSubtitleType::SUBTITLE_BITMAP;
            (*rect).x = 100;
            (*rect).y = 300;
            (*rect).w = 64;
            (*rect).h = 16;
            (*rect).nb_colors = 4;
            let indices: *mut u8 = ffi::av_malloc(64 * 16).cast();
            std::ptr::write_bytes(indices, 1, 64 * 16);
            (*rect).data[0] = indices;
            (*rect).linesize[0] = 64;
            let palette: *mut u32 = ffi::av_mallocz(4 * 4).cast();
            *palette.add(1) = 0xFFFF_0000;
            *palette.add(2) = 0xFFFF_FFFF;
            *palette.add(3) = 0xFF00_0000;
            (*rect).data[1] = palette.cast();
            let size = ffi::avcodec_encode_subtitle(
                encoder.as_mut_ptr(),
                buf.as_mut_ptr(),
                i32::try_from(buf.len()).unwrap(),
                &raw const subtitle,
            );
            ffi::avsubtitle_free(&raw mut subtitle);
            size
        };
        assert!(size > 0, "the encoder wrote the cue");
        let mut packet = Packet::copy(&buf[..usize::try_from(size).unwrap()]);
        packet.set_stream(0);
        packet.set_pts(Some(start_ms));
        packet.set_dts(Some(start_ms));
        packet.set_duration(800);
        packet.rescale_ts(Rational::new(1, 1000), time_base);
        packet.write_interleaved(&mut output).unwrap();
    }
    output.write_trailer().unwrap();
    path
}

#[test]
fn bitmap_cues_arrive_as_straight_alpha_pictures_on_the_video_canvas() {
    let dir = tempfile::tempdir().unwrap();
    let video = clip(dir.path(), Container::Mkv, |clip| {
        clip.seconds = 3;
        clip.audio_tracks = 0;
    });
    let subs = dvd_subtitles(dir.path(), 3);
    let merged = ffmpeg(
        dir.path(),
        "dvd.mkv",
        &[
            "-i",
            video.to_str().unwrap(),
            "-i",
            subs.to_str().unwrap(),
            "-map",
            "0:v",
            "-map",
            "1:s",
            "-c",
            "copy",
        ],
    );
    let source = StreamSource::from_path(&merged).unwrap();
    let prepared = PreparedStream::start(&UNDER.spec(), &source).unwrap();
    let subtitle = prepared.details().unwrap().subtitles[0];
    assert_eq!(subtitle.form, SubtitleForm::Bitmap);
    let session = prepared.bind(UNDER.caps(640, 360, false), None).unwrap();
    session
        .select_track(TrackKind::Subtitle, Some(subtitle.track))
        .unwrap();
    session.play().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    let cue = loop {
        assert!(
            Instant::now() < until,
            "no bitmap cue; {:?}",
            session.error()
        );
        let _ = session.next_frame();
        if let Some(cue) = session.bitmap_subtitle()
            && !cue.rects.is_empty()
        {
            break cue;
        }
        session.wait_activity(Duration::from_millis(3));
    };
    assert_eq!(cue.check(), Ok(()));
    assert_eq!((cue.canvas_width, cue.canvas_height), (640, 360));
    let rect = &cue.rects[0];
    assert_eq!(
        (rect.x, rect.y, rect.width, rect.height),
        (100, 300, 64, 16)
    );
    let opaque_red = rect
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[3] > 200 && pixel[2] > 200 && pixel[1] < 60 && pixel[0] < 60)
        .count();
    assert!(opaque_red > 64 * 16 * 3 / 4, "{opaque_red} red pixels");
}

#[test]
fn videos_in_archives_play_from_stored_and_deflated_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |clip| clip.seconds = 4);
    let bytes = std::fs::read(&path).unwrap();
    let zip = write_zip(
        dir.path(),
        "book.zip",
        &[
            ("stored.mp4", &bytes, Storage::Stored),
            ("deflated.mp4", &bytes, Storage::Deflated),
        ],
    )
    .unwrap();
    for name in ["stored.mp4", "deflated.mp4"] {
        let source = lt_format_host::media::zip_member(&zip, name, 64 << 20).unwrap();
        let (session, _) = UNDER.start(&source, 640, 360, true).unwrap();
        session.play().unwrap();
        present(&session, |lease| counter(lease) >= 3);
        session.pause().unwrap();
        session.seek(2_000_000, SeekMode::Exact).unwrap();
        let mut first = None;
        present(&session, |lease| {
            first = Some(counter(lease));
            true
        });
        assert_eq!(first, Some(60), "{name}");
    }
}

#[test]
fn a_stream_caps_its_pictures_at_the_box_the_host_asks_for() {
    let dir = tempfile::tempdir().unwrap();
    let base = h264(
        dir.path(),
        "base.mp4",
        "testsrc2=size=320x180:rate=30:duration=1",
    );
    let path = turned(dir.path(), "ccw.mp4", &base, &["-display_rotation", "90"]);
    let source = StreamSource::from_path(&path).unwrap();
    let caps = StreamCaps {
        max_width: 90,
        max_height: 90,
        ..UNDER.caps(90, 90, false)
    };
    let session = MediaSession::start(&UNDER.spec(), &source, caps, None).unwrap();
    session.play().unwrap();
    present(&session, |lease| {
        assert_eq!((lease.width(), lease.height()), (51, 90), "upright, fitted");
        true
    });
}

/// Plays `page` through the reader's player: the poster's revision opened by
/// the confined stream worker, a few pictures, an exact seek, then the
/// worker gone with the session.
fn play_page(page: &lt_format_host::book::PageDecode) {
    let cancel = StreamCancel::default();
    let prepared = page
        .prepare_video(
            PathBuf::from(env!("CARGO_BIN_EXE_lt-media-worker")),
            &cancel,
        )
        .unwrap();
    let session = prepared.bind(UNDER.caps(640, 360, false), None).unwrap();
    let pid = session.worker_id().unwrap();
    assert!(confined(pid), "{}", proc_status(pid));
    session.play().unwrap();
    present(&session, |lease| counter(lease) >= 2);
    session.seek(2_000_000, SeekMode::Exact).unwrap();
    present(&session, |lease| counter(lease) == 60);
    assert!(
        session.take_records().0.is_empty(),
        "the player keeps no records"
    );
    drop(session);
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "the worker is reaped"
    );
}

#[test]
fn the_reader_player_plays_video_pages_alone_in_folders_and_in_both_zip_storages() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    let path = clip(&folder, Container::Mp4, |_| {});
    let bytes = std::fs::read(&path).unwrap();
    let zip = write_zip(
        dir.path(),
        "book.zip",
        &[
            ("a/clip.mp4", &bytes, Storage::Stored),
            ("b/clip.mp4", &bytes, Storage::Deflated),
        ],
    )
    .unwrap();
    let worker = page_worker(true);
    let books = [
        Book::open_folder(&folder, shown_by(&worker), &FolderOptions::default()).unwrap(),
        Book::open(&path, &mut Registry::default(), shown_by(&worker)).unwrap(),
        Book::open_zip(&zip, shown_by(&worker), &ZipOptions::default()).unwrap(),
    ];
    let mut played = 0;
    for book in &books {
        for index in 0..book.count() {
            let request = book.order().request(index).unwrap();
            play_page(&book.page_decode(request).unwrap());
            played += 1;
        }
    }
    assert_eq!(played, 4);
}

#[test]
fn a_video_page_changed_since_its_poster_or_left_while_starting_does_not_play() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), Container::Mp4, |_| {});
    let worker = page_worker(true);
    let book = Book::open(&path, &mut Registry::default(), shown_by(&worker)).unwrap();
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let program = PathBuf::from(env!("CARGO_BIN_EXE_lt-media-worker"));

    let left = StreamCancel::default();
    left.cancel();
    assert!(page.prepare_video(program.clone(), &left).is_err());

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut file, b"edited").unwrap();
    drop(file);
    let changed = page
        .prepare_video(program, &StreamCancel::default())
        .unwrap_err();
    assert!(
        matches!(
            changed,
            lt_format_host::book::VideoStartError::Source(BookError::Changed)
        ),
        "{changed:?}"
    );
}
