//! Points, rectangles and 2-D affine maps in `f64`.
//!
//! Source coordinates are level-0 image pixels and device coordinates are
//! physical framebuffer pixels. Pixel `(i, j)` covers `[i, i + 1) × [j, j + 1)`
//! and its centre is `(i + 0.5, j + 0.5)` in both spaces.

/// A point or vector.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    /// Horizontal coordinate.
    pub x: f64,
    /// Vertical coordinate.
    pub y: f64,
}

impl Point {
    /// Creates a point.
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// A half-open axis-aligned rectangle `[min, max)`.
///
/// A rectangle whose `max` does not exceed `min` on either axis is empty.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// The inclusive top-left corner.
    pub min: Point,
    /// The exclusive bottom-right corner.
    pub max: Point,
}

impl Rect {
    /// Creates a rectangle from its corner coordinates.
    #[must_use]
    pub const fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self {
            min: Point::new(x0, y0),
            max: Point::new(x1, y1),
        }
    }

    /// Creates a rectangle at the origin.
    #[must_use]
    pub const fn from_size(width: f64, height: f64) -> Self {
        Self::new(0.0, 0.0, width, height)
    }

    /// The horizontal extent, negative or zero when empty.
    #[must_use]
    pub fn width(&self) -> f64 {
        self.max.x - self.min.x
    }

    /// The vertical extent, negative or zero when empty.
    #[must_use]
    pub fn height(&self) -> f64 {
        self.max.y - self.min.y
    }

    /// The centre point.
    #[must_use]
    pub fn center(&self) -> Point {
        Point::new(
            0.5 * (self.min.x + self.max.x),
            0.5 * (self.min.y + self.max.y),
        )
    }

    /// Whether the rectangle covers no area.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.max.x <= self.min.x || self.max.y <= self.min.y
    }

    /// The overlap of two rectangles, possibly empty.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        Self::new(
            self.min.x.max(other.min.x),
            self.min.y.max(other.min.y),
            self.max.x.min(other.max.x),
            self.max.y.min(other.max.y),
        )
    }

    /// Moves the rectangle by `(dx, dy)`.
    #[must_use]
    pub fn translate(&self, dx: f64, dy: f64) -> Self {
        Self::new(
            self.min.x + dx,
            self.min.y + dy,
            self.max.x + dx,
            self.max.y + dy,
        )
    }

    /// The smallest rectangle containing both.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        Self::new(
            self.min.x.min(other.min.x),
            self.min.y.min(other.min.y),
            self.max.x.max(other.max.x),
            self.max.y.max(other.max.y),
        )
    }

    /// Grows every edge outward by `amount`.
    #[must_use]
    pub fn inflate(&self, amount: f64) -> Self {
        Self::new(
            self.min.x - amount,
            self.min.y - amount,
            self.max.x + amount,
            self.max.y + amount,
        )
    }

    /// Rounds every edge to the nearest integer, ties away from zero.
    ///
    /// Two rectangles sharing an edge value round it identically, so snapped
    /// neighbours neither overlap nor leave a gap.
    #[must_use]
    pub fn round_edges(&self) -> Self {
        Self::new(
            self.min.x.round(),
            self.min.y.round(),
            self.max.x.round(),
            self.max.y.round(),
        )
    }
}

/// The affine map `p ↦ (a·x + c·y + e, b·x + d·y + f)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    /// `∂x'/∂x`.
    pub a: f64,
    /// `∂y'/∂x`.
    pub b: f64,
    /// `∂x'/∂y`.
    pub c: f64,
    /// `∂y'/∂y`.
    pub d: f64,
    /// Horizontal translation.
    pub e: f64,
    /// Vertical translation.
    pub f: f64,
}

