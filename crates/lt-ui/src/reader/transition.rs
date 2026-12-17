//! The frame a page move moves out.
//!
//! NeeView slides the old frame out as the new one slides in, or cross-fades
//! the two over the same place, for `PageMoveDuration`. PLAN §5.4 keeps at
//! most two scene snapshots for it: the frame on screen and, until the move
//! ends, the one it replaced. A second turn during a move drops the
//! snapshot it supersedes, so the count never grows.
//!
//! The outgoing snapshot is the pages the reader just left, each with the
//! view it was last drawn with. It keeps their models and atlas images, so
//! it draws what was on screen without a decode, and it gives them all back
//! the moment the move ends.

use std::time::Duration;

use gpui_kit::{Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div};
use lt_core::{
    book_setting::ReadOrder,
    frame::View,
    geom::{Affine, Rect},
    pan_zoom::{Glide, PageMoveType},
    reading::Turn,
};

use super::{PageElement, ReaderView, VisiblePage};

/// Where a page was last drawn, to draw it again while it leaves.
#[derive(Clone, Copy)]
pub(super) struct Drawn {
    /// The page's view, in device pixels, as the last paint placed it.
    pub view: View,
    /// Whether the page's tiles sit on the device grid.
    pub pixel_exact: bool,
    /// The canvas that paint was clipped to.
    pub canvas: Rect,
}

/// A cross-fade's clock: linear, as NeeView's opacity animations are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Fade {
    started: Duration,
    time: Duration,
}

impl Fade {
    pub fn begin(started: Duration, time: Duration) -> Self {
        Self { started, time }
    }

    /// How far the fade is, from 0 to 1.
    pub fn progress(self, now: Duration) -> f32 {
        if self.time.is_zero() {
            return 1.0;
        }
        (now.saturating_sub(self.started).as_secs_f32() / self.time.as_secs_f32()).clamp(0.0, 1.0)
    }

    /// Whether the fade is still running.
    pub fn is_active(self, now: Duration) -> bool {
        now.saturating_sub(self.started) < self.time
    }
}

/// How the outgoing frame moves.
#[derive(Clone, Copy, Debug)]
pub(super) enum Motion {
    /// Slides away as the incoming frame's own slide runs, which moves the
    /// incoming frame by `-residual` towards its place. `distance` is how far
    /// apart the two frames start, signed towards the incoming one.
    Slide { slide: Glide, distance: f64 },
    /// Fades out as the incoming frame fades in, from the opacity it had.
    Fade { clock: Fade, from: f32 },
}

/// Where and how opaque the outgoing frame is at an instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pose {
    /// Horizontal offset from where it was last drawn, in device pixels.
    pub dx: f64,
    pub opacity: f32,
}

/// The pages a page move is moving out, with the timer that ends it.
pub(super) struct Outgoing {
    pub pages: Vec<VisiblePage>,
    pub motion: Motion,
    /// Releases the snapshot when the move is over. Dropping it, as a
    /// superseding turn does, cancels the wait.
    _end: Task<()>,
}

impl Outgoing {
    pub fn new(pages: Vec<VisiblePage>, motion: Motion, end: Task<()>) -> Self {
        Self {
            pages,
            motion,
            _end: end,
        }
    }

    pub fn pose(&self, now: Duration) -> Pose {
        match self.motion {
            Motion::Slide { slide, distance } => Pose {
                // The incoming frame is `distance` away at the start, and
                // `-residual` away as it comes in. The outgoing frame
                // leaves the same way by the same measure.
                dx: -slide.residual(now).x - distance,
                opacity: 1.0,
            },
            Motion::Fade { clock, from } => Pose {
                dx: 0.0,
                opacity: from * (1.0 - clock.progress(now)),
            },
        }
    }

    /// Whether the move is still under way at `now`.
    pub fn is_active(&self, now: Duration) -> bool {
        match self.motion {
            Motion::Slide { slide, .. } => slide.is_active(now),
            Motion::Fade { clock, .. } => clock.is_active(now),
        }
    }
}

/// The view of a page drawn `pose.dx` device pixels from where it was.
pub(super) fn moved(drawn: &Drawn, dx: f64) -> View {
    // Whole pixels keep a page that sits on the device grid on it.
    let dx = dx.round();
    View {
        source_to_device: drawn.view.source_to_device.then(Affine::translate(dx, 0.0)),
        viewport: drawn
            .view
            .viewport
            .translate(dx, 0.0)
            .intersect(&drawn.canvas),
    }
}

