//! Single-transaction staged apply of a NeeView [`ImportPlan`] into a Leafturn
//! profile (`settings.toml`, `keymap.toml`, `library.sqlite`, and
//! `neeview-import-state.json`).
//!
//! Every target file is validated before anything is touched, every dirty
//! output is staged and synced in temporary files beside its destination, and
//! every commit step is protected by a rollback journal. A second apply of the
//! same source and path map is a pure no-op that touches zero files and zero
//! database rows.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use lt_catalog::library::{Resolution, Timestamp};
use lt_catalog::store::{BookResolution, Catalog, ReadingMemory, StoreError};
use lt_command::{
    InputScheme, LegacyName, LegacyResolution, PageReadOrder, Preset, resolve_neeview,
};
use lt_core::notice::ShowMessageStyle;
use lt_core::pan_zoom::{HorizontalOrigin, MovementConstraint, PageMoveType, VerticalOrigin};
use lt_core::reading::PageEndAction;
use lt_core::view_transform::{AutoRotatePolicy, TransformCenter, TransformPreferences};
use lt_input::{Assignment, Keymap, Overrides, Slot, Trigger, keymap_file};
use lt_theme::{BackgroundMode, ThemeType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;

use crate::keymap::{KeymapFile, KeymapLoad, KeymapLoadError};
use crate::native::{LoadError, LoadOutcome, NativeSettings, SettingsFile};

use super::ImportPlan;
use super::commands::{Origin, StagedKeymap};
use super::report::{DeclineCategory, Declined};
use super::settings::StagedSettings;
use super::source::USER_SETTING;

/// Current schema version of `neeview-import-state.json`.
pub const IMPORT_STATE_SCHEMA_VERSION: u32 = 1;
/// File name of the persisted NeeView import state in the profile data directory.
pub const IMPORT_STATE_FILE: &str = "neeview-import-state.json";

/// Target directories of a Leafturn profile to apply an [`ImportPlan`] into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileTarget {
    /// Directory holding `settings.toml` and `keymap.toml`.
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
}

