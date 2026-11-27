//! What an input does, for the binding inspector and the which-key overlay.
//!
//! [`Input`] names anything a binding can listen for in one spelling: a key
//! chord, a key sequence, a click or wheel turn, a mouse gesture or a tap
//! zone. [`crate::InputRouter::explain`] answers with an [`Explanation`]:
//! the command that runs in a context, how each scope in turn treats the
//! input, the bindings it takes the input from and who made each binding.
//! It decides with the router's own rules and changes nothing.

use std::{fmt, str::FromStr};

use lt_command::{Invocation, Preset};

use crate::{
    chord::Chord,
    gesture::{Gesture, GestureError, TapZone},
    keymap::{Binding, Slot},
    router::Context,
    sequence::{self, KeySequence, SequenceError},
    trigger::{Trigger, TriggerError},
};

/// The prefix that marks a mouse gesture, so `Gesture:U` is not the key U.
const GESTURE: &str = "gesture:";

/// Anything a binding can listen for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Input {
    /// A key chord, a click, a double click or a wheel turn.
    Trigger(Trigger),
    /// Two or more key chords pressed one after another.
    Sequence(KeySequence),
    /// A mouse gesture.
    Gesture(Gesture),
    /// A touch in one of the tap zones.
    Tap(TapZone),
}

/// Why text names no input.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    /// A trigger did not parse.
    #[error(transparent)]
    Trigger(#[from] TriggerError),
    /// A key sequence did not parse.
    #[error(transparent)]
    Sequence(#[from] SequenceError),
    /// A gesture did not parse.
    #[error(transparent)]
    Gesture(#[from] GestureError),
}

impl FromStr for Input {
    type Err = InputError;

    /// A trigger in RFC 0001's grammar (`Ctrl+Right`, `RightButton+WheelUp`),
    /// a key sequence (`Ctrl+K I`), a gesture (`Gesture:UD`) or a tap zone
    /// (`TouchL1`), in any case.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        if let Some(strokes) = text
            .get(..GESTURE.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(GESTURE))
            .map(|_| &text[GESTURE.len()..])
        {
            return Ok(Self::Gesture(strokes.parse()?));
        }
        if let Ok(zone) = text.parse::<TapZone>() {
            return Ok(Self::Tap(zone));
        }
        if sequence::split(text).len() > 1 {
            return Ok(Self::Sequence(text.parse()?));
        }
        Ok(Self::Trigger(text.parse()?))
    }
}

impl fmt::Display for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Trigger(trigger) => trigger.fmt(f),
            Self::Sequence(sequence) => sequence.fmt(f),
            Self::Gesture(gesture) => write!(f, "Gesture:{gesture}"),
            Self::Tap(zone) => zone.fmt(f),
        }
    }
}

/// A layer that can answer an input, innermost first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// An input method composing in a text field: it owns every key, click
    /// and wheel turn until it commits or cancels.
    Composition,
    /// A focused text field: typing, the keys that move the caret or edit,
    /// the mouse and the wheel. Only application commands reach past it.
    TextInput,
    /// The reader's keymap: NeeView's preset, Leafturn's defaults and the
    /// user's changes.
    Viewer,
}

impl Scope {
    /// The scopes that can answer in `context`, innermost first.
    #[must_use]
    pub const fn stack(context: Context) -> &'static [Self] {
        match context {
            Context::Composing => &[Self::Composition, Self::TextInput, Self::Viewer],
            Context::TextInput => &[Self::TextInput, Self::Viewer],
            Context::Viewer | Context::ViewerLoupe { .. } => &[Self::Viewer],
        }
    }

    /// The scope's name, as the inspector shows it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Composition => "Input method",
            Self::TextInput => "Text field",
            Self::Viewer => "Reader keymap",
        }
    }
}

/// How one scope treated an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeState {
    /// The scope decided what happens.
    Decides,
    /// The scope would answer, but a scope before it decided.
    Shadowed,
    /// The scope has nothing for the input and lets it through.
    Passes,
}

