//! Single-file profile backups.
//!
//! A backup is one ZIP archive: a consistent snapshot of the library,
//! which holds the history, bookmarks, playlists and every other library
//! record, the settings files, and `manifest.json`, which names the format,
//! the schema version of each component and the size and SHA-256 of every
//! other member.
//!
//! Restoring checks the whole archive before it changes anything: the
//! manifest, the member names, which must be ones a backup writes, the
//! schema versions, every size and digest, and the library snapshot itself.
//! It then swaps each file into place, keeping the file it replaced beside
//! it as `<name>.pre-restore`, and puts everything back if a swap fails,
//! naming any file it could not.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use rusqlite::{Connection, ErrorCode, OpenFlags, backup::Backup};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    library::Timestamp,
    store::{APPLICATION_ID, SCHEMA_VERSION, has_schema},
};

/// The `format` a manifest names.
pub const FORMAT: &str = "Leafturn.ProfileBackup";
/// The manifest version this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;
/// The schema name of the library snapshot.
pub const LIBRARY_SCHEMA: &str = "library";

const MANIFEST: &str = "manifest.json";
const LIBRARY: &str = "library.sqlite";
const SETTINGS: &str = "settings/";
/// The largest manifest a restore reads.
const MAX_MANIFEST: u64 = 1 << 20;
/// The largest settings file a restore writes.
const MAX_SETTINGS: u64 = 16 << 20;
/// The most settings files a backup may hold.
const MAX_SETTINGS_FILES: usize = 256;
/// The most bytes those settings files may hold together, uncompressed.
const MAX_SETTINGS_TOTAL: u64 = 64 << 20;
/// The largest library snapshot a restore writes.
const MAX_LIBRARY: u64 = 64 << 30;
/// How long a snapshot waits for a writer to release the library.
const SNAPSHOT_BUSY: Duration = Duration::from_secs(5);
/// How long a snapshot waits before retrying a busy or locked step.
const SNAPSHOT_PAUSE: Duration = Duration::from_millis(25);
/// The suffix of a file a restore replaced.
const PREVIOUS: &str = ".pre-restore";
/// How this build spells the native paths a library stores: Windows paths
/// are UTF-16 and every other platform's are bytes, and neither reads the
/// other's.
pub const PLATFORM: &str = if cfg!(windows) { "windows" } else { "unix" };
/// The files SQLite keeps beside a database.
const SIDECARS: [&str; 3] = ["-journal", "-wal", "-shm"];

/// The files of one profile.
#[derive(Clone, Copy, Debug)]
pub struct ProfileFiles<'a> {
    /// The library database.
    pub library: &'a Path,
    /// The settings files, each with the file name it takes in a backup.
    /// A backup leaves out one that does not exist, and a restore removes
    /// one its backup left out.
    pub settings: &'a [(&'a str, &'a Path)],
}

/// One member of a backup.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BackupMember {
    /// Its name in the archive.
    pub name: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its SHA-256, in lower-case hexadecimal.
    pub sha256: String,
}

/// What a backup holds, as its `manifest.json` says.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BackupManifest {
    /// [`FORMAT`].
    pub format: String,
    /// [`FORMAT_VERSION`].
    pub version: u32,
    /// When the backup was made, in 100 ns ticks since the Unix epoch.
    pub created_at: i64,
    /// [`PLATFORM`] of the build that made it, whose native paths the
    /// library holds.
    pub platform: String,
    /// The schema version each component was written with.
    pub schemas: BTreeMap<String, u32>,
    /// Every member but the manifest, in archive order.
    pub members: Vec<BackupMember>,
}

/// A backup could not be written, read or restored.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The destination of an export exists.
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    /// The archive is not a backup this build reads.
    #[error("not a Leafturn profile backup: {0}")]
    Format(String),
    /// A member's name is not one a backup writes, which includes every
    /// name that could leave the profile's directories.
    #[error("the backup has a member named {0:?}, which it may not")]
    UnsafeName(String),
    /// The archive and its manifest disagree on which members there are.
    #[error("the backup's manifest does not list exactly its members: {0}")]
    Members(String),
    /// A member's size or digest is not what the manifest says.
    #[error("{0} is damaged: its size or SHA-256 differs from the manifest")]
    Checksum(String),
    /// A member is larger than a restore accepts.
    #[error("{0} is larger than a restore accepts")]
    TooLarge(String),
    /// A component was written by a newer or unknown schema.
    #[error("the backup's {name} schema version {version} is newer than this build reads")]
    Schema {
        /// The component.
        name: String,
        /// Its version in the backup.
        version: u32,
    },
    /// The library snapshot is not a library this build opens.
    #[error("the backup's library is unusable: {0}")]
    Library(String),
    /// The backup was made on a platform whose native paths this one cannot
    /// read.
    #[error("the backup was made on {0}, whose file paths this platform cannot read")]
    Platform(String),
    /// A settings name is not one plain file name, is repeated, or names a
    /// path another file of the profile already uses.
    #[error("{0:?} is not a distinct settings file name")]
    SettingsName(String),
    /// SQLite failed.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    /// The archive could not be read or written.
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
    /// The manifest could not be read or written.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A swap failed, and putting back what it had changed left files
    /// under other names.
    #[error("{source}; putting the files back left {}", left_names(.left))]
    NotPutBack {
        /// Why the swap failed.
        source: Box<BackupError>,
        /// Each file left, with where it belongs and where it is.
        left: Vec<(PathBuf, PathBuf)>,
    },
    /// The filesystem failed.
    #[error("{}: {source}", .path.display())]
    Io {
        /// Where.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
}

