//! The editable grid that decides which tap zone a touch or click lands in.
//!
//! NeeView fixes its five touch areas (`TouchAreaExtensions.GetTouchArea`):
//! the view is split into halves, and a centre rectangle takes precedence over
//! the quarters it overlaps. [`TapZoneGrid`] keeps that shape but lets the two
//! split lines and the centre rectangle move, and can mirror itself for a
//! right-to-left book. [`TapZoneGrid::neeview`] is NeeView's own grid.
//!
//! Bindings stay in the [`Keymap`](crate::Keymap), keyed by [`TapZone`]; the
//! grid only decides where each zone is.

use lt_core::book_setting::ReadOrder;

use crate::{gesture::TapZone, mouse::Point};

/// The centre zone's rectangle, as fractions of the view's width and height.
///
/// The left and right edges and the bottom edge are outside the rectangle and
/// the top edge is inside it, as NeeView's own comparisons treat them
/// (`0.33 < x && x < 0.66 && y < 0.75`). Both horizontal edges being outside
/// keeps the rectangle's meaning when the grid is mirrored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TapRect {
    /// The left edge.
    pub left: f64,
    /// The top edge.
    pub top: f64,
    /// The right edge.
    pub right: f64,
    /// The bottom edge.
    pub bottom: f64,
}

impl TapRect {
    fn contains(&self, x: f64, y: f64) -> bool {
        self.left < x && x < self.right && self.top <= y && y < self.bottom
    }
}

/// Why a grid is not valid.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum TapZoneGridError {
    /// A split line outside the view, or not a number.
    #[error("the {name} split must lie strictly between 0 and 1, not {value}")]
    Split {
        /// Which split.
        name: &'static str,
        /// What was asked for.
        value: f64,
    },
    /// A centre edge outside the view, or not a number.
    #[error("the centre zone's {name} edge must lie within 0 and 1, not {value}")]
    Edge {
        /// Which edge.
        name: &'static str,
        /// What was asked for.
        value: f64,
    },
    /// A centre zone with no area.
    #[error("the centre zone needs its left edge before its right and its top before its bottom")]
    Empty,
}

/// Where the tap zones are.
///
/// The view splits at `column` into left and right, and at `row` into upper
/// and lower. The centre rectangle, when there is one, takes precedence over
/// the quarters it overlaps. A point on a split line belongs to the right or
/// lower side, in screen coordinates whether or not the grid is mirrored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TapZoneGrid {
    column: f64,
    row: f64,
    center: Option<TapRect>,
    mirror_rtl: bool,
    flipped: bool,
}

impl TapZoneGrid {
    /// NeeView's grid: halves, with the centre zone over the middle third of
    /// the width and the upper three quarters of the height. It never
    /// mirrors, so a right-to-left book gets NeeView's areas unchanged.
    #[must_use]
    pub const fn neeview() -> Self {
        Self {
            column: 0.5,
            row: 0.5,
            center: Some(TapRect {
                left: 0.33,
                top: 0.0,
                right: 0.66,
                bottom: 0.75,
            }),
            mirror_rtl: false,
            flipped: false,
        }
    }

    /// A grid split at `column` and `row`, with an optional `center`
    /// rectangle. `mirror_rtl` makes [`Self::for_order`] mirror it for a
    /// right-to-left book.
    ///
    /// # Errors
    ///
    /// Refuses a split that is not strictly inside the view, a centre edge
    /// outside it, and a centre rectangle with no area. Nothing is rounded:
    /// the grid holds what was asked for or is not made.
    pub fn new(
        column: f64,
        row: f64,
        center: Option<TapRect>,
        mirror_rtl: bool,
    ) -> Result<Self, TapZoneGridError> {
        for (name, value) in [("column", column), ("row", row)] {
            if !(0.0 < value && value < 1.0) {
                return Err(TapZoneGridError::Split { name, value });
            }
        }
        if let Some(rect) = center {
            for (name, value) in [
                ("left", rect.left),
                ("top", rect.top),
                ("right", rect.right),
                ("bottom", rect.bottom),
            ] {
                if !(0.0..=1.0).contains(&value) {
                    return Err(TapZoneGridError::Edge { name, value });
                }
            }
            if !(rect.left < rect.right && rect.top < rect.bottom) {
                return Err(TapZoneGridError::Empty);
            }
        }
        Ok(Self {
            column,
            row,
            center,
            mirror_rtl,
            flipped: false,
        })
    }

