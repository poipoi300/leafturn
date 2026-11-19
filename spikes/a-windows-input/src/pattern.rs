//! A pixel test pattern for judging crispness at each display scale.
//!
//! The checkerboard cell is four logical pixels, so it is a whole number of
//! device pixels at 100%, 125%, 150% and 200%. A renderer that keeps edges on
//! device pixels paints only pure black and white; blur shows up as grey.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::{Bounds, Hsla, IntoElement, Pixels, Styled, black, canvas, fill, point, px, size};
use serde_json::json;

use crate::events::EventLog;

/// Cell edge in logical pixels.
pub const CELL: f32 = 4.0;
/// Cells per row.
pub const COLUMNS: usize = 64;
/// Rows of cells.
pub const ROWS: usize = 32;

/// Whether the cell at (`row`, `column`) is black.
pub fn is_black(row: usize, column: usize) -> bool {
    (row + column).is_multiple_of(2)
}

/// The logical size of the whole pattern.
pub fn extent() -> (f32, f32) {
    (COLUMNS as f32 * CELL, ROWS as f32 * CELL)
}

/// The logical origin, size and scale an element was last painted at.
pub type BoundsAt = Rc<Cell<Option<(f32, f32, f32, f32, f32)>>>;

/// The logical origin and scale the pattern was last painted at.
pub type PaintedAt = Rc<Cell<Option<(f32, f32, f32)>>>;

/// The pattern as an element: white background, black cells. Each time its
/// origin or the window scale changes, an event records where it was painted,
/// so a screenshot can be cropped to it exactly.
pub fn test_pattern(name: &'static str, events: EventLog, painted: PaintedAt) -> impl IntoElement {
    let (width, height) = extent();
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, (), window, _| {
            let at = (
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                window.scale_factor(),
            );
            if painted.replace(Some(at)) != Some(at) {
                events.emit(
                    "pattern.painted",
                    json!({ "name": name, "x": at.0, "y": at.1, "w": width, "h": height, "scale": at.2 }),
                );
            }
            let ink: Hsla = black();
            for row in 0..ROWS {
                for column in 0..COLUMNS {
                    if !is_black(row, column) {
                        continue;
                    }
                    let origin = point(
                        bounds.origin.x + px(column as f32 * CELL),
                        bounds.origin.y + px(row as f32 * CELL),
                    );
                    window.paint_quad(fill(Bounds::new(origin, size(px(CELL), px(CELL))), ink));
                }
            }
        },
    )
    .w(px(width))
    .h(px(height))
    .bg(gpui_kit::white())
}

/// Log where an element is painted, whenever that changes, so a script can aim
/// the pointer at it.
pub fn log_bounds(
    events: EventLog,
    name: &'static str,
    last: BoundsAt,
) -> impl Fn(Bounds<Pixels>, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static {
    move |bounds, window, _| {
        let at = (
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            window.scale_factor(),
        );
        if last.replace(Some(at)) != Some(at) {
            events.emit(
                "element.bounds",
                json!({ "name": name, "x": at.0, "y": at.1, "w": at.2, "h": at.3, "scale": at.4 }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_alternate_like_a_checkerboard() {
        assert!(is_black(0, 0));
        assert!(!is_black(0, 1));
        assert!(!is_black(1, 0));
        assert!(is_black(1, 1));
    }

    #[test]
    fn the_extent_is_whole_cells() {
        assert_eq!(extent(), (256.0, 128.0));
    }

    #[test]
    fn a_cell_is_a_whole_number_of_device_pixels_at_every_tested_scale() {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let device = CELL * scale;
            assert_eq!(device.fract(), 0.0, "scale {scale}");
        }
    }
}
