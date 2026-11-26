//! Opt-in atomic ZIP write access (`archive.ZipArchive.WriteAccess`).
//!
//! Strictly **disabled by default**: every mutating operation requires a
//! [`ZipWritePolicy`] with **both** `system_file_write_access`
//! (`Config.System.IsFileWriteAccessEnabled`) and `zip_file_write_access`
//! (`Config.Archive.Zip.IsFileWriteAccessEnabled`) explicitly enabled.
//!
//! Supported mutations are deleting and renaming members inside a local
//! top-level ZIP archive:
//!
//! 1. Refuse symlinks, non-regular files, path traversal, backslashes, NUL
//!    bytes, absolute/drive paths, and rename collisions.
//! 2. Record the source archive identity and revision (length, mtime, Unix
//!    device/inode, and full content CRC-32).
//! 3. Stream-copy raw compressed bytes of every unaffected and renamed member
//!    into a sibling staging file (`create_new`, `0o600` -> source mode,
//!    `sync_all`) so unaffected members are preserved byte-for-byte.
//! 4. Verify the staged archive's central directory, entry list, and every
//!    member's decompression + CRC-32 before touching the original.
//! 5. Re-check the source revision; abort with [`ZipWriteError::RevisionConflict`]
//!    and remove the staging file if the archive changed concurrently.
//! 6. Create a durable sibling recovery backup (`.<name>.lt-recovery`), swap
//!    the staged archive into place atomically, fsync the parent directory,
//!    and remove the recovery backup.
//! 7. [`recover_zip_write`] cleans stale staging files and restores or removes
//!    any leftover recovery backup after a crash.

use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use crc32fast::Hasher;
use lt_source::{ByteSource, FileSource, read_exact_at};

use crate::{
    DEFAULT_INDEX_BUDGET, ZipError, ZipIndex,
    location::{le16, le32, locate_directory},
};

const ZIP32_LIMIT: u64 = u32::MAX as u64;
const COPY_CHUNK: usize = 64 * 1024;
const STAGE_PREFIX: &str = ".lt-stage-";
const STAGE_SUFFIX: &str = ".tmp";
const RECOVERY_SUFFIX: &str = ".lt-recovery";
const EXTRA_ZIP64_ID: u16 = 0x0001;
const EXTRA_INFOZIP_UNICODE_PATH_ID: u16 = 0x7075;

/// Maximum uncompressed bytes verified for one member during staging/recovery (256 MiB).
pub const MAX_VERIFY_MEMBER_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum total uncompressed bytes verified across one archive (1 GiB).
pub const MAX_VERIFY_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum allowed deflate expansion ratio once inflated output exceeds 1 MiB.
pub const MAX_VERIFY_EXPANSION_RATIO: u64 = 100;
const VERIFY_RATIO_MIN_BYTES: u64 = 1024 * 1024;

#[cfg(unix)]
const O_NOFOLLOW: i32 = {
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "loongarch64",
            target_arch = "s390x",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64",
        )
    ))]
    {
        0x20000
    }
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "m68k",
            target_arch = "powerpc",
            target_arch = "powerpc64",
        )
    ))]
    {
        0x8000
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        0x0100
    }
};

static STAGE_SERIAL: AtomicU64 = AtomicU64::new(1);

/// Dual opt-in policy gating in-place ZIP archive modification.
///
/// Mirrors NeeView's `System.IsFileWriteAccessEnabled` AND
/// `Archive.Zip.IsFileWriteAccessEnabled`. Both default to `false`, and both
/// must be `true` before any ZIP write is allowed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZipWritePolicy {
    /// Global file write opt-in (`Config.System.IsFileWriteAccessEnabled`).
    pub system_file_write_access: bool,
    /// ZIP-specific write opt-in (`Config.Archive.Zip.IsFileWriteAccessEnabled`).
    pub zip_file_write_access: bool,
}

impl ZipWritePolicy {
    /// Explicitly disabled policy (same as [`Default::default`]).
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            system_file_write_access: false,
            zip_file_write_access: false,
        }
    }

    /// Explicit opt-in policy enabling both required flags.
    #[must_use]
    pub const fn enabled() -> Self {
        Self {
            system_file_write_access: true,
            zip_file_write_access: true,
        }
    }

    /// Returns `true` only when BOTH opt-in flags are enabled.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.system_file_write_access && self.zip_file_write_access
    }
}

/// One member-level edit inside a ZIP archive, addressed by central-directory
/// ordinal so duplicate names stay unambiguous.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipEdit {
    /// Remove the member at `ordinal`.
    Delete {
        /// Central-directory ordinal of the member to delete.
        ordinal: usize,
    },
    /// Rename the member at `ordinal` to `new_name` (UTF-8, `/`-separated).
    Rename {
        /// Central-directory ordinal of the member to rename.
        ordinal: usize,
        /// Validated relative UTF-8 archive path.
        new_name: String,
    },
}

/// Summary returned after an atomic ZIP write completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipWriteSummary {
    /// Entries present in the archive before the edit.
    pub entries_before: usize,
    /// Entries present in the archive after the edit.
    pub entries_after: usize,
    /// Number of deleted entries.
    pub deleted: usize,
    /// Number of renamed entries.
    pub renamed: usize,
}

/// Result of running [`recover_zip_write`] on an archive path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// No recovery backup or stale staging sibling was present.
    NothingToRecover,
    /// Orphaned staging files were cleaned up; the archive was untouched.
    CleanedStaleStaging {
        /// Number of stale staging files removed.
        removed: usize,
    },
    /// The target archive was missing or invalid and was restored from the
    /// sibling recovery backup.
    RestoredFromBackup {
        /// Stale staging files also removed.
        stale_staging_removed: usize,
    },
    /// The target archive was already valid, so the completed swap's leftover
    /// recovery backup was cleaned up.
    CleanedAfterCompletedSwap {
        /// Stale staging files also removed.
        stale_staging_removed: usize,
    },
}

/// Why an opt-in ZIP write or recovery operation was refused or failed.
#[derive(Debug)]
pub enum ZipWriteError {
    /// Write access is disabled because at least one opt-in flag is `false`.
    WriteAccessDisabled {
        /// Value of `System.IsFileWriteAccessEnabled`.
        system_enabled: bool,
        /// Value of `Archive.Zip.IsFileWriteAccessEnabled`.
        zip_enabled: bool,
    },
    /// Target path is a symlink, which ZIP write access refuses.
    SymlinkNotAllowed(PathBuf),
    /// Target path is not a regular file (e.g., a directory or FIFO).
    NotRegularFile(PathBuf),
    /// Target archive path has no valid filename or parent directory.
    InvalidArchivePath(PathBuf),
    /// A rename target violates archive path safety rules.
    InvalidMemberName {
        /// The rejected name.
        name: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// An edit referenced an ordinal outside the archive's entry count.
    InvalidOrdinal {
        /// Requested ordinal.
        ordinal: usize,
        /// Number of entries in the archive.
        entry_count: usize,
    },
    /// Two edits targeted the same entry ordinal.
    DuplicateEdit {
        /// Conflicting ordinal.
        ordinal: usize,
    },
    /// Lookup by member name found no matching entry.
    MemberNotFound(String),
    /// Lookup by member name matched more than one entry.
    AmbiguousMemberName(String),
    /// A rename target collides with another surviving or renamed member.
    NameCollision(String),
    /// The source archive changed between staging and final swap.
    RevisionConflict,
    /// An unrecovered sibling backup already exists; run [`recover_zip_write`] first.
    RecoveryPending(PathBuf),
    /// Reading or parsing the ZIP archive failed.
    Zip(ZipError),
    /// Post-staging verification detected a discrepancy.
    VerificationFailed(String),
    /// Underlying filesystem IO failed.
    Io(io::Error),
}

impl fmt::Display for ZipWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WriteAccessDisabled {
                system_enabled,
                zip_enabled,
            } => write!(
                f,
                "ZIP write access is disabled (System.IsFileWriteAccessEnabled={system_enabled}, Archive.Zip.IsFileWriteAccessEnabled={zip_enabled})"
            ),
            Self::SymlinkNotAllowed(path) => {
                write!(
                    f,
                    "refusing ZIP write on symlink target: {}",
                    path.display()
                )
            }
            Self::NotRegularFile(path) => {
                write!(
                    f,
                    "ZIP write target is not a regular file: {}",
                    path.display()
                )
            }
            Self::InvalidArchivePath(path) => {
                write!(f, "invalid ZIP archive path: {}", path.display())
            }
            Self::InvalidMemberName { name, reason } => {
                write!(f, "invalid ZIP member name {name:?}: {reason}")
            }
            Self::InvalidOrdinal {
                ordinal,
                entry_count,
            } => write!(
                f,
                "ZIP member ordinal {ordinal} is out of bounds for {entry_count} entries"
            ),
            Self::DuplicateEdit { ordinal } => {
                write!(f, "multiple edits target ZIP member ordinal {ordinal}")
            }
            Self::MemberNotFound(name) => write!(f, "ZIP member not found: {name:?}"),
            Self::AmbiguousMemberName(name) => {
                write!(f, "ZIP member name matches multiple entries: {name:?}")
            }
            Self::NameCollision(name) => {
                write!(
                    f,
                    "ZIP member rename collides with existing entry: {name:?}"
                )
            }
            Self::RevisionConflict => {
                f.write_str("ZIP archive changed concurrently during staging; write aborted")
            }
            Self::RecoveryPending(backup) => write!(
                f,
                "unrecovered ZIP backup exists at {}; recover before writing",
                backup.display()
            ),
            Self::Zip(err) => write!(f, "ZIP error: {err}"),
            Self::VerificationFailed(reason) => {
                write!(f, "staged ZIP verification failed: {reason}")
            }
            Self::Io(err) => write!(f, "ZIP write IO error: {err}"),
        }
    }
}

