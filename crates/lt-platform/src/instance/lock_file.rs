//! The files launches lock in the instance directory: the guard that lets
//! them decide one at a time, and the profile lock a session holds.
//!
//! A user who can open one of them can hold it, and block every launch and
//! every library write, so only this user may. A new file is created `0600`,
//! and one that belongs to another user is refused, as that user can open it
//! whenever they like.
//!
//! The profile directory can be shared, so another user may plant a link
//! at either name. The open refuses a symlink there, and on Windows any
//! other link to a name elsewhere, such as a junction, so a launch never
//! makes or locks a file where one points. Only the last part of the path
//! is not followed: the profile directory is where its user put it.
//!
//! A file an earlier build or a loose umask left open to others is never
//! changed. Its name may be a hard link planted there to a file of this
//! user's elsewhere, and no look at the name rules that out: another user
//! can take a link away and put it back between the look and the change.
//! Instead, once that file is locked, so no other session holds it, a new
//! private file, locked already, takes its name. Whatever the name led to
//! keeps its mode, and a descriptor someone else holds is left on a file no
//! launch locks again.
//!
//! So a launch that waited on the old file does not hold it beside the new
//! one, every launch checks that the name still leads to the file whose lock
//! it took, and opens the name again when it does not.

use std::{
    fs::{self, File, OpenOptions},
    io,
    ops::ControlFlow,
    path::Path,
};

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt as _;
#[cfg(unix)]
use std::{
    ffi::OsString,
    fs::Metadata,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
};

#[cfg(target_os = "linux")]
use super::unix::O_NOFOLLOW;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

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

/// How many times a launch takes a lock again because the name moved to
/// another file meanwhile. Each file is replaced at most once, as its
/// replacement is private, so only someone replacing it over and over runs
/// out.
const ATTEMPTS: usize = 16;

/// The user a lock file must belong to: on Unix the effective user, who owns
/// every file this process makes. Elsewhere the system's access lists decide
/// who may open a file, and nothing checks the owner.
#[derive(Clone, Copy, Debug)]
pub(super) struct User {
    #[cfg(unix)]
    id: u32,
}

impl User {
    /// The user this process runs as.
    pub(super) fn current() -> Self {
        Self {
            #[cfg(unix)]
            id: euid(),
        }
    }

    /// Whether this user owns the file `metadata` describes.
    #[cfg(unix)]
    fn owns(self, metadata: &Metadata) -> bool {
        metadata.uid() == self.id
    }
}

