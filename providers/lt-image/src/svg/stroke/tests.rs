use resvg::tiny_skia::{LineJoin, Rect};

use super::*;

/// A deterministic stream of numbers in [0, 1).
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bits = u32::try_from(self.0 >> 40).unwrap();
        f32::from_bits(0x3F80_0000 | (bits >> 1)) - 1.0
    }

    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next()
    }

    /// A value spread over the octaves from 2^`low` to 2^`high`.
    fn octaves(&mut self, low: f32, high: f32) -> f32 {
        self.within(low, high).exp2()
    }

    fn point(&mut self, around: Point, reach: f32) -> Point {
        Point::from_xy(
            around.x + self.within(-reach, reach),
            around.y + self.within(-reach, reach),
        )
    }
}

fn path(build: impl FnOnce(&mut PathBuilder)) -> Path {
    let mut builder = PathBuilder::new();
    build(&mut builder);
    builder.finish().unwrap()
}

const PEN: Pen = Pen {
    width: 1.0,
    round: false,
};

const HERE: Place = Place::Exact { res_scale: 1.0 };

/// Verbs of a unit line's outline with `pen` at `res_scale`.
fn line(pen: Pen, res_scale: f32) -> u64 {
    stroked(
        &[Point::zero(), Point::from_xy(1.0, 0.0)],
        &pen.stroke().unwrap(),
        res_scale,
    )
}

#[test]
fn lines_take_the_same_verbs_however_long_and_curves_are_stroked_one_at_a_time() {
    let square = path(|builder| {
        builder.move_to(0.0, 0.0);
        builder.line_to(10.0, 0.0);
        builder.line_to(10.0, 10.0);
        builder.close();
    });
    let each = line(PEN, 1.0);
    assert!(each > 0);
    assert_eq!(
        outline(&square, PEN, HERE, u64::MAX),
        Ok(SUBPATH_VERBS + 3 * each)
    );
    let long = path(|builder| {
        builder.move_to(-1e30, 0.0);
        builder.line_to(1e30, 1e30);
    });
    assert_eq!(
        outline(&long, PEN, HERE, u64::MAX),
        Ok(SUBPATH_VERBS + each)
    );
    // A round pen's line takes more verbs the wider it is.
    let round = Pen {
        width: 100.0,
        round: true,
    };
    assert!(
        line(round, 1.0)
            > line(
                Pen {
                    width: 1.0,
                    round: true
                },
                1.0
            )
    );
    let wide = outline(&long, round, Place::Exact { res_scale: 4.0 }, u64::MAX);
    assert_eq!(wide, Ok(SUBPATH_VERBS + line(round, 4.0)));
    // usvg strokes a moved path at a resolution of 1.
    let moved = outline(
        &long,
        round,
        Place::Bounded {
            scale: 4.0,
            shift: 0.0,
        },
        u64::MAX,
    );
    assert_eq!(moved, Ok(SUBPATH_VERBS + line(round, 1.0)));
    let points = [
        Point::zero(),
        Point::from_xy(5.0, 10.0),
        Point::from_xy(10.0, 0.0),
    ];
    let curve = path(|builder| {
        builder.move_to(0.0, 0.0);
        builder.quad_to(5.0, 10.0, 10.0, 0.0);
        builder.cubic_to(10.0, 5.0, 5.0, 5.0, 0.0, 0.0);
    });
    let cubic = [
        Point::from_xy(10.0, 0.0),
        Point::from_xy(10.0, 5.0),
        Point::from_xy(5.0, 5.0),
        Point::zero(),
    ];
    let stroke = PEN.stroke().unwrap();
    assert_eq!(
        outline(&curve, PEN, Place::Exact { res_scale: 3.0 }, u64::MAX),
        Ok(SUBPATH_VERBS + stroked(&points, &stroke, 3.0) + stroked(&cubic, &stroke, 3.0))
    );
}

#[test]
fn nothing_is_stroked_without_a_width_and_counts_stop_at_the_limit() {
    let square = path(|builder| builder.push_rect(Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap()));
    for width in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        let pen = Pen {
            width,
            round: false,
        };
        assert_eq!(outline(&square, pen, HERE, 0), Ok(0), "{width}");
    }
    let verbs = outline(&square, PEN, HERE, u64::MAX).unwrap();
    assert_eq!(outline(&square, PEN, HERE, verbs), Ok(verbs));
    assert_eq!(outline(&square, PEN, HERE, verbs - 1), Err(too_big()));
    assert_eq!(stroked(&[Point::zero()], &PEN.stroke().unwrap(), 1.0), 0);
}