impl Error for ZipWriteError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Zip(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ZipError> for ZipWriteError {
    fn from(error: ZipError) -> Self {
        Self::Zip(error)
    }
}

impl From<io::Error> for ZipWriteError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Source archive identity and revision snapshot used to detect concurrent
/// modification between staging and swap.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SourceRevision {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    unix_dev_ino: (u64, u64),
    content_crc32: u32,
}

impl SourceRevision {
    fn from_file(file: &mut File) -> Result<(Self, fs::Permissions), ZipWriteError> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(ZipWriteError::NotRegularFile(PathBuf::new()));
        }
        let content_crc32 = crc32_open_file(file)?;
        #[cfg(unix)]
        let unix_dev_ino = {
            use std::os::unix::fs::MetadataExt as _;
            (meta.dev(), meta.ino())
        };
        let revision = Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            unix_dev_ino,
            content_crc32,
        };
        Ok((revision, meta.permissions()))
    }
}

/// Opens `path` without following symlinks on Unix (`O_NOFOLLOW`) and requires
/// that the resulting file descriptor refers to a regular file.
fn open_nofollow_regular(path: &Path) -> Result<File, ZipWriteError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(O_NOFOLLOW);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) => {
            if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(ZipWriteError::SymlinkNotAllowed(path.to_path_buf()));
            }
            return Err(ZipWriteError::Io(err));
        }
    };
    #[cfg(not(unix))]
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(ZipWriteError::SymlinkNotAllowed(path.to_path_buf()));
    }
    if !file.metadata()?.is_file() {
        return Err(ZipWriteError::NotRegularFile(path.to_path_buf()));
    }
    Ok(file)
}

/// Opens `path` without following symlinks for exclusive locking during the
/// final revision check and recovery-backup copy.
fn open_nofollow_for_lock(path: &Path) -> Result<File, ZipWriteError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(O_NOFOLLOW);
    }
    match options.open(path) {
        Ok(file) => {
            #[cfg(not(unix))]
            if fs::symlink_metadata(path)?.file_type().is_symlink() {
                return Err(ZipWriteError::SymlinkNotAllowed(path.to_path_buf()));
            }
            if !file.metadata()?.is_file() {
                return Err(ZipWriteError::NotRegularFile(path.to_path_buf()));
            }
            Ok(file)
        }
        Err(err) => {
            if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(ZipWriteError::SymlinkNotAllowed(path.to_path_buf()));
            }
            // On Unix, flock(LOCK_EX) works on read-only descriptors too.
            #[cfg(unix)]
            if err.kind() == io::ErrorKind::PermissionDenied {
                return open_nofollow_regular(path);
            }
            Err(ZipWriteError::Io(err))
        }
    }
}

/// Verifies that `path` still names the exact same non-symlink regular file as
/// `file` (same device/inode on Unix, same length/mtime everywhere).
fn path_matches_open_file(path: &Path, file: &File) -> Result<bool, ZipWriteError> {
    let path_meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(ZipWriteError::Io(err)),
    };
    if path_meta.file_type().is_symlink() || !path_meta.is_file() {
        return Ok(false);
    }
    let fd_meta = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(path_meta.dev() == fd_meta.dev() && path_meta.ino() == fd_meta.ino())
    }
    #[cfg(not(unix))]
    {
        Ok(
            path_meta.len() == fd_meta.len()
                && path_meta.modified().ok() == fd_meta.modified().ok(),
        )
    }
}

/// Validates a new ZIP member name against traversal, backslashes, NUL bytes,
/// absolute/drive paths, control characters and excessive length.
///
/// # Errors
///
/// Returns [`ZipWriteError::InvalidMemberName`] if `name` is unsafe.
pub fn validate_member_name(name: &str) -> Result<(), ZipWriteError> {
    let bad = |reason: &'static str| ZipWriteError::InvalidMemberName {
        name: name.to_owned(),
        reason,
    };
    if name.is_empty() {
        return Err(bad("member name cannot be empty"));
    }
    if name.len() > usize::from(u16::MAX) {
        return Err(bad("member name exceeds 65535 bytes"));
    }
    if name.contains('\0') {
        return Err(bad("member name contains a NUL byte"));
    }
    if name.contains('\\') {
        return Err(bad("member name must use '/' separators, not '\\'"));
    }
    if name.starts_with('/') {
        return Err(bad("member name must be relative"));
    }
    if name.ends_with('/') {
        return Err(bad("renamed member name must not end with '/'"));
    }
    if name.chars().any(char::is_control) {
        return Err(bad("member name contains a control character"));
    }
    let mut parts = name.split('/');
    let Some(first) = parts.next() else {
        return Err(bad("member name cannot be empty"));
    };
    if first.len() >= 2 && first.as_bytes()[0].is_ascii_alphabetic() && first.as_bytes()[1] == b':'
    {
        return Err(bad("member name must not start with a drive prefix"));
    }
    for segment in std::iter::once(first).chain(parts) {
        if segment.is_empty() {
            return Err(bad("member name contains an empty path segment"));
        }
        if segment == "." || segment == ".." {
            return Err(bad("member name contains '.' or '..' traversal segment"));
        }
    }
    Ok(())
}

/// Deletes the members at `ordinals` from `archive_path` atomically.
///
/// # Errors
///
/// Refuses immediately with [`ZipWriteError::WriteAccessDisabled`] unless BOTH
/// flags in `policy` are enabled.
pub fn delete_members(
    archive_path: &Path,
    ordinals: &[usize],
    policy: ZipWritePolicy,
) -> Result<ZipWriteSummary, ZipWriteError> {
    let edits: Vec<ZipEdit> = ordinals
        .iter()
        .map(|&ordinal| ZipEdit::Delete { ordinal })
        .collect();
    apply_edits(archive_path, &edits, policy)
}

/// Deletes the single member matching exact UTF-8 `member_name` from
/// `archive_path` atomically.
///
/// # Errors
///
/// Fails with [`ZipWriteError::WriteAccessDisabled`], [`ZipWriteError::MemberNotFound`],
/// [`ZipWriteError::AmbiguousMemberName`], or any atomic replacement error.
pub fn delete_member_by_name(
    archive_path: &Path,
    member_name: &str,
    policy: ZipWritePolicy,
) -> Result<ZipWriteSummary, ZipWriteError> {
    require_write_access(policy)?;
    let ordinal = resolve_unique_ordinal(archive_path, member_name)?;
    apply_edits(archive_path, &[ZipEdit::Delete { ordinal }], policy)
}

/// Renames the member at `ordinal` to `new_name` inside `archive_path` atomically.
///
/// # Errors
///
/// Refuses immediately with [`ZipWriteError::WriteAccessDisabled`] unless BOTH
/// flags in `policy` are enabled, and refuses traversal or colliding names.
pub fn rename_member(
    archive_path: &Path,
    ordinal: usize,
    new_name: impl Into<String>,
    policy: ZipWritePolicy,
) -> Result<ZipWriteSummary, ZipWriteError> {
    apply_edits(
        archive_path,
        &[ZipEdit::Rename {
            ordinal,
            new_name: new_name.into(),
        }],
        policy,
    )
}

/// Renames the single member matching exact UTF-8 `old_name` to `new_name`.
///
/// # Errors
///
/// Fails with [`ZipWriteError::WriteAccessDisabled`], [`ZipWriteError::MemberNotFound`],
/// [`ZipWriteError::AmbiguousMemberName`], [`ZipWriteError::NameCollision`], or
/// any atomic replacement error.
pub fn rename_member_by_name(
    archive_path: &Path,
    old_name: &str,
    new_name: impl Into<String>,
    policy: ZipWritePolicy,
) -> Result<ZipWriteSummary, ZipWriteError> {
    require_write_access(policy)?;
    let ordinal = resolve_unique_ordinal(archive_path, old_name)?;
    rename_member(archive_path, ordinal, new_name, policy)
}

/// Applies a batch of member deletions and renames atomically to `archive_path`.
///
/// # Errors
///
/// Enforces [`ZipWritePolicy`], symlink refusal, path/collision checks, full
/// staged verification, revision-conflict detection, and recovery-backup swap.
pub fn apply_edits(
    archive_path: &Path,
    edits: &[ZipEdit],
    policy: ZipWritePolicy,
) -> Result<ZipWriteSummary, ZipWriteError> {
    apply_edits_with_hook(archive_path, edits, policy, || {})
}

/// Cleans orphaned staging files and recovers from an interrupted atomic swap.
///
/// - If a sibling recovery backup (`.<name>.lt-recovery`) exists and
///   `archive_path` is missing or fails ZIP verification, the recovery backup
///   is verified and atomically restored to `archive_path`.
/// - If `archive_path` already exists and verifies cleanly, the leftover
///   recovery backup is removed.
///
/// # Errors
///
/// Fails if `archive_path` is invalid, if the recovery backup itself is
/// corrupt when restoration is needed, or on filesystem IO errors.
pub fn recover_zip_write(archive_path: &Path) -> Result<RecoveryOutcome, ZipWriteError> {
    let (parent, file_name) = split_archive_path(archive_path)?;
    let stale_staging_removed = clean_stale_staging_files(&parent, &file_name)?;
    let recovery_path = recovery_backup_path(&parent, &file_name);

    match fs::symlink_metadata(&recovery_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(if stale_staging_removed > 0 {
                RecoveryOutcome::CleanedStaleStaging {
                    removed: stale_staging_removed,
                }
            } else {
                RecoveryOutcome::NothingToRecover
            });
        }
        Err(err) => return Err(ZipWriteError::Io(err)),
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(ZipWriteError::SymlinkNotAllowed(recovery_path));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(ZipWriteError::NotRegularFile(recovery_path));
        }
        Ok(_) => {}
    }

    // Refuse if the target path itself was turned into a symlink.
    if fs::symlink_metadata(archive_path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(ZipWriteError::SymlinkNotAllowed(archive_path.to_path_buf()));
    }

    let target_valid = is_valid_regular_zip(archive_path);
    if target_valid {
        fs::remove_file(&recovery_path)?;
        sync_dir(&parent);
        return Ok(RecoveryOutcome::CleanedAfterCompletedSwap {
            stale_staging_removed,
        });
    }

    // Target is missing or damaged: open the recovery backup with O_NOFOLLOW,
    // verify directly through the fd, and ensure it still names the same file
    // before restoring it.
    let recovery_file = open_nofollow_regular(&recovery_path)?;
    verify_archive_fd(&recovery_file, None, VerifyLimits::DEFAULT)?;
    if !path_matches_open_file(&recovery_path, &recovery_file)? {
        return Err(ZipWriteError::SymlinkNotAllowed(recovery_path));
    }
    drop(recovery_file);
    fs::rename(&recovery_path, archive_path)?;
    sync_dir(&parent);
    Ok(RecoveryOutcome::RestoredFromBackup {
        stale_staging_removed,
    })
}