#[cfg(all(test, unix))]
impl User {
    /// Another user, as far as the ownership checks can tell: making a file
    /// another user owns takes root.
    pub(super) fn someone_else() -> Self {
        Self {
            id: euid().wrapping_add(1),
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
pub(super) fn euid() -> u32 {
    geteuid()
}

/// Why a lock file could not be locked for this user alone.
#[derive(Debug)]
pub(super) enum OpenError {
    /// The file could not be opened or replaced.
    Io(io::Error),
    /// The file is open, and the system would not lock it.
    Lock(io::Error),
    /// A symlink, or on Windows another link such as a junction, stands at
    /// the path, and the open refused to follow it.
    Link,
    /// Another user owns the file.
    #[cfg_attr(not(unix), expect(dead_code, reason = "only Unix checks the owner"))]
    Foreign,
}

/// Opens the lock file at `path`, or creates it, so only `user` may open
/// it, and waits for its lock. The open refuses a symlink at `path`.
pub(super) fn lock_private(path: &Path, user: User) -> Result<File, OpenError> {
    retry(|| {
        let file = open(path, user)?;
        file.lock().map_err(OpenError::Lock)?;
        settle(path, file)
    })
}

/// [`lock_private`] without waiting: `None` when someone else holds the
/// lock. A file they hold is left as it is, open to others or not.
pub(super) fn try_lock_private(path: &Path, user: User) -> Result<Option<File>, OpenError> {
    retry(|| {
        let file = open(path, user)?;
        match file.try_lock() {
            Ok(()) => Ok(settle(path, file)?.map_break(Some)),
            Err(fs::TryLockError::WouldBlock) => Ok(ControlFlow::Break(None)),
            Err(fs::TryLockError::Error(error)) => Err(OpenError::Lock(error)),
        }
    })
}

/// Makes `attempt` until one breaks with a result.
fn retry<T>(
    mut attempt: impl FnMut() -> Result<ControlFlow<T>, OpenError>,
) -> Result<T, OpenError> {
    for _ in 0..ATTEMPTS {
        if let ControlFlow::Break(done) = attempt()? {
            return Ok(done);
        }
    }
    Err(OpenError::Io(io::Error::other(
        "the file was replaced each time it was locked",
    )))
}

/// Opens the lock file at `path`, or creates it private, refusing a symlink
/// at `path` and a file that another user owns.
fn open(path: &Path, user: User) -> Result<File, OpenError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(O_NOFOLLOW);
    // Opens a link itself, never what it points to, so it can be refused.
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options
        .open(path)
        .map_err(|error| refusal(path, user, error))?;
    let metadata = file.metadata().map_err(OpenError::Io)?;
    // A link to a name elsewhere: a symlink or a junction. A reparse point
    // of another kind, such as a cloud file's placeholder, is the file
    // itself, and only its lock is used.
    #[cfg(windows)]
    if metadata.is_symlink() {
        return Err(OpenError::Link);
    }
    #[cfg(unix)]
    if !user.owns(&metadata) {
        return Err(OpenError::Foreign);
    }
    Ok(file)
}

/// Why opening `path` for `user` failed with `error`.
#[cfg_attr(
    not(unix),
    expect(unused_variables, reason = "only Unix checks the owner")
)]
fn refusal(path: &Path, user: User, error: io::Error) -> OpenError {
    // Only a link at `path` decides, not the error, which differs by system:
    // `ELOOP`, `EMLINK` on FreeBSD, `EFTYPE` on NetBSD, or on Windows the
    // denial a directory link gives a file's open. Whatever else went wrong,
    // the link must go first.
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink()) {
        return OpenError::Link;
    }
    // A file another user made, under their umask, rarely lets this one
    // write it.
    #[cfg(unix)]
    if error.kind() == io::ErrorKind::PermissionDenied
        && fs::symlink_metadata(path).is_ok_and(|metadata| !user.owns(&metadata))
    {
        return OpenError::Foreign;
    }
    OpenError::Io(error)
}

/// The file to hold, now that `file`, opened at `path`, is locked: `file`
/// itself, or a private file put in its place when others can open it. It
/// continues when `path` no longer leads to `file`, as another launch put a
/// file in its place, and the lock must be taken again.
#[cfg(unix)]
fn settle(path: &Path, file: File) -> Result<ControlFlow<File>, OpenError> {
    let held = file.metadata().map_err(OpenError::Io)?;
    match fs::symlink_metadata(path) {
        Ok(named) if (named.dev(), named.ino()) == (held.dev(), held.ino()) => {}
        Ok(_) => return Ok(ControlFlow::Continue(())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ControlFlow::Continue(()));
        }
        Err(error) => return Err(OpenError::Io(error)),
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
fn settle(_path: &Path, file: File) -> Result<ControlFlow<File>, OpenError> {
    Ok(ControlFlow::Break(file))
}

/// Puts a new private file, locked already, in place of whatever `path`
/// names, and returns it, letting the locked `file` go only once the new
/// one has its name. Renaming replaces only the name: a hard link's other
/// names are left alone. Returns `file` when the new file would be no more
/// private.
#[cfg(unix)]
fn replace(path: &Path, file: File) -> Result<File, OpenError> {
    let mut random = [0; 8];
    getrandom::fill(&mut random)
        .map_err(|error| OpenError::Io(io::Error::other(error.to_string())))?;
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{}.new", super::hex(&random)));
    let fresh_path = path.with_file_name(name);
    let fresh = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&fresh_path)
        .map_err(OpenError::Io)?;
    match place(&fresh, &fresh_path, path) {
        Ok(true) => Ok(fresh),
        placed => {
            let _ = fs::remove_file(&fresh_path);
            placed.map(|_| file).map_err(OpenError::Io)
        }
    }
}