#[test]
fn curves_the_stroker_cannot_be_trusted_with_are_refused() {
    let cubic = |extent: f32, at: f32| {
        path(|builder| {
            builder.move_to(at, at);
            builder.cubic_to(at + extent, at, at + extent, at + extent, at, at + extent);
        })
    };
    assert!(outline(&cubic(MAX_CUBIC_EXTENT, 0.0), PEN, HERE, u64::MAX).is_ok());
    assert_eq!(
        outline(&cubic(MAX_CUBIC_EXTENT * 2.0, 0.0), PEN, HERE, u64::MAX),
        Err(too_big())
    );
    // On the device, at the resolution it is stroked at.
    let device = Place::Exact { res_scale: 4.0 };
    assert_eq!(
        outline(&cubic(MAX_CUBIC_EXTENT / 2.0, 0.0), PEN, device, u64::MAX),
        Err(too_big())
    );
    // Anything far enough out, quadratic curves too.
    let far = path(|builder| {
        builder.move_to(MAX_CURVE_MAGNITUDE * 2.0, 0.0);
        builder.quad_to(
            MAX_CURVE_MAGNITUDE * 2.0,
            1.0,
            MAX_CURVE_MAGNITUDE * 2.0 + 1.0,
            1.0,
        );
    });
    assert_eq!(outline(&far, PEN, HERE, u64::MAX), Err(too_big()));
    // A wide pen puts the outline as far out as its half width.
    let small = path(|builder| {
        builder.move_to(0.0, 0.0);
        builder.cubic_to(3.0, 1.0, 1.0, 5.0, 6.0, 4.0);
    });
    let pen = |width: f32| Pen {
        width,
        round: false,
    };
    assert!(outline(&small, pen(2e6), HERE, u64::MAX).is_ok());
    assert_eq!(outline(&small, pen(4e6), HERE, u64::MAX), Err(too_big()));
    assert_eq!(
        outline(&small, pen(1e6), Place::Exact { res_scale: 4.0 }, u64::MAX),
        Err(too_big())
    );
    // Bounds hold only for the pens they were measured with.
    let bounded = Place::Bounded {
        scale: 1.0,
        shift: 0.0,
    };
    assert!(outline(&small, pen(MAX_MEASURED_WIDTH), bounded, u64::MAX).is_ok());
    assert_eq!(
        outline(&small, pen(MAX_MEASURED_WIDTH * 2.0), bounded, u64::MAX),
        Err(too_big())
    );
    assert_eq!(envelope(1.0, 1.0, f32::NAN), None);
    assert_eq!(check(true, f32::NAN, 0.0), Err(too_big()));
    assert_eq!(check(true, 1.0, f32::NAN), Err(too_big()));
    assert_eq!(check(false, f32::INFINITY, 1.0), Ok(()));
}

#[test]
fn a_curve_known_only_by_bounds_takes_the_most_measured() {
    let quad = |scale: f32| {
        path(|builder| {
            builder.move_to(0.0, 0.0);
            builder.quad_to(scale, 0.0, scale, scale);
        })
    };
    let bounded = |shift: f32| Place::Bounded { scale: 1.0, shift };
    // Extent 1 is the fifth octave from 2^-4; within 1,024 of the origin.
    let most = ENVELOPE[0][..=4].iter().copied().max().unwrap();
    assert_eq!(
        outline(&quad(1.0), PEN, bounded(10.0), u64::MAX),
        Ok(SUBPATH_VERBS + u64::from(most) * ENVELOPE_MARGIN)
    );
    // Farther out, the rows nearer in count as well.
    let rows = ENVELOPE[..=2]
        .iter()
        .flat_map(|row| &row[..=4])
        .copied()
        .max()
        .unwrap();
    assert_eq!(
        envelope(1.0, 5000.0, 1.0),
        Some(u64::from(rows) * ENVELOPE_MARGIN)
    );
    // Scaled, the extent and its reach grow with it.
    assert_eq!(
        outline(
            &quad(1.0),
            PEN,
            Place::Bounded {
                scale: 1024.0,
                shift: 0.0
            },
            u64::MAX
        ),
        Ok(SUBPATH_VERBS + envelope(1024.0, 1024.0, 1.0).unwrap())
    );
    // Beyond what was measured, refused.
    assert_eq!(
        outline(&quad(1.0), PEN, bounded(70_000.0), u64::MAX),
        Err(too_big())
    );
    let widest = ENVELOPE[0].iter().copied().max().unwrap();
    assert_eq!(
        envelope(1e9, 10.0, 1.0),
        Some(u64::from(widest) * ENVELOPE_MARGIN)
    );
}