    /// The vertical split line, as a fraction of the width.
    #[must_use]
    pub const fn column(&self) -> f64 {
        self.column
    }

    /// The horizontal split line, as a fraction of the height.
    #[must_use]
    pub const fn row(&self) -> f64 {
        self.row
    }

    /// The centre zone's rectangle, if the grid has one.
    #[must_use]
    pub const fn center(&self) -> Option<TapRect> {
        self.center
    }

    /// Whether [`Self::for_order`] mirrors the grid for a right-to-left book.
    #[must_use]
    pub const fn mirrors_rtl(&self) -> bool {
        self.mirror_rtl
    }

    /// Whether the grid is currently mirrored.
    #[must_use]
    pub const fn is_mirrored(&self) -> bool {
        self.flipped
    }

    /// The grid reflected about the vertical middle of the view. Zone names
    /// stay on their side of the screen: the zone on the left is still `L1` or
    /// `L2`, so the narrow column that was on the left is on the right and
    /// named for it. Mirroring twice gives the grid back.
    #[must_use]
    pub const fn mirrored(mut self) -> Self {
        self.flipped = !self.flipped;
        self
    }

    /// The grid to use for a book read in `order`: mirrored for a
    /// right-to-left book if the grid mirrors, as it is otherwise.
    #[must_use]
    pub fn for_order(self, order: ReadOrder) -> Self {
        if self.mirror_rtl && order == ReadOrder::RightToLeft && !self.flipped {
            self.mirrored()
        } else {
            self
        }
    }

    /// The split line and centre rectangle in screen coordinates. A mirrored
    /// grid has its edges reflected here, once, so the tie rules on the
    /// struct hold in screen coordinates and no sample is ever reflected.
    fn edges(&self) -> (f64, Option<TapRect>) {
        if self.flipped {
            (
                1.0 - self.column,
                self.center.map(|rect| TapRect {
                    left: 1.0 - rect.right,
                    right: 1.0 - rect.left,
                    ..rect
                }),
            )
        } else {
            (self.column, self.center)
        }
    }

    /// The zone a touch at `x` and `y`, as fractions of the view's width and
    /// height, lands in. The centre rectangle takes precedence over the
    /// quarter it overlaps.
    #[must_use]
    pub fn at(&self, x: f64, y: f64) -> TapZone {
        if self.edges().1.is_some_and(|center| center.contains(x, y)) {
            return TapZone::Center;
        }
        self.quadrant_at(x, y)
    }

    /// The quarter a touch at `x` and `y` lands in, ignoring the centre
    /// rectangle: where a tap goes when nothing is bound to the centre zone,
    /// as NeeView falls through to `GetTouchAreaLast`.
    #[must_use]
    pub fn quadrant_at(&self, x: f64, y: f64) -> TapZone {
        match (x < self.edges().0, y < self.row) {
            (true, true) => TapZone::L1,
            (true, false) => TapZone::L2,
            (false, true) => TapZone::R1,
            (false, false) => TapZone::R2,
        }
    }

    /// The zone a touch at `at` lands in, inside `area`, for a book read in
    /// `order`. `None` when `at` is outside the area.
    #[must_use]
    pub fn zone_in(&self, area: TapArea, at: Point, order: ReadOrder) -> Option<TapZone> {
        let (x, y) = area.fraction(at)?;
        Some(self.for_order(order).at(x, y))
    }
}

impl Default for TapZoneGrid {
    fn default() -> Self {
        Self::neeview()
    }
}

