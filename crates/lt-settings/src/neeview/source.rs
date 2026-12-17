//! Reads the files of a NeeView profile directory or backup ZIP into memory.
//!
//! Names come from `NeeView/SaveData/SaveDataProfile.cs`; the misspellings
//! `Foldres.json` and `QuicAccess.json` are the names on disk. The backup
//! layout is the one `NeeView/SaveData/Exporter.cs` writes, where folder
//! entries are joined with a backslash (`Playlists\Default.nvpls`).
//!
//! Backup `.nvzip` / `.zip` archives are read through [`lt_provider_zip`] with
//! bounded archive, entry, file and total-decompression caps. Only known save
//! files are opened; thumbnail databases and plugin binaries are never read,
//! and nothing in the source is written.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use cap_fs_ext::OpenOptionsSyncExt as _;
use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use lt_catalog::library::SourceFingerprint;
use lt_provider_zip::{
    DEFAULT_INDEX_BUDGET, NameEncoding, ZipError, ZipIndex, decode_name, locate_directory,
};
use lt_source::{ByteSource, FileSource, MAX_READ_AT};
use sha2::{Digest, Sha256};

/// `Config` and the command, menu, plugin and drag-action tables.
pub const USER_SETTING: &str = "UserSetting.json";
/// Reading history.
pub const HISTORY: &str = "History.json";
/// The bookmark tree.
pub const BOOKMARK: &str = "Bookmark.json";
/// Page marks of NeeView 38 and earlier.
pub const PAGEMARK: &str = "Pagemark.json";
/// Per-folder bookshelf state.
pub const FOLDERS: &str = "Foldres.json";
/// The quick-access tree.
pub const QUICK_ACCESS: &str = "QuicAccess.json";

const ROOT_FILES: [&str; 6] = [
    USER_SETTING,
    HISTORY,
    BOOKMARK,
    PAGEMARK,
    FOLDERS,
    QUICK_ACCESS,
];
/// Folder name and the extension of the files read from it.
const FOLDERS_READ: [(&str, &str); 3] = [
    ("Playlists", ".nvpls"),
    ("Themes", ".json"),
    ("Scripts", ".nvjs"),
];
/// Additional folders scanned only by name so skipped plugin binaries can be
/// explicitly declined without ever opening them.
const SKIPPED_SCAN_FOLDERS: [&str; 2] = ["Plugins", "Susie"];
/// Extensions of disposable caches or executable plugin binaries that are
/// explicitly declined and never opened.
const DECLINED_EXTENSIONS: [&str; 8] = [
    ".db", ".db-wal", ".db-shm", ".spi", ".dll", ".exe", ".so", ".dylib",
];

/// What one profile may hold in memory. A backup is compressed, so its size
/// on disk says nothing about what its save files expand to. Parsing a save
/// file holds its JSON tree as well, which can take many times its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// A backup archive as stored. The ZIP reader keeps the ZIP64 end
    /// record's extensible data in memory, and that record lies inside the
    /// archive, so this bounds what opening one allocates.
    pub archive_bytes: u64,
    /// Largest single save file.
    pub file_bytes: u64,
    /// All save files together.
    pub total_bytes: u64,
    /// Entries of a backup, or files of a profile folder, looked at.
    pub entries: usize,
}

const LIMITS: Limits = Limits {
    archive_bytes: 256 * 1024 * 1024,
    file_bytes: 256 * 1024 * 1024,
    total_bytes: 512 * 1024 * 1024,
    entries: 100_000,
};

impl Default for Limits {
    /// The limits [`Profile::open`] applies.
    fn default() -> Self {
        LIMITS
    }
}

