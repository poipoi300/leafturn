//! Live occurrence handles and immutable traversal order.

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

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

/// A shareable, immutable traversal order over an occurrence table.
#[derive(Clone, Debug)]
pub struct PageOrder {
    revision: PageGeneration,
    generation: PageGeneration,
    slots: Arc<Vec<u32>>,
}

impl PageOrder {
    /// Publishes a new order over existing handles.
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
