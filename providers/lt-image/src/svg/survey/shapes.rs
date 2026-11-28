//! Shapes as usvg 0.46 converts them into paths.
//!
//! An arc becomes cubic curves through kurbo, more of them the larger its
//! radii: a circle of radius 10^30 user units became 149,502 verbs. A path's
//! arcs are converted by svgtypes, which first buffers every curve of an
//! arc and then takes them from the front one at a time, quadratic in the
//! curves. So shapes are counted from the arcs' parameters with kurbo's
//! own formula, before anything converts them, and a path is built only
//! once it is known to fit.

use std::f64::consts::PI;
use std::str::FromStr;

use kurbo::{Arc, SvgArc, Vec2};
use resvg::tiny_skia::{Path, PathBuilder, Rect};
use resvg::usvg::roxmltree::Node;
use svgtypes::{
    Length, LengthUnit, PathParser, PathSegment, PointsParser, SimplePathSegment,
    SimplifyingPathParser,
};

use super::tree::attribute;
use super::{narrow, resolve};

/// The tolerance usvg and svgtypes convert arcs to cubic curves with.
const ARC_TOLERANCE: f64 = 0.1;
/// The most cubic curves one arc may become.
pub(super) const MAX_ARC_CURVES: u64 = 1024;
/// Points of a basic shape the element's own price covers: a circle's.
const COVERED_POINTS: u64 = 13;

/// An element's geometry as usvg converts it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Shape {
    /// Points beyond those the element's price covers.
    pub points: u64,
    /// Segments, each close counted.
    pub segments: u64,
    /// Subpaths, each a vertex of its own for markers.
    pub moves: u64,
    /// The farthest a point, control points included, lies from the origin.
    pub magnitude: f32,
    /// Whether every length reads as usvg reads it, so that [`path`] builds
    /// usvg's own path.
    pub exact: bool,
    /// Whether an arc becomes more curves than [`MAX_ARC_CURVES`].
    pub runaway: bool,
}

impl Shape {
    fn reach(&mut self, x: f64, y: f64) {
        self.magnitude = self.magnitude.max(narrow(x.abs().max(y.abs())));
    }
}

/// `node`'s geometry, counted without building it; its points stop being
/// counted past `max_points`.
pub(super) fn shape(node: Node, font: f32, percent: f32, max_points: u64) -> Shape {
    match node.tag_name().name() {
        "path" => {
            attribute(node, "d").map_or_else(Shape::default, |data| path_shape(data, max_points))
        }
        "polyline" | "polygon" => {
            let mut shape = points_shape(attribute(node, "points").unwrap_or_default());
            if node.has_tag_name("polygon") && shape.moves > 0 {
                shape.segments += 1;
            }
            shape
        }
        _ if unbounded(node, font, percent) => Shape {
            runaway: true,
            ..Shape::default()
        },
        _ => match basic(node, font, percent) {
            // A length read larger than usvg's may overflow where usvg's
            // does not, so a point past any `f32` may stand for a shape
            // usvg draws, its arcs uncounted.
            Some((ops, false)) if !finite(&ops) => Shape {
                runaway: true,
                ..Shape::default()
            },
            Some((ops, exact)) => count(&ops, exact),
            None => Shape::default(),
        },
    }
}

/// Whether every point of a basic shape's path is finite.
fn finite(ops: &[Op]) -> bool {
    ops.iter().all(|&op| match op {
        Op::Move(x, y) | Op::Line(x, y) | Op::Arc { x, y, .. } => x.is_finite() && y.is_finite(),
        Op::Close => true,
    })
}

/// Whether a length of a basic shape, in units the survey resolves only as
/// large as usvg could, comes out larger than any `f32`: usvg resolves a
/// percentage against one side of its viewport, which may hold the shape
/// though the survey's bound on both does not, so it is refused rather
/// than taken to draw nothing.
fn unbounded(node: Node, font: f32, percent: f32) -> bool {
    [
        "x", "y", "width", "height", "rx", "ry", "cx", "cy", "r", "x1", "y1", "x2", "y2",
    ]
    .into_iter()
    .filter_map(|name| attribute(node, name).and_then(|text| Length::from_str(text).ok()))
    .any(|length| {
        !matches!(length.unit, LengthUnit::None | LengthUnit::Px)
            && !convert(length, font, percent).0.is_finite()
    })
}