fn left_names(left: &[(PathBuf, PathBuf)]) -> String {
    let names: Vec<_> = left
        .iter()
        .map(|(belongs, is)| format!("{} at {}", belongs.display(), is.display()))
        .collect();
    names.join(", ")
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> BackupError + '_ {
    move |source| BackupError::Io {
        path: path.to_owned(),
        source,
    }
}

/// What an export or a restore did.
#[derive(Debug)]
pub struct BackupOutcome {
    /// The manifest of the backup written or restored.
    pub manifest: BackupManifest,
    /// A folder that could not be flushed to disk once every file was in
    /// place. The files are there, but a crash before the system writes the
    /// folder out may still lose them.
    pub unflushed: Option<Unflushed>,
}

/// A folder that could not be flushed to disk.
#[derive(Debug, thiserror::Error)]
#[error("{} was not flushed to disk: {source}", .folder.display())]
pub struct Unflushed {
    /// The folder.
    pub folder: PathBuf,
    /// Why.
    #[source]
    pub source: io::Error,
}

/// Writes a backup of `profile` to `destination`, which must not exist.
/// The library is read through its own connection with SQLite's backup
/// API, so the snapshot is consistent while the app keeps writing.
/// `schemas` names the schema version of each settings component; the
/// library's is read from the snapshot.
///
/// # Errors
///
/// Returns [`BackupError::Exists`] when `destination` exists, and the
/// failure to read the profile or write the archive otherwise; nothing is
/// left at `destination` then. Once the backup is in place, a folder that
/// cannot be flushed to disk is in [`BackupOutcome::unflushed`] instead.
pub fn export_backup(
    profile: &ProfileFiles<'_>,
    schemas: &BTreeMap<String, u32>,
    destination: &Path,
    at: Timestamp,
) -> Result<BackupOutcome, BackupError> {
    check_profile(profile)?;
    settings_budget(profile.settings)?;
    let directory = parent(destination);
    let snapshot = tempfile::NamedTempFile::new_in(directory).map_err(io_at(directory))?;
    let library_version = snapshot_library(profile.library, snapshot.path())?;
    let staged = tempfile::NamedTempFile::new_in(directory).map_err(io_at(directory))?;
    let mut writer = ZipWriter::new(staged.as_file());
    let mut members = Vec::new();

    let mut library = File::open(snapshot.path()).map_err(io_at(snapshot.path()))?;
    members.push(add_member(&mut writer, LIBRARY, &mut library)?);
    for (name, path) in profile.settings {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io_at(path)(error)),
        };
        members.push(add_member(
            &mut writer,
            &format!("{SETTINGS}{name}"),
            &mut file,
        )?);
    }
    let mut all_schemas = schemas.clone();
    all_schemas.insert(LIBRARY_SCHEMA.into(), library_version);
    let manifest = BackupManifest {
        format: FORMAT.into(),
        version: FORMAT_VERSION,
        created_at: at.0,
        platform: PLATFORM.into(),
        schemas: all_schemas,
        members,
    };
    writer.start_file(MANIFEST, options(0))?;
    serde_json::to_writer_pretty(&mut writer, &manifest)?;
    writer.finish()?;
    staged.as_file().sync_all().map_err(io_at(staged.path()))?;
    staged.persist_noclobber(destination).map_err(|error| {
        if error.error.kind() == io::ErrorKind::AlreadyExists {
            BackupError::Exists(destination.to_owned())
        } else {
            io_at(destination)(error.error)
        }
    })?;
    Ok(BackupOutcome {
        manifest,
        unflushed: sync_directory(directory).err(),
    })
}

