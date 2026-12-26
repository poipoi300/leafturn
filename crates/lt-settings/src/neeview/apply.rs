//! Applies a reviewed NeeView import to Leafturn's settings, keymap, workspace
//! and library. Configuration files are staged under their save locks, with
//! synced copies for rollback on errors. The catalog performs its own SQLite
//! merge transaction and keeps the batch for catalog rollback.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lt_catalog::library::{RecordKind, Records, Timestamp};
use lt_catalog::store::{Catalog, ImportError, ImportOutcome, StoreError};
use lt_command::{
    InputScheme, LegacyName, LegacyResolution, PageReadOrder, Preset, resolve_neeview,
};
use lt_core::notice::ShowMessageStyle;
use lt_core::pan_zoom::{HorizontalOrigin, MovementConstraint, PageMoveType, VerticalOrigin};
use lt_core::reading::PageEndAction;
use lt_core::view_transform::{AutoRotatePolicy, TransformCenter, TransformPreferences};
use lt_input::{Assignment, Keymap, Overrides, Slot, Trigger, keymap_file};
use lt_layout::{
    Preset as WorkspacePreset,
    persist::{ACTIVE_FILE, dump_active},
};
use lt_platform::lock_file::try_lock_private;
use lt_theme::{BackgroundMode, ThemeType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;

use crate::keymap::{KeymapFile, KeymapLoad, KeymapLoadError};
use crate::native::{LoadError, LoadOutcome, NativeSettings, SettingsFile, store::sibling};

use super::ImportPlan;
use super::commands::{Origin, StagedKeymap};
use super::report::{DeclineCategory, Declined, Report};
use super::settings::StagedSettings;
use super::source::USER_SETTING;
use super::visual_settings;

/// Current schema version of `neeview-import-state.json`.
pub const IMPORT_STATE_SCHEMA_VERSION: u32 = 1;
/// File name of the persisted NeeView import state in the profile data directory.
pub const IMPORT_STATE_FILE: &str = "neeview-import-state.json";

/// Target directories of a Leafturn profile to apply an [`ImportPlan`] into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileTarget {
    /// Directory holding `settings.toml`, `keymap.toml` and `layouts/`.
    pub config_dir: PathBuf,
    /// Directory holding `library.sqlite` and `neeview-import-state.json`.
    pub data_dir: PathBuf,
}

impl ProfileTarget {
    /// Targets separate configuration and data directories (e.g. XDG on Linux).
    #[must_use]
    pub fn new(config_dir: impl Into<PathBuf>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
            data_dir: data_dir.into(),
        }
    }

    /// Targets a single directory for both configuration and data (portable,
    /// macOS, Windows, or explicit `--profile`).
    #[must_use]
    pub fn single(directory: impl Into<PathBuf>) -> Self {
        let dir = directory.into();
        Self {
            config_dir: dir.clone(),
            data_dir: dir,
        }
    }

    /// Path to `settings.toml`.
    #[must_use]
    pub fn settings_path(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    /// Path to `keymap.toml`.
    #[must_use]
    pub fn keymap_path(&self) -> PathBuf {
        self.config_dir.join("keymap.toml")
    }

    /// Path to the workspace layout directory.
    #[must_use]
    pub fn layouts_dir(&self) -> PathBuf {
        self.config_dir.join("layouts")
    }

    /// Path to `layouts/workspace.toml`.
    #[must_use]
    pub fn workspace_path(&self) -> PathBuf {
        self.layouts_dir().join(ACTIVE_FILE)
    }

    /// Path to `library.sqlite`.
    #[must_use]
    pub fn library_path(&self) -> PathBuf {
        self.data_dir.join("library.sqlite")
    }

    /// Path to `neeview-import-state.json`.
    #[must_use]
    pub fn import_state_path(&self) -> PathBuf {
        self.data_dir.join(IMPORT_STATE_FILE)
    }

    /// Whether this profile has yet to use or dismiss the first-run wizard.
    #[must_use]
    pub fn needs_first_run_import(&self) -> bool {
        [
            self.settings_path(),
            sibling(&self.settings_path(), ".previous"),
            self.keymap_path(),
            sibling(&self.keymap_path(), ".previous"),
            self.library_path(),
            self.import_state_path(),
            self.skip_marker(),
        ]
        .iter()
        .all(|path| matches!(path.try_exists(), Ok(false)))
    }

    /// Records the user's choice to start with a fresh profile.
    pub fn dismiss_first_run_import(&self) -> io::Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        let marker = self.skip_marker();
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&marker)?
            .sync_all()?;
        sync_parent(&marker)
    }

    fn skip_marker(&self) -> PathBuf {
        self.data_dir.join("neeview-import-skipped")
    }
}

/// Which target file a commit step replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum CommitStep {
    /// `settings.toml`
    Settings,
    /// `keymap.toml`
    Keymap,
    /// `layouts/workspace.toml`
    Workspace,
    /// `library.sqlite`
    Catalog,
    /// `neeview-import-state.json`
    ImportState,
}

impl fmt::Display for CommitStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Settings => f.write_str("settings.toml"),
            Self::Keymap => f.write_str("keymap.toml"),
            Self::Workspace => write!(f, "layouts/{ACTIVE_FILE}"),
            Self::Catalog => f.write_str("library.sqlite"),
            Self::ImportState => f.write_str(IMPORT_STATE_FILE),
        }
    }
}