/// `node`'s path as usvg builds it, none when usvg builds none.
pub(super) fn path(node: Node, font: f32, percent: f32) -> Option<Path> {
    let mut builder = PathBuilder::new();
    match node.tag_name().name() {
        "path" => {
            for segment in SimplifyingPathParser::from(attribute(node, "d")?) {
                let Ok(segment) = segment else {
                    break;
                };
                match segment {
                    SimplePathSegment::MoveTo { x, y } => builder.move_to(narrow(x), narrow(y)),
                    SimplePathSegment::LineTo { x, y } => builder.line_to(narrow(x), narrow(y)),
                    SimplePathSegment::Quadratic { x1, y1, x, y } => {
                        builder.quad_to(narrow(x1), narrow(y1), narrow(x), narrow(y));
                    }
                    SimplePathSegment::CurveTo {
                        x1,
                        y1,
                        x2,
                        y2,
                        x,
                        y,
                    } => builder.cubic_to(
                        narrow(x1),
                        narrow(y1),
                        narrow(x2),
                        narrow(y2),
                        narrow(x),
                        narrow(y),
                    ),
                    SimplePathSegment::ClosePath => builder.close(),
                }
            }
        }
        "polyline" | "polygon" => {
            for (x, y) in PointsParser::from(attribute(node, "points")?) {
                if builder.is_empty() {
                    builder.move_to(narrow(x), narrow(y));
                } else {
                    builder.line_to(narrow(x), narrow(y));
                }
            }
            if builder.len() < 2 {
                return None;
            }
            if node.has_tag_name("polygon") {
                builder.close();
            }
        }
        _ => {
            let (ops, _) = basic(node, font, percent)?;
            for op in ops {
                match op {
                    Op::Move(x, y) => builder.move_to(x, y),
                    Op::Line(x, y) => builder.line_to(x, y),
                    Op::Arc { rx, ry, x, y } => {
                        let Some(from) = builder.last_point() else {
                            continue;
                        };
                        match arc((f64::from(from.x), f64::from(from.y)), (rx, ry), (x, y)) {
                            Some(arc) => {
                                arc.to_cubic_beziers(ARC_TOLERANCE, |first, second, to| {
                                    builder.cubic_to(
                                        narrow(first.x),
                                        narrow(first.y),
                                        narrow(second.x),
                                        narrow(second.y),
                                        narrow(to.x),
                                        narrow(to.y),
                                    );
                                })
                            }
                            None => builder.line_to(x, y),
                        }
                    }
                    Op::Close => builder.close(),
                }
            }
        }
    }
    builder.finish()
}