/// Which target file a commit step replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum CommitStep {
    /// `settings.toml`
    Settings,
    /// `keymap.toml`
    Keymap,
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
    SettingsLoad(#[from] LoadError),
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
    /// Catalog inspection or staging failed before any commit.
    #[error("catalog error: {0}")]
    Catalog(#[from] StoreError),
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

/// One persisted playlist item stored in `neeview-import-state.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedPlaylistItem {
    /// Canonical NeeView location key.
    pub target: String,
    /// Resolved native path, if mapped.
    pub mapped_path: Option<String>,
    /// Optional display name.
    pub name: Option<String>,
    /// Whether upstream marked the entry unlinked.
    pub unlinked: bool,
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
    /// Imported custom theme filenames.
    pub themes: BTreeSet<String>,
    /// Imported script filenames (kept disabled until reviewed).
    pub scripts: BTreeSet<String>,
    /// Imported playlists keyed by `.nvpls` filename.
    pub playlists: BTreeMap<String, Vec<PersistedPlaylistItem>>,
    /// Bookmark folder paths and their ordering positions.
    pub bookmark_folders: BTreeMap<String, usize>,
    /// Quick-access entries keyed by `folder::target::occurrence`.
    pub quick_access: BTreeMap<String, Option<String>>,
    /// Bookshelf folder states keyed by canonical NeeView location key.
    pub folder_states: BTreeMap<String, Option<String>>,
}

impl Default for PersistedImportState {
    fn default() -> Self {
        Self {
            schema_version: IMPORT_STATE_SCHEMA_VERSION,
            sources: BTreeSet::new(),
            search_histories: BTreeMap::new(),
            themes: BTreeSet::new(),
            scripts: BTreeSet::new(),
            playlists: BTreeMap::new(),
            bookmark_folders: BTreeMap::new(),
            quick_access: BTreeMap::new(),
            folder_states: BTreeMap::new(),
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
    /// Whether `library.sqlite` was written.
    pub catalog_written: bool,
    /// Whether `neeview-import-state.json` was written.
    pub import_state_written: bool,
    /// Number of books inserted or updated in `library.sqlite`.
    pub books_written: usize,
    /// Number of history rows inserted or updated in `library.sqlite`.
    pub history_written: usize,
    /// Number of bookmark rows inserted in `library.sqlite`.
    pub bookmarks_written: usize,
    /// Number of search history terms newly merged into `neeview-import-state.json`.
    pub search_histories_added: usize,
    /// How command shortcuts mapped onto native `keymap.toml`.
    pub keymap: KeymapApplySummary,
    /// Additional settings declined during native conversion (e.g. unsupported
    /// custom WPF theme or checkered canvas background).
    pub declined: Vec<Declined>,
}

impl ProfileApplyReport {
    /// Whether applying touched zero files and zero database rows.
    #[must_use]
    pub const fn is_noop(&self) -> bool {
        !self.settings_written
            && !self.keymap_written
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
            writeln!(
                f,
                "Apply result: no-op (profile already matches this source and path map)"
            )?;
            return Ok(());
        }
        writeln!(f, "Apply result: committed")?;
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
            "  library.sqlite written: {} (books: {}, history: {}, bookmarks: {})",
            self.catalog_written, self.books_written, self.history_written, self.bookmarks_written
        )?;
        writeln!(
            f,
            "  {IMPORT_STATE_FILE} written: {} (search terms added: {})",
            self.import_state_written, self.search_histories_added
        )?;
        if !self.declined.is_empty() {
            writeln!(
                f,
                "  Additional conversion declines: {}",
                self.declined.len()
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
/// while preserving Leafturn-only canvas colour tuning from `base.canvas`.
#[must_use]
pub fn apply_settings_to_native(
    staged: &StagedSettings,
    whole: bool,
    base: &NativeSettings,
) -> (NativeSettings, Vec<Declined>) {
    if !whole {
        return (base.clone(), Vec::new());
    }
    let mut declined = Vec::new();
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

    let mut current_book = staged.book_setting("BookSetting");
    if !(current_book.base_scale.is_finite() && current_book.base_scale > 0.0) {
        current_book.base_scale = default.current_book.base_scale;
    }
    let mut default_book = staged.book_setting("BookSettingDefault");
    if !(default_book.base_scale.is_finite() && default_book.base_scale > 0.0) {
        default_book.base_scale = default.default_book.base_scale;
    }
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
            declined.push(Declined {
                file: USER_SETTING.to_owned(),
                at: "Config.Theme.ThemeType".to_owned(),
                category: DeclineCategory::UnsupportedFeature,
                reason: format!(
                    "NeeView theme {other:?} has no built-in Leafturn equivalent; kept Dark"
                ),
            });
            default.theme
        }
    };

    let background = match str_at("Background.BackgroundType") {
        None => default.background,
        Some("Black") => BackgroundMode::Black,
        Some("White") => BackgroundMode::White,
        Some("Auto") => BackgroundMode::Auto,
        Some(other) => {
            declined.push(Declined {
                file: USER_SETTING.to_owned(),
                at: "Config.Background.BackgroundType".to_owned(),
                category: DeclineCategory::UnsupportedFeature,
                reason: format!(
                    "NeeView background {other:?} has no native equivalent; kept Themed"
                ),
            });
            default.background
        }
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

    let next = NativeSettings {
        current_book,
        default_book,
        book_policy,
        page_end_action,
        view_transforms,
        theme,
        background,
        canvas: base.canvas,
        loading_page_visible,
        loading_style,
        history,
        film_strip,
        slider,
    };
    (next, declined)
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
    if !whole {
        return (base.clone(), KeymapApplySummary::default());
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
        return (base.clone(), KeymapApplySummary::default());
    };
    let mut overrides = Overrides::new(preset);
    let mut summary = KeymapApplySummary::default();

    for (name, command) in &staged.commands {
        if command.origin != Origin::BuiltIn {
            summary.deferred_or_unregistered += 1;
            continue;
        }
        let Ok(LegacyResolution::Command {
            base: LegacyName::Registered { id, binding },
            clone: None,
            ..
        }) = resolve_neeview(name)
        else {
            summary.deferred_or_unregistered += 1;
            continue;
        };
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
                }
            }
        }
        let mut candidate = overrides.clone();
        candidate.set(slot, assignments);
        if Keymap::new(preset, &candidate).is_ok() && keymap_file::encode(&candidate).is_ok() {
            overrides = candidate;
            summary.slots_mapped += 1;
        } else {
            summary.deferred_or_unregistered += 1;
        }
    }

    (overrides.pruned(&defaults), summary)
}

/// Applies `plan` into `target` in a single staged transaction with rollback.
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
    let library_path = target.library_path();
    let state_path = target.import_state_path();

    // Phase 1: Validate & load existing target profile read-only.
    let existing_settings = load_existing_settings(&settings_path)?;
    let existing_keymap = load_existing_keymap(&keymap_path)?;
    let existing_state = load_existing_import_state(&state_path)?;
    let existing_catalog = if library_path.exists() {
        Some(Catalog::open(&library_path)?)
    } else {
        None
    };

    // Phase 2: Compute desired next states in memory.
    let (next_settings, declined) =
        apply_settings_to_native(&plan.settings, plan.whole.settings, &existing_settings);
    let (next_keymap, keymap_summary) = apply_keymap_to_overrides(
        &plan.keymap,
        &plan.settings,
        plan.whole.commands,
        &existing_keymap,
    );
    let (next_state, search_histories_added) = merge_import_state(plan, &existing_state);

    let settings_dirty =
        plan.whole.settings && (!settings_path.exists() || next_settings != existing_settings);
    let keymap_dirty =
        plan.whole.commands && (!keymap_path.exists() || next_keymap != existing_keymap);
    let state_dirty = !state_path.exists() || next_state != existing_state;

    let catalog_plan = plan_catalog_delta(plan, existing_catalog.as_ref())?;
    let catalog_dirty = catalog_plan.has_changes()
        || (!library_path.exists()
            && (!plan.records.books.is_empty() || !plan.records.bookmarks.is_empty()));

    if !settings_dirty && !keymap_dirty && !catalog_dirty && !state_dirty {
        return Ok(ProfileApplyReport {
            fingerprint: plan.fingerprint.0.clone(),
            keymap: keymap_summary,
            declined,
            ..ProfileApplyReport::default()
        });
    }

    // Phase 3: Stage every dirty artifact into synced temp files inside target dirs.
    ensure_dir(&target.config_dir)?;
    ensure_dir(&target.data_dir)?;

    let staged_settings = if settings_dirty {
        let encoded = crate::native::schema::encode(&next_settings)?;
        Some(stage_bytes(&target.config_dir, encoded.as_bytes())?)
    } else {
        None
    };

    let staged_keymap = if keymap_dirty {
        let encoded = keymap_file::encode(&next_keymap)?;
        Some(stage_bytes(&target.config_dir, encoded.as_bytes())?)
    } else {
        None
    };

    let (staged_catalog, books_written, history_written, bookmarks_written) = if catalog_dirty {
        let staged_file = NamedTempFile::new_in(&target.data_dir).map_err(|source| {
            ProfileApplyError::StageIo {
                path: target.data_dir.clone(),
                source,
            }
        })?;
        let staged_path = staged_file.into_temp_path();
        if let Some(catalog) = existing_catalog.as_ref() {
            catalog.snapshot_to(&staged_path)?;
        }
        // Release the read handle before opening and mutating the staged copy.
        drop(existing_catalog);
        let mut catalog = Catalog::open(&staged_path)?;
        let counts = apply_records_to_catalog(&mut catalog, plan)?;
        drop(catalog);
        sync_file(&staged_path)?;
        (
            Some(staged_path),
            counts.books_written,
            counts.history_written,
            counts.bookmarks_written,
        )
    } else {
        drop(existing_catalog);
        (None, 0, 0, 0)
    };

    let staged_state = if state_dirty {
        let encoded = serde_json::to_string_pretty(&next_state).map_err(|error| {
            ProfileApplyError::StageIo {
                path: state_path.clone(),
                source: io::Error::other(error),
            }
        })?;
        Some(stage_bytes(&target.data_dir, encoded.as_bytes())?)
    } else {
        None
    };

    // Phase 4: Snapshot originals for rollback, then commit all dirty targets.
    let mut backups: Vec<RollbackEntry> = Vec::new();
    let mut pending: Vec<(CommitStep, PathBuf, StagedPayload)> = Vec::new();
    if let Some(temp) = staged_settings {
        backups.push(snapshot_for_rollback(&settings_path, &target.config_dir)?);
        pending.push((
            CommitStep::Settings,
            settings_path,
            StagedPayload::File(temp),
        ));
    }
    if let Some(temp) = staged_keymap {
        backups.push(snapshot_for_rollback(&keymap_path, &target.config_dir)?);
        pending.push((CommitStep::Keymap, keymap_path, StagedPayload::File(temp)));
    }
    if let Some(temp_path) = staged_catalog {
        backups.push(snapshot_for_rollback(&library_path, &target.data_dir)?);
        pending.push((
            CommitStep::Catalog,
            library_path,
            StagedPayload::TempPath(temp_path),
        ));
    }
    if let Some(temp) = staged_state {
        backups.push(snapshot_for_rollback(&state_path, &target.data_dir)?);
        pending.push((
            CommitStep::ImportState,
            state_path,
            StagedPayload::File(temp),
        ));
    }

    let mut committed_count = 0usize;
    for (step, destination, payload) in pending {
        let commit_result = fault(step).and_then(|()| {
            payload.persist(&destination)?;
            sync_parent(&destination)?;
            Ok(())
        });
        match commit_result {
            Ok(()) => {
                committed_count += 1;
            }
            Err(source) => {
                let rolled_back = rollback(&backups[..committed_count]);
                return Err(ProfileApplyError::CommitFailed {
                    step,
                    source,
                    rolled_back,
                });
            }
        }
    }

    Ok(ProfileApplyReport {
        fingerprint: plan.fingerprint.0.clone(),
        settings_written: settings_dirty,
        keymap_written: keymap_dirty,
        catalog_written: catalog_dirty,
        import_state_written: state_dirty,
        books_written,
        history_written,
        bookmarks_written,
        search_histories_added,
        keymap: keymap_summary,
        declined,
    })
}

