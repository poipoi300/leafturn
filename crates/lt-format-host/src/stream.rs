//! The host side of `lt:stream@1` (PLAN §6.5): a supervised media worker, the
//! host-owned clock and the bounded frame queue.
//!
//! The host owns the shared memory, the clock and every decision to show or
//! drop a frame. A reader thread turns worker messages into queue entries;
//! the presenter calls [`MediaSession::next_frame`] on its own cadence and
//! gets a [`FrameLease`] over a slot of the shared arena. When audio plays, a
//! pump thread moves PCM from the ring to a [`PcmSink`] and the clock follows
//! what the sink has played, so audio is the master clock (PLAN §5.4).
//!
//! Frames and audio of a generation older than the latest seek are dropped
//! here, whatever the worker sent. A worker that breaks the protocol is
//! killed. Linux only, like the worker executor.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lt_format_api::ProviderError;
use lt_format_api::stream::{
    AudioFormat, BackendKind, BitmapCue, ClockMaster, ColourOutput, ColourTarget, FrameArena,
    FrameLayout, FrameMeta, MAX_RATE_MILLI, MIN_RATE_MILLI, MediaDetails, MediaInfo, PcmReader,
    PcmRing, SLOTS, STREAM_PROTOCOL, SeekMode, StreamCaps, StreamHost, StreamStats, StreamWorker,
    TrackKind,
};
use lt_format_api::transport::Channel;
use lt_format_api::wire::{Confinement, WireError};
use lt_sched::media::{
    FrameScheduler, MediaClock, MonoUs, ReadyFrame, ReleaseReason, SchedulerStats,
};

use crate::worker::ChildProcess;

#[cfg(feature = "pulse")]
pub mod pulse;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// The most subtitle cues the host holds ahead of the clock.
const MAX_CUES_AHEAD: usize = 1024;

/// The most bitmap cues the host holds ahead of the clock. Each replaces the
/// one before, so a fair worker sends a handful per second.
const MAX_BITMAP_CUES_AHEAD: usize = 64;

/// Volume 1.0 in the 16.16 fixed point the audio pump scales samples by.
const UNITY_GAIN: u32 = 1 << 16;

/// Bytes of the shared PCM ring: five seconds of 48 kHz stereo.
const RING_BYTES: usize = 1 << 20;

/// Monotonic time source for host-side media scheduling and probe pacing.
///
/// The default [`SystemClock`] reads [`Instant::now`]. Tests can inject a
/// virtual clock so presentation decisions never race the host OS.
pub trait HostClock: Send + Sync {
    /// Time elapsed since this clock's origin. Must be non-decreasing.
    fn elapsed(&self) -> Duration;
}

/// A [`HostClock`] backed by [`Instant::now`].
#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// Starts a monotonic clock anchored at now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl HostClock for SystemClock {
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
}

/// How long a stream start, open and bind may take.
#[derive(Clone, Debug)]
pub struct StreamSpec {
    /// The media worker executable.
    pub program: PathBuf,
    /// The library it drives.
    pub backend: BackendKind,
    /// Start up to the hello reply.
    pub start: Duration,
    /// Container open.
    pub open: Duration,
    /// Address-space cap (`RLIMIT_AS`), if any.
    pub memory_bytes: Option<u64>,
    /// CPUs the worker may run on; empty means all.
    pub cpus: Vec<usize>,
    /// How long a write to the worker may block once the stream runs. A
    /// worker that stops reading its socket is killed after this.
    pub send_timeout: Duration,
    /// Whether a worker this crate starts must confine itself before it
    /// reads any media (Landlock and seccomp on Linux). A worker that
    /// reports less, or that `/proc` does not show filtered, fails the start.
    pub confine: bool,
    /// What the frames' pixels should mean.
    pub colour: ColourTarget,
    /// Retain per-frame and per-seek samples for measurement harnesses.
    pub record_timings: bool,
    /// Maximum aggregate subtitle payload retained ahead of the clock.
    pub subtitle_bytes: usize,
}

impl StreamSpec {
    /// Defaults: 15 s to start, 30 s to open, no caps, sRGB frames, and
    /// confinement for the backends that run confined (FFmpeg and the
    /// synthetic one; GStreamer and libmpv load plugins from disk).
    #[must_use]
    pub fn new(program: PathBuf, backend: BackendKind) -> Self {
        Self {
            program,
            backend,
            start: Duration::from_secs(15),
            open: Duration::from_secs(30),
            memory_bytes: None,
            cpus: Vec::new(),
            send_timeout: Duration::from_secs(5),
            confine: matches!(backend, BackendKind::Ffmpeg | BackendKind::Synthetic),
            colour: ColourTarget::default(),
            record_timings: true,
            subtitle_bytes: usize::MAX,
        }
    }

    /// The reader's player: FFmpeg, confined, keeping no per-frame or
    /// per-seek records (a page may play for hours), and at most
    /// [`PLAYER_SUBTITLE_BYTES`] of subtitles queued ahead of the clock.
    #[must_use]
    pub fn player(program: PathBuf) -> Self {
        Self {
            record_timings: false,
            subtitle_bytes: PLAYER_SUBTITLE_BYTES,
            ..Self::new(program, BackendKind::Ffmpeg)
        }
    }
}

/// Subtitle bytes the reader's player lets a worker queue ahead of the
/// clock: a few seconds of full-screen 2160p bitmap cues.
pub const PLAYER_SUBTITLE_BYTES: usize = 64 << 20;

/// Parses a CPU list such as `0,1,2,3,16-19` into CPU numbers, in order.
///
/// # Errors
///
/// A message naming the first bad item or reversed range.
pub fn parse_cpu_list(list: &str) -> Result<Vec<usize>, String> {
    let mut cpus = Vec::new();
    for item in list.split(',') {
        let bad = || format!("bad cpu {item}");
        match item.split_once('-') {
            Some((first, last)) => {
                let (first, last): (usize, usize) = (
                    first.parse().map_err(|_| bad())?,
                    last.parse().map_err(|_| bad())?,
                );
                if first > last {
                    return Err(bad());
                }
                cpus.extend(first..=last);
            }
            None => cpus.push(item.parse().map_err(|_| bad())?),
        }
    }
    Ok(cpus)
}

/// The media bytes a worker reads, as a descriptor and a range.
#[derive(Debug)]
pub struct StreamSource {
    /// A readable, seekable descriptor.
    pub file: File,
    /// First byte of the media in the file.
    pub offset: u64,
    /// Bytes of media from `offset`.
    pub len: u64,
    /// The source's file name, for container detection only.
    pub name_hint: Option<String>,
}

impl StreamSource {
    /// The whole of the file at `path`.
    ///
    /// # Errors
    ///
    /// The open or metadata failure.
    pub fn from_path(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            file,
            offset: 0,
            len,
            name_hint: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        })
    }

    /// A span of an already open file, such as a stored archive member.
    ///
    /// # Errors
    ///
    /// `InvalidInput` when the span lies outside the file.
    pub fn from_span(
        file: File,
        offset: u64,
        len: u64,
        name_hint: Option<String>,
    ) -> io::Result<Self> {
        let total = file.metadata()?.len();
        match offset.checked_add(len) {
            Some(end) if end <= total => Ok(Self {
                file,
                offset,
                len,
                name_hint,
            }),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "media span lies outside its file",
            )),
        }
    }
}

/// Refuses a source the worker could write through: the descriptor must
/// be open read-only or, like a spooled archive member's memfd, sealed
/// against writes and against changing its seals.
fn check_read_only(file: &File) -> Result<(), StreamError> {
    use rustix::fs::{OFlags, fcntl_getfl};
    let flags = fcntl_getfl(file).map_err(io::Error::from)?;
    if flags & OFlags::ACCMODE == OFlags::RDONLY {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{SealFlags, fcntl_get_seals};
        let sealed = fcntl_get_seals(file)
            .is_ok_and(|seals| seals.contains(SealFlags::WRITE | SealFlags::SEAL));
        if sealed {
            return Ok(());
        }
    }
    Err(StreamError::WritableSource)
}

/// Where decoded audio goes. Implemented per platform; the host paces
/// decoding by how fast the sink accepts bytes.
pub trait PcmSink: Send {
    /// Writes interleaved `s16le` samples, returning once the device has
    /// room for them.
    ///
    /// # Errors
    ///
    /// The device failed.
    fn write(&mut self, pcm: &[u8]) -> io::Result<()>;

    /// Time until the last written sample is heard.
    ///
    /// # Errors
    ///
    /// The device failed.
    fn latency(&mut self) -> io::Result<Duration>;

    /// Drops everything written and not yet played.
    ///
    /// # Errors
    ///
    /// The device failed.
    fn flush(&mut self) -> io::Result<()>;
}

/// A sink that plays nothing but takes time like a device with a buffer of
/// `buffer` — for tests and for measuring without an audio server.
#[derive(Debug)]
pub struct ClockedSink {
    format: AudioFormat,
    buffer: Duration,
    started: Instant,
    written: u64,
}

impl ClockedSink {
    /// A virtual device with `buffer` of room.
    #[must_use]
    pub fn new(format: AudioFormat, buffer: Duration) -> Self {
        Self {
            format,
            buffer,
            started: Instant::now(),
            written: 0,
        }
    }

    fn queued(&self) -> Duration {
        let written = Duration::from_micros(
            self.written * 1_000_000
                / (u64::from(self.format.sample_rate) * u64::from(self.format.bytes_per_frame())),
        );
        written.saturating_sub(self.started.elapsed())
    }
}

impl PcmSink for ClockedSink {
    fn write(&mut self, pcm: &[u8]) -> io::Result<()> {
        while self.queued() > self.buffer {
            std::thread::sleep(Duration::from_millis(1));
        }
        // An idle device starts its clock at the first write after silence.
        if self.queued().is_zero() {
            self.started = Instant::now();
            self.written = 0;
        }
        self.written += pcm.len() as u64;
        Ok(())
    }

    fn latency(&mut self) -> io::Result<Duration> {
        Ok(self.queued())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.written = 0;
        self.started = Instant::now();
        Ok(())
    }
}

/// A [`ClockedSink`] that also keeps every byte it was given, so a test can
/// check which track played and when.
#[derive(Debug)]
pub struct CaptureSink {
    inner: ClockedSink,
    captured: Arc<Mutex<Vec<u8>>>,
}

impl CaptureSink {
    /// A virtual device with `buffer` of room, and the shared capture.
    #[must_use]
    pub fn new(format: AudioFormat, buffer: Duration) -> (Self, Arc<Mutex<Vec<u8>>>) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                inner: ClockedSink::new(format, buffer),
                captured: Arc::clone(&captured),
            },
            captured,
        )
    }
}

impl PcmSink for CaptureSink {
    fn write(&mut self, pcm: &[u8]) -> io::Result<()> {
        lock(&self.captured).extend_from_slice(pcm);
        self.inner.write(pcm)
    }

    fn latency(&mut self) -> io::Result<Duration> {
        self.inner.latency()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn format_last_event(event: Option<&StreamWorker>) -> String {
    match event {
        Some(event) => format!("{event:?}"),
        None => "none".to_owned(),
    }
}

/// Why a stream failed.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    /// The process could not start.
    #[error("spawn failed: {0}")]
    Spawn(#[from] io::Error),
    /// The connection failed or the worker broke the protocol; the worker's
    /// last typed event (if any) and stderr tail follow.
    #[error(
        "{error}; last event: {}; stderr: {stderr}",
        format_last_event(last_event.as_deref())
    )]
    Wire {
        /// What failed on the wire.
        error: WireError,
        /// The last typed message received from the worker before the failure.
        last_event: Option<Box<StreamWorker>>,
        /// The tail of the worker's stderr.
        stderr: String,
    },
    /// The worker reported a typed failure.
    #[error("worker failed: {0}")]
    Worker(#[from] ProviderError),
    /// The worker is gone or was killed.
    #[error("the stream is closed")]
    Closed,
    /// Confinement was required and the worker did not achieve it.
    #[error("the media worker is not confined: {0:?}")]
    Unconfined(Confinement),
    /// The source descriptor is open for writing; a worker is only ever
    /// handed one it can read.
    #[error("the media source is open for writing")]
    WritableSource,
}

/// One cue of subtitle text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    /// First media time shown.
    pub start_us: i64,
    /// Media time it disappears.
    pub end_us: i64,
    /// Plain text.
    pub text: String,
}

/// One frame handed to the presenter, as the host saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentRecord {
    /// Host time of the decision.
    pub mono_us: MonoUs,
    /// The frame's generation.
    pub generation: u32,
    /// The frame's presentation time.
    pub pts_us: i64,
    /// The clock at the decision; `clock_us - pts_us` is how late the frame
    /// was, which is the A/V offset when audio is the master.
    pub clock_us: i64,
}

