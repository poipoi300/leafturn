//! Continuous strip (webtoon) and horizontal panorama layout using block sums.
//!
//! Each page holds an extent along the strip's primary scroll axis (height for
//! vertical strips, width for horizontal panoramas). Unmeasured pages start at
//! a configurable estimated extent and update lazily as real image dimensions
//! arrive. Extents are grouped into fixed-size blocks (`BLOCK_SIZE = 64`), so
//! updating one page recomputes only its owning block in O(`BLOCK_SIZE`) without
//! floating-point drift, while total extent, page offset, offset-to-page lookup
//! and visible-range queries run in O(N / `BLOCK_SIZE` + `BLOCK_SIZE`).

use std::ops::Range;

use crate::{book_setting::ReadOrder, geom::Rect};

/// Number of pages per block-sum bucket.
pub const BLOCK_SIZE: usize = 64;

/// Default fallback extent along the primary axis for unmeasured pages.
pub const DEFAULT_ESTIMATED_EXTENT: f64 = 800.0;

/// Default inter-page gap along the primary axis.
pub const DEFAULT_GAP: f64 = 0.0;

/// Primary layout axis of a continuous strip, matching NeeView's `PageFrameOrientation`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StripOrientation {
    /// Pages flow side by side along the horizontal axis.
    #[default]
    Horizontal,
    /// Pages flow top to bottom along the vertical axis (webtoon).
    Vertical,
}

/// Directed layout axis combining [`StripOrientation`] and [`ReadOrder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StripAxis {
    /// Top-to-bottom vertical strip (webtoon).
    Vertical,
    /// Left-to-right horizontal panorama.
    HorizontalLtr,
    /// Right-to-left horizontal panorama (page 0 at the right edge).
    HorizontalRtl,
}

impl StripAxis {
    /// Resolves the directed axis from orientation and book reading order.
    #[must_use]
    pub const fn from_book(orientation: StripOrientation, order: ReadOrder) -> Self {
        match (orientation, order) {
            (StripOrientation::Vertical, _) => Self::Vertical,
            (StripOrientation::Horizontal, ReadOrder::LeftToRight) => Self::HorizontalLtr,
            (StripOrientation::Horizontal, ReadOrder::RightToLeft) => Self::HorizontalRtl,
        }
    }

    /// Whether the strip scrolls vertically.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Vertical)
    }

    /// Whether the strip advances from right to left.
    #[must_use]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::HorizontalRtl)
    }

    /// Primary-axis extent of `viewport`.
    #[must_use]
    pub fn main_extent(self, viewport: Rect) -> f64 {
        if self.is_vertical() {
            viewport.height().max(0.0)
        } else {
            viewport.width().max(0.0)
        }
    }

    /// Cross-axis extent of `viewport`.
    #[must_use]
    pub fn cross_extent(self, viewport: Rect) -> f64 {
        if self.is_vertical() {
            viewport.width().max(0.0)
        } else {
            viewport.height().max(0.0)
        }
    }
}

/// A scroll anchor naming one page and the logical offset within it.
///
/// Snapshot an anchor before a batch of extent updates (for example a viewport
/// resize or zoom change) and pass it to [`StripLayout::scroll_for_anchor`]
/// afterwards to keep the anchored page steady on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripAnchor {
    /// Zero-based page ordinal.
    pub page: usize,
    /// Distance from the start of `page` to the viewport's leading edge,
    /// expressed as a fraction of the page's extent (`0.0` at the leading edge,
    /// `1.0` at the trailing edge).
    pub fraction: f64,
}

/// Physical placement of one visible strip page inside the viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripPlacement {
    /// Zero-based page ordinal in the current book order.
    pub index: usize,
    /// Destination rectangle in viewport coordinates (unclipped to viewport).
    pub rect: Rect,
    /// Logical start offset along the strip's primary axis.
    pub logical_start: f64,
    /// Logical end offset along the strip's primary axis.
    pub logical_end: f64,
}

