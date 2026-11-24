//! The libmpv backend: mpv's software render API into host-owned slots.
//!
//! # How it fits the contract
//!
//! The contract wants the host to own the clock and the audio device. libmpv
//! cannot be run that way: its render API is video-only, and audio goes to
//! mpv's own output, which also drives mpv's A/V sync. So this backend runs as
//! `ClockMaster::Worker` (see `lt_format_api::stream`): mpv keeps time, renders each frame when it says it
//! is due, and the worker reports its playback position with
//! [`Output::clock`] about every 20 ms. The host follows that position and
//! shows each frame once the position has reached its timestamp. The host's
//! queue, drops and seek handling still apply to what arrives.
//!
//! Audio never reaches the host in this mode. mpv plays it to `ao=null`
//! (timed, silent) unless `LT_MPV_AUDIO_DEVICE` names a device such as
//! `pulse/agent-test`; the default audio device is never opened.
//!
//! # Seeks and generations
//!
//! mpv seeks are asynchronous and its events are not tagged with the request
//! that caused them. The backend therefore issues one seek at a time and waits
//! for `PLAYBACK_RESTART` before accepting output for that seek's generation;
//! a newer request replaces any request still waiting. Frames rendered while a
//! seek is in flight are consumed without drawing. Playback stays paused
//! until the worker has drawn the position mpv reached on restart.
//!
//! # Frame timestamps
//!
//! The render API does not report a frame's timestamp. The position read just
//! before the render call equals it to within a millisecond while playing and
//! can be one frame early for the first two frames after a start or seek; the
//! first frame of an exact seek is labelled with the target instead. Read
//! after a blocking render, the position is a frame too late.
//!
//! # Why not host-owned audio
//!
//! Spike E tried to make mpv yield PCM to the host ring, so the host could
//! own the clock. `ao=pcm` with `ao-pcm-file` on a pipe, `ao-pcm-waveheader=no`
//! and the global `untimed` option does make mpv pull-driven: a 10 s clip
//! played in 10.0 s, 5.0 s and 16.0 s against a consumer reading 1x, 2x and
//! 0.6x real time, with `avsync` steady at about -30 ms. Three problems stop it
//! short of the contract, so it is not implemented:
//!
//! - the pipe carries no markers, so after a seek the stale PCM cannot be told
//!   from new PCM better than one pipe buffer (at least 4 KiB, about 21 ms,
//!   and 64 KiB by default);
//! - frame timestamps are known only to within a frame at seeks (above), and
//!   any error there is a direct A/V offset once the host clock rules;
//! - without `untimed` the pcm output runs against mpv's own timer, which
//!   drifts from the device clock the host plays to.
//!
//! # Unsupported
//!
//! `max_fps` is not applied: mpv decides which frames to render and the host
//! drops what it cannot show. Video track selection is not supported.

mod fit;
mod handle;
mod seek;
mod stream_cb;
mod value;

use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lt_format_api::ProviderError;
use lt_format_api::stream::{FrameMeta, MediaInfo, SeekMode, StreamCaps, TrackKind};
use lt_source::ByteSource;

use crate::backend::Backend;
use crate::output::Output;
use handle::{
    EndReason, Event, Handle, MpvError, PendingPicture, RenderContext, UPDATE_FRAME, Wake,
};
use seek::{Request, Seeks};
use value::{Track, Value, parse_tracks};

/// The scheme mpv is told to load, backed by the source passed to `open`.
const PROTOCOL: &str = "ltsrc";

/// Options that keep a user's mpv configuration, scripts and keyboard out of
/// the worker and stop mpv from reaching for a window, a terminal or files
/// next to the media. Every name must exist: libmpv rejects unknown ones.
const OPTIONS: &[(&str, &str)] = &[
    ("config", "no"),
    ("load-scripts", "no"),
    ("load-stats-overlay", "no"),
    ("load-osd-console", "no"),
    ("osc", "no"),
    ("osd-level", "0"),
    ("input-default-bindings", "no"),
    ("input-vo-keyboard", "no"),
    ("input-terminal", "no"),
    ("terminal", "no"),
    ("ytdl", "no"),
    ("autoload-files", "no"),
    ("sub-auto", "no"),
    ("audio-file-auto", "no"),
    ("access-references", "no"),
    ("force-window", "no"),
    ("vo", "libmpv"),
    ("hwdec", "no"),
    ("keep-open", "yes"),
    ("pause", "yes"),
    ("sid", "no"),
    ("sub-visibility", "no"),
    ("audio-display", "no"),
    ("cache", "no"),
    ("demuxer-max-bytes", "32MiB"),
    ("demuxer-max-back-bytes", "16MiB"),
];

