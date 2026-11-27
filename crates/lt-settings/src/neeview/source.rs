//! Reads the files of a NeeView profile directory or backup ZIP into memory.
//!
//! Names come from `NeeView/SaveData/SaveDataProfile.cs`; the misspellings
//! `Foldres.json` and `QuicAccess.json` are the names on disk. The backup
//! layout is the one `NeeView/SaveData/Exporter.cs` writes, where folder
//! entries are joined with a backslash (`Playlists\Default.nvpls`).
//!
//! Only these files are read. Thumbnail databases and plugin binaries are
//! never opened, and nothing in the source is written.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use lt_catalog::library::SourceFingerprint;
use sha2::{Digest, Sha256};
use zip::unstable::read::ZipIterable;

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
    /// The backup is not a readable ZIP.
    #[error("cannot read backup archive: {0}")]
    Zip(#[from] zip::result::ZipError),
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    files: BTreeMap<String, Vec<u8>>,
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
    reader.take(allowed + 1).read_to_end(&mut bytes)?;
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

impl Profile {
    /// Opens a profile directory, or a backup ZIP when `path` is a file.
    pub fn open(path: &Path) -> Result<Self, SourceError> {
        let io_error = |source| SourceError::Io {
            path: path.to_owned(),
            source,
        };
        let profile = if fs::metadata(path).map_err(io_error)?.is_dir() {
            Self::from_directory(path)?
        } else {
            Self::from_zip(fs::File::open(path).map_err(io_error)?)?
        };
        if profile.files.is_empty() {
            return Err(SourceError::Empty {
                path: path.to_owned(),
            });
        }
        Ok(profile)
    }

    /// Reads the known files of a profile directory.
    pub fn from_directory(directory: &Path) -> Result<Self, SourceError> {
        Self::from_directory_within(directory, LIMITS)
    }

    fn from_directory_within(directory: &Path, limits: Limits) -> Result<Self, SourceError> {
        let mut candidates: Vec<(String, PathBuf)> = ROOT_FILES
            .iter()
            .map(|&name| (name.to_owned(), directory.join(name)))
            .collect();
        // Every directory entry counts, including names that are skipped.
        let mut seen = 0;
        for (folder, _) in FOLDERS_READ {
            let folder_path = directory.join(folder);
            let entries = match fs::read_dir(&folder_path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => {
                    return Err(SourceError::Io {
                        path: folder_path,
                        source,
                    });
                }
            };
            for entry in entries {
                let entry = entry.map_err(|source| SourceError::Io {
                    path: folder_path.clone(),
                    source,
                })?;
                seen += 1;
                if seen > limits.entries {
                    return Err(SourceError::TooManyEntries {
                        limit: limits.entries,
                    });
                }
                if let Some(file_name) = entry.file_name().to_str() {
                    candidates.push((format!("{folder}/{file_name}"), entry.path()));
                }
            }
        }

        let mut files = BTreeMap::new();
        let mut used = 0;
        for (name, path) in candidates.into_iter().filter(|(name, _)| wanted(name)) {
            let file = match fs::File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => return Err(SourceError::Io { path, source }),
            };
            let bytes = read_limited(&name, file, limits, &mut used)
                .map_err(|source| SourceError::Io { path, source })??;
            files.insert(name, bytes);
        }
        Ok(Self { files })
    }

    /// Reads the known entries of a backup ZIP. Entry names are data: they
    /// select which bytes to read and are never used as paths.
    pub fn from_zip(reader: impl Read + Seek) -> Result<Self, SourceError> {
        Self::from_zip_within(reader, LIMITS)
    }

    /// [`Profile::from_zip`] within other limits than the defaults.
    pub fn from_zip_within(
        mut reader: impl Read + Seek,
        limits: Limits,
    ) -> Result<Self, SourceError> {
        // Checked before the archive is parsed: locating the central
        // directory allocates the ZIP64 extensible data sector whole.
        let length = reader
            .seek(SeekFrom::End(0))
            .map_err(zip::result::ZipError::Io)?;
        if length > limits.archive_bytes {
            return Err(SourceError::ArchiveTooLarge {
                limit: limits.archive_bytes,
            });
        }
        // The iterable reader takes the entry count from the end record and
        // parses one central-directory header at a time, so the cap applies
        // before anything is indexed and repeated names each count. NeeView
        // writes a backup whose offsets count from its first byte; saying so
        // keeps the reader from searching the archive for a shifted origin,
        // a search that remembers every signature it passes.
        let at_start = zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(0),
        };
        let mut archive = ZipIterable::try_new(reader, at_start)?;
        if archive.len() > limits.entries {
            return Err(SourceError::TooManyEntries {
                limit: limits.entries,
            });
        }
        let entries = archive.files()?;
        let mut files = BTreeMap::new();
        let mut used = 0;
        while let Some(entry) = entries.next() {
            let entry = entry?;
            let name = entry.name()?.replace('\\', "/");
            if !wanted(&name) {
                continue;
            }
            let body = entry.with_reader(entries.reader_mut(), zip::ZipReadOptions::default())?;
            let bytes = read_limited(&name, body, limits, &mut used)
                .map_err(zip::result::ZipError::Io)??;
            files.insert(name, bytes);
        }
        Ok(Self { files })
    }

    /// A profile from in-memory files, named as in a backup.
    #[must_use]
    pub fn from_files(files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        Self {
            files: files
                .into_iter()
                .map(|(name, bytes)| (name.replace('\\', "/"), bytes))
                .filter(|(name, _)| wanted(name))
                .collect(),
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
    use std::io::{Cursor, Write};

    fn backup(entries: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        let mut cursor = writer.finish().unwrap();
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

        let changed = Profile::from_files([("History.json".to_owned(), b"{\"h\":2}".to_vec())]);
        assert_ne!(changed.fingerprint(), from_directory.fingerprint());
    }

    #[test]
    fn open_reads_a_backup_file_and_rejects_empty_or_missing_sources() {
        let directory = tempfile::tempdir().unwrap();
        let archive = directory.path().join("backup.zip");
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
        let with_sector = |length: usize| {
            let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
            writer
                .start_file("History.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"12").unwrap();
            writer.set_raw_zip64_extensible_data_sector(vec![0; length].into_boxed_slice());
            writer.finish().unwrap()
        };
        let small = with_sector(64);
        assert!(small.get_ref().len() <= 1024);
        assert_eq!(
            Profile::from_zip_within(small, SMALL)
                .unwrap()
                .file(HISTORY),
            Some(&b"12"[..])
        );

        let padded = with_sector(1024);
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
        let within = Profile::from_directory_within(directory.path(), SMALL).unwrap();
        assert_eq!(within.folder("Scripts").count(), 2);

        fs::create_dir(directory.path().join("Themes")).unwrap();
        fs::write(directory.path().join("Themes").join("notes.txt"), b"").unwrap();
        assert!(
            matches!(
                Profile::from_directory_within(directory.path(), SMALL),
                Err(SourceError::TooManyEntries { limit: 3 })
            ),
            "skipped names count too"
        );
    }
}