/// Why applying an [`ImportPlan`] into a profile failed.
#[derive(Debug, thiserror::Error)]
pub enum ProfileApplyError {
    /// Existing `settings.toml` is unreadable or corrupt; refused before any write.
    #[error("existing settings.toml could not be read safely: {0}")]
    SettingsLoad(#[source] Box<LoadError>),
    /// Existing `settings.toml` primary is corrupt even though a `.previous` copy exists.
    #[error("existing settings.toml is corrupt and must be repaired before importing: {0}")]
    CorruptSettings(String),
    /// Existing `keymap.toml` is unreadable or corrupt; refused before any write.
    #[error("existing keymap.toml could not be read safely: {0}")]
    KeymapLoad(#[from] KeymapLoadError),
    /// Existing `keymap.toml` primary is corrupt even though a `.previous` copy exists.
    #[error("existing keymap.toml is corrupt and must be repaired before importing: {0}")]
    CorruptKeymap(String),
    /// Existing `neeview-import-state.json` is unreadable or invalid.
    #[error("existing {IMPORT_STATE_FILE} could not be read safely: {0}")]
    ImportStateLoad(String),
    /// Computed native settings failed validation/encoding before any commit.
    #[error("could not encode imported settings: {0}")]
    SettingsEncode(#[from] crate::native::EncodeError),
    /// Computed keymap overrides failed validation/encoding before any commit.
    #[error("could not encode imported keymap: {0}")]
    KeymapEncode(#[from] keymap_file::EncodeError),
    /// The workspace selection could not be encoded before commit.
    #[error("could not encode the imported workspace: {0}")]
    WorkspaceEncode(#[from] lt_layout::persist::DumpError),
    /// The current or staged catalog could not be opened.
    #[error("catalog error: {0}")]
    Catalog(#[from] StoreError),
    /// The v3 catalog rejected the staged records.
    #[error(transparent)]
    CatalogImport(#[from] ImportError),
    /// An import failed and some profile files could not be restored.
    #[error("import failed and profile rollback was incomplete: {0}")]
    RollbackIncomplete(Box<ProfileApplyError>),
    /// Staging a temporary file or directory creation failed before commit.
    #[error("staging failed at {path}: {source}")]
    StageIo {
        /// Path being prepared or staged.
        path: PathBuf,
        /// Underlying filesystem error.
        source: io::Error,
    },
    /// Replacing a target file during commit failed; all earlier files were rolled back.
    #[error(
        "commit failed while replacing {step}: {source} (rollback {})",
        if *rolled_back { "succeeded" } else { "incomplete" }
    )]
    CommitFailed {
        /// Step that failed.
        step: CommitStep,
        /// Underlying filesystem error.
        source: io::Error,
        /// Whether every previously committed file was cleanly restored.
        rolled_back: bool,
    },
}

impl From<LoadError> for ProfileApplyError {
    fn from(error: LoadError) -> Self {
        Self::SettingsLoad(Box::new(error))
    }
}

/// Summary of how NeeView command bindings mapped onto Leafturn's native keymap.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct KeymapApplySummary {
    /// Native command slots overridden from the preset.
    pub slots_mapped: usize,
    /// Staged NeeView commands that are scripts, clones, or not yet registered
    /// in Leafturn's command table.
    pub deferred_or_unregistered: usize,
    /// Shortcut tokens that could not be parsed as a Leafturn trigger.
    pub unparsed_triggers: usize,
}

/// Durable non-SQLite metadata persisted in `neeview-import-state.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedImportState {
    /// Schema version (`1`).
    pub schema_version: u32,
    /// Fingerprints of every NeeView source applied to this profile.
    pub sources: BTreeSet<String>,
    /// Merged search histories by NeeView list name.
    pub search_histories: BTreeMap<String, Vec<String>>,
    /// Settings source whose custom background image still needs a path mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_background_image: Option<String>,
}

impl Default for PersistedImportState {
    fn default() -> Self {
        Self {
            schema_version: IMPORT_STATE_SCHEMA_VERSION,
            sources: BTreeSet::new(),
            search_histories: BTreeMap::new(),
            pending_background_image: None,
        }
    }
}

/// What [`apply_to_profile`] wrote (or skipped as a no-op).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProfileApplyReport {
    /// Fingerprint of the imported source profile.
    pub fingerprint: String,
    /// Whether `settings.toml` was written.
    pub settings_written: bool,
    /// Whether `keymap.toml` was written.
    pub keymap_written: bool,
    /// Whether `layouts/workspace.toml` was written.
    pub workspace_written: bool,
    /// Whether `library.sqlite` was written.
    pub catalog_written: bool,
    /// Whether `neeview-import-state.json` was written.
    pub import_state_written: bool,
    /// Number of book memories inserted or updated in `library.sqlite`.
    pub books_written: usize,
    /// Number of history rows inserted or updated in `library.sqlite`.
    pub history_written: usize,
    /// Number of bookmark leaves inserted or updated in `library.sqlite`.
    pub bookmarks_written: usize,
    /// The catalog batch that can roll back the imported library records.
    pub catalog_batch: Option<i64>,
    /// Imported location records inserted or updated.
    pub locations_written: usize,
    /// Older library records kept out of the catalog.
    pub catalog_stale: usize,
    /// Incoming library records that conflicted with existing records.
    pub catalog_conflicts: usize,
    /// Number of search history terms newly merged into `neeview-import-state.json`.
    pub search_histories_added: usize,
    /// How command shortcuts mapped onto native `keymap.toml`.
    pub keymap: KeymapApplySummary,
    /// Conversion declines specific to the target profile.
    pub declined: Vec<Declined>,
    /// Conversion declines beyond the listing limit.
    pub declined_not_listed: usize,
}

impl ProfileApplyReport {
    /// Whether applying touched zero files and zero database rows.
    #[must_use]
    pub const fn is_noop(&self) -> bool {
        !self.settings_written
            && !self.keymap_written
            && !self.workspace_written
            && !self.catalog_written
            && !self.import_state_written
    }
}

/// Structured dry-run or apply summary for CLI `--json` output and UI inspection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportSummary {
    /// Whether this run was a dry run (no profile files modified).
    pub dry_run: bool,
    /// Fingerprint of the NeeView source profile.
    pub fingerprint: String,
    /// Dry-run report (files read, counts, explicit declines, unmapped, conflicts, unresolved roots).
    pub report: super::report::Report,
    /// Transactional apply outcome, absent during `--dry-run`.
    pub apply: Option<ProfileApplyReport>,
}

impl ImportSummary {
    /// Builds a dry-run summary from `plan`.
    #[must_use]
    pub fn dry_run(plan: &ImportPlan) -> Self {
        Self {
            dry_run: true,
            fingerprint: plan.fingerprint.0.clone(),
            report: plan.report.clone(),
            apply: None,
        }
    }

    /// Builds an applied summary from `plan` and `apply`.
    #[must_use]
    pub fn applied(plan: &ImportPlan, apply: ProfileApplyReport) -> Self {
        Self {
            dry_run: false,
            fingerprint: plan.fingerprint.0.clone(),
            report: plan.report.clone(),
            apply: Some(apply),
        }
    }

    /// Serializes this summary as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

impl fmt::Display for ProfileApplyReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Source fingerprint: {}", self.fingerprint)?;
        if self.is_noop() {
            writeln!(f, "Apply result: no-op (the import made no changes)")?;
        } else {
            writeln!(f, "Apply result: committed")?;
        }
        if self.catalog_stale > 0 || self.catalog_conflicts > 0 {
            writeln!(
                f,
                "  Library kept newer or conflicting records (older incoming: {}, conflicts: {})",
                self.catalog_stale, self.catalog_conflicts
            )?;
        }
        if let Some(batch) = self.catalog_batch {
            writeln!(
                f,
                "  Catalog import batch {batch} (locations: {})",
                self.locations_written
            )?;
        }
        if self.is_noop() {
            return Ok(());
        }
        writeln!(f, "  settings.toml written: {}", self.settings_written)?;
        writeln!(
            f,
            "  keymap.toml written: {} (slots mapped: {}, deferred/unregistered: {}, unparsed triggers: {})",
            self.keymap_written,
            self.keymap.slots_mapped,
            self.keymap.deferred_or_unregistered,
            self.keymap.unparsed_triggers
        )?;
        writeln!(
            f,
            "  {} written: {}",
            CommitStep::Workspace,
            self.workspace_written
        )?;
        writeln!(
            f,
            "  library.sqlite written: {} (books: {}, history: {}, bookmarks: {})",
            self.catalog_written, self.books_written, self.history_written, self.bookmarks_written
        )?;
        writeln!(
            f,
            "  {IMPORT_STATE_FILE} written: {} (search terms added: {})",
            self.import_state_written, self.search_histories_added
        )?;
        if !self.declined.is_empty() || self.declined_not_listed > 0 {
            writeln!(
                f,
                "  Additional conversion declines: {}",
                self.declined.len() + self.declined_not_listed
            )?;
            for item in &self.declined {
                writeln!(
                    f,
                    "    [{}] {} {}: {}",
                    item.category, item.file, item.at, item.reason
                )?;
            }
        }
        Ok(())
    }
}

