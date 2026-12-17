//! Keys, mouse buttons, gestures, wheel and drag input over the reader.
//!
//! Window events go to [`lt_input::InputRouter`], which applies the keymap, presets
//! and the reversal and wheel settings. What comes back is a registered
//! command or a drag step, which `drag_actions` runs. Commands run through
//! the same dispatchers a palette or script would use.

use gpui_kit::{
    App, Context, DispatchPhase, IntoElement, KeyDownEvent, LongPressEvent, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection, PinchEvent, ScrollDelta,
    ScrollEvent, TouchDragEvent, TouchPhase, Window, canvas,
};
use lt_command::{Argument, CommandId, Invocation, TurnDirection};
use lt_core::{geom::Point as DevicePoint, reading::Turn, spread::TurnUnit, stretch::StretchCycle};
use lt_input::{
    Button, Chord, InputRouter, MouseAction, MouseTrigger, Outcome, Scene, TapArea, Trigger, Wheel,
    mouse::Point,
};

use super::{Command, ReaderView};

/// A wheel notch is 120 rotation units. Wayland and X11 report a notch as
/// three lines, Windows as the user's scroll-lines setting, and a pixel delta
/// counts as one unit per pixel.
const UNITS_PER_LINE: f64 = 40.0;

/// One notch's rotation, which the wheel counter completes a notch at.
#[cfg(test)]
const NOTCH_UNITS: f64 = 120.0;

/// The reader's dispatcher for a registered command. One table decides both
/// what [`ReaderView::dispatch_registered`] runs and what the palette says
/// the reader runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Turn,
    View,
    Transform,
    Cycle,
    Stretch,
    Sort,
    PageList,
    History,
    Effects,
    FileInfo,
    PageSlider,
    Filmstrip,
    Jump,
    Background,
    Settings,
    Book,
    Strip,
    Slideshow,
    Palette,
    QuickOpen,
    BindingInspector,
    Window,
    Loupe,
    Inspector,
}

impl Owner {
    /// Whether the commands this dispatcher runs change the zoom, angle, flips
    /// or page that a drag is moving.
    pub(super) const fn changes_view(self) -> bool {
        matches!(
            self,
            Self::Turn
                | Self::View
                | Self::Transform
                | Self::Cycle
                | Self::Stretch
                | Self::Sort
                | Self::Jump
                | Self::Book
                | Self::Strip
        )
    }

