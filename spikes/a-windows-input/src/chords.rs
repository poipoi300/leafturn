//! The UI boundary for keys: GPUI keystrokes in, `lt-input` chords out.

use gpui_kit::{Keystroke, Modifiers};
use lt_input::{Chord, ChordError, Modifiers as ChordModifiers};

/// Translate a GPUI keystroke into the canonical chord.
pub fn chord_from_keystroke(keystroke: &Keystroke) -> Result<Chord, ChordError> {
    let Modifiers {
        control,
        alt,
        shift,
        platform,
        ..
    } = keystroke.modifiers;
    let modifiers = ChordModifiers {
        ctrl: control,
        alt,
        shift,
        meta: platform,
    };
    Chord::from_event(modifiers, &keystroke.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &'static str) -> String {
        let keystroke = Keystroke::parse(text).unwrap();
        chord_from_keystroke(&keystroke).unwrap().to_string()
    }

    #[test]
    fn keystrokes_become_canonical_chords() {
        assert_eq!(chord("ctrl-shift-right"), "Ctrl+Shift+Right");
        assert_eq!(chord("f6"), "F6");
        assert_eq!(chord("cmd-k"), "Meta+k");
        assert_eq!(chord("alt-enter"), "Alt+Enter");
        assert_eq!(chord("a"), "a");
    }

    #[test]
    fn an_unnameable_key_is_an_error_not_a_guess() {
        let keystroke = Keystroke {
            key: "dead-circumflex".into(),
            ..Keystroke::parse("a").unwrap()
        };
        assert!(chord_from_keystroke(&keystroke).is_err());
    }
}
