//! Magnifying glass (loupe) mode in the reader: hold-to-zoom long-press timer,
//! pointer pan tracking, wheel/command scaling, upper-right `×` OSD indicator
//! and clean snap-back without altering the page's underlying zoom or pan.

use gpui_kit::{
    Context, DispatchPhase, FontWeight, HitboxBehavior, Hsla, InteractiveElement as _, IntoElement,
    LongPressEvent, ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, Task,
    TouchPhase, Window, canvas, div, px,
};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::{
    geom::{Point, Rect},
    loupe::{LoupeActivation, LoupeConfig, LoupeState, LoupeTransform},
};
use lt_input::{Button, mouse::MINIMUM_DRAG_DISTANCE};

use super::{ReaderView, theme};

/// Gap between the upper-right loupe badge and the toolbar / right edge, in
/// logical pixels.
const INDICATOR_MARGIN: f32 = 12.0;

/// A mouse press waiting for `Mouse.LongButtonDownTime` to activate hold-to-zoom.
#[derive(Clone, Copy, Debug)]
struct PendingHold {
    button: Button,
    /// Where the button went down, in logical pixels, for drag-distance cancellation.
    logical_start: lt_input::mouse::Point,
    /// Where the button went down, in device pixels, as fallback anchor.
    device_start: Point,
    serial: u64,
}

/// Reader-owned controller for loupe state, hold-to-zoom timer and layout metrics.
pub(super) struct LoupeController {
    config: LoupeConfig,
    state: LoupeState,
    pending: Option<PendingHold>,
    hold_serial: u64,
    /// Pending long-press activation task. Dropping cancels the timer cleanly.
    hold_timer: Option<Task<()>>,
    /// Most recent pointer position observed over the reader in device pixels.
    last_pointer: Option<Point>,
    /// Most recent canvas bounds in device pixels.
    last_viewport: Option<Rect>,
    /// The active hold-to-zoom loupe belongs to a touch long press, not to a
    /// held mouse button. Only meaningful while `state.is_hold()`; every entry
    /// resets it, so a stale value never outlives its loupe.
    touch_hold: bool,
}

impl LoupeController {
    pub fn new(config: LoupeConfig) -> Self {
        let state = LoupeState::new(&config);
        Self {
            config,
            state,
            pending: None,
            hold_serial: 0,
            hold_timer: None,
            last_pointer: None,
            last_viewport: None,
            touch_hold: false,
        }
    }

    pub const fn config(&self) -> &LoupeConfig {
        &self.config
    }

    pub const fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Whether the active loupe is a hold-to-zoom loupe held by a mouse button.
    /// A touch hold ends with the finger, never with a button release.
    pub const fn is_mouse_hold(&self) -> bool {
        self.state.is_hold() && !self.touch_hold
    }

    /// Whether the active loupe is a hold-to-zoom loupe held by a finger.
    pub const fn is_touch_hold(&self) -> bool {
        self.state.is_hold() && self.touch_hold
    }

    /// Whether the active loupe is a hold-to-zoom loupe of either source.
    pub const fn is_hold(&self) -> bool {
        self.state.is_hold()
    }

    #[cfg(test)]
    pub const fn scale(&self) -> f64 {
        self.state.scale()
    }

    #[cfg(test)]
    pub const fn has_pending_timer(&self) -> bool {
        self.hold_timer.is_some()
    }

    /// Formats the `×` indicator text when visible (`is_active && is_visible_loupe_info`).
    pub fn indicator_text(&self) -> Option<String> {
        self.state
            .should_show_indicator(&self.config)
            .then(|| self.state.format_indicator())
    }

    /// Records the current render canvas so toggled or hold-to-zoom entry knows
    /// the live viewport bounds.
    pub fn record_layout(&mut self, viewport: Rect) {
        self.last_viewport = Some(viewport);
    }

    /// Computes the active loupe overlay transform for rendering.
    pub fn transform(&self, viewport: Rect, base_display_scale: f64) -> Option<LoupeTransform> {
        self.state
            .transform(&self.config, viewport, base_display_scale)
    }

    /// Applies updated live settings from `[Loupe]` or `[Mouse]`. Returns
    /// whether disabling hold-to-zoom exited an active hold.
    pub fn set_config(&mut self, config: LoupeConfig) -> bool {
        self.config = config;
        self.state.on_config_changed(&self.config);
        if !self.config.hold_to_zoom_enabled() {
            // Turning hold-to-zoom off ends a hold in progress, whichever
            // input holds it; GPUI still delivers a claimed touch's later
            // phases, which then find nothing to do.
            self.cancel_hold();
            if self.state.is_hold() {
                return self.exit();
            }
        }
        false
    }

    /// Cancels any pending hold-to-zoom timer without changing active loupe state.
    pub fn cancel_hold(&mut self) {
        self.pending = None;
        self.hold_timer = None;
    }

    /// Cancels a pending long press when held motion passes the drag threshold.
    pub fn cancel_moved_hold(&mut self, logical: lt_input::mouse::Point) {
        if let Some(pending) = self.pending
            && ((logical.x - pending.logical_start.x).abs() > MINIMUM_DRAG_DISTANCE
                || (logical.y - pending.logical_start.y).abs() > MINIMUM_DRAG_DISTANCE)
        {
            self.cancel_hold();
        }
    }

    /// Tracks the pointer over the viewport and pans the active loupe.
    pub fn note_pointer(&mut self, device: Point) -> bool {
        self.last_pointer = Some(device);
        self.state.move_pointer(device)
    }

    /// Exits loupe mode when `is_reset_by_page_changed` is enabled, and clears
    /// any pending long-press timer.
    pub fn on_page_changed(&mut self) -> bool {
        self.cancel_hold();
        self.state.on_page_changed(&self.config)
    }

    /// Exits loupe mode cleanly and drops any pending long-press timer.
    pub fn exit(&mut self) -> bool {
        self.cancel_hold();
        self.state.exit()
    }
}

impl ReaderView {
    /// Whether magnifying glass (loupe) mode is currently active.
    #[must_use]
    pub const fn loupe_active(&self) -> bool {
        self.loupe.is_active()
    }

    /// Current loupe magnification badge text (e.g., `×2.0`) if visible.
    #[must_use]
    pub fn loupe_indicator_text(&self) -> Option<String> {
        self.loupe.indicator_text()
    }

    /// Updates live loupe and mouse long-press configuration.
    pub fn set_loupe_config(
        &mut self,
        config: LoupeConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.loupe.set_config(config) {
            self.restate_palette(window, cx);
        }
        cx.notify();
    }

    /// Dispatches `view.loupe.toggle`, `view.loupe.on`, `view.loupe.off`,
    /// `view.loupe.zoom.in` and `view.loupe.zoom.out`.
    pub fn dispatch_loupe(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.strip.enabled {
            return false;
        }
        let changed = match (command.id(), command.argument()) {
            (CommandId::ToggleLoupe, Some(Argument::Toggle(mode))) => {
                let target = match mode {
                    ToggleMode::Toggle => !self.loupe.is_active(),
                    ToggleMode::On => true,
                    ToggleMode::Off => false,
                };
                if target {
                    !self.loupe.is_active()
                        && self.enter_loupe(LoupeActivation::Toggle, None, window)
                } else {
                    self.loupe.exit()
                }
            }
            (CommandId::LoupeOn, _) => {
                !self.loupe.is_active() && self.enter_loupe(LoupeActivation::Toggle, None, window)
            }
            (CommandId::LoupeOff, _) => self.loupe.exit(),
            (CommandId::LoupeScaleUp, _) => self.loupe.state.scale_up(&self.loupe.config, 1),
            (CommandId::LoupeScaleDown, _) => self.loupe.state.scale_down(&self.loupe.config, 1),
            _ => return false,
        };
        if changed {
            self.restate_palette(window, cx);
            cx.notify();
        }
        // Entering loupe mode ends a gesture in progress, whoever called.
        self.sync_gesture_hud(window, cx);
        true
    }

