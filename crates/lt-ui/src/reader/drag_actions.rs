//! Drag actions that move, zoom, rotate and flip the page.
//!
//! [`lt_input::InputRouter`] decides which action a drag is and emits its steps
//! as [`DragEvent`]s. This module is the other half: it runs them on the
//! visible frame, after NeeView's `DragActionControl` classes. `Move` pans,
//! `MoveScale` pans faster over a page larger than the view, `Scale` and
//! `ScaleSlider` zoom, `BaseScale` and `BaseScaleSlider` do the same to the
//! book's base scale, `Angle` and `AngleSlider` rotate, `FlipHorizontal` and
//! `FlipVertical` mirror, `MarqueeZoom` rubber-bands a region and zooms to it
//! on release, and `WindowMove` hands the window to the platform to move.
//!
//! Every action but the pans keeps the transform and the position state the
//! drag began from, and the base scale actions the book's base scale. Ending
//! the drag keeps what it did. A cancel by Escape, by losing focus, by a text
//! field, an overlay or loupe mode, or by another button, puts them back, so
//! a cancelled drag leaves nothing behind. A command that ran meanwhile, or a
//! new frame, keeps the drag's work, since "before" is no longer what the drag
//! started from.

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, Window, div, px,
};
use lt_core::{
    geom::{Point, Rect},
    pan_zoom::{PanZoom, ViewContext, ZOOM_LIMITS, Zoom},
    view_transform::{FlipAxis, TransformCenter, TransformPreferences, ViewTransform},
};
use lt_input::{DragActionId, DragCancel, DragEvent, DragPhase, mouse::Point as Logical};
use lt_theme::ColorToken;

use super::{
    BaseScaleChanged, Command, Navigation, ReaderView,
    theme::{alpha, paint},
    transforms::Transforms,
};

/// How far the pointer must be from the scale centre, in logical pixels, for
/// `Scale` to measure from it. Closer, the sweep starts again from the pointer.
const SCALE_MIN_RADIUS: f64 = 32.0;
/// The same for `Angle`'s rotate centre.
const ANGLE_MIN_RADIUS: f64 = 10.0;
/// How far, in logical pixels, a flip drag must cross before it flips.
const FLIP_MARGIN: f64 = 16.0;
/// `ScaleSlider`'s doublings per logical pixel at sensitivity 1, and
/// `BaseScaleSlider`'s.
const SCALE_SLIDER_RATE: f64 = 0.01;
/// `AngleSlider`'s degrees per logical pixel at sensitivity 1.
const ANGLE_SLIDER_RATE: f64 = 0.5;

/// NeeView's `SensitiveDragActionParameter.Sensitivity`, for the slider
/// actions and `MoveScale`. Each is in `[0, 2]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragSensitivity {
    /// `ScaleSlider`.
    pub scale_slider: f64,
    /// `AngleSlider`.
    pub angle_slider: f64,
    /// `BaseScaleSlider`.
    pub base_scale_slider: f64,
    /// `MoveScale`.
    pub move_scale: f64,
}

impl Default for DragSensitivity {
    fn default() -> Self {
        Self {
            scale_slider: 1.0,
            angle_slider: 1.0,
            base_scale_slider: 1.0,
            move_scale: 1.0,
        }
    }
}

impl DragSensitivity {
    fn clamped(self) -> Self {
        let clamp = |value: f64| {
            if value.is_nan() {
                1.0
            } else {
                value.clamp(0.0, 2.0)
            }
        };
        Self {
            scale_slider: clamp(self.scale_slider),
            angle_slider: clamp(self.angle_slider),
            base_scale_slider: clamp(self.base_scale_slider),
            move_scale: clamp(self.move_scale),
        }
    }
}

/// What starts a native window move. GPUI's test platform cannot move a
/// window, so the reader reaches the real call through this seam.
pub(super) trait WindowMover {
    /// Hands the window to the platform to move until the button comes up.
    /// Returns whether it took it.
    fn start(&mut self, window: &Window) -> bool;
}

/// The platform's window move, which the compositor or window server carries
/// out and which may swallow the button's release. GPUI's Windows backend
/// leaves its call empty, so there Windows is asked for the move itself.
struct NativeMover;

impl WindowMover for NativeMover {
    fn start(&mut self, window: &Window) -> bool {
        #[cfg(windows)]
        {
            // GPUI's own call does nothing here, or panics in its test window.
            win32_handle(window).is_some_and(lt_platform::window_move::start)
        }
        #[cfg(not(windows))]
        {
            window.start_window_move();
            true
        }
    }
}

