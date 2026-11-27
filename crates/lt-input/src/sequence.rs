//! Key sequences: chords pressed one after another, such as `Ctrl+K I`.
//!
//! The first chord of a bound sequence is a prefix. After it the router
//! waits for the next chord, the which-key overlay lists what can follow,
//! and the binding inspector spells the whole sequence. Chords print as
//! [`Chord`] prints them, separated by single spaces. Spaces around `+`
//! belong to one chord, so `Ctrl + K  I` is the same sequence as `Ctrl+K I`.

use std::{cmp::Ordering, fmt, str::FromStr, time::Duration};

use crate::chord::{Chord, ChordError, Key, Modifiers, NamedKey};

/// The most chords a sequence holds.
pub const MAX_CHORDS: usize = 4;

/// How long the router waits for the next chord of a sequence before it
/// forgets the chords so far.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// Fills the places a short sequence leaves empty, so equal sequences are
/// equal arrays and hash alike.
const UNUSED: Chord = Chord {
    modifiers: Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    },
    key: Key::Char('\0'),
};

/// One to [`MAX_CHORDS`] chords in the order they are pressed. A binding uses
/// two or more; one chord alone is the prefix the router waits after.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeySequence {
    chords: [Chord; MAX_CHORDS],
    len: u8,
}

/// Why chords are not a key sequence a binding can use.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SequenceError {
    /// A chord did not parse.
    #[error(transparent)]
    Chord(#[from] ChordError),
    /// No chord at all.
    #[error("a key sequence needs a chord")]
    Empty,
    /// More chords than [`MAX_CHORDS`].
    #[error("a key sequence holds at most {MAX_CHORDS} chords: {0:?}")]
    TooLong(String),
    /// Escape after the first chord, where it cancels the sequence instead.
    #[error("{0} cannot continue a key sequence, because Escape cancels one")]
    Escape(String),
    /// Two bindings share the sequence, or one is the start of another, so
    /// the router could not tell when it is complete.
    #[error("{0} is also bound, or starts another bound sequence")]
    Ambiguous(String),
}

impl KeySequence {
    /// The sequence of `chords`.
    ///
    /// # Errors
    ///
    /// Refuses no chords and more than [`MAX_CHORDS`].
    pub fn new(chords: &[Chord]) -> Result<Self, SequenceError> {
        if chords.is_empty() {
            return Err(SequenceError::Empty);
        }
        if chords.len() > MAX_CHORDS {
            let spelled: Vec<String> = chords.iter().map(ToString::to_string).collect();
            return Err(SequenceError::TooLong(spelled.join(" ")));
        }
        let mut array = [UNUSED; MAX_CHORDS];
        array[..chords.len()].copy_from_slice(chords);
        Ok(Self {
            chords: array,
            len: u8::try_from(chords.len()).expect("at most four chords"),
        })
    }

    /// The one-chord sequence the router starts with.
    #[must_use]
    pub fn single(chord: Chord) -> Self {
        Self::new(&[chord]).expect("one chord is a sequence")
    }

    /// The chords, first pressed first.
    pub fn chords(&self) -> &[Chord] {
        &self.chords[..usize::from(self.len)]
    }

    /// The chord the sequence starts with.
    #[must_use]
    pub const fn first(&self) -> Chord {
        self.chords[0]
    }

    /// Whether the sequence begins with `prefix`, or is it.
    pub fn starts_with(&self, prefix: &[Chord]) -> bool {
        self.chords().starts_with(prefix)
    }

    /// The sequence with `chord` pressed after it, unless it is full.
    #[must_use]
    pub fn then(self, chord: Chord) -> Option<Self> {
        let len = usize::from(self.len);
        (len < MAX_CHORDS).then(|| {
            let mut next = self;
            next.chords[len] = chord;
            next.len += 1;
            next
        })
    }

    /// Checks what a binding needs beyond the grammar: two chords at least,
    /// and no Escape after the first.
    ///
    /// # Errors
    ///
    /// Says what is wrong.
    pub fn bindable(self) -> Result<Self, SequenceError> {
        if self.chords().len() < 2 {
            return Err(SequenceError::Empty);
        }
        if let Some(escape) = self.chords()[1..].iter().find(|chord| is_escape(chord)) {
            return Err(SequenceError::Escape(escape.to_string()));
        }
        Ok(self)
    }
}

/// Plain Escape, which cancels a sequence that is waiting.
pub(crate) fn is_escape(chord: &Chord) -> bool {
    chord.key == Key::Named(NamedKey::Escape) && chord.modifiers == Modifiers::default()
}