/// One scope and how it treated the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeReport {
    /// The scope.
    pub scope: Scope,
    /// What it did.
    pub state: ScopeState,
}

/// Who made a binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// NeeView's preset for this input scheme and reading order.
    Preset(Preset),
    /// One of Leafturn's own defaults.
    Leafturn,
    /// The user's change, saved in `keymap.toml` when the reader has one.
    User,
}

/// A binding, what it listens for and who made it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bound {
    /// What the binding listens for.
    pub input: Input,
    /// The slot it belongs to, which names the command.
    pub slot: Slot,
    /// Who made it.
    pub origin: Origin,
}

/// Why a binding of the input does not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowedBy {
    /// Another slot's binding of the same input runs instead: a user's change
    /// wins over a default.
    Binding(Slot),
    /// A scope before the viewer takes the input.
    Scope(Scope),
    /// The sequence's first chord runs this slot on its own, so the sequence
    /// never starts.
    FirstChord(Slot),
}

/// A binding of the input that does not run, and why.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadowed {
    /// The binding.
    pub bound: Bound,
    /// What it loses to.
    pub by: ShadowedBy,
}

/// What a sequence's next chord does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Next {
    /// It completes a sequence bound to this.
    Runs(Binding),
    /// More chords follow it; this many bound sequences start this way.
    Prefix {
        /// The sequences below it.
        commands: usize,
    },
}

/// A chord that can follow the chords pressed so far.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Continuation {
    /// The chord.
    pub chord: Chord,
    /// What it does.
    pub next: Next,
    /// The scope whose binding it continues.
    pub scope: Scope,
}

/// What the reader does with an input.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// A command runs.
    Runs {
        /// What runs, after the reading-order reversal.
        invocation: Invocation,
        /// The binding that runs it.
        bound: Bound,
    },
    /// The chords start a key sequence, and the router waits for one of
    /// these, in display order.
    Waits(Vec<Continuation>),
    /// A key sequence started, but its last chord continues nothing, so the
    /// router drops it and that chord does nothing else.
    Cancelled,
    /// A text field or an input method takes the input.
    Captured(Scope),
    /// Access keys are off, and the unbound Alt chord is consumed.
    AccessKey,
    /// Nothing answers the input.
    Unbound,
}

/// What an input does in a context, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Explanation {
    /// The input.
    pub input: Input,
    /// The context it was explained in.
    pub context: Context,
    /// What happens.
    pub verdict: Verdict,
    /// How many chords of a key sequence lead to the verdict: fewer than all
    /// of them when its first chord runs a command alone, a shorter sequence
    /// completes or the sequence breaks off. One for every other input.
    pub used: usize,
    /// Every scope of the context, innermost first, and how it treated the
    /// input.
    pub scopes: Vec<ScopeReport>,
    /// The bindings of the input that do not run, and why.
    pub shadowed: Vec<Shadowed>,
}

impl Explanation {
    /// The command that runs, if one does.
    #[must_use]
    pub const fn runs(&self) -> Option<Invocation> {
        match self.verdict {
            Verdict::Runs { invocation, .. } => Some(invocation),
            _ => None,
        }
    }

    /// The scope that decided, if any did.
    #[must_use]
    pub fn deciding(&self) -> Option<Scope> {
        self.scopes
            .iter()
            .find(|report| report.state == ScopeState::Decides)
            .map(|report| report.scope)
    }
}

