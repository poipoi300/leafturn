//! Lock files kept in a profile, which may be a directory other users can
//! write to, so that one process of this user at a time changes what they
//! guard.
//!
//! A user who can open one of them can hold it, and stall every process that
//! takes it, so only this user may. A new file is created `0600`, and one
//! that belongs to another user is refused, as that user can open it
//! whenever they like.
//!
//! Another user may plant a link at any of these names. The open refuses a
//! symlink there, and on Windows any other link to a name elsewhere, such as
//! a junction, so nothing is made or locked where one points. Only the last
//! part of the path is not followed: the profile directory is where its user
//! put it.
//!
//! On Unix, a file an earlier build or a loose umask left open to others is
//! never changed. Its name may be a hard link planted there to a file of this
//! user's elsewhere, and no look at the name rules that out: another user
//! can take a link away and put it back between the look and the change.
//! Instead, once that file is locked, so no other session holds it, a new
//! private file, locked already, takes its name. Whatever the name led to
//! keeps its mode, and a descriptor someone else holds is left on a file no
//! one locks again.
//!
//! So a process that waited on the old file does not hold it beside the new
//! one, every lock checks that the name still leads to the file it locked,
//! and opens the name again when it does not.
//!
//! Only a wait on a private file blocks until the lock is free, as only
//! this user can hold it. Someone else may hold a file others can open, and
//! keep holding it after it is replaced, so a wait on one tries the name
//! again and again, which finds a replacement, and gives up with
//! [`LockFileError::Busy`] after [`PATIENCE`]. On a filesystem without
//! Unix modes, such as FAT, every file has the mode its mount gives, usually
//! one open to others, and a wait there is then bounded.
//!
//! Windows has no mode to read: its access lists decide who may open a
//! file. A lock there never replaces the file, and waits as long as the lock
//! is held. It refuses a symlink or a junction, and a hard link too: a lock
//! on Windows stops other programs reading and writing the file, so one
//! planted at the name would lock a file elsewhere. The file is opened so
//! that no name of it can be removed or renamed while it is open, so none
//! can be taken away between the open and the count of its names. It also
//! refuses a file whose owner, read from its security descriptor, is
//! another user. Owners mean nothing on a volume without access lists, such
//! as FAT, or on a network share, which names its own accounts, so neither
//! is checked for one.

use std::{
    fs::{self, File, OpenOptions},
    io,
    ops::ControlFlow,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt as _;

#[cfg(windows)]
mod windows;
#[cfg(unix)]
use std::{
    ffi::OsString,
    fs::Metadata,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
};

#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

/// `O_NOFOLLOW`: the kernel's `asm-generic` value, with each architecture
/// that differs named beside it (`uapi/asm/fcntl.h`). A test checks it
/// against the running kernel.
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k"
    )
))]
pub(crate) const O_NOFOLLOW: std::ffi::c_int = 0o100_000;
#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k"
    ))
))]
pub(crate) const O_NOFOLLOW: std::ffi::c_int = 0o400_000;

/// `O_NOFOLLOW` in `sys/fcntl.h` on macOS and the BSDs.
#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const O_NOFOLLOW: std::ffi::c_int = 0x100;

#[cfg(not(any(
    target_os = "linux",
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    windows
)))]
compile_error!("lock files need a way to open a file without following a symlink here");

/// How many times a lock is taken again because the name moved to another
/// file meanwhile. Each file is replaced at most once, as its replacement is
/// private, so only someone replacing it over and over runs out.
const ATTEMPTS: usize = 16;

/// How long [`lock_private`] tries a file others can open before it gives
/// up. A process of this user holds a lock file for one save, or at most
/// one import; longer, someone else is likely holding it.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// The first and the longest pause between two tries of a file others can
/// open.
const FIRST_PAUSE: Duration = Duration::from_millis(10);
const LAST_PAUSE: Duration = Duration::from_millis(250);

/// The user a lock file must belong to: on Unix the effective user, who owns
/// every file this process makes, and on Windows the user or the default
/// owner of this process's token.
#[derive(Clone, Copy, Debug)]
pub(crate) struct User {
    #[cfg(unix)]
    id: u32,
    #[cfg(windows)]
    owners: windows::Owners,
}

impl User {
    /// The user this process runs as.
    pub(crate) fn current() -> Self {
        Self {
            #[cfg(unix)]
            id: euid(),
            #[cfg(windows)]
            owners: windows::Owners::Token,
        }
    }

