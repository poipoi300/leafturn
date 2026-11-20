//! The host-owned media clock and the due-frame scheduler (PLAN §5.4, §6.5).
//!
//! Both are pure: callers pass monotonic host time in microseconds, so tests
//! drive them on virtual time. The clock follows the audio device when audio
//! plays and the host's monotonic time otherwise. The scheduler holds the
//! bounded queue of decoded frames, drops frames the clock has passed and
//! discards frames from before the latest seek.

use std::collections::VecDeque;

/// Host monotonic time in microseconds since an arbitrary origin.
pub type MonoUs = u64;

/// Errors below this are smoothed; larger ones step the clock at once.
const STEP_THRESHOLD_US: i64 = 100_000;

/// Media time as a function of host time.
///
/// `now = anchor_media + (mono - anchor_mono) * rate` while running and
/// `anchor_media` while stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaClock {
    anchor_media_us: i64,
    anchor_mono_us: MonoUs,
    rate_milli: u32,
    running: bool,
}

impl Default for MediaClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaClock {
    /// A stopped clock at media time zero and normal speed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            anchor_media_us: 0,
            anchor_mono_us: 0,
            rate_milli: 1000,
            running: false,
        }
    }

    /// Whether time advances.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        self.running
    }

    /// Playback speed times 1000.
    #[must_use]
    pub const fn rate_milli(&self) -> u32 {
        self.rate_milli
    }

    /// Media time at host time `mono`.
    #[must_use]
    pub fn now_us(&self, mono: MonoUs) -> i64 {
        if !self.running {
            return self.anchor_media_us;
        }
        let elapsed = i128::from(mono.saturating_sub(self.anchor_mono_us));
        let advanced = elapsed * i128::from(self.rate_milli) / 1000;
        self.anchor_media_us
            .saturating_add(i64::try_from(advanced).unwrap_or(i64::MAX))
    }

    /// Starts advancing from the current media time.
    pub fn start(&mut self, mono: MonoUs) {
        if !self.running {
            self.anchor_mono_us = mono;
            self.running = true;
        }
    }

    /// Freezes at the current media time.
    pub fn stop(&mut self, mono: MonoUs) {
        self.anchor_media_us = self.now_us(mono);
        self.anchor_mono_us = mono;
        self.running = false;
    }

    /// Jumps to `media_us` and keeps the running state: a seek.
    pub fn set(&mut self, media_us: i64, mono: MonoUs) {
        self.anchor_media_us = media_us;
        self.anchor_mono_us = mono;
    }

    /// Changes speed without moving the current media time.
    pub fn set_rate(&mut self, rate_milli: u32, mono: MonoUs) {
        self.anchor_media_us = self.now_us(mono);
        self.anchor_mono_us = mono;
        self.rate_milli = rate_milli;
    }

    /// Follows an external time source, such as the audio device, that says
    /// media time was `media_us` at host time `mono`. A small error moves the
    /// anchor an eighth of the way, so the clock stays smooth while the
    /// device's reported latency jitters; a large one steps.
    pub fn follow(&mut self, media_us: i64, mono: MonoUs) {
        // The source's time comes from a worker, so no value may overflow.
        let now = self.now_us(mono);
        let error = media_us.saturating_sub(now);
        if !self.running || error.unsigned_abs() > STEP_THRESHOLD_US.unsigned_abs() {
            self.anchor_media_us = media_us;
        } else {
            self.anchor_media_us = now.saturating_add(error / 8);
        }
        self.anchor_mono_us = mono;
    }
}

/// A decoded frame waiting in a slot the host owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadyFrame {
    /// Arena slot.
    pub slot: u32,
    /// The seek or track change that produced it.
    pub generation: u32,
    /// Presentation time.
    pub pts_us: i64,
    /// How long it stays, when known.
    pub duration_us: i64,
}

/// Why the scheduler hands a slot back without showing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseReason {
    /// Produced before the latest seek or track change.
    Stale,
    /// The clock passed it and a newer frame was also due.
    Late,
}

/// The outcome of one scheduling decision.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Tick {
    /// The frame to show now, if a new one is due.
    pub present: Option<ReadyFrame>,
    /// Slots to return to the worker.
    pub release: Vec<(u32, ReleaseReason)>,
    /// Media time of the next queued frame, if any.
    pub next_pts_us: Option<i64>,
}

/// Frame counters for the due-frame drop gate (PLAN §12).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulerStats {
    /// Frames shown.
    pub presented: u64,
    /// Frames the clock passed that were never shown.
    pub late_dropped: u64,
    /// Frames discarded for belonging to an older generation.
    pub stale_dropped: u64,
}

