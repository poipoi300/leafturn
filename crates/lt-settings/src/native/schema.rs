use std::collections::BTreeSet;

use lt_core::archive_budget::NestedArchiveLimits;
use lt_core::book_setting::{
    AutoRotate, BookSetting, BookSettingPolicy, PageMode, PageSelectMode, PageSortMode, ReadOrder,
    SelectMode,
};
use lt_core::loupe::LongButtonDownMode;
use lt_core::notice::ShowMessageStyle;
use lt_core::pan_zoom::{HorizontalOrigin, MovementConstraint, PageMoveType, VerticalOrigin};
use lt_core::reading::PageEndAction;
use lt_core::slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction};
use lt_core::slideshow::{MAX_INTERVAL_SECS, MIN_INTERVAL_SECS, SlideshowDirection};
use lt_core::strip::StripOrientation;
use lt_core::view_transform::{AutoRotatePolicy, TransformCenter, TransformPreferences};
use lt_i18n::Language;
use lt_theme::{BackgroundMode, BrushType, CanvasColors, CustomBackground, Density, ThemeType};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use toml::{Table, Value};

use super::{
    FilmStripSettings, HistorySettings, ImageStandardSettings, ImageSvgSettings, LookSettings,
    LoupeSettings, MIN_PDF_RENDER_SIZE, MouseSettings, NativeSettings, NestedArchiveSettings,
    PdfArchiveSettings, SlideShowSettings, SliderSettings, StripSettings, effects,
};
use crate::neeview::schema::Schema;

/// The schema version of native `settings.toml`.
pub const SCHEMA_VERSION: i64 = 1;
const VERSION_KEY: &str = "schema_version";
pub(super) const SOURCE_KEY: &str = "default_source";
const SYSTEM: &str = "System";
const SYSTEM_SOURCE: &str = "leafturn-1-system-config";
const CURRENT: &str = "BookSetting";
const DEFAULT: &str = "BookSettingDefault";
const POLICY: &str = "BookSettingPolicy";
const BOOK: &str = "Book";
const BOOK_CONFIG_SOURCE: &str = "neeview-46.3-book-config";
const VIEW: &str = "View";
const VIEW_SOURCE: &str = "neeview-46.3-view-config";
const THEME: &str = "Theme";
const THEME_SOURCE: &str = "neeview-46.3-theme-config";
const BACKGROUND: &str = "Background";
const BACKGROUND_SOURCE: &str = "leafturn-1-background-config";
const PERFORMANCE: &str = "Performance";
const PERFORMANCE_SOURCE: &str = "neeview-46.3-performance-config";
const NOTICE: &str = "Notice";
const NOTICE_SOURCE: &str = "neeview-46.3-notice-config";
const HISTORY: &str = "History";
const HISTORY_SOURCE: &str = "neeview-46.3-history-config";
const FILM_STRIP: &str = "FilmStrip";
const FILM_STRIP_SOURCE: &str = "neeview-46.3-film-strip-config";
/// `FilmStrip.ThumbnailSize`, retired in NeeView 39 for `ImageWidth`.
const THUMBNAIL_SIZE: &str = "ThumbnailSize";
const IMAGE_WIDTH: &str = "ImageWidth";
const SLIDER: &str = "Slider";
const SLIDER_SOURCE: &str = "neeview-46.3-slider-config";
const NESTED_ARCHIVE: &str = "NestedArchive";
const NESTED_ARCHIVE_SOURCE: &str = "leafturn-1-nested-archive-config";
const LOUPE: &str = "Loupe";
const LOUPE_SOURCE: &str = "neeview-46.3-loupe-config";
const MOUSE: &str = "Mouse";
const MOUSE_SOURCE: &str = "neeview-46.3-mouse-config";
const LOOK: &str = "Look";
const LOOK_SOURCE: &str = "leafturn-1-look-config";
const SLIDE_SHOW: &str = "SlideShow";
const SLIDE_SHOW_SOURCE: &str = "neeview-46.3-slide-show-config";
/// `[Image.Standard]` and `[Image.Svg]`, nested under `[Image]`.
const IMAGE_STANDARD: &str = "Image.Standard";
const IMAGE_SVG: &str = "Image.Svg";
const IMAGE: &str = "Image";
const STANDARD: &str = "Standard";
const SVG: &str = "Svg";
const IMAGE_STANDARD_SOURCE: &str = "neeview-46.3-image-standard-config";
const IMAGE_SVG_SOURCE: &str = "neeview-46.3-image-svg-config";
const ARCHIVE: &str = "Archive";
const ARCHIVE_SOURCE: &str = "neeview-46.3-archive-config";
/// Every native table, in file order.
pub(super) const TABLES: [&str; 22] = [
    SYSTEM,
    CURRENT,
    DEFAULT,
    POLICY,
    BOOK,
    VIEW,
    THEME,
    BACKGROUND,
    PERFORMANCE,
    NOTICE,
    HISTORY,
    FILM_STRIP,
    SLIDER,
    NESTED_ARCHIVE,
    LOUPE,
    MOUSE,
    effects::TABLE,
    LOOK,
    SLIDE_SHOW,
    IMAGE_STANDARD,
    IMAGE_SVG,
    ARCHIVE,
];
const BOOK_SOURCE: &str = "neeview-46.3-book-setting-config";
const POLICY_SOURCE: &str = "neeview-46.3-book-setting-policy-config";

/// Why a settings document could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// The text is not valid TOML.
    #[error("invalid TOML: {0}")]
    Syntax(#[source] Box<toml::de::Error>),
    /// The schema version is absent, has the wrong type or is unsupported.
    #[error("expected settings schema_version {SCHEMA_VERSION}, found {0:?}")]
    Version(Option<Value>),
    /// One or more tables or values failed validation.
    #[error("invalid settings: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Validation(Vec<SettingIssue>),
}

/// A table or value that cannot be read under the declared schema.
#[derive(Debug, thiserror::Error)]
pub enum SettingIssue {
    /// The key is outside the native schema.
    #[error("unknown setting {0}")]
    UnknownKey(String),
    /// The key is an obsolete NeeView config property.
    #[error("retired setting {0}")]
    RetiredKey(String),
    /// A present table lacks its declared baseline or names a different one.
    #[error("{table}.{SOURCE_KEY} must be {expected:?}")]
    DefaultSource {
        /// TOML table.
        table: &'static str,
        /// The only baseline supported by this schema version.
        expected: &'static str,
    },
    /// A table or field has an invalid value.
    #[error("{table}: {reason}")]
    InvalidValue {
        /// TOML table.
        table: &'static str,
        /// The field and reason, or the required type of the table itself.
        reason: String,
    },
}