/// Computes `(main_extent, cross_extent)` for a page with oriented display
/// dimensions `page_size` fitted to the strip's cross-axis at `zoom`.
///
/// Returns `None` if any dimension, viewport extent or zoom is non-finite or
/// non-positive.
#[must_use]
pub fn scaled_page_extent(
    page_size: (f64, f64),
    viewport: Rect,
    axis: StripAxis,
    zoom: f64,
) -> Option<(f64, f64)> {
    let (pw, ph) = page_size;
    let vw = viewport.width();
    let vh = viewport.height();
    if !pw.is_finite()
        || !ph.is_finite()
        || !vw.is_finite()
        || !vh.is_finite()
        || !zoom.is_finite()
        || pw <= 0.0
        || ph <= 0.0
        || vw <= 0.0
        || vh <= 0.0
        || zoom <= 0.0
    {
        return None;
    }
    let (main, cross) = if axis.is_vertical() {
        let scale = (vw / pw) * zoom;
        (ph * scale, pw * scale)
    } else {
        let scale = (vh / ph) * zoom;
        (pw * scale, ph * scale)
    };
    (main.is_finite() && cross.is_finite() && main > 0.0 && cross > 0.0).then_some((main, cross))
}

/// Block-sum layout index for continuous strip and panorama reading.
#[derive(Clone, Debug, PartialEq)]
pub struct StripLayout {
    extents: Vec<f64>,
    measured: Vec<bool>,
    block_sums: Vec<f64>,
    gap: f64,
    estimated_extent: f64,
}

impl StripLayout {
    /// Builds a strip layout of `page_count` unmeasured pages.
    ///
    /// Invalid (non-finite or non-positive) `estimated_extent` falls back to
    /// [`DEFAULT_ESTIMATED_EXTENT`]; non-finite or negative `gap` falls back
    /// to `0.0`.
    #[must_use]
    pub fn new(page_count: usize, estimated_extent: f64, gap: f64) -> Self {
        let estimated_extent = sanitize_positive(estimated_extent, DEFAULT_ESTIMATED_EXTENT);
        let gap = sanitize_non_negative(gap);
        let extents = vec![estimated_extent; page_count];
        let measured = vec![false; page_count];
        let mut layout = Self {
            extents,
            measured,
            block_sums: Vec::new(),
            gap,
            estimated_extent,
        };
        layout.rebuild_blocks();
        layout
    }