fn require_write_access(policy: ZipWritePolicy) -> Result<(), ZipWriteError> {
    if !policy.is_enabled() {
        return Err(ZipWriteError::WriteAccessDisabled {
            system_enabled: policy.system_file_write_access,
            zip_enabled: policy.zip_file_write_access,
        });
    }
    Ok(())
}

fn resolve_unique_ordinal(archive_path: &Path, member_name: &str) -> Result<usize, ZipWriteError> {
    let file = open_nofollow_regular(archive_path)?;
    let source = FileSource::from_file(file)?;
    let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET)?;
    let target = member_name.as_bytes();
    let matches: Vec<usize> = index
        .iter()
        .filter(|view| view.entry.name == target)
        .map(|view| view.ordinal)
        .collect();
    match matches.as_slice() {
        [] => Err(ZipWriteError::MemberNotFound(member_name.to_owned())),
        [only] => Ok(*only),
        _ => Err(ZipWriteError::AmbiguousMemberName(member_name.to_owned())),
    }
}

/// Core atomic rewrite pipeline with deterministic test hooks invoked after
/// staged verification and after creating the recovery backup.
fn apply_edits_with_hook(
    archive_path: &Path,
    edits: &[ZipEdit],
    policy: ZipWritePolicy,
    after_stage_verified: impl FnOnce(),
) -> Result<ZipWriteSummary, ZipWriteError> {
    apply_edits_with_hooks(archive_path, edits, policy, after_stage_verified, || {})
}

fn apply_edits_with_hooks(
    archive_path: &Path,
    edits: &[ZipEdit],
    policy: ZipWritePolicy,
    after_stage_verified: impl FnOnce(),
    after_backup_created: impl FnOnce(),
) -> Result<ZipWriteSummary, ZipWriteError> {
    require_write_access(policy)?;
    let (parent, file_name) = split_archive_path(archive_path)?;
    let recovery_path = recovery_backup_path(&parent, &file_name);
    if recovery_path.symlink_metadata().is_ok() {
        return Err(ZipWriteError::RecoveryPending(recovery_path));
    }

    // Step 1: Open the source archive once with O_NOFOLLOW, capture its
    // revision directly from the open fd, and read its central directory.
    let mut initial_file = open_nofollow_regular(archive_path)?;
    let (initial_revision, source_perms) = SourceRevision::from_file(&mut initial_file)?;
    let source = FileSource::from_file(initial_file)?;
    let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET)?;
    let central_meta = read_central_metadata(&source, index.len())?;
    let comment = read_archive_comment(&source)?;

    let plan = build_edit_plan(&index, edits)?;

    // Step 2: Create a sibling staging file (`create_new`), keep its fd open
    // through writing, `sync_all`, permission matching, and full verification.
    let mut staged = StageGuard::create(&parent, &file_name)?;
    let expected = write_staged_archive(
        &source,
        &index,
        &central_meta,
        &plan,
        &comment,
        staged.file_mut()?,
        &source_perms,
    )?;

    verify_archive_fd(staged.file()?, Some(&expected), VerifyLimits::DEFAULT)?;

    after_stage_verified();

    // Step 3: Open the current source archive with O_NOFOLLOW, take an
    // exclusive file lock, verify its revision directly on the locked fd, and
    // confirm the path still points to that same inode.
    let mut locked_source = open_nofollow_for_lock(archive_path)?;
    locked_source.lock()?;
    if !path_matches_open_file(archive_path, &locked_source)? {
        drop(locked_source);
        drop(staged);
        return Err(ZipWriteError::RevisionConflict);
    }
    let (current_revision, _) = SourceRevision::from_file(&mut locked_source)?;
    if current_revision != initial_revision {
        drop(locked_source);
        drop(staged);
        return Err(ZipWriteError::RevisionConflict);
    }

    // Step 4: Copy `.lt-recovery` directly from the locked source fd, fsync
    // backup + parent dir, re-verify both source and staged path identity, and
    // atomically swap the staged archive into place.
    create_recovery_backup_from_fd(&mut locked_source, &recovery_path)?;
    sync_dir(&parent);

    after_backup_created();

    if !path_matches_open_file(archive_path, &locked_source)? {
        let _ = fs::remove_file(&recovery_path);
        drop(locked_source);
        drop(staged);
        return Err(ZipWriteError::RevisionConflict);
    }
    if !staged.verify_same_inode()? {
        let bad_path = staged.path().to_path_buf();
        let _ = fs::remove_file(&recovery_path);
        drop(locked_source);
        // Do not unlink a path that no longer refers to our staging inode.
        staged.disarm();
        return Err(ZipWriteError::SymlinkNotAllowed(bad_path));
    }

    // Close the staged fd right before rename (required on Windows) while
    // keeping `locked_source` held until after the atomic swap.
    staged.close_handle();
    if let Err(err) = fs::rename(staged.path(), archive_path) {
        drop(locked_source);
        drop(staged);
        if is_valid_regular_zip(archive_path) {
            let _ = fs::remove_file(&recovery_path);
        }
        return Err(ZipWriteError::Io(err));
    }
    staged.disarm();
    drop(locked_source);
    sync_dir(&parent);

    // Swap is now durable; best-effort remove `.lt-recovery`. If removal fails,
    // return Ok so callers do not treat a completed swap as failed — the next
    // `recover_zip_write` call will clean up the obsolete backup cleanly.
    if fs::remove_file(&recovery_path).is_ok() {
        sync_dir(&parent);
    }

    Ok(ZipWriteSummary {
        entries_before: index.len(),
        entries_after: expected.len(),
        deleted: plan.deleted,
        renamed: plan.renamed,
    })
}

struct PlannedMember {
    source_ordinal: usize,
    output_name: Vec<u8>,
    force_utf8_flag: bool,
}

struct EditPlan {
    members: Vec<PlannedMember>,
    deleted: usize,
    renamed: usize,
}

fn build_edit_plan(index: &ZipIndex, edits: &[ZipEdit]) -> Result<EditPlan, ZipWriteError> {
    let count = index.len();
    let mut actions: HashMap<usize, Option<&str>> = HashMap::with_capacity(edits.len());
    let mut deleted = 0usize;
    let mut renamed = 0usize;

    for edit in edits {
        match edit {
            ZipEdit::Delete { ordinal } => {
                if *ordinal >= count {
                    return Err(ZipWriteError::InvalidOrdinal {
                        ordinal: *ordinal,
                        entry_count: count,
                    });
                }
                if actions.insert(*ordinal, None).is_some() {
                    return Err(ZipWriteError::DuplicateEdit { ordinal: *ordinal });
                }
                deleted += 1;
            }
            ZipEdit::Rename { ordinal, new_name } => {
                if *ordinal >= count {
                    return Err(ZipWriteError::InvalidOrdinal {
                        ordinal: *ordinal,
                        entry_count: count,
                    });
                }
                validate_member_name(new_name)?;
                if actions.insert(*ordinal, Some(new_name.as_str())).is_some() {
                    return Err(ZipWriteError::DuplicateEdit { ordinal: *ordinal });
                }
                renamed += 1;
            }
        }
    }

    let mut members = Vec::with_capacity(count.saturating_sub(deleted));
    let mut surviving_names: HashSet<Vec<u8>> = HashSet::with_capacity(count);
    let mut renamed_targets: Vec<Vec<u8>> = Vec::with_capacity(renamed);

    for view in index.iter() {
        match actions.get(&view.ordinal) {
            Some(None) => continue,
            Some(Some(new_name)) => {
                let bytes = new_name.as_bytes().to_vec();
                renamed_targets.push(bytes.clone());
                members.push(PlannedMember {
                    source_ordinal: view.ordinal,
                    output_name: bytes,
                    force_utf8_flag: true,
                });
            }
            None => {
                surviving_names.insert(view.entry.name.to_vec());
                members.push(PlannedMember {
                    source_ordinal: view.ordinal,
                    output_name: view.entry.name.to_vec(),
                    force_utf8_flag: false,
                });
            }
        }
    }

    // Refuse rename collisions against unaffected members OR other rename targets.
    let mut seen_renamed: HashSet<Vec<u8>> = HashSet::with_capacity(renamed_targets.len());
    for target in renamed_targets {
        if surviving_names.contains(&target) || !seen_renamed.insert(target.clone()) {
            let name = String::from_utf8_lossy(&target).into_owned();
            return Err(ZipWriteError::NameCollision(name));
        }
    }

    Ok(EditPlan {
        members,
        deleted,
        renamed,
    })
}

#[derive(Clone, Debug, Default)]
struct CentralMeta {
    version_made_by: u16,
    internal_attrs: u16,
    external_attrs: u32,
    extra: Vec<u8>,
    comment: Vec<u8>,
}