/// Reads and checks a backup without changing anything, as a restore
/// would, except that it cannot know which settings files the profile has,
/// so it takes every settings file a backup may hold. `supported` names
/// the newest schema version this build reads for each settings component.
///
/// # Errors
///
/// Returns the first problem a restore would refuse, but for a settings
/// file the profile does not have. Settings members are hashed and
/// discarded; only the library snapshot is written, so inspection does
/// not create settings files.
pub fn inspect_backup(
    backup: &Path,
    supported: &BTreeMap<String, u32>,
) -> Result<BackupManifest, BackupError> {
    let scratch = tempfile::tempdir().map_err(io_at(&std::env::temp_dir()))?;
    inspect_in(backup, supported, scratch.path())
}

/// Checks `backup` the way [`inspect_backup`] does, staging the library
/// snapshot under `scratch` and discarding every other member.
fn inspect_in(
    backup: &Path,
    supported: &BTreeMap<String, u32>,
    scratch: &Path,
) -> Result<BackupManifest, BackupError> {
    let staged = stage(backup, supported, &|name| inspected(name, scratch))?;
    Ok(staged.manifest)
}

/// Where [`inspect_backup`] puts a member: the library under `scratch`,
/// and every other member nowhere.
fn inspected(name: &str, scratch: &Path) -> Option<StageTo> {
    if name == LIBRARY {
        Some(StageTo::Directory(scratch.to_owned()))
    } else {
        Some(StageTo::Sink)
    }
}

/// Restores a backup over `profile`, whose library must be closed. Every
/// file the backup format covers ends up as the backup has it; each file
/// replaced is kept as `<name>.pre-restore`, and the library's SQLite
/// journal files as `<library>.pre-restore-journal`, `-wal` and `-shm`,
/// where SQLite looks for them. A journal file with no library beside it
/// is kept as `<name>.pre-restore`, a name no library pairs with. Before a
/// library is set aside, SQLite brings it, and one an earlier restore set
/// aside, to its last committed state, as opening it would.
///
/// # Errors
///
/// Returns what [`inspect_backup`] would, having changed nothing, or the
/// failure of a swap, after putting back every file swapped before it, a
/// library at the state SQLite brought it to; [`BackupError::NotPutBack`]
/// names each file that could not go back.
/// Once every file is in place, a folder that cannot be flushed to disk is
/// in [`BackupOutcome::unflushed`] instead.
pub fn restore_backup(
    backup: &Path,
    profile: &ProfileFiles<'_>,
    supported: &BTreeMap<String, u32>,
) -> Result<BackupOutcome, BackupError> {
    check_profile(profile)?;
    let mut targets = BTreeMap::from([(LIBRARY.to_owned(), profile.library.to_owned())]);
    for (name, path) in profile.settings {
        targets.insert(settings_member(name)?, (*path).to_owned());
    }
    let mut staged = stage(backup, supported, &|name| {
        targets
            .get(name)
            .map(|target| StageTo::Directory(parent(target).to_owned()))
    })?;
    let mut swaps = Swaps::default();
    let swapped = targets.iter().try_for_each(|(name, target)| {
        let aside = |path: PathBuf| {
            let previous = with_suffix(&path, PREVIOUS);
            vec![(path, previous)]
        };
        let units = if name != LIBRARY {
            vec![aside(target.clone())]
        } else if exists(target)? {
            // SQLite first brings this library, and one an earlier restore
            // set aside, to its last committed state, so neither needs a
            // journal file that a failure or a crash in the swap could leave
            // apart from it.
            settle(target);
            settle(&with_suffix(target, PREVIOUS));
            // A library is set aside with its journal files, under the names
            // SQLite looks for beside the set-aside library, so it can be
            // opened where it is.
            let unit = SIDECARS.into_iter().chain([""]).map(|suffix| {
                (
                    with_suffix(target, suffix),
                    with_suffix(target, &format!("{PREVIOUS}{suffix}")),
                )
            });
            vec![unit.collect()]
        } else {
            // A journal file with no library beside it is set aside on its
            // own, under a name no library pairs with.
            SIDECARS
                .into_iter()
                .map(|suffix| aside(with_suffix(target, suffix)))
                .collect()
        };
        // Journal files go first, so no new library takes them for its own.
        for unit in &units {
            swaps.set_aside(unit)?;
        }
        match staged.files.remove(name) {
            Some(file) => swaps.place(file, target),
            None => Ok(()),
        }
    });
    if let Err(error) = swapped {
        return Err(swaps.undo(error));
    }
    let folders: BTreeSet<&Path> = targets.values().map(|target| parent(target)).collect();
    let mut unflushed = None;
    for folder in folders {
        if let Err(error) = sync_directory(folder) {
            unflushed.get_or_insert(error);
        }
    }
    Ok(BackupOutcome {
        manifest: staged.manifest,
        unflushed,
    })
}

