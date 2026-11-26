//! Native extensions for paged documents (RFC 0160).
//!
//! The component contract describes one size per source. A document's pages
//! differ, may be rendered at any scale, and carry an outline, so native
//! sessions add three optional calls, like `decode_samples`: per-page
//! geometry, a zoomed window of one page, and the outline. Components do not
//! see them; hosts treat `unsupported` as "this source has none".

use serde::{Deserialize, Serialize};

use crate::types::{Limit, ProviderError, Region};

/// The most outline entries one [`OutlinePage`] may carry.
pub const MAX_OUTLINE_PAGE: u32 = 1024;

/// The deepest outline level a provider reports; deeper entries are dropped.
pub const MAX_OUTLINE_DEPTH: u8 = 32;

/// The longest outline title in bytes of UTF-8; longer titles are cut.
pub const MAX_OUTLINE_TITLE_BYTES: usize = 1024;

/// How one page renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PageGeometry {
    /// Width in pixels of the whole page for `DecodeTarget::Full`, and the
    /// coordinate space of `DecodeTarget::Region`.
    pub width: u32,
    /// Height in pixels of the whole page for `DecodeTarget::Full`.
    pub height: u32,
    /// The longest edge in pixels the page renders at: the provider's DPI
    /// ceiling. Requests beyond it are clamped for `Scaled` and refused for
    /// [`PageView`].
    pub max_edge: u32,
}

impl PageGeometry {
    /// Whole-page dimensions with the longest edge at `edge`, the shorter
    /// edge in proportion and at least one pixel. Providers and hosts both
    /// use this rounding, so a window's coordinates mean the same to each.
    #[must_use]
    pub fn scaled(&self, edge: u32) -> (u32, u32) {
        let long = u128::from(self.width.max(self.height)).max(1);
        let edge = u128::from(edge.max(1));
        let fit = |side: u32| {
            let scaled = (u128::from(side) * edge * 2 + long) / (long * 2);
            u32::try_from(scaled.max(1)).unwrap_or(u32::MAX)
        };
        if self.width >= self.height {
            (u32::try_from(edge).unwrap_or(u32::MAX), fit(self.height))
        } else {
            (fit(self.width), u32::try_from(edge).unwrap_or(u32::MAX))
        }
    }

    /// The largest whole-page dimensions a request can produce.
    #[must_use]
    pub fn ceiling(&self) -> (u32, u32) {
        self.scaled(self.max_edge)
    }

    /// Checks what an untrusted executor reported.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] for an empty page, or a baseline
    /// larger than the ceiling.
    pub fn checked(self) -> Result<Self, ProviderError> {
        if self.width == 0 || self.height == 0 || self.max_edge == 0 {
            return Err(ProviderError::OutputRejected(format!(
                "page geometry {self:?} is empty"
            )));
        }
        let (width, height) = self.ceiling();
        if self.width > width || self.height > height {
            return Err(ProviderError::OutputRejected(format!(
                "page {}x{} exceeds its ceiling {width}x{height}",
                self.width, self.height
            )));
        }
        Ok(self)
    }
}

/// A window of one page at a chosen zoom: the page scaled so its longest
/// edge is `edge`, cropped to `window`. This is the call that keeps zoomed
/// pages crisp without rendering them whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PageView {
    /// Page index.
    pub index: u32,
    /// Longest page edge in pixels at this zoom, at most the page's
    /// [`PageGeometry::max_edge`].
    pub edge: u32,
    /// The rectangle to render, in the coordinates of the scaled page.
    pub window: Region,
}

/// One bookmark of a document outline, in reading order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineEntry {
    /// The label, UTF-8, at most [`MAX_OUTLINE_TITLE_BYTES`] bytes.
    pub title: String,
    /// Nesting level: 0 for a top-level bookmark, at most [`MAX_OUTLINE_DEPTH`].
    pub depth: u8,
    /// The page the bookmark opens, absent for one that points elsewhere
    /// (an external file, a URI, a missing destination). Providers never follow
    /// those targets.
    pub page: Option<u32>,
}

/// One page of the outline, flattened in document order: a bookmark precedes
/// its children, which precede its next sibling.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlinePage {
    /// Entries in order.
    pub entries: Vec<OutlineEntry>,
    /// Cursor for the next page, strictly greater than the cursor passed;
    /// absent at the end.
    pub next: Option<u64>,
}