    /// Whether this user owns the file `metadata` describes.
    #[cfg(unix)]
    fn owns(self, metadata: &Metadata) -> bool {
        metadata.uid() == self.id
    }
}

#[cfg(test)]
impl User {
    /// Another user, as far as the ownership checks can tell: making a file
    /// another user owns takes root, or on Windows a privilege.
    pub(crate) fn someone_else() -> Self {
        Self {
            #[cfg(unix)]
            id: euid().wrapping_add(1),
            #[cfg(windows)]
            owners: windows::Owners::Nobody,
        }
    }
}

// `uid_t` is `unsigned int` on Linux, macOS and the BSDs.
#[cfg(unix)]
unsafe extern "C" {
    safe fn geteuid() -> u32;
}

/// The effective user ID: the owner of every file this process makes, and
/// the only user whose lock and socket it trusts.
#[cfg(unix)]
pub(crate) fn euid() -> u32 {
    geteuid()
}

/// Why a lock file could not be locked for this user alone. Each names the
/// file, and the ones its user can clear say how.
#[derive(Debug, thiserror::Error)]
pub enum LockFileError {
    /// The file could not be opened or replaced.
    #[error("cannot open the lock file {}: {source}", path.display())]
    Io {
        /// The lock file.
        path: PathBuf,
        /// The system's answer.
        #[source]
        source: io::Error,
    },
    /// The file is open, and the system would not lock it.
    #[error("cannot lock {}: {source}", path.display())]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// The system's answer.
        #[source]
        source: io::Error,
    },
    /// A symlink, or on Windows another link such as a junction, stands at
    /// the path, and the open refused to follow it. Or, on Windows, the file
    /// has another name, a hard link, and locking it would lock the file
    /// under that name too.
    #[error(
        "{} is a symbolic link or a hard link, which Leafturn does not lock. Remove the link \
         (not the file it leads to) and retry",
        path.display()
    )]
    Link {
        /// The link.
        path: PathBuf,
    },
    /// Another user owns the file, so they could hold it whenever they
    /// liked. Neither a Windows volume without access lists nor a network
    /// share is checked.
    #[error(
        "{} belongs to another user, who could hold it and stall Leafturn. If an elevated \
         Leafturn launch, or another computer that used this profile, left it, close all \
         Leafturn instances using this profile. Remove the file, or ask an administrator to, \
         and retry",
        path.display()
    )]
    Foreign {
        /// The lock file.
        path: PathBuf,
    },
    /// Others can open the file, and it stayed locked for all of
    /// [`PATIENCE`].
    #[error(
        "{} stayed locked, and other users can open it, so one of them may be holding it. \
         Close other Leafturn sessions using this profile and retry. If none is running, \
         remove the file and retry",
        path.display()
    )]
    Busy {
        /// The lock file.
        path: PathBuf,
    },
}

impl From<LockFileError> for io::Error {
    /// Keeps the whole message, path and all, under the kind that fits it.
    fn from(error: LockFileError) -> Self {
        let kind = match &error {
            LockFileError::Io { source, .. } | LockFileError::Lock { source, .. } => source.kind(),
            LockFileError::Link { .. } | LockFileError::Foreign { .. } => {
                io::ErrorKind::PermissionDenied
            }
            LockFileError::Busy { .. } => io::ErrorKind::WouldBlock,
        };
        Self::new(kind, error)
    }
}

/// Opens the lock file at `path`, or creates it so only this user may open
/// it, and waits for its lock: until it is free on a private file, and up to
/// [`PATIENCE`] on one others can open. The open refuses a symlink at
/// `path`, and on Windows a junction or a hard link.
///
/// # Errors
///
/// The file is a link or another user's, cannot be opened, locked or
/// replaced, or, open to others, stayed locked.
pub fn lock_private(path: &Path) -> Result<File, LockFileError> {
    lock_private_as(path, User::current(), PATIENCE)
}

/// [`lock_private`] without waiting: `None` when someone else holds the
/// lock. A file they hold is left as it is, open to others or not.
///
/// # Errors
///
/// The file is a link or another user's, or cannot be opened, locked or
/// replaced.
pub fn try_lock_private(path: &Path) -> Result<Option<File>, LockFileError> {
    try_lock_private_as(path, User::current())
}