/// A checked backup whose members wait in staging files.
struct Staged {
    manifest: BackupManifest,
    /// Member name to staging file. Staging files are removed when dropped
    /// unless placed. A member that was hashed and discarded has no file.
    files: BTreeMap<String, tempfile::TempPath>,
}

/// Where a member's bytes go while they are checked.
enum StageTo {
    /// A staging file in this directory, flushed before the swap.
    Directory(PathBuf),
    /// Hashed and discarded, so nothing is written.
    Sink,
}

/// Checks `backup` and extracts each member to where `staging_for` says,
/// refusing a member it names none for.
fn stage(
    backup: &Path,
    supported: &BTreeMap<String, u32>,
    staging_for: &dyn Fn(&str) -> Option<StageTo>,
) -> Result<Staged, BackupError> {
    let file = File::open(backup).map_err(io_at(backup))?;
    let mut archive = ZipArchive::new(file)?;
    if archive.has_duplicate_names() {
        return Err(BackupError::Members("a member appears twice".into()));
    }
    let manifest = read_manifest(&mut archive)?;
    check_schemas(&manifest, supported)?;
    let listed: BTreeSet<&str> = manifest
        .members
        .iter()
        .map(|member| member.name.as_str())
        .collect();
    if listed.len() != manifest.members.len() {
        return Err(BackupError::Members("a member is listed twice".into()));
    }
    if !listed.contains(LIBRARY) {
        return Err(BackupError::Members(format!("{LIBRARY} is missing")));
    }
    bounded_settings(settings_extent(&manifest))?;
    let mut present = BTreeSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = String::from_utf8(entry.name_raw().to_vec()).map_err(|_| {
            BackupError::UnsafeName(String::from_utf8_lossy(entry.name_raw()).into_owned())
        })?;
        if name == MANIFEST {
            continue;
        }
        if !listed.contains(name.as_str()) {
            return Err(BackupError::Members(format!("{name} is not listed")));
        }
        present.insert(name);
    }
    if present.len() != listed.len() {
        let missing: Vec<_> = listed
            .iter()
            .filter(|name| !present.contains(**name))
            .collect();
        return Err(BackupError::Members(format!("{missing:?} are missing")));
    }

    let mut files = BTreeMap::new();
    for member in &manifest.members {
        let limit = member_limit(&member.name)?;
        if member.size > limit {
            return Err(BackupError::TooLarge(member.name.clone()));
        }
        let mut entry = archive.by_name(&member.name)?;
        if entry.is_symlink() {
            return Err(BackupError::UnsafeName(member.name.clone()));
        }
        let destination = staging_for(&member.name).ok_or_else(|| {
            BackupError::Members(format!("{} is not a file this build restores", member.name))
        })?;
        let limited = &mut (&mut entry).take(member.size + 1);
        match destination {
            StageTo::Directory(directory) => {
                let mut out = tempfile::Builder::new()
                    .prefix(".leafturn-restore-")
                    .tempfile_in(&directory)
                    .map_err(io_at(&directory))?;
                let (size, digest) = copy_hashed(limited, &mut out).map_err(io_at(out.path()))?;
                if size != member.size || digest != member.sha256 {
                    return Err(BackupError::Checksum(member.name.clone()));
                }
                out.as_file().sync_all().map_err(io_at(out.path()))?;
                files.insert(member.name.clone(), out.into_temp_path());
            }
            StageTo::Sink => {
                let (size, digest) = copy_hashed(limited, &mut io::sink())
                    .map_err(io_at(Path::new(&member.name)))?;
                if size != member.size || digest != member.sha256 {
                    return Err(BackupError::Checksum(member.name.clone()));
                }
            }
        }
    }
    let library = files
        .get(LIBRARY)
        .ok_or_else(|| BackupError::Library("the snapshot was not staged".into()))?;
    let version = check_library(library)?;
    if manifest.schemas.get(LIBRARY_SCHEMA) != Some(&version) {
        return Err(BackupError::Library(format!(
            "the snapshot is schema version {version}, which its manifest does not say"
        )));
    }
    Ok(Staged { manifest, files })
}

