//! Pan, zoom, reset and scroll-then-turn on the visible frame.

use std::time::Duration;

use gpui_kit::{Context, MouseDownEvent, MouseUpEvent, ScrollDelta, ScrollEvent, Window};
use lt_command::{Argument, CommandId, Invocation};
use lt_core::{
    book_setting::ReadOrder,
    geom::Point,
    pan_zoom::{PageMoveType, ScrollOutcome, ScrollPageParams, ViewContext, Zoom},
    reading::Turn,
    spread::TurnUnit,
};

use super::{Command, ReaderView, transforms::Transforms};

/// A wheel notch is 120 rotation units, which a line delta of 3 reports on
/// every backend, and a pixel delta counts as one unit per pixel.
const UNITS_PER_LINE: f64 = 40.0;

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
    /// Dispatches a registered pan, zoom, reset or scroll-then-turn command to
    /// the visible frame. Returns whether the reader handled it.
    pub fn dispatch_view(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(geometry) = self.transforms.geometry else {
            return false;
        };
        let reduced = self.transition(cx).is_zero();
        let preferences = self.transforms.preferences;
        let context = ViewContext {
            preferences: &preferences,
            order: self.transforms.book.read_order,
            geometry,
        };
        let now = self.transforms.now();
        let transforms = &mut self.transforms;
        match (command.id(), command.argument()) {
            (
                CommandId::PanView,
                Some(Argument::Pan {
                    direction,
                    fraction,
                    allow_cross_scroll,
                }),
            ) => {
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
                transforms.glide.cancel();
                transforms.memory.clear();
                transforms
                    .pan_zoom
                    .reset(&preferences, &mut transforms.manual);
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
                let params = ScrollPageParams {
                    pattern: page.pattern,
                    fraction: page.fraction.clamp(0.1, 1.0),
                    end_margin: page.end_margin.max(0.0) * f64::from(window.scale_factor()),
                    stop: Duration::try_from_secs_f64(page.stop_seconds).unwrap_or_default(),
                    stop_at: page.stop_at,
                };
                let before = transforms.manual.offset();
                let outcome = transforms.pan_zoom.scroll_page(
                    context,
                    &mut transforms.manual,
                    turn,
                    &params,
                    now,
                );
                match outcome {
                    ScrollOutcome::Scrolled => {
                        transforms.glided(before, preferences.scroll_time(reduced));
                    }
                    ScrollOutcome::Turn => {
                        // Until the next frame is placed there is nothing to
                        // scroll, so further notches cannot skip a page.
                        transforms.geometry = None;
                        self.queue_navigation(Command::Turn(turn, TurnUnit::Frame), window, cx);
                    }
                    ScrollOutcome::Held => {}
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Keys for the view commands that have no NeeView default.
    pub(super) fn view_key(
        &mut self,
        key: &str,
        shift: bool,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let id = match key {
            "=" | "+" => CommandId::ZoomIn,
            "-" | "_" => CommandId::ZoomOut,
            "r" if shift && !held => CommandId::ResetView,
            _ => return false,
        };
        let command = id
            .spec()
            .invocation(None)
            .expect("view commands have default arguments");
        self.dispatch_view(command, window, cx)
    }

    /// One command per wheel notch: the wheel scrolls towards the previous or
    /// next page, and with the right button held it zooms.
    pub(super) fn scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let units = match event.delta {
            ScrollDelta::Lines(lines) => f64::from(lines.y) * UNITS_PER_LINE,
            ScrollDelta::Pixels(pixels) => f64::from(f32::from(pixels.y)),
        };
        let now = self.transforms.now();
        let notches = self.transforms.wheel.count_scaled(units, now);
        cx.stop_propagation();
        // A wheel turned away from the user is WheelUp.
        let id = match (self.transforms.right_button, notches > 0) {
            (true, true) => CommandId::ZoomIn,
            (true, false) => CommandId::ZoomOut,
            (false, true) => CommandId::PreviousScrollPage,
            (false, false) => CommandId::NextScrollPage,
        };
        let command = id
            .spec()
            .invocation(None)
            .expect("wheel commands have default arguments");
        for _ in 0..notches.unsigned_abs() {
            self.dispatch_view(command, window, cx);
        }
    }

    pub(super) fn right_button(
        &mut self,
        _: &MouseDownEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.transforms.right_button = true;
    }

    pub(super) fn right_button_released(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.transforms.right_button = false;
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
        let width =
            f64::from(f32::from(window.viewport_size().width)) * f64::from(window.scale_factor());
        // The next page lies to the right in a left-to-right book.
        let towards = match (self.transforms.turn, self.transforms.book.read_order) {
            (Turn::Next, ReadOrder::LeftToRight) | (Turn::Previous, ReadOrder::RightToLeft) => 1.0,
            _ => -1.0,
        };
        let now = self.transforms.now();
        self.transforms
            .slide
            .glide(Point::new(-width * towards, 0.0), now, time);
    }
}
