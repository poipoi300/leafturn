//! Import of NeeView 46.3 save data: `UserSetting.json`, `History.json`,
//! `Bookmark.json`, legacy `Pagemark.json`, `Foldres.json`, `QuicAccess.json`
//! and `Playlists/*.nvpls`, from a profile directory or a backup ZIP.
//!
//! [`dry_run`] reads a [`Profile`] and stages everything without writing
//! anywhere; [`ImportPlan::apply`] merges the staged plan into a
//! [`StagedProfile`]. File names, property names and version rules were read
//! from the NeeView 46.3 source (MIT, commit 686a433); each module names the
//! files it follows.

pub mod apply;
pub mod commands;
pub mod format;
pub use lt_json as json;
mod library;
mod migrate;
pub mod paths;
pub mod props;
pub mod report;
pub mod schema;
mod script_guidance;
pub mod settings;
pub mod source;
pub mod time;
mod visual_settings;

use std::collections::{BTreeMap, BTreeSet};

use lt_catalog::library::{Library, MergeReport, Records, Resolution, SourceFingerprint};
use serde_json::Value;

use commands::{Origin, StagedCommand, StagedKeymap};
use format::{FormatError, FormatVersion};
use json::Dialect;
use library::Stage;
use paths::{Found, PathMap, Probe};
use report::{DeclineCategory, FileSummary, Report, Why};
use schema::Schema;
use script_guidance::{LISTED_SCRIPTS, ScriptGuidance};
use settings::StagedSettings;
use source::{BOOKMARK, FOLDERS, HISTORY, PAGEMARK, Profile, QUICK_ACCESS, USER_SETTING};

const SCRIPT_EXTENSION: &str = ".nvjs";
/// Settings that move a save file out of the profile, and what they move.
const RELOCATIONS: [(&str, &str); 5] = [
    ("History.HistoryFilePath", HISTORY),
    ("Bookmark.BookmarkFilePath", BOOKMARK),
    ("Playlist.PlaylistFolder", "Playlists"),
    ("Theme.CustomThemeFolder", "Themes"),
    ("Script.ScriptFolder", "Scripts"),
];

/// A save file that cannot be imported at all.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// Not JSON, even with comments and trailing commas allowed.
    #[error("{file}: {source}")]
    Json {
        /// Name inside the profile.
        file: String,
        /// The parse failure.
        source: json::JsonError,
    },
    /// The `Format` stamp is missing, malformed or of another file kind.
    /// NeeView refuses such a file too.
    #[error("{file}: {source}")]
    Format {
        /// Name inside the profile.
        file: String,
        /// What is wrong with the stamp.
        source: FormatError,
    },
}

/// Everything a dry run staged, and what it found on the way.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportPlan {
    /// Identifies the exact source files.
    pub fingerprint: SourceFingerprint,
    /// Which of the tables below are the source's whole state.
    pub whole: Whole,
    /// Settings the profile changed from NeeView's defaults.
    pub settings: StagedSettings,
    /// Command bindings, drag actions and scripts.
    pub keymap: StagedKeymap,
    /// Library records: books, bookmarks, folders, quick access, playlists.
    pub records: Records,
    /// Staged search-box histories by NeeView list name.
    pub search_histories: BTreeMap<String, Vec<String>>,
    /// File names of the profile's custom themes.
    pub themes: BTreeSet<String>,
    /// Counts, losses, conflicts and unresolved locations.
    pub report: Report,
    unresolved_background_image: bool,
    incompatible_shortcuts: BTreeSet<String>,
}

/// The tables of an [`ImportPlan`] that are the source's whole state, so that
/// anything they leave out is at NeeView's default. They follow what
/// `UserSettingTools.Restore` replaces when NeeView imports the file. None
/// is whole when the source has no `UserSetting.json`, or one that NeeView
/// could not deserialise and from which nothing is staged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Whole {
    /// Settings: the file was read. Without a `Config` NeeView makes a
    /// default one (`UserSettingValidator.Validate`) and restores from it.
    pub settings: bool,
    /// Command bindings: the file was read. NeeView restores every command,
    /// with or without a `Commands` table.
    pub commands: bool,
    /// Drag actions: the file was read and has a `DragActions` table.
    /// NeeView leaves them alone without one.
    pub drag_actions: bool,
}

/// The state an import is applied to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StagedProfile {
    /// Library records and the sources merged into them.
    pub library: Library,
    /// Imported settings by NeeView config path.
    pub settings: BTreeMap<String, Value>,
    /// Imported command bindings, drag actions and scripts.
    pub keymap: StagedKeymap,
    /// Imported search histories by NeeView list name.
    pub search_histories: BTreeMap<String, Vec<String>>,
    /// Imported theme file names.
    pub themes: BTreeSet<String>,
}