fn read_manifest(archive: &mut ZipArchive<File>) -> Result<BackupManifest, BackupError> {
    let entry = archive
        .by_name(MANIFEST)
        .map_err(|_| BackupError::Format(format!("{MANIFEST} is missing")))?;
    let mut text = Vec::new();
    entry
        .take(MAX_MANIFEST + 1)
        .read_to_end(&mut text)
        .map_err(io_at(Path::new(MANIFEST)))?;
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_MANIFEST {
        return Err(BackupError::TooLarge(MANIFEST.into()));
    }
    let manifest: BackupManifest = serde_json::from_slice(&text)
        .map_err(|error| BackupError::Format(format!("{MANIFEST}: {error}")))?;
    if manifest.format != FORMAT || manifest.version != FORMAT_VERSION {
        return Err(BackupError::Format(format!(
            "{} version {}",
            manifest.format, manifest.version
        )));
    }
    if manifest.platform != PLATFORM {
        return Err(BackupError::Platform(manifest.platform));
    }
    for member in &manifest.members {
        member_limit(&member.name)?;
    }
    Ok(manifest)
}

fn check_schemas(
    manifest: &BackupManifest,
    supported: &BTreeMap<String, u32>,
) -> Result<(), BackupError> {
    for (name, &version) in &manifest.schemas {
        let newest = if name == LIBRARY_SCHEMA {
            u32::try_from(SCHEMA_VERSION).ok()
        } else {
            supported.get(name).copied()
        };
        if newest.is_none_or(|newest| version > newest) {
            return Err(BackupError::Schema {
                name: name.clone(),
                version,
            });
        }
    }
    if !manifest.schemas.contains_key(LIBRARY_SCHEMA) {
        return Err(BackupError::Format("the library schema is missing".into()));
    }
    Ok(())
}

/// The largest size a member of this name may have, refusing every name a
/// backup does not write.
fn member_limit(name: &str) -> Result<u64, BackupError> {
    if name == LIBRARY {
        return Ok(MAX_LIBRARY);
    }
    match name.strip_prefix(SETTINGS) {
        Some(file) if is_plain_name(file) => Ok(MAX_SETTINGS),
        _ => Err(BackupError::UnsafeName(name.into())),
    }
}

fn settings_member(name: &str) -> Result<String, BackupError> {
    if is_plain_name(name) {
        Ok(format!("{SETTINGS}{name}"))
    } else {
        Err(BackupError::SettingsName(name.into()))
    }
}

/// Refuses a profile whose settings repeat a name or a path, including
/// the library's path.
fn check_profile(profile: &ProfileFiles<'_>) -> Result<(), BackupError> {
    let mut names = BTreeSet::new();
    let mut paths = BTreeSet::from([profile.library]);
    for &(name, path) in profile.settings {
        let member = settings_member(name)?;
        if !names.insert(member) || !paths.insert(path) {
            return Err(BackupError::SettingsName(name.into()));
        }
    }
    Ok(())
}

/// The number of `settings/` members and the uncompressed bytes the
/// manifest says they hold.
fn settings_extent(manifest: &BackupManifest) -> (usize, u64) {
    let mut count = 0_usize;
    let mut bytes = 0_u64;
    for member in &manifest.members {
        if member.name.starts_with(SETTINGS) {
            count += 1;
            bytes = bytes.saturating_add(member.size);
        }
    }
    (count, bytes)
}

/// Refuses more settings files, or more uncompressed settings bytes, than
/// a backup may hold.
fn bounded_settings((count, bytes): (usize, u64)) -> Result<(), BackupError> {
    if count > MAX_SETTINGS_FILES || bytes > MAX_SETTINGS_TOTAL {
        Err(BackupError::TooLarge("settings".into()))
    } else {
        Ok(())
    }
}

/// The settings files that exist, counted and sized before they are read.
fn settings_budget(settings: &[(&str, &Path)]) -> Result<(), BackupError> {
    let mut count = 0_usize;
    let mut bytes = 0_u64;
    for (_, path) in settings {
        match fs::metadata(path) {
            Ok(metadata) => {
                count += 1;
                bytes = bytes.saturating_add(metadata.len());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_at(path)(error)),
        }
    }
    bounded_settings((count, bytes))
}

/// One file name that is the same on every platform: not empty, not `.`
/// or `..`, with no separator, drive or control character.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|character| matches!(character, '/' | '\\' | ':') || character.is_control())
}

/// Copies the library through SQLite's backup API to `snapshot` and
/// returns the schema version of that copy. The version is read from the
/// copy after it is complete, so a migration during the copy cannot leave
/// the caller with the version from before it. A writer is waited out
/// rather than failing the copy or reading a page mid-write.
fn snapshot_library(library: &Path, snapshot: &Path) -> Result<u32, BackupError> {
    let source = open_snapshot_source(library)?;
    let mut destination = Connection::open(snapshot)?;
    destination.execute_batch("PRAGMA trusted_schema = OFF;")?;
    copy_online(&source, &mut destination)?;
    // The copy can arrive in WAL mode. Checkpoint it before reading the
    // header, so the file that is hashed is the whole snapshot.
    destination.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let (application_id, version) = versions(&destination)?;
    if application_id != APPLICATION_ID {
        return Err(BackupError::Library(format!(
            "{} is not a Leafturn library",
            library.display()
        )));
    }
    if version < 1 {
        return Err(BackupError::Library(format!("schema version {version}")));
    }
    u32::try_from(version).map_err(|_| BackupError::Library(format!("schema version {version}")))
}

