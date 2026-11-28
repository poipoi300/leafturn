//! What tiny-skia 0.11 holds to stroke a path, counted by stroking it.
//!
//! tiny-skia strokes a curve by approximating its offset with quadratic
//! pieces, splitting each until it lies within a quarter of a pixel. How
//! many pieces that takes has no useful bound: it grows with the curve's
//! size against the stroke's width and, once coordinates are too large for
//! `f32` to resolve the tolerance, with rounding noise, so that merely
//! moving a curve changes it. Measured: a quadratic 2^14 units across,
//! stroked 1 unit wide, took 6 verbs at the origin, while fifty of them
//! placed up to 2^21 from it averaged 19,066 each; a cubic wider than 2^15
//! units took 8 MiB at 2^18 and exhausted 4 GiB beyond. The outline lies
//! half the width beyond the curve, so a wide pen counts as distance: a
//! cubic six units across took 157 verbs stroked 10^6 wide and 327,051
//! stroked 10^7 wide. A line takes a fixed number, round caps and joins one
//! that grows with the width.
//!
//! So an outline is counted by stroking it, a segment at a time, holding no
//! more than one segment's outline: a segment's pieces do not depend on
//! its neighbours, and each is stroked with a cap that draws at least what
//! the join it stands for draws. Where the exact geometry is not known,
//! usvg's second stroke of a path under a rotating or skewing transform
//! and text before layout, a curve is bounded instead by the most any
//! curve of its size took within its distance of the origin
//! ([`ENVELOPE`]), or, given its shape, by how much moving it changed its
//! outline ([`SHIFT`]). Both were measured by stroking hundreds of
//! thousands of random and adversarial curves, every width from 2^-12 to
//! 2^14 units, with every cap and join; they are maxima found, not proven
//! bounds, and carry a margin for that.

use lt_format_api::{Limit, ProviderError};
use resvg::tiny_skia::{LineCap, Path, PathBuilder, PathSegment, Point, Stroke};

/// Bytes per outline verb tiny-skia holds while usvg strokes a path to
/// measure it, its builders' spare capacity included; 43 measured.
pub(super) const VERB_BYTES: u64 = 64;
/// Bytes per outline verb while resvg strokes and fills a path: the
/// outline, its transformed copy and the edges filling it; 325 measured.
pub(super) const RENDER_VERB_BYTES: u64 = 512;
/// What stroking any path holds besides its outline; 2.3 KiB measured.
pub(super) const STROKE_BYTES: u64 = 4 << 10;
/// The widest cubic curve stroked, in the stroker's units.
pub(super) const MAX_CUBIC_EXTENT: f32 = 32_768.0;
/// The farthest from the origin a curve's outline may lie, half the width
/// beyond the curve, in the stroker's units.
pub(super) const MAX_CURVE_MAGNITUDE: f32 = 1_048_576.0;
/// The widest pen the bounds below were measured with.
const MAX_MEASURED_WIDTH: f32 = 16_384.0;
/// Outline verbs each subpath adds: a move and a close on either side.
const SUBPATH_VERBS: u64 = 4;

/// How far from the origin each row of [`ENVELOPE`] was measured.
const ENVELOPE_MAGNITUDES: [f32; 6] = [1_024.0, 4_096.0, 8_192.0, 16_384.0, 32_768.0, 65_536.0];
/// The most outline verbs a quadratic or cubic curve took with a line
/// after it, by how far from the origin it lay (rows, as
/// [`ENVELOPE_MAGNITUDES`]) and its extent's octave from 2^-4 up (columns).
const ENVELOPE: [[u16; 22]; 6] = [
    [
        443, 504, 451, 490, 478, 420, 342, 463, 401, 542, 732, 905, 1091, 1168, 669, 1164, 0, 0, 0,
        0, 0, 0,
    ],
    [
        424, 415, 532, 521, 485, 503, 538, 484, 486, 713, 1282, 1393, 1921, 2174, 2533, 2972, 1176,
        2115, 0, 0, 0, 0,
    ],
    [
        348, 384, 462, 404, 475, 457, 334, 479, 494, 839, 674, 1464, 2141, 2187, 2596, 4199, 3690,
        2115, 2586, 0, 0, 0,
    ],
    [
        490, 402, 544, 499, 569, 505, 484, 550, 624, 762, 1444, 2275, 2811, 3722, 4060, 5834, 6137,
        6841, 2909, 4241, 0, 0,
    ],
    [
        446, 462, 453, 475, 452, 565, 470, 586, 575, 953, 926, 2134, 2743, 4673, 6417, 6182, 8781,
        10827, 9672, 3504, 4491, 0,
    ],
    [
        560, 598, 546, 582, 620, 681, 635, 813, 648, 1033, 1738, 3997, 5746, 7484, 7994, 10059,
        12902, 15255, 15988, 18118, 5969, 9147,
    ],
];
/// How much more than the maxima found [`ENVELOPE`] allows.
const ENVELOPE_MARGIN: u64 = 4;

