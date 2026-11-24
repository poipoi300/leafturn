//! Key chords with one canonical spelling.
//!
//! The window system reports a key as a name plus modifier flags. Bindings,
//! the binding inspector and the gesture HUD all need to agree on how that is
//! written, so every spelling is parsed into a [`Chord`] and printed back in
//! one form: `Ctrl+Alt+Shift+Meta+Key`, with named keys capitalised and
//! letters lower-case (`Shift+a`, not `Shift+A`).

use std::fmt;
use std::str::FromStr;

/// The modifier keys held with a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Modifiers {
    /// Control.
    pub ctrl: bool,
    /// Alt, called Option on macOS.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
    /// The platform key: Command on macOS, Windows or Super elsewhere.
    pub meta: bool,
}

/// A key that has a name rather than a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NamedKey {
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Enter or Return.
    Enter,
    /// Escape.
    Escape,
    /// Tab.
    Tab,
    /// The space bar.
    Space,
    /// Backspace.
    Backspace,
    /// Forward delete.
    Delete,
    /// Insert.
    Insert,
    /// A function key, `F1` to `F24`.
    Function(u8),
}

/// A key: a named key or one printable character.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    /// A named key.
    Named(NamedKey),
    /// A printable character, lower-cased.
    Char(char),
}

/// A key and the modifiers held with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Chord {
    /// The modifiers.
    pub modifiers: Modifiers,
    /// The key.
    pub key: Key,
}

/// Why text is not a chord.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChordError {
    /// The text is empty or has an empty part.
    #[error("empty chord or empty part in {0:?}")]
    Empty(String),
    /// The key is neither a known name nor one character.
    #[error("unknown key {0:?}")]
    UnknownKey(String),
    /// A modifier appears twice.
    #[error("modifier {0:?} appears twice")]
    DuplicateModifier(String),
    /// The text names modifiers only.
    #[error("chord {0:?} has no key")]
    MissingKey(String),
}

const NAMED: &[(&str, NamedKey)] = &[
    ("left", NamedKey::Left),
    ("right", NamedKey::Right),
    ("up", NamedKey::Up),
    ("down", NamedKey::Down),
    ("home", NamedKey::Home),
    ("end", NamedKey::End),
    ("pageup", NamedKey::PageUp),
    ("pgup", NamedKey::PageUp),
    ("pagedown", NamedKey::PageDown),
    ("pgdn", NamedKey::PageDown),
    ("pgdown", NamedKey::PageDown),
    ("enter", NamedKey::Enter),
    ("return", NamedKey::Enter),
    ("escape", NamedKey::Escape),
    ("esc", NamedKey::Escape),
    ("tab", NamedKey::Tab),
    ("space", NamedKey::Space),
    ("backspace", NamedKey::Backspace),
    ("delete", NamedKey::Delete),
    ("del", NamedKey::Delete),
    ("insert", NamedKey::Insert),
    ("ins", NamedKey::Insert),
];

/// Characters spelled as words so that `+` can separate chord parts.
const SPELLED: &[(&str, char)] = &[
    ("plus", '+'),
    ("minus", '-'),
    // NeeView names the comma key as .NET does, because a shortcut list uses
    // the comma itself as its separator.
    ("oemcomma", ','),
];

fn modifier(text: &str) -> Option<fn(&mut Modifiers) -> &mut bool> {
    match text {
        "ctrl" | "control" => Some(|m| &mut m.ctrl),
        "alt" | "option" | "opt" => Some(|m| &mut m.alt),
        "shift" => Some(|m| &mut m.shift),
        "meta" | "cmd" | "command" | "super" | "win" | "windows" => Some(|m| &mut m.meta),
        _ => None,
    }
}

impl Key {
    /// Read a key name as the window system reports it (`left`, `enter`, `a`,
    /// `f5`) or as a user writes it (`Left`, `Return`, `PgUp`, `Plus`).
    pub fn parse(text: &str) -> Result<Self, ChordError> {
        let lower = text.to_lowercase();
        if let Some((_, key)) = NAMED.iter().find(|(name, _)| *name == lower) {
            return Ok(Key::Named(*key));
        }
        if let Some((_, ch)) = SPELLED.iter().find(|(name, _)| *name == lower) {
            return Ok(Key::Char(*ch));
        }
        if let Some(number) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
            && (1..=24).contains(&number)
        {
            return Ok(Key::Named(NamedKey::Function(number)));
        }
        let mut chars = lower.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) if !ch.is_control() && !ch.is_whitespace() => Ok(Key::Char(ch)),
            _ => Err(ChordError::UnknownKey(text.to_owned())),
        }
    }
}