/// Opens `library` read-only, waiting out a writer that holds it, and
/// refuses its schema objects any authority.
fn open_snapshot_source(library: &Path) -> Result<Connection, rusqlite::Error> {
    let started = Instant::now();
    loop {
        match Connection::open_with_flags(library, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(connection) => {
                connection.busy_timeout(SNAPSHOT_BUSY)?;
                connection.execute_batch("PRAGMA trusted_schema = OFF;")?;
                return Ok(connection);
            }
            Err(error) if snapshot_blocked(&error) && started.elapsed() < SNAPSHOT_BUSY => {
                thread::sleep(SNAPSHOT_PAUSE);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Copies `source` into `destination`, retrying while a writer holds the
/// source. `Backup::run_to_completion` sleeps and retries a step that comes
/// back busy or locked; opening the backup waits the same way, because
/// that step does not.
fn copy_online(source: &Connection, destination: &mut Connection) -> Result<(), rusqlite::Error> {
    let started = Instant::now();
    loop {
        match Backup::new(source, destination) {
            Ok(backup) => {
                return backup.run_to_completion(i32::MAX, SNAPSHOT_PAUSE, None);
            }
            Err(error) if snapshot_blocked(&error) && started.elapsed() < SNAPSHOT_BUSY => {
                thread::sleep(SNAPSHOT_PAUSE);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether `error` is a lock the caller can wait out.
fn snapshot_blocked(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Opens a staged library snapshot read-only, checks it is a library this
/// build can open and that it holds the tables of its schema version, then
/// that SQLite finds it sound, and returns that version. The schema is
/// compared before `quick_check`, and the connection is not allowed to run
/// expressions in schema objects it did not create.
fn check_library(path: &Path) -> Result<u32, BackupError> {
    without_wal(path)?;
    let unusable = |error: rusqlite::Error| BackupError::Library(error.to_string());
    let connection =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(unusable)?;
    connection
        .execute_batch("PRAGMA trusted_schema = OFF;")
        .map_err(unusable)?;
    let (application_id, version) = versions(&connection).map_err(unusable)?;
    if application_id != APPLICATION_ID || !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(BackupError::Library(format!(
            "application ID {application_id:#x}, schema version {version}"
        )));
    }
    if !has_schema(&connection, version).map_err(unusable)? {
        return Err(BackupError::Library(format!(
            "the snapshot does not hold the tables of schema version {version}"
        )));
    }
    let verdict: String = connection
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(unusable)?;
    if verdict != "ok" {
        return Err(BackupError::Library(verdict));
    }
    Ok(u32::try_from(version).expect("a version from 1 up is positive"))
}

/// Marks a staged snapshot whose header asks for WAL mode as a
/// rollback-journal database, as `PRAGMA journal_mode = DELETE` would, so
/// that opening it never makes `-wal` and `-shm` files beside it. The archive holds no WAL
/// file, so the snapshot's main file is the whole database.
fn without_wal(path: &Path) -> Result<(), BackupError> {
    let mut file = File::options()
        .read(true)
        .write(true)
        .open(path)
        .map_err(io_at(path))?;
    let mut header = [0_u8; 20];
    match file.read_exact(&mut header) {
        Ok(()) => {}
        // Too short to be a database, which opening it reports.
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
        Err(error) => return Err(io_at(path)(error)),
    }
    // Bytes 18 and 19 are the write and read format versions, 2 for WAL;
    // SQLite opens a WAL whenever the read version is 2.
    if header.starts_with(b"SQLite format 3\0") && header[19] == 2 {
        let write = if header[18] == 2 { 1 } else { header[18] };
        file.seek(SeekFrom::Start(18)).map_err(io_at(path))?;
        file.write_all(&[write, 1]).map_err(io_at(path))?;
        file.sync_all().map_err(io_at(path))?;
    }
    Ok(())
}

/// Has SQLite bring the database at `path` to its last committed state, as
/// opening it in the app would: a hot journal beside it is rolled back and
/// removed, and a WAL is checkpointed into it. A file without a SQLite
/// header is left alone, and so is a database SQLite cannot open or
/// recover; it is then set aside with its journal files as they are.
fn settle(path: &Path) {
    let mut magic = [0_u8; 16];
    let database = File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok_and(|()| &magic == b"SQLite format 3\0");
    if !database {
        return;
    }
    let Ok(connection) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return;
    };
    // A file set aside may be anything. Its schema objects get no authority
    // before the read that rolls a hot journal back, or the checkpoint that
    // empties a WAL.
    if connection
        .execute_batch("PRAGMA trusted_schema = OFF;")
        .is_err()
    {
        return;
    }
    let _ = connection
        .query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
        .and_then(|()| connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())));
}

fn versions(connection: &Connection) -> rusqlite::Result<(u32, i32)> {
    Ok((
        connection.query_row("PRAGMA application_id", [], |row| row.get(0))?,
        connection.query_row("PRAGMA user_version", [], |row| row.get(0))?,
    ))
}

fn options(size: u64) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(size > u64::from(u32::MAX))
}

fn add_member<W: Write + Seek>(
    writer: &mut ZipWriter<W>,
    name: &str,
    file: &mut File,
) -> Result<BackupMember, BackupError> {
    let size = file.metadata().map_err(io_at(Path::new(name)))?.len();
    writer.start_file(name, options(size))?;
    let (size, sha256) = copy_hashed(file, writer).map_err(io_at(Path::new(name)))?;
    Ok(BackupMember {
        name: name.into(),
        size,
        sha256,
    })
}

/// Copies `from` to `to` and returns the byte count and SHA-256 in hex.
fn copy_hashed(from: &mut impl Read, to: &mut impl Write) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = from.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        to.write_all(&buffer[..read])?;
        size += u64::try_from(read).expect("a buffer length fits u64");
    }
    let hex = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((size, hex))
}

/// The renames a restore made, to put back if a later one fails.
#[derive(Default)]
struct Swaps {
    /// Each unit set aside, in the order set aside.
    aside: Vec<SetAside>,
    /// Files placed where nothing was.
    placed: Vec<PathBuf>,
}

/// One unit set aside: a library with its journal files, or one other file.
#[derive(Default)]
struct SetAside {
    /// The files an earlier restore left under the unit's `.pre-restore`
    /// names, each moved to a temporary name that is removed when the swap
    /// goes through.
    earlier: Vec<(PathBuf, tempfile::TempPath)>,
    /// The unit's files, each with the `.pre-restore` name it went to, in
    /// the order they went.
    moved: Vec<(PathBuf, PathBuf)>,
}

impl Swaps {
    /// Moves each file of `unit` that exists, given as `(path, previous)`,
    /// to its `previous` name. When any does, every file an earlier restore
    /// left under the unit's `previous` names is first moved out of the way,
    /// so those names never hold files of two restores.
    fn set_aside(&mut self, unit: &[(PathBuf, PathBuf)]) -> Result<(), BackupError> {
        let mut present = Vec::new();
        for (path, previous) in unit {
            if exists(path)? {
                present.push((path, previous));
            }
        }
        if present.is_empty() {
            return Ok(());
        }
        let mut set = SetAside::default();
        let result = set.fill(unit, &present);
        self.aside.push(set);
        result
    }

    /// Renames a staged file into place. Persisting it, rather than
    /// renaming it, also clears the temporary mark Windows gave it.
    fn place(&mut self, staged: tempfile::TempPath, target: &Path) -> Result<(), BackupError> {
        staged
            .persist(target)
            .map_err(|error| io_at(target)(error.error))?;
        self.placed.push(target.to_owned());
        Ok(())
    }

    /// Puts every file back where it was after `error` failed the swap:
    /// removes the files placed, then puts each unit back, the last set aside
    /// first. Returns the error to report: `error`, or
    /// [`BackupError::NotPutBack`] when files could not go back.
    fn undo(self, error: BackupError) -> BackupError {
        let mut stuck = Vec::new();
        for placed in self.placed.into_iter().rev() {
            match remove_placed(&placed) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => stuck.push(placed),
            }
        }
        // A path `put_back` restores had a file set aside from it. The new
        // file placed there is gone once that file is back, even when it
        // could not be removed first.
        let covered: BTreeSet<_> = self
            .aside
            .iter()
            .flat_map(|set| set.moved.iter().map(|(path, _)| path.clone()))
            .collect();
        let mut left: Vec<_> = self
            .aside
            .into_iter()
            .rev()
            .flat_map(SetAside::undo)
            .collect();
        let still_out: BTreeSet<_> = left.iter().map(|(belongs, _)| belongs.clone()).collect();
        for placed in stuck {
            let restored = covered.contains(&placed) && !still_out.contains(&placed);
            if !restored {
                left.push((placed.clone(), placed));
            }
        }
        if left.is_empty() {
            error
        } else {
            BackupError::NotPutBack {
                source: Box::new(error),
                left,
            }
        }
    }
}

/// Removes a file a restore placed. A unit test can make it fail.
fn remove_placed(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    if tests::PLACED_REMOVAL_FAILS.with(|fails| fails.get()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the placed file could not be removed",
        ));
    }
    fs::remove_file(path)
}

