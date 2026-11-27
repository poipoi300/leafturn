//! Where the side panels dock. They stack from the window's right edge: the
//! page list, the history beside it, then the Effects panel, then File info. A
//! window too narrow for every open panel, as the 570 px minimum is for two of
//! them, slides a panel that would pass the left edge back to it, over its
//! neighbours, so each open panel stays on screen.

/// The panels' offsets from the window's right edge, and the width they
/// take from the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Dock {
    /// The history panel's offset from the right edge.
    pub history_right: f32,
    /// The Effects panel's offset from the right edge.
    pub effects_right: f32,
    /// The File info panel's offset from the right edge.
    pub file_info_right: f32,
    /// What the open panels take from the canvas, at most the window's
    /// width.
    pub taken: f32,
}

impl Dock {
    /// The docking of panels `page_list`, `history`, `effects` and `file_info`
    /// wide in a window `viewport` wide. A closed panel is 0 wide.
    pub(super) fn new(
        viewport: f32,
        page_list: f32,
        history: f32,
        effects: f32,
        file_info: f32,
    ) -> Self {
        let room = viewport.max(0.0);
        let slide = |right: f32, width: f32| right.min((room - width).max(0.0));
        Self {
            history_right: slide(page_list, history),
            effects_right: slide(page_list + history, effects),
            file_info_right: slide(page_list + history + effects, file_info),
            taken: (page_list + history + effects + file_info).min(room),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::{effects, file_info, history, page_list};

    /// The window's minimum width, `window_min_size` in `lt-app`.
    const MINIMUM: f32 = 570.0;

    #[test]
    fn panels_that_fit_sit_side_by_side() {
        let dock = Dock::new(
            1600.0,
            page_list::WIDTH,
            history::WIDTH,
            effects::WIDTH,
            file_info::WIDTH,
        );
        assert_eq!(
            dock,
            Dock {
                history_right: page_list::WIDTH,
                effects_right: page_list::WIDTH + history::WIDTH,
                file_info_right: page_list::WIDTH + history::WIDTH + effects::WIDTH,
                taken: page_list::WIDTH + history::WIDTH + effects::WIDTH + file_info::WIDTH,
            }
        );
        assert_eq!(
            Dock::new(900.0, 0.0, 0.0, effects::WIDTH, 0.0).effects_right,
            0.0
        );
    }

    #[test]
    fn every_open_panel_stays_on_screen_at_the_minimum_width() {
        let widths = [
            page_list::WIDTH,
            history::WIDTH,
            effects::WIDTH,
            file_info::WIDTH,
        ];
        for mask in 0..16_u8 {
            let [list, past, edits, info] = [0, 1, 2, 3].map(|bit| {
                if mask >> bit & 1 == 1 {
                    widths[bit]
                } else {
                    0.0
                }
            });
            for viewport in [MINIMUM, 600.0, 800.0, 1280.0, 1600.0] {
                let dock = Dock::new(viewport, list, past, edits, info);
                for (right, width, name) in [
                    (0.0, list, "page list"),
                    (dock.history_right, past, "history"),
                    (dock.effects_right, edits, "effects"),
                    (dock.file_info_right, info, "file info"),
                ] {
                    if width > 0.0 {
                        let left = viewport - right - width;
                        assert!(
                            left >= 0.0 && right >= 0.0,
                            "{name} at {viewport} with {mask:04b}: left {left}, right {right}"
                        );
                    }
                }
                assert!(
                    (0.0..=viewport).contains(&dock.taken),
                    "{viewport} with {mask:04b}: {}",
                    dock.taken
                );
            }
        }
    }

    #[test]
    fn the_effects_panel_covers_its_neighbours_when_nothing_else_fits() {
        let dock = Dock::new(
            MINIMUM,
            page_list::WIDTH,
            history::WIDTH,
            effects::WIDTH,
            file_info::WIDTH,
        );
        assert_eq!(dock.file_info_right, MINIMUM - file_info::WIDTH);
        assert_eq!(dock.effects_right, MINIMUM - effects::WIDTH);
        assert_eq!(dock.history_right, MINIMUM - history::WIDTH);
        assert_eq!(dock.taken, MINIMUM, "the canvas is never negative");
    }
}
