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

/// The tightest factor [`Pinch::factor`] reports, far past the range the zoom
/// limits allow from any starting zoom, so the zoom limits and not this
/// decide where a pinch stops.
pub const MIN_FACTOR: f64 = 1.0 / 16_777_216.0;

/// The widest factor [`Pinch::factor`] reports.
pub const MAX_FACTOR: f64 = 16_777_216.0;

/// What a pinch event's delta is relative to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Convention {
    /// The magnification since the previous event, as macOS and Windows
    /// report it.
    Relative,
    /// The change in the gesture's absolute scale since the previous event,
    /// as Wayland and X11 report it.
    Absolute,
}

impl Convention {
    /// The convention of the platform this is built for.
    #[must_use]
    pub const fn native() -> Self {
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            Self::Relative
        } else {
            Self::Absolute
        }
    }
}

/// One pinch gesture's accumulated magnification.
///
/// What it adds up is never limited, so a gesture that overshoots and comes
/// back lands where it began. Only what [`Pinch::factor`] reports is kept
/// finite and positive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pinch {
    total: Total,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Total {
    /// The sum of the deltas.
    Absolute(f64),
    /// The product of `1 + delta`, as a mantissa in `[0.5, 1)` and a power
    /// of two, which a product too large or small for a float still fits.
    Relative(f64, i64),
}

impl Pinch {
    /// A gesture that has not magnified anything yet.
    #[must_use]
    pub const fn new(convention: Convention) -> Self {
        Self {
            total: match convention {
                Convention::Absolute => Total::Absolute(0.0),
                Convention::Relative => Total::Relative(0.5, 1),
            },
        }
    }

    /// The total magnification since the gesture began: above 1 zooms in,
    /// below 1 zooms out. Always finite and within
    /// [`MIN_FACTOR`]..=[`MAX_FACTOR`].
    #[must_use]
    pub fn factor(&self) -> f64 {
        let factor = match self.total {
            Total::Absolute(sum) => 1.0 + sum,
            Total::Relative(mantissa, exponent) => {
                if exponent > 64 {
                    MAX_FACTOR
                } else if exponent < -64 {
                    MIN_FACTOR
                } else {
                    // `exponent` is within `i32`.
                    #[allow(clippy::cast_possible_truncation)]
                    let exponent = exponent as i32;
                    mantissa * 2f64.powi(exponent)
                }
            }
        };
        factor.clamp(MIN_FACTOR, MAX_FACTOR)
    }

    /// Adds one event's `delta`. Returns whether it counted: a delta that is
    /// not a number, or a relative one that would take the factor through
    /// zero or below, is dropped and leaves the factor as it was.
    pub fn push(&mut self, delta: f32) -> bool {
        if !delta.is_finite() {
            return false;
        }
        let delta = f64::from(delta);
        match &mut self.total {
            Total::Absolute(sum) => *sum += delta,
            Total::Relative(mantissa, exponent) => {
                let step = 1.0 + delta;
                if step <= 0.0 {
                    return false;
                }
                // The mantissa is below 1 and the step is at least 2^-24 and
                // below 2^129, so the product is a normal float, and its
                // exponent bits give the power of two to carry.
                let product = *mantissa * step;
                let bits = product.to_bits();
                let carried = i64::try_from((bits >> 52) & 0x7ff).unwrap_or(0) - 1022;
                *mantissa = f64::from_bits((bits & !(0x7ff << 52)) | (1022 << 52));
                *exponent += carried;
            }
        }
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
    fn an_absolute_sum_below_zero_reports_the_tightest_factor_and_still_counts() {
        let mut pinch = Pinch::new(Convention::Absolute);
        assert!(pinch.push(-5.0));
        assert_eq!(pinch.factor(), MIN_FACTOR);
        assert!(pinch.push(5.0));
        assert_eq!(pinch.factor(), 1.0, "the sum kept what it was given");
    }

    #[test]
    fn a_runaway_gesture_reports_a_finite_positive_factor() {
        for convention in [Convention::Relative, Convention::Absolute] {
            let mut up = Pinch::new(convention);
            for _ in 0..200 {
                up.push(f32::MAX / 4.0);
            }
            assert_eq!(up.factor(), MAX_FACTOR, "{convention:?}");
            let mut down = Pinch::new(convention);
            for _ in 0..200 {
                down.push(-0.99);
            }
            assert!(down.factor() >= MIN_FACTOR && down.factor().is_finite());
        }
    }

    #[test]
    fn an_overshoot_that_comes_back_lands_where_it_began() {
        // Native 1 -> 8192 -> 1 on an absolute scale.
        let mut absolute = Pinch::new(Convention::Absolute);
        absolute.push(8191.0);
        assert_eq!(absolute.factor(), 8192.0);
        absolute.push(-8191.0);
        assert_eq!(absolute.factor(), 1.0);
        // Far past the reported range and back.
        let mut absolute = Pinch::new(Convention::Absolute);
        absolute.push(1e30);
        assert_eq!(absolute.factor(), MAX_FACTOR);
        absolute.push(-1e30);
        assert_eq!(absolute.factor(), 1.0);
        // The same for magnification: 2^20 times, which a float product
        // still holds, and 2^2000 times, which it does not.
        let mut relative = Pinch::new(Convention::Relative);
        let up = 2f32.powi(20) - 1.0;
        let down = 2f32.powi(-20) - 1.0;
        relative.push(up);
        assert_eq!(relative.factor(), 2f64.powi(20));
        relative.push(down);
        assert_eq!(relative.factor(), 1.0);
        let mut relative = Pinch::new(Convention::Relative);
        for _ in 0..100 {
            relative.push(up);
        }
        assert_eq!(relative.factor(), MAX_FACTOR, "2^2000 overflows a float");
        for _ in 0..99 {
            relative.push(down);
        }
        assert_eq!(relative.factor(), 2f64.powi(20));
        relative.push(down);
        assert_eq!(relative.factor(), 1.0);
    }

    #[test]
    fn a_relative_gesture_that_goes_out_and_back_ends_at_one() {
        // 1 -> 1.5 -> 2.25 -> 1, as Windows and macOS report it.
        let mut pinch = Pinch::new(Convention::Relative);
        pinch.push(0.5);
        pinch.push(0.5);
        assert!(close(pinch.factor(), 2.25));
        pinch.push(1.0 / 2.25 - 1.0);
        assert!(close(pinch.factor(), 1.0));
        // The same deltas read as absolute scale would not come back.
        let mut wrong = Pinch::new(Convention::Absolute);
        wrong.push(0.5);
        wrong.push(0.5);
        wrong.push(1.0 / 2.25 - 1.0);
        assert!(!close(wrong.factor(), 1.0));
    }

    #[test]
    fn the_native_convention_follows_the_platform() {
        let native = Convention::native();
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            assert_eq!(native, Convention::Relative);
        } else {
            assert_eq!(native, Convention::Absolute);
        }
    }
}
