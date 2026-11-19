use std::ops::Range;

use crate::types::{Limit, ProviderError};

/// Slots in the triple buffer (PLAN §6.5).
pub const SLOTS: u32 = 3;

/// Rows start on this many bytes, so SIMD converters and uploads need no
/// edge handling.
const ROW_ALIGN: u64 = 64;

/// Slots start on page boundaries.
const SLOT_ALIGN: u64 = 4096;

/// The largest arena a host reserves: three 8K frames fit.
pub const MAX_ARENA_BYTES: u64 = 512 << 20;

/// Where the frames of one bound stream sit in the shared arena.
///
/// Slot `i` starts at `i * slot_bytes()`. A frame of `width` by `height`
/// pixels uses `row_stride()` bytes per row from the start of its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameLayout {
    slots: u32,
    max_width: u32,
    max_height: u32,
    row_stride: u32,
    slot_bytes: u64,
}

fn align_up(value: u64, align: u64) -> Option<u64> {
    value.checked_add(align - 1).map(|sum| sum / align * align)
}

impl FrameLayout {
    /// A layout for `slots` slots of up to `max_width` by `max_height` BGRA8.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] for an empty box or zero slots and
    /// [`Limit::OutputBytes`] when the arena would exceed [`MAX_ARENA_BYTES`].
    pub fn new(max_width: u32, max_height: u32, slots: u32) -> Result<Self, ProviderError> {
        if max_width == 0 || max_height == 0 || slots == 0 {
            return Err(ProviderError::OutputRejected(
                "a stream needs a non-empty frame box and at least one slot".into(),
            ));
        }
        let too_big = || ProviderError::LimitExceeded(Limit::OutputBytes);
        let row = align_up(u64::from(max_width) * 4, ROW_ALIGN).ok_or_else(too_big)?;
        let slot = row
            .checked_mul(u64::from(max_height))
            .and_then(|bytes| align_up(bytes, SLOT_ALIGN))
            .ok_or_else(too_big)?;
        let total = slot.checked_mul(u64::from(slots)).ok_or_else(too_big)?;
        if total > MAX_ARENA_BYTES {
            return Err(too_big());
        }
        Ok(Self {
            slots,
            max_width,
            max_height,
            row_stride: u32::try_from(row).map_err(|_| too_big())?,
            slot_bytes: slot,
        })
    }

    /// Slots in the arena.
    #[must_use]
    pub const fn slots(&self) -> u32 {
        self.slots
    }

    /// Widest frame.
    #[must_use]
    pub const fn max_width(&self) -> u32 {
        self.max_width
    }

    /// Tallest frame.
    #[must_use]
    pub const fn max_height(&self) -> u32 {
        self.max_height
    }

    /// Bytes between rows in every slot.
    #[must_use]
    pub const fn row_stride(&self) -> u32 {
        self.row_stride
    }

    /// Bytes between the starts of two slots.
    #[must_use]
    pub const fn slot_bytes(&self) -> u64 {
        self.slot_bytes
    }

    /// Bytes in the arena.
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.slot_bytes * self.slots as u64
    }

    /// The byte range of the whole of `slot`, or `None` past the last slot.
    #[must_use]
    pub fn slot_range(&self, slot: u32) -> Option<Range<usize>> {
        if slot >= self.slots {
            return None;
        }
        let start = u64::from(slot) * self.slot_bytes;
        Some(usize::try_from(start).ok()?..usize::try_from(start + self.slot_bytes).ok()?)
    }

    /// The bytes a delivered frame occupies, after checking that it lies in
    /// its slot, within the box, and on the layout's row stride.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] naming what is wrong.
    pub fn check_frame(
        &self,
        slot: u32,
        width: u32,
        height: u32,
    ) -> Result<Range<usize>, ProviderError> {
        let reject = |what: &str| ProviderError::OutputRejected(what.into());
        if width == 0 || height == 0 {
            return Err(reject("empty frame"));
        }
        if width > self.max_width || height > self.max_height {
            return Err(reject("frame exceeds the bound box"));
        }
        let slot_range = self
            .slot_range(slot)
            .ok_or_else(|| reject("slot out of range"))?;
        let used = u64::from(self.row_stride) * u64::from(height);
        let end = usize::try_from(used)
            .ok()
            .and_then(|used| slot_range.start.checked_add(used))
            .filter(|end| *end <= slot_range.end)
            .ok_or_else(|| reject("frame does not fit its slot"))?;
        Ok(slot_range.start..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_and_slots_are_aligned() {
        let layout = FrameLayout::new(1921, 1080, SLOTS).unwrap();
        assert_eq!(layout.row_stride() % 64, 0);
        assert!(layout.row_stride() >= 1921 * 4);
        assert_eq!(layout.slot_bytes() % 4096, 0);
        assert!(layout.slot_bytes() >= u64::from(layout.row_stride()) * 1080);
        assert_eq!(layout.total_bytes(), layout.slot_bytes() * 3);
        assert_eq!(layout.slots(), 3);
        assert_eq!((layout.max_width(), layout.max_height()), (1921, 1080));
    }

    #[test]
    fn empty_and_oversized_boxes_are_refused() {
        for (w, h, s) in [(0, 1, 3), (1, 0, 3), (1, 1, 0)] {
            assert!(matches!(
                FrameLayout::new(w, h, s),
                Err(ProviderError::OutputRejected(_))
            ));
        }
        assert_eq!(
            FrameLayout::new(16_384, 16_384, 3),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(
            FrameLayout::new(u32::MAX, u32::MAX, u32::MAX),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert!(FrameLayout::new(3840, 2160, 3).is_ok());
    }

    #[test]
    fn slot_ranges_tile_the_arena() {
        let layout = FrameLayout::new(64, 4, 3).unwrap();
        let ranges: Vec<_> = (0..3)
            .map(|slot| layout.slot_range(slot).unwrap())
            .collect();
        assert_eq!(ranges[0].start, 0);
        assert_eq!(ranges[0].end, ranges[1].start);
        assert_eq!(ranges[2].end as u64, layout.total_bytes());
        assert_eq!(layout.slot_range(3), None);
    }

    #[test]
    fn frames_must_fit_their_slot_and_box() {
        let layout = FrameLayout::new(64, 4, 3).unwrap();
        let range = layout.check_frame(1, 64, 4).unwrap();
        assert_eq!(range.start, layout.slot_range(1).unwrap().start);
        assert_eq!(range.len(), 64 * 4 * 4);
        assert!(layout.check_frame(0, 10, 2).is_ok());
        for (slot, w, h) in [(3, 1, 1), (0, 65, 1), (0, 1, 5), (0, 0, 1), (0, 1, 0)] {
            assert!(
                matches!(
                    layout.check_frame(slot, w, h),
                    Err(ProviderError::OutputRejected(_))
                ),
                "{slot} {w} {h}"
            );
        }
    }
}