/// Converts staged NeeView settings into Leafturn's [`NativeSettings`].
///
/// When `whole` is `false` (no usable `UserSetting.json` was present), `base`
/// is returned unchanged. When `whole` is `true`, every NeeView-mapped table is
/// computed from `staged` (falling back to NeeView 46.3 defaults where absent)
/// while preserving native preferences outside the import mapping.
#[must_use]
pub fn apply_settings_to_native(
    staged: &StagedSettings,
    whole: bool,
    base: &NativeSettings,
) -> (NativeSettings, Vec<Declined>) {
    let mut report = Report::default();
    let settings = map_settings(staged, whole, base, &mut report);
    (settings, report.declined)
}

fn map_settings(
    staged: &StagedSettings,
    whole: bool,
    base: &NativeSettings,
    report: &mut Report,
) -> NativeSettings {
    if !whole {
        return base.clone();
    }
    let default = NativeSettings::default();
    let str_at = |path: &str| staged.values.get(path).and_then(Value::as_str);
    let bool_at = |path: &str, fallback: bool| {
        staged
            .values
            .get(path)
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    };
    let f64_at = |path: &str| staged.values.get(path).and_then(Value::as_f64);

    let current_book = staged.book_setting("BookSetting");
    let default_book = staged.book_setting("BookSettingDefault");
    let book_policy = staged.book_setting_policy();

    let page_end_action = match str_at("Book.PageEndAction") {
        Some("None") => PageEndAction::None,
        Some("NextBook") => PageEndAction::NextBook,
        Some("Loop") => PageEndAction::Loop,
        Some("SeamlessLoop") => PageEndAction::SeamlessLoop,
        Some("Dialog") => PageEndAction::Dialog,
        _ => default.page_end_action,
    };

    let view_transforms = read_view_transforms(staged);

    let theme = match str_at("Theme.ThemeType") {
        None => default.theme,
        Some("System") => ThemeType::System,
        Some("Light") => ThemeType::Light,
        Some("Dark") => ThemeType::Dark,
        Some(other) => {
            report.decline(
                USER_SETTING,
                "Config.Theme.ThemeType",
                DeclineCategory::UnsupportedFeature,
                format!("NeeView theme {other:?} has no built-in Leafturn equivalent; kept Dark"),
            );
            default.theme
        }
    };

    let background = match str_at("Background.BackgroundType") {
        None => default.background,
        Some("Black") => BackgroundMode::Black,
        Some("White") => BackgroundMode::White,
        Some("Auto") => BackgroundMode::Auto,
        Some("Check") => BackgroundMode::Check,
        Some("CheckDark") => BackgroundMode::CheckDark,
        Some("Custom") => BackgroundMode::Custom,
        _ => default.background,
    };

    let loading_page_visible = bool_at(
        "Performance.IsLoadingPageVisible",
        default.loading_page_visible,
    );
    let loading_style = match str_at("Notice.NowLoadingShowMessageStyle") {
        Some("None") => ShowMessageStyle::None,
        Some("Normal") => ShowMessageStyle::Normal,
        Some("NormalIconOnly") => ShowMessageStyle::NormalIconOnly,
        Some("Tiny") => ShowMessageStyle::Tiny,
        Some("TinyIconOnly") => ShowMessageStyle::TinyIconOnly,
        _ => default.loading_style,
    };

    let mut history = default.history;
    history.is_save_history = bool_at("History.IsSaveHistory", history.is_save_history);

    let mut film_strip = default.film_strip;
    if let Some(width) = f64_at("FilmStrip.ImageWidth").filter(|w| w.is_finite()) {
        film_strip.image_width = width.clamp(32.0, 512.0);
    }

    let slider = staged.slider();
    let mut slide_show = staged.slide_show();
    slide_show.direction = base.slide_show.direction;

    let canvas = visual_settings::canvas(staged, &base.canvas, report);
    let effect_profiles = visual_settings::profiles(staged, &base.effect_profiles, report);
    let pdf = read_pdf_archive(staged, report);
    NativeSettings {
        current_book,
        default_book,
        book_policy,
        page_end_action,
        view_transforms,
        theme,
        background,
        canvas,
        effect_profiles,
        loading_page_visible,
        loading_style,
        history,
        film_strip,
        slider,
        strip: staged.strip(),
        slide_show,
        loupe: staged.loupe(),
        mouse: staged.mouse(),
        image_standard: staged.image_standard(),
        image_svg: staged.image_svg(),
        pdf,
        ..base.clone()
    }
}

fn read_pdf_archive(
    staged: &StagedSettings,
    report: &mut Report,
) -> crate::native::PdfArchiveSettings {
    use crate::native::{MIN_PDF_RENDER_SIZE, PdfArchiveSettings};

    let mut pdf = PdfArchiveSettings::default();
    if let Some(enabled) = staged
        .values
        .get("Archive.Pdf.IsEnabled")
        .and_then(Value::as_bool)
    {
        pdf.is_enabled = enabled;
    }
    if let Some(raw) = staged.values.get("Archive.Pdf.SupportFileTypes") {
        match raw.as_str().and_then(parse_pdf_file_types) {
            Some(types) => pdf.support_file_types = types,
            None => report.decline(
                USER_SETTING,
                "Config.Archive.Pdf.SupportFileTypes",
                DeclineCategory::UnsupportedFeature,
                "Could not parse NeeView PDF file-type list; kept default .pdf",
            ),
        }
    }
    if let Some(raw) = staged.values.get("Archive.Pdf.RenderSize") {
        match raw.as_str().and_then(parse_pdf_render_size) {
            Some((width, height)) => {
                pdf.render_size = (
                    width.max(MIN_PDF_RENDER_SIZE),
                    height.max(MIN_PDF_RENDER_SIZE),
                );
            }
            None => report.decline(
                USER_SETTING,
                "Config.Archive.Pdf.RenderSize",
                DeclineCategory::UnsupportedFeature,
                "Could not parse NeeView PDF render size; kept default 1920x1080",
            ),
        }
    }
    pdf
}

fn parse_pdf_file_types(raw: &str) -> Option<Vec<String>> {
    use crate::native::PdfArchiveSettings;

    let mut result = Vec::new();
    let mut remaining = raw;
    while !remaining.is_empty() {
        // NeeView quotes file extensions that contain its list separator.
        let (entry, tail) = if let Some(quoted) = remaining.trim_start().strip_prefix('"') {
            let (entry, after_quote) = quoted.split_once('"')?;
            let after_quote = after_quote.trim_start();
            let tail = if after_quote.is_empty() {
                ""
            } else {
                after_quote.strip_prefix(';')?
            };
            (entry, tail)
        } else {
            remaining.split_once(';').unwrap_or((remaining, ""))
        };
        remaining = tail;
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if entry.contains('"') {
            return None;
        }
        let rest = entry.strip_prefix('.').unwrap_or(entry);
        let canonical = format!(".{}", rest.to_lowercase());
        if !PdfArchiveSettings::is_canonical_extension(&canonical) {
            return None;
        }
        if !result.contains(&canonical) {
            result.push(canonical);
        }
    }
    Some(result)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "finite values are checked against [0.0, u32::MAX] after rounding before casting"
)]
fn parse_pdf_render_size(raw: &str) -> Option<(u32, u32)> {
    let mut parts = raw.split(',');
    let width = parts.next()?.trim().parse::<f64>().ok()?;
    let height = parts.next()?.trim().parse::<f64>().ok()?;
    if parts.next().is_some()
        || !width.is_finite()
        || !height.is_finite()
        || width < 0.0
        || height < 0.0
    {
        return None;
    }
    let width = width.round();
    let height = height.round();
    if width > f64::from(u32::MAX) || height > f64::from(u32::MAX) {
        return None;
    }
    Some((width as u32, height as u32))
}

