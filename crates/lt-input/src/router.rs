//! Turning key, mouse and wheel events into registered commands.
//!
//! The window system's events arrive already reduced to chords, buttons,
//! pointer positions and rotation units. The router applies the keymap,
//! reading-order reversal, key repeat, access keys and wheel rules. It tracks
//! held buttons, the click, drag or gesture in progress, the two wheel
//! counters and any pending key sequence. The caller supplies the context
//! and time.
//!
//! [`InputRouter::explain`] answers what any input would do, with the same
//! rules and without changing that state, for the binding inspector.

use std::time::Duration;

use lt_command::{CommandId, InputSettings, Invocation, Source};
use lt_core::book_setting::ReadOrder;

use crate::{
    chord::{Chord, Key, Modifiers, NamedKey},
    drag::{ActiveDrag, DragActionId, DragCancel, DragEvent, DragKey, DragKeymap, DragPhase},
    focus::VIEWER_LOUPE_SCOPE,
    gesture::{
        Gesture, GestureBuilder, GestureHudState, GestureNext, MINIMUM_GESTURE_DISTANCE, TapZone,
    },
    inspect::{
        Bound, Continuation, Explanation, Input, Scope, Shadowed, ShadowedBy, Verdict, reports,
    },
    keymap::{Binding, Keymap, KeymapError, Overrides, Slot},
    mouse::{MouseRecognizer, Point, TOUCH_DRAG_DISTANCE},
    sequence::{self, KeySequence},
    tap_grid::{TapArea, TapZoneGrid},
    trigger::{Button, MouseAction, MouseTrigger, Trigger, Wheel},
    wheel::{MAX_NOTCHES, WheelCounter},
};

/// Where input is going.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    /// The page, or chrome that is not a text field. The keymap applies.
    Viewer,
    /// The page while magnifying glass (loupe) mode is active (`viewer.loupe`).
    /// When `wheel_scaling` is true, vertical wheel turns scale the loupe
    /// instead of firing normal wheel page-turn or scroll bindings.
    ViewerLoupe {
        /// Mirrors `Loupe.IsWheelScalingEnabled`.
        wheel_scaling: bool,
    },
    /// A focused text field, such as the settings search, a colour's hex code
    /// or a list filter. It owns typing and navigation, and viewer bindings
    /// never fire.
    TextInput,
    /// A text field with an open input-method composition. The input method
    /// owns the keyboard, the mouse and the wheel: no binding fires, not even
    /// an application command, and an Alt chord is left to the engine whether
    /// or not access keys are on.
    Composing,
}

impl Context {
    /// Canonical input scope name for this context.
    #[must_use]
    pub const fn scope(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::ViewerLoupe { .. } => VIEWER_LOUPE_SCOPE,
            Self::TextInput => "text-input",
            Self::Composing => "composing",
        }
    }

    /// Whether a text field, composing or not, owns the event.
    pub const fn in_text(self) -> bool {
        matches!(self, Self::TextInput | Self::Composing)
    }

    /// Whether input targets the reader viewport (normal or loupe mode).
    pub const fn in_viewer(self) -> bool {
        matches!(self, Self::Viewer | Self::ViewerLoupe { .. })
    }

    /// Whether magnifying glass (loupe) mode is active.
    pub const fn in_loupe(self) -> bool {
        matches!(self, Self::ViewerLoupe { .. })
    }
}

/// What the router needs to know about the moment of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scene {
    /// Where input is going.
    pub context: Context,
    /// The open book's reading order, which decides whether a reversible page
    /// command runs as its partner.
    pub book: ReadOrder,
    /// Time since the reader opened.
    pub at: Duration,
}

/// What the reader should do with an event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// Run the command `times` times, each from where the last left the view.
    /// Reversal is already applied. A wheel event that completes no notch
    /// still ran a binding, so it is `times: 0` and the event is handled.
    Run {
        /// What to run.
        invocation: Invocation,
        /// How many times.
        times: u32,
    },
    /// The chords so far start a key sequence: the router waits for the next
    /// chord, and [`InputRouter::continuations`] lists what can follow.
    Pending(KeySequence),
    /// A key sequence or drawn mouse gesture ended without a command. The
    /// event that ended it does nothing else.
    Cancelled,
    /// The key is a repeat of one that runs once. Consume it and do nothing.
    Held,
    /// A focused text field owns the event.
    Captured,
    /// Access keys are off and an unbound Alt chord was consumed.
    AccessKey,
    /// Nothing is bound to the event.
    Unbound,
}

impl Outcome {
    /// Whether the reader should treat the event as used up, so that it
    /// reaches nobody else.
    pub const fn consumed(&self) -> bool {
        !matches!(self, Self::Unbound)
    }

    const fn once(invocation: Invocation) -> Self {
        Self::Run {
            invocation,
            times: 1,
        }
    }
}

/// The chords of a sequence that wait for the next one, and since when.
#[derive(Clone, Copy, Debug)]
struct Pending {
    sequence: KeySequence,
    since: Duration,
}

/// Where a key goes when no sequence waits.
enum KeyRoute {
    /// A text field or an input method takes it.
    Captured(Scope),
    /// The binding runs. In a text field only an application command does.
    Binding(Binding),
    /// It starts a key sequence.
    Prefix,
    /// Access keys are off and the Alt chord is consumed.
    AccessKey,
    /// Nothing answers it.
    Unbound,
}

/// One claimed finger, waiting for a tap, hold, or directional stroke.
#[derive(Clone, Debug)]
struct TouchStroke {
    origin: Point,
    hold_position: Option<Point>,
    gesture: Option<GestureBuilder>,
}

/// The keymap and the state of the devices that feed it.
#[derive(Clone, Debug)]
pub struct InputRouter {
    settings: InputSettings,
    keymap: Keymap,
    mouse: MouseRecognizer,
    mouse_gesture: Option<GestureBuilder>,
    touch: Option<TouchStroke>,
    drags: DragKeymap,
    /// Where the latest press went down, which a drag starts from.
    pressed_at: Point,
    /// The drag action in progress, once the pointer crossed the drag distance.
    drag: Option<ActiveDrag>,
    /// The drag's steps since they were last taken.
    drag_events: Vec<DragEvent>,
    tap_grid: TapZoneGrid,
    vertical: WheelCounter,
    horizontal: WheelCounter,
    pending: Option<Pending>,
    /// The chord that last completed or ended a key sequence. The router
    /// has no key-up event, so its repeats are told apart from new presses
    /// until another chord is pressed.
    spent: Option<Chord>,
    /// Escape cancelled a drag, and repeats of the key stay spent whatever
    /// modifiers it is held with until another key goes down.
    spent_escape: bool,
    /// A drag stopped because its modifiers matched no action, with the
    /// buttons it held. The click stays spent, and a move with modifiers that
    /// match an action starts it from there.
    stalled: Option<crate::Buttons>,
    /// The modifiers and buttons the gesture in progress was armed with.
    gesture_key: DragKey,
}

impl InputRouter {
    /// A router for `settings` with the user's `overrides`.
    pub fn new(settings: InputSettings, overrides: &Overrides) -> Result<Self, KeymapError> {
        let keymap = Keymap::new(settings.preset, overrides)?;
        let drags = keymap.drag_keymap().clone();
        let tap_grid = *keymap.tap_grid();
        Ok(Self {
            settings,
            keymap,
            mouse: MouseRecognizer::default(),
            mouse_gesture: None,
            touch: None,
            drags,
            pressed_at: Point::default(),
            drag: None,
            drag_events: Vec::new(),
            tap_grid,
            vertical: WheelCounter::default(),
            horizontal: WheelCounter::default(),
            pending: None,
            spent: None,
            spent_escape: false,
            stalled: None,
            gesture_key: DragKey::NONE,
        })
    }

    /// The settings the router follows.
    pub const fn settings(&self) -> &InputSettings {
        &self.settings
    }

    /// The grid that decides which tap zone a tap lands in.
    pub const fn tap_grid(&self) -> &TapZoneGrid {
        &self.tap_grid
    }

    /// Replaces the tap-zone grid directly, keeping held buttons and any click
    /// in progress. A later [`Self::reconfigure`] applies the grid from its
    /// overrides.
    pub const fn set_tap_grid(&mut self, grid: TapZoneGrid) {
        self.tap_grid = grid;
        self.keymap.set_tap_grid(grid);
    }

    /// The keys that start the drag actions.
    pub const fn drag_keymap(&self) -> &DragKeymap {
        &self.drags
    }