    /// Number of pages in the strip.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.extents.len()
    }

    /// Whether the strip contains no pages.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.extents.is_empty()
    }

    /// Inter-page gap along the primary axis.
    #[must_use]
    pub const fn gap(&self) -> f64 {
        self.gap
    }

    /// Fallback extent assigned to unmeasured pages.
    #[must_use]
    pub const fn estimated_extent(&self) -> f64 {
        self.estimated_extent
    }

    /// Number of pages whose real extent has been recorded.
    #[must_use]
    pub fn measured_count(&self) -> usize {
        self.measured.iter().filter(|&&m| m).count()
    }

    /// Whether page `index` has received a measured extent.
    #[must_use]
    pub fn is_measured(&self, index: usize) -> bool {
        self.measured.get(index).copied().unwrap_or(false)
    }

    /// Current extent (measured or estimated) of page `index`.
    #[must_use]
    pub fn page_extent(&self, index: usize) -> Option<f64> {
        self.extents.get(index).copied()
    }

    /// Updates the inter-page gap. Non-finite or negative values clamp to `0.0`.
    pub fn set_gap(&mut self, gap: f64) {
        self.gap = sanitize_non_negative(gap);
    }

    /// Updates the fallback extent and applies it to every unmeasured page.
    /// Non-finite or non-positive values are ignored.
    pub fn set_estimated_extent(&mut self, extent: f64) {
        if !extent.is_finite() || extent <= 0.0 {
            return;
        }
        self.estimated_extent = extent;
        for (slot, &is_measured) in self.extents.iter_mut().zip(&self.measured) {
            if !is_measured {
                *slot = extent;
            }
        }
        self.rebuild_blocks();
    }

    /// Records the measured extent of page `index` in O(`BLOCK_SIZE`) time.
    ///
    /// Returns `Some(delta)` where `delta = new_extent - old_extent`, or `None`
    /// if `index` is out of bounds or `extent` is non-finite or non-positive.
    pub fn set_page_extent(&mut self, index: usize, extent: f64) -> Option<f64> {
        if index >= self.extents.len() || !extent.is_finite() || extent <= 0.0 {
            return None;
        }
        let old = self.extents[index];
        self.extents[index] = extent;
        self.measured[index] = true;
        self.recompute_block(index / BLOCK_SIZE);
        Some(extent - old)
    }

    /// Records page `index`'s measured extent while compensating `scroll_offset`
    /// so off-screen pages before the viewport never cause visible content to jump.
    ///
    /// Returns the adjusted, clamped scroll offset, or `None` if `index` is out
    /// of bounds or `extent` is invalid.
    pub fn set_page_extent_preserving_scroll(
        &mut self,
        index: usize,
        extent: f64,
        scroll_offset: f64,
        viewport_extent: f64,
    ) -> Option<f64> {
        let anchor = self.page_at_offset(scroll_offset).unwrap_or(0);
        let start = self.page_offset(anchor)?;
        let within = (scroll_offset - start).max(0.0);
        self.set_page_extent(index, extent)?;
        let new_start = self.page_offset(anchor)?;
        let within = if index == anchor {
            within
                .min((new_start + extent).next_down() - new_start)
                .max(0.0)
        } else {
            within
        };
        Some(self.clamp_scroll(new_start + within, viewport_extent))
    }

    /// Captures the scroll anchor at `scroll_offset`.
    #[must_use]
    pub fn anchor_at(&self, scroll_offset: f64) -> Option<StripAnchor> {
        if !scroll_offset.is_finite() || self.extents.is_empty() {
            return None;
        }
        let clamped = scroll_offset.clamp(0.0, self.total_extent());
        let page = self.page_at_offset(clamped)?;
        let (start, end) = self.page_span(page)?;
        let extent = (end - start).max(f64::EPSILON);
        let fraction = ((clamped - start) / extent).clamp(0.0, 1.0);
        Some(StripAnchor { page, fraction })
    }

    /// Restores a scroll offset from `anchor`, clamped to the current strip bounds.
    #[must_use]
    pub fn scroll_for_anchor(&self, anchor: StripAnchor, viewport_extent: f64) -> f64 {
        let Some((start, end)) = self.page_span(anchor.page) else {
            return 0.0;
        };
        let fraction = if anchor.fraction.is_finite() {
            anchor.fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let target = start + (end - start) * fraction;
        let edge = self.page_offset(anchor.page + 1).unwrap_or(end);
        self.clamp_scroll(target.min(edge.next_down().max(start)), viewport_extent)
    }

    /// Total extent of the strip, including inter-page gaps, in O(N / `BLOCK_SIZE`).
    #[must_use]
    pub fn total_extent(&self) -> f64 {
        if self.extents.is_empty() {
            return 0.0;
        }
        let pages: f64 = self.block_sums.iter().copied().sum();
        let gaps = count_to_f64(self.extents.len() - 1) * self.gap;
        let total = pages + gaps;
        if total.is_finite() && total >= 0.0 {
            total
        } else {
            f64::MAX
        }
    }

    /// Largest valid scroll offset for a viewport of `viewport_extent`.
    #[must_use]
    pub fn max_scroll(&self, viewport_extent: f64) -> f64 {
        let viewport = sanitize_non_negative(viewport_extent);
        (self.total_extent() - viewport).max(0.0)
    }

    /// Clamps `scroll_offset` into `0.0..=max_scroll(viewport_extent)`.
    #[must_use]
    pub fn clamp_scroll(&self, scroll_offset: f64, viewport_extent: f64) -> f64 {
        if !scroll_offset.is_finite() {
            return 0.0;
        }
        scroll_offset.clamp(0.0, self.max_scroll(viewport_extent))
    }

    /// Logical start offset of page `index`, in O(N / `BLOCK_SIZE` + `BLOCK_SIZE`).
    #[must_use]
    pub fn page_offset(&self, index: usize) -> Option<f64> {
        if index >= self.extents.len() {
            return None;
        }
        let block = index / BLOCK_SIZE;
        let block_start = block * BLOCK_SIZE;
        let prefix_blocks: f64 = self.block_sums[..block].iter().copied().sum();
        let in_block: f64 = self.extents[block_start..index].iter().copied().sum();
        let gaps = count_to_f64(index) * self.gap;
        Some(prefix_blocks + in_block + gaps)
    }

    /// Logical `[start, end)` span of page `index`.
    #[must_use]
    pub fn page_span(&self, index: usize) -> Option<(f64, f64)> {
        let start = self.page_offset(index)?;
        Some((start, start + self.extents[index]))
    }

    /// Finds the page containing logical `offset` (or the nearest endpoint if
    /// `offset` lies outside the strip), in O(N / `BLOCK_SIZE` + `BLOCK_SIZE`).
    ///
    /// Returns `None` if the strip is empty or `offset` is NaN.
    #[must_use]
    pub fn page_at_offset(&self, offset: f64) -> Option<usize> {
        let len = self.extents.len();
        if len == 0 || offset.is_nan() {
            return None;
        }
        if offset <= 0.0 {
            return Some(0);
        }
        let mut prefix_blocks = 0.0;
        for (block, &sum) in self.block_sums.iter().enumerate() {
            let first = block * BLOCK_SIZE;
            let end = (first + BLOCK_SIZE).min(len);
            let next_block = prefix_blocks + sum;
            if end == len || offset < next_block + count_to_f64(end) * self.gap {
                // Compare against the exact same sums as page_offset. Adding
                // gaps iteratively can put the same boundary on either side.
                let mut in_block = 0.0;
                for page in first..end {
                    if page > first
                        && offset < prefix_blocks + in_block + count_to_f64(page) * self.gap
                    {
                        return Some(page - 1);
                    }
                    in_block += self.extents[page];
                }
                return Some(end - 1);
            }
            prefix_blocks = next_block;
        }
        Some(len - 1)
    }

    /// Half-open range of pages intersecting
    /// `[scroll_offset - overscan, scroll_offset + viewport_extent + overscan]`.
    ///
    /// Returns an empty range if the strip is empty or inputs are non-finite or
    /// `viewport_extent <= 0.0`.
    #[must_use]
    pub fn visible_range(
        &self,
        scroll_offset: f64,
        viewport_extent: f64,
        overscan: f64,
    ) -> Range<usize> {
        let len = self.extents.len();
        if len == 0
            || !scroll_offset.is_finite()
            || !viewport_extent.is_finite()
            || viewport_extent <= 0.0
        {
            return 0..0;
        }
        let margin = sanitize_non_negative(overscan);
        let min_coord = (scroll_offset - margin).max(0.0);
        let max_coord = scroll_offset + viewport_extent + margin;
        if max_coord <= 0.0 || min_coord >= self.total_extent() {
            return 0..0;
        }
        let mut start = self.page_at_offset(min_coord).unwrap_or(0);
        // If `min_coord` falls strictly inside the trailing gap after `start`,
        // `start` itself is not visible.
        if let Some((_, page_end)) = self.page_span(start)
            && page_end <= min_coord
        {
            start += 1;
        }
        let mut last = self.page_at_offset(max_coord).unwrap_or(len - 1);
        // If `max_coord` sits at or before `last`'s start edge, exclude `last`.
        if let Some((page_start, _)) = self.page_span(last)
            && page_start >= max_coord
        {
            if last == 0 {
                return 0..0;
            }
            last -= 1;
        }
        let end = (last + 1).min(len);
        if start >= end { 0..0 } else { start..end }
    }

    /// Computes physical placements for every page intersecting `viewport` plus
    /// `overscan` along `axis`.
    ///
    /// `cross_extent` supplies each page's extent perpendicular to the scroll
    /// axis (width for vertical strips, height for horizontal panoramas),
    /// centred inside `viewport`.
    #[must_use]
    pub fn visible_pages(
        &self,
        axis: StripAxis,
        viewport: Rect,
        scroll_offset: f64,
        overscan: f64,
        cross_extent: impl FnMut(usize) -> f64,
    ) -> Vec<StripPlacement> {
        let scroll = self.clamp_scroll(scroll_offset, axis.main_extent(viewport));
        let range = self.visible_range(scroll, axis.main_extent(viewport), overscan);
        self.placements(axis, viewport, scroll, range, cross_extent)
    }

    /// Places a bounded subset of the visible range supplied by the reader.
    #[must_use]
    pub fn placements(
        &self,
        axis: StripAxis,
        viewport: Rect,
        scroll: f64,
        mut range: Range<usize>,
        mut cross_extent: impl FnMut(usize) -> f64,
    ) -> Vec<StripPlacement> {
        let viewport_main = axis.main_extent(viewport);
        if viewport_main <= 0.0 || !viewport.width().is_finite() || !viewport.height().is_finite() {
            return Vec::new();
        }
        range.end = range.end.min(self.page_count());
        if range.is_empty() {
            return Vec::new();
        }
        let total = self.total_extent();
        let center_pad = if total < viewport_main {
            0.5 * (viewport_main - total)
        } else {
            0.0
        };
        let mut logical = self.page_offset(range.start).unwrap_or(0.0);
        let mut placements = Vec::with_capacity(range.len());
        let vp_w = viewport.width();
        let vp_h = viewport.height();
        for index in range {
            let extent = self.extents[index];
            let logical_start = logical;
            let logical_end = logical + extent;
            let cross = sanitize_positive(cross_extent(index), axis.cross_extent(viewport));
            let rel = center_pad + (logical_start - scroll);
            let rect = match axis {
                StripAxis::Vertical => {
                    let x0 = viewport.min.x + 0.5 * (vp_w - cross);
                    let y0 = viewport.min.y + rel;
                    Rect::new(x0, y0, x0 + cross, y0 + extent)
                }
                StripAxis::HorizontalLtr => {
                    let x0 = viewport.min.x + rel;
                    let y0 = viewport.min.y + 0.5 * (vp_h - cross);
                    Rect::new(x0, y0, x0 + extent, y0 + cross)
                }
                StripAxis::HorizontalRtl => {
                    let x1 = viewport.max.x - rel;
                    let y0 = viewport.min.y + 0.5 * (vp_h - cross);
                    Rect::new(x1 - extent, y0, x1, y0 + cross)
                }
            };
            placements.push(StripPlacement {
                index,
                rect,
                logical_start,
                logical_end,
            });
            logical = logical_end + self.gap;
        }
        placements
    }

    fn rebuild_blocks(&mut self) {
        let count = self.extents.len().div_ceil(BLOCK_SIZE);
        self.block_sums.clear();
        self.block_sums.reserve(count);
        for chunk in self.extents.chunks(BLOCK_SIZE) {
            self.block_sums.push(chunk.iter().copied().sum());
        }
    }

    fn recompute_block(&mut self, block: usize) {
        let start = block * BLOCK_SIZE;
        let end = (start + BLOCK_SIZE).min(self.extents.len());
        self.block_sums[block] = self.extents[start..end].iter().copied().sum();
    }
}

