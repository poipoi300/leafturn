//! Non-occluding visual overlap cue for N-type smart-scroll steps.
//!
//! When an N-type smart-scroll step advances a viewport segment with overlap,
//! this module renders a brief translucent band over the retained overlap
//! region and a crisp theme-token frontier rule separating already-read
//! content from newly revealed content. Under reduced motion the cue holds a
//! steady, non-animated highlight until expiry; once expired, cleared or
//! disabled its timer task is dropped immediately so zero idle timers remain.

use std::time::Duration;

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, Task, Window,
    div, px,
};
use lt_core::{
    geom::Rect,
    pan_zoom::{OverlapBand, OverlapEdge},
};
use lt_theme::ColorToken;

use super::{ReaderView, theme::paint};

/// How long an N-type overlap cue stays visible before clearing itself.
pub(super) const OVERLAP_CUE_DURATION: Duration = Duration::from_millis(650);

/// Frontier line thickness in logical pixels.
const FRONTIER_WIDTH: f32 = 2.0;

/// Maximum wash opacity over the already-read overlap band so underlying text
/// and artwork remain fully readable.
const WASH_OPACITY: f32 = 0.08;

/// Maximum opacity of the frontier edge indicator.
const FRONTIER_OPACITY: f32 = 0.85;

#[derive(Clone, Copy, Debug)]
struct ActiveCue {
    band: OverlapBand,
    serial: u64,
    started: Duration,
    duration: Duration,
}

/// Reader-owned state for the N-type scroll overlap cue.
pub(super) struct OverlapCueState {
    pub enabled: bool,
    active: Option<ActiveCue>,
    serial: u64,
    timer: Option<Task<()>>,
}

impl OverlapCueState {
    pub const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            active: None,
            serial: 0,
            timer: None,
        }
    }

    pub const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub const fn has_timer(&self) -> bool {
        self.timer.is_some()
    }

    pub fn band(&self) -> Option<OverlapBand> {
        self.active.map(|cue| cue.band)
    }

    pub fn clear(&mut self) {
        self.active = None;
        self.timer = None;
    }
}

impl ReaderView {
    /// Whether the N-type overlap cue setting is enabled on this reader.
    #[must_use]
    pub const fn overlap_cue_enabled(&self) -> bool {
        self.overlap_cue.enabled
    }

    /// Whether an N-type overlap cue is currently visible.
    #[must_use]
    pub const fn has_active_overlap_cue(&self) -> bool {
        self.overlap_cue.is_active()
    }

    /// Whether an overlap-cue expiry timer task is currently armed.
    #[must_use]
    pub const fn has_active_overlap_cue_timer(&self) -> bool {
        self.overlap_cue.has_timer()
    }

    /// The currently active overlap band, if any.
    #[must_use]
    pub fn overlap_cue_band(&self) -> Option<OverlapBand> {
        self.overlap_cue.band()
    }

    /// Updates `View.ShowScrollOverlapCue` live. Disabling clears any active
    /// cue and drops its timer immediately.
    pub(super) fn set_overlap_cue_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.overlap_cue.enabled = enabled;
        if !enabled {
            self.clear_overlap_cue();
        }
        cx.notify();
    }

    /// Shows `band` for [`OVERLAP_CUE_DURATION`] when the cue is enabled,
    /// replacing any previous cue and arming one one-shot expiry timer.
    pub(super) fn show_overlap_cue(&mut self, band: OverlapBand, cx: &mut Context<Self>) {
        if !self.overlap_cue.enabled || band.rect.is_empty() {
            self.clear_overlap_cue();
            return;
        }
        self.overlap_cue.serial = self.overlap_cue.serial.wrapping_add(1);
        let serial = self.overlap_cue.serial;
        let started = self.transforms.now();
        self.overlap_cue.active = Some(ActiveCue {
            band,
            serial,
            started,
            duration: OVERLAP_CUE_DURATION,
        });
        let timer = cx.background_executor().timer(OVERLAP_CUE_DURATION);
        self.overlap_cue.timer = Some(cx.spawn(async move |reader, cx| {
            timer.await;
            let _ = reader.update(cx, |reader, cx| {
                if reader
                    .overlap_cue
                    .active
                    .is_some_and(|cue| cue.serial == serial)
                {
                    reader.overlap_cue.clear();
                    cx.notify();
                }
            });
        }));
    }

    /// Immediately clears any active overlap cue and drops its timer task.
    pub(super) fn clear_overlap_cue(&mut self) {
        self.overlap_cue.clear();
    }

    /// Builds the non-occluding overlap-cue overlay clipped to `viewport`.
    pub(super) fn overlap_cue_element(
        &self,
        viewport: Rect,
        scale: f64,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.overlap_cue.enabled || !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let cue = self.overlap_cue.active?;
        let elapsed = self.transforms.now().saturating_sub(cue.started);
        if elapsed >= cue.duration {
            return None;
        }
        let clipped = cue.band.rect.intersect(&viewport);
        if clipped.is_empty() {
            return None;
        }
        let reduced = self.transition(cx).is_zero();
        let strength = if reduced {
            1.0_f32
        } else {
            window.request_animation_frame();
            let progress = (elapsed.as_secs_f32() / cue.duration.as_secs_f32()).clamp(0.0, 1.0);
            1.0 - progress
        };
        #[allow(clippy::cast_possible_truncation)]
        let left = (clipped.min.x / scale) as f32 - f32::from(self.reader_bounds(window).left());
        #[allow(clippy::cast_possible_truncation)]
        let top = (clipped.min.y / scale) as f32 - f32::from(self.reader_bounds(window).top());
        #[allow(clippy::cast_possible_truncation)]
        let width = (clipped.width() / scale) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let height = (clipped.height() / scale) as f32;

        let wash = self
            .appearance
            .foreground()
            .opacity(WASH_OPACITY * strength);
        let frontier = paint(
            self.appearance
                .theme
                .color(ColorToken::ListCurrentIndicator),
        )
        .opacity(FRONTIER_OPACITY * strength);

        let mut band = div()
            .id("n-type-overlap-cue")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(height))
            .bg(wash);
        let line = match cue.band.frontier {
            OverlapEdge::Top => div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(FRONTIER_WIDTH))
                .bg(frontier),
            OverlapEdge::Bottom => div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(FRONTIER_WIDTH))
                .bg(frontier),
            OverlapEdge::Left => div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(FRONTIER_WIDTH))
                .bg(frontier),
            OverlapEdge::Right => div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(px(FRONTIER_WIDTH))
                .bg(frontier),
        };
        band = band.child(line);
        Some(band)
    }
}