    /// Replaces the keys that start the drag actions directly. A drag in
    /// progress ends without finishing, since its action may no longer be bound
    /// to the buttons held. A later [`Self::reconfigure`] applies the drag keys
    /// from its overrides.
    pub fn set_drag_keymap(&mut self, drags: DragKeymap) {
        self.stalled = None;
        self.abandon_drag(DragCancel::Command);
        self.mouse.cancel_drag();
        if self.mouse_gesture.is_some()
            && drags.resolve(self.gesture_key) != Some(DragActionId::Gesture)
        {
            self.mouse_gesture = None;
            self.gesture_key = DragKey::NONE;
        }
        self.drags = drags.clone();
        self.keymap.set_drag_keymap(drags);
    }

    /// The effective keymap.
    pub const fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Replaces the settings and overrides, keeping the buttons held. A key
    /// sequence that was waiting ends, since its bindings may have changed, and
    /// an active drag ends only when the drag keymap itself changed. The router
    /// is unchanged if the keymap cannot be built.
    pub fn reconfigure(
        &mut self,
        settings: InputSettings,
        overrides: &Overrides,
    ) -> Result<(), KeymapError> {
        let keymap = Keymap::new(settings.preset, overrides)?;
        let drags = keymap.drag_keymap().clone();
        let tap_grid = *keymap.tap_grid();
        self.keymap = keymap;
        self.settings = settings;
        if self.drags != drags {
            self.end_drag(DragCancel::Command);
            if self.mouse_gesture.is_some()
                && drags.resolve(self.gesture_key) != Some(DragActionId::Gesture)
            {
                self.mouse_gesture = None;
                self.gesture_key = DragKey::NONE;
                self.mouse.cancel_drag();
            }
            self.drags = drags;
        }
        self.tap_grid = tap_grid;
        self.pending = None;
        self.spent = None;
        self.spent_escape = false;
        Ok(())
    }

    /// A key went down, or repeated.
    pub fn key(&mut self, scene: Scene, chord: Chord, repeat: bool) -> Outcome {
        // Escape abandons a drag, or a gesture that has strokes, and the
        // button's release then ends nothing. Before the first stroke it is an
        // ordinary key.
        // A drag ends on Escape even with the modifiers that started it held,
        // including when paused for modifiers that match no action.
        if scene.context == Context::Viewer
            && ((chord.key == Key::Named(NamedKey::Escape) && self.drag_in_progress())
                || (sequence::is_escape(&chord)
                    && self
                        .active_gesture()
                        .is_some_and(|(drawn, _)| !drawn.is_empty())))
        {
            // The cancelling Escape ends a waiting key sequence too, and its
            // repeats stay spent until another chord is pressed.
            self.spent_escape |= self.end_drag(DragCancel::Escape);
            self.cancel_click();
            self.pending = None;
            self.spent = Some(chord);
            return if repeat {
                Outcome::Held
            } else {
                Outcome::Cancelled
            };
        }
        if scene.context != Context::Viewer {
            // A text field or an input method has the keyboard now: no
            // sequence waits across it, and a composition's keys are its own.
            self.pending = None;
        }
        if let Some(pending) = self.pending {
            if scene.at.saturating_sub(pending.since) < sequence::TIMEOUT {
                return self.continue_sequence(scene, pending.sequence, chord, repeat);
            }
            // Timed out: the chord starts afresh.
            self.pending = None;
        }
        // The key that ended a sequence, held down, does not run as a
        // plain key of its own.
        if repeat
            && (self.spent == Some(chord)
                || (self.spent_escape && chord.key == Key::Named(NamedKey::Escape)))
        {
            return Outcome::Held;
        }
        if !repeat {
            self.spent = None;
            self.spent_escape = false;
        }
        match self.route_key(scene.context, chord) {
            KeyRoute::Captured(_) => Outcome::Captured,
            KeyRoute::Binding(binding) => {
                if repeat && !binding.invocation.id().repeats_when_held() {
                    Outcome::Held
                } else {
                    Outcome::once(self.resolve(binding, Source::Discrete, scene.book))
                }
            }
            // Only a new press starts a sequence.
            KeyRoute::Prefix if repeat => Outcome::Held,
            KeyRoute::Prefix => {
                let sequence = KeySequence::single(chord);
                self.pending = Some(Pending {
                    sequence,
                    since: scene.at,
                });
                Outcome::Pending(sequence)
            }
            KeyRoute::AccessKey => Outcome::AccessKey,
            KeyRoute::Unbound => Outcome::Unbound,
        }
    }

    /// The next chord of a waiting sequence: it completes the sequence,
    /// extends it or ends it.
    fn continue_sequence(
        &mut self,
        scene: Scene,
        sequence: KeySequence,
        chord: Chord,
        repeat: bool,
    ) -> Outcome {
        // A key held since the prefix repeats; only a new press continues.
        if repeat {
            return Outcome::Held;
        }
        self.pending = None;
        // Escape cancels, and a full sequence takes no more chords.
        let next = sequence
            .then(chord)
            .filter(|_| !sequence::is_escape(&chord));
        self.spent = Some(chord);
        if let Some(binding) = next.and_then(|next| self.keymap.sequence(&next).copied()) {
            return Outcome::once(self.resolve(binding, Source::Discrete, scene.book));
        }
        match next.filter(|next| self.keymap.is_prefix(next.chords())) {
            Some(sequence) => {
                self.pending = Some(Pending {
                    sequence,
                    since: scene.at,
                });
                Outcome::Pending(sequence)
            }
            None => Outcome::Cancelled,
        }
    }

    /// The chords of the key sequence that waits for its next chord.
    pub fn pending(&self) -> Option<KeySequence> {
        self.pending.map(|pending| pending.sequence)
    }

    /// What can follow the waiting sequence, in display order. Empty when
    /// none waits.
    pub fn continuations(&self) -> Vec<Continuation> {
        self.pending.map_or_else(Vec::new, |pending| {
            self.keymap.continuations(pending.sequence.chords())
        })
    }

    /// Ends the waiting sequence, as when its overlay is dismissed. Returns
    /// whether one was waiting.
    pub fn cancel_sequence(&mut self) -> bool {
        self.pending.take().is_some()
    }

    /// Ends the waiting sequence if it has waited out [`sequence::TIMEOUT`]
    /// by `at`. Returns whether it ended.
    pub fn expire(&mut self, at: Duration) -> bool {
        let expired = self
            .pending
            .is_some_and(|pending| at.saturating_sub(pending.since) >= sequence::TIMEOUT);
        if expired {
            self.pending = None;
        }
        expired
    }