/// [`lock_private`] for `user`, giving up on a file others can open after
/// `patience`.
pub(crate) fn lock_private_as(
    path: &Path,
    user: User,
    patience: Duration,
) -> Result<File, LockFileError> {
    let deadline = Instant::now() + patience;
    let mut pause = FIRST_PAUSE;
    retry(path, || {
        loop {
            let file = open(path, user)?;
            if only_this_user_opens(&file).map_err(io_error(path))? {
                file.lock().map_err(lock_error(path))?;
                return settle(path, file);
            }
            match file.try_lock() {
                Ok(()) => return settle(path, file),
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(source)) => return Err(lock_error(path)(source)),
            }
            // Opening the name again on the next try finds the private file
            // a process of this user may put in its place.
            drop(file);
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LockFileError::Busy {
                    path: path.to_owned(),
                });
            }
            thread::sleep(pause.min(left));
            pause = (pause * 2).min(LAST_PAUSE);
        }
    })
}

/// [`try_lock_private`] for `user`.
pub(crate) fn try_lock_private_as(path: &Path, user: User) -> Result<Option<File>, LockFileError> {
    retry(path, || {
        let file = open(path, user)?;
        match file.try_lock() {
            Ok(()) => Ok(settle(path, file)?.map_break(Some)),
            Err(fs::TryLockError::WouldBlock) => Ok(ControlFlow::Break(None)),
            Err(fs::TryLockError::Error(source)) => Err(lock_error(path)(source)),
        }
    })
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> LockFileError {
    move |source| LockFileError::Io {
        path: path.to_owned(),
        source,
    }
}

fn lock_error(path: &Path) -> impl FnOnce(io::Error) -> LockFileError {
    move |source| LockFileError::Lock {
        path: path.to_owned(),
        source,
    }
}

/// Makes `attempt` on the file at `path` until one breaks with a result.
fn retry<T>(
    path: &Path,
    mut attempt: impl FnMut() -> Result<ControlFlow<T>, LockFileError>,
) -> Result<T, LockFileError> {
    for _ in 0..ATTEMPTS {
        if let ControlFlow::Break(done) = attempt()? {
            return Ok(done);
        }
    }
    Err(io_error(path)(io::Error::other(
        "the file was replaced each time it was locked",
    )))
}

/// Whether only this user can have opened `file`, which it owns, so no one
/// else can hold it however long a wait for it lasts. A file is never made
/// more private, so no one else opened it earlier either. Windows decides
/// with access lists, which are not read: a wait there blocks until the
/// lock is free.
#[cfg_attr(
    not(unix),
    expect(
        clippy::unnecessary_wraps,
        reason = "matches the Unix check, which reads the file"
    )
)]
#[cfg_attr(
    not(unix),
    expect(unused_variables, reason = "only Unix reads the mode")
)]
fn only_this_user_opens(file: &File) -> io::Result<bool> {
    #[cfg(unix)]
    let private = file.metadata()?.mode() & 0o077 == 0;
    #[cfg(not(unix))]
    let private = true;
    Ok(private)
}

/// Opens the lock file at `path`, or creates it private, refusing a symlink
/// at `path`, on Windows a hard link, and a file that another user owns.
fn open(path: &Path, user: User) -> Result<File, LockFileError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(O_NOFOLLOW);
    // Opens a link itself, never what it points to, so it can be refused,
    // and keeps every name of the file while it is open, so a planted hard
    // link cannot be taken away to hide it once the file is open.
    #[cfg(windows)]
    options
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    let file = options
        .open(path)
        .map_err(|error| refusal(path, user, error))?;
    let metadata = file.metadata().map_err(io_error(path))?;
    // A link to a name elsewhere: a symlink or a junction, or a name the
    // file shares with another. A reparse point of another kind, such as a
    // cloud file's placeholder, is the file itself, and only its lock is
    // used.
    #[cfg(windows)]
    if metadata.is_symlink() || windows::names(&file).map_err(io_error(path))? > 1 {
        return Err(LockFileError::Link {
            path: path.to_owned(),
        });
    }
    #[cfg(windows)]
    if !windows::owned_by(&file, user.owners).map_err(io_error(path))? {
        return Err(LockFileError::Foreign {
            path: path.to_owned(),
        });
    }
    #[cfg(unix)]
    if !user.owns(&metadata) {
        return Err(LockFileError::Foreign {
            path: path.to_owned(),
        });
    }
    Ok(file)
}