/// What one seek cost, in host time since the session started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekRecord {
    /// The seek's generation.
    pub generation: u32,
    /// Requested media time.
    pub target_us: i64,
    /// When the host sent it.
    pub issued_us: MonoUs,
    /// When the worker adopted the new generation.
    pub flushed_us: Option<MonoUs>,
    /// When FFmpeg finished the demux seek and every decoder reset.
    pub flush_complete_us: Option<MonoUs>,
    /// When the first frame of the generation arrived.
    pub first_frame_us: Option<MonoUs>,
    /// When that frame was handed to the presenter.
    pub presented_us: Option<MonoUs>,
}

/// Host-side counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostStats {
    /// `FrameReady` messages accepted.
    pub frames_received: u64,
    /// Of those, frames the host dropped for an older generation.
    pub stale_frames: u64,
    /// PCM records written to the sink.
    pub audio_chunks: u64,
    /// PCM records dropped for an older generation.
    pub stale_audio_chunks: u64,
    /// Seeks and track changes sent.
    pub seeks: u64,
}

/// Where a slot is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Worker,
    Host,
}

struct State {
    scheduler: FrameScheduler,
    clock: MediaClock,
    generation: u32,
    slots: [Slot; SLOTS as usize],
    /// What the worker said about each slot it delivered.
    frames: [Option<FrameMeta>; SLOTS as usize],
    playing: bool,
    /// The host plays the worker's audio. Turning the audio track off makes
    /// this false, and the clock then runs on host time.
    audio_on: bool,
    /// Audio decides when the clock starts: it stays stopped until the first
    /// chunk of the generation reaches the sink.
    waiting_audio: bool,
    /// Audio ended or an undated audio track may have a gap. PCM still
    /// disciplines the clock whenever it reaches the sink.
    audio_optional: bool,
    /// A keyframe seek sets the clock from the first frame that arrives.
    anchor_on_first_frame: bool,
    cue: Vec<Cue>,
    /// Bitmap cues of the current generation, oldest first.
    bitmaps: VecDeque<Arc<BitmapCue>>,
    ended: bool,
    error: Option<ProviderError>,
    last_event: Option<StreamWorker>,
    stats: HostStats,
    worker_stats: Option<StreamStats>,
    presents: Vec<PresentRecord>,
    seeks: Vec<SeekRecord>,
}

struct Shared {
    clock: Arc<dyn HostClock>,
    origin: Duration,
    send: Mutex<Channel>,
    state: Mutex<State>,
    arrived: Condvar,
    arena: FrameArena,
    /// Whether the host plays the worker's PCM.
    has_audio: bool,
    /// Who keeps time.
    master: ClockMaster,
    record_timings: bool,
    subtitle_bytes: usize,
    /// Bumped by a seek; the audio pump flushes the device when it changes.
    audio_flush: AtomicU32,
    /// Volume in 16.16 fixed point, applied by the audio pump.
    gain: AtomicU32,
    /// Silence is written instead of the PCM, so the clock keeps running.
    muted: AtomicBool,
    /// Held across a seek or track change, from the generation it takes to
    /// the command it sends, so generations reach the worker in order.
    restart: Mutex<()>,
    closing: AtomicBool,
    child: Mutex<Option<ChildProcess>>,
    connection: UnixStream,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Interrupts a timed worker connection, including a start or bind in progress.
#[derive(Default, Debug)]
pub struct StreamCancel {
    cancelled: AtomicBool,
    connection: Mutex<Option<UnixStream>>,
}

impl StreamCancel {
    /// The same stop signal for preparing the input.
    #[must_use]
    pub const fn flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    /// Wakes transport operations. The session owner reaps the worker.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(connection) = lock(&self.connection).take() {
            let _ = connection.shutdown(std::net::Shutdown::Both);
        }
    }

    fn connect(&self, connection: &UnixStream) -> Result<(), StreamError> {
        let mut slot = lock(&self.connection);
        if self.cancelled.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        *slot = Some(connection.try_clone()?);
        Ok(())
    }
}

impl Shared {
    fn mono_us(&self) -> MonoUs {
        let elapsed = self.clock.elapsed().saturating_sub(self.origin);
        u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
    }

    /// Whether the clock starts only when audio reaches the sink or the
    /// worker reports its position.
    fn waits_for_a_source(&self, state: &State) -> bool {
        (state.audio_on && !state.audio_optional) || self.master == ClockMaster::Worker
    }

    fn send(&self, message: &StreamHost) -> Result<(), StreamError> {
        let sent = lock(&self.send).send(message, &[]);
        sent.map_err(|error| {
            self.transport_failed(&error);
            let last_event = lock(&self.state).last_event.clone().map(Box::new);
            StreamError::Wire {
                error,
                last_event,
                stderr: String::new(),
            }
        })
    }

    /// A failed write ends the stream: a worker that stopped reading is
    /// killed, and one that closed its end is gone.
    fn transport_failed(&self, error: &WireError) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        match error {
            WireError::Closed => {
                lock(&self.state)
                    .error
                    .get_or_insert(ProviderError::WorkerGone);
                self.arrived.notify_all();
            }
            other => self.violation(&format!("its connection failed: {other}")),
        }
    }

    /// Returns slots to the worker.
    fn release(&self, slots: impl IntoIterator<Item = u32>) {
        let slots: Vec<u32> = slots.into_iter().collect();
        {
            let mut state = lock(&self.state);
            for &slot in &slots {
                state.slots[slot as usize] = Slot::Worker;
            }
        }
        for slot in slots {
            // A worker that is gone has nothing to release to.
            let _ = self.send(&StreamHost::Release { slot });
        }
    }

    /// Kills the worker for breaking the protocol.
    fn violation(&self, why: &str) {
        self.abandon(ProviderError::OutputRejected(format!(
            "worker broke the protocol: {why}"
        )));
    }

    /// Ends the stream with `error`, unless it already failed, and kills the
    /// worker.
    fn abandon(&self, error: ProviderError) {
        // The error goes in first, so a thread that then sees the
        // connection close keeps it.
        lock(&self.state).error.get_or_insert(error);
        self.kill();
        self.arrived.notify_all();
    }

    fn kill(&self) {
        // The peer may already have closed the socket.
        let _ = self.connection.shutdown(std::net::Shutdown::Both);
        if let Some(child) = lock(&self.child).take() {
            child.stop();
        }
    }

    fn on_frame(&self, meta: FrameMeta) {
        let mono = self.mono_us();
        let mut stale = None;
        {
            let mut state = lock(&self.state);
            let known = state.slots.get(meta.slot as usize).copied();
            let placed = self
                .arena
                .layout()
                .check_frame(meta.slot, meta.width, meta.height);
            if known != Some(Slot::Worker) || placed.is_err() || meta.generation > state.generation
            {
                drop(state);
                self.violation(&format!("frame {meta:?} is not deliverable"));
                return;
            }
            state.slots[meta.slot as usize] = Slot::Host;
            state.frames[meta.slot as usize] = Some(meta);
            state.stats.frames_received += 1;
            let first_of_generation =
                state.seeks.iter_mut().rev().find(|seek| {
                    seek.generation == meta.generation && seek.first_frame_us.is_none()
                });
            if let Some(record) = first_of_generation {
                record.first_frame_us = Some(mono);
            }
            if state.anchor_on_first_frame && meta.generation == state.generation {
                state.anchor_on_first_frame = false;
                state.clock.set(meta.pts_us, mono);
            }
            let refused = state.scheduler.push(ReadyFrame {
                slot: meta.slot,
                generation: meta.generation,
                pts_us: meta.pts_us,
                duration_us: meta.duration_us,
            });
            if refused.is_some() {
                state.stats.stale_frames += 1;
                stale = Some(meta.slot);
            }
        }
        if let Some(slot) = stale {
            self.release([slot]);
        }
        self.arrived.notify_all();
    }

    /// Keeps a bitmap cue of the current generation. A later cue replaces
    /// an earlier one, so every cue that started before the newest one that
    /// has started is dropped.
    fn on_bitmap(&self, cue: BitmapCue) {
        if let Err(why) = cue.check() {
            self.violation(why);
            return;
        }
        let now = self.mono_us();
        let mut state = lock(&self.state);
        if cue.generation != state.generation {
            return;
        }
        state.bitmaps.push_back(Arc::new(cue));
        let clock = state.clock.now_us(now);
        while state.bitmaps.len() > 1 && state.bitmaps[1].start_us <= clock {
            state.bitmaps.pop_front();
        }
        let too_many = state.bitmaps.len() > MAX_BITMAP_CUES_AHEAD
            || state.bitmaps.iter().map(|cue| cue.bytes()).sum::<usize>() > self.subtitle_bytes;
        drop(state);
        if too_many {
            self.violation("more bitmap cues ahead of the clock than any queue holds");
        }
    }

    fn on_message(&self, message: StreamWorker) {
        let recorded = message.clone();
        lock(&self.state).last_event = Some(recorded);
        match message {
            StreamWorker::FrameReady(meta) => self.on_frame(meta),
            StreamWorker::Flushed { generation } | StreamWorker::FlushComplete { generation } => {
                let mono = self.mono_us();
                let mut state = lock(&self.state);
                if let Some(record) = state
                    .seeks
                    .iter_mut()
                    .rev()
                    .find(|seek| seek.generation == generation)
                {
                    if matches!(message, StreamWorker::FlushComplete { .. }) {
                        record.flush_complete_us = Some(mono);
                    } else {
                        record.flushed_us = Some(mono);
                    }
                }
            }
            StreamWorker::Subtitle {
                generation,
                start_us,
                end_us,
                text,
            } => {
                let now = self.mono_us();
                let mut state = lock(&self.state);
                if generation != state.generation {
                    return;
                }
                // Cues that ended a second ago are never shown again; what is
                // ahead of the clock is bounded by the worker's own queue, so
                // a worker sending more than a thousand is not playing fair.
                let clock = state.clock.now_us(now);
                state
                    .cue
                    .retain(|cue| cue.end_us > clock.saturating_sub(1_000_000));
                state.cue.push(Cue {
                    start_us,
                    end_us,
                    text,
                });
                let too_many = state.cue.len() > MAX_CUES_AHEAD
                    || state.cue.iter().map(|cue| cue.text.len()).sum::<usize>()
                        > self.subtitle_bytes;
                drop(state);
                if too_many {
                    self.violation("more subtitle cues ahead of the clock than any queue holds");
                }
            }
            StreamWorker::AudioEnded { generation } | StreamWorker::AudioGap { generation } => {
                let mono = self.mono_us();
                let mut state = lock(&self.state);
                if generation != state.generation {
                    return;
                }
                state.audio_optional = true;
                if state.waiting_audio {
                    state.waiting_audio = false;
                    if state.playing {
                        state.clock.start(mono);
                    }
                }
            }
            StreamWorker::Clock {
                generation,
                media_us,
            } => {
                let mono = self.mono_us();
                let mut state = lock(&self.state);
                if self.master != ClockMaster::Worker
                    || generation != state.generation
                    || !state.playing
                {
                    return;
                }
                if state.waiting_audio {
                    state.waiting_audio = false;
                    state.clock.set(media_us, mono);
                    state.clock.start(mono);
                } else {
                    state.clock.follow(media_us, mono);
                }
            }
            StreamWorker::Ended { generation } => {
                let mut state = lock(&self.state);
                if generation == state.generation {
                    state.ended = true;
                }
                drop(state);
                self.arrived.notify_all();
            }
            StreamWorker::Failed(error) => {
                lock(&self.state).error.get_or_insert(error);
                self.arrived.notify_all();
            }
            StreamWorker::Stats(stats) => lock(&self.state).worker_stats = Some(stats),
            StreamWorker::BitmapSubtitle(cue) => self.on_bitmap(cue),
            StreamWorker::HelloAck { .. }
            | StreamWorker::Opened(_)
            | StreamWorker::Bound(_)
            | StreamWorker::Confined(_)
            | StreamWorker::Described(_)
            | StreamWorker::ColourSet(_) => {
                self.violation("a reply outside its exchange");
            }
            StreamWorker::GrantRequest { .. } | StreamWorker::SceneMeta(_) => {
                self.violation("scene message on a media stream");
            }
        }
    }
}

/// A frame the presenter may read until it drops the lease, which returns the
/// slot to the worker.
pub struct FrameLease {
    shared: Arc<Shared>,
    meta: FrameMeta,
}

impl FrameLease {
    /// Presentation time.
    #[must_use]
    pub const fn pts_us(&self) -> i64 {
        self.meta.pts_us
    }

    /// The generation that produced it.
    #[must_use]
    pub const fn generation(&self) -> u32 {
        self.meta.generation
    }

    /// Picture width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.meta.width
    }

    /// Picture height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.meta.height
    }

    /// Bytes between rows.
    #[must_use]
    pub fn stride(&self) -> usize {
        self.shared.arena.layout().row_stride() as usize
    }

    /// The BGRA8 pixels, `stride()` bytes per row, alpha opaque.
    ///
    /// # Panics
    ///
    /// Never for a lease the session made: it checked the frame's bounds.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        // SAFETY: the session records this slot as the host's from the
        // worker's `FrameReady` until the lease drops, and the host process
        // never writes slots. A worker that writes a slot it delivered tears
        // the pixels of this picture and nothing else.
        unsafe {
            self.shared
                .arena
                .frame(self.meta.slot, self.meta.width, self.meta.height)
        }
        .expect("the session checked this frame's bounds")
    }
}