    /// The dispatcher that runs `id`, if the reader runs it.
    pub(super) const fn of(id: CommandId) -> Option<Self> {
        use CommandId::{
            ActualSize, BaseScaleDown, BaseScaleUp, BindingInspector, CommandPalette,
            CyclePageModeReverse, CycleStretch, CycleStretchReverse, FillWindow, FirstPage,
            FitToArea, FitToHeight, FitToWidth, FitToWindow, FlipHorizontal, FlipVertical,
            FocusReader, Fullscreen, JumpPage, LastPage, LoupeOff, LoupeOn, LoupeScaleDown,
            LoupeScaleUp, MaximizeWindow, NextEffectProfile, NextOnePage, NextPage, NextScrollPage,
            OpenSettings, PageLeft, PageRight, PanView, PauseSlideshow, PlaySlideshow,
            PreviousEffectProfile, PreviousOnePage, PreviousPage, PreviousScrollPage, QuickOpen,
            RefitView, ResetPageSettings, ResetView, RotateLeft, RotateRight, SetBackground,
            SetEffectProfile, SetFacingPages, SetReadOrder, SetSinglePage, SetStripOrientation,
            SortPagesByEntry, SortPagesByName, SortPagesByNameDescending, ToggleBackground,
            ToggleDividePages, ToggleEffects, ToggleEffectsPanel, ToggleFileInfo, ToggleFilmstrip,
            ToggleHideFilmstrip, ToggleHidePageSlider, ToggleHistory, ToggleLoupe, TogglePageList,
            TogglePageMode, TogglePageSlider, TogglePageSort, ToggleReadOrder,
            ToggleSingleLastPage, ToggleSlideshow, ToggleSpreadShift, ToggleStretchEnlarge,
            ToggleStretchReduce, ToggleStripMode, ToggleStripOrientation, ToggleWidePages,
            TokenInspector, ZoomIn, ZoomOut,
        };
        Some(match id {
            PreviousPage | NextPage | PreviousOnePage | NextOnePage | PageLeft | PageRight
            | FirstPage | LastPage => Self::Turn,
            PanView | ZoomIn | ZoomOut | BaseScaleUp | BaseScaleDown | ResetView
            | NextScrollPage | PreviousScrollPage => Self::View,
            RotateLeft | RotateRight | FlipHorizontal | FlipVertical => Self::Transform,
            CycleStretch | CycleStretchReverse => Self::Cycle,
            ActualSize | FitToWindow | FillWindow | FitToArea | FitToHeight | FitToWidth
            | RefitView | ToggleStretchEnlarge | ToggleStretchReduce => Self::Stretch,
            TogglePageSort | SortPagesByEntry | SortPagesByName | SortPagesByNameDescending => {
                Self::Sort
            }
            TogglePageList => Self::PageList,
            ToggleHistory => Self::History,
            ToggleEffects
            | NextEffectProfile
            | PreviousEffectProfile
            | SetEffectProfile
            | ToggleEffectsPanel => Self::Effects,
            ToggleFileInfo => Self::FileInfo,
            TogglePageSlider | ToggleHidePageSlider => Self::PageSlider,
            ToggleFilmstrip | ToggleHideFilmstrip => Self::Filmstrip,
            JumpPage => Self::Jump,
            SetBackground | ToggleBackground => Self::Background,
            TokenInspector => Self::Inspector,
            OpenSettings => Self::Settings,
            TogglePageMode | SetSinglePage | SetFacingPages | ToggleReadOrder | SetReadOrder
            | CyclePageModeReverse | ResetPageSettings | ToggleWidePages | ToggleDividePages
            | ToggleSpreadShift | ToggleSingleLastPage => Self::Book,
            ToggleStripMode | ToggleStripOrientation | SetStripOrientation => Self::Strip,
            ToggleSlideshow | PlaySlideshow | PauseSlideshow => Self::Slideshow,
            CommandPalette => Self::Palette,
            QuickOpen => Self::QuickOpen,
            BindingInspector => Self::BindingInspector,
            Fullscreen | MaximizeWindow | FocusReader => Self::Window,
            ToggleLoupe | LoupeOn | LoupeOff | LoupeScaleUp | LoupeScaleDown => Self::Loupe,
            _ => return None,
        })
    }
}

/// Which of a scroll event's two axes to read.
#[derive(Clone, Copy)]
enum Axis {
    Vertical,
    Horizontal,
}

/// Wheel rotation in 120-unit notches' worth of units, positive for a wheel
/// turned away from the user (WheelUp).
///
/// `setting` is the lines a notch scrolls under the user's setting where the
/// platform multiplies by it before GPUI reports the event, which this
/// undoes: a fractional notch from a high-resolution wheel then accumulates
/// like NeeView's raw rotation. Elsewhere a notch is three lines.
pub(super) fn wheel_units(delta: ScrollDelta, setting: Option<u32>) -> f64 {
    axis_units(delta, setting, Axis::Vertical)
}

/// The tilt wheel's rotation, positive for a tilt to the right as Windows
/// reports it. GPUI reports content moving right, which is a tilt left, as
/// positive, so the sign flips.
pub(super) fn tilt_units(delta: ScrollDelta, setting: Option<u32>) -> f64 {
    -axis_units(delta, setting, Axis::Horizontal)
}