/// Names the one audio device mpv may open; without it audio goes nowhere.
const AUDIO_DEVICE_ENV: &str = "LT_MPV_AUDIO_DEVICE";

/// How long a file may take to load.
const LOAD_DEADLINE: Duration = Duration::from_secs(30);

/// How often the position is reported.
const CLOCK_PERIOD: Duration = Duration::from_millis(20);

/// `observe` ids.
const OBSERVE_SUBTITLE: u64 = 1;
const OBSERVE_EOF: u64 = 2;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Maps a load failure to the host's typed errors.
fn map_error(error: MpvError, log: &str) -> ProviderError {
    const NOTHING_TO_PLAY: i32 = -16;
    const UNKNOWN_FORMAT: i32 = -17;
    const UNSUPPORTED: i32 = -18;
    const NOMEM: i32 = -2;
    match error.0 {
        NOTHING_TO_PLAY | UNKNOWN_FORMAT | UNSUPPORTED => ProviderError::Unsupported,
        NOMEM => ProviderError::LimitExceeded(lt_format_api::Limit::Memory),
        _ if log.is_empty() => ProviderError::Corrupt(error.to_string()),
        _ => ProviderError::Corrupt(format!("{error}: {log}")),
    }
}

/// The player and everything that must outlive its threads, in drop order:
/// the renderer, then the player, then the stream callbacks' user data.
struct Player {
    render: RenderContext,
    handle: Handle,
    _protocol: Box<stream_cb::Registered>,
    /// Raised by libmpv's update callback; the render thread waits on it.
    wake: Arc<Wake>,
}

/// A handle with the stream registration it calls into, from the moment the
/// registration exists. Fields drop in order, so the handle is destroyed (and
/// mpv stops calling the callbacks) before their user data is freed, on every
/// way out of `open`, not only the one that builds a [`Player`].
struct Opening {
    handle: Handle,
    protocol: Box<stream_cb::Registered>,
}

/// What `open` learned.
struct Loaded {
    info: MediaInfo,
    tracks: Vec<Track>,
}

fn url_for(name_hint: Option<&str>) -> String {
    // The extension helps mpv's format probing when content is ambiguous.
    let extension = name_hint
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension)
        .filter(|extension| {
            !extension.is_empty()
                && extension.len() <= 8
                && extension.chars().all(|c| c.is_ascii_alphanumeric())
        });
    match extension {
        Some(extension) => format!("{PROTOCOL}://media/file.{extension}"),
        None => format!("{PROTOCOL}://media/file"),
    }
}

fn configure(handle: &Handle) -> Result<(), MpvError> {
    for (name, value) in OPTIONS {
        handle.set_option(name, value)?;
    }
    match std::env::var(AUDIO_DEVICE_ENV) {
        Ok(device) if !device.is_empty() => {
            handle.set_option("ao", "pulse")?;
            handle.set_option("audio-device", &device)?;
            handle.set_option("audio-fallback-to-null", "yes")?;
        }
        _ => handle.set_option("ao", "null")?,
    }
    Ok(())
}