/// The part of the window a tap lands in, in logical pixels: the page area,
/// without the toolbar, the slider, the filmstrip or a docked panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TapArea {
    /// Distance of the left edge from the window's.
    pub left: f64,
    /// Distance of the top edge from the window's.
    pub top: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl TapArea {
    /// `at` as fractions of the area's width and height, edges included.
    /// `None` outside the area, and for an area with no size.
    #[must_use]
    pub fn fraction(&self, at: Point) -> Option<(f64, f64)> {
        if !(self.width > 0.0 && self.height > 0.0) {
            return None;
        }
        let x = (at.x - self.left) / self.width;
        let y = (at.y - self.top) / self.height;
        ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NeeView's `GetTouchArea`, spelled out independently of the grid.
    fn upstream(x: f64, y: f64) -> TapZone {
        if 0.33 < x && x < 0.66 && y < 0.75 {
            return TapZone::Center;
        }
        match (x < 0.5, y < 0.5) {
            (true, true) => TapZone::L1,
            (true, false) => TapZone::L2,
            (false, true) => TapZone::R1,
            (false, false) => TapZone::R2,
        }
    }

    fn rect(left: f64, top: f64, right: f64, bottom: f64) -> TapRect {
        TapRect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn the_neeview_grid_matches_upstream_everywhere_including_the_edges() {
        let grid = TapZoneGrid::neeview();
        assert_eq!(grid, TapZoneGrid::default());
        // A fine sweep, plus every edge and its neighbours.
        let mut samples: Vec<f64> = (0..=200).map(|step| f64::from(step) / 200.0).collect();
        for edge in [0.33, 0.5, 0.66, 0.75] {
            samples.extend([edge - 1e-9, edge, edge + 1e-9]);
        }
        for &x in &samples {
            for &y in &samples {
                assert_eq!(grid.at(x, y), upstream(x, y), "({x}, {y})");
                assert_eq!(TapZone::at(x, y), upstream(x, y), "({x}, {y})");
            }
        }
        // The edges NeeView's comparisons put outside the centre.
        assert_eq!(grid.at(0.33, 0.2), TapZone::L1);
        assert_eq!(grid.at(0.66, 0.2), TapZone::R1);
        assert_eq!(grid.at(0.5, 0.75), TapZone::R2);
        // And the one they put inside it.
        assert_eq!(grid.at(0.5, 0.0), TapZone::Center);
    }

    #[test]
    fn splits_and_the_centre_move_the_zones() {
        let grid = TapZoneGrid::new(0.25, 0.75, Some(rect(0.4, 0.2, 0.6, 0.5)), false).unwrap();
        assert_eq!(grid.at(0.1, 0.5), TapZone::L1);
        assert_eq!(grid.at(0.1, 0.8), TapZone::L2);
        assert_eq!(grid.at(0.3, 0.5), TapZone::R1, "past the column split");
        assert_eq!(grid.at(0.3, 0.8), TapZone::R2);
        // The split lines belong to the right and lower sides.
        assert_eq!(grid.at(0.25, 0.1), TapZone::R1);
        assert_eq!(grid.at(0.1, 0.75), TapZone::L2);
        // The centre wins over the quarter it overlaps; its edges do not.
        assert_eq!(grid.at(0.5, 0.3), TapZone::Center);
        assert_eq!(grid.at(0.5, 0.2), TapZone::Center, "the top edge is inside");
        assert_eq!(grid.at(0.5, 0.5), TapZone::R1, "the bottom edge is outside");
        assert_eq!(grid.at(0.4, 0.3), TapZone::R1);
        assert_eq!(grid.at(0.6, 0.3), TapZone::R1);
        assert_eq!(
            (grid.column(), grid.row(), grid.center()),
            (0.25, 0.75, Some(rect(0.4, 0.2, 0.6, 0.5)))
        );
        // No centre zone: the four quarters tile the view.
        let quarters = TapZoneGrid::new(0.5, 0.5, None, false).unwrap();
        assert_eq!(quarters.at(0.5, 0.2), TapZone::R1);
        assert_eq!(quarters.center(), None);
    }

    #[test]
    fn a_grid_is_validated_and_nothing_is_rounded() {
        let ok = Some(rect(0.1, 0.0, 0.9, 1.0));
        assert!(TapZoneGrid::new(0.5, 0.5, ok, false).is_ok());
        for (column, row, name) in [
            (0.0, 0.5, "column"),
            (1.0, 0.5, "column"),
            (-0.1, 0.5, "column"),
            (f64::NAN, 0.5, "column"),
            (0.5, 1.5, "row"),
            (0.5, f64::INFINITY, "row"),
        ] {
            let error = TapZoneGrid::new(column, row, ok, false).unwrap_err();
            assert!(
                matches!(error, TapZoneGridError::Split { name: found, .. } if found == name),
                "{error:?}"
            );
            assert!(error.to_string().contains(name));
        }
        for (center, name) in [
            (rect(-0.1, 0.0, 0.5, 0.5), "left"),
            (rect(0.1, 1.5, 0.5, 2.0), "top"),
            (rect(0.1, 0.0, 1.1, 0.5), "right"),
            (rect(0.1, 0.0, 0.5, f64::NAN), "bottom"),
        ] {
            let error = TapZoneGrid::new(0.5, 0.5, Some(center), false).unwrap_err();
            assert!(
                matches!(error, TapZoneGridError::Edge { name: found, .. } if found == name),
                "{error:?}"
            );
            assert!(error.to_string().contains(name));
        }
        for center in [
            rect(0.5, 0.0, 0.5, 0.5),
            rect(0.6, 0.0, 0.4, 0.5),
            rect(0.1, 0.5, 0.9, 0.5),
        ] {
            let error = TapZoneGrid::new(0.5, 0.5, Some(center), false).unwrap_err();
            assert_eq!(error, TapZoneGridError::Empty);
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn mirroring_reflects_the_geometry_and_keeps_the_names_on_their_sides() {
        let grid = TapZoneGrid::new(0.25, 0.5, Some(rect(0.5, 0.0, 0.75, 0.5)), true).unwrap();
        let mirrored = grid.mirrored();
        assert!(mirrored.is_mirrored() && !grid.is_mirrored());
        // The narrow left column becomes a narrow right column, still named
        // for the side of the screen it is on.
        for (x, y) in [(0.1, 0.1), (0.1, 0.9), (0.8, 0.1), (0.8, 0.9), (0.6, 0.1)] {
            assert_eq!(
                mirrored.at(1.0 - x, y),
                grid.at(x, y).mirrored(),
                "({x}, {y})"
            );
        }
        assert_eq!(grid.at(0.1, 0.1), TapZone::L1);
        assert_eq!(mirrored.at(0.9, 0.1), TapZone::R1);
        assert_eq!(grid.at(0.6, 0.1), TapZone::Center);
        assert_eq!(mirrored.at(0.4, 0.1), TapZone::Center);
        assert_eq!(mirrored.at(0.6, 0.1), TapZone::L1, "the centre moved away");
        // Mirroring twice is no mirroring.
        assert_eq!(grid.mirrored().mirrored(), grid);
        // The zone names swap sides and keep their rows.
        for (zone, partner) in [
            (TapZone::L1, TapZone::R1),
            (TapZone::L2, TapZone::R2),
            (TapZone::R1, TapZone::L1),
            (TapZone::R2, TapZone::L2),
            (TapZone::Center, TapZone::Center),
        ] {
            assert_eq!(zone.mirrored(), partner);
        }
    }

    #[test]
    fn a_mirrored_grid_keeps_the_tie_rules_in_screen_coordinates() {
        // Every value is exact in binary, so each edge is hit exactly.
        let grid = TapZoneGrid::new(0.25, 0.5, Some(rect(0.5, 0.0, 0.75, 0.5)), true)
            .unwrap()
            .mirrored();
        // The split moved from 0.25 to 0.75, and it still belongs to the
        // right side.
        assert_eq!(grid.at(0.75, 0.9), TapZone::R2);
        assert_eq!(grid.at(0.749, 0.9), TapZone::L2);
        assert_eq!(grid.at(0.25, 0.9), TapZone::L2);
        // The centre moved from (0.5, 0.75) to (0.25, 0.5): both side edges
        // are outside it, the top edge is inside and the bottom is outside.
        assert_eq!(grid.at(0.25, 0.1), TapZone::L1, "the left edge is outside");
        assert_eq!(grid.at(0.5, 0.1), TapZone::L1, "the right edge is outside");
        assert_eq!(grid.at(0.375, 0.1), TapZone::Center);
        assert_eq!(grid.at(0.375, 0.0), TapZone::Center, "the top is inside");
        assert_eq!(grid.at(0.375, 0.5), TapZone::L2, "the bottom is outside");
        // With the centre out of the way the same points fall to the quarters.
        assert_eq!(grid.quadrant_at(0.375, 0.1), TapZone::L1);
        assert_eq!(grid.quadrant_at(0.8, 0.1), TapZone::R1);
        assert_eq!(grid.quadrant_at(0.75, 0.5), TapZone::R2);
        // The unmirrored grid keeps the rules it documents.
        let plain = TapZoneGrid::new(0.25, 0.5, Some(rect(0.5, 0.0, 0.75, 0.5)), true).unwrap();
        assert_eq!(plain.at(0.25, 0.9), TapZone::R2);
        assert_eq!(plain.at(0.75, 0.1), TapZone::R1);
        assert_eq!(plain.at(0.5, 0.1), TapZone::R1);
        // Mirroring twice restores every answer.
        for x in [0.0, 0.25, 0.5, 0.625, 0.75, 1.0] {
            for y in [0.0, 0.25, 0.5, 1.0] {
                assert_eq!(grid.mirrored().at(x, y), plain.at(x, y), "({x}, {y})");
            }
        }
    }

    #[test]
    fn only_a_mirroring_grid_follows_a_right_to_left_book() {
        let editable = TapZoneGrid::new(0.25, 0.5, None, true).unwrap();
        assert_eq!(editable.for_order(ReadOrder::LeftToRight), editable);
        let rtl = editable.for_order(ReadOrder::RightToLeft);
        assert!(rtl.is_mirrored());
        assert_eq!(
            rtl.for_order(ReadOrder::RightToLeft),
            rtl,
            "already mirrored"
        );
        assert_eq!(rtl.at(0.9, 0.1), TapZone::R1);
        assert_eq!(rtl.at(0.6, 0.1), TapZone::L1);
        // NeeView's grid never mirrors, so parity holds in either order.
        let neeview = TapZoneGrid::neeview();
        assert!(!neeview.mirrors_rtl());
        assert_eq!(neeview.for_order(ReadOrder::RightToLeft), neeview);
        // The mirrored NeeView grid has its centre third moved a hundredth
        // to the right and is otherwise the same.
        let flipped = neeview.mirrored();
        assert_eq!(flipped.at(0.30, 0.2), TapZone::L1);
        assert_eq!(flipped.at(0.35, 0.2), TapZone::Center);
        assert_eq!(flipped.at(0.65, 0.2), TapZone::Center);
        assert_eq!(flipped.at(0.68, 0.2), TapZone::R1);
        assert_eq!(flipped.at(0.9, 0.9), TapZone::R2);
    }

    #[test]
    fn a_tap_is_placed_in_the_page_area_and_nowhere_else() {
        let area = TapArea {
            left: 0.0,
            top: 40.0,
            width: 400.0,
            height: 200.0,
        };
        let grid = TapZoneGrid::neeview();
        let ltr = ReadOrder::LeftToRight;
        let zone = |x, y| grid.zone_in(area, Point { x, y }, ltr);
        assert_eq!(zone(20.0, 60.0), Some(TapZone::L1));
        assert_eq!(zone(20.0, 200.0), Some(TapZone::L2));
        assert_eq!(zone(380.0, 60.0), Some(TapZone::R1));
        assert_eq!(zone(380.0, 200.0), Some(TapZone::R2));
        assert_eq!(zone(200.0, 100.0), Some(TapZone::Center));
        assert_eq!(zone(400.0, 240.0), Some(TapZone::R2), "the far corner");
        assert_eq!(zone(200.0, 39.0), None, "over the toolbar");
        assert_eq!(zone(200.0, 241.0), None, "under the page");
        assert_eq!(zone(401.0, 100.0), None, "over a docked panel");
        assert_eq!(zone(-1.0, 100.0), None);
        let empty = TapArea { width: 0.0, ..area };
        assert_eq!(grid.zone_in(empty, Point { x: 0.0, y: 100.0 }, ltr), None);
        let nan = TapArea {
            height: f64::NAN,
            ..area
        };
        assert_eq!(nan.fraction(Point { x: 1.0, y: 50.0 }), None);
        // A mirroring grid follows the book's order.
        let narrow = TapZoneGrid::new(0.25, 0.5, None, true).unwrap();
        let at = Point { x: 150.0, y: 60.0 };
        assert_eq!(narrow.zone_in(area, at, ltr), Some(TapZone::R1));
        assert_eq!(
            narrow.zone_in(area, at, ReadOrder::RightToLeft),
            Some(TapZone::L1)
        );
    }
}
