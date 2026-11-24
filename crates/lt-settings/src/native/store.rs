use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    str::Utf8Error,
};

use tempfile::NamedTempFile;

use super::{NativeSettings, schema};
use schema::{DecodeError, EncodeError};

/// A native settings file and its sibling recovery copy.
#[derive(Clone, Debug)]
pub struct SettingsFile {
    path: PathBuf,
    previous: PathBuf,
}

/// Settings usable by the reader and where they came from.
#[derive(Debug)]
pub enum LoadOutcome {
    /// Neither the primary nor its recovery copy exists.
    Defaults(NativeSettings),
    /// The primary was read successfully.
    Primary(NativeSettings),
    /// The previous-good copy was read successfully.
    Recovered {
        /// Settings from the previous copy.
        settings: NativeSettings,
        /// Why the primary failed. Absent when the primary file is missing.
        primary_error: Option<UnreadableSettings>,
    },
}

impl LoadOutcome {
    /// The settings the reader can use.
    #[must_use]
    pub fn settings(&self) -> &NativeSettings {
        match self {
            Self::Defaults(settings)
            | Self::Primary(settings)
            | Self::Recovered { settings, .. } => settings,
        }
    }
}

/// Why the primary and recovery paths could not provide settings.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The primary failed and there is no previous copy.
    #[error(transparent)]
    Primary(UnreadableSettings),
    /// The primary is missing and the previous copy failed.
    #[error(transparent)]
    Previous(UnreadableSettings),
    /// Both files exist but could not be loaded.
    #[error("{primary}; previous copy also failed: {previous}")]
    Both {
        /// Failure reading the primary.
        primary: Box<UnreadableSettings>,
        /// Failure reading the previous copy.
        previous: Box<UnreadableSettings>,
    },
}