/// Reads per-entry central-directory metadata (`version_made_by`, attributes,
/// extra fields, and entry comments) in archive order so rewrites preserve
/// metadata on unaffected entries and strip stale Unicode Path extra fields
/// (`0x7075`) on renamed entries.
fn read_central_metadata(
    source: &FileSource,
    entry_count: usize,
) -> Result<Vec<CentralMeta>, ZipWriteError> {
    let location = locate_directory(source)?;
    if entry_count == 0 {
        return Ok(Vec::new());
    }
    let dir_size = usize::try_from(location.size).map_err(|_| {
        ZipWriteError::Zip(ZipError::LimitExceeded(
            "central directory too large".into(),
        ))
    })?;
    let mut dir = vec![0u8; dir_size];
    read_exact_at(source, location.offset, &mut dir)
        .map_err(|err| ZipWriteError::Zip(ZipError::from_io(err, "central directory metadata")))?;

    let mut metas = Vec::with_capacity(entry_count);
    let mut pos = 0usize;
    for _ in 0..entry_count {
        if pos + 46 > dir.len() || &dir[pos..pos + 4] != b"PK\x01\x02" {
            return Err(ZipWriteError::Zip(ZipError::Corrupt(
                "central directory entry truncated while reading metadata",
            )));
        }
        let version_made_by = le16(&dir, pos + 4);
        let name_len = usize::from(le16(&dir, pos + 28));
        let extra_len = usize::from(le16(&dir, pos + 30));
        let comment_len = usize::from(le16(&dir, pos + 32));
        let internal_attrs = le16(&dir, pos + 36);
        let external_attrs = le32(&dir, pos + 38);
        let extra_start = pos + 46 + name_len;
        let comment_start = extra_start + extra_len;
        let next = comment_start + comment_len;
        if next > dir.len() {
            return Err(ZipWriteError::Zip(ZipError::Corrupt(
                "central directory variable fields overrun directory",
            )));
        }
        metas.push(CentralMeta {
            version_made_by,
            internal_attrs,
            external_attrs,
            extra: dir[extra_start..comment_start].to_vec(),
            comment: dir[comment_start..next].to_vec(),
        });
        pos = next;
    }
    Ok(metas)
}

/// Filters central-directory extra blocks: always strips old ZIP64 (`0x0001`,
/// which is recomputed from new offsets/sizes) and strips Info-ZIP Unicode Path
/// (`0x7075`) on renamed entries so it never contradicts the new name.
fn filter_extra_fields(raw: &[u8], strip_unicode_path: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut rest = raw;
    while rest.len() >= 4 {
        let id = le16(rest, 0);
        let len = usize::from(le16(rest, 2));
        let Some(block) = rest.get(..4 + len) else {
            break;
        };
        let drop_block =
            id == EXTRA_ZIP64_ID || (strip_unicode_path && id == EXTRA_INFOZIP_UNICODE_PATH_ID);
        if !drop_block {
            out.extend_from_slice(block);
        }
        rest = &rest[4 + len..];
    }
    out
}

struct ExpectedEntry {
    name: Vec<u8>,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
}

struct StagedRecord {
    name: Vec<u8>,
    version_made_by: u16,
    flags: u16,
    method: u16,
    dos_datetime: u32,
    crc32: u32,
    compressed: u64,
    uncompressed: u64,
    offset: u64,
    internal_attrs: u16,
    external_attrs: u32,
    preserved_extra: Vec<u8>,
    comment: Vec<u8>,
}

fn write_staged_archive(
    source: &FileSource,
    index: &ZipIndex,
    central_meta: &[CentralMeta],
    plan: &EditPlan,
    comment: &[u8],
    out: &mut File,
    source_perms: &fs::Permissions,
) -> Result<Vec<ExpectedEntry>, ZipWriteError> {
    out.seek(SeekFrom::Start(0))?;
    let mut records = Vec::with_capacity(plan.members.len());
    let mut expected = Vec::with_capacity(plan.members.len());
    let mut copy_buf = vec![0u8; COPY_CHUNK];

    for member in &plan.members {
        let view = index
            .get(member.source_ordinal)
            .expect("validated ordinal exists in index");
        let entry = view.entry;
        let meta = central_meta
            .get(member.source_ordinal)
            .cloned()
            .unwrap_or_default();
        // Validates local header, compression method, encryption and span bounds.
        let loc = index.locate_member(source, member.source_ordinal)?;

        // Clear bit 3 (data descriptor) because we write exact CRC & sizes in the local header.
        let mut flags = entry.flags & !(1 << 3);
        if member.force_utf8_flag {
            flags |= 1 << 11;
        }
        let offset = out.stream_position()?;
        let zip64 = entry.uncompressed_size >= ZIP32_LIMIT || entry.compressed_size >= ZIP32_LIMIT;
        let name_len = u16::try_from(member.output_name.len()).map_err(|_| {
            ZipWriteError::InvalidMemberName {
                name: String::from_utf8_lossy(&member.output_name).into_owned(),
                reason: "member name exceeds 65535 bytes",
            }
        })?;

        let mut header = Vec::with_capacity(30 + member.output_name.len() + 20);
        header.extend_from_slice(b"PK\x03\x04");
        header.extend_from_slice(&(if zip64 { 45_u16 } else { 20 }).to_le_bytes());
        header.extend_from_slice(&flags.to_le_bytes());
        header.extend_from_slice(&entry.method.to_le_bytes());
        header.extend_from_slice(&((entry.dos_datetime & 0xFFFF) as u16).to_le_bytes());
        header.extend_from_slice(&((entry.dos_datetime >> 16) as u16).to_le_bytes());
        header.extend_from_slice(&entry.crc32.to_le_bytes());
        let (local_comp, local_uncomp) = if zip64 {
            (u32::MAX, u32::MAX)
        } else {
            (
                narrow_u32(entry.compressed_size),
                narrow_u32(entry.uncompressed_size),
            )
        };
        header.extend_from_slice(&local_comp.to_le_bytes());
        header.extend_from_slice(&local_uncomp.to_le_bytes());
        header.extend_from_slice(&name_len.to_le_bytes());
        let extra_len: u16 = if zip64 { 20 } else { 0 };
        header.extend_from_slice(&extra_len.to_le_bytes());
        header.extend_from_slice(&member.output_name);
        if zip64 {
            header.extend_from_slice(&EXTRA_ZIP64_ID.to_le_bytes());
            header.extend_from_slice(&16_u16.to_le_bytes());
            header.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
            header.extend_from_slice(&entry.compressed_size.to_le_bytes());
        }
        out.write_all(&header)?;

        // Stream-copy raw compressed bytes verbatim from the source archive.
        let mut remaining = loc.compressed_size;
        let mut read_offset = loc.data_offset;
        while remaining > 0 {
            let take = usize::try_from(remaining).map_or(copy_buf.len(), |r| r.min(copy_buf.len()));
            read_exact_at(source, read_offset, &mut copy_buf[..take])
                .map_err(|err| ZipWriteError::Zip(ZipError::from_io(err, "member payload")))?;
            out.write_all(&copy_buf[..take])?;
            read_offset += take as u64;
            remaining -= take as u64;
        }

        let preserved_extra = filter_extra_fields(&meta.extra, member.force_utf8_flag);
        let version_made_by = if meta.version_made_by == 0 {
            45
        } else {
            meta.version_made_by
        };
        records.push(StagedRecord {
            name: member.output_name.clone(),
            version_made_by,
            flags,
            method: entry.method,
            dos_datetime: entry.dos_datetime,
            crc32: entry.crc32,
            compressed: entry.compressed_size,
            uncompressed: entry.uncompressed_size,
            offset,
            internal_attrs: meta.internal_attrs,
            external_attrs: meta.external_attrs,
            preserved_extra,
            comment: meta.comment,
        });
        expected.push(ExpectedEntry {
            name: member.output_name.clone(),
            method: entry.method,
            crc32: entry.crc32,
            compressed_size: entry.compressed_size,
            uncompressed_size: entry.uncompressed_size,
        });
    }

    write_directory_and_eocd(out, &records, comment)?;
    out.set_permissions(source_perms.clone())?;
    out.sync_all()?;
    Ok(expected)
}

fn write_directory_and_eocd(
    out: &mut File,
    records: &[StagedRecord],
    comment: &[u8],
) -> Result<(), ZipWriteError> {
    let dir_offset = out.stream_position()?;
    let mut directory = Vec::new();
    for record in records {
        write_central_entry(&mut directory, record)?;
    }
    out.write_all(&directory)?;

    let dir_size = directory.len() as u64;
    let count = records.len() as u64;
    let zip64 =
        count >= u64::from(u16::MAX) || dir_offset >= ZIP32_LIMIT || dir_size >= ZIP32_LIMIT;

    if zip64 {
        let record_offset = out.stream_position()?;
        let mut tail = Vec::with_capacity(76);
        tail.extend_from_slice(b"PK\x06\x06");
        tail.extend_from_slice(&44_u64.to_le_bytes());
        tail.extend_from_slice(&45_u16.to_le_bytes());
        tail.extend_from_slice(&45_u16.to_le_bytes());
        tail.extend_from_slice(&0_u32.to_le_bytes());
        tail.extend_from_slice(&0_u32.to_le_bytes());
        tail.extend_from_slice(&count.to_le_bytes());
        tail.extend_from_slice(&count.to_le_bytes());
        tail.extend_from_slice(&dir_size.to_le_bytes());
        tail.extend_from_slice(&dir_offset.to_le_bytes());
        tail.extend_from_slice(b"PK\x06\x07");
        tail.extend_from_slice(&0_u32.to_le_bytes());
        tail.extend_from_slice(&record_offset.to_le_bytes());
        tail.extend_from_slice(&1_u32.to_le_bytes());
        out.write_all(&tail)?;
    }

    let comment_len = u16::try_from(comment.len()).unwrap_or(u16::MAX);
    let trimmed_comment = &comment[..usize::from(comment_len)];
    let (shown_count, shown_size, shown_offset) = if zip64 {
        (u16::MAX, u32::MAX, u32::MAX)
    } else {
        (
            u16::try_from(count).unwrap_or(u16::MAX),
            narrow_u32(dir_size),
            narrow_u32(dir_offset),
        )
    };
    let mut eocd = Vec::with_capacity(22 + trimmed_comment.len());
    eocd.extend_from_slice(b"PK\x05\x06");
    eocd.extend_from_slice(&0_u16.to_le_bytes());
    eocd.extend_from_slice(&0_u16.to_le_bytes());
    eocd.extend_from_slice(&shown_count.to_le_bytes());
    eocd.extend_from_slice(&shown_count.to_le_bytes());
    eocd.extend_from_slice(&shown_size.to_le_bytes());
    eocd.extend_from_slice(&shown_offset.to_le_bytes());
    eocd.extend_from_slice(&comment_len.to_le_bytes());
    eocd.extend_from_slice(trimmed_comment);
    out.write_all(&eocd)?;
    Ok(())
}

