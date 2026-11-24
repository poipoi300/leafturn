//! Turning key, mouse and wheel events into registered commands.
//!
//! The window system's events arrive already reduced to chords, buttons and
//! rotation units. The router applies the keymap, the reading-order reversal,
//! key repeat, access keys and the wheel rules, and answers with what the
//! reader should do. It owns the state those rules need: the buttons held, the
//! click in progress and the two wheel counters. It holds no clock, window or
//! focus: the caller says where focus is and what time it is.

use std::time::Duration;

use lt_command::{InputSettings, Invocation, Source};
use lt_core::book_setting::ReadOrder;

use crate::{
    chord::{Chord, Key, Modifiers, NamedKey},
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
    /// A focused text field, such as the settings search, a colour's hex code
    /// or a list filter. It owns typing and navigation, and viewer bindings
    /// never fire.
    TextInput,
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
        if scene.context == Context::TextInput {
            return match binding {
                // Only application commands, on a chord that is not typing or
                // moving the caret, reach past a text field.
                Some(binding)
                    if binding.invocation.id().spec().availability
                        == lt_command::Availability::Always
                        && !leaves_to_text(&chord) =>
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
        if scene.context == Context::TextInput {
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
        if scene.context == Context::TextInput {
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
        if scene.context == Context::TextInput {
            return Outcome::Captured;
        }
        let direction = match (horizontal, units > 0.0) {
            (false, true) => Wheel::Up,
            (false, false) => Wheel::Down,
            (true, true) => Wheel::Right,
            (true, false) => Wheel::Left,
        };
        if units == 0.0 || units.is_nan() {
            return Outcome::Unbound;
        }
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

/// Chords a text field uses itself: typing, and every key that moves the caret
/// or edits, with or without Ctrl or Shift.
fn leaves_to_text(chord: &Chord) -> bool {
    chord.is_text_entry()
        || matches!(
            chord.key,
            Key::Named(
                NamedKey::Left
                    | NamedKey::Right
                    | NamedKey::Up
                    | NamedKey::Down
                    | NamedKey::Home
                    | NamedKey::End
                    | NamedKey::PageUp
                    | NamedKey::PageDown
                    | NamedKey::Enter
                    | NamedKey::Escape
                    | NamedKey::Tab
                    | NamedKey::Space
                    | NamedKey::Backspace
                    | NamedKey::Delete
                    | NamedKey::Insert
            )
        )
}
