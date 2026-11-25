//! Input-method composition in a text field.
//!
//! A native input method (fcitx5, ibus, macOS Japanese input, Microsoft IME)
//! types into a field in two steps. It shows a *preedit*, text the field marks
//! and the user has not accepted, and then either commits it or cancels it.
//! The window system delivers that as four operations: replace and mark
//! (every preedit update, and an empty one for a cancel), replace (commit),
//! unmark (commit in place) and a loss of focus.
//!
//! [`Composition`] is the contract a field must meet. It holds the text the
//! field has accepted, the query, apart from the marked preedit. A commit
//! lands once and clears the mark. A cancel, an empty preedit or a loss of
//! focus clears the mark and leaves the query as it was. While the mark is
//! up the input method owns the keyboard, so [`Composition::context`] says
//! [`Context::Composing`] and the router lets no key through to a binding.

use crate::router::Context;

/// What the window system's input method did to the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ime<'a> {
    /// Replace the marked text with a new preedit. Empty text ends the
    /// composition without inserting anything, which is how an engine cancels.
    Preedit(&'a str),
    /// Replace the marked text with the accepted text.
    Commit(&'a str),
    /// Accept the marked text where it stands.
    Unmark,
    /// The engine cancelled, for example on Escape.
    Cancel,
}

/// A field's accepted text and the preedit marked beside it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Composition {
    accepted: String,
    marked: Option<String>,
}

impl Composition {
    /// An empty field with no composition.
    pub fn new() -> Self {
        Self::default()
    }

    /// A field holding accepted `text`.
    pub fn with_text(text: impl Into<String>) -> Self {
        Self {
            accepted: text.into(),
            marked: None,
        }
    }

    /// What the input method did.
    pub fn apply(&mut self, ime: Ime<'_>) {
        match ime {
            Ime::Preedit("") => self.marked = None,
            Ime::Preedit(text) => self.marked = Some(text.to_owned()),
            Ime::Commit(text) => {
                self.marked = None;
                self.accepted.push_str(text);
            }
            Ime::Unmark => {
                if let Some(marked) = self.marked.take() {
                    self.accepted.push_str(&marked);
                }
            }
            Ime::Cancel => self.marked = None,
        }
    }

    /// A keystroke carried text. The window system delivers some commits
    /// that way: Wayland sends a one-character commit as a plain keystroke,
    /// and a dead key or Compose sequence arrives as the finished character,
    /// both while the preedit is still marked. The text is the commit, so it
    /// replaces the preedit once. The chords an engine reads are not text:
    /// the router never lets them reach the field.
    pub fn typed(&mut self, text: &str) {
        self.apply(Ime::Commit(text));
    }

    /// The field lost focus. An unfinished composition is cancelled: the
    /// preedit was never accepted, and no other field may inherit it.
    pub fn lose_focus(&mut self) {
        self.marked = None;
    }

    /// The accepted text, which is what a search or a setting reads. It never
    /// holds a preedit.
    pub fn query(&self) -> &str {
        &self.accepted
    }

    /// The preedit, if a composition is open.
    pub fn marked(&self) -> Option<&str> {
        self.marked.as_deref()
    }

    /// What the field shows: the accepted text and the preedit after it.
    pub fn display(&self) -> String {
        format!("{}{}", self.accepted, self.marked.as_deref().unwrap_or(""))
    }

    /// Whether a composition is open.
    pub const fn composing(&self) -> bool {
        self.marked.is_some()
    }

    /// Where the field's keys go: to the input method while it composes, to
    /// the field otherwise.
    pub const fn context(&self) -> Context {
        if self.composing() {
            Context::Composing
        } else {
            Context::TextInput
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preedit_updates_replace_each_other_and_stay_out_of_the_query() {
        let mut field = Composition::with_text("ab");
        field.apply(Ime::Preedit("に"));
        field.apply(Ime::Preedit("にほ"));
        assert_eq!(field.marked(), Some("にほ"));
        assert_eq!(field.query(), "ab");
        assert_eq!(field.display(), "abにほ");
        assert_eq!(field.context(), Context::Composing);
    }

    #[test]
    fn unmark_accepts_the_preedit_in_place() {
        let mut field = Composition::new();
        field.apply(Ime::Preedit("かな"));
        field.apply(Ime::Unmark);
        assert_eq!((field.query(), field.marked()), ("かな", None));
        field.apply(Ime::Unmark);
        assert_eq!(field.query(), "かな", "nothing marked, nothing accepted");
    }

    #[test]
    fn every_way_to_cancel_leaves_the_query_alone() {
        for cancel in [Ime::Cancel, Ime::Preedit("")] {
            let mut field = Composition::with_text("x");
            field.apply(Ime::Preedit("かな"));
            field.apply(cancel);
            assert_eq!((field.query(), field.marked()), ("x", None), "{cancel:?}");
            assert_eq!(field.context(), Context::TextInput);
        }
        let mut field = Composition::with_text("x");
        field.apply(Ime::Preedit("かな"));
        field.lose_focus();
        assert_eq!((field.query(), field.marked()), ("x", None));
    }

    #[test]
    fn a_commit_without_a_preedit_still_lands_once() {
        let mut field = Composition::new();
        field.apply(Ime::Commit("日本"));
        assert_eq!(field.query(), "日本");
    }

    #[test]
    fn text_delivered_as_a_keystroke_is_the_commit_and_lands_once() {
        let mut field = Composition::new();
        field.typed("a");
        field.apply(Ime::Preedit("^"));
        field.typed("ê");
        assert_eq!((field.query(), field.marked()), ("aê", None));
        assert_eq!(field.display(), "aê");
    }
}
