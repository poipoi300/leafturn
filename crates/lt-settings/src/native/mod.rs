//! Leafturn's versioned native reader settings.

pub mod catalog;
mod schema;
pub(crate) mod store;

use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy},
    notice::ShowMessageStyle,
    reading::PageEndAction,
    slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction},
    slideshow::{DEFAULT_INTERVAL_SECS, SlideshowConfig, SlideshowDirection},
    strip::{DEFAULT_GAP, StripOrientation},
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
    /// Whether the page slider is shown and how it behaves.
    pub slider: SliderSettings,
    /// Continuous strip / panorama reading settings (`[Book]`).
    pub strip: StripSettings,
    /// `View.ShowScrollOverlapCue`: show a brief visual overlap band cue after
    /// an N-type smart-scroll step.
    pub scroll_overlap_cue: bool,
    /// Slideshow playback settings (`[SlideShow]`).
    pub slide_show: SlideShowSettings,
}

/// Continuous strip / panorama settings stored under `[Book]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripSettings {
    /// `Book.IsPanorama`: whether books open in continuous strip / panorama mode.
    pub is_panorama: bool,
    /// `Book.Orientation`: primary layout axis (`Horizontal` or `Vertical`).
    pub orientation: StripOrientation,
    /// `Book.StripGap`: inter-page gap in logical pixels, from 0 to 256.
    pub gap: f64,
}

impl Default for StripSettings {
    fn default() -> Self {
        Self {
            is_panorama: false,
            orientation: StripOrientation::Horizontal,
            gap: DEFAULT_GAP,
        }
    }
}

/// Slideshow playback settings stored under `[SlideShow]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlideShowSettings {
    /// `SlideShow.SlideShowInterval`: seconds between automatic advances (`0.5..=3600.0`).
    pub interval_secs: f64,
    /// `SlideShow.PageEndAction`: boundary behaviour during slideshow playback.
    pub page_end_action: PageEndAction,
    /// `SlideShow.Direction`: forward or backward automatic advancement.
    pub direction: SlideshowDirection,
    /// `SlideShow.PauseOnInteraction`: pause playback on manual user navigation.
    pub pause_on_interaction: bool,
}

impl Default for SlideShowSettings {
    /// NeeView 46.3's `SlideShowConfig` defaults (`5.0` s, `Loop`) plus
    /// Leafturn's forward direction and pause-on-interaction defaults.
    fn default() -> Self {
        Self {
            interval_secs: DEFAULT_INTERVAL_SECS,
            page_end_action: PageEndAction::Loop,
            direction: SlideshowDirection::Forward,
            pause_on_interaction: true,
        }
    }
}

impl SlideShowSettings {
    /// Converts persisted settings into the pure [`SlideshowConfig`] model.
    #[must_use]
    pub const fn to_config(self) -> SlideshowConfig {
        SlideshowConfig {
            interval_secs: self.interval_secs,
            loop_playback: matches!(
                self.page_end_action,
                PageEndAction::Loop | PageEndAction::SeamlessLoop
            ),
            direction: self.direction,
            pause_on_interaction: self.pause_on_interaction,
        }
    }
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
            strip: StripSettings::default(),
            scroll_overlap_cue: true,
            slide_show: SlideShowSettings::default(),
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