    /// A button went down over the page. It ends a waiting key sequence.
    pub fn press(
        &mut self,
        scene: Scene,
        button: Button,
        at: Point,
        modifiers: Modifiers,
        click_count: usize,
    ) -> Outcome {
        self.pending = None;
        self.cancel_touch();
        let stalled = self.stalled.take();
        if scene.context.in_text() {
            if stalled.is_some() {
                self.mouse.cancel();
            }
            self.abandon_drag(DragCancel::Context);
            self.mouse_gesture = None;
            self.gesture_key = DragKey::NONE;
            return Outcome::Captured;
        }
        // Another button ends the drag (or paused drag) it joins, and is spent with it.
        if self.drag.is_some() || stalled.is_some_and(|buttons| !buttons.contains(button)) {
            self.abandon_drag(DragCancel::Button);
            self.mouse.press(button, at, modifiers, click_count);
            self.cancel_click();
            return Outcome::Cancelled;
        }
        if stalled.is_some() {
            self.mouse.cancel();
        }
        let drawn = self.mouse_gesture.take();
        let armed = std::mem::replace(&mut self.gesture_key, DragKey::NONE);
        let was_armed = self.mouse.armed();
        let double = self.mouse.press(button, at, modifiers, click_count);
        self.pressed_at = at;
        let current_key = DragKey::of(modifiers, self.mouse.held());
        let resolved = self.drags.resolve(current_key);
        // A gesture with no stroke yet gives way to a chord of buttons that
        // starts a drag action, which then measures its distance from here.
        let chord = scene.context == Context::Viewer
            && drawn.as_ref().is_some_and(GestureBuilder::is_empty)
            && resolved.is_some_and(|action| action.starts_drag());
        if scene.context == Context::Viewer && resolved == Some(DragActionId::Gesture) {
            self.mouse_gesture = Some(GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, at));
            self.gesture_key = current_key;
        } else if let Some(mut drawn) =
            drawn.filter(|drawn| !chord && (!was_armed || !drawn.is_empty()))
        {
            self.mouse.cancel();
            if drawn.is_empty() {
                return Outcome::Unbound;
            }
            // Another press ends a drawn gesture. The left button can submit
            // a click stroke while the viewer still owns the gesture and the
            // left button did not arm the gesture itself.
            if scene.context == Context::Viewer
                && button == Button::Left
                && !armed.buttons.contains(button)
            {
                drawn.click();
                return self.finish_gesture(scene, drawn);
            }
            return Outcome::Cancelled;
        }
        if chord
            && !was_armed
            && let Some(action) = resolved
        {
            // The right button had already moved on, so as in NeeView the
            // press moves to the chord's drag state at once: the action
            // starts here, with no second distance to cross, and no click or
            // double click fires. An in-place chord keeps its click.
            self.mouse.start_drag(at);
            self.begin_drag(action, self.mouse.held(), at, at, Point::default());
            return Outcome::Unbound;
        }
        let outcome = double.map_or(Outcome::Unbound, |trigger| {
            self.mouse_binding(scene, trigger, Source::Discrete)
        });
        if outcome.consumed() {
            self.cancel_click();
        }
        outcome
    }

    /// A button came up over the page, wherever the pointer last moved to.
    /// A drag then ends at its last point; [`Self::release_at`] says where
    /// the release was.
    pub fn release(&mut self, scene: Scene, button: Button, modifiers: Modifiers) -> Outcome {
        self.release_at(scene, button, modifiers, None)
    }

    /// A button came up over the page, with the pointer at `at` if the
    /// window system said, which a drag ends at.
    pub fn release_at(
        &mut self,
        scene: Scene,
        button: Button,
        modifiers: Modifiers,
        at: Option<Point>,
    ) -> Outcome {
        if scene.context.in_text() {
            if self.stalled.take().is_some() {
                self.mouse.cancel();
            }
            self.finish_drag(scene.context, button, at);
            self.mouse.release_elsewhere(button);
            self.mouse_gesture = None;
            self.gesture_key = DragKey::NONE;
            return Outcome::Captured;
        }
        if self.finish_drag(scene.context, button, at) || self.finish_stalled(button) {
            self.mouse.release_elsewhere(button);
            return Outcome::Unbound;
        }
        if scene.context != Context::Viewer && self.stalled.take().is_some() {
            self.mouse.cancel();
        }
        if let Some(drawn) = self.released_gesture(scene.context, button) {
            self.mouse.release_elsewhere(button);
            return self.finish_gesture(scene, drawn);
        }
        match self.mouse.release(button, modifiers) {
            Some(trigger) => self.mouse_binding(scene, trigger, Source::Discrete),
            None => Outcome::Unbound,
        }
    }

    /// Starts tracking a contact claimed by the viewer, in logical pixels.
    pub fn touch_started(&mut self, at: Point) {
        self.touch = Some(TouchStroke {
            origin: at,
            hold_position: Some(at),
            gesture: None,
        });
    }

    /// Advances a claimed contact. The platform's tap slop is independent of
    /// NeeView's directional gesture entry distance and stroke distance.
    pub fn touch_moved(&mut self, at: Point, tap_slop: f64) {
        let Some(touch) = self.touch.as_mut() else {
            return;
        };
        if let Some(drawn) = &mut touch.gesture {
            drawn.moved(at);
            return;
        }
        let dx = at.x - touch.origin.x;
        let dy = at.y - touch.origin.y;
        touch.hold_position = touch
            .hold_position
            .and((dx.hypot(dy) <= tap_slop).then_some(at));
        if dx.abs() > TOUCH_DRAG_DISTANCE || dy.abs() > TOUCH_DRAG_DISTANCE {
            // As in NeeView, this move switches modes. The next move is the
            // builder's first sample, measured from touchdown.
            touch.gesture = Some(GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, touch.origin));
            touch.hold_position = None;
        }
    }

    /// The last finger position while it is still eligible for a hold.
    #[must_use]
    pub fn touch_hold_position(&self) -> Option<Point> {
        self.touch.as_ref()?.hold_position
    }

    /// Lifts a captured contact. Only a tap needs a page hitbox at release.
    pub fn touch_finished(
        &mut self,
        scene: Scene,
        modifiers: Modifiers,
        at: Point,
        area: Option<TapArea>,
    ) -> Outcome {
        let Some(touch) = self.touch.take() else {
            return Outcome::Unbound;
        };
        if scene.context != Context::Viewer {
            return Outcome::Unbound;
        }
        if let Some(drawn) = touch.gesture {
            return self.finish_gesture(scene, drawn);
        }
        match area {
            Some(area) if touch.hold_position.is_some() => {
                self.touch_tap(scene, modifiers, Some(touch.origin), at, area)
            }
            _ => Outcome::Unbound,
        }
    }

    /// Forgets a touch without submitting a tap or a gesture.
    pub fn cancel_touch(&mut self) {
        self.touch = None;
    }

    /// A finger that landed at `from`, if the platform said where, was lifted at
    /// `at`, inside the page `area`. A lift more than [`TOUCH_DRAG_DISTANCE`] from
    /// where it landed, on either axis, was a drag that never reported a move. A tap is not the mouse's click and shares none of
    /// its state: it never presses, releases or double-clicks a button, so a
    /// mouse button held while a finger taps still clicks when it comes up.
    ///
    /// A plain tap in the normal viewer runs what the zone [`Self::tap_grid`]
    /// puts `at` in is bound to, and when nothing is bound to the centre zone,
    /// what the quarter under it is bound to, as NeeView does. It ends a
    /// waiting key sequence. A tap while a mouse button is held, with a
    /// modifier down, off the page or in loupe mode runs nothing, and a text
    /// field takes it.
    pub fn touch_tap(
        &mut self,
        scene: Scene,
        modifiers: Modifiers,
        from: Option<Point>,
        at: Point,
        area: TapArea,
    ) -> Outcome {
        self.pending = None;
        if scene.context.in_text() {
            return Outcome::Captured;
        }
        if scene.context != Context::Viewer
            || modifiers != Modifiers::default()
            || !self.mouse.held().is_empty()
            || from.is_some_and(|from| {
                (at.x - from.x).abs() > TOUCH_DRAG_DISTANCE
                    || (at.y - from.y).abs() > TOUCH_DRAG_DISTANCE
            })
        {
            return Outcome::Unbound;
        }
        self.tap_at(scene, at, area)
    }

    /// The tap in the page `area` at `at`.
    fn tap_at(&mut self, scene: Scene, at: Point, area: TapArea) -> Outcome {
        let Some((x, y)) = area.fraction(at) else {
            return Outcome::Unbound;
        };
        let grid = self.tap_grid.for_order(scene.book);
        let mut zone = grid.at(x, y);
        // The centre is tried first, and gives way when nothing is bound.
        if zone == TapZone::Center && self.keymap.tap(zone).is_none() {
            zone = grid.quadrant_at(x, y);
        }
        self.tap(scene, zone)
    }

    /// A button came up away from the page. A captured gesture can still
    /// finish here, but an ordinary click cannot.
    pub fn release_elsewhere(&mut self, scene: Scene, button: Button) -> Outcome {
        self.release_elsewhere_at(scene, button, None)
    }

    /// [`Self::release_elsewhere`] with the pointer at `at`, which a drag ends
    /// at.
    pub fn release_elsewhere_at(
        &mut self,
        scene: Scene,
        button: Button,
        at: Option<Point>,
    ) -> Outcome {
        if scene.context != Context::Viewer {
            if self.stalled.take().is_some() {
                self.mouse.cancel();
            }
        } else {
            self.finish_stalled(button);
        }
        self.finish_drag(scene.context, button, at);
        self.mouse.release_elsewhere(button);
        self.released_gesture(scene.context, button)
            .map_or(Outcome::Unbound, |drawn| self.finish_gesture(scene, drawn))
    }

    fn released_gesture(&mut self, context: Context, button: Button) -> Option<GestureBuilder> {
        if context != Context::Viewer {
            self.mouse_gesture = None;
            self.gesture_key = DragKey::NONE;
        }
        if !self.gesture_key.buttons.contains(button) {
            return None;
        }
        self.gesture_key = DragKey::NONE;
        self.mouse_gesture.take().filter(|drawn| !drawn.is_empty())
    }

    fn finish_gesture(&mut self, scene: Scene, drawn: GestureBuilder) -> Outcome {
        match drawn.gesture().map(|gesture| self.gesture(scene, gesture)) {
            Some(outcome) if outcome.consumed() => outcome,
            _ => Outcome::Cancelled,
        }
    }

    /// The pointer moved with `pressed` down, if any, and `modifiers` held.
    /// Past the drag distance in the normal viewer, the buttons and modifiers
    /// held start the drag action [`Self::drag_keymap`] binds to them, which
    /// spends the click. Its steps wait for [`Self::take_drag_events`]. A move
    /// without a pressed button ends a drag whose release was missed and
    /// clears stale pointer state, leaving keys alone.
    pub fn pointer_moved(
        &mut self,
        context: Context,
        at: Point,
        modifiers: Modifiers,
        pressed: Option<Button>,
    ) {
        if pressed.is_none() {
            self.stalled = None;
            self.abandon_drag(DragCancel::Lost);
            self.mouse.reset();
            self.mouse_gesture = None;
            self.gesture_key = DragKey::NONE;
            return;
        }
        let armed = self.gesture_key;
        let held = self.mouse.held();
        if let Some(drawn) = self.mouse_gesture.as_mut() {
            if context != Context::Viewer
                || held != armed.buttons
                || !pressed.is_some_and(|button| armed.buttons.contains(button))
            {
                self.cancel_click();
            } else if modifiers == armed.modifiers || !drawn.is_empty() {
                drawn.moved(at);
            } else {
                self.mouse_gesture = None;
                self.gesture_key = DragKey::NONE;
            }
        }
        if let Some(active) = self.drag {
            if context != Context::Viewer {
                self.abandon_drag(DragCancel::Context);
            } else if self.mouse.held() != active.buttons {
                self.abandon_drag(DragCancel::Button);
            } else {
                let moved = self.mouse.moved(at);
                // As in NeeView, the key is resolved again whenever the
                // modifiers change: another action takes the drag over from
                // here, and if none is bound the drag waits for modifiers that
                // match one, with its click spent.
                let wanted = self.drag_action(DragKey::of(modifiers, active.buttons));
                if wanted == Some(active.action) {
                    if let Some(delta) = moved {
                        self.drag_step(DragPhase::Update, delta, at);
                    }
                    return;
                }
                self.abandon_drag(DragCancel::Modifiers);
                if let Some(action) = wanted {
                    self.begin_drag(action, active.buttons, at, at, Point::default());
                } else {
                    self.stalled = Some(active.buttons);
                }
                return;
            }
            self.mouse.cancel();
            return;
        }
        if let Some(buttons) = self.stalled {
            if context != Context::Viewer || !self.mouse.dragging() || self.mouse.held() != buttons
            {
                self.stalled = None;
                self.mouse.cancel();
                return;
            }
            self.mouse.moved(at);
            if let Some(action) = self.drag_action(DragKey::of(modifiers, buttons)) {
                self.begin_drag(action, buttons, at, at, Point::default());
            }
            return;
        }
        let Some(delta) = self.mouse.moved(at) else {
            return;
        };
        let held = self.mouse.held();
        let current_key = DragKey::of(modifiers, held);
        let resolved = (context == Context::Viewer
            && self.mouse_gesture.is_none()
            && pressed.is_some_and(|button| held.contains(button)))
        .then(|| self.drags.resolve(current_key))
        .flatten();
        if resolved == Some(DragActionId::Gesture) {
            // The buttons and modifiers became the gesture's only now, such as
            // by letting go of a modifier after pressing: the stroke is drawn
            // from the press, and the click is spent.
            let mut drawn = GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, self.pressed_at);
            drawn.moved(at);
            self.mouse_gesture = Some(drawn);
            self.gesture_key = current_key;
            self.mouse.cancel();
            return;
        }
        let Some(action) = resolved.filter(|action| action.starts_drag()) else {
            self.mouse.cancel();
            return;
        };
        let origin = self.pressed_at;
        self.begin_drag(action, held, origin, at, delta);
    }

    /// The drag action `key` starts, if the reader runs it.
    fn drag_action(&self, key: DragKey) -> Option<DragActionId> {
        self.drags
            .resolve(key)
            .filter(|action| action.starts_drag())
    }

    /// Starts `action` as the drag of `buttons`, which began at `origin`, with
    /// the pointer now at `at` having moved `delta`.
    fn begin_drag(
        &mut self,
        action: DragActionId,
        buttons: crate::Buttons,
        origin: Point,
        at: Point,
        delta: Point,
    ) {
        self.stalled = None;
        self.drag = Some(ActiveDrag {
            action,
            buttons,
            origin,
            last: origin,
        });
        self.drag_step(DragPhase::Start, delta, at);
    }

    /// The drag in progress, if the pointer has crossed the drag distance.
    pub const fn active_drag(&self) -> Option<ActiveDrag> {
        self.drag
    }

    /// Whether a drag is active or paused for modifiers that match no action.
    #[must_use]
    pub const fn drag_in_progress(&self) -> bool {
        self.drag.is_some() || self.stalled.is_some()
    }

    /// The steps the drag has taken since the last call, oldest first.
    pub fn take_drag_events(&mut self) -> Vec<DragEvent> {
        std::mem::take(&mut self.drag_events)
    }

    /// Records a step of the drag in progress and moves its last point.
    fn drag_step(&mut self, phase: DragPhase, delta: Point, at: Point) {
        let Some(active) = self.drag.as_mut() else {
            return;
        };
        active.last = at;
        self.drag_events.push(DragEvent {
            action: active.action,
            phase,
            origin: active.origin,
            at,
            delta,
        });
    }

    /// Ends a paused drag when one of its buttons comes up, clearing both the
    /// pause and the recognizer's dragging state together. An untracked release
    /// leaves the pause intact.
    fn finish_stalled(&mut self, button: Button) -> bool {
        if !self.stalled.is_some_and(|buttons| buttons.contains(button)) {
            return false;
        }
        self.stalled = None;
        self.mouse.cancel();
        true
    }

    /// Ends the drag that `button`'s release finishes. A release in a context
    /// that took the pointer abandons it instead. Returns whether the release
    /// belonged to the drag, and so is spent.
    fn finish_drag(&mut self, context: Context, button: Button, at: Option<Point>) -> bool {
        let Some(active) = self.drag.filter(|active| active.buttons.contains(button)) else {
            return false;
        };
        if context == Context::Viewer {
            self.drag = None;
            let at = at.unwrap_or(active.last);
            self.drag_events.push(DragEvent {
                action: active.action,
                phase: DragPhase::End,
                origin: active.origin,
                at,
                delta: Point {
                    x: at.x - active.last.x,
                    y: at.y - active.last.y,
                },
            });
        } else {
            self.abandon_drag(DragCancel::Context);
        }
        true
    }

    /// Ends the drag in progress without finishing it. Returns whether there
    /// was one.
    fn abandon_drag(&mut self, reason: DragCancel) -> bool {
        let Some(active) = self.drag.take() else {
            return false;
        };
        self.drag_events.push(DragEvent {
            action: active.action,
            phase: DragPhase::Cancel(reason),
            origin: active.origin,
            at: active.last,
            delta: Point::default(),
        });
        true
    }

    /// The window lost focus: no button is down, and no key sequence waits.
    pub fn reset(&mut self) {
        self.abandon_drag(DragCancel::Deactivated);
        self.mouse.reset();
        self.cancel_touch();
        self.mouse_gesture = None;
        self.gesture_key = DragKey::NONE;
        self.pending = None;
        self.spent = None;
        self.spent_escape = false;
        self.stalled = None;
    }

    /// Spends the current pointer gesture without forgetting held buttons,
    /// such as when a long-press timer activates hold-to-zoom loupe mode.
    pub fn cancel_click(&mut self) {
        self.stalled = None;
        self.abandon_drag(DragCancel::Command);
        self.mouse.cancel();
        self.cancel_touch();
        self.mouse_gesture = None;
        self.gesture_key = DragKey::NONE;
    }

    /// Abandons the gesture or drag in progress when input is no longer
    /// going to the normal viewer, such as when a text overlay or loupe mode
    /// takes over: the button's later release then runs nothing, even if the
    /// viewer has input again by then. Returns whether one was abandoned.
    pub fn end_gesture_outside_viewer(&mut self, context: Context) -> bool {
        if context != Context::Viewer && self.stalled.take().is_some() {
            self.mouse.cancel();
        }
        let dragging = context != Context::Viewer && self.drag.is_some();
        if dragging {
            self.abandon_drag(DragCancel::Context);
            self.mouse.cancel();
        }
        let abandon = context != Context::Viewer && self.mouse_gesture.is_some();
        if abandon {
            self.cancel_click();
        }
        let touching = context != Context::Viewer && self.touch.take().is_some();
        abandon || dragging || touching
    }

    /// The platform has taken the pointer, as when it starts to move the
    /// window, and may never report the buttons coming up. Every button, the
    /// drag, a pause and a gesture are forgotten at once, so the next press
    /// is a fresh click. Keys and a waiting key sequence are left alone.
    pub fn release_pointer(&mut self) {
        self.abandon_drag(DragCancel::Replaced);
        self.stalled = None;
        self.mouse.reset();
        self.cancel_touch();
        self.mouse_gesture = None;
        self.gesture_key = DragKey::NONE;
    }

    /// Stops a drag when the reader replaces the frame it was moving.
    pub fn cancel_drag(&mut self) {
        self.stalled = None;
        self.abandon_drag(DragCancel::Replaced);
        self.mouse.cancel_drag();
    }

    /// The buttons that are down, for the reader's own chords.
    pub const fn held(&self) -> crate::Buttons {
        self.mouse.held()
    }

    /// A mouse gesture has passed the click distance and takes the next
    /// press even if the pointer is currently over reader chrome.
    #[must_use]
    pub fn captures_mouse_press(&self) -> bool {
        self.mouse_gesture.is_some() && !self.mouse.armed()
    }

    /// Ends the drag in progress, or one paused for modifiers that match no
    /// action, for `reason` and spends its click, leaving held buttons alone.
    /// Returns whether there was one.
    pub fn end_drag(&mut self, reason: DragCancel) -> bool {
        let paused = self.stalled.take().is_some();
        let ended = self.abandon_drag(reason);
        if ended || paused {
            self.mouse.cancel();
        }
        ended || paused
    }

    /// A wheel turned. `units` is the rotation in 120-unit notches' worth:
    /// positive for WheelUp on the vertical wheel and for a tilt to the right
    /// on the horizontal wheel, as Windows reports them. It ends a waiting
    /// key sequence.
    pub fn wheel(
        &mut self,
        scene: Scene,
        modifiers: Modifiers,
        horizontal: bool,
        units: f64,
    ) -> Outcome {
        self.pending = None;
        if scene.context.in_text() {
            self.mouse_gesture = None;
            return Outcome::Captured;
        }
        if units == 0.0 || units.is_nan() {
            return Outcome::Unbound;
        }
        // In `viewer.loupe` with wheel scaling enabled, vertical wheel notches
        // scale the loupe directly and preempt normal wheel page/scroll/chord
        // bindings (including held-button wheel chords during hold-to-zoom).
        if !horizontal
            && matches!(
                scene.context,
                Context::ViewerLoupe {
                    wheel_scaling: true
                }
            )
        {
            let command = if units > 0.0 {
                CommandId::LoupeScaleUp
            } else {
                CommandId::LoupeScaleDown
            };
            let invocation = command
                .spec()
                .invocation(None)
                .expect("loupe scale commands take no argument");
            let notches = self.vertical.count(units, scene.at, false);
            self.cancel_click();
            return Outcome::Run {
                invocation,
                times: notches.unsigned_abs().min(MAX_NOTCHES),
            };
        }
        let direction = match (horizontal, units > 0.0) {
            (false, true) => Wheel::Up,
            (false, false) => Wheel::Down,
            (true, true) => Wheel::Right,
            (true, false) => Wheel::Left,
        };
        let trigger = MouseTrigger {
            modifiers,
            held: self.mouse.held(),
            action: MouseAction::Wheel(direction),
        };
        let source = wheel_source(direction);
        let Outcome::Run { invocation, .. } = self.mouse_binding(scene, trigger, source) else {
            return Outcome::Unbound;
        };
        let (counter, limit) = if horizontal {
            (
                &mut self.horizontal,
                self.settings.horizontal_wheel_limited_once,
            )
        } else {
            (&mut self.vertical, false)
        };
        let notches = counter.count(units, scene.at, limit);
        // A wheel that ran a command took the gesture from the buttons held.
        self.cancel_click();
        Outcome::Run {
            invocation,
            times: notches.unsigned_abs().min(MAX_NOTCHES),
        }
    }

    fn active_gesture(&self) -> Option<(&GestureBuilder, bool)> {
        if let Some(mouse) = &self.mouse_gesture {
            return Some((mouse, !self.gesture_key.buttons.contains(Button::Left)));
        }
        Some((self.touch.as_ref()?.gesture.as_ref()?, false))
    }

    /// What the gesture in progress would do, if one is: the strokes
    /// drawn, the command that ending now runs, and the strokes that can
    /// follow, with the reading order applied as it is when the gesture ends.
    /// Nothing changes, so replaying the same events gives the same states.
    #[must_use]
    pub fn gesture_hud(&self, scene: Scene) -> Option<GestureHudState> {
        if scene.context != Context::Viewer {
            return None;
        }
        let (drawn, allow_click) = self.active_gesture()?;
        let strokes = drawn.strokes().to_vec();
        let command = |binding: Binding| self.resolve(binding, Source::Discrete, scene.book).id();
        let exact = Gesture::new(&strokes)
            .ok()
            .and_then(|gesture| self.keymap.gesture(&gesture).copied())
            .map(command);
        let next = if strokes.len() < crate::gesture::MAX_STROKES {
            self.keymap
                .gesture_steps_filtered(&strokes, allow_click)
                .into_iter()
                .map(|step| GestureNext {
                    stroke: step.stroke,
                    command: step.binding.map(command),
                    longer: step.longer,
                })
                .collect()
        } else {
            Vec::new()
        };
        Some(GestureHudState {
            strokes,
            exact,
            next,
        })
    }

    /// A recognised directional gesture. Gestures are discrete, so reversal always
    /// applies; a text field takes them as it takes the mouse.
    pub fn gesture(&mut self, scene: Scene, gesture: Gesture) -> Outcome {
        let binding = self.keymap.gesture(&gesture).copied();
        self.discrete(scene, binding)
    }

    /// A touch recognised in `zone`, which works as a gesture does.
    pub fn tap(&mut self, scene: Scene, zone: TapZone) -> Outcome {
        let binding = self.keymap.tap(zone).copied();
        self.discrete(scene, binding)
    }

    fn discrete(&mut self, scene: Scene, binding: Option<Binding>) -> Outcome {
        self.pending = None;
        if scene.context.in_text() {
            return Outcome::Captured;
        }
        binding.map_or(Outcome::Unbound, |binding| {
            Outcome::once(self.resolve(binding, Source::Discrete, scene.book))
        })
    }

    fn mouse_binding(&self, scene: Scene, trigger: MouseTrigger, source: Source) -> Outcome {
        self.keymap
            .lookup(&Trigger::Mouse(trigger))
            .map_or(Outcome::Unbound, |binding| {
                Outcome::once(self.resolve(*binding, source, scene.book))
            })
    }

    fn resolve(&self, binding: Binding, source: Source, book: ReadOrder) -> Invocation {
        self.settings.resolve(binding.invocation, source, book)
    }

    /// Where `chord` goes in `context` when no sequence waits: the rules
    /// [`Self::key`] follows and [`Self::explain`] reports.
    fn route_key(&self, context: Context, chord: Chord) -> KeyRoute {
        let binding = self.keymap.lookup(&Trigger::Key(chord)).copied();
        match context {
            // Escape, Enter, Space, the arrows and Backspace belong to the
            // engine's candidate window while it composes.
            Context::Composing => KeyRoute::Captured(Scope::Composition),
            Context::TextInput => match binding {
                // Only application commands, on a chord that is not typing or
                // moving the caret, reach past a text field.
                Some(binding) if reaches_past_text(&binding, &chord) => KeyRoute::Binding(binding),
                _ => KeyRoute::Captured(Scope::TextInput),
            },
            Context::Viewer | Context::ViewerLoupe { .. } => match binding {
                Some(binding) => KeyRoute::Binding(binding),
                None if self.keymap.is_prefix(&[chord]) => KeyRoute::Prefix,
                None if !self.settings.access_key_enabled && is_access_key(&chord) => {
                    KeyRoute::AccessKey
                }
                None => KeyRoute::Unbound,
            },
        }
    }

    /// What `input` would do in `scene`, with no sequence waiting, and why.
    /// Nothing changes: no sequence starts, no click is armed and no wheel
    /// counts.
    pub fn explain(&self, scene: Scene, input: Input) -> Explanation {
        match input {
            Input::Trigger(Trigger::Key(chord)) => self.explain_key(scene, chord),
            Input::Trigger(Trigger::Mouse(trigger)) => {
                let source = match trigger.action {
                    MouseAction::Wheel(wheel) => wheel_source(wheel),
                    MouseAction::Click(_) | MouseAction::DoubleClick(_) => Source::Discrete,
                };
                let binding = self.keymap.lookup(&Trigger::Mouse(trigger)).copied();
                self.explain_pointer(scene, input, binding, source)
            }
            Input::Gesture(gesture) => {
                let binding = self.keymap.gesture(&gesture).copied();
                self.explain_pointer(scene, input, binding, Source::Discrete)
            }
            Input::Tap(zone) => {
                let binding = self.keymap.tap(zone).copied();
                self.explain_pointer(scene, input, binding, Source::Discrete)
            }
            Input::Sequence(sequence) => self.explain_sequence(scene, sequence),
        }
    }

    fn explain_key(&self, scene: Scene, chord: Chord) -> Explanation {
        let input = Input::Trigger(Trigger::Key(chord));
        let binding = self.keymap.lookup(&Trigger::Key(chord)).copied();
        let mut shadowed = Vec::new();
        let verdict = match self.route_key(scene.context, chord) {
            KeyRoute::Captured(scope) => {
                shadowed.extend(binding.map(|binding| Shadowed {
                    bound: self.bound(input, binding.slot),
                    by: ShadowedBy::Scope(scope),
                }));
                Verdict::Captured(scope)
            }
            KeyRoute::Binding(binding) => self.runs(input, binding, Source::Discrete, scene),
            KeyRoute::Prefix => Verdict::Waits(self.keymap.continuations(&[chord])),
            KeyRoute::AccessKey => Verdict::AccessKey,
            KeyRoute::Unbound => Verdict::Unbound,
        };
        if let Some(binding) = binding {
            shadowed.extend(self.losers(input, Trigger::Key(chord), binding.slot));
        }
        let viewer = binding.is_some() || self.keymap.is_prefix(&[chord]);
        let text = matches!(
            self.route_key(Context::TextInput, chord),
            KeyRoute::Captured(_)
        );
        self.explanation(scene, input, verdict, 1, shadowed, |scope| match scope {
            Scope::Composition => true,
            Scope::TextInput => text,
            Scope::Viewer => viewer,
        })
    }

    /// A click, wheel turn, gesture or tap: a text field takes it, and the
    /// viewer runs its binding.
    fn explain_pointer(
        &self,
        scene: Scene,
        input: Input,
        binding: Option<Binding>,
        source: Source,
    ) -> Explanation {
        let mut shadowed = Vec::new();
        let loupe_wheel = match (scene.context, input) {
            (
                Context::ViewerLoupe {
                    wheel_scaling: true,
                },
                Input::Trigger(Trigger::Mouse(MouseTrigger {
                    action: MouseAction::Wheel(Wheel::Up),
                    ..
                })),
            ) => Some(CommandId::LoupeScaleUp),
            (
                Context::ViewerLoupe {
                    wheel_scaling: true,
                },
                Input::Trigger(Trigger::Mouse(MouseTrigger {
                    action: MouseAction::Wheel(Wheel::Down),
                    ..
                })),
            ) => Some(CommandId::LoupeScaleDown),
            _ => None,
        };
        let verdict = if let Some(command) = loupe_wheel {
            let invocation = command
                .spec()
                .invocation(None)
                .expect("loupe scale commands take no argument");
            if let Some(binding) = binding {
                shadowed.push(Shadowed {
                    bound: self.bound(input, binding.slot),
                    by: ShadowedBy::Scope(Scope::Viewer),
                });
            }
            Verdict::Runs {
                invocation,
                bound: Bound {
                    input,
                    slot: Slot {
                        command,
                        variant: 0,
                    },
                    origin: crate::inspect::Origin::Leafturn,
                },
            }
        } else {
            match (scene.context, binding) {
                (Context::Composing, _) => Verdict::Captured(Scope::Composition),
                (Context::TextInput, _) => Verdict::Captured(Scope::TextInput),
                (Context::Viewer | Context::ViewerLoupe { .. }, Some(binding)) => {
                    self.runs(input, binding, source, scene)
                }
                (Context::Viewer | Context::ViewerLoupe { .. }, None) => Verdict::Unbound,
            }
        };
        if let (Verdict::Captured(scope), Some(binding)) = (&verdict, binding) {
            shadowed.push(Shadowed {
                bound: self.bound(input, binding.slot),
                by: ShadowedBy::Scope(*scope),
            });
        }
        if loupe_wheel.is_none()
            && let Some(binding) = binding
        {
            match input {
                Input::Trigger(trigger) => {
                    shadowed.extend(self.losers(input, trigger, binding.slot));
                }
                Input::Gesture(gesture) => {
                    shadowed.extend(self.gesture_losers(input, gesture, binding.slot));
                }
                Input::Tap(zone) => {
                    shadowed.extend(self.tap_losers(input, zone, binding.slot));
                }
                Input::Sequence(_) => {}
            }
        }
        self.explanation(scene, input, verdict, 1, shadowed, |scope| {
            scope != Scope::Viewer || binding.is_some()
        })
    }

    /// The chords one by one, as the router would take them with nothing
    /// waiting.
    fn explain_sequence(&self, scene: Scene, sequence: KeySequence) -> Explanation {
        let input = Input::Sequence(sequence);
        let chords = sequence.chords();
        let first = sequence.first();
        let exact = self.keymap.sequence(&sequence).copied();
        let mut shadowed = Vec::new();
        let mut used = 1;
        let verdict = match self.route_key(scene.context, first) {
            KeyRoute::Captured(scope) => {
                shadowed.extend(exact.map(|binding| Shadowed {
                    bound: self.bound(input, binding.slot),
                    by: ShadowedBy::Scope(scope),
                }));
                Verdict::Captured(scope)
            }
            KeyRoute::Binding(runner) => {
                // The first chord runs on its own, and the sequence never
                // starts.
                shadowed.extend(exact.map(|binding| Shadowed {
                    bound: self.bound(input, binding.slot),
                    by: ShadowedBy::FirstChord(runner.slot),
                }));
                self.runs(
                    Input::Trigger(Trigger::Key(first)),
                    runner,
                    Source::Discrete,
                    scene,
                )
            }
            KeyRoute::AccessKey => Verdict::AccessKey,
            KeyRoute::Unbound => Verdict::Unbound,
            KeyRoute::Prefix => {
                let mut verdict = Verdict::Waits(self.keymap.continuations(&chords[..1]));
                for end in 2..=chords.len() {
                    used = end;
                    let prefix = KeySequence::new(&chords[..end]).expect("a shorter sequence");
                    if sequence::is_escape(&chords[end - 1]) {
                        verdict = Verdict::Cancelled;
                        break;
                    }
                    if let Some(binding) = self.keymap.sequence(&prefix).copied() {
                        verdict =
                            self.runs(Input::Sequence(prefix), binding, Source::Discrete, scene);
                        break;
                    }
                    if !self.keymap.is_prefix(prefix.chords()) {
                        verdict = Verdict::Cancelled;
                        break;
                    }
                    verdict = Verdict::Waits(self.keymap.continuations(prefix.chords()));
                }
                verdict
            }
        };
        let viewer = exact.is_some()
            || self.keymap.is_prefix(&chords[..1])
            || self.keymap.lookup(&Trigger::Key(first)).is_some();
        let text = matches!(
            self.route_key(Context::TextInput, first),
            KeyRoute::Captured(_)
        );
        self.explanation(scene, input, verdict, used, shadowed, |scope| match scope {
            Scope::Composition => true,
            Scope::TextInput => text,
            Scope::Viewer => viewer,
        })
    }

    fn runs(&self, input: Input, binding: Binding, source: Source, scene: Scene) -> Verdict {
        Verdict::Runs {
            invocation: self.resolve(binding, source, scene.book),
            bound: self.bound(input, binding.slot),
        }
    }

    fn bound(&self, input: Input, slot: Slot) -> Bound {
        Bound {
            input,
            slot,
            origin: self.keymap.origin(slot, input),
        }
    }

    /// The other slots that list `trigger`, which lose it to `runner`.
    fn losers(&self, input: Input, trigger: Trigger, runner: Slot) -> Vec<Shadowed> {
        self.keymap
            .holders(trigger)
            .filter(|slot| *slot != runner)
            .map(|slot| Shadowed {
                bound: self.bound(input, slot),
                by: ShadowedBy::Binding(runner),
            })
            .collect()
    }

    fn gesture_losers(&self, input: Input, gesture: Gesture, runner: Slot) -> Vec<Shadowed> {
        self.keymap
            .gesture_holders(gesture)
            .filter(|slot| *slot != runner)
            .map(|slot| Shadowed {
                bound: self.bound(input, slot),
                by: ShadowedBy::Binding(runner),
            })
            .collect()
    }

    fn tap_losers(&self, input: Input, zone: TapZone, runner: Slot) -> Vec<Shadowed> {
        self.keymap
            .tap_holders(zone)
            .filter(|slot| *slot != runner)
            .map(|slot| Shadowed {
                bound: self.bound(input, slot),
                by: ShadowedBy::Binding(runner),
            })
            .collect()
    }

    fn explanation(
        &self,
        scene: Scene,
        input: Input,
        verdict: Verdict,
        used: usize,
        shadowed: Vec<Shadowed>,
        answers: impl Fn(Scope) -> bool,
    ) -> Explanation {
        let deciding = match verdict {
            Verdict::Captured(scope) => Some(scope),
            Verdict::Runs { .. } | Verdict::Waits(_) | Verdict::Cancelled | Verdict::AccessKey => {
                Some(Scope::Viewer)
            }
            Verdict::Unbound => None,
        };
        Explanation {
            input,
            context: scene.context,
            verdict,
            used,
            scopes: reports(scene.context, deciding, answers),
            shadowed,
        }
    }
}