fn read_view_transforms(staged: &StagedSettings) -> TransformPreferences {
    let default = TransformPreferences::default();
    let str_at = |key: &str| {
        staged
            .values
            .get(&format!("View.{key}"))
            .and_then(Value::as_str)
    };
    let bool_at = |key: &str, fallback: bool| {
        staged
            .values
            .get(&format!("View.{key}"))
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    };
    let f64_at = |key: &str| {
        staged
            .values
            .get(&format!("View.{key}"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
    };
    let center = |key: &str, fallback: TransformCenter| match str_at(key) {
        Some("View") => TransformCenter::View,
        Some("Target") => TransformCenter::Target,
        Some("Cursor") => TransformCenter::Cursor,
        Some("Auto") => TransformCenter::Auto,
        _ => fallback,
    };
    TransformPreferences {
        rotate_center: center("RotateCenter", default.rotate_center),
        flip_center: center("FlipCenter", default.flip_center),
        keep_angle: bool_at("IsKeepAngle", default.keep_angle),
        keep_angle_books: bool_at("IsKeepAngleBooks", default.keep_angle_books),
        keep_flip: bool_at("IsKeepFlip", default.keep_flip),
        keep_flip_books: bool_at("IsKeepFlipBooks", default.keep_flip_books),
        angle_frequency: f64_at("AngleFrequency")
            .filter(|&v| v >= 0.0)
            .unwrap_or(default.angle_frequency),
        allow_file_content_auto_rotate: bool_at(
            "AllowFileContentAutoRotate",
            default.allow_file_content_auto_rotate,
        ),
        rotate_stretch_enabled: bool_at("IsRotateStretchEnabled", default.rotate_stretch_enabled),
        auto_rotate_policy: match str_at("AutoRotatePolicy") {
            Some("FitToViewArea") => AutoRotatePolicy::FitToViewArea,
            Some("ToLandscape") => AutoRotatePolicy::ToLandscape,
            Some("ToPortrait") => AutoRotatePolicy::ToPortrait,
            _ => default.auto_rotate_policy,
        },
        scale_center: center("ScaleCenter", default.scale_center),
        keep_scale: bool_at("IsKeepScale", default.keep_scale),
        keep_scale_books: bool_at("IsKeepScaleBooks", default.keep_scale_books),
        keep_page_transform: bool_at("IsKeepPageTransform", default.keep_page_transform),
        view_horizontal_origin: match str_at("ViewHorizontalOrigin") {
            Some("Center") => HorizontalOrigin::Center,
            Some("Left") => HorizontalOrigin::Left,
            Some("Right") => HorizontalOrigin::Right,
            Some("DirectionDependent") => HorizontalOrigin::DirectionDependent,
            Some("BindingDirectionDependent") => HorizontalOrigin::BindingDirectionDependent,
            Some("CenterOrLeft") => HorizontalOrigin::CenterOrLeft,
            Some("CenterOrRight") => HorizontalOrigin::CenterOrRight,
            Some("CenterOrDirectionDependent") => HorizontalOrigin::CenterOrDirectionDependent,
            Some("CenterOrBindingDirectionDependent") => {
                HorizontalOrigin::CenterOrBindingDirectionDependent
            }
            _ => default.view_horizontal_origin,
        },
        view_vertical_origin: match str_at("ViewVerticalOrigin") {
            Some("Center") => VerticalOrigin::Center,
            Some("Top") => VerticalOrigin::Top,
            Some("Bottom") => VerticalOrigin::Bottom,
            Some("DirectionDependent") => VerticalOrigin::DirectionDependent,
            Some("CenterOrTop") => VerticalOrigin::CenterOrTop,
            Some("CenterOrBottom") => VerticalOrigin::CenterOrBottom,
            Some("CenterOrDirectionDependent") => VerticalOrigin::CenterOrDirectionDependent,
            _ => default.view_vertical_origin,
        },
        view_origin_center_ratio: f64_at("ViewOriginCenterRatio")
            .filter(|&v| v > 0.0)
            .unwrap_or(default.view_origin_center_ratio),
        movement: match str_at("MovementConstraint") {
            Some("None") => MovementConstraint::None,
            Some("LimitToScreen") => MovementConstraint::LimitToScreen,
            Some("LockUntilResized") => MovementConstraint::LockUntilResized,
            Some("Snap") => MovementConstraint::Snap,
            _ => default.movement,
        },
        scroll_duration: f64_at("ScrollDuration")
            .filter(|&v| v >= 0.0)
            .unwrap_or(default.scroll_duration),
        page_move_type: match str_at("PageMoveType") {
            Some("Scroll") => PageMoveType::Scroll,
            Some("Fade") => PageMoveType::Fade,
            _ => default.page_move_type,
        },
        page_move_duration: f64_at("PageMoveDuration")
            .filter(|&v| v >= 0.0)
            .unwrap_or(default.page_move_duration),
    }
}

pub(super) fn report_native_dispositions(
    settings: &StagedSettings,
    keymap: &StagedKeymap,
    themes: &BTreeSet<String>,
    whole: super::Whole,
    report: &mut Report,
) -> BTreeSet<String> {
    let unsupported = DeclineCategory::UnsupportedFeature;
    let _ = map_settings(settings, whole.settings, &NativeSettings::default(), report);
    for (key, value) in &settings.values {
        if !mapped_setting(key) {
            report.decline(
                USER_SETTING,
                format!("Config.{key}"),
                unsupported,
                "No native import mapping for this setting",
            );
        } else if key == "Mouse.LongButtonDownMode"
            && matches!(value.as_str(), Some("AutoScroll" | "Repeat"))
        {
            report.decline(
                USER_SETTING,
                format!("Config.{key}"),
                unsupported,
                "This long-press mode is unavailable in Leafturn",
            );
        }
    }
    let (_, _, incompatible) = map_keymap(
        keymap,
        settings,
        whole.commands,
        &Overrides::default(),
        Some(report),
    );
    report_keymap_incompatibilities(incompatible.iter(), report);
    for name in keymap.drag_actions.keys() {
        report.decline(
            USER_SETTING,
            format!("DragActions.{name}"),
            unsupported,
            "NeeView drag action overrides have no native import mapping",
        );
    }
    for theme in themes {
        let file = format!("Themes/{theme}");
        report.decline(
            &file,
            &file,
            unsupported,
            "NeeView theme files need conversion to the Leafturn theme format",
        );
    }
    for script in &keymap.scripts {
        let file = format!("Scripts/{}.nvjs", script.name);
        report.decline(
            &file,
            &file,
            unsupported,
            "NeeView scripts use a different scripting API and are left in the source profile",
        );
    }
    incompatible
}

fn report_keymap_incompatibilities<'a>(
    names: impl IntoIterator<Item = &'a String>,
    report: &mut Report,
) {
    for name in names {
        report.decline(
            USER_SETTING,
            format!("Commands.{name}.ShortCutKey"),
            DeclineCategory::UnsupportedFeature,
            "These assignments are incompatible with the native keymap",
        );
    }
}

fn mapped_setting(path: &str) -> bool {
    if path == "EffectProfiles" {
        return true;
    }
    let Some((section, field)) = path.split_once('.') else {
        return false;
    };
    match section {
        "BookSetting" | "BookSettingDefault" | "BookSettingPolicy" => {
            matches!(
                field,
                "PageMode"
                    | "BookReadOrder"
                    | "IsSupportedDividePage"
                    | "IsSupportedSingleFirstPage"
                    | "IsSupportedSingleLastPage"
                    | "IsSupportedWidePage"
                    | "IsRecursiveFolder"
                    | "SortMode"
                    | "AutoRotate"
                    | "BaseScale"
                    | "EffectProfileId"
            ) || (section == "BookSettingPolicy" && field == "Page")
        }
        "Book" => matches!(
            field,
            "PageEndAction" | "IsPanorama" | "Orientation" | "FrameSpace"
        ),
        "SlideShow" => matches!(
            field,
            "SlideShowInterval" | "PageEndAction" | "TimerResetGesture"
        ),
        "View" => matches!(
            field,
            "RotateCenter"
                | "FlipCenter"
                | "IsKeepAngle"
                | "IsKeepAngleBooks"
                | "IsKeepFlip"
                | "IsKeepFlipBooks"
                | "AngleFrequency"
                | "AllowFileContentAutoRotate"
                | "IsRotateStretchEnabled"
                | "AutoRotatePolicy"
                | "ScaleCenter"
                | "IsKeepScale"
                | "IsKeepScaleBooks"
                | "IsKeepPageTransform"
                | "ViewHorizontalOrigin"
                | "ViewVerticalOrigin"
                | "ViewOriginCenterRatio"
                | "MovementConstraint"
                | "ScrollDuration"
                | "PageMoveType"
                | "PageMoveDuration"
        ),
        "Theme" => field == "ThemeType",
        "Background" => matches!(
            field,
            "BackgroundType"
                | "CustomBackground.Type"
                | "CustomBackground.Color"
                | "CustomBackground.ImageFileName"
        ),
        "Performance" => field == "IsLoadingPageVisible",
        "Notice" => field == "NowLoadingShowMessageStyle",
        "History" => field == "IsSaveHistory",
        "FilmStrip" => field == "ImageWidth",
        "Slider" => matches!(
            field,
            "IsEnabled"
                | "Thickness"
                | "SliderIndexLayout"
                | "SliderDirection"
                | "IsSyncPageMode"
                | "MouseWheelAction"
                | "IsSliderLinkedFilmStrip"
                | "IsHidePageSlider"
                | "IsHidePageSliderInAutoHideMode"
                | "Opacity"
        ),
        "Loupe" => matches!(
            field,
            "MinimumScale"
                | "MaximumScale"
                | "DefaultScale"
                | "ScaleStep"
                | "Speed"
                | "IsLoupeCenter"
                | "IsResetByRestart"
                | "IsResetByPageChanged"
                | "IsWheelScalingEnabled"
                | "IsEscapeKeyEnabled"
                | "IsVisibleLoupeInfo"
                | "IsBaseOnOriginal"
        ),
        "Mouse" => matches!(field, "LongButtonDownMode" | "LongButtonDownTime"),
        "Image" => matches!(
            field,
            "Standard.IsAnimatedGifEnabled"
                | "Standard.IsAnimatedPngEnabled"
                | "Standard.IsAnimatedWebpEnabled"
                | "Svg.IsEnabled"
        ),
        "Command" => matches!(field, "PresetInputScheme" | "PresetPageReadOrder"),
        "Archive" => matches!(
            field,
            "Pdf.IsEnabled" | "Pdf.SupportFileTypes" | "Pdf.RenderSize"
        ),
        _ => false,
    }
}

/// Converts staged NeeView command shortcuts into native [`Overrides`].
///
/// Built-in commands registered in Leafturn's command table have their shortcut
/// triggers parsed and placed onto the matching slot; clones, scripts, and
/// deferred commands are counted in [`KeymapApplySummary::deferred_or_unregistered`].
#[must_use]
pub fn apply_keymap_to_overrides(
    staged: &StagedKeymap,
    settings: &StagedSettings,
    whole: bool,
    base: &Overrides,
) -> (Overrides, KeymapApplySummary) {
    let (overrides, summary, _) = map_keymap(staged, settings, whole, base, None);
    (overrides, summary)
}

fn map_keymap(
    staged: &StagedKeymap,
    settings: &StagedSettings,
    whole: bool,
    base: &Overrides,
    mut report: Option<&mut Report>,
) -> (Overrides, KeymapApplySummary, BTreeSet<String>) {
    let mut incompatible = BTreeSet::new();
    if !whole {
        return (base.clone(), KeymapApplySummary::default(), incompatible);
    }
    let preset = Preset {
        scheme: match settings
            .values
            .get("Command.PresetInputScheme")
            .and_then(Value::as_str)
        {
            Some("TypeB") => InputScheme::TypeB,
            Some("TypeC") => InputScheme::TypeC,
            _ => InputScheme::TypeA,
        },
        order: match settings
            .values
            .get("Command.PresetPageReadOrder")
            .and_then(Value::as_str)
        {
            Some("LeftToRight") => PageReadOrder::LeftToRight,
            _ => PageReadOrder::RightToLeft,
        },
    };
    let Ok(defaults) = Keymap::preset(preset) else {
        return (base.clone(), KeymapApplySummary::default(), incompatible);
    };
    let mut overrides = base.clone().rebased(preset);
    let mut summary = KeymapApplySummary::default();
    let mut decline = |at: String, reason: String| {
        if let Some(report) = report.as_deref_mut() {
            report.decline(
                USER_SETTING,
                at,
                DeclineCategory::UnsupportedFeature,
                reason,
            );
        }
    };

    for (name, command) in &staged.commands {
        let at = format!("Commands.{name}");
        let Ok(LegacyResolution::Command {
            base: LegacyName::Registered { id, binding },
            clone: None,
            ..
        }) = resolve_neeview(name)
        else {
            decline(at, "No native binding slot for this command".into());
            summary.deferred_or_unregistered += 1;
            continue;
        };
        if command.origin != Origin::BuiltIn {
            decline(at, "Only built-in command shortcuts can be imported".into());
            summary.deferred_or_unregistered += 1;
            continue;
        }
        for (field, changed) in [
            (
                "TouchGesture",
                command.binding.touch != command.default.touch,
            ),
            (
                "MouseGesture",
                command.binding.mouse_gesture != command.default.mouse_gesture,
            ),
            (
                "IsShowMessage",
                command.binding.show_message != command.default.show_message,
            ),
            (
                "Parameter",
                command.binding.parameter != command.default.parameter,
            ),
        ] {
            if changed {
                decline(
                    format!("{at}.{field}"),
                    "No native import mapping for this command field".into(),
                );
            }
        }
        if command.binding.shortcut == command.default.shortcut {
            continue;
        }
        let variant = id
            .spec()
            .legacy
            .iter()
            .position(|entry| entry.name == binding.name)
            .unwrap_or(0);
        let Ok(variant) = u8::try_from(variant) else {
            summary.deferred_or_unregistered += 1;
            continue;
        };
        let slot = Slot {
            command: id,
            variant,
        };
        let mut assignments = Vec::new();
        for token in command.binding.shortcut.split(',') {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.parse::<Trigger>() {
                Ok(trigger) => {
                    if assignments
                        .iter()
                        .any(|existing: &Assignment| existing.trigger == trigger)
                    {
                        continue;
                    }
                    let assignment = defaults
                        .default_assignments(slot)
                        .iter()
                        .find(|default_item| default_item.trigger == trigger)
                        .copied()
                        .unwrap_or(Assignment {
                            trigger,
                            argument: None,
                        });
                    assignments.push(assignment);
                }
                Err(_) => {
                    summary.unparsed_triggers += 1;
                    decline(
                        format!("{at}.ShortCutKey"),
                        format!("Unsupported shortcut {trimmed:?}"),
                    );
                }
            }
        }
        if assignments.is_empty() && !command.binding.shortcut.trim().is_empty() {
            continue;
        }
        let mut candidate = overrides.clone();
        candidate.set(slot, assignments);
        if Keymap::new(preset, &candidate).is_ok() && keymap_file::encode(&candidate).is_ok() {
            overrides = candidate;
            summary.slots_mapped += 1;
        } else {
            summary.deferred_or_unregistered += 1;
            incompatible.insert(name.clone());
        }
    }

    (overrides.pruned(&defaults), summary, incompatible)
}

/// Applies `plan` into `target`, restoring configuration files if the apply fails.
///
/// - Never mutates any source profile file.
/// - Refuses to overwrite corrupt target files.
/// - Stages and fsyncs every modified target file before replacing any file.
/// - Rolls back every previously replaced file if any commit step fails.
/// - Returns a no-op report (`is_noop() == true`) without touching any file on
///   repeat runs with the same source and path map.
pub fn apply_to_profile(
    plan: &ImportPlan,
    target: &ProfileTarget,
) -> Result<ProfileApplyReport, ProfileApplyError> {
    apply_to_profile_with_fault(plan, target, |_| Ok(()))
}

/// Internal entry point with an injectable commit fault hook for deterministic
/// rollback testing across every commit step.
#[doc(hidden)]
pub fn apply_to_profile_with_fault<F>(
    plan: &ImportPlan,
    target: &ProfileTarget,
    mut fault: F,
) -> Result<ProfileApplyReport, ProfileApplyError>
where
    F: FnMut(CommitStep) -> io::Result<()>,
{
    let settings_path = target.settings_path();
    let keymap_path = target.keymap_path();
    let workspace_path = target.workspace_path();
    let library_path = target.library_path();
    let state_path = target.import_state_path();

    ensure_dir(&target.config_dir)?;
    ensure_dir(&target.data_dir)?;
    let _settings_lock = profile_lock(&settings_path)?;
    let _keymap_lock = profile_lock(&keymap_path)?;
    let _state_lock = profile_lock(&state_path)?;

    let existing_settings = load_existing_settings(&settings_path)?;
    let existing_keymap = load_existing_keymap(&keymap_path)?;
    let existing_state = load_existing_import_state(&state_path)?;
    let source_seen = existing_state.sources.contains(&plan.fingerprint.0);
    let (mut next_state, search_histories_added) = merge_import_state(plan, &existing_state);
    let mut next_settings = existing_settings.clone();
    let mut settings_dirty = false;
    if plan.whole.settings && !source_seen {
        next_settings = map_settings(
            &plan.settings,
            true,
            &existing_settings,
            &mut Report::default(),
        );
        settings_dirty = next_settings != existing_settings
            || !settings_path
                .try_exists()
                .map_err(|source| stage_error(&settings_path, source))?;
        next_state.pending_background_image = plan
            .unresolved_background_image
            .then(|| plan.fingerprint.0.clone());
    } else if next_state.pending_background_image.as_ref() == Some(&plan.fingerprint.0)
        && let Some(image) = plan
            .settings
            .values
            .get(visual_settings::BACKGROUND_IMAGE)
            .and_then(Value::as_str)
            .map(Path::new)
            .filter(|path| path.is_absolute())
    {
        // A repeat may supply the missing mapping. The native image, if one
        // was chosen meanwhile, belongs to the reader.
        if next_settings.canvas.custom.image.is_none() {
            next_settings.canvas.custom.image = Some(image.to_path_buf());
            settings_dirty = true;
        }
        next_state.pending_background_image = None;
    }
    let apply_commands = plan.whole.commands && !source_seen;
    let (next_keymap, keymap, incompatible) = map_keymap(
        &plan.keymap,
        &plan.settings,
        apply_commands,
        &existing_keymap,
        None,
    );
    let mut dispositions = Report::default();
    report_keymap_incompatibilities(
        incompatible.difference(&plan.incompatible_shortcuts),
        &mut dispositions,
    );
    let keymap_dirty = apply_commands
        && (!keymap_path
            .try_exists()
            .map_err(|source| stage_error(&keymap_path, source))?
            || next_keymap != existing_keymap);
    let state_dirty = next_state != existing_state;
    let workspace_dirty = !source_seen
        && !workspace_path
            .try_exists()
            .map_err(|source| stage_error(&workspace_path, source))?;

    let mut pending = Vec::new();
    if settings_dirty {
        let encoded = crate::native::schema::encode(&next_settings)?;
        stage_change(
            &mut pending,
            CommitStep::Settings,
            &settings_path,
            encoded.as_bytes(),
            true,
        )?;
    }
    if keymap_dirty {
        let encoded = keymap_file::encode(&next_keymap)?;
        stage_change(
            &mut pending,
            CommitStep::Keymap,
            &keymap_path,
            encoded.as_bytes(),
            true,
        )?;
    }
    let _workspace_lock = if workspace_dirty {
        ensure_dir(&target.layouts_dir())?;
        let lock = profile_lock(&workspace_path)?;
        let encoded = dump_active(WorkspacePreset::NeeViewClassic)?;
        stage_change(
            &mut pending,
            CommitStep::Workspace,
            &workspace_path,
            encoded.as_bytes(),
            false,
        )?;
        Some(lock)
    } else {
        None
    };
    if state_dirty {
        let encoded = serde_json::to_vec_pretty(&next_state)
            .map_err(|error| stage_error(&state_path, io::Error::other(error)))?;
        if encoded.len() as u64 > STATE_BYTES {
            return Err(ProfileApplyError::ImportStateLoad(
                "import state exceeds the size limit".into(),
            ));
        }
        stage_change(
            &mut pending,
            CommitStep::ImportState,
            &state_path,
            &encoded,
            false,
        )?;
    }

    // Existing databases stay on their original inode. SQLite coordinates with
    // live reader connections and its own rollback journal or WAL. A new database
    // is created privately and installed only after a successful import.
    let mut committed = Vec::new();
    let mut workspace_written = false;
    let result = (|| {
        let mut last_step = None;
        for change in pending {
            let step = change.step;
            if last_step != Some(step) {
                fault(step).map_err(|source| commit_error(step, source))?;
                last_step = Some(step);
            }
            if step == CommitStep::Workspace {
                match change.next.persist_noclobber(&change.path) {
                    Ok(_) => workspace_written = true,
                    // A workspace selected during staging takes precedence.
                    Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(commit_error(step, error.error)),
                }
            } else {
                change
                    .next
                    .persist(&change.path)
                    .map_err(|error| commit_error(step, error.error))?;
            }
            committed.push((change.path, change.backup));
            sync_parent(&committed.last().expect("just committed").0)
                .map_err(|source| commit_error(step, source))?;
        }
        if plan.records == Records::default() {
            return Ok(None);
        }
        fault(CommitStep::Catalog).map_err(|source| commit_error(CommitStep::Catalog, source))?;
        import_catalog(&library_path, &plan.fingerprint, &plan.records).map(Some)
    })();
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            let rolled_back = rollback(committed);
            return Err(match error {
                ProfileApplyError::CommitFailed { step, source, .. } => {
                    ProfileApplyError::CommitFailed {
                        step,
                        source,
                        rolled_back,
                    }
                }
                error if !rolled_back => ProfileApplyError::RollbackIncomplete(Box::new(error)),
                error => error,
            });
        }
    };
    let written = |kind| {
        outcome
            .as_ref()
            .and_then(|outcome| outcome.report.tallies.get(&kind))
            .map_or(0, |tally| tally.inserted + tally.updated)
    };
    Ok(ProfileApplyReport {
        fingerprint: plan.fingerprint.0.clone(),
        settings_written: settings_dirty,
        keymap_written: keymap_dirty,
        workspace_written,
        catalog_written: outcome
            .as_ref()
            .is_some_and(|outcome| outcome.batch.is_some()),
        import_state_written: state_dirty,
        books_written: written(RecordKind::Book),
        history_written: outcome
            .as_ref()
            .map_or(0, |outcome| outcome.history_written),
        bookmarks_written: written(RecordKind::Bookmark),
        catalog_batch: outcome
            .as_ref()
            .and_then(|outcome| outcome.batch)
            .map(|batch| batch.get()),
        locations_written: written(RecordKind::Location),
        catalog_stale: outcome.as_ref().map_or(0, |outcome| {
            outcome
                .report
                .tallies
                .values()
                .map(|tally| tally.stale)
                .sum()
        }),
        catalog_conflicts: outcome.as_ref().map_or(0, |outcome| {
            outcome
                .report
                .tallies
                .values()
                .map(|tally| tally.conflicts)
                .sum()
        }),
        search_histories_added,
        keymap,
        declined: dispositions.declined,
        declined_not_listed: dispositions.declined_not_listed,
    })
}