/// How each scope of `context` treats an input: `deciding` decided, the
/// scopes before it let the input through, and each scope after it is
/// shadowed when `answers` says it would have answered.
pub(crate) fn reports(
    context: Context,
    deciding: Option<Scope>,
    answers: impl Fn(Scope) -> bool,
) -> Vec<ScopeReport> {
    let mut decided = false;
    Scope::stack(context)
        .iter()
        .map(|&scope| {
            let state = if Some(scope) == deciding {
                decided = true;
                ScopeState::Decides
            } else if decided && answers(scope) {
                ScopeState::Shadowed
            } else {
                ScopeState::Passes
            };
            ScopeReport { scope, state }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str) -> Input {
        text.parse().unwrap()
    }

    #[test]
    fn one_grammar_names_every_kind_of_input() {
        assert!(matches!(
            input("Ctrl+Right"),
            Input::Trigger(Trigger::Key(_))
        ));
        assert!(matches!(
            input("RightButton+WheelUp"),
            Input::Trigger(Trigger::Mouse(_))
        ));
        assert!(matches!(input("Ctrl+K I"), Input::Sequence(_)));
        assert!(matches!(
            input(" Ctrl + K "),
            Input::Trigger(Trigger::Key(_))
        ));
        assert_eq!(input("gesture:ud"), Input::Gesture("UD".parse().unwrap()));
        assert_eq!(input("touchL1"), Input::Tap(TapZone::L1));
        // The prefix keeps a one-stroke gesture apart from a letter key.
        assert!(matches!(input("U"), Input::Trigger(Trigger::Key(_))));
        assert!(matches!(input("Gesture:U"), Input::Gesture(_)));
        for (text, canonical) in [
            ("ctrl+k  i", "Ctrl+k i"),
            ("rightbutton+wheelup", "RightButton+WheelUp"),
            ("GESTURE:rl", "Gesture:RL"),
            ("touchcenter", "TouchCenter"),
            ("shift+a", "Shift+a"),
        ] {
            assert_eq!(input(text).to_string(), canonical, "{text}");
            assert_eq!(input(canonical), input(text));
        }
    }

    #[test]
    fn text_that_names_no_input_says_why() {
        assert!(matches!(
            "Gesture:UX".parse::<Input>(),
            Err(InputError::Gesture(GestureError::Stroke('X')))
        ));
        assert!(matches!(
            "Ctrl+K LeftClick".parse::<Input>(),
            Err(InputError::Sequence(_))
        ));
        assert!(matches!(
            "Hyper+WheelUp".parse::<Input>(),
            Err(InputError::Trigger(_))
        ));
        assert!(matches!("".parse::<Input>(), Err(InputError::Trigger(_))));
        assert!(matches!(
            "Ges".parse::<Input>(),
            Err(InputError::Trigger(_))
        ));
        for text in ["Gesture:", "a b c d e", "Hyper+a"] {
            let error = text.parse::<Input>().unwrap_err();
            assert!(!error.to_string().is_empty(), "{text}");
        }
    }

    #[test]
    fn scopes_run_innermost_first_and_only_those_after_the_decider_are_shadowed() {
        assert_eq!(Scope::stack(Context::Viewer), [Scope::Viewer]);
        assert_eq!(
            Scope::stack(Context::Composing),
            [Scope::Composition, Scope::TextInput, Scope::Viewer]
        );
        let states = |context, deciding, answers: &[Scope]| {
            reports(context, deciding, |scope| answers.contains(&scope))
                .iter()
                .map(|report| report.state)
                .collect::<Vec<_>>()
        };
        use ScopeState::{Decides, Passes, Shadowed};
        assert_eq!(
            states(
                Context::Composing,
                Some(Scope::Composition),
                &[Scope::TextInput, Scope::Viewer]
            ),
            [Decides, Shadowed, Shadowed]
        );
        assert_eq!(
            states(Context::TextInput, Some(Scope::Viewer), &[Scope::Viewer]),
            [Passes, Decides]
        );
        assert_eq!(
            states(Context::TextInput, Some(Scope::TextInput), &[]),
            [Decides, Passes]
        );
        assert_eq!(states(Context::Viewer, None, &[Scope::Viewer]), [Passes]);
        for scope in [Scope::Composition, Scope::TextInput, Scope::Viewer] {
            assert!(!scope.name().is_empty());
        }
    }
}