impl Affine {
    /// The identity map.
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// A translation by `(tx, ty)`.
    #[must_use]
    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self {
            e: tx,
            f: ty,
            ..Self::IDENTITY
        }
    }

    /// A scale about the origin.
    #[must_use]
    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self {
            a: sx,
            d: sy,
            ..Self::IDENTITY
        }
    }

    /// A rotation about the origin; positive angles turn +x towards +y.
    #[must_use]
    pub fn rotate(radians: f64) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            e: 0.0,
            f: 0.0,
        }
    }

    /// The map that applies `self` first and `next` second.
    #[must_use]
    pub fn then(self, next: Self) -> Self {
        Self {
            a: next.a * self.a + next.c * self.b,
            b: next.b * self.a + next.d * self.b,
            c: next.a * self.c + next.c * self.d,
            d: next.b * self.c + next.d * self.d,
            e: next.a * self.e + next.c * self.f + next.e,
            f: next.b * self.e + next.d * self.f + next.f,
        }
    }

    /// Maps a point.
    #[must_use]
    pub fn apply(&self, p: Point) -> Point {
        Point::new(
            self.a * p.x + self.c * p.y + self.e,
            self.b * p.x + self.d * p.y + self.f,
        )
    }

    /// The inverse map, or `None` when the linear part is singular.
    #[must_use]
    pub fn invert(&self) -> Option<Self> {
        let det = self.a * self.d - self.b * self.c;
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let a = self.d / det;
        let b = -self.b / det;
        let c = -self.c / det;
        let d = self.a / det;
        Some(Self {
            a,
            b,
            c,
            d,
            e: -(a * self.e + c * self.f),
            f: -(b * self.e + d * self.f),
        })
    }

    /// Whether the map only translates.
    #[must_use]
    pub fn has_identity_linear_part(&self) -> bool {
        self.a == 1.0 && self.b == 0.0 && self.c == 0.0 && self.d == 1.0
    }

    /// The axis-aligned bounding box of a mapped rectangle.
    #[must_use]
    pub fn map_rect_bounds(&self, rect: &Rect) -> Rect {
        let corners = [
            self.apply(rect.min),
            self.apply(Point::new(rect.max.x, rect.min.y)),
            self.apply(Point::new(rect.min.x, rect.max.y)),
            self.apply(rect.max),
        ];
        corners.iter().skip(1).fold(
            Rect::new(corners[0].x, corners[0].y, corners[0].x, corners[0].y),
            |bounds, p| {
                Rect::new(
                    bounds.min.x.min(p.x),
                    bounds.min.y.min(p.y),
                    bounds.max.x.max(p.x),
                    bounds.max.y.max(p.y),
                )
            },
        )
    }

    /// The positive per-axis scale when the map neither rotates, shears nor
    /// mirrors, else `None`.
    #[must_use]
    pub fn positive_axis_scale(&self) -> Option<(f64, f64)> {
        (self.b == 0.0 && self.c == 0.0 && self.a > 0.0 && self.d > 0.0).then_some((self.a, self.d))
    }

    /// The area scale factor's square root: the mean linear magnification.
    #[must_use]
    pub fn mean_scale(&self) -> f64 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }
}

/// Converts a finite, non-negative value already clamped to `[0, max]` into
/// a `u32` by flooring.
///
/// # Panics
///
/// Panics when `value` is NaN, which signals a geometry bug upstream.
#[must_use]
pub fn floor_clamped(value: f64, max: u32) -> u32 {
    assert!(!value.is_nan(), "geometry produced NaN");
    let clamped = value.floor().clamp(0.0, f64::from(max));
    // The clamp bounds the value to [0, max] ⊂ u32, so the cast is exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let converted = clamped as u32;
    converted
}