/// What [`ImportPlan::apply`] changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyReport {
    /// The library merge.
    pub library: MergeReport,
    /// Settings added, changed or returned to their default.
    pub settings_changed: usize,
    /// Command bindings, drag actions, scripts and themes added, changed or
    /// returned to their default.
    pub bindings_changed: usize,
    /// Search history terms added.
    pub search_histories_changed: usize,
}

impl ApplyReport {
    /// Whether applying left the staged profile exactly as it was.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.library.is_noop()
            && self.settings_changed == 0
            && self.bindings_changed == 0
            && self.search_histories_changed == 0
    }
}

/// Gives `target` every entry of `source` and, when `source` is the whole
/// state, drops the entries it lacks unless `outside` says the source does
/// not speak for them. Returns how many entries changed.
fn take<K: Ord + Clone, V: PartialEq + Clone>(
    target: &mut BTreeMap<K, V>,
    source: &BTreeMap<K, V>,
    whole: bool,
    outside: impl Fn(&K, &V) -> bool,
) -> usize {
    let mut changed = 0;
    if whole {
        target.retain(|key, value| {
            let kept = source.contains_key(key) || outside(key, value);
            changed += usize::from(!kept);
            kept
        });
    }
    for (key, value) in source {
        if target.get(key) != Some(value) {
            target.insert(key.clone(), value.clone());
            changed += 1;
        }
    }
    changed
}

impl ImportPlan {
    /// Merges the plan into `profile`. Library records follow
    /// [`Library::merge`]. A table the plan holds whole (see [`Whole`])
    /// replaces what an earlier import staged: a value the source no longer
    /// sets returns to NeeView's default, as it does when NeeView loads the
    /// file, while a command or drag action the file names with null stays
    /// as it was, as it does there. A table that is not whole is left alone,
    /// but for two cases that concern scripts. Under a whole command table, the bindings of a
    /// script the source does not carry stay as they were, since its header
    /// was not read. And without one, a script's header is taken as NeeView
    /// takes it when it reads the script folder again
    /// ([`StagedCommand::follow_header`]), which keeps what the user set.
    /// Scripts and themes are files and are only ever added. Applying the
    /// same plan again changes nothing.
    pub fn apply(&self, profile: &mut StagedProfile) -> ApplyReport {
        let library = profile
            .library
            .merge(self.fingerprint.clone(), self.records.clone());
        let settings_changed = take(
            &mut profile.settings,
            &self.settings.values,
            self.whole.settings,
            |_, _| false,
        );

        let untouched = &self.keymap.untouched_commands;
        let mut bindings_changed = if self.whole.commands {
            let carried: BTreeSet<&str> = self
                .keymap
                .scripts
                .iter()
                .map(|script| script.name.as_str())
                .collect();
            let mut changed = take(
                &mut profile.keymap.commands,
                &self.keymap.commands,
                true,
                |name, command| {
                    untouched.contains_key(name)
                        || matches!(&command.origin, Origin::Script { script, .. } if !carried.contains(script.as_str()))
                },
            );
            // A null memento makes NeeView create a clone or a script's
            // command that is not there yet, and nothing else.
            for (name, fresh) in untouched {
                if fresh.origin != Origin::BuiltIn && !profile.keymap.commands.contains_key(name) {
                    profile.keymap.commands.insert(name.clone(), fresh.clone());
                    changed += 1;
                }
            }
            changed
        } else {
            self.add_commands(&mut profile.keymap.commands)
        };
        bindings_changed += take(
            &mut profile.keymap.drag_actions,
            &self.keymap.drag_actions,
            self.whole.drag_actions,
            |name, _| self.keymap.untouched_drag_actions.contains(name),
        );
        for script in &self.keymap.scripts {
            bindings_changed += usize::from(profile.keymap.scripts.insert(script.clone()));
        }
        for theme in &self.themes {
            bindings_changed += usize::from(profile.themes.insert(theme.clone()));
        }
        let mut search_histories_changed = 0;
        for (kind, terms) in &self.search_histories {
            let bucket = profile.search_histories.entry(kind.clone()).or_default();
            for term in terms {
                if !bucket.iter().any(|existing| existing == term) {
                    bucket.push(term.clone());
                    search_histories_changed += 1;
                }
            }
        }
        ApplyReport {
            library,
            settings_changed,
            bindings_changed,
            search_histories_changed,
        }
    }

