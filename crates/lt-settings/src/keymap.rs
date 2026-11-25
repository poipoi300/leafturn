//! `keymap.toml`: the user's shortcut changes, saved as `settings.toml` is.
//!
//! The document itself is [`lt_input::keymap_file`]'s. This module gives it
//! the native settings file's guarantees: a `.previous` copy of the last
//! readable file, saves staged and synced beside it under a lock, and a load
//! that falls back to the previous copy when the primary does not load.

use std::{
    fs, io,
    path::{Path, PathBuf},
    str::Utf8Error,
};

use lt_command::Preset;
use lt_input::{
    Overrides,
    keymap_file::{self, DecodeError, EncodeError},
};

use crate::native::store::{SaveFailure, WriteFailure, save_text, sibling};

/// A keymap file and its sibling recovery copy.
#[derive(Clone, Debug)]
pub struct KeymapFile {
    path: PathBuf,
    previous: PathBuf,
}

/// Overrides usable by the reader and where they came from.
#[derive(Debug)]
pub enum KeymapLoad {
    /// Neither the primary nor its recovery copy exists: no changes.
    Defaults(Overrides),
    /// The primary was read.
    Primary(Overrides),
    /// The previous copy was read.
    Recovered {
        /// The overrides from the previous copy.
        overrides: Overrides,
        /// Why the primary failed. Absent when it is missing.
        primary_error: Option<UnreadableKeymap>,
    },
}

impl KeymapLoad {
    /// The overrides the reader can use.
    #[must_use]
    pub fn overrides(&self) -> &Overrides {
        match self {
            Self::Defaults(overrides)
            | Self::Primary(overrides)
            | Self::Recovered { overrides, .. } => overrides,
        }
    }
}

/// The path and cause of a keymap document's load failure.
#[derive(Debug, thiserror::Error)]
pub enum UnreadableKeymap {
    /// The filesystem could not return the contents.
    #[error("could not read the keymap at {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// The file is not UTF-8 text.
    #[error("the keymap at {path} is not UTF-8: {source}")]
    Encoding {
        /// The file.
        path: PathBuf,
        /// UTF-8 decoding error.
        source: Utf8Error,
    },
    /// The document is not a keymap.
    #[error("could not load the keymap at {path}: {source}")]
    Decode {
        /// The file.
        path: PathBuf,
        /// Why.
        source: DecodeError,
    },
}

/// Why no keymap could be loaded.
#[derive(Debug, thiserror::Error)]
pub enum KeymapLoadError {
    /// The primary failed and there is no previous copy.
    #[error(transparent)]
    Primary(UnreadableKeymap),
    /// The primary is missing and the previous copy failed.
    #[error(transparent)]
    Previous(UnreadableKeymap),
    /// Both files exist and neither loads.
    #[error("{primary}; previous copy also failed: {previous}")]
    Both {
        /// Failure reading the primary.
        primary: Box<UnreadableKeymap>,
        /// Failure reading the previous copy.
        previous: Box<UnreadableKeymap>,
    },
}

/// Why a save did not complete.
#[derive(Debug, thiserror::Error)]
pub enum KeymapSaveError {
    /// The overrides cannot be written so that they load back.
    #[error(transparent)]
    Encode(#[from] EncodeError),
    /// An existing file must be repaired or moved aside first.
    #[error(transparent)]
    Unreadable(#[from] UnreadableKeymap),
    /// The filesystem could not stage, replace or sync a file.
    #[error("could not save the keymap at {path}: {source}")]
    Write {
        /// The path involved.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
}

impl From<SaveFailure<UnreadableKeymap>> for KeymapSaveError {
    fn from(failure: SaveFailure<UnreadableKeymap>) -> Self {
        match failure {
            SaveFailure::Unreadable(error) => Self::Unreadable(error),
            SaveFailure::Write(WriteFailure { path, source }) => Self::Write { path, source },
        }
    }
}

impl KeymapFile {
    /// Uses `path` as the primary file and appends `.previous` for recovery.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let previous = sibling(&path, ".previous");
        Self { path, previous }
    }

    /// The keymap beside a settings file: `keymap.toml` in its directory.
    #[must_use]
    pub fn beside(settings: &Path) -> Self {
        Self::new(settings.with_file_name("keymap.toml"))
    }

    /// The primary file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads the primary, recovering from the previous copy if needed.
    ///
    /// # Errors
    ///
    /// Returns the file diagnostics if no usable keymap could be loaded.
    pub fn load(&self) -> Result<KeymapLoad, KeymapLoadError> {
        let primary_error = match read(&self.path) {
            Ok(Some((_, overrides))) => return Ok(KeymapLoad::Primary(overrides)),
            Ok(None) => None,
            Err(error) => Some(error),
        };
        match (primary_error, read(&self.previous)) {
            (primary_error, Ok(Some((_, overrides)))) => Ok(KeymapLoad::Recovered {
                overrides,
                primary_error,
            }),
            (None, Ok(None)) => Ok(KeymapLoad::Defaults(Overrides::new(Preset::default()))),
            (Some(error), Ok(None)) => Err(KeymapLoadError::Primary(error)),
            (None, Err(error)) => Err(KeymapLoadError::Previous(error)),
            (Some(primary), Err(previous)) => Err(KeymapLoadError::Both {
                primary: Box::new(primary),
                previous: Box::new(previous),
            }),
        }
    }

    /// Saves the overrides sparsely and keeps the prior readable file.
    ///
    /// # Errors
    ///
    /// Returns the encoding, existing file or filesystem error. A primary
    /// that cannot be loaded is left untouched.
    pub fn save(&self, overrides: &Overrides) -> Result<(), KeymapSaveError> {
        let text = keymap_file::encode(overrides)?;
        save_text(&self.path, &self.previous, &text, |path| {
            Ok(read(path)?.map(|(bytes, _)| bytes))
        })
        .map_err(KeymapSaveError::from)
    }
}

fn read(path: &Path) -> Result<Option<(Vec<u8>, Overrides)>, UnreadableKeymap> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(UnreadableKeymap::Read {
                path: path.into(),
                source,
            });
        }
    };
    let text = std::str::from_utf8(&bytes).map_err(|source| UnreadableKeymap::Encoding {
        path: path.into(),
        source,
    })?;
    let overrides = keymap_file::decode(text).map_err(|source| UnreadableKeymap::Decode {
        path: path.into(),
        source,
    })?;
    Ok(Some((bytes, overrides)))
}