impl SchedulerStats {
    /// Late drops as a share of frames that came due.
    #[must_use]
    pub fn due_drop_ratio(&self) -> f64 {
        let due = self.presented + self.late_dropped;
        if due == 0 {
            return 0.0;
        }
        self.late_dropped as f64 / due as f64
    }
}

/// The bounded queue between the worker and the screen.
///
/// Frames are queued in arrival order, which is presentation order within a
/// generation. A seek starts a new generation and flushes the queue; frames
/// of older generations that arrive afterwards are refused.
#[derive(Debug, Default)]
pub struct FrameScheduler {
    generation: u32,
    queue: VecDeque<ReadyFrame>,
    stats: SchedulerStats,
}

impl FrameScheduler {
    /// An empty scheduler at generation zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The generation frames must carry to be queued.
    #[must_use]
    pub const fn generation(&self) -> u32 {
        self.generation
    }

    /// Frames waiting.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Counters since creation.
    #[must_use]
    pub const fn stats(&self) -> SchedulerStats {
        self.stats
    }

    /// Starts a new generation, flushing the queue. Returns the slots to
    /// release.
    ///
    /// # Panics
    ///
    /// When `generation` is not newer than the current one: generations only
    /// grow, or a stale seek could be mistaken for the latest.
    pub fn start_generation(&mut self, generation: u32) -> Vec<(u32, ReleaseReason)> {
        assert!(
            generation > self.generation,
            "generations only grow: {generation} after {}",
            self.generation
        );
        self.generation = generation;
        let flushed: Vec<_> = self
            .queue
            .drain(..)
            .map(|frame| (frame.slot, ReleaseReason::Stale))
            .collect();
        self.stats.stale_dropped += flushed.len() as u64;
        flushed
    }

    /// Queues a frame, or says to release it at once when it is stale.
    pub fn push(&mut self, frame: ReadyFrame) -> Option<(u32, ReleaseReason)> {
        if frame.generation != self.generation {
            self.stats.stale_dropped += 1;
            return Some((frame.slot, ReleaseReason::Stale));
        }
        self.queue.push_back(frame);
        None
    }

    /// Decides what to show at media time `clock_us`: the newest frame that
    /// is due, with older due frames dropped as late. The caller owns the
    /// slot of the frame it is given and releases it when done.
    pub fn tick(&mut self, clock_us: i64) -> Tick {
        let due = self
            .queue
            .iter()
            .take_while(|frame| frame.pts_us <= clock_us)
            .count();
        let mut tick = Tick::default();
        if due > 0 {
            for _ in 1..due {
                if let Some(late) = self.queue.pop_front() {
                    tick.release.push((late.slot, ReleaseReason::Late));
                    self.stats.late_dropped += 1;
                }
            }
            tick.present = self.queue.pop_front();
            self.stats.presented += u64::from(tick.present.is_some());
        }
        tick.next_pts_us = self.queue.front().map(|frame| frame.pts_us);
        tick
    }

    /// Presentation time of the oldest queued frame.
    #[must_use]
    pub fn next_pts_us(&self) -> Option<i64> {
        self.queue.front().map(|frame| frame.pts_us)
    }

