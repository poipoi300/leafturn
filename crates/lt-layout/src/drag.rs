//! Tearing a dragged tab off into a window of its own.
//!
//! Kit's dock drags tabs between its own tab groups but has no drop target
//! outside its window, and a release outside the window is never delivered.
//! So a tab tears off while it is still being dragged: once the pointer has
//! gone [`TEAR_OFF_MARGIN`] past the window's edge, the panel leaves the dock
//! and a floating window opens under the pointer, as browsers do with tabs.

use crate::geometry::{Point, Rect, Size};

/// How far past a window's edge, in logical pixels, a dragged tab must go
/// to tear off. A drag that grazes the edge stays in the dock.
pub const TEAR_OFF_MARGIN: f32 = 16.0;

/// The size of the window a torn-off tab opens in.
pub const FLOATING_SIZE: Size = Size::new(420.0, 360.0);

/// How far below the new window's top edge the pointer lands, so it holds
/// the window by its title area.
const GRAB_DEPTH: f32 = 12.0;

/// Whether a tab dragged to `pointer`, in the coordinates of a window whose
/// content is `size`, has gone far enough out of it to tear off. A position
/// that is not a number never tears off.
pub fn tears_off(pointer: Point, size: Size) -> bool {
    pointer.x < -TEAR_OFF_MARGIN
        || pointer.y < -TEAR_OFF_MARGIN
        || pointer.x > size.width + TEAR_OFF_MARGIN
        || pointer.y > size.height + TEAR_OFF_MARGIN
}

/// The desktop bounds of the window for a tab torn off at `pointer`, in the
/// coordinates of a window whose top-left corner is `origin` on the desktop:
/// a `size` window centred under the pointer and held by its top edge.
pub fn torn_off_bounds(origin: Point, pointer: Point, size: Size) -> Rect {
    Rect::new(
        Point::new(
            origin.x + pointer.x - size.width / 2.0,
            origin.y + pointer.y - GRAB_DEPTH,
        ),
        size,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Size = Size::new(800.0, 600.0);

    #[test]
    fn a_drag_inside_or_near_the_window_stays_and_one_past_the_margin_tears_off() {
        for inside in [
            Point::new(10.0, 10.0),
            Point::new(-TEAR_OFF_MARGIN, 300.0),
            Point::new(800.0 + TEAR_OFF_MARGIN, 300.0),
            Point::new(400.0, -TEAR_OFF_MARGIN),
            Point::new(400.0, 600.0 + TEAR_OFF_MARGIN),
        ] {
            assert!(!tears_off(inside, WINDOW), "{inside:?}");
        }
        for outside in [
            Point::new(-TEAR_OFF_MARGIN - 1.0, 300.0),
            Point::new(801.0 + TEAR_OFF_MARGIN, 300.0),
            Point::new(400.0, -TEAR_OFF_MARGIN - 1.0),
            Point::new(400.0, 601.0 + TEAR_OFF_MARGIN),
        ] {
            assert!(tears_off(outside, WINDOW), "{outside:?}");
        }
        assert!(!tears_off(Point::new(f32::NAN, f32::NAN), WINDOW));
    }

    #[test]
    fn the_torn_off_window_opens_centred_under_the_pointer() {
        let bounds = torn_off_bounds(
            Point::new(100.0, 50.0),
            Point::new(900.0, 30.0),
            FLOATING_SIZE,
        );
        assert_eq!(bounds.origin, Point::new(790.0, 68.0));
        assert_eq!(bounds.size, FLOATING_SIZE);
        assert!(bounds.is_valid());
    }
}