/// Which wheel a turn came from, as far as reversal is concerned.
const fn wheel_source(wheel: Wheel) -> Source {
    if wheel.is_horizontal() {
        Source::HorizontalWheel
    } else {
        Source::Wheel
    }
}

/// Whether a text field lets `binding` run on `chord`: an application
/// command, on a chord that neither types nor moves the caret.
fn reaches_past_text(binding: &Binding, chord: &Chord) -> bool {
    binding.invocation.id().spec().availability == lt_command::Availability::Always
        && !chord.leaves_to_text()
}

/// Plain Alt with a key, which the interface would take for an access key.
/// Alt+F4 always belongs to the window system.
fn is_access_key(chord: &Chord) -> bool {
    chord.modifiers
        == Modifiers {
            alt: true,
            ..Modifiers::default()
        }
        && chord.key != Key::Named(NamedKey::Function(4))
}

#[cfg(test)]
mod tests {
    use lt_command::{CommandId, Preset};

    use super::*;

    fn scene(at_ms: u64) -> Scene {
        Scene {
            context: Context::Viewer,
            book: ReadOrder::RightToLeft,
            at: Duration::from_millis(at_ms),
        }
    }

    fn chord(text: &str) -> Chord {
        text.parse().unwrap()
    }

    fn input(text: &str) -> Input {
        text.parse().unwrap()
    }