impl Drop for FrameLease {
    fn drop(&mut self) {
        self.shared.release([self.meta.slot]);
    }
}

/// A running stream: a media worker, its shared memory and the host's clock
/// and queue.
pub struct MediaSession {
    backend: BackendKind,
    shared: Arc<Shared>,
    info: MediaInfo,
    details: Option<MediaDetails>,
    colour: Option<ColourOutput>,
    confinement: Confinement,
    library: String,
    threads: Vec<JoinHandle<()>>,
}

fn expect_reply<T>(
    channel: &Channel,
    deadline: Instant,
    last_event: &mut Option<StreamWorker>,
    pick: impl FnOnce(StreamWorker) -> Option<T>,
    child: &mut Option<ChildProcess>,
) -> Result<T, StreamError> {
    let fail =
        |error: WireError, last_event: &Option<StreamWorker>, child: &mut Option<ChildProcess>| {
            let stderr = child.take().map(ChildProcess::stop).unwrap_or_default();
            StreamError::Wire {
                error,
                last_event: last_event.clone().map(Box::new),
                stderr,
            }
        };
    match channel.recv::<StreamWorker>(Some(deadline)) {
        Ok((StreamWorker::Failed(error), _)) => {
            if let Some(child) = child.take() {
                child.stop();
            }
            Err(StreamError::Worker(error))
        }
        Ok((message, fds)) if fds.is_empty() => {
            *last_event = Some(message.clone());
            pick(message)
                .ok_or_else(|| fail(WireError::Protocol("unexpected reply"), last_event, child))
        }
        Ok((message, _)) => {
            *last_event = Some(message);
            Err(fail(
                WireError::Protocol("worker sent a descriptor"),
                last_event,
                child,
            ))
        }
        Err(error) => Err(fail(error, last_event, child)),
    }
}

/// Stops a worker this crate started when it is dropped while still held.
struct ChildGuard(Option<ChildProcess>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            child.stop();
        }
    }
}

/// A worker that has opened and described its media without binding
/// memory: nothing decodes and nothing plays. A video page holds one between
/// showing its poster and the first `play`, so the press finds the container
/// already open; dropping it stops the worker.
pub struct PreparedStream {
    spec: StreamSpec,
    ours: UnixStream,
    recv: Channel,
    send: Channel,
    child: ChildGuard,
    last_event: Option<StreamWorker>,
    clock: Arc<dyn HostClock>,
    info: MediaInfo,
    details: Option<MediaDetails>,
    colour: Option<ColourOutput>,
    confinement: Confinement,
    library: String,
}

impl std::fmt::Debug for PreparedStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedStream")
            .field("info", &self.info)
            .field("details", &self.details)
            .field("confinement", &self.confinement)
            .finish_non_exhaustive()
    }
}

impl PreparedStream {
    /// Starts a worker for `spec`, confines it when the spec asks, and opens
    /// and describes `source`.
    ///
    /// # Errors
    ///
    /// Spawn, protocol and worker failures, and
    /// [`StreamError::Unconfined`] when confinement was required and is not
    /// in force; the worker is stopped.
    pub fn start(spec: &StreamSpec, source: &StreamSource) -> Result<Self, StreamError> {
        Self::start_with_cancel(spec, source, None)
    }

    /// Starts a worker with optional connection cancellation for page teardown.
    ///
    /// # Errors
    /// As in [Self::start], or [StreamError::Closed] when already cancelled.
    pub fn start_with_cancel(
        spec: &StreamSpec,
        source: &StreamSource,
        cancel: Option<&StreamCancel>,
    ) -> Result<Self, StreamError> {
        let (ours, theirs) = UnixStream::pair()?;
        if let Some(cancel) = cancel {
            cancel.connect(&ours)?;
        }
        let child =
            ChildProcess::spawn(&spec.program, &[], &theirs, spec.memory_bytes, &spec.cpus)?;
        drop(theirs);
        Self::handshake(
            spec,
            ours,
            Some(child),
            source,
            Arc::new(SystemClock::new()),
        )
    }

    /// The handshake over a connection to a worker the caller supervises,
    /// such as one on another thread in a test. Confinement is never asked
    /// of such a worker: it shares this process.
    ///
    /// # Errors
    ///
    /// Protocol and worker failures.
    pub fn attach_with_clock(
        spec: &StreamSpec,
        ours: UnixStream,
        source: &StreamSource,
        clock: Arc<dyn HostClock>,
    ) -> Result<Self, StreamError> {
        Self::handshake(spec, ours, None, source, clock)
    }

    fn handshake(
        spec: &StreamSpec,
        ours: UnixStream,
        child: Option<ChildProcess>,
        source: &StreamSource,
        clock: Arc<dyn HostClock>,
    ) -> Result<Self, StreamError> {
        let mut child = ChildGuard(child);
        check_read_only(&source.file)?;
        let mut last_event: Option<StreamWorker> = None;
        let recv = Channel::new(ours.try_clone()?);
        let send = Channel::new(ours.try_clone()?);
        let wire = |error: WireError,
                    last_event: &Option<StreamWorker>,
                    child: &mut Option<ChildProcess>| StreamError::Wire {
            error,
            last_event: last_event.clone().map(Box::new),
            stderr: child.take().map(ChildProcess::stop).unwrap_or_default(),
        };
        send.send(
            &StreamHost::Hello {
                protocol: STREAM_PROTOCOL,
                backend: spec.backend,
            },
            &[],
        )
        .map_err(|error| wire(error, &last_event, &mut child.0))?;
        let library = expect_reply(
            &recv,
            Instant::now() + spec.start,
            &mut last_event,
            |message| match message {
                StreamWorker::HelloAck {
                    protocol,
                    backend,
                    library,
                } if protocol == STREAM_PROTOCOL && backend == spec.backend => Some(library),
                _ => None,
            },
            &mut child.0,
        )?;
        let confinement = if spec.confine && child.0.is_some() {
            send.send(&StreamHost::Confine, &[])
                .map_err(|error| wire(error, &last_event, &mut child.0))?;
            let confinement = expect_reply(
                &recv,
                Instant::now() + spec.start,
                &mut last_event,
                |message| match message {
                    StreamWorker::Confined(confinement) => Some(confinement),
                    _ => None,
                },
                &mut child.0,
            )?;
            let kernel = child
                .0
                .as_ref()
                .is_some_and(|child| crate::worker::kernel_confined(&child.child));
            if !crate::worker::confinement_holds(&confinement, kernel) {
                return Err(StreamError::Unconfined(confinement));
            }
            confinement
        } else {
            Confinement::default()
        };
        send.send(
            &StreamHost::Open {
                offset: source.offset,
                len: source.len,
                name_hint: source.name_hint.clone(),
            },
            &[source.file.as_fd()],
        )
        .map_err(|error| wire(error, &last_event, &mut child.0))?;
        let info = expect_reply(
            &recv,
            Instant::now() + spec.open,
            &mut last_event,
            |message| match message {
                StreamWorker::Opened(opened) => Some(opened),
                _ => None,
            },
            &mut child.0,
        )??;
        send.send(&StreamHost::Describe, &[])
            .map_err(|error| wire(error, &last_event, &mut child.0))?;
        let details = expect_reply(
            &recv,
            Instant::now() + spec.open,
            &mut last_event,
            |message| match message {
                StreamWorker::Described(details) => Some(details),
                _ => None,
            },
            &mut child.0,
        )?
        .ok();
        send.send(&StreamHost::Colour(spec.colour), &[])
            .map_err(|error| wire(error, &last_event, &mut child.0))?;
        let colour = expect_reply(
            &recv,
            Instant::now() + spec.open,
            &mut last_event,
            |message| match message {
                StreamWorker::ColourSet(colour) => Some(colour),
                _ => None,
            },
            &mut child.0,
        )?
        .ok();
        Ok(Self {
            spec: spec.clone(),
            ours,
            recv,
            send,
            child,
            last_event,
            clock,
            info,
            details,
            colour,
            confinement,
            library,
        })
    }

    /// What the container holds.
    #[must_use]
    pub const fn info(&self) -> &MediaInfo {
        &self.info
    }

    /// The worker's description of the video, if its backend gives one.
    #[must_use]
    pub const fn details(&self) -> Option<&MediaDetails> {
        self.details.as_ref()
    }

    /// The colour the frames will arrive in; `None` is the backend's sRGB.
    #[must_use]
    pub const fn colour(&self) -> Option<ColourOutput> {
        self.colour
    }

    /// The confinement the worker reported.
    #[must_use]
    pub const fn confinement(&self) -> Confinement {
        self.confinement
    }

    /// The worker's process ID, when this crate started it.
    #[must_use]
    pub fn worker_id(&self) -> Option<u32> {
        self.child.0.as_ref().map(|child| child.child.id())
    }

    /// Binds shared memory for `caps` and starts the stream's threads. With
    /// `sink` and an audio track the stream plays audio; without, it is
    /// silent and the host's monotonic time drives the clock.
    ///
    /// # Errors
    ///
    /// Protocol and worker failures; the worker is stopped.
    pub fn bind(
        self,
        mut caps: StreamCaps,
        sink: Option<Box<dyn PcmSink>>,
    ) -> Result<MediaSession, StreamError> {
        let Self {
            spec,
            ours,
            recv,
            send,
            mut child,
            mut last_event,
            clock,
            info,
            details,
            colour,
            confinement,
            library,
        } = self;
        let wire = |error: WireError,
                    last_event: &Option<StreamWorker>,
                    child: &mut Option<ChildProcess>| StreamError::Wire {
            error,
            last_event: last_event.clone().map(Box::new),
            stderr: child.take().map(ChildProcess::stop).unwrap_or_default(),
        };
        let has_audio = info
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Audio);
        if !(has_audio && sink.is_some()) {
            caps.audio = None;
        }
        let layout = FrameLayout::new(caps.max_width, caps.max_height, SLOTS)?;
        let (arena_fd, arena) = FrameArena::create(layout)?;
        let ring = match caps.audio {
            Some(format) => Some(PcmRing::create(format, RING_BYTES)?),
            None => None,
        };
        let mut fds = vec![arena_fd.as_fd()];
        if let Some((fd, _)) = &ring {
            fds.push(fd.as_fd());
        }
        send.send(&StreamHost::Bind(caps), &fds)
            .map_err(|error| wire(error, &last_event, &mut child.0))?;
        expect_reply(
            &recv,
            Instant::now() + spec.open,
            &mut last_event,
            |message| match message {
                StreamWorker::Bound(bound) => Some(bound),
                _ => None,
            },
            &mut child.0,
        )??;
        // From here on the worker owns the pace of its socket: a write that
        // cannot finish in time means it stopped reading, and kills it. The
        // option belongs to the socket, so every clone obeys it.
        ours.set_write_timeout(Some(spec.send_timeout))
            .map_err(|error| wire(WireError::Io(error), &last_event, &mut child.0))?;
        let audio_active = ring.is_some();
        let origin = clock.elapsed();
        let shared = Arc::new(Shared {
            clock,
            origin,
            send: Mutex::new(send),
            state: Mutex::new(State {
                scheduler: FrameScheduler::new(),
                clock: MediaClock::new(),
                generation: 0,
                slots: [Slot::Worker; SLOTS as usize],
                frames: [None; SLOTS as usize],
                playing: false,
                audio_on: audio_active,
                waiting_audio: audio_active,
                audio_optional: false,
                anchor_on_first_frame: false,
                cue: Vec::new(),
                bitmaps: VecDeque::new(),
                ended: false,
                error: None,
                last_event,
                stats: HostStats::default(),
                worker_stats: None,
                presents: Vec::new(),
                seeks: Vec::new(),
            }),
            arrived: Condvar::new(),
            arena,
            has_audio: audio_active,
            master: caps.clock,
            record_timings: spec.record_timings,
            subtitle_bytes: spec.subtitle_bytes,
            audio_flush: AtomicU32::new(0),
            gain: AtomicU32::new(UNITY_GAIN),
            muted: AtomicBool::new(false),
            restart: Mutex::new(()),
            closing: AtomicBool::new(false),
            child: Mutex::new(child.0.take()),
            connection: ours,
        });
        let mut threads = Vec::new();
        let reader_shared = Arc::clone(&shared);
        threads.push(
            std::thread::Builder::new()
                .name("lt-stream-reader".into())
                .spawn(move || guarded(&reader_shared, || read_loop(&reader_shared, &recv)))?,
        );
        if let (Some((_, ring)), Some(sink), Some(format)) = (ring, sink, caps.audio) {
            let pump_shared = Arc::clone(&shared);
            let reader = ring.reader();
            threads.push(
                std::thread::Builder::new()
                    .name("lt-stream-audio".into())
                    .spawn(move || {
                        guarded(&pump_shared, || {
                            audio_pump(&pump_shared, reader, sink, format);
                        });
                    })?,
            );
        }
        Ok(MediaSession {
            backend: spec.backend,
            shared,
            info,
            details,
            colour,
            confinement,
            library,
            threads,
        })
    }
}

