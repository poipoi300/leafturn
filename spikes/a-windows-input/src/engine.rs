//! A scripted input-method engine for the X11 (XIM) half of the IME scenario.
//!
//! No real engine such as fcitx5 or ibus is installed on the test machine, so
//! the probe ships a stand-in server that speaks XIM and turns key presses into
//! a fixed Japanese composition. Which keys do what is decided here, in plain
//! code, so the server binary is only protocol glue.

/// The reading shown while composing.
pub const READING: &str = "にほん";
/// What Enter commits.
pub const CANDIDATE: &str = "日本";
/// X keycode of Enter (evdev 28 plus the X offset of 8).
pub const KEY_ENTER: u8 = 36;
/// X keycode of Escape.
pub const KEY_ESCAPE: u8 = 9;

/// What the engine asks the XIM server to do for a key press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Show this preedit text; an empty string clears the preedit.
    Preedit(String),
    /// Insert this text and end the composition.
    Commit(String),
}

/// The state of one composition.
#[derive(Clone, Debug, Default)]
pub struct Engine {
    shown: usize,
}

impl Engine {
    /// An engine with nothing composed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Handle a key press. Returns the actions and whether the key was
    /// consumed; an unconsumed key goes on to the client as ordinary input.
    ///
    /// Any other key extends the reading by one character (wrapping after the
    /// whole reading), Enter commits the candidate, and Escape cancels.
    pub fn key(&mut self, keycode: u8) -> (Vec<Action>, bool) {
        let composing = self.shown > 0;
        match keycode {
            KEY_ENTER if composing => {
                self.shown = 0;
                (
                    vec![
                        Action::Preedit(String::new()),
                        Action::Commit(CANDIDATE.into()),
                    ],
                    true,
                )
            }
            KEY_ESCAPE if composing => {
                self.shown = 0;
                (vec![Action::Preedit(String::new())], true)
            }
            KEY_ENTER | KEY_ESCAPE => (Vec::new(), false),
            _ => {
                let length = READING.chars().count();
                self.shown = self.shown % length + 1;
                let preedit = READING.chars().take(self.shown).collect();
                (vec![Action::Preedit(preedit)], true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preedit(text: &str) -> Action {
        Action::Preedit(text.into())
    }

    #[test]
    fn letters_grow_the_reading_one_character_at_a_time() {
        let mut engine = Engine::new();
        assert_eq!(engine.key(57), (vec![preedit("に")], true));
        assert_eq!(engine.key(43), (vec![preedit("にほ")], true));
        assert_eq!(engine.key(32), (vec![preedit("にほん")], true));
    }

    #[test]
    fn the_reading_wraps_after_its_last_character() {
        let mut engine = Engine::new();
        for _ in 0..3 {
            engine.key(40);
        }
        assert_eq!(engine.key(40), (vec![preedit("に")], true));
    }

    #[test]
    fn enter_clears_the_preedit_then_commits_the_candidate() {
        let mut engine = Engine::new();
        engine.key(40);
        let (actions, consumed) = engine.key(KEY_ENTER);
        assert_eq!(actions, vec![preedit(""), Action::Commit("日本".into())]);
        assert!(consumed);
    }

    #[test]
    fn escape_cancels_without_committing() {
        let mut engine = Engine::new();
        engine.key(40);
        engine.key(40);
        assert_eq!(engine.key(KEY_ESCAPE), (vec![preedit("")], true));
        assert_eq!(engine.key(40), (vec![preedit("に")], true));
    }

    #[test]
    fn enter_and_escape_pass_through_when_nothing_is_composing() {
        let mut engine = Engine::new();
        assert_eq!(engine.key(KEY_ENTER), (Vec::new(), false));
        assert_eq!(engine.key(KEY_ESCAPE), (Vec::new(), false));
    }
}