fn write_central_entry(out: &mut Vec<u8>, record: &StagedRecord) -> Result<(), ZipWriteError> {
    let sizes_wide = record.compressed >= ZIP32_LIMIT || record.uncompressed >= ZIP32_LIMIT;
    let offset_wide = record.offset >= ZIP32_LIMIT;
    let mut extra = Vec::with_capacity(record.preserved_extra.len() + 28);
    if sizes_wide || offset_wide {
        let mut data = Vec::new();
        if sizes_wide {
            data.extend_from_slice(&record.uncompressed.to_le_bytes());
            data.extend_from_slice(&record.compressed.to_le_bytes());
        }
        if offset_wide {
            data.extend_from_slice(&record.offset.to_le_bytes());
        }
        extra.extend_from_slice(&EXTRA_ZIP64_ID.to_le_bytes());
        let data_len = u16::try_from(data.len())
            .map_err(|_| ZipWriteError::VerificationFailed("ZIP64 extra field too long".into()))?;
        extra.extend_from_slice(&data_len.to_le_bytes());
        extra.extend_from_slice(&data);
    }
    extra.extend_from_slice(&record.preserved_extra);
    let name_len = u16::try_from(record.name.len())
        .map_err(|_| ZipWriteError::VerificationFailed("member name too long".into()))?;
    let extra_len = u16::try_from(extra.len())
        .map_err(|_| ZipWriteError::VerificationFailed("extra field too long".into()))?;
    let comment_len = u16::try_from(record.comment.len())
        .map_err(|_| ZipWriteError::VerificationFailed("entry comment too long".into()))?;
    let (comp, uncomp) = if sizes_wide {
        (u32::MAX, u32::MAX)
    } else {
        (
            narrow_u32(record.compressed),
            narrow_u32(record.uncompressed),
        )
    };
    let offset = if offset_wide {
        u32::MAX
    } else {
        narrow_u32(record.offset)
    };

    out.extend_from_slice(b"PK\x01\x02");
    out.extend_from_slice(&record.version_made_by.to_le_bytes());
    out.extend_from_slice(
        &(if sizes_wide || offset_wide {
            45_u16
        } else {
            20
        })
        .to_le_bytes(),
    );
    out.extend_from_slice(&record.flags.to_le_bytes());
    out.extend_from_slice(&record.method.to_le_bytes());
    out.extend_from_slice(&((record.dos_datetime & 0xFFFF) as u16).to_le_bytes());
    out.extend_from_slice(&((record.dos_datetime >> 16) as u16).to_le_bytes());
    out.extend_from_slice(&record.crc32.to_le_bytes());
    out.extend_from_slice(&comp.to_le_bytes());
    out.extend_from_slice(&uncomp.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&extra_len.to_le_bytes());
    out.extend_from_slice(&comment_len.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // disk start
    out.extend_from_slice(&record.internal_attrs.to_le_bytes());
    out.extend_from_slice(&record.external_attrs.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&record.name);
    out.extend_from_slice(&extra);
    out.extend_from_slice(&record.comment);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct VerifyLimits {
    max_member_bytes: u64,
    max_total_bytes: u64,
    max_expansion_ratio: u64,
    ratio_min_bytes: u64,
}

impl VerifyLimits {
    const DEFAULT: Self = Self {
        max_member_bytes: MAX_VERIFY_MEMBER_BYTES,
        max_total_bytes: MAX_VERIFY_TOTAL_BYTES,
        max_expansion_ratio: MAX_VERIFY_EXPANSION_RATIO,
        ratio_min_bytes: VERIFY_RATIO_MIN_BYTES,
    };
}

/// Verifies an already-open ZIP archive fd's central directory and reads every
/// member to EOF under bounded output and expansion-ratio limits to confirm
/// decompression, exact uncompressed size, and CRC-32 without opening by path.
fn verify_archive_fd(
    file: &File,
    expected: Option<&[ExpectedEntry]>,
    limits: VerifyLimits,
) -> Result<(), ZipWriteError> {
    let source = FileSource::from_file(file.try_clone()?)?;
    let _ = locate_directory(&source)?;
    let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET)?;

    if let Some(expected) = expected {
        if index.len() != expected.len() {
            return Err(ZipWriteError::VerificationFailed(format!(
                "expected {} entries, found {}",
                expected.len(),
                index.len()
            )));
        }
        for (ordinal, want) in expected.iter().enumerate() {
            let got = index
                .get(ordinal)
                .expect("checked entry count matches")
                .entry;
            if got.name != want.name.as_slice()
                || got.method != want.method
                || got.crc32 != want.crc32
                || got.compressed_size != want.compressed_size
                || got.uncompressed_size != want.uncompressed_size
            {
                return Err(ZipWriteError::VerificationFailed(format!(
                    "entry {ordinal} metadata mismatch"
                )));
            }
        }
    }

    let mut scratch = vec![0u8; COPY_CHUNK];
    let mut total_read = 0u64;
    for ordinal in 0..index.len() {
        let entry = index
            .get(ordinal)
            .expect("ordinal within index bounds")
            .entry;
        check_member_verify_limits(
            ordinal,
            entry.uncompressed_size,
            entry.compressed_size,
            total_read.saturating_add(entry.uncompressed_size),
            limits,
        )?;
        let mut reader = index.open_member(&source, ordinal)?;
        let mut member_read = 0u64;
        loop {
            let n = reader
                .read(&mut scratch)
                .map_err(ZipError::from_member_io)?;
            if n == 0 {
                break;
            }
            member_read = member_read.saturating_add(n as u64);
            total_read = total_read.saturating_add(n as u64);
            check_member_verify_limits(
                ordinal,
                member_read,
                entry.compressed_size,
                total_read,
                limits,
            )?;
        }
    }
    Ok(())
}

fn check_member_verify_limits(
    ordinal: usize,
    member_bytes: u64,
    compressed_bytes: u64,
    total_bytes: u64,
    limits: VerifyLimits,
) -> Result<(), ZipWriteError> {
    if member_bytes > limits.max_member_bytes {
        return Err(ZipWriteError::VerificationFailed(format!(
            "entry {ordinal} inflated size {member_bytes} exceeds {}-byte verification cap",
            limits.max_member_bytes
        )));
    }
    if total_bytes > limits.max_total_bytes {
        return Err(ZipWriteError::VerificationFailed(format!(
            "archive inflated size {total_bytes} exceeds {}-byte verification cap",
            limits.max_total_bytes
        )));
    }
    if member_bytes > limits.ratio_min_bytes {
        let allowed = compressed_bytes
            .max(1)
            .saturating_mul(limits.max_expansion_ratio);
        if member_bytes > allowed {
            return Err(ZipWriteError::VerificationFailed(format!(
                "entry {ordinal} expansion ratio ({member_bytes} / {}) exceeds {}x verification cap",
                compressed_bytes.max(1),
                limits.max_expansion_ratio
            )));
        }
    }
    Ok(())
}

fn is_valid_regular_zip(path: &Path) -> bool {
    let Ok(file) = open_nofollow_regular(path) else {
        return false;
    };
    verify_archive_fd(&file, None, VerifyLimits::DEFAULT).is_ok()
}

fn read_archive_comment(source: &FileSource) -> Result<Vec<u8>, ZipWriteError> {
    let Some(len) = source.len() else {
        return Ok(Vec::new());
    };
    const EOCD_LEN: u64 = 22;
    const MAX_COMMENT: u64 = 0xFFFF;
    if len < EOCD_LEN {
        return Ok(Vec::new());
    }
    let window_len = len.min(EOCD_LEN + MAX_COMMENT);
    let window_start = len - window_len;
    let mut window = vec![0u8; usize::try_from(window_len).expect("window <= 64 KiB + 22")];
    read_exact_at(source, window_start, &mut window)
        .map_err(|err| ZipWriteError::Zip(ZipError::from_io(err, "archive comment")))?;
    let eocd_usize = 22usize;
    let found = (0..=window.len() - eocd_usize).rev().find(|&at| {
        window[at..at + 4] == *b"PK\x05\x06"
            && at + eocd_usize + usize::from(le16(&window, at + 20)) <= window.len()
    });
    let Some(at) = found else {
        return Ok(Vec::new());
    };
    let comment_len = usize::from(le16(&window, at + 20));
    Ok(window[at + eocd_usize..at + eocd_usize + comment_len].to_vec())
}

fn create_recovery_backup_from_fd(src: &mut File, backup_path: &Path) -> Result<(), ZipWriteError> {
    src.seek(SeekFrom::Start(0))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut dst = options.open(backup_path)?;
    if let Err(err) = io::copy(src, &mut dst).and_then(|_| dst.sync_all()) {
        drop(dst);
        let _ = fs::remove_file(backup_path);
        return Err(ZipWriteError::Io(err));
    }
    Ok(())
}

fn crc32_open_file(file: &mut File) -> io::Result<u32> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Hasher::new();
    let mut buf = vec![0u8; COPY_CHUNK];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(hasher.finalize())
}