fn import_catalog(
    path: &Path,
    fingerprint: &lt_catalog::library::SourceFingerprint,
    records: &Records,
) -> Result<ImportOutcome, ProfileApplyError> {
    let ticks = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() / 100);
    let at = Timestamp(i64::try_from(ticks).unwrap_or(i64::MAX));
    if path
        .try_exists()
        .map_err(|source| stage_error(path, source))?
    {
        return Ok(Catalog::open(path)?.import(fingerprint, records, at)?);
    }
    let parent = path.parent().expect("catalog path has a parent");
    let staged = NamedTempFile::new_in(parent).map_err(|source| stage_error(parent, source))?;
    let outcome = Catalog::open(staged.path())?.import(fingerprint, records, at)?;
    staged
        .as_file()
        .sync_all()
        .map_err(|source| stage_error(path, source))?;
    match staged.persist_noclobber(path) {
        Ok(_) => {
            if let Err(source) = sync_parent(path) {
                let rolled_back = rollback(vec![(path.to_owned(), None)]);
                let error = commit_error(CommitStep::Catalog, source);
                return Err(if rolled_back {
                    error
                } else {
                    ProfileApplyError::RollbackIncomplete(Box::new(error))
                });
            }
            Ok(outcome)
        }
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            Ok(Catalog::open(path)?.import(fingerprint, records, at)?)
        }
        Err(error) => Err(commit_error(CommitStep::Catalog, error.error)),
    }
}