impl SetAside {
    /// Holds what an earlier restore left under the unit's `.pre-restore`
    /// names, then moves each of `present` to its `.pre-restore` name,
    /// recording every step for [`SetAside::undo`].
    fn fill(
        &mut self,
        unit: &[(PathBuf, PathBuf)],
        present: &[(&PathBuf, &PathBuf)],
    ) -> Result<(), BackupError> {
        for (_, previous) in unit {
            let metadata = match fs::symlink_metadata(previous) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io_at(previous)(error)),
            };
            // Windows can move the directory over the temporary file. Such a
            // directory is not a previous backup and must stay put.
            if metadata.is_dir() {
                return Err(io_at(previous)(io::ErrorKind::IsADirectory.into()));
            }
            let directory = parent(previous);
            let held = tempfile::Builder::new()
                .prefix(".leafturn-earlier-")
                .tempfile_in(directory)
                .map_err(io_at(directory))?
                .into_temp_path();
            fs::rename(previous, &held).map_err(io_at(previous))?;
            self.earlier.push((previous.clone(), held));
        }
        for &(path, previous) in present {
            fs::rename(path, previous).map_err(io_at(path))?;
            self.moved.push((path.clone(), previous.clone()));
        }
        Ok(())
    }

    /// Puts the unit back. Its files go back together or stay set aside
    /// together, and what an earlier restore left goes back, together and
    /// never onto a name something holds, only once they all have. So a
    /// library never ends up apart from its journal files or beside another
    /// library's. A file that stays keeps its `.pre-restore` or temporary
    /// name; each is returned with where it belongs and where it is.
    fn undo(self) -> Vec<(PathBuf, PathBuf)> {
        let mut left = put_back(&self.moved);
        if left.is_empty() {
            return put_back_earlier(self.earlier);
        }
        for (previous, mut held) in self.earlier {
            held.disable_cleanup(true);
            left.push((previous, held.to_path_buf()));
        }
        left
    }
}

