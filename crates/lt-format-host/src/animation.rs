//! Animated-raster playback on the host clock (PLAN §§5.4, 6.5; RFC 163).
//!
//! A provider describes the frames and composites each one; the host owns
//! time. [`Timeline`] maps an instant on any [`Clock`] to the frame due
//! then, so tests run on a [`ManualClock`] without sleeping.
//! [`FrameStore`] keeps decoded frames: every frame of an animation with at
//! most [`INDEXED_FRAMES`] frames and [`INDEXED_BYTES`], otherwise a ring
//! of [`RING_SLOTS`] around the frame on screen, handing each evicted frame
//! back so that its atlas copy can be released. [`Player`] drives both.
//!
//! The settings `Image.Standard.IsAnimated{Gif,Png,Webp}Enabled` turn an
//! animation into a still: only frame 0 is ever requested and no change is
//! ever due, so no timer is scheduled. Reduced motion starts the player
//! paused on frame 0, and an explicit play overrides it.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lt_format_api::{
    DecodeRequest, DecodeTarget, Description, Frame, FrameBuf, FrameTiming, OutputContract,
    PlayCount, ProviderError, Session,
};

/// Frames an animation may keep resident all at once.
pub const INDEXED_FRAMES: usize = 64;

/// Decoded bytes an animation may keep resident all at once.
pub const INDEXED_BYTES: u64 = 64 << 20;

/// Frames a ring keeps: the one on screen and the next ones due.
pub const RING_SLOTS: usize = 3;

/// Declared delays up to this many milliseconds play at [`SUBSTITUTE_DELAY`].
pub const MIN_DELAY_MS: u32 = 10;

/// The display time of a frame that declares [`MIN_DELAY_MS`] or less.
///
/// Chromium, Firefox and WebKit all show such frames for 100 ms, for every
/// animated format: files from the GIF era declare 0 or 1 centisecond to
/// mean "as fast as possible", and taking that literally would flash.
pub const SUBSTITUTE_DELAY: Duration = Duration::from_millis(100);

/// How long a frame that declares `declared_ms` stays on screen.
#[must_use]
pub fn display_delay(declared_ms: u32) -> Duration {
    if declared_ms <= MIN_DELAY_MS {
        SUBSTITUTE_DELAY
    } else {
        Duration::from_millis(u64::from(declared_ms))
    }
}

/// A monotonic clock the player reads.
pub trait Clock {
    /// Time since an arbitrary, fixed origin.
    fn now(&self) -> Duration;
}

/// Wall-clock monotonic time.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// A clock that moves only when told to, for deterministic tests.
#[derive(Debug, Default)]
pub struct ManualClock(Mutex<Duration>);

impl ManualClock {
    /// Moves the clock forward by `step`.
    pub fn advance(&self, step: Duration) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += step;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl<C: Clock + ?Sized> Clock for &C {
    fn now(&self) -> Duration {
        (**self).now()
    }
}

/// The container of an animated source, as its signature shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    /// GIF87a or GIF89a.
    Gif,
    /// PNG, so APNG.
    Png,
    /// RIFF WebP.
    Webp,
    /// Any other signature.
    Other,
}

impl Container {
    /// Recognises a container from the first bytes of its source.
    #[must_use]
    pub fn sniff(head: &[u8]) -> Self {
        if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
            Self::Gif
        } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
            Self::Png
        } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
            Self::Webp
        } else {
            Self::Other
        }
    }

    /// The container of a source whose first bytes show it animates: a PNG
    /// with `acTL` ahead of its first `IDAT`, a WebP whose `VP8X` header
    /// sets the animation flag, or a GIF with a looping application
    /// extension or a second image within `head`. `None` for anything else,
    /// and for an animation whose evidence lies past `head`.
    ///
    /// The reader asks this of a page it already decoded, to learn whether
    /// opening it as an animation is worth a second read of its source.
    #[must_use]
    pub fn animated(head: &[u8]) -> Option<Self> {
        let animated = match Self::sniff(head) {
            Self::Gif => gif_animates(head),
            Self::Png => png_animates(head),
            Self::Webp => {
                head.get(12..16) == Some(b"VP8X") && head.get(20).is_some_and(|f| f & 2 != 0)
            }
            Self::Other => false,
        };
        animated.then(|| Self::sniff(head))
    }
}