fn split_archive_path(path: &Path) -> Result<(PathBuf, String), ZipWriteError> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ZipWriteError::InvalidArchivePath(path.to_path_buf()))?
        .to_owned();
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Ok((parent, file_name))
}

fn recovery_backup_path(parent: &Path, file_name: &str) -> PathBuf {
    parent.join(format!(".{file_name}{RECOVERY_SUFFIX}"))
}

fn stage_prefix_for(file_name: &str) -> String {
    format!(".{file_name}{STAGE_PREFIX}")
}

fn clean_stale_staging_files(parent: &Path, file_name: &str) -> Result<usize, ZipWriteError> {
    let prefix = stage_prefix_for(file_name);
    let mut removed = 0usize;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(STAGE_SUFFIX) {
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_file() && !meta.file_type().is_symlink() {
                fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
    }
    if removed > 0 {
        sync_dir(parent);
    }
    Ok(removed)
}

struct StageGuard {
    path: PathBuf,
    // Keep the `create_new` file descriptor open through writing, fsync,
    // permission matching, and full verification so the staged path is never
    // reopened by path.
    file: Option<File>,
    armed: bool,
}

impl StageGuard {
    fn create(parent: &Path, file_name: &str) -> Result<Self, ZipWriteError> {
        let pid = std::process::id();
        let prefix = stage_prefix_for(file_name);
        for _ in 0..64 {
            let serial = STAGE_SERIAL.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("{prefix}{pid}-{serial:016x}{STAGE_SUFFIX}"));
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        armed: true,
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(ZipWriteError::Io(err)),
            }
        }
        Err(ZipWriteError::Io(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate unique ZIP staging file",
        )))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn file(&self) -> Result<&File, ZipWriteError> {
        self.file
            .as_ref()
            .ok_or_else(|| ZipWriteError::VerificationFailed("staging handle closed".into()))
    }

    fn file_mut(&mut self) -> Result<&mut File, ZipWriteError> {
        self.file
            .as_mut()
            .ok_or_else(|| ZipWriteError::VerificationFailed("staging handle closed".into()))
    }

    fn verify_same_inode(&self) -> Result<bool, ZipWriteError> {
        let file = self.file()?;
        path_matches_open_file(&self.path, file)
    }

    fn close_handle(&mut self) {
        self.file.take();
    }

    fn disarm(mut self) {
        self.file.take();
        self.armed = false;
    }
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        self.file.take();
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn narrow_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn sync_dir(directory: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(directory) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = directory;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::{MemberSpec, Storage, Zip64, ZipBuilder};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let serial = STAGE_SERIAL.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "leafturn-zip-write-test-{label}-{}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_archive(path: &Path, entries: &[(&[u8], Storage, &[u8])], comment: &[u8]) {
        let file = File::create(path).unwrap();
        let mut builder = ZipBuilder::new(file);
        for &(name, storage, data) in entries {
            let spec = MemberSpec {
                storage,
                utf8_flag: true,
                ..MemberSpec::stored(name)
            };
            builder.add(spec, data).unwrap();
        }
        builder.finish(comment, Zip64::Auto).unwrap();
    }

    fn read_all_members(path: &Path) -> Vec<(String, Vec<u8>)> {
        let source = FileSource::open(path).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        index
            .iter()
            .map(|view| {
                let mut data = Vec::new();
                index
                    .open_member(&source, view.ordinal)
                    .unwrap()
                    .read_to_end(&mut data)
                    .unwrap();
                (String::from_utf8(view.entry.name.to_vec()).unwrap(), data)
            })
            .collect()
    }

    #[test]
    fn zip_write_access_is_disabled_by_default_and_requires_both_flags() {
        let dir = TempDir::new("disabled");
        let archive = dir.path().join("book.cbz");
        make_archive(&archive, &[(b"001.png", Storage::Stored, b"alpha")], b"");
        let before = fs::read(&archive).unwrap();

        for policy in [
            ZipWritePolicy::default(),
            ZipWritePolicy {
                system_file_write_access: true,
                zip_file_write_access: false,
            },
            ZipWritePolicy {
                system_file_write_access: false,
                zip_file_write_access: true,
            },
        ] {
            assert!(!policy.is_enabled());
            let err = delete_members(&archive, &[0], policy).unwrap_err();
            assert!(matches!(err, ZipWriteError::WriteAccessDisabled { .. }));
            let err = rename_member(&archive, 0, "002.png", policy).unwrap_err();
            assert!(matches!(err, ZipWriteError::WriteAccessDisabled { .. }));
        }
        assert_eq!(fs::read(&archive).unwrap(), before);
    }

    #[test]
    fn delete_and_rename_round_trip_preserves_unaffected_members_byte_for_byte() {
        let dir = TempDir::new("roundtrip");
        let archive = dir.path().join("manga.cbz");
        let deflated_payload = b"compressible page data repeated ".repeat(40);
        make_archive(
            &archive,
            &[
                (b"001.png", Storage::Stored, b"page-one-raw"),
                (b"002.png", Storage::Deflated, &deflated_payload),
                (b"003.png", Storage::Deflated, b"page-three-data"),
            ],
            b"archive-comment",
        );

        // Capture raw compressed bytes of unaffected member 002.png before mutation.
        let before_raw_002 = {
            let source = FileSource::open(&archive).unwrap();
            let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
            let loc = index.locate_member(&source, 1).unwrap();
            let mut raw = vec![0u8; usize::try_from(loc.compressed_size).unwrap()];
            read_exact_at(&source, loc.data_offset, &mut raw).unwrap();
            (loc.method, index.get(1).unwrap().entry.crc32, raw)
        };

        let summary = apply_edits(
            &archive,
            &[
                ZipEdit::Delete { ordinal: 0 },
                ZipEdit::Rename {
                    ordinal: 2,
                    new_name: "chapters/003_renamed.png".to_owned(),
                },
            ],
            ZipWritePolicy::enabled(),
        )
        .unwrap();

        assert_eq!(
            summary,
            ZipWriteSummary {
                entries_before: 3,
                entries_after: 2,
                deleted: 1,
                renamed: 1,
            }
        );

        let members = read_all_members(&archive);
        assert_eq!(
            members,
            vec![
                ("002.png".to_owned(), deflated_payload),
                (
                    "chapters/003_renamed.png".to_owned(),
                    b"page-three-data".to_vec()
                ),
            ]
        );

        // Verify unaffected 002.png kept identical compressed stream & CRC32 and archive comment survived.
        let source = FileSource::open(&archive).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        let loc = index.locate_member(&source, 0).unwrap();
        let mut after_raw_002 = vec![0u8; usize::try_from(loc.compressed_size).unwrap()];
        read_exact_at(&source, loc.data_offset, &mut after_raw_002).unwrap();
        assert_eq!(
            (loc.method, index.get(0).unwrap().entry.crc32, after_raw_002),
            before_raw_002
        );
        assert_eq!(read_archive_comment(&source).unwrap(), b"archive-comment");

        // No leftover staging or recovery siblings remain.
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name() != "manga.cbz")
            .collect();
        assert!(leftovers.is_empty(), "leftover files: {leftovers:?}");
    }

    #[test]
    fn traversal_collisions_and_symlinks_are_refused_without_touching_archive() {
        let dir = TempDir::new("safety");
        let archive = dir.path().join("safe.cbz");
        make_archive(
            &archive,
            &[
                (b"a.png", Storage::Stored, b"A"),
                (b"b.png", Storage::Stored, b"B"),
            ],
            b"",
        );
        let original = fs::read(&archive).unwrap();

        for bad in [
            "",
            "../escape.png",
            "dir/../escape.png",
            "./dot.png",
            "/abs.png",
            "dir\\win.png",
            "C:drive.png",
            "nul\0byte.png",
            "ctrl\nchar.png",
            "empty//seg.png",
            "trailing/",
        ] {
            let err = rename_member(&archive, 0, bad, ZipWritePolicy::enabled()).unwrap_err();
            assert!(
                matches!(err, ZipWriteError::InvalidMemberName { .. }),
                "{bad:?} gave {err:?}"
            );
        }

        // Collision with existing surviving member.
        let err = rename_member(&archive, 0, "b.png", ZipWritePolicy::enabled()).unwrap_err();
        assert!(matches!(err, ZipWriteError::NameCollision(_)));

        // Collision between two rename targets.
        let err = apply_edits(
            &archive,
            &[
                ZipEdit::Rename {
                    ordinal: 0,
                    new_name: "same.png".to_owned(),
                },
                ZipEdit::Rename {
                    ordinal: 1,
                    new_name: "same.png".to_owned(),
                },
            ],
            ZipWritePolicy::enabled(),
        )
        .unwrap_err();
        assert!(matches!(err, ZipWriteError::NameCollision(_)));

        // Symlink target refused.
        #[cfg(unix)]
        {
            let link = dir.path().join("alias.cbz");
            std::os::unix::fs::symlink(&archive, &link).unwrap();
            let err = delete_members(&link, &[0], ZipWritePolicy::enabled()).unwrap_err();
            assert!(matches!(err, ZipWriteError::SymlinkNotAllowed(_)));
        }

        assert_eq!(fs::read(&archive).unwrap(), original);
    }

    #[test]
    fn revision_conflict_aborts_cleanly_leaving_concurrently_modified_archive_untouched() {
        let dir = TempDir::new("conflict");
        let archive = dir.path().join("race.cbz");
        make_archive(
            &archive,
            &[
                (b"1.png", Storage::Stored, b"old-1"),
                (b"2.png", Storage::Stored, b"old-2"),
            ],
            b"",
        );

        let concurrent_bytes = {
            let concurrent_path = dir.path().join("concurrent.cbz");
            make_archive(
                &concurrent_path,
                &[
                    (b"1.png", Storage::Stored, b"new-1"),
                    (b"2.png", Storage::Stored, b"new-2"),
                ],
                b"",
            );
            let bytes = fs::read(&concurrent_path).unwrap();
            fs::remove_file(&concurrent_path).unwrap();
            bytes
        };

        let err = apply_edits_with_hook(
            &archive,
            &[ZipEdit::Delete { ordinal: 0 }],
            ZipWritePolicy::enabled(),
            || {
                // Simulate another process updating the archive with same-size bytes mid-staging.
                fs::write(&archive, &concurrent_bytes).unwrap();
            },
        )
        .unwrap_err();

        assert!(matches!(err, ZipWriteError::RevisionConflict));
        assert_eq!(fs::read(&archive).unwrap(), concurrent_bytes);

        // Ensure staging file was cleaned up and no recovery backup was left behind.
        let siblings: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name() != "race.cbz")
            .collect();
        assert!(siblings.is_empty(), "leftover siblings: {siblings:?}");
    }

    #[test]
    fn crash_recovery_restores_missing_or_corrupt_target_and_cleans_completed_swaps() {
        let dir = TempDir::new("recovery");
        let archive = dir.path().join("book.cbz");
        make_archive(
            &archive,
            &[(b"p1.png", Storage::Stored, b"intact-original")],
            b"",
        );
        let original = fs::read(&archive).unwrap();

        let backup = recovery_backup_path(dir.path(), "book.cbz");
        let stale_stage = dir.path().join(format!(
            "{}1234-0000000000000001{STAGE_SUFFIX}",
            stage_prefix_for("book.cbz")
        ));

        // Case 1: Crash left target missing with a valid recovery backup and stale staging file.
        fs::write(&backup, &original).unwrap();
        fs::write(&stale_stage, b"partial-stage").unwrap();
        fs::remove_file(&archive).unwrap();

        // New writes refuse while recovery is pending.
        let pending = delete_members(&archive, &[0], ZipWritePolicy::enabled()).unwrap_err();
        assert!(matches!(pending, ZipWriteError::RecoveryPending(_)));

        let outcome = recover_zip_write(&archive).unwrap();
        assert_eq!(
            outcome,
            RecoveryOutcome::RestoredFromBackup {
                stale_staging_removed: 1,
            }
        );
        assert_eq!(fs::read(&archive).unwrap(), original);
        assert!(!backup.exists());
        assert!(!stale_stage.exists());

        // Case 2: Crash left target truncated/corrupt with valid recovery backup.
        fs::write(&backup, &original).unwrap();
        fs::write(&archive, b"PK\x03\x04truncated").unwrap();
        let outcome = recover_zip_write(&archive).unwrap();
        assert_eq!(
            outcome,
            RecoveryOutcome::RestoredFromBackup {
                stale_staging_removed: 0,
            }
        );
        assert_eq!(fs::read(&archive).unwrap(), original);

        // Case 3: Crash happened right after swap succeeded before removing recovery backup.
        let updated = dir.path().join("updated.cbz");
        make_archive(
            &updated,
            &[(b"p2.png", Storage::Stored, b"swapped-new")],
            b"",
        );
        let updated_bytes = fs::read(&updated).unwrap();
        fs::remove_file(&updated).unwrap();
        fs::write(&archive, &updated_bytes).unwrap();
        fs::write(&backup, &original).unwrap();

        let outcome = recover_zip_write(&archive).unwrap();
        assert_eq!(
            outcome,
            RecoveryOutcome::CleanedAfterCompletedSwap {
                stale_staging_removed: 0,
            }
        );
        assert_eq!(fs::read(&archive).unwrap(), updated_bytes);
        assert!(!backup.exists());
        assert_eq!(
            recover_zip_write(&archive).unwrap(),
            RecoveryOutcome::NothingToRecover
        );
    }

    #[test]
    fn name_helpers_delete_and_rename_unambiguous_members() {
        let dir = TempDir::new("by-name");
        let archive = dir.path().join("named.cbz");
        make_archive(
            &archive,
            &[
                (b"cover.png", Storage::Stored, b"cover"),
                (b"p1.png", Storage::Stored, b"one"),
            ],
            b"",
        );
        rename_member_by_name(&archive, "p1.png", "001.png", ZipWritePolicy::enabled()).unwrap();
        delete_member_by_name(&archive, "cover.png", ZipWritePolicy::enabled()).unwrap();
        assert_eq!(
            read_all_members(&archive),
            vec![("001.png".to_owned(), b"one".to_vec())]
        );

        assert!(matches!(
            delete_member_by_name(&archive, "missing.png", ZipWritePolicy::enabled()),
            Err(ZipWriteError::MemberNotFound(_))
        ));
        assert!(matches!(
            delete_members(&archive, &[99], ZipWritePolicy::enabled()),
            Err(ZipWriteError::InvalidOrdinal { .. })
        ));
        assert!(matches!(
            apply_edits(
                &archive,
                &[
                    ZipEdit::Delete { ordinal: 0 },
                    ZipEdit::Delete { ordinal: 0 }
                ],
                ZipWritePolicy::enabled()
            ),
            Err(ZipWriteError::DuplicateEdit { ordinal: 0 })
        ));
        assert!(matches!(
            delete_members(dir.path(), &[0], ZipWritePolicy::enabled()),
            Err(ZipWriteError::NotRegularFile(_))
        ));

        // Duplicate member names are flagged as ambiguous when addressed by name.
        let dup_archive = dir.path().join("dup.cbz");
        make_archive(
            &dup_archive,
            &[
                (b"same.png", Storage::Stored, b"1"),
                (b"same.png", Storage::Stored, b"2"),
            ],
            b"",
        );
        assert!(matches!(
            delete_member_by_name(&dup_archive, "same.png", ZipWritePolicy::enabled()),
            Err(ZipWriteError::AmbiguousMemberName(_))
        ));

        // Data-descriptor source entries rewrite cleanly with exact local header CRCs.
        let dd_archive = dir.path().join("dd.cbz");
        {
            let file = File::create(&dd_archive).unwrap();
            let mut builder = ZipBuilder::new(file);
            builder
                .add(
                    MemberSpec {
                        data_descriptor: true,
                        storage: Storage::Deflated,
                        utf8_flag: true,
                        ..MemberSpec::stored(b"a.png")
                    },
                    b"data-descriptor-payload",
                )
                .unwrap();
            builder.finish(b"", Zip64::Auto).unwrap();
        }
        rename_member(&dd_archive, 0, "b.png", ZipWritePolicy::enabled()).unwrap();
        assert_eq!(
            read_all_members(&dd_archive),
            vec![("b.png".to_owned(), b"data-descriptor-payload".to_vec())]
        );

        // Stale staging cleanup without a recovery backup returns CleanedStaleStaging.
        let stale = dir.path().join(format!(
            "{}999-0000000000000001{STAGE_SUFFIX}",
            stage_prefix_for("dd.cbz")
        ));
        fs::write(&stale, b"stale").unwrap();
        assert_eq!(
            recover_zip_write(&dd_archive).unwrap(),
            RecoveryOutcome::CleanedStaleStaging { removed: 1 }
        );

        // Exercise Display and Error::source across ZipWriteError variants.
        let errors: Vec<ZipWriteError> = vec![
            ZipWriteError::WriteAccessDisabled {
                system_enabled: false,
                zip_enabled: false,
            },
            ZipWriteError::SymlinkNotAllowed(PathBuf::from("a")),
            ZipWriteError::NotRegularFile(PathBuf::from("a")),
            ZipWriteError::InvalidArchivePath(PathBuf::from("")),
            ZipWriteError::InvalidMemberName {
                name: "../x".into(),
                reason: "traversal",
            },
            ZipWriteError::InvalidOrdinal {
                ordinal: 2,
                entry_count: 1,
            },
            ZipWriteError::DuplicateEdit { ordinal: 0 },
            ZipWriteError::MemberNotFound("x".into()),
            ZipWriteError::AmbiguousMemberName("x".into()),
            ZipWriteError::NameCollision("x".into()),
            ZipWriteError::RevisionConflict,
            ZipWriteError::RecoveryPending(PathBuf::from("b")),
            ZipWriteError::Zip(ZipError::NotZip),
            ZipWriteError::VerificationFailed("mismatch".into()),
            ZipWriteError::Io(io::Error::other("io")),
        ];
        for err in &errors {
            assert!(!err.to_string().is_empty());
        }
        assert!(Error::source(&errors[12]).is_some());
        assert!(Error::source(&errors[14]).is_some());
        assert!(Error::source(&errors[0]).is_none());
    }

    #[test]
    fn concurrent_replacement_during_backup_window_aborts_with_revision_conflict() {
        let dir = TempDir::new("backup-window");
        let archive = dir.path().join("book.cbz");
        make_archive(
            &archive,
            &[
                (b"1.png", Storage::Stored, b"orig-1"),
                (b"2.png", Storage::Stored, b"orig-2"),
            ],
            b"",
        );
        let replacement = dir.path().join("replacement.cbz");
        make_archive(
            &replacement,
            &[(b"fresh.png", Storage::Stored, b"concurrent-winner")],
            b"",
        );
        let replacement_bytes = fs::read(&replacement).unwrap();

        let err = apply_edits_with_hooks(
            &archive,
            &[ZipEdit::Delete { ordinal: 0 }],
            ZipWritePolicy::enabled(),
            || {},
            || {
                // Atomically swap a brand-new inode into `archive` after the
                // backup was created and before our final rename.
                fs::rename(&replacement, &archive).unwrap();
            },
        )
        .unwrap_err();
        assert!(matches!(err, ZipWriteError::RevisionConflict));
        assert_eq!(fs::read(&archive).unwrap(), replacement_bytes);
        // Recovery backup and staging files were cleaned up cleanly.
        assert!(!recovery_backup_path(dir.path(), "book.cbz").exists());
    }

    #[cfg(unix)]
    #[test]
    fn recover_zip_write_refuses_symlinked_recovery_backup() {
        let dir = TempDir::new("symlink-recovery");
        let archive = dir.path().join("target.cbz");
        let victim = dir.path().join("victim.cbz");
        make_archive(&victim, &[(b"v.png", Storage::Stored, b"victim")], b"");
        let victim_bytes = fs::read(&victim).unwrap();

        let backup = recovery_backup_path(dir.path(), "target.cbz");
        std::os::unix::fs::symlink(&victim, &backup).unwrap();

        let err = recover_zip_write(&archive).unwrap_err();
        assert!(matches!(err, ZipWriteError::SymlinkNotAllowed(_)));
        assert!(!archive.exists());
        assert_eq!(fs::read(&victim).unwrap(), victim_bytes);
    }

    #[cfg(unix)]
    #[test]
    fn staging_guard_detects_symlink_swap_on_open_stage_handle() {
        let dir = TempDir::new("stage-swap");
        let victim = dir.path().join("victim.txt");
        fs::write(&victim, b"untouched").unwrap();

        let guard = StageGuard::create(dir.path(), "book.cbz").unwrap();
        assert!(guard.verify_same_inode().unwrap());
        let stage_path = guard.path().to_path_buf();
        fs::remove_file(&stage_path).unwrap();
        std::os::unix::fs::symlink(&victim, &stage_path).unwrap();
        assert!(!guard.verify_same_inode().unwrap());
        drop(guard);
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    }

    #[test]
    fn deflate_bomb_and_verify_caps_are_rejected() {
        let dir = TempDir::new("deflate-bomb");
        let bomb = dir.path().join("bomb.cbz");
        // 2 MiB of zeros deflates to ~2 KiB -> >1000x expansion ratio (> 100x cap).
        let zeros = vec![0u8; 2 * 1024 * 1024];
        make_archive(
            &bomb,
            &[
                (b"keep.png", Storage::Stored, b"ok"),
                (b"bomb.bin", Storage::Deflated, &zeros),
            ],
            b"",
        );
        assert!(!is_valid_regular_zip(&bomb));
        let err = delete_members(&bomb, &[0], ZipWritePolicy::enabled()).unwrap_err();
        assert!(
            matches!(err, ZipWriteError::VerificationFailed(_)),
            "expected VerificationFailed, got {err:?}"
        );

        // Also test tight member/total caps directly on a normal archive.
        let small = dir.path().join("small.cbz");
        make_archive(&small, &[(b"a.bin", Storage::Stored, &[1u8; 256])], b"");
        let file = open_nofollow_regular(&small).unwrap();
        let member_err = verify_archive_fd(
            &file,
            None,
            VerifyLimits {
                max_member_bytes: 128,
                max_total_bytes: 1024,
                max_expansion_ratio: 100,
                ratio_min_bytes: 1024,
            },
        )
        .unwrap_err();
        assert!(matches!(member_err, ZipWriteError::VerificationFailed(_)));
        let total_err = verify_archive_fd(
            &file,
            None,
            VerifyLimits {
                max_member_bytes: 1024,
                max_total_bytes: 128,
                max_expansion_ratio: 100,
                ratio_min_bytes: 1024,
            },
        )
        .unwrap_err();
        assert!(matches!(total_err, ZipWriteError::VerificationFailed(_)));
    }

    #[test]
    fn central_metadata_extra_fields_and_zip64_are_handled_correctly() {
        let dir = TempDir::new("central-meta");
        let archive = dir.path().join("meta.cbz");

        // Build a valid two-entry ZIP manually with custom external_attrs,
        // 0x5455 timestamp extra field, and 0x7075 Info-ZIP Unicode Path extra field.
        let build_extra = |unicode_name: &[u8]| {
            let mut extra = Vec::new();
            // 0x5455 extended timestamp (5 bytes payload)
            extra.extend_from_slice(&0x5455_u16.to_le_bytes());
            extra.extend_from_slice(&5_u16.to_le_bytes());
            extra.extend_from_slice(&[1, 0x10, 0x20, 0x30, 0x40]);
            // 0x7075 Info-ZIP Unicode Path (1 byte version + 4 byte crc + utf8 name)
            let payload_len = u16::try_from(5 + unicode_name.len()).unwrap();
            extra.extend_from_slice(&EXTRA_INFOZIP_UNICODE_PATH_ID.to_le_bytes());
            extra.extend_from_slice(&payload_len.to_le_bytes());
            extra.push(1);
            extra.extend_from_slice(&0x1234_5678_u32.to_le_bytes());
            extra.extend_from_slice(unicode_name);
            extra
        };

        struct MetaSpec<'a> {
            name: &'a [u8],
            data: &'a [u8],
            ext_attrs: u32,
            entry_comment: &'a [u8],
        }

        let mut bytes = Vec::new();
        let entries_spec = [
            MetaSpec {
                name: b"keep.png",
                data: b"KEEP",
                ext_attrs: 0x81A4_0000,
                entry_comment: b"keep-comment",
            },
            MetaSpec {
                name: b"old.png",
                data: b"RENAME",
                ext_attrs: 0x81ED_0000,
                entry_comment: b"rename-comment",
            },
        ];
        let mut records = Vec::new();
        for MetaSpec {
            name,
            data,
            ext_attrs,
            entry_comment,
        } in entries_spec
        {
            let offset = bytes.len() as u64;
            let mut h = Hasher::new();
            h.update(data);
            let crc = h.finalize();
            bytes.extend_from_slice(b"PK\x03\x04");
            bytes.extend_from_slice(&20_u16.to_le_bytes());
            bytes.extend_from_slice(&0_u16.to_le_bytes());
            bytes.extend_from_slice(&0_u16.to_le_bytes());
            bytes.extend_from_slice(&0_u32.to_le_bytes());
            bytes.extend_from_slice(&crc.to_le_bytes());
            bytes.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
            bytes.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
            bytes.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
            bytes.extend_from_slice(&0_u16.to_le_bytes());
            bytes.extend_from_slice(name);
            bytes.extend_from_slice(data);
            records.push(StagedRecord {
                name: name.to_vec(),
                version_made_by: (3 << 8) | 45,
                flags: 0,
                method: 0,
                dos_datetime: 0,
                crc32: crc,
                compressed: data.len() as u64,
                uncompressed: data.len() as u64,
                offset,
                internal_attrs: 1,
                external_attrs: ext_attrs,
                preserved_extra: build_extra(name),
                comment: entry_comment.to_vec(),
            });
        }
        let mut file = File::create(&archive).unwrap();
        file.write_all(&bytes).unwrap();
        write_directory_and_eocd(&mut file, &records, b"").unwrap();
        drop(file);

        // Rename entry 1; leave entry 0 untouched.
        rename_member(&archive, 1, "new.png", ZipWritePolicy::enabled()).unwrap();

        let src = FileSource::open(&archive).unwrap();
        let idx = ZipIndex::open(&src, DEFAULT_INDEX_BUDGET).unwrap();
        let metas = read_central_metadata(&src, idx.len()).unwrap();
        assert_eq!(metas.len(), 2);

        // Entry 0 (unaffected) preserved external_attrs, comment, 0x5455 AND 0x7075.
        assert_eq!(metas[0].external_attrs, 0x81A4_0000);
        assert_eq!(metas[0].comment, b"keep-comment");
        assert!(
            metas[0]
                .extra
                .windows(2)
                .any(|w| w == 0x5455_u16.to_le_bytes())
        );
        assert!(
            metas[0]
                .extra
                .windows(2)
                .any(|w| w == EXTRA_INFOZIP_UNICODE_PATH_ID.to_le_bytes())
        );

        // Entry 1 (renamed) preserved external_attrs, comment and 0x5455, and stripped stale 0x7075.
        assert_eq!(metas[1].external_attrs, 0x81ED_0000);
        assert_eq!(metas[1].comment, b"rename-comment");
        assert!(
            metas[1]
                .extra
                .windows(2)
                .any(|w| w == 0x5455_u16.to_le_bytes())
        );
        assert!(
            !metas[1]
                .extra
                .windows(2)
                .any(|w| w == EXTRA_INFOZIP_UNICODE_PATH_ID.to_le_bytes())
        );

        // Forced ZIP64 input rewrites cleanly and drops redundant ZIP64 extra on narrow rewrite.
        let z64_path = dir.path().join("z64.cbz");
        {
            let file = File::create(&z64_path).unwrap();
            let mut builder = ZipBuilder::new(file);
            builder
                .add(
                    MemberSpec {
                        zip64: Zip64::Always,
                        utf8_flag: true,
                        ..MemberSpec::stored(b"p1.png")
                    },
                    b"z64-one",
                )
                .unwrap();
            builder
                .add(
                    MemberSpec {
                        zip64: Zip64::Always,
                        utf8_flag: true,
                        ..MemberSpec::stored(b"p2.png")
                    },
                    b"z64-two",
                )
                .unwrap();
            builder.finish(b"", Zip64::Always).unwrap();
        }
        delete_members(&z64_path, &[0], ZipWritePolicy::enabled()).unwrap();
        assert_eq!(
            read_all_members(&z64_path),
            vec![("p2.png".to_owned(), b"z64-two".to_vec())]
        );
    }
}
