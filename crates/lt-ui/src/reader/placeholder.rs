//! The "Loading page" placeholder: when it appears, and what it looks like.
//!
//! A page turn must not flash the placeholder. It stands in for a page only
//! while the reader has **nothing to draw at any level**: no retained frame
//! from the previous page, no preview and no tile. That is the reader's
//! [`ReaderView::visible`] list holding no page, because a frame is published
//! only once its previews are decoded and the previous frame stays up until
//! then. And even then it waits out a grace period, so a page that decodes a
//! moment after the reader starts looking for it never shows it.
//!
//! # Grace period
//!
//! NeeView 46.3 delays its "Now Loading" overlay: `NowLoadingView` starts the
//! overlay's opacity animation with `BeginTime = 0.5 s`, then fades it in over
//! another 0.5 s (`NeeView/Controls/NowLoadingView.cs`, source `686a433`).
//! That 0.5 s is the only delay upstream defines, and [`GRACE`] adopts it.
//! It is also the right order for PLAN §12: the warm-turn budget is p95 ≤ 50 ms
//! and p99 ≤ 85 ms, so a turn inside its budget finishes six times before the
//! placeholder could appear, and a cold decode that overruns the budget still
//! has a visible stand-in well before the reader feels stuck.
//!
//! # Timers
//!
//! The grace timer exists only while the reader is waiting on a page that has
//! nothing to show. Pixels arriving, a turn that restarts the wait, the
//! setting being turned off, and closing the window all drop it, and a
//! dropped task never runs. An idle reader holds no timer (PLAN §12).

use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, Context, Div, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, Stateful, StatefulInteractiveElement as _, Styled as _,
    Transformation, div, percentage, px, svg,
};
use lt_core::notice::ShowMessageStyle;

use super::ReaderView;

/// How long a page may have nothing to show before the placeholder appears.
pub(super) const GRACE: Duration = Duration::from_millis(500);
/// How long the placeholder takes to fade in, as upstream's overlay does. A
/// reader that reduces motion shows it at once.
const FADE_IN: Duration = Duration::from_millis(500);
/// A long solid seek needs feedback while the last page stays on screen.
const ARCHIVE_GRACE: Duration = Duration::from_millis(100);
const ARCHIVE_FADE: Duration = Duration::from_millis(100);
/// One turn of the spinner.
const SPIN: Duration = Duration::from_millis(1000);
const ICON_SIZE: f32 = 28.0;
const TINY_ICON_SIZE: f32 = 16.0;
/// The gap between the tiny placeholder and the view's corner.
const TINY_MARGIN: f32 = 12.0;

/// What the placeholder says while the book is still opening.
const OPENING: &str = "Opening archive…";
const LOADING: &str = "Loading page…";
const SEEKING: &str = "Loading archive page…";

impl ReaderView {
    /// Whether the reader has nothing to draw and is waiting for something.
    ///
    /// Waiting is a queued turn, or an open that has published nothing yet,
    /// not even an error.
    pub(super) fn awaiting_pixels(&self) -> bool {
        let opening = self.frame.is_none() && self.status.is_none();
        (self.loading || opening) && !self.visible.iter().any(Option::is_some)
    }

    /// Whether the placeholder would be allowed to show for a page without
    /// pixels, as the settings stand.
    fn placeholder_enabled(&self) -> bool {
        self.show_loading && self.loading_style.is_shown()
    }

    /// Whether the placeholder is on screen.
    #[must_use]
    pub(super) fn placeholder_visible(&self) -> bool {
        self.placeholder_shown
    }

