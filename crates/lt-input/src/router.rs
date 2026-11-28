//! Turning key, mouse and wheel events into registered commands.
//!
//! The window system's events arrive already reduced to chords, buttons and
//! rotation units. The router applies the keymap, the reading-order reversal,
//! key repeat, access keys and the wheel rules, and answers with what the
//! reader should do. It tracks the buttons held, the click or drag in progress,
//! the two wheel counters and the key sequence waiting for its next chord. It
//! holds no clock, window or focus: the caller supplies the context and time.
//!
//! [`InputRouter::explain`] answers what any input would do, with the same
//! rules and without changing that state, for the binding inspector.

use std::time::Duration;

use lt_command::{CommandId, InputSettings, Invocation, Source};
use lt_core::book_setting::ReadOrder;

use crate::{
    chord::{Chord, Key, Modifiers, NamedKey},
    focus::VIEWER_LOUPE_SCOPE,
    gesture::{Gesture, TapZone},
    inspect::{
        Bound, Continuation, Explanation, Input, Scope, Shadowed, ShadowedBy, Verdict, reports,
    },
    keymap::{Binding, Keymap, KeymapError, Overrides, Slot},
    mouse::{MouseRecognizer, Point},
    sequence::{self, KeySequence},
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
    /// The key sequence that was waiting ended without a command: Escape or a
    /// chord that continues nothing. The chord that ended it does nothing
    /// else. A chord pressed after the wait timed out starts afresh instead.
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

/// The keymap and the state of the devices that feed it.
#[derive(Clone, Debug)]
pub struct InputRouter {
    settings: InputSettings,
    keymap: Keymap,
    mouse: MouseRecognizer,
    vertical: WheelCounter,
    horizontal: WheelCounter,
    pending: Option<Pending>,
    /// The chord that last completed or ended a key sequence. The router
    /// has no key-up event, so its repeats are told apart from new presses
    /// until another chord is pressed.
    spent: Option<Chord>,
}

impl InputRouter {
    /// A router for `settings` with the user's `overrides`.
    pub fn new(settings: InputSettings, overrides: &Overrides) -> Result<Self, KeymapError> {
        Ok(Self {
            settings,
            keymap: Keymap::new(settings.preset, overrides)?,
            mouse: MouseRecognizer::default(),
            vertical: WheelCounter::default(),
            horizontal: WheelCounter::default(),
            pending: None,
            spent: None,
        })
    }

    /// The settings the router follows.
    pub const fn settings(&self) -> &InputSettings {
        &self.settings
    }

    /// The effective keymap.
    pub const fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Replaces the settings and overrides, keeping the buttons held. A key
    /// sequence that was waiting ends, since its bindings may have changed.
    /// The router is unchanged if the keymap cannot be built.
    pub fn reconfigure(
        &mut self,
        settings: InputSettings,
        overrides: &Overrides,
    ) -> Result<(), KeymapError> {
        self.keymap = Keymap::new(settings.preset, overrides)?;
        self.settings = settings;
        self.pending = None;
        self.spent = None;
        Ok(())
    }

    /// A key went down, or repeated.
    pub fn key(&mut self, scene: Scene, chord: Chord, repeat: bool) -> Outcome {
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
        if repeat && self.spent == Some(chord) {
            return Outcome::Held;
        }
        if !repeat {
            self.spent = None;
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
        if scene.context.in_text() {
            return Outcome::Captured;
        }
        let Some(trigger) = self.mouse.press(button, at, modifiers, click_count) else {
            return Outcome::Unbound;
        };
        let outcome = self.mouse_binding(scene, trigger, Source::Discrete);
        if outcome.consumed() {
            self.mouse.cancel();
        }
        outcome
    }

    /// A button came up over the page.
    pub fn release(&mut self, scene: Scene, button: Button, modifiers: Modifiers) -> Outcome {
        if scene.context.in_text() {
            self.mouse.release_elsewhere(button);
            return Outcome::Captured;
        }
        match self.mouse.release(button, modifiers) {
            Some(trigger) => self.mouse_binding(scene, trigger, Source::Discrete),
            None => Outcome::Unbound,
        }
    }

    /// A button came up away from the page.
    pub fn release_elsewhere(&mut self, button: Button) {
        self.mouse.release_elsewhere(button);
    }

    /// The pointer moved. Returns the delta for NeeView's default Move drag,
    /// the unmodified left button in the normal viewer. A move without a
    /// pressed button clears stale pointer state while leaving keys alone.
    pub fn moved(
        &mut self,
        context: Context,
        at: Point,
        modifiers: Modifiers,
        pressed: Option<Button>,
    ) -> Option<Point> {
        if pressed.is_none() {
            self.mouse.reset();
            return None;
        }
        let delta = self.mouse.moved(at)?;
        let held = self.mouse.held();
        if context == Context::Viewer
            && modifiers == Modifiers::default()
            && pressed == Some(Button::Left)
            && held.contains(Button::Left)
            && held.without(Button::Left).is_empty()
        {
            Some(delta)
        } else {
            self.mouse.cancel();
            None
        }
    }

    /// The window lost focus: no button is down, and no key sequence waits.
    pub fn reset(&mut self) {
        self.mouse.reset();
        self.pending = None;
        self.spent = None;
    }

    /// Spends the current pointer gesture without forgetting held buttons,
    /// such as when a long-press timer activates hold-to-zoom loupe mode.
    pub const fn cancel_click(&mut self) {
        self.mouse.cancel();
    }

    /// Stops a drag when the reader replaces the frame it was moving.
    pub fn cancel_drag(&mut self) {
        self.mouse.cancel_drag();
    }

    /// The buttons that are down, for the reader's own chords.
    pub const fn held(&self) -> crate::Buttons {
        self.mouse.held()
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
            self.mouse.cancel();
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
        self.mouse.cancel();
        Outcome::Run {
            invocation,
            times: notches.unsigned_abs().min(MAX_NOTCHES),
        }
    }

    /// A recognised mouse gesture. Gestures are discrete, so reversal always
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
            && let (Input::Trigger(trigger), Some(binding)) = (input, binding)
        {
            shadowed.extend(self.losers(input, trigger, binding.slot));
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
