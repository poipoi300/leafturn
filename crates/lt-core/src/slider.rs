//! The page slider's configurable behaviour, as NeeView 46.3's `SliderConfig`
//! and `PageSlider` define it.

use crate::book_setting::ReadOrder;

/// Where the slider shows the page number, as `SliderIndexLayout` names it.
///
/// The variants and their order are upstream's, and `Right` is its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SliderIndexLayout {
    /// No page number.
    None,
    /// Before the track.
    Left,
    /// After the track.
    #[default]
    Right,
}

/// Which way the slider runs, as `SliderDirection` names it.
///
/// The variants and their order are upstream's, and `SyncBookReadDirection`
/// is its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SliderDirection {
    /// The first page is at the left end.
    LeftToRight,
    /// The first page is at the right end.
    RightToLeft,
    /// The first page is where the book starts reading.
    #[default]
    SyncBookReadDirection,
}

impl SliderDirection {
    /// Whether the first page is at the right end for a book read in
    /// `order`, as `PageSlider.UpdateIsSliderDirectionReversed` decides.
    #[must_use]
    pub const fn is_reversed(self, order: ReadOrder) -> bool {
        match self {
            Self::LeftToRight => false,
            Self::RightToLeft => true,
            Self::SyncBookReadDirection => matches!(order, ReadOrder::RightToLeft),
        }
    }
}

/// What the wheel does over the slider, as `SliderMouseWheelAction` names it.
///
/// The variants and their order are upstream's, and `MovePage` is its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SliderMouseWheelAction {
    /// Each notch turns a page: down for the next, up for the previous.
    #[default]
    MovePage,
    /// The wheel does what it does over the page.
    CommandDependent,
}

/// What a slider drag asks for under `Slider.IsSyncPageMode`, as
/// `PageSlider.GetFixedIndex` computes it. The pages are zero-based.
///
/// `requested` is the page the pointer is over and `current` the page the
/// slider stands on. `last` is the book's last page, and `view_pages` is how
/// many pages the frame on screen holds. `facing` says the book shows two
/// pages at once, and `single_last_page` that its last page stands alone.
/// Without the setting, or with a single page on screen, the request stands.
/// With it, the slider moves in whole spreads from `current`: a request less
/// than two pages away stays, and a longer one rounds toward `current` to an
/// even distance.
///
/// NeeView first aligns the request to the pairs when `Book.IsStaticWidePage`
/// is on. Leafturn does not model that setting, which upstream keeps off.
#[must_use]
pub fn follow_page_mode(
    requested: usize,
    current: usize,
    last: usize,
    view_pages: usize,
    facing: bool,
    single_last_page: bool,
    sync: bool,
) -> usize {
    let requested = requested.min(last);
    let current = current.min(last);
    // The first page, the end page that stands alone and an unchanged
    // request are always taken as they are.
    if !facing
        || !sync
        || requested == current
        || requested == 0
        || (requested == last && single_last_page)
    {
        return requested;
    }
    let (requested, last_page) = (to_signed(requested), to_signed(last));
    let mut base = to_signed(current);
    if view_pages < 2 {
        base = last_page.min(base + i64::from(requested > base));
    } else if (requested - base).abs() < 2 {
        return current;
    }
    let delta = requested - base;
    // The remainder keeps the sign of the dividend, as C#'s does.
    let whole = delta - delta % 2;
    usize::try_from((base + whole).clamp(0, last_page)).expect("clamped to the book")
}

/// A page number, which a book keeps far below `i64::MAX`.
fn to_signed(page: usize) -> i64 {
    i64::try_from(page).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_upstreams() {
        assert_eq!(SliderIndexLayout::default(), SliderIndexLayout::Right);
        assert_eq!(
            SliderDirection::default(),
            SliderDirection::SyncBookReadDirection
        );
        assert_eq!(
            SliderMouseWheelAction::default(),
            SliderMouseWheelAction::MovePage
        );
    }

    #[test]
    fn the_direction_follows_the_book_only_when_it_is_synced() {
        use ReadOrder::{LeftToRight, RightToLeft};
        let reversed = |direction: SliderDirection| {
            [LeftToRight, RightToLeft].map(|order| direction.is_reversed(order))
        };
        assert_eq!(reversed(SliderDirection::LeftToRight), [false, false]);
        assert_eq!(reversed(SliderDirection::RightToLeft), [true, true]);
        assert_eq!(
            reversed(SliderDirection::SyncBookReadDirection),
            [false, true]
        );
    }

    /// A ten-page book with a pair on screen at page 4, synced.
    fn synced(requested: usize) -> usize {
        follow_page_mode(requested, 4, 9, 2, true, false, true)
    }

    #[test]
    fn a_synced_slider_moves_in_whole_spreads_toward_the_request() {
        // Under two pages away, it stays on the spread.
        assert_eq!([3, 4, 5].map(synced), [4, 4, 4]);
        // Further, it takes the even part of the distance.
        assert_eq!([6, 7, 8, 9].map(synced), [6, 6, 8, 8]);
        assert_eq!([2, 1].map(synced), [2, 2]);
        // The first page is always reachable.
        assert_eq!(synced(0), 0);
    }

    #[test]
    fn a_lone_page_on_screen_first_steps_past_itself() {
        let lone = |requested| follow_page_mode(requested, 4, 9, 1, true, false, true);
        // Forward, the base moves one page on, so a request for the next
        // page lands on it and a distant one is measured from there.
        assert_eq!([5, 6, 7].map(lone), [5, 5, 7]);
        // Backward, the base stays and the distance is rounded toward it.
        assert_eq!([3, 2, 1].map(lone), [4, 2, 2]);
    }

    #[test]
    fn the_end_page_that_stands_alone_is_taken_as_it_is() {
        assert_eq!(follow_page_mode(9, 4, 9, 2, true, true, true), 9);
        assert_eq!(follow_page_mode(9, 4, 9, 2, true, false, true), 8);
    }

    #[test]
    fn nothing_changes_without_facing_pages_or_the_setting() {
        for requested in 0..10 {
            assert_eq!(
                follow_page_mode(requested, 4, 9, 2, false, false, true),
                requested
            );
            assert_eq!(
                follow_page_mode(requested, 4, 9, 2, true, false, false),
                requested
            );
        }
    }

    #[test]
    fn a_request_past_the_book_is_kept_in_it() {
        assert_eq!(follow_page_mode(40, 4, 9, 2, false, false, false), 9);
        assert!(follow_page_mode(40, 4, 9, 2, true, false, true) <= 9);
    }
}