    /// A router whose keymap also has a group under `Ctrl+K G`, which the
    /// roster does not use yet.
    fn grouped() -> InputRouter {
        let mut router =
            InputRouter::new(InputSettings::default(), &Overrides::new(Preset::default())).unwrap();
        router.keymap = router
            .keymap
            .with_sequence("Ctrl+K G F", CommandId::FirstPage)
            .with_sequence("Ctrl+K G L", CommandId::LastPage);
        router
    }

    #[test]
    fn touch_replay_uses_two_thresholds_and_the_directional_bindings() {
        let mut router = InputRouter::new(InputSettings::default(), &Overrides::default()).unwrap();
        router.keymap = router
            .keymap
            .with_gesture("U", CommandId::FirstPage)
            .with_gesture("UR", CommandId::LastPage)
            .with_gesture("URC", CommandId::RotateRight);
        let start = Point::default();
        let up = Point { x: 0.0, y: -30.0 };
        let right = Point { x: 30.0, ..up };
        let modifiers = Modifiers::default();

        router.touch_started(start);
        router.touch_moved(Point { x: 16.0, y: -16.0 }, 8.0);
        assert!(router.gesture_hud(scene(0)).is_none());
        assert!(router.touch_hold_position().is_none());
        router.touch_moved(up, 8.0);
        assert!(router.gesture_hud(scene(1)).unwrap().strokes.is_empty());
        assert_eq!(
            router.touch_finished(scene(2), modifiers, up, None),
            Outcome::Cancelled
        );

        router.touch_started(start);
        router.touch_moved(Point { y: -17.0, ..start }, 8.0);
        router.touch_moved(Point { y: -29.0, ..start }, 8.0);
        assert!(router.gesture_hud(scene(3)).unwrap().strokes.is_empty());
        router.touch_moved(up, 8.0);
        let hud = router.gesture_hud(scene(4)).unwrap();
        assert_eq!(hud.strokes, [crate::Stroke::Up]);
        assert_eq!(hud.exact, Some(CommandId::FirstPage));
        let continued = hud
            .next
            .iter()
            .find(|step| step.stroke == crate::Stroke::Right)
            .unwrap();
        assert_eq!(continued.command, Some(CommandId::LastPage));
        assert_eq!(
            continued.longer, 0,
            "URC is unreachable with a single finger"
        );
        router.touch_moved(right, 8.0);
        assert_eq!(
            router.gesture_hud(scene(5)).unwrap().exact,
            Some(CommandId::LastPage)
        );
        let last = CommandId::LastPage.spec().invocation(None).unwrap();
        assert_eq!(
            router.touch_finished(scene(6), modifiers, right, None),
            Outcome::once(last)
        );
        assert_eq!(
            router.touch_finished(scene(7), modifiers, right, None),
            Outcome::Unbound
        );
        assert!(router.gesture_hud(scene(7)).is_none());
    }

