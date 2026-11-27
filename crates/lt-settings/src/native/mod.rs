//! Leafturn's versioned native reader settings.

pub mod catalog;
mod effects;
mod schema;
pub(crate) mod store;

use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy},
    effect::EffectProfiles,
    notice::ShowMessageStyle,
    reading::PageEndAction,
    slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction},
    view_transform::TransformPreferences,
};
use std::path::PathBuf;

use lt_theme::{BackgroundMode, CanvasColors, Density, OptIn, ThemeType};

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
    /// The colours of the Black, White and Custom canvases, and how strongly
    /// Auto follows the page.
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
    /// Whether the page slider is shown and how it behaves.
    pub slider: SliderSettings,
    /// `EffectProfiles`: every effect profile. The current book's
    /// `EffectProfileId` selects the one whose effects show, and the
    /// Effects panel edits that profile in place.
    pub effect_profiles: EffectProfiles,
    /// How dense the chrome is, and the look pack the reader wears.
    pub look: LookSettings,
}

/// Leafturn's `Look` table: the density preset and the look pack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookSettings {
    /// `Look.Density`: how large the chrome and its pointer targets are.
    pub density: Density,
    /// `Look.Pack`: the look pack folder, if any.
    pub pack: Option<PathBuf>,
    /// `Look.ApplyLayout` and `Look.ApplyKeymap`: what of the pack's
    /// behaviour the reader may use. Both are off until the user turns them
    /// on.
    pub opt_in: OptIn,
}

/// NeeView's `Config.Slider`, narrowed to what the reader honours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderSettings {
    /// `Slider.IsEnabled`: whether the slider is shown. The reader's
    /// `panel.page-slider.toggle` changes and saves it.
    pub is_enabled: bool,
    /// `Slider.Thickness`: the height of the slider's track in logical
    /// pixels, from 15 to 50. The bar and the thumb grow with it.
    pub thickness: f64,
    /// `Slider.SliderIndexLayout`: where the page number stands.
    pub index_layout: SliderIndexLayout,
    /// `Slider.SliderDirection`: which end of the track is the first page.
    pub direction: SliderDirection,
    /// `Slider.IsSyncPageMode`: whether dragging the thumb moves in whole
    /// spreads while the book shows two pages.
    pub is_sync_page_mode: bool,
    /// `Slider.MouseWheelAction`: what the wheel does over the slider.
    pub mouse_wheel_action: SliderMouseWheelAction,
    /// `Slider.IsSliderLinkedFilmStrip`: while the filmstrip is shown, a drag
    /// moves only the strip and the page changes when the pointer is let go.
    pub is_linked_film_strip: bool,
    /// `Slider.IsHidePageSlider`: the slider lies over the page and shows
    /// only while the pointer is at the bottom edge. The reader's
    /// `panel.page-slider.hide-toggle` changes and saves it.
    pub is_hide_page_slider: bool,
    /// `Slider.IsHidePageSliderInAutoHideMode`: the slider lies over the page
    /// in the same way while the window is in auto-hide mode, which a
    /// fullscreen window is by default.
    pub is_hide_page_slider_in_auto_hide_mode: bool,
    /// `Slider.Opacity`: the opacity of the slider's background while it lies
    /// over the page, from 0 to 1. A docked slider is always opaque.
    pub opacity: f64,
}

impl Default for SliderSettings {
    /// NeeView 46.3's `SliderConfig` initialiser.
    fn default() -> Self {
        Self {
            is_enabled: true,
            thickness: 25.0,
            index_layout: SliderIndexLayout::default(),
            direction: SliderDirection::default(),
            is_sync_page_mode: false,
            mouse_wheel_action: SliderMouseWheelAction::default(),
            is_linked_film_strip: true,
            is_hide_page_slider: false,
            is_hide_page_slider_in_auto_hide_mode: true,
            opacity: 1.0,
        }
    }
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
            slider: SliderSettings::default(),
            effect_profiles: EffectProfiles::default(),
            look: LookSettings::default(),
        }
    }
}

impl NativeSettings {
    /// Reads a `settings.toml` document the way [`SettingsFile::load`] reads
    /// each file it opens, without touching the file system.
    ///
    /// # Errors
    ///
    /// Returns the syntax, schema version or validation failure.
    pub fn from_toml(text: &str) -> Result<Self, DecodeError> {
        schema::decode(text)
    }

    /// The sparse, versioned document [`SettingsFile::save`] writes.
    ///
    /// # Errors
    ///
    /// Returns the value that could not be read back, or the serializer's
    /// failure.
    pub fn to_toml(&self) -> Result<String, EncodeError> {
        schema::encode(self)
    }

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
