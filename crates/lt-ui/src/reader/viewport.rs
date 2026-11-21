//! Pan, zoom, reset and scroll-then-turn on the visible frame.

use std::time::Duration;

use gpui_kit::{
    Context, MouseButton, MouseDownEvent, MouseUpEvent, ScrollDelta, ScrollEvent, Window,
};
use lt_command::{Argument, CommandId, Invocation};
use lt_core::{
    book_setting::ReadOrder,
    geom::Point,
    pan_zoom::{PageMoveType, ScrollOutcome, ScrollPageParams, ViewContext, WheelNotches, Zoom},
    reading::Turn,
    spread::TurnUnit,
};

use super::{Command, ReaderView, transforms::Transforms};

/// A wheel notch is 120 rotation units. Wayland and X11 report a notch as
/// three lines, Windows as the user's scroll-lines setting, and a pixel delta
/// counts as one unit per pixel.
const UNITS_PER_LINE: f64 = 40.0;

/// The most notches one event can turn. A backend that reports a whole
/// screen per notch must not flip through the book.
const MAX_NOTCHES: u32 = 8;

/// Wheel rotation in 120-unit notches' worth of units.
///
/// `setting` is the lines a notch scrolls under the user's setting where the
/// platform multiplies by it before GPUI reports the event, which this
/// undoes: a fractional notch from a high-resolution wheel then accumulates
/// like NeeView's raw rotation. Elsewhere a notch is three lines.
pub(super) fn wheel_units(delta: ScrollDelta, setting: Option<u32>) -> f64 {
    match (delta, setting) {
        (ScrollDelta::Lines(lines), Some(setting)) => {
            // A zero setting turns wheel scrolling off.
            if setting == 0 {
                0.0
            } else {
                f64::from(lines.y) * f64::from(WheelNotches::NOTCH) / f64::from(setting)
            }
        }
        (ScrollDelta::Lines(lines), None) => f64::from(lines.y) * UNITS_PER_LINE,
        (ScrollDelta::Pixels(pixels), _) => f64::from(f32::from(pixels.y)),
    }
}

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
    /// Dispatches a registered pan, zoom, reset or scroll-then-turn command to
    /// the visible frame. Returns whether the reader handled it.
    pub fn dispatch_view(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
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
                    // At the end of the book the turn goes nowhere, and the
                    // frame stays as it is.
                    ScrollOutcome::Turn if !self.can_turn(turn, TurnUnit::Frame) => {}
                    ScrollOutcome::Turn => {
                        // Until the next frame is published the visible one is
                        // the frame that ended, so nothing may scroll it.
                        if self.queue_navigation(Command::Turn(turn, TurnUnit::Frame), window, cx) {
                            self.transforms.awaiting_turn = true;
                            self.transforms.geometry = None;
                        }
                    }
                    ScrollOutcome::Held => {}
                }
            }
            _ => return false,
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
            && self.can_turn(turn, TurnUnit::Frame)
            && self.queue_navigation(Command::Turn(turn, TurnUnit::Frame), window, cx)
        {
            self.transforms.awaiting_turn = true;
        }
        Some(true)
    }

    /// Whether the loader has a frame beyond the published one in `turn`'s
    /// direction, counting a divided page's second half.
    pub(super) fn can_turn(&self, turn: Turn, unit: TurnUnit) -> bool {
        self.frame
            .is_none_or(|(frame, count)| frame.step(turn, unit, count).is_some())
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
        let buttons = self.transforms.buttons;
        // Other chords, such as the left button with the wheel, are not ours.
        if modifiers.control
            || modifiers.alt
            || modifiers.platform
            || buttons.left
            || buttons.middle
        {
            return;
        }
        let units = wheel_units(event.delta, lt_platform::wheel_scroll_lines());
        let now = self.transforms.now();
        let notches = self.transforms.wheel.count_scaled(units, now);
        cx.stop_propagation();
        self.wheel_notches(notches, window, cx);
    }

    /// Runs one command per notch. A positive count is a wheel turned away
    /// from the user, WheelUp. Each command starts from where the last left
    /// the frame.
    pub(super) fn wheel_notches(
        &mut self,
        notches: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = match (self.transforms.buttons.right, notches > 0) {
            (true, true) => CommandId::ZoomIn,
            (true, false) => CommandId::ZoomOut,
            (false, true) => CommandId::PreviousScrollPage,
            (false, false) => CommandId::NextScrollPage,
        };
        let command = id
            .spec()
            .invocation(None)
            .expect("wheel commands have default arguments");
        for _ in 0..notches.unsigned_abs().min(MAX_NOTCHES) {
            self.dispatch_view(command, window, cx);
        }
    }

    pub(super) fn button_pressed(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.set_button(event.button, true);
    }

    pub(super) fn button_released(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.set_button(event.button, false);
    }

    fn set_button(&mut self, button: MouseButton, down: bool) {
        let buttons = &mut self.transforms.buttons;
        match button {
            MouseButton::Left => buttons.left = down,
            MouseButton::Right => buttons.right = down,
            MouseButton::Middle => buttons.middle = down,
            _ => {}
        }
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