#[cfg(test)]
mod tests {
    use lt_command::CommandId;
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot};

    use super::*;

    fn edited() -> Overrides {
        let mut editor = ShortcutEditor::new(&Overrides::new(Preset::default())).unwrap();
        editor
            .bind(
                first_slot(CommandId::RotateRight),
                "Shift+Q".parse().unwrap(),
                Resolution::Refuse,
            )
            .unwrap();
        editor.overrides().clone()
    }

    #[test]
    fn a_keymap_saves_beside_settings_and_recovers_its_previous_copy() {
        let directory = tempfile::tempdir().unwrap();
        let file = KeymapFile::beside(&directory.path().join("settings.toml"));
        assert_eq!(file.path(), directory.path().join("keymap.toml"));
        assert!(matches!(file.load().unwrap(), KeymapLoad::Defaults(_)));

        file.save(&Overrides::new(Preset::default())).unwrap();
        let edited = edited();
        file.save(&edited).unwrap();
        assert!(matches!(file.load().unwrap(), KeymapLoad::Primary(_)));
        assert_eq!(file.load().unwrap().overrides(), &edited);

        // A broken primary falls back to the copy and refuses to be
        // overwritten until it is fixed.
        fs::write(file.path(), "schema_version = 9").unwrap();
        let loaded = file.load().unwrap();
        assert!(matches!(
            &loaded,
            KeymapLoad::Recovered {
                primary_error: Some(UnreadableKeymap::Decode { .. }),
                ..
            }
        ));
        assert!(loaded.overrides().is_empty());
        let error = file.save(&edited).unwrap_err();
        assert!(matches!(error, KeymapSaveError::Unreadable(_)), "{error}");
        assert_eq!(
            fs::read_to_string(file.path()).unwrap(),
            "schema_version = 9"
        );

        // With the copy gone too, nothing loads.
        fs::write(&file.previous, [0xff]).unwrap();
        let error = file.load().unwrap_err();
        assert!(matches!(error, KeymapLoadError::Both { .. }), "{error}");
        fs::remove_file(file.path()).unwrap();
        assert!(matches!(
            file.load().unwrap_err(),
            KeymapLoadError::Previous(UnreadableKeymap::Encoding { .. })
        ));
        fs::remove_file(&file.previous).unwrap();
        fs::write(file.path(), "x =").unwrap();
        let error = file.load().unwrap_err();
        assert!(matches!(error, KeymapLoadError::Primary(_)), "{error}");

        // A directory in the way is a read error, and so a failed save.
        fs::remove_file(file.path()).unwrap();
        fs::create_dir(file.path()).unwrap();
        let error = file.load().unwrap_err();
        assert!(
            matches!(
                error,
                KeymapLoadError::Primary(UnreadableKeymap::Read { .. })
            ),
            "{error}"
        );
        assert!(!error.to_string().is_empty());
        assert!(file.save(&edited).is_err());

        // A file where the directory should be cannot be written through.
        let blocked = KeymapFile::new(directory.path().join("settings.toml/keymap.toml"));
        fs::write(directory.path().join("settings.toml"), "").unwrap();
        let error = blocked.save(&edited).unwrap_err();
        assert!(matches!(error, KeymapSaveError::Write { .. }), "{error}");
    }

    #[test]
    fn overrides_that_cannot_load_back_are_not_written() {
        let directory = tempfile::tempdir().unwrap();
        let file = KeymapFile::new(directory.path().join("keymap.toml"));
        let mut overrides = Overrides::new(Preset::default());
        overrides.set(
            lt_input::Slot {
                command: CommandId::FirstPage,
                variant: 7,
            },
            Vec::new(),
        );
        let error = file.save(&overrides).unwrap_err();
        assert!(matches!(error, KeymapSaveError::Encode(_)), "{error}");
        assert!(!file.path().exists());
    }
}
