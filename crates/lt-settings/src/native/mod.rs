//! Leafturn's versioned native reader settings.

pub mod catalog;
mod schema;
mod store;

use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy},
    reading::PageEndAction,
    view_transform::TransformPreferences,
};
use lt_theme::{BackgroundMode, ThemeType};

pub use schema::{DecodeError, EncodeError, SettingIssue};
pub use store::{LoadError, LoadOutcome, SaveError, SettingsFile, UnreadableSettings};

/// The persisted reader configuration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NativeSettings {
    /// Values from the current or most recently opened book. This is the
    /// source for Continue.
    pub current_book: BookSetting,
    /// Configured template used by Default and restore-or-default policies.
    pub default_book: BookSetting,
    /// Per-field selection policy applied when a book opens.
    pub book_policy: BookSettingPolicy,
    /// What a turn past either end of the book does.
    pub page_end_action: PageEndAction,
    /// Rotation, flip and retention preferences shared by books.
    pub view_transforms: TransformPreferences,
    /// The reader theme, or the OS appearance it follows.
    pub theme: ThemeType,
    /// The canvas behind the pages.
    pub background: BackgroundMode,
}

impl NativeSettings {
    /// Resolves settings for a normal book open before ordering and layout.
    ///
    /// Supply the settings remembered for the target book, if any. A book
    /// consisting entirely of folders can request recursion when unremembered.
    #[must_use]
    pub fn settings_for_open(
        &self,
        remembered: Option<&BookSetting>,
        default_recursive: bool,
    ) -> BookSetting {
        self.book_policy.mix(
            &self.default_book,
            &self.current_book,
            remembered,
            default_recursive,
        )
    }
}
