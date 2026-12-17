//! The declarative catalogue of user-facing native settings.
//!
//! The settings window builds its pages, controls and search from these
//! entries alone. An entry names its `settings.toml` path, which is NeeView
//! 46.3's config path wherever the concept is unchanged, so one table gives
//! the window its reads, validated writes, defaults and search by either name.
//! Tests hold the catalogue to the native serde schema and the upstream one.

use lt_i18n::Language;
use toml::Value;

use super::{NativeSettings, SettingIssue, schema};

mod localized;

/// A page of the settings window, in navigation order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    /// Theme and canvas.
    Appearance,
    /// The template a book opens with.
    Book,
    /// Where each book value comes from when a book opens.
    Opening,
    /// Rotation, zoom, start position, motion, the loading placeholder and the
    /// filmstrip.
    View,
    /// The page slider along the bottom of the reader.
    Slider,
    /// Magnifying glass (loupe) mode and hold-to-zoom long press.
    Loupe,
}

impl Page {
    /// Every page, in navigation order.
    pub const ALL: [Self; 6] = [
        Self::Appearance,
        Self::Book,
        Self::Opening,
        Self::View,
        Self::Slider,
        Self::Loupe,
    ];

    /// The page's navigation title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Book => "Book defaults",
            Self::Opening => "Opening books",
            Self::View => "View",
            Self::Slider => "Slider",
            Self::Loupe => "Loupe",
        }
    }

    /// One sentence shown under the page title.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Appearance => "Colours of the reader and the canvas behind the pages.",
            Self::Book => "The values a book opens with when its policy uses the default.",
            Self::Opening => {
                "Where each value comes from when a book opens. Restore uses what that book \
                 last used, and Continue keeps the previous book's value."
            }
            Self::View => {
                "Rotation, zoom, start position, motion, the loading placeholder and the \
                 filmstrip, shared by every book."
            }
            Self::Slider => {
                "The page slider along the bottom of the reader: whether it shows or hides \
                 itself, its size, opacity, direction, page number and wheel."
            }
            Self::Loupe => {
                "Magnifying glass magnification, panning, on-screen indicator, reset rules and \
                 hold-to-zoom long press."
            }
        }
    }

    /// The page's settings, in display order.
    pub fn settings(self) -> impl Iterator<Item = &'static Setting> {
        SETTINGS.iter().filter(move |setting| setting.page == self)
    }

    /// The page's rows, in display order: its settings less those shown
    /// with the choice they refine.
    pub fn rows(self) -> impl Iterator<Item = &'static Setting> {
        self.settings().filter(|setting| setting.refines.is_none())
    }
}

/// One setting: where it lives, what it is called and how it is edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Setting {
    /// `Table.Key` in `settings.toml`. The table may be dotted, as
    /// `Image.Standard` is, and so may the key.
    pub path: &'static str,
    /// The page that shows it.
    pub page: Page,
    /// Leafturn's name for it.
    pub label: &'static str,
    /// What it does, in one sentence, or empty when the page summary says it.
    pub description: &'static str,
    /// The control that edits it.
    pub control: Control,
    /// NeeView 46.3's config path for the same setting, if it has one.
    pub neeview: Option<&'static str>,
    /// The choice this setting refines, which shows and edits it.
    pub refines: Option<Refines>,
}

/// A choice of another setting that a setting refines, as the Black canvas
/// colour refines the Black canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refines {
    /// The `settings.toml` path of the choice setting.
    pub setting: &'static str,
    /// The spelling of the choice.
    pub choice: &'static str,
}

/// How a setting is edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    /// One of a fixed set of spellings.
    Choice(&'static [Choice]),
    /// On or off.
    Toggle,
    /// A number stepped within a range.
    Number(Range),
    /// An opaque `#RRGGBB` colour, typed or picked from named presets.
    Color(&'static [Choice]),
}

/// One value of a choice and its label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The case-sensitive spelling in `settings.toml`.
    pub value: &'static str,
    /// Leafturn's name for it.
    pub label: &'static str,
}

/// The values a number control steps through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    /// Lowest value the control offers.
    pub min: f64,
    /// Highest value the control offers.
    pub max: f64,
    /// Distance between offered values.
    pub step: f64,
    /// How the value is shown.
    pub unit: Unit,
}

/// How a number is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// Seconds, to two places.
    Seconds,
    /// Whole degrees, with zero shown as off.
    Degrees,
    /// A scale factor shown as a percentage.
    Percent,
    /// A plain ratio, to two places.
    Ratio,
    /// Whole logical pixels.
    Pixels,
    /// A loupe magnification factor shown as `×2.0`.
    Magnification,
}

impl Range {
    /// The offered value `steps` steps from `value`, kept in range. A value
    /// between offered values first moves to one of them.
    #[must_use]
    pub fn step(self, value: f64, steps: i32) -> f64 {
        let offset = ((value - self.min) / self.step).round() + f64::from(steps);
        let stepped = self.min + offset * self.step;
        // Round to the step's decimal places, so 7 × 0.05 is 0.35 and saves
        // as 0.35 rather than 0.35000000000000003.
        let places = (0..6)
            .find(|places| {
                let scaled = self.step * 10f64.powi(*places);
                (scaled - scaled.round()).abs() < 1e-9
            })
            .unwrap_or(6);
        let scale = 10f64.powi(places);
        ((stepped * scale).round() / scale).clamp(self.min, self.max)
    }

    /// The value as the control shows it.
    #[must_use]
    pub fn format(self, value: f64) -> String {
        match self.unit {
            Unit::Seconds => format!("{value:.2} s"),
            Unit::Degrees if value == 0.0 => "Off".into(),
            Unit::Degrees => format!("{value:.0}°"),
            Unit::Percent => format!("{:.0}%", value * 100.0),
            Unit::Ratio => format!("{value:.2}"),
            Unit::Pixels => format!("{value:.0} px"),
            Unit::Magnification => format!("×{value:.1}"),
        }
    }
}

/// A setting's value, independent of the file format.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    /// A choice's spelling.
    Text(String),
    /// A toggle.
    Bool(bool),
    /// A number.
    Number(f64),
}