    #[test]
    fn a_bound_click_stroke_runs_on_left_press_and_spends_the_releases() {
        let mut router = InputRouter::new(InputSettings::default(), &Overrides::default()).unwrap();
        router.keymap = router.keymap.with_gesture("LC", CommandId::NextPage);
        let start = Point { x: 80.0, y: 40.0 };
        let end = Point { x: 40.0, ..start };
        let modifiers = Modifiers::default();
        for (book, command) in [
            (ReadOrder::RightToLeft, CommandId::NextPage),
            (ReadOrder::LeftToRight, CommandId::PreviousPage),
        ] {
            let scene = Scene { book, ..scene(0) };
            for button in [Button::Left, Button::Middle] {
                assert_eq!(
                    router.press(scene, Button::Right, start, modifiers, 1),
                    Outcome::Unbound
                );
                assert!(!router.captures_mouse_press());
                router.pointer_moved(scene.context, end, modifiers, Some(Button::Right));
                assert_eq!(router.take_drag_events(), []);
                assert!(router.captures_mouse_press());
                let outcome = router.press(scene, button, end, modifiers, 1);
                if button == Button::Left {
                    assert!(matches!(
                        outcome,
                        Outcome::Run { invocation, times: 1 } if invocation.id() == command
                    ));
                } else {
                    assert_eq!(outcome, Outcome::Cancelled);
                }
                assert!(!router.captures_mouse_press());
                assert_eq!(router.release(scene, button, modifiers), Outcome::Unbound);
                assert_eq!(
                    router.release(scene, Button::Right, modifiers),
                    Outcome::Unbound
                );
                assert!(router.held().is_empty());
            }
        }
    }

