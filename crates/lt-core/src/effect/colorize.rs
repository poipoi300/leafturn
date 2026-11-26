//! Colorize's control points and the gradient upstream bakes from them
//! (`ColorizeEffectTools.CreateLutBrush`).

use std::fmt;

use super::Argb;

/// Fewest control points a Colorize gradient has.
pub const MIN_POINTS: usize = 2;
/// Most control points a Colorize gradient has.
pub const MAX_POINTS: usize = 10;
/// Highest control-point strength, the end of upstream's slider.
pub const MAX_STRENGTH: f64 = 10.0;

/// One stop of a Colorize gradient (`ColorizeControlPoint`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorizePoint {
    /// The stop's colour.
    pub color: Argb,
    /// How much of the luminance range the stop claims, 0 to 10.
    pub strength: f64,
}

impl ColorizePoint {
    /// A stop.
    #[must_use]
    pub const fn new(color: Argb, strength: f64) -> Self {
        Self { color, strength }
    }

    /// Reads upstream's `#AARRGGBB,strength` form.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (color, strength) = text.split_once(',')?;
        Some(Self::new(
            Argb::parse(color.trim())?,
            strength.trim().parse().ok()?,
        ))
    }
}

impl fmt::Display for ColorizePoint {
    /// Upstream's `#AARRGGBB,strength` form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{}", self.color, self.strength)
    }
}

/// Upstream's default gradient: Black (3), Indigo, IndianRed, Wheat and
/// AliceBlue (1 each).
pub(crate) fn default_points() -> Vec<ColorizePoint> {
    vec![
        ColorizePoint::new(Argb::new(0xFF, 0x00, 0x00, 0x00), 3.0),
        ColorizePoint::new(Argb::new(0xFF, 0x4B, 0x00, 0x82), 1.0),
        ColorizePoint::new(Argb::new(0xFF, 0xCD, 0x5C, 0x5C), 1.0),
        ColorizePoint::new(Argb::new(0xFF, 0xF5, 0xDE, 0xB3), 1.0),
        ColorizePoint::new(Argb::new(0xFF, 0xF0, 0xF8, 0xFF), 1.0),
    ]
}

/// A point's strength as the gradient reads it: within 0 to
/// [`MAX_STRENGTH`], and the default of 1 when it is not a number.
fn strength_of(point: &ColorizePoint) -> f64 {
    if point.strength.is_nan() {
        1.0
    } else {
        point.strength.clamp(0.0, MAX_STRENGTH)
    }
}

/// The 256-entry gradient `ColorizeEffectTools.CreateLutBrush` bakes, as
/// straight RGBA bytes, or `None` with fewer than two points.
///
/// Entry `x` stands for luminance `x / 255`. Each pair of neighbouring stops
/// owns a span proportional to the mean of their strengths (at least 0.01),
/// and within a span a quadratic through (0, 0), (0.5, m) and (1, 1), with
/// `m = s1 / (s0 + s1)`, eases from one colour to the next. Channels are
/// mixed in `f64` and truncated to bytes, exactly as upstream's `(byte)`
/// casts do. Strengths outside 0 to 10 count as the nearest end, and one that
/// is not a number as 1, so any points yield a gradient.
#[must_use]
pub fn colorize_lut(points: &[ColorizePoint]) -> Option<[[u8; 4]; 256]> {
    let n = points.len();
    if n < MIN_POINTS {
        return None;
    }
    let strengths: Vec<f64> = points.iter().map(strength_of).collect();
    let lengths: Vec<f64> = strengths
        .windows(2)
        .map(|pair| ((pair[0] + pair[1]) * 0.5).max(0.01))
        .collect();
    let sum: f64 = lengths.iter().sum();
    let mut knots = vec![0.0; n];
    for (i, length) in lengths.iter().enumerate() {
        knots[i + 1] = knots[i] + length / sum;
    }
    let mut lut = [[0; 4]; 256];
    for (x, entry) in (0u32..).zip(lut.iter_mut()) {
        let luminance = f64::from(x) / 255.0;
        let mut section = 0;
        while section < n - 2 && !(knots[section] <= luminance && luminance <= knots[section + 1]) {
            section += 1;
        }
        let v =
            ((luminance - knots[section]) / (knots[section + 1] - knots[section])).clamp(0.0, 1.0);
        let (s0, s1) = (strengths[section], strengths[section + 1]);
        let m = if s0 + s1 > 0.0 { s1 / (s0 + s1) } else { 0.5 };
        let eased = ((2.0 - 4.0 * m) * v * v + (4.0 * m - 1.0) * v).clamp(0.0, 1.0);
        let (c0, c1) = (points[section].color, points[section + 1].color);
        let mix = |from: u8, to: u8| {
            let value = f64::from(from) * (1.0 - eased) + f64::from(to) * eased;
            // Upstream's `(byte)` cast truncates; the mix stays in 0..=255.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let byte = value as u8;
            byte
        };
        *entry = [
            mix(c0.r, c1.r),
            mix(c0.g, c1.g),
            mix(c0.b, c1.b),
            mix(c0.a, c1.a),
        ];
    }
    Some(lut)
}
