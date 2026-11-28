//! A trackpad pinch gesture's deltas counted into one magnification factor.
//!
//! A platform reports a pinch as a stream of small deltas, and two meanings
//! of "delta" are in use. macOS reports each event's magnification relative
//! to the previous event, so the whole gesture's factor is the product of
//! `1 + delta`. Wayland and X11 report the change in the compositor's
//! absolute scale, which starts at 1 when the gesture begins, so the whole
//! gesture's factor is `1 + sum(delta)`. The window layer picks the
//! [`Convention`] of the platform it runs on, and the reader zooms the state
//! the pinch began from by [`Pinch::factor`], so how finely the events
//! arrive never changes where the zoom ends.

/// The tightest factor a pinch may reach, far past the zoom limits it is
/// applied under, so a runaway sum stays finite and never reaches zero.
pub const MIN_FACTOR: f64 = 1.0 / 4096.0;

/// The widest factor a pinch may reach.
pub const MAX_FACTOR: f64 = 4096.0;

/// What a pinch event's delta is relative to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Convention {
    /// The magnification since the previous event, as macOS reports it.
    Relative,
    /// The change in the gesture's absolute scale since the previous event,
    /// as Wayland and X11 report it.
    Absolute,
}

impl Convention {
    /// The convention of the platform this is built for.
    #[must_use]
    pub const fn native() -> Self {
        if cfg!(target_os = "macos") {
            Self::Relative
        } else {
            Self::Absolute
        }
    }
}

/// One pinch gesture's accumulated magnification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pinch {
    convention: Convention,
    factor: f64,
}

impl Pinch {
    /// A gesture that has not magnified anything yet.
    #[must_use]
    pub const fn new(convention: Convention) -> Self {
        Self {
            convention,
            factor: 1.0,
        }
    }

    /// The total magnification since the gesture began: above 1 zooms in,
    /// below 1 zooms out. Always finite and within
    /// [`MIN_FACTOR`]..=[`MAX_FACTOR`].
    #[must_use]
    pub const fn factor(&self) -> f64 {
        self.factor
    }

    /// Adds one event's `delta`. Returns whether it counted: a delta that is
    /// not a number, or a relative one that would take the factor through
    /// zero or below, is dropped and leaves the factor as it was.
    pub fn push(&mut self, delta: f32) -> bool {
        if !delta.is_finite() {
            return false;
        }
        let delta = f64::from(delta);
        let next = match self.convention {
            Convention::Relative => {
                let step = 1.0 + delta;
                if step <= 0.0 {
                    return false;
                }
                self.factor * step
            }
            Convention::Absolute => self.factor + delta,
        };
        // A sum that crossed zero is pinned to the tightest factor, so the
        // gesture keeps meaning "as small as it goes" until it comes back.
        self.factor = next.clamp(MIN_FACTOR, MAX_FACTOR);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-5 * right.abs().max(1.0)
    }

    #[test]
    fn a_new_gesture_has_not_magnified() {
        assert_eq!(Pinch::new(Convention::Relative).factor(), 1.0);
        assert_eq!(Pinch::new(Convention::Absolute).factor(), 1.0);
    }

    #[test]
    fn relative_deltas_multiply() {
        let mut pinch = Pinch::new(Convention::Relative);
        assert!(pinch.push(0.5));
        assert!(pinch.push(0.5));
        assert!(close(pinch.factor(), 2.25));
        assert!(pinch.push(-0.5));
        assert!(close(pinch.factor(), 1.125));
    }

    #[test]
    fn absolute_deltas_add_to_the_scale_the_gesture_began_at() {
        let mut pinch = Pinch::new(Convention::Absolute);
        assert!(pinch.push(0.5));
        assert!(pinch.push(0.5));
        assert!(close(pinch.factor(), 2.0));
        assert!(pinch.push(-1.0));
        assert!(close(pinch.factor(), 1.0));
    }

    #[test]
    fn the_total_does_not_depend_on_how_finely_events_arrive() {
        // A compositor reporting scale 1 -> 1.8 in one step or in eight
        // steps of 0.1 means the same total.
        let mut coarse = Pinch::new(Convention::Absolute);
        coarse.push(0.8);
        let mut fine = Pinch::new(Convention::Absolute);
        for _ in 0..8 {
            fine.push(0.1);
        }
        assert!(close(coarse.factor(), fine.factor()));
        // The same holds for relative magnification: 1.2 * 1.2 is one
        // step of 0.44.
        let mut coarse = Pinch::new(Convention::Relative);
        coarse.push(0.44);
        let mut fine = Pinch::new(Convention::Relative);
        fine.push(0.2);
        fine.push(0.2);
        assert!(close(coarse.factor(), fine.factor()));
    }

    #[test]
    fn a_delta_that_is_not_a_number_is_dropped() {
        for convention in [Convention::Relative, Convention::Absolute] {
            let mut pinch = Pinch::new(convention);
            assert!(pinch.push(0.25));
            let before = pinch.factor();
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                assert!(!pinch.push(bad));
                assert_eq!(pinch.factor(), before);
            }
        }
    }

    #[test]
    fn a_relative_delta_at_or_below_minus_one_is_dropped() {
        let mut pinch = Pinch::new(Convention::Relative);
        assert!(!pinch.push(-1.0));
        assert!(!pinch.push(-3.0));
        assert_eq!(pinch.factor(), 1.0);
    }

    #[test]
    fn an_absolute_sum_below_zero_is_pinned_to_the_tightest_factor() {
        let mut pinch = Pinch::new(Convention::Absolute);
        assert!(pinch.push(-5.0));
        assert_eq!(pinch.factor(), MIN_FACTOR);
        assert!(pinch.push(5.0));
        assert!(close(pinch.factor(), MIN_FACTOR + 5.0));
    }

    #[test]
    fn a_runaway_gesture_stays_finite_and_positive() {
        for convention in [Convention::Relative, Convention::Absolute] {
            let mut up = Pinch::new(convention);
            for _ in 0..200 {
                up.push(f32::MAX / 4.0);
            }
            assert_eq!(up.factor(), MAX_FACTOR);
            let mut down = Pinch::new(convention);
            for _ in 0..200 {
                down.push(-0.99);
            }
            assert!(down.factor() >= MIN_FACTOR && down.factor().is_finite());
        }
    }

    #[test]
    fn the_native_convention_follows_the_platform() {
        let native = Convention::native();
        if cfg!(target_os = "macos") {
            assert_eq!(native, Convention::Relative);
        } else {
            assert_eq!(native, Convention::Absolute);
        }
    }
}