/// Reads the facts `MediaInfo` needs once a file is loaded.
fn describe(handle: &Handle) -> Loaded {
    let tracks = handle
        .property("track-list")
        .map(|list| parse_tracks(&list))
        .unwrap_or_default();
    let video = tracks
        .iter()
        .find(|track| track.info.kind == TrackKind::Video);
    let container = handle
        .property("file-format")
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let duration_us = handle
        .number("duration")
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(seconds_to_us);
    let seekable = handle
        .property("seekable")
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    Loaded {
        info: MediaInfo {
            container,
            duration_us,
            width: video.map_or(0, |track| track.width),
            height: video.map_or(0, |track| track.height),
            frame_rate_milli: video.map_or(0, |track| fps_to_milli(track.fps)),
            seekable,
            tracks: tracks.iter().map(|track| track.info.clone()).collect(),
        },
        tracks,
    }
}

#[allow(clippy::cast_possible_truncation)] // Media times are far below 2^63 microseconds.
fn seconds_to_us(seconds: f64) -> i64 {
    (seconds * 1_000_000.0).round() as i64
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Frame rates are small and positive.
fn fps_to_milli(fps: f64) -> u32 {
    if fps.is_finite() && fps > 0.0 {
        (fps * 1000.0).round() as u32
    } else {
        0
    }
}

struct Shared {
    player: Arc<Player>,
    output: Output,
    tracks: Vec<Track>,
    stop: AtomicBool,
    playback: Mutex<Playback>,
    seeks: Mutex<Seeks>,
    max_width: u32,
    max_height: u32,
    stride: usize,
    fallback: (u32, u32),
    frame_duration_us: i64,
}

#[derive(Default)]
struct Playback {
    playing: bool,
    held_for_seek: bool,
}

impl Shared {
    fn handle(&self) -> &Handle {
        &self.player.handle
    }

    fn request(&self, request: Request) {
        lock(&self.seeks).request(request);
        self.player.wake.notify();
    }

    fn set_paused(&self, paused: bool) -> Result<(), MpvError> {
        self.handle()
            .set_property("pause", if paused { "yes" } else { "no" })
    }

    fn set_playing(&self, playing: bool) {
        let mut playback = lock(&self.playback);
        playback.playing = playing;
        if !playback.held_for_seek {
            // A refusal means the player is already shutting down.
            let _ = self.set_paused(!playing);
        }
    }

    /// libmpv renders its pending picture ahead of its cached one. The seek
    /// must stay paused until the target is copied out of the renderer.
    fn hold_for_seek(&self, hold: bool) -> Result<(), MpvError> {
        let mut playback = lock(&self.playback);
        if playback.held_for_seek == hold {
            return Ok(());
        }
        self.set_paused(hold || !playback.playing)?;
        playback.held_for_seek = hold;
        Ok(())
    }

    /// Whether output of the current generation may be sent.
    fn accepting(&self) -> Option<u32> {
        let generation = self.output.generation();
        lock(&self.seeks).accepts(generation).then_some(generation)
    }

    /// The size frames are rendered at: the display size libmpv reports once
    /// a frame exists, scaled down into the bound box.
    fn frame_size(&self) -> (u32, u32) {
        let dimension = |name| {
            self.handle()
                .number(name)
                .filter(|value| value.is_finite() && *value >= 1.0)
        };
        let (width, height) = match (dimension("dwidth"), dimension("dheight")) {
            (Some(width), Some(height)) => (
                seconds_to_us(width) / 1_000_000,
                seconds_to_us(height) / 1_000_000,
            ),
            _ => (i64::from(self.fallback.0), i64::from(self.fallback.1)),
        };
        fit::fit(
            u32::try_from(width).unwrap_or(1),
            u32::try_from(height).unwrap_or(1),
            self.max_width,
            self.max_height,
        )
    }

    /// The playback position, in microseconds.
    fn position_us(&self) -> Option<i64> {
        self.handle()
            .number("time-pos")
            .filter(|seconds| seconds.is_finite())
            .map(seconds_to_us)
    }

    /// Sends the pending seek to mpv, if none is in flight.
    fn issue_pending_seek(&self) {
        let Some(request) = lock(&self.seeks).next_to_send() else {
            return;
        };
        #[allow(clippy::cast_precision_loss)] // Seek targets are far below 2^53 us.
        let target = format!("{:.6}", (request.pts_us.max(0) as f64) / 1_000_000.0);
        let flags = match request.mode {
            SeekMode::Exact => "absolute+exact",
            SeekMode::Keyframe => "absolute+keyframes",
        };
        if self.hold_for_seek(true).is_err()
            || self.handle().command(&["seek", &target, flags]).is_err()
        {
            self.output.fail(ProviderError::Unsupported);
        }
    }

    /// Applies every event mpv has queued, in order. Frames are judged only
    /// after this, so an event queued before a frame is known to the judge.
    fn drain_events(&self) {
        loop {
            match self.handle().wait_event(Duration::ZERO) {
                Event::None => return,
                Event::Seek => lock(&self.seeks).on_seek_started(),
                Event::PlaybackRestart => {
                    let ready = lock(&self.seeks).on_restart();
                    if ready {
                        // mpv waits for its first post-seek frame to pass
                        // through the renderer before announcing restart.
                        // That picture can now be redrawn from its cache.
                        self.deliver(true);
                        if !lock(&self.seeks).has_pending() && self.hold_for_seek(false).is_err() {
                            self.output.fail(ProviderError::Unsupported);
                        }
                    }
                }
                Event::Property {
                    id: OBSERVE_EOF,
                    value,
                } => {
                    if value.as_bool() == Some(true) {
                        lock(&self.seeks).on_end_of_file();
                    }
                }
                Event::Property {
                    id: OBSERVE_SUBTITLE,
                    value,
                } => self.send_cue(&value),
                Event::EndFile(EndReason::Error(error)) => {
                    self.output.fail(map_error(error, ""));
                }
                Event::Shutdown => self.stop.store(true, Ordering::Release),
                _ => {}
            }
        }
    }

    fn send_cue(&self, value: &Value) {
        let Some(text) = value.as_str().filter(|text| !text.is_empty()) else {
            return;
        };
        let Some(generation) = self.accepting() else {
            return;
        };
        let times = |name| self.handle().number(name).map(seconds_to_us);
        if let (Some(start), Some(end)) = (times("sub-start"), times("sub-end")) {
            self.output
                .subtitle(generation, start, end, text.to_owned());
        }
    }

    /// Renders the frame mpv has ready into a slot and hands it to the host,
    /// or consumes it without drawing when its output could not be sent.
    fn deliver(&self, restarted: bool) {
        let player = &self.player;
        let consume = || {
            // Consuming a frame cannot fail in a way that matters: the next
            // update says whether another is waiting.
            let _ = player.render.render(None, 1, 1, 4, false);
        };
        if !restarted {
            match player.render.pending_picture() {
                PendingPicture::Empty => return,
                PendingPicture::Repeat => {
                    consume();
                    return;
                }
                PendingPicture::New => {}
            }
        }
        let Some(generation) = self.accepting() else {
            consume();
            return;
        };
        // libmpv does not say which timestamp a rendered frame has. Its
        // position read before the render call is the frame's timestamp to
        // within a millisecond while playing (measured over 232 frames); read
        // after a blocking render it has already moved on by one frame.
        let position = self.position_us();
        let Ok(slot) = self.output.acquire_slot(generation) else {
            consume();
            return;
        };
        let (width, height) = self.frame_size();
        let stride = self.stride;
        let first = lock(&self.seeks).take_first_frame();
        // The first frame after a seek is shown at once; the rest wait for
        // the moment mpv would display them, which is what paces the stream.
        let needs_signature = lock(&self.seeks).needs_signature();
        let rendered = self.output.write_slot(slot, |bytes| {
            player
                .render
                .render(Some(bytes), width, height, stride, first.is_none())
                .map(|()| {
                    for row in bytes.chunks_mut(stride).take(height as usize) {
                        fit::force_opaque(&mut row[..width as usize * 4]);
                    }
                    needs_signature.then(|| fit::signature(bytes, stride, width, height))
                })
        });
        let signature = match rendered {
            Ok(signature) => signature,
            Err(error) => {
                self.output.abandon_slot(slot);
                self.output.fail(ProviderError::Corrupt(error.to_string()));
                return;
            }
        };
        // A frame shown again as playback resumes is not sent twice.
        if let Some(signature) = signature
            && lock(&self.seeks).is_replay(signature)
        {
            self.output.abandon_slot(slot);
            return;
        }
        // The first frame of an exact seek is labelled with its target; the
        // first frames after a start or a seek can read one frame early.
        let pts_us = lock(&self.seeks).label(first, position);
        self.output.count(1, 0);
        self.output.frame_ready(FrameMeta {
            generation,
            slot,
            pts_us,
            duration_us: self.frame_duration_us,
            width,
            height,
        });
    }

    fn report_position(&self) {
        if let (Some(generation), Some(position)) = (self.accepting(), self.position_us()) {
            self.output.clock(generation, position);
        }
    }
}

/// The libmpv backend.
#[derive(Default)]
pub struct Mpv {
    loaded: Option<Loaded>,
    run: Option<Run>,
    player: Option<Arc<Player>>,
}

struct Run {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for Mpv {
    fn drop(&mut self) {
        if let Some(mut run) = self.run.take() {
            run.shared.stop.store(true, Ordering::Release);
            run.shared.player.wake.notify();
            for thread in run.threads.drain(..) {
                // A thread that panicked already ended the stream.
                let _ = thread.join();
            }
        }
        // The player drops here: renderer first, then mpv, which waits for
        // its core and so for any stream callback still running.
        self.player = None;
    }
}

impl Backend for Mpv {
    fn library(&self) -> String {
        // SAFETY: `mpv_client_api_version` takes no arguments.
        let version = unsafe { libmpv2_sys::mpv_client_api_version() };
        format!("libmpv client API {}.{}", version >> 16, version & 0xffff)
    }

    fn open(
        &mut self,
        source: Arc<dyn ByteSource>,
        name_hint: Option<&str>,
    ) -> Result<MediaInfo, ProviderError> {
        let setup = |error: MpvError| ProviderError::DependencyMissing(error.to_string());
        let handle = Handle::create().map_err(setup)?;
        configure(&handle).map_err(setup)?;
        let name = CString::new(PROTOCOL).expect("the scheme has no NUL");
        // SAFETY: the handle is valid and the registration is kept in
        // `Opening`, then `Player`, which drop it after the handle.
        let protocol = unsafe { stream_cb::Registered::register(handle.as_ptr(), &name, source) }
            .map_err(|code| setup(MpvError(code)))?;
        let opening = Opening { handle, protocol };
        opening.handle.initialize().map_err(setup)?;
        opening.handle.request_log("error").map_err(setup)?;
        opening
            .handle
            .observe(OBSERVE_SUBTITLE, "sub-text")
            .map_err(setup)?;
        opening
            .handle
            .observe(OBSERVE_EOF, "eof-reached")
            .map_err(setup)?;
        let wake = Arc::new(Wake::default());
        let render = RenderContext::software(&opening.handle, Arc::clone(&wake)).map_err(setup)?;
        opening
            .handle
            .command(&["loadfile", &url_for(name_hint)])
            .map_err(|error| map_error(error, ""))?;
        let loaded = wait_for_load(&opening.handle)?;
        // SAFETY: `Player` keeps `wake` alive past the handle it is
        // registered with, by field order.
        unsafe { opening.handle.set_wakeup(&wake) };
        let info = loaded.info.clone();
        self.loaded = Some(loaded);
        let Opening { handle, protocol } = opening;
        self.player = Some(Arc::new(Player {
            render,
            handle,
            _protocol: protocol,
            wake,
        }));
        Ok(info)
    }

    fn bind(&mut self, _caps: &StreamCaps, output: Output) -> Result<(), ProviderError> {
        let player = self.player.clone().ok_or(ProviderError::SessionExpired)?;
        let loaded = self.loaded.take().ok_or(ProviderError::SessionExpired)?;
        let layout = *output.layout();
        let shared = Arc::new(Shared {
            player,
            output,
            tracks: loaded.tracks,
            stop: AtomicBool::new(false),
            playback: Mutex::default(),
            seeks: Mutex::new(Seeks::starting()),
            max_width: layout.max_width(),
            max_height: layout.max_height(),
            stride: layout.row_stride() as usize,
            fallback: (loaded.info.width.max(1), loaded.info.height.max(1)),
            frame_duration_us: match loaded.info.frame_rate_milli {
                0 => 0,
                milli => 1_000_000_000 / i64::from(milli),
            },
        });
        let spawn = |name: &str, body: fn(&Shared)| {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || body(&shared))
                .map_err(|error| ProviderError::DependencyMissing(error.to_string()))
        };
        let threads = vec![spawn("lt-mpv-pump", pump)?, spawn("lt-mpv-clock", clock)?];
        self.run = Some(Run { shared, threads });
        Ok(())
    }

    fn play(&mut self) {
        if let Some(run) = &self.run {
            lock(&run.shared.seeks).watch_for_replays();
            run.shared.set_playing(true);
        }
    }

    fn pause(&mut self) {
        if let Some(run) = &self.run {
            run.shared.set_playing(false);
        }
    }

    fn seek(&mut self, generation: u32, pts_us: i64, mode: SeekMode) -> Result<(), ProviderError> {
        let run = self.run.as_ref().ok_or(ProviderError::SessionExpired)?;
        run.shared.request(Request {
            generation,
            pts_us,
            mode,
        });
        Ok(())
    }

    fn set_rate(&mut self, milli: u32) -> Result<(), ProviderError> {
        let run = self.run.as_ref().ok_or(ProviderError::SessionExpired)?;
        run.shared
            .handle()
            .set_property("speed", &format!("{:.3}", f64::from(milli) / 1000.0))
            .map_err(|_| ProviderError::Unsupported)
    }

    fn select_track(
        &mut self,
        generation: u32,
        kind: TrackKind,
        id: Option<u32>,
        pts_us: i64,
    ) -> Result<(), ProviderError> {
        let run = self.run.as_ref().ok_or(ProviderError::SessionExpired)?;
        let (property, value) = match (kind, id) {
            (TrackKind::Video, _) => return Err(ProviderError::Unsupported),
            (TrackKind::Audio, None) => ("aid", "no".to_owned()),
            (TrackKind::Subtitle, None) => ("sid", "no".to_owned()),
            (_, Some(id)) => {
                let track = run
                    .shared
                    .tracks
                    .iter()
                    .find(|track| track.info.kind == kind && track.info.id == id)
                    .ok_or(ProviderError::Unsupported)?;
                let property = if kind == TrackKind::Audio {
                    "aid"
                } else {
                    "sid"
                };
                (property, track.mpv_id.to_string())
            }
        };
        run.shared
            .handle()
            .set_property(property, &value)
            .map_err(|_| ProviderError::Unsupported)?;
        // Changing a track restarts the stream like a seek to the same time.
        run.shared.request(Request {
            generation,
            pts_us,
            mode: SeekMode::Exact,
        });
        Ok(())
    }
}

/// Waits for mpv to finish loading, collecting its last error line.
fn wait_for_load(handle: &Handle) -> Result<Loaded, ProviderError> {
    let until = Instant::now() + LOAD_DEADLINE;
    let mut log = String::new();
    while Instant::now() < until {
        match handle.wait_event(Duration::from_millis(100)) {
            Event::FileLoaded => return Ok(describe(handle)),
            Event::EndFile(EndReason::Error(error)) => return Err(map_error(error, &log)),
            Event::EndFile(_) | Event::Shutdown => return Err(ProviderError::Unsupported),
            Event::Log(line) => log = line,
            _ => {}
        }
    }
    Err(ProviderError::LimitExceeded(lt_format_api::Limit::Deadline))
}

/// The thread that reports the playback position. It is separate from the
/// pump because the pump can wait a long time for the host to free a slot,
/// while the host cannot free one before the position reaches its frames.
fn clock(shared: &Shared) {
    while !shared.stop.load(Ordering::Acquire) {
        std::thread::sleep(CLOCK_PERIOD);
        let playing = lock(&shared.playback).playing;
        if playing {
            shared.report_position();
        }
    }
}

/// The one thread that consumes libmpv's events after load: it sends seeks,
/// applies events and renders each frame mpv says is ready. Doing all of it
/// in order is what lets a frame be judged against the events that preceded
/// it.
fn pump(shared: &Shared) {
    let mut idle_after_eof = 0;
    while !shared.stop.load(Ordering::Acquire) {
        shared.player.wake.wait(Duration::from_millis(10));
        shared.drain_events();
        shared.issue_pending_seek();
        let mut delivered = false;
        while !shared.stop.load(Ordering::Acquire)
            && shared.player.render.update() & UPDATE_FRAME != 0
        {
            shared.drain_events();
            shared.deliver(false);
            delivered = true;
        }
        idle_after_eof = if delivered { 0 } else { idle_after_eof + 1 };
        // End of file is reported after the last frame had time to arrive.
        if idle_after_eof >= 3 {
            let generation = shared.output.generation();
            if lock(&shared.seeks).should_end(generation) {
                shared.output.ended(generation);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use lt_format_api::stream::{
        ClockMaster, FrameArena, FrameLayout, SLOTS, StreamWorker, pattern,
    };
    use lt_format_api::transport::Channel;
    use lt_source::FileSource;
    use media_fixtures::{Clip, Container};

    use super::*;

    #[test]
    fn an_exact_seek_during_playback_sends_the_target_picture_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut clip = Clip::new(Container::Mp4);
        clip.width = 160;
        clip.height = 96;
        clip.fps = 60;
        clip.seconds = 2;
        let path = clip.generate(dir.path()).unwrap();
        let layout = FrameLayout::new(clip.width, clip.height, SLOTS).unwrap();
        let (fd, arena) = FrameArena::create(layout).unwrap();
        let host_arena = FrameArena::map(&fd, layout).unwrap();
        let (worker, host) = UnixStream::pair().unwrap();
        let host = Channel::new(host);
        let output = Output::new(Channel::new(worker), arena, None, 0);
        output.open_stream();

        let mut mpv = Mpv::default();
        let source = Arc::new(FileSource::open(&path).unwrap());
        mpv.open(source, Some("seek.mp4")).unwrap();
        let caps = StreamCaps {
            max_width: clip.width,
            max_height: clip.height,
            max_fps: 0,
            audio: None,
            audio_lead_ms: 0,
            clock: ClockMaster::Worker,
        };
        mpv.bind(&caps, output.clone()).unwrap();
        mpv.play();

        // Read worker messages directly, before a late host presenter can
        // drop one due picture in favour of a newer one.
        let wait_for = |generation, minimum| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while let Ok((message, _)) = host.recv::<StreamWorker>(Some(deadline)) {
                match message {
                    StreamWorker::FrameReady(meta) => {
                        // SAFETY: the slot belongs to the host until release below.
                        let bytes = unsafe { host_arena.frame(meta.slot, meta.width, meta.height) }
                            .unwrap();
                        let number = pattern::frame_index(
                            bytes,
                            layout.row_stride() as usize,
                            meta.width,
                            meta.height,
                        );
                        output.release(meta.slot).unwrap();
                        if meta.generation == generation && number >= minimum {
                            return number;
                        }
                    }
                    StreamWorker::Failed(_) => break,
                    _ => {}
                }
            }
            None
        };
        let before = wait_for(0, Some(2));
        output.begin_generation(1);
        mpv.seek(1, 500_000, SeekMode::Exact).unwrap();
        let target = wait_for(1, None);
        let after = wait_for(1, Some(31));
        output.shutdown();
        assert!(before.is_some());
        assert_eq!(target, Some(30));
        assert!(after.is_some(), "playback did not resume");
    }

    #[test]
    fn an_exact_seek_before_initial_restart_sends_the_target_picture_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut clip = Clip::new(Container::Mp4);
        clip.width = 160;
        clip.height = 96;
        clip.fps = 30;
        clip.seconds = 4;
        let path = clip.generate(dir.path()).unwrap();
        let layout = FrameLayout::new(clip.width, clip.height, SLOTS).unwrap();
        let (fd, arena) = FrameArena::create(layout).unwrap();
        let host_arena = FrameArena::map(&fd, layout).unwrap();
        let (worker, host) = UnixStream::pair().unwrap();
        let host = Channel::new(host);
        let output = Output::new(Channel::new(worker), arena, None, 0);
        output.open_stream();

        let mut mpv = Mpv::default();
        let source = Arc::new(FileSource::open(&path).unwrap());
        mpv.open(source, Some("seek.mp4")).unwrap();
        let caps = StreamCaps {
            max_width: clip.width,
            max_height: clip.height,
            max_fps: 0,
            audio: None,
            audio_lead_ms: 0,
            clock: ClockMaster::Worker,
        };
        mpv.bind(&caps, output.clone()).unwrap();

        // Seek immediately after bind, before initial playback restart.
        output.begin_generation(1);
        mpv.seek(1, 2_000_000, SeekMode::Exact).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut first_gen1 = None;
        while let Ok((message, _)) = host.recv::<StreamWorker>(Some(deadline)) {
            match message {
                StreamWorker::FrameReady(meta) => {
                    // SAFETY: the slot belongs to the host until release below.
                    let bytes =
                        unsafe { host_arena.frame(meta.slot, meta.width, meta.height) }.unwrap();
                    let number = pattern::frame_index(
                        bytes,
                        layout.row_stride() as usize,
                        meta.width,
                        meta.height,
                    );
                    output.release(meta.slot).unwrap();
                    if meta.generation == 1 {
                        first_gen1 = Some((number, meta.pts_us));
                        break;
                    }
                }
                StreamWorker::Failed(_) => break,
                _ => {}
            }
        }
        output.shutdown();
        assert_eq!(first_gen1, Some((Some(60), 2_000_000)));
    }

    #[test]
    fn urls_carry_a_safe_extension_for_format_probing() {
        assert_eq!(url_for(Some("clip.mkv")), "ltsrc://media/file.mkv");
        assert_eq!(url_for(Some("a.b.MP4")), "ltsrc://media/file.MP4");
        for hint in [
            None,
            Some("noextension"),
            Some("x."),
            Some("x.a/b"),
            Some("x.toolongextension"),
        ] {
            assert_eq!(url_for(hint), "ltsrc://media/file", "{hint:?}");
        }
    }

    #[test]
    fn load_failures_map_to_typed_errors() {
        assert_eq!(map_error(MpvError(-17), ""), ProviderError::Unsupported);
        assert_eq!(map_error(MpvError(-18), "x"), ProviderError::Unsupported);
        assert_eq!(map_error(MpvError(-16), ""), ProviderError::Unsupported);
        assert_eq!(
            map_error(MpvError(-2), ""),
            ProviderError::LimitExceeded(lt_format_api::Limit::Memory)
        );
        assert!(
            matches!(map_error(MpvError(-13), ""), ProviderError::Corrupt(text) if text.contains("-13"))
        );
        assert!(matches!(
            map_error(MpvError(-13), "demux: bad"),
            ProviderError::Corrupt(text) if text.contains("demux: bad")
        ));
    }

    #[test]
    fn times_and_rates_convert_without_surprises() {
        assert_eq!(seconds_to_us(1.5), 1_500_000);
        assert_eq!(seconds_to_us(0.000_000_4), 0);
        assert_eq!(fps_to_milli(29.97), 29_970);
        assert_eq!(fps_to_milli(0.0), 0);
        assert_eq!(fps_to_milli(f64::NAN), 0);
        assert_eq!(fps_to_milli(-3.0), 0);
    }

    #[test]
    fn a_stopped_backend_refuses_commands_instead_of_panicking() {
        let mut backend = Mpv::default();
        assert_eq!(
            backend.seek(1, 0, SeekMode::Exact),
            Err(ProviderError::SessionExpired)
        );
        assert_eq!(backend.set_rate(1000), Err(ProviderError::SessionExpired));
        assert_eq!(
            backend.select_track(1, TrackKind::Audio, None, 0),
            Err(ProviderError::SessionExpired)
        );
        backend.play();
        backend.pause();
        assert!(backend.library().starts_with("libmpv client API "));
    }
}
