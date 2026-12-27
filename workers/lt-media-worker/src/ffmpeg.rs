//! The direct FFmpeg backend: libavformat, libavcodec, libswscale and
//! libswresample driven by the worker's own threads.
//!
//! One demux thread reads packets and routes them to one decoder thread per
//! kind (video, audio, subtitle) through bounded queues. Each decoder thread
//! converts into the host's memory through [`Output`]: pictures to BGRA in a
//! shared-memory slot, audio to interleaved `s16` in the PCM ring, subtitles
//! to plain-text cues.
//!
//! # Seeks
//!
//! A seek or track change is a [`Request`]. The demuxer takes only the
//! newest one, so a storm of seeks costs one restart. It empties the queues,
//! leaves a flush marker in each (a new *serial*) and seeks the container to
//! the keyframe at or before the target. Decoders flush their codecs at the
//! marker and then, for an exact seek, decode forward and discard everything
//! that ends before the target, so the first picture delivered is the one
//! covering it and the first audio starts at it. Every unit of output carries
//! the generation of the request that produced it; [`Output`] drops any that
//! is no longer current.
//!
//! # Queue bounds and deadlock
//!
//! Audio drives the host's clock, so video decoding must never wait for
//! audio that the demuxer cannot reach. The demuxer blocks on a full queue
//! only while that stream's decoder is itself blocked on the host. If the
//! video queue were full while the audio queue was empty, the clock would
//! stop and nothing could move. That cannot happen while the container
//! interleaves its streams within the smaller queue's capacity: the video
//! queue holds [`VIDEO_BOUNDS`] and the audio queue [`AUDIO_BOUNDS`], which
//! at 30 fps and 21 ms audio packets cover ten seconds or more of
//! interleave, against the tens to hundreds of milliseconds real muxers use.
//!
//! # Pictures, rates and subtitles
//!
//! Frames arrive with square pixels and the container's display matrix
//! applied, so a turned phone clip is upright; HDR and BT.2020 pictures are
//! tone- and gamut-mapped to sRGB unless the host asked for the source's own
//! colour ([`picture`]). Playback rates from 0.25× to 4× time-stretch the
//! audio with its pitch kept ([`tempo`]). Subtitle tracks deliver text cues
//! or straight-alpha bitmap cues.
//!
//! # Pages
//!
//! [`VideoProvider`] serves the same containers over `lt:format`: a video
//! opens as a page that shows its poster, one keyframe decoded and
//! converted like the stream's pictures, and starts nothing else.
//!
//! # Not supported
//!
//! Selecting another video track.

mod audio;
mod bitmap;
mod colour;
mod convert;
mod demux;
mod hw;
mod meta;
mod orient;
mod page;
pub mod picture;
mod poster;
mod queue;
mod subtitle;
pub mod tempo;
mod units;
mod video;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};
use std::thread::JoinHandle;

use ffmpeg_next::format::context::StreamIo;
use ffmpeg_next::format::stream::Disposition;
use ffmpeg_next::{Dictionary, Error as FfError, Packet, codec, format, media};
use lt_format_api::ProviderError;
use lt_format_api::stream::{
    ColourInfo, ColourOutput, ColourTarget, MediaDetails, MediaInfo, SeekMode, StreamCaps,
    SubtitleDetails, TrackInfo, TrackKind,
};
use lt_source::{ByteSource, ReadAtCursor};

use crate::backend::Backend;
pub use crate::backend::{HwFallback, HwPolicy, HwStatus};
use crate::output::Output;
pub use page::{PROVIDER_ID, VideoProvider};
use picture::Pictures;
use queue::{BoundedQueue, Bounds};

/// The video queue: ten seconds of 60 fps packets, or 32 MiB.
pub const VIDEO_BOUNDS: Bounds = Bounds {
    items: 600,
    bytes: 32 << 20,
};

/// The audio queue: about ten seconds of 21 ms packets, or 8 MiB.
pub const AUDIO_BOUNDS: Bounds = Bounds {
    items: 512,
    bytes: 8 << 20,
};