fn profile_lock(path: &Path) -> Result<File, ProfileApplyError> {
    let lock_path = sibling(path, ".lock");
    match try_lock_private(&lock_path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(stage_error(&lock_path, io::ErrorKind::WouldBlock.into())),
        // The error names the lock file.
        Err(error) => Err(stage_error(path, error.into())),
    }
}

fn commit_error(step: CommitStep, source: io::Error) -> ProfileApplyError {
    ProfileApplyError::CommitFailed {
        step,
        source,
        rolled_back: false,
    }
}

fn stage_error(path: &Path, source: io::Error) -> ProfileApplyError {
    ProfileApplyError::StageIo {
        path: path.to_owned(),
        source,
    }
}

struct FileChange {
    step: CommitStep,
    path: PathBuf,
    next: NamedTempFile,
    backup: Option<NamedTempFile>,
}

fn stage_change(
    pending: &mut Vec<FileChange>,
    step: CommitStep,
    path: &Path,
    bytes: &[u8],
    rotate: bool,
) -> Result<(), ProfileApplyError> {
    let next = stage_bytes(path.parent().expect("profile file has a parent"), bytes)?;
    if rotate && let Some(previous) = stage_copy(path)? {
        let previous_path = sibling(path, ".previous");
        pending.push(FileChange {
            step,
            backup: stage_copy(&previous_path)?,
            path: previous_path,
            next: previous,
        });
    }
    pending.push(FileChange {
        step,
        path: path.to_owned(),
        next,
        backup: stage_copy(path)?,
    });
    Ok(())
}