/// Why opening `path` for `user` failed with `error`.
#[cfg_attr(
    not(unix),
    expect(unused_variables, reason = "only Unix checks the owner")
)]
fn refusal(path: &Path, user: User, error: io::Error) -> LockFileError {
    // Only a link at `path` decides, not the error, which differs by system:
    // `ELOOP`, `EMLINK` on FreeBSD, `EFTYPE` on NetBSD, or on Windows the
    // denial a directory link gives a file's open. Whatever else went wrong,
    // the link must go first.
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink()) {
        return LockFileError::Link {
            path: path.to_owned(),
        };
    }
    // A file another user made, under their umask, rarely lets this one
    // write it.
    #[cfg(unix)]
    if error.kind() == io::ErrorKind::PermissionDenied
        && fs::symlink_metadata(path).is_ok_and(|metadata| !user.owns(&metadata))
    {
        return LockFileError::Foreign {
            path: path.to_owned(),
        };
    }
    io_error(path)(error)
}

/// The file to hold, now that `file`, opened at `path`, is locked: `file`
/// itself, or a private file put in its place when others can open it. It
/// continues when `path` no longer leads to `file`, as another process put a
/// file in its place, and the lock must be taken again.
#[cfg(unix)]
fn settle(path: &Path, file: File) -> Result<ControlFlow<File>, LockFileError> {
    let held = file.metadata().map_err(io_error(path))?;
    match fs::symlink_metadata(path) {
        Ok(named) if (named.dev(), named.ino()) == (held.dev(), held.ino()) => {}
        Ok(_) => return Ok(ControlFlow::Continue(())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ControlFlow::Continue(()));
        }
        Err(error) => return Err(io_error(path)(error)),
    }
    if held.mode() & 0o077 == 0 {
        return Ok(ControlFlow::Break(file));
    }
    replace(path, file).map(ControlFlow::Break)
}

/// Elsewhere the mode does not decide who may open a file, and nothing is
/// replaced.
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "matches the Unix settle")]
fn settle(_path: &Path, file: File) -> Result<ControlFlow<File>, LockFileError> {
    Ok(ControlFlow::Break(file))
}

/// Puts a new private file, locked already, in place of whatever `path`
/// names, and returns it, letting the locked `file` go only once the new
/// one has its name. Renaming replaces only the name: a hard link's other
/// names are left alone. Returns `file` when the new file would be no more
/// private.
#[cfg(unix)]
fn replace(path: &Path, file: File) -> Result<File, LockFileError> {
    let mut random = [0; 8];
    getrandom::fill(&mut random)
        .map_err(|error| io_error(path)(io::Error::other(error.to_string())))?;
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{:016x}.new", u64::from_ne_bytes(random)));
    let fresh_path = path.with_file_name(name);
    let fresh = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&fresh_path)
        .map_err(io_error(path))?;
    match place(&fresh, &fresh_path, path) {
        Ok(true) => Ok(fresh),
        placed => {
            let _ = fs::remove_file(&fresh_path);
            placed.map(|_| file).map_err(io_error(path))
        }
    }
}

/// Locks `fresh`, just made at `fresh_path`, and renames it to `path`.
/// `false`, leaving it where it is, on a filesystem that keeps no Unix
/// modes, such as FAT or NTFS: every file there has the mount's mode, so
/// the new file would be no more private, and every lock would replace it
/// again.
#[cfg(unix)]
fn place(fresh: &File, fresh_path: &Path, path: &Path) -> io::Result<bool> {
    if fresh.metadata()?.mode() & 0o077 != 0 {
        return Ok(false);
    }
    // No one else has opened it, so its lock is free.
    fresh.try_lock().map_err(io::Error::from)?;
    fs::rename(fresh_path, path)?;
    Ok(true)
}

/// Plants a symlink at `link` to `target`, as another user of a shared
/// profile directory could. `false`, after saying so, on a Windows machine
/// that does not let this user make one; CI must.
#[cfg(test)]
pub(crate) fn plant_symlink(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    let planted = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let planted = std::os::windows::fs::symlink_file(target, link);
    match planted {
        Ok(()) => true,
        // Only an administrator, or a user in developer mode, may.
        #[cfg(windows)]
        Err(error)
            if error
                .raw_os_error()
                .and_then(|code| u32::try_from(code).ok())
                == Some(windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD)
                && std::env::var_os("CI").is_none() =>
        {
            eprintln!("skipped: this user may not make a symlink");
            false
        }
        Err(error) => panic!(
            "cannot plant a symlink at {}, which CI must let this user do: {error}",
            link.display()
        ),
    }
}

