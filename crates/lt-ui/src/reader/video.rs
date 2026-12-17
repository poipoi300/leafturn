//! A video page's playback, from its poster to its teardown.
//!
//! A video opens as a page that shows its poster, decoded by the page
//! worker like any still: nothing plays and no stream worker runs. The
//! first play starts a stream on demand; pause, seek, rate, volume, mute and
//! track choices act on it, and are kept for the next stream. Leaving the
//! page closes it: the tick that drives playback is cancelled first, then
//! the stream stops and takes its worker with it. A failure ends the stream
//! the same way and shows the poster with the reason; play starts a fresh
//! stream where the old one stopped.
//!
//! The machine is independent of GPUI and of the media host: [`Streams`]
//! starts streams and [`Ticks`] schedules the tick, so the reader supplies a
//! GPUI task and [`MediaStreams`] supplies `lt:stream@1` sessions, and tests
//! supply counting fakes.

use lt_format_api::stream::{MAX_RATE_MILLI, MIN_RATE_MILLI, TrackKind};

/// A video page's playback, as the app provides it beside the poster.
///
/// The reader holds one per video page and calls it only when the viewer
/// presses play, off the UI thread: until then no stream worker, audio
/// output or timer exists for the page.
pub trait PageVideo: Send + Sync {
    /// Starts the page's stream worker, which opens and describes the media
    /// and binds nothing. `cancel` interrupts the start when the page is
    /// left.
    ///
    /// # Errors
    ///
    /// Why the video does not play, for the page to show.
    #[cfg(target_os = "linux")]
    fn prepare(
        &self,
        cancel: &lt_format_host::stream::StreamCancel,
    ) -> Result<lt_format_host::stream::PreparedStream, String>;

    /// The audio output for a stream with sound, or `None` to play
    /// silently.
    #[cfg(target_os = "linux")]
    fn sink(
        &self,
        format: lt_format_api::stream::AudioFormat,
    ) -> Option<Box<dyn lt_format_host::stream::PcmSink>>;
}

/// A started stream, as a page drives it. Failures are messages for the
/// reader to show.
pub trait Stream {
    /// Runs the clock.
    ///
    /// # Errors
    ///
    /// The stream failed.
    fn play(&self) -> Result<(), String>;

    /// Holds the clock.
    ///
    /// # Errors
    ///
    /// The stream failed.
    fn pause(&self) -> Result<(), String>;

    /// Shows the picture at `pts_us` and continues from there.
    ///
    /// # Errors
    ///
    /// The stream failed.
    fn seek(&self, pts_us: i64) -> Result<(), String>;

    /// Plays at `milli` thousandths of normal speed, within 0.25× to 4×.
    ///
    /// # Errors
    ///
    /// The stream failed.
    fn set_rate(&self, milli: u32) -> Result<(), String>;

    /// Sets the volume, 0.0 to 1.0.
    fn set_volume(&self, volume: f32);

    /// Silences or restores the audio.
    fn set_muted(&self, muted: bool);

    /// Chooses the track of `kind`; `None` turns that kind off.
    ///
    /// # Errors
    ///
    /// The stream failed.
    fn select(&self, kind: TrackKind, id: Option<u32>) -> Result<(), String>;

    /// The media clock in microseconds.
    fn clock_us(&self) -> i64;

    /// Whether the stream has played to its end.
    fn ended(&self) -> bool;

    /// Why the stream failed, once it has.
    fn failure(&self) -> Option<String>;
}

/// Starts streams of one video.
pub trait Streams {
    /// What it starts.
    type Stream: Stream;

    /// Starts a stream, paused at the beginning.
    ///
    /// # Errors
    ///
    /// The stream could not start.
    fn start(&mut self) -> Result<Self::Stream, String>;
}

/// Schedules the periodic tick a playing page needs.
pub trait Ticks {
    /// The scheduled tick; dropping it cancels it.
    type Ticking;

    /// Starts ticking.
    fn start(&mut self) -> Self::Ticking;
}

/// Where a video page is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The poster shows and no stream exists.
    Poster,
    /// The stream plays.
    Playing,
    /// The stream holds its picture.
    Paused,
    /// The stream played to its end and holds its last picture.
    Ended,
    /// The stream failed and is gone; the poster shows with the reason.
    Failed(String),
    /// The page was left; nothing remains.
    Closed,
}

