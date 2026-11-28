//! Drag actions that move, zoom, rotate and flip the page.
//!
//! [`lt_input::InputRouter`] decides which action a drag is and emits its steps
//! as [`DragEvent`]s. This module is the other half: it runs them on the
//! visible frame, after NeeView's `DragActionControl` classes. `Move` pans,
//! `Scale` and `ScaleSlider` zoom, `Angle` and `AngleSlider` rotate,
//! `FlipHorizontal` and `FlipVertical` mirror, and `MarqueeZoom` rubber-bands a
//! region and zooms to it on release.
//!
//! Every action keeps the transform and the position state the drag began
//! from. Ending the drag keeps what it did. A cancel by Escape, by losing
//! focus, by a text field, an overlay or loupe mode, or by another button,
//! puts them back, so a cancelled drag leaves nothing behind. A command that
//! ran meanwhile, or a new frame, keeps the drag's work, since "before" is no
//! longer what the drag started from.

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, Window, div, px,
};
use lt_core::{
    geom::{Point, Rect},
    pan_zoom::{PanZoom, ViewContext, Zoom},
    view_transform::{FlipAxis, TransformCenter, TransformPreferences, ViewTransform},
};
use lt_input::{DragActionId, DragCancel, DragEvent, DragPhase, mouse::Point as Logical};
use lt_theme::ColorToken;

use super::{
    ReaderView,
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
/// `ScaleSlider`'s doublings per logical pixel at sensitivity 1.
const SCALE_SLIDER_RATE: f64 = 0.01;
/// `AngleSlider`'s degrees per logical pixel at sensitivity 1.
const ANGLE_SLIDER_RATE: f64 = 0.5;

/// NeeView's `SensitiveDragActionParameter.Sensitivity`, for the two slider
/// actions. Each is in `[0, 2]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragSensitivity {
    /// `ScaleSlider`.
    pub scale_slider: f64,
    /// `AngleSlider`.
    pub angle_slider: f64,
}

impl Default for DragSensitivity {
    fn default() -> Self {
        Self {
            scale_slider: 1.0,
            angle_slider: 1.0,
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
        }
    }
}

/// What a drag keeps while it runs.
struct Session {
    action: DragActionId,
    /// The transform and position state when the drag began.
    saved: (ViewTransform, PanZoom),
    start_scale: f64,
    start_angle: f64,
    /// NeeView's `Context.First`, in logical pixels: where the sweep is
    /// measured from. `Scale`, `Angle` and the flips move it.
    first: Logical,
    /// The zoom centre in device pixels, resolved once when the drag began so
    /// the radius `Scale` measures and the point the zoom holds still agree.
    scale_centre: Point,
    rotate_centre: Point,
    flip_pivot: Point,
    frame: Point,
    /// The flip the drag has last set, which the flip actions apply to the
    /// transform the drag began from.
    flip: Option<bool>,
}

/// The drag actions' state on the reader.
#[derive(Default)]
pub(super) struct DragActions {
    sensitivity: DragSensitivity,
    session: Option<Session>,
    marquee: Option<Rect>,
}

impl Transforms {
    /// Puts back the transform and position state a drag began from.
    fn restore(&mut self, saved: (ViewTransform, PanZoom)) {
        self.glide.cancel();
        self.slide.cancel();
        self.manual = saved.0;
        self.pan_zoom = saved.1;
        self.discard_pending_snap();
        self.refresh_geometry();
    }

    /// The zoom `target` from the state a drag began from, about `centre` in
    /// device pixels, within the zoom limits and the movement constraint.
    /// Every update starts again from `saved`, so the position is rounded
    /// once and does not depend on how finely the pointer's moves arrive.
    fn scale_from(&mut self, saved: (ViewTransform, PanZoom), target: f64, centre: Point) -> bool {
        let before = self.manual;
        self.restore(saved);
        let about = TransformPreferences {
            scale_center: TransformCenter::Cursor,
            ..self.preferences
        };
        self.scale_with(target, centre, about);
        self.manual != before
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
        if !target.is_finite() || target <= 0.0 {
            return false;
        }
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

/// Where `PanZoom` anchors a zoom about `TransformCenter::Auto`: the point of
/// the view at the same fraction as the content centre has of the range it
/// can travel. A content that fills the view on an axis has no such range,
/// and the view's middle stands in, where `PanZoom` keeps its last answer.
pub(super) fn auto_centre(content: Rect, view: Rect) -> Point {
    let rate = |content: (f64, f64), view: (f64, f64)| {
        let half = 0.5 * (content.1 - content.0);
        let (low, high) = (view.0 + half, view.1 - half);
        if (high - low).abs() > 0.01 {
            (0.5 * (content.0 + content.1) - low) / (high - low)
        } else {
            0.5
        }
    };
    let x = rate((content.min.x, content.max.x), (view.min.x, view.max.x));
    let y = rate((content.min.y, content.max.y), (view.min.y, view.max.y));
    Point::new(
        view.min.x + view.width() * x,
        view.min.y + view.height() * y,
    )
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
        let scale_centre = match preferences.scale_center {
            TransformCenter::View => geometry.view.center(),
            TransformCenter::Auto => auto_centre(geometry.content, geometry.view),
            TransformCenter::Target => geometry.content.center(),
            TransformCenter::Cursor => pointer,
        };
        self.drag_actions.session = Some(Session {
            action: event.action,
            saved: (transforms.manual, transforms.pan_zoom),
            start_scale: transforms.manual.scale(),
            start_angle: transforms.manual.angle(),
            first: event.origin,
            scale_centre,
            rotate_centre: preferences.rotate_center.resolve(view, target, pointer),
            flip_pivot: preferences.flip_center.resolve(view, target, pointer),
            frame,
            flip: None,
        });
        self.pause_slideshow_on_interaction(window, cx);
        self.clear_overlap_cue();
        true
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
            DragActionId::Move => {
                let delta = Point::new(event.delta.x * scale, event.delta.y * scale);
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
            // Never started as drags.
            DragActionId::BaseScale
            | DragActionId::BaseScaleSlider
            | DragActionId::MoveScale
            | DragActionId::WindowMove
            | DragActionId::Gesture => keep = false,
        }
        if changed {
            self.clear_overlap_cue();
            cx.notify();
        }
        if keep {
            self.drag_actions.session = Some(session);
        }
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
        session.flip = Some(enabled);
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
        let moves_view = !matches!(
            session.action,
            DragActionId::Move | DragActionId::MarqueeZoom
        );
        if reason.restores() && moves_view {
            self.transforms.restore(session.saved);
        }
        cx.notify();
    }

    /// The rubber band of a marquee zoom, over the page.
    pub(super) fn marquee_overlay(&self) -> Option<impl IntoElement> {
        let rect = self.drag_actions.marquee?;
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
                .left(size(rect.min.x - 1.0))
                .top(size(rect.min.y - 1.0))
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
        };
        assert_eq!(
            wild.clamped(),
            DragSensitivity {
                scale_slider: 2.0,
                angle_slider: 1.0
            }
        );
        let low = DragSensitivity {
            scale_slider: -1.0,
            angle_slider: 0.5,
        };
        assert_eq!(low.clamped().scale_slider, 0.0);
        assert_eq!(DragSensitivity::default().scale_slider, 1.0);
    }
}
