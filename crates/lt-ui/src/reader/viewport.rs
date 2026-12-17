//! Pan, zoom, reset and scroll-then-turn on the visible frame.

use std::time::Duration;

use gpui_kit::{Context, ScrollDelta, ScrollEvent, ScrollSource, Window};
use lt_command::{Argument, CommandId, Invocation};
use lt_core::{
    geom::Point,
    pan_zoom::{PageMoveType, ScrollOutcome, ScrollPageParams, ScrollPattern, ViewContext, Zoom},
    reading::Turn,
    spread::TurnUnit,
};

use lt_input::Scene;

use super::{Command, ReaderView, transforms::Transforms};

/// The scroll-then-turn command's settings in device pixels.
fn scroll_params(page: lt_command::ScrollPage, window: &Window) -> ScrollPageParams {
    ScrollPageParams {
        pattern: page.pattern,
        fraction: page.fraction.clamp(0.1, 1.0),
        end_margin: page.end_margin.max(0.0) * f64::from(window.scale_factor()),
        stop: Duration::try_from_secs_f64(page.stop_seconds).unwrap_or_default(),
        stop_at: page.stop_at,
    }
}

impl Transforms {
    /// The cursor in device pixels.
    pub(super) fn pointer(window: &Window) -> Point {
        let to_device = |v| f64::from(f32::from(v)) * f64::from(window.scale_factor());
        let mouse = window.mouse_position();
        Point::new(to_device(mouse.x), to_device(mouse.y))
    }

    /// Draws a logical move since `before` as a glide of `time`.
    fn glided(&mut self, before: Point, time: Duration) {
        let after = self.manual.offset();
        let delta = Point::new(after.x - before.x, after.y - before.y);
        if delta != Point::default() {
            let now = self.now();
            self.glide.glide(delta, now, time);
        }
    }
}

impl ReaderView {
    /// Moves the visible spread by a pointer delta in device pixels.
    pub(super) fn pan_drag(&mut self, delta: Point, cx: &mut Context<Self>) -> bool {
        if self.strip.enabled || !self.frame_drawable {
            return false;
        }
        let transforms = &mut self.transforms;
        let Some(geometry) = transforms.geometry else {
            return false;
        };
        let was_gliding = transforms.is_gliding();
        transforms.glide.cancel();
        transforms.slide.cancel();
        let moved = transforms.pan_zoom.drag(
            ViewContext {
                preferences: &transforms.preferences,
                order: transforms.book.read_order,
                geometry,
            },
            &mut transforms.manual,
            delta,
            &mut self.drag_pan_remainder,
        );
        if moved {
            transforms.refresh_geometry();
        }
        let had_cue = self.has_active_overlap_cue();
        self.clear_overlap_cue();
        if moved || was_gliding || had_cue {
            cx.notify();
        }
        true
    }