#[cfg(test)]
mod links {
    use super::*;

    /// A symlink planted at a lock file's name must not make a launch create
    /// or lock a file where it points.
    #[test]
    fn a_symlink_is_refused_and_where_it_points_is_never_made() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let path = directory.path().join("lock");
        if !plant_symlink(&elsewhere, &path) {
            return;
        }
        let refused = lock_private(&path);
        assert!(
            matches!(refused, Err(LockFileError::Link { .. })),
            "{refused:?}"
        );
        let refused = try_lock_private(&path);
        assert!(
            matches!(refused, Err(LockFileError::Link { .. })),
            "{refused:?}"
        );
        assert!(!elsewhere.exists());
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    /// Nor is a file it points to locked, or made private in its place.
    #[test]
    fn a_symlink_to_a_file_is_refused_and_the_file_left_as_it_was() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let path = directory.path().join("lock");
        fs::write(&elsewhere, "kept").unwrap();
        #[cfg(unix)]
        fs::set_permissions(
            &elsewhere,
            std::os::unix::fs::PermissionsExt::from_mode(0o644),
        )
        .unwrap();
        if !plant_symlink(&elsewhere, &path) {
            return;
        }
        let refused = lock_private(&path);
        assert!(
            matches!(refused, Err(LockFileError::Link { .. })),
            "{refused:?}"
        );
        let refused = try_lock_private(&path);
        assert!(
            matches!(refused, Err(LockFileError::Link { .. })),
            "{refused:?}"
        );
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
        #[cfg(unix)]
        assert_eq!(fs::metadata(&elsewhere).unwrap().mode() & 0o7777, 0o644);
        // No one holds it.
        File::open(&elsewhere).unwrap().try_lock().unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    /// A junction needs no privilege to make. Opened as a file it is
    /// denied, not followed, and still refused as a link.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_refused_and_nothing_is_made_where_it_points() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let path = directory.path().join("lock");
        fs::create_dir(&elsewhere).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&path)
            .arg(&elsewhere)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let refused = lock_private(&path);
        assert!(
            matches!(refused, Err(LockFileError::Link { .. })),
            "{refused:?}"
        );
        let refused = try_lock_private(&path);
        assert!(
            matches!(refused, Err(LockFileError::Link { .. })),
            "{refused:?}"
        );
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    /// A hard link planted at the name shares a file with another name.
    /// Locks on Windows stop other programs reading and writing what they
    /// cover, so locking it would lock that file wherever it is.
    #[cfg(windows)]
    #[test]
    fn a_hard_link_is_refused_and_the_file_it_shares_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let path = directory.path().join("lock");
        fs::write(&elsewhere, "kept").unwrap();
        fs::hard_link(&elsewhere, &path).unwrap();
        let refused = lock_private(&path).unwrap_err();
        assert!(matches!(refused, LockFileError::Link { .. }), "{refused:?}");
        let message = refused.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("hard link"), "{message}");
        let refused = try_lock_private(&path);
        assert!(
            matches!(refused, Err(LockFileError::Link { .. })),
            "{refused:?}"
        );
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
        // No one holds it.
        File::open(&elsewhere).unwrap().try_lock().unwrap();
        // Removing the planted name, as the refusal says, clears it.
        fs::remove_file(&path).unwrap();
        drop(lock_private(&path).unwrap());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
    }
}

#[cfg(test)]
mod errors {
    use super::*;

