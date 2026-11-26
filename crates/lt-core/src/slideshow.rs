//! Pure slideshow playback state machine.
//!
//! Tracks play/pause/stop transitions, bounded interval validation, playback
//! direction, looping vs stop-at-end, and `pause_on_interaction`. Callers arm
//! a single timer ONLY while [`Slideshow::needs_timer`] is true and drop it
//! immediately whenever playback stops or pauses, guaranteeing zero idle wakeups.

use std::time::Duration;

use crate::reading::Turn;

/// Shortest permitted slideshow interval, in seconds.
pub const MIN_INTERVAL_SECS: f64 = 0.5;

/// Longest permitted slideshow interval, in seconds.
pub const MAX_INTERVAL_SECS: f64 = 3600.0;

/// Default slideshow interval in seconds, matching NeeView's `SlideShow.SlideShowInterval`.
pub const DEFAULT_INTERVAL_SECS: f64 = 5.0;

/// Direction in which a slideshow advances through a book.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SlideshowDirection {
    /// Advance toward later pages (`Turn::Next`).
    #[default]
    Forward,
    /// Advance toward earlier pages (`Turn::Previous`).
    Backward,
}

impl SlideshowDirection {
    /// The logical turn corresponding to one step in this direction.
    #[must_use]
    pub const fn turn(self) -> Turn {
        match self {
            Self::Forward => Turn::Next,
            Self::Backward => Turn::Previous,
        }
    }
}

/// Configuration for slideshow playback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlideshowConfig {
    /// Seconds between automatic advances. Must be finite and in
    /// `[MIN_INTERVAL_SECS, MAX_INTERVAL_SECS]`.
    pub interval_secs: f64,
    /// Wrap to the other end of the book on reaching the boundary.
    pub loop_playback: bool,
    /// Direction to advance on each interval tick.
    pub direction: SlideshowDirection,
    /// Pause playback when the user manually navigates or interacts.
    pub pause_on_interaction: bool,
}

impl Default for SlideshowConfig {
    fn default() -> Self {
        Self {
            interval_secs: DEFAULT_INTERVAL_SECS,
            loop_playback: true,
            direction: SlideshowDirection::Forward,
            pause_on_interaction: true,
        }
    }
}

impl SlideshowConfig {
    /// Whether `interval_secs` is finite and within `[MIN_INTERVAL_SECS, MAX_INTERVAL_SECS]`.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.interval_secs.is_finite()
            && (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&self.interval_secs)
    }

    /// Validated interval as a [`Duration`], or `None` when out of bounds or non-finite.
    #[must_use]
    pub fn interval(&self) -> Option<Duration> {
        self.is_valid()
            .then(|| Duration::from_secs_f64(self.interval_secs))
    }
}

/// Current lifecycle state of a slideshow controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlideshowState {
    /// Not running; no timer may be armed.
    #[default]
    Stopped,
    /// Actively advancing on the configured interval.
    Playing,
    /// Suspended (for example by user interaction or pause); no timer may be armed.
    Paused,
}

/// Action requested by one timer tick of [`Slideshow::tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlideshowAction {
    /// Do nothing (stopped, paused, empty book, or single-page looping book).
    None,
    /// Advance one step in `Turn`'s direction.
    Advance(Turn),
    /// Loop past the last page back to the first page.
    WrapToFirst,
    /// Loop past the first page back to the last page.
    WrapToLast,
    /// Boundary reached without looping; the slideshow transitioned to [`SlideshowState::Stopped`].
    StopAtEnd,
}

/// Pure slideshow playback state machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Slideshow {
    config: SlideshowConfig,
    state: SlideshowState,
    generation: u64,
}

impl Default for Slideshow {
    fn default() -> Self {
        Self::new(SlideshowConfig::default())
    }
}

impl Slideshow {
    /// Creates a stopped slideshow with `config`.
    #[must_use]
    pub const fn new(config: SlideshowConfig) -> Self {
        Self {
            config,
            state: SlideshowState::Stopped,
            generation: 0,
        }
    }

    /// Active configuration.
    #[must_use]
    pub const fn config(&self) -> SlideshowConfig {
        self.config
    }