    /// A trackpad's two-finger scroll over the page moves it, on the axes the
    /// keymap binds no wheel turn to: the page follows the fingers by the
    /// pixels the platform reports. An axis with a binding keeps counting
    /// notches for it, so a bound wheel runs its command whatever device
    /// turned it. A wheel's line delta and a touchscreen's finger are never
    /// a pan, and neither is an event whose bound command ran, which keeps
    /// the glide and overlap cue that command began.
    /// `unbound` marks the vertical and then the horizontal wheel as turned
    /// with no binding, and `ran` that a bound command ran on the event.
    /// Returns whether the pan used the event up.
    pub(super) fn precision_pan(
        &mut self,
        event: &ScrollEvent,
        scene: Scene,
        unbound: [bool; 2],
        ran: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let ScrollDelta::Pixels(pixels) = event.delta else {
            return false;
        };
        if ran
            || event.source != ScrollSource::Pointer
            || !unbound.contains(&true)
            || scene.context != lt_input::Context::Viewer
            || super::input::modifiers(event.modifiers) != lt_input::Modifiers::default()
            || !self.input.held().is_empty()
            || self.strip.enabled
            || !self.frame_drawable
            || !self.on_page(event.position, window)
        {
            return false;
        }
        let scale = f64::from(window.scale_factor());
        let axis = |unbound: bool, pixels: gpui_kit::Pixels| {
            let pixels = f64::from(f32::from(pixels));
            if unbound && pixels.is_finite() {
                pixels * scale
            } else {
                0.0
            }
        };
        let delta = Point::new(axis(unbound[1], pixels.x), axis(unbound[0], pixels.y));
        let Some(geometry) = self.transforms.geometry else {
            return false;
        };
        if delta == Point::default() {
            return false;
        }
        // Whether the page would move, found on copies, so a pan that moves
        // nothing leaves a running glide and the overlap cue alone. The
        // fraction of a pixel it carries is kept.
        let transforms = &self.transforms;
        let (mut manual, mut pan_zoom) = (transforms.manual, transforms.pan_zoom);
        let mut remainder = self.drag_pan_remainder;
        pan_zoom.drag(
            ViewContext {
                preferences: &transforms.preferences,
                order: transforms.book.read_order,
                geometry,
            },
            &mut manual,
            delta,
            &mut remainder,
        );
        if manual == transforms.manual {
            self.drag_pan_remainder = remainder;
            return false;
        }
        // The page moves from where it is, so a pinch still zooming from
        // older state would put it back.
        self.pinch.cancel();
        self.pan_drag(delta, cx)
    }

    /// Dispatches a registered pan, zoom, reset or scroll-then-turn command to
    /// the visible frame. Returns whether the reader handled it.
    pub fn dispatch_view(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.pause_slideshow_on_interaction(window, cx);
        if self.strip.enabled {
            return self.dispatch_strip_view(command, window, cx);
        }
        if !self.frame_drawable
            && let Some(handled) = self.turn_from_failed_frame(command, window, cx)
        {
            return handled;
        }
        let Some(geometry) = self.transforms.geometry else {
            return false;
        };
        let reduced = self.transition(cx).is_zero();
        if reduced {
            self.transforms.glide.cancel();
            self.transforms.slide.cancel();
        }
        let preferences = self.transforms.preferences;
        let context = ViewContext {
            preferences: &preferences,
            order: self.transforms.book.read_order,
            geometry,
        };
        let now = self.transforms.now();
        let mut overlap_band = None;
        let mut clear_cue = true;
        match (command.id(), command.argument()) {
            (
                id @ (CommandId::BaseScaleUp | CommandId::BaseScaleDown),
                Some(Argument::Zoom {
                    fraction,
                    snap_to_default,
                }),
            ) => {
                self.step_base_scale(
                    fraction,
                    snap_to_default,
                    id == CommandId::BaseScaleUp,
                    window,
                    cx,
                );
            }
            (
                CommandId::PanView,
                Some(Argument::Pan {
                    direction,
                    fraction,
                    allow_cross_scroll,
                }),
            ) => {
                let transforms = &mut self.transforms;
                let before = transforms.manual.offset();
                transforms.pan_zoom.pan(
                    context,
                    &mut transforms.manual,
                    direction,
                    fraction.clamp(0.0, 1.0),
                    allow_cross_scroll,
                );
                transforms.glided(before, preferences.scroll_time(reduced));
            }
            (
                id @ (CommandId::ZoomIn | CommandId::ZoomOut),
                Some(Argument::Zoom {
                    fraction,
                    snap_to_default,
                }),
            ) => {
                let transforms = &mut self.transforms;
                // A zoom is drawn at once and ends any scroll in flight.
                transforms.glide.cancel();
                let pointer = Transforms::pointer(window);
                transforms.pan_zoom.zoom(
                    context,
                    &mut transforms.manual,
                    pointer,
                    Zoom {
                        fraction: fraction.clamp(0.0, 1.0),
                        snap: snap_to_default,
                        zoom_in: id == CommandId::ZoomIn,
                    },
                );
            }
            (CommandId::ResetView, _) => {
                let transforms = &mut self.transforms;
                transforms.glide.cancel();
                transforms.discard_pending_snap();
                transforms.memory.clear();
                transforms.pan_zoom.reset(&mut transforms.manual);
                self.sizing.refit_requested = false;
            }
            (
                id @ (CommandId::NextScrollPage | CommandId::PreviousScrollPage),
                Some(Argument::ScrollPage(page)),
            ) => {
                let turn = if id == CommandId::NextScrollPage {
                    Turn::Next
                } else {
                    Turn::Previous
                };
                let params = scroll_params(page, window);
                let (outcome, band) = {
                    let transforms = &mut self.transforms;
                    let before = transforms.manual.offset();
                    let (outcome, band) = transforms.pan_zoom.scroll_page_with_overlap(
                        context,
                        &mut transforms.manual,
                        turn,
                        &params,
                        now,
                    );
                    if outcome == ScrollOutcome::Scrolled {
                        transforms.glided(before, preferences.scroll_time(reduced));
                    }
                    (outcome, band)
                };
                match outcome {
                    ScrollOutcome::Scrolled => {
                        if params.pattern == ScrollPattern::NType {
                            overlap_band = band;
                            clear_cue = band.is_none();
                        }
                    }
                    ScrollOutcome::Turn => {
                        // At the end of the book the queue refuses the turn and
                        // the frame stays as it is. Otherwise, until the next
                        // frame is published the visible one is the frame that
                        // ended, so nothing may scroll it.
                        if self.queue_navigation(Command::Turn(turn, TurnUnit::Frame), window, cx) {
                            self.transforms.awaiting_turn = true;
                            self.transforms.geometry = None;
                        }
                    }
                    ScrollOutcome::Held => {
                        clear_cue = false;
                    }
                }
            }
            _ => return false,
        }
        if let Some(band) = overlap_band {
            self.show_overlap_cue(band, cx);
        } else if clear_cue {
            self.clear_overlap_cue();
        }
        self.transforms.refresh_geometry();
        cx.notify();
        true
    }