impl SettingValue {
    fn from_toml(value: &Value) -> Self {
        match value {
            Value::String(text) => Self::Text(text.clone()),
            Value::Boolean(on) => Self::Bool(*on),
            Value::Float(number) => Self::Number(*number),
            // The only integer, EffectProfileId, is not catalogued.
            other => unreachable!("no catalogued setting holds {} values", other.type_str()),
        }
    }

    fn to_toml(&self) -> Value {
        match self {
            Self::Text(text) => Value::String(text.clone()),
            Self::Bool(on) => Value::Boolean(*on),
            Self::Number(number) => Value::Float(*number),
        }
    }
}

impl Setting {
    /// The `settings.toml` table.
    #[must_use]
    pub fn table(&self) -> &'static str {
        self.split().0
    }

    /// The key within its table.
    #[must_use]
    pub fn key(&self) -> &'static str {
        self.split().1
    }

    /// A table may be dotted, as `Image.Standard` is, and so may a key, as
    /// `CustomBackground.Color` is, so the table is the longest native table
    /// the path starts with.
    fn split(&self) -> (&'static str, &'static str) {
        let path = self.path;
        schema::TABLES
            .into_iter()
            .filter_map(|table| Some((table, path.strip_prefix(table)?.strip_prefix('.')?)))
            .max_by_key(|(table, _)| table.len())
            .expect("paths are Table.Key")
    }

    /// The current value.
    #[must_use]
    pub fn value(&self, settings: &NativeSettings) -> SettingValue {
        let table = schema::full_table(settings, self.table()).expect("catalogued table");
        // A dotted key, such as `CustomBackground.Color`, is in a nested table.
        let mut parts = self.key().split('.');
        let first = table
            .get(parts.next().expect("a key has a part"))
            .expect("catalogued key");
        let value = parts.fold(first, |value, part| {
            value.get(part).expect("catalogued nested key")
        });
        SettingValue::from_toml(value)
    }

    /// The value a sparse file leaves out.
    #[must_use]
    pub fn default_value(&self) -> SettingValue {
        self.value(&NativeSettings::default())
    }

    /// Whether saving would leave the key out of `settings.toml`.
    #[must_use]
    pub fn is_default(&self, settings: &NativeSettings) -> bool {
        self.value(settings) == self.default_value()
    }

    /// Changes the value, validated as loading the file would validate it.
    /// On failure the settings are unchanged.
    ///
    /// # Errors
    ///
    /// Returns the issue a load would report for the value.
    pub fn set(
        &self,
        settings: &mut NativeSettings,
        value: &SettingValue,
    ) -> Result<(), SettingIssue> {
        schema::assign(settings, self.table(), self.key(), value.to_toml())
    }

    /// Returns the setting to its default, which a save leaves out.
    pub fn reset(&self, settings: &mut NativeSettings) {
        self.set(settings, &self.default_value())
            .expect("defaults are valid");
    }

    /// Whether every whitespace-separated term of `query` occurs, ignoring
    /// case, in the Leafturn name, the description, the page, a choice, the
    /// `settings.toml` or NeeView path, or the words of the NeeView key. The
    /// label and choices count in the interface language as well as English,
    /// and NeeView's own label for the setting in both, so either reader's
    /// name finds it.
    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        let mut text = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            self.label,
            self.description,
            self.page.title(),
            self.page.localized_title(),
            self.path,
            split_words(self.key()),
        );
        if let Some(neeview) = self.neeview {
            text.push('\n');
            text.push_str(neeview);
        }
        if let Control::Choice(choices) | Control::Color(choices) = self.control {
            for choice in choices {
                text.push('\n');
                text.push_str(choice.label);
                text.push('\n');
                text.push_str(choice.value);
            }
        }
        for name in self.other_names(lt_i18n::ui()) {
            text.push('\n');
            text.push_str(&name);
        }
        let text = text.to_lowercase();
        let mut terms = query.split_whitespace().peekable();
        terms.peek().is_some() && terms.all(|term| text.contains(&term.to_lowercase()))
    }

    /// The setting whose row shows this one: the setting it refines, or
    /// itself.
    #[must_use]
    pub fn row(&'static self) -> &'static Setting {
        self.refines.map_or(self, |refines| {
            find(refines.setting).expect("a refined setting is catalogued")
        })
    }

    /// The settings that refine one of this setting's choices, in catalogue
    /// order.
    pub fn refinements(&self) -> impl Iterator<Item = &'static Setting> {
        SETTINGS.iter().filter(move |setting| {
            setting
                .refines
                .is_some_and(|refines| refines.setting == self.path)
        })
    }

    /// The setting that refines `choice` of this one, if any.
    #[must_use]
    pub fn refinement(&self, choice: &str) -> Option<&'static Setting> {
        self.refinements().find(|setting| {
            setting
                .refines
                .is_some_and(|refines| refines.choice == choice)
        })
    }

    /// Whether `query` matches this setting's row: the setting or one that
    /// refines it.
    #[must_use]
    pub fn row_matches(&self, query: &str) -> bool {
        self.matches(query) || self.refinements().any(|setting| setting.matches(query))
    }

    /// Whether `query` names this setting exactly, ignoring case: by its
    /// English or interface-language label, NeeView's label in English or
    /// the interface language, or either path.
    #[must_use]
    pub fn named_by(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        let neeview_labels = self.upstream_label_key().map_or_else(Vec::new, |key| {
            [
                lt_i18n::Localizer::shared(lt_i18n::Language::English),
                lt_i18n::ui(),
            ]
            .into_iter()
            .filter_map(|localizer| localizer.neeview(&key, &[]))
            .collect()
        });
        [self.label, self.localized_label(), self.path]
            .into_iter()
            .chain(self.neeview)
            .chain(neeview_labels.iter().map(String::as_str))
            .any(|name| name.to_lowercase() == query)
    }
}

/// `IsKeepAngleBooks` as `Is Keep Angle Books`, so NeeView's key reads as words.
fn split_words(key: &str) -> String {
    let mut words = String::with_capacity(key.len() + 8);
    for (index, c) in key.char_indices() {
        if index > 0 && c.is_ascii_uppercase() {
            words.push(' ');
        }
        words.push(c);
    }
    words
}