    /// Arms a hold-to-zoom long-press timer when the primary (left) mouse button
    /// goes down over the page and `Mouse.LongButtonDownMode` is `Loupe`.
    pub(super) fn arm_hold_loupe(
        &mut self,
        button: Button,
        logical: lt_input::mouse::Point,
        device: Point,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loupe.last_pointer = Some(device);
        if self.strip.enabled
            || button != Button::Left
            || self.loupe.is_active()
            || !self.loupe.config.hold_to_zoom_enabled()
            || !self.frame_drawable
            || self.visible.is_empty()
        {
            return;
        }
        self.loupe.hold_serial = self.loupe.hold_serial.wrapping_add(1);
        let serial = self.loupe.hold_serial;
        self.loupe.pending = Some(PendingHold {
            button,
            logical_start: logical,
            device_start: device,
            serial,
        });
        let delay = self.loupe.config.long_button_down_duration();
        let timer = cx.background_executor().timer(delay);
        self.loupe.hold_timer = Some(cx.spawn_in(window, async move |reader, cx| {
            timer.await;
            let _ = reader.update_in(cx, |reader, window, cx| {
                reader.activate_hold_loupe(serial, window, cx);
            });
        }));
    }

    fn activate_hold_loupe(&mut self, serial: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.loupe.pending.filter(|p| p.serial == serial) else {
            return;
        };
        self.loupe.cancel_hold();
        if !self.loupe.config.hold_to_zoom_enabled()
            || !self.input.held().contains(pending.button)
            || self.typing(window, cx)
            || !self.frame_drawable
            || self.visible.is_empty()
        {
            return;
        }
        // Disarm the pending click so releasing the held button snaps cleanly
        // back to the normal view without turning the page.
        self.input.cancel_click();
        let anchor = self.loupe.last_pointer.unwrap_or(pending.device_start);
        if self.enter_loupe(LoupeActivation::Hold, Some(anchor), window) {
            self.restate_palette(window, cx);
            cx.notify();
        }
    }

    fn enter_loupe(
        &mut self,
        activation: LoupeActivation,
        anchor: Option<Point>,
        window: &Window,
    ) -> bool {
        if self.strip.enabled || !self.frame_drawable || self.visible.is_empty() {
            return false;
        }
        self.loupe.cancel_hold();
        let viewport = self
            .loupe
            .last_viewport
            .unwrap_or_else(|| self.viewport_rect(window));
        let cursor = anchor
            .or(self.loupe.last_pointer)
            .unwrap_or_else(|| viewport.center());
        self.loupe.touch_hold = false;
        self.loupe
            .state
            .enter(&self.loupe.config, activation, cursor, viewport);
        true
    }

    /// A touch long press, which GPUI recognises with its own hold time, not
    /// `Mouse.LongButtonDownTime`. A long press that started on the page
    /// enters hold-to-zoom at the finger and claims the gesture, so GPUI
    /// delivers its `Moved`, `Ended` and `Cancelled` phases, wherever the
    /// finger goes, to this view alone until it lifts. It never touches taps,
    /// pinch or scroll, which GPUI resolves as other gestures, and it never
    /// ends a mouse or toggled loupe.
    ///
    /// Like `touch_tapped`, this only fires on backends that emit touch events
    /// (iOS and the web); where a touch screen is an emulated mouse, a hold is
    /// a held left button and arms the mouse timer instead.
    pub(super) fn touch_long_pressed(
        &mut self,
        event: &LongPressEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.phase {
            TouchPhase::Moved if self.loupe.is_touch_hold() => {
                let scale = f64::from(window.scale_factor());
                let logical = super::input::point(event.position);
                let device = Point::new(logical.x * scale, logical.y * scale);
                self.loupe.note_pointer(device);
                cx.stop_propagation();
                cx.notify();
            }
            TouchPhase::Ended | TouchPhase::Cancelled if self.loupe.is_touch_hold() => {
                self.touch_down_on_page = None;
                self.exit_loupe(window, cx);
                cx.stop_propagation();
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.touch_down_on_page = None;
            }
            _ => {}
        }
    }

