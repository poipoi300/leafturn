//! Turning key, mouse and wheel events into registered commands.
//!
//! The window system's events arrive already reduced to chords, buttons and
//! rotation units. The router applies the keymap, the reading-order reversal,
//! key repeat, access keys and the wheel rules, and answers with what the
//! reader should do. It owns the state those rules need: the buttons held, the
//! click in progress and the two wheel counters. It holds no clock, window or
//! focus: the caller says where focus is and what time it is.

use std::time::Duration;

use lt_command::{CommandId, InputSettings, Invocation, Source};
use lt_core::book_setting::ReadOrder;

use crate::{
    chord::{Chord, Key, Modifiers, NamedKey},
    focus::VIEWER_LOUPE_SCOPE,
    keymap::{Keymap, KeymapError, Overrides},
    mouse::{MouseRecognizer, Point},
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

/// The keymap and the state of the devices that feed it.
#[derive(Clone, Debug)]
pub struct InputRouter {
    settings: InputSettings,
    keymap: Keymap,
    mouse: MouseRecognizer,
    vertical: WheelCounter,
    horizontal: WheelCounter,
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

    /// Replaces the settings and overrides, keeping the buttons held. The
    /// router is unchanged if the keymap cannot be built.
    pub fn reconfigure(
        &mut self,
        settings: InputSettings,
        overrides: &Overrides,
    ) -> Result<(), KeymapError> {
        self.keymap = Keymap::new(settings.preset, overrides)?;
        self.settings = settings;
        Ok(())
    }

    /// A key went down, or repeated.
    pub fn key(&mut self, scene: Scene, chord: Chord, repeat: bool) -> Outcome {
        let binding = self.keymap.lookup(&Trigger::Key(chord));
        if scene.context == Context::Composing {
            // Escape, Enter, Space, the arrows and Backspace belong to the
            // engine's candidate window while it composes.
            return Outcome::Captured;
        }
        if scene.context == Context::TextInput {
            return match binding {
                // Only application commands, on a chord that is not typing or
                // moving the caret, reach past a text field.
                Some(binding)
                    if binding.invocation.id().spec().availability
                        == lt_command::Availability::Always
                        && !chord.leaves_to_text() =>
                {
                    if repeat && !binding.invocation.id().repeats_when_held() {
                        Outcome::Held
                    } else {
                        Outcome::once(binding.invocation)
                    }
                }
                _ => Outcome::Captured,
            };
        }
        let Some(binding) = binding else {
            return if !self.settings.access_key_enabled && is_access_key(&chord) {
                Outcome::AccessKey
            } else {
                Outcome::Unbound
            };
        };
        if repeat && !binding.invocation.id().repeats_when_held() {
            return Outcome::Held;
        }
        Outcome::once(
            self.settings
                .resolve(binding.invocation, Source::Discrete, scene.book),
        )
    }

    /// A button went down over the page.
    pub fn press(
        &mut self,
        scene: Scene,
        button: Button,
        at: Point,
        modifiers: Modifiers,
        click_count: usize,
    ) -> Outcome {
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

    /// The pointer moved.
    pub fn moved(&mut self, at: Point) {
        self.mouse.moved(at);
    }

    /// The window lost focus, or the page was replaced: no button is down.
    pub fn reset(&mut self) {
        self.mouse.reset();
    }

    /// Disarms any pending click without forgetting held buttons, such as when
    /// a long-press timer activates hold-to-zoom loupe mode.
    pub const fn cancel_click(&mut self) {
        self.mouse.cancel();
    }

    /// The buttons that are down, for the reader's own chords.
    pub const fn held(&self) -> crate::Buttons {
        self.mouse.held()
    }

    /// A wheel turned. `units` is the rotation in 120-unit notches' worth:
    /// positive for WheelUp on the vertical wheel and for a tilt to the right
    /// on the horizontal wheel, as Windows reports them.
    pub fn wheel(
        &mut self,
        scene: Scene,
        modifiers: Modifiers,
        horizontal: bool,
        units: f64,
    ) -> Outcome {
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
        let source = if horizontal {
            Source::HorizontalWheel
        } else {
            Source::Wheel
        };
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

    fn mouse_binding(&self, scene: Scene, trigger: MouseTrigger, source: Source) -> Outcome {
        self.keymap
            .lookup(&Trigger::Mouse(trigger))
            .map_or(Outcome::Unbound, |binding| {
                Outcome::once(
                    self.settings
                        .resolve(binding.invocation, source, scene.book),
                )
            })
    }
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