    /// What the placeholder says: the book is opening, or a page is loading.
    fn placeholder_message(&self) -> &'static str {
        if self.archive_progress.is_some() {
            SEEKING
        } else if self.frame.is_none() {
            OPENING
        } else {
            LOADING
        }
    }

    /// The words the placeholder shows, if its style has any.
    pub(super) fn placeholder_text(&self) -> Option<&'static str> {
        (self.placeholder_visible() && self.loading_style.has_text())
            .then(|| self.placeholder_message())
    }

    /// Brings the placeholder in line with what the reader has to show. Call
    /// it after anything that changes the pages, the waiting or the settings.
    pub(super) fn sync_placeholder(&mut self, cx: &mut Context<Self>) {
        if self.placeholder_enabled() && (self.awaiting_pixels() || self.archive_progress.is_some())
        {
            if !self.placeholder_shown && self.grace.is_none() {
                let delay = if self.archive_progress.is_some() {
                    ARCHIVE_GRACE
                } else {
                    GRACE
                };
                self.grace = Some(cx.spawn(async move |reader, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = reader.update(cx, |reader, cx| reader.grace_elapsed(cx));
                }));
            }
        } else {
            self.grace = None;
            if std::mem::take(&mut self.placeholder_shown) {
                cx.notify();
            }
        }
    }

    pub(super) fn report_archive_progress(
        &mut self,
        intent: u64,
        sample: lt_format_api::MemberProgress,
        cx: &mut Context<Self>,
    ) {
        if intent != self.intent
            || (!self.loading && self.frame.is_some() && !self.strip.enabled)
            || sample.total == 0
        {
            return;
        }
        let percent = u8::try_from(
            u128::from(sample.packed.min(sample.total)) * 100 / u128::from(sample.total),
        )
        .expect("a percentage fits in u8");
        if self.archive_progress == Some(percent) {
            return;
        }
        if self.archive_progress.replace(percent).is_none() {
            self.restart_grace(cx);
        }
        if self.placeholder_shown {
            cx.notify();
        }
    }

    pub(super) fn clear_archive_progress(&mut self) {
        if self.archive_progress.take().is_some() {
            self.grace = None;
            self.placeholder_shown = false;
        }
    }

    pub(super) fn finish_archive_progress(&mut self, intent: u64, cx: &mut Context<Self>) {
        if intent == self.intent && self.archive_progress.is_some() {
            self.clear_archive_progress();
            self.sync_placeholder(cx);
            cx.notify();
        }
    }

    /// A turn starts a new wait for a new page: it gets a grace period of its
    /// own, unless the placeholder is already up for want of pixels.
    pub(super) fn restart_grace(&mut self, cx: &mut Context<Self>) {
        if !self.placeholder_shown {
            self.grace = None;
        }
        self.sync_placeholder(cx);
    }

    fn grace_elapsed(&mut self, cx: &mut Context<Self>) {
        // The wait may have ended since the timer was set, though a dropped
        // timer never gets here. Nothing shows over pixels.
        self.grace = None;
        if self.placeholder_enabled()
            && (self.awaiting_pixels() || self.archive_progress.is_some())
            && !self.placeholder_shown
        {
            self.placeholder_shown = true;
            self.placeholder_serial += 1;
            cx.notify();
        }
    }

    /// The placeholder over the viewport, if it is up, fading in unless the
    /// reader reduces motion.
    pub(super) fn placeholder_element(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let place = self.placeholder_status(cx)?;
        Some(if self.transition(cx).is_zero() {
            place.into_any_element()
        } else {
            place
                .with_animation(
                    ElementId::NamedInteger("loading-placeholder".into(), self.placeholder_serial),
                    Animation::new(if self.archive_progress.is_some() {
                        ARCHIVE_FADE
                    } else {
                        FADE_IN
                    }),
                    |place, progress| place.opacity(progress),
                )
                .into_any_element()
        })
    }

    /// The placeholder's status element, as it is when fully faded in.
    pub(super) fn placeholder_status(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        if !self.placeholder_visible() {
            return None;
        }
        let appearance = &self.appearance;
        let ink = appearance.foreground();
        let style = self.loading_style;
        let still = self.transition(cx).is_zero();
        let (icon_size, text_size) = if style.is_tiny() {
            (TINY_ICON_SIZE, 14.0)
        } else {
            (ICON_SIZE, 18.0)
        };
        // A look pack may replace the spinner and the token that tints it.
        let (icon, tint) = appearance.icon(
            lt_theme::Icon::Loading,
            include_bytes!("../../data/icons/loading.svg"),
        );
        let icon = svg()
            .data(icon)
            .size(px(icon_size))
            .flex_shrink_0()
            .text_color(super::theme::paint(appearance.theme.color(tint)));
        let icon = if still {
            icon.into_any_element()
        } else {
            icon.with_animation(
                "loading-spinner",
                Animation::new(SPIN).repeat(),
                |icon, progress| {
                    icon.with_transformation(Transformation::rotate(percentage(progress)))
                },
            )
            .into_any_element()
        };
        let label = self.placeholder_text();
        let mut body = div()
            .flex()
            .items_center()
            .gap_3()
            .child(icon)
            .text_color(ink)
            .text_size(px(text_size));
        if style.is_tiny() {
            body = body.px_2().py_1();
            if label.is_some() {
                body = body.bg(appearance.surface()).rounded_md();
            }
        } else {
            body = body.flex_col().p_3().bg(appearance.surface());
        }
        if let Some(label) = label {
            let text = self.archive_progress.map_or_else(
                || label.to_owned(),
                |percent| format!("{label} {percent}% of block input"),
            );
            body = body.child(text);
        }
        let mut place = div()
            .id("reader-placeholder")
            .role(Role::Status)
            .aria_label(self.placeholder_message())
            .absolute()
            .top(px(appearance.metrics().toolbar))
            .left_0()
            .right_0()
            .bottom_0()
            .flex();
        place = if style.is_tiny() {
            place.justify_end().items_end().p(px(TINY_MARGIN))
        } else {
            place.justify_center().items_center()
        };
        Some(place.child(body))
    }

    /// Applies an edit of either placeholder setting to this reader.
    pub(super) fn set_placeholder(
        &mut self,
        visible: bool,
        style: ShowMessageStyle,
        cx: &mut Context<Self>,
    ) {
        self.show_loading = visible;
        self.loading_style = style;
        self.sync_placeholder(cx);
        // A style change restyles a placeholder that is already up.
        cx.notify();
    }
}