impl Chord {
    /// A chord from the window system's event: modifier flags and a key name.
    pub fn from_event(modifiers: Modifiers, key: &str) -> Result<Self, ChordError> {
        Ok(Self {
            modifiers,
            key: Key::parse(key)?,
        })
    }

    /// Whether the chord types text: a character or space with no Ctrl, Alt or
    /// Meta. A focused text input consumes these before any binding sees them.
    pub fn is_text_entry(&self) -> bool {
        let Modifiers {
            ctrl, alt, meta, ..
        } = self.modifiers;
        !(ctrl || alt || meta) && matches!(self.key, Key::Char(_) | Key::Named(NamedKey::Space))
    }

    /// Whether a text field uses this chord itself: typing, and every key that
    /// moves the caret or edits, with or without Ctrl or Shift.
    pub fn leaves_to_text(&self) -> bool {
        self.is_text_entry()
            || matches!(
                self.key,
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
}

impl FromStr for Chord {
    type Err = ChordError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        if parts.iter().any(|part| part.is_empty()) {
            return Err(ChordError::Empty(text.to_owned()));
        }
        let (key, held) = parts
            .split_last()
            .ok_or_else(|| ChordError::Empty(text.to_owned()))?;
        let mut modifiers = Modifiers::default();
        for part in held {
            let lower = part.to_lowercase();
            let slot =
                modifier(&lower).ok_or_else(|| ChordError::UnknownKey((*part).to_owned()))?;
            let flag = slot(&mut modifiers);
            if *flag {
                return Err(ChordError::DuplicateModifier((*part).to_owned()));
            }
            *flag = true;
        }
        if modifier(&key.to_lowercase()).is_some() {
            return Err(ChordError::MissingKey(text.to_owned()));
        }
        Ok(Self {
            modifiers,
            key: Key::parse(key)?,
        })
    }
}

impl fmt::Display for NamedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            NamedKey::Left => "Left",
            NamedKey::Right => "Right",
            NamedKey::Up => "Up",
            NamedKey::Down => "Down",
            NamedKey::Home => "Home",
            NamedKey::End => "End",
            NamedKey::PageUp => "PageUp",
            NamedKey::PageDown => "PageDown",
            NamedKey::Enter => "Enter",
            NamedKey::Escape => "Escape",
            NamedKey::Tab => "Tab",
            NamedKey::Space => "Space",
            NamedKey::Backspace => "Backspace",
            NamedKey::Delete => "Delete",
            NamedKey::Insert => "Insert",
            NamedKey::Function(number) => return write!(f, "F{number}"),
        };
        f.write_str(name)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Named(key) => key.fmt(f),
            Key::Char('+') => f.write_str("Plus"),
            Key::Char('-') => f.write_str("Minus"),
            Key::Char(',') => f.write_str("OemComma"),
            Key::Char(ch) => write!(f, "{ch}"),
        }
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Modifiers {
            ctrl,
            alt,
            shift,
            meta,
        } = self.modifiers;
        for (held, name) in [
            (ctrl, "Ctrl"),
            (alt, "Alt"),
            (shift, "Shift"),
            (meta, "Meta"),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        self.key.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        text.parse().unwrap()
    }

    #[test]
    fn every_spelling_of_a_chord_prints_in_one_canonical_form() {
        let canonical = "Ctrl+Alt+Shift+Meta+Right";
        for spelling in [
            "ctrl+alt+shift+meta+right",
            "Meta+Shift+Alt+Control+Right",
            "Cmd+Option+Shift+Ctrl+Right",
            " Super + Opt + Shift + Ctrl + RIGHT ",
        ] {
            assert_eq!(chord(spelling).to_string(), canonical, "{spelling}");
        }
    }

    #[test]
    fn letters_are_lower_case_and_shift_is_a_modifier_not_a_case() {
        assert_eq!(chord("Shift+A"), chord("shift+a"));
        assert_eq!(chord("Shift+A").to_string(), "Shift+a");
    }

    #[test]
    fn key_aliases_resolve_to_one_named_key() {
        for (alias, expected) in [
            ("Esc", "Escape"),
            ("Return", "Enter"),
            ("Del", "Delete"),
            ("Ins", "Insert"),
            ("PgUp", "PageUp"),
            ("PgDn", "PageDown"),
            ("pgdown", "PageDown"),
        ] {
            assert_eq!(chord(alias).to_string(), expected, "{alias}");
        }
    }

    #[test]
    fn function_keys_run_from_f1_to_f24() {
        assert_eq!(chord("F6").key, Key::Named(NamedKey::Function(6)));
        assert_eq!(chord("shift+f24").to_string(), "Shift+F24");
        assert_eq!(Key::parse("f25"), Err(ChordError::UnknownKey("f25".into())));
        assert_eq!(Key::parse("f0"), Err(ChordError::UnknownKey("f0".into())));
    }

    #[test]
    fn plus_minus_and_comma_are_spelled_as_words() {
        assert_eq!(chord("Ctrl+OemComma").key, Key::Char(','));
        assert_eq!(chord("Ctrl+OemComma").to_string(), "Ctrl+OemComma");
        assert_eq!(chord("Ctrl+Plus").key, Key::Char('+'));
        assert_eq!(chord("Ctrl+Plus").to_string(), "Ctrl+Plus");
        assert_eq!(chord("Ctrl+Minus").to_string(), "Ctrl+Minus");
        assert_eq!(chord("Ctrl+-").to_string(), "Ctrl+Minus");
    }

    #[test]
    fn canonical_text_parses_back_to_the_same_chord() {
        for text in [
            "Ctrl+Shift+Right",
            "F6",
            "Shift+F6",
            "Alt+Enter",
            "a",
            "Meta+k",
            "Ctrl+Plus",
        ] {
            assert_eq!(
                chord(text).to_string().parse::<Chord>().unwrap(),
                chord(text)
            );
        }
    }

    #[test]
    fn events_use_the_names_the_window_system_reports() {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            Chord::from_event(shift, "left").unwrap().to_string(),
            "Shift+Left"
        );
        assert_eq!(
            Chord::from_event(Modifiers::default(), "あ")
                .unwrap()
                .to_string(),
            "あ"
        );
        assert_eq!(
            Chord::from_event(Modifiers::default(), "no-such-key"),
            Err(ChordError::UnknownKey("no-such-key".into()))
        );
    }

    #[test]
    fn malformed_text_is_rejected_with_the_reason() {
        assert_eq!("".parse::<Chord>(), Err(ChordError::Empty(String::new())));
        assert_eq!(
            "ctrl+".parse::<Chord>(),
            Err(ChordError::Empty("ctrl+".into()))
        );
        assert_eq!(
            "ctrl+shift".parse::<Chord>(),
            Err(ChordError::MissingKey("ctrl+shift".into()))
        );
        assert_eq!(
            "ctrl+ctrl+a".parse::<Chord>(),
            Err(ChordError::DuplicateModifier("ctrl".into()))
        );
        assert_eq!(
            "hyper+a".parse::<Chord>(),
            Err(ChordError::UnknownKey("hyper".into()))
        );
        assert_eq!(
            "ctrl+ab".parse::<Chord>(),
            Err(ChordError::UnknownKey("ab".into()))
        );
        for error in [
            ChordError::Empty("x".into()),
            ChordError::MissingKey("x".into()),
        ] {
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn only_unmodified_characters_and_space_are_text_entry() {
        assert!(chord("a").is_text_entry());
        assert!(chord("Shift+a").is_text_entry());
        assert!(chord("Space").is_text_entry());
        assert!(chord("あ").is_text_entry());
        for not_text in [
            "Ctrl+a",
            "Alt+a",
            "Meta+a",
            "Left",
            "Enter",
            "F6",
            "Backspace",
        ] {
            assert!(!chord(not_text).is_text_entry(), "{not_text}");
        }
    }

    #[test]
    fn control_characters_and_spaces_are_not_keys() {
        assert!(Key::parse("\u{7}").is_err());
        assert!(Key::parse(" ").is_err());
    }
}