/// Moves each file of a unit back from its `.pre-restore` name, the last
/// set aside first. If one cannot go back, those that went back are set
/// aside again. Returns the files left set aside, each with where it
/// belongs and where it is.
fn put_back(moved: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    for (index, (path, previous)) in moved.iter().enumerate().rev() {
        if fs::rename(previous, path).is_err() {
            let mut left = moved[..=index].to_vec();
            for (path, previous) in &moved[index + 1..] {
                if fs::rename(path, previous).is_ok() {
                    left.push((path.clone(), previous.clone()));
                }
            }
            return left;
        }
    }
    Vec::new()
}

/// Moves each file an earlier restore left back to its `.pre-restore` name,
/// the last held first, never onto a name something holds. If one cannot go
/// back, those that went back return to their temporary names, and every
/// file is kept. Returns the files left under temporary names, each with
/// where it belongs and where it is.
fn put_back_earlier(earlier: Vec<(PathBuf, tempfile::TempPath)>) -> Vec<(PathBuf, PathBuf)> {
    let mut back = Vec::new();
    let mut earlier = earlier.into_iter().rev();
    while let Some((previous, held)) = earlier.next() {
        let temporary = held.to_path_buf();
        if let Err(error) = held.persist_noclobber(&previous) {
            let mut held = error.path;
            held.disable_cleanup(true);
            let mut left = vec![(previous, temporary)];
            for (previous, mut held) in earlier {
                held.disable_cleanup(true);
                left.push((previous, held.to_path_buf()));
            }
            for (previous, temporary) in back.into_iter().rev() {
                if fs::rename(&previous, &temporary).is_ok() {
                    left.push((previous, temporary));
                }
            }
            return left;
        }
        back.push((previous, temporary));
    }
    Vec::new()
}

/// Whether anything, even a broken link, is at `path`.
fn exists(path: &Path) -> Result<bool, BackupError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_at(path)(error)),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> Result<(), Unflushed> {
    File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(|source| Unflushed {
            folder: directory.to_owned(),
            source,
        })
}

#[cfg(not(unix))]
fn sync_directory(_directory: &Path) -> Result<(), Unflushed> {
    Ok(())
}

#[cfg(test)]
mod tests;