/// Why the in-memory settings could not be serialized.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    /// The setting cannot be reloaded as a valid native value.
    #[error(transparent)]
    Invalid(#[from] SettingIssue),
    /// The TOML serializer rejected the document.
    #[error("could not encode settings: {0}")]
    Serialize(#[from] toml::ser::Error),
}

pub(super) fn decode(text: &str) -> Result<NativeSettings, DecodeError> {
    let mut document: Table =
        toml::from_str(text).map_err(|error| DecodeError::Syntax(Box::new(error)))?;
    let version = document.remove(VERSION_KEY);
    if version.as_ref().and_then(Value::as_integer) != Some(SCHEMA_VERSION) {
        return Err(DecodeError::Version(version));
    }

    let mut issues = Vec::new();
    let system: SystemValues =
        read_table(document.remove(SYSTEM), SYSTEM, SYSTEM_SOURCE, &mut issues);
    let current: BookValues =
        read_table(document.remove(CURRENT), CURRENT, BOOK_SOURCE, &mut issues);
    let default: BookValues =
        read_table(document.remove(DEFAULT), DEFAULT, BOOK_SOURCE, &mut issues);
    let policy: PolicyValues =
        read_table(document.remove(POLICY), POLICY, POLICY_SOURCE, &mut issues);
    let book: BookConfigValues =
        read_table(document.remove(BOOK), BOOK, BOOK_CONFIG_SOURCE, &mut issues);
    let view: ViewValues = read_table(document.remove(VIEW), VIEW, VIEW_SOURCE, &mut issues);
    let theme: ThemeValues = read_table(document.remove(THEME), THEME, THEME_SOURCE, &mut issues);
    let background: BackgroundValues = read_table(
        document.remove(BACKGROUND),
        BACKGROUND,
        BACKGROUND_SOURCE,
        &mut issues,
    );
    let performance: PerformanceValues = read_table(
        document.remove(PERFORMANCE),
        PERFORMANCE,
        PERFORMANCE_SOURCE,
        &mut issues,
    );
    let notice: NoticeValues =
        read_table(document.remove(NOTICE), NOTICE, NOTICE_SOURCE, &mut issues);
    let history: HistoryValues = read_table(
        document.remove(HISTORY),
        HISTORY,
        HISTORY_SOURCE,
        &mut issues,
    );
    let film_strip: FilmStripValues = read_table(
        image_width_alias(document.remove(FILM_STRIP)),
        FILM_STRIP,
        FILM_STRIP_SOURCE,
        &mut issues,
    );
    let slider: SliderValues =
        read_table(document.remove(SLIDER), SLIDER, SLIDER_SOURCE, &mut issues);
    let nested_archive: NestedArchiveValues = read_table(
        document.remove(NESTED_ARCHIVE),
        NESTED_ARCHIVE,
        NESTED_ARCHIVE_SOURCE,
        &mut issues,
    );
    let loupe: LoupeValues = read_table(document.remove(LOUPE), LOUPE, LOUPE_SOURCE, &mut issues);
    let mouse: MouseValues = read_table(document.remove(MOUSE), MOUSE, MOUSE_SOURCE, &mut issues);
    let effect_profiles = effects::read(document.remove(effects::TABLE), &mut issues);
    let look: LookValues = read_table(document.remove(LOOK), LOOK, LOOK_SOURCE, &mut issues);
    let slide_show: SlideShowValues = read_table(
        document.remove(SLIDE_SHOW),
        SLIDE_SHOW,
        SLIDE_SHOW_SOURCE,
        &mut issues,
    );
    let image_standard: ImageStandardValues = read_table(
        take_image_section(&mut document, STANDARD),
        IMAGE_STANDARD,
        IMAGE_STANDARD_SOURCE,
        &mut issues,
    );
    let image_svg: ImageSvgValues = read_table(
        take_image_section(&mut document, SVG),
        IMAGE_SVG,
        IMAGE_SVG_SOURCE,
        &mut issues,
    );
    let archive: ArchiveValues = read_table(
        document.remove(ARCHIVE),
        ARCHIVE,
        ARCHIVE_SOURCE,
        &mut issues,
    );
    for (key, value) in document {
        report_unknown(key, value, &mut issues);
    }
    for (name, values) in [(CURRENT, &current.0), (DEFAULT, &default.0)] {
        if let Err(issue) = validate_book(name, values) {
            issues.push(issue);
        }
    }
    if let Err(issue) = validate_book_config(&book) {
        issues.push(issue);
    }
    if let Err(issue) = validate_view(view.transforms.0) {
        issues.push(issue);
    }
    if let Err(issue) = validate_background(&background) {
        issues.push(issue);
    }
    if let Err(issue) = validate_film_strip(&film_strip) {
        issues.push(issue);
    }
    if let Err(issue) = validate_slider(&slider) {
        issues.push(issue);
    }
    if let Err(issue) = validate_nested_archive(&nested_archive) {
        issues.push(issue);
    }
    if let Err(issue) = validate_loupe(&loupe) {
        issues.push(issue);
    }
    if let Err(issue) = validate_mouse(&mouse) {
        issues.push(issue);
    }
    if let Err(issue) = validate_slide_show(&slide_show) {
        issues.push(issue);
    }
    if let Err(issue) = validate_archive(&archive) {
        issues.push(issue);
    }
    if !issues.is_empty() {
        return Err(DecodeError::Validation(issues));
    }
    Ok(NativeSettings {
        language: system.language,
        localized_filename_sort: system.use_localized_filename_sort,
        current_book: current.0,
        default_book: default.0,
        book_policy: policy.0,
        page_end_action: book.page_end_action,
        view_transforms: view.transforms.0,
        theme: theme.theme_type,
        background: background.background_type,
        canvas: background.canvas(),
        loading_page_visible: performance.is_loading_page_visible,
        loading_style: notice.now_loading_show_message_style,
        history: HistorySettings {
            is_save_history: history.is_save_history,
        },
        film_strip: FilmStripSettings {
            image_width: film_strip.image_width,
        },
        slider: slider.settings(),
        nested_archive: nested_archive.settings(),
        loupe: loupe.settings(),
        mouse: mouse.settings(),
        effect_profiles,
        look: look.settings(),
        strip: book.strip(),
        scroll_overlap_cue: view.show_scroll_overlap_cue,
        slide_show: slide_show.settings(),
        image_standard: image_standard.0,
        image_svg: image_svg.0,
        pdf: archive.pdf.settings(),
    })
}

pub(crate) fn encode(settings: &NativeSettings) -> Result<String, EncodeError> {
    validate_book(CURRENT, &settings.current_book)?;
    validate_book(DEFAULT, &settings.default_book)?;
    let book_config = BookConfigValues::of(settings);
    validate_book_config(&book_config)?;
    validate_view(settings.view_transforms)?;
    let background = BackgroundValues::of(settings);
    validate_background(&background)?;
    let film_strip = FilmStripValues {
        image_width: settings.film_strip.image_width,
    };
    validate_film_strip(&film_strip)?;
    let slider = SliderValues::of(settings);
    validate_slider(&slider)?;
    let nested_archive = NestedArchiveValues::of(settings);
    validate_nested_archive(&nested_archive)?;
    let loupe = LoupeValues::of(settings);
    validate_loupe(&loupe)?;
    let mouse = MouseValues::of(settings);
    validate_mouse(&mouse)?;
    effects::parse(&effects::full(&settings.effect_profiles))?;
    let slide_show = SlideShowValues::of(settings);
    validate_slide_show(&slide_show)?;
    let archive = ArchiveValues::of(settings);
    validate_archive(&archive)?;
    let document = Table::from_iter([
        (VERSION_KEY.into(), Value::Integer(SCHEMA_VERSION)),
        (
            SYSTEM.into(),
            Value::Table(write_table(SystemValues::of(settings), SYSTEM_SOURCE)?),
        ),
        (
            CURRENT.into(),
            Value::Table(write_table(
                BookValues(settings.current_book.clone()),
                BOOK_SOURCE,
            )?),
        ),
        (
            DEFAULT.into(),
            Value::Table(write_table(
                BookValues(settings.default_book.clone()),
                BOOK_SOURCE,
            )?),
        ),
        (
            POLICY.into(),
            Value::Table(write_table(
                PolicyValues(settings.book_policy.clone()),
                POLICY_SOURCE,
            )?),
        ),
        (
            BOOK.into(),
            Value::Table(write_table(book_config, BOOK_CONFIG_SOURCE)?),
        ),
        (
            VIEW.into(),
            Value::Table(write_table(ViewValues::of(settings), VIEW_SOURCE)?),
        ),
        (
            THEME.into(),
            Value::Table(write_table(
                ThemeValues {
                    theme_type: settings.theme,
                },
                THEME_SOURCE,
            )?),
        ),
        (
            BACKGROUND.into(),
            Value::Table(write_table(background, BACKGROUND_SOURCE)?),
        ),
        (
            PERFORMANCE.into(),
            Value::Table(write_table(
                PerformanceValues {
                    is_loading_page_visible: settings.loading_page_visible,
                },
                PERFORMANCE_SOURCE,
            )?),
        ),
        (
            NOTICE.into(),
            Value::Table(write_table(
                NoticeValues {
                    now_loading_show_message_style: settings.loading_style,
                },
                NOTICE_SOURCE,
            )?),
        ),
        (
            HISTORY.into(),
            Value::Table(write_table(
                HistoryValues {
                    is_save_history: settings.history.is_save_history,
                },
                HISTORY_SOURCE,
            )?),
        ),
        (
            FILM_STRIP.into(),
            Value::Table(write_table(film_strip, FILM_STRIP_SOURCE)?),
        ),
        (
            SLIDER.into(),
            Value::Table(write_table(slider, SLIDER_SOURCE)?),
        ),
        (
            NESTED_ARCHIVE.into(),
            Value::Table(write_table(nested_archive, NESTED_ARCHIVE_SOURCE)?),
        ),
        (
            LOUPE.into(),
            Value::Table(write_table(loupe, LOUPE_SOURCE)?),
        ),
        (
            MOUSE.into(),
            Value::Table(write_table(mouse, MOUSE_SOURCE)?),
        ),
        (
            effects::TABLE.into(),
            Value::Table(effects::sparse(&settings.effect_profiles)),
        ),
        (
            LOOK.into(),
            Value::Table(write_table(LookValues::of(settings), LOOK_SOURCE)?),
        ),
        (
            SLIDE_SHOW.into(),
            Value::Table(write_table(slide_show, SLIDE_SHOW_SOURCE)?),
        ),
        (
            IMAGE.into(),
            Value::Table(Table::from_iter([
                (
                    STANDARD.into(),
                    Value::Table(write_table(
                        ImageStandardValues(settings.image_standard),
                        IMAGE_STANDARD_SOURCE,
                    )?),
                ),
                (
                    SVG.into(),
                    Value::Table(write_table(
                        ImageSvgValues(settings.image_svg),
                        IMAGE_SVG_SOURCE,
                    )?),
                ),
            ])),
        ),
        (
            ARCHIVE.into(),
            Value::Table(write_table(archive, ARCHIVE_SOURCE)?),
        ),
    ]);
    Ok(toml::to_string_pretty(&document)?)
}

/// Every value of one native table, defaults included, or `None` for a name
/// outside the schema.
pub(super) fn full_table(settings: &NativeSettings, table: &str) -> Option<Table> {
    let full = match table {
        SYSTEM => Table::try_from(SystemValues::of(settings)),
        CURRENT => Table::try_from(BookValues(settings.current_book.clone())),
        DEFAULT => Table::try_from(BookValues(settings.default_book.clone())),
        POLICY => Table::try_from(PolicyValues(settings.book_policy.clone())),
        BOOK => Table::try_from(BookConfigValues::of(settings)),
        VIEW => Table::try_from(ViewValues::of(settings)),
        THEME => Table::try_from(ThemeValues {
            theme_type: settings.theme,
        }),
        BACKGROUND => Table::try_from(BackgroundValues::of(settings)),
        PERFORMANCE => Table::try_from(PerformanceValues {
            is_loading_page_visible: settings.loading_page_visible,
        }),
        NOTICE => Table::try_from(NoticeValues {
            now_loading_show_message_style: settings.loading_style,
        }),
        HISTORY => Table::try_from(HistoryValues {
            is_save_history: settings.history.is_save_history,
        }),
        FILM_STRIP => Table::try_from(FilmStripValues {
            image_width: settings.film_strip.image_width,
        }),
        SLIDER => Table::try_from(SliderValues::of(settings)),
        NESTED_ARCHIVE => Table::try_from(NestedArchiveValues::of(settings)),
        LOUPE => Table::try_from(LoupeValues::of(settings)),
        MOUSE => Table::try_from(MouseValues::of(settings)),
        effects::TABLE => Ok(effects::full(&settings.effect_profiles)),
        LOOK => Table::try_from(LookValues::of(settings)),
        SLIDE_SHOW => Table::try_from(SlideShowValues::of(settings)),
        IMAGE_STANDARD => Table::try_from(ImageStandardValues(settings.image_standard)),
        IMAGE_SVG => Table::try_from(ImageSvgValues(settings.image_svg)),
        ARCHIVE => Table::try_from(ArchiveValues::of(settings)),
        _ => return None,
    };
    Some(full.expect("native settings serialize to a TOML table"))
}

/// Replaces one value, validated as a load would validate it. On failure the
/// settings are unchanged.
pub(super) fn assign(
    settings: &mut NativeSettings,
    table: &str,
    key: &str,
    value: Value,
) -> Result<(), SettingIssue> {
    let unknown = || SettingIssue::UnknownKey(format!("{table}.{key}"));
    let mut full = full_table(settings, table).ok_or_else(unknown)?;
    // A key such as `CustomBackground.Color` names a value in a nested table.
    let mut parts = key.split('.');
    let mut slot = full
        .get_mut(parts.next().unwrap_or_default())
        .ok_or_else(unknown)?;
    for part in parts {
        slot = slot
            .as_table_mut()
            .and_then(|nested| nested.get_mut(part))
            .ok_or_else(unknown)?;
    }
    *slot = value;
    let name = TABLES
        .into_iter()
        .find(|name| *name == table)
        .expect("full_table knows the table");
    let invalid = |error: toml::de::Error| SettingIssue::InvalidValue {
        table: name,
        reason: error.to_string(),
    };
    match name {
        SYSTEM => {
            let system: SystemValues = full.try_into().map_err(invalid)?;
            settings.language = system.language;
            settings.localized_filename_sort = system.use_localized_filename_sort;
        }
        CURRENT | DEFAULT => {
            let BookValues(book) = full.try_into().map_err(invalid)?;
            validate_book(name, &book)?;
            if name == CURRENT {
                settings.current_book = book;
            } else {
                settings.default_book = book;
            }
        }
        POLICY => {
            let PolicyValues(policy) = full.try_into().map_err(invalid)?;
            settings.book_policy = policy;
        }
        BOOK => {
            let book: BookConfigValues = full.try_into().map_err(invalid)?;
            validate_book_config(&book)?;
            settings.page_end_action = book.page_end_action;
            settings.strip = book.strip();
        }
        VIEW => {
            let view: ViewValues = full.try_into().map_err(invalid)?;
            validate_view(view.transforms.0)?;
            settings.view_transforms = view.transforms.0;
            settings.scroll_overlap_cue = view.show_scroll_overlap_cue;
        }
        THEME => {
            let theme: ThemeValues = full.try_into().map_err(invalid)?;
            settings.theme = theme.theme_type;
        }
        BACKGROUND => {
            let background: BackgroundValues = full.try_into().map_err(invalid)?;
            validate_background(&background)?;
            settings.background = background.background_type;
            settings.canvas = background.canvas();
        }
        PERFORMANCE => {
            let performance: PerformanceValues = full.try_into().map_err(invalid)?;
            settings.loading_page_visible = performance.is_loading_page_visible;
        }
        NOTICE => {
            let notice: NoticeValues = full.try_into().map_err(invalid)?;
            settings.loading_style = notice.now_loading_show_message_style;
        }
        FILM_STRIP => {
            let film_strip: FilmStripValues = full.try_into().map_err(invalid)?;
            validate_film_strip(&film_strip)?;
            settings.film_strip.image_width = film_strip.image_width;
        }
        SLIDER => {
            let slider: SliderValues = full.try_into().map_err(invalid)?;
            validate_slider(&slider)?;
            settings.slider = slider.settings();
        }
        NESTED_ARCHIVE => {
            let nested: NestedArchiveValues = full.try_into().map_err(invalid)?;
            validate_nested_archive(&nested)?;
            settings.nested_archive = nested.settings();
        }
        LOUPE => {
            let loupe: LoupeValues = full.try_into().map_err(invalid)?;
            validate_loupe(&loupe)?;
            settings.loupe = loupe.settings();
        }
        MOUSE => {
            let mouse: MouseValues = full.try_into().map_err(invalid)?;
            validate_mouse(&mouse)?;
            settings.mouse = mouse.settings();
        }
        effects::TABLE => settings.effect_profiles = effects::parse(&full)?,
        LOOK => {
            let look: LookValues = full.try_into().map_err(invalid)?;
            settings.look = look.settings();
        }
        SLIDE_SHOW => {
            let slide_show: SlideShowValues = full.try_into().map_err(invalid)?;
            validate_slide_show(&slide_show)?;
            settings.slide_show = slide_show.settings();
        }
        IMAGE_STANDARD => {
            let ImageStandardValues(image_standard) = full.try_into().map_err(invalid)?;
            settings.image_standard = image_standard;
        }
        IMAGE_SVG => {
            let ImageSvgValues(image_svg) = full.try_into().map_err(invalid)?;
            settings.image_svg = image_svg;
        }
        HISTORY => {
            let history: HistoryValues = full.try_into().map_err(invalid)?;
            settings.history.is_save_history = history.is_save_history;
        }
        ARCHIVE => {
            let archive: ArchiveValues = full.try_into().map_err(invalid)?;
            validate_archive(&archive)?;
            settings.pdf = archive.pdf.settings();
        }
        _ => unreachable!("TABLES matches every native table"),
    }
    Ok(())
}

fn validate_book(table: &'static str, values: &BookSetting) -> Result<(), SettingIssue> {
    if values.base_scale.is_finite() && values.base_scale > 0.0 {
        return Ok(());
    }
    Err(SettingIssue::InvalidValue {
        table,
        reason: "BaseScale must be finite and positive".into(),
    })
}

fn validate_view(values: TransformPreferences) -> Result<(), SettingIssue> {
    let finite = |value: f64| value.is_finite();
    let reason = if !(finite(values.angle_frequency) && values.angle_frequency >= 0.0) {
        "AngleFrequency must be finite and non-negative"
    } else if !(finite(values.view_origin_center_ratio) && values.view_origin_center_ratio > 0.0) {
        "ViewOriginCenterRatio must be finite and positive"
    } else if !(finite(values.scroll_duration) && values.scroll_duration >= 0.0) {
        "ScrollDuration must be finite and non-negative"
    } else if !(finite(values.page_move_duration) && values.page_move_duration >= 0.0) {
        "PageMoveDuration must be finite and non-negative"
    } else {
        return Ok(());
    };
    Err(SettingIssue::InvalidValue {
        table: VIEW,
        reason: reason.into(),
    })
}

fn validate_background(values: &BackgroundValues) -> Result<(), SettingIssue> {
    if !(0.0..=1.0).contains(&values.auto_intensity) {
        return Err(SettingIssue::InvalidValue {
            table: BACKGROUND,
            reason: "AutoIntensity must be between 0 and 1".into(),
        });
    }
    if values.custom.image_file_name.contains('\0') {
        return Err(SettingIssue::InvalidValue {
            table: BACKGROUND,
            reason: "CustomBackground.ImageFileName must not contain NUL".into(),
        });
    }
    Ok(())
}

fn validate_film_strip(values: &FilmStripValues) -> Result<(), SettingIssue> {
    if (32.0..=512.0).contains(&values.image_width) {
        return Ok(());
    }
    Err(SettingIssue::InvalidValue {
        table: FILM_STRIP,
        reason: "ImageWidth must be between 32 and 512".into(),
    })
}

fn validate_slider(values: &SliderValues) -> Result<(), SettingIssue> {
    let reason = if !(15.0..=50.0).contains(&values.thickness) {
        "Thickness must be between 15 and 50"
    } else if !(0.0..=1.0).contains(&values.opacity) {
        "Opacity must be between 0 and 1"
    } else {
        return Ok(());
    };
    Err(SettingIssue::InvalidValue {
        table: SLIDER,
        reason: reason.into(),
    })
}

fn validate_archive(values: &ArchiveValues) -> Result<(), SettingIssue> {
    let [width, height] = values.pdf.render_size;
    if width < MIN_PDF_RENDER_SIZE || height < MIN_PDF_RENDER_SIZE {
        return Err(SettingIssue::InvalidValue {
            table: ARCHIVE,
            reason: format!(
                "Pdf.RenderSize dimensions must each be at least {MIN_PDF_RENDER_SIZE}"
            ),
        });
    }
    let mut seen = BTreeSet::new();
    for ext in &values.pdf.support_file_types {
        if !PdfArchiveSettings::is_canonical_extension(ext) {
            return Err(SettingIssue::InvalidValue {
                table: ARCHIVE,
                reason: format!(
                    "Pdf.SupportFileTypes entry {ext:?} must be a lowercase extension starting with '.'"
                ),
            });
        }
        if !seen.insert(ext.as_str()) {
            return Err(SettingIssue::InvalidValue {
                table: ARCHIVE,
                reason: format!("Pdf.SupportFileTypes contains duplicate entry {ext:?}"),
            });
        }
    }
    Ok(())
}

fn validate_loupe(values: &LoupeValues) -> Result<(), SettingIssue> {
    use lt_core::loupe::{
        MAX_SCALE, MAX_SCALE_STEP, MAX_SPEED, MIN_SCALE, MIN_SCALE_STEP, MIN_SPEED,
    };

    let reason = if !(MIN_SCALE..=MAX_SCALE).contains(&values.minimum_scale) {
        "MinimumScale must be between 1 and 20"
    } else if !(MIN_SCALE..=MAX_SCALE).contains(&values.maximum_scale) {
        "MaximumScale must be between 1 and 20"
    } else if values.minimum_scale > values.maximum_scale {
        "MinimumScale must not exceed MaximumScale"
    } else if !(values.minimum_scale..=values.maximum_scale).contains(&values.default_scale) {
        "DefaultScale must be between MinimumScale and MaximumScale"
    } else if !(MIN_SCALE_STEP..=MAX_SCALE_STEP).contains(&values.scale_step) {
        "ScaleStep must be between 0.1 and 5"
    } else if !(MIN_SPEED..=MAX_SPEED).contains(&values.speed) {
        "Speed must be between 0 and 10"
    } else {
        return Ok(());
    };
    Err(SettingIssue::InvalidValue {
        table: LOUPE,
        reason: reason.into(),
    })
}

fn validate_mouse(values: &MouseValues) -> Result<(), SettingIssue> {
    use lt_core::loupe::{MAX_LONG_BUTTON_DOWN_TIME_SECS, MIN_LONG_BUTTON_DOWN_TIME_SECS};

    if (MIN_LONG_BUTTON_DOWN_TIME_SECS..=MAX_LONG_BUTTON_DOWN_TIME_SECS)
        .contains(&values.long_button_down_time)
    {
        return Ok(());
    }
    Err(SettingIssue::InvalidValue {
        table: MOUSE,
        reason: "LongButtonDownTime must be between 0.1 and 2".into(),
    })
}

fn validate_book_config(values: &BookConfigValues) -> Result<(), SettingIssue> {
    if values.strip_gap.is_finite() && (0.0..=256.0).contains(&values.strip_gap) {
        return Ok(());
    }
    Err(SettingIssue::InvalidValue {
        table: BOOK,
        reason: "StripGap must be finite and between 0 and 256".into(),
    })
}

fn validate_slide_show(values: &SlideShowValues) -> Result<(), SettingIssue> {
    if values.interval_secs.is_finite()
        && (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&values.interval_secs)
    {
        return Ok(());
    }
    Err(SettingIssue::InvalidValue {
        table: SLIDE_SHOW,
        reason: format!(
            "SlideShowInterval must be finite and between {MIN_INTERVAL_SECS} and {MAX_INTERVAL_SECS}"
        ),
    })
}

fn validate_nested_archive(values: &NestedArchiveValues) -> Result<(), SettingIssue> {
    values
        .settings()
        .limits
        .validate()
        .map_err(|reason| SettingIssue::InvalidValue {
            table: NESTED_ARCHIVE,
            reason: reason.into(),
        })
}

/// Reads NeeView's retired `ThumbnailSize` as the `ImageWidth` it became:
/// NeeView 46.3 still accepts the key and sets `ImageWidth` to its whole
/// part. A table that names `ImageWidth` too keeps that value, since it is
/// the current key. The alias is never written.
fn image_width_alias(table: Option<Value>) -> Option<Value> {
    let Some(Value::Table(mut table)) = table else {
        return table;
    };
    if let Some(size) = table.remove(THUMBNAIL_SIZE)
        && !table.contains_key(IMAGE_WIDTH)
    {
        let width = match size {
            Value::Float(size) => Value::Float(size.trunc()),
            Value::Integer(size) => Value::Integer(size),
            other => other,
        };
        table.insert(IMAGE_WIDTH.into(), width);
    }
    Some(Value::Table(table))
}

/// Takes `[Image.<section>]` out of the document. Other `Image` keys stay
/// for the unknown-key report. An `Image` that is not a table is read in its
/// place on the first call, so the issue names the table it should hold.
fn take_image_section(document: &mut Table, section: &str) -> Option<Value> {
    match document.remove(IMAGE)? {
        Value::Table(mut image) => {
            let value = image.remove(section);
            if !image.is_empty() {
                document.insert(IMAGE.into(), Value::Table(image));
            }
            value
        }
        other => Some(other),
    }
}

pub(super) fn report_unknown(path: String, value: Value, issues: &mut Vec<SettingIssue>) {
    let upstream = Schema::neeview_46_3();
    if upstream
        .config
        .get(&path)
        .is_some_and(|field| field.obsolete.is_some())
    {
        issues.push(SettingIssue::RetiredKey(path));
    } else if let Value::Table(children) = value
        && upstream.config.contains_key(&path)
        && !children.is_empty()
    {
        for (key, value) in children {
            report_unknown(format!("{path}.{key}"), value, issues);
        }
    } else {
        issues.push(SettingIssue::UnknownKey(path));
    }
}

fn read_table<T: Default + Serialize + DeserializeOwned>(
    value: Option<Value>,
    name: &'static str,
    source: &'static str,
    issues: &mut Vec<SettingIssue>,
) -> T {
    let Some(value) = value else {
        return T::default();
    };
    let Value::Table(mut overrides) = value else {
        issues.push(SettingIssue::InvalidValue {
            table: name,
            reason: "expected a table".into(),
        });
        return T::default();
    };
    if overrides
        .remove(SOURCE_KEY)
        .as_ref()
        .and_then(Value::as_str)
        != Some(source)
    {
        issues.push(SettingIssue::DefaultSource {
            table: name,
            expected: source,
        });
    }
    let mut resolved = baseline::<T>();
    merge_overrides(&mut resolved, overrides, name, issues);
    resolved
        .try_into()
        .unwrap_or_else(|error: toml::de::Error| {
            issues.push(SettingIssue::InvalidValue {
                table: name,
                reason: error.to_string(),
            });
            T::default()
        })
}

/// Replaces baseline values with the file's, descending into nested tables
/// such as `Background.CustomBackground`, so a nested table may be sparse too.
fn merge_overrides(
    target: &mut Table,
    overrides: Table,
    path: &str,
    issues: &mut Vec<SettingIssue>,
) {
    for (key, value) in overrides {
        match (target.get_mut(&key), value) {
            (Some(Value::Table(nested)), Value::Table(values)) => {
                merge_overrides(nested, values, &format!("{path}.{key}"), issues);
            }
            (Some(field), value) => *field = value,
            (None, value) => report_unknown(format!("{path}.{key}"), value, issues),
        }
    }
}

/// The values of `value` that differ from `defaults`, keeping only the
/// nested tables that still hold something.
fn sparse(value: Table, defaults: &Table) -> Table {
    value
        .into_iter()
        .filter_map(|(key, value)| match (value, defaults.get(&key)) {
            (Value::Table(nested), Some(Value::Table(base))) => {
                let nested = sparse(nested, base);
                (!nested.is_empty()).then_some((key, Value::Table(nested)))
            }
            (value, base) => (base != Some(&value)).then_some((key, value)),
        })
        .collect()
}

fn baseline<T: Default + Serialize>() -> Table {
    Table::try_from(T::default()).expect("settings defaults serialize to a TOML table")
}

fn write_table<T: Default + Serialize>(
    value: T,
    source: &'static str,
) -> Result<Table, toml::ser::Error> {
    let defaults = baseline::<T>();
    let mut sparse = sparse(Table::try_from(value)?, &defaults);
    sparse.insert(SOURCE_KEY.into(), Value::String(source.into()));
    Ok(sparse)
}

// Serde's remote definitions keep the config spellings here and the reader
// model independent of the file format.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct BookValues(#[serde(with = "BookSettingDef")] BookSetting);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SystemValues {
    #[serde(with = "language_code")]
    language: Language,
    use_localized_filename_sort: bool,
}