    /// A caller that passes the error on as an `io::Error` keeps the whole
    /// message, which names the file.
    #[test]
    fn every_error_names_the_file_as_an_io_error_too() {
        let path = Path::new("profile").join("settings.toml.lock");
        for (error, kind) in [
            (
                LockFileError::Io {
                    path: path.clone(),
                    source: io::ErrorKind::NotFound.into(),
                },
                io::ErrorKind::NotFound,
            ),
            (
                LockFileError::Lock {
                    path: path.clone(),
                    source: io::ErrorKind::Unsupported.into(),
                },
                io::ErrorKind::Unsupported,
            ),
            (
                LockFileError::Link { path: path.clone() },
                io::ErrorKind::PermissionDenied,
            ),
            (
                LockFileError::Foreign { path: path.clone() },
                io::ErrorKind::PermissionDenied,
            ),
            (
                LockFileError::Busy { path: path.clone() },
                io::ErrorKind::WouldBlock,
            ),
        ] {
            let message = error.to_string();
            assert!(message.contains(&path.display().to_string()), "{message}");
            let error = io::Error::from(error);
            assert_eq!((error.kind(), error.to_string()), (kind, message));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt as _,
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    fn with_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn inode(path: &Path) -> u64 {
        fs::metadata(path).unwrap().ino()
    }

    fn names(directory: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    /// Whether `file` is the file `path` names.
    fn is_named(file: &File, path: &Path) -> bool {
        file.metadata().unwrap().ino() == inode(path)
    }

    #[test]
    fn the_effective_user_owns_what_this_process_makes() {
        let directory = tempfile::tempdir().unwrap();
        let made = directory.path().join("made");
        fs::write(&made, "").unwrap();
        assert_eq!(fs::metadata(&made).unwrap().uid(), euid());
        assert!(User::current().owns(&fs::metadata(&made).unwrap()));
    }

    #[test]
    fn a_new_file_is_private_and_held() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let held = lock_private(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(is_named(&held, &path));
        assert!(try_lock_private(&path).unwrap().is_none());
    }

    #[test]
    fn a_file_others_can_open_gives_its_name_to_a_private_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        for loose in [0o644, 0o604, 0o660, 0o666] {
            fs::write(&path, "").unwrap();
            with_mode(&path, loose);
            let old = File::open(&path).unwrap();
            let held = try_lock_private(&path).unwrap().unwrap();
            assert_eq!(mode(&path), 0o600, "from {loose:o}");
            assert!(is_named(&held, &path));
            assert!(!is_named(&old, &path));
            assert_eq!(old.metadata().unwrap().mode() & 0o7777, loose);
            // The name leads to the lock this launch holds.
            assert!(try_lock_private(&path).unwrap().is_none());
            assert_eq!(names(directory.path()), ["lock"]);
        }
    }

    #[test]
    fn a_file_only_this_user_can_open_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o700);
        let before = inode(&path);
        drop(lock_private(&path).unwrap());
        assert_eq!((mode(&path), inode(&path)), (0o700, before));
    }