/// The `HWND` of `window`, as the platform helper takes it.
#[cfg(windows)]
fn win32_handle(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // Not `window.window_handle()`, which is GPUI's own handle to the window.
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

/// What a drag keeps while it runs.
struct Session {
    action: DragActionId,
    /// The transform and position state when the drag began.
    saved: (ViewTransform, PanZoom),
    start_scale: f64,
    start_angle: f64,
    /// The book's base scale when the drag began, for the base scale actions.
    start_base: f64,
    /// NeeView's `MoveScale` ratio of the page to the view, taken when the
    /// drag began, which its sensitivity multiplies.
    move_ratio: f64,
    /// NeeView's `Context.First`, in logical pixels: where the sweep is
    /// measured from. `Scale`, `Angle` and the flips move it.
    first: Logical,
    /// The zoom centre in device pixels, resolved once when the drag began. It
    /// is what the radius `Scale` measures from, and the zoom, which starts
    /// from the same state each update, resolves it to the same point.
    scale_centre: Point,
    rotate_centre: Point,
    flip_pivot: Point,
    frame: Point,
}

/// The drag actions' state on the reader.
pub(super) struct DragActions {
    sensitivity: DragSensitivity,
    session: Option<Session>,
    marquee: Option<Rect>,
    mover: Box<dyn WindowMover>,
}

impl Default for DragActions {
    fn default() -> Self {
        Self {
            sensitivity: DragSensitivity::default(),
            session: None,
            marquee: None,
            mover: Box::new(NativeMover),
        }
    }
}

/// The base scale the page is laid out with: the book's while it is on, and
/// none while it is off.
const fn effective_base(base: f64, enabled: bool) -> f64 {
    if enabled { base } else { 1.0 }
}

/// A base scale NeeView would store: the zoom limits' range, to five decimal
/// places as `AppMath.Round` keeps it. `None` for no number.
fn base_scale_value(target: f64) -> Option<f64> {
    (!target.is_nan()).then(|| {
        let target = target.clamp(ZOOM_LIMITS.0, ZOOM_LIMITS.1);
        (target * 1e5).round() / 1e5
    })
}

impl Transforms {
    fn base_scale_centre(&self, geometry: lt_core::pan_zoom::Geometry, pointer: Point) -> Point {
        match self.preferences.scale_center {
            TransformCenter::View => geometry.view.center(),
            TransformCenter::Auto => self.pan_zoom.auto_zoom_centre(geometry),
            TransformCenter::Target => geometry.content.center(),
            TransformCenter::Cursor => pointer,
        }
    }

    /// Puts back the transform and position state a drag began from.
    fn restore(&mut self, saved: (ViewTransform, PanZoom)) {
        self.glide.cancel();
        self.slide.cancel();
        self.manual = saved.0;
        self.pan_zoom = saved.1;
        self.discard_pending_snap();
        self.refresh_geometry();
    }

    /// The zoom `target` from the state a drag began from, about the
    /// preferences' scale centre (`pointer` is the cursor in device pixels for
    /// a cursor-centred one), within the zoom limits and the movement
    /// constraint.
    /// Every update starts again from `saved`, so the position is rounded
    /// once and does not depend on how finely the pointer's moves arrive.
    pub(super) fn scale_from(
        &mut self,
        saved: (ViewTransform, PanZoom),
        target: f64,
        pointer: Point,
    ) -> bool {
        let before = self.manual;
        self.restore(saved);
        // The preferences' own scale centre, so `PanZoom` records where an
        // auto centre moved to, as it does for a zoom command.
        self.scale_with(target, pointer, self.preferences);
        self.manual != before
    }

    /// The base scale `target` from the state a drag began from, zoomed about
    /// `centre` in device pixels as NeeView's `DoBaseScale` does: the page
    /// grows or shrinks about it, within the movement constraint, and the
    /// book's setting is the new value whether the base scale is on or not.
    /// While it is off the page does not change, so neither does its place.
    /// `start` is the book's base scale when the drag began.
    fn base_scale_from(
        &mut self,
        saved: (ViewTransform, PanZoom),
        start: f64,
        target: f64,
        centre: Point,
        enabled: bool,
    ) -> bool {
        // A sweep that came back to where it began, or never left, leaves the
        // base scale as it was, even one outside what a drag would store.
        let target = if target == start {
            start
        } else if let Some(target) = base_scale_value(target) {
            target
        } else {
            return false;
        };
        let before = (self.manual, self.book.base_scale);
        self.restore_base(saved, start, enabled);
        self.book.base_scale = target;
        let from = effective_base(start, enabled);
        let rate = effective_base(target, enabled) / from;
        if rate != 1.0
            && let Some(geometry) = self.geometry
        {
            // As a zoom does, remember where an automatic centre held the
            // content, so the next drag from an exact fit holds it too.
            if self.preferences.scale_center == TransformCenter::Auto {
                self.pan_zoom.hold_auto_zoom_centre(geometry);
            }
            let content = geometry.content.center();
            self.manual.shift(Point::new(
                (content.x - centre.x) * (rate - 1.0),
                (content.y - centre.y) * (rate - 1.0),
            ));
            self.pan_zoom.unlock();
            self.pan_zoom.detach();
            self.rebase(effective_base(target, enabled));
            if let Some(geometry) = self.geometry {
                let preferences = self.preferences;
                self.pan_zoom.snap(
                    ViewContext {
                        preferences: &preferences,
                        order: self.book.read_order,
                        geometry,
                    },
                    &mut self.manual,
                );
                self.refresh_geometry();
            }
        }
        (self.manual, self.book.base_scale) != before
    }

    /// Puts back the transform and position state a drag began from, and the
    /// book's base scale `start`, laying the frame out at it at once.
    fn restore_base(&mut self, saved: (ViewTransform, PanZoom), start: f64, enabled: bool) {
        self.restore(saved);
        self.book.base_scale = start;
        self.rebase(effective_base(start, enabled));
    }

    /// A zoom to `target` as the zoom commands make it, under `preferences`.
    /// `pointer` is the cursor in device pixels for a cursor-centred zoom.
    fn scale_with(
        &mut self,
        target: f64,
        pointer: Point,
        preferences: TransformPreferences,
    ) -> bool {
        let (Some(geometry), start) = (self.geometry, self.manual.scale()) else {
            return false;
        };
        if target.is_nan() {
            return false;
        }
        // The limit is on the zoom itself, so a target past it, or none at
        // all, is the nearest zoom allowed.
        let target = target.clamp(ZOOM_LIMITS.0, ZOOM_LIMITS.1);
        let (zoom_in, fraction) = if target >= start {
            (true, target / start - 1.0)
        } else {
            (false, start / target - 1.0)
        };
        self.glide.cancel();
        self.slide.cancel();
        let changed = self.pan_zoom.zoom(
            ViewContext {
                preferences: &preferences,
                order: self.book.read_order,
                geometry,
            },
            &mut self.manual,
            pointer,
            Zoom {
                fraction,
                snap: false,
                zoom_in,
            },
        );
        if changed {
            self.refresh_geometry();
        }
        changed
    }

    /// The turn to `angle` clockwise degrees about `pivot`, rounded to the
    /// angle frequency, from the state a drag began from, without refitting
    /// the page as the rotate commands do.
    fn rotate_from(
        &mut self,
        saved: (ViewTransform, PanZoom),
        angle: f64,
        frame: Point,
        pivot: Point,
    ) -> bool {
        let before = self.manual;
        self.restore(saved);
        let frequency = self.preferences.angle_frequency;
        let angle = if frequency > 0.0 {
            ((angle + frequency * 0.5) / frequency).floor() * frequency
        } else {
            angle
        };
        let delta = wrap_degrees(angle - saved.0.angle());
        if delta != 0.0 {
            self.manual.rotate(delta, 0.0, frame, pivot);
            self.turned(false);
        }
        self.manual != before
    }

    /// The flip `enabled` about `pivot` from the state a drag began from,
    /// leaving the frame where the pivot puts it.
    fn flip_from(
        &mut self,
        saved: (ViewTransform, PanZoom),
        axis: FlipAxis,
        enabled: bool,
        frame: Point,
        pivot: Point,
    ) -> bool {
        let before = self.manual;
        self.restore(saved);
        if saved.0.flipped(axis) != enabled {
            self.manual.flip(axis, enabled, frame, pivot);
            self.turned(false);
        }
        self.manual != before
    }

    /// Zooms so `selection`, in device pixels, fills the view as far as the
    /// zoom limits allow, and centres it. Returns whether anything changed.
    fn zoom_to_selection(&mut self, selection: Rect) -> bool {
        let Some(geometry) = self.geometry else {
            return false;
        };
        let view = geometry.view;
        if selection.width() <= 0.0 || selection.height() <= 0.0 {
            return false;
        }
        let zoom = (view.width() / selection.width()).min(view.height() / selection.height());
        let before = self.manual.scale();
        let content = geometry.content.center();
        // The content scales about its own centre.
        let about_content = TransformPreferences {
            scale_center: TransformCenter::Target,
            ..self.preferences
        };
        let scaled = self.scale_with(before * zoom, content, about_content);
        let rate = self.manual.scale() / before;
        let Some(after) = self.geometry else {
            return scaled;
        };
        let selected = selection.center();
        let landed = Point::new(
            after.content.center().x + (selected.x - content.x) * rate,
            after.content.center().y + (selected.y - content.y) * rate,
        );
        let centre = view.center();
        let delta = Point::new(centre.x - landed.x, centre.y - landed.y);
        let moved = self.drag_by(delta);
        scaled || moved
    }

    /// Pans by a device-pixel delta within the movement constraint.
    fn drag_by(&mut self, delta: Point) -> bool {
        let Some(geometry) = self.geometry else {
            return false;
        };
        self.glide.cancel();
        self.slide.cancel();
        let preferences = self.preferences;
        let mut remainder = Point::default();
        let moved = self.pan_zoom.drag(
            ViewContext {
                preferences: &preferences,
                order: self.book.read_order,
                geometry,
            },
            &mut self.manual,
            delta,
            &mut remainder,
        );
        if moved {
            self.refresh_geometry();
        }
        moved
    }
}

/// Whether `point` is inside `rect`, edges included.
fn within(rect: &Rect, point: Point) -> bool {
    (rect.min.x..=rect.max.x).contains(&point.x) && (rect.min.y..=rect.max.y).contains(&point.y)
}

/// An angle in degrees brought into `[-180, 180]`.
fn wrap_degrees(degrees: f64) -> f64 {
    let wrapped = (degrees + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped == -180.0 && degrees > 0.0 {
        180.0
    } else {
        wrapped
    }
}

/// The signed angle in degrees, clockwise on screen, from `from` to `to`, as
/// WPF's `Vector.AngleBetween`.
fn angle_between(from: (f64, f64), to: (f64, f64)) -> f64 {
    let cross = from.0 * to.1 - from.1 * to.0;
    let dot = from.0 * to.0 + from.1 * to.1;
    cross.atan2(dot).to_degrees()
}

fn length(vector: (f64, f64)) -> f64 {
    vector.0.hypot(vector.1)
}

impl ReaderView {
    /// How far the slider drags move for each pixel, per NeeView's
    /// `SensitiveDragActionParameter`.
    pub fn set_drag_sensitivity(&mut self, sensitivity: DragSensitivity) {
        self.drag_actions.sensitivity = sensitivity.clamped();
    }

    /// The drag keys that start each action. A drag in progress ends, and
    /// what it showed goes away at once.
    pub fn set_drag_keymap(
        &mut self,
        keys: lt_input::DragKeymap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.set_drag_keymap(keys);
        self.flush_drag_events(window, cx);
        cx.notify();
    }

    /// The rubber band of a marquee zoom in progress, in logical window
    /// pixels, kept inside the page area.
    #[must_use]
    pub const fn marquee(&self) -> Option<Rect> {
        self.drag_actions.marquee
    }

    /// Replaces what starts a native window move, so a test can see it start.
    #[cfg(test)]
    pub(super) fn set_window_mover(&mut self, mover: Box<dyn WindowMover>) {
        self.drag_actions.mover = mover;
    }

    /// The drag action running now, if any.
    #[must_use]
    pub fn active_drag_action(&self) -> Option<DragActionId> {
        self.drag_actions
            .session
            .as_ref()
            .map(|session| session.action)
    }

    /// Runs the steps the router has emitted. Called wherever input can
    /// produce them. A step that ends one drag can only begin nothing new.
    pub(super) fn flush_drag_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        loop {
            let events = self.input.take_drag_events();
            if events.is_empty() {
                break;
            }
            for event in events {
                self.apply_drag_event(event, window, cx);
            }
        }
    }

    fn apply_drag_event(&mut self, event: DragEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.phase {
            DragPhase::Start => {
                if self.begin_drag(&event, window, cx) {
                    self.update_drag(&event, window, cx);
                } else {
                    // Nothing here can take the drag, so it ends, and the
                    // click it spent stays spent.
                    self.input.cancel_drag();
                }
            }
            DragPhase::Update => self.update_drag(&event, window, cx),
            DragPhase::End => self.finish_drag(&event, window, cx),
            DragPhase::Cancel(reason) => self.abandon_drag(reason, cx),
        }
    }

    /// Starts the drag's session. Returns whether the frame can take it.
    fn begin_drag(&mut self, event: &DragEvent, window: &Window, cx: &mut Context<Self>) -> bool {
        self.drag_actions.session = None;
        self.drag_actions.marquee = None;
        self.drag_pan_remainder = Point::default();
        // A drag that moves the view from here saves its state, and a pinch
        // still zooming from older state would put it back.
        self.pinch.cancel();
        if event.action == DragActionId::WindowMove {
            return self.begin_window_move(event, window);
        }
        if self.strip.enabled || !self.frame_drawable {
            return false;
        }
        let transforms = &self.transforms;
        let Some(geometry) = transforms.geometry else {
            return false;
        };
        // Panning needs only the placed frame. The rest also need the view
        // and frame centres the last draw measured.
        let Some((view, frame)) = transforms.centres.or_else(|| {
            (event.action == DragActionId::Move).then(|| (geometry.view, geometry.view.center()))
        }) else {
            return false;
        };
        let scale = f64::from(window.scale_factor());
        let pointer = Point::new(event.origin.x * scale, event.origin.y * scale);
        // Panning from the toolbar's bare strip is how the page has always
        // behaved. Nothing new starts outside the page area.
        if event.action != DragActionId::Move && !within(&self.viewport_rect(window), pointer) {
            return false;
        }
        let preferences = transforms.preferences;
        let target = transforms.manual.target(frame);
        let scale_centre = transforms.base_scale_centre(geometry, pointer);
        self.drag_actions.session = Some(Session {
            action: event.action,
            saved: (transforms.manual, transforms.pan_zoom),
            start_scale: transforms.manual.scale(),
            start_angle: transforms.manual.angle(),
            start_base: transforms.book.base_scale,
            move_ratio: (geometry.content.width() / geometry.view.width())
                .max(geometry.content.height() / geometry.view.height()),
            first: event.origin,
            scale_centre,
            rotate_centre: preferences.rotate_center.resolve(view, target, pointer),
            flip_pivot: preferences.flip_center.resolve(view, target, pointer),
            frame,
        });
        self.pause_slideshow_on_interaction(window, cx);
        self.clear_overlap_cue();
        true
    }

    /// `WindowMove`: NeeView moves a normal window, not a fullscreen or
    /// maximized one, while the buttons are held. Here the platform takes
    /// over the pointer for the move and may never report the release, so the
    /// drag ends as it begins and the router forgets the held buttons. When
    /// the platform declines, the buttons are still down, so only the click is
    /// spent. The page is not touched and no session starts. Returns false
    /// either way, so the router ends the drag.
    fn begin_window_move(&mut self, event: &DragEvent, window: &Window) -> bool {
        let scale = f64::from(window.scale_factor());
        let pointer = Point::new(event.origin.x * scale, event.origin.y * scale);
        if !window.is_fullscreen()
            && !self.maximized(window)
            && within(&self.viewport_rect(window), pointer)
            && self.drag_actions.mover.start(window)
        {
            // The platform now owns the pointer and may swallow every
            // release, so the buttons are forgotten rather than left to turn
            // the next plain click into a chord with them.
            self.input.release_pointer();
        }
        false
    }

    fn update_drag(&mut self, event: &DragEvent, window: &Window, cx: &mut Context<Self>) {
        let Some(mut session) = self.drag_actions.session.take() else {
            return;
        };
        let scale = f64::from(window.scale_factor());
        let at = event.at;
        let sensitivity = self.drag_actions.sensitivity;
        let mut keep = true;
        let mut changed = false;
        match session.action {
            DragActionId::Move | DragActionId::MoveScale => {
                // NeeView's `MoveScale` moves the page faster the larger it
                // is against the view, never slower than the pointer.
                let rate = if session.action == DragActionId::MoveScale {
                    (session.move_ratio * sensitivity.move_scale).max(1.0)
                } else {
                    1.0
                };
                let delta = Point::new(event.delta.x * scale * rate, event.delta.y * scale * rate);
                if !self.pan_drag(delta, cx) {
                    self.input.cancel_drag();
                    self.drag_pan_remainder = Point::default();
                    keep = false;
                }
            }
            DragActionId::Scale => {
                let centre = Logical {
                    x: session.scale_centre.x / scale,
                    y: session.scale_centre.y / scale,
                };
                let from = (session.first.x - centre.x, session.first.y - centre.y);
                if length(from) < SCALE_MIN_RADIUS {
                    session.first = at;
                } else {
                    let to = (at.x - centre.x, at.y - centre.y);
                    let target = length(to) / length(from) * session.start_scale;
                    changed =
                        self.transforms
                            .scale_from(session.saved, target, session.scale_centre);
                }
            }
            DragActionId::ScaleSlider => {
                let sweep = (at.x - session.first.x) * SCALE_SLIDER_RATE * sensitivity.scale_slider;
                let target = 2f64.powf(sweep) * session.start_scale;
                changed = self
                    .transforms
                    .scale_from(session.saved, target, session.scale_centre);
            }
            DragActionId::BaseScale => {
                let centre = Logical {
                    x: session.scale_centre.x / scale,
                    y: session.scale_centre.y / scale,
                };
                let from = (session.first.x - centre.x, session.first.y - centre.y);
                if length(from) < SCALE_MIN_RADIUS {
                    session.first = at;
                } else {
                    let to = (at.x - centre.x, at.y - centre.y);
                    let target = length(to) / length(from) * session.start_base;
                    changed = self.base_scale_from(&session, target);
                }
            }
            DragActionId::BaseScaleSlider => {
                let sweep =
                    (at.x - session.first.x) * SCALE_SLIDER_RATE * sensitivity.base_scale_slider;
                let target = 2f64.powf(sweep) * session.start_base;
                changed = self.base_scale_from(&session, target);
            }
            DragActionId::Angle => {
                let centre = Logical {
                    x: session.rotate_centre.x / scale,
                    y: session.rotate_centre.y / scale,
                };
                let from = (session.first.x - centre.x, session.first.y - centre.y);
                if length(from) < ANGLE_MIN_RADIUS {
                    session.first = at;
                } else {
                    let to = (at.x - centre.x, at.y - centre.y);
                    let angle = wrap_degrees(session.start_angle + angle_between(from, to));
                    changed = self.transforms.rotate_from(
                        session.saved,
                        angle,
                        session.frame,
                        session.rotate_centre,
                    );
                }
            }
            DragActionId::AngleSlider => {
                let sweep = (session.first.x - at.x) * ANGLE_SLIDER_RATE * sensitivity.angle_slider;
                let angle = wrap_degrees(session.start_angle + sweep);
                changed = self.transforms.rotate_from(
                    session.saved,
                    angle,
                    session.frame,
                    session.rotate_centre,
                );
            }
            DragActionId::FlipHorizontal => {
                changed = self.flip_drag(&mut session, at, FlipAxis::Horizontal);
            }
            DragActionId::FlipVertical => {
                changed = self.flip_drag(&mut session, at, FlipAxis::Vertical);
            }
            DragActionId::MarqueeZoom => {
                self.drag_actions.marquee = self.marquee_between(session.first, at, scale);
                cx.notify();
            }
            // The platform moves the window with no session, and the router
            // draws the gesture.
            DragActionId::WindowMove | DragActionId::Gesture => keep = false,
        }
        if changed {
            self.clear_overlap_cue();
            cx.notify();
        }
        if keep {
            self.drag_actions.session = Some(session);
        }
    }

    /// Ends any active drag as committed by a command (for example, when the
    /// window is about to replace its book or close) and returns the committed
    /// base scale if a base-scale drag was in progress.
    pub fn commit_active_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<f64> {
        self.flush_drag_events(window, cx);
        let is_base_scale = self.drag_actions.session.as_ref().is_some_and(|session| {
            matches!(
                session.action,
                DragActionId::BaseScale | DragActionId::BaseScaleSlider
            )
        });
        if self.input.end_drag(lt_input::DragCancel::Command) {
            self.flush_drag_events(window, cx);
            return is_base_scale.then_some(self.transforms.book.base_scale);
        }
        None
    }

    /// Tells the host and the loader the base scale a finished drag settled
    /// on. The host hears first, in this update, and so before anything can
    /// reopen the book; the loader's copy follows in its turn, which keeps its
    /// own later reports right. A drag that put it back never told anyone, so
    /// there is nothing to undo.
    fn commit_base_scale(&self, session: &Session, cx: &mut Context<Self>) {
        if !matches!(
            session.action,
            DragActionId::BaseScale | DragActionId::BaseScaleSlider
        ) {
            return;
        }
        self.record_base_scale(cx);
    }

    pub(super) fn record_base_scale(&self, cx: &mut Context<Self>) {
        let base_scale = self.transforms.book.base_scale;
        // Sending fails only once the loader has stopped.
        let _ = self
            .commands
            .try_send(Navigation::new(self.intent, Command::BaseScale(base_scale)));
        cx.emit(BaseScaleChanged(base_scale));
    }

    pub(super) fn step_base_scale(
        &mut self,
        fraction: f64,
        snap: bool,
        increase: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let transforms = &mut self.transforms;
        let Some(geometry) = transforms.geometry else {
            return;
        };
        let start = transforms.book.base_scale;
        let target = lt_core::pan_zoom::zoom_scale(start, fraction.clamp(0.0, 1.0), snap, increase);
        let centre = transforms.base_scale_centre(geometry, Transforms::pointer(window));
        if transforms.base_scale_from(
            (transforms.manual, transforms.pan_zoom),
            start,
            target,
            centre,
            self.sizing.preferences.base_scale_enabled,
        ) {
            self.record_base_scale(cx);
        }
    }

    /// Sets the book's base scale to `target` about the drag's scale centre,
    /// from the state the drag began from.
    fn base_scale_from(&mut self, session: &Session, target: f64) -> bool {
        let enabled = self.sizing.preferences.base_scale_enabled;
        self.transforms.base_scale_from(
            session.saved,
            session.start_base,
            target,
            session.scale_centre,
            enabled,
        )
    }

    /// NeeView's flip drag: crossing the margin sideways or up and down sets
    /// the flip, and moves the mark so the next crossing is a margin further.
    /// The flip is set on the transform the drag began from.
    fn flip_drag(&mut self, session: &mut Session, at: Logical, axis: FlipAxis) -> bool {
        let (first, now) = match axis {
            FlipAxis::Horizontal => (&mut session.first.x, at.x),
            FlipAxis::Vertical => (&mut session.first.y, at.y),
        };
        let enabled = if *first + FLIP_MARGIN < now {
            *first = now - FLIP_MARGIN;
            true
        } else if *first - FLIP_MARGIN > now {
            *first = now + FLIP_MARGIN;
            false
        } else {
            return false;
        };
        self.transforms.flip_from(
            session.saved,
            axis,
            enabled,
            session.frame,
            session.flip_pivot,
        )
    }

    fn finish_drag(&mut self, event: &DragEvent, window: &Window, cx: &mut Context<Self>) {
        self.drag_actions.marquee = None;
        let Some(session) = self.drag_actions.session.take() else {
            return;
        };
        self.drag_pan_remainder = Point::default();
        self.commit_base_scale(&session, cx);
        // The release decides where the band ends, not the last move.
        let scale = f64::from(window.scale_factor());
        if session.action == DragActionId::MarqueeZoom
            && let Some(rect) = self.marquee_between(session.first, event.at, scale)
            && rect.width() > 0.0
            && rect.height() > 0.0
        {
            let selection = Rect::new(
                rect.min.x * scale,
                rect.min.y * scale,
                rect.max.x * scale,
                rect.max.y * scale,
            );
            if self.transforms.zoom_to_selection(selection) {
                self.clear_overlap_cue();
            }
        }
        cx.notify();
    }

    /// The band from `from` to `to`, in logical pixels, kept inside the page
    /// area.
    fn marquee_between(&self, from: Logical, to: Logical, scale: f64) -> Option<Rect> {
        let view = self.transforms.geometry?.view;
        let view = Rect::new(
            view.min.x / scale,
            view.min.y / scale,
            view.max.x / scale,
            view.max.y / scale,
        );
        let clamp = |point: Logical| {
            (
                point.x.clamp(view.min.x, view.max.x),
                point.y.clamp(view.min.y, view.max.y),
            )
        };
        let (a, b) = (clamp(from), clamp(to));
        Some(Rect::new(
            a.0.min(b.0),
            a.1.min(b.1),
            a.0.max(b.0),
            a.1.max(b.1),
        ))
    }

    /// Ends the drag without finishing it. The view goes back to how the drag
    /// found it unless a command or a new frame has changed what that means.
    fn abandon_drag(&mut self, reason: DragCancel, cx: &mut Context<Self>) {
        let marquee = self.drag_actions.marquee.take();
        self.drag_pan_remainder = Point::default();
        let Some(session) = self.drag_actions.session.take() else {
            if marquee.is_some() {
                cx.notify();
            }
            return;
        };
        if !reason.restores() {
            self.commit_base_scale(&session, cx);
        }
        if reason.restores() {
            match session.action {
                // A pan or a band leaves nothing to put back.
                DragActionId::Move
                | DragActionId::MoveScale
                | DragActionId::MarqueeZoom
                | DragActionId::WindowMove
                | DragActionId::Gesture => {}
                DragActionId::BaseScale | DragActionId::BaseScaleSlider => {
                    let enabled = self.sizing.preferences.base_scale_enabled;
                    self.transforms
                        .restore_base(session.saved, session.start_base, enabled);
                }
                _ => self.transforms.restore(session.saved),
            }
        }
        cx.notify();
    }

    /// The rubber band of a marquee zoom, over the page.
    pub(super) fn marquee_overlay(&self, window: &Window) -> Option<impl IntoElement> {
        let rect = self.drag_actions.marquee?;
        let bounds = self.reader_bounds(window);
        let theme = &self.appearance.theme;
        let ink = paint(theme.color(ColorToken::OsdForeground));
        let halo = paint(theme.color(ColorToken::OsdBackground));
        // Window pixels are far inside `f32`'s exact range.
        #[allow(clippy::cast_possible_truncation)]
        let size = |extent: f64| px(extent as f32);
        // An outline of the OSD ink inside one of its background, so the band
        // reads over any page.
        Some(
            div()
                .id("marquee-zoom")
                .absolute()
                .left(size(rect.min.x - 1.0) - bounds.left())
                .top(size(rect.min.y - 1.0) - bounds.top())
                .w(size(rect.width() + 2.0))
                .h(size(rect.height() + 2.0))
                .border_1()
                .border_color(halo.opacity(alpha::HOVER_BORDER))
                .child(
                    div()
                        .size_full()
                        .bg(ink.opacity(alpha::SELECTED_FILL))
                        .border_1()
                        .border_color(ink.opacity(alpha::HOVER_BORDER)),
                ),
        )
    }
}

#[cfg(test)]
mod math_tests {
    use super::*;

    #[test]
    fn angles_wrap_into_a_half_turn_either_way() {
        for (degrees, expected) in [
            (0.0, 0.0),
            (90.0, 90.0),
            (180.0, 180.0),
            (181.0, -179.0),
            (-181.0, 179.0),
            (360.0, 0.0),
            (-360.0, 0.0),
            (540.0, 180.0),
            (-180.0, -180.0),
            (725.0, 5.0),
        ] {
            assert!(
                (wrap_degrees(degrees) - expected).abs() < 1e-9,
                "{degrees}: {}",
                wrap_degrees(degrees)
            );
        }
    }

    #[test]
    fn the_angle_between_vectors_is_clockwise_on_screen() {
        let right = (1.0, 0.0);
        let down = (0.0, 1.0);
        assert!((angle_between(right, down) - 90.0).abs() < 1e-9);
        assert!((angle_between(down, right) + 90.0).abs() < 1e-9);
        assert!(angle_between(right, right).abs() < 1e-9);
        assert!((angle_between(right, (-1.0, 0.0)).abs() - 180.0).abs() < 1e-9);
        assert!((length((3.0, 4.0)) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn sensitivity_stays_in_neeviews_range() {
        let wild = DragSensitivity {
            scale_slider: 9.0,
            angle_slider: f64::NAN,
            base_scale_slider: -3.0,
            move_scale: 2.5,
        };
        assert_eq!(
            wild.clamped(),
            DragSensitivity {
                scale_slider: 2.0,
                angle_slider: 1.0,
                base_scale_slider: 0.0,
                move_scale: 2.0,
            }
        );
        let low = DragSensitivity {
            scale_slider: -1.0,
            angle_slider: 0.5,
            ..DragSensitivity::default()
        };
        assert_eq!(low.clamped().scale_slider, 0.0);
        assert_eq!(DragSensitivity::default().scale_slider, 1.0);
    }

    #[test]
    fn a_base_scale_stays_a_positive_rounded_number_within_the_zoom_limits() {
        assert_eq!(base_scale_value(f64::NAN), None);
        assert_eq!(base_scale_value(1.234_567_8), Some(1.234_57));
        assert_eq!(base_scale_value(0.0), Some(0.00098));
        assert_eq!(base_scale_value(-4.0), base_scale_value(0.0));
        assert_eq!(base_scale_value(1e9), Some(ZOOM_LIMITS.1));
        assert_eq!(base_scale_value(f64::INFINITY), Some(ZOOM_LIMITS.1));
        assert_eq!(base_scale_value(f64::NEG_INFINITY), base_scale_value(0.0));
    }

    #[test]
    fn a_disabled_base_scale_lays_the_page_out_at_one() {
        assert_eq!(effective_base(1.5, true), 1.5);
        assert_eq!(effective_base(1.5, false), 1.0);
    }

    /// A page twice as wide as its 400 px view, pushed against the left edge
    /// by the frame's origin, in a reader whose scale centre is automatic.
    fn left_aligned_wide_page() -> Transforms {
        use crate::reader::ReaderOptions;
        use lt_core::{pan_zoom::MovementConstraint, stretch::FittedPage};

        let mut options = ReaderOptions::default();
        options.transforms.scale_center = TransformCenter::Auto;
        options.transforms.movement = MovementConstraint::None;
        let mut transforms = Transforms::new(&options);
        transforms.pan_zoom.detach();
        let canvas = Rect::new(0.0, 0.0, 400.0, 400.0);
        let fit = FittedPage {
            destination: Rect::new(-200.0, 0.0, 600.0, 400.0),
            scale: 1.0,
        };
        transforms.place(canvas.center(), 0.0, canvas, 1.0, [Some(fit), None]);
        transforms.manual.shift(Point::new(200.0, 0.0));
        transforms.refresh_geometry();
        transforms
    }

    /// The automatic scale centre a drag measures at its start.
    fn auto_centre(transforms: &Transforms) -> Point {
        transforms
            .pan_zoom
            .auto_zoom_centre(transforms.geometry.expect("a placed frame"))
    }

    fn content_span(transforms: &Transforms) -> (f64, f64) {
        let content = transforms.geometry.expect("a placed frame").content;
        (content.min.x, content.max.x)
    }

    #[test]
    fn consecutive_automatic_base_scale_drags_hold_the_pivot_at_exact_fit() {
        let mut transforms = left_aligned_wide_page();
        assert_eq!(content_span(&transforms), (0.0, 800.0));
        let start = (transforms.manual, transforms.pan_zoom);
        let pivot = auto_centre(&transforms);
        assert_eq!(pivot.x, 0.0, "the page has room, so it holds its left edge");

        // Halving it holds the left edge, and ends at an exact fit.
        assert!(transforms.base_scale_from(start, 1.0, 0.5, pivot, true));
        assert_eq!(content_span(&transforms), (0.0, 400.0));
        assert_eq!(transforms.book.base_scale, 0.5);

        // Doubling it again from exact fit, where the page has no room to say
        // where it was held, goes back to the left edge.
        let second = (transforms.manual, transforms.pan_zoom);
        let pivot = auto_centre(&transforms);
        assert_eq!(pivot.x, 0.0, "the held pivot is remembered");
        assert!(transforms.base_scale_from(second, 0.5, 1.0, pivot, true));
        assert_eq!(content_span(&transforms), (0.0, 800.0));
    }

    #[test]
    fn a_cancelled_automatic_base_scale_drag_leaves_the_pivot_it_found() {
        let mut transforms = left_aligned_wide_page();
        let start = (transforms.manual, transforms.pan_zoom);
        let pivot = auto_centre(&transforms);
        assert!(transforms.base_scale_from(start, 1.0, 0.5, pivot, true));
        assert_ne!(transforms.pan_zoom, start.1, "the drag recorded its pivot");
        transforms.restore_base(start, 1.0, true);
        assert_eq!(transforms.pan_zoom, start.1);
        assert_eq!(transforms.manual, start.0);
        assert_eq!(transforms.book.base_scale, 1.0);
        assert_eq!(content_span(&transforms), (0.0, 800.0));
    }

    #[test]
    fn a_sweep_that_never_left_keeps_a_base_scale_a_drag_would_not_store() {
        for stored in [2048.0, 1.234_567_8, 0.000_1] {
            let mut transforms = left_aligned_wide_page();
            transforms.book.base_scale = stored;
            let start = (transforms.manual, transforms.pan_zoom);
            let pivot = auto_centre(&transforms);
            assert!(
                !transforms.base_scale_from(start, stored, stored, pivot, true),
                "{stored}"
            );
            assert_eq!(transforms.book.base_scale, stored);
            assert_eq!(transforms.manual, start.0);
            // Leaving it is a change, which a drag does store.
            assert!(transforms.base_scale_from(start, stored, stored * 1.5, pivot, true));
            assert_ne!(transforms.book.base_scale, stored);
        }
    }
}