/// The subtitle queue. Cues are tiny and the consumer never blocks.
const SUBTITLE_BOUNDS: Bounds = Bounds {
    items: 256,
    bytes: 1 << 20,
};

/// Size of the buffer FFmpeg reads the source through.
const IO_BUFFER: usize = 64 << 10;

/// Consecutive unreadable packets after which the stream is declared corrupt.
const MAX_CONSECUTIVE_BAD_PACKETS: u32 = 64;

/// Most pixels a decoded picture may have, 16384 × 16384, past 8K both
/// ways. A decoder refuses a larger frame before allocating it, so a
/// hostile size cannot run the worker out of its address-space cap.
const MAX_PIXELS: i64 = 16_384 * 16_384;

/// Applies [`MAX_PIXELS`] to a video decoder's context before it opens.
fn limit_pixels(context: &mut codec::Context) {
    // SAFETY: the context is allocated and not yet opened, which is when
    // this field may be set.
    unsafe { (*context.as_mut_ptr()).max_pixels = MAX_PIXELS };
}

/// Configures a CPU software decoder context before it opens: every codec
/// thread the machine offers, with both frame and slice parallelism.
fn configure_software_threads(context: &mut codec::Context) {
    // SAFETY: the context is allocated and not yet opened, which is when
    // these fields may be set.
    unsafe {
        let raw = context.as_mut_ptr();
        (*raw).thread_count = 0;
        (*raw).thread_type = ffmpeg_next::ffi::FF_THREAD_FRAME | ffmpeg_next::ffi::FF_THREAD_SLICE;
    }
}

/// A stream the decoder threads can open: codec parameters and time base.
#[derive(Clone)]
struct Track {
    index: usize,
    parameters: codec::Parameters,
    time_base: (i32, i32),
    /// Where the stream ends on the container's timeline (microseconds), when
    /// the container says.
    end_us: Option<i64>,
}

/// What the demuxer tells a decoder, in order with the packets.
enum Item {
    /// Everything before this is obsolete; a new epoch begins.
    Flush(Flush),
    /// One compressed packet of epoch `serial`.
    Packet { serial: u64, packet: Packet },
    /// The container ended in epoch `serial`.
    Eof { serial: u64 },
}

/// The start of an epoch.
#[derive(Clone)]
struct Flush {
    serial: u64,
    generation: u32,
    target_us: i64,
    exact: bool,
    /// The stream this decoder should now decode; `None` turns it off.
    track: Option<Track>,
}

/// A restart: a seek or a track change.
#[derive(Clone, Copy, Debug)]
struct Request {
    generation: u32,
    target_us: i64,
    exact: bool,
    audio: Option<usize>,
    subtitle: Option<usize>,
}

/// Tells the host a generation has ended once every consumer of the epoch
/// has drained.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    serial: u64,
    generation: u32,
    left: usize,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn arm(&self, serial: u64, generation: u32, consumers: usize) {
        *self.lock() = GateState {
            serial,
            generation,
            left: consumers,
        };
    }

    /// One consumer finished epoch `serial`; returns the generation when it
    /// was the last.
    fn done(&self, serial: u64) -> Option<u32> {
        let mut state = self.lock();
        if state.serial != serial || state.left == 0 {
            return None;
        }
        state.left -= 1;
        (state.left == 0).then_some(state.generation)
    }
}

/// What the threads share.
struct Shared {
    output: Output,
    /// Playback rate times 1000; audio picks it up at each restart.
    rate: AtomicU32,
    stop: AtomicBool,
    /// A request is waiting; blocked producers give up.
    pending: AtomicBool,
    request: Mutex<Option<Request>>,
    requested: Condvar,
    video: BoundedQueue<Item>,
    audio: BoundedQueue<Item>,
    subtitle: BoundedQueue<Item>,
    gate: Gate,
    flush_gate: Gate,
}

impl Shared {
    fn rate_milli(&self) -> u32 {
        self.rate.load(Ordering::Acquire)
    }