/// What the viewer chose, kept from one stream to the next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choices {
    /// Playback rate times 1000.
    pub rate_milli: u32,
    /// Volume, 0.0 to 1.0.
    pub volume: f32,
    /// Whether the audio is silenced.
    pub muted: bool,
    /// The audio track the viewer chose, or `None` for the container's
    /// default.
    pub audio: Option<u32>,
    /// The subtitle track, or `None` for no subtitles.
    pub subtitle: Option<u32>,
}

impl Choices {
    /// Normal speed at full volume, the default audio and no subtitles.
    pub const DEFAULT: Self = Self {
        rate_milli: 1000,
        volume: 1.0,
        muted: false,
        audio: None,
        subtitle: None,
    };
}

impl Default for Choices {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// One video page's playback.
pub struct VideoPage<S: Streams, T: Ticks> {
    streams: S,
    ticks: T,
    phase: Phase,
    /// Declared before the stream, so dropping the page cancels the tick
    /// before the stream stops.
    ticking: Option<T::Ticking>,
    stream: Option<S::Stream>,
    choices: Choices,
    /// Where the next stream starts: the last seek or stop position.
    position_us: i64,
}

impl<S: Streams, T: Ticks> std::fmt::Debug for VideoPage<S, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoPage")
            .field("phase", &self.phase)
            .field("choices", &self.choices)
            .field("position_us", &self.position_us)
            .field("streaming", &self.stream.is_some())
            .field("ticking", &self.ticking.is_some())
            .finish_non_exhaustive()
    }
}

impl<S: Streams, T: Ticks> VideoPage<S, T> {
    /// A page showing its poster.
    pub const fn new(streams: S, ticks: T) -> Self {
        Self {
            streams,
            ticks,
            phase: Phase::Poster,
            ticking: None,
            stream: None,
            choices: Choices::DEFAULT,
            position_us: 0,
        }
    }

    /// Where the page is.
    #[must_use]
    pub const fn phase(&self) -> &Phase {
        &self.phase
    }

    /// What the viewer chose.
    #[must_use]
    pub const fn choices(&self) -> Choices {
        self.choices
    }

    /// The running stream, while one exists.
    #[must_use]
    pub const fn stream(&self) -> Option<&S::Stream> {
        self.stream.as_ref()
    }

    /// Whether the tick is scheduled; only a playing page ticks.
    #[must_use]
    pub const fn ticking(&self) -> bool {
        self.ticking.is_some()
    }

    /// The playback position: the stream's clock, or where the next
    /// stream starts.
    #[must_use]
    pub fn position_us(&self) -> i64 {
        if self.phase == Phase::Ended {
            return self.position_us;
        }
        self.stream
            .as_ref()
            .map_or(self.position_us, Stream::clock_us)
    }

    /// Plays: starts a stream from the poster or after a failure, resumes a
    /// paused one, and replays an ended one from the start.
    pub fn play(&mut self) {
        match self.phase {
            Phase::Closed | Phase::Playing => {}
            Phase::Poster | Phase::Failed(_) => self.start(),
            Phase::Paused => self.resume(),
            Phase::Ended => {
                self.position_us = 0;
                let replayed = self.with_stream(|stream| stream.seek(0));
                if replayed {
                    self.resume();
                }
            }
        }
    }

    /// Pauses a playing stream.
    pub fn pause(&mut self) {
        if self.phase != Phase::Playing {
            return;
        }
        if self.with_stream(Stream::pause) {
            self.position_us = self.position_us();
            self.ticking = None;
            self.phase = Phase::Paused;
        }
    }