    /// Takes the plan's script headers into `staged` without resetting any
    /// command. A plan whose command table is not whole holds nothing but
    /// each carried script's own command, staged from its header; that
    /// header updates the script's staged commands, clones included, and
    /// adds the command where there is none.
    fn add_commands(&self, staged: &mut BTreeMap<String, StagedCommand>) -> usize {
        let headers: BTreeMap<&str, (&String, &StagedCommand)> = self
            .keymap
            .commands
            .iter()
            .filter_map(|(name, command)| match &command.origin {
                Origin::Script { script, number: 0 } => Some((script.as_str(), (name, command))),
                _ => None,
            })
            .collect();
        let mut changed = 0;
        for existing in staged.values_mut() {
            if let Origin::Script { script, number } = &existing.origin
                && let Some((_, header)) = headers.get(script.as_str())
            {
                let clone = *number != 0;
                changed += usize::from(existing.follow_header(&header.default, clone));
            }
        }
        for (name, command) in headers.into_values() {
            if !staged.contains_key(name) {
                staged.insert(name.clone(), command.clone());
                changed += 1;
            }
        }
        changed
    }
}

struct Reader<'a> {
    profile: &'a Profile,
    files: Vec<FileSummary>,
    files_not_listed: usize,
}

impl Reader<'_> {
    /// Parses one save file and records that it was read.
    fn read(&mut self, name: &str, bytes: &[u8]) -> Result<Value, ImportError> {
        let (document, dialect) = json::parse(bytes).map_err(|source| ImportError::Json {
            file: name.to_owned(),
            source,
        })?;
        let format = document
            .get("Format")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if self.files.len() < report::LISTED_UNMAPPED {
            self.files.push(FileSummary {
                name: report::display_text(name),
                format: report::display_text(&format),
                hand_edited: dialect == Dialect::Relaxed,
            });
        } else {
            self.files_not_listed += 1;
        }
        Ok(document)
    }

    fn root(&mut self, name: &str) -> Result<Option<Value>, ImportError> {
        self.profile
            .file(name)
            .map(|bytes| self.read(name, bytes))
            .transpose()
    }
}

fn format_error(file: &str) -> impl Fn(FormatError) -> ImportError + '_ {
    move |source| ImportError::Format {
        file: file.to_owned(),
        source,
    }
}