fn stage_copy(path: &Path) -> Result<Option<NamedTempFile>, ProfileApplyError> {
    let operation = || {
        let mut original = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut copy = NamedTempFile::new_in(path.parent().expect("profile file has a parent"))?;
        io::copy(&mut original, &mut copy)?;
        copy.as_file().sync_all()?;
        Ok(Some(copy))
    };
    operation().map_err(|source| stage_error(path, source))
}

fn rollback(entries: Vec<(PathBuf, Option<NamedTempFile>)>) -> bool {
    let mut ok = true;
    for (path, backup) in entries.into_iter().rev() {
        let result = match backup {
            Some(backup) => backup
                .persist(&path)
                .map(|_| ())
                .map_err(|error| error.error),
            None => fs::remove_file(&path),
        };
        ok &= result.and_then(|()| sync_parent(&path)).is_ok();
    }
    ok
}

fn load_existing_settings(path: &Path) -> Result<NativeSettings, ProfileApplyError> {
    match SettingsFile::new(path).load()? {
        LoadOutcome::Defaults(settings) | LoadOutcome::Primary(settings) => Ok(settings),
        LoadOutcome::Recovered {
            primary_error: Some(error),
            ..
        } => Err(ProfileApplyError::CorruptSettings(error.to_string())),
        LoadOutcome::Recovered {
            settings,
            primary_error: None,
        } => Ok(settings),
    }
}

fn load_existing_keymap(path: &Path) -> Result<Overrides, ProfileApplyError> {
    match KeymapFile::new(path).load()? {
        KeymapLoad::Defaults(overrides) | KeymapLoad::Primary(overrides) => Ok(overrides),
        KeymapLoad::Recovered {
            primary_error: Some(error),
            ..
        } => Err(ProfileApplyError::CorruptKeymap(error.to_string())),
        KeymapLoad::Recovered {
            overrides,
            primary_error: None,
        } => Ok(overrides),
    }
}

const STATE_BYTES: u64 = 16 * 1024 * 1024;

