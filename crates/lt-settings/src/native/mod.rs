//! Leafturn's versioned native reader settings.

pub mod catalog;
pub(crate) mod effects;
pub(crate) mod schema;
pub(crate) mod store;

use lt_core::{
    archive_budget::NestedArchiveLimits,
    book_setting::{BookSetting, BookSettingPolicy},
    effect::EffectProfiles,
    loupe::{
        DEFAULT_LONG_BUTTON_DOWN_TIME_MS, DEFAULT_MAXIMUM_SCALE, DEFAULT_MINIMUM_SCALE,
        DEFAULT_SCALE, DEFAULT_SCALE_STEP, DEFAULT_SPEED, LongButtonDownMode, LoupeConfig,
    },
    notice::ShowMessageStyle,
    reading::PageEndAction,
    slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction},
    slideshow::{DEFAULT_INTERVAL_SECS, SlideshowConfig, SlideshowDirection},
    strip::{DEFAULT_GAP, StripOrientation},
    view_transform::TransformPreferences,
};
use std::path::{Path, PathBuf};

use lt_i18n::Language;
use lt_theme::{BackgroundMode, CanvasColors, Density, OptIn, ThemeType};

pub use schema::{DecodeError, EncodeError, SCHEMA_VERSION, SettingIssue};
pub use store::{LoadError, LoadOutcome, SaveError, SettingsFile, UnreadableSettings};

/// The persisted reader configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeSettings {
    /// The language of the reader interface.
    pub language: Language,
    /// Whether filename page order uses the interface language's collation.
    pub localized_filename_sort: bool,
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
    /// Cumulative ancestry budgets for nested books and archives (RFC 0161).
    pub nested_archive: NestedArchiveSettings,
    /// Magnifying glass (loupe) magnification, panning, indicator and reset rules.
    pub loupe: LoupeSettings,
    /// Long-press mouse button activation settings.
    pub mouse: MouseSettings,
    /// `EffectProfiles`: every effect profile. The current book's
    /// `EffectProfileId` selects the one whose effects show, and the
    /// Effects panel edits that profile in place.
    pub effect_profiles: EffectProfiles,
    /// How dense the chrome is, and the look pack the reader wears.
    pub look: LookSettings,
    /// Continuous strip / panorama reading settings (`[Book]`).
    pub strip: StripSettings,
    /// `View.ShowScrollOverlapCue`: show a brief visual overlap band cue after
    /// an N-type smart-scroll step.
    pub scroll_overlap_cue: bool,
    /// Slideshow playback settings (`[SlideShow]`).
    pub slide_show: SlideShowSettings,
    /// Which animated image containers play.
    pub image_standard: ImageStandardSettings,
    /// Whether SVG files open as pages.
    pub image_svg: ImageSvgSettings,
    /// PDF document archive settings (`[Archive.Pdf]`).
    pub pdf: PdfArchiveSettings,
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

/// NeeView's `Config.Loupe`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoupeSettings {
    /// `Loupe.IsLoupeCenter`: centre the point under the pointer on entry.
    pub is_loupe_center: bool,
    /// `Loupe.MinimumScale`: lowest magnification allowed.
    pub minimum_scale: f64,
    /// `Loupe.MaximumScale`: highest magnification allowed.
    pub maximum_scale: f64,
    /// `Loupe.DefaultScale`: starting magnification when loupe activates.
    pub default_scale: f64,
    /// `Loupe.ScaleStep`: magnification step per wheel notch or scale command.
    pub scale_step: f64,
    /// `Loupe.IsResetByRestart`: reset scale to `DefaultScale` each time loupe starts.
    pub is_reset_by_restart: bool,
    /// `Loupe.IsResetByPageChanged`: exit loupe when the visible page changes.
    pub is_reset_by_page_changed: bool,
    /// `Loupe.IsWheelScalingEnabled`: let the wheel scale loupe magnification.
    pub is_wheel_scaling_enabled: bool,
    /// `Loupe.Speed`: pointer movement multiplier while panning in loupe mode.
    pub speed: f64,
    /// `Loupe.IsEscapeKeyEnabled`: let Escape exit loupe mode.
    pub is_escape_key_enabled: bool,
    /// `Loupe.IsVisibleLoupeInfo`: show the `×` magnification indicator badge.
    pub is_visible_loupe_info: bool,
    /// `Loupe.IsBaseOnOriginal`: interpret magnification relative to original pixels.
    pub is_base_on_original: bool,
}

