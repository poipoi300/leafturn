//! Wheel rotation counted into notches.
//!
//! NeeView's `MouseWheelDelta`: rotation adds up, each 120 units is a notch,
//! and the remainder carries to the next event unless a second has passed,
//! which drops it. `IsHorizontalWheelLimitedOnce` further limits an event to
//! one notch and ignores an event that shares the previous one's millisecond,
//! so one tilt of a notched wheel runs one command whatever the system
//! reports.

use std::time::Duration;

use lt_core::pan_zoom::WheelNotches;

/// The most notches a single event may run, so a backend that reports a whole
/// screen for one notch cannot flip through a book.
pub const MAX_NOTCHES: u32 = 8;

/// A wheel's accumulated rotation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelCounter {
    notches: WheelNotches,
    last: Option<(u128, i32)>,
}

impl WheelCounter {
    /// Adds `units` of rotation at time `at`, positive for the direction the
    /// caller names the positive turn, and returns the notches completed,
    /// signed the same way. With `limit_once`, an event completes at most one,
    /// and none when it arrives in the millisecond after one that did.
    pub fn count(&mut self, units: f64, at: Duration, limit_once: bool) -> i32 {
        let mut count = self.notches.count_scaled(units, at);
        let stamp = at.as_millis();
        if limit_once {
            if self
                .last
                .is_some_and(|(last, done)| last == stamp && done != 0)
            {
                return 0;
            }
            count = count.clamp(-1, 1);
        }
        self.last = Some((stamp, count));
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn rotation_accumulates_into_notches_with_a_remainder() {
        let mut wheel = WheelCounter::default();
        assert_eq!(wheel.count(60.0, ms(0), false), 0);
        assert_eq!(wheel.count(60.0, ms(100), false), 1);
        assert_eq!(wheel.count(-360.0, ms(200), false), -3);
        assert_eq!(wheel.count(0.0, ms(300), false), 0);
    }

    #[test]
    fn a_remainder_older_than_a_second_is_dropped() {
        let mut wheel = WheelCounter::default();
        wheel.count(100.0, ms(0), false);
        assert_eq!(wheel.count(100.0, ms(500), false), 1);
        wheel.count(100.0, ms(600), false);
        assert_eq!(wheel.count(100.0, ms(1700), false), 0, "decayed");
        assert_eq!(wheel.count(100.0, ms(1800), false), 1);
    }

    #[test]
    fn limited_once_runs_one_notch_per_event_and_none_in_the_same_millisecond() {
        let mut wheel = WheelCounter::default();
        assert_eq!(wheel.count(480.0, ms(10), true), 1, "four notches, one run");
        assert_eq!(wheel.count(240.0, ms(10), true), 0, "same millisecond");
        assert_eq!(wheel.count(120.0, ms(11), true), 1);
        assert_eq!(wheel.count(-120.0, ms(11), true), 0);
        // An event that completed no notch does not block the next.
        let mut wheel = WheelCounter::default();
        assert_eq!(wheel.count(60.0, ms(5), true), 0);
        assert_eq!(wheel.count(60.0, ms(5), true), 1);
    }
}
