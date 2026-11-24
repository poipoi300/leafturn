//! Triggers: the keys, mouse clicks and wheel turns a binding can name.
//!
//! The spelling is NeeView's shortcut grammar (`MouseGestureSource`): optional
//! key modifiers, optional held mouse buttons, then the key or the mouse
//! action, joined by `+`. `Ctrl+Right`, `LeftClick`, `RightButton+WheelUp` and
//! `Ctrl+LeftButton+WheelDown` are triggers. Every spelling parses into one
//! value and prints in one canonical order, so a keymap file and the binding
//! inspector agree.

use std::fmt;
use std::str::FromStr;

use crate::chord::{Chord, ChordError, Modifiers};

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Button {
    /// The primary button.
    Left,
    /// The wheel button.
    Middle,
    /// The secondary button.
    Right,
    /// The first extra button, usually Back. NeeView's `XButton1`.
    Back,
    /// The second extra button, usually Forward. NeeView's `XButton2`.
    Forward,
}

impl Button {
    const ALL: [Self; 5] = [
        Self::Left,
        Self::Middle,
        Self::Right,
        Self::Back,
        Self::Forward,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Middle => "Middle",
            Self::Right => "Right",
            Self::Back => "XButton1",
            Self::Forward => "XButton2",
        }
    }

    const fn bit(self) -> u8 {
        1 << self as u8
    }

    fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|button| button.name().eq_ignore_ascii_case(text))
    }
}

/// A set of mouse buttons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Buttons(u8);

impl Buttons {
    /// No buttons.
    pub const NONE: Self = Self(0);

    /// Whether `button` is in the set.
    pub const fn contains(self, button: Button) -> bool {
        self.0 & button.bit() != 0
    }

    /// Adds `button`.
    pub const fn insert(&mut self, button: Button) {
        self.0 |= button.bit();
    }

    /// Removes `button`.
    pub const fn remove(&mut self, button: Button) {
        self.0 &= !button.bit();
    }

    /// Whether no button is in the set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The set without `button`.
    #[must_use]
    pub const fn without(mut self, button: Button) -> Self {
        self.remove(button);
        self
    }

    /// The buttons in the set, in the order triggers print them.
    pub fn iter(self) -> impl Iterator<Item = Button> {
        Button::ALL
            .into_iter()
            .filter(move |button| self.contains(*button))
    }
}

/// A turn of a wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Wheel {
    /// Away from the user.
    Up,
    /// Towards the user.
    Down,
    /// A tilt to the left.
    Left,
    /// A tilt to the right.
    Right,
}

impl Wheel {
    const ALL: [Self; 4] = [Self::Up, Self::Down, Self::Left, Self::Right];

    const fn name(self) -> &'static str {
        match self {
            Self::Up => "WheelUp",
            Self::Down => "WheelDown",
            Self::Left => "WheelLeft",
            Self::Right => "WheelRight",
        }
    }

    /// Whether the turn is a tilt, which NeeView counts apart from the
    /// vertical wheel.
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// What the mouse did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MouseAction {
    /// A button pressed and released in place.
    Click(Button),
    /// A second press within the system's double-click time.
    DoubleClick(Button),
    /// A turn of a wheel.
    Wheel(Wheel),
}

impl MouseAction {
    fn parse(text: &str) -> Option<Self> {
        let lower = text.to_ascii_lowercase();
        if let Some(wheel) = Wheel::ALL
            .into_iter()
            .find(|wheel| wheel.name().eq_ignore_ascii_case(&lower))
        {
            return Some(Self::Wheel(wheel));
        }
        Button::ALL.into_iter().find_map(|button| {
            let name = button.name().to_ascii_lowercase();
            match lower.strip_prefix(&name)? {
                "click" => Some(Self::Click(button)),
                "doubleclick" => Some(Self::DoubleClick(button)),
                _ => None,
            }
        })
    }

    /// The button the action presses, if it is a click.
    pub const fn button(self) -> Option<Button> {
        match self {
            Self::Click(button) | Self::DoubleClick(button) => Some(button),
            Self::Wheel(_) => None,
        }
    }
}

impl fmt::Display for MouseAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Click(button) => write!(f, "{}Click", button.name()),
            Self::DoubleClick(button) => write!(f, "{}DoubleClick", button.name()),
            Self::Wheel(wheel) => f.write_str(wheel.name()),
        }
    }
}

/// A mouse action with the key modifiers and the other buttons held. The
/// match is exact: `LeftClick` does not fire with Shift held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MouseTrigger {
    /// The key modifiers held.
    pub modifiers: Modifiers,
    /// The buttons held other than the one that clicked.
    pub held: Buttons,
    /// What the mouse did.
    pub action: MouseAction,
}

/// What a binding listens for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Trigger {
    /// A key chord.
    Key(Chord),
    /// A click or a wheel turn.
    Mouse(MouseTrigger),
}

/// Why text is not a trigger.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TriggerError {
    /// A key chord was malformed.
    #[error(transparent)]
    Chord(#[from] ChordError),
    /// A modifier or held button appears twice, or a click names a button it
    /// also holds.
    #[error("{0:?} appears twice in the trigger")]
    Duplicate(String),
    /// A part before a mouse action is neither a modifier nor a button.
    #[error("{0:?} is neither a modifier nor a mouse button")]
    NotAModifier(String),
}