/// A profile that cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The file system refused.
    #[error("cannot read {path}: {source}")]
    Io {
        /// What was being read.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
    /// A recognized profile path has the wrong filesystem type.
    #[error("{path} must be a real profile directory or a regular file")]
    FileType {
        /// The rejected path.
        path: PathBuf,
    },
    /// An archive names the same known file more than once.
    #[error("backup contains multiple entries named {0}")]
    Duplicate(String),
    /// The backup is not a readable ZIP.
    #[error("cannot read backup archive: {0}")]
    Zip(#[from] ZipError),
    /// The backup archive itself exceeds the limit on what is opened.
    #[error("the backup archive is larger than {limit} bytes")]
    ArchiveTooLarge {
        /// [`Limits::archive_bytes`].
        limit: u64,
    },
    /// A save file exceeds the in-memory limit.
    #[error("{name} is larger than {limit} bytes")]
    TooLarge {
        /// Name inside the profile.
        name: String,
        /// [`Limits::file_bytes`].
        limit: u64,
    },
    /// The save files together exceed the in-memory limit.
    #[error("the save files together are larger than {limit} bytes")]
    TotalTooLarge {
        /// [`Limits::total_bytes`].
        limit: u64,
    },
    /// The backup or a profile folder holds more entries than are examined.
    #[error("more than {limit} entries")]
    TooManyEntries {
        /// [`Limits::entries`].
        limit: usize,
    },
    /// Neither a directory nor a ZIP holding any NeeView save file.
    #[error("{path} holds no NeeView save file")]
    Empty {
        /// The path given.
        path: PathBuf,
    },
}

/// The save files of one profile, keyed by `/`-separated name.
#[derive(Clone, Debug, Eq)]
pub struct Profile {
    files: BTreeMap<String, Vec<u8>>,
    /// Entries noticed by name only, so dry-run reports can decline them.
    skipped_artifacts: BTreeSet<String>,
}

impl PartialEq for Profile {
    fn eq(&self, other: &Self) -> bool {
        self.files == other.files
    }
}

/// Positional view over an in-memory buffer for [`Profile::from_zip`].
struct SliceSource<'a>(&'a [u8]);

impl ByteSource for SliceSource<'_> {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        if start >= self.0.len() {
            return Ok(0);
        }
        let available = self.0.len() - start;
        let count = buf.len().min(available).min(MAX_READ_AT);
        buf[..count].copy_from_slice(&self.0[start..start + count]);
        Ok(count)
    }
}

fn wanted(name: &str) -> bool {
    if ROOT_FILES.contains(&name) {
        return true;
    }
    name.split_once('/').is_some_and(|(folder, file)| {
        !file.contains('/')
            && FOLDERS_READ.iter().any(|&(wanted_folder, extension)| {
                folder == wanted_folder && file.len() > extension.len() && file.ends_with(extension)
            })
    })
}

pub(super) fn is_declined_artifact(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    DECLINED_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

/// Reads one save file within the per-file limit and what is left of the
/// total, and counts it against the total.
fn read_limited(
    name: &str,
    reader: impl Read,
    limits: Limits,
    used: &mut u64,
) -> io::Result<Result<Vec<u8>, SourceError>> {
    let allowed = limits.file_bytes.min(limits.total_bytes - *used);
    let mut bytes = Vec::new();
    reader
        .take(allowed.saturating_add(1))
        .read_to_end(&mut bytes)?;
    let read = bytes.len() as u64;
    if read > limits.file_bytes {
        return Ok(Err(SourceError::TooLarge {
            name: name.to_owned(),
            limit: limits.file_bytes,
        }));
    }
    if read > allowed {
        return Ok(Err(SourceError::TotalTooLarge {
            limit: limits.total_bytes,
        }));
    }
    *used += read;
    Ok(Ok(bytes))
}

fn source_io(path: &Path, source: io::Error) -> SourceError {
    SourceError::Io {
        path: path.to_owned(),
        source,
    }
}

fn regular_file(
    directory: &Dir,
    name: &Path,
    display: &Path,
) -> Result<std::fs::File, SourceError> {
    let metadata = directory
        .symlink_metadata(name)
        .map_err(|error| source_io(display, error))?;
    if !metadata.is_file() {
        return Err(SourceError::FileType {
            path: display.to_owned(),
        });
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    options.nonblock(true);
    let file = directory
        .open_with(name, &options)
        .map_err(|error| source_io(display, error))?
        .into_std();
    if !file
        .metadata()
        .map_err(|error| source_io(display, error))?
        .is_file()
    {
        return Err(SourceError::FileType {
            path: display.to_owned(),
        });
    }
    Ok(file)
}

/// Opens a standalone NeeView save file, refusing links and special files.
pub fn open_save_file(path: &Path) -> Result<std::fs::File, SourceError> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| source_io(parent, error))?;
    let name = Path::new(path.file_name().ok_or_else(|| SourceError::FileType {
        path: path.to_owned(),
    })?);
    regular_file(&directory, name, path)
}