fn axis_units(delta: ScrollDelta, setting: Option<u32>, axis: Axis) -> f64 {
    let pick = |x: f32, y: f32| match axis {
        Axis::Vertical => y,
        Axis::Horizontal => x,
    };
    match (delta, setting) {
        (ScrollDelta::Lines(lines), Some(setting)) => {
            // A zero setting turns wheel scrolling off.
            if setting == 0 {
                0.0
            } else {
                f64::from(pick(lines.x, lines.y))
                    * f64::from(lt_core::pan_zoom::WheelNotches::NOTCH)
                    / f64::from(setting)
            }
        }
        (ScrollDelta::Lines(lines), None) => f64::from(pick(lines.x, lines.y)) * UNITS_PER_LINE,
        (ScrollDelta::Pixels(pixels), _) => {
            f64::from(pick(f32::from(pixels.x), f32::from(pixels.y)))
        }
    }
}

/// The key modifiers as the input crate spells them.
pub(super) fn modifiers(modifiers: Modifiers) -> lt_input::Modifiers {
    lt_input::Modifiers {
        ctrl: modifiers.control,
        alt: modifiers.alt,
        shift: modifiers.shift,
        meta: modifiers.platform,
    }
}

pub(super) fn button(button: MouseButton) -> Option<Button> {
    Some(match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
        MouseButton::Navigate(NavigationDirection::Back) => Button::Back,
        MouseButton::Navigate(NavigationDirection::Forward) => Button::Forward,
    })
}

pub(super) fn point(position: gpui_kit::Point<gpui_kit::Pixels>) -> Point {
    Point {
        x: f64::from(f32::from(position.x)),
        y: f64::from(f32::from(position.y)),
    }
}

impl ReaderView {
    /// Tells the reader that `handle` belongs to a text field in its window.
    /// While one has focus it owns typing, navigation and the mouse, and no
    /// viewer binding runs.
    pub fn track_text_input(&mut self, handle: gpui_kit::FocusHandle) {
        self.text_inputs.push(handle);
    }

    /// Whether the reader runs `id` itself. The others reach the application's
    /// [`CommandHost`](super::CommandHost), which runs what it says it does.
    #[must_use]
    pub const fn runs(id: CommandId) -> bool {
        Owner::of(id).is_some()
    }

    /// The router that decides what input means, for reading its keymap.
    pub fn input(&self) -> &InputRouter {
        &self.input
    }

    /// Whether a text field in the window has focus.
    pub(super) fn typing(&self, window: &mut Window, cx: &mut App) -> bool {
        self.scene(window, cx).context.in_text()
    }

    pub(super) fn scene(&self, window: &mut Window, cx: &mut App) -> Scene {
        // The open palette, quick-open and inspector are text fields even
        // while a click inside one has left its field without focus. An
        // input method that is composing in one owns every key.
        let context = if self.palette_composing(window, cx)
            || self.quick_open_composing(window, cx)
            || self.inspector_composing(window, cx)
        {
            lt_input::Context::Composing
        } else if self.palette_open()
            || self.quick_open_open()
            || self.inspector_open()
            || self
                .text_inputs
                .iter()
                .any(|handle| handle.is_focused(window))
        {
            lt_input::Context::TextInput
        } else if self.loupe.is_active() {
            lt_input::Context::ViewerLoupe {
                wheel_scaling: self.loupe.config().is_wheel_scaling_enabled,
            }
        } else {
            lt_input::Context::Viewer
        };
        Scene {
            context,
            book: self.transforms.book.read_order,
            at: self.transforms.now(),
        }
    }

    /// Runs what the router decided, and shows or hides which-key for the
    /// key sequence it now waits in. Returns whether the event is used up.
    pub(super) fn apply_input(
        &mut self,
        outcome: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A chord that waits again waits afresh, with a new time limit.
        if matches!(outcome, Outcome::Pending(_)) {
            self.which_key.shown = None;
        }
        let handled = match outcome {
            Outcome::Run { invocation, times } => {
                // A wheel that completed no notch still ran a binding.
                let mut handled = times == 0;
                for _ in 0..times {
                    handled |= self.dispatch_registered(invocation, window, cx);
                }
                handled
            }
            // A chord that starts, continues or ends a key sequence without
            // completing it belongs to the sequence.
            Outcome::Held | Outcome::AccessKey | Outcome::Pending(_) | Outcome::Cancelled => true,
            Outcome::Captured | Outcome::Unbound => false,
        };
        self.flush_drag_events(window, cx);
        self.sync_which_key(window, cx);
        self.sync_gesture_hud(window, cx);
        handled
    }