/// A path's geometry as svgtypes simplifies its data, stopping where it
/// stops; an arc's curves counted, not drawn.
fn path_shape(data: &str, max_points: u64) -> Shape {
    let mut shape = Shape {
        exact: true,
        ..Shape::default()
    };
    // The current point, the subpath's start and the last control point.
    let (mut at, mut start, mut control) = ((0.0f64, 0.0f64), (0.0f64, 0.0f64), (0.0f64, 0.0f64));
    let mut closed = false;
    for segment in PathParser::from(data) {
        let Ok(segment) = segment else {
            break;
        };
        let to = |abs: bool, x: f64, y: f64, from: (f64, f64)| {
            if abs {
                (x, y)
            } else {
                (from.0 + x, from.1 + y)
            }
        };
        // A segment other than a move after a close starts at the close.
        if closed
            && !matches!(
                segment,
                PathSegment::MoveTo { .. } | PathSegment::ClosePath { .. }
            )
        {
            shape.moves += 1;
            shape.points += 1;
        }
        let (end, points, segments) = match segment {
            PathSegment::MoveTo { abs, x, y } => {
                let end = to(abs, x, y, if closed { start } else { at });
                start = end;
                shape.moves += 1;
                (end, 1, 0)
            }
            PathSegment::LineTo { abs, x, y } => (to(abs, x, y, at), 1, 1),
            PathSegment::HorizontalLineTo { abs, x } => {
                ((if abs { x } else { at.0 + x }, at.1), 1, 1)
            }
            PathSegment::VerticalLineTo { abs, y } => {
                ((at.0, if abs { y } else { at.1 + y }), 1, 1)
            }
            PathSegment::CurveTo {
                abs,
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let first = to(abs, x1, y1, at);
                shape.reach(first.0, first.1);
                control = to(abs, x2, y2, at);
                shape.reach(control.0, control.1);
                (to(abs, x, y, at), 3, 1)
            }
            PathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                shape.reach(2.0 * at.0 - control.0, 2.0 * at.1 - control.1);
                control = to(abs, x2, y2, at);
                shape.reach(control.0, control.1);
                (to(abs, x, y, at), 3, 1)
            }
            PathSegment::Quadratic { abs, x1, y1, x, y } => {
                control = to(abs, x1, y1, at);
                shape.reach(control.0, control.1);
                (to(abs, x, y, at), 2, 1)
            }
            PathSegment::SmoothQuadratic { abs, x, y } => {
                control = (2.0 * at.0 - control.0, 2.0 * at.1 - control.1);
                shape.reach(control.0, control.1);
                (to(abs, x, y, at), 2, 1)
            }
            PathSegment::EllipticalArc {
                abs,
                rx,
                ry,
                x_axis_rotation,
                large_arc,
                sweep,
                x,
                y,
            } => {
                let end = to(abs, x, y, at);
                let arc = Arc::from_svg_arc(&SvgArc {
                    from: kurbo::Point::new(at.0, at.1),
                    to: kurbo::Point::new(end.0, end.1),
                    radii: Vec2::new(rx, ry),
                    x_rotation: x_axis_rotation.to_radians(),
                    large_arc,
                    sweep,
                });
                match arc {
                    Some(arc) => {
                        let curves = curves(&arc);
                        shape.runaway |= curves > MAX_ARC_CURVES;
                        reach_arc(&mut shape, &arc);
                        (end, curves.saturating_mul(3), curves)
                    }
                    None => (end, 1, 1),
                }
            }
            PathSegment::ClosePath { .. } => {
                let repeated = closed;
                closed = true;
                at = start;
                shape.segments += u64::from(!repeated);
                continue;
            }
        };
        closed = false;
        if !matches!(
            segment,
            PathSegment::CurveTo { .. }
                | PathSegment::SmoothCurveTo { .. }
                | PathSegment::Quadratic { .. }
                | PathSegment::SmoothQuadratic { .. }
        ) {
            control = end;
        }
        at = end;
        shape.reach(end.0, end.1);
        shape.points = shape.points.saturating_add(points);
        shape.segments = shape.segments.saturating_add(segments);
        if shape.points > max_points || shape.runaway {
            break;
        }
    }
    shape
}

/// A polyline's geometry as usvg reads its points.
fn points_shape(points: &str) -> Shape {
    let mut shape = Shape {
        exact: true,
        ..Shape::default()
    };
    for (x, y) in PointsParser::from(points) {
        if shape.points == 0 {
            shape.moves = 1;
        } else {
            shape.segments += 1;
        }
        shape.points += 1;
        shape.reach(x, y);
    }
    if shape.points < 2 {
        return Shape::default();
    }
    shape
}

/// One step of a basic shape's path.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Move(f32, f32),
    Line(f32, f32),
    Arc { rx: f32, ry: f32, x: f32, y: f32 },
    Close,
}