    /// A frame none of whose pages loaded has nothing to scroll, so
    /// scroll-then-turn ends it at once, even while the previous frame's
    /// pixels stay up as a fallback. Returns `None` for other commands.
    fn turn_from_failed_frame(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let turn = match command.id() {
            CommandId::NextScrollPage => Turn::Next,
            CommandId::PreviousScrollPage => Turn::Previous,
            _ => return None,
        };
        if self.transforms.awaiting_turn {
            return Some(false);
        }
        let Some(Argument::ScrollPage(page)) = command.argument() else {
            return Some(false);
        };
        let now = self.transforms.now();
        let outcome = self
            .transforms
            .pan_zoom
            .scroll_failed(&scroll_params(page, window), now);
        if outcome == ScrollOutcome::Turn
            && self.queue_navigation(Command::Turn(turn, TurnUnit::Frame), window, cx)
        {
            self.transforms.awaiting_turn = true;
        }
        Some(true)
    }

    /// Whether the loader has a frame beyond the published one in `turn`'s
    /// direction, counting a divided page's second half.
    pub(super) fn can_turn(&self, turn: Turn, unit: TurnUnit) -> bool {
        self.provisional
            || self
                .frame
                .is_none_or(|(frame, count)| frame.step(turn, unit, count).is_some())
    }

    /// Starts the incoming frame displaced towards where it lies, when page
    /// changes slide, so it eases into place.
    pub(super) fn start_page_slide(&mut self, window: &Window, cx: &Context<Self>) {
        let (kind, time) = self
            .transforms
            .preferences
            .page_move(self.transition(cx).is_zero());
        if kind != PageMoveType::Scroll || time.is_zero() {
            return;
        }
        let distance = self.slide_distance(window);
        let now = self.transforms.now();
        self.transforms
            .slide
            .glide(Point::new(-distance, 0.0), now, time);
    }
}
