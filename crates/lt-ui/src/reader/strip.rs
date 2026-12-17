//! Virtualised continuous strip (webtoon) and horizontal panorama controller.
//!
//! Uses [`lt_core::strip::StripLayout`] for O(N / 64 + 64) offset and
//! visible-range queries over arbitrarily large books while keeping at most
//! [`MAX_RESIDENT_STRIP_PAGES`] decoded pages resident in GPU/CPU memory at
//! once. As real page dimensions arrive lazily, off-screen pages before the
//! viewport compensate `scroll_offset` so visible content never jumps.

use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Window, div, px,
};
use lt_command::{Argument, CommandId, Direction, Invocation};
use lt_core::{
    book_setting::ReadOrder,
    frame::View,
    geom::{Affine, Point, Rect},
    pan_zoom::Glide,
    reading::Turn,
    spread::{PagePlacement, PagePortion},
    strip::{
        DEFAULT_ESTIMATED_EXTENT, StripAxis, StripLayout, StripOrientation, StripPlacement,
        scaled_page_extent,
    },
};
use lt_settings::native::StripSettings;

use crate::page::{AtlasReport, AtlasState, PageElement, PageModel, PageSettings, PageTag};

use super::{Command, LoadedFrame, ReaderView};

/// Hard upper bound on simultaneously resident strip pages, keeping decoded
/// pages and tile work bounded even on 10,000+ page books.
pub(super) const MAX_RESIDENT_STRIP_PAGES: usize = 16;

/// Prefetch margin on each side of the viewport as a fraction of viewport main extent.
const OVERSCAN_FRACTION: f64 = 0.75;

/// Logical pixels scrolled per standard mouse wheel notch in strip mode.
const WHEEL_NOTCH_PX: f64 = 120.0;

/// Viewport fraction scrolled by one page turn (`NextPage`/`PreviousPage`) in strip mode.
const PAGE_STEP_FRACTION: f64 = 0.85;

/// Minimum and maximum strip zoom factors.
const MIN_ZOOM: f64 = 0.25;
const MAX_ZOOM: f64 = 8.0;