impl MediaSession {
    /// Starts a worker, opens `source` and binds shared memory for `caps`:
    /// [`PreparedStream::start`] and [`PreparedStream::bind`] in one call.
    ///
    /// # Errors
    ///
    /// Spawn, protocol and worker failures; the worker is stopped.
    pub fn start(
        spec: &StreamSpec,
        source: &StreamSource,
        caps: StreamCaps,
        sink: Option<Box<dyn PcmSink>>,
    ) -> Result<Self, StreamError> {
        PreparedStream::start(spec, source)?.bind(caps, sink)
    }

    /// Runs the handshake over an existing connection to a worker that the
    /// caller supervises, such as one on another thread in a test.
    ///
    /// # Errors
    ///
    /// Protocol and worker failures.
    pub fn attach(
        spec: &StreamSpec,
        ours: UnixStream,
        source: &StreamSource,
        caps: StreamCaps,
        sink: Option<Box<dyn PcmSink>>,
    ) -> Result<Self, StreamError> {
        Self::attach_with_clock(spec, ours, source, caps, sink, Arc::new(SystemClock::new()))
    }

    /// Like [`MediaSession::attach`], driven by `clock` instead of the wall
    /// clock. Handshake and socket timeouts still use wall-clock time.
    ///
    /// # Errors
    ///
    /// Protocol and worker failures.
    pub fn attach_with_clock(
        spec: &StreamSpec,
        ours: UnixStream,
        source: &StreamSource,
        caps: StreamCaps,
        sink: Option<Box<dyn PcmSink>>,
        clock: Arc<dyn HostClock>,
    ) -> Result<Self, StreamError> {
        PreparedStream::attach_with_clock(spec, ours, source, clock)?.bind(caps, sink)
    }

    /// What the container holds.
    #[must_use]
    pub const fn info(&self) -> &MediaInfo {
        &self.info
    }

    /// The worker's description of the video, if its backend gives one.
    #[must_use]
    pub const fn details(&self) -> Option<&MediaDetails> {
        self.details.as_ref()
    }

    /// The colour the frames arrive in; `None` is the backend's sRGB.
    #[must_use]
    pub const fn colour(&self) -> Option<ColourOutput> {
        self.colour
    }

    /// The confinement the worker reported when it started.
    #[must_use]
    pub const fn confinement(&self) -> Confinement {
        self.confinement
    }

    /// The backend library's version string.
    #[must_use]
    pub fn library(&self) -> &str {
        &self.library
    }

    /// The worker's process ID, while it runs.
    #[must_use]
    pub fn worker_id(&self) -> Option<u32> {
        lock(&self.shared.child)
            .as_ref()
            .map(|child| child.child.id())
    }

    /// The monotonic clock driving this session.
    #[must_use]
    pub fn clock(&self) -> Arc<dyn HostClock> {
        Arc::clone(&self.shared.clock)
    }

    /// Host time in microseconds since the session started.
    #[must_use]
    pub fn mono_us(&self) -> MonoUs {
        self.shared.mono_us()
    }

    /// The media time now.
    #[must_use]
    pub fn clock_us(&self) -> i64 {
        lock(&self.shared.state).clock.now_us(self.shared.mono_us())
    }

    /// Starts or resumes playback.
    ///
    /// # Errors
    ///
    /// [`StreamError::Worker`] once the worker reported a failure,
    /// [`StreamError::Closed`] when it is gone.
    pub fn play(&self) -> Result<(), StreamError> {
        self.check_alive()?;
        {
            let mut state = lock(&self.shared.state);
            if !state.playing {
                state.playing = true;
                if self.shared.waits_for_a_source(&state) {
                    state.waiting_audio = true;
                } else {
                    state.clock.start(self.shared.mono_us());
                }
            }
        }
        self.shared.send(&StreamHost::Play)
    }

    /// Pauses; queued frames stay.
    ///
    /// # Errors
    ///
    /// [`StreamError::Worker`] once the worker reported a failure,
    /// [`StreamError::Closed`] when it is gone.
    pub fn pause(&self) -> Result<(), StreamError> {
        self.check_alive()?;
        {
            let mut state = lock(&self.shared.state);
            state.playing = false;
            state.waiting_audio = false;
            state.clock.stop(self.shared.mono_us());
        }
        self.shared.send(&StreamHost::Pause)
    }

    /// Seeks to `pts_us` under a new generation and returns it. Frames and
    /// audio already in flight from before are dropped when they arrive.
    ///
    /// # Errors
    ///
    /// [`StreamError::Worker`] once the worker reported a failure,
    /// [`StreamError::Closed`] when it is gone.
    pub fn seek(&self, pts_us: i64, mode: SeekMode) -> Result<u32, StreamError> {
        self.restart(pts_us, mode, None, |generation| StreamHost::Seek {
            generation,
            pts_us,
            mode,
        })
    }

    /// Selects a track (or turns a kind off with `None`) and restarts at the
    /// current media time. Returns the new generation.
    ///
    /// # Errors
    ///
    /// [`StreamError::Worker`] once the worker reported a failure,
    /// [`StreamError::Closed`] when it is gone.
    pub fn select_track(&self, kind: TrackKind, id: Option<u32>) -> Result<u32, StreamError> {
        let pts_us = self.clock_us();
        // Only a stream the host plays audio for has audio to turn off or on.
        let audio_on = (kind == TrackKind::Audio && self.shared.has_audio).then_some(id.is_some());
        self.restart(pts_us, SeekMode::Exact, audio_on, |generation| {
            StreamHost::SelectTrack {
                generation,
                kind,
                id,
                pts_us,
            }
        })
    }

    fn restart(
        &self,
        pts_us: i64,
        mode: SeekMode,
        audio_on: Option<bool>,
        message: impl FnOnce(u32) -> StreamHost,
    ) -> Result<u32, StreamError> {
        self.check_alive()?;
        // Generations must reach the worker in the order they were taken.
        let _serial = lock(&self.shared.restart);
        let mono = self.shared.mono_us();
        let (generation, flushed) = {
            let mut state = lock(&self.shared.state);
            let generation = state.generation + 1;
            state.generation = generation;
            let flushed = state.scheduler.start_generation(generation);
            state.ended = false;
            state.audio_optional = false;
            state.cue.clear();
            state.bitmaps.clear();
            state.anchor_on_first_frame = mode == SeekMode::Keyframe;
            state.clock.set(pts_us, mono);
            if let Some(on) = audio_on {
                state.audio_on = on;
            }
            if state.playing {
                if self.shared.waits_for_a_source(&state) {
                    state.clock.stop(mono);
                    state.waiting_audio = true;
                } else {
                    state.waiting_audio = false;
                    state.clock.start(mono);
                }
            }
            state.stats.seeks += 1;
            if self.shared.record_timings {
                state.seeks.push(SeekRecord {
                    generation,
                    target_us: pts_us,
                    issued_us: mono,
                    flushed_us: None,
                    flush_complete_us: None,
                    first_frame_us: None,
                    presented_us: None,
                });
            }
            (generation, flushed)
        };
        self.shared.audio_flush.store(generation, Ordering::Release);
        self.shared
            .release(flushed.into_iter().map(|(slot, _)| slot));
        self.shared.send(&message(generation))?;
        Ok(generation)
    }

    /// Changes the clock's speed and tells the worker, nothing more: audio
    /// already queued keeps its old rate until the next restart, and the
    /// worker refuses a rate outside its range. Measurements use it to hold
    /// the clock (`0`); playback uses [`MediaSession::set_playback_rate`].
    ///
    /// # Errors
    ///
    /// [`StreamError::Worker`] once the worker reported a failure,
    /// [`StreamError::Closed`] when it is gone.
    pub fn set_rate(&self, milli: u32) -> Result<(), StreamError> {
        self.check_alive()?;
        lock(&self.shared.state)
            .clock
            .set_rate(milli, self.shared.mono_us());
        self.shared.send(&StreamHost::SetRate { milli })
    }

    /// Plays at `milli` thousandths of normal speed, clamped to 0.25× to 4×,
    /// with audio time-stretched at its pitch: the worker adopts the rate
    /// and the stream restarts at the current position, so no PCM at the old
    /// rate stays queued. Returns the rate in force.
    ///
    /// # Errors
    ///
    /// [`StreamError::Worker`] once the worker reported a failure,
    /// [`StreamError::Closed`] when it is gone.
    pub fn set_playback_rate(&self, milli: u32) -> Result<u32, StreamError> {
        let milli = milli.clamp(MIN_RATE_MILLI, MAX_RATE_MILLI);
        self.check_alive()?;
        let pts_us = {
            let mut state = lock(&self.shared.state);
            let mono = self.shared.mono_us();
            state.clock.set_rate(milli, mono);
            state.clock.now_us(mono)
        };
        self.shared.send(&StreamHost::SetRate { milli })?;
        self.restart(pts_us, SeekMode::Exact, None, |generation| {
            StreamHost::Seek {
                generation,
                pts_us,
                mode: SeekMode::Exact,
            }
        })?;
        Ok(milli)
    }

    /// The playback rate times 1000.
    #[must_use]
    pub fn rate_milli(&self) -> u32 {
        lock(&self.shared.state).clock.rate_milli()
    }

    /// Sets the volume, 0.0 to 1.0; the pump scales samples from the next
    /// chunk on.
    pub fn set_volume(&self, volume: f32) {
        // NaN would clamp to NaN and convert to silence.
        if !volume.is_finite() {
            return;
        }
        // Clamped to 0..=1, so the product fits 17 bits.
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let gain = (volume.clamp(0.0, 1.0) * UNITY_GAIN as f32).round() as u32;
        self.shared.gain.store(gain, Ordering::Release);
    }

    /// The volume, 0.0 to 1.0.
    #[must_use]
    pub fn volume(&self) -> f32 {
        // Both values fit f32 exactly.
        #[expect(clippy::cast_precision_loss)]
        let volume = self.shared.gain.load(Ordering::Acquire) as f32 / UNITY_GAIN as f32;
        volume
    }

