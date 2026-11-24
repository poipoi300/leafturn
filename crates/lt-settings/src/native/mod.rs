//! Leafturn's versioned native reader settings.

pub mod catalog;
mod schema;
pub(crate) mod store;

use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy},
    notice::ShowMessageStyle,
    reading::PageEndAction,
    view_transform::TransformPreferences,
};
use lt_theme::{BackgroundMode, CanvasColors, ThemeType};

pub use schema::{DecodeError, EncodeError, SettingIssue};
pub use store::{LoadError, LoadOutcome, SaveError, SettingsFile, UnreadableSettings};

/// The persisted reader configuration.
#[derive(Clone, Debug, PartialEq)]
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
    /// The colours of the Black and White canvases, and how strongly Auto
    /// follows the page.
    pub canvas: CanvasColors,
    /// `Performance.IsLoadingPageVisible`: whether a page with nothing to
    /// show gets a placeholder. Upstream's default is on.
    pub loading_page_visible: bool,
    /// `Notice.NowLoadingShowMessageStyle`: how that placeholder looks.
    pub loading_style: ShowMessageStyle,
    /// Whether reading memory and history are written.
    pub history: HistorySettings,
    /// The filmstrip's thumbnail size.
    pub film_strip: FilmStripSettings,
}

/// NeeView's `Config.FilmStrip`, narrowed to what the reader honours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmStripSettings {
    /// `FilmStrip.ImageWidth`: the side of the square each filmstrip
    /// thumbnail fits in, in logical pixels, from 32 to 512.
    pub image_width: f64,
}

impl Default for FilmStripSettings {
    /// NeeView 46.3's `FilmStripConfig` initialiser.
    fn default() -> Self {
        Self { image_width: 96.0 }
    }
}

/// NeeView's `Config.History`, narrowed to what the reader honours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistorySettings {
    /// `History.IsSaveHistory`: write reading memory and history. Turning it
    /// off stops the writes; memory already saved still resumes books.
    pub is_save_history: bool,
}

impl Default for HistorySettings {
    /// NeeView 46.3's `HistoryConfig` initialiser.
    fn default() -> Self {
        Self {
            is_save_history: true,
        }
    }
}

impl Default for NativeSettings {
    fn default() -> Self {
        Self {
            current_book: BookSetting::default(),
            default_book: BookSetting::default(),
            book_policy: BookSettingPolicy::default(),
            page_end_action: PageEndAction::default(),
            view_transforms: TransformPreferences::default(),
            theme: ThemeType::default(),
            background: BackgroundMode::default(),
            canvas: CanvasColors::default(),
            loading_page_visible: true,
            loading_style: ShowMessageStyle::default(),
            history: HistorySettings::default(),
            film_strip: FilmStripSettings::default(),
        }
    }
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