    fn flushed(&self, serial: u64) {
        if let Some(generation) = self.flush_gate.done(serial) {
            self.output.flush_complete(generation);
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.output.is_shutdown()
    }

    fn request(&self) -> MutexGuard<'_, Option<Request>> {
        self.request.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces any waiting request with `request`.
    fn post(&self, request: Request) {
        *self.request() = Some(request);
        self.pending.store(true, Ordering::Release);
        self.video.wake();
        self.audio.wake();
        self.subtitle.wake();
        self.requested.notify_all();
    }

    fn take_request(&self) -> Option<Request> {
        if !self.pending.load(Ordering::Acquire) {
            return None;
        }
        let mut slot = self.request();
        self.pending.store(false, Ordering::Release);
        slot.take()
    }

    /// Waits until a request arrives or the stream stops.
    fn wait_for_request(&self) {
        let mut slot = self.request();
        while slot.is_none() && !self.stopping() {
            slot = self
                .requested
                .wait_timeout(slot, std::time::Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn shut(&self) {
        self.stop.store(true, Ordering::Release);
        self.video.close();
        self.audio.close();
        self.subtitle.close();
        self.requested.notify_all();
    }
}

/// Everything `open` learned that `bind` needs.
struct Opened {
    input: format::context::Input,
    start_us: i64,
    video: Option<VideoStream>,
    tracks: Vec<(TrackKind, Track)>,
    default_audio: Option<usize>,
    seekable: bool,
}

struct VideoStream {
    track: Track,
    frame_rate: (i32, i32),
    /// Turn, square pixels and colour of its pictures.
    pictures: picture::Track,
}

/// The FFmpeg backend.
pub struct Ffmpeg {
    opened: Option<Opened>,
    running: Option<Running>,
    hw: HwPolicy,
    hw_status: Option<Arc<Mutex<HwStatus>>>,
    details: Option<MediaDetails>,
    /// Playback rate times 1000.
    rate: u32,
    colour: ColourTarget,
}

impl Default for Ffmpeg {
    fn default() -> Self {
        Self::new(HwPolicy::default())
    }
}

impl Ffmpeg {
    /// Creates an FFmpeg backend configured with `hw`.
    #[must_use]
    pub fn new(hw: HwPolicy) -> Self {
        Self {
            opened: None,
            running: None,
            hw,
            hw_status: None,
            details: None,
            rate: 1000,
            colour: ColourTarget::default(),
        }
    }

    /// The configured hardware decode policy.
    #[must_use]
    pub const fn hw_policy(&self) -> &HwPolicy {
        &self.hw
    }

    /// The active video decode status once bound, including any fallback to
    /// software decoding; `None` before `bind` or for audio-only media.
    #[must_use]
    pub fn hw_status(&self) -> Option<HwStatus> {
        self.hw_status.as_ref().map(|status| {
            status
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    }
}

struct Running {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    /// The tracks the decoders are following.
    audio: Option<usize>,
    subtitle: Option<usize>,
    kinds: Vec<(TrackKind, usize)>,
    video_index: Option<usize>,
    audio_enabled: bool,
    seekable: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        // A decoder blocked on a slot or on ring space wakes on the output's
        // shutdown, not on this backend's own flag.
        self.shared.output.shutdown();
        self.shared.shut();
        for thread in self.threads.drain(..) {
            // A decoder thread that panicked has already torn the stream
            // down through the output; there is nothing to add.
            let _ = thread.join();
        }
    }
}

fn init_library() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Failure to initialise only repeats on every later call; the first
        // open then reports the real error.
        let _ = ffmpeg_next::init();
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Error);
    });
}

/// Maps a failure to open or read a container onto the provider's errors.
fn open_error(error: FfError) -> ProviderError {
    match error {
        // Nothing FFmpeg recognises as media, including a file cut before
        // its index.
        FfError::InvalidData | FfError::DemuxerNotFound | FfError::StreamNotFound => {
            ProviderError::Unsupported
        }
        FfError::Eof => ProviderError::Truncated,
        other => ProviderError::Corrupt(other.to_string()),
    }
}

fn kind_of(medium: media::Type) -> Option<TrackKind> {
    match medium {
        media::Type::Video => Some(TrackKind::Video),
        media::Type::Audio => Some(TrackKind::Audio),
        media::Type::Subtitle => Some(TrackKind::Subtitle),
        _ => None,
    }
}

impl Ffmpeg {
    fn restart(
        &mut self,
        generation: u32,
        target_us: i64,
        exact: bool,
    ) -> Result<(), ProviderError> {
        let running = self.running.as_ref().ok_or(ProviderError::SessionExpired)?;
        if !running.seekable {
            return Err(ProviderError::Unsupported);
        }
        running.shared.post(Request {
            generation,
            target_us,
            exact,
            audio: running.audio,
            subtitle: running.subtitle,
        });
        Ok(())
    }
}

/// The demuxers a probe may pick: the six container families and the common
/// audio containers. Any other demuxer a hostile file could name stays
/// closed, including the ones that read further files.
const DEMUXERS: &str = "mov,matroska,avi,asf,mpegts,mpeg,flv,ogg,mp3,aac,flac,wav,ac3,eac3";

/// What lets a demuxer open anything besides the descriptor it was given:
/// nothing. The custom input is the only source, so HLS, DASH and concat
/// playlists cannot reach for files or the network from this worker.
fn input_options() -> Dictionary<'static> {
    let mut options = Dictionary::new();
    options.set("protocol_whitelist", "lt-none");
    options.set("format_whitelist", DEMUXERS);
    options
}