/// Whether a PNG's chunks show `acTL` before the first `IDAT`.
fn png_animates(head: &[u8]) -> bool {
    let mut at = 8_usize;
    while let Some(header) = head.get(at..at + 8) {
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        match &header[4..8] {
            b"acTL" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        let Some(next) = usize::try_from(length)
            .ok()
            .and_then(|length| at.checked_add(12)?.checked_add(length))
        else {
            return false;
        };
        at = next;
    }
    false
}

/// Whether a GIF's blocks show a `NETSCAPE2.0` or `ANIMEXTS1.0` loop, or a
/// second image.
fn gif_animates(head: &[u8]) -> bool {
    let Some(&flags) = head.get(10) else {
        return false;
    };
    let mut at = 13
        + if flags & 0x80 != 0 {
            3 << ((flags & 7) + 1)
        } else {
            0
        };
    let mut images = 0;
    while let Some(&block) = head.get(at) {
        match block {
            0x21 => {
                let Some(&label) = head.get(at + 1) else {
                    return false;
                };
                if label == 0xff
                    && head.get(at + 2) == Some(&11)
                    && head
                        .get(at + 3..at + 14)
                        .is_some_and(|name| name == b"NETSCAPE2.0" || name == b"ANIMEXTS1.0")
                {
                    return true;
                }
                let Some(end) = skip_sub_blocks(head, at + 2) else {
                    return false;
                };
                at = end;
            }
            0x2c => {
                images += 1;
                if images == 2 {
                    return true;
                }
                let Some(&local) = head.get(at + 9) else {
                    return false;
                };
                let table = if local & 0x80 != 0 {
                    3 << ((local & 7) + 1)
                } else {
                    0
                };
                // The descriptor, its colour table, then the LZW code size.
                let Some(end) = skip_sub_blocks(head, at + 10 + table + 1) else {
                    return false;
                };
                at = end;
            }
            _ => return false,
        }
    }
    false
}

/// The offset past a chain of GIF sub-blocks starting at `at`, if `head`
/// holds all of it.
fn skip_sub_blocks(head: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let size = usize::from(*head.get(at)?);
        at += 1;
        if size == 0 {
            return Some(at);
        }
        at += size;
    }
}

/// Which containers may animate: NeeView's
/// `Image.Standard.IsAnimated{Gif,Png,Webp}Enabled`, on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimationSettings {
    /// `IsAnimatedGifEnabled`.
    pub gif: bool,
    /// `IsAnimatedPngEnabled`.
    pub png: bool,
    /// `IsAnimatedWebpEnabled`.
    pub webp: bool,
}

impl Default for AnimationSettings {
    fn default() -> Self {
        Self {
            gif: true,
            png: true,
            webp: true,
        }
    }
}

impl AnimationSettings {
    /// Whether a source in `container` may animate. Containers no setting
    /// names may.
    #[must_use]
    pub const fn allows(self, container: Container) -> bool {
        match container {
            Container::Gif => self.gif,
            Container::Png => self.png,
            Container::Webp => self.webp,
            Container::Other => true,
        }
    }
}

/// What a page does with its animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playback {
    /// Frames advance on the clock.
    Playing,
    /// Held on one frame until played. Reduced motion starts here.
    Paused,
    /// The settings forbid animation: frame 0 for good, and playing does
    /// nothing.
    Still,
}