/// Converts a finite value into a `u32` by ceiling, clamped to `[0, max]`.
///
/// # Panics
///
/// Panics when `value` is NaN, which signals a geometry bug upstream.
#[must_use]
pub fn ceil_clamped(value: f64, max: u32) -> u32 {
    assert!(!value.is_nan(), "geometry produced NaN");
    let clamped = value.ceil().clamp(0.0, f64::from(max));
    // The clamp bounds the value to [0, max] ⊂ u32, so the cast is exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let converted = clamped as u32;
    converted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
    }

    #[test]
    fn composition_applies_left_map_first() {
        let map = Affine::scale(2.0, 3.0).then(Affine::translate(10.0, -4.0));
        assert_eq!(map.apply(Point::new(1.0, 1.0)), Point::new(12.0, -1.0));
        let rotated = Affine::translate(1.0, 0.0).then(Affine::rotate(std::f64::consts::FRAC_PI_2));
        assert!(close(
            rotated.apply(Point::new(0.0, 0.0)),
            Point::new(0.0, 1.0)
        ));
    }

    #[test]
    fn inverse_round_trips_rotated_scaled_maps() {
        let map = Affine::scale(1.37, 0.81)
            .then(Affine::rotate(0.7))
            .then(Affine::translate(-123.5, 77.25));
        let inverse = map.invert().expect("non-singular");
        for p in [
            Point::new(0.0, 0.0),
            Point::new(5000.0, -12.5),
            Point::new(-3.3, 9.9),
        ] {
            assert!(close(inverse.apply(map.apply(p)), p));
            assert!(close(map.then(inverse).apply(p), p));
        }
    }

    #[test]
    fn singular_and_non_finite_maps_have_no_inverse() {
        assert_eq!(Affine::scale(0.0, 1.0).invert(), None);
        assert_eq!(Affine::scale(f64::INFINITY, 1.0).invert(), None);
    }

    #[test]
    fn rect_bounds_cover_every_rotated_corner() {
        let bounds =
            Affine::rotate(std::f64::consts::FRAC_PI_4).map_rect_bounds(&Rect::from_size(2.0, 2.0));
        let half_diagonal = std::f64::consts::SQRT_2;
        assert!((bounds.min.x + half_diagonal).abs() < 1e-12);
        assert!((bounds.max.x - half_diagonal).abs() < 1e-12);
        assert!(bounds.min.y.abs() < 1e-12);
        assert!((bounds.max.y - 2.0 * half_diagonal).abs() < 1e-12);
    }

    #[test]
    fn only_unrotated_unmirrored_maps_report_an_axis_scale() {
        assert_eq!(
            Affine::scale(2.0, 0.5)
                .then(Affine::translate(3.0, 4.0))
                .positive_axis_scale(),
            Some((2.0, 0.5))
        );
        assert!(Affine::translate(3.0, -2.0).has_identity_linear_part());
        assert!(!Affine::scale(-1.0, 1.0).has_identity_linear_part());
        assert_eq!(Affine::scale(-1.0, 1.0).positive_axis_scale(), None);
        assert_eq!(Affine::rotate(0.1).positive_axis_scale(), None);
        assert!(
            (Affine::rotate(0.3)
                .then(Affine::scale(2.0, 2.0))
                .mean_scale()
                - 2.0)
                .abs()
                < 1e-12
        );
    }

    #[test]
    fn rect_set_operations_follow_half_open_semantics() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        let b = Rect::new(10.0, 0.0, 20.0, 10.0);
        assert!(a.intersect(&b).is_empty());
        assert_eq!(
            a.intersect(&Rect::new(5.0, 5.0, 15.0, 15.0)),
            Rect::new(5.0, 5.0, 10.0, 10.0)
        );
        assert_eq!(a.inflate(1.0), Rect::new(-1.0, -1.0, 11.0, 11.0));
        assert_eq!(a.translate(2.0, -3.0), Rect::new(2.0, -3.0, 12.0, 7.0));
        assert_eq!(a.union(&b), Rect::new(0.0, 0.0, 20.0, 10.0));
        assert_eq!(a.center(), Point::new(5.0, 5.0));
        assert_eq!(
            Rect::new(0.4, 0.5, 1.5, 2.49).round_edges(),
            Rect::new(0.0, 1.0, 2.0, 2.0)
        );
    }

    #[test]
    fn clamped_conversions_floor_and_ceil_within_bounds() {
        assert_eq!(floor_clamped(3.9, 10), 3);
        assert_eq!(floor_clamped(-2.0, 10), 0);
        assert_eq!(floor_clamped(1e12, 10), 10);
        assert_eq!(ceil_clamped(3.1, 10), 4);
        assert_eq!(ceil_clamped(-0.5, 10), 0);
        assert_eq!(ceil_clamped(11.0, 10), 10);
    }

    #[test]
    #[should_panic(expected = "geometry produced NaN")]
    fn nan_geometry_fails_loudly() {
        let _ = floor_clamped(f64::NAN, 1);
    }
}
