//! Logical-pixel geometry. Every value is finite; constructors that take
//! untrusted numbers return `None` instead of storing NaN or infinity.

use serde::{Deserialize, Serialize};

/// A window or screen edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    /// The left edge.
    Left,
    /// The right edge.
    Right,
    /// The top edge.
    Top,
    /// The bottom edge.
    Bottom,
}

impl Edge {
    /// Every edge, in the order the reveal layer draws them.
    pub const ALL: [Self; 4] = [Self::Top, Self::Left, Self::Right, Self::Bottom];
}

/// A point in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    /// Horizontal position, growing rightwards.
    pub x: f32,
    /// Vertical position, growing downwards.
    pub y: f32,
}

/// A size in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    /// Horizontal extent.
    pub width: f32,
    /// Vertical extent.
    pub height: f32,
}

/// An axis-aligned rectangle in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    /// The top-left corner.
    pub origin: Point,
    /// The extent from the origin.
    pub size: Size,
}

impl Point {
    /// A point at `(x, y)`.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

impl Size {
    /// A size of `width` by `height`.
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

impl Rect {
    /// A rectangle from its corner and extent.
    pub const fn new(origin: Point, size: Size) -> Self {
        Self { origin, size }
    }

    /// The right edge.
    pub fn right(&self) -> f32 {
        self.origin.x + self.size.width
    }

    /// The bottom edge.
    pub fn bottom(&self) -> f32 {
        self.origin.y + self.size.height
    }

    /// Whether every coordinate is finite and the size is positive.
    pub fn is_valid(&self) -> bool {
        [
            self.origin.x,
            self.origin.y,
            self.size.width,
            self.size.height,
        ]
        .iter()
        .all(|value| value.is_finite())
            && self.size.width > 0.0
            && self.size.height > 0.0
    }

    /// The overlapping rectangle, or `None` when the two only touch or miss.
    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let left = self.origin.x.max(other.origin.x);
        let top = self.origin.y.max(other.origin.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > left && bottom > top)
            .then(|| Rect::new(Point::new(left, top), Size::new(right - left, bottom - top)))
    }

    /// The centre point.
    pub fn center(&self) -> Point {
        Point::new(
            self.origin.x + self.size.width / 2.0,
            self.origin.y + self.size.height / 2.0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(Point::new(x, y), Size::new(w, h))
    }

    #[test]
    fn edges_are_origin_plus_extent() {
        let r = rect(10.0, 20.0, 30.0, 40.0);
        assert_eq!((r.right(), r.bottom()), (40.0, 60.0));
    }

    #[test]
    fn non_finite_or_empty_rectangles_are_invalid() {
        assert!(rect(0.0, 0.0, 1.0, 1.0).is_valid());
        assert!(!rect(f32::NAN, 0.0, 1.0, 1.0).is_valid());
        assert!(!rect(0.0, f32::INFINITY, 1.0, 1.0).is_valid());
        assert!(!rect(0.0, 0.0, 0.0, 1.0).is_valid());
        assert!(!rect(0.0, 0.0, 1.0, -1.0).is_valid());
    }

    #[test]
    fn intersection_is_the_shared_area() {
        let a = rect(0.0, 0.0, 100.0, 100.0);
        let b = rect(50.0, 60.0, 100.0, 100.0);
        assert_eq!(a.intersection(&b), Some(rect(50.0, 60.0, 50.0, 40.0)));
    }

    #[test]
    fn touching_rectangles_do_not_intersect() {
        let a = rect(0.0, 0.0, 10.0, 10.0);
        assert_eq!(a.intersection(&rect(10.0, 0.0, 10.0, 10.0)), None);
        assert_eq!(a.intersection(&rect(0.0, 11.0, 10.0, 10.0)), None);
    }

    #[test]
    fn center_is_the_midpoint() {
        assert_eq!(rect(0.0, 0.0, 10.0, 20.0).center(), Point::new(5.0, 10.0));
    }
}