impl Default for LoupeSettings {
    /// NeeView 46.3's `LoupeConfig` initialiser.
    fn default() -> Self {
        Self {
            is_loupe_center: false,
            minimum_scale: DEFAULT_MINIMUM_SCALE,
            maximum_scale: DEFAULT_MAXIMUM_SCALE,
            default_scale: DEFAULT_SCALE,
            scale_step: DEFAULT_SCALE_STEP,
            is_reset_by_restart: false,
            is_reset_by_page_changed: true,
            is_wheel_scaling_enabled: true,
            speed: DEFAULT_SPEED,
            is_escape_key_enabled: true,
            is_visible_loupe_info: true,
            is_base_on_original: false,
        }
    }
}

/// NeeView's `Config.Mouse`, narrowed to the long-press settings the reader honours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseSettings {
    /// `Mouse.LongButtonDownMode`: what holding a mouse button activates.
    pub long_button_down_mode: LongButtonDownMode,
    /// `Mouse.LongButtonDownTime`: hold duration in seconds before activation.
    pub long_button_down_time: f64,
}

impl Default for MouseSettings {
    /// NeeView 46.3's `MouseConfig` initialiser for long-press settings.
    fn default() -> Self {
        Self {
            long_button_down_mode: LongButtonDownMode::Loupe,
            long_button_down_time: DEFAULT_LONG_BUTTON_DOWN_TIME_MS / 1_000.0,
        }
    }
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

/// Cumulative ancestry budgets for nested books and archives (RFC 0161).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NestedArchiveSettings {
    /// Explicit opt-in required before any limit above [`NestedArchiveLimits::DEFAULT`] takes effect.
    pub allow_raised_limits: bool,
    /// Configured cumulative limits.
    pub limits: NestedArchiveLimits,
}

impl Default for NestedArchiveSettings {
    fn default() -> Self {
        Self {
            allow_raised_limits: false,
            limits: NestedArchiveLimits::DEFAULT,
        }
    }
}

impl NestedArchiveSettings {
    /// Effective limits enforced when opening nested books.
    ///
    /// Without `allow_raised_limits`, any limit above the safe defaults is
    /// clamped back to [`NestedArchiveLimits::DEFAULT`], while tighter user
    /// limits are always honoured.
    #[must_use]
    pub const fn effective_limits(self) -> NestedArchiveLimits {
        if self.allow_raised_limits {
            self.limits
        } else {
            self.limits.clamp_to_defaults()
        }
    }
}

/// NeeView's `Config.Image.Standard`, narrowed to what the reader honours.
///
/// A switched-off container shows its first frame and schedules no frame
/// timer, which is `lt_format_host::animation::Playback::Still`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageStandardSettings {
    /// `Image.Standard.IsAnimatedGifEnabled`: whether an animated GIF plays.
    pub is_animated_gif_enabled: bool,
    /// `Image.Standard.IsAnimatedPngEnabled`: whether an APNG plays.
    pub is_animated_png_enabled: bool,
    /// `Image.Standard.IsAnimatedWebpEnabled`: whether an animated WebP plays.
    pub is_animated_webp_enabled: bool,
}

impl Default for ImageStandardSettings {
    /// NeeView 46.3's `ImageStandardConfig` initialiser.
    fn default() -> Self {
        Self {
            is_animated_gif_enabled: true,
            is_animated_png_enabled: true,
            is_animated_webp_enabled: true,
        }
    }
}

/// NeeView's `Config.Image.Svg`, narrowed to what the reader honours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSvgSettings {
    /// `Image.Svg.IsEnabled`: whether `.svg` files open as pages.
    pub is_enabled: bool,
}