    /// Slots still queued. Used when a stream ends or the worker dies.
    pub fn drain(&mut self) -> Vec<u32> {
        self.queue.drain(..).map(|frame| frame.slot).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(slot: u32, generation: u32, pts_us: i64) -> ReadyFrame {
        ReadyFrame {
            slot,
            generation,
            pts_us,
            duration_us: 33_333,
        }
    }

    #[test]
    fn a_stopped_clock_holds_and_a_running_one_advances_at_its_rate() {
        let mut clock = MediaClock::new();
        assert_eq!(clock.now_us(5_000), 0);
        clock.set(1_000_000, 5_000);
        assert_eq!(clock.now_us(9_000), 1_000_000);
        clock.start(10_000);
        assert!(clock.is_running());
        assert_eq!(clock.now_us(60_000), 1_050_000);
        clock.set_rate(2000, 60_000);
        assert_eq!(clock.rate_milli(), 2000);
        assert_eq!(clock.now_us(110_000), 1_150_000);
        clock.stop(110_000);
        assert_eq!(clock.now_us(999_999), 1_150_000);
        clock.start(2_000_000);
        clock.start(3_000_000);
        assert_eq!(clock.now_us(2_010_000), 1_170_000);
    }

    #[test]
    fn a_source_reporting_extreme_times_cannot_overflow_the_clock() {
        let mut clock = MediaClock::new();
        clock.set(i64::MAX - 5, 0);
        clock.start(0);
        clock.follow(i64::MIN, 10);
        assert_eq!(clock.now_us(10), i64::MIN);
        clock.follow(i64::MAX, 20);
        assert_eq!(clock.now_us(20), i64::MAX);
        // Time keeps running from an anchor at the edge without wrapping.
        assert_eq!(clock.now_us(u64::MAX), i64::MAX);
        let mut stopped = MediaClock::new();
        stopped.follow(i64::MIN, 0);
        stopped.start(0);
        stopped.follow(i64::MAX, 1);
        assert_eq!(stopped.now_us(1), i64::MAX);
    }

    #[test]
    fn host_time_running_backwards_never_moves_the_clock_back() {
        let mut clock = MediaClock::new();
        clock.set(500, 1_000);
        clock.start(1_000);
        assert_eq!(clock.now_us(10), 500);
    }

    #[test]
    fn following_a_source_smooths_small_errors_and_steps_over_large_ones() {
        let mut clock = MediaClock::new();
        clock.set(0, 0);
        clock.start(0);
        // The device says we are 8 ms ahead of where the clock thinks.
        clock.follow(108_000, 100_000);
        assert_eq!(clock.now_us(100_000), 101_000);
        // A stall of half a second is a step, not a slew.
        clock.follow(900_000, 200_000);
        assert_eq!(clock.now_us(200_000), 900_000);
        // A stopped clock takes the source's time at once.
        let mut stopped = MediaClock::new();
        stopped.follow(42, 7);
        assert_eq!(stopped.now_us(1_000), 42);
    }

    #[test]
    fn the_newest_due_frame_shows_and_older_due_frames_count_as_late() {
        let mut scheduler = FrameScheduler::new();
        for (slot, pts) in [(0, 0), (1, 33_333), (2, 66_666)] {
            assert_eq!(scheduler.push(frame(slot, 0, pts)), None);
        }
        let tick = scheduler.tick(40_000);
        assert_eq!(tick.present, Some(frame(1, 0, 33_333)));
        assert_eq!(tick.release, vec![(0, ReleaseReason::Late)]);
        assert_eq!(tick.next_pts_us, Some(66_666));
        assert_eq!(scheduler.stats().late_dropped, 1);
        assert_eq!(scheduler.stats().presented, 1);
        let tick = scheduler.tick(70_000);
        assert_eq!(tick.present.map(|f| f.slot), Some(2));
        assert!(tick.release.is_empty());
        assert_eq!(tick.next_pts_us, None);
        assert!((scheduler.stats().due_drop_ratio() - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn frames_that_are_not_yet_due_wait_and_nothing_is_released() {
        let mut scheduler = FrameScheduler::new();
        scheduler.push(frame(0, 0, 100_000));
        let tick = scheduler.tick(10_000);
        assert_eq!(
            tick,
            Tick {
                present: None,
                release: Vec::new(),
                next_pts_us: Some(100_000),
            }
        );
        assert_eq!(scheduler.queued(), 1);
        assert_eq!(scheduler.stats().due_drop_ratio(), 0.0);
    }

    #[test]
    fn a_seek_flushes_the_queue_and_refuses_frames_of_older_generations() {
        let mut scheduler = FrameScheduler::new();
        scheduler.push(frame(0, 0, 0));
        scheduler.push(frame(1, 0, 33_333));
        let flushed = scheduler.start_generation(1);
        assert_eq!(
            flushed,
            vec![(0, ReleaseReason::Stale), (1, ReleaseReason::Stale)]
        );
        assert_eq!(scheduler.generation(), 1);
        // The worker's in-flight frame from before the seek arrives late.
        assert_eq!(
            scheduler.push(frame(2, 0, 66_666)),
            Some((2, ReleaseReason::Stale))
        );
        assert_eq!(scheduler.push(frame(2, 1, 5_000_000)), None);
        let tick = scheduler.tick(5_000_000);
        assert_eq!(tick.present, Some(frame(2, 1, 5_000_000)));
        assert_eq!(scheduler.stats().stale_dropped, 3);
        assert_eq!(scheduler.stats().late_dropped, 0);
    }

    #[test]
    #[should_panic(expected = "generations only grow")]
    fn a_generation_that_does_not_grow_is_a_bug() {
        let mut scheduler = FrameScheduler::new();
        scheduler.start_generation(4);
        scheduler.start_generation(3);
    }

    #[test]
    fn draining_returns_every_slot_still_queued() {
        let mut scheduler = FrameScheduler::new();
        scheduler.push(frame(0, 0, 0));
        scheduler.push(frame(1, 0, 50_000));
        scheduler.push(frame(2, 0, 90_000));
        assert_eq!(scheduler.tick(10_000).present.map(|f| f.slot), Some(0));
        assert_eq!(scheduler.drain(), vec![1, 2]);
        assert!(scheduler.drain().is_empty());
    }

    #[test]
    fn an_empty_scheduler_reports_no_drops() {
        assert_eq!(FrameScheduler::new().stats().due_drop_ratio(), 0.0);
        assert_eq!(MediaClock::default(), MediaClock::new());
    }
}
