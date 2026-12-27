//! The versioned TOML dump and load of layouts, and the `layouts/` directory.
//!
//! A layout is validated before it is written and after it is read, so the
//! file on disk and the model in memory can never disagree about the
//! invariants. A file that fails is not repaired. [`LayoutStore`] keeps it
//! beside the others as `<name>.bak` and falls back to the workspace's
//! preset, so an unreadable layout never stops a window from opening and the
//! broken file stays for inspection. A save never replaces a file it cannot
//! read without keeping that file as `.bak` first.
//!
//! The directory holds one file per workspace and window state,
//! `<preset>.<state>.toml` (for example `reader.fullscreen.toml`), and
//! `workspace.toml`, which names the workspace in use. See
//! `docs/rfcs/0164-layout-files.md`.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bars::BarItem;
use crate::monitors::WindowState;
use crate::panel::PanelKind;
use crate::window::{Layout, LayoutError, WindowContent, WindowLayout};
use crate::workspace::{Preset, StateLayout};

/// The layout file version this build reads and writes.
pub const SCHEMA: u32 = 1;

/// What a file that could not be loaded is renamed with, appended.
pub const BACKUP_SUFFIX: &str = ".bak";

/// The file that names the workspace in use.
pub const ACTIVE_FILE: &str = "workspace.toml";

#[derive(Serialize)]
struct FileRef<'a> {
    schema: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_hide: Option<bool>,
    windows: &'a [WindowLayout],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: u32,
    #[serde(default)]
    auto_hide: bool,
    windows: Vec<WindowLayout>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveFile {
    schema: u32,
    workspace: Preset,
}