    /// Mutes or unmutes. Muted audio still reaches the device as silence,
    /// so the clock keeps following it.
    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Release);
    }

    /// Whether the audio is muted.
    #[must_use]
    pub fn muted(&self) -> bool {
        self.shared.muted.load(Ordering::Acquire)
    }

    /// Decides what to show now: the newest due frame, if a new one is due.
    /// Late frames are dropped and their slots returned to the worker.
    pub fn next_frame(&self) -> Option<FrameLease> {
        let mono = self.shared.mono_us();
        let (present, release) = {
            let mut state = lock(&self.shared.state);
            let clock_us = state.clock.now_us(mono);
            let tick = state.scheduler.tick(clock_us);
            if self.shared.record_timings
                && let Some(frame) = tick.present
            {
                state.presents.push(PresentRecord {
                    mono_us: mono,
                    generation: frame.generation,
                    pts_us: frame.pts_us,
                    clock_us,
                });
                if let Some(record) = state
                    .seeks
                    .iter_mut()
                    .rev()
                    .find(|seek| seek.generation == frame.generation)
                    && record.presented_us.is_none()
                {
                    record.presented_us = Some(mono);
                }
            }
            (tick.present, tick.release)
        };
        self.shared.release(
            release
                .into_iter()
                .map(|(slot, _): (u32, ReleaseReason)| slot),
        );
        let frame = present?;
        let meta = lock(&self.shared.state).frames[frame.slot as usize]
            .expect("a scheduled frame was delivered with its metadata");
        Some(FrameLease {
            shared: Arc::clone(&self.shared),
            meta,
        })
    }

    /// How long until the next queued frame is due, or `None` when nothing is
    /// queued or the clock is stopped.
    #[must_use]
    pub fn until_next_frame(&self) -> Option<Duration> {
        let state = lock(&self.shared.state);
        if !state.clock.is_running() {
            return None;
        }
        let mono = self.shared.mono_us();
        let next = state.scheduler.next_pts_us()?;
        let wait_us = next.saturating_sub(state.clock.now_us(mono)).max(0);
        let rate = i64::from(state.clock.rate_milli()).max(1);
        Some(Duration::from_micros(
            u64::try_from(wait_us.saturating_mul(1000) / rate).unwrap_or(0),
        ))
    }

    /// Blocks until a frame arrives, the stream ends or fails, or `timeout`
    /// passes.
    pub fn wait_activity(&self, timeout: Duration) {
        let state = lock(&self.shared.state);
        // A spurious or missed wake costs one polling interval.
        let _ = self
            .shared
            .arrived
            .wait_timeout(state, timeout)
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Blocks until at least `count` frames have been received, the stream
    /// ends or fails, or `timeout` passes. Returns `true` when `count`
    /// frames have been received.
    #[must_use]
    pub fn wait_frames_received(&self, count: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.shared.state);
        while state.stats.frames_received < count
            && !state.ended
            && state.error.is_none()
            && !self.shared.closing.load(Ordering::Acquire)
        {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, result) = self
                .shared
                .arrived
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if result.timed_out() {
                break;
            }
        }
        state.stats.frames_received >= count
    }

    /// The subtitle cue covering the clock, if any.
    #[must_use]
    pub fn subtitle(&self) -> Option<String> {
        let state = lock(&self.shared.state);
        let now = state.clock.now_us(self.shared.mono_us());
        state
            .cue
            .iter()
            .rev()
            .find(|cue| cue.start_us <= now && now < cue.end_us)
            .map(|cue| cue.text.clone())
    }

    /// The bitmap cue covering the clock, if any.
    #[must_use]
    pub fn bitmap_subtitle(&self) -> Option<Arc<BitmapCue>> {
        let state = lock(&self.shared.state);
        let now = state.clock.now_us(self.shared.mono_us());
        state
            .bitmaps
            .iter()
            .rev()
            .find(|cue| cue.start_us <= now)
            .filter(|cue| now < cue.end_us && !cue.rects.is_empty())
            .cloned()
    }

    /// Whether the generation in force has delivered its last frame.
    #[must_use]
    pub fn ended(&self) -> bool {
        let state = lock(&self.shared.state);
        state.ended && state.scheduler.queued() == 0
    }

    /// The worker's failure, if it failed.
    #[must_use]
    pub fn error(&self) -> Option<ProviderError> {
        lock(&self.shared.state).error.clone()
    }

    /// The last typed event received from the worker.
    #[must_use]
    pub fn last_event(&self) -> Option<StreamWorker> {
        lock(&self.shared.state).last_event.clone()
    }

    /// Counters since the start.
    #[must_use]
    pub fn stats(&self) -> (SchedulerStats, HostStats) {
        let state = lock(&self.shared.state);
        (state.scheduler.stats(), state.stats)
    }

    /// Asks the worker for its counters and waits for the reply.
    ///
    /// # Errors
    ///
    /// [`StreamError::Worker`] once the worker reported a failure,
    /// [`StreamError::Closed`] when it is gone.
    pub fn worker_stats(&self, timeout: Duration) -> Result<StreamStats, StreamError> {
        lock(&self.shared.state).worker_stats = None;
        self.shared.send(&StreamHost::StatsRequest)?;
        let until = Instant::now() + timeout;
        loop {
            if let Some(stats) = lock(&self.shared.state).worker_stats {
                return Ok(stats);
            }
            self.check_alive()?;
            if Instant::now() >= until {
                return Err(StreamError::Closed);
            }
            self.wait_activity(Duration::from_millis(5));
        }
    }

    /// Timing for a presented seek. FFmpeg additionally requires the report
    /// that the demuxer and all decoder threads have finished flushing.
    #[must_use]
    pub fn seek_timing(&self, generation: u32) -> Option<SeekRecord> {
        lock(&self.shared.state)
            .seeks
            .iter()
            .rev()
            .find(|seek| {
                seek.generation == generation
                    && seek.presented_us.is_some()
                    && (self.backend != BackendKind::Ffmpeg || seek.flush_complete_us.is_some())
            })
            .copied()
    }

    /// Takes the presentation and seek records gathered so far.
    pub fn take_records(&self) -> (Vec<PresentRecord>, Vec<SeekRecord>) {
        let mut state = lock(&self.shared.state);
        let presents = std::mem::take(&mut state.presents);
        // Keep records still waiting for their first frame or presentation.
        let (done, open): (Vec<_>, Vec<_>) = std::mem::take(&mut state.seeks)
            .into_iter()
            .partition(|seek| seek.presented_us.is_some());
        state.seeks = open;
        (presents, done)
    }

    fn check_alive(&self) -> Result<(), StreamError> {
        let state = lock(&self.shared.state);
        if let Some(error) = &state.error {
            Err(StreamError::Worker(error.clone()))
        } else if self.shared.closing.load(Ordering::Acquire) {
            Err(StreamError::Closed)
        } else {
            Ok(())
        }
    }

    /// Stops the worker and joins the threads; returns the worker's stderr
    /// tail.
    pub fn close(mut self) -> String {
        self.shutdown()
    }

    fn shutdown(&mut self) -> String {
        self.shared.closing.store(true, Ordering::Release);
        let _ = self.shared.connection.shutdown(std::net::Shutdown::Both);
        self.shared.arrived.notify_all();
        for thread in self.threads.drain(..) {
            // A reader or pump that panicked has already ended the stream.
            let _ = thread.join();
        }
        lock(&self.shared.child)
            .take()
            .map(ChildProcess::retire)
            .unwrap_or_default()
    }
}

impl Drop for MediaSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Runs the body of one of the session's threads. If it panics, the stream
/// fails as if the worker were gone and the worker is killed, so callers get
/// an error instead of waiting out their timeouts. A panic once the session is
/// closing changes nothing: its owner is already stopping the worker.
fn guarded(shared: &Shared, body: impl FnOnce()) {
    // `lock` takes back a mutex the panic poisoned. The panic may have left
    // the state half-updated, but the stream has failed by then.
    if catch_unwind(AssertUnwindSafe(body)).is_err() && !shared.closing.load(Ordering::Acquire) {
        shared.abandon(ProviderError::WorkerGone);
    }
}

fn read_loop(shared: &Arc<Shared>, recv: &Channel) {
    loop {
        match recv.recv::<StreamWorker>(None) {
            Ok((message, fds)) => {
                if !fds.is_empty() {
                    shared.violation("a descriptor on a stream message");
                    return;
                }
                shared.on_message(message);
            }
            Err(error) => {
                shared.transport_failed(&error);
                shared.arrived.notify_all();
                return;
            }
        }
    }
}

/// `wall_us` of playback at `rate_milli` thousandths of normal speed, in
/// media microseconds.
fn media_us(wall_us: u128, rate_milli: u32) -> i64 {
    i64::try_from(wall_us.saturating_mul(u128::from(rate_milli)) / 1000).unwrap_or(i64::MAX)
}

/// Scales interleaved `s16le` samples by `gain` (16.16 fixed point), or
/// silences them.
fn apply_gain(pcm: &mut [u8], gain: u32, muted: bool) {
    if muted || gain == 0 {
        pcm.fill(0);
        return;
    }
    if gain >= UNITY_GAIN {
        return;
    }
    for sample in pcm.as_chunks_mut::<2>().0 {
        let value = i64::from(i16::from_le_bytes(*sample));
        let scaled = (value * i64::from(gain)) >> 16;
        // A gain below one only shrinks a 16-bit value.
        *sample = i16::try_from(scaled).unwrap_or_default().to_le_bytes();
    }
}