    /// Plays when paused, ended or showing the poster; pauses when playing.
    pub fn toggle(&mut self) {
        if self.phase == Phase::Playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Moves to `pts_us`. Without a stream, the next one starts there; an
    /// ended stream holds the new picture, paused.
    pub fn seek(&mut self, pts_us: i64) {
        if self.phase == Phase::Closed {
            return;
        }
        self.position_us = pts_us.max(0);
        let position = self.position_us;
        if self.stream.is_some()
            && self.with_stream(|stream| stream.seek(position))
            && self.phase == Phase::Ended
        {
            self.phase = Phase::Paused;
        }
    }

    /// Plays at `milli` thousandths of normal speed, clamped to 0.25× to
    /// 4×; returns the rate in force.
    pub fn set_rate(&mut self, milli: u32) -> u32 {
        let milli = milli.clamp(MIN_RATE_MILLI, MAX_RATE_MILLI);
        self.choices.rate_milli = milli;
        self.with_stream(|stream| stream.set_rate(milli));
        milli
    }

    /// Sets the volume, clamped to 0.0 to 1.0. A value that is not a number
    /// changes nothing: NaN would clamp to NaN and play as silence.
    pub fn set_volume(&mut self, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        let volume = volume.clamp(0.0, 1.0);
        self.choices.volume = volume;
        if let Some(stream) = &self.stream {
            stream.set_volume(volume);
        }
    }

    /// Silences or restores the audio.
    pub fn set_muted(&mut self, muted: bool) {
        self.choices.muted = muted;
        if let Some(stream) = &self.stream {
            stream.set_muted(muted);
        }
    }

    /// Shows the subtitle track `id`, or none.
    pub fn select_subtitle(&mut self, id: Option<u32>) {
        self.choices.subtitle = id;
        self.with_stream(|stream| stream.select(TrackKind::Subtitle, id));
    }

    /// Plays the audio track `id`. Silence is [`VideoPage::set_muted`].
    pub fn select_audio(&mut self, id: u32) {
        self.choices.audio = Some(id);
        self.with_stream(|stream| stream.select(TrackKind::Audio, Some(id)));
    }

    /// The periodic check while playing: a failed stream is torn down and
    /// an ended one stops ticking.
    pub fn tick(&mut self) {
        let Some(stream) = &self.stream else {
            return;
        };
        if let Some(reason) = stream.failure() {
            self.fail(reason);
        } else if self.phase == Phase::Playing && stream.ended() {
            self.position_us = stream.clock_us();
            if self.with_stream(Stream::pause) {
                self.ticking = None;
                self.phase = Phase::Ended;
            }
        }
    }

    /// Leaves the page: cancels the tick, then stops the stream. Every
    /// later call does nothing.
    pub fn close(&mut self) {
        self.ticking = None;
        self.stream = None;
        self.phase = Phase::Closed;
    }

    fn start(&mut self) {
        let started = self.streams.start().and_then(|stream| {
            apply(&stream, self.choices, self.position_us)?;
            stream.play()?;
            Ok(stream)
        });
        match started {
            Ok(stream) => {
                self.stream = Some(stream);
                self.phase = Phase::Playing;
                self.ticking = Some(self.ticks.start());
            }
            Err(reason) => self.fail(reason),
        }
    }

    fn resume(&mut self) {
        if self.with_stream(Stream::play) {
            self.phase = Phase::Playing;
            self.ticking = Some(self.ticks.start());
        }
    }

    /// Runs `act` on the stream, if any; a failure tears the stream down.
    /// Returns whether the stream is still there.
    fn with_stream(&mut self, act: impl FnOnce(&S::Stream) -> Result<(), String>) -> bool {
        let Some(stream) = &self.stream else {
            return false;
        };
        match act(stream) {
            Ok(()) => true,
            Err(reason) => {
                self.fail(reason);
                false
            }
        }
    }

    /// Keeps the position, cancels the tick and drops the stream.
    fn fail(&mut self, reason: String) {
        self.position_us = self.position_us();
        self.ticking = None;
        self.stream = None;
        self.phase = Phase::Failed(reason);
    }
}

/// Gives a new stream the viewer's choices and position.
fn apply(stream: &impl Stream, choices: Choices, position_us: i64) -> Result<(), String> {
    if choices.rate_milli != 1000 {
        stream.set_rate(choices.rate_milli)?;
    }
    stream.set_volume(choices.volume);
    stream.set_muted(choices.muted);
    if choices.audio.is_some() {
        stream.select(TrackKind::Audio, choices.audio)?;
    }
    if choices.subtitle.is_some() {
        stream.select(TrackKind::Subtitle, choices.subtitle)?;
    }
    if position_us > 0 {
        stream.seek(position_us)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub use session::{MediaStreams, bind};

#[cfg(target_os = "linux")]
pub(super) mod playback;

/// `lt:stream@1` sessions as page streams.
#[cfg(target_os = "linux")]
mod session {
    use std::sync::Arc;

    use lt_format_api::stream::{SeekMode, StreamCaps, TrackKind};
    use lt_format_host::stream::{
        MediaSession, PcmSink, PreparedStream, StreamError, StreamSource, StreamSpec,
    };

    use super::{Stream, Streams};

    fn message(error: StreamError) -> String {
        error.to_string()
    }

    impl Stream for Arc<MediaSession> {
        fn play(&self) -> Result<(), String> {
            MediaSession::play(self).map_err(message)
        }

        fn pause(&self) -> Result<(), String> {
            MediaSession::pause(self).map_err(message)
        }

        fn seek(&self, pts_us: i64) -> Result<(), String> {
            MediaSession::seek(self, pts_us, SeekMode::Exact)
                .map(drop)
                .map_err(message)
        }

        fn set_rate(&self, milli: u32) -> Result<(), String> {
            self.set_playback_rate(milli).map(drop).map_err(message)
        }

        fn set_volume(&self, volume: f32) {
            MediaSession::set_volume(self, volume);
        }

        fn set_muted(&self, muted: bool) {
            MediaSession::set_muted(self, muted);
        }

        fn select(&self, kind: TrackKind, id: Option<u32>) -> Result<(), String> {
            self.select_track(kind, id).map(drop).map_err(message)
        }

        fn clock_us(&self) -> i64 {
            MediaSession::clock_us(self)
        }

        fn ended(&self) -> bool {
            MediaSession::ended(self)
        }

        fn failure(&self) -> Option<String> {
            self.error().map(|error| error.to_string())
        }
    }

    /// Prepares a stream: starts or attaches its worker, which opens and
    /// describes the video and binds nothing.
    pub type Prepare = Box<dyn FnMut() -> Result<PreparedStream, StreamError> + Send>;

    /// Where a stream's audio goes, made afresh for each stream; `None`
    /// plays silently on the host's monotonic clock.
    pub type Sinks = Box<dyn FnMut() -> Option<Box<dyn PcmSink>> + Send>;

    /// Streams of one video through the media worker.
    pub struct MediaStreams {
        prepare: Prepare,
        caps: StreamCaps,
        sinks: Sinks,
    }

    impl std::fmt::Debug for MediaStreams {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("MediaStreams")
                .field("caps", &self.caps)
                .finish_non_exhaustive()
        }
    }

    impl MediaStreams {
        /// Streams that `prepare` starts and binds with `caps`, playing
        /// audio into the sinks `sinks` makes.
        #[must_use]
        pub fn new(prepare: Prepare, caps: StreamCaps, sinks: Sinks) -> Self {
            Self {
                prepare,
                caps,
                sinks,
            }
        }

        /// Streams of `source` through the worker `spec` names.
        #[must_use]
        pub fn of(spec: StreamSpec, source: StreamSource, caps: StreamCaps, sinks: Sinks) -> Self {
            Self::new(
                Box::new(move || PreparedStream::start(&spec, &source)),
                caps,
                sinks,
            )
        }
    }

    impl Streams for MediaStreams {
        type Stream = Arc<MediaSession>;

        fn start(&mut self) -> Result<Arc<MediaSession>, String> {
            let prepared = (self.prepare)().map_err(message)?;
            bind(prepared, self.caps, &mut self.sinks)
                .map(Arc::new)
                .map_err(message)
        }
    }

    /// Binds a prepared stream with `caps`, opening an audio output from
    /// `sinks` only when the media has sound.
    ///
    /// # Errors
    ///
    /// The worker failed while binding; it is stopped.
    pub fn bind(
        prepared: PreparedStream,
        caps: StreamCaps,
        sinks: impl FnOnce() -> Option<Box<dyn PcmSink>>,
    ) -> Result<MediaSession, StreamError> {
        let sink = prepared
            .info()
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Audio)
            .then(sinks)
            .flatten();
        prepared.bind(caps, sink)
    }
}

#[cfg(test)]
mod tests;