fn count_entry(seen: &mut usize, limits: Limits) -> Result<(), SourceError> {
    if *seen == limits.entries {
        return Err(SourceError::TooManyEntries {
            limit: limits.entries,
        });
    }
    *seen += 1;
    Ok(())
}

fn read_profile_file(
    directory: &Dir,
    name: &str,
    logical: String,
    path: &Path,
    limits: Limits,
    used: &mut u64,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), SourceError> {
    let file = regular_file(directory, Path::new(name), path)?;
    let bytes =
        read_limited(&logical, file, limits, used).map_err(|source| source_io(path, source))??;
    files.insert(logical, bytes);
    Ok(())
}

impl Profile {
    /// Opens a profile directory, or a backup ZIP when `path` is a regular file.
    pub fn open(path: &Path) -> Result<Self, SourceError> {
        let metadata = std::fs::symlink_metadata(path).map_err(|error| source_io(path, error))?;
        let profile = if metadata.is_dir() {
            Self::from_directory(path)?
        } else if metadata.is_file() {
            let file = open_save_file(path)?;
            let source = FileSource::from_file(file).map_err(|error| source_io(path, error))?;
            Self::from_zip_source(&source)?
        } else {
            return Err(SourceError::FileType {
                path: path.to_owned(),
            });
        };
        if profile.files.is_empty() {
            return Err(SourceError::Empty {
                path: path.to_owned(),
            });
        }
        Ok(profile)
    }

    /// Reads the known files of a profile directory without mutating it or
    /// opening thumbnail caches or plugin binaries.
    pub fn from_directory(directory: &Path) -> Result<Self, SourceError> {
        Self::from_directory_within(directory, LIMITS)
    }

    fn from_directory_within(path: &Path, limits: Limits) -> Result<Self, SourceError> {
        let root = match path.file_name() {
            Some(name) => {
                let parent = path
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let parent = Dir::open_ambient_dir(parent, ambient_authority())
                    .map_err(|error| source_io(path, error))?;
                parent
                    .open_dir_nofollow(name)
                    .map_err(|error| source_io(path, error))?
            }
            None => Dir::open_ambient_dir(path, ambient_authority())
                .map_err(|error| source_io(path, error))?,
        };
        let mut files = BTreeMap::new();
        let mut skipped_artifacts = BTreeSet::new();
        let mut seen = 0;
        let mut used = 0;
        for entry in root.entries().map_err(|error| source_io(path, error))? {
            let entry = entry.map_err(|error| source_io(path, error))?;
            count_entry(&mut seen, limits)?;
            let name = entry.file_name();
            let display = path.join(&name);
            match name.to_str() {
                Some(name) if ROOT_FILES.contains(&name) => {
                    read_profile_file(
                        &root,
                        name,
                        name.to_owned(),
                        &display,
                        limits,
                        &mut used,
                        &mut files,
                    )?;
                }
                Some(folder)
                    if FOLDERS_READ.iter().any(|&(read, _)| read == folder)
                        || SKIPPED_SCAN_FOLDERS.contains(&folder) =>
                {
                    let dir = root
                        .open_dir_nofollow(folder)
                        .map_err(|error| source_io(&display, error))?;
                    for entry in dir.entries().map_err(|error| source_io(&display, error))? {
                        let entry = entry.map_err(|error| source_io(&display, error))?;
                        count_entry(&mut seen, limits)?;
                        let name = entry.file_name();
                        let logical = format!("{folder}/{}", name.to_string_lossy());
                        if let Some(name) = name.to_str().filter(|_| wanted(&logical)) {
                            read_profile_file(
                                &dir,
                                name,
                                logical,
                                &display.join(name),
                                limits,
                                &mut used,
                                &mut files,
                            )?;
                        } else {
                            skipped_artifacts.insert(logical);
                        }
                    }
                }
                _ => {
                    skipped_artifacts.insert(name.to_string_lossy().into_owned());
                }
            }
        }

        Ok(Self {
            files,
            skipped_artifacts,
        })
    }