/// Locks `fresh`, just made at `fresh_path`, and renames it to `path`.
/// `false`, leaving it where it is, on a filesystem that keeps no Unix
/// modes, such as FAT or NTFS: every file there has the mount's mode, so
/// the new file would be no more private, and every launch would replace
/// it again.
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
pub(super) fn plant_symlink(target: &Path, link: &Path) -> bool {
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
        let refused = lock_private(&path, User::current());
        assert!(matches!(refused, Err(OpenError::Link)), "{refused:?}");
        let refused = try_lock_private(&path, User::current());
        assert!(matches!(refused, Err(OpenError::Link)), "{refused:?}");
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
        let refused = lock_private(&path, User::current());
        assert!(matches!(refused, Err(OpenError::Link)), "{refused:?}");
        let refused = try_lock_private(&path, User::current());
        assert!(matches!(refused, Err(OpenError::Link)), "{refused:?}");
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
        let refused = lock_private(&path, User::current());
        assert!(matches!(refused, Err(OpenError::Link)), "{refused:?}");
        let refused = try_lock_private(&path, User::current());
        assert!(matches!(refused, Err(OpenError::Link)), "{refused:?}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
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
        let held = lock_private(&path, User::current()).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(is_named(&held, &path));
        assert!(try_lock_private(&path, User::current()).unwrap().is_none());
    }

    #[test]
    fn a_file_others_can_open_gives_its_name_to_a_private_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        for loose in [0o644, 0o604, 0o660, 0o666] {
            fs::write(&path, "").unwrap();
            with_mode(&path, loose);
            let old = File::open(&path).unwrap();
            let held = try_lock_private(&path, User::current()).unwrap().unwrap();
            assert_eq!(mode(&path), 0o600, "from {loose:o}");
            assert!(is_named(&held, &path));
            assert!(!is_named(&old, &path));
            assert_eq!(old.metadata().unwrap().mode() & 0o7777, loose);
            // The name leads to the lock this launch holds.
            assert!(try_lock_private(&path, User::current()).unwrap().is_none());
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
        drop(lock_private(&path, User::current()).unwrap());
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
        assert!(try_lock_private(&path, User::current()).unwrap().is_none());
        assert_eq!((mode(&path), inode(&path)), (0o644, before));
        drop(holder);
        let held = try_lock_private(&path, User::current()).unwrap().unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(is_named(&held, &path));
    }

    /// A launch waiting on the old file must not hold it once it gets it, or
    /// it would hold one lock while a later launch holds the new one.
    #[test]
    fn a_launch_that_waited_on_a_replaced_file_takes_the_new_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        fs::write(&path, "").unwrap();
        with_mode(&path, 0o644);
        let holder = File::open(&path).unwrap();
        holder.lock().unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| lock_private(&path, User::current()).unwrap());
            thread::sleep(Duration::from_millis(50));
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
        let refused = lock_private(&path, User::someone_else()).unwrap_err();
        assert!(matches!(refused, OpenError::Foreign), "{refused:?}");
        let refused = try_lock_private(&path, User::someone_else()).unwrap_err();
        assert!(matches!(refused, OpenError::Foreign), "{refused:?}");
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
        let refused = lock_private(&path, User::someone_else()).unwrap_err();
        assert!(matches!(refused, OpenError::Foreign), "{refused:?}");
        // This user's own file that it may not write is only an error.
        let refused = lock_private(&path, User::current()).unwrap_err();
        assert!(
            matches!(&refused, OpenError::Io(error) if error.kind() == io::ErrorKind::PermissionDenied),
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
        let held = lock_private(&path, User::current()).unwrap();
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
                drop(try_lock_private(&path, User::current()));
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
        let error = retry(|| {
            attempts += 1;
            Ok(ControlFlow::<()>::Continue(()))
        })
        .unwrap_err();
        assert!(matches!(error, OpenError::Io(_)), "{error:?}");
        assert_eq!(attempts, ATTEMPTS);
    }

    #[test]
    fn a_file_that_cannot_be_opened_or_put_in_place_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing/lock");
        let refused = lock_private(&missing, User::current());
        assert!(
            matches!(&refused, Err(OpenError::Io(error)) if error.kind() == io::ErrorKind::NotFound),
            "{refused:?}"
        );
        let refused = replace(&missing, File::open(directory.path()).unwrap());
        assert!(
            matches!(&refused, Err(OpenError::Io(error)) if error.kind() == io::ErrorKind::NotFound),
            "{refused:?}"
        );
        // The new file is made, but a directory holds the name.
        let taken = directory.path().join("taken");
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("inside"), "").unwrap();
        let refused = replace(&taken, File::open(directory.path()).unwrap());
        assert!(matches!(refused, Err(OpenError::Io(_))), "{refused:?}");
        assert_eq!(names(directory.path()), ["taken"]);
    }
}