enum StagedPayload {
    File(NamedTempFile),
    TempPath(tempfile::TempPath),
}

impl StagedPayload {
    fn persist(self, destination: &Path) -> io::Result<()> {
        match self {
            Self::File(file) => file.persist(destination).map(|_| ()).map_err(|e| e.error),
            Self::TempPath(path) => path.persist(destination).map_err(|e| e.error),
        }
    }
}

enum RollbackEntry {
    Restore {
        target: PathBuf,
        backup: NamedTempFile,
    },
    Remove {
        target: PathBuf,
    },
}

fn snapshot_for_rollback(target: &Path, dir: &Path) -> Result<RollbackEntry, ProfileApplyError> {
    if !target.exists() {
        return Ok(RollbackEntry::Remove {
            target: target.to_path_buf(),
        });
    }
    let bytes = fs::read(target).map_err(|source| ProfileApplyError::StageIo {
        path: target.to_path_buf(),
        source,
    })?;
    let backup = stage_bytes(dir, &bytes)?;
    Ok(RollbackEntry::Restore {
        target: target.to_path_buf(),
        backup,
    })
}

fn rollback(entries: &[RollbackEntry]) -> bool {
    let mut ok = true;
    for entry in entries.iter().rev() {
        let result = match entry {
            RollbackEntry::Remove { target } => match fs::remove_file(target) {
                Ok(()) => sync_parent(target),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
            RollbackEntry::Restore { target, backup } => {
                fs::read(backup.path()).and_then(|bytes| {
                    let parent = target.parent().unwrap_or_else(|| Path::new("."));
                    let mut temp = NamedTempFile::new_in(parent)?;
                    temp.write_all(&bytes)?;
                    temp.as_file().sync_all()?;
                    temp.persist(target).map_err(|e| e.error)?;
                    sync_parent(target)
                })
            }
        };
        if result.is_err() {
            ok = false;
        }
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

fn load_existing_import_state(path: &Path) -> Result<PersistedImportState, ProfileApplyError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(PersistedImportState::default());
        }
        Err(error) => return Err(ProfileApplyError::ImportStateLoad(error.to_string())),
    };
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
    for theme in &plan.themes {
        next.themes.insert(theme.clone());
    }
    for script in &plan.keymap.scripts {
        next.scripts.insert(script.name.clone());
    }
    for (playlist_name, items) in &plan.records.playlists {
        let mapped_items: Vec<PersistedPlaylistItem> = items
            .iter()
            .map(|item| {
                let mapped_path =
                    plan.records.locations.get(&item.target).and_then(|loc| {
                        match &loc.resolution {
                            Resolution::Mapped(path) => Some(path.clone()),
                            _ => None,
                        }
                    });
                PersistedPlaylistItem {
                    target: item.target.0.clone(),
                    mapped_path,
                    name: item.name.clone(),
                    unlinked: item.unlinked,
                }
            })
            .collect();
        next.playlists.insert(playlist_name.clone(), mapped_items);
    }
    for (folder_path, folder) in &plan.records.bookmark_folders {
        next.bookmark_folders
            .insert(folder_path.join("/"), folder.position);
    }
    for (leaf_id, entry) in &plan.records.quick_access {
        let key = format!(
            "{}::{}::{}",
            leaf_id.folder.join("/"),
            leaf_id.target.0,
            leaf_id.occurrence
        );
        next.quick_access.insert(key, entry.name.clone());
    }
    for (key, folder) in &plan.records.folders {
        next.folder_states
            .insert(key.0.clone(), folder.order.clone());
    }
    (next, search_histories_added)
}