impl SystemValues {
    fn of(settings: &NativeSettings) -> Self {
        Self {
            language: settings.language,
            use_localized_filename_sort: settings.localized_filename_sort,
        }
    }
}

impl Default for SystemValues {
    fn default() -> Self {
        Self {
            language: Language::English,
            use_localized_filename_sort: false,
        }
    }
}

mod language_code {
    use lt_i18n::Language;
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    pub(super) fn serialize<S: Serializer>(
        language: &Language,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(language.code())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Language, D::Error> {
        let code = String::deserialize(deserializer)?;
        Language::from_code(&code)
            .ok_or_else(|| D::Error::custom(format!("unsupported interface language {code:?}")))
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct PolicyValues(#[serde(with = "BookPolicyDef")] BookSettingPolicy);

#[derive(Serialize, Deserialize)]
#[serde(remote = "BookSetting")]
struct BookSettingDef {
    #[serde(skip)]
    page: String,
    #[serde(rename = "PageMode", with = "PageModeDef")]
    page_mode: PageMode,
    #[serde(rename = "BookReadOrder", with = "ReadOrderDef")]
    read_order: ReadOrder,
    #[serde(rename = "IsSupportedDividePage")]
    divide_page: bool,
    #[serde(rename = "IsSupportedSingleFirstPage")]
    single_first_page: bool,
    #[serde(rename = "IsSupportedSingleLastPage")]
    single_last_page: bool,
    #[serde(rename = "IsSupportedWidePage")]
    wide_page: bool,
    #[serde(rename = "IsRecursiveFolder")]
    recursive_folder: bool,
    #[serde(rename = "SortMode", with = "PageSortModeDef")]
    sort_mode: PageSortMode,
    #[serde(rename = "AutoRotate", with = "AutoRotateDef")]
    auto_rotate: AutoRotate,
    #[serde(rename = "BaseScale")]
    base_scale: f64,
    #[serde(rename = "EffectProfileId")]
    effect_profile_id: i32,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "BookSettingPolicy")]
struct BookPolicyDef {
    #[serde(rename = "Page", with = "PageSelectModeDef")]
    page: PageSelectMode,
    #[serde(rename = "PageMode", with = "SelectModeDef")]
    page_mode: SelectMode,
    #[serde(rename = "BookReadOrder", with = "SelectModeDef")]
    read_order: SelectMode,
    #[serde(rename = "IsSupportedDividePage", with = "SelectModeDef")]
    divide_page: SelectMode,
    #[serde(rename = "IsSupportedSingleFirstPage", with = "SelectModeDef")]
    single_first_page: SelectMode,
    #[serde(rename = "IsSupportedSingleLastPage", with = "SelectModeDef")]
    single_last_page: SelectMode,
    #[serde(rename = "IsSupportedWidePage", with = "SelectModeDef")]
    wide_page: SelectMode,
    #[serde(rename = "IsRecursiveFolder", with = "SelectModeDef")]
    recursive_folder: SelectMode,
    #[serde(rename = "SortMode", with = "SelectModeDef")]
    sort_mode: SelectMode,
    #[serde(rename = "AutoRotate", with = "SelectModeDef")]
    auto_rotate: SelectMode,
    #[serde(rename = "BaseScale", with = "SelectModeDef")]
    base_scale: SelectMode,
    #[serde(rename = "EffectProfileId", with = "SelectModeDef")]
    effect_profile_id: SelectMode,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageMode")]
enum PageModeDef {
    SinglePage,
    WidePage,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ReadOrder")]
enum ReadOrderDef {
    RightToLeft,
    LeftToRight,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageSortMode")]
enum PageSortModeDef {
    FileName,
    FileNameDescending,
    FileType,
    FileTypeDescending,
    TimeStamp,
    TimeStampDescending,
    Size,
    SizeDescending,
    Entry,
    EntryDescending,
    Random,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AutoRotate")]
enum AutoRotateDef {
    None,
    Left,
    Right,
    ForcedLeft,
    ForcedRight,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageSelectMode")]
enum PageSelectModeDef {
    Default,
    RestoreOrDefault,
    RestoreOrDefaultReset,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SelectMode")]
enum SelectModeDef {
    Default,
    Continue,
    RestoreOrDefault,
    RestoreOrContinue,
    RestoreOrDefaultReset,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct TransformValues(#[serde(with = "TransformPreferencesDef")] TransformPreferences);

#[derive(Serialize, Deserialize)]
struct ViewValues {
    #[serde(flatten)]
    transforms: TransformValues,
    #[serde(rename = "ShowScrollOverlapCue")]
    show_scroll_overlap_cue: bool,
}

impl ViewValues {
    fn of(settings: &NativeSettings) -> Self {
        Self {
            transforms: TransformValues(settings.view_transforms),
            show_scroll_overlap_cue: settings.scroll_overlap_cue,
        }
    }
}

impl Default for ViewValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "TransformPreferences")]
struct TransformPreferencesDef {
    #[serde(rename = "RotateCenter", with = "TransformCenterDef")]
    rotate_center: TransformCenter,
    #[serde(rename = "FlipCenter", with = "TransformCenterDef")]
    flip_center: TransformCenter,
    #[serde(rename = "IsKeepAngle")]
    keep_angle: bool,
    #[serde(rename = "IsKeepAngleBooks")]
    keep_angle_books: bool,
    #[serde(rename = "IsKeepFlip")]
    keep_flip: bool,
    #[serde(rename = "IsKeepFlipBooks")]
    keep_flip_books: bool,
    #[serde(rename = "AngleFrequency")]
    angle_frequency: f64,
    #[serde(rename = "AllowFileContentAutoRotate")]
    allow_file_content_auto_rotate: bool,
    #[serde(rename = "IsRotateStretchEnabled")]
    rotate_stretch_enabled: bool,
    #[serde(rename = "AutoRotatePolicy", with = "AutoRotatePolicyDef")]
    auto_rotate_policy: AutoRotatePolicy,
    #[serde(rename = "ScaleCenter", with = "TransformCenterDef")]
    scale_center: TransformCenter,
    #[serde(rename = "IsKeepScale")]
    keep_scale: bool,
    #[serde(rename = "IsKeepScaleBooks")]
    keep_scale_books: bool,
    #[serde(rename = "IsKeepPageTransform")]
    keep_page_transform: bool,
    #[serde(rename = "ViewHorizontalOrigin", with = "HorizontalOriginDef")]
    view_horizontal_origin: HorizontalOrigin,
    #[serde(rename = "ViewVerticalOrigin", with = "VerticalOriginDef")]
    view_vertical_origin: VerticalOrigin,
    #[serde(rename = "ViewOriginCenterRatio")]
    view_origin_center_ratio: f64,
    #[serde(rename = "MovementConstraint", with = "MovementConstraintDef")]
    movement: MovementConstraint,
    #[serde(rename = "ScrollDuration")]
    scroll_duration: f64,
    #[serde(rename = "PageMoveType", with = "PageMoveTypeDef")]
    page_move_type: PageMoveType,
    #[serde(rename = "PageMoveDuration")]
    page_move_duration: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "HorizontalOrigin")]
enum HorizontalOriginDef {
    Center,
    Left,
    Right,
    DirectionDependent,
    BindingDirectionDependent,
    CenterOrLeft,
    CenterOrRight,
    CenterOrDirectionDependent,
    CenterOrBindingDirectionDependent,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "VerticalOrigin")]
enum VerticalOriginDef {
    Center,
    Top,
    Bottom,
    DirectionDependent,
    CenterOrTop,
    CenterOrBottom,
    CenterOrDirectionDependent,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "MovementConstraint")]
enum MovementConstraintDef {
    None,
    LimitToScreen,
    LockUntilResized,
    Snap,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageMoveType")]
enum PageMoveTypeDef {
    Scroll,
    Fade,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "TransformCenter")]
enum TransformCenterDef {
    View,
    Target,
    Cursor,
    Auto,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AutoRotatePolicy")]
enum AutoRotatePolicyDef {
    FitToViewArea,
    ToLandscape,
    ToPortrait,
}

/// The `BookConfig` values the reader acts on.
#[derive(Serialize, Deserialize)]
struct BookConfigValues {
    #[serde(rename = "PageEndAction", with = "PageEndActionDef")]
    page_end_action: PageEndAction,
    #[serde(rename = "IsPanorama")]
    is_panorama: bool,
    #[serde(rename = "Orientation", with = "StripOrientationDef")]
    orientation: StripOrientation,
    #[serde(rename = "StripGap")]
    strip_gap: f64,
}

impl BookConfigValues {
    fn of(settings: &NativeSettings) -> Self {
        Self {
            page_end_action: settings.page_end_action,
            is_panorama: settings.strip.is_panorama,
            orientation: settings.strip.orientation,
            strip_gap: settings.strip.gap,
        }
    }

    fn strip(&self) -> StripSettings {
        StripSettings {
            is_panorama: self.is_panorama,
            orientation: self.orientation,
            gap: self.strip_gap,
        }
    }
}

impl Default for BookConfigValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "StripOrientation")]
enum StripOrientationDef {
    Horizontal,
    Vertical,
}

/// The `SlideShowConfig` values the reader acts on.
#[derive(Serialize, Deserialize)]
struct SlideShowValues {
    #[serde(rename = "SlideShowInterval")]
    interval_secs: f64,
    #[serde(rename = "PageEndAction", with = "PageEndActionDef")]
    page_end_action: PageEndAction,
    #[serde(rename = "Direction", with = "SlideshowDirectionDef")]
    direction: SlideshowDirection,
    #[serde(rename = "PauseOnInteraction")]
    pause_on_interaction: bool,
}

impl SlideShowValues {
    fn of(settings: &NativeSettings) -> Self {
        let slide = settings.slide_show;
        Self {
            interval_secs: slide.interval_secs,
            page_end_action: slide.page_end_action,
            direction: slide.direction,
            pause_on_interaction: slide.pause_on_interaction,
        }
    }

    fn settings(&self) -> SlideShowSettings {
        SlideShowSettings {
            interval_secs: self.interval_secs,
            page_end_action: self.page_end_action,
            direction: self.direction,
            pause_on_interaction: self.pause_on_interaction,
        }
    }
}

impl Default for SlideShowValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SlideshowDirection")]
enum SlideshowDirectionDef {
    Forward,
    Backward,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageEndAction")]
enum PageEndActionDef {
    None,
    NextBook,
    Loop,
    SeamlessLoop,
    Dialog,
}

#[derive(Default, Serialize, Deserialize)]
struct ThemeValues {
    #[serde(rename = "ThemeType", with = "ThemeTypeDef")]
    theme_type: ThemeType,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ThemeType")]
enum ThemeTypeDef {
    System,
    Light,
    Dark,
}

#[derive(Serialize, Deserialize)]
struct HistoryValues {
    #[serde(rename = "IsSaveHistory")]
    is_save_history: bool,
}

impl Default for HistoryValues {
    fn default() -> Self {
        Self {
            is_save_history: HistorySettings::default().is_save_history,
        }
    }
}

/// The canvas. `BackgroundType` is NeeView's; the other keys are Leafturn's.
#[derive(Serialize, Deserialize)]
struct BackgroundValues {
    #[serde(rename = "BackgroundType", with = "BackgroundModeDef")]
    background_type: BackgroundMode,
    #[serde(rename = "AutoIntensity")]
    auto_intensity: f64,
    #[serde(rename = "BlackColor", with = "hex")]
    black_color: [u8; 4],
    #[serde(rename = "WhiteColor", with = "hex")]
    white_color: [u8; 4],
    #[serde(rename = "CustomBackground")]
    custom: CustomValues,
}

/// NeeView's `Background.CustomBackground`, a `BrushSource`.
#[derive(Serialize, Deserialize)]
struct CustomValues {
    #[serde(rename = "Type", with = "BrushTypeDef")]
    brush: BrushType,
    #[serde(rename = "Color", with = "hex")]
    color: [u8; 4],
    /// NeeView's `null` is empty here: TOML has no null.
    #[serde(rename = "ImageFileName")]
    image_file_name: String,
}

impl BackgroundValues {
    fn of(settings: &NativeSettings) -> Self {
        let custom = &settings.canvas.custom;
        Self {
            background_type: settings.background,
            auto_intensity: settings.canvas.auto_intensity,
            black_color: settings.canvas.black,
            white_color: settings.canvas.white,
            custom: CustomValues {
                brush: custom.brush,
                color: custom.color,
                image_file_name: custom
                    .image
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            },
        }
    }

    fn canvas(&self) -> CanvasColors {
        CanvasColors {
            black: self.black_color,
            white: self.white_color,
            auto_intensity: self.auto_intensity,
            custom: CustomBackground {
                brush: self.custom.brush,
                color: self.custom.color,
                image: (!self.custom.image_file_name.is_empty())
                    .then(|| self.custom.image_file_name.clone().into()),
            },
        }
    }
}

impl Default for BackgroundValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

// `Themed` is Leafturn's: NeeView 46.3 has no canvas that follows the theme.
#[derive(Serialize, Deserialize)]
#[serde(remote = "BackgroundMode")]
enum BackgroundModeDef {
    Themed,
    Black,
    White,
    Auto,
    Check,
    CheckDark,
    Custom,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "BrushType")]
enum BrushTypeDef {
    SolidColor,
    ImageTile,
    ImageFill,
    ImageUniform,
    ImageUniformToFill,
}

/// Leafturn's look: how dense the chrome is, and which look pack it wears.
#[derive(Serialize, Deserialize)]
struct LookValues {
    #[serde(rename = "Density", with = "DensityDef")]
    density: Density,
    /// The look pack folder; empty for none.
    #[serde(rename = "Pack")]
    pack: String,
    #[serde(rename = "ApplyLayout")]
    apply_layout: bool,
    #[serde(rename = "ApplyKeymap")]
    apply_keymap: bool,
}

impl LookValues {
    fn of(settings: &NativeSettings) -> Self {
        let look = &settings.look;
        Self {
            density: look.density,
            pack: look
                .pack
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            apply_layout: look.opt_in.layout,
            apply_keymap: look.opt_in.keymap,
        }
    }

    fn settings(&self) -> LookSettings {
        LookSettings {
            density: self.density,
            pack: (!self.pack.is_empty()).then(|| self.pack.clone().into()),
            opt_in: lt_theme::OptIn {
                layout: self.apply_layout,
                keymap: self.apply_keymap,
            },
        }
    }
}

impl Default for LookValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Density")]
enum DensityDef {
    Compact,
    Comfortable,
    Touch,
}

/// An opaque colour as `#RRGGBB`. Either case loads; saving writes upper case.
mod hex {
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub(super) fn serialize<S: Serializer>(
        [r, g, b, _]: &[u8; 4],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("#{r:02X}{g:02X}{b:02X}"))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[u8; 4], D::Error> {
        let text = String::deserialize(deserializer)?;
        parse(&text).ok_or_else(|| D::Error::custom(format!("expected #RRGGBB, found {text:?}")))
    }

    pub(super) fn parse(text: &str) -> Option<[u8; 4]> {
        let digits = text.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        Some([channel(0)?, channel(2)?, channel(4)?, 255])
    }
}

/// The `FilmStripConfig` values the reader acts on.
#[derive(Serialize, Deserialize)]
struct FilmStripValues {
    #[serde(rename = "ImageWidth")]
    image_width: f64,
}

impl Default for FilmStripValues {
    fn default() -> Self {
        Self {
            image_width: FilmStripSettings::default().image_width,
        }
    }
}

/// The `SliderConfig` values the reader acts on.
#[derive(Serialize, Deserialize)]
struct SliderValues {
    #[serde(rename = "IsEnabled")]
    is_enabled: bool,
    #[serde(rename = "Thickness")]
    thickness: f64,
    #[serde(rename = "SliderIndexLayout", with = "SliderIndexLayoutDef")]
    index_layout: SliderIndexLayout,
    #[serde(rename = "SliderDirection", with = "SliderDirectionDef")]
    direction: SliderDirection,
    #[serde(rename = "IsSyncPageMode")]
    is_sync_page_mode: bool,
    #[serde(rename = "MouseWheelAction", with = "SliderMouseWheelActionDef")]
    mouse_wheel_action: SliderMouseWheelAction,
    #[serde(rename = "IsSliderLinkedFilmStrip")]
    is_linked_film_strip: bool,
    #[serde(rename = "IsHidePageSlider")]
    is_hide_page_slider: bool,
    #[serde(rename = "IsHidePageSliderInAutoHideMode")]
    is_hide_page_slider_in_auto_hide_mode: bool,
    #[serde(rename = "Opacity")]
    opacity: f64,
}

impl SliderValues {
    fn of(settings: &NativeSettings) -> Self {
        let slider = settings.slider;
        Self {
            is_enabled: slider.is_enabled,
            thickness: slider.thickness,
            index_layout: slider.index_layout,
            direction: slider.direction,
            is_sync_page_mode: slider.is_sync_page_mode,
            mouse_wheel_action: slider.mouse_wheel_action,
            is_linked_film_strip: slider.is_linked_film_strip,
            is_hide_page_slider: slider.is_hide_page_slider,
            is_hide_page_slider_in_auto_hide_mode: slider.is_hide_page_slider_in_auto_hide_mode,
            opacity: slider.opacity,
        }
    }

    fn settings(&self) -> SliderSettings {
        SliderSettings {
            is_enabled: self.is_enabled,
            thickness: self.thickness,
            index_layout: self.index_layout,
            direction: self.direction,
            is_sync_page_mode: self.is_sync_page_mode,
            mouse_wheel_action: self.mouse_wheel_action,
            is_linked_film_strip: self.is_linked_film_strip,
            is_hide_page_slider: self.is_hide_page_slider,
            is_hide_page_slider_in_auto_hide_mode: self.is_hide_page_slider_in_auto_hide_mode,
            opacity: self.opacity,
        }
    }
}

impl Default for SliderValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SliderIndexLayout")]
enum SliderIndexLayoutDef {
    None,
    Left,
    Right,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SliderDirection")]
enum SliderDirectionDef {
    LeftToRight,
    RightToLeft,
    SyncBookReadDirection,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SliderMouseWheelAction")]
enum SliderMouseWheelActionDef {
    MovePage,
    CommandDependent,
}

/// The `ImageStandardConfig` values the reader acts on.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct ImageStandardValues(#[serde(with = "ImageStandardDef")] ImageStandardSettings);

#[derive(Serialize, Deserialize)]
#[serde(remote = "ImageStandardSettings")]
struct ImageStandardDef {
    #[serde(rename = "IsAnimatedGifEnabled")]
    is_animated_gif_enabled: bool,
    #[serde(rename = "IsAnimatedPngEnabled")]
    is_animated_png_enabled: bool,
    #[serde(rename = "IsAnimatedWebpEnabled")]
    is_animated_webp_enabled: bool,
}

/// The `ImageSvgConfig` values the reader acts on.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct ImageSvgValues(#[serde(with = "ImageSvgDef")] ImageSvgSettings);

#[derive(Serialize, Deserialize)]
#[serde(remote = "ImageSvgSettings")]
struct ImageSvgDef {
    #[serde(rename = "IsEnabled")]
    is_enabled: bool,
}

/// The `PerformanceConfig` values the reader acts on.
#[derive(Serialize, Deserialize)]
struct PerformanceValues {
    #[serde(rename = "IsLoadingPageVisible")]
    is_loading_page_visible: bool,
}

// Upstream's default is on, which `bool`'s is not.
impl Default for PerformanceValues {
    fn default() -> Self {
        Self {
            is_loading_page_visible: true,
        }
    }
}

/// The `NoticeConfig` values the reader acts on.
#[derive(Default, Serialize, Deserialize)]
struct NoticeValues {
    #[serde(rename = "NowLoadingShowMessageStyle", with = "ShowMessageStyleDef")]
    now_loading_show_message_style: ShowMessageStyle,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ShowMessageStyle")]
enum ShowMessageStyleDef {
    None,
    Normal,
    NormalIconOnly,
    Tiny,
    TinyIconOnly,
}

/// Nested-archive ancestry budget values in `settings.toml`.
#[derive(Serialize, Deserialize)]
struct NestedArchiveValues {
    #[serde(rename = "AllowRaisedLimits")]
    allow_raised_limits: bool,
    #[serde(rename = "MaxDepth")]
    max_depth: u32,
    #[serde(rename = "MaxEntries")]
    max_entries: u64,
    #[serde(rename = "MaxReadBytes")]
    max_read_bytes: u64,
    #[serde(rename = "MaxExpandedBytes")]
    max_expanded_bytes: u64,
    #[serde(rename = "MaxExpansionRatio")]
    max_expansion_ratio: u32,
    #[serde(rename = "MaxSpoolBytes")]
    max_spool_bytes: u64,
}

impl NestedArchiveValues {
    fn of(settings: &NativeSettings) -> Self {
        let nested = settings.nested_archive;
        Self {
            allow_raised_limits: nested.allow_raised_limits,
            max_depth: nested.limits.max_depth,
            max_entries: nested.limits.max_entries,
            max_read_bytes: nested.limits.max_read_bytes,
            max_expanded_bytes: nested.limits.max_expanded_bytes,
            max_expansion_ratio: nested.limits.max_expansion_ratio,
            max_spool_bytes: nested.limits.max_spool_bytes,
        }
    }

    const fn settings(&self) -> NestedArchiveSettings {
        NestedArchiveSettings {
            allow_raised_limits: self.allow_raised_limits,
            limits: NestedArchiveLimits {
                max_depth: self.max_depth,
                max_entries: self.max_entries,
                max_read_bytes: self.max_read_bytes,
                max_expanded_bytes: self.max_expanded_bytes,
                max_expansion_ratio: self.max_expansion_ratio,
                max_spool_bytes: self.max_spool_bytes,
            },
        }
    }
}

impl Default for NestedArchiveValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

/// The `LoupeConfig` values.
#[derive(Serialize, Deserialize)]
struct LoupeValues {
    #[serde(rename = "IsLoupeCenter")]
    is_loupe_center: bool,
    #[serde(rename = "MinimumScale")]
    minimum_scale: f64,
    #[serde(rename = "MaximumScale")]
    maximum_scale: f64,
    #[serde(rename = "DefaultScale")]
    default_scale: f64,
    #[serde(rename = "ScaleStep")]
    scale_step: f64,
    #[serde(rename = "IsResetByRestart")]
    is_reset_by_restart: bool,
    #[serde(rename = "IsResetByPageChanged")]
    is_reset_by_page_changed: bool,
    #[serde(rename = "IsWheelScalingEnabled")]
    is_wheel_scaling_enabled: bool,
    #[serde(rename = "Speed")]
    speed: f64,
    #[serde(rename = "IsEscapeKeyEnabled")]
    is_escape_key_enabled: bool,
    #[serde(rename = "IsVisibleLoupeInfo")]
    is_visible_loupe_info: bool,
    #[serde(rename = "IsBaseOnOriginal")]
    is_base_on_original: bool,
}

impl LoupeValues {
    fn of(settings: &NativeSettings) -> Self {
        let loupe = settings.loupe;
        Self {
            is_loupe_center: loupe.is_loupe_center,
            minimum_scale: loupe.minimum_scale,
            maximum_scale: loupe.maximum_scale,
            default_scale: loupe.default_scale,
            scale_step: loupe.scale_step,
            is_reset_by_restart: loupe.is_reset_by_restart,
            is_reset_by_page_changed: loupe.is_reset_by_page_changed,
            is_wheel_scaling_enabled: loupe.is_wheel_scaling_enabled,
            speed: loupe.speed,
            is_escape_key_enabled: loupe.is_escape_key_enabled,
            is_visible_loupe_info: loupe.is_visible_loupe_info,
            is_base_on_original: loupe.is_base_on_original,
        }
    }

    fn settings(&self) -> LoupeSettings {
        LoupeSettings {
            is_loupe_center: self.is_loupe_center,
            minimum_scale: self.minimum_scale,
            maximum_scale: self.maximum_scale,
            default_scale: self.default_scale,
            scale_step: self.scale_step,
            is_reset_by_restart: self.is_reset_by_restart,
            is_reset_by_page_changed: self.is_reset_by_page_changed,
            is_wheel_scaling_enabled: self.is_wheel_scaling_enabled,
            speed: self.speed,
            is_escape_key_enabled: self.is_escape_key_enabled,
            is_visible_loupe_info: self.is_visible_loupe_info,
            is_base_on_original: self.is_base_on_original,
        }
    }
}

impl Default for LoupeValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

/// The `MouseConfig` long-press values the reader acts on.
#[derive(Serialize, Deserialize)]
struct MouseValues {
    #[serde(rename = "LongButtonDownMode", with = "LongButtonDownModeDef")]
    long_button_down_mode: LongButtonDownMode,
    #[serde(rename = "LongButtonDownTime")]
    long_button_down_time: f64,
}

impl MouseValues {
    fn of(settings: &NativeSettings) -> Self {
        Self {
            long_button_down_mode: settings.mouse.long_button_down_mode,
            long_button_down_time: settings.mouse.long_button_down_time,
        }
    }

    fn settings(&self) -> MouseSettings {
        MouseSettings {
            long_button_down_mode: self.long_button_down_mode,
            long_button_down_time: self.long_button_down_time,
        }
    }
}

impl Default for MouseValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "LongButtonDownMode")]
enum LongButtonDownModeDef {
    None,
    Loupe,
}

#[derive(Serialize, Deserialize)]
struct ArchiveValues {
    #[serde(rename = "Pdf")]
    pdf: PdfArchiveValues,
}

#[derive(Serialize, Deserialize)]
struct PdfArchiveValues {
    #[serde(rename = "IsEnabled")]
    is_enabled: bool,
    #[serde(rename = "SupportFileTypes")]
    support_file_types: Vec<String>,
    #[serde(rename = "RenderSize")]
    render_size: [u32; 2],
}

impl ArchiveValues {
    fn of(settings: &NativeSettings) -> Self {
        Self {
            pdf: PdfArchiveValues {
                is_enabled: settings.pdf.is_enabled,
                support_file_types: settings.pdf.support_file_types.clone(),
                render_size: [settings.pdf.render_size.0, settings.pdf.render_size.1],
            },
        }
    }
}

impl Default for ArchiveValues {
    fn default() -> Self {
        Self::of(&NativeSettings::default())
    }
}

impl PdfArchiveValues {
    fn settings(&self) -> PdfArchiveSettings {
        PdfArchiveSettings {
            is_enabled: self.is_enabled,
            support_file_types: self.support_file_types.clone(),
            render_size: (self.render_size[0], self.render_size[1]),
        }
    }
}
