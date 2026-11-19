//! Import of NeeView 46.3 save data: `UserSetting.json`, `History.json`,
//! `Bookmark.json`, legacy `Pagemark.json`, `Foldres.json`, `QuicAccess.json`
//! and `Playlists/*.nvpls`, from a profile directory or a backup ZIP.
//!
//! [`dry_run`] reads a [`Profile`] and stages everything without writing
//! anywhere; [`ImportPlan::apply`] merges the staged plan into a
//! [`StagedProfile`]. File names, property names and version rules were read
//! from the NeeView 46.3 source (MIT, commit 686a433); each module names the
//! files it follows.

pub mod commands;
pub mod format;
pub mod json;
mod library;
mod migrate;
pub mod paths;
pub mod props;
pub mod report;
pub mod schema;
pub mod settings;
pub mod source;
pub mod time;

use std::collections::{BTreeMap, BTreeSet};

use lt_catalog::library::{Library, MergeReport, Records, Resolution, SourceFingerprint};
use serde_json::Value;

use commands::{Origin, StagedCommand, StagedKeymap};
use format::{FormatError, FormatVersion};
use json::Dialect;
use library::Stage;
use paths::{Found, PathMap, Probe};
use report::{FileSummary, Report, Why};
use schema::Schema;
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
    /// File names of the profile's custom themes.
    pub themes: BTreeSet<String>,
    /// Counts, losses, conflicts and unresolved locations.
    pub report: Report,
}

/// The tables of an [`ImportPlan`] that are the source's whole state, so that
/// anything they leave out is at NeeView's default. They follow what
/// `UserSettingTools.Restore` replaces when NeeView imports the file; a table
/// that is not whole only adds to what was staged before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Whole {
    /// Settings: the file has a `Config` object.
    pub settings: bool,
    /// Command bindings: the file was read. NeeView restores every command,
    /// with or without a `Commands` table.
    pub commands: bool,
    /// Drag actions: the file has a `DragActions` table.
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
}

impl ApplyReport {
    /// Whether applying left the staged profile exactly as it was.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.library.is_noop() && self.settings_changed == 0 && self.bindings_changed == 0
    }
}

/// Gives `target` every entry of `source` and, when `source` is the whole
/// state, drops the entries it lacks unless `outside` says the source does
/// not speak for them. Returns how many entries changed.
fn take<K: Ord + Clone, V: PartialEq + Clone>(
    target: &mut BTreeMap<K, V>,
    source: &BTreeMap<K, V>,
    whole: bool,
    outside: impl Fn(&V) -> bool,
) -> usize {
    let mut changed = 0;
    if whole {
        target.retain(|key, value| {
            let kept = source.contains_key(key) || outside(value);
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
    /// file. Any other table only adds. Two cases concern scripts. Under a
    /// whole command table, the bindings of a script the source does not
    /// carry stay as they were, since its header was not read. And a script
    /// header that arrives without bindings from `UserSetting.json` is taken
    /// as NeeView takes one when it reads the script folder again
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
            |_| false,
        );

        let mut bindings_changed = if self.whole.commands {
            let carried: BTreeSet<&str> = self
                .keymap
                .scripts
                .iter()
                .map(|script| script.name.as_str())
                .collect();
            take(
                &mut profile.keymap.commands,
                &self.keymap.commands,
                true,
                |command| matches!(&command.origin, Origin::Script { script, .. } if !carried.contains(script.as_str())),
            )
        } else {
            self.add_commands(&mut profile.keymap.commands)
        };
        bindings_changed += take(
            &mut profile.keymap.drag_actions,
            &self.keymap.drag_actions,
            self.whole.drag_actions,
            |_| false,
        );
        for script in &self.keymap.scripts {
            bindings_changed += usize::from(profile.keymap.scripts.insert(script.clone()));
        }
        for theme in &self.themes {
            bindings_changed += usize::from(profile.themes.insert(theme.clone()));
        }
        ApplyReport {
            library,
            settings_changed,
            bindings_changed,
        }
    }

    /// Adds the plan's commands to `staged` without resetting any. A script's
    /// own command that the plan knows only from its header updates the
    /// script's staged commands, clones included, instead of replacing them.
    fn add_commands(&self, staged: &mut BTreeMap<String, StagedCommand>) -> usize {
        let mut changed = 0;
        let mut headers = BTreeMap::new();
        for (name, command) in &self.keymap.commands {
            match &command.origin {
                Origin::Script { script, number: 0 } if command.binding == command.default => {
                    headers.insert(script.as_str(), (name, command));
                }
                _ if staged.get(name) != Some(command) => {
                    staged.insert(name.clone(), command.clone());
                    changed += 1;
                }
                _ => {}
            }
        }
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
        self.files.push(FileSummary {
            name: name.to_owned(),
            format,
            hand_edited: dialect == Dialect::Relaxed,
        });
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
    };
    let mut stage = Stage::new(map);

    let scripts: BTreeMap<String, commands::ScriptHeader> = profile
        .folder("Scripts")
        .filter_map(|(name, bytes)| {
            let stem = name.strip_suffix(SCRIPT_EXTENSION)?;
            Some((
                stem.to_owned(),
                commands::parse_script_header(&commands::decode_script(bytes)),
            ))
        })
        .collect();
    let (settings, keymap, whole) = match reader.root(USER_SETTING)? {
        Some(mut document) => {
            let format =
                FormatVersion::of(&document, &["NeeView"]).map_err(format_error(USER_SETTING))?;
            let root = document
                .as_object_mut()
                .ok_or(FormatError::Missing)
                .map_err(format_error(USER_SETTING))?;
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
            let mistyped = stage.report.unmapped.iter().any(|unmapped| {
                unmapped.file == USER_SETTING && matches!(unmapped.why, Why::WrongType { .. })
            });
            let table = |name| matches!(root.get(name), Some(Value::Object(_)));
            let whole = if mistyped {
                stage.report.notes.push(format!(
                    "{USER_SETTING} holds a value of the wrong type, and NeeView loads nothing from a file it cannot deserialise; what the file does set is staged, and nothing staged earlier is reset"
                ));
                Whole::default()
            } else {
                Whole {
                    settings: table("Config"),
                    commands: true,
                    drag_actions: table("DragActions"),
                }
            };
            (settings, keymap, whole)
        }
        None => {
            let keymap = commands::read_keymap(
                &serde_json::Map::new(),
                &StagedSettings::default(),
                &scripts,
                schema,
                &mut stage.report,
            );
            (StagedSettings::default(), keymap, Whole::default())
        }
    };
    for (setting, moved) in RELOCATIONS {
        if let Some(elsewhere) = settings
            .values
            .get(setting)
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
        {
            stage.report.notes.push(format!(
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
        mut report,
        ..
    } = stage;
    report.count("themes", themes.len());
    report.count("locations", records.locations.len());
    if let Some(probe) = probe {
        for (key, located) in &records.locations {
            if let Resolution::Mapped(native) = &located.resolution
                && paths::locate(probe, native, map.style()) == Found::Missing
            {
                report.missing.push(format!("{} -> {native}", key.0));
            }
        }
    }
    report.files = reader.files;
    Ok(ImportPlan {
        fingerprint: profile.fingerprint(),
        whole,
        settings,
        keymap,
        records,
        themes,
        report,
    })
}