/// Why a layout could not be written.
#[derive(Debug, thiserror::Error)]
pub enum DumpError {
    /// The layout breaks an invariant, so writing it would corrupt the file.
    #[error("refusing to write an invalid layout: {0}")]
    Invalid(#[from] LayoutError),
    /// TOML serialisation failed.
    #[error("cannot serialise the layout: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Why a layout could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The bytes are not UTF-8 text.
    #[error("the layout is not UTF-8 text: {0}")]
    Encoding(#[from] std::str::Utf8Error),
    /// The text is not valid TOML of the expected shape.
    #[error("cannot parse the layout: {0}")]
    Parse(#[from] toml::de::Error),
    /// The file was written by a different schema version.
    #[error("layout schema {found} is not supported; this build reads schema {SCHEMA}")]
    UnsupportedSchema {
        /// The version in the file.
        found: u32,
    },
    /// The file parsed but describes an impossible layout.
    #[error("the layout is invalid: {0}")]
    Invalid(#[from] LayoutError),
    /// The layout is possible but cannot be a workspace: it names a panel
    /// this build does not know, or has nowhere to show the page view.
    #[error("the layout is not a usable workspace: {0}")]
    Workspace(String),
}

/// What [`load_or_preset`] decided.
#[derive(Debug)]
pub enum Loaded {
    /// The file was usable.
    Restored(Layout),
    /// The file was not usable; `preset` replaces it.
    Fallback {
        /// Why the file was rejected.
        reason: LoadError,
        /// The layout to use instead.
        preset: Layout,
    },
}

/// Serialise `layout` as TOML.
pub fn dump(layout: &Layout) -> Result<String, DumpError> {
    write(layout, None)
}

/// Serialise one window state's layout as TOML, with its auto-hide flag.
pub fn dump_state(state: &StateLayout) -> Result<String, DumpError> {
    write(&state.layout, Some(state.auto_hide))
}

/// Serialise the workspace in use as TOML.
pub fn dump_active(preset: Preset) -> Result<String, DumpError> {
    Ok(toml::to_string(&ActiveFile {
        schema: SCHEMA,
        workspace: preset,
    })?)
}

fn write(layout: &Layout, auto_hide: Option<bool>) -> Result<String, DumpError> {
    layout.validate()?;
    Ok(toml::to_string(&FileRef {
        schema: SCHEMA,
        auto_hide,
        windows: &layout.windows,
    })?)
}

/// Parse and validate a layout file.
pub fn load(text: &str) -> Result<Layout, LoadError> {
    load_state(text).map(|state| state.layout)
}

/// Parse and validate one window state's layout file. A file without
/// `auto_hide` reads as not in auto-hide mode.
pub fn load_state(text: &str) -> Result<StateLayout, LoadError> {
    let file: File = toml::from_str(text)?;
    if file.schema != SCHEMA {
        return Err(LoadError::UnsupportedSchema { found: file.schema });
    }
    let layout = Layout {
        windows: file.windows,
    };
    layout.validate()?;
    Ok(StateLayout {
        auto_hide: file.auto_hide,
        layout,
    })
}

/// Parse a workspace's layout file: [`load_state`], and every panel, docked,
/// floating or launched from a bar, is one this build knows, and the page
/// view has a place, in a reader window or a floating one.
/// [`Layout::validate`] already asks for a reader window.
pub fn load_workspace(text: &str) -> Result<StateLayout, LoadError> {
    let state = load_state(text)?;
    let layout = &state.layout;
    let launched = layout
        .windows
        .iter()
        .filter_map(|window| match &window.content {
            WindowContent::Reader(reader) => Some(reader),
            WindowContent::Panel(_) => None,
        })
        .flat_map(|reader| reader.bars.items())
        .filter_map(|item| match item {
            BarItem::Panel(panel) => Some(panel),
            BarItem::Workspaces => None,
        });
    if let Some(panel) = layout
        .panels()
        .into_iter()
        .chain(launched)
        .find(|panel| PanelKind::of(panel).is_none())
    {
        return Err(LoadError::Workspace(format!(
            "panel `{}` is not one this build knows",
            panel.as_str()
        )));
    }
    if layout.locate(&PanelKind::Viewer.id()).is_none() {
        return Err(LoadError::Workspace("the page view has no place".into()));
    }
    Ok(state)
}

/// Read `text`, or fall back to the preset and say why.
pub fn load_or_preset(text: &str, preset: impl FnOnce() -> Layout) -> Loaded {
    match load(text) {
        Ok(layout) => Loaded::Restored(layout),
        Err(reason) => Loaded::Fallback {
            reason,
            preset: preset(),
        },
    }
}

/// Why the layout directory could not be written.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The layout could not be serialised.
    #[error(transparent)]
    Dump(#[from] DumpError),
    /// A file could not be written, replaced or removed.
    #[error("cannot write {path}: {source}")]
    Write {
        /// The file involved.
        path: PathBuf,
        /// What the filesystem said.
        source: io::Error,
    },
    /// An unreadable file is in the way and could not be kept as `.bak`, so
    /// it was left as it is and nothing was written over it.
    #[error("cannot keep the unreadable {path} as a backup: {source}")]
    Backup {
        /// The unreadable file.
        path: PathBuf,
        /// What the filesystem said.
        source: io::Error,
    },
}

/// Where a value read from the layout directory came from.
#[derive(Debug)]
pub enum Origin {
    /// The saved file.
    Saved,
    /// Nothing was saved, so the preset was used.
    Preset,
    /// The file could not be read, so the preset was used and the file was
    /// left where it is.
    Unreadable {
        /// What the filesystem said.
        error: io::Error,
    },
    /// The file could not be loaded: it now lies at `backup`, and the preset
    /// was used.
    Recovered {
        /// Why the file was rejected.
        reason: LoadError,
        /// Where the rejected file was kept.
        backup: PathBuf,
    },
    /// The file could not be loaded nor moved aside: it was left where it is,
    /// and the preset was used.
    Unrecovered {
        /// Why the file was rejected.
        reason: LoadError,
        /// Why it could not be moved.
        error: io::Error,
    },
}

impl Origin {
    /// Whether the saved file was used.
    pub fn is_saved(&self) -> bool {
        matches!(self, Self::Saved)
    }
}

/// A value read from the layout directory and where it came from.
#[derive(Debug)]
pub struct Restored<T> {
    /// What to use.
    pub value: T,
    /// Where it came from.
    pub origin: Origin,
}

/// The `layouts/` directory of a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutStore {
    dir: PathBuf,
}

impl LayoutStore {
    /// The store in `dir`, which is created when the first file is saved.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The name of the file for one workspace and window state.
    pub fn file_name(preset: Preset, state: WindowState) -> String {
        format!("{}.{}.toml", preset.id(), state.as_str())
    }

    /// The path of the file for one workspace and window state.
    pub fn path(&self, preset: Preset, state: WindowState) -> PathBuf {
        self.dir.join(Self::file_name(preset, state))
    }

    /// Where a file that could not be loaded is kept.
    pub fn backup_path(path: &Path) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(BACKUP_SUFFIX);
        path.with_file_name(name)
    }

    /// The saved layout of `preset` in `state`, or `fallback` when there is
    /// none or it cannot be loaded. A file that cannot be loaded is kept as
    /// `.bak`.
    pub fn load(
        &self,
        preset: Preset,
        state: WindowState,
        fallback: impl FnOnce() -> StateLayout,
    ) -> Restored<StateLayout> {
        read(&self.path(preset, state), load_workspace, fallback)
    }

    /// Save the layout of `preset` in `state`, replacing the file atomically.
    pub fn save(
        &self,
        preset: Preset,
        state: WindowState,
        layout: &StateLayout,
    ) -> Result<(), StoreError> {
        let text = dump_state(layout)?;
        self.replace(&self.path(preset, state), &text, |text| {
            load_workspace(text).map(drop)
        })
    }

    /// Forget every saved layout of `preset`, so it starts again from the
    /// preset. Backups stay.
    pub fn reset(&self, preset: Preset) -> Result<(), StoreError> {
        for state in WindowState::ALL {
            let path = self.path(preset, state);
            match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(StoreError::Write {
                        path,
                        source: error,
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The workspace in use, or *Reader* when none was saved or the file
    /// cannot be loaded.
    pub fn active(&self) -> Restored<Preset> {
        read(&self.dir.join(ACTIVE_FILE), load_active, || Preset::Reader)
    }

    /// Remember the workspace in use.
    pub fn set_active(&self, preset: Preset) -> Result<(), StoreError> {
        let text = dump_active(preset)?;
        self.replace(&self.dir.join(ACTIVE_FILE), &text, |text| {
            load_active(text).map(drop)
        })
    }

    /// Write `text` to `path` atomically, after keeping an existing file
    /// that `check` rejects (or that cannot be read) as `.bak`.
    fn replace(
        &self,
        path: &Path,
        text: &str,
        check: impl Fn(&str) -> Result<(), LoadError>,
    ) -> Result<(), StoreError> {
        let write_error = |source| StoreError::Write {
            path: path.to_owned(),
            source,
        };
        let usable = match fs::read(path) {
            Ok(bytes) => std::str::from_utf8(&bytes)
                .map_err(LoadError::from)
                .and_then(&check)
                .is_ok(),
            // Nothing is there to keep.
            Err(_) if fs::symlink_metadata(path).is_err() => true,
            Err(_) => false,
        };
        if !usable {
            fs::rename(path, Self::backup_path(path)).map_err(|source| StoreError::Backup {
                path: path.to_owned(),
                source,
            })?;
        }
        fs::create_dir_all(&self.dir).map_err(write_error)?;
        let mut staged = tempfile::NamedTempFile::new_in(&self.dir).map_err(write_error)?;
        staged.write_all(text.as_bytes()).map_err(write_error)?;
        staged.as_file().sync_all().map_err(write_error)?;
        staged
            .persist(path)
            .map_err(|error| write_error(error.error))?;
        Ok(())
    }
}

fn load_active(text: &str) -> Result<Preset, LoadError> {
    let file: ActiveFile = toml::from_str(text)?;
    if file.schema != SCHEMA {
        return Err(LoadError::UnsupportedSchema { found: file.schema });
    }
    Ok(file.workspace)
}

/// Read and parse `path`, keeping a file `parse` rejects as `.bak` and
/// falling back when it is missing, unreadable or rejected.
fn read<T>(
    path: &Path,
    parse: impl FnOnce(&str) -> Result<T, LoadError>,
    fallback: impl FnOnce() -> T,
) -> Restored<T> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            // Windows also reports NotFound when the parent is a regular file.
            let missing = error.kind() == io::ErrorKind::NotFound
                && !path.parent().is_some_and(Path::is_file);
            let origin = if missing {
                Origin::Preset
            } else {
                Origin::Unreadable { error }
            };
            return Restored {
                value: fallback(),
                origin,
            };
        }
    };
    let reason = match std::str::from_utf8(&bytes)
        .map_err(LoadError::from)
        .and_then(parse)
    {
        Ok(value) => {
            return Restored {
                value,
                origin: Origin::Saved,
            };
        }
        Err(reason) => reason,
    };
    let backup = LayoutStore::backup_path(path);
    let origin = match fs::rename(path, &backup) {
        Ok(()) => Origin::Recovered { reason, backup },
        Err(error) => Origin::Unrecovered { reason, error },
    };
    Restored {
        value: fallback(),
        origin,
    }
}

#[cfg(test)]
mod tests;