/// The chord spellings in `text`, one per chord. Spaces around `+` join the
/// parts of one chord; other spaces separate chords.
pub(crate) fn split(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut space = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        let joins = ch == '+' || current.ends_with('+');
        if space && !joins && !current.is_empty() {
            parts.push(std::mem::take(&mut current));
        }
        space = false;
        current.push(ch);
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

impl Ord for KeySequence {
    /// Chord by chord, and a prefix before the sequences that extend it, so
    /// the sequences under a prefix sit together in a sorted map.
    fn cmp(&self, other: &Self) -> Ordering {
        self.chords().cmp(other.chords())
    }
}

impl PartialOrd for KeySequence {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl FromStr for KeySequence {
    type Err = SequenceError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let chords = split(text)
            .iter()
            .map(|part| part.parse::<Chord>())
            .collect::<Result<Vec<Chord>, ChordError>>()?;
        if chords.len() > MAX_CHORDS {
            return Err(SequenceError::TooLong(text.trim().to_owned()));
        }
        Self::new(&chords)
    }
}

impl fmt::Display for KeySequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, chord) in self.chords().iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            chord.fmt(f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequence(text: &str) -> KeySequence {
        text.parse().unwrap()
    }

    fn chord(text: &str) -> Chord {
        text.parse().unwrap()
    }

    #[test]
    fn spaces_separate_chords_and_spaces_around_plus_join_them() {
        assert_eq!(sequence("Ctrl+K I").to_string(), "Ctrl+k i");
        assert_eq!(sequence(" ctrl + k   I ").to_string(), "Ctrl+k i");
        assert_eq!(sequence("Ctrl +K Shift+ F6").to_string(), "Ctrl+k Shift+F6");
        assert_eq!(sequence("Ctrl+K I").chords(), [chord("Ctrl+K"), chord("i")]);
        assert_eq!(sequence("F6").chords(), [chord("F6")]);
        assert_eq!(split("Ctrl+Plus Minus"), ["Ctrl+Plus", "Minus"]);
        assert!(split("   ").is_empty());
    }

    #[test]
    fn canonical_text_parses_back_and_bad_text_says_why() {
        for text in ["Ctrl+k i", "Ctrl+Shift+p Alt+F4 a b", "g g"] {
            assert_eq!(sequence(text).to_string(), text);
            assert_eq!(sequence(&sequence(text).to_string()), sequence(text));
        }
        assert_eq!("".parse::<KeySequence>(), Err(SequenceError::Empty));
        assert_eq!(
            "a b c d e".parse::<KeySequence>(),
            Err(SequenceError::TooLong("a b c d e".into()))
        );
        assert!(matches!(
            "Ctrl+K LeftClick".parse::<KeySequence>(),
            Err(SequenceError::Chord(ChordError::UnknownKey(_)))
        ));
        let long = [chord("a"); 5];
        assert_eq!(
            KeySequence::new(&long),
            Err(SequenceError::TooLong("a a a a a".into()))
        );
        for error in [
            SequenceError::Empty,
            SequenceError::TooLong("x".into()),
            SequenceError::Escape("Escape".into()),
            SequenceError::Ambiguous("x".into()),
        ] {
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn a_prefix_sorts_right_before_the_sequences_that_extend_it() {
        let mut sorted = [
            sequence("Ctrl+K O"),
            sequence("b"),
            sequence("Ctrl+K I"),
            sequence("Ctrl+K"),
            sequence("Ctrl+K I J"),
            sequence("a"),
        ];
        sorted.sort();
        let spelled: Vec<String> = sorted.iter().map(ToString::to_string).collect();
        assert_eq!(
            spelled,
            ["a", "b", "Ctrl+k", "Ctrl+k i", "Ctrl+k i j", "Ctrl+k o"]
        );
        assert_eq!(
            sequence("a").partial_cmp(&sequence("b")),
            Some(Ordering::Less)
        );
    }

    #[test]
    fn sequences_grow_by_one_chord_up_to_the_limit() {
        let start = KeySequence::single(chord("Ctrl+K"));
        assert_eq!(start.first(), chord("Ctrl+K"));
        let grown = start.then(chord("i")).unwrap();
        assert_eq!(grown, sequence("Ctrl+K I"));
        assert!(grown.starts_with(&[chord("Ctrl+K")]));
        assert!(grown.starts_with(grown.chords()));
        assert!(!grown.starts_with(&[chord("i")]));
        let full = sequence("a b c d");
        assert_eq!(full.then(chord("e")), None);
        // Unused places never make equal sequences differ.
        assert_eq!(sequence("a b").then(chord("c")), Some(sequence("a b c")));
    }

    #[test]
    fn a_binding_needs_two_chords_and_no_escape_to_continue() {
        assert_eq!(sequence("Ctrl+K I").bindable(), Ok(sequence("Ctrl+K I")));
        assert_eq!(sequence("Ctrl+K").bindable(), Err(SequenceError::Empty));
        assert_eq!(
            sequence("Ctrl+K Escape").bindable(),
            Err(SequenceError::Escape("Escape".into()))
        );
        // Escape with a modifier is an ordinary chord, and Escape may start one.
        assert!(sequence("Ctrl+K Shift+Escape").bindable().is_ok());
        assert!(sequence("Escape a").bindable().is_ok());
        assert!(is_escape(&chord("Esc")));
        assert!(!is_escape(&chord("Ctrl+Escape")));
    }
}