impl Default for ImageSvgSettings {
    /// NeeView 46.3's `ImageSvgConfig` initialiser.
    fn default() -> Self {
        Self { is_enabled: true }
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

/// NeeView's `Config.Archive.Pdf.RenderSize` default.
pub const DEFAULT_PDF_RENDER_SIZE: (u32, u32) = (1920, 1080);

/// NeeView's minimum side length for `Config.Archive.Pdf.RenderSize`.
pub const MIN_PDF_RENDER_SIZE: u32 = 256;

/// NeeView's `Config.Archive.Pdf`, persisted under `[Archive.Pdf]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfArchiveSettings {
    /// `Archive.Pdf.IsEnabled`: whether PDF files open as document books.
    pub is_enabled: bool,
    /// `Archive.Pdf.SupportFileTypes`: canonical lowercase leading-dot file
    /// extensions opened through the PDF document provider.
    pub support_file_types: Vec<String>,
    /// `Archive.Pdf.RenderSize`: baseline render floor `(width, height)`, each
    /// side at least [`MIN_PDF_RENDER_SIZE`].
    pub render_size: (u32, u32),
}

impl Default for PdfArchiveSettings {
    /// NeeView 46.3's `PdfArchiveConfig` initialiser.
    fn default() -> Self {
        Self {
            is_enabled: true,
            support_file_types: vec![".pdf".into()],
            render_size: DEFAULT_PDF_RENDER_SIZE,
        }
    }
}

impl PdfArchiveSettings {
    /// Whether `extension` is a canonical lowercase leading-dot single
    /// extension accepted in `settings.toml` (for example `".pdf"`).
    #[must_use]
    pub fn is_canonical_extension(extension: &str) -> bool {
        let Some(rest) = extension.strip_prefix('.') else {
            return false;
        };
        !rest.is_empty()
            && rest.to_lowercase() == rest
            && rest
                .chars()
                .all(|c| !c.is_whitespace() && !c.is_control() && !matches!(c, '.' | '/' | '\\'))
    }

    /// Whether `path` matches an enabled PDF file extension.
    #[must_use]
    pub fn matches(&self, path: &Path) -> bool {
        if !self.is_enabled {
            return false;
        }
        let Some(extension) = path.extension().and_then(std::ffi::OsStr::to_str) else {
            return false;
        };
        if extension.is_empty() {
            return false;
        }
        let lower = extension.to_lowercase();
        self.support_file_types.iter().any(|candidate| {
            let candidate = candidate.strip_prefix('.').unwrap_or(candidate);
            candidate == lower || candidate.to_lowercase() == lower
        })
    }
}

impl Default for NativeSettings {
    fn default() -> Self {
        Self {
            language: Language::English,
            localized_filename_sort: false,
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
            nested_archive: NestedArchiveSettings::default(),
            loupe: LoupeSettings::default(),
            mouse: MouseSettings::default(),
            effect_profiles: EffectProfiles::default(),
            look: LookSettings::default(),
            strip: StripSettings::default(),
            scroll_overlap_cue: true,
            slide_show: SlideShowSettings::default(),
            image_standard: ImageStandardSettings::default(),
            image_svg: ImageSvgSettings::default(),
            pdf: PdfArchiveSettings::default(),
        }
    }
}

impl NativeSettings {
    /// Combines the `[Loupe]` and `[Mouse]` long-press settings into the pure
    /// reader model's [`LoupeConfig`].
    #[must_use]
    pub fn loupe_config(&self) -> LoupeConfig {
        LoupeConfig {
            default_scale: self.loupe.default_scale,
            minimum_scale: self.loupe.minimum_scale,
            maximum_scale: self.loupe.maximum_scale,
            scale_step: self.loupe.scale_step,
            speed: self.loupe.speed,
            is_loupe_center: self.loupe.is_loupe_center,
            is_wheel_scaling_enabled: self.loupe.is_wheel_scaling_enabled,
            is_visible_loupe_info: self.loupe.is_visible_loupe_info,
            is_escape_key_enabled: self.loupe.is_escape_key_enabled,
            is_reset_by_page_changed: self.loupe.is_reset_by_page_changed,
            is_reset_by_restart: self.loupe.is_reset_by_restart,
            is_base_on_original: self.loupe.is_base_on_original,
            long_button_down_mode: self.mouse.long_button_down_mode,
            long_button_down_time_ms: self.mouse.long_button_down_time * 1_000.0,
        }
    }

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