/// Every catalogued setting, in page and display order.
///
/// The slice is the same whatever the interface language, so a setting found
/// before a language switch is still one of these after it. Ask a setting for
/// its name in the interface language with [`Setting::localized_label`].
#[must_use]
pub fn all() -> &'static [Setting] {
    SETTINGS
}

/// The setting at a `settings.toml` or NeeView path.
#[must_use]
pub fn find(path: &str) -> Option<&'static Setting> {
    SETTINGS
        .iter()
        .find(|setting| setting.path == path || setting.neeview == Some(path))
}

/// The settings matching `query`, best first: exact names, then catalogue order.
#[must_use]
pub fn search(query: &str) -> Vec<&'static Setting> {
    let mut found: Vec<_> = SETTINGS
        .iter()
        .filter(|setting| setting.matches(query))
        .collect();
    found.sort_by_key(|setting| !setting.named_by(query));
    found
}

/// Native settings the window leaves out, and why.
pub const HIDDEN: &[(&str, &str)] = &[
    (
        "BookSetting.*",
        "Current book values change from the reader's commands.",
    ),
    (
        "Book.PageEndAction",
        "Only None has a behaviour yet: the others wait for the bookshelf, loop and dialog work.",
    ),
    (
        "BookSettingDefault.EffectProfileId",
        "Profiles are picked in the Effects panel; the window has no profile list yet.",
    ),
    (
        "BookSettingPolicy.EffectProfileId",
        "Profiles are picked in the Effects panel; the window has no profile list yet.",
    ),
    (
        "EffectProfiles.*",
        "The Effects panel edits effect profiles and their layers.",
    ),
    (
        "Background.CustomBackground.ImageFileName",
        "The settings window has no file field yet; settings.toml sets the image.",
    ),
    (
        "Look.Pack",
        "The settings window has no folder field yet; settings.toml names the look pack.",
    ),
    (
        "NestedArchive.*",
        "Nested-archive safety limits are opt-in overrides in settings.toml.",
    ),
    (
        "Archive.Pdf.SupportFileTypes",
        "The settings window has no file-extension list control yet; settings.toml sets PDF extensions.",
    ),
    (
        "Archive.Pdf.RenderSize",
        "The settings window has no size control yet; settings.toml sets the PDF render floor.",
    ),
];

const fn choice(value: &'static str, label: &'static str) -> Choice {
    Choice { value, label }
}

const fn setting(
    page: Page,
    path: &'static str,
    label: &'static str,
    description: &'static str,
    control: Control,
) -> Setting {
    Setting {
        path,
        page,
        label,
        description,
        control,
        neeview: Some(path),
        refines: None,
    }
}

impl Setting {
    /// The same setting, shown and edited with `choice` of the setting at
    /// `setting`.
    const fn refining(self, setting: &'static str, choice: &'static str) -> Self {
        Self {
            refines: Some(Refines { setting, choice }),
            ..self
        }
    }
}

/// A setting NeeView 46.3 has no config path for.
const fn leafturn(
    page: Page,
    path: &'static str,
    label: &'static str,
    description: &'static str,
    control: Control,
) -> Setting {
    Setting {
        neeview: None,
        ..setting(page, path, label, description, control)
    }
}

const THEME: &[Choice] = &[
    choice("System", "System"),
    choice("Light", "Light"),
    choice("Dark", "Dark"),
];
const CANVAS: &[Choice] = &[
    choice("Themed", "Match theme"),
    choice("Black", "Black"),
    choice("White", "White"),
    choice("Auto", "Match page"),
    choice("Check", "Checkerboard"),
    choice("CheckDark", "Dark checkerboard"),
    choice("Custom", "Custom"),
];
const BRUSH: &[Choice] = &[
    choice("SolidColor", "Colour"),
    choice("ImageTile", "Tiled image"),
    choice("ImageFill", "Stretched image"),
    choice("ImageUniform", "Whole image"),
    choice("ImageUniformToFill", "Filling image"),
];
const CUSTOM_CANVASES: &[Choice] = &[
    choice("#D3D3D3", "Light grey"),
    choice("#808080", "Grey"),
    choice("#2B2B2B", "Dark grey"),
    choice("#F4F1EA", "Paper"),
];
const DENSITY: &[Choice] = &[
    choice("Compact", "Compact"),
    choice("Comfortable", "Comfortable"),
    choice("Touch", "Touch, 44 px targets"),
];
const DARK_CANVASES: &[Choice] = &[
    choice("#000000", "Black"),
    choice("#141414", "Charcoal"),
    choice("#101820", "Night blue"),
    choice("#1C1814", "Umber"),
];
const LIGHT_CANVASES: &[Choice] = &[
    choice("#FFFFFF", "White"),
    choice("#F4F1EA", "Paper"),
    choice("#E6E6E6", "Light grey"),
    choice("#EEF2F7", "Cool white"),
];
const SLIDER_DIRECTION: &[Choice] = &[
    choice("LeftToRight", "Left to right"),
    choice("RightToLeft", "Right to left"),
    choice("SyncBookReadDirection", "Follow the reading direction"),
];
const SLIDER_INDEX: &[Choice] = &[
    choice("None", "Hidden"),
    choice("Left", "Left of the slider"),
    choice("Right", "Right of the slider"),
];
const SLIDER_WHEEL: &[Choice] = &[
    choice("MovePage", "Turn pages"),
    choice("CommandDependent", "Do what the wheel does over the page"),
];
const PAGE_MODE: &[Choice] = &[
    choice("SinglePage", "Single page"),
    choice("WidePage", "Facing pages"),
];
const READ_ORDER: &[Choice] = &[
    choice("RightToLeft", "Right to left"),
    choice("LeftToRight", "Left to right"),
];
const SORT: &[Choice] = &[
    choice("Entry", "Entry"),
    choice("FileName", "Filename"),
    choice("FileNameDescending", "Filename descending"),
];
const AUTO_ROTATE: &[Choice] = &[
    choice("None", "Off"),
    choice("Left", "Left"),
    choice("Right", "Right"),
    choice("ForcedLeft", "Always left"),
    choice("ForcedRight", "Always right"),
];
const POLICY: &[Choice] = &[
    choice("Default", "Default"),
    choice("Continue", "Continue"),
    choice("RestoreOrDefault", "Restore or default"),
    choice("RestoreOrContinue", "Restore or continue"),
    choice("RestoreOrDefaultReset", "Restore or default, reset"),
];
const PAGE_POLICY: &[Choice] = &[
    choice("Default", "First page"),
    choice("RestoreOrDefault", "Restore"),
    choice("RestoreOrDefaultReset", "Restore, restart finished books"),
];
const CENTER: &[Choice] = &[
    choice("View", "View"),
    choice("Target", "Page"),
    choice("Cursor", "Pointer"),
    choice("Auto", "Automatic"),
];
const AUTO_ROTATE_POLICY: &[Choice] = &[
    choice("FitToViewArea", "Match the view"),
    choice("ToLandscape", "Landscape"),
    choice("ToPortrait", "Portrait"),
];
const HORIZONTAL: &[Choice] = &[
    choice("Center", "Centre"),
    choice("Left", "Left"),
    choice("Right", "Right"),
    choice("DirectionDependent", "Turn direction"),
    choice("BindingDirectionDependent", "Binding side"),
    choice("CenterOrLeft", "Centre, else left"),
    choice("CenterOrRight", "Centre, else right"),
    choice("CenterOrDirectionDependent", "Centre, else turn direction"),
    choice(
        "CenterOrBindingDirectionDependent",
        "Centre, else binding side",
    ),
];
const VERTICAL: &[Choice] = &[
    choice("Center", "Centre"),
    choice("Top", "Top"),
    choice("Bottom", "Bottom"),
    choice("DirectionDependent", "Turn direction"),
    choice("CenterOrTop", "Centre, else top"),
    choice("CenterOrBottom", "Centre, else bottom"),
    choice("CenterOrDirectionDependent", "Centre, else turn direction"),
];
const MOVEMENT: &[Choice] = &[
    choice("None", "Free"),
    choice("LimitToScreen", "Keep in view"),
    choice("LockUntilResized", "Lock until larger"),
    choice("Snap", "Snap back"),
];
const PAGE_MOVE: &[Choice] = &[choice("Scroll", "Slide"), choice("Fade", "Fade")];
const STRIP_ORIENTATION: &[Choice] = &[
    choice("Horizontal", "Horizontal panorama"),
    choice("Vertical", "Vertical webtoon"),
];
const SLIDESHOW_END: &[Choice] = &[
    choice("None", "Stop at end"),
    choice("Loop", "Loop"),
    choice("SeamlessLoop", "Seamless loop"),
];
const SLIDESHOW_DIRECTION: &[Choice] =
    &[choice("Forward", "Forward"), choice("Backward", "Backward")];