/// How far from the origin each row of [`SHIFT`] was measured.
const SHIFT_MAGNITUDES: [f32; 4] = [1_024.0, 4_096.0, 16_384.0, 65_536.0];
/// The most times its outline at the origin a curve's outline took when
/// moved, in tenths, by how far (rows, as [`SHIFT_MAGNITUDES`]) and its
/// extent, by two octaves from 2^-2 to 2^10 (columns).
const SHIFT: [[u16; 6]; 4] = [
    [20, 21, 34, 70, 109, 199],
    [29, 28, 43, 170, 335, 612],
    [30, 26, 75, 245, 662, 1487],
    [29, 24, 75, 175, 728, 2241],
];
/// How much more than the ratios found [`SHIFT`] allows.
const SHIFT_MARGIN: u64 = 2;

/// What of a stroke sets the size of its outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pen {
    pub width: f32,
    /// Whether its joins or caps are round.
    pub round: bool,
}

impl Pen {
    /// The stroke each segment is counted with, none when usvg would not
    /// stroke at all.
    fn stroke(self) -> Option<Stroke> {
        (self.width.is_finite() && self.width > 0.0).then(|| Stroke {
            width: self.width,
            line_cap: if self.round {
                LineCap::Round
            } else {
                LineCap::Square
            },
            ..Stroke::default()
        })
    }
}

/// Where an outline is counted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Place {
    /// The path as given, at a resolution scale, as tiny-skia strokes it.
    Exact { res_scale: f32 },
    /// The path transformed by what is known only to scale it at most
    /// `scale` times and move it at most `shift` from the origin.
    Bounded { scale: f32, shift: f32 },
    /// The path, given at the origin, moved at most `magnitude` from it.
    Moved { magnitude: f32 },
}

/// Verbs of the outline tiny-skia strokes `path` into with `pen` at
/// `place`, counted a segment at a time.
///
/// # Errors
///
/// [`Limit::Memory`] once the count passes `max_verbs`, for a curve whose
/// outline lies farther than [`MAX_CURVE_MAGNITUDE`] from the origin or a
/// cubic curve wider than [`MAX_CUBIC_EXTENT`] in the stroker's units, and
/// for a bounded curve farther out, or a pen wider, than any measured.
pub(super) fn outline(
    path: &Path,
    pen: Pen,
    place: Place,
    max_verbs: u64,
) -> Result<u64, ProviderError> {
    let Some(stroke) = pen.stroke() else {
        return Ok(0);
    };
    // usvg strokes at a resolution of 1 however it has moved the path, with
    // the width unchanged; resvg strokes at the device's.
    let line_scale = match place {
        Place::Exact { res_scale } => res_scale,
        Place::Bounded { .. } | Place::Moved { .. } => 1.0,
    };
    // A line's outline is the same wherever it lies and however long.
    let line = stroked(
        &[Point::zero(), Point::from_xy(1.0, 0.0)],
        &stroke,
        line_scale,
    );
    let mut verbs = 0u64;
    let (mut start, mut at) = (Point::zero(), Point::zero());
    for segment in path.segments() {
        let count = match segment {
            PathSegment::MoveTo(to) => {
                (start, at) = (to, to);
                SUBPATH_VERBS
            }
            PathSegment::LineTo(to) => {
                at = to;
                line
            }
            PathSegment::Close => {
                at = start;
                line
            }
            PathSegment::QuadTo(control, to) => {
                let count = curve(&[at, control, to], &stroke, place)?;
                at = to;
                count
            }
            PathSegment::CubicTo(first, second, to) => {
                let count = curve(&[at, first, second, to], &stroke, place)?;
                at = to;
                count
            }
        };
        verbs = verbs.saturating_add(count);
        if verbs > max_verbs {
            return Err(too_big());
        }
    }
    Ok(verbs)
}

/// Verbs one curve's outline takes at `place`.
fn curve(points: &[Point], stroke: &Stroke, place: Place) -> Result<u64, ProviderError> {
    let (extent, magnitude) = measure(points);
    let cubic = points.len() == 4;
    let half = stroke.width / 2.0;
    match place {
        Place::Exact { res_scale } => {
            check(cubic, extent * res_scale, (magnitude + half) * res_scale)?;
            Ok(stroked(points, stroke, res_scale))
        }
        // usvg strokes a moved path with the width it had.
        Place::Bounded { scale, shift } => {
            let (extent, magnitude) = (extent * scale, shift + magnitude * scale);
            check(cubic, extent, magnitude + half)?;
            envelope(extent, magnitude, stroke.width).ok_or_else(too_big)
        }
        Place::Moved { magnitude: moved } => {
            let magnitude = moved + magnitude;
            check(cubic, extent, magnitude + half)?;
            let bound = envelope(extent, magnitude, stroke.width).ok_or_else(too_big)?;
            // A segment too small to stroke at the origin may not be elsewhere.
            Ok(moving(extent, magnitude).map_or(bound, |factor| {
                let here = stroked(points, stroke, 1.0).max(1);
                bound.min(here.saturating_mul(factor).div_ceil(10))
            }))
        }
    }
}