    /// Reads the known entries of a backup ZIP from a positional [`ByteSource`]
    /// through [`lt_provider_zip`]. Entry names are data: they select which
    /// bytes to read and are never used as filesystem paths.
    pub fn from_zip_source<S: ByteSource + ?Sized>(source: &S) -> Result<Self, SourceError> {
        Self::from_zip_source_within(source, LIMITS)
    }

    /// Reads the known entries of a backup ZIP from a `Read + Seek` stream
    /// through [`lt_provider_zip`].
    pub fn from_zip(reader: impl Read + Seek) -> Result<Self, SourceError> {
        Self::from_zip_within(reader, LIMITS)
    }

    /// Reads known backup entries within the supplied limits.
    ///
    /// # Errors
    ///
    /// Returns source, ZIP or budget errors.
    pub fn from_zip_within(
        mut reader: impl Read + Seek,
        limits: Limits,
    ) -> Result<Self, SourceError> {
        let length = reader.seek(SeekFrom::End(0)).map_err(ZipError::Io)?;
        if length > limits.archive_bytes {
            return Err(SourceError::ArchiveTooLarge {
                limit: limits.archive_bytes,
            });
        }
        reader.seek(SeekFrom::Start(0)).map_err(ZipError::Io)?;
        let mut buffer = Vec::new();
        reader
            .take(limits.archive_bytes.saturating_add(1))
            .read_to_end(&mut buffer)
            .map_err(ZipError::Io)?;
        if buffer.len() as u64 > limits.archive_bytes {
            return Err(SourceError::ArchiveTooLarge {
                limit: limits.archive_bytes,
            });
        }
        Self::from_zip_source_within(&SliceSource(&buffer), limits)
    }

    fn from_zip_source_within<S: ByteSource + ?Sized>(
        source: &S,
        limits: Limits,
    ) -> Result<Self, SourceError> {
        let Some(length) = source.len() else {
            return Err(SourceError::Zip(ZipError::Unsupported(
                "backup archive needs a source of known length".into(),
            )));
        };
        if length > limits.archive_bytes {
            return Err(SourceError::ArchiveTooLarge {
                limit: limits.archive_bytes,
            });
        }
        let location = locate_directory(source)?;
        if location.entry_count > limits.entries as u64 {
            return Err(SourceError::TooManyEntries {
                limit: limits.entries,
            });
        }
        let index = ZipIndex::open(source, DEFAULT_INDEX_BUDGET)?;
        let mut files = BTreeMap::new();
        let mut skipped_artifacts = BTreeSet::new();
        let mut used = 0_u64;
        for view in index.iter() {
            let name = decode_name(view.entry.name, view.name_is_utf8(), NameEncoding::Utf8)
                .replace('\\', "/");
            if !wanted(&name) {
                if !name.ends_with('/') {
                    skipped_artifacts.insert(name);
                }
                continue;
            }
            // Reject declared sizes above the cap before allocating/decompressing,
            // then still enforce `read_limited` against lying headers.
            if view.entry.uncompressed_size > limits.file_bytes {
                return Err(SourceError::TooLarge {
                    name,
                    limit: limits.file_bytes,
                });
            }
            if used.saturating_add(view.entry.uncompressed_size) > limits.total_bytes {
                return Err(SourceError::TotalTooLarge {
                    limit: limits.total_bytes,
                });
            }
            let member = index.open_member(source, view.ordinal)?;
            let bytes = read_limited(&name, member, limits, &mut used)
                .map_err(ZipError::from_member_io)??;
            if files.insert(name.clone(), bytes).is_some() {
                return Err(SourceError::Duplicate(name));
            }
        }
        Ok(Self {
            files,
            skipped_artifacts,
        })
    }