    /// Hands a registered command to the dispatcher that owns it. Returns
    /// whether the reader ran it.
    pub fn dispatch_registered(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Whatever the drag has queued is settled first. A command that
        // changes or replaces what a drag moves ends it, keeping its work, so
        // a later Escape cannot put the view back over the command.
        self.flush_drag_events(window, cx);
        let changes_view = Owner::of(command.id()).is_some_and(Owner::changes_view);
        if changes_view {
            // A pinch is zooming the state a command is about to change.
            self.pinch.cancel();
        }
        if changes_view && self.input.end_drag(lt_input::DragCancel::Command) {
            self.flush_drag_events(window, cx);
        }
        let ran = self.run_registered(command, window, cx);
        // The command may have opened an overlay, entered loupe mode or
        // changed the reading order under a gesture in progress.
        self.sync_gesture_hud(window, cx);
        ran
    }

    fn run_registered(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(owner) = Owner::of(command.id()) else {
            // The application runs the book and bookmark commands, and
            // closing itself, for the reader.
            return self.dispatch_hosted(command, window, cx);
        };
        if matches!(
            owner,
            Owner::Cycle | Owner::Stretch | Owner::Book | Owner::Strip | Owner::Loupe
        ) {
            self.pause_slideshow_on_interaction(window, cx);
        }
        match owner {
            Owner::Turn => self.dispatch_turn(command, window, cx),
            Owner::View => self.dispatch_view(command, window, cx),
            Owner::Transform => self.dispatch_transform(command, window, cx),
            Owner::Cycle => {
                // The reader's configured cycle stands in for the registry's
                // default one.
                let command =
                    if command.argument() == Some(Argument::StretchCycle(StretchCycle::ALL)) {
                        command
                            .id()
                            .spec()
                            .invocation(Some(Argument::StretchCycle(self.sizing.preferences.cycle)))
                            .expect("the cycle takes a cycle")
                    } else {
                        command
                    };
                self.dispatch_stretch(command, cx)
            }
            Owner::Stretch => self.dispatch_stretch(command, cx),
            Owner::Sort => self.dispatch_sort(command, window, cx),
            Owner::PageList => self.dispatch_page_list(command, window, cx),
            Owner::History => self.dispatch_history(command, window, cx),
            Owner::Effects => self.dispatch_effects(command, window, cx),
            Owner::FileInfo => self.dispatch_file_info(command, window, cx),
            Owner::PageSlider => self.dispatch_page_slider(command, window, cx),
            Owner::Filmstrip => self.dispatch_filmstrip(command, window, cx),
            Owner::Jump => self.dispatch_jump(command, window, cx),
            Owner::Background => self.dispatch_background(command, cx),
            Owner::Settings => self.dispatch_settings(command, window, cx),
            Owner::Book => self.dispatch_book(command, window, cx),
            Owner::Strip => self.dispatch_strip(command, window, cx),
            Owner::Slideshow => self.dispatch_slideshow(command, window, cx),
            Owner::Palette => {
                self.close_overlays(owner, window, cx);
                self.dispatch_palette(command, window, cx)
            }
            Owner::QuickOpen => {
                self.close_overlays(owner, window, cx);
                self.dispatch_quick_open(command, window, cx)
            }
            Owner::BindingInspector => {
                self.close_overlays(owner, window, cx);
                self.dispatch_inspector(command, window, cx)
            }
            Owner::Window => self.dispatch_window(command, window, cx),
            Owner::Loupe => self.dispatch_loupe(command, window, cx),
            Owner::Inspector => self.dispatch_token_inspector(command, window, cx),
        }
    }