#[test]
fn a_moved_curve_takes_its_outline_here_times_what_moving_did() {
    let points = [
        Point::zero(),
        Point::from_xy(5.0, 10.0),
        Point::from_xy(10.0, 0.0),
    ];
    let quad = path(|builder| {
        builder.move_to(0.0, 0.0);
        builder.quad_to(5.0, 10.0, 10.0, 0.0);
    });
    let here = stroked(&points, &PEN.stroke().unwrap(), 1.0);
    // Extent 10: octave 5 from 2^-2, the third column.
    let factor = SHIFT[..=1]
        .iter()
        .flat_map(|row| &row[..=2])
        .copied()
        .max()
        .unwrap();
    let factor = u64::from(factor) * SHIFT_MARGIN;
    let moved = outline(&quad, PEN, Place::Moved { magnitude: 2000.0 }, u64::MAX);
    assert_eq!(moved, Ok(SUBPATH_VERBS + (here * factor).div_ceil(10)));
    // Never more than any curve of its size took there.
    assert_eq!(moving(10.0, 1e9), None);
    let huge = path(|builder| {
        builder.move_to(0.0, 0.0);
        builder.quad_to(5000.0, 10_000.0, 10_000.0, 0.0);
    });
    let bound = outline(&huge, PEN, Place::Moved { magnitude: 0.0 }, u64::MAX);
    assert_eq!(
        bound,
        Ok(SUBPATH_VERBS + envelope(10_000.0, 10_000.0, 1.0).unwrap())
    );
    assert_eq!(
        outline(&quad, PEN, Place::Moved { magnitude: 1e6 }, u64::MAX),
        Err(too_big())
    );
    assert_eq!(octave(f32::NAN, 0), 0);
    assert_eq!(octave(0.0, 0), 0);
    assert_eq!(octave(0.5, -4), 3);
    assert_eq!(octave(f32::INFINITY, 0), 1024);
}

/// Strokes counted a segment at a time cover the whole path's outline,
/// whatever its joins and caps: each segment's caps stand for its joins.
#[test]
fn counting_a_segment_at_a_time_covers_the_whole_outline() {
    let mut numbers = Numbers(7);
    let joins = [
        LineJoin::Miter,
        LineJoin::MiterClip,
        LineJoin::Round,
        LineJoin::Bevel,
    ];
    let caps = [LineCap::Butt, LineCap::Square, LineCap::Round];
    for case in 0..400 {
        let reach = numbers.octaves(-2.0, 9.0);
        let mut builder = PathBuilder::new();
        let mut at = numbers.point(Point::zero(), reach);
        builder.move_to(at.x, at.y);
        for _ in 0..1 + case % 7 {
            let kind = numbers.next();
            let to = numbers.point(at, reach);
            if kind < 0.3 {
                builder.line_to(to.x, to.y);
            } else if kind < 0.6 {
                let control = numbers.point(at, reach);
                builder.quad_to(control.x, control.y, to.x, to.y);
            } else if kind < 0.9 {
                let (first, second) = (numbers.point(at, reach), numbers.point(to, reach));
                builder.cubic_to(first.x, first.y, second.x, second.y, to.x, to.y);
            } else {
                builder.close();
                let start = numbers.point(at, reach);
                builder.move_to(start.x, start.y);
            }
            at = to;
        }
        if case % 3 == 0 {
            builder.close();
        }
        let Some(data) = builder.finish() else {
            continue;
        };
        let width = numbers.octaves(-6.0, 7.0);
        let res_scale = numbers.octaves(-3.0, 3.0);
        for join in joins {
            for cap in caps {
                let stroke = Stroke {
                    width,
                    line_join: join,
                    line_cap: cap,
                    ..Stroke::default()
                };
                let whole = data
                    .stroke(&stroke, res_scale)
                    .map_or(0, |outline| outline.len() as u64);
                let pen = Pen {
                    width,
                    round: join == LineJoin::Round || cap == LineCap::Round,
                };
                let counted = outline(&data, pen, Place::Exact { res_scale }, u64::MAX).unwrap();
                assert!(
                    counted >= whole,
                    "case {case}: {counted} < {whole} ({join:?}, {cap:?})"
                );
            }
        }
    }
}

/// The measured bounds hold for curves like those they were measured on.
#[test]
fn bounded_and_moved_curves_stay_within_the_measured_bounds() {
    let mut numbers = Numbers(11);
    for case in 0..1500 {
        let extent = numbers.octaves(-4.0, 10.0);
        let magnitude = numbers.octaves(0.0, 16.0);
        let center = Point::from_xy(
            numbers.within(-magnitude, magnitude),
            numbers.within(-magnitude, magnitude),
        );
        let cubic = case % 2 == 0;
        let points: Vec<Point> = (0..if cubic { 4 } else { 3 })
            .map(|_| numbers.point(Point::zero(), extent / 2.0))
            .collect();
        let width = numbers.octaves(-6.0, 6.0);
        let pen = Pen {
            width,
            round: case % 3 == 0,
        };
        let stroke = pen.stroke().unwrap();
        let placed: Vec<Point> = points
            .iter()
            .map(|point| Point::from_xy(point.x + center.x, point.y + center.y))
            .collect();
        let actual = stroked(&placed, &stroke, 1.0);
        let (_, reach) = measure(&placed);
        if let Some(bound) = envelope(measure(&placed).0, reach, width) {
            assert!(actual <= bound, "case {case}: {actual} > {bound}");
        }
        let shift = center.x.abs().max(center.y.abs());
        if let Ok(bound) = curve(&points, &stroke, Place::Moved { magnitude: shift }) {
            assert!(actual <= bound, "case {case}: moved {actual} > {bound}");
        }
    }
}