    /// A profile from in-memory files, named as in a backup.
    #[must_use]
    pub fn from_files(files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        let mut kept = BTreeMap::new();
        let mut skipped_artifacts = BTreeSet::new();
        for (raw_name, bytes) in files {
            let name = raw_name.replace('\\', "/");
            if wanted(&name) {
                kept.insert(name, bytes);
            } else if !name.ends_with('/') {
                skipped_artifacts.insert(name);
            }
        }
        Self {
            files: kept,
            skipped_artifacts,
        }
    }

    /// The bytes of one root save file.
    #[must_use]
    pub fn file(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }

    /// The files of one folder, by file name, in name order.
    pub fn folder<'a>(&'a self, folder: &'a str) -> impl Iterator<Item = (&'a str, &'a [u8])> {
        self.files.iter().filter_map(move |(name, bytes)| {
            let file = name.strip_prefix(folder)?.strip_prefix('/')?;
            Some((file, bytes.as_slice()))
        })
    }

    /// Source entries skipped without reading their bytes.
    #[must_use]
    pub fn skipped_artifacts(&self) -> &BTreeSet<String> {
        &self.skipped_artifacts
    }

    /// Identifies this exact set of file contents.
    #[must_use]
    pub fn fingerprint(&self) -> SourceFingerprint {
        let mut hasher = Sha256::new();
        for (name, bytes) in &self.files {
            hasher.update((name.len() as u64).to_le_bytes());
            hasher.update(name.as_bytes());
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }
        SourceFingerprint(
            hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
    use std::{fs, io::Cursor};

    fn backup(entries: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
        let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            let mut spec = MemberSpec::stored(name.as_bytes());
            spec.utf8_flag = true;
            spec.storage = Storage::Deflated;
            builder.add(spec, bytes).unwrap();
        }
        let mut cursor = builder.finish(b"", Zip64::Auto).unwrap();
        cursor.set_position(0);
        cursor
    }

    #[test]
    fn backup_entries_with_backslashes_are_read_and_strangers_ignored() {
        let profile = Profile::from_zip(backup(&[
            ("UserSetting.json", b"{}"),
            ("Playlists\\Default.nvpls", b"p"),
            ("Scripts/OnBookLoaded.nvjs", b"s"),
            ("Themes\\Dark.json", b"t"),
            ("Cache.db", b"thumbnails"),
            ("Scripts\\evil.dll", b"binary"),
            ("Plugins\\ifjpeg.spi", b"susie"),
            ("Playlists\\nested\\x.nvpls", b"deep"),
            ("Playlists\\.nvpls", b"nameless"),
        ]))
        .unwrap();
        assert_eq!(profile.file(USER_SETTING), Some(&b"{}"[..]));
        assert_eq!(profile.file("Cache.db"), None);
        assert_eq!(
            profile.folder("Playlists").collect::<Vec<_>>(),
            [("Default.nvpls", &b"p"[..])]
        );
        assert_eq!(
            profile.folder("Scripts").collect::<Vec<_>>(),
            [("OnBookLoaded.nvjs", &b"s"[..])]
        );
        assert_eq!(profile.folder("Themes").count(), 1);
        assert_eq!(
            profile
                .skipped_artifacts()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "Cache.db",
                "Playlists/.nvpls",
                "Playlists/nested/x.nvpls",
                "Plugins/ifjpeg.spi",
                "Scripts/evil.dll"
            ]
        );
    }

    #[test]
    fn a_directory_and_its_backup_have_the_same_fingerprint() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(HISTORY), b"{\"h\":1}").unwrap();
        fs::write(directory.path().join("Cache.db"), b"thumbnails").unwrap();
        fs::create_dir(directory.path().join("Playlists")).unwrap();
        fs::write(
            directory.path().join("Playlists").join("Default.nvpls"),
            b"p",
        )
        .unwrap();
        fs::write(directory.path().join("Playlists").join("notes.txt"), b"n").unwrap();

        let from_directory = Profile::open(directory.path()).unwrap();
        let from_backup = Profile::from_zip(backup(&[
            ("History.json", b"{\"h\":1}"),
            ("Playlists\\Default.nvpls", b"p"),
        ]))
        .unwrap();
        assert_eq!(from_directory, from_backup);
        assert_eq!(from_directory.fingerprint(), from_backup.fingerprint());
        assert_eq!(from_directory.fingerprint().0.len(), 64);
        assert!(from_directory.skipped_artifacts().contains("Cache.db"));

        let changed = Profile::from_files([("History.json".to_owned(), b"{\"h\":2}".to_vec())]);
        assert_ne!(changed.fingerprint(), from_directory.fingerprint());
    }

    #[test]
    fn open_reads_a_backup_file_and_rejects_empty_or_missing_sources() {
        let directory = tempfile::tempdir().unwrap();
        let archive = directory.path().join("backup.nvzip");
        fs::write(&archive, backup(&[("Bookmark.json", b"{}")]).into_inner()).unwrap();
        assert!(Profile::open(&archive).unwrap().file(BOOKMARK).is_some());

        let empty = directory.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(matches!(
            Profile::open(&empty),
            Err(SourceError::Empty { .. })
        ));
        assert!(matches!(
            Profile::open(&directory.path().join("absent")),
            Err(SourceError::Io { .. })
        ));

        let not_zip = directory.path().join("plain.txt");
        fs::write(&not_zip, b"hello").unwrap();
        assert!(matches!(Profile::open(&not_zip), Err(SourceError::Zip(_))));
    }

    const SMALL: Limits = Limits {
        archive_bytes: 1024,
        file_bytes: 4,
        total_bytes: 6,
        entries: 3,
    };

    #[test]
    fn a_file_over_its_limit_is_refused() {
        let mut used = 0;
        let large = read_limited("History.json", &b"12345"[..], SMALL, &mut used).unwrap();
        assert!(
            matches!(large, Err(SourceError::TooLarge { name, limit: 4 }) if name == "History.json")
        );
        let fits = read_limited("History.json", &b"1234"[..], SMALL, &mut used).unwrap();
        assert_eq!((fits.unwrap(), used), (b"1234".to_vec(), 4));

        let big_entry = backup(&[("History.json", b"12345")]);
        assert!(matches!(
            Profile::from_zip_within(big_entry, SMALL),
            Err(SourceError::TooLarge { name, limit: 4 }) if name == "History.json"
        ));
    }

    #[test]
    fn a_backup_that_expands_past_the_total_or_the_entry_count_is_refused() {
        let within = backup(&[("History.json", b"1234"), ("Bookmark.json", b"12")]);
        assert_eq!(
            Profile::from_zip_within(within, SMALL).unwrap().files.len(),
            2
        );

        let bomb = backup(&[("History.json", b"1234"), ("Bookmark.json", b"123")]);
        assert!(matches!(
            Profile::from_zip_within(bomb, SMALL),
            Err(SourceError::TotalTooLarge { limit: 6 })
        ));
        let crowded = backup(&[("a", b""), ("b", b""), ("c", b""), ("d", b"")]);
        assert!(matches!(
            Profile::from_zip_within(crowded, SMALL),
            Err(SourceError::TooManyEntries { limit: 3 })
        ));
        // Three entries are allowed; the limit is on entries, not on distinct names.
        let exact = backup(&[("a", b""), ("History.json", b"12"), ("c", b"")]);
        assert_eq!(
            Profile::from_zip_within(exact, SMALL).unwrap().files.len(),
            1
        );
        assert_eq!(
            SourceError::TotalTooLarge {
                limit: Limits::default().total_bytes
            }
            .to_string(),
            "the save files together are larger than 536870912 bytes"
        );
    }

    #[test]
    fn an_archive_over_its_size_limit_is_refused_before_it_is_parsed() {
        let with_comment = |length: usize| {
            let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
            builder
                .add(MemberSpec::stored(b"History.json"), b"12")
                .unwrap();
            let mut cursor = builder.finish(&vec![b'x'; length], Zip64::Auto).unwrap();
            cursor.set_position(0);
            cursor
        };
        let small = with_comment(64);
        assert!(small.get_ref().len() <= 1024);
        assert_eq!(
            Profile::from_zip_within(small, SMALL)
                .unwrap()
                .file(HISTORY),
            Some(&b"12"[..])
        );

        let padded = with_comment(1024);
        assert!(matches!(
            Profile::from_zip_within(padded, SMALL),
            Err(SourceError::ArchiveTooLarge { limit: 1024 })
        ));
        // The limit is on the bytes given, whatever they are.
        assert!(matches!(
            Profile::from_zip_within(Cursor::new(vec![0; 1025]), SMALL),
            Err(SourceError::ArchiveTooLarge { limit: 1024 })
        ));
        assert!(matches!(
            Profile::from_zip_within(Cursor::new(vec![0; 1024]), SMALL),
            Err(SourceError::Zip(_))
        ));
        assert_eq!(
            SourceError::ArchiveTooLarge { limit: 1024 }.to_string(),
            "the backup archive is larger than 1024 bytes"
        );
    }

    #[test]
    fn a_backup_whose_offsets_do_not_count_from_the_first_byte_is_refused() {
        // Looking for where a shifted archive starts would mean scanning it.
        let archive = backup(&[("History.json", b"12")]).into_inner();
        let mut shifted = vec![0; 64];
        shifted.extend(&archive);
        assert!(matches!(
            Profile::from_zip(Cursor::new(shifted)),
            Err(SourceError::Zip(_))
        ));
        assert_eq!(
            Profile::from_zip(Cursor::new(archive))
                .unwrap()
                .file(HISTORY),
            Some(&b"12"[..])
        );
    }

    #[test]
    fn ignored_root_entries_count_toward_the_profile_limit() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(HISTORY), b"{}").unwrap();
        fs::write(directory.path().join("notes.txt"), b"").unwrap();
        assert!(matches!(
            Profile::from_directory_within(
                directory.path(),
                Limits {
                    entries: 1,
                    ..LIMITS
                }
            ),
            Err(SourceError::TooManyEntries { limit: 1 })
        ));
    }

    #[test]
    fn a_profile_directory_is_held_to_the_same_limits() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(HISTORY), b"1234").unwrap();
        fs::write(directory.path().join(BOOKMARK), b"123").unwrap();
        assert!(matches!(
            Profile::from_directory_within(directory.path(), SMALL),
            Err(SourceError::TotalTooLarge { limit: 6 })
        ));

        fs::write(directory.path().join(BOOKMARK), b"12").unwrap();
        fs::create_dir(directory.path().join("Scripts")).unwrap();
        for name in ["a.nvjs", "b.txt", "c.nvjs"] {
            fs::write(directory.path().join("Scripts").join(name), b"").unwrap();
        }
        let limits = Limits {
            entries: 6,
            ..SMALL
        };
        let within = Profile::from_directory_within(directory.path(), limits).unwrap();
        assert_eq!(within.folder("Scripts").count(), 2);

        fs::create_dir(directory.path().join("Themes")).unwrap();
        fs::write(directory.path().join("Themes").join("notes.txt"), b"").unwrap();
        assert!(
            matches!(
                Profile::from_directory_within(directory.path(), limits),
                Err(SourceError::TooManyEntries { limit: 6 })
            ),
            "skipped names count too"
        );
    }
}