    /// Closes the palette, quick-open and the binding inspector, except the
    /// one `keep` names, so one overlay at a time has the keyboard. Each gives
    /// the keyboard back as it closes, so the next one returns it there too.
    fn close_overlays(&mut self, keep: Owner, window: &mut Window, cx: &mut Context<Self>) {
        if keep != Owner::Palette {
            self.close_palette(window, cx);
        }
        if keep != Owner::QuickOpen {
            self.close_quick_open(window, cx);
        }
        if keep != Owner::BindingInspector {
            self.close_binding_inspector(window, cx);
        }
    }

    /// Queues a registered page turn or jump to an end of the book.
    pub fn dispatch_turn(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.pause_slideshow_on_interaction(window, cx);
        let order = self.transforms.book.read_order;
        let (turn, unit) = match command.id() {
            CommandId::PreviousPage => (Turn::Previous, self.turn_unit),
            CommandId::NextPage => (Turn::Next, self.turn_unit),
            CommandId::PreviousOnePage => (Turn::Previous, TurnUnit::Page),
            CommandId::NextOnePage => (Turn::Next, TurnUnit::Page),
            // The screen edge decides which way these go in this book.
            CommandId::PageLeft | CommandId::PageRight => {
                let direction = if command.id() == CommandId::PageLeft {
                    TurnDirection::Left
                } else {
                    TurnDirection::Right
                };
                let turn = if direction.is_forward(order) {
                    Turn::Next
                } else {
                    Turn::Previous
                };
                (turn, self.turn_unit)
            }
            CommandId::FirstPage | CommandId::LastPage => {
                if self.provisional && command.id() == CommandId::LastPage {
                    return false;
                }
                let Some((_, count)) = self.frame else {
                    return false;
                };
                let index = if command.id() == CommandId::FirstPage {
                    0
                } else {
                    count.get() - 1
                };
                if self.strip.enabled && !self.provisional {
                    self.strip_jump_to(index, window, cx);
                } else {
                    self.queue_navigation(Command::Jump(index, None), window, cx);
                }
                return true;
            }
            _ => return false,
        };
        if self.strip.enabled && !self.provisional {
            self.strip_step(turn, window, cx);
        } else {
            self.queue_navigation(Command::Turn(turn, unit), window, cx);
        }
        true
    }

