//! Selection within an immutable book order.

use std::num::NonZeroUsize;

/// A one-page navigation command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// Move toward the beginning.
    Previous,
    /// Move toward the end.
    Next,
}

/// What a turn past either end of the book does.
///
/// The variants and their order are NeeView 46.3's `PageEndAction`, and `None`
/// is the default of `BookConfig.PageEndAction`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageEndAction {
    /// Stay on the page and say which end of the book it is.
    #[default]
    None,
    /// Open the neighbouring book.
    NextBook,
    /// Wrap to the other end of the book and say so.
    Loop,
    /// Wrap to the other end without a message.
    SeamlessLoop,
    /// Ask which of the other actions to take.
    Dialog,
}

/// A cursor anchored to the order of one open book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageCursor {
    index: usize,
    count: NonZeroUsize,
}

impl PageCursor {
    /// Selects the first page.
    pub const fn new(count: NonZeroUsize) -> Self {
        Self { index: 0, count }
    }

    /// The selected zero-based index.
    pub const fn index(self) -> usize {
        self.index
    }

    /// The number of pages in the order.
    pub const fn count(self) -> usize {
        self.count.get()
    }

    /// Moves one page, returning whether the selection changed.
    pub fn turn(&mut self, turn: Turn) -> bool {
        let index = match turn {
            Turn::Previous => self.index.saturating_sub(1),
            Turn::Next => (self.index + 1).min(self.count() - 1),
        };
        let changed = self.index != index;
        self.index = index;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_end_action_defaults_to_the_upstream_none() {
        assert_eq!(PageEndAction::default(), PageEndAction::None);
    }

    #[test]
    fn turns_stop_at_both_ends_of_the_book() {
        let mut cursor = PageCursor::new(2.try_into().unwrap());
        assert!(!cursor.turn(Turn::Previous));
        assert!(cursor.turn(Turn::Next));
        assert_eq!(cursor.index(), 1);
        assert!(!cursor.turn(Turn::Next));
        assert!(cursor.turn(Turn::Previous));
        assert_eq!(cursor.index(), 0);
    }

    #[test]
    fn advancing_from_the_largest_representable_book_stays_at_its_last_page() {
        let count = NonZeroUsize::MAX;
        let mut cursor = PageCursor {
            index: count.get() - 1,
            count,
        };
        assert!(!cursor.turn(Turn::Next));
        assert_eq!(cursor.index(), count.get() - 1);
    }
}