impl OutlinePage {
    /// Checks a page an untrusted executor returned for
    /// `outline(cursor, limit)` on a document of `page_count` pages.
    ///
    /// # Errors
    ///
    /// [`ProviderError::LimitExceeded`] for more than `limit` entries and
    /// [`ProviderError::OutputRejected`] for a cursor that does not advance,
    /// a title or depth beyond the bounds, or a target page that does not exist.
    pub fn checked(self, cursor: u64, limit: u32, page_count: u32) -> Result<Self, ProviderError> {
        if self.entries.len() > limit.min(MAX_OUTLINE_PAGE) as usize {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        if self.entries.is_empty() && self.next.is_some() {
            return Err(ProviderError::OutputRejected(
                "an empty outline page named a next one".into(),
            ));
        }
        if self.next.is_some_and(|next| next <= cursor) {
            return Err(ProviderError::OutputRejected(format!(
                "outline cursor {cursor} did not advance"
            )));
        }
        for entry in &self.entries {
            if entry.title.len() > MAX_OUTLINE_TITLE_BYTES
                || entry.depth > MAX_OUTLINE_DEPTH
                || entry.page.is_some_and(|page| page >= page_count)
            {
                return Err(ProviderError::OutputRejected(format!(
                    "outline entry {:?} is out of bounds",
                    entry.title
                )));
            }
        }
        Ok(self)
    }
}

/// Cuts `title` to [`MAX_OUTLINE_TITLE_BYTES`] on a character boundary.
#[must_use]
pub fn clamp_title(mut title: String) -> String {
    if title.len() > MAX_OUTLINE_TITLE_BYTES {
        let mut end = MAX_OUTLINE_TITLE_BYTES;
        while !title.is_char_boundary(end) {
            end -= 1;
        }
        title.truncate(end);
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn geometry(width: u32, height: u32, max_edge: u32) -> PageGeometry {
        PageGeometry {
            width,
            height,
            max_edge,
        }
    }

    #[test]
    fn scaling_pins_the_longest_edge_and_keeps_both_at_least_one_pixel() {
        let page = geometry(600, 800, 4000);
        assert_eq!(page.scaled(1600), (1200, 1600));
        assert_eq!(page.scaled(1), (1, 1));
        assert_eq!(geometry(800, 600, 1).scaled(400), (400, 300));
        assert_eq!(geometry(1, 100_000, 1).scaled(10), (1, 10));
        assert_eq!(page.ceiling(), (3000, 4000));
        assert_eq!(geometry(7, 7, 9).scaled(u32::MAX), (u32::MAX, u32::MAX));
    }

    #[test]
    fn geometry_at_the_extremes_neither_overflows_nor_passes_the_check() {
        let extreme = geometry(u32::MAX, u32::MAX, u32::MAX);
        assert_eq!(extreme.ceiling(), (u32::MAX, u32::MAX));
        assert_eq!(extreme.scaled(u32::MAX), (u32::MAX, u32::MAX));
        assert!(extreme.checked().is_ok());
        assert!(geometry(u32::MAX, 1, 1).checked().is_err());
    }

    #[test]
    fn geometry_that_is_empty_or_beyond_its_ceiling_is_refused() {
        assert!(geometry(600, 800, 4000).checked().is_ok());
        assert!(geometry(0, 800, 4000).checked().is_err());
        assert!(geometry(600, 800, 0).checked().is_err());
        assert!(geometry(600, 800, 799).checked().is_err());
    }

    fn entry(title: &str, depth: u8, page: Option<u32>) -> OutlineEntry {
        OutlineEntry {
            title: title.into(),
            depth,
            page,
        }
    }

    #[test]
    fn outline_pages_are_bounded_in_size_cursor_text_depth_and_targets() {
        let page = |entries, next| OutlinePage { entries, next };
        let fine = || vec![entry("a", 0, Some(1)), entry("b", 1, None)];
        assert!(page(fine(), Some(9)).checked(2, 4, 2).is_ok());
        assert_eq!(
            page(fine(), None).checked(0, 1, 2),
            Err(ProviderError::LimitExceeded(Limit::Entries))
        );
        assert!(page(fine(), Some(2)).checked(2, 4, 2).is_err());
        assert!(
            page(Vec::new(), Some(9)).checked(2, 4, 2).is_err(),
            "an empty page that goes on would stall the walk"
        );
        assert!(page(Vec::new(), None).checked(2, 4, 2).is_ok());
        assert!(page(fine(), None).checked(0, 4, 1).is_err(), "page 1 of 1");
        let long = "é".repeat(MAX_OUTLINE_TITLE_BYTES);
        assert!(
            page(vec![entry(&long, 0, None)], None)
                .checked(0, 1, 1)
                .is_err()
        );
        let deep = vec![entry("d", MAX_OUTLINE_DEPTH + 1, None)];
        assert!(page(deep, None).checked(0, 1, 1).is_err());
    }

    #[test]
    fn long_titles_are_cut_on_a_character_boundary() {
        let title = "é".repeat(MAX_OUTLINE_TITLE_BYTES);
        let cut = clamp_title(title);
        assert_eq!(cut.len(), MAX_OUTLINE_TITLE_BYTES);
        assert!(cut.chars().all(|c| c == 'é'));
        let odd = format!("a{}", "é".repeat(MAX_OUTLINE_TITLE_BYTES));
        assert_eq!(clamp_title(odd).len(), MAX_OUTLINE_TITLE_BYTES - 1);
        assert_eq!(clamp_title("short".into()), "short");
    }
}