    /// A key went down: the keymap decides, and keys it does not bind fall
    /// through to the reader's other handlers. Returns whether it was used up.
    pub(super) fn keymap_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Ok(chord) =
            Chord::from_event(modifiers(event.keystroke.modifiers), &event.keystroke.key)
        else {
            return false;
        };
        let scene = self.scene(window, cx);
        let outcome = self.input.key(scene, chord, event.is_held);
        // An overlay this key opens ignores the key's own repeats.
        self.binding_inspector.pressing = Some(event.keystroke.key.clone());
        let handled = self.apply_input(outcome, window, cx);
        self.binding_inspector.pressing = None;
        handled
    }

    pub(super) fn button_pressed(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(button) = button(event.button) else {
            return;
        };
        // A mouse press sets the window's input modality to the mouse before
        // it is dispatched, so a left press under touch modality is the one
        // GPUI synthesizes for a recognised tap, and only that. It is spent
        // on its release without touching the mouse's state.
        self.touch_press = button == Button::Left && window.last_input_was_touch();
        if self.touch_press {
            let scene = self.scene(window, cx);
            if scene.context.in_viewer() {
                self.focus.focus(window, cx);
                self.pause_slideshow_on_interaction(window, cx);
            }
            return;
        }
        self.drag_pan_remainder = DevicePoint::default();
        let scene = self.scene(window, cx);
        if scene.context.in_viewer() {
            // A click on the page puts the keyboard there, as NeeView does.
            self.focus.focus(window, cx);
            self.pause_slideshow_on_interaction(window, cx);
        }
        let logical = point(event.position);
        let scale = f64::from(window.scale_factor());
        let device = DevicePoint::new(logical.x * scale, logical.y * scale);
        let captured = (self.input.captures_mouse_press() || self.input.drag_in_progress())
            && !scene.context.in_text();
        let outcome = self.input.press(
            scene,
            button,
            logical,
            modifiers(event.modifiers),
            event.click_count,
        );
        if self.apply_input(outcome, window, cx) || captured {
            self.loupe.cancel_hold();
            cx.stop_propagation();
        } else if scene.context == lt_input::Context::Viewer && button == Button::Left {
            self.arm_hold_loupe(button, logical, device, window, cx);
        }
    }

    pub(super) fn button_released(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(button) = button(event.button) else {
            return;
        };
        if button == Button::Left && std::mem::take(&mut self.touch_press) {
            self.touch_tapped(event, window, cx);
            return;
        }
        if self.input.held().contains(button) {
            self.drag_pan_remainder = DevicePoint::default();
        }
        self.loupe.cancel_hold();
        let was_hold = self.loupe.is_mouse_hold();
        let scene = self.scene(window, cx);
        let outcome = self.input.release_at(
            scene,
            button,
            modifiers(event.modifiers),
            Some(point(event.position)),
        );
        if was_hold {
            if !self.input.held().contains(Button::Left) {
                self.exit_loupe(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.apply_input(outcome, window, cx) {
            cx.stop_propagation();
        }
    }

    /// The release of the press GPUI synthesizes for a recognised touch tap:
    /// the tap runs its zone's binding. Mouse state is never touched, so a
    /// physical button held across the tap still clicks when it comes up, and
    /// the tap's `click_count`, which GPUI raises for quick taps, never makes
    /// a mouse double click.
    ///
    /// GPUI's synthesized press and release both carry the lift position, and
    /// it checks its touch slop only on `Moved`, so a finger that lands and
    /// lifts far away with no move between still reads as a tap. The unclaimed
    /// `TouchDragEvent::Started` carries the real start, kept in
    /// `touch_origin`; a lift without an observed start (such as across window
    /// deactivation) or beyond NeeView's `Touch.GestureMinimumDistance` from it
    /// is no tap.
    ///
    /// Only backends that emit `TouchEvent` reach this. Verified emitters in the
    /// GPUI this builds on are iOS and the web; macOS reports trackpad pinch and
    /// scroll phases, not touches. Where the platform supplies a touch screen
    /// as an emulated mouse click (Wayland, X11 and Windows do not emit
    /// `TouchEvent`), that click keeps its `LeftClick` binding and no zone
    /// runs. A native Windows touch tap needs upstream `gpui-fast-windows`
    /// support, tracked as a follow-up.
    fn touch_tapped(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(origin) = self.touch_origin.take() else {
            return;
        };
        let scene = self.scene(window, cx);
        // The page area leaves out the toolbar, the slider, the filmstrip and
        // docked panels, so a tap on those is never a zone tap.
        let scale = f64::from(window.scale_factor());
        let page = self.viewport_rect(window);
        let area = TapArea {
            left: page.min.x / scale,
            top: page.min.y / scale,
            width: page.width() / scale,
            height: page.height() / scale,
        };
        let outcome = self.input.touch_tap(
            scene,
            modifiers(window.modifiers()),
            Some(origin),
            point(event.position),
            area,
        );
        if self.apply_input(outcome, window, cx) {
            cx.stop_propagation();
        }
    }

    /// A button came up with the pointer off the page. A gesture that began
    /// on the page still ends at the release.
    pub(super) fn button_released_away(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A synthesized touch release away from the page is no tap.
        if event.button == MouseButton::Left && std::mem::take(&mut self.touch_press) {
            return;
        }
        self.loupe.cancel_hold();
        if let Some(button) = button(event.button)
            && self.input.held().contains(button)
        {
            self.drag_pan_remainder = DevicePoint::default();
            let scene = self.scene(window, cx);
            let outcome =
                self.input
                    .release_elsewhere_at(scene, button, Some(point(event.position)));
            self.apply_input(outcome, window, cx);
            if outcome.consumed() {
                cx.stop_propagation();
            }
        }
        if self.loupe.is_mouse_hold() && !self.input.held().contains(Button::Left) {
            self.exit_loupe(window, cx);
        }
    }

    /// Whether a press is the one GPUI synthesizes for a recognised tap, wherever
    /// it lands: on docked chrome too, where the page never sees it, so the
    /// release GPUI sends with it is never taken for a physical button's. The
    /// pair is dispatched in one go, so the mark ends with it.
    fn classify_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.touch_press = event.button == MouseButton::Left && window.last_input_was_touch();
        if self.touch_press {
            let reader = cx.entity().downgrade();
            window.defer(cx, move |_, cx| {
                let _ = reader.update(cx, |reader, _| {
                    reader.touch_press = false;
                    reader.touch_origin = None;
                    reader.touch_down_on_page = None;
                });
            });
        }
    }

    /// Follow presses that began on the page when the pointer crosses chrome,
    /// and give a captured gesture first chance at presses and wheel turns.
    pub(super) fn reader_pointer_tracker(&self, cx: &Context<Self>) -> impl IntoElement {
        let reader = cx.entity().downgrade();
        canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let pressed = reader.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = pressed.update(cx, |reader, cx| {
                            reader.classify_press(event, window, cx);
                            // A second button ends a drag that began on the page
                            // even over chrome. A synthesized touch tap is no
                            // second button.
                            if reader.input.captures_mouse_press()
                                || (reader.input.drag_in_progress() && !reader.touch_press)
                            {
                                reader.button_pressed(event, window, cx);
                            }
                        });
                    }
                });
                // A touch's real start, which only this event carries. It is
                // left unclaimed, so the touch stays a tap candidate.
                let started = reader.clone();
                window.on_mouse_event(move |event: &TouchDragEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = started.update(cx, |reader, _| match event.phase {
                            TouchPhase::Started => {
                                // A fresh touch is no pre-deactivation touch, and
                                // must hit the unoccluded page hitbox during
                                // Bubble to become hold-eligible.
                                reader.touch_stale = false;
                                reader.touch_origin = Some(point(event.start_position));
                                reader.touch_down_on_page = Some(false);
                            }
                            TouchPhase::Ended | TouchPhase::Cancelled => {
                                reader.touch_down_on_page = None;
                            }
                            TouchPhase::Moved => {}
                        });
                    }
                });
                // The later phases of a touch hold that started on the page,
                // wherever the finger goes: the window sees them even off the
                // page, as the mouse tracker below does for a held button. The
                // start itself is the page's own, in `touch_hold_target`.
                let long_pressed = reader.clone();
                window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        if event.phase == TouchPhase::Started {
                            let finish = long_pressed.clone();
                            window.defer(cx, move |_, cx| {
                                let _ = finish.update(cx, |reader, _| {
                                    reader.touch_down_on_page = None;
                                });
                            });
                        } else {
                            let _ = long_pressed.update(cx, |reader, cx| {
                                reader.touch_long_pressed(event, window, cx);
                            });
                        }
                    }
                });
                let scrolled = reader.clone();
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = scrolled.update(cx, |reader, cx| {
                            if reader.input.captures_mouse_press() && !reader.typing(window, cx) {
                                reader.scroll_wheel(event, window, cx);
                                cx.stop_propagation();
                            }
                        });
                    }
                });
                // A pinch the page accepted is followed here, wherever the
                // pointer goes, so it never loses a delta over chrome.
                let pinched = reader.clone();
                window.on_mouse_event(move |event: &PinchEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = pinched.update(cx, |reader, cx| {
                            reader.pinch_gesture(event, window, cx);
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = reader.update(cx, |reader, cx| {
                            reader.held_pointer_moved(event, window, cx);
                        });
                    }
                });
            },
        )
    }

    /// Loupe hover only follows the pointer while it is over the page.
    pub(super) fn viewport_pointer_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let logical = point(event.position);
        let scale = f64::from(window.scale_factor());
        let device = DevicePoint::new(logical.x * scale, logical.y * scale);
        // A finger holds a touch loupe; the mouse does not steer it.
        if !self.loupe.is_touch_hold() && self.loupe.note_pointer(device) {
            cx.notify();
        }
    }

    fn held_pointer_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.input.held().is_empty() {
            return;
        }
        let logical = point(event.position);
        let pressed = event.pressed_button.and_then(button);
        let context = self.scene(window, cx).context;
        self.input
            .pointer_moved(context, logical, modifiers(event.modifiers), pressed);
        self.flush_drag_events(window, cx);
        self.sync_gesture_hud(window, cx);
        if pressed.is_none() {
            self.loupe.cancel_hold();
            if self.loupe.is_mouse_hold() {
                self.exit_loupe(window, cx);
            }
        } else {
            self.loupe.cancel_moved_hold(logical);
        }
    }

    /// The wheel: each axis is a trigger of its own, and what is bound to it
    /// runs once per notch. A turn nothing is bound to belongs to someone else.
    pub(super) fn scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scene = self.scene(window, cx);
        let setting = lt_platform::wheel_scroll_lines();
        let tilt_setting = lt_platform::wheel_scroll_chars();
        let modifiers = modifiers(event.modifiers);
        let vertical = wheel_units(event.delta, setting);
        let horizontal = tilt_units(event.delta, tilt_setting);
        let plain_strip = self.strip.enabled
            && scene.context == lt_input::Context::Viewer
            && modifiers == lt_input::Modifiers::default()
            && self.input.held().is_empty();
        let mut handled = false;
        let mut strip = [0.0; 2];
        let mut unbound = [false; 2];
        let mut ran = false;
        for (axis, units) in [vertical, horizontal].into_iter().enumerate() {
            if units == 0.0 {
                continue;
            }
            let is_horizontal = axis == 1;
            let wheel = match (is_horizontal, units > 0.0) {
                (false, true) => Wheel::Up,
                (false, false) => Wheel::Down,
                (true, true) => Wheel::Right,
                (true, false) => Wheel::Left,
            };
            let trigger = Trigger::Mouse(MouseTrigger {
                modifiers,
                held: self.input.held(),
                action: MouseAction::Wheel(wheel),
            });
            let binding = self.input.keymap().lookup(&trigger).copied();
            unbound[axis] = binding.is_none();
            let continuous = plain_strip
                && binding.map_or(is_horizontal, |binding| {
                    !self.input.keymap().is_overridden(binding.slot)
                });
            let outcome = self.input.wheel(scene, modifiers, is_horizontal, units);
            if continuous {
                let reversed = match (binding, outcome) {
                    (Some(binding), Outcome::Run { invocation, .. }) => {
                        binding.invocation.id() != invocation.id()
                            || binding.invocation.argument() != invocation.argument()
                    }
                    _ => false,
                };
                strip[axis] = if reversed { -units } else { units };
                self.sync_which_key(window, cx);
            } else {
                let applied = self.apply_input(outcome, window, cx);
                handled |= applied;
                if matches!(outcome, Outcome::Run { times, .. } if times > 0) && applied {
                    ran = true;
                    self.drag_pan_remainder = DevicePoint::default();
                }
            }
        }
        handled |= self.strip_wheel(strip[0], strip[1], window, cx);
        handled |= self.precision_pan(event, scene, unbound, ran, window, cx);
        self.sync_gesture_hud(window, cx);
        if handled {
            self.loupe.cancel_hold();
            cx.stop_propagation();
        }
    }

    /// Runs the default wheel binding for `notches`, positive for WheelUp.
    #[cfg(test)]
    pub(super) fn wheel_notches(
        &mut self,
        notches: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scene = self.scene(window, cx);
        let outcome = self.input.wheel(
            scene,
            lt_input::Modifiers::default(),
            false,
            f64::from(notches) * NOTCH_UNITS,
        );
        self.apply_input(outcome, window, cx);
    }
}