impl ReaderView {
    /// How far a page move slides the incoming frame, in device pixels and
    /// signed towards where it lies: the next page is on the right in a
    /// left-to-right book, and on the left in a right-to-left one.
    pub(super) fn slide_distance(&self, window: &Window) -> f64 {
        let width = f64::from(f32::from(self.reader_bounds(window).size.width))
            * f64::from(window.scale_factor());
        let towards = match (self.transforms.turn, self.transforms.book.read_order) {
            (Turn::Next, ReadOrder::LeftToRight) | (Turn::Previous, ReadOrder::RightToLeft) => 1.0,
            _ => -1.0,
        };
        width * towards
    }

    /// Starts the move a newly published frame makes, from the frame on
    /// screen, if the preferences give it any time. Returns its kind and
    /// length, and the opacity the frame on screen had reached if it was
    /// still fading in. A move already under way is superseded: its outgoing
    /// frame goes at once, so that never more than two snapshots exist.
    pub(super) fn begin_page_move(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(PageMoveType, Duration, f32)> {
        let carried = self.fade_opacity().unwrap_or(1.0);
        self.fade = None;
        self.clear_outgoing(window, cx);
        let (kind, time) = self
            .transforms
            .preferences
            .page_move(self.transition(cx).is_zero());
        if time.is_zero() {
            return None;
        }
        if kind == PageMoveType::Fade {
            self.fade = Some(Fade::begin(self.transforms.now(), time));
        }
        Some((kind, time, carried))
    }

    /// Whether the incoming frame still fades in, and how far.
    pub(super) fn fade_opacity(&self) -> Option<f32> {
        let now = self.transforms.now();
        self.fade
            .filter(|fade| fade.is_active(now))
            .map(|fade| fade.progress(now))
    }

    /// Starts moving `pages`, the frame just left and drawn, out for `kind`
    /// over `time`, from the opacity `carried` that its fade had reached.
    pub(super) fn start_outgoing(
        &mut self,
        pages: Vec<VisiblePage>,
        kind: PageMoveType,
        time: Duration,
        carried: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let motion = match kind {
            PageMoveType::Scroll => Motion::Slide {
                slide: self.transforms.slide,
                distance: self.slide_distance(window),
            },
            PageMoveType::Fade => Motion::Fade {
                clock: Fade::begin(self.transforms.now(), time),
                from: carried,
            },
        };
        let timer = cx.background_executor().timer(time);
        let end = cx.spawn_in(window, async move |reader, cx| {
            timer.await;
            let _ = reader.update_in(cx, |reader, window, cx| {
                reader.end_outgoing(window, cx);
            });
        });
        self.outgoing = Some(Outgoing::new(pages, motion, end));
    }

    /// The outgoing frame, drawn where it has moved to, if it still shows.
    pub(super) fn outgoing_layer(&self, window: &mut Window) -> Option<impl IntoElement + use<>> {
        let outgoing = self.outgoing.as_ref()?;
        let now = self.transforms.now();
        let pose = outgoing.pose(now);
        if !outgoing.is_active(now) || pose.opacity <= 0.0 {
            return None;
        }
        window.request_animation_frame();
        let mut layer = div().absolute().inset_0();
        for page in &outgoing.pages {
            let Some(drawn) = &page.drawn else { continue };
            let view = moved(drawn, pose.dx);
            if !view.viewport.is_empty() {
                layer = layer.child(
                    PageElement::positioned(
                        page.model.clone(),
                        page.atlas.clone(),
                        view,
                        drawn.pixel_exact,
                    )
                    .retired(),
                );
            }
        }
        Some(if pose.opacity < 1.0 {
            layer.opacity(pose.opacity)
        } else {
            layer
        })
    }

    /// Releases the outgoing frame: its tile work, its atlas images and its
    /// place in the shared budget. Does not ask for a repaint.
    pub(super) fn clear_outgoing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(outgoing) = self.outgoing.take() else {
            return;
        };
        for page in outgoing.pages {
            self.release_page(page, window, cx);
        }
    }

    /// Ends the move: releases the outgoing frame and repaints without it.
    pub(super) fn end_outgoing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_outgoing(window, cx);
        cx.notify();
    }
}
