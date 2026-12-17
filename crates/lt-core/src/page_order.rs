//! Live occurrence handles and immutable traversal order.

use std::{
    borrow::Cow,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

/// Breaks a primary sort tie by provider entry ordinal, then raw name bytes.
/// Provider ordinals identify distinct occurrences within one source.
#[must_use]
pub fn compare_page_entries(
    primary: std::cmp::Ordering,
    left: (u32, &[u8]),
    right: (u32, &[u8]),
) -> std::cmp::Ordering {
    primary.then_with(|| left.cmp(&right))
}

/// Process-local generation shared by the slots in one immutable occurrence table.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PageGeneration(u32);

impl PageGeneration {
    /// Allocates a fresh generation for a page table.
    #[must_use]
    pub fn fresh() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        Self(
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .expect("page generations exhausted"),
        )
    }

    /// Creates the handle for a slot in this generation.
    #[must_use]
    pub const fn handle(self, slot: u32) -> PageHandle {
        PageHandle {
            slot,
            generation: self,
        }
    }

    /// Returns the slot if its generation belongs to this table.
    #[must_use]
    pub fn slot(self, handle: PageHandle) -> Option<usize> {
        (handle.generation == self).then_some(handle.slot as usize)
    }
}

/// Identifies an occurrence for the lifetime of one page table.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PageHandle {
    slot: u32,
    generation: PageGeneration,
}

impl PageHandle {
    /// A process-local key for UI state attached to this occurrence.
    #[must_use]
    pub const fn key(self) -> u64 {
        ((self.generation.0 as u64) << 32) | self.slot as u64
    }
}

/// A decode demand bound to the source table and the order that issued it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageRequest {
    handle: PageHandle,
    order: PageGeneration,
}

impl PageRequest {
    /// The occurrence to decode.
    #[must_use]
    pub const fn handle(self) -> PageHandle {
        self.handle
    }
}

/// One entry in a book's table of contents or document outline.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutlineItem {
    /// Display title of the bookmark or chapter.
    pub title: String,
    /// Zero-based nesting depth (`0` at the top level).
    pub depth: u8,
    /// Target page handle in the book's listing, or `None` when the entry is a
    /// section heading or points outside the book.
    pub page: Option<PageHandle>,
}

/// An immutable order with in-memory access to occurrence labels.
pub trait PageListing: Send + Sync {
    /// The order associated with the labels in this snapshot.
    fn order(&self) -> &PageOrder;

    /// The display label for an occurrence, without reading or decoding its contents.
    /// Every handle issued by the order has a label.
    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>>;

    /// Outline or bookmark entries for this book, parents before their children.
    fn outline(&self) -> &[OutlineItem] {
        &[]
    }
}

/// A shareable, immutable traversal order over an occurrence table.
#[derive(Clone, Debug)]
pub struct PageOrder {
    revision: PageGeneration,
    generation: PageGeneration,
    slots: Arc<Vec<u32>>,
}

impl PageOrder {
    /// Publishes a new order over existing handles.
    ///
    /// Callers must pass distinct slot indices in `slots`; [`Self::ordinal`]
    /// relies on slot uniqueness for its identity fast-path.
    #[must_use]
    pub fn new(generation: PageGeneration, slots: Vec<u32>) -> Self {
        Self {
            revision: PageGeneration::fresh(),
            generation,
            slots: Arc::new(slots),
        }
    }

    /// Number of occurrences in this order.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the order contains any occurrences.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Converts an ordinal in this revision to an asynchronous request.
    #[must_use]
    pub fn request(&self, index: usize) -> Option<PageRequest> {
        self.slots.get(index).map(|&slot| PageRequest {
            handle: self.generation.handle(slot),
            order: self.revision,
        })
    }

    /// The current ordinal of a handle, if it is visible in this order.
    #[must_use]
    pub fn ordinal(&self, handle: PageHandle) -> Option<usize> {
        let slot = self.generation.slot(handle)?;
        if self
            .slots
            .get(slot)
            .is_some_and(|&current| current as usize == slot)
        {
            return Some(slot);
        }
        self.slots
            .iter()
            .position(|&current| current as usize == slot)
    }

    /// Heap bytes reserved for the traversal slots, shared by all clones.
    #[must_use]
    pub fn resident_bytes(&self) -> usize {
        self.slots.capacity() * std::mem::size_of::<u32>()
    }

    /// Permutes existing slots and publishes a new traversal revision.
    pub fn reorder(&mut self, compare: impl FnMut(&u32, &u32) -> std::cmp::Ordering) {
        Arc::make_mut(&mut self.slots).sort_unstable_by(compare);
        self.revision = PageGeneration::fresh();
    }

    /// Whether this order issued the request.
    #[must_use]
    pub fn owns(&self, request: PageRequest) -> bool {
        self.revision == request.order
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        book_setting::{BookSetting, PageSortMode},
        natural::compare_entry_paths,
    };
    use std::cmp::Ordering::Equal;

    #[test]
    fn book_sort_is_total_and_keeps_the_current_occurrence() {
        let names = [
            "p10.png",
            "p２.png",
            "p2.png",
            "p02.png",
            "P2.png",
            "p2.png",
            "ch//p2.png",
            "ch/p2.png",
        ];
        let generation = PageGeneration::fresh();
        let entries: Vec<_> = (0..8).collect();
        let mut order = PageOrder::new(generation, entries.clone());
        let slots = |order: &PageOrder| {
            (0..order.len())
                .map(|index| order.request(index).unwrap().handle().slot)
                .collect::<Vec<_>>()
        };
        let anchor = order.request(5).unwrap();
        assert_eq!(BookSetting::default().sort_mode, PageSortMode::Entry);
        assert_eq!(slots(&order), entries);
        order.reorder(|&left, &right| {
            let a = names[left as usize];
            let b = names[right as usize];
            compare_page_entries(
                compare_entry_paths(a, b),
                (left, a.as_bytes()),
                (right, b.as_bytes()),
            )
        });
        assert_eq!(slots(&order), [3, 4, 2, 5, 1, 0, 6, 7]);
        assert_eq!(order.ordinal(anchor.handle()), Some(3));
        let sorted = order.request(3).unwrap();
        assert_eq!(sorted.handle(), anchor.handle());
        assert!(!order.owns(anchor));
        order.reorder(|a, b| a.cmp(b));
        assert_eq!(slots(&order), entries);
        assert_eq!(order.ordinal(anchor.handle()), Some(5));
        assert!(!order.owns(sorted));

        assert!(compare_page_entries(Equal, (0, b"z"), (1, b"a")).is_lt());
        assert!(compare_page_entries(Equal, (0, b"a"), (0, b"z")).is_lt());
    }

    #[test]
    fn reader_sort_cycle_skips_every_other_upstream_mode() {
        use PageSortMode::*;
        assert_eq!(Entry.toggle_reader_mode(), FileName);
        assert_eq!(FileName.toggle_reader_mode(), Entry);
        assert_eq!(FileName.reader_mode(), FileName);
        assert_eq!(FileNameDescending.reader_mode(), FileNameDescending);
        assert_eq!(FileNameDescending.toggle_reader_mode(), Entry);
        for disabled in [
            FileType,
            FileTypeDescending,
            TimeStamp,
            TimeStampDescending,
            Size,
            SizeDescending,
            EntryDescending,
            Random,
        ] {
            assert_eq!(disabled.reader_mode(), Entry);
            assert_eq!(disabled.toggle_reader_mode(), FileName);
        }
    }
}