    /// The page area's own hitbox for a long press's start. GPUI hit-tests a
    /// long press at where the touch began, so chrome that occludes the page,
    /// such as the revealed overlay page slider, never reaches this listener.
    /// Page eligibility is also recorded at `TouchDragEvent::Started` so chrome
    /// that auto-hides before the long-press deadline cannot uncover a touch
    /// that began on it.
    pub(super) fn touch_hold_target(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let reader = cx.entity().downgrade();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                let down_reader = reader.clone();
                let down_hitbox = hitbox.clone();
                window.on_mouse_event(
                    move |event: &gpui_kit::TouchDragEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble
                            && event.phase == TouchPhase::Started
                            && down_hitbox.is_hovered_at(event.start_position, window)
                        {
                            let _ = down_reader.update(cx, |reader, _| {
                                reader.touch_down_on_page = Some(true);
                            });
                        }
                    },
                );
                window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && event.phase == TouchPhase::Started
                        && hitbox.is_hovered_at(event.start_position, window)
                    {
                        let _ = reader.update(cx, |reader, cx| {
                            reader.start_touch_hold(event, window, cx);
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }

    fn start_touch_hold(
        &mut self,
        event: &LongPressEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.default_prevented()
            || !window.is_window_active()
            || self.touch_stale
            || self.touch_down_on_page == Some(false)
            || self.loupe.is_active()
            || self.strip.enabled
            || !self.loupe.config.hold_to_zoom_enabled()
            || !self.frame_drawable
            || self.visible.is_empty()
            || !self.on_page(event.start_position, window)
            || self.scene(window, cx).context != lt_input::Context::Viewer
        {
            return;
        }
        let scale = f64::from(window.scale_factor());
        let logical = super::input::point(event.position);
        let device = Point::new(logical.x * scale, logical.y * scale);
        self.loupe.cancel_hold();
        self.touch_origin = None;
        self.loupe.last_pointer = Some(device);
        if !self.enter_loupe(LoupeActivation::Hold, Some(device), window) {
            return;
        }
        self.loupe.touch_hold = true;
        window.capture_long_press(&cx.entity());
        window.prevent_default();
        self.focus.focus(window, cx);
        self.pause_slideshow_on_interaction(window, cx);
        self.restate_palette(window, cx);
        self.sync_gesture_hud(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// Exits loupe mode cleanly and updates any open palette.
    pub(super) fn exit_loupe(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.loupe.exit() {
            self.restate_palette(window, cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Escape cancels any pending hold-to-zoom timer and exits loupe mode when
    /// `Loupe.IsEscapeKeyEnabled` is true. Returns whether Escape was consumed.
    pub(super) fn escape_loupe(
        &mut self,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !held {
            self.loupe.cancel_hold();
        }
        if !self.loupe.is_active() || !self.loupe.config.is_escape_key_enabled {
            return false;
        }
        if !held && self.loupe.state.on_escape(&self.loupe.config) {
            self.restate_palette(window, cx);
            cx.notify();
        }
        true
    }

    /// Renders the upper-right `×` magnification badge (NeeView's `LoupeInfo`)
    /// using the reader theme's OSD tokens when loupe is active and visible.
    pub(super) fn loupe_indicator(
        &self,
        ink: Hsla,
        surface: Hsla,
        toolbar_height: f32,
    ) -> Option<impl IntoElement + use<>> {
        let text = self.loupe.indicator_text()?;
        let label = format!("Loupe {text}");
        Some(loupe_badge(&text, &label, ink, surface, toolbar_height))
    }
}

/// Upper-right magnification indicator pill painted with the reader's OSD tokens.
fn loupe_badge(
    text: &str,
    label: &str,
    ink: Hsla,
    surface: Hsla,
    toolbar_height: f32,
) -> impl IntoElement + use<> {
    div()
        .id("loupe-info")
        .role(Role::Status)
        .aria_label(label.to_owned())
        .absolute()
        .top(px(toolbar_height + INDICATOR_MARGIN))
        .right(px(INDICATOR_MARGIN))
        .h(px(30.0))
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(surface)
        .text_color(ink)
        .border_1()
        .border_color(ink.opacity(theme::alpha::RULE))
        .text_size(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.to_owned())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{
        Element as _, LongPressEvent, Modifiers, MouseButton, Role, ScrollDelta, ScrollEvent,
        TestApp, TestAppWindow, TouchEvent, TouchId, TouchPhase, point, px,
    };
    use lt_command::{
        Argument, CommandId, DisabledReason, InputScheme, InputSettings, PageReadOrder, Preset,
        ToggleMode,
    };
    use lt_core::loupe::{LongButtonDownMode, LoupeConfig};
    use lt_input::{InputRouter, Overrides};
    use lt_settings::native::{
        NativeSettings,
        catalog::{self, SettingValue},
    };
    use lt_theme::{BackgroundMode, ColorToken};

    use super::*;
    use crate::reader::{
        ReaderOptions, ReaderView,
        palette::Unavailable,
        settings::SettingsModel,
        tests::{indices, page, picture},
        theme::chrome_contrast::{BUILT_INS, contrast, over, theme},
    };

    const CANVAS: (f32, f32) = (320.0, 260.0);

    fn at(x: f32, y: f32) -> gpui_kit::Point<gpui_kit::Pixels> {
        point(px(x), px(y))
    }

    fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
    }

    fn open(app: &mut TestApp, options: ReaderOptions) -> TestAppWindow<ReaderView> {
        app.update(|cx| cx.set_reduce_motion(true));
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_options(
                "Loupe".into(),
                options,
                || Ok((5.try_into().unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        });
        window.update(|_, window, _| window.activate_window());
        settle(app, &mut window);
        window
    }

    fn notch_lines() -> f32 {
        lt_platform::wheel_scroll_lines()
            .and_then(|lines| u16::try_from(lines).ok())
            .map_or(3.0, f32::from)
    }

    fn wheel(window: &mut TestAppWindow<ReaderView>, notches: f32) {
        window.simulate_event(ScrollEvent {
            position: at(CANVAS.0, CANVAS.1),
            delta: ScrollDelta::Lines(point(0.0, notches * notch_lines())),
            modifiers: Modifiers::default(),
            touch_phase: gpui_kit::TouchPhase::Moved,
            source: gpui_kit::ScrollSource::Pointer,
        });
    }

    #[test]
    fn hold_to_zoom_enters_pans_scales_and_restores_underlying_transform_on_release() {
        let mut app = TestApp::new();
        let options = ReaderOptions {
            loupe: LoupeConfig {
                long_button_down_time_ms: 100.0,
                default_scale: 2.0,
                scale_step: 1.0,
                speed: 1.5,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = open(&mut app, options);

        // Apply a non-default underlying zoom and pan before entering loupe.
        let zoom_in = CommandId::ZoomIn.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_view(zoom_in, window, cx)));
        window.draw();
        let before_manual = window.read(|view, _| view.transforms.manual);
        let before_page = window.read(|view, _| indices(view));
        assert!(before_manual.scale() > 1.0);

        // Press and hold past the configured delay.
        window.simulate_mouse_down(at(CANVAS.0, CANVAS.1), MouseButton::Left);
        assert!(!window.read(|view, _| view.loupe_active()));
        assert!(window.read(|view, _| view.loupe.has_pending_timer()));

        // Just before the delay expires, loupe must not activate yet.
        app.advance_clock(Duration::from_millis(99));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));

        // Advancing past the delay activates hold-to-zoom loupe.
        app.advance_clock(Duration::from_millis(10));
        settle(&mut app, &mut window);
        assert!(window.read(|view, _| view.loupe_active()));
        assert!(window.read(|view, _| view.loupe.is_hold()));
        assert_eq!(
            window.read(|view, _| view.loupe_indicator_text()),
            Some("×2.0".to_owned())
        );

        // Pointer motion pans the magnified view without touching underlying manual offset.
        window.simulate_event(gpui_kit::MouseMoveEvent {
            position: at(CANVAS.0 + 30.0, CANVAS.1 - 20.0),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        window.draw();
        let active_transform = window.read(|view, _| {
            let vp = view.loupe.last_viewport.unwrap();
            view.loupe.transform(vp, 1.0).unwrap()
        });
        assert_ne!(active_transform.translation, Point::default());
        assert_eq!(window.read(|view, _| view.transforms.manual), before_manual);

        // Wheel up while holding scales magnification live instead of turning/stretching pages.
        wheel(&mut window, 1.0);
        window.draw();
        assert_eq!(window.read(|view, _| view.loupe.scale()), 3.0);
        assert_eq!(
            window.read(|view, _| view.loupe_indicator_text()),
            Some("×3.0".to_owned())
        );
        assert_eq!(window.read(|view, _| indices(view)), before_page);

        // Releasing the button snaps back cleanly without turning a page or altering zoom/pan.
        window.simulate_mouse_up(at(CANVAS.0 + 30.0, CANVAS.1 - 20.0), MouseButton::Left);
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        assert_eq!(window.read(|view, _| view.loupe_indicator_text()), None);
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        assert_eq!(window.read(|view, _| view.transforms.manual), before_manual);
        assert_eq!(
            window.read(|view, _| indices(view)),
            before_page,
            "releasing hold-to-zoom must not fire a stray LeftClick page turn"
        );
    }

    #[test]
    fn a_move_without_the_button_cancels_pending_and_active_hold_loupe() {
        let mut app = TestApp::new();
        let settings = lt_command::InputSettings {
            preset: lt_command::Preset {
                scheme: lt_command::InputScheme::TypeB,
                ..lt_command::Preset::default()
            },
            ..lt_command::InputSettings::default()
        };
        let mut window = open(
            &mut app,
            ReaderOptions {
                loupe: LoupeConfig {
                    long_button_down_time_ms: 100.0,
                    ..LoupeConfig::default()
                },
                input: InputRouter::new(settings, &Overrides::new(settings.preset)).unwrap(),
                ..ReaderOptions::default()
            },
        );
        let start = at(CANVAS.0, CANVAS.1);
        let nearby = start + point(px(1.0), px(-1.0));
        window.simulate_mouse_down(start, MouseButton::Left);
        assert!(window.read(|view, _| view.loupe.has_pending_timer()));
        window.simulate_mouse_move(nearby);
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        app.advance_clock(Duration::from_millis(150));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        window.simulate_mouse_up(nearby, MouseButton::Left);
        settle(&mut app, &mut window);
        assert_eq!(window.read(|view, _| indices(view)), [0]);

        window.simulate_mouse_down(start, MouseButton::Left);
        app.advance_clock(Duration::from_millis(150));
        settle(&mut app, &mut window);
        assert!(window.read(|view, _| view.loupe.is_hold()));
        window.simulate_mouse_move(nearby);
        assert!(!window.read(|view, _| view.loupe_active()));
        assert!(window.read(|view, _| view.input.held().is_empty()));
        wheel(&mut window, -1.0);
        settle(&mut app, &mut window);
        assert_eq!(
            window.read(|view, _| indices(view)),
            [1],
            "the plain wheel turns"
        );
    }

    #[test]
    fn dragging_or_short_click_cancels_long_press_timer_without_leaking() {
        let mut app = TestApp::new();
        let options = ReaderOptions {
            loupe: LoupeConfig {
                long_button_down_time_ms: 100.0,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = open(&mut app, options);

        // Dragging past MINIMUM_DRAG_DISTANCE cancels the pending timer.
        window.simulate_mouse_down(at(CANVAS.0, CANVAS.1), MouseButton::Left);
        assert!(window.read(|view, _| view.loupe.has_pending_timer()));
        window.simulate_event(gpui_kit::MouseMoveEvent {
            position: at(CANVAS.0 + 25.0, CANVAS.1),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        app.advance_clock(Duration::from_millis(150));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        window.simulate_mouse_up(at(CANVAS.0 + 25.0, CANVAS.1), MouseButton::Left);

        // Short click cancels timer and still turns the page normally.
        let before = window.read(|view, _| indices(view));
        window.simulate_mouse_down(at(CANVAS.0, CANVAS.1), MouseButton::Left);
        window.simulate_mouse_up(at(CANVAS.0, CANVAS.1), MouseButton::Left);
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        assert_ne!(window.read(|view, _| indices(view)), before);

        // With LongButtonDownMode::None, pressing never arms a timer.
        window.update(|view, window, cx| {
            view.set_loupe_config(
                LoupeConfig {
                    long_button_down_mode: LongButtonDownMode::None,
                    long_button_down_time_ms: 20.0,
                    ..LoupeConfig::default()
                },
                window,
                cx,
            );
        });
        window.simulate_mouse_down(at(CANVAS.0, CANVAS.1), MouseButton::Left);
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        window.simulate_mouse_up(at(CANVAS.0, CANVAS.1), MouseButton::Left);
    }

    #[test]
    fn toggle_commands_escape_page_change_and_wheel_preemption_work_end_to_end() {
        let mut app = TestApp::new();
        let type_b = InputRouter::new(
            InputSettings {
                preset: Preset {
                    scheme: InputScheme::TypeB,
                    order: PageReadOrder::RightToLeft,
                },
                ..InputSettings::default()
            },
            &Overrides::default(),
        )
        .unwrap();
        let options = ReaderOptions {
            input: type_b,
            loupe: LoupeConfig {
                default_scale: 2.0,
                minimum_scale: 1.0,
                maximum_scale: 4.0,
                scale_step: 1.0,
                is_wheel_scaling_enabled: true,
                is_escape_key_enabled: true,
                is_reset_by_page_changed: true,
                is_reset_by_restart: false,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = open(&mut app, options);

        // LoupeScaleUp/Down are disabled in command state until loupe is active.
        let state = window.update(|view, window, cx| view.command_state(window, cx));
        assert_eq!(
            CommandId::LoupeScaleUp.spec().enabled(&state),
            Err(DisabledReason::LoupeInactive)
        );
        assert_eq!(
            window.update(|view, _, cx| view.availability(
                CommandId::LoupeScaleUp.spec(),
                None,
                &state,
                cx
            )),
            Err(Unavailable::Disabled(DisabledReason::LoupeInactive))
        );

        // Enable via ToggleLoupe command.
        let toggle = CommandId::ToggleLoupe
            .spec()
            .invocation(Some(Argument::Toggle(ToggleMode::Toggle)))
            .unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
        window.draw();
        assert!(window.read(|view, _| view.loupe_active()));
        assert_eq!(
            window.update(|view, window, cx| view.scene(window, cx).context),
            lt_input::Context::ViewerLoupe {
                wheel_scaling: true
            }
        );

        // In TypeB, normal WheelDown turns pages; in viewer.loupe it scales loupe down instead.
        let start_page = window.read(|view, _| indices(view));
        wheel(&mut window, 1.0);
        assert_eq!(window.read(|view, _| view.loupe.scale()), 3.0);
        wheel(&mut window, -1.0);
        assert_eq!(window.read(|view, _| view.loupe.scale()), 2.0);
        settle(&mut app, &mut window);
        assert_eq!(window.read(|view, _| indices(view)), start_page);

        // Escape exits loupe when is_escape_key_enabled = true.
        window.simulate_keystroke("escape");
        window.draw();
        assert!(!window.read(|view, _| view.loupe_active()));

        // Re-enable via LoupeOn, scale up via LoupeScaleUp, then turning a page exits loupe.
        let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
        let up = CommandId::LoupeScaleUp.spec().invocation(None).unwrap();
        let down = CommandId::LoupeScaleDown.spec().invocation(None).unwrap();
        let off = CommandId::LoupeOff.spec().invocation(None).unwrap();
        window.update(|view, window, cx| {
            assert!(view.dispatch_registered(on, window, cx));
            assert!(view.dispatch_registered(up, window, cx));
            assert!(view.dispatch_registered(up, window, cx));
            assert!(view.dispatch_registered(down, window, cx));
        });
        assert_eq!(window.read(|view, _| view.loupe.scale()), 3.0);

        // Turn page -> is_reset_by_page_changed exits loupe.
        let next = CommandId::NextPage.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(next, window, cx)));
        settle(&mut app, &mut window);
        assert_ne!(window.read(|view, _| indices(view)), start_page);
        assert!(!window.read(|view, _| view.loupe_active()));

        // Re-enter remembers 3.0 (is_reset_by_restart = false), then LoupeOff exits.
        window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
        assert_eq!(window.read(|view, _| view.loupe.scale()), 3.0);
        window.update(|view, window, cx| assert!(view.dispatch_registered(off, window, cx)));
        assert!(!window.read(|view, _| view.loupe_active()));
    }

    #[test]
    fn live_settings_edits_update_open_reader_loupe_and_indicator_visibility() {
        let mut app = TestApp::new();
        let model = app.update(|cx| {
            gpui_kit::init(cx);
            SettingsModel::install(NativeSettings::default(), None, cx)
        });
        let mut window = open(&mut app, ReaderOptions::default());

        let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
        assert_eq!(
            window.read(|view, _| view.loupe_indicator_text()),
            Some("×2.0".to_owned())
        );

        // Hide Loupe.IsVisibleLoupeInfo live through SettingsModel.
        let visible_setting = catalog::find("Loupe.IsVisibleLoupeInfo").unwrap();
        app.update(|cx| {
            model.update(cx, |m, cx| {
                m.edit(visible_setting, SettingValue::Bool(false), cx)
                    .unwrap();
            });
        });
        window.draw();
        assert_eq!(window.read(|view, _| view.loupe_indicator_text()), None);

        // Scale up to ×4.0, then narrow Loupe.MaximumScale to 3.0 -> clamps active scale.
        let up = CommandId::LoupeScaleUp.spec().invocation(None).unwrap();
        window.update(|view, window, cx| {
            assert!(view.dispatch_registered(up, window, cx));
            assert!(view.dispatch_registered(up, window, cx));
        });
        assert_eq!(window.read(|view, _| view.loupe.scale()), 4.0);

        let max_setting = catalog::find("Loupe.MaximumScale").unwrap();
        // MaximumScale below DefaultScale (2.0) is refused and leaves settings unchanged.
        app.update(|cx| {
            model.update(cx, |m, cx| {
                assert!(m.edit(max_setting, SettingValue::Number(1.5), cx).is_err());
                m.edit(max_setting, SettingValue::Number(3.0), cx).unwrap();
            });
        });
        window.draw();
        assert_eq!(window.read(|view, _| view.loupe.scale()), 3.0);

        // Disable Mouse.LongButtonDownMode live -> reflected immediately.
        let mode_setting = catalog::find("Mouse.LongButtonDownMode").unwrap();
        app.update(|cx| {
            model.update(cx, |m, cx| {
                m.edit(mode_setting, SettingValue::Text("None".into()), cx)
                    .unwrap();
            });
        });
        window.draw();
        assert_eq!(
            window.read(|view, _| view.loupe.config().long_button_down_mode),
            LongButtonDownMode::None
        );
    }

    #[test]
    fn loupe_indicator_badge_meets_wcag_contrast_and_accessibility_across_all_themes() {
        // Verify accessibility role and label of the rendered badge element.
        let dark = theme(BUILT_INS[1].1);
        let ink = super::super::theme::paint(dark.color(ColorToken::OsdForeground));
        let surface = super::super::theme::paint(dark.osd_background(BackgroundMode::Themed));
        let element = loupe_badge(
            "×2.5",
            "Loupe ×2.5",
            ink,
            surface,
            super::super::TOOLBAR_HEIGHT,
        )
        .into_element();
        let mut info = Default::default();
        element.write_a11y_info(&mut info);
        assert_eq!(element.a11y_role(), Some(Role::Status));
        assert_eq!(info.label(), Some("Loupe ×2.5"));

        // Verify WCAG 1.4.3 (>= 4.5:1) text contrast on the badge surface across
        // every built-in theme (Light, Dark, Safe) and canvas mode.
        for (name, choice) in BUILT_INS {
            let reader_theme = theme(choice);
            let fg = reader_theme.color(ColorToken::OsdForeground);
            for mode in [
                BackgroundMode::Themed,
                BackgroundMode::Black,
                BackgroundMode::White,
            ] {
                let bg = over(reader_theme.osd_background(mode), 1.0, [0.0; 3]);
                let ratio = contrast(over(fg, 1.0, bg), bg);
                assert!(
                    ratio >= 4.5,
                    "{name} {mode:?}: loupe indicator text contrast is {ratio:.2}:1, needs 4.5:1"
                );
            }
        }
    }

    #[test]
    fn loupe_requests_high_res_tiles_at_magnified_scale() {
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(true));
        let options = ReaderOptions {
            loupe: LoupeConfig {
                default_scale: 4.0,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_options(
                "HiRes".into(),
                options,
                || {
                    Ok((1.try_into().unwrap(), |index| {
                        Ok(picture(index, 4096, 4096))
                    }))
                },
                window,
                cx,
            )
        });
        settle(&mut app, &mut window);

        let drawn_scale = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| {
                view.visible_page(0)
                    .and_then(|page| page.drawn)
                    .map(|drawn| drawn.view.source_to_device.mean_scale())
                    .expect("page drawn")
            })
        };
        let normal_scale = drawn_scale(&window);
        assert!(
            normal_scale < 0.5,
            "large page starts downscaled: {normal_scale}"
        );

        // Record tile jobs produced after activating loupe at ×4.0.
        window.update(|view, _, cx| {
            let page = view.visible_page(0).unwrap();
            page.model.update(cx, |model, _| model.record_timings());
        });

        let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
        settle(&mut app, &mut window);

        let loupe_scale = drawn_scale(&window);
        assert!(
            (loupe_scale / normal_scale - 4.0).abs() < 0.05,
            "loupe scale {loupe_scale} should be ~4x normal {normal_scale}"
        );
        let timings = window.update(|view, _, cx| {
            let page = view.visible_page(0).unwrap();
            page.model.update(cx, |model, _| model.take_timings())
        });
        let pyramid = window.read(|view, cx| {
            view.visible_page(0)
                .unwrap()
                .model
                .read(cx)
                .source()
                .pyramid()
                .clone()
        });
        let normal_level = pyramid.select_level(1.0 / normal_scale, None, 0.15);
        let loupe_level = pyramid.select_level(1.0 / loupe_scale, None, 0.15);
        assert!(
            loupe_level < normal_level,
            "loupe level {loupe_level} must be finer than normal level {normal_level}"
        );
        assert!(
            timings.iter().any(|timing| timing.key.level == loupe_level),
            "expected tile requests at finer level {loupe_level}, got {timings:?}"
        );

        // Exiting loupe restores the original scale verbatim.
        let off = CommandId::LoupeOff.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(off, window, cx)));
        settle(&mut app, &mut window);
        assert!((drawn_scale(&window) - normal_scale).abs() < 1e-6);
    }

    #[test]
    fn right_and_middle_hold_do_not_arm_loupe_and_right_click_turns_page() {
        let mut app = TestApp::new();
        let options = ReaderOptions {
            loupe: LoupeConfig {
                long_button_down_time_ms: 100.0,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = open(&mut app, options);

        // Move off page 0 first so RightClick (PreviousPage / PageRight) turns cleanly.
        let next = CommandId::NextPage.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(next, window, cx)));
        settle(&mut app, &mut window);

        // Middle button hold never arms loupe.
        window.simulate_mouse_down(at(CANVAS.0, CANVAS.1), MouseButton::Middle);
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        app.advance_clock(Duration::from_millis(200));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        window.simulate_mouse_up(at(CANVAS.0, CANVAS.1), MouseButton::Middle);

        // Holding Right past the long-press delay does NOT arm loupe and still
        // executes the default RightClick page turn on release.
        let before = window.read(|view, _| indices(view));
        window.simulate_mouse_down(at(CANVAS.0, CANVAS.1), MouseButton::Right);
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        app.advance_clock(Duration::from_millis(200));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        window.simulate_mouse_up(at(CANVAS.0, CANVAS.1), MouseButton::Right);
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        assert_ne!(
            window.read(|view, _| indices(view)),
            before,
            "holding Right must not swallow RightClick page turn"
        );
    }

    #[test]
    fn escape_cancels_pending_hold_timer_and_still_propagates() {
        let mut app = TestApp::new();
        let options = ReaderOptions {
            loupe: LoupeConfig {
                long_button_down_time_ms: 100.0,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = open(&mut app, options);

        window.simulate_mouse_down(at(CANVAS.0, CANVAS.1), MouseButton::Left);
        assert!(window.read(|view, _| view.loupe.has_pending_timer()));
        assert!(!window.read(|view, _| view.loupe_active()));

        // Escape cancels the pending timer without claiming loupe was active.
        window.simulate_keystroke("escape");
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));

        app.advance_clock(Duration::from_millis(200));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        window.simulate_mouse_up(at(CANVAS.0, CANVAS.1), MouseButton::Left);
    }

    #[test]
    fn toggling_side_panel_keeps_loupe_anchor_stationary() {
        let mut app = TestApp::new();
        let options = ReaderOptions {
            loupe: LoupeConfig {
                default_scale: 4.0,
                is_loupe_center: false,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = open(&mut app, options);

        // Move pointer to an off-centre spot and enter toggled loupe.
        window.simulate_mouse_move(at(220.0, 180.0));
        let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
        settle(&mut app, &mut window);

        let anchor = window.read(|view, _| view.loupe.last_pointer.unwrap());
        let before_canvas = window.read(|view, _| view.loupe.last_viewport.unwrap());

        // Opening a docked side panel and filmstrip shrinks the viewport and
        // shifts both axes of the canvas centre.
        let toggle_strip = CommandId::ToggleFilmstrip
            .spec()
            .invocation(Some(Argument::Toggle(ToggleMode::Toggle)))
            .unwrap();
        window.update(|view, window, cx| {
            view.page_list.open = true;
            assert!(view.dispatch_registered(toggle_strip, window, cx));
            cx.notify();
        });
        settle(&mut app, &mut window);

        let after_canvas = window.read(|view, _| view.loupe.last_viewport.unwrap());
        assert_ne!(
            after_canvas.center().x,
            before_canvas.center().x,
            "docked side panel must shift the canvas horizontal centre"
        );
        assert_ne!(
            after_canvas.center().y,
            before_canvas.center().y,
            "docked filmstrip must shift the canvas vertical centre"
        );
        let mapped = window.read(|view, _| {
            view.loupe
                .transform(after_canvas, 1.0)
                .expect("loupe active")
                .map
                .apply(anchor)
        });
        assert!(
            (mapped.x - anchor.x).abs() < 1e-3 && (mapped.y - anchor.y).abs() < 1e-3,
            "anchor shifted on side-panel toggle: mapped={mapped:?} anchor={anchor:?}"
        );
    }

    #[test]
    fn base_on_original_uses_rtl_main_page_placed_scale_on_mixed_height_spread() {
        use lt_core::book_setting::{BookSetting, PageMode, ReadOrder};

        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(true));
        let options = ReaderOptions {
            book: BookSetting {
                page_mode: PageMode::WidePage,
                read_order: ReadOrder::RightToLeft,
                single_first_page: false,
                ..BookSetting::default()
            },
            loupe: LoupeConfig {
                default_scale: 2.0,
                is_base_on_original: true,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        // Page 0 (main RTL page -> right slot 1): 4000×4000.
        // Page 1 (secondary RTL page -> left slot 0): 1000×2000 (different fitted scale).
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_options(
                "RtlSpread".into(),
                options,
                || {
                    Ok((2.try_into().unwrap(), |index| match index {
                        0 => Ok(picture(0, 4000, 4000)),
                        _ => Ok(picture(1, 1000, 2000)),
                    }))
                },
                window,
                cx,
            )
        });
        settle(&mut app, &mut window);

        // Verify RTL placement: slot 0 = page 1 (left), slot 1 = page 0 (right / main).
        assert_eq!(window.read(|view, _| indices(view)), [1, 0]);
        let slot_scale = |window: &TestAppWindow<ReaderView>, slot: usize| {
            window.read(|view, _| {
                view.visible_page(slot)
                    .and_then(|page| page.drawn)
                    .map(|drawn| drawn.view.source_to_device.mean_scale())
                    .expect("page drawn")
            })
        };
        let left_before = slot_scale(&window, 0);
        let right_before = slot_scale(&window, 1);
        assert!(
            (left_before - right_before).abs() > 0.05,
            "spread pages should have distinct base scales: left={left_before} right={right_before}"
        );

        let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
        settle(&mut app, &mut window);

        // With IsBaseOnOriginal=true and DefaultScale=2.0, the RTL main page
        // (right slot 1) must render at 2.0 device pixels per source pixel.
        let right_after = slot_scale(&window, 1);
        assert!(
            (right_after - 2.0).abs() < 1e-3,
            "RTL main page must target 2.0x original scale, got {right_after} (left={left_before}, right={right_before})"
        );
    }

    fn long_press(
        window: &mut TestAppWindow<ReaderView>,
        phase: TouchPhase,
        position: gpui_kit::Point<gpui_kit::Pixels>,
    ) {
        long_press_from(window, phase, at(CANVAS.0, CANVAS.1), position);
    }

    /// A long press phase for the touch that began at `start`.
    fn long_press_from(
        window: &mut TestAppWindow<ReaderView>,
        phase: TouchPhase,
        start: gpui_kit::Point<gpui_kit::Pixels>,
        position: gpui_kit::Point<gpui_kit::Pixels>,
    ) {
        window.simulate_event(LongPressEvent {
            phase,
            start_position: start,
            position,
        });
    }

    fn touch_options() -> ReaderOptions {
        ReaderOptions {
            loupe: LoupeConfig {
                default_scale: 2.0,
                scale_step: 1.0,
                speed: 1.5,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        }
    }

    #[test]
    fn touch_long_press_enters_pans_and_snaps_back_on_end_and_cancel() {
        for end in [TouchPhase::Ended, TouchPhase::Cancelled] {
            let mut app = TestApp::new();
            let mut window = open(&mut app, touch_options());
            let zoom_in = CommandId::ZoomIn.spec().invocation(None).unwrap();
            window.update(|view, window, cx| assert!(view.dispatch_view(zoom_in, window, cx)));
            window.draw();
            let before_manual = window.read(|view, _| view.transforms.manual);
            let before_page = window.read(|view, _| indices(view));

            let start = at(CANVAS.0, CANVAS.1);
            long_press(&mut window, TouchPhase::Started, start);
            window.draw();
            assert!(window.read(|view, _| view.loupe_active()));
            assert!(window.read(|view, _| view.loupe.is_touch_hold()));
            assert!(!window.read(|view, _| view.loupe.is_mouse_hold()));
            assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
            assert_eq!(
                window.read(|view, _| view.loupe_indicator_text()),
                Some("×2.0".to_owned())
            );
            let scale = window.update(|_, window, _| f64::from(window.scale_factor()));
            assert_eq!(
                window.read(|view, _| view.loupe.last_pointer),
                Some(Point::new(
                    f64::from(CANVAS.0) * scale,
                    f64::from(CANVAS.1) * scale
                )),
                "the loupe is anchored at the finger, in device pixels"
            );
            let anchored = window.read(|view, _| {
                view.loupe
                    .transform(view.loupe.last_viewport.unwrap(), 1.0)
                    .unwrap()
            });

            // Moving, even off the page and over the toolbar, pans the view.
            long_press(&mut window, TouchPhase::Moved, at(CANVAS.0 + 30.0, 4.0));
            window.draw();
            assert!(window.read(|view, _| view.loupe_active()));
            let moved = window.read(|view, _| {
                view.loupe
                    .transform(view.loupe.last_viewport.unwrap(), 1.0)
                    .unwrap()
            });
            assert_ne!(moved.translation, anchored.translation);
            assert_eq!(window.read(|view, _| view.transforms.manual), before_manual);

            long_press(&mut window, end, at(CANVAS.0 + 30.0, 4.0));
            settle(&mut app, &mut window);
            assert!(!window.read(|view, _| view.loupe_active(),));
            assert_eq!(window.read(|view, _| view.loupe_indicator_text()), None);
            assert_eq!(window.read(|view, _| view.transforms.manual), before_manual);
            assert_eq!(window.read(|view, _| indices(view)), before_page);

            // A finished hold leaves nothing behind: a later phase is a no-op.
            long_press(&mut window, TouchPhase::Moved, start);
            long_press(&mut window, TouchPhase::Ended, start);
            assert!(!window.read(|view, _| view.loupe_active()));
        }
    }

    #[test]
    fn touch_long_press_recognised_by_gpui_claims_the_gesture_and_follows_the_finger() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        let start = at(CANVAS.0, CANVAS.1);
        let touch = |window: &mut TestAppWindow<ReaderView>, phase, position| {
            window.simulate_event(TouchEvent {
                id: TouchId(1),
                phase,
                position,
                ..TouchEvent::default()
            });
        };
        touch(&mut window, TouchPhase::Started, start);
        assert!(!window.read(|view, _| view.loupe_active()));
        app.advance_clock(Duration::from_millis(400));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()), "not held yet");
        app.advance_clock(Duration::from_millis(300));
        settle(&mut app, &mut window);
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));

        // The claimed gesture keeps arriving as long-press phases, never as a
        // pan, and lifting ends the loupe.
        let moved = start + point(px(40.0), px(10.0));
        touch(&mut window, TouchPhase::Moved, moved);
        window.draw();
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        touch(&mut window, TouchPhase::Ended, moved);
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));

        // The lift made no tap: the page stays where it was.
        assert_eq!(window.read(|view, _| indices(view)), [0]);
    }

    #[test]
    fn touch_long_press_is_ignored_when_it_cannot_hold_to_zoom() {
        // Disabled by Mouse.LongButtonDownMode = None.
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        window.update(|view, window, cx| {
            view.set_loupe_config(
                LoupeConfig {
                    long_button_down_mode: LongButtonDownMode::None,
                    ..LoupeConfig::default()
                },
                window,
                cx,
            );
        });
        long_press(&mut window, TouchPhase::Started, at(CANVAS.0, CANVAS.1));
        assert!(!window.read(|view, _| view.loupe_active()));
        long_press(&mut window, TouchPhase::Ended, at(CANVAS.0, CANVAS.1));

        // Filmstrip mode.
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        let strip = CommandId::ToggleStripMode.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(strip, window, cx)));
        settle(&mut app, &mut window);
        assert!(window.read(|view, _| view.strip.enabled));
        long_press(&mut window, TouchPhase::Started, at(CANVAS.0, CANVAS.1));
        assert!(!window.read(|view, _| view.loupe_active()));