/// A container opened for decoding, and what it holds.
struct Container {
    opened: Opened,
    info: MediaInfo,
    details: MediaDetails,
}

/// Opens `source` through a custom IO context over its positional reads,
/// so a file, a span of an archive or bytes in memory open alike, and
/// describes its tracks.
fn open_container(
    source: Arc<dyn ByteSource>,
    name_hint: Option<&str>,
) -> Result<Container, ProviderError> {
    init_library();
    let length = source.len();
    let io = StreamIo::from_read_seek_with_capacity(ReadAtCursor::new(source), IO_BUFFER)
        .map_err(open_error)?;
    let input =
        format::input_from_stream(io, name_hint, Some(input_options())).map_err(open_error)?;
    let mut tracks = Vec::new();
    let mut infos = Vec::new();
    let mut subtitles = Vec::new();
    let mut picture_starts = Vec::new();
    for stream in input.streams() {
        let parameters = stream.parameters();
        let Some(kind) = kind_of(parameters.medium()) else {
            continue;
        };
        let disposition = stream.disposition();
        if disposition.contains(Disposition::ATTACHED_PIC) {
            continue;
        }
        let time_base = stream.time_base();
        let track = Track {
            index: stream.index(),
            parameters: parameters.clone(),
            time_base: (time_base.numerator(), time_base.denominator()),
            end_us: units::stream_end_us(
                stream.start_time(),
                stream.duration(),
                time_base.numerator(),
                time_base.denominator(),
            ),
        };
        if kind == TrackKind::Video {
            picture_starts.extend(units::to_us(
                stream.start_time(),
                time_base.numerator(),
                time_base.denominator(),
            ));
        }
        let metadata = stream.metadata();
        let id = u32::try_from(stream.index()).unwrap_or(u32::MAX);
        if kind == TrackKind::Subtitle {
            subtitles.push(SubtitleDetails {
                track: id,
                form: meta::subtitle_form(parameters.id()),
            });
        }
        infos.push(TrackInfo {
            kind,
            id,
            codec: parameters.id().name().to_owned(),
            language: metadata.get("language").map(str::to_owned),
            title: metadata.get("title").map(str::to_owned),
            default: disposition.contains(Disposition::DEFAULT),
        });
        tracks.push((kind, track));
    }
    let best_video = input.streams().best(media::Type::Video);
    let video = best_video.as_ref().and_then(|stream| {
        tracks
            .iter()
            .find(|(kind, track)| *kind == TrackKind::Video && track.index == stream.index())
            .map(|(_, track)| {
                // SAFETY: the parameters are owned by `track`, valid here.
                let (details, aspect) = unsafe {
                    let raw = track.parameters.as_ptr();
                    (
                        meta::video_details(raw, u32::try_from(track.index).unwrap_or(u32::MAX)),
                        (
                            (*raw).sample_aspect_ratio.num,
                            (*raw).sample_aspect_ratio.den,
                        ),
                    )
                };
                let rate = stream.avg_frame_rate();
                (
                    VideoStream {
                        track: track.clone(),
                        frame_rate: (rate.numerator(), rate.denominator()),
                        pictures: picture::Track {
                            orientation: details.orientation,
                            sample_aspect: aspect,
                            colour: details.colour,
                            hdr: details.hdr,
                        },
                    },
                    details,
                )
            })
    });
    let (video, video_details) = video.unzip();
    let (width, height) = video_details.as_ref().map_or((0, 0), |details| {
        (details.coded_width, details.coded_height)
    });
    let best_audio = input.streams().best(media::Type::Audio);
    let default_audio = best_audio.as_ref().map(|stream| stream.index());
    let default_audio =
        default_audio.filter(|index| tracks.iter().any(|(_, track)| track.index == *index));
    // SAFETY: the format context is valid for as long as `input` is.
    let (start_us, container_duration, seekable) = unsafe {
        let raw = input.as_ptr();
        let start = units::playback_start_us((*raw).start_time, picture_starts);
        let seekable = !(*raw).pb.is_null() && (*(*raw).pb).seekable != 0;
        (start, (*raw).duration, seekable)
    };
    if tracks.is_empty() {
        return Err(ProviderError::Unsupported);
    }
    let info = MediaInfo {
        container: input.format().name().to_owned(),
        duration_us: (container_duration != units::NO_PTS && container_duration > 0)
            .then_some(container_duration),
        width,
        height,
        frame_rate_milli: video.as_ref().map_or(0, |video| {
            units::rate_milli(video.frame_rate.0, video.frame_rate.1)
        }),
        seekable: seekable && length.is_some(),
        tracks: infos,
    };
    let seekable = info.seekable;
    Ok(Container {
        opened: Opened {
            input,
            start_us,
            video,
            tracks,
            default_audio,
            seekable,
        },
        info,
        details: MediaDetails {
            video: video_details,
            subtitles,
        },
    })
}

