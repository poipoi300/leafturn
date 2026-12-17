//! Trackpad pinch-to-zoom over the page.
//!
//! A pinch is a session like a drag: the transform and position state the
//! pinch began from is kept, and every event zooms that state by the
//! gesture's total magnification, so how finely the platform's events arrive
//! never changes where the zoom ends. The zoom is the one a drag-driven zoom
//! makes: about the preferences' scale centre (the pinch's start for a
//! cursor-centred one), within the zoom limits and the movement constraint.
//!
//! A pinch only starts on the viewer's page, with the pointer on the page area
//! and a frame to draw. Once it has, the window follows it wherever the
//! pointer goes, so crossing chrome loses no delta. Anything else that changes the view, or the frame the
//! pinch was zooming, ends the session, and what is left of that gesture
//! does nothing.

use gpui_kit::{Context, PinchEvent, TouchPhase, Window};
use lt_core::{geom::Point, pan_zoom::PanZoom, view_transform::ViewTransform};
use lt_input::{
    DragCancel,
    pinch::{Convention, Pinch},
};

use super::{ReaderView, input::point as logical_point};

/// Where a pinch is in its gesture.
enum Phase {
    /// No pinch is running.
    Idle,
    Active(Session),
    /// The gesture was interrupted. What is left of it is ignored until the
    /// platform starts another.
    Cancelled,
}

struct Session {
    pinch: Pinch,
    /// The transform and position state the pinch began from.
    saved: (ViewTransform, PanZoom),
    /// Where the pinch began, in device pixels, which a cursor-centred zoom
    /// holds still.
    anchor: Point,
}

/// The pinch gesture's state on the reader.
pub(super) struct PinchState {
    phase: Phase,
    convention: Convention,
}

impl Default for PinchState {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            convention: Convention::native(),
        }
    }
}

impl PinchState {
    /// Ends the pinch in progress, if any, without undoing its zoom. The
    /// rest of that gesture is ignored.
    pub(super) fn cancel(&mut self) {
        if matches!(self.phase, Phase::Active(_)) {
            self.phase = Phase::Cancelled;
        }
    }

    /// Forgets the gesture whether or not it finished, as a window that lost
    /// focus will never hear its end.
    pub(super) fn reset(&mut self) {
        self.phase = Phase::Idle;
    }

    /// Whether a pinch is zooming the page.
    #[cfg(test)]
    pub(super) const fn is_active(&self) -> bool {
        matches!(self.phase, Phase::Active(_))
    }

    /// Reads the platform's deltas under `convention` in place of the
    /// native one.
    #[cfg(test)]
    pub(super) fn set_convention(&mut self, convention: Convention) {
        self.convention = convention;
    }
}

impl ReaderView {
    /// A pinch begins over the page. Only the start needs the pointer on the
    /// page: [`Self::pinch_gesture`] follows the rest of the gesture wherever
    /// the pointer goes.
    pub(super) fn viewport_pinched(
        &mut self,
        event: &PinchEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.phase == TouchPhase::Started && self.pinched(event, window, cx) {
            cx.stop_propagation();
        }
    }

    /// The window's own first look at a pinch event, before any element. A
    /// gesture the page accepted belongs to the reader until it ends, so
    /// crossing the toolbar, the slider or a panel loses none of its deltas
    /// and a cancellation rolls it back wherever it lands. A new start ends
    /// whatever the platform never finished.
    pub(super) fn pinch_gesture(
        &mut self,
        event: &PinchEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.phase == TouchPhase::Started {
            self.pinch.reset();
        } else if self.pinched(event, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Whether a pinch may zoom the page now: the viewer shows a drawn frame
    /// that has been placed, with no overlay, text field or loupe in the way.
    fn pinch_ready(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.scene(window, cx).context == lt_input::Context::Viewer
            && !self.strip.enabled
            && self.frame_drawable
            && self.transforms.geometry.is_some()
    }

    /// Whether `position`, in logical pixels, is on the page area rather than
    /// on the toolbar, the slider, the filmstrip or a docked panel.
    pub(super) fn on_page(
        &self,
        position: gpui_kit::Point<gpui_kit::Pixels>,
        window: &Window,
    ) -> bool {
        let position = logical_point(position);
        let scale = f64::from(window.scale_factor());
        let page = self.viewport_rect(window);
        let (x, y) = (position.x * scale, position.y * scale);
        (page.min.x..=page.max.x).contains(&x) && (page.min.y..=page.max.y).contains(&y)
    }

    fn pinched(&mut self, event: &PinchEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match event.phase {
            TouchPhase::Started => {
                // A gesture the platform never ended is over.
                self.pinch.reset();
                if !self.pinch_ready(window, cx) || !self.on_page(event.position, window) {
                    return false;
                }
                // The pinch is the later input, so a drag that was moving the
                // view ends, keeping its work, and cannot put it back.
                if self.input.end_drag(DragCancel::Command) {
                    self.flush_drag_events(window, cx);
                }
                self.cancel_touch_input();
                self.sync_gesture_hud(window, cx);
                self.pause_slideshow_on_interaction(window, cx);
                self.clear_overlap_cue();
                let scale = f64::from(window.scale_factor());
                let position = logical_point(event.position);
                self.pinch.phase = Phase::Active(Session {
                    pinch: Pinch::new(self.pinch.convention),
                    saved: (self.transforms.manual, self.transforms.pan_zoom),
                    anchor: Point::new(position.x * scale, position.y * scale),
                });
                self.pinch_step(event.delta, cx);
                true
            }
            TouchPhase::Moved => {
                if !matches!(self.pinch.phase, Phase::Active(_)) {
                    return false;
                }
                if !self.pinch_ready(window, cx) {
                    self.pinch.cancel();
                    return false;
                }
                self.pinch_step(event.delta, cx);
                true
            }
            TouchPhase::Ended => {
                let finished = std::mem::replace(&mut self.pinch.phase, Phase::Idle);
                if !matches!(finished, Phase::Active(_)) {
                    return matches!(finished, Phase::Cancelled);
                }
                if !self.pinch_ready(window, cx) {
                    return false;
                }
                self.pinch.phase = finished;
                self.pinch_step(event.delta, cx);
                self.pinch.phase = Phase::Idle;
                true
            }
            TouchPhase::Cancelled => {
                // The system took the gesture: the zoom never committed.
                let cancelled = std::mem::replace(&mut self.pinch.phase, Phase::Idle);
                let Phase::Active(session) = cancelled else {
                    return false;
                };
                let (saved, anchor) = (session.saved, session.anchor);
                if self.transforms.scale_from(saved, saved.0.scale(), anchor) {
                    cx.notify();
                }
                true
            }
        }
    }

    /// Adds `delta` to the gesture and zooms the state it began from by the
    /// total.
    fn pinch_step(&mut self, delta: f32, cx: &mut Context<Self>) {
        let Phase::Active(session) = &mut self.pinch.phase else {
            return;
        };
        if !session.pinch.push(delta) {
            return;
        }
        let target = session.saved.0.scale() * session.pinch.factor();
        let (saved, anchor) = (session.saved, session.anchor);
        if self.transforms.scale_from(saved, target, anchor) {
            self.clear_overlap_cue();
            cx.notify();
        }
    }
}