#[derive(Default)]
struct CatalogCounts {
    books_written: usize,
    history_written: usize,
    bookmarks_written: usize,
}

impl CatalogCounts {
    const fn has_changes(&self) -> bool {
        self.books_written > 0 || self.history_written > 0 || self.bookmarks_written > 0
    }
}

fn mapped_absolute_path(resolution: &Resolution) -> Option<&Path> {
    match resolution {
        Resolution::Mapped(native) => {
            let path = Path::new(native);
            path.is_absolute().then_some(path)
        }
        Resolution::Unresolved | Resolution::Virtual => None,
    }
}

fn sanitized_memory(record: &lt_catalog::library::BookRecord) -> ReadingMemory {
    let mut record = record.clone();
    if !(record.setting.base_scale.is_finite() && record.setting.base_scale > 0.0) {
        record.setting.base_scale = 1.0;
    }
    ReadingMemory::from_neeview(record)
}

fn plan_catalog_delta(
    plan: &ImportPlan,
    existing: Option<&Catalog>,
) -> Result<CatalogCounts, StoreError> {
    let mut counts = CatalogCounts::default();
    let history_map: BTreeMap<_, _> = match existing {
        Some(catalog) => catalog
            .history()?
            .into_iter()
            .map(|entry| (entry.book, entry.last_access))
            .collect(),
        None => BTreeMap::new(),
    };
    let bookmarked_set: BTreeSet<_> = match existing {
        Some(catalog) => catalog
            .bookmarks()?
            .into_iter()
            .map(|entry| entry.book)
            .collect(),
        None => BTreeSet::new(),
    };

    for (key, record) in &plan.records.books {
        let Some(located) = plan.records.locations.get(key) else {
            continue;
        };
        let mapped = mapped_absolute_path(&located.resolution);
        let desired_memory = sanitized_memory(record);
        match existing
            .map(|cat| cat.find_neeview(&located.original))
            .transpose()?
            .flatten()
        {
            None => {
                counts.books_written += 1;
                if record.last_access.is_some() {
                    counts.history_written += 1;
                }
            }
            Some(book_id) => {
                let book = existing
                    .expect("catalog present")
                    .book(book_id)?
                    .expect("found book exists");
                let mapping_updates = mapped.is_some_and(|path| match &book.resolution {
                    BookResolution::Unresolved => true,
                    BookResolution::Mapped {
                        path: current,
                        confirmed: false,
                    } => current != path,
                    BookResolution::Mapped {
                        confirmed: true, ..
                    }
                    | BookResolution::Virtual => false,
                });
                let memory_updates = book.memory.as_ref() != Some(&desired_memory)
                    || book.remembered_at != record.last_access;
                if mapping_updates || memory_updates {
                    counts.books_written += 1;
                }
                if let Some(ts) = record.last_access
                    && history_map.get(&book_id) != Some(&ts)
                {
                    counts.history_written += 1;
                }
            }
        }
    }

    for (leaf_id, bookmark) in &plan.records.bookmarks {
        if bookmark.unlinked {
            continue;
        }
        let Some(located) = plan.records.locations.get(&leaf_id.target) else {
            continue;
        };
        match existing
            .map(|cat| cat.find_neeview(&located.original))
            .transpose()?
            .flatten()
        {
            None => {
                counts.bookmarks_written += 1;
            }
            Some(book_id) => {
                if !bookmarked_set.contains(&book_id) {
                    counts.bookmarks_written += 1;
                }
            }
        }
    }

    Ok(counts)
}