impl FromStr for Trigger {
    type Err = TriggerError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let Some(action) = parts
            .last()
            .filter(|last| !last.is_empty())
            .and_then(|last| MouseAction::parse(last))
        else {
            return Ok(Self::Key(text.parse()?));
        };
        let mut modifiers = Modifiers::default();
        let mut held = Buttons::default();
        for part in &parts[..parts.len() - 1] {
            let lower = part.to_ascii_lowercase();
            let modifier = match lower.as_str() {
                "ctrl" | "control" => Some(&mut modifiers.ctrl),
                "alt" | "option" | "opt" => Some(&mut modifiers.alt),
                "shift" => Some(&mut modifiers.shift),
                "meta" | "cmd" | "command" | "super" | "win" | "windows" => {
                    Some(&mut modifiers.meta)
                }
                _ => None,
            };
            if let Some(flag) = modifier {
                if std::mem::replace(flag, true) {
                    return Err(TriggerError::Duplicate((*part).to_owned()));
                }
                continue;
            }
            let button = lower
                .strip_suffix("button")
                .filter(|name| !name.is_empty())
                .and_then(Button::parse)
                .or_else(|| Button::parse(&lower).filter(|_| lower.starts_with("xbutton")))
                .ok_or_else(|| TriggerError::NotAModifier((*part).to_owned()))?;
            if held.contains(button) || action.button() == Some(button) {
                return Err(TriggerError::Duplicate((*part).to_owned()));
            }
            held.insert(button);
        }
        Ok(Self::Mouse(MouseTrigger {
            modifiers,
            held,
            action,
        }))
    }
}

impl fmt::Display for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(chord) => chord.fmt(f),
            Self::Mouse(MouseTrigger {
                modifiers,
                held,
                action,
            }) => {
                for (on, name) in [
                    (modifiers.ctrl, "Ctrl"),
                    (modifiers.alt, "Alt"),
                    (modifiers.shift, "Shift"),
                    (modifiers.meta, "Meta"),
                ] {
                    if on {
                        write!(f, "{name}+")?;
                    }
                }
                for button in held.iter() {
                    match button {
                        Button::Back | Button::Forward => write!(f, "{}+", button.name())?,
                        _ => write!(f, "{}Button+", button.name())?,
                    }
                }
                action.fmt(f)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(text: &str) -> Trigger {
        text.parse().unwrap()
    }

    #[test]
    fn mouse_triggers_use_neeviews_spelling_and_print_in_one_order() {
        for (spelling, canonical) in [
            ("LeftClick", "LeftClick"),
            ("rightclick", "RightClick"),
            ("MiddleDoubleClick", "MiddleDoubleClick"),
            ("XButton1Click", "XButton1Click"),
            ("WheelUp", "WheelUp"),
            ("RightButton+WheelUp", "RightButton+WheelUp"),
            ("Shift+Ctrl+WheelDown", "Ctrl+Shift+WheelDown"),
            ("LeftButton+Ctrl+WheelDown", "Ctrl+LeftButton+WheelDown"),
            (
                "RightButton+LeftButton+WheelLeft",
                "LeftButton+RightButton+WheelLeft",
            ),
            ("XButton1+LeftClick", "XButton1+LeftClick"),
            ("XButton2Button+WheelRight", "XButton2+WheelRight"),
        ] {
            let parsed = trigger(spelling);
            assert_eq!(parsed.to_string(), canonical, "{spelling}");
            assert_eq!(trigger(canonical), parsed);
        }
    }

    #[test]
    fn keys_still_parse_as_chords() {
        assert_eq!(
            trigger("Ctrl+Right"),
            Trigger::Key("ctrl+right".parse().unwrap())
        );
        assert_eq!(trigger("Home").to_string(), "Home");
        assert!(matches!(trigger("a"), Trigger::Key(_)));
    }

    #[test]
    fn a_click_cannot_hold_its_own_button_and_nothing_repeats() {
        for (text, offender) in [
            ("LeftButton+LeftClick", "LeftButton"),
            ("RightButton+RightButton+WheelUp", "RightButton"),
            ("Ctrl+Ctrl+WheelUp", "Ctrl"),
        ] {
            assert_eq!(
                text.parse::<Trigger>(),
                Err(TriggerError::Duplicate(offender.into())),
                "{text}"
            );
        }
        assert_eq!(
            "Hyper+WheelUp".parse::<Trigger>(),
            Err(TriggerError::NotAModifier("Hyper".into()))
        );
        assert!("+WheelUp".parse::<Trigger>().is_err());
        assert!("Ctrl+".parse::<Trigger>().is_err());
        assert!("FourthButton+WheelUp".parse::<Trigger>().is_err());
        for error in [
            TriggerError::Duplicate("x".into()),
            TriggerError::NotAModifier("x".into()),
        ] {
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn button_sets_hold_and_release_buttons() {
        let mut held = Buttons::default();
        assert!(held.is_empty());
        held.insert(Button::Right);
        held.insert(Button::Back);
        assert!(held.contains(Button::Right) && !held.contains(Button::Left));
        assert_eq!(
            held.iter().collect::<Vec<_>>(),
            [Button::Right, Button::Back]
        );
        held.remove(Button::Right);
        assert_eq!(held.without(Button::Back), Buttons::default());
        assert_eq!(MouseAction::Wheel(Wheel::Up).button(), None);
        assert!(Wheel::Left.is_horizontal() && !Wheel::Down.is_horizontal());
    }
}