impl Playback {
    /// How a page starts: still when its container may not animate, paused
    /// under reduced motion, otherwise playing.
    #[must_use]
    pub const fn initial(
        settings: AnimationSettings,
        container: Container,
        reduced_motion: bool,
    ) -> Self {
        if !settings.allows(container) {
            Self::Still
        } else if reduced_motion {
            Self::Paused
        } else {
            Self::Playing
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Still,
    /// Playing since the instant play 1, frame 0 would have started.
    Playing {
        origin: u64,
    },
    /// Held this many milliseconds into the animation.
    Paused {
        at: u64,
    },
}

/// Which frame is due when.
///
/// Times are milliseconds on the caller's clock. A finite animation comes
/// to rest when its last play reaches its last frame: nothing is due after
/// that, and playing it starts over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timeline {
    /// When each frame stops showing, from the start of a play.
    ends: Vec<u64>,
    plays: PlayCount,
    state: State,
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

impl Timeline {
    /// A timeline for `frames` with `plays`, starting at `now`. Fewer than
    /// two frames make a still.
    #[must_use]
    pub fn new(
        frames: &[FrameTiming],
        plays: PlayCount,
        playback: Playback,
        now: Duration,
    ) -> Self {
        let ends = frames
            .iter()
            .scan(0, |end, frame| {
                *end += millis(display_delay(frame.delay_ms));
                Some(*end)
            })
            .collect::<Vec<_>>();
        let state = match playback {
            _ if ends.len() < 2 => State::Still,
            Playback::Still => State::Still,
            Playback::Paused => State::Paused { at: 0 },
            Playback::Playing => State::Playing {
                origin: millis(now),
            },
        };
        Self { ends, plays, state }
    }

    /// The frames in one play.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.ends.len().max(1)
    }

    /// How the timeline is playing.
    #[must_use]
    pub const fn playback(&self) -> Playback {
        match self.state {
            State::Still => Playback::Still,
            State::Playing { .. } => Playback::Playing,
            State::Paused { .. } => Playback::Paused,
        }
    }

    fn period(&self) -> u64 {
        self.ends.last().copied().unwrap_or(0)
    }

    /// Milliseconds the whole animation lasts, or `None` when it repeats
    /// forever.
    fn total(&self) -> Option<u64> {
        match self.plays {
            PlayCount::Forever => None,
            PlayCount::Times(times) => Some(self.period().saturating_mul(u64::from(times.max(1)))),
        }
    }

    fn elapsed(&self, now: Duration) -> Option<u64> {
        match self.state {
            State::Still => None,
            State::Playing { origin } => Some(millis(now).saturating_sub(origin)),
            State::Paused { at } => Some(at),
        }
    }

    /// Whether a finite animation has come to rest by `elapsed`: its last
    /// play has reached its last frame, after which nothing changes.
    fn finished_at(&self, elapsed: u64) -> bool {
        let before_last = self.ends.iter().rev().nth(1).copied().unwrap_or(0);
        let last = self.period() - before_last;
        self.total().is_some_and(|total| elapsed >= total - last)
    }

    /// The frame due at `now`, and how far into the play it is.
    fn position(&self, elapsed: u64) -> (usize, u64) {
        if self.finished_at(elapsed) {
            return (self.ends.len() - 1, self.period());
        }
        let within = elapsed % self.period();
        (self.ends.partition_point(|&end| end <= within), within)
    }

    /// The frame due at `now`.
    #[must_use]
    pub fn frame(&self, now: Duration) -> usize {
        self.elapsed(now)
            .map_or(0, |elapsed| self.position(elapsed).0)
    }

    /// Whether a finite animation has come to rest on its last frame by
    /// `now`.
    #[must_use]
    pub fn is_finished(&self, now: Duration) -> bool {
        self.elapsed(now)
            .is_some_and(|elapsed| self.finished_at(elapsed))
    }

    /// When the frame due at `now` gives way to another, or `None` when
    /// none will: still, paused, or resting on the last frame.
    #[must_use]
    pub fn next_change(&self, now: Duration) -> Option<Duration> {
        let State::Playing { .. } = self.state else {
            return None;
        };
        let elapsed = self.elapsed(now)?;
        if self.finished_at(elapsed) {
            return None;
        }
        let (frame, within) = self.position(elapsed);
        Some(Duration::from_millis(
            millis(now).saturating_add(self.ends[frame] - within),
        ))
    }

    /// Plays from the frame on screen, or from the start once finished.
    /// A still stays still.
    pub fn play(&mut self, now: Duration) {
        let Some(elapsed) = self.elapsed(now) else {
            return;
        };
        let at = if self.finished_at(elapsed) {
            0
        } else {
            elapsed
        };
        self.state = State::Playing {
            origin: millis(now).saturating_sub(at),
        };
    }

    /// Holds the frame on screen.
    pub fn pause(&mut self, now: Duration) {
        if let (Some(at), State::Playing { .. }) = (self.elapsed(now), self.state) {
            self.state = State::Paused { at };
        }
    }

    /// Plays when paused or at rest, and pauses when playing.
    pub fn toggle(&mut self, now: Duration) {
        match self.state {
            State::Playing { .. } if !self.is_finished(now) => self.pause(now),
            State::Playing { .. } | State::Paused { .. } => self.play(now),
            State::Still => {}
        }
    }

    /// The frames due next from `current`, in play order: `current` and up
    /// to `count - 1` that follow it, stopping at the end of a finite
    /// animation's last play.
    fn upcoming(&self, current: usize, now: Duration, count: usize) -> Vec<usize> {
        let mut frames = vec![current];
        if self.next_change(now).is_none() {
            return frames;
        }
        let elapsed = self.elapsed(now).unwrap_or(0);
        let (_, within) = self.position(elapsed);
        let mut play_start = elapsed - within;
        let mut frame = current;
        while frames.len() < count {
            frame += 1;
            if frame == self.ends.len() {
                frame = 0;
                play_start = play_start.saturating_add(self.period());
            }
            if self.total().is_some_and(|total| play_start >= total) || frames.contains(&frame) {
                break;
            }
            frames.push(frame);
        }
        frames
    }
}

/// Bytes a decoded frame holds, for residency accounting.
pub trait FrameBytes {
    /// Resident bytes.
    fn bytes(&self) -> u64;
}

impl FrameBytes for Frame {
    fn bytes(&self) -> u64 {
        self.pixels.len() as u64
    }
}

impl<T: FrameBytes + ?Sized> FrameBytes for std::sync::Arc<T> {
    fn bytes(&self) -> u64 {
        (**self).bytes()
    }
}

/// How an animation's frames stay resident.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Residency {
    /// Every frame, once decoded, stays until the page goes.
    Indexed,
    /// Only the frame on screen and the next ones due.
    Ring,
}