    /// Current playback state.
    #[must_use]
    pub const fn state(&self) -> SlideshowState {
        self.state
    }

    /// Whether playback is actively running.
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        matches!(self.state, SlideshowState::Playing)
    }

    /// Whether the host should hold an active timer. Always `false` when stopped or paused.
    #[must_use]
    pub fn needs_timer(&self) -> bool {
        self.is_playing() && self.config.is_valid()
    }

    /// Delay until the next advance, or `None` when no timer should be armed.
    #[must_use]
    pub fn next_delay(&self) -> Option<Duration> {
        self.is_playing()
            .then(|| self.config.interval())
            .flatten()
    }

    /// Monotonic token incremented on every state or interval transition so
    /// stale timer callbacks are discarded cleanly.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Applies a new configuration if valid. Returns `true` when accepted.
    ///
    /// If the interval changed while playing, bumps [`Self::generation`] so the
    /// host re-arms the timer at the new cadence.
    pub fn set_config(&mut self, config: SlideshowConfig) -> bool {
        if !config.is_valid() {
            return false;
        }
        let interval_changed = self.config.interval_secs.to_bits() != config.interval_secs.to_bits();
        self.config = config;
        if self.is_playing() && interval_changed {
            self.generation = self.generation.wrapping_add(1);
        }
        true
    }

    /// Starts or resumes playback when the book has pages and the interval is valid.
    /// Returns whether playback is now running.
    pub fn play(&mut self, page_count: usize) -> bool {
        if page_count == 0 || !self.config.is_valid() {
            return false;
        }
        if !self.is_playing() {
            self.state = SlideshowState::Playing;
            self.generation = self.generation.wrapping_add(1);
        }
        true
    }

    /// Pauses playback if playing. Returns whether state changed.
    pub fn pause(&mut self) -> bool {
        if self.is_playing() {
            self.state = SlideshowState::Paused;
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Stops playback from any active or paused state. Returns whether a running
    /// timer should be dropped (i.e. state was [`SlideshowState::Playing`]).
    pub fn stop(&mut self) -> bool {
        let was_playing = self.is_playing();
        if self.state != SlideshowState::Stopped {
            self.state = SlideshowState::Stopped;
            self.generation = self.generation.wrapping_add(1);
        }
        was_playing
    }

    /// Toggles between playing and paused/stopped. Returns whether playback is now running.
    pub fn toggle(&mut self, page_count: usize) -> bool {
        if self.is_playing() {
            self.pause();
            false
        } else {
            self.play(page_count)
        }
    }

    /// Handles manual user interaction while reading. Pauses playback when
    /// `pause_on_interaction` is enabled. Returns `true` if playback paused.
    pub fn on_user_interaction(&mut self) -> bool {
        if self.is_playing() && self.config.pause_on_interaction {
            self.pause()
        } else {
            false
        }
    }

    /// Stops playback immediately when the current book closes or is replaced.
    pub fn on_book_closed(&mut self) -> bool {
        self.stop()
    }

    /// Evaluates one elapsed interval tick given whether the reader can advance
    /// further in [`SlideshowConfig::direction`].
    pub fn tick(&mut self, can_advance: bool, page_count: usize) -> SlideshowAction {
        if !self.is_playing() || page_count == 0 {
            return SlideshowAction::None;
        }
        if can_advance {
            return SlideshowAction::Advance(self.config.direction.turn());
        }
        if self.config.loop_playback {
            if page_count <= 1 {
                return SlideshowAction::None;
            }
            match self.config.direction {
                SlideshowDirection::Forward => SlideshowAction::WrapToFirst,
                SlideshowDirection::Backward => SlideshowAction::WrapToLast,
            }
        } else {
            self.stop();
            SlideshowAction::StopAtEnd
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_validation_enforces_finite_bounded_range() {
        for valid in [MIN_INTERVAL_SECS, 1.0, 5.0, 120.5, MAX_INTERVAL_SECS] {
            let cfg = SlideshowConfig {
                interval_secs: valid,
                ..SlideshowConfig::default()
            };
            assert!(cfg.is_valid(), "{valid} should be valid");
            assert_eq!(cfg.interval(), Some(Duration::from_secs_f64(valid)));
        }
        for invalid in [
            0.0,
            -1.0,
            0.499,
            3600.001,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let cfg = SlideshowConfig {
                interval_secs: invalid,
                ..SlideshowConfig::default()
            };
            assert!(!cfg.is_valid(), "{invalid} should be rejected");
            assert_eq!(cfg.interval(), None);
            let mut show = Slideshow::new(cfg);
            assert!(!show.play(10));
            assert!(!show.needs_timer());
            assert_eq!(show.next_delay(), None);
        }
    }

    #[test]
    fn forward_and_backward_playback_handle_loop_and_stop_at_end() {
        // Forward with loop.
        let mut show = Slideshow::new(SlideshowConfig {
            interval_secs: 2.0,
            loop_playback: true,
            direction: SlideshowDirection::Forward,
            pause_on_interaction: true,
        });
        assert!(!show.needs_timer());
        assert_eq!(show.tick(true, 3), SlideshowAction::None);

        assert!(show.play(3));
        assert!(show.needs_timer());
        assert_eq!(show.next_delay(), Some(Duration::from_secs(2)));
        assert_eq!(show.tick(true, 3), SlideshowAction::Advance(Turn::Next));
        assert_eq!(show.tick(false, 3), SlideshowAction::WrapToFirst);
        assert!(show.is_playing());

        // Backward with loop.
        assert!(show.set_config(SlideshowConfig {
            direction: SlideshowDirection::Backward,
            ..show.config()
        }));
        assert_eq!(
            show.tick(true, 3),
            SlideshowAction::Advance(Turn::Previous)
        );
        assert_eq!(show.tick(false, 3), SlideshowAction::WrapToLast);

        // Stop at end without loop.
        assert!(show.set_config(SlideshowConfig {
            loop_playback: false,
            ..show.config()
        }));
        assert_eq!(show.tick(false, 3), SlideshowAction::StopAtEnd);
        assert_eq!(show.state(), SlideshowState::Stopped);
        assert!(!show.needs_timer());
        assert_eq!(show.next_delay(), None);
    }

    #[test]
    fn pause_on_interaction_and_book_close_drop_timer_immediately() {
        let mut show = Slideshow::default();
        assert!(show.toggle(5));
        let gen1 = show.generation();
        assert!(show.needs_timer());

        // Interaction pauses when enabled.
        assert!(show.on_user_interaction());
        assert_eq!(show.state(), SlideshowState::Paused);
        assert!(!show.needs_timer());
        assert!(show.generation() > gen1);
        assert!(!show.on_user_interaction());

        // Disable pause_on_interaction and resume.
        assert!(show.set_config(SlideshowConfig {
            pause_on_interaction: false,
            ..show.config()
        }));
        assert!(show.toggle(5));
        assert!(show.is_playing());
        assert!(!show.on_user_interaction());
        assert!(show.is_playing());

        // Book close stops playback immediately.
        assert!(show.on_book_closed());
        assert_eq!(show.state(), SlideshowState::Stopped);
        assert!(!show.needs_timer());
        assert!(!show.on_book_closed());
    }

    #[test]
    fn edge_cases_empty_and_single_page_books_and_interval_rearm() {
        let mut show = Slideshow::default();
        assert!(!show.play(0));
        assert!(!show.is_playing());

        assert!(show.play(1));
        assert_eq!(show.tick(false, 1), SlideshowAction::None);

        let before_gen = show.generation();
        assert!(!show.set_config(SlideshowConfig {
            interval_secs: 0.0,
            ..show.config()
        }));
        assert_eq!(show.generation(), before_gen);
        assert!(show.set_config(SlideshowConfig {
            interval_secs: 10.0,
            ..show.config()
        }));
        assert_eq!(show.generation(), before_gen + 1);
        assert_eq!(show.next_delay(), Some(Duration::from_secs(10)));

        // Toggle pauses when already playing.
        assert!(!show.toggle(1));
        assert_eq!(show.state(), SlideshowState::Paused);
        assert!(!show.pause());
    }
}