        // Off the page: the toolbar is not the page.
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        let toolbar = at(60.0, 4.0);
        long_press_from(&mut window, TouchPhase::Started, toolbar, toolbar);
        assert!(!window.read(|view, _| view.loupe_active()));
        // A touch that began off the page is judged where it began, however far
        // it has drifted onto the page by the time GPUI recognises the hold.
        long_press_from(
            &mut window,
            TouchPhase::Started,
            toolbar,
            at(CANVAS.0, CANVAS.1),
        );
        assert!(!window.read(|view, _| view.loupe_active()));

        // An open palette is a text field, not the viewer.
        let palette = CommandId::CommandPalette.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(palette, window, cx)));
        settle(&mut app, &mut window);
        assert!(window.read(|view, _| view.palette_open()));
        long_press(&mut window, TouchPhase::Started, at(CANVAS.0, CANVAS.1));
        assert!(!window.read(|view, _| view.loupe_active()));
        long_press(&mut window, TouchPhase::Ended, at(CANVAS.0, CANVAS.1));
        assert!(window.read(|view, _| view.palette_open()));
    }

    #[test]
    fn escape_exits_a_touch_hold_and_the_later_lift_is_a_no_op() {
        for end in [TouchPhase::Ended, TouchPhase::Cancelled] {
            let mut app = TestApp::new();
            let mut window = open(&mut app, touch_options());
            let start = at(CANVAS.0, CANVAS.1);
            long_press(&mut window, TouchPhase::Started, start);
            assert!(window.read(|view, _| view.loupe.is_touch_hold()));
            window.simulate_keystroke("escape");
            window.draw();
            assert!(!window.read(|view, _| view.loupe_active()));

            long_press(&mut window, TouchPhase::Moved, start);
            long_press(&mut window, end, start);
            settle(&mut app, &mut window);
            assert!(!window.read(|view, _| view.loupe_active()));
            assert_eq!(window.read(|view, _| indices(view)), [0]);

            // A toggled loupe entered afterwards is no touch hold, so a stray
            // lift does not end it.
            let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
            window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
            assert!(!window.read(|view, _| view.loupe.is_touch_hold()));
            long_press(&mut window, end, start);
            assert!(window.read(|view, _| view.loupe_active()));
        }
    }

    #[test]
    fn page_change_ends_a_touch_hold_when_configured() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        long_press(&mut window, TouchPhase::Started, at(CANVAS.0, CANVAS.1));
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        let next = CommandId::NextPage.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(next, window, cx)));
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        long_press(&mut window, TouchPhase::Ended, at(CANVAS.0, CANVAS.1));
        assert!(!window.read(|view, _| view.loupe_active()));
    }

    #[test]
    fn touch_and_mouse_holds_never_end_each_other_and_a_toggled_loupe_survives_a_lift() {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            ReaderOptions {
                loupe: LoupeConfig {
                    long_button_down_time_ms: 100.0,
                    // The mouse click below turns the page; it must not be the
                    // thing that ends the touch hold.
                    is_reset_by_page_changed: false,
                    ..touch_options().loupe
                },
                ..touch_options()
            },
        );
        let start = at(CANVAS.0, CANVAS.1);

        // A mouse hold is no touch hold: a touch's start cannot take over, and
        // its end cannot end the mouse's loupe.
        window.simulate_mouse_down(start, MouseButton::Left);
        app.advance_clock(Duration::from_millis(150));
        settle(&mut app, &mut window);
        assert!(window.read(|view, _| view.loupe.is_mouse_hold()));
        long_press(&mut window, TouchPhase::Started, start);
        assert!(window.read(|view, _| view.loupe.is_mouse_hold()));
        long_press(
            &mut window,
            TouchPhase::Moved,
            start + point(px(20.0), px(0.0)),
        );
        long_press(&mut window, TouchPhase::Ended, start);
        assert!(window.read(|view, _| view.loupe.is_mouse_hold()));
        window.simulate_mouse_up(start, MouseButton::Left);
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));

        // A touch hold survives the mouse button coming up, and a mouse press
        // while a finger holds never arms a second loupe.
        long_press(&mut window, TouchPhase::Started, start);
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        window.simulate_mouse_down(start, MouseButton::Left);
        assert!(!window.read(|view, _| view.loupe.has_pending_timer()));
        window.simulate_mouse_up(start, MouseButton::Left);
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        window.simulate_mouse_move(start + point(px(2.0), px(0.0)));
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        long_press(&mut window, TouchPhase::Ended, start);
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));

        // A toggled loupe is not a hold and a lift never ends it.
        let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
        long_press(&mut window, TouchPhase::Started, start);
        long_press(&mut window, TouchPhase::Moved, start);
        long_press(&mut window, TouchPhase::Ended, start);
        long_press(&mut window, TouchPhase::Cancelled, start);
        assert!(window.read(|view, _| view.loupe_active() && !view.loupe.is_hold()));
    }

    #[test]
    fn a_touch_tap_after_a_finished_long_press_still_turns_the_page() {
        for end in [TouchPhase::Ended, TouchPhase::Cancelled] {
            let mut app = TestApp::new();
            let mut window = open(&mut app, touch_options());
            let start = at(CANVAS.0, CANVAS.1);
            long_press(&mut window, TouchPhase::Started, start);
            long_press(&mut window, end, start);
            settle(&mut app, &mut window);
            assert!(!window.read(|view, _| view.loupe_active()));
            assert_eq!(window.read(|view, _| indices(view)), [0]);

            let tap = |window: &mut TestAppWindow<ReaderView>, phase| {
                window.simulate_event(TouchEvent {
                    id: TouchId(2),
                    phase,
                    position: at(40.0, 200.0),
                    ..TouchEvent::default()
                });
            };
            tap(&mut window, TouchPhase::Started);
            tap(&mut window, TouchPhase::Ended);
            settle(&mut app, &mut window);
            assert_ne!(
                window.read(|view, _| indices(view)),
                [0],
                "a tap in a zone still turns the page"
            );
            assert!(!window.read(|view, _| view.loupe_active()));
        }
    }

    #[test]
    fn a_hold_on_the_revealed_overlay_slider_is_the_sliders_and_never_a_loupe() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        window.update(|view, _, cx| view.set_auto_hide_mode(Some(true), cx));
        let (width, height) = window.update(|_, window, _| {
            let size = window.viewport_size();
            (f32::from(size.width), f32::from(size.height))
        });
        // The pointer at the bottom edge brings the overlaid bar up over the page.
        window.simulate_mouse_move(at(width / 2.0, height - 1.0));
        settle(&mut app, &mut window);
        let bar = window.update(|view, window, _| {
            assert!(view.slider_shown(window) && view.slider_overlaid(window));
            assert_eq!(view.slider_docked_height(window), 0.0, "it takes no page");
            height - view.page_slider.height() * 0.5
        });
        let on_bar = at(width / 2.0, bar);
        assert!(window.update(|view, window, _| view.on_page(on_bar, window)));

        long_press_from(&mut window, TouchPhase::Started, on_bar, on_bar);
        assert!(!window.read(|view, _| view.loupe_active()));
        assert!(
            window.update(|_, window, _| !window.default_prevented()),
            "the bar's own gesture stays unclaimed"
        );
        long_press_from(&mut window, TouchPhase::Ended, on_bar, on_bar);
        assert!(!window.read(|view, _| view.loupe_active()));

        // The page above the bar still holds.
        long_press(&mut window, TouchPhase::Started, at(CANVAS.0, 100.0));
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        long_press(&mut window, TouchPhase::Ended, at(CANVAS.0, 100.0));
        assert!(!window.read(|view, _| view.loupe_active()));

        // A raw touch that lands on the revealed slider must stay ineligible
        // even if the slider hides before GPUI's long-press deadline fires and
        // uncovers the page hitbox underneath.
        window.simulate_mouse_move(at(width / 2.0, height - 1.0));
        settle(&mut app, &mut window);
        assert!(window.update(|view, window, _| view.slider_shown(window)));
        window.simulate_event(TouchEvent {
            id: TouchId(9),
            phase: TouchPhase::Started,
            position: on_bar,
            ..TouchEvent::default()
        });
        assert_eq!(window.read(|view, _| view.touch_down_on_page), Some(false));
        // Clear pointer hover and hide the overlaid slider BEFORE GPUI's 500 ms
        // long-press deadline, redrawing an unoccluded page hitbox under the
        // held finger.
        window.simulate_mouse_move(at(width / 2.0, 80.0));
        let hide_slider = CommandId::TogglePageSlider
            .spec()
            .invocation(Some(Argument::Toggle(ToggleMode::Off)))
            .unwrap();
        window.update(|view, window, cx| {
            assert!(view.dispatch_registered(hide_slider, window, cx));
        });
        settle(&mut app, &mut window);
        assert!(
            !window.update(|view, window, _| view.slider_shown(window)),
            "the slider hid while the finger was down"
        );
        // Now advance past GPUI's long-press deadline: the exposed page hitbox
        // sees Started, yet must reject it because touch-down was on the bar.
        app.advance_clock(Duration::from_millis(700));
        settle(&mut app, &mut window);
        assert!(
            !window.read(|view, _| view.loupe_active()),
            "hiding the slider must not uncover a touch that began on it"
        );
        assert!(
            window.update(|_, window, _| !window.default_prevented()),
            "a rejected long press that began on the bar stays unclaimed"
        );
        assert_eq!(
            window.read(|view, _| view.touch_down_on_page),
            None,
            "the deferred cleanup resets touch-down tracking after Started"
        );
        window.simulate_event(TouchEvent {
            id: TouchId(9),
            phase: TouchPhase::Ended,
            position: on_bar,
            ..TouchEvent::default()
        });
        settle(&mut app, &mut window);
        // Once the bar is hidden, a fresh raw touch at that coordinate hits
        // the page and enters hold-to-zoom normally.
        window.simulate_event(TouchEvent {
            id: TouchId(10),
            phase: TouchPhase::Started,
            position: on_bar,
            ..TouchEvent::default()
        });
        app.advance_clock(Duration::from_millis(700));
        settle(&mut app, &mut window);
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        window.simulate_event(TouchEvent {
            id: TouchId(10),
            phase: TouchPhase::Ended,
            position: on_bar,
            ..TouchEvent::default()
        });
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));

        // A quick tap on the revealed bar also clears touch-down tracking, so
        // a later synthetic long press on the page is never poisoned by it.
        window.simulate_mouse_move(at(width / 2.0, height - 1.0));
        settle(&mut app, &mut window);
        assert!(window.update(|view, window, _| view.slider_shown(window)));
        window.simulate_event(TouchEvent {
            id: TouchId(11),
            phase: TouchPhase::Started,
            position: on_bar,
            ..TouchEvent::default()
        });
        window.simulate_event(TouchEvent {
            id: TouchId(11),
            phase: TouchPhase::Ended,
            position: on_bar,
            ..TouchEvent::default()
        });
        settle(&mut app, &mut window);
        assert_eq!(window.read(|view, _| view.touch_down_on_page), None);
        long_press(&mut window, TouchPhase::Started, at(CANVAS.0, 100.0));
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        long_press(&mut window, TouchPhase::Ended, at(CANVAS.0, 100.0));
        assert!(!window.read(|view, _| view.loupe_active()));
    }

    #[test]
    fn a_touch_down_before_deactivation_never_becomes_a_hold() {
        // Deactivation, with the long-press deadline passing while away, and
        // with a return before the deadline.
        for reactivate_early in [false, true] {
            let mut app = TestApp::new();
            let mut window = open(&mut app, touch_options());
            let mut other = app.open_window(|_, _| gpui_kit::Empty);
            let touch = |window: &mut TestAppWindow<ReaderView>, phase| {
                window.simulate_event(TouchEvent {
                    id: TouchId(1),
                    phase,
                    position: at(CANVAS.0, CANVAS.1),
                    ..TouchEvent::default()
                });
            };
            touch(&mut window, TouchPhase::Started);
            other.update(|_, window, _| window.activate_window());
            settle(&mut app, &mut window);
            assert!(!window.update(|_, window, _| window.is_window_active()));
            if reactivate_early {
                window.update(|_, window, _| window.activate_window());
                settle(&mut app, &mut window);
                assert!(window.update(|_, window, _| window.is_window_active()));
            }
            app.advance_clock(Duration::from_millis(700));
            settle(&mut app, &mut window);
            assert!(
                !window.read(|view, _| view.loupe_active()),
                "reactivated early: {reactivate_early}"
            );
            touch(&mut window, TouchPhase::Ended);
            settle(&mut app, &mut window);

            // A fresh touch after reactivation holds again.
            window.update(|_, window, _| window.activate_window());
            settle(&mut app, &mut window);
            touch(&mut window, TouchPhase::Started);
            app.advance_clock(Duration::from_millis(700));
            settle(&mut app, &mut window);
            assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        }
    }

    #[test]
    fn disabling_hold_to_zoom_ends_a_touch_hold_and_the_rest_of_the_touch_is_a_no_op() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        let start = at(CANVAS.0, CANVAS.1);
        long_press(&mut window, TouchPhase::Started, start);
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        // Open the command palette while the hold is active so we verify that
        // disabling hold-to-zoom refreshes cached palette checkmarks and
        // loupe zoom-command availability too.
        let palette = CommandId::CommandPalette.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(palette, window, cx)));
        let palette_state = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| {
                let rows = view.palette_rows().0;
                let toggle = rows
                    .iter()
                    .find(|row| row.id == CommandId::ToggleLoupe)
                    .expect("ToggleLoupe in palette");
                let scale_up = rows
                    .iter()
                    .find(|row| row.id == CommandId::LoupeScaleUp)
                    .expect("LoupeScaleUp in palette");
                (toggle.checked, scale_up.availability.is_ok())
            })
        };
        assert_eq!(palette_state(&window), (Some(true), true));
        window.update(|view, window, cx| {
            view.set_loupe_config(
                LoupeConfig {
                    long_button_down_mode: LongButtonDownMode::None,
                    ..LoupeConfig::default()
                },
                window,
                cx,
            );
        });
        assert!(!window.read(|view, _| view.loupe_active()));
        assert!(!window.read(|view, _| view.loupe.is_touch_hold()));
        assert_eq!(palette_state(&window), (Some(false), false));
        long_press(
            &mut window,
            TouchPhase::Moved,
            start + point(px(20.0), px(0.0)),
        );
        long_press(&mut window, TouchPhase::Ended, start);
        settle(&mut app, &mut window);
        assert!(!window.read(|view, _| view.loupe_active()));
        assert_eq!(window.read(|view, _| indices(view)), [0]);
    }

    #[test]
    fn the_mouse_does_not_steer_a_touch_hold() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        let start = at(CANVAS.0, CANVAS.1);
        long_press(&mut window, TouchPhase::Started, start);
        window.draw();
        let transform = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| {
                view.loupe
                    .transform(view.loupe.last_viewport.unwrap(), 1.0)
                    .unwrap()
            })
        };
        let held = transform(&window);

        window.simulate_mouse_move(at(40.0, 220.0));
        window.draw();
        assert!(window.read(|view, _| view.loupe.is_touch_hold()));
        assert_eq!(transform(&window), held, "a mouse move leaves the loupe");

        long_press(
            &mut window,
            TouchPhase::Moved,
            at(CANVAS.0 + 40.0, CANVAS.1),
        );
        window.draw();
        assert_ne!(transform(&window).translation, held.translation);
    }

    #[test]
    fn a_touch_tap_after_a_raw_cancelled_touch_still_turns_the_page() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options());
        let touch = |window: &mut TestAppWindow<ReaderView>, id, phase| {
            window.simulate_event(TouchEvent {
                id: TouchId(id),
                phase,
                position: at(40.0, 200.0),
                ..TouchEvent::default()
            });
        };
        touch(&mut window, 1, TouchPhase::Started);
        touch(&mut window, 1, TouchPhase::Cancelled);
        settle(&mut app, &mut window);
        assert_eq!(window.read(|view, _| indices(view)), [0], "no tap");
        assert!(!window.read(|view, _| view.loupe_active()));

        touch(&mut window, 2, TouchPhase::Started);
        touch(&mut window, 2, TouchPhase::Ended);
        settle(&mut app, &mut window);
        assert_ne!(
            window.read(|view, _| indices(view)),
            [0],
            "the tap after a cancelled touch turns the page"
        );
    }

    #[test]
    fn pointer_at_origin_is_preserved_as_loupe_anchor() {
        let mut app = TestApp::new();
        let options = ReaderOptions {
            loupe: LoupeConfig {
                default_scale: 4.0,
                is_loupe_center: false,
                ..LoupeConfig::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = open(&mut app, options);

        // Explicitly observe the pointer at (0, 0) and enter loupe.
        window.simulate_mouse_move(at(0.0, 0.0));
        let on = CommandId::LoupeOn.spec().invocation(None).unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_registered(on, window, cx)));
        settle(&mut app, &mut window);

        let mapped = window.read(|view, _| {
            let canvas = view.loupe.last_viewport.unwrap();
            view.loupe
                .transform(canvas, 1.0)
                .expect("loupe active")
                .map
                .apply(Point::new(0.0, 0.0))
        });
        assert!(
            mapped.x.abs() < 1e-3 && mapped.y.abs() < 1e-3,
            "observed (0, 0) cursor must remain the anchor, got {mapped:?}"
        );
    }
}
