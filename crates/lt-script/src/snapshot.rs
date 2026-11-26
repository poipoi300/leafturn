//! The reading state one callback reads, and the effects it proposes.
//!
//! The coordinator builds a [`Snapshot`] before each callback. The script
//! reads it through `nv` and never sees live reader state, so nothing it
//! reads moves while it runs. Member names follow NeeView 46.3's
//! `BookAccessor`, `PageAccessor` and `ViewPageAccessor` (MIT, commit
//! 686a433).

use std::collections::BTreeMap;
use std::sync::Arc;

use lt_command::Invocation;

use crate::script::Trigger;

/// A value a script reads or writes through the facade.
#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    /// A Luau boolean.
    Bool(bool),
    /// A finite Luau number.
    Number(f64),
    /// A Luau number with no fractional part, for an integer setting.
    Integer(i64),
    /// A Luau string; also an enumeration member's name.
    Text(String),
}

/// One setting and the values a script may give it. The variant is the
/// setting's type, so a value cannot disagree with it.
#[derive(Clone, Debug, PartialEq)]
pub enum Setting {
    /// A switch.
    Bool(bool),
    /// A real number.
    Number(f64),
    /// A whole number.
    Integer(i64),
    /// Free text.
    Text(String),
    /// One member of an enumeration, by name.
    Enum {
        /// The current member.
        value: &'static str,
        /// Every member, spelled as NeeView writes them.
        members: &'static [&'static str],
    },
}

impl Setting {
    /// The current value as a script reads it.
    pub fn value(&self) -> Scalar {
        match self {
            Self::Bool(value) => Scalar::Bool(*value),
            Self::Number(value) => Scalar::Number(*value),
            Self::Integer(value) => Scalar::Integer(*value),
            Self::Text(text) => Scalar::Text(text.clone()),
            Self::Enum { value, .. } => Scalar::Text((*value).to_owned()),
        }
    }
}

/// The settings a script reads under `nv.Config`, keyed by dotted path such
/// as `View.BaseScale`. A path's leading segments are its sections.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config(BTreeMap<String, Setting>);

impl Config {
    /// The setting at `path`, if there is one.
    pub fn get(&self, path: &str) -> Option<&Setting> {
        self.0.get(path)
    }

    /// Whether some setting lies under `path`.
    pub fn is_section(&self, path: &str) -> bool {
        let prefix = format!("{path}.");
        self.0
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(key, _)| key.starts_with(&prefix))
    }
}

impl FromIterator<(String, Setting)> for Config {
    fn from_iter<I: IntoIterator<Item = (String, Setting)>>(settings: I) -> Self {
        Self(settings.into_iter().collect())
    }
}

/// One page of the open book.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// Zero-based position in the book's current order, as upstream's `Index`.
    pub index: usize,
    /// The page's path; inside an archive, the archive path and the entry.
    pub path: String,
    /// The entry's full name within its archive or folder.
    pub raw_path: String,
    /// Size in bytes.
    pub size: u64,
    /// The page is itself a book, such as an archive inside an archive.
    pub is_book: bool,
}

/// A page on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewPage {
    /// The page shown.
    pub page: Page,
    /// The content's width in pixels before scaling.
    pub width: f64,
    /// The content's height in pixels before scaling.
    pub height: f64,
}

/// The open book.
#[derive(Clone, Debug, PartialEq)]
pub struct Book {
    /// The book's path.
    pub path: String,
    /// The book is a video file.
    pub is_media: bool,
    /// The book has no reading history.
    pub is_new: bool,
    /// The book is bookmarked.
    pub is_bookmarked: bool,
    /// Every page in the current order. Shared, because it rarely changes
    /// between callbacks.
    pub pages: Arc<[Page]>,
    /// The pages on screen, in display order.
    pub view_pages: Vec<ViewPage>,
}

/// The state one callback reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// The open book, if any. Without one, `nv.Book.Path` is nil and the
    /// page lists are empty, as upstream.
    pub book: Option<Book>,
    /// Settings scripts may read and, with the `config` grant, change.
    pub config: Arc<Config>,
}

/// One effect of a finished script, in the order the script proposed it.
#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    /// Change one setting.
    SetConfig {
        /// The setting's dotted path.
        path: String,
        /// The value, checked against the setting's type.
        value: Scalar,
    },
    /// Run a registered command.
    Execute(Invocation),
    /// Show an on-screen message.
    Message(String),
    /// Show a toast notification.
    Toast(String),
}

/// The ordered effects of one finished run, applied as a unit.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// What started the run.
    pub trigger: Trigger,
    /// Effects in proposal order.
    pub operations: Vec<Operation>,
}