fn sanitize_positive(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

fn sanitize_non_negative(value: f64) -> f64 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

#[allow(clippy::cast_precision_loss)]
const fn count_to_f64(count: usize) -> f64 {
    count as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) {
        assert!(
            (a - b).abs() < 1e-6,
            "expected {a} ≈ {b} (diff = {})",
            (a - b).abs()
        );
    }

    #[test]
    fn block_sums_handle_ten_thousand_pages_and_lazy_updates_accurately() {
        let n = 10_500;
        let mut layout = StripLayout::new(n, 600.0, 12.0);
        assert_eq!(layout.page_count(), n);
        assert_eq!(layout.measured_count(), 0);
        approx(layout.total_extent(), 10_500.0 * 600.0 + 10_499.0 * 12.0);

        // Update pages across block boundaries (0, 63, 64, 65, 5000, 10_499).
        let updates = [
            (0, 1200.0),
            (63, 950.0),
            (64, 1500.0),
            (65, 320.0),
            (5_000, 2_400.0),
            (10_499, 800.0),
        ];
        let mut expected_total = 10_500.0 * 600.0 + 10_499.0 * 12.0;
        for (idx, extent) in updates {
            let delta = layout.set_page_extent(idx, extent).unwrap();
            approx(delta, extent - 600.0);
            expected_total += delta;
            assert!(layout.is_measured(idx));
            approx(layout.page_extent(idx).unwrap(), extent);
        }
        assert_eq!(layout.measured_count(), updates.len());
        approx(layout.total_extent(), expected_total);

        // Verify page_offset matches brute-force prefix sum at block boundaries and tail.
        let mut running = 0.0;
        for i in 0..n {
            if i < 135 || (4_995..=5_005).contains(&i) || i > 10_490 {
                approx(layout.page_offset(i).unwrap(), running);
                assert_eq!(layout.page_at_offset(running + 1.0), Some(i));
            }
            running += layout.page_extent(i).unwrap() + 12.0;
        }
        assert_eq!(layout.page_offset(n), None);
    }

    #[test]
    fn fractional_page_starts_round_trip_across_blocks() {
        let mut layout = StripLayout::new(200, 51.17, 0.13);
        layout.set_page_extent(5, 19.4).unwrap();
        layout.set_page_extent(71, 31.25).unwrap();
        for index in 0..200 {
            assert_eq!(
                layout.page_at_offset(layout.page_offset(index).unwrap()),
                Some(index),
                "page {index}",
            );
        }
    }

    #[test]
    fn lazy_extent_updates_above_viewport_preserve_scroll_anchor_without_jump() {
        let mut layout = StripLayout::new(200, 800.0, 10.0);
        let viewport = 1000.0;
        // User scrolled to page 100 (+ 125 px into page 100).
        let page100_start = layout.page_offset(100).unwrap();
        let mut scroll = page100_start + 125.0;

        // Off-screen page 10 resolves much taller (2000 px instead of 800 px):
        // scroll must shift by +1200 so page 100 stays at the exact same screen Y.
        scroll = layout
            .set_page_extent_preserving_scroll(10, 2000.0, scroll, viewport)
            .unwrap();
        let new_page100_start = layout.page_offset(100).unwrap();
        approx(scroll - new_page100_start, 125.0);

        // Off-screen page 150 (below viewport) resolves shorter (300 px):
        // scroll must NOT move.
        let before = scroll;
        scroll = layout
            .set_page_extent_preserving_scroll(150, 300.0, scroll, viewport)
            .unwrap();
        approx(scroll, before);

        // Page 100 itself (straddling viewport top) resolves taller: its start edge
        // didn't move, so scroll stays stable.
        let before = scroll;
        scroll = layout
            .set_page_extent_preserving_scroll(100, 1600.0, scroll, viewport)
            .unwrap();
        approx(scroll, before);
        approx(layout.page_offset(100).unwrap(), new_page100_start);
    }

    #[test]
    fn anchor_snapshot_survives_batch_resize_and_estimated_extent_changes() {
        let mut layout = StripLayout::new(300, 800.0, 8.0);
        layout.set_page_extent(120, 1200.0).unwrap();
        let start120 = layout.page_offset(120).unwrap();
        let scroll = start120 + 600.0; // midpoint of page 120
        let anchor = layout.anchor_at(scroll).unwrap();
        assert_eq!(anchor.page, 120);
        approx(anchor.fraction, 0.5);

        // Simulate viewport resize doubling unmeasured estimates and measured page 120.
        layout.set_estimated_extent(1600.0);
        layout.set_page_extent(120, 2400.0).unwrap();
        let restored = layout.scroll_for_anchor(anchor, 900.0);
        let new_start120 = layout.page_offset(120).unwrap();
        approx(restored - new_start120, 1200.0);
    }

    #[test]
    fn visible_range_and_placements_support_vertical_ltr_and_rtl() {
        let mut layout = StripLayout::new(5, 200.0, 20.0);
        layout.set_page_extent(1, 300.0).unwrap();
        // Spans:
        // 0: [0, 200]
        // 1: [220, 520]
        // 2: [540, 740]
        // 3: [760, 960]
        // 4: [980, 1180]
        assert_eq!(layout.visible_range(0.0, 250.0, 0.0), 0..2);
        // Starting strictly in the gap between page 0 and page 1 excludes page 0.
        assert_eq!(layout.visible_range(205.0, 100.0, 0.0), 1..2);
        // Overscan reaches neighbours.
        assert_eq!(layout.visible_range(540.0, 200.0, 50.0), 1..4);

        let viewport = Rect::new(10.0, 40.0, 410.0, 340.0); // 400 x 300
        // Vertical placement at scroll 220 (top of page 1 flush with viewport top).
        let vertical = layout.visible_pages(StripAxis::Vertical, viewport, 220.0, 0.0, |_| 300.0);
        assert_eq!(vertical.len(), 1);
        assert_eq!(vertical[0].index, 1);
        assert_eq!(vertical[0].rect, Rect::new(60.0, 40.0, 360.0, 340.0));

        // Horizontal LTR at scroll 0: page 0 starts at viewport.min.x (10.0).
        let ltr = layout.visible_pages(StripAxis::HorizontalLtr, viewport, 0.0, 0.0, |_| 200.0);
        assert_eq!(ltr.len(), 2);
        assert_eq!(ltr[0].index, 0);
        assert_eq!(ltr[0].rect, Rect::new(10.0, 90.0, 210.0, 290.0));
        assert_eq!(ltr[1].index, 1);
        assert_eq!(ltr[1].rect, Rect::new(230.0, 90.0, 530.0, 290.0));

        // Horizontal RTL at scroll 0: page 0 sits flush at viewport.max.x (410.0),
        // page 1 lies to its LEFT.
        let rtl = layout.visible_pages(StripAxis::HorizontalRtl, viewport, 0.0, 0.0, |_| 200.0);
        assert_eq!(rtl.len(), 2);
        assert_eq!(rtl[0].index, 0);
        assert_eq!(rtl[0].rect, Rect::new(210.0, 90.0, 410.0, 290.0));
        assert_eq!(rtl[1].index, 1);
        assert_eq!(rtl[1].rect, Rect::new(-110.0, 90.0, 190.0, 290.0));
    }

    #[test]
    fn short_strip_centers_inside_larger_viewport() {
        let layout = StripLayout::new(1, 200.0, 0.0);
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let placed = layout.visible_pages(StripAxis::Vertical, viewport, 0.0, 0.0, |_| 400.0);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].rect, Rect::new(200.0, 200.0, 600.0, 400.0));
    }

    #[test]
    fn guards_reject_zero_negative_nan_and_overflow_inputs() {
        let mut empty = StripLayout::new(0, f64::NAN, -10.0);
        assert!(empty.is_empty());
        approx(empty.estimated_extent(), DEFAULT_ESTIMATED_EXTENT);
        approx(empty.gap(), 0.0);
        approx(empty.total_extent(), 0.0);
        approx(empty.max_scroll(800.0), 0.0);
        assert_eq!(empty.page_at_offset(0.0), None);
        assert_eq!(empty.anchor_at(0.0), None);
        assert_eq!(empty.visible_range(0.0, 800.0, 0.0), 0..0);
        assert_eq!(empty.set_page_extent(0, 100.0), None);

        let mut layout = StripLayout::new(3, 500.0, 10.0);
        for bad in [0.0, -5.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(layout.set_page_extent(1, bad), None);
            assert!(!layout.is_measured(1));
        }
        assert_eq!(layout.page_at_offset(f64::NAN), None);
        assert_eq!(layout.page_at_offset(-100.0), Some(0));
        assert_eq!(layout.page_at_offset(1e12), Some(2));
        assert_eq!(layout.visible_range(f64::NAN, 500.0, 0.0), 0..0);
        assert_eq!(layout.visible_range(0.0, 0.0, 0.0), 0..0);
        assert_eq!(layout.visible_range(0.0, -10.0, 0.0), 0..0);
        approx(layout.clamp_scroll(f64::NAN, 500.0), 0.0);
        approx(layout.clamp_scroll(-50.0, 500.0), 0.0);
        layout.set_gap(-5.0);
        approx(layout.gap(), 0.0);
        layout.set_estimated_extent(0.0);
        approx(layout.estimated_extent(), 500.0);

        // Overflow guard on huge extents.
        let mut huge = StripLayout::new(2, f64::MAX * 0.75, 0.0);
        assert_eq!(huge.total_extent(), f64::MAX);
        assert!(huge.set_page_extent(0, f64::MAX * 0.75).is_some());
        assert!(huge.total_extent().is_finite());

        // Axis & scaled_page_extent helpers.
        let vp = Rect::from_size(800.0, 600.0);
        assert_eq!(
            StripAxis::from_book(StripOrientation::Vertical, ReadOrder::RightToLeft),
            StripAxis::Vertical
        );
        assert_eq!(
            StripAxis::from_book(StripOrientation::Horizontal, ReadOrder::RightToLeft),
            StripAxis::HorizontalRtl
        );
        assert_eq!(
            StripAxis::from_book(StripOrientation::Horizontal, ReadOrder::LeftToRight),
            StripAxis::HorizontalLtr
        );
        assert!(StripAxis::Vertical.is_vertical());
        assert!(StripAxis::HorizontalRtl.is_rtl());
        assert_eq!(
            scaled_page_extent((400.0, 1000.0), vp, StripAxis::Vertical, 1.0),
            Some((2000.0, 800.0))
        );
        assert_eq!(
            scaled_page_extent((400.0, 300.0), vp, StripAxis::HorizontalLtr, 1.5),
            Some((1200.0, 900.0))
        );
        assert_eq!(
            scaled_page_extent((0.0, 300.0), vp, StripAxis::Vertical, 1.0),
            None
        );
        assert_eq!(
            scaled_page_extent((400.0, 300.0), vp, StripAxis::Vertical, f64::NAN),
            None
        );
    }
}