fn apply_records_to_catalog(
    catalog: &mut Catalog,
    plan: &ImportPlan,
) -> Result<CatalogCounts, StoreError> {
    let history_map: BTreeMap<_, _> = catalog
        .history()?
        .into_iter()
        .map(|entry| (entry.book, entry.last_access))
        .collect();
    let mut counts = CatalogCounts::default();
    catalog.write(|writer| {
        for (key, record) in &plan.records.books {
            let Some(located) = plan.records.locations.get(key) else {
                continue;
            };
            let mapped = mapped_absolute_path(&located.resolution);
            let book_id = writer.neeview_book(&located.original, mapped)?;
            let desired_memory = sanitized_memory(record);
            let existing = writer.book(book_id)?;
            let memory_differs = existing.as_ref().is_none_or(|book| {
                book.memory.as_ref() != Some(&desired_memory)
                    || book.remembered_at != record.last_access
            });
            if memory_differs {
                writer.set_memory(book_id, &desired_memory, record.last_access)?;
                counts.books_written += 1;
            }
            if let Some(ts) = record.last_access
                && history_map.get(&book_id) != Some(&ts)
            {
                writer.set_history(book_id, Some(ts))?;
                counts.history_written += 1;
            }
        }
        for (leaf_id, bookmark) in &plan.records.bookmarks {
            if bookmark.unlinked {
                continue;
            }
            let Some(located) = plan.records.locations.get(&leaf_id.target) else {
                continue;
            };
            let mapped = mapped_absolute_path(&located.resolution);
            let book_id = writer.neeview_book(&located.original, mapped)?;
            if !writer.is_bookmarked(book_id)? {
                let ts = bookmark.entry_time.unwrap_or(Timestamp(0));
                writer.set_bookmark(book_id, Some(ts))?;
                counts.bookmarks_written += 1;
            }
        }
        Ok(())
    })?;
    Ok(counts)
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

fn sync_file(path: &Path) -> Result<(), ProfileApplyError> {
    File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.sync_all())
        .map_err(|source| ProfileApplyError::StageIo {
            path: path.to_path_buf(),
            source,
        })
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