fn load_existing_import_state(path: &Path) -> Result<PersistedImportState, ProfileApplyError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(PersistedImportState::default());
        }
        Err(error) => return Err(ProfileApplyError::ImportStateLoad(error.to_string())),
    };
    let mut bytes = Vec::new();
    file.take(STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ProfileApplyError::ImportStateLoad(error.to_string()))?;
    if bytes.len() as u64 > STATE_BYTES {
        return Err(ProfileApplyError::ImportStateLoad(
            "import state exceeds the size limit".into(),
        ));
    }
    let state: PersistedImportState = serde_json::from_slice(&bytes)
        .map_err(|error| ProfileApplyError::ImportStateLoad(error.to_string()))?;
    if state.schema_version != IMPORT_STATE_SCHEMA_VERSION {
        return Err(ProfileApplyError::ImportStateLoad(format!(
            "unsupported schema_version {}",
            state.schema_version
        )));
    }
    Ok(state)
}

fn merge_import_state(
    plan: &ImportPlan,
    existing: &PersistedImportState,
) -> (PersistedImportState, usize) {
    let mut next = existing.clone();
    next.schema_version = IMPORT_STATE_SCHEMA_VERSION;
    next.sources.insert(plan.fingerprint.0.clone());

    let mut search_histories_added = 0usize;
    for (kind, terms) in &plan.search_histories {
        let bucket = next.search_histories.entry(kind.clone()).or_default();
        for term in terms {
            if !bucket.iter().any(|seen| seen == term) {
                bucket.push(term.clone());
                search_histories_added += 1;
            }
        }
    }
    (next, search_histories_added)
}

fn ensure_dir(dir: &Path) -> Result<(), ProfileApplyError> {
    fs::create_dir_all(dir).map_err(|source| ProfileApplyError::StageIo {
        path: dir.to_path_buf(),
        source,
    })
}

fn stage_bytes(dir: &Path, bytes: &[u8]) -> Result<NamedTempFile, ProfileApplyError> {
    let mut file = NamedTempFile::new_in(dir).map_err(|source| ProfileApplyError::StageIo {
        path: dir.to_path_buf(),
        source,
    })?;
    file.write_all(bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|source| ProfileApplyError::StageIo {
            path: file.path().to_path_buf(),
            source,
        })?;
    Ok(file)
}

fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            File::open(parent)?.sync_all()?;
        }
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ProfileApplyReport;

    #[test]
    fn a_workspace_write_counts_as_a_profile_change() {
        let report = ProfileApplyReport {
            workspace_written: true,
            ..ProfileApplyReport::default()
        };
        assert!(!report.is_noop());
    }

    #[test]
    fn pdf_archive_settings_import_from_neeview_and_decline_invalid_opaque_values() {
        use serde_json::json;

        use super::apply_settings_to_native;
        use crate::native::{DEFAULT_PDF_RENDER_SIZE, NativeSettings};
        use crate::neeview::{
            dry_run,
            paths::{PathMap, PathStyle},
            schema::Schema,
            source::Profile,
        };

        let make_plan = |pdf_json: serde_json::Value| {
            let user_setting = json!({
                "Format": "NeeView/46.3.0",
                "Config": { "Archive": { "Pdf": pdf_json } }
            });
            let files = std::collections::BTreeMap::from([(
                "UserSetting.json".to_owned(),
                serde_json::to_vec(&user_setting).unwrap(),
            )]);
            dry_run(
                &Profile::from_files(files),
                Schema::neeview_46_3(),
                &PathMap::new(PathStyle::Posix),
                None,
            )
            .unwrap()
        };

        // Valid import: bool, semicolon-separated FileTypeCollection, floating-point Size + clamping.
        let plan = make_plan(json!({
            "IsEnabled": false,
            "SupportFileTypes": ".PDF; xpdf ; .pdf; ;",
            "RenderSize": "120, 2560.6"
        }));
        assert!(
            plan.report
                .declined
                .iter()
                .all(|d| !d.at.starts_with("Config.Archive.Pdf")),
            "mapped PDF settings should not be declined: {:?}",
            plan.report.declined
        );
        let (native, declined) =
            apply_settings_to_native(&plan.settings, true, &NativeSettings::default());
        assert!(declined.is_empty(), "{declined:?}");
        assert!(!native.pdf.is_enabled);
        assert_eq!(native.pdf.support_file_types, [".pdf", ".xpdf"]);
        assert_eq!(native.pdf.render_size, (256, 2561));

        let quoted = make_plan(json!({ "SupportFileTypes": "\".pdf;scan\";.xpdf" }));
        let (native, declined) =
            apply_settings_to_native(&quoted.settings, true, &NativeSettings::default());
        assert!(declined.is_empty(), "{declined:?}");
        assert_eq!(native.pdf.support_file_types, [".pdf;scan", ".xpdf"]);
        assert_eq!(
            NativeSettings::from_toml(&native.to_toml().unwrap()).unwrap(),
            native
        );
        assert!(native.pdf.matches(std::path::Path::new("book.PDF;SCAN")));

        // Invalid opaque values are declined cleanly and keep NeeView defaults.
        let bad = make_plan(json!({
            "SupportFileTypes": ".pdf;bad/ext",
            "RenderSize": "Empty"
        }));
        let (native, declined) =
            apply_settings_to_native(&bad.settings, true, &NativeSettings::default());
        assert_eq!(native.pdf.support_file_types, [".pdf"]);
        assert_eq!(native.pdf.render_size, DEFAULT_PDF_RENDER_SIZE);
        assert!(
            declined
                .iter()
                .any(|d| d.at == "Config.Archive.Pdf.SupportFileTypes")
        );
        assert!(
            declined
                .iter()
                .any(|d| d.at == "Config.Archive.Pdf.RenderSize")
        );

        let non_string = make_plan(json!({
            "SupportFileTypes": 42,
            "RenderSize": "Infinity, 1080"
        }));
        let (native, declined) =
            apply_settings_to_native(&non_string.settings, true, &NativeSettings::default());
        assert_eq!(native.pdf.support_file_types, [".pdf"]);
        assert_eq!(native.pdf.render_size, DEFAULT_PDF_RENDER_SIZE);
        assert_eq!(declined.len(), 2);

        // Empty SupportFileTypes string validly clears the list, while bare/double dots decline.
        let empty = make_plan(json!({ "SupportFileTypes": "" }));
        let (native, declined) =
            apply_settings_to_native(&empty.settings, true, &NativeSettings::default());
        assert!(declined.is_empty(), "{declined:?}");
        assert!(native.pdf.support_file_types.is_empty());

        for bad_types in [".", "..pdf", ".pdf;.", "\".pdf;scan", "\".pdf\"junk"] {
            let plan = make_plan(json!({ "SupportFileTypes": bad_types }));
            let (native, declined) =
                apply_settings_to_native(&plan.settings, true, &NativeSettings::default());
            assert_eq!(native.pdf.support_file_types, [".pdf"], "{bad_types:?}");
            assert!(
                declined
                    .iter()
                    .any(|d| d.at == "Config.Archive.Pdf.SupportFileTypes"),
                "{bad_types:?}: {declined:?}"
            );
        }

        for bad_size in ["-10, 1080", "NaN, 1080", "1920, 1080, 1", "1e20, 1080"] {
            let plan = make_plan(json!({ "RenderSize": bad_size }));
            let (native, declined) =
                apply_settings_to_native(&plan.settings, true, &NativeSettings::default());
            assert_eq!(
                native.pdf.render_size, DEFAULT_PDF_RENDER_SIZE,
                "{bad_size:?}"
            );
            assert!(
                declined
                    .iter()
                    .any(|d| d.at == "Config.Archive.Pdf.RenderSize"),
                "{bad_size:?}: {declined:?}"
            );
        }
    }
}