const LOADING_STYLE: &[Choice] = &[
    choice("None", "Never"),
    choice("Normal", "Message"),
    choice("NormalIconOnly", "Icon"),
    choice("Tiny", "Small message"),
    choice("TinyIconOnly", "Small icon"),
];
const LONG_BUTTON_DOWN_MODE: &[Choice] = &[choice("None", "Off"), choice("Loupe", "Loupe")];
const SECONDS: Control = Control::Number(Range {
    min: 0.0,
    max: 1.0,
    step: 0.05,
    unit: Unit::Seconds,
});

const LANGUAGES: &[Choice] = &[
    choice(Language::English.code(), "English"),
    choice(Language::Spanish.code(), "Español"),
    choice(Language::Italian.code(), "Italiano"),
    choice(Language::Japanese.code(), "日本語 (Japanese)"),
    choice(Language::Korean.code(), "한국어 (Korean)"),
    choice(Language::BrazilianPortuguese.code(), "Português (Brasil)"),
    choice(Language::Russian.code(), "Русский"),
    choice(
        Language::SimplifiedChinese.code(),
        "简体中文 (Simplified Chinese)",
    ),
    choice(
        Language::TraditionalChinese.code(),
        "繁體中文 (Traditional Chinese)",
    ),
];

static SETTINGS: &[Setting] = &[
    // Appearance
    setting(
        Page::Appearance,
        "Theme.ThemeType",
        "Theme",
        "The reader's colours. System follows the OS light or dark appearance.",
        Control::Choice(THEME),
    ),
    setting(
        Page::Appearance,
        "System.Language",
        "Language",
        "The reader interface changes immediately.",
        Control::Choice(LANGUAGES),
    ),
    setting(
        Page::Appearance,
        "Background.BackgroundType",
        "Canvas",
        "The colour behind the pages. Black and White paint the shade picked from their \
         menus, and Match page takes the main colour of the outer border of the pages on screen.",
        Control::Choice(CANVAS),
    ),
    leafturn(
        Page::Appearance,
        "Background.AutoIntensity",
        "Page colour strength",
        "How far Match page moves from the theme's canvas towards the page's colour. It \
         stops sooner where the toolbar, list or loading icon would lose contrast.",
        Control::Number(Range {
            min: 0.0,
            max: 1.0,
            step: 0.05,
            unit: Unit::Percent,
        }),
    ),
    leafturn(
        Page::Appearance,
        "Background.BlackColor",
        "Black canvas colour",
        "What the Black canvas paints.",
        Control::Color(DARK_CANVASES),
    )
    .refining("Background.BackgroundType", "Black"),
    leafturn(
        Page::Appearance,
        "Background.WhiteColor",
        "White canvas colour",
        "What the White canvas paints.",
        Control::Color(LIGHT_CANVASES),
    )
    .refining("Background.BackgroundType", "White"),
    setting(
        Page::Appearance,
        "Background.CustomBackground.Type",
        "Custom canvas",
        "What the Custom canvas paints: its colour alone, or the image settings.toml names \
         over it.",
        Control::Choice(BRUSH),
    ),
    setting(
        Page::Appearance,
        "Background.CustomBackground.Color",
        "Custom canvas colour",
        "The Custom canvas's colour, under its image.",
        Control::Color(CUSTOM_CANVASES),
    )
    .refining("Background.BackgroundType", "Custom"),
    leafturn(
        Page::Appearance,
        "Look.Density",
        "Density",
        "How large the toolbar, lists and their targets are. Touch makes every target at \
         least 44 pixels.",
        Control::Choice(DENSITY),
    ),
    leafturn(
        Page::Appearance,
        "Look.ApplyLayout",
        "Use the look pack's layout",
        "A look pack's layout.toml chooses the panels a book opens with only while this is \
         on.",
        Control::Toggle,
    ),
    leafturn(
        Page::Appearance,
        "Look.ApplyKeymap",
        "Use the look pack's shortcuts",
        "A look pack's keymap.toml changes shortcuts only while this is on. Your own \
         changes still apply over it.",
        Control::Toggle,
    ),
    // Book defaults
    leafturn(
        Page::Book,
        "System.UseLocalizedFilenameSort",
        "Sort filenames in the interface language",
        "Applies to Filename page order when you open a book. Off uses the compatibility order.",
        Control::Toggle,
    ),
    setting(
        Page::Book,
        "BookSettingDefault.PageMode",
        "Page mode",
        "Show one page at a time or two facing pages.",
        Control::Choice(PAGE_MODE),
    ),
    setting(
        Page::Book,
        "BookSettingDefault.BookReadOrder",
        "Reading order",
        "The direction the pages of a book run.",
        Control::Choice(READ_ORDER),
    ),
    setting(
        Page::Book,
        "BookSettingDefault.IsSupportedDividePage",
        "Divide landscape pages",
        "In single page mode, show each half of a landscape page in turn.",
        Control::Toggle,
    ),
    setting(
        Page::Book,
        "BookSettingDefault.IsSupportedWidePage",
        "Landscape pages alone",
        "In facing pages, give a landscape page a spread of its own.",
        Control::Toggle,
    ),
    setting(
        Page::Book,
        "BookSettingDefault.IsSupportedSingleFirstPage",
        "First page alone",
        "In facing pages, show the first page by itself.",
        Control::Toggle,
    ),
    setting(
        Page::Book,
        "BookSettingDefault.IsSupportedSingleLastPage",
        "Last page alone",
        "In facing pages, show the last page by itself.",
        Control::Toggle,
    ),
    setting(
        Page::Book,
        "BookSettingDefault.IsRecursiveFolder",
        "Include subfolders",
        "Read the images in subfolders as part of a folder book.",
        Control::Toggle,
    ),
    setting(
        Page::Book,
        "BookSettingDefault.SortMode",
        "Page order",
        "Entry keeps the book's order. Filename sorts by name in either direction.",
        Control::Choice(SORT),
    ),
    setting(
        Page::Book,
        "BookSettingDefault.AutoRotate",
        "Auto-rotate",
        "Turn pages whose orientation differs from the view.",
        Control::Choice(AUTO_ROTATE),
    ),
    setting(
        Page::Book,
        "BookSettingDefault.BaseScale",
        "Base scale",
        "Applied after the stretch mode.",
        Control::Number(Range {
            min: 0.1,
            max: 4.0,
            step: 0.05,
            unit: Unit::Percent,
        }),
    ),
    // Opening books
    setting(
        Page::Opening,
        "History.IsSaveHistory",
        "Remember reading",
        "Save where each book was left, and its settings, to the library. Turning this off stops new writes; books already saved still resume.",
        Control::Toggle,
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.Page",
        "Page position",
        "",
        Control::Choice(PAGE_POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.PageMode",
        "Page mode",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.BookReadOrder",
        "Reading order",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.IsSupportedDividePage",
        "Divide landscape pages",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.IsSupportedWidePage",
        "Landscape pages alone",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.IsSupportedSingleFirstPage",
        "First page alone",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.IsSupportedSingleLastPage",
        "Last page alone",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.IsRecursiveFolder",
        "Include subfolders",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.SortMode",
        "Page order",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.AutoRotate",
        "Auto-rotate",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "BookSettingPolicy.BaseScale",
        "Base scale",
        "",
        Control::Choice(POLICY),
    ),
    setting(
        Page::Opening,
        "Archive.Pdf.IsEnabled",
        "Open PDF files",
        "Open PDF files as document books through the PDF provider.",
        Control::Toggle,
    ),
    // View
    setting(
        Page::View,
        "View.RotateCenter",
        "Rotation centre",
        "The point the rotate commands turn around.",
        Control::Choice(CENTER),
    ),
    setting(
        Page::View,
        "View.ScaleCenter",
        "Zoom centre",
        "The point the zoom commands keep still.",
        Control::Choice(CENTER),
    ),
    setting(
        Page::View,
        "View.FlipCenter",
        "Flip centre",
        "The point the flip commands mirror around.",
        Control::Choice(CENTER),
    ),
    setting(
        Page::View,
        "View.AngleFrequency",
        "Rotation snap",
        "Rotations snap to multiples of this angle.",
        Control::Number(Range {
            min: 0.0,
            max: 90.0,
            step: 5.0,
            unit: Unit::Degrees,
        }),
    ),
    setting(
        Page::View,
        "View.IsKeepAngle",
        "Keep the angle between pages",
        "",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.IsKeepAngleBooks",
        "Keep the angle between books",
        "Works while the angle is kept between pages.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.IsKeepScale",
        "Keep the zoom between pages",
        "Stretch tracking pauses while the zoom is kept.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.IsKeepScaleBooks",
        "Keep the zoom between books",
        "Works while the zoom is kept between pages.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.IsKeepFlip",
        "Keep flips between pages",
        "",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.IsKeepFlipBooks",
        "Keep flips between books",
        "Works while flips are kept between pages.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.IsKeepPageTransform",
        "Remember each page's view",
        "Return to a page with the zoom, angle and flips it had.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.AutoRotatePolicy",
        "Auto-rotate towards",
        "The orientation auto-rotate turns pages to.",
        Control::Choice(AUTO_ROTATE_POLICY),
    ),
    setting(
        Page::View,
        "View.AllowFileContentAutoRotate",
        "Auto-rotate file pages",
        "Also turn the placeholders for files, folders and archives.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.IsRotateStretchEnabled",
        "Refit after quarter turns",
        "Apply the stretch mode again after a quarter-turn button.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "View.ViewHorizontalOrigin",
        "Horizontal start",
        "Where a page wider than the view starts.",
        Control::Choice(HORIZONTAL),
    ),
    setting(
        Page::View,
        "View.ViewVerticalOrigin",
        "Vertical start",
        "Where a page taller than the view starts.",
        Control::Choice(VERTICAL),
    ),
    setting(
        Page::View,
        "View.ViewOriginCenterRatio",
        "Centring ratio",
        "A page up to this many times the view's size still starts centred.",
        Control::Number(Range {
            min: 1.0,
            max: 2.0,
            step: 0.05,
            unit: Unit::Ratio,
        }),
    ),
    setting(
        Page::View,
        "View.MovementConstraint",
        "Movement limit",
        "How far a page may move out of the view.",
        Control::Choice(MOVEMENT),
    ),
    setting(
        Page::View,
        "View.ScrollDuration",
        "Scroll time",
        "How long a scroll command glides.",
        SECONDS,
    ),
    setting(
        Page::View,
        "View.PageMoveType",
        "Page change",
        "How the next page arrives.",
        Control::Choice(PAGE_MOVE),
    ),
    setting(
        Page::View,
        "View.PageMoveDuration",
        "Page change time",
        "Zero changes pages at once.",
        SECONDS,
    ),
    setting(
        Page::View,
        "Performance.IsLoadingPageVisible",
        "Loading placeholder",
        "Show a placeholder when a page still has nothing to show after a short wait.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "Image.Standard.IsAnimatedGifEnabled",
        "Animated GIF",
        "Play animated GIF pages. Off shows only the first frame.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "Image.Standard.IsAnimatedPngEnabled",
        "Animated PNG",
        "Play animated PNG pages. Off shows only the first frame.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "Image.Standard.IsAnimatedWebpEnabled",
        "Animated WebP",
        "Play animated WebP pages. Off shows only the first frame.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "Image.Svg.IsEnabled",
        "SVG images",
        "Open SVG files as pages.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "Notice.NowLoadingShowMessageStyle",
        "Placeholder style",
        "How the loading placeholder looks. Never hides it, as turning it off does.",
        Control::Choice(LOADING_STYLE),
    ),
    setting(
        Page::View,
        "FilmStrip.ImageWidth",
        "Filmstrip thumbnail size",
        "The side of the square each filmstrip thumbnail fits in.",
        Control::Number(Range {
            min: 32.0,
            max: 512.0,
            step: 8.0,
            unit: Unit::Pixels,
        }),
    ),
    setting(
        Page::View,
        "Book.IsPanorama",
        "Continuous strip mode",
        "Lay pages out in one scrolling strip instead of separate frames.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "Book.Orientation",
        "Strip orientation",
        "Direction in which pages flow in continuous strip mode.",
        Control::Choice(STRIP_ORIENTATION),
    ),
    leafturn(
        Page::View,
        "Book.StripGap",
        "Strip page gap",
        "Space placed between adjacent pages in continuous strip mode.",
        Control::Number(Range {
            min: 0.0,
            max: 256.0,
            step: 4.0,
            unit: Unit::Pixels,
        }),
    ),
    leafturn(
        Page::View,
        "View.ShowScrollOverlapCue",
        "Smart-scroll overlap cue",
        "Briefly highlight the retained overlap band after an N-type smart-scroll step.",
        Control::Toggle,
    ),
    setting(
        Page::View,
        "SlideShow.SlideShowInterval",
        "Slideshow interval",
        "Time between automatic page advances during a slideshow.",
        Control::Number(Range {
            min: 0.5,
            max: 3600.0,
            step: 0.5,
            unit: Unit::Seconds,
        }),
    ),
    setting(
        Page::View,
        "SlideShow.PageEndAction",
        "Slideshow at end of book",
        "Whether slideshow playback loops or stops at the end of a book.",
        Control::Choice(SLIDESHOW_END),
    ),
    leafturn(
        Page::View,
        "SlideShow.Direction",
        "Slideshow direction",
        "Direction in which automatic slideshow playback steps.",
        Control::Choice(SLIDESHOW_DIRECTION),
    ),
    leafturn(
        Page::View,
        "SlideShow.PauseOnInteraction",
        "Pause slideshow on input",
        "Pause automatic playback when you manually navigate.",
        Control::Toggle,
    ),
    setting(
        Page::Slider,
        "Slider.IsEnabled",
        "Show the page slider",
        "The page slider toggle changes and saves this setting.",
        Control::Toggle,
    ),
    setting(
        Page::Slider,
        "Slider.Thickness",
        "Slider thickness",
        "The height of the slider's track. The bar and its thumb grow with it.",
        Control::Number(Range {
            min: 15.0,
            max: 50.0,
            step: 1.0,
            unit: Unit::Pixels,
        }),
    ),
    setting(
        Page::Slider,
        "Slider.SliderDirection",
        "Slider direction",
        "Which end of the slider is the first page.",
        Control::Choice(SLIDER_DIRECTION),
    ),
    setting(
        Page::Slider,
        "Slider.SliderIndexLayout",
        "Page number position",
        "Where the slider shows the page number.",
        Control::Choice(SLIDER_INDEX),
    ),
    setting(
        Page::Slider,
        "Slider.IsSyncPageMode",
        "Move by spreads",
        "While two pages show, dragging the slider moves in whole spreads rather than single pages.",
        Control::Toggle,
    ),
    setting(
        Page::Slider,
        "Slider.MouseWheelAction",
        "Wheel over the slider",
        "What the wheel does while the pointer is over the slider.",
        Control::Choice(SLIDER_WHEEL),
    ),
    setting(
        Page::Slider,
        "Slider.IsSliderLinkedFilmStrip",
        "Link the slider to the filmstrip",
        "While the filmstrip shows, dragging the slider moves only the strip, and the page changes when you let go.",
        Control::Toggle,
    ),
    setting(
        Page::Slider,
        "Slider.IsHidePageSlider",
        "Hide the slider automatically",
        "The slider lies over the page and shows when the pointer reaches the bottom edge. The slider auto-hide toggle changes and saves this setting.",
        Control::Toggle,
    ),
    setting(
        Page::Slider,
        "Slider.IsHidePageSliderInAutoHideMode",
        "Hide the slider in auto-hide mode",
        "The slider hides the same way while the window is in auto-hide mode, as a fullscreen window is by default.",
        Control::Toggle,
    ),
    setting(
        Page::Slider,
        "Slider.Opacity",
        "Slider opacity",
        "How opaque the slider's background is while it lies over the page.",
        Control::Number(Range {
            min: 0.0,
            max: 1.0,
            step: 0.05,
            unit: Unit::Percent,
        }),
    ),
    // Loupe
    setting(
        Page::Loupe,
        "Mouse.LongButtonDownMode",
        "Long-press mouse button",
        "Holding a mouse button on the page enters hold-to-zoom loupe mode.",
        Control::Choice(LONG_BUTTON_DOWN_MODE),
    ),
    setting(
        Page::Loupe,
        "Mouse.LongButtonDownTime",
        "Long-press delay",
        "How long a mouse button must be held before hold-to-zoom activates.",
        Control::Number(Range {
            min: 0.1,
            max: 2.0,
            step: 0.1,
            unit: Unit::Seconds,
        }),
    ),
    setting(
        Page::Loupe,
        "Loupe.DefaultScale",
        "Default magnification",
        "The initial loupe magnification when starting fresh.",
        Control::Number(Range {
            min: 1.0,
            max: 20.0,
            step: 0.5,
            unit: Unit::Magnification,
        }),
    ),
    setting(
        Page::Loupe,
        "Loupe.MinimumScale",
        "Minimum magnification",
        "The lowest magnification the loupe can step down to.",
        Control::Number(Range {
            min: 1.0,
            max: 20.0,
            step: 0.5,
            unit: Unit::Magnification,
        }),
    ),
    setting(
        Page::Loupe,
        "Loupe.MaximumScale",
        "Maximum magnification",
        "The highest magnification the loupe can step up to.",
        Control::Number(Range {
            min: 1.0,
            max: 20.0,
            step: 1.0,
            unit: Unit::Magnification,
        }),
    ),
    setting(
        Page::Loupe,
        "Loupe.ScaleStep",
        "Magnification step",
        "How much each wheel notch or scale command changes loupe magnification.",
        Control::Number(Range {
            min: 0.1,
            max: 5.0,
            step: 0.1,
            unit: Unit::Ratio,
        }),
    ),
    setting(
        Page::Loupe,
        "Loupe.Speed",
        "Pan speed",
        "Multiplier applied to pointer movement while panning in loupe mode.",
        Control::Number(Range {
            min: 0.0,
            max: 10.0,
            step: 0.1,
            unit: Unit::Magnification,
        }),
    ),
    setting(
        Page::Loupe,
        "Loupe.IsLoupeCenter",
        "Centre on pointer",
        "Move the point under the pointer to the centre of the viewport when entering loupe mode.",
        Control::Toggle,
    ),
    setting(
        Page::Loupe,
        "Loupe.IsWheelScalingEnabled",
        "Scale with mouse wheel",
        "Use the vertical mouse wheel to change magnification while loupe mode is active.",
        Control::Toggle,
    ),
    setting(
        Page::Loupe,
        "Loupe.IsVisibleLoupeInfo",
        "Show magnification indicator",
        "Display the current magnification badge in the upper-right corner while loupe mode is active.",
        Control::Toggle,
    ),
    setting(
        Page::Loupe,
        "Loupe.IsEscapeKeyEnabled",
        "Exit with Escape",
        "Pressing Escape exits loupe mode.",
        Control::Toggle,
    ),
    setting(
        Page::Loupe,
        "Loupe.IsResetByPageChanged",
        "Exit on page change",
        "Turning or jumping to another page exits loupe mode.",
        Control::Toggle,
    ),
    setting(
        Page::Loupe,
        "Loupe.IsResetByRestart",
        "Reset scale on entry",
        "Return to the default magnification each time loupe mode starts instead of remembering the last level.",
        Control::Toggle,
    ),
    setting(
        Page::Loupe,
        "Loupe.IsBaseOnOriginal",
        "Base magnification on original size",
        "Measure loupe magnification against the page's original pixels rather than the current view zoom.",
        Control::Toggle,
    ),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::neeview::schema::Schema;

    /// Every leaf of a table, nested tables flattened into dotted keys.
    fn leaves(prefix: &str, table: &toml::Table) -> Vec<String> {
        table
            .iter()
            .flat_map(|(key, value)| match value {
                Value::Table(nested) => leaves(&format!("{prefix}.{key}"), nested),
                _ => vec![format!("{prefix}.{key}")],
            })
            .collect()
    }

    #[test]
    fn the_catalogue_covers_every_native_setting_once() {
        let defaults = NativeSettings::default();
        let native: BTreeSet<String> = schema::TABLES
            .into_iter()
            .flat_map(|table| leaves(table, &schema::full_table(&defaults, table).unwrap()))
            .collect();
        let mut catalogued = BTreeSet::new();
        for setting in all() {
            assert!(catalogued.insert(setting.path), "{} twice", setting.path);
            assert!(
                native.contains(setting.path),
                "{} is not native",
                setting.path
            );
            assert!(Page::ALL.contains(&setting.page));
            assert!(!setting.label.is_empty());
        }
        let hidden = |path: &str| {
            HIDDEN
                .iter()
                .any(|(pattern, _)| match pattern.strip_suffix('*') {
                    Some(prefix) => path.starts_with(prefix),
                    None => *pattern == path,
                })
        };
        for path in &native {
            assert_ne!(
                catalogued.contains(path.as_str()),
                hidden(path),
                "{path} must be catalogued or hidden, not both"
            );
        }
        // Every page has something to show.
        for page in Page::ALL {
            assert!(page.settings().next().is_some(), "{page:?}");
            assert!(!page.summary().is_empty());
        }
    }

    #[test]
    fn neeview_names_and_spellings_come_from_the_upstream_schema() {
        let upstream = Schema::neeview_46_3();
        for setting in all() {
            let Some(name) = setting.neeview else {
                // Leafturn's own canvas keys have no upstream config path.
                assert!(
                    LEAFTURN_ONLY.contains(&setting.path),
                    "{} needs a NeeView name",
                    setting.path
                );
                assert!(
                    !upstream.config.contains_key(setting.path),
                    "{}",
                    setting.path
                );
                continue;
            };
            let property = &upstream.config[name];
            assert!(property.obsolete.is_none(), "{name}");
            let (Control::Choice(choices), Some(enumeration)) =
                (setting.control, &property.value.enumeration)
            else {
                continue;
            };
            let members = &upstream.enums[enumeration];
            for choice in choices {
                // Leafturn's themed canvas has no upstream member.
                let leafturn = (name, choice.value) == ("Background.BackgroundType", "Themed");
                assert_eq!(
                    members.iter().any(|member| member.name == choice.value),
                    !leafturn,
                    "{name} {}",
                    choice.value
                );
            }
        }
    }

    /// Catalogued settings with no NeeView 46.3 config path.
    const LEAFTURN_ONLY: [&str; 11] = [
        "System.UseLocalizedFilenameSort",
        "Background.AutoIntensity",
        "Background.BlackColor",
        "Background.WhiteColor",
        "Look.Density",
        "Look.ApplyLayout",
        "Look.ApplyKeymap",
        "Book.StripGap",
        "View.ShowScrollOverlapCue",
        "SlideShow.Direction",
        "SlideShow.PauseOnInteraction",
    ];

    #[test]
    fn colour_presets_are_valid_canonical_values() {
        for setting in all() {
            let Control::Color(presets) = setting.control else {
                continue;
            };
            assert!(
                presets.iter().any(
                    |preset| setting.default_value() == SettingValue::Text(preset.value.into())
                )
            );
            let mut settings = NativeSettings::default();
            for preset in presets {
                setting
                    .set(&mut settings, &SettingValue::Text(preset.value.into()))
                    .unwrap();
                // Saving writes the spelling the preset offers.
                assert_eq!(
                    setting.value(&settings),
                    SettingValue::Text(preset.value.into())
                );
            }
        }
    }

    #[test]
    fn refinements_name_a_choice_on_their_page_and_show_in_its_row() {
        let canvas = find("Background.BackgroundType").unwrap();
        let shades: Vec<_> = canvas.refinements().map(|setting| setting.path).collect();
        assert_eq!(
            shades,
            [
                "Background.BlackColor",
                "Background.WhiteColor",
                "Background.CustomBackground.Color",
            ]
        );
        assert_eq!(
            canvas.refinement("White").map(|setting| setting.path),
            Some("Background.WhiteColor")
        );
        assert_eq!(canvas.refinement("Auto"), None);
        for setting in all() {
            let Some(refines) = setting.refines else {
                // The window shows a colour only beside the choice it refines.
                assert!(
                    !matches!(setting.control, Control::Color(_)),
                    "{} refines no choice",
                    setting.path
                );
                assert!(std::ptr::eq(setting.row(), setting));
                assert_eq!(setting.refinements().count() > 0, *setting == *canvas);
                continue;
            };
            let owner = setting.row();
            assert_eq!(owner.path, refines.setting);
            assert_eq!(owner.page, setting.page, "{}", setting.path);
            assert!(
                owner.refines.is_none(),
                "{} refines a refinement",
                setting.path
            );
            let Control::Choice(choices) = owner.control else {
                panic!("{} refines a setting without choices", setting.path);
            };
            assert!(
                choices.iter().any(|choice| choice.value == refines.choice),
                "{} refines a choice {} lacks",
                setting.path,
                owner.path
            );
            assert!(matches!(setting.control, Control::Color(_)));
        }
        // The page lists the canvas row once, and its row answers for its shades.
        let rows: Vec<_> = Page::Appearance
            .rows()
            .map(|setting| setting.path)
            .collect();
        assert_eq!(
            rows,
            [
                "Theme.ThemeType",
                "System.Language",
                "Background.BackgroundType",
                "Background.AutoIntensity",
                "Background.CustomBackground.Type",
                "Look.Density",
                "Look.ApplyLayout",
                "Look.ApplyKeymap",
            ]
        );
        for query in [
            "BlackColor",
            "whitecolor",
            "charcoal",
            "night blue",
            "shade",
            "Paper",
        ] {
            assert!(canvas.row_matches(query), "{query}");
        }
        assert!(!canvas.row_matches("slider"));
        // The catalogue's builders make the entries it lists.
        let black = find("Background.BlackColor").unwrap();
        let built = leafturn(
            black.page,
            black.path,
            black.label,
            black.description,
            black.control,
        )
        .refining("Background.BackgroundType", "Black");
        assert_eq!(&built, black);
        assert!(!find("Theme.ThemeType").unwrap().row_matches("charcoal"));
    }

    #[test]
    fn dotted_tables_and_dotted_keys_split_at_the_native_table() {
        let setting = |path| Setting {
            path,
            page: Page::Book,
            label: "",
            description: "",
            control: Control::Toggle,
            neeview: None,
            refines: None,
        };
        for (path, table, key) in [
            (
                "Image.Standard.IsAnimatedGifEnabled",
                "Image.Standard",
                "IsAnimatedGifEnabled",
            ),
            (
                "Background.CustomBackground.Color",
                "Background",
                "CustomBackground.Color",
            ),
            ("Slider.IsEnabled", "Slider", "IsEnabled"),
        ] {
            assert_eq!((setting(path).table(), setting(path).key()), (table, key));
        }
        let unwritten = setting("Image.Standard.IsAnimatedGifEnabled");
        assert_eq!(
            unwritten.default_value(),
            SettingValue::Bool(true),
            "{unwritten:?}"
        );
    }

    #[test]
    fn assigning_outside_the_schema_is_an_unknown_key() {
        let mut settings = NativeSettings::default();
        for (table, key) in [
            ("Window", "State"),
            ("View", "Stretch"),
            ("Image", "Standard"),
            ("Image.Standard", "IsAllFileSupported"),
        ] {
            let issue = schema::assign(&mut settings, table, key, Value::Boolean(true));
            assert!(
                matches!(&issue, Err(SettingIssue::UnknownKey(path)) if *path == format!("{table}.{key}")),
                "{issue:?}"
            );
        }
        assert_eq!(settings, NativeSettings::default());
    }
}