    /// The holder may be an earlier build, which no launch may run beside.
    #[test]
    fn a_held_file_others_can_open_is_left_until_it_is_let_go() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o644);
        let before = inode(&path);
        let holder = File::open(&path).unwrap();
        holder.lock().unwrap();
        assert!(try_lock_private(&path).unwrap().is_none());
        assert_eq!((mode(&path), inode(&path)), (0o644, before));
        drop(holder);
        let held = try_lock_private(&path).unwrap().unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(is_named(&held, &path));
    }

    /// A launch that waited on a file must not hold it once it gets it if
    /// another file took the name meanwhile, or it would hold one lock while
    /// a later launch holds the new one.
    #[test]
    fn a_launch_that_waited_on_a_replaced_file_takes_the_new_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o600);
        let holder = File::open(&path).unwrap();
        holder.lock().unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| lock_private(&path).unwrap());
            // Long enough for the waiter to block on the old file first.
            thread::sleep(Duration::from_millis(200));
            // The holder puts a private file in the old one's place.
            let fresh = directory.path().join("fresh");
            fs::write(&fresh, "").unwrap();
            with_mode(&fresh, 0o600);
            fs::rename(&fresh, &path).unwrap();
            drop(holder);
            let taken = waiter.join().unwrap();
            assert!(is_named(&taken, &path));
        });
    }

    #[test]
    fn a_file_another_user_owns_is_refused_and_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o666);
        let before = inode(&path);
        let refused = lock_private_as(&path, User::someone_else(), PATIENCE).unwrap_err();
        assert!(
            matches!(refused, LockFileError::Foreign { .. }),
            "{refused:?}"
        );
        let refused = try_lock_private_as(&path, User::someone_else()).unwrap_err();
        assert!(
            matches!(refused, LockFileError::Foreign { .. }),
            "{refused:?}"
        );
        let message = io::Error::from(refused).to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("another user"), "{message}");
        assert_eq!((mode(&path), inode(&path)), (0o666, before));
    }

    /// Another user's file, made under their umask, does not let this user
    /// write it: the refusal still names the owner, not the permissions.
    #[test]
    fn a_file_another_user_owns_and_this_one_cannot_open_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o444);
        if OpenOptions::new().write(true).open(&path).is_ok() {
            // A process that can bypass file permissions cannot exercise this case.
            return;
        }
        let refused = lock_private_as(&path, User::someone_else(), PATIENCE).unwrap_err();
        assert!(
            matches!(refused, LockFileError::Foreign { .. }),
            "{refused:?}"
        );
        // This user's own file that it may not write is only an error.
        let refused = lock_private(&path).unwrap_err();
        assert!(
            matches!(&refused, LockFileError::Io { source, .. } if source.kind() == io::ErrorKind::PermissionDenied),
            "{refused:?}"
        );
    }

    #[test]
    fn a_hard_link_others_can_open_loses_only_its_name() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let path = directory.path().join("lock");
        fs::write(&elsewhere, "kept").unwrap();
        with_mode(&elsewhere, 0o644);
        fs::hard_link(&elsewhere, &path).unwrap();
        let held = lock_private(&path).unwrap();
        assert!(is_named(&held, &path));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&elsewhere), 0o644);
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
        assert_eq!(fs::metadata(&elsewhere).unwrap().nlink(), 1);
    }

    /// A user who can write to a shared profile directory can take a hard
    /// link away and put it back while a launch checks the file it opened.
    /// No moment of that may let the launch change the file elsewhere.
    #[test]
    fn a_hard_link_that_comes_and_goes_never_has_its_file_changed() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let path = directory.path().join("lock");
        fs::write(&elsewhere, "").unwrap();
        with_mode(&elsewhere, 0o644);
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let _ = fs::remove_file(&path);
                    let _ = fs::hard_link(&elsewhere, &path);
                }
            });
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline && mode(&elsewhere) == 0o644 {
                drop(try_lock_private(&path));
            }
            done.store(true, Ordering::Relaxed);
        });
        assert_eq!(mode(&elsewhere), 0o644);
    }

    /// Whether `settle` takes `file` as the file to hold.
    fn kept(path: &Path, file: File) -> bool {
        matches!(settle(path, file), Ok(ControlFlow::Break(_)))
    }

    /// A symlink put at the name after the open, even one to the locked
    /// file, is not kept: the retry's open refuses it, so no launch holds
    /// the file through it.
    #[test]
    fn a_lock_whose_name_became_a_symlink_is_not_kept() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let moved = directory.path().join("moved");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o600);
        let file = File::open(&path).unwrap();
        fs::rename(&path, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        assert!(!kept(&path, file));
    }

    #[test]
    fn a_lock_whose_name_moved_on_is_taken_again() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o600);
        assert!(kept(&path, File::open(&path).unwrap()));
        let old = File::open(&path).unwrap();
        let other = directory.path().join("other");
        fs::write(&other, "").unwrap();
        fs::rename(&other, &path).unwrap();
        assert!(!kept(&path, old));
        let old = File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(!kept(&path, old));
    }

    /// A filesystem without Unix modes gives every file the mount's mode, as
    /// a new file made open to others stands in for here.
    #[test]
    fn a_new_file_no_more_private_than_the_old_is_not_put_in_place() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let fresh_path = directory.path().join("fresh");
        fs::write(&path, "kept").unwrap();
        let fresh = File::create(&fresh_path).unwrap();
        with_mode(&fresh_path, 0o777);
        assert!(!place(&fresh, &fresh_path, &path).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "kept");
        assert!(fresh_path.exists());
    }

    #[test]
    fn a_name_that_keeps_moving_is_given_up_on() {
        let mut attempts = 0;
        let error = retry(Path::new("lock"), || {
            attempts += 1;
            Ok(ControlFlow::<()>::Continue(()))
        })
        .unwrap_err();
        assert!(matches!(error, LockFileError::Io { .. }), "{error:?}");
        assert_eq!(attempts, ATTEMPTS);
    }

    #[test]
    fn a_file_that_cannot_be_opened_or_put_in_place_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing/lock");
        let refused = lock_private(&missing);
        assert!(
            matches!(&refused, Err(LockFileError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound),
            "{refused:?}"
        );
        let refused = replace(&missing, File::open(directory.path()).unwrap());
        assert!(
            matches!(&refused, Err(LockFileError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound),
            "{refused:?}"
        );
        // The new file is made, but a directory holds the name.
        let taken = directory.path().join("taken");
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("inside"), "").unwrap();
        let refused = replace(&taken, File::open(directory.path()).unwrap());
        assert!(
            matches!(refused, Err(LockFileError::Io { .. })),
            "{refused:?}"
        );
        assert_eq!(names(directory.path()), ["taken"]);
    }

    /// Gives what `lock` returns on another thread, which may wait.
    fn spawn<T: Send + 'static>(
        lock: impl FnOnce() -> T + Send + 'static,
    ) -> std::sync::mpsc::Receiver<T> {
        let (sender, receiver) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(lock());
        });
        receiver
    }

    /// Someone who can open the file may hold it as long as they like: a
    /// wait gives up after its patience, names the file, and leaves it.
    #[test]
    fn a_wait_on_a_file_others_can_open_that_stays_locked_gives_up_and_names_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o644);
        let before = inode(&path);
        // A descriptor opened only to read is enough to hold it.
        let holder = File::open(&path).unwrap();
        holder.lock().unwrap();
        let waited = path.clone();
        let started = Instant::now();
        let refused = spawn(move || {
            lock_private_as(&waited, User::current(), Duration::from_millis(200)).map(drop)
        })
        .recv_timeout(Duration::from_secs(10))
        .expect("the wait did not give up")
        .unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert!(matches!(refused, LockFileError::Busy { .. }), "{refused:?}");
        let message = refused.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("other users"), "{message}");
        assert_eq!((mode(&path), inode(&path)), (0o644, before));
    }

    /// Someone else may hold the old file after a process of this user put
    /// a private one in its place. A wait must take the file the name leads
    /// to, not wait on the old one for as long as they like.
    #[test]
    fn a_wait_takes_the_private_file_put_in_place_of_one_someone_holds() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o644);
        let holder = File::open(&path).unwrap();
        holder.lock().unwrap();
        let waited = path.clone();
        let taken = spawn(move || {
            lock_private_as(&waited, User::current(), Duration::from_secs(60))
                .map(|file| file.metadata().unwrap().ino())
        });
        // Long enough for the waiter to try the old file first.
        thread::sleep(Duration::from_millis(200));
        let fresh = directory.path().join("fresh");
        fs::write(&fresh, "").unwrap();
        with_mode(&fresh, 0o600);
        fs::rename(&fresh, &path).unwrap();
        let taken = taken
            .recv_timeout(Duration::from_secs(10))
            .expect("the wait stayed on the old file")
            .unwrap();
        assert_eq!(taken, inode(&path));
        drop(holder);
    }

    /// Only this user can hold a private file, so a wait on it lasts as
    /// long as the lock is held, however short its patience.
    #[test]
    fn a_private_file_is_waited_on_until_it_is_let_go() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let holder = lock_private(&path).unwrap();
        let waited = path.clone();
        let taken = spawn(move || lock_private_as(&waited, User::current(), Duration::ZERO));
        assert!(taken.recv_timeout(Duration::from_millis(300)).is_err());
        drop(holder);
        let taken = taken
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert!(is_named(&taken, &path));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// No name of a held file can be taken away meanwhile, so a planted
    /// link cannot be removed after the open to make its file look like it
    /// has only the one name.
    #[test]
    fn a_held_file_keeps_its_name() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let held = lock_private(&path).unwrap();
        assert!(fs::remove_file(&path).is_err());
        assert!(fs::rename(&path, directory.path().join("moved")).is_err());
        drop(held);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_file_another_user_owns_is_refused_and_this_users_own_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        let refused = lock_private_as(&path, User::someone_else(), PATIENCE).unwrap_err();
        assert!(
            matches!(refused, LockFileError::Foreign { .. }),
            "{refused:?}"
        );
        let refused = try_lock_private_as(&path, User::someone_else()).unwrap_err();
        assert!(
            matches!(refused, LockFileError::Foreign { .. }),
            "{refused:?}"
        );
        let message = refused.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("another user"), "{message}");
        // This user's own file, new or not, is locked, and again once let go.
        drop(lock_private(&path).unwrap());
        let held = try_lock_private(&path).unwrap().unwrap();
        assert!(try_lock_private(&path).unwrap().is_none());
        drop(held);
        let fresh = directory.path().join("fresh");
        drop(lock_private(&fresh).unwrap());
        drop(lock_private(&fresh).unwrap());
    }
}