impl Residency {
    /// Indexed for at most [`INDEXED_FRAMES`] frames and [`INDEXED_BYTES`]
    /// in all, a ring otherwise.
    #[must_use]
    pub fn plan(frames: usize, frame_bytes: u64) -> Self {
        Self::plan_within(frames, frame_bytes, u64::MAX).unwrap_or(Self::Ring)
    }

    /// As [`Self::plan`], with every resident frame held within
    /// `allowance` bytes: indexed only when all the frames fit it too, a
    /// ring when its [`RING_SLOTS`] frames do, and `None` when not even
    /// those fit, so the animation cannot play there.
    #[must_use]
    pub fn plan_within(frames: usize, frame_bytes: u64, allowance: u64) -> Option<Self> {
        let total = (frames as u64).saturating_mul(frame_bytes);
        if frames <= INDEXED_FRAMES && total <= INDEXED_BYTES.min(allowance) {
            Some(Self::Indexed)
        } else if (RING_SLOTS as u64).saturating_mul(frame_bytes) <= allowance {
            Some(Self::Ring)
        } else {
            None
        }
    }
}

/// Decoded frames under a residency policy.
#[derive(Debug)]
pub struct FrameStore<F> {
    residency: Residency,
    frames: BTreeMap<usize, F>,
    bytes: u64,
}