fn clip_page(page: Rect, rounded_viewport: Rect) -> Rect {
    page.round_edges().intersect(&rounded_viewport)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StripDemand {
    pub start: usize,
    pub end: usize,
    pub visible_start: usize,
    pub visible_end: usize,
}

impl StripDemand {
    pub fn range(self) -> Range<usize> {
        self.start..self.end
    }

    pub fn visible(self, index: usize) -> bool {
        (self.visible_start..self.visible_end).contains(&index)
    }
}

struct StripPage {
    model: gpui_kit::Entity<PageModel>,
    atlas: Rc<RefCell<AtlasState>>,
    lease: Option<super::decode::PagePixels>,
    name: String,
    native_size: (u32, u32),
}

/// Virtualised strip / panorama state owned by [`ReaderView`].
pub(super) struct StripController {
    pub enabled: bool,
    pub orientation: StripOrientation,
    /// Inter-page gap in logical pixels.
    pub gap: f64,
    layout: StripLayout,
    /// Scroll position in device pixels along the primary axis.
    scroll_offset: f64,
    /// Smooth scroll glide lag along the primary axis (stored in `Point.x`).
    scroll_glide: Glide,
    zoom: f64,
    viewport: Option<Rect>,
    scale: f64,
    measured_sizes: HashMap<usize, (f64, f64)>,
    pages: HashMap<usize, StripPage>,
    page_errors: HashMap<usize, String>,
    requested: Option<StripDemand>,
    reported_page: Option<usize>,
    jumped_to: Option<usize>,
    pub navigation_pending: bool,
    active_page: usize,
    visible_indices: Vec<usize>,
}

impl StripController {
    pub fn new(settings: StripSettings) -> Self {
        let gap = if settings.gap.is_finite() && settings.gap >= 0.0 {
            settings.gap
        } else {
            0.0
        };
        Self {
            enabled: settings.is_panorama,
            orientation: settings.orientation,
            gap,
            layout: StripLayout::new(0, DEFAULT_ESTIMATED_EXTENT, gap),
            scroll_offset: 0.0,
            scroll_glide: Glide::default(),
            zoom: 1.0,
            viewport: None,
            scale: 1.0,
            measured_sizes: HashMap::new(),
            pages: HashMap::new(),
            page_errors: HashMap::new(),
            requested: None,
            reported_page: None,
            jumped_to: None,
            navigation_pending: false,
            active_page: 0,
            visible_indices: Vec::new(),
        }
    }

    pub const fn axis(&self, order: ReadOrder) -> StripAxis {
        StripAxis::from_book(self.orientation, order)
    }

    /// Restarts strip demand after the loader published a spread. A newly
    /// opened or reordered book anchors at the page selected by the loader.
    pub fn follow_spread(&mut self, anchor: usize, reposition: bool) {
        self.requested = None;
        if reposition {
            self.active_page = anchor;
            self.jumped_to = Some(anchor);
            self.layout = StripLayout::new(0, DEFAULT_ESTIMATED_EXTENT, self.gap * self.scale);
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn script_pages(
        &self,
        viewport: Rect,
        order: ReadOrder,
        now: Duration,
    ) -> impl Iterator<Item = (usize, &str, (u32, u32))> {
        let clipped_viewport = viewport.round_edges();
        self.visible_placements(viewport, order, now)
            .into_iter()
            .filter_map(move |placement| {
                let page = self.pages.get(&placement.index)?;
                (!clip_page(placement.rect, clipped_viewport).is_empty()).then_some((
                    placement.index,
                    page.name.as_str(),
                    page.native_size,
                ))
            })
    }

    fn visible_placements(
        &self,
        viewport: Rect,
        order: ReadOrder,
        now: Duration,
    ) -> Vec<StripPlacement> {
        let axis = self.axis(order);
        let scroll = self.displayed_scroll(order, now);
        let default_cross = axis.cross_extent(viewport) * self.zoom;
        let mut range = self
            .layout
            .visible_range(scroll, axis.main_extent(viewport), 0.0);
        range.end = range
            .end
            .min(range.start.saturating_add(MAX_RESIDENT_STRIP_PAGES));
        self.layout
            .placements(axis, viewport, scroll, range, |index| {
                self.measured_sizes
                    .get(&index)
                    .and_then(|&size| scaled_page_extent(size, viewport, axis, self.zoom))
                    .map_or(default_cross, |(_, cross)| cross)
            })
    }

    fn estimated_extent(&self, viewport: Rect, order: ReadOrder) -> f64 {
        let axis = self.axis(order);
        let cross = axis.cross_extent(viewport);
        if cross.is_finite() && cross > 0.0 {
            let base = if axis.is_vertical() {
                // Typical portrait page aspect (~1.4 tall per width).
                cross * 1.4 * self.zoom
            } else {
                // Typical portrait page width (~0.72 wide per height).
                cross * 0.72 * self.zoom
            };
            if base.is_finite() && base > 0.0 {
                return base;
            }
        }
        DEFAULT_ESTIMATED_EXTENT * self.scale * self.zoom
    }

    fn viewport_main(&self, order: ReadOrder) -> f64 {
        self.viewport.map_or(DEFAULT_ESTIMATED_EXTENT, |vp| {
            self.axis(order).main_extent(vp)
        })
    }

    /// Whether scrolling further in `turn`'s direction has remaining extent.
    pub fn can_step(&self, turn: Turn, order: ReadOrder) -> bool {
        if self.layout.is_empty() {
            return false;
        }
        let max_scroll = self.layout.max_scroll(self.viewport_main(order));
        match turn {
            Turn::Next => self.scroll_offset < max_scroll - 0.5,
            Turn::Previous => self.scroll_offset > 0.5,
        }
    }

    /// Synchronises page count, viewport geometry, scale and gap with the
    /// block-sum layout while preserving the visible scroll anchor.
    fn sync_geometry(&mut self, count: usize, viewport: Rect, scale: f64, order: ReadOrder) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let count_changed = self.layout.page_count() != count;
        let geom_changed =
            self.viewport != Some(viewport) || (self.scale - scale).abs() > f64::EPSILON;
        self.viewport = Some(viewport);
        self.scale = scale;
        if count_changed {
            let target_page = self
                .jumped_to
                .unwrap_or(self.active_page)
                .min(count.saturating_sub(1));
            self.measured_sizes.clear();
            self.requested = None;
            let estimated = self.estimated_extent(viewport, order);
            self.layout = StripLayout::new(count, estimated, self.gap * scale);
            self.scroll_offset = self.layout.clamp_scroll(
                self.layout.page_offset(target_page).unwrap_or(0.0),
                self.axis(order).main_extent(viewport),
            );
            self.scroll_glide.cancel();
            if self.jumped_to.is_some() {
                self.jumped_to = Some(target_page);
            }
        } else if geom_changed {
            self.reproject_preserving_anchor(order);
        }
    }

    /// Recomputes measured and estimated extents after a viewport resize,
    /// zoom, gap or orientation change while keeping the anchored page steady.
    fn reproject_preserving_anchor(&mut self, order: ReadOrder) {
        let Some(viewport) = self.viewport else {
            return;
        };
        let axis = self.axis(order);
        let viewport_main = axis.main_extent(viewport);
        let anchor = self.layout.anchor_at(self.scroll_offset);
        self.layout.set_gap(self.gap * self.scale);
        let estimated = self.estimated_extent(viewport, order);
        self.layout.set_estimated_extent(estimated);
        for (&index, &size) in &self.measured_sizes {
            if let Some((main, _)) = scaled_page_extent(size, viewport, axis, self.zoom) {
                self.layout.set_page_extent(index, main);
            }
        }
        if let Some(page) = self.jumped_to {
            self.scroll_offset = self
                .layout
                .clamp_scroll(self.layout.page_offset(page).unwrap_or(0.0), viewport_main);
        } else if let Some(anchor) = anchor {
            self.scroll_offset = self.layout.scroll_for_anchor(anchor, viewport_main);
        } else {
            self.scroll_offset = self.layout.clamp_scroll(self.scroll_offset, viewport_main);
        }
        self.scroll_glide.cancel();
    }

    /// Records a page's real oriented display dimensions, compensating
    /// `scroll_offset` if the page lies before the viewport's leading edge.
    fn record_measured_page(&mut self, index: usize, display_size: (f64, f64), order: ReadOrder) {
        if self.measured_sizes.insert(index, display_size) == Some(display_size) {
            return;
        }
        let Some(viewport) = self.viewport else {
            return;
        };
        let axis = self.axis(order);
        let Some((main, _)) = scaled_page_extent(display_size, viewport, axis, self.zoom) else {
            return;
        };
        if let Some(adjusted) = self.layout.set_page_extent_preserving_scroll(
            index,
            main,
            self.scroll_offset,
            axis.main_extent(viewport),
        ) {
            self.scroll_offset = if let Some(page) = self.jumped_to {
                self.layout.clamp_scroll(
                    self.layout.page_offset(page).unwrap_or(0.0),
                    axis.main_extent(viewport),
                )
            } else {
                adjusted
            };
        }
    }

    fn displayed_scroll(&self, order: ReadOrder, now: Duration) -> f64 {
        self.layout.clamp_scroll(
            self.scroll_offset - self.scroll_glide.residual(now).x,
            self.viewport_main(order),
        )
    }

    /// Includes the pages on screen and, when they fit, the glide destination.
    fn desired_window(&self, order: ReadOrder, now: Duration) -> Option<StripDemand> {
        let count = self.layout.page_count();
        if count == 0 {
            return None;
        }
        let viewport = self.viewport_main(order);
        let scroll = self.displayed_scroll(order, now);
        let visible = self.layout.visible_range(scroll, viewport, 0.0);
        let overscan = viewport * OVERSCAN_FRACTION;
        let displayed = self.layout.visible_range(scroll, viewport, overscan);
        let destination = self
            .layout
            .visible_range(self.scroll_offset, viewport, overscan);
        let displayed = if displayed.is_empty() {
            self.active_page..self.active_page + 1
        } else {
            displayed
        };
        let combined = if destination.is_empty() {
            displayed.clone()
        } else {
            displayed.start.min(destination.start)..displayed.end.max(destination.end)
        };
        let keep = if combined.len() <= MAX_RESIDENT_STRIP_PAGES {
            combined
        } else if displayed.len() <= MAX_RESIDENT_STRIP_PAGES {
            displayed
        } else {
            // Give the visible pages first claim on the bounded window.
            let start = visible
                .start
                .min(count.saturating_sub(MAX_RESIDENT_STRIP_PAGES));
            start..(start + MAX_RESIDENT_STRIP_PAGES).min(count)
        };
        Some(StripDemand {
            start: keep.start,
            end: keep.end,
            visible_start: visible.start.max(keep.start),
            visible_end: visible.end.min(keep.end),
        })
    }

    /// Scrolls by `delta` device pixels along the primary axis.
    fn scroll_by(
        &mut self,
        delta: f64,
        order: ReadOrder,
        now: Duration,
        glide_time: Duration,
    ) -> bool {
        if !delta.is_finite() || self.layout.is_empty() {
            return false;
        }
        let viewport_main = self.viewport_main(order);
        let before = self.scroll_offset;
        let after = self.layout.clamp_scroll(before + delta, viewport_main);
        let moved = after - before;
        if moved.abs() <= 1e-6 {
            return false;
        }
        self.scroll_offset = after;
        self.jumped_to = None;
        if glide_time.is_zero() {
            self.scroll_glide.cancel();
        } else {
            self.scroll_glide
                .glide(Point::new(moved, 0.0), now, glide_time);
        }
        true
    }

    /// Selects the exact occurrence even at the end of a strip where its
    /// leading edge cannot reach the top of the viewport.
    fn scroll_to_page(&mut self, index: usize, order: ReadOrder) {
        self.jumped_to = Some(index);
        if let Some(offset) = self.layout.page_offset(index) {
            self.scroll_offset = self.layout.clamp_scroll(offset, self.viewport_main(order));
        }
        self.scroll_glide.cancel();
    }

    /// Releases every resident strip page outside `keep`.
    fn evict_outside(
        &mut self,
        keep: &Range<usize>,
        window: &mut Window,
        retired: &mut AtlasReport,
        cx: &mut Context<ReaderView>,
    ) {
        self.page_errors.retain(|index, _| keep.contains(index));
        let id = window.window_handle().window_id().as_u64();
        let drop_keys: Vec<usize> = self
            .pages
            .keys()
            .copied()
            .filter(|index| !keep.contains(index))
            .collect();
        for key in drop_keys {
            if let Some(page) = self.pages.remove(&key) {
                release_strip_page(page, id, window, retired, cx);
            }
        }
    }

    /// Releases every resident strip page and clears pending requests.
    fn release_all(
        &mut self,
        window: &mut Window,
        retired: &mut AtlasReport,
        cx: &mut Context<ReaderView>,
    ) {
        self.page_errors.clear();
        let id = window.window_handle().window_id().as_u64();
        for (_, page) in self.pages.drain() {
            release_strip_page(page, id, window, retired, cx);
        }
        self.requested = None;
        self.reported_page = None;
        self.visible_indices.clear();
        self.scroll_glide.cancel();
    }

    pub(super) fn active_error(&self) -> Option<String> {
        self.page_errors
            .get(&self.active_page)
            .map(|error| format!("Page {} — {error}", self.active_page + 1))
    }
}

fn release_strip_page(
    page: StripPage,
    window_id: u64,
    window: &mut Window,
    retired: &mut AtlasReport,
    cx: &mut Context<ReaderView>,
) {
    page.model.update(cx, |model, _| {
        model.release_window(window_id);
        model.pause_tiles();
    });
    let mut atlas = page.atlas.borrow_mut();
    retired.merge(atlas.take_report());
    atlas.release(window);
}

fn strip_page_settings(pixel_aspect: f64) -> PageSettings {
    let defaults = PageSettings::default();
    let divisor = MAX_RESIDENT_STRIP_PAGES;
    let divisor_u64 = u64::try_from(divisor).unwrap_or(1);
    PageSettings {
        cpu_bytes: (defaults.cpu_bytes / divisor_u64).max(4 * 1024 * 1024),
        max_in_flight: (defaults.max_in_flight / divisor).max(1),
        pixel_aspect,
        ..defaults
    }
}

impl ReaderView {
    /// Whether continuous strip / panorama mode is currently active.
    #[must_use]
    pub const fn is_strip_mode(&self) -> bool {
        self.strip.enabled
    }

    /// Active strip layout orientation (`Horizontal` or `Vertical`).
    #[must_use]
    pub const fn strip_orientation(&self) -> StripOrientation {
        self.strip.orientation
    }

    /// Configured strip inter-page gap in logical pixels.
    #[must_use]
    pub const fn strip_gap(&self) -> f64 {
        self.strip.gap
    }

    /// Current strip scroll offset in device pixels.
    #[must_use]
    pub const fn strip_scroll_offset(&self) -> f64 {
        self.strip.scroll_offset
    }

    /// Current strip zoom multiplier.
    #[must_use]
    pub const fn strip_zoom(&self) -> f64 {
        self.strip.zoom
    }

    /// Total computed strip extent in device pixels.
    #[must_use]
    pub fn strip_total_extent(&self) -> f64 {
        self.strip.layout.total_extent()
    }

    /// Zero-based index of the leading visible strip page.
    #[must_use]
    pub const fn strip_active_page(&self) -> usize {
        self.strip.active_page
    }

    /// Number of decoded strip pages currently resident in memory.
    #[must_use]
    pub fn strip_resident_count(&self) -> usize {
        self.strip.pages.len()
    }

    /// Indices of pages placed in the last strip render pass.
    #[must_use]
    pub fn strip_visible_indices(&self) -> &[usize] {
        &self.strip.visible_indices
    }

    /// Programmatically scrolls the strip by `delta` device pixels.
    pub fn strip_scroll_by(
        &mut self,
        delta: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.strip.enabled {
            return false;
        }
        self.pause_slideshow_on_interaction(window, cx);
        self.scroll_strip(delta, window, cx)
    }

    fn scroll_strip(&mut self, delta: f64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.clear_overlap_cue();
        let reduced = self.transition(cx).is_zero();
        // A scripted step settles here so the page-change event belongs
        // to its batch, even when no new strip demand needs a loader answer.
        #[cfg(any(target_os = "linux", test))]
        let reduced = reduced || self.scripts.applying_batch();
        let glide_time = self.transforms.preferences.scroll_time(reduced);
        let now = self.transforms.now();
        let order = self.transforms.book.read_order;
        let moved = self.strip.scroll_by(delta, order, now, glide_time);
        if moved {
            self.sync_strip_window(window, cx);
            cx.notify();
        }
        moved
    }

    /// Dispatches `view.strip.toggle`, `view.strip.orientation.toggle` and
    /// `view.strip.orientation.set`.
    pub fn dispatch_strip(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (command.id(), command.argument()) {
            (CommandId::ToggleStripMode, _) => {
                let enable = !self.strip.enabled;
                self.set_strip_enabled(enable, window, cx);
            }
            (CommandId::ToggleStripOrientation, _) => {
                let next = match self.strip.orientation {
                    StripOrientation::Horizontal => StripOrientation::Vertical,
                    StripOrientation::Vertical => StripOrientation::Horizontal,
                };
                self.change_strip_orientation(next, window, cx);
            }
            (CommandId::SetStripOrientation, Some(Argument::StripOrientation(orientation))) => {
                self.change_strip_orientation(orientation, window, cx);
            }
            _ => return false,
        }
        self.restate_palette(window, cx);
        cx.notify();
        true
    }

    /// Applies live changes to `Book.IsPanorama`, `Book.Orientation`, and
    /// `Book.StripGap`.
    pub(super) fn apply_strip_settings(
        &mut self,
        path: &str,
        settings: StripSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match path {
            "Book.IsPanorama" => {
                if self.strip.enabled != settings.is_panorama {
                    self.set_strip_enabled(settings.is_panorama, window, cx);
                }
            }
            "Book.Orientation" => {
                if self.strip.orientation != settings.orientation {
                    self.set_strip_orientation(settings.orientation, window, cx);
                }
            }
            "Book.StripGap" => {
                if settings.gap.is_finite() && settings.gap >= 0.0 {
                    self.strip.gap = settings.gap;
                    if self.strip.enabled {
                        self.strip
                            .reproject_preserving_anchor(self.transforms.book.read_order);
                        self.sync_strip_window(window, cx);
                    }
                }
            }
            _ => return,
        }
        self.restate_palette(window, cx);
        cx.notify();
    }

    pub(super) fn set_strip_enabled(
        &mut self,
        enable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.strip.enabled == enable {
            return;
        }
        self.clear_overlap_cue();
        self.strip.enabled = enable;
        if self.provisional {
            return;
        }
        if enable {
            self.exit_loupe(window, cx);
            self.loupe.cancel_hold();
            self.fade = None;
            self.clear_outgoing(window, cx);
            self.transforms.compositor.clear(window);
            self.transforms.glide.cancel();
            self.transforms.slide.cancel();
            self.fallback = None;
            self.detailed = false;
            for page in std::mem::take(&mut self.visible).into_iter().flatten() {
                self.release_page(page, window, cx);
            }
            if let Some((frame, _)) = self.frame {
                self.strip.follow_spread(frame.first(), true);
                self.sync_strip_window(window, cx);
            }
        } else {
            let return_page = self.strip.active_page;
            let occurrence = self
                .page_list
                .listing
                .as_ref()
                .and_then(|listing| listing.order().request(return_page));
            self.strip.release_all(window, &mut self.retired, cx);
            if self.frame.is_some() {
                self.queue_navigation(Command::Jump(return_page, occurrence), window, cx);
            }
        }
    }

    fn change_strip_orientation(
        &mut self,
        orientation: StripOrientation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.strip.orientation != orientation {
            self.set_strip_orientation(orientation, window, cx);
            super::settings::remember(
                "Book.Orientation",
                |settings| settings.strip.orientation = orientation,
                cx,
            );
        }
    }

    fn set_strip_orientation(
        &mut self,
        orientation: StripOrientation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.strip.orientation == orientation {
            return;
        }
        self.strip.orientation = orientation;
        if self.strip.enabled {
            self.strip
                .reproject_preserving_anchor(self.transforms.book.read_order);
            self.sync_strip_window(window, cx);
        }
    }

    /// Scrolls the strip one viewport step in `turn`'s direction.
    pub(super) fn strip_step(
        &mut self,
        turn: Turn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.provisional {
            return self.queue_navigation(Command::Turn(turn, self.turn_unit), window, cx);
        }
        let order = self.transforms.book.read_order;
        let step = self.strip.viewport_main(order) * PAGE_STEP_FRACTION;
        let delta = match turn {
            Turn::Next => step,
            Turn::Previous => -step,
        };
        let moved = self.scroll_strip(delta, window, cx);
        if !moved {
            self.end_of_book(turn, cx);
            #[cfg(any(target_os = "linux", test))]
            self.script_boundary(turn, window, cx);
        }
        moved
    }

    /// Scrolls the strip to zero-based page `index`.
    pub(super) fn strip_jump_to(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = self.transforms.book.read_order;
        self.strip.scroll_to_page(index, order);
        self.sync_strip_window(window, cx);
        cx.notify();
    }

    /// Handles pan, zoom and reset commands while strip mode is active.
    pub(super) fn dispatch_strip_view(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let order = self.transforms.book.read_order;
        let axis = self.strip.axis(order);
        let viewport_main = self.strip.viewport_main(order);
        match (command.id(), command.argument()) {
            (
                CommandId::PanView,
                Some(Argument::Pan {
                    direction,
                    fraction,
                    ..
                }),
            ) => {
                let sign = match (axis, direction) {
                    (StripAxis::Vertical, Direction::Down)
                    | (StripAxis::HorizontalLtr, Direction::Right)
                    | (StripAxis::HorizontalRtl, Direction::Left) => 1.0,
                    (StripAxis::Vertical, Direction::Up)
                    | (StripAxis::HorizontalLtr, Direction::Left)
                    | (StripAxis::HorizontalRtl, Direction::Right) => -1.0,
                    _ => return true,
                };
                let delta = sign * viewport_main * fraction.clamp(0.0, 1.0);
                self.strip_scroll_by(delta, window, cx);
            }
            (
                id @ (CommandId::ZoomIn | CommandId::ZoomOut),
                Some(Argument::Zoom {
                    fraction,
                    snap_to_default,
                }),
            ) => {
                let factor = 1.0 + fraction.clamp(0.0, 1.0);
                let mut next = if id == CommandId::ZoomIn {
                    self.strip.zoom * factor
                } else {
                    self.strip.zoom / factor
                };
                if snap_to_default && (next - 1.0).abs() < 0.08 {
                    next = 1.0;
                }
                self.strip.zoom = next.clamp(MIN_ZOOM, MAX_ZOOM);
                self.strip.reproject_preserving_anchor(order);
                self.sync_strip_window(window, cx);
                cx.notify();
            }
            (CommandId::ResetView, _) => {
                self.strip.zoom = 1.0;
                self.strip.reproject_preserving_anchor(order);
                self.sync_strip_window(window, cx);
                cx.notify();
            }
            (CommandId::NextScrollPage, _) => {
                self.strip_step(Turn::Next, window, cx);
            }
            (CommandId::PreviousScrollPage, _) => {
                self.strip_step(Turn::Previous, window, cx);
            }
            _ => return false,
        }
        true
    }

    /// Handles mouse-wheel scrolling smoothly when strip mode is active.
    pub(super) fn strip_wheel(
        &mut self,
        vertical_units: f64,
        horizontal_units: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.strip.enabled {
            return false;
        }
        let order = self.transforms.book.read_order;
        let axis = self.strip.axis(order);
        let notch = f64::from(lt_core::pan_zoom::WheelNotches::NOTCH);
        // Wheel up (`vertical_units > 0`) scrolls backward; wheel down scrolls forward.
        let primary_units = match axis {
            StripAxis::Vertical => -vertical_units,
            StripAxis::HorizontalLtr => {
                if horizontal_units.abs() > vertical_units.abs() {
                    horizontal_units
                } else {
                    -vertical_units
                }
            }
            StripAxis::HorizontalRtl => {
                if horizontal_units.abs() > vertical_units.abs() {
                    -horizontal_units
                } else {
                    -vertical_units
                }
            }
        };
        if primary_units == 0.0 {
            return false;
        }
        let delta = (primary_units / notch) * WHEEL_NOTCH_PX * self.strip.scale;
        self.strip_scroll_by(delta, window, cx);
        true
    }

    /// Requests the current desired strip window from the loader when it has
    /// changed, and evicts resident pages that left the window.
    pub(super) fn sync_strip_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, count)) = self.frame else {
            return;
        };
        if !self.strip.enabled || self.strip.navigation_pending || self.provisional {
            return;
        }
        let order = self.transforms.book.read_order;
        let viewport = self.viewport_rect(window);
        let previous = self.strip.active_page;
        self.strip.sync_geometry(
            count.get(),
            viewport,
            f64::from(window.scale_factor()),
            order,
        );
        if self.transition(cx).is_zero() {
            self.strip.scroll_glide.cancel();
        }
        let now = self.transforms.now();
        let displayed = self.strip.displayed_scroll(order, now);
        let active = self
            .strip
            .jumped_to
            .unwrap_or_else(|| self.strip.layout.page_at_offset(displayed).unwrap_or(0));
        self.strip.active_page = active;
        let wanted = self.strip.desired_window(order, now);
        let had_error = self.strip.page_errors.contains_key(&active);
        if let Some(wanted) = wanted {
            self.strip
                .evict_outside(&wanted.range(), window, &mut self.retired, cx);
        }
        if active != previous || (had_error && !self.strip.page_errors.contains_key(&active)) {
            self.status = self.strip.active_error();
        }
        self.follow_strip_page(window);
        let Some(wanted) = wanted else {
            return;
        };
        if self.strip.requested != Some(wanted) {
            let occurrence = self
                .page_list
                .listing
                .as_ref()
                .and_then(|listing| listing.order().request(active));
            if self.queue_navigation(
                Command::StripWindow {
                    demand: wanted,
                    active,
                    occurrence,
                },
                window,
                cx,
            ) {
                self.strip.requested = Some(wanted);
                self.strip.reported_page = Some(active);
            }
        } else if self.strip.reported_page != Some(active) {
            let revision = self.strip_position_revision + 1;
            if self
                .commands
                .try_send(super::Navigation::new(
                    self.intent,
                    Command::StripPosition { active, revision },
                ))
                .is_ok()
            {
                self.strip_position_revision = revision;
                self.pending_strip_position = Some(revision);
                self.strip.reported_page = Some(active);
            }
        }
        #[cfg(any(target_os = "linux", test))]
        self.sync_strip_scripts(active != previous, window, cx);
    }

    fn follow_strip_page(&mut self, window: &mut Window) {
        let Some((_, count)) = self.frame else { return };
        let index = self.strip.active_page;
        let listing = self.page_list.listing.clone();
        self.page_list.follow(listing.clone(), index);
        if self.page_slider.held.is_none() {
            self.filmstrip.follow(index, false);
        }
        let resident = self.strip.pages.get(&index);
        let name = resident.map(|page| page.name.clone()).or_else(|| {
            let listing = listing.as_deref()?;
            let request = listing.order().request(index)?;
            listing
                .label(request.handle())
                .map(|name| name.into_owned())
        });
        self.progress = format!("{}/{}", index + 1, count);
        let mut title = format!("{} — {}", self.title, self.progress);
        if let Some(name) = &name {
            title.push_str(" — ");
            title.push_str(&name.replace(char::is_control, "�"));
        }
        window.set_window_title(&title);
        let shown_name = if resident.is_some() {
            name
        } else if self.strip.page_errors.contains_key(&index) {
            None
        } else {
            // Keep the last completed page accessible while this one loads.
            self.announcer.wait_for_page();
            return;
        };
        self.name_frame(
            count,
            listing.as_deref(),
            &[(
                PagePlacement {
                    index,
                    portion: PagePortion::Whole,
                },
                shown_name,
            )],
        );
    }

    /// Applies decoded strip pages arriving from either background loader.
    pub(super) fn apply_strip_pages(
        &mut self,
        loaded: &LoadedFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(window_range) = loaded.strip_window.clone() else {
            return;
        };
        let order = self.transforms.book.read_order;
        let now = self.transforms.now();
        let keep = self
            .strip
            .desired_window(order, now)
            .map_or(window_range, StripDemand::range);
        self.strip
            .evict_outside(&keep, window, &mut self.retired, cx);
        let lag = self.strip.scroll_glide.residual(now).x;
        let displayed_anchor = (lag != 0.0)
            .then(|| {
                self.strip
                    .layout
                    .anchor_at(self.strip.displayed_scroll(order, now))
            })
            .flatten();

        let window_id = window.window_handle().window_id().as_u64();
        for (index, result) in &loaded.strip_pages {
            if !keep.contains(index) {
                continue;
            }
            let page = match result {
                Ok(page) => {
                    self.strip.page_errors.remove(index);
                    page
                }
                Err(error) => {
                    self.strip.page_errors.insert(*index, error.clone());
                    continue;
                }
            };
            let seed = loaded.seeds.iter().find(|s| s.index == *index);
            let pyramid = page.sprites.pyramid();
            let base_size = page
                .sprites
                .layout_size()
                .unwrap_or((pyramid.width(), pyramid.height()));
            let display_size = seed.map_or(
                (
                    f64::from(base_size.0) * page.pixel_aspect,
                    f64::from(base_size.1),
                ),
                |s| s.display_size,
            );
            self.strip.record_measured_page(*index, display_size, order);
            let settings = strip_page_settings(page.pixel_aspect);
            let native_size = seed.and_then(|s| s.detail_size).unwrap_or(base_size);
            let tag = PageTag {
                generation: loaded.intent.or(loaded.answers).unwrap_or(0),
                slot: *index,
                native_edge: native_size.0.max(native_size.1),
            };
            if let Some(existing) = self.strip.pages.get(index) {
                let model = existing.model.read(cx);
                let keep_pixels = Arc::ptr_eq(model.source(), &page.sprites)
                    || seed
                        .zip(existing.lease.as_ref())
                        .is_some_and(|(seed, lease)| {
                            if seed.lease.ptr_eq(lease) {
                                return true;
                            }
                            let mut key = lease.key().clone();
                            if key.quality != super::Quality::Detail {
                                return false;
                            }
                            key.quality = super::Quality::Preview;
                            &key == seed.lease.key()
                        });
                if model.settings() == settings && keep_pixels {
                    existing.atlas.borrow_mut().tag(tag);
                    continue;
                }
            }
            if let Some(old) = self.strip.pages.remove(index) {
                release_strip_page(old, window_id, window, &mut self.retired, cx);
            }
            let model = cx.new(|_| {
                let mut model = PageModel::new(Arc::clone(&page.sprites), settings);
                if let Some(seed) = seed {
                    let tiles = seed.tile_service.tiles(seed.lease.key().clone());
                    model.install_tiles(seed.tile.0, Arc::clone(&seed.tile.1), tiles);
                }
                model
            });
            cx.observe(&model, |_, _, cx| cx.notify()).detach();
            let mut state = AtlasState::new(window_id, settings).budgeted(&self.atlas_budget);
            if self.recording {
                state.record();
            }
            state.tag(tag);
            let atlas = Rc::new(RefCell::new(state));
            self.strip.pages.insert(
                *index,
                StripPage {
                    model,
                    atlas,
                    lease: seed.map(|s| s.lease.clone()),
                    name: page.name.clone(),
                    native_size,
                },
            );
        }
        if let Some(anchor) = displayed_anchor {
            let displayed = self
                .strip
                .layout
                .scroll_for_anchor(anchor, self.strip.viewport_main(order));
            let adjusted_lag = self.strip.scroll_offset - displayed;
            if (adjusted_lag - lag).abs() > 1e-6 {
                let time = self
                    .transforms
                    .preferences
                    .scroll_time(self.transition(cx).is_zero());
                self.strip
                    .scroll_glide
                    .glide(Point::new(adjusted_lag - lag, 0.0), now, time);
            }
        }
        self.sync_strip_window(window, cx);
    }

    pub(super) fn strip_file_info(&self, cx: &gpui_kit::App) -> Vec<super::PageFileInfo> {
        self.strip
            .pages
            .get(&self.strip.active_page)
            .map(|page| {
                let model = page.model.read(cx);
                super::PageFileInfo {
                    name: page.name.clone(),
                    width: page.native_size.0,
                    height: page.native_size.1,
                    pixel_aspect: model.settings().pixel_aspect,
                    color: model.source().color_diagnostics().cloned(),
                }
            })
            .into_iter()
            .collect()
    }

    pub(super) fn record_strip_atlas(&self) {
        for page in self.strip.pages.values() {
            page.atlas.borrow_mut().record();
        }
    }

    pub(super) fn drain_strip_atlas(&self, report: &mut AtlasReport) {
        for page in self.strip.pages.values() {
            report.merge(page.atlas.borrow_mut().take_report());
        }
    }

    /// Drops resident strip pages when the book is closed, replaced, or re-sorted.
    pub(super) fn release_strip_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.strip.release_all(window, &mut self.retired, cx);
    }

    /// Renders all visible strip pages inside `viewport` (device pixels).
    pub(super) fn render_strip(
        &mut self,
        viewport: Rect,
        scale: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut content = div().id("strip-viewport").absolute().inset_0();
        if self.frame.is_none() {
            return content;
        }
        let order = self.transforms.book.read_order;
        let now = self.transforms.now();
        if !self.provisional
            && !self.strip.navigation_pending
            && (self.strip.viewport != Some(viewport) || self.strip.scale != scale)
        {
            cx.defer_in(window, |reader, window, cx| {
                reader.sync_strip_window(window, cx);
                cx.notify();
            });
        }
        if self.strip.scroll_glide.is_active(now) {
            cx.on_next_frame(window, |reader, window, cx| {
                reader.sync_strip_window(window, cx);
                cx.notify();
            });
            window.request_animation_frame();
        }

        let placements = self.strip.visible_placements(viewport, order, now);
        self.strip.visible_indices.clear();
        let surface = self.appearance.surface();
        let clipped_viewport = viewport.round_edges();

        for placement in placements {
            self.strip.visible_indices.push(placement.index);
            let clipped = clip_page(placement.rect, clipped_viewport);
            if clipped.is_empty() {
                continue;
            }
            if let Some(page) = self.strip.pages.get(&placement.index) {
                let model = page.model.read(cx);
                let pyramid = model.source().pyramid();
                let sample_w = f64::from(pyramid.width());
                let sample_h = f64::from(pyramid.height());
                if sample_w > 0.0 && sample_h > 0.0 {
                    let sx = placement.rect.width() / sample_w;
                    let sy = placement.rect.height() / sample_h;
                    let view = View {
                        source_to_device: Affine::scale(sx, sy).then(Affine::translate(
                            placement.rect.min.x,
                            placement.rect.min.y,
                        )),
                        viewport: clipped,
                    };
                    content = content.child(PageElement::positioned(
                        page.model.clone(),
                        page.atlas.clone(),
                        view,
                        false,
                    ));
                }
            } else {
                #[allow(clippy::cast_possible_truncation)]
                let left =
                    (clipped.min.x / scale) as f32 - f32::from(self.reader_bounds(window).left());
                #[allow(clippy::cast_possible_truncation)]
                let top =
                    (clipped.min.y / scale) as f32 - f32::from(self.reader_bounds(window).top());
                #[allow(clippy::cast_possible_truncation)]
                let width = (clipped.width() / scale) as f32;
                #[allow(clippy::cast_possible_truncation)]
                let height = (clipped.height() / scale) as f32;
                content = content.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .bg(surface.opacity(0.25)),
                );
            }
        }
        content
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::{ReaderOptions, tests::page};

    #[test]
    fn a_strip_page_error_follows_the_active_page_within_one_demand() {
        let mut app = gpui_kit::TestApp::new();
        let options = gpui_kit::WindowOptions {
            window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::new(
                gpui_kit::point(px(0.0), px(0.0)),
                gpui_kit::size(px(200.0), px(1500.0)),
            ))),
            ..Default::default()
        };
        let mut window = app.open_window_with_options(options, |window, cx| {
            ReaderView::with_options(
                "Strip error".into(),
                ReaderOptions {
                    strip: StripSettings {
                        is_panorama: true,
                        orientation: StripOrientation::Vertical,
                        ..StripSettings::default()
                    },
                    ..ReaderOptions::default()
                },
                || {
                    Ok((3.try_into().unwrap(), |index| match index {
                        1 => Err("page unavailable".into()),
                        _ => Ok(page(index)),
                    }))
                },
                window,
                cx,
            )
        });
        window.draw();
        window.update(|view, window, cx| {
            let demand = view.strip.requested.unwrap();
            assert!(demand.range().contains(&1));
            assert!(view.strip.page_errors.contains_key(&1));
            assert_eq!(view.strip.active_page, 0);
            assert!(view.status.is_none());
            assert!(
                view.dispatch_registered(
                    CommandId::JumpPage
                        .spec()
                        .invocation(Some(Argument::PageNumber(2)))
                        .unwrap(),
                    window,
                    cx,
                )
            );
            assert_eq!(view.strip.requested, Some(demand));
            assert_eq!(view.strip.active_page, 1);
            assert_eq!(view.status.as_deref(), Some("Page 2 — page unavailable"));
            assert!(view.dispatch_registered(
                CommandId::FirstPage.spec().invocation(None).unwrap(),
                window,
                cx,
            ));
            assert_eq!(view.strip.requested, Some(demand));
            assert_eq!(view.strip.active_page, 0);
            assert!(view.status.is_none());
        });
    }
}