impl Backend for Ffmpeg {
    fn library(&self) -> String {
        // SAFETY: avformat_version has no preconditions.
        let version = unsafe { ffmpeg_next::ffi::avformat_version() };
        format!(
            "ffmpeg libavformat {}.{}.{}",
            version >> 16,
            (version >> 8) & 0xff,
            version & 0xff
        )
    }

    fn open(
        &mut self,
        source: Arc<dyn ByteSource>,
        name_hint: Option<&str>,
    ) -> Result<MediaInfo, ProviderError> {
        let container = open_container(source, name_hint)?;
        self.hw_status = None;
        self.details = Some(container.details);
        self.opened = Some(container.opened);
        Ok(container.info)
    }

    fn bind(&mut self, caps: &StreamCaps, output: Output) -> Result<(), ProviderError> {
        let opened = self.opened.take().ok_or(ProviderError::SessionExpired)?;
        let audio_format = caps.audio;
        let shared = Arc::new(Shared {
            output,
            rate: AtomicU32::new(self.rate),
            stop: AtomicBool::new(false),
            pending: AtomicBool::new(false),
            request: Mutex::new(None),
            requested: Condvar::new(),
            video: BoundedQueue::new(VIDEO_BOUNDS),
            audio: BoundedQueue::new(AUDIO_BOUNDS),
            subtitle: BoundedQueue::new(SUBTITLE_BOUNDS),
            gate: Gate::default(),
            flush_gate: Gate::default(),
        });
        let layout = *shared.output.layout();
        let audio_index = audio_format.and(opened.default_audio);
        let kinds: Vec<(TrackKind, usize)> = opened
            .tracks
            .iter()
            .map(|(kind, track)| (*kind, track.index))
            .collect();
        let video_index = opened.video.as_ref().map(|video| video.track.index);
        let mut threads = Vec::new();
        let spawn = |name: &str, body: Box<dyn FnOnce() + Send>| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn(body)
                .map_err(|error| ProviderError::Corrupt(format!("thread start: {error}")))
        };
        if let Some(stream) = &opened.video {
            let opened_decoder = video::open(&stream.track, &self.hw)?;
            let status = Arc::new(Mutex::new(opened_decoder.status.clone()));
            self.hw_status = Some(Arc::clone(&status));
            let config = video::Config {
                opened: opened_decoder,
                track: stream.track.clone(),
                hw_status: status,
                time_base: stream.track.time_base,
                start_us: opened.start_us,
                max_box: (layout.max_width(), layout.max_height()),
                max_fps: caps.max_fps,
                frame_rate: stream.frame_rate,
                pictures: Pictures::new(stream.pictures, self.colour),
            };
            let shared = Arc::clone(&shared);
            threads.push(spawn(
                "lt-ffmpeg-video",
                Box::new(move || video::run(&shared, config)),
            )?);
        }
        if let Some(format) = audio_format {
            let shared = Arc::clone(&shared);
            let start_us = opened.start_us;
            threads.push(spawn(
                "lt-ffmpeg-audio",
                Box::new(move || audio::run(&shared, format, start_us)),
            )?);
        }
        {
            let shared = Arc::clone(&shared);
            let start_us = opened.start_us;
            let canvas = self
                .details
                .as_ref()
                .and_then(|details| details.video)
                .map_or((0, 0), |video| (video.coded_width, video.coded_height));
            threads.push(spawn(
                "lt-ffmpeg-subtitle",
                Box::new(move || subtitle::run(&shared, start_us, canvas)),
            )?);
        }
        let plan = demux::Plan {
            tracks: opened
                .tracks
                .iter()
                .map(|(_, track)| (track.index, track.clone()))
                .collect(),
            start_us: opened.start_us,
            video_index,
            audio_thread: audio_format.is_some(),
        };
        let demux_shared = Arc::clone(&shared);
        let input = opened.input;
        threads.push(spawn(
            "lt-ffmpeg-demux",
            Box::new(move || demux::run(&demux_shared, input, &plan)),
        )?);
        shared.post(Request {
            generation: 0,
            target_us: 0,
            exact: false,
            audio: audio_index,
            subtitle: None,
        });
        self.running = Some(Running {
            shared,
            threads,
            audio: audio_index,
            subtitle: None,
            kinds,
            video_index,
            audio_enabled: audio_format.is_some(),
            seekable: opened.seekable,
        });
        Ok(())
    }

    fn play(&mut self) {}

    fn pause(&mut self) {}

    fn seek(&mut self, generation: u32, pts_us: i64, mode: SeekMode) -> Result<(), ProviderError> {
        self.restart(generation, pts_us, mode == SeekMode::Exact)
    }

    fn set_rate(&mut self, milli: u32) -> Result<(), ProviderError> {
        // The audio thread adopts the rate at the restart the host sends
        // next, so no PCM queued at the old rate is relabelled.
        self.rate = milli;
        if let Some(running) = &self.running {
            running.shared.rate.store(milli, Ordering::Release);
        }
        Ok(())
    }

    fn confinable(&self) -> bool {
        true
    }

    fn details(&self) -> Result<MediaDetails, ProviderError> {
        self.details.clone().ok_or(ProviderError::SessionExpired)
    }

    fn set_colour(&mut self, target: ColourTarget) -> Result<ColourOutput, ProviderError> {
        let details = self.details.as_ref().ok_or(ProviderError::SessionExpired)?;
        self.colour = target;
        Ok(details.video.map_or(
            ColourOutput {
                colour: ColourInfo::SRGB,
                tone_map: None,
            },
            |video| picture::negotiate(target, video.colour, video.hdr.as_ref()),
        ))
    }

    fn select_track(
        &mut self,
        generation: u32,
        kind: TrackKind,
        id: Option<u32>,
        pts_us: i64,
    ) -> Result<(), ProviderError> {
        let running = self.running.as_mut().ok_or(ProviderError::SessionExpired)?;
        let chosen = match id {
            None => None,
            Some(id) => {
                let index = usize::try_from(id).map_err(|_| ProviderError::Unsupported)?;
                let known = running
                    .kinds
                    .iter()
                    .any(|(known_kind, known_index)| *known_kind == kind && *known_index == index);
                if !known {
                    return Err(ProviderError::Unsupported);
                }
                Some(index)
            }
        };
        match kind {
            TrackKind::Video if chosen == running.video_index => {}
            TrackKind::Video => return Err(ProviderError::Unsupported),
            // A muted stream has no audio thread; its choice is moot.
            TrackKind::Audio if !running.audio_enabled => {}
            TrackKind::Audio => running.audio = chosen,
            TrackKind::Subtitle => running.subtitle = chosen,
        }
        self.restart(generation, pts_us, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_decoders_refuse_pictures_past_the_pixel_cap() {
        init_library();
        let mut context = codec::Context::new();
        limit_pixels(&mut context);
        // SAFETY: the context is this test's own.
        assert_eq!(unsafe { (*context.as_ptr()).max_pixels }, 16_384 * 16_384);
    }

    #[test]
    fn the_default_hardware_policy_is_software() {
        assert_eq!(HwPolicy::default(), HwPolicy::Software);
        let backend = Ffmpeg::default();
        assert_eq!(backend.hw_policy(), &HwPolicy::Software);
        assert_eq!(backend.hw_status(), None);
        let auto = Ffmpeg::new(HwPolicy::Auto);
        assert_eq!(auto.hw_policy(), &HwPolicy::Auto);
        assert_eq!(auto.hw_status(), None);

        init_library();
        let mut context = codec::Context::new();
        configure_software_threads(&mut context);
        // SAFETY: reads fields of a context this test owns.
        let (threads, kind) = unsafe {
            let raw = context.as_ptr();
            ((*raw).thread_count, (*raw).thread_type)
        };
        assert_eq!(threads, 0);
        assert_eq!(
            kind,
            ffmpeg_next::ffi::FF_THREAD_FRAME | ffmpeg_next::ffi::FF_THREAD_SLICE
        );
    }

    #[test]
    fn container_failures_map_onto_provider_errors() {
        assert_eq!(open_error(FfError::InvalidData), ProviderError::Unsupported);
        assert_eq!(open_error(FfError::Eof), ProviderError::Truncated);
        assert!(matches!(
            open_error(FfError::Exit),
            ProviderError::Corrupt(_)
        ));
    }

    #[test]
    fn only_audio_video_and_subtitle_streams_are_tracks() {
        assert_eq!(kind_of(media::Type::Video), Some(TrackKind::Video));
        assert_eq!(kind_of(media::Type::Audio), Some(TrackKind::Audio));
        assert_eq!(kind_of(media::Type::Subtitle), Some(TrackKind::Subtitle));
        assert_eq!(kind_of(media::Type::Data), None);
        assert_eq!(kind_of(media::Type::Attachment), None);
    }

    #[test]
    fn the_gate_reports_the_generation_once_the_last_consumer_finishes() {
        let gate = Gate::default();
        gate.arm(3, 7, 2);
        assert_eq!(gate.done(2), None, "an older epoch is ignored");
        assert_eq!(gate.done(3), None);
        assert_eq!(gate.done(3), Some(7));
        assert_eq!(gate.done(3), None, "reported only once");
        gate.arm(4, 8, 0);
        assert_eq!(gate.done(4), None);
    }
}