/// Refuses a curve the stroker cannot be trusted with.
fn check(cubic: bool, extent: f32, magnitude: f32) -> Result<(), ProviderError> {
    let within = |value: f32, limit: f32| value <= limit;
    if !within(magnitude, MAX_CURVE_MAGNITUDE) || cubic && !within(extent, MAX_CUBIC_EXTENT) {
        return Err(too_big());
    }
    Ok(())
}

/// A curve's extent, the larger side of its control points' bounds, and
/// its magnitude, the farthest coordinate from the origin.
fn measure(points: &[Point]) -> (f32, f32) {
    let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut magnitude = 0.0f32;
    for point in points {
        left = left.min(point.x);
        right = right.max(point.x);
        top = top.min(point.y);
        bottom = bottom.max(point.y);
        magnitude = magnitude.max(point.x.abs()).max(point.y.abs());
    }
    ((right - left).max(bottom - top), magnitude)
}

/// Verbs tiny-skia strokes one segment into.
/// Verbs of the outline tiny-skia strokes a lone straight dash into with
/// `pen` at `res_scale`: its sides and both caps, a round cap's conics
/// split into more quads the wider the pen lies on the device.
///
/// Returns the verbs and how many of them are curves.
pub(super) fn dash_verbs(pen: Pen, res_scale: f32) -> (u64, u64) {
    let mut builder = PathBuilder::new();
    builder.move_to(0.0, 0.0);
    builder.line_to(1.0, 0.0);
    pen.stroke()
        .zip(builder.finish())
        .and_then(|(stroke, path)| path.stroke(&stroke, res_scale))
        .map_or((0, 0), |outline| {
            let curves = outline
                .segments()
                .filter(|segment| {
                    matches!(segment, PathSegment::QuadTo(..) | PathSegment::CubicTo(..))
                })
                .count();
            (outline.len() as u64, curves as u64)
        })
}

fn stroked(points: &[Point], stroke: &Stroke, res_scale: f32) -> u64 {
    let mut builder = PathBuilder::new();
    builder.move_to(points[0].x, points[0].y);
    match points {
        [_, to] => builder.line_to(to.x, to.y),
        [_, control, to] => builder.quad_to(control.x, control.y, to.x, to.y),
        [_, first, second, to] => {
            builder.cubic_to(first.x, first.y, second.x, second.y, to.x, to.y)
        }
        _ => {}
    }
    builder
        .finish()
        .and_then(|path| path.stroke(stroke, res_scale))
        .map_or(0, |outline| outline.len() as u64)
}

/// The most verbs any curve of `extent` within `magnitude` of the origin
/// took, stroked at most `width` wide, with the margin; none beyond what
/// was measured.
fn envelope(extent: f32, magnitude: f32, width: f32) -> Option<u64> {
    if width.is_nan() || width > MAX_MEASURED_WIDTH {
        return None;
    }
    let row = ENVELOPE_MAGNITUDES
        .iter()
        .position(|&limit| magnitude <= limit)?;
    let column = octave(extent, -4).min(21);
    let most = ENVELOPE[..=row]
        .iter()
        .flat_map(|cells| &cells[..=column])
        .max()
        .copied()
        .unwrap_or_default();
    Some(u64::from(most) * ENVELOPE_MARGIN)
}

/// How many tenths of its outline at the origin a curve of `extent` takes
/// when moved within `magnitude` of it, with the margin; none beyond what
/// was measured.
fn moving(extent: f32, magnitude: f32) -> Option<u64> {
    let row = SHIFT_MAGNITUDES
        .iter()
        .position(|&limit| magnitude <= limit)?;
    // Columns span two octaves each, the first up to 2^0.
    let column = octave(extent, -2) / 2;
    if column > 5 {
        return None;
    }
    let most = SHIFT[..=row]
        .iter()
        .flat_map(|cells| &cells[..=column])
        .max()
        .copied()
        .unwrap_or_default();
    Some(u64::from(most) * SHIFT_MARGIN)
}

/// The octave `extent` lies in, counted from `first`; 0 below it.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a clamped octave of an f32 is a small whole number"
)]
fn octave(extent: f32, first: i32) -> usize {
    let octave = extent.log2().floor();
    if octave.is_nan() {
        return 0;
    }
    (octave - first as f32).clamp(0.0, 1024.0) as usize
}

fn too_big() -> ProviderError {
    ProviderError::LimitExceeded(Limit::Memory)
}

#[cfg(test)]
mod tests;