    #[test]
    fn the_overlay_counts_deeper_gestures_and_has_no_match_for_an_unbound_prefix() {
        let mut router = InputRouter::new(InputSettings::default(), &Overrides::default()).unwrap();
        router.keymap = router
            .keymap
            .with_gesture("DLR", CommandId::FirstPage)
            .with_gesture("DLU", CommandId::LastPage)
            .with_gesture("DR", CommandId::NextPage);
        let at = Point { x: 80.0, y: 40.0 };
        let modifiers = Modifiers::default();
        router.press(scene(0), Button::Right, at, modifiers, 1);
        router.pointer_moved(
            Context::Viewer,
            Point { y: 80.0, ..at },
            modifiers,
            Some(Button::Right),
        );
        let state = router.gesture_hud(scene(0)).expect("a gesture");
        assert_eq!(state.letters(), "D");
        assert_eq!(state.exact, None, "no preset binds a lone D");
        assert_eq!(
            state
                .next
                .iter()
                .map(|next| (next.stroke.letter(), next.command, next.longer))
                .collect::<Vec<_>>(),
            [('L', None, 2), ('R', Some(CommandId::NextPage), 0),]
        );
        // A gesture at the stroke limit offers nothing more.
        let mut long = GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, at);
        for step in 0..=crate::gesture::MAX_STROKES {
            let y = if step % 2 == 0 { 40.0 } else { 0.0 };
            long.moved(Point { x: 80.0, y });
        }
        router.mouse_gesture = Some(long);
        let state = router.gesture_hud(scene(0)).unwrap();
        assert_eq!(state.strokes.len(), crate::gesture::MAX_STROKES);
        assert!(state.next.is_empty());
    }

    #[test]
    fn a_bound_centre_zone_takes_the_tap_before_the_quarter_under_it() {
        let mut router = InputRouter::new(InputSettings::default(), &Overrides::default()).unwrap();
        router.keymap = router
            .keymap
            .with_tap(TapZone::Center, CommandId::FirstPage);
        let area = TapArea {
            left: 0.0,
            top: 0.0,
            width: 400.0,
            height: 200.0,
        };
        let modifiers = Modifiers::default();
        let mut tap = |at: Point| match router.touch_tap(scene(0), modifiers, None, at, area) {
            Outcome::Run { invocation, .. } => Some(invocation.id()),
            _ => None,
        };
        // Inside the centre third it wins over the quarter, on either side of
        // the middle, and the quarters outside it are untouched.
        assert_eq!(tap(Point { x: 180.0, y: 40.0 }), Some(CommandId::FirstPage));
        assert_eq!(tap(Point { x: 220.0, y: 40.0 }), Some(CommandId::FirstPage));
        assert_eq!(tap(Point { x: 20.0, y: 40.0 }), Some(CommandId::NextPage));
        // Below the centre's three quarters is the quarter again.
        assert_eq!(
            tap(Point { x: 200.0, y: 180.0 }),
            Some(CommandId::PreviousPage)
        );
    }

    #[test]
    fn escape_that_cancels_a_gesture_also_ends_a_sequence_and_its_repeats_stay_spent() {
        let mut router = grouped();
        let at = Point { x: 80.0, y: 40.0 };
        let modifiers = Modifiers::default();
        router.press(scene(0), Button::Right, at, modifiers, 1);
        router.pointer_moved(
            Context::Viewer,
            Point { x: 40.0, ..at },
            modifiers,
            Some(Button::Right),
        );
        assert!(router.gesture_hud(scene(0)).is_some());
        // A key sequence starts beside the gesture.
        assert!(matches!(
            router.key(scene(10), chord("Ctrl+K"), false),
            Outcome::Pending(_)
        ));
        let escape = chord("Escape");
        assert_eq!(router.key(scene(20), escape, false), Outcome::Cancelled);
        assert_eq!(
            router.pending(),
            None,
            "the sequence ended with the gesture"
        );
        assert!(router.gesture_hud(scene(20)).is_none());
        // Held Escape repeats stay consumed, as they would under a bound,
        // repeating Escape, until a fresh key is pressed.
        assert_eq!(router.key(scene(30), escape, true), Outcome::Held);
        assert_eq!(router.key(scene(40), escape, true), Outcome::Held);
        assert_eq!(
            router.release(scene(50), Button::Right, modifiers),
            Outcome::Unbound
        );
        router.key(scene(60), chord("a"), false);
        assert_ne!(router.key(scene(70), escape, true), Outcome::Held);
    }

    #[test]
    fn a_gesture_is_abandoned_for_good_when_another_context_takes_the_pointer() {
        let mut router = InputRouter::new(InputSettings::default(), &Overrides::default()).unwrap();
        let at = Point { x: 80.0, y: 40.0 };
        let modifiers = Modifiers::default();
        router.press(scene(0), Button::Right, at, modifiers, 1);
        router.pointer_moved(
            Context::Viewer,
            Point { x: 40.0, ..at },
            modifiers,
            Some(Button::Right),
        );
        assert!(!router.end_gesture_outside_viewer(Context::Viewer));
        assert!(router.end_gesture_outside_viewer(Context::TextInput));
        // Back in the viewer, the release runs nothing.
        assert_eq!(router.gesture_hud(scene(0)), None);
        assert_eq!(
            router.release(scene(0), Button::Right, modifiers),
            Outcome::Unbound
        );
        assert!(
            !router.end_gesture_outside_viewer(Context::TextInput),
            "none left"
        );
    }

    #[test]
    fn releasing_the_pointer_leaves_a_waiting_key_sequence_alone() {
        let mut router = grouped();
        router.key(scene(0), chord("Ctrl+K"), false);
        let waiting = router.pending();
        assert!(waiting.is_some());
        router.release_pointer();
        assert_eq!(router.pending(), waiting);
        assert!(matches!(
            router.key(scene(10), chord("g"), false),
            Outcome::Pending(_)
        ));
    }

    #[test]
    fn a_sequence_of_three_chords_waits_twice() {
        let mut router = grouped();
        router.key(scene(0), chord("Ctrl+K"), false);
        assert_eq!(
            router.key(scene(10), chord("g"), false),
            Outcome::Pending("Ctrl+K G".parse().unwrap())
        );
        let next: Vec<String> = router
            .continuations()
            .iter()
            .map(|continuation| continuation.chord.to_string())
            .collect();
        assert_eq!(next, ["f", "l"]);
        assert!(matches!(
            router.key(scene(20), chord("l"), false),
            Outcome::Run { invocation, times: 1 } if invocation.id() == CommandId::LastPage
        ));
        // Escape cancels the group as it cancels the prefix.
        router.key(scene(30), chord("Ctrl+K"), false);
        router.key(scene(40), chord("g"), false);
        assert_eq!(
            router.key(scene(50), chord("Escape"), false),
            Outcome::Cancelled
        );
        assert_eq!(router.pending(), None);
    }

    #[test]
    fn the_key_that_ended_a_sequence_does_not_run_as_a_plain_key_while_held() {
        let mut router = grouped();
        let plain = chord("Right");
        let runs = router.key(scene(0), plain, false);
        assert!(matches!(runs, Outcome::Run { .. }), "{runs:?}");
        // A chord that continues nothing ends the sequence, and its repeats
        // are not the key's own binding.
        router.key(scene(10), chord("Ctrl+K"), false);
        assert_eq!(router.key(scene(20), plain, false), Outcome::Cancelled);
        assert_eq!(router.key(scene(30), plain, true), Outcome::Held);
        assert_eq!(router.key(scene(40), plain, true), Outcome::Held);
        // A new press is an ordinary key again.
        assert!(matches!(
            router.key(scene(50), plain, false),
            Outcome::Run { .. }
        ));
        assert!(matches!(
            router.key(scene(60), plain, true),
            Outcome::Run { .. } | Outcome::Held
        ));
        // So are the repeats of the key that completed a sequence.
        router.key(scene(70), chord("Ctrl+K"), false);
        router.key(scene(80), chord("g"), false);
        router.key(scene(90), chord("l"), false);
        assert_eq!(router.key(scene(100), chord("l"), true), Outcome::Held);
        // Resetting forgets it.
        router.reset();
        assert_ne!(router.key(scene(110), chord("l"), true), Outcome::Held);
    }

    #[test]
    fn the_inspector_waits_through_a_group_and_cancels_on_a_stray_chord() {
        let router = grouped();
        let waits = router.explain(scene(0), input("Ctrl+K G"));
        assert!(matches!(&waits.verdict, Verdict::Waits(next) if next.len() == 2));
        assert_eq!(waits.used, 2);
        let broken = router.explain(scene(0), input("Ctrl+K G X"));
        assert_eq!((broken.verdict, broken.used), (Verdict::Cancelled, 3));
        let first = router.explain(scene(0), input("Ctrl+K G F"));
        assert_eq!(
            (first.runs().map(Invocation::id), first.used),
            (Some(CommandId::FirstPage), 3)
        );
        // A one-chord sequence is explained as its chord is.
        let single = router.explain(
            scene(0),
            Input::Sequence(KeySequence::single(chord("Ctrl+K"))),
        );
        assert!(matches!(single.verdict, Verdict::Waits(_)));
        assert_eq!(single.used, 1);
    }
}