/// A basic shape's path as usvg draws it, and whether its lengths read
/// exactly as usvg's; none when usvg draws none.
fn basic(node: Node, font: f32, percent: f32) -> Option<(Vec<Op>, bool)> {
    let read = |name: &str| read(node, name, font, percent);
    match node.tag_name().name() {
        "line" => {
            let [x1, y1, x2, y2] = ["x1", "y1", "x2", "y2"].map(read);
            let exact = x1.1 && y1.1 && x2.1 && y2.1;
            Some((vec![Op::Move(x1.0, y1.0), Op::Line(x2.0, y2.0)], exact))
        }
        "rect" => {
            let [
                (width, w_exact),
                (height, h_exact),
                (x, x_exact),
                (y, y_exact),
            ] = ["width", "height", "x", "y"].map(read);
            if !(valid(width) && valid(height)) {
                return None;
            }
            let ((mut rx, mut ry), rounding_exact) = radii(node, font, percent);
            let exact = w_exact && h_exact && x_exact && y_exact && rounding_exact;
            rx = rx.min(width / 2.0);
            ry = ry.min(height / 2.0);
            // usvg's test of a zero radius: within four units in the last place.
            if rx.abs().to_bits() <= 4 {
                let Some(rect) = Rect::from_xywh(x, y, width, height) else {
                    // usvg draws no rect past any `f32`, but lengths read
                    // larger than its may put one there.
                    return (!exact).then(|| (vec![Op::Move(x + width, y + height)], false));
                };
                let (left, top, right, bottom) =
                    (rect.left(), rect.top(), rect.right(), rect.bottom());
                return Some((
                    vec![
                        Op::Move(left, top),
                        Op::Line(right, top),
                        Op::Line(right, bottom),
                        Op::Line(left, bottom),
                        Op::Close,
                    ],
                    exact,
                ));
            }
            Some((
                vec![
                    Op::Move(x + rx, y),
                    Op::Line(x + width - rx, y),
                    Op::Arc {
                        rx,
                        ry,
                        x: x + width,
                        y: y + ry,
                    },
                    Op::Line(x + width, y + height - ry),
                    Op::Arc {
                        rx,
                        ry,
                        x: x + width - rx,
                        y: y + height,
                    },
                    Op::Line(x + rx, y + height),
                    Op::Arc {
                        rx,
                        ry,
                        x,
                        y: y + height - ry,
                    },
                    Op::Line(x, y + ry),
                    Op::Arc {
                        rx,
                        ry,
                        x: x + rx,
                        y,
                    },
                    Op::Close,
                ],
                exact,
            ))
        }
        "circle" | "ellipse" => {
            let [(cx, cx_exact), (cy, cy_exact)] = ["cx", "cy"].map(read);
            let ((rx, ry), radii_exact) = if node.has_tag_name("circle") {
                let (r, exact) = read("r");
                ((r, r), exact)
            } else {
                radii(node, font, percent)
            };
            if !(valid(rx) && valid(ry)) {
                return None;
            }
            Some((
                vec![
                    Op::Move(cx + rx, cy),
                    Op::Arc {
                        rx,
                        ry,
                        x: cx,
                        y: cy + ry,
                    },
                    Op::Arc {
                        rx,
                        ry,
                        x: cx - rx,
                        y: cy,
                    },
                    Op::Arc {
                        rx,
                        ry,
                        x: cx,
                        y: cy - ry,
                    },
                    Op::Arc {
                        rx,
                        ry,
                        x: cx + rx,
                        y: cy,
                    },
                    Op::Close,
                ],
                cx_exact && cy_exact && radii_exact,
            ))
        }
        _ => None,
    }
}

/// A basic shape's geometry from its path's steps.
fn count(ops: &[Op], exact: bool) -> Shape {
    let mut shape = Shape {
        exact,
        ..Shape::default()
    };
    let mut points = 0u64;
    let mut at = (0.0f32, 0.0f32);
    for &op in ops {
        match op {
            Op::Move(x, y) | Op::Line(x, y) => {
                if matches!(op, Op::Move(..)) {
                    shape.moves += 1;
                } else {
                    shape.segments += 1;
                }
                points += 1;
                shape.reach(f64::from(x), f64::from(y));
                at = (x, y);
            }
            Op::Arc { rx, ry, x, y } => {
                match arc((f64::from(at.0), f64::from(at.1)), (rx, ry), (x, y)) {
                    Some(arc) => {
                        let curves = curves(&arc);
                        shape.runaway |= curves > MAX_ARC_CURVES;
                        shape.segments = shape.segments.saturating_add(curves);
                        points = points.saturating_add(curves.saturating_mul(3));
                        reach_arc(&mut shape, &arc);
                    }
                    None => {
                        shape.segments += 1;
                        points += 1;
                    }
                }
                shape.reach(f64::from(x), f64::from(y));
                at = (x, y);
            }
            Op::Close => shape.segments += 1,
        }
    }
    shape.points = points.saturating_sub(COVERED_POINTS);
    shape
}