/// Reads a profile and stages its import without writing anything.
///
/// `map` translates Windows drive and share prefixes to native paths;
/// locations it does not cover are staged unresolved and listed by root.
/// With a `probe`, mapped locations are also checked for existence.
pub fn dry_run(
    profile: &Profile,
    schema: &Schema,
    map: &PathMap,
    probe: Option<&dyn Probe>,
) -> Result<ImportPlan, ImportError> {
    let mut reader = Reader {
        profile,
        files: Vec::new(),
        files_not_listed: 0,
    };
    let mut stage = Stage::new(map);

    let mut legacy_scripts = Vec::new();
    let mut legacy_scripts_not_listed = 0;
    let scripts: BTreeMap<String, commands::ScriptHeader> = profile
        .folder("Scripts")
        .filter_map(|(name, bytes)| {
            let stem = name.strip_suffix(SCRIPT_EXTENSION)?;
            let source = commands::decode_script(bytes);
            if legacy_scripts.len() < LISTED_SCRIPTS {
                legacy_scripts.push(ScriptGuidance::new(
                    format!("Scripts/{name}"),
                    &source,
                    schema,
                ));
            } else {
                legacy_scripts_not_listed += 1;
            }
            Some((stem.to_owned(), commands::parse_script_header(&source)))
        })
        .collect();
    let headers_only = |report: &mut Report| {
        commands::read_keymap(
            &serde_json::Map::new(),
            &StagedSettings::default(),
            &scripts,
            schema,
            report,
        )
    };
    let (mut settings, keymap, whole) = match reader.root(USER_SETTING)? {
        Some(mut document) => {
            let format =
                FormatVersion::of(&document, &["NeeView"]).map_err(format_error(USER_SETTING))?;
            let root = document
                .as_object_mut()
                .ok_or(FormatError::Missing)
                .map_err(format_error(USER_SETTING))?;
            let before = stage.report.clone();
            commands::validate_command_mementos(root, schema, &mut stage.report);
            migrate::migrate(root, &format, schema, &mut stage.report);
            let settings = match root.get("Config") {
                Some(Value::Object(config)) => {
                    settings::read_config(config, schema, &mut stage.report)
                }
                None | Some(Value::Null) => StagedSettings::default(),
                Some(other) => {
                    let expected = "an object";
                    stage.report.unmapped(
                        USER_SETTING,
                        "Config",
                        other,
                        Why::WrongType { expected },
                    );
                    StagedSettings::default()
                }
            };
            let keymap =
                commands::read_keymap(root, &settings, &scripts, schema, &mut stage.report);
            if stage.report.mistyped(USER_SETTING) {
                // What was read is dropped, counts included; what the file
                // got wrong stays in the report.
                let read = std::mem::replace(&mut stage.report, before);
                stage.report.keep_unmapped_of(read);
                stage.report.note(format!(
                    "{USER_SETTING} holds a value of the wrong type, and NeeView loads nothing from a file it cannot deserialise; nothing from it is staged"
                ));
                let keymap = headers_only(&mut stage.report);
                (StagedSettings::default(), keymap, Whole::default())
            } else {
                let whole = Whole {
                    settings: true,
                    commands: true,
                    drag_actions: matches!(root.get("DragActions"), Some(Value::Object(_))),
                };
                (settings, keymap, whole)
            }
        }
        None => {
            let keymap = headers_only(&mut stage.report);
            (StagedSettings::default(), keymap, Whole::default())
        }
    };
    let mut unresolved_background_image = false;
    if let Some(image) = settings.values.get_mut(visual_settings::BACKGROUND_IMAGE)
        && let Some(raw) = image.as_str().filter(|path| !path.is_empty())
    {
        if let Some(location) = paths::Location::parse(raw)
            && let Resolution::Mapped(native) = map.resolve(&location)
        {
            *image = Value::String(native);
        } else {
            stage.report.decline(
                USER_SETTING,
                format!("Config.{}", visual_settings::BACKGROUND_IMAGE),
                DeclineCategory::UnsupportedFeature,
                "Map the NeeView image location to a native absolute path to import it",
            );
            *image = Value::Null;
            unresolved_background_image = true;
        }
    }
    for (setting, moved) in RELOCATIONS {
        if let Some(elsewhere) = settings
            .values
            .get(setting)
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
        {
            stage.report.note(format!(
                "{setting} keeps {moved} at {elsewhere}; only what is inside the profile was read"
            ));
        }
    }

    // NeeView's start-up order: history, folders, bookmarks. A later file
    // wins where two of them describe the same thing.
    let legacy_folders = match reader.root(HISTORY)? {
        Some(document) => {
            let default_setting = settings.book_setting("BookSettingDefault");
            library::read_history(&document, &default_setting, &mut stage)
                .map_err(format_error(HISTORY))?
        }
        None => None,
    };
    match (reader.root(FOLDERS)?, legacy_folders) {
        (Some(document), _) => {
            library::read_folders(&document, &mut stage).map_err(format_error(FOLDERS))?
        }
        (None, Some(folders)) => library::read_legacy_folders(&folders, &mut stage),
        (None, None) => {}
    }
    let legacy_quick_access = match reader.root(BOOKMARK)? {
        Some(document) => {
            library::read_bookmark(&document, &mut stage).map_err(format_error(BOOKMARK))?
        }
        None => None,
    };
    match (reader.root(QUICK_ACCESS)?, legacy_quick_access) {
        (Some(document), _) => {
            library::read_quick_access(&document, QUICK_ACCESS, &mut stage)
                .map_err(format_error(QUICK_ACCESS))?;
        }
        (None, Some(legacy)) => library::read_quick_access(&legacy, BOOKMARK, &mut stage)
            .map_err(format_error(BOOKMARK))?,
        (None, None) => {}
    }
    for (name, bytes) in profile.folder("Playlists") {
        let file = format!("Playlists/{name}");
        let document = reader.read(&file, bytes)?;
        library::read_playlist(name, &document, &mut stage).map_err(format_error(&file))?;
    }
    if let Some(document) = reader.root(PAGEMARK)? {
        library::read_pagemark(&document, &mut stage).map_err(format_error(PAGEMARK))?;
    }

    let themes: BTreeSet<String> = profile
        .folder("Themes")
        .map(|(name, _)| name.to_owned())
        .collect();
    let Stage {
        records,
        search_histories,
        mut report,
        ..
    } = stage;
    report.legacy_scripts = legacy_scripts;
    report.legacy_scripts_not_listed = legacy_scripts_not_listed;
    for artifact in profile.skipped_artifacts() {
        let (category, reason) = if source::is_declined_artifact(artifact) {
            (
                DeclineCategory::CacheOrBinary,
                "disposable cache database or plugin binary",
            )
        } else {
            (
                DeclineCategory::UnsupportedFeature,
                "unrecognized profile artifact",
            )
        };
        report.decline(artifact, artifact, category, reason);
    }
    let incompatible_shortcuts =
        apply::report_native_dispositions(&settings, &keymap, &themes, whole, &mut report);
    report.count("themes", themes.len());
    report.count("locations", records.locations.len());
    if let Some(probe) = probe {
        for (key, located) in &records.locations {
            if let Resolution::Mapped(native) = &located.resolution
                && paths::locate(probe, native, map.style()) == Found::Missing
            {
                report.missing_path(format!("{} -> {native}", key.0));
            }
        }
    }
    report.files = reader.files;
    report.files_not_listed = reader.files_not_listed;
    Ok(ImportPlan {
        fingerprint: profile.fingerprint(),
        whole,
        settings,
        keymap,
        records,
        search_histories,
        themes,
        report,
        unresolved_background_image,
        incompatible_shortcuts,
    })
}