/// The path and cause of a settings document's load failure.
#[derive(Debug, thiserror::Error)]
pub enum UnreadableSettings {
    /// The filesystem could not return the contents.
    #[error("could not read settings at {path}: {source}")]
    Read {
        /// File that could not be read.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// The file is not UTF-8 text.
    #[error("settings at {path} are not UTF-8: {source}")]
    Encoding {
        /// File with invalid encoding.
        path: PathBuf,
        /// UTF-8 decoding error.
        source: Utf8Error,
    },
    /// The document does not satisfy the native schema.
    #[error("could not load settings at {path}: {source}")]
    Decode {
        /// Rejected settings file.
        path: PathBuf,
        /// Parse or validation failure.
        source: DecodeError,
    },
}

/// A save could not complete.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// The new settings cannot be loaded back.
    #[error(transparent)]
    Encode(#[from] EncodeError),
    /// An existing file must be repaired or moved aside before writing.
    #[error(transparent)]
    Unreadable(#[from] UnreadableSettings),
    /// The filesystem could not stage, replace or sync a file.
    #[error("could not save settings at {path}: {source}")]
    Write {
        /// The path involved in the failed operation.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
}

impl SettingsFile {
    /// Uses `path` as the primary file and appends `.previous` for recovery.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let previous = sibling(&path, ".previous");
        Self { path, previous }
    }

    /// Loads primary settings, recovering from the previous copy if needed.
    ///
    /// # Errors
    ///
    /// Returns the file diagnostics if no usable settings could be loaded.
    pub fn load(&self) -> Result<LoadOutcome, LoadError> {
        let primary_error = match read(&self.path) {
            Ok(Some((_, settings))) => return Ok(LoadOutcome::Primary(settings)),
            Ok(None) => None,
            Err(error) => Some(error),
        };
        match (primary_error, read(&self.previous)) {
            (primary_error, Ok(Some((_, settings)))) => Ok(LoadOutcome::Recovered {
                settings,
                primary_error,
            }),
            (None, Ok(None)) => Ok(LoadOutcome::Defaults(NativeSettings::default())),
            (Some(error), Ok(None)) => Err(LoadError::Primary(error)),
            (None, Err(error)) => Err(LoadError::Previous(error)),
            (Some(primary), Err(previous)) => Err(LoadError::Both {
                primary: Box::new(primary),
                previous: Box::new(previous),
            }),
        }
    }

    /// Saves a versioned sparse document and keeps the prior readable file.
    ///
    /// # Errors
    ///
    /// Returns the encoding, existing file validation or filesystem error.
    /// A primary that cannot be loaded is left untouched, including after
    /// recovery from the previous copy.
    pub fn save(&self, settings: &NativeSettings) -> Result<(), SaveError> {
        let text = schema::encode(settings)?;
        save_text(&self.path, &self.previous, &text, |path| {
            Ok(read(path)?.map(|(bytes, _)| bytes))
        })
        .map_err(SaveError::from)
    }

    #[cfg(test)]
    fn stage_save(&self, dir: &Path, text: &str) -> Result<NamedTempFile, SaveError> {
        stage_save(&self.path, &self.previous, dir, text, |path| {
            Ok(read(path)?.map(|(bytes, _)| bytes))
        })
        .map_err(SaveError::from)
    }
}

/// A filesystem step of a save that failed.
#[derive(Debug)]
pub(crate) struct WriteFailure {
    pub path: PathBuf,
    pub source: io::Error,
}

/// Why [`save_text`] did not save.
#[derive(Debug)]
pub(crate) enum SaveFailure<E> {
    /// The existing primary, or its previous copy, cannot be read back.
    Unreadable(E),
    /// The filesystem refused a step.
    Write(WriteFailure),
}

impl From<SaveFailure<UnreadableSettings>> for SaveError {
    fn from(failure: SaveFailure<UnreadableSettings>) -> Self {
        match failure {
            SaveFailure::Unreadable(error) => Self::Unreadable(error),
            SaveFailure::Write(WriteFailure { path, source }) => Self::Write { path, source },
        }
    }
}

/// Saves `text` as `path` under an exclusive lock beside it, moving the
/// readable primary to `previous` first. `read_back` returns a file's bytes
/// if it exists and loads; a primary that does not load, or a missing one
/// whose previous copy does not, is left for the user to correct.
pub(crate) fn save_text<E>(
    path: &Path,
    previous: &Path,
    text: &str,
    read_back: impl Fn(&Path) -> Result<Option<Vec<u8>>, E>,
) -> Result<(), SaveFailure<E>> {
    let dir = parent(path);
    fs::create_dir_all(dir).map_err(|error| write_failure(dir, error))?;
    let lock_path = sibling(path, ".lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|error| write_failure(&lock_path, error))?;
    lock.lock()
        .map_err(|error| write_failure(&lock_path, error))?;
    let next = stage_save(path, previous, dir, text, read_back)?;
    replace(next, path).map_err(SaveFailure::Write)
}

fn stage_save<E>(
    path: &Path,
    previous: &Path,
    dir: &Path,
    text: &str,
    read_back: impl Fn(&Path) -> Result<Option<Vec<u8>>, E>,
) -> Result<NamedTempFile, SaveFailure<E>> {
    let primary = read_back(path).map_err(SaveFailure::Unreadable)?;
    if primary.is_none() {
        // Refuse to write over an unreadable profile even when only its
        // previous copy remains.
        read_back(previous).map_err(SaveFailure::Unreadable)?;
    }
    let next = stage(dir, text.as_bytes()).map_err(|error| write_failure(path, error))?;
    if let Some(bytes) = primary {
        let staged = stage(dir, &bytes).map_err(|error| write_failure(previous, error))?;
        replace(staged, previous).map_err(SaveFailure::Write)?;
    }
    Ok(next)
}

fn write_failure<E>(path: &Path, source: io::Error) -> SaveFailure<E> {
    SaveFailure::Write(WriteFailure {
        path: path.into(),
        source,
    })
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(crate) fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

fn read(path: &Path) -> Result<Option<(Vec<u8>, NativeSettings)>, UnreadableSettings> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(UnreadableSettings::Read {
                path: path.into(),
                source,
            });
        }
    };
    let text = std::str::from_utf8(&bytes).map_err(|source| UnreadableSettings::Encoding {
        path: path.into(),
        source,
    })?;
    let settings = schema::decode(text).map_err(|source| UnreadableSettings::Decode {
        path: path.into(),
        source,
    })?;
    Ok(Some((bytes, settings)))
}

fn stage(dir: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn replace(file: NamedTempFile, destination: &Path) -> Result<(), WriteFailure> {
    let failure = |path: &Path, source| WriteFailure {
        path: path.into(),
        source,
    };
    file.persist(destination)
        .map_err(|error| failure(destination, error.error))?;
    // The previous file's directory entry must be durable before the
    // primary is replaced. Windows does not expose directory sync via File.
    #[cfg(unix)]
    fs::File::open(parent(destination))
        .and_then(|directory| directory.sync_all())
        .map_err(|error| failure(parent(destination), error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_replacement_leaves_a_complete_primary_and_previous_copy() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.toml");
        let file = SettingsFile::new(&path);
        let mut settings = NativeSettings::default();
        file.save(&settings).unwrap();
        settings.current_book.effect_profile_id = 5;
        file.save(&settings).unwrap();
        let primary = fs::read(&path).unwrap();

        settings.current_book.effect_profile_id = 10;
        let text = schema::encode(&settings).unwrap();
        // A killed writer leaves the synced temporary file after rotating
        // the previous copy and before replacing the primary.
        let (staged, staged_path) = file
            .stage_save(directory.path(), &text)
            .unwrap()
            .keep()
            .unwrap();
        drop(staged);

        assert_eq!(fs::read_to_string(staged_path).unwrap(), text);
        assert_eq!(fs::read(&path).unwrap(), primary);
        assert_eq!(fs::read(&file.previous).unwrap(), primary);
        assert_eq!(
            file.load()
                .unwrap()
                .settings()
                .current_book
                .effect_profile_id,
            5
        );
    }
}