fn audio_pump(
    shared: &Arc<Shared>,
    mut reader: PcmReader,
    mut sink: Box<dyn PcmSink>,
    format: AudioFormat,
) {
    let mut flushed = 0;
    let mut pcm = Vec::new();
    let per_second = u64::from(format.sample_rate);
    while !shared.closing.load(Ordering::Acquire) {
        let wanted = shared.audio_flush.load(Ordering::Acquire);
        if wanted != flushed {
            flushed = wanted;
            // Records of the old generation still in the ring are read and
            // dropped by their generation below; records of the new one are
            // never discarded. A device that cannot flush plays its tail; the
            // clock still follows what it reports.
            let _ = sink.flush();
        }
        let playing = lock(&shared.state).playing;
        let chunk = if playing {
            match reader.read(&mut pcm) {
                Ok(chunk) => chunk,
                Err(corrupt) => {
                    shared.violation(&corrupt.to_string());
                    return;
                }
            }
        } else {
            None
        };
        let Some(chunk) = chunk else {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        };
        let (current, rate) = {
            let state = lock(&shared.state);
            (state.generation, state.clock.rate_milli())
        };
        if chunk.generation != current {
            lock(&shared.state).stats.stale_audio_chunks += 1;
            continue;
        }
        apply_gain(
            &mut pcm,
            shared.gain.load(Ordering::Acquire),
            shared.muted.load(Ordering::Acquire),
        );
        if sink.write(&pcm).is_err() {
            lock(&shared.state)
                .error
                .get_or_insert(ProviderError::DependencyMissing(
                    "audio device failed".into(),
                ));
            shared.arrived.notify_all();
            return;
        }
        let latency = sink.latency().unwrap_or_default();
        // At a rate other than 1x a chunk of `frames` covers that many
        // sample periods of media times the rate, and so does the device's
        // queue: every chunk of a generation was stretched at the clock's
        // rate, which changes only with a restart.
        let span_us = media_us(
            u128::from(chunk.frames) * 1_000_000 / u128::from(per_second),
            rate,
        );
        let latency_us = media_us(latency.as_micros(), rate);
        // The chunk's time comes from the worker: no value may overflow.
        let audible = chunk
            .pts_us
            .saturating_add(span_us)
            .saturating_sub(latency_us);
        let mono = shared.mono_us();
        let mut state = lock(&shared.state);
        // A seek may have landed while the sink call blocked.
        if chunk.generation != state.generation {
            state.stats.stale_audio_chunks += 1;
            continue;
        }
        state.stats.audio_chunks += 1;
        if state.waiting_audio {
            state.waiting_audio = false;
            state.clock.set(audible, mono);
            if state.playing {
                state.clock.start(mono);
            }
        } else if state.playing {
            state.clock.follow(audible, mono);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;

    use lt_format_api::stream::BoundInfo;

    use super::*;

    const BOX: (u32, u32) = (64, 36);

    #[test]
    fn gain_scales_samples_and_mute_or_zero_silences_them() {
        let pcm = |values: &[i16]| -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect()
        };
        let mut half = pcm(&[1000, -1000, i16::MAX, i16::MIN]);
        apply_gain(&mut half, UNITY_GAIN / 2, false);
        assert_eq!(half, pcm(&[500, -500, 16383, -16384]));
        let mut unity = pcm(&[7, -7]);
        apply_gain(&mut unity, UNITY_GAIN, false);
        assert_eq!(unity, pcm(&[7, -7]));
        for (gain, muted) in [(UNITY_GAIN, true), (0, false)] {
            let mut silenced = pcm(&[1, 2, 3]);
            apply_gain(&mut silenced, gain, muted);
            assert_eq!(silenced, pcm(&[0, 0, 0]));
        }
    }

    #[test]
    fn wall_time_becomes_media_time_at_the_rate() {
        assert_eq!(media_us(1_000_000, 1000), 1_000_000);
        assert_eq!(media_us(1_000_000, 250), 250_000);
        assert_eq!(media_us(1_000_000, 4000), 4_000_000);
        assert_eq!(media_us(u128::MAX / 1000, 4000), i64::MAX);
    }

    fn info() -> MediaInfo {
        MediaInfo {
            container: "fake".into(),
            duration_us: Some(10_000_000),
            width: BOX.0,
            height: BOX.1,
            frame_rate_milli: 30_000,
            seekable: true,
            tracks: Vec::new(),
        }
    }

    fn caps() -> StreamCaps {
        StreamCaps {
            max_width: BOX.0,
            max_height: BOX.1,
            max_fps: 0,
            audio: None,
            audio_lead_ms: 0,
            clock: ClockMaster::Host,
        }
    }

    fn source() -> StreamSource {
        StreamSource::from_span(File::open("/dev/null").unwrap(), 0, 0, None).unwrap()
    }

    /// What a scripted worker sees: its end of the connection and the arena
    /// the host bound.
    struct Fake {
        channel: Channel,
        arena: FrameArena,
    }

    impl Fake {
        fn recv(&self) -> StreamHost {
            self.channel.recv::<StreamHost>(None).unwrap().0
        }

        fn send(&self, message: StreamWorker) {
            self.channel.send(&message, &[]).unwrap();
        }

        fn frame(&self, generation: u32, slot: u32, pts_us: i64) -> StreamWorker {
            StreamWorker::FrameReady(FrameMeta {
                generation,
                slot,
                pts_us,
                duration_us: 33_333,
                width: BOX.0,
                height: BOX.1,
            })
        }
    }

    /// Starts a session against a scripted worker that completes the
    /// handshake and then runs `script`.
    fn session_with(script: impl FnOnce(Fake) + Send + 'static) -> (MediaSession, JoinHandle<()>) {
        scripted(info(), caps(), None, script)
    }

    /// Like [`session_with`], with the media, caps and sink the caller picks.
    fn scripted(
        media: MediaInfo,
        caps: StreamCaps,
        sink: Option<Box<dyn PcmSink>>,
        script: impl FnOnce(Fake) + Send + 'static,
    ) -> (MediaSession, JoinHandle<()>) {
        scripted_with(media, caps, sink, |_| (), script)
    }

    /// [`scripted`] with an edit of the stream's spec first.
    fn scripted_with(
        media: MediaInfo,
        caps: StreamCaps,
        sink: Option<Box<dyn PcmSink>>,
        edit: impl FnOnce(&mut StreamSpec),
        script: impl FnOnce(Fake) + Send + 'static,
    ) -> (MediaSession, JoinHandle<()>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = fake_worker(theirs, media, script);
        let mut spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        edit(&mut spec);
        let session = MediaSession::attach(&spec, ours, &source(), caps, sink).unwrap();
        (session, worker)
    }

    /// Runs a scripted worker on `theirs` that completes the handshake for
    /// `media` and then runs `script`.
    fn fake_worker(
        theirs: UnixStream,
        media: MediaInfo,
        script: impl FnOnce(Fake) + Send + 'static,
    ) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let channel = Channel::new(theirs);
            let (hello, _) = channel.recv::<StreamHost>(None).unwrap();
            let StreamHost::Hello { backend, .. } = hello else {
                panic!("expected hello");
            };
            channel
                .send(
                    &StreamWorker::HelloAck {
                        protocol: STREAM_PROTOCOL,
                        backend,
                        library: "fake 1".into(),
                    },
                    &[],
                )
                .unwrap();
            let (open, fds) = channel.recv::<StreamHost>(None).unwrap();
            assert!(matches!(open, StreamHost::Open { .. }));
            assert_eq!(fds.len(), 1);
            channel.send(&StreamWorker::Opened(Ok(media)), &[]).unwrap();
            testing::answer_preparation(&channel, Err(ProviderError::Unsupported));
            let (bind, mut fds) = channel.recv::<StreamHost>(None).unwrap();
            let StreamHost::Bind(caps) = bind else {
                panic!("expected bind");
            };
            // The frame arena comes first; a ring may follow it.
            let fd: OwnedFd = fds.remove(0);
            let layout = FrameLayout::new(caps.max_width, caps.max_height, SLOTS).unwrap();
            let arena = FrameArena::map(&fd, layout).unwrap();
            channel
                .send(
                    &StreamWorker::Bound(Ok(BoundInfo {
                        slots: SLOTS,
                        row_stride: layout.row_stride(),
                    })),
                    &[],
                )
                .unwrap();
            script(Fake { channel, arena });
        })
    }

    fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_due_frame_is_shown_once_and_its_slot_goes_back_to_the_worker() {
        let (session, worker) = session_with(|fake| {
            // SAFETY: the fake worker owns slot 1 until it delivers it.
            unsafe { fake.arena.with_slot_mut(1, |slot| slot[0] = 9) }.unwrap();
            fake.send(fake.frame(0, 1, 0));
            assert_eq!(fake.recv(), StreamHost::Play);
            assert_eq!(fake.recv(), StreamHost::Release { slot: 1 });
        });
        session.play().unwrap();
        eventually("the frame", || session.stats().1.frames_received == 1);
        let lease = session.next_frame().expect("frame 0 is due at once");
        assert_eq!((lease.pts_us(), lease.generation()), (0, 0));
        assert_eq!((lease.width(), lease.height()), BOX);
        assert_eq!(lease.pixels()[0], 9);
        assert!(lease.stride() >= BOX.0 as usize * 4);
        assert!(session.next_frame().is_none());
        drop(lease);
        worker.join().unwrap();
        assert_eq!(session.stats().0.presented, 1);
        assert_eq!(session.info().container, "fake");
        assert_eq!(session.library(), "fake 1");
    }

    #[test]
    fn frames_from_before_the_latest_seek_are_dropped_and_their_slot_returned() {
        let (session, worker) = session_with(|fake| {
            let StreamHost::Seek { generation, .. } = fake.recv() else {
                panic!("expected seek");
            };
            assert_eq!(generation, 1);
            // The worker's frame from before the seek was already in flight.
            fake.send(fake.frame(0, 0, 33_333));
            assert_eq!(fake.recv(), StreamHost::Release { slot: 0 });
            fake.send(fake.frame(1, 2, 5_000_000));
            assert_eq!(fake.recv(), StreamHost::Release { slot: 2 });
        });
        assert_eq!(session.seek(5_000_000, SeekMode::Exact).unwrap(), 1);
        eventually("both frames", || session.stats().1.frames_received == 2);
        assert_eq!(session.stats().1.stale_frames, 1);
        let lease = session.next_frame().expect("the new frame is due");
        assert_eq!((lease.generation(), lease.pts_us()), (1, 5_000_000));
        assert!(session.next_frame().is_none());
        drop(lease);
        worker.join().unwrap();
        let (_, seeks) = session.take_records();
        assert_eq!(seeks.len(), 1);
        assert_eq!(seeks[0].target_us, 5_000_000);
        assert!(seeks[0].first_frame_us.is_some() && seeks[0].presented_us.is_some());
    }

    #[test]
    fn a_presented_ffmpeg_seek_waits_for_its_own_decoder_flush_report() {
        let (session, worker) = scripted_with(
            info(),
            caps(),
            None,
            |spec| spec.backend = BackendKind::Ffmpeg,
            |fake| {
                let StreamHost::Seek { generation, .. } = fake.recv() else {
                    panic!("expected a seek");
                };
                fake.send(StreamWorker::Flushed { generation });
                fake.send(StreamWorker::FlushComplete { generation: 0 });
                fake.send(fake.frame(generation, 0, 0));
                assert_eq!(fake.recv(), StreamHost::Release { slot: 0 });
                fake.send(StreamWorker::FlushComplete { generation });
            },
        );
        let generation = session.seek(0, SeekMode::Exact).unwrap();
        eventually("the new picture", || session.stats().1.frames_received == 1);
        let lease = session.next_frame().unwrap();
        assert!(session.seek_timing(generation).is_none());
        drop(lease);
        eventually("the decoder flush", || {
            let Some(record) = session.seek_timing(generation) else {
                return false;
            };
            assert_eq!(record.generation, generation);
            assert!(record.flush_complete_us.unwrap() >= record.presented_us.unwrap());
            assert!(record.flushed_us.unwrap() <= record.first_frame_us.unwrap());
            true
        });
        worker.join().unwrap();
    }

    fn assert_killed(session: &MediaSession, worker: JoinHandle<()>) {
        eventually("the violation", || session.error().is_some());
        assert!(matches!(
            session.error(),
            Some(ProviderError::OutputRejected(text)) if text.contains("protocol")
        ));
        // The session keeps the worker's own error rather than a bare
        // "closed".
        assert!(matches!(
            session.play(),
            Err(StreamError::Worker(ProviderError::OutputRejected(text))) if text.contains("protocol")
        ));
        worker.join().unwrap();
    }

    #[test]
    fn a_volume_that_is_not_a_number_leaves_the_volume_alone() {
        let (session, worker) = session_with(|_| {});
        session.set_volume(0.5);
        for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            session.set_volume(odd);
            assert!((session.volume() - 0.5).abs() < 1e-4, "{odd}");
        }
        session.set_volume(2.0);
        assert!((session.volume() - 1.0).abs() < 1e-6);
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn only_a_read_only_or_sealed_source_reaches_a_worker() {
        let writable = tempfile::tempfile().unwrap();
        assert!(matches!(
            check_read_only(&writable),
            Err(StreamError::WritableSource)
        ));
        check_read_only(&File::open("/dev/null").unwrap()).unwrap();
        // The handshake refuses before it says anything to the worker.
        let (ours, theirs) = UnixStream::pair().unwrap();
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        let source = StreamSource::from_span(writable, 0, 0, None).unwrap();
        let refused = MediaSession::attach(&spec, ours, &source, caps(), None);
        assert!(matches!(refused, Err(StreamError::WritableSource)));
        theirs.set_nonblocking(true).unwrap();
        let mut byte = [0_u8];
        assert_eq!(
            std::io::Read::read(&mut &theirs, &mut byte).unwrap_or(0),
            0,
            "nothing was sent"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_memfd_reaches_a_worker_only_sealed_against_writes() {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
        let memfd = || {
            File::from(
                memfd_create("source", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).unwrap(),
            )
        };
        let open = memfd();
        assert!(matches!(
            check_read_only(&open),
            Err(StreamError::WritableSource)
        ));
        // Sealed against writes but free to drop seals later is not enough.
        let unsealed_seals = memfd();
        fcntl_add_seals(&unsealed_seals, SealFlags::WRITE).unwrap();
        assert!(matches!(
            check_read_only(&unsealed_seals),
            Err(StreamError::WritableSource)
        ));
        let sealed = memfd();
        fcntl_add_seals(&sealed, SealFlags::WRITE | SealFlags::SEAL).unwrap();
        check_read_only(&sealed).unwrap();
        // What `media::spool` hands out passes.
        let mut named = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut named, b"media").unwrap();
        let file = lt_source::FileSource::open(named.path()).unwrap();
        let spooled = crate::media::spool(&file, None, u64::MAX).unwrap();
        check_read_only(&spooled.file).unwrap();
    }

    #[test]
    fn a_frame_for_a_slot_the_host_already_holds_is_a_violation() {
        let (session, worker) = session_with(|fake| {
            fake.send(fake.frame(0, 0, 0));
            fake.send(fake.frame(0, 0, 33_333));
        });
        assert_killed(&session, worker);
    }

    #[test]
    fn a_frame_from_a_generation_the_host_never_asked_for_is_a_violation() {
        let (session, worker) = session_with(|fake| fake.send(fake.frame(7, 0, 0)));
        assert_killed(&session, worker);
    }

    #[test]
    fn a_frame_outside_the_bound_box_or_slot_range_is_a_violation() {
        let (session, worker) = session_with(|fake| {
            fake.send(StreamWorker::FrameReady(FrameMeta {
                generation: 0,
                slot: 0,
                pts_us: 0,
                duration_us: 1,
                width: BOX.0 + 1,
                height: BOX.1,
            }));
        });
        assert_killed(&session, worker);
        let (session, worker) = session_with(|fake| fake.send(fake.frame(0, 3, 0)));
        assert_killed(&session, worker);
    }

    #[test]
    fn a_handshake_reply_after_the_handshake_is_a_violation() {
        let (session, worker) = session_with(|fake| {
            fake.send(StreamWorker::Opened(Ok(info())));
        });
        assert_killed(&session, worker);
    }

    #[test]
    fn a_failure_event_is_reported_and_a_closed_connection_means_the_worker_is_gone() {
        let (session, worker) = session_with(|fake| {
            fake.send(StreamWorker::Failed(ProviderError::Corrupt("bad".into())));
        });
        eventually("the failure", || session.error().is_some());
        assert_eq!(session.error(), Some(ProviderError::Corrupt("bad".into())));
        worker.join().unwrap();
        let (session, worker) = session_with(drop);
        worker.join().unwrap();
        eventually("the close", || session.error().is_some());
        assert_eq!(session.error(), Some(ProviderError::WorkerGone));
    }

    #[test]
    fn frames_before_the_open_reply_fail_the_start() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let channel = Channel::new(theirs);
            let (hello, _) = channel.recv::<StreamHost>(None).unwrap();
            let StreamHost::Hello { backend, .. } = hello else {
                panic!("expected hello");
            };
            let ack = StreamWorker::HelloAck {
                protocol: STREAM_PROTOCOL,
                backend,
                library: String::new(),
            };
            channel.send(&ack, &[]).unwrap();
            let _ = channel.recv::<StreamHost>(None).unwrap();
            // A stream worker emitting frames without a bind (PLAN §6.7).
            let early = StreamWorker::FrameReady(FrameMeta {
                generation: 0,
                slot: 0,
                pts_us: 0,
                duration_us: 1,
                width: 1,
                height: 1,
            });
            channel.send(&early, &[]).unwrap();
        });
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        let started = MediaSession::attach(&spec, ours, &source(), caps(), None);
        assert!(matches!(
            started,
            Err(StreamError::Wire {
                error: WireError::Protocol(_),
                last_event: Some(event),
                ..
            }) if matches!(*event, StreamWorker::FrameReady(_))
        ));
        worker.join().unwrap();
    }

    #[test]
    fn start_timeouts_report_the_workers_last_typed_event() {
        // Silent before HelloAck: no typed event yet.
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let mut spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        spec.start = Duration::from_millis(40);
        let err = MediaSession::attach(&spec, ours, &source(), caps(), None)
            .err()
            .unwrap();
        assert!(matches!(
            err,
            StreamError::Wire {
                error: WireError::Timeout,
                last_event: None,
                ..
            }
        ));
        let display = err.to_string();
        assert!(display.contains("deadline passed"), "{display}");
        assert!(display.contains("last event: none"), "{display}");

        // Answers HelloAck, then stalls on Open: last event is HelloAck.
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let channel = Channel::new(theirs);
            let _ = channel.recv::<StreamHost>(None).unwrap();
            let ack = StreamWorker::HelloAck {
                protocol: STREAM_PROTOCOL,
                backend: BackendKind::Gstreamer,
                library: "GStreamer test".into(),
            };
            channel.send(&ack, &[]).unwrap();
            let _ = channel.recv::<StreamHost>(None).unwrap();
            // Hold the connection open until the host's open deadline fires.
            std::thread::sleep(Duration::from_millis(200));
        });
        let mut spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Gstreamer);
        spec.open = Duration::from_millis(40);
        let err = MediaSession::attach(&spec, ours, &source(), caps(), None)
            .err()
            .unwrap();
        assert!(matches!(
            &err,
            StreamError::Wire {
                error: WireError::Timeout,
                last_event: Some(event),
                ..
            } if matches!(
                event.as_ref(),
                StreamWorker::HelloAck {
                    backend: BackendKind::Gstreamer,
                    ..
                }
            )
        ));
        let display = err.to_string();
        assert!(display.contains("deadline passed"), "{display}");
        assert!(display.contains("HelloAck"), "{display}");
        assert!(display.contains("GStreamer test"), "{display}");
        worker.join().unwrap();

        // Answers HelloAck and Opened, then stalls on Describe: last event is
        // Opened.
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let channel = Channel::new(theirs);
            let _ = channel.recv::<StreamHost>(None).unwrap();
            let ack = StreamWorker::HelloAck {
                protocol: STREAM_PROTOCOL,
                backend: BackendKind::Synthetic,
                library: "fake".into(),
            };
            channel.send(&ack, &[]).unwrap();
            let _ = channel.recv::<StreamHost>(None).unwrap();
            channel
                .send(&StreamWorker::Opened(Ok(info())), &[])
                .unwrap();
            let _ = channel.recv::<StreamHost>(None).unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });
        let mut spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        spec.open = Duration::from_millis(40);
        let err = MediaSession::attach(&spec, ours, &source(), caps(), None)
            .err()
            .unwrap();
        assert!(matches!(
            &err,
            StreamError::Wire {
                error: WireError::Timeout,
                last_event: Some(event),
                ..
            } if matches!(event.as_ref(), StreamWorker::Opened(Ok(_)))
        ));
        let display = err.to_string();
        assert!(display.contains("Opened"), "{display}");
        worker.join().unwrap();
    }

    #[test]
    fn a_worker_that_refuses_the_open_or_the_hello_fails_the_start_with_its_reason() {
        for refuse_open in [true, false] {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let worker = std::thread::spawn(move || {
                let channel = Channel::new(theirs);
                let _ = channel.recv::<StreamHost>(None).unwrap();
                if refuse_open {
                    let ack = StreamWorker::HelloAck {
                        protocol: STREAM_PROTOCOL,
                        backend: BackendKind::Synthetic,
                        library: String::new(),
                    };
                    channel.send(&ack, &[]).unwrap();
                    let _ = channel.recv::<StreamHost>(None).unwrap();
                    let refused = StreamWorker::Opened(Err(ProviderError::Unsupported));
                    channel.send(&refused, &[]).unwrap();
                } else {
                    let failed = StreamWorker::Failed(ProviderError::DependencyMissing("x".into()));
                    channel.send(&failed, &[]).unwrap();
                }
            });
            let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
            let started = MediaSession::attach(&spec, ours, &source(), caps(), None);
            let expected = if refuse_open {
                ProviderError::Unsupported
            } else {
                ProviderError::DependencyMissing("x".into())
            };
            assert!(matches!(started, Err(StreamError::Worker(error)) if error == expected));
            worker.join().unwrap();
        }
    }

    #[test]
    fn turning_audio_off_lets_the_clock_run_free_and_turning_it_on_waits_again() {
        use lt_format_api::stream::{TrackInfo, TrackKind};
        let audio = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let mut media = info();
        media.tracks.push(TrackInfo {
            kind: TrackKind::Audio,
            id: 1,
            codec: "fake".into(),
            language: None,
            title: None,
            default: true,
        });
        let caps = StreamCaps {
            audio: Some(audio),
            audio_lead_ms: 400,
            ..caps()
        };
        let sink: Option<Box<dyn PcmSink>> =
            Some(Box::new(ClockedSink::new(audio, Duration::from_millis(50))));
        let (session, worker) = scripted(media, caps, sink, |fake| {
            // Play, then the two track changes; the worker sends no audio.
            assert_eq!(fake.recv(), StreamHost::Play);
            assert!(matches!(
                fake.recv(),
                StreamHost::SelectTrack { id: None, .. }
            ));
            assert!(matches!(
                fake.recv(),
                StreamHost::SelectTrack { id: Some(1), .. }
            ));
        });
        session.play().unwrap();
        // Waiting for audio that has not arrived: the clock holds.
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(session.clock_us(), 0);
        session.select_track(TrackKind::Audio, None).unwrap();
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            session.clock_us() >= 80_000,
            "clock {} should run without audio",
            session.clock_us()
        );
        session.select_track(TrackKind::Audio, Some(1)).unwrap();
        let held = session.clock_us();
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            session.clock_us() - held < 20_000,
            "the clock waits for audio again"
        );
        worker.join().unwrap();
    }

    #[test]
    fn a_worker_master_stream_waits_for_the_workers_position_then_follows_it() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (report_clock, wait_to_report) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let channel = Channel::new(theirs);
            let _ = channel.recv::<StreamHost>(None).unwrap();
            let ack = StreamWorker::HelloAck {
                protocol: STREAM_PROTOCOL,
                backend: BackendKind::Mpv,
                library: String::new(),
            };
            channel.send(&ack, &[]).unwrap();
            let _ = channel.recv::<StreamHost>(None).unwrap();
            channel
                .send(&StreamWorker::Opened(Ok(info())), &[])
                .unwrap();
            testing::answer_preparation(&channel, Err(ProviderError::Unsupported));
            let (bind, mut fds) = channel.recv::<StreamHost>(None).unwrap();
            let StreamHost::Bind(caps) = bind else {
                panic!("expected bind");
            };
            assert_eq!(caps.clock, ClockMaster::Worker);
            assert!(caps.audio.is_none());
            assert_eq!(fds.len(), 1);
            let layout = FrameLayout::new(caps.max_width, caps.max_height, SLOTS).unwrap();
            let bound = BoundInfo {
                slots: SLOTS,
                row_stride: layout.row_stride(),
            };
            channel.send(&StreamWorker::Bound(Ok(bound)), &[]).unwrap();
            assert_eq!(
                channel.recv::<StreamHost>(None).unwrap().0,
                StreamHost::Play
            );
            wait_to_report.recv().unwrap();
            let clock = |generation, media_us| StreamWorker::Clock {
                generation,
                media_us,
            };
            channel.send(&clock(0, 5_000_000), &[]).unwrap();
            channel.send(&clock(9, 1), &[]).unwrap();
            drop(fds.pop());
            channel
        });
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Mpv);
        let mut caps = caps();
        caps.clock = ClockMaster::Worker;
        let session = MediaSession::attach(&spec, ours, &source(), caps, None).unwrap();
        session.play().unwrap();
        // Not running until the worker reports.
        assert_eq!(session.clock_us(), 0);
        report_clock.send(()).unwrap();
        eventually("the worker's clock", || session.clock_us() >= 5_000_000);
        // A report for another generation never moves it.
        std::thread::sleep(Duration::from_millis(20));
        assert!(session.clock_us() >= 5_000_000);
        drop(worker.join().unwrap());
    }

    #[test]
    fn worker_clock_reports_are_ignored_by_a_host_master_stream() {
        let (session, worker) = session_with(|fake| {
            assert_eq!(fake.recv(), StreamHost::Play);
            fake.send(StreamWorker::Clock {
                generation: 0,
                media_us: 9_000_000,
            });
            fake.send(fake.frame(0, 0, 0));
        });
        session.play().unwrap();
        eventually("the frame", || session.stats().1.frames_received == 1);
        worker.join().unwrap();
        assert!(session.clock_us() < 1_000_000);
    }

    fn audio_media_and_caps() -> (MediaInfo, StreamCaps, AudioFormat) {
        use lt_format_api::stream::{TrackInfo, TrackKind};
        let audio = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let mut media = info();
        media.tracks.push(TrackInfo {
            kind: TrackKind::Audio,
            id: 1,
            codec: "fake".into(),
            language: None,
            title: None,
            default: true,
        });
        let caps = StreamCaps {
            audio: Some(audio),
            audio_lead_ms: 400,
            ..caps()
        };
        (media, caps, audio)
    }

    #[test]
    fn a_seek_past_the_end_of_the_audio_lets_the_clock_run_on_host_time() {
        let (media, caps, audio) = audio_media_and_caps();
        let sink: Option<Box<dyn PcmSink>> =
            Some(Box::new(ClockedSink::new(audio, Duration::from_millis(50))));
        let (session, worker) = scripted(media, caps, sink, |fake| {
            assert_eq!(fake.recv(), StreamHost::Play);
            let StreamHost::Seek { generation, .. } = fake.recv() else {
                panic!("expected a seek");
            };
            // A report for an older generation changes nothing; the current
            // one says the audio is over.
            fake.send(StreamWorker::AudioEnded {
                generation: generation - 1,
            });
            std::thread::sleep(Duration::from_millis(100));
            fake.send(StreamWorker::AudioEnded { generation });
            // Keep the connection until the host is done.
            let _ = fake.channel.recv::<StreamHost>(None);
        });
        session.play().unwrap();
        session.seek(9_000_000, SeekMode::Exact).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(session.clock_us(), 9_000_000, "still waiting for PCM");
        eventually("the clock to run without audio", || {
            session.clock_us() > 9_050_000
        });
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn generations_reach_the_worker_in_order_when_seeks_race() {
        let (session, worker) = session_with(|fake| {
            let mut last = 0;
            // Reads until the host closes the connection; a generation out
            // of order fails the thread, which the test joins.
            while let Ok((message, _)) = fake.channel.recv::<StreamHost>(None) {
                match message {
                    StreamHost::Seek { generation, .. } => {
                        assert!(generation > last, "{generation} after {last}");
                        last = generation;
                    }
                    StreamHost::Release { .. } => {}
                    other => panic!("unexpected {other:?}"),
                }
            }
            assert_eq!(last, 400, "every seek arrived");
        });
        let session = Arc::new(session);
        let seekers: Vec<_> = (0..4)
            .map(|n| {
                let session = Arc::clone(&session);
                std::thread::spawn(move || {
                    for step in 0..100 {
                        session
                            .seek(i64::from(n) * 1_000_000 + step, SeekMode::Exact)
                            .unwrap();
                    }
                })
            })
            .collect();
        for seeker in seekers {
            seeker.join().unwrap();
        }
        assert_eq!(session.error(), None);
        drop(Arc::into_inner(session));
        worker.join().unwrap();
    }

    #[test]
    fn a_worker_that_stops_reading_is_killed_instead_of_blocking_the_host() {
        let (session, worker) = scripted_with(
            info(),
            caps(),
            None,
            |spec| spec.send_timeout = Duration::from_millis(50),
            |fake| {
                // Never read again; hold the connection a while.
                std::thread::sleep(Duration::from_secs(3));
                drop(fake);
            },
        );
        let started = Instant::now();
        // Fill the socket: each command is a few bytes, the buffer is
        // a couple of hundred kilobytes.
        let send_err = loop {
            match session.set_rate(1000) {
                Ok(()) => assert!(started.elapsed() < Duration::from_secs(10), "never blocked"),
                Err(error) => break error,
            }
        };
        assert!(matches!(
            &send_err,
            StreamError::Wire {
                error: WireError::Timeout,
                last_event: Some(event),
                ..
            } if matches!(event.as_ref(), StreamWorker::Bound(Ok(_)))
        ));
        let error = session.error();
        assert!(
            matches!(&error, Some(ProviderError::OutputRejected(text)) if text.contains("protocol")),
            "{error:?}"
        );
        assert!(matches!(
            session.last_event(),
            Some(StreamWorker::Bound(Ok(_)))
        ));
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn a_malformed_frame_from_the_worker_kills_it_and_closes_the_stream() {
        let (session, worker) = session_with(|fake| {
            use std::io::Write;
            // A frame whose payload is not a message: a valid header, then junk.
            let mut junk = vec![4, 0, 0, 0];
            junk.extend_from_slice(&lt_format_api::wire::PROTOCOL_VERSION.to_le_bytes());
            junk.extend_from_slice(&[0xee; 4]);
            fake.channel.stream().write_all(&junk).unwrap();
            let _ = fake.channel.recv::<StreamHost>(None);
        });
        assert_killed(&session, worker);
    }

    /// A wall clock that panics when the stream's reader thread reads it.
    struct PanicsOnTheReader(SystemClock);

    impl HostClock for PanicsOnTheReader {
        fn elapsed(&self) -> Duration {
            if std::thread::current().name() == Some("lt-stream-reader") {
                panic!("injected reader panic");
            }
            self.0.elapsed()
        }
    }

    /// Asserts that a panic on one of the session's threads ended the
    /// stream: the session reports the worker gone, and the worker saw its
    /// connection close.
    fn assert_ended_by_a_panic(session: &MediaSession, worker: JoinHandle<()>) {
        eventually("the stream to fail", || session.error().is_some());
        assert_eq!(session.error(), Some(ProviderError::WorkerGone));
        assert!(matches!(
            session.play(),
            Err(StreamError::Worker(ProviderError::WorkerGone))
        ));
        worker.join().unwrap();
    }

    #[test]
    fn a_panic_on_the_reader_thread_ends_the_stream_and_stops_the_worker() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = fake_worker(theirs, info(), |fake| {
            // Handling a frame reads the clock.
            fake.send(fake.frame(0, 0, 0));
            assert!(fake.channel.recv::<StreamHost>(None).is_err());
        });
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        let clock = Arc::new(PanicsOnTheReader(SystemClock::new()));
        let session =
            MediaSession::attach_with_clock(&spec, ours, &source(), caps(), None, clock).unwrap();
        assert_ended_by_a_panic(&session, worker);
    }

    /// A device that panics when the audio thread flushes it for a seek.
    struct PanicsOnFlush;

    impl PcmSink for PanicsOnFlush {
        fn write(&mut self, _: &[u8]) -> io::Result<()> {
            Ok(())
        }

        fn latency(&mut self) -> io::Result<Duration> {
            Ok(Duration::ZERO)
        }

        fn flush(&mut self) -> io::Result<()> {
            panic!("injected audio device panic");
        }
    }

    #[test]
    fn a_panic_on_the_audio_thread_ends_the_stream_and_stops_the_worker() {
        let (media, caps, _) = audio_media_and_caps();
        let (session, worker) = scripted(media, caps, Some(Box::new(PanicsOnFlush)), |fake| {
            // The seek may or may not reach the worker before the host
            // stops it.
            while fake.channel.recv::<StreamHost>(None).is_ok() {}
        });
        // The seek wakes the audio thread to flush the device.
        let _ = session.seek(0, SeekMode::Exact);
        assert_ended_by_a_panic(&session, worker);
    }

    #[test]
    fn extreme_timestamps_from_the_worker_cannot_overflow_the_host() {
        let (session, worker) = session_with(|fake| {
            assert_eq!(fake.recv(), StreamHost::Play);
            let StreamHost::Seek { .. } = fake.recv() else {
                panic!("expected a seek");
            };
            fake.send(fake.frame(1, 0, i64::MAX));
            fake.send(fake.frame(1, 1, i64::MIN));
            let _ = fake.channel.recv::<StreamHost>(None);
        });
        session.play().unwrap();
        session.seek(i64::MIN, SeekMode::Exact).unwrap();
        eventually("the frames", || session.stats().1.frames_received == 2);
        // The clock sits at the bottom of the range and the next frame at
        // the top: their difference does not fit an i64.
        let wait = session.until_next_frame();
        assert!(wait.is_none_or(|wait| wait > Duration::from_secs(1)));
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn subtitle_cues_in_the_past_are_dropped_and_the_current_one_still_shows() {
        let (session, worker) = session_with(|fake| {
            let cue = |start_us: i64, text: &str| StreamWorker::Subtitle {
                generation: 0,
                start_us,
                end_us: start_us + 1_000_000,
                text: text.into(),
            };
            for n in 0..2_000 {
                fake.send(cue(-10_000_000 - n * 2_000_000, "old"));
            }
            fake.send(cue(0, "now"));
            let _ = fake.channel.recv::<StreamHost>(None);
        });
        eventually("the current cue", || {
            session.subtitle().as_deref() == Some("now")
        });
        let kept = lock(&session.shared.state).cue.len();
        assert!(
            kept <= 2,
            "{kept} cues kept; the past ones were not dropped"
        );
        assert!(session.error().is_none());
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn more_subtitle_cues_ahead_of_the_clock_than_any_queue_holds_is_a_violation() {
        let (session, worker) = session_with(|fake| {
            for n in 0..=MAX_CUES_AHEAD as i64 {
                fake.send(StreamWorker::Subtitle {
                    generation: 0,
                    start_us: 100_000_000 + n,
                    end_us: 101_000_000 + n,
                    text: "ahead".into(),
                });
            }
            let _ = fake.channel.recv::<StreamHost>(None);
        });
        assert_killed(&session, worker);
    }

    #[test]
    fn the_player_keeps_no_records_of_frames_or_seeks() {
        let spec = StreamSpec::player(PathBuf::from("w"));
        assert!(!spec.record_timings && spec.confine);
        assert_eq!(spec.backend, BackendKind::Ffmpeg);
        assert_eq!(spec.subtitle_bytes, PLAYER_SUBTITLE_BYTES);
        let (session, worker) = scripted_with(
            info(),
            caps(),
            None,
            |spec| spec.record_timings = false,
            |fake| {
                let StreamHost::Seek { generation, .. } = fake.recv() else {
                    panic!("expected seek");
                };
                fake.send(fake.frame(generation, 1, 5_000_000));
                assert_eq!(fake.recv(), StreamHost::Release { slot: 1 });
            },
        );
        let generation = session.seek(5_000_000, SeekMode::Exact).unwrap();
        eventually("the frame", || session.stats().1.frames_received == 1);
        assert_eq!(session.next_frame().unwrap().generation(), generation);
        worker.join().unwrap();
        assert_eq!(session.stats().0.presented, 1);
        let (presents, seeks) = session.take_records();
        assert!(presents.is_empty() && seeks.is_empty());
        assert!(session.seek_timing(generation).is_none());
    }

    #[test]
    fn subtitles_queued_past_the_byte_cap_are_a_violation() {
        let cap = |spec: &mut StreamSpec| spec.subtitle_bytes = 8;
        let (session, worker) = scripted_with(info(), caps(), None, cap, |fake| {
            for n in 0..2 {
                fake.send(StreamWorker::Subtitle {
                    generation: 0,
                    start_us: 100_000_000 + n,
                    end_us: 101_000_000 + n,
                    text: "ahead".into(),
                });
            }
            let _ = fake.channel.recv::<StreamHost>(None);
        });
        assert_killed(&session, worker);
        let (session, worker) = scripted_with(info(), caps(), None, cap, |fake| {
            fake.send(StreamWorker::BitmapSubtitle(BitmapCue {
                generation: 0,
                start_us: 100_000_000,
                end_us: i64::MAX,
                canvas_width: 4,
                canvas_height: 4,
                rects: vec![lt_format_api::stream::BitmapRect {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 2,
                    bgra: vec![0; 16],
                }],
            }));
            let _ = fake.channel.recv::<StreamHost>(None);
        });
        assert_killed(&session, worker);
    }

    #[test]
    fn a_cancelled_start_spawns_nothing_and_a_cancel_wakes_a_waiting_handshake() {
        let cancel = StreamCancel::default();
        cancel.cancel();
        assert!(cancel.flag().load(Ordering::Acquire));
        let mut spec = StreamSpec::new(PathBuf::from("/nonexistent"), BackendKind::Synthetic);
        assert!(matches!(
            PreparedStream::start_with_cancel(&spec, &source(), Some(&cancel)),
            Err(StreamError::Closed)
        ));

        // A worker that never says hello holds the start until the cancel.
        let dir = tempfile::tempdir().unwrap();
        let silent = dir.path().join("silent");
        std::fs::write(&silent, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&silent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        spec.program = silent;
        let cancel = Arc::new(StreamCancel::default());
        let canceller = Arc::clone(&cancel);
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            canceller.cancel();
        });
        let began = Instant::now();
        assert!(PreparedStream::start_with_cancel(&spec, &source(), Some(&cancel)).is_err());
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "{:?}",
            began.elapsed()
        );
        waker.join().unwrap();
    }

    #[test]
    fn a_spec_gives_a_stalled_worker_five_seconds_by_default() {
        let spec = StreamSpec::new(PathBuf::from("w"), BackendKind::Ffmpeg);
        assert_eq!(spec.send_timeout, Duration::from_secs(5));
    }

    #[test]
    fn cpu_lists_take_numbers_and_ranges() {
        assert_eq!(
            parse_cpu_list("0-3,16,18-19"),
            Ok(vec![0, 1, 2, 3, 16, 18, 19])
        );
        assert_eq!(parse_cpu_list("5"), Ok(vec![5]));
        for bad in ["", "a", "3-1", "1-", "-2", "1,,2"] {
            assert!(parse_cpu_list(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_span_outside_its_file_is_refused() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(10).unwrap();
        assert!(StreamSource::from_span(file.try_clone().unwrap(), 5, 5, None).is_ok());
        assert!(StreamSource::from_span(file.try_clone().unwrap(), 5, 6, None).is_err());
        assert!(StreamSource::from_span(file, u64::MAX, 2, None).is_err());
    }

    #[test]
    fn a_capture_sink_keeps_what_it_plays() {
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let (mut sink, captured) = CaptureSink::new(format, Duration::from_millis(500));
        sink.write(&[1, 2, 3, 4]).unwrap();
        sink.write(&[5, 6, 7, 8]).unwrap();
        assert_eq!(*lock(&captured), vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(sink.latency().unwrap() <= Duration::from_millis(500));
        sink.flush().unwrap();
        assert_eq!(sink.latency().unwrap(), Duration::ZERO);
    }

    #[test]
    fn a_clocked_sink_takes_time_like_a_device_and_reports_its_queue() {
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let mut sink = ClockedSink::new(format, Duration::from_millis(50));
        let tenth = vec![0; 48_000 * 4 / 10];
        let started = Instant::now();
        for _ in 0..4 {
            sink.write(&tenth).unwrap();
        }
        // Four 100 ms writes into a 50 ms device cannot finish at once.
        assert!(started.elapsed() >= Duration::from_millis(200));
        let latency = sink.latency().unwrap();
        assert!(latency > Duration::ZERO && latency <= Duration::from_millis(200));
        sink.flush().unwrap();
        assert_eq!(sink.latency().unwrap(), Duration::ZERO);
    }

    #[test]
    fn system_clock_advances_monotonically() {
        let clock = SystemClock::default();
        let first = clock.elapsed();
        std::thread::sleep(Duration::from_millis(2));
        assert!(clock.elapsed() > first);
    }

    #[test]
    fn attach_with_clock_drives_due_frames_and_waits_without_wall_clock_races() {
        use crate::stream::testing::{Script, VirtualClock, scripted_worker};

        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = scripted_worker(theirs, Script::new(5));
        let clock = Arc::new(VirtualClock::new());
        // Pre-advance the shared clock to verify session time starts at zero.
        clock.advance(Duration::from_secs(10));
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        let session = MediaSession::attach_with_clock(
            &spec,
            ours,
            &source(),
            caps(),
            None,
            Arc::clone(&clock) as Arc<dyn HostClock>,
        )
        .unwrap();
        assert_eq!(session.clock().elapsed(), Duration::from_secs(10));
        assert_eq!(session.mono_us(), 0);
        // Nothing arrives before play, so waiting times out cleanly.
        assert!(!session.wait_frames_received(1, Duration::from_millis(15)));

        session.play().unwrap();
        assert!(session.wait_frames_received(3, Duration::from_secs(5)));
        // Clock is still frozen at zero even if wall-clock time passes.
        assert_eq!(session.clock_us(), 0);
        // Jump past frame 0 (pts 0) to 40 ms so frame 0 drops and frame 1 shows.
        clock.advance(Duration::from_millis(40));
        assert_eq!(session.mono_us(), 40_000);
        let lease = session.next_frame().expect("frame 1 is due at 40 ms");
        assert_eq!(lease.pts_us(), 33_333);
        assert_eq!(session.stats().0.late_dropped, 1);
        drop(lease);
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn attach_with_clock_presents_steady_30fps_cadence_with_zero_late_drops() {
        use crate::stream::testing::{Script, VirtualClock, scripted_worker};

        const FRAMES: u32 = 45;
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = scripted_worker(theirs, Script::new(FRAMES));
        let clock = Arc::new(VirtualClock::new());
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        let session = MediaSession::attach_with_clock(
            &spec,
            ours,
            &source(),
            caps(),
            None,
            Arc::clone(&clock) as Arc<dyn HostClock>,
        )
        .unwrap();
        session.play().unwrap();
        let mut seen = Vec::with_capacity(FRAMES as usize);
        for index in 0..FRAMES {
            assert!(session.wait_frames_received(u64::from(index) + 1, Duration::from_secs(5)));
            if index > 0 {
                let target_us = u64::from(index) * 1_000_000 / 30;
                let step_us = target_us.saturating_sub(session.mono_us());
                clock.advance(Duration::from_micros(step_us));
            }
            let lease = session.next_frame().expect("frame is due at its pts");
            assert_eq!(lease.generation(), 0);
            let frame = lt_format_api::stream::pattern::frame_index(
                lease.pixels(),
                lease.stride(),
                lease.width(),
                lease.height(),
            )
            .unwrap();
            seen.push(frame);
            drop(lease);
        }
        assert_eq!(seen, (0..FRAMES).collect::<Vec<_>>());
        let (scheduler, _) = session.stats();
        assert_eq!(scheduler.presented, u64::from(FRAMES));
        assert_eq!(scheduler.late_dropped, 0);
        assert_eq!(scheduler.due_drop_ratio(), 0.0);
        drop(session);
        worker.join().unwrap();
    }
}