impl<F: FrameBytes> FrameStore<F> {
    /// An empty store.
    #[must_use]
    pub const fn new(residency: Residency) -> Self {
        Self {
            residency,
            frames: BTreeMap::new(),
            bytes: 0,
        }
    }

    /// The residency policy.
    #[must_use]
    pub const fn residency(&self) -> Residency {
        self.residency
    }

    /// The decoded frame `index`, if resident.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&F> {
        self.frames.get(&index)
    }

    /// Keeps a decoded frame, returning one it replaced.
    pub fn insert(&mut self, index: usize, frame: F) -> Option<F> {
        self.bytes += frame.bytes();
        let replaced = self.frames.insert(index, frame);
        self.bytes -= replaced.as_ref().map_or(0, FrameBytes::bytes);
        replaced
    }

    /// Under a ring, drops every frame not in `keep` and returns them so
    /// their atlas copies can be released. An indexed store keeps all.
    pub fn retain(&mut self, keep: &[usize]) -> Vec<F> {
        if self.residency == Residency::Indexed {
            return Vec::new();
        }
        let evicted: Vec<usize> = self
            .frames
            .keys()
            .copied()
            .filter(|index| !keep.contains(index))
            .collect();
        evicted
            .into_iter()
            .filter_map(|index| self.take(index))
            .collect()
    }

    /// Drops every frame and returns them, for a page that goes away.
    pub fn release(&mut self) -> Vec<F> {
        self.bytes = 0;
        std::mem::take(&mut self.frames).into_values().collect()
    }

    fn take(&mut self, index: usize) -> Option<F> {
        let frame = self.frames.remove(&index)?;
        self.bytes -= frame.bytes();
        Some(frame)
    }

    /// Frames resident.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether nothing is resident.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Bytes resident.
    #[must_use]
    pub const fn resident_bytes(&self) -> u64 {
        self.bytes
    }
}

/// An animated page's playback: a timeline on a clock and its frames.
#[derive(Debug)]
pub struct Player<F, C> {
    timeline: Timeline,
    store: FrameStore<F>,
    clock: C,
    released: Vec<F>,
    /// The frame [`Self::frame`] last returned, which is on screen.
    shown: Option<usize>,
    /// The frame [`Self::frame`] last failed to decode since then or since
    /// a play, which is owed no catch-up.
    failed: Option<usize>,
    /// Whether [`Self::frame`] has been asked for a frame.
    asked: bool,
}

impl<F: FrameBytes, C: Clock> Player<F, C> {
    /// A player for `description` that starts as `playback` on `clock`.
    #[must_use]
    pub fn new(description: &Description, playback: Playback, clock: C) -> Self {
        let frame_bytes = u64::from(description.width)
            * u64::from(description.height)
            * u64::from(description.format.bytes_per_pixel());
        let residency = Residency::plan(description.frames.len().max(1), frame_bytes);
        Self::with_residency(description, playback, clock, residency)
    }

    /// A player for `description` that keeps its frames as `residency`
    /// says, for a caller whose frames are not the description's pixels.
    #[must_use]
    pub fn with_residency(
        description: &Description,
        playback: Playback,
        clock: C,
        residency: Residency,
    ) -> Self {
        let timeline = Timeline::new(
            &description.frames,
            description.plays,
            playback,
            clock.now(),
        );
        Self {
            timeline,
            store: FrameStore::new(residency),
            clock,
            released: Vec::new(),
            shown: None,
            failed: None,
            asked: false,
        }
    }

    /// The timeline.
    #[must_use]
    pub const fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    /// The frames.
    #[must_use]
    pub const fn store(&self) -> &FrameStore<F> {
        &self.store
    }