/// The arc usvg draws from `from` to `to`, as its `arc_to` builds it.
fn arc(from: (f64, f64), (rx, ry): (f32, f32), to: (f32, f32)) -> Option<Arc> {
    Arc::from_svg_arc(&SvgArc {
        from: kurbo::Point::new(from.0, from.1),
        to: kurbo::Point::new(f64::from(to.0), f64::from(to.1)),
        radii: Vec2::new(f64::from(rx), f64::from(ry)),
        x_rotation: 0.0,
        large_arc: false,
        sweep: true,
    })
}

/// Cubic curves kurbo divides an arc into, as its `append_iter` counts
/// them.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "`as` saturates a count too large for u64"
)]
fn curves(arc: &Arc) -> u64 {
    let scaled_err = arc.radii.x.max(arc.radii.y) / ARC_TOLERANCE;
    let n_err = (1.1163 * scaled_err).powf(1.0 / 6.0).max(3.999_999);
    (n_err * arc.sweep_angle.abs() * (1.0 / (2.0 * PI))).ceil() as u64
}

/// Takes in how far an arc's curves reach: within its ellipse, their
/// control points no farther than half its radius outside it.
fn reach_arc(shape: &mut Shape, arc: &Arc) {
    let radius = arc.radii.x.abs().max(arc.radii.y.abs()) * 1.5;
    shape.reach(arc.center.x.abs() + radius, arc.center.y.abs() + radius);
}

/// Whether a length makes a shape: positive and finite.
fn valid(length: f32) -> bool {
    length > 0.0 && length.is_finite()
}

/// A shape's `rx` and `ry` as usvg resolves them: a negative or missing
/// one takes the other's value.
fn radii(node: Node, font: f32, percent: f32) -> ((f32, f32), bool) {
    let given = |name: &str| {
        attribute(node, name)
            .and_then(|text| Length::from_str(text).ok())
            .filter(|length| !length.number.is_sign_negative())
    };
    let convert = |length: Length| convert(length, font, percent);
    match (given("rx"), given("ry")) {
        (None, None) => ((0.0, 0.0), true),
        (Some(r), None) | (None, Some(r)) => {
            let (r, exact) = convert(r);
            ((r, r), exact)
        }
        (Some(rx), Some(ry)) => {
            let ((rx, rx_exact), (ry, ry_exact)) = (convert(rx), convert(ry));
            ((rx, ry), rx_exact && ry_exact)
        }
    }
}

/// A coordinate or length attribute as usvg converts it, zero when missing
/// or unreadable, and whether that is exactly usvg's value.
fn read(node: Node, name: &str, font: f32, percent: f32) -> (f32, bool) {
    match attribute(node, name).map(Length::from_str) {
        Some(Ok(length)) => convert(length, font, percent),
        // A value usvg would read once its spaces were trimmed is not exact.
        Some(Err(_)) => (
            0.0,
            attribute(node, name).is_none_or(|text| Length::from_str(text.trim()).is_err()),
        ),
        None => (0.0, true),
    }
}

/// A length in user units, signed: exact in user units and pixels, as large
/// as it could resolve otherwise.
fn convert(length: Length, font: f32, percent: f32) -> (f32, bool) {
    match length.unit {
        LengthUnit::None | LengthUnit::Px => (narrow(length.number), true),
        _ => {
            let size = resolve(length, font, percent);
            (
                if length.number.is_sign_negative() {
                    -size
                } else {
                    size
                },
                false,
            )
        }
    }
}

#[cfg(test)]
mod tests;