    /// The frame due now and its index, after decoding it and, while
    /// playing, the next frames the residency keeps ahead. Frames a ring
    /// evicts wait in [`Self::take_released`]. A frame ahead that fails to
    /// decode stops the lookahead there without failing the call: the
    /// frame due now still shows, and the failed one is tried again on the
    /// next call.
    ///
    /// # Errors
    ///
    /// The failure of `decode` for the frame due now. The frames resident
    /// before the call stay.
    pub fn frame<E>(
        &mut self,
        mut decode: impl FnMut(usize) -> Result<F, E>,
    ) -> Result<(usize, &F), E> {
        let now = self.clock.now();
        let current = self.timeline.frame(now);
        self.asked = true;
        let ahead = match self.store.residency() {
            Residency::Indexed => 2,
            Residency::Ring => RING_SLOTS,
        };
        let wanted = self.timeline.upcoming(current, now, ahead);
        for (position, &index) in wanted.iter().enumerate() {
            if self.store.get(index).is_some() {
                continue;
            }
            match decode(index) {
                Ok(frame) => {
                    self.store.insert(index, frame);
                }
                Err(error) if position == 0 => {
                    self.failed = Some(current);
                    return Err(error);
                }
                Err(_) => break,
            }
        }
        self.released.extend(self.store.retain(&wanted));
        (self.shown, self.failed) = (Some(current), None);
        let frame = self
            .store
            .get(current)
            .expect("the current frame was decoded");
        Ok((current, frame))
    }

    /// When the frame on screen gives way to another, on the player's
    /// clock; `None` when no timer is needed. While playing, a frame that
    /// came due since [`Self::frame`] last returned one is due now: one
    /// that came due while it decoded, even the last, and the frame a play
    /// resumes or starts again on, unless its decode failed since.
    #[must_use]
    pub fn next_change(&self) -> Option<Duration> {
        let now = self.clock.now();
        let due = Some(self.timeline.frame(now));
        if self.timeline.playback() == Playback::Playing
            && self.asked
            && due != self.shown
            && due != self.failed
        {
            return Some(now);
        }
        self.timeline.next_change(now)
    }

    /// Plays, overriding reduced motion; a still stays still.
    pub fn play(&mut self) {
        self.timeline.play(self.clock.now());
        self.failed = None;
    }

    /// Holds the frame on screen.
    pub fn pause(&mut self) {
        self.timeline.pause(self.clock.now());
    }

    /// Plays when paused or at rest, and pauses when playing.
    pub fn toggle(&mut self) {
        self.timeline.toggle(self.clock.now());
        if self.timeline.playback() == Playback::Playing {
            self.failed = None;
        }
    }

    /// Frames a ring evicted since the last call.
    pub fn take_released(&mut self) -> Vec<F> {
        std::mem::take(&mut self.released)
    }

    /// Drops every frame and returns them, evicted ones included, for a
    /// page that is navigated away from or closed.
    pub fn release(&mut self) -> Vec<F> {
        let mut frames = self.take_released();
        frames.extend(self.store.release());
        frames
    }
}

/// Decodes the whole canvas of frame `index` from an animated session,
/// checked against its description and an output budget.
///
/// # Errors
///
/// The provider's failure or the output check's rejection.
pub fn decode_frame(
    session: &mut dyn Session,
    description: &Description,
    index: usize,
    max_bytes: u64,
) -> Result<Frame, ProviderError> {
    let index = u32::try_from(index)
        .map_err(|_| ProviderError::OutputRejected("frame index exceeds u32".into()))?;
    let target = DecodeTarget::Full;
    let mut sink = FrameBuf::new(OutputContract::for_request(
        description,
        index,
        target,
        max_bytes,
    )?);
    session.decode(&DecodeRequest { index, target }, &mut sink)?;
    sink.finish()
}

#[cfg(test)]
mod tests;
