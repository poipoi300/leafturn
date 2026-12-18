//! The Linux hand-off socket: a Unix domain socket in the session's runtime
//! directory, so a sandbox without network access still reaches the running
//! program.
//!
//! Flatpak shares `$XDG_RUNTIME_DIR/app/$FLATPAK_ID` between every instance
//! of an app, and a native launch uses `$XDG_RUNTIME_DIR/leafturn`. The
//! socket's name is a hash of the canonical instance directory, so profiles
//! never share a socket and the path stays short however deep the profile
//! lies. When the session has no usable runtime directory, or the socket
//! cannot be made there, it sits in the instance directory itself, and when
//! neither works the caller falls back to loopback TCP. Senders follow the
//! path the lock names, so a launch that fell back is still reached.
//!
//! Nothing another user controls is trusted. Every directory on the way to a
//! socket must be a real directory, not a symlink, that this user owns and no
//! one else may write; `$XDG_RUNTIME_DIR` and the directory holding a runtime
//! socket must also be closed to everyone else. Inside Flatpak 1.14+, where
//! `$XDG_RUNTIME_DIR/app` is a symlink (`../../flatpak/app`) inside the
//! already-verified private runtime directory, only that exact Flatpak link
//! (or `/run/flatpak/app`) is resolved to its real `flatpak` and `flatpak/app`
//! directories so the socket itself is still bound without traversing a
//! symlink. Each directory is checked before the socket is bound, and the
//! socket file is created `0600`. A sender reads only a lock file this user
//! owns, accepts only a socket path that can be this profile's, and connects
//! only to a real socket this user owns, so a planted lock can neither
//! redirect a hand-off nor aim it at another program's socket.
//!
//! A sender that cannot see the published socket, such as a sandbox given
//! a native launch's profile, takes it for stale, as it does after logout
//! empties `/run`; the two then run apart.

mod sys;

use std::{
    ffi::{OsStr, OsString, c_int},
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::{
        fd::AsFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) use sys::{ELOOP, O_NOFOLLOW};

use super::{TIMEOUT, is_gone, remove_if_present};

/// The bytes in `sockaddr_un.sun_path`, which must also hold the closing NUL.
const SUN_PATH: usize = 108;
/// The socket's name in the instance directory when the runtime directory
/// cannot hold it.
const FALLBACK_NAME: &str = "instance.sock";
/// The runtime subdirectory a native launch keeps its sockets in.
const NATIVE_DIRECTORY: &str = "leafturn";
/// The relative symlink Flatpak 1.14+ places at `$XDG_RUNTIME_DIR/app` to
/// reach `/run/flatpak/app` from `/run/user/<uid>`.
const FLATPAK_APP_LINK: &str = "../../flatpak/app";
/// Launches take turns under the instance guard, so a short queue is plenty.
const BACKLOG: c_int = 16;
/// The permission bits that let other users into a directory.
const OTHERS: u32 = 0o077;
/// The permission bits that let other users change a directory's entries.
const OTHERS_WRITE: u32 = 0o022;

/// The parts of the session that decide where the socket lives.
#[derive(Clone, Debug, Default)]
pub(super) struct Runtime {
    /// `XDG_RUNTIME_DIR`.
    pub(super) directory: Option<PathBuf>,
    /// `FLATPAK_ID`, which Flatpak sets inside every sandbox.
    pub(super) flatpak_id: Option<OsString>,
}

impl Runtime {
    /// The session this process runs in.
    pub(super) fn from_env() -> Self {
        Self {
            directory: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            flatpak_id: std::env::var_os("FLATPAK_ID"),
        }
    }

    /// `$XDG_RUNTIME_DIR` without a trailing slash, when it is absolute, as
    /// the XDG specification asks, and names no parent directory.
    fn base(&self) -> Option<PathBuf> {
        let base = self
            .directory
            .as_deref()
            .filter(|base| base.is_absolute())?;
        let parts = base.components();
        (!parts.clone().any(|part| part == Component::ParentDir)).then(|| parts.collect())
    }

    /// The Flatpak app ID, when it is one plain name.
    fn sandbox(&self) -> Option<&OsStr> {
        self.flatpak_id.as_deref().filter(|id| plain_name(id))
    }

    /// The unprobed directory plan from the runtime directory down to the one
    /// that holds sockets, which is last, without inspecting the filesystem.
    #[cfg(test)]
    fn steps(&self) -> Option<Vec<Step>> {
        let base = self.base()?;
        Some(Self::steps_for(base, self.sandbox(), None))
    }

    /// The directory plan for this session, resolving Flatpak 1.14+'s
    /// `$XDG_RUNTIME_DIR/app` symlink (`../../flatpak/app` or
    /// `/run/flatpak/app`) to `/run/flatpak/app` when present so the socket is
    /// bound directly without traversing a symlink.
    fn resolved_steps(&self) -> Option<Vec<Step>> {
        let base = self.base()?;
        let sandbox = self.sandbox();
        let flatpak_app = sandbox.and_then(|_| flatpak_app_symlink(&base, &base.join("app")));
        Some(Self::steps_for(base, sandbox, flatpak_app))
    }

    fn steps_for(
        base: PathBuf,
        sandbox: Option<&OsStr>,
        flatpak_app: Option<(PathBuf, PathBuf)>,
    ) -> Vec<Step> {
        let mut steps = vec![Step::existing(base.clone(), OTHERS)];
        match (sandbox, flatpak_app) {
            (Some(id), Some((flatpak, resolved))) => {
                let app_dir = resolved.join(id);
                steps.push(Step::existing(flatpak, OTHERS_WRITE));
                steps.push(Step::existing(resolved, OTHERS_WRITE));
                steps.push(Step::made(app_dir, OTHERS));
            }
            (Some(id), None) => {
                let app = base.join("app");
                // Bubblewrap makes `app` 0755 inside a sandbox, under the
                // private runtime directory.
                steps.push(Step::made(app.clone(), OTHERS_WRITE));
                steps.push(Step::made(app.join(id), OTHERS));
            }
            (None, _) => steps.push(Step::made(base.join(NATIVE_DIRECTORY), OTHERS)),
        }
        steps
    }
}

/// Resolves Flatpak's `app` symlink target against `base` without touching the
/// filesystem, accepting only Flatpak's own `../../flatpak/app` or
/// `/run/flatpak/app` targets.
fn flatpak_app_target(base: &Path, link: &Path) -> Option<(PathBuf, PathBuf)> {
    let flatpak = if link == Path::new(FLATPAK_APP_LINK) {
        // `base` is `<root>/user/<uid>`; two parents up is `<root>` (`/run`).
        base.parent()?.parent()?.join("flatpak")
    } else if link == Path::new("/run/flatpak/app") {
        PathBuf::from("/run/flatpak")
    } else {
        return None;
    };
    let resolved = flatpak.join("app");
    Some((flatpak, resolved))
}

/// Resolves `$XDG_RUNTIME_DIR/app` when `base` is already verified private and
/// `app` is a symlink this user owns pointing at Flatpak's shared app
/// directory. Any other symlink is left untouched so `owned_directory`
/// refuses it.
fn flatpak_app_symlink(base: &Path, app: &Path) -> Option<(PathBuf, PathBuf)> {
    owned_directory(base, OTHERS).ok()?;
    let metadata = fs::symlink_metadata(app).ok()?;
    if !metadata.file_type().is_symlink() || metadata.uid() != sys::euid() {
        return None;
    }
    let target = fs::read_link(app).ok()?;
    flatpak_app_target(base, &target)
}

/// Whether `name` is a single path component: not empty, `.` or `..`, and
/// without a slash, which could make the kernel follow a symlink at its end.
fn plain_name(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    !matches!(bytes, b"" | b"." | b"..") && !bytes.contains(&b'/') && !bytes.contains(&0)
}

/// A directory on the way to a socket.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    path: PathBuf,
    /// The permission bits no other user may hold on it.
    forbidden: u32,
    /// Whether to make it when it is missing.
    make: bool,
}

impl Step {
    fn existing(path: PathBuf, forbidden: u32) -> Self {
        Self {
            path,
            forbidden,
            make: false,
        }
    }

    fn made(path: PathBuf, forbidden: u32) -> Self {
        Self {
            path,
            forbidden,
            make: true,
        }
    }

    /// Makes the directory when it is missing and may be made, then checks
    /// that it is one this user alone controls.
    fn secure(&self) -> io::Result<()> {
        if self.make
            && let Err(error) = DirBuilder::new().mode(0o700).create(&self.path)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(at(&self.path)(error));
        }
        owned_directory(&self.path, self.forbidden)
    }
}

/// Checks that `directory` is a real directory, not a symlink, that this user
/// owns and that grants no other user the `forbidden` bits.
fn owned_directory(directory: &Path, forbidden: u32) -> io::Result<()> {
    let metadata = fs::symlink_metadata(directory).map_err(at(directory))?;
    if !metadata.file_type().is_dir() {
        return Err(refused(directory, "is not a directory"));
    }
    if metadata.uid() != sys::euid() {
        return Err(refused(directory, "belongs to another user"));
    }
    if metadata.mode() & forbidden != 0 {
        return Err(refused(directory, "is open to other users"));
    }
    Ok(())
}

/// The socket a running program bound, removed when the program withdraws
/// unless another program has since bound a socket of its own there.
#[derive(Debug)]
pub(super) struct SocketFile {
    path: PathBuf,
    /// Device, inode and change time: a filesystem may hand a freed inode
    /// number to the next socket, but not at the same instant.
    identity: (u64, u64, i64, i64),
}

fn identity(metadata: &fs::Metadata) -> (u64, u64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

impl SocketFile {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        let ours =
            fs::symlink_metadata(&self.path).is_ok_and(|now| identity(&now) == self.identity);
        if ours && let Err(error) = fs::remove_file(&self.path) {
            eprintln!("Could not remove {}: {error}", self.path.display());
        }
    }
}

/// Whether `path` fits in `sun_path` with its closing NUL.
fn fits(path: &Path) -> bool {
    path.as_os_str().len() < SUN_PATH
}

/// The socket's name in the runtime directory: a stable 64-bit FNV-1a hash
/// of the canonical instance directory, which a later build computes the same
/// way, so it finds and clears what an earlier one left.
fn socket_name(instance: &Path) -> String {
    let hash = instance
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("inst-{hash:016x}.sock")
}

fn refused(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{} {reason}", path.display()),
    )
}

/// Names the path an error happened at, keeping the kind of error.
fn at(path: &Path) -> impl FnOnce(io::Error) -> io::Error + '_ {
    move |error| io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// A socket that is not there has no program behind it.
fn gone_if_missing(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotFound {
        io::Error::new(io::ErrorKind::ConnectionRefused, error)
    } else {
        error
    }
}

/// Connects to `path`, giving up after `timeout`. A listener whose queue is
/// full holds a connect, and with it the instance guard, until it accepts;
/// the kernel bounds that wait by the socket's send timeout.
fn connect_within(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let deadline = Instant::now() + timeout;
    let timed_out = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{} did not accept a connection in time", path.display()),
        )
    };
    let stream = UnixStream::from(sys::stream_socket()?);
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(timed_out)?;
        stream.set_write_timeout(Some(remaining))?;
        match sys::connect_to(stream.as_fd(), path) {
            Ok(()) => return Ok(stream),
            // A signal is not the listener's answer: try again before the
            // deadline.
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(timed_out()),
            Err(error) => return Err(error),
        }
    }
}

/// Removes a socket left at `path` by a program that died. Only a socket that
/// refuses connections is removed: anything else at the path is refused, and
/// a socket that answers belongs to a program this profile's lock does not
/// name. A socket that vanishes meanwhile is as good as removed.
fn clear_stale(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other.map_err(at(path))?,
    };
    if !metadata.file_type().is_socket() {
        return Err(refused(path, "is not a socket"));
    }
    match connect_within(path, TIMEOUT).map_err(gone_if_missing) {
        Ok(_) => Err(refused(path, "is held by a program the lock does not name")),
        Err(error) if is_gone(&error) => remove_if_present(path),
        Err(error) => Err(error),
    }
}

/// Where the socket for the canonical instance directory `instance` may go,
/// best first, each with the directories to secure before binding there.
fn candidates(instance: &Path, runtime: &Runtime) -> Vec<(PathBuf, Vec<Step>)> {
    let in_runtime = runtime.resolved_steps().map(|steps| {
        let directory = &steps.last().expect("the runtime directory is a step").path;
        (directory.join(socket_name(instance)), steps)
    });
    let beside_lock = (
        instance.join(FALLBACK_NAME),
        vec![Step::existing(instance.to_path_buf(), OTHERS_WRITE)],
    );
    in_runtime
        .into_iter()
        .chain([beside_lock])
        .filter(|(path, _)| fits(path))
        .collect()
}

/// Binds a socket at `path` once every directory in `steps` is secure.
fn bind_at(path: &Path, steps: &[Step]) -> io::Result<(UnixListener, SocketFile)> {
    for step in steps {
        step.secure()?;
    }
    clear_stale(path)?;
    let socket = sys::stream_socket()?;
    // Set before the file exists, so it never appears with looser bits.
    sys::set_mode(socket.as_fd(), 0o600)?;
    sys::bind_to(socket.as_fd(), path).map_err(at(path))?;
    // Own the file at once, so a step below that fails removes it.
    let file = SocketFile {
        path: path.to_path_buf(),
        identity: identity(&fs::symlink_metadata(path)?),
    };
    sys::listen_on(socket.as_fd(), BACKLOG)?;
    Ok((UnixListener::from(socket), file))
}

/// Binds the hand-off socket for the instance directory `instance`: in the
/// runtime directory, else in the instance directory. `None` means neither
/// path fits or works, and the caller should use TCP. The caller holds the
/// instance guard, so no other launch of this profile binds at once.
pub(super) fn bind(instance: &Path, runtime: &Runtime) -> Option<(UnixListener, SocketFile)> {
    // Two spellings of one profile reach one program.
    let instance = fs::canonicalize(instance).ok()?;
    for (path, steps) in candidates(&instance, runtime) {
        match bind_at(&path, &steps) {
            Ok(bound) => return Some(bound),
            Err(error) => eprintln!("Not handing off through {} — {error}", path.display()),
        }
    }
    None
}

/// Opens the lock at `path` for reading: never through a symlink, never
/// waiting on a FIFO, and only when the descriptor it opened is a regular
/// file this user owns.
pub(super) fn open_lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() || metadata.uid() != sys::euid() {
        return Err(refused(path, "is not this user's lock"));
    }
    Ok(file)
}

/// Whether `socket`, read from the lock in the instance directory
/// `instance`, can be that profile's socket: the instance directory's own,
/// or one named for the profile. Any other path may be another program's
/// socket, which must never be sent a hand-off.
pub(super) fn in_scope(socket: &Path, instance: &Path) -> bool {
    let Ok(instance) = fs::canonicalize(instance) else {
        return false;
    };
    // Spelled the one way that names it plainly: absolute, with no `.`,
    // `..`, doubled or trailing slash, and no NUL.
    let normal: PathBuf = socket.components().collect();
    let plain = socket.is_absolute()
        && normal.as_os_str() == socket.as_os_str()
        && !socket.components().any(|part| part == Component::ParentDir)
        && fits(socket)
        && !socket.as_os_str().as_bytes().contains(&0);
    plain
        && (socket == instance.join(FALLBACK_NAME)
            || socket.file_name() == Some(OsStr::new(&socket_name(&instance))))
}

/// Whether `metadata` describes a real socket, not a symlink to one, that
/// `user` owns.
fn is_users_socket(metadata: &fs::Metadata, user: u32) -> bool {
    metadata.file_type().is_socket() && metadata.uid() == user
}

/// Connects to the socket at `path`, which a lock named and `in_scope`
/// accepted, once its directory and the socket itself are this user's. A
/// socket that is gone reads as a refused connection: nothing is running
/// behind the lock.
pub(super) fn connect(path: &Path) -> io::Result<UnixStream> {
    // Others may read the instance directory; a directory that holds runtime
    // sockets is closed to them.
    let forbidden = if path.file_name() == Some(OsStr::new(FALLBACK_NAME)) {
        OTHERS_WRITE
    } else {
        OTHERS
    };
    owned_directory(path.parent().unwrap_or(Path::new("/")), forbidden).map_err(gone_if_missing)?;
    let metadata = fs::symlink_metadata(path).map_err(gone_if_missing)?;
    if !is_users_socket(&metadata, sys::euid()) {
        return Err(refused(path, "is not this user's instance socket"));
    }
    connect_within(path, TIMEOUT).map_err(gone_if_missing)
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::{
            ffi::OsStringExt as _,
            fs::{PermissionsExt as _, symlink},
        },
        sync::mpsc,
        thread,
    };

    use super::{
        super::{
            Claim, GUARD_NAME, HELLO_TIMEOUT, Handoff, InstanceError, LOCK_MAGIC, LOCK_NAME,
            Primary, ProfileLockError, TOKEN_BYTES, claim_with, hex,
        },
        *,
    };

    const APP_ID: &str = "io.github.poipoi300.Leafturn";

    /// A directory with a short path, so a socket inside it always fits in
    /// `sun_path` however long `TMPDIR` is. Like a runtime directory, only
    /// this user may enter it.
    fn short() -> tempfile::TempDir {
        let directory = tempfile::Builder::new()
            .prefix("lt-")
            .tempdir_in("/tmp")
            .unwrap();
        chmod(directory.path(), 0o700);
        directory
    }

    fn handoff(arguments: &[&str]) -> Handoff {
        Handoff {
            directory: std::env::temp_dir(),
            arguments: arguments.iter().map(OsString::from).collect(),
            new_window: false,
        }
    }

    fn runtime(directory: &Path) -> Runtime {
        Runtime {
            directory: Some(directory.to_path_buf()),
            flatpak_id: None,
        }
    }

    fn sandbox(directory: &Path, id: &str) -> Runtime {
        Runtime {
            flatpak_id: Some(id.into()),
            ..runtime(directory)
        }
    }

    fn primary(instance: &Path, runtime: &Runtime) -> Primary {
        match claim_with(instance, &handoff(&[]), runtime).unwrap() {
            Claim::Primary(primary) => primary,
            Claim::Delivered => panic!("nothing was running"),
        }
    }

    fn socket_of(primary: &Primary) -> PathBuf {
        primary.lock.socket().unwrap()
    }

    /// Secures the runtime directories and returns where the socket for
    /// `profile` goes in them.
    fn runtime_socket(runtime: &Runtime, profile: &Path) -> PathBuf {
        let steps = runtime.resolved_steps().unwrap();
        for step in &steps {
            step.secure().unwrap();
        }
        let canonical = fs::canonicalize(profile).unwrap();
        steps.last().unwrap().path.join(socket_name(&canonical))
    }

    /// Where the socket for `profile` goes when the runtime directory fails.
    fn fallback_socket(profile: &Path) -> PathBuf {
        fs::canonicalize(profile).unwrap().join(FALLBACK_NAME)
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn lock_naming(socket: &Path) -> String {
        let endpoint = format!("unix:{}", hex(socket.as_os_str().as_bytes()));
        format!("{LOCK_MAGIC}\n{endpoint}\n{}\n", hex(&[3; TOKEN_BYTES]))
    }

    /// A listener that never accepts, and whether anything connected to it.
    fn bystander(path: &Path) -> UnixListener {
        let listener = UnixListener::bind(path).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }

    fn untouched(listener: &UnixListener) -> bool {
        listener
            .accept()
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
    }

    /// Sends `sent` from a second launch and returns what the running
    /// program received.
    fn hand_off(primary: &Primary, instance: &Path, runtime: &Runtime, sent: &Handoff) -> Handoff {
        thread::scope(|scope| {
            let receiver = scope.spawn(|| primary.server.wait().unwrap());
            assert!(matches!(
                claim_with(instance, sent, runtime).unwrap(),
                Claim::Delivered
            ));
            receiver.join().unwrap()
        })
    }

    /// Claims on another thread, failing if the claim does not finish in
    /// time instead of hanging the test.
    fn claim_in_time(instance: &Path, runtime: &Runtime) -> Result<Claim, InstanceError> {
        let (sender, receiver) = mpsc::channel();
        let (instance, runtime) = (instance.to_path_buf(), runtime.clone());
        thread::spawn(move || {
            let _ = sender.send(claim_with(&instance, &handoff(&[]), &runtime));
        });
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the claim waited")
    }

    #[test]
    fn the_session_decides_the_socket_directories() {
        let base = PathBuf::from("/run/user/1000");
        let steps = |directory: Option<&str>, id: Option<&str>| {
            Runtime {
                directory: directory.map(PathBuf::from),
                flatpak_id: id.map(OsString::from),
            }
            .steps()
        };
        assert_eq!(steps(None, None), None);
        assert_eq!(steps(Some("run/user"), Some(APP_ID)), None, "relative");
        assert_eq!(steps(Some("/run/user/../1000"), None), None, "parent");
        let native = vec![
            Step::existing(base.clone(), OTHERS),
            Step::made(base.join("leafturn"), OTHERS),
        ];
        assert_eq!(steps(Some("/run/user/1000"), None), Some(native.clone()));
        assert_eq!(
            steps(Some("/run/user/1000/"), None),
            Some(native.clone()),
            "a trailing slash is dropped"
        );
        assert_eq!(
            steps(Some("/run/user/1000"), Some(APP_ID)),
            Some(vec![
                Step::existing(base.clone(), OTHERS),
                Step::made(base.join("app"), OTHERS_WRITE),
                Step::made(base.join("app").join(APP_ID), OTHERS),
            ])
        );
        // An ID that is not one plain name is not a sandbox's; with a
        // trailing slash the kernel would follow a symlinked app directory.
        let trailing = format!("{APP_ID}/");
        for odd in ["", "..", ".", "a/b", "/abs", trailing.as_str()] {
            assert_eq!(
                steps(Some("/run/user/1000"), Some(odd)),
                Some(native.clone()),
                "{odd:?}"
            );
        }
        let session = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        assert_eq!(Runtime::from_env().directory, session);
    }

    #[test]
    fn socket_names_are_stable_short_and_distinct_per_profile() {
        let deep = PathBuf::from(format!("/{}", vec!["d".repeat(200); 4].join("/")));
        let name = socket_name(&deep);
        assert_eq!(name, socket_name(&deep));
        assert_eq!(name.len(), "inst-.sock".len() + 16);
        assert_ne!(socket_name(Path::new("/a")), socket_name(Path::new("/b")));
        // FNV-1a of nothing is its offset basis, so the hash never changes
        // between builds.
        assert_eq!(socket_name(Path::new("")), "inst-cbf29ce484222325.sock");
    }

    #[test]
    fn a_second_launch_hands_off_over_the_runtime_socket() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let running = primary(profile.path(), &runtime);
        let socket = socket_of(&running);
        assert_eq!(socket, runtime_socket(&runtime, profile.path()));
        assert_eq!(mode(&session.path().join(NATIVE_DIRECTORY)), 0o700);
        assert_eq!(mode(&socket), 0o600);
        let lock = fs::read_to_string(profile.path().join(LOCK_NAME)).unwrap();
        assert!(lock.lines().nth(1).unwrap().starts_with("unix:"), "{lock}");
        for (number, new_window) in [(0, false), (1, true), (2, false)] {
            let sent = Handoff {
                new_window,
                ..handoff(&[&format!("{number}.cbz"), "-x.cbz"])
            };
            assert_eq!(hand_off(&running, profile.path(), &runtime, &sent), sent);
        }
        drop(running);
        assert!(!socket.exists());
        assert!(!profile.path().join(LOCK_NAME).exists());
    }

    #[test]
    fn flatpak_instances_meet_in_the_shared_app_directory() {
        let session = short();
        let profile = short();
        // Bubblewrap leaves `app` readable inside the sandbox.
        let app = session.path().join("app");
        fs::create_dir(&app).unwrap();
        chmod(&app, 0o755);
        let sandbox = sandbox(session.path(), APP_ID);
        let running = primary(profile.path(), &sandbox);
        let shared = app.join(APP_ID);
        assert_eq!(socket_of(&running).parent(), Some(shared.as_path()));
        assert_eq!(mode(&shared), 0o700);
        // A second `flatpak run` sees the same runtime and profile.
        let sent = handoff(&["book.cbz"]);
        assert_eq!(hand_off(&running, profile.path(), &sandbox, &sent), sent);
    }

    #[test]
    fn flatpak_app_symlink_targets_are_narrowly_resolved() {
        let base = Path::new("/run/user/1000");
        assert_eq!(
            flatpak_app_target(base, Path::new(FLATPAK_APP_LINK)),
            Some((
                PathBuf::from("/run/flatpak"),
                PathBuf::from("/run/flatpak/app"),
            ))
        );
        assert_eq!(
            flatpak_app_target(base, Path::new("/run/flatpak/app")),
            Some((
                PathBuf::from("/run/flatpak"),
                PathBuf::from("/run/flatpak/app"),
            ))
        );
        assert_eq!(
            flatpak_app_target(Path::new("/"), Path::new(FLATPAK_APP_LINK)),
            None
        );
        assert_eq!(
            flatpak_app_target(Path::new("/x"), Path::new(FLATPAK_APP_LINK)),
            None
        );
        for other in ["../other", "/tmp/app", "../../flatpak/other"] {
            assert_eq!(flatpak_app_target(base, Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn flatpak_instances_follow_the_shared_app_symlink() {
        // Flatpak 1.14+ mounts `/run/flatpak/app/<id>` and symlinks
        // `$XDG_RUNTIME_DIR/app -> ../../flatpak/app` from `/run/user/<uid>`.
        let root = short();
        let runtime_dir = root.path().join("user/1000");
        let flatpak = root.path().join("flatpak");
        let flatpak_app = flatpak.join("app");
        let shared = flatpak_app.join(APP_ID);
        fs::create_dir_all(&runtime_dir).unwrap();
        chmod(&runtime_dir, 0o700);
        fs::create_dir_all(&shared).unwrap();
        // Bubblewrap can leave intermediate directories 0755 while the app dir
        // itself stays 0700.
        chmod(&flatpak, 0o755);
        chmod(&flatpak_app, 0o755);
        chmod(&shared, 0o700);
        symlink(FLATPAK_APP_LINK, runtime_dir.join("app")).unwrap();

        // Use a deep profile so the fallback `instance.sock` cannot fit in
        // `sun_path`: only the resolved Flatpak runtime directory can hold a
        // Unix socket.
        let deep_root = short();
        let profile = deep_root.path().join(vec!["p".repeat(60); 2].join("/"));
        let sandbox = sandbox(&runtime_dir, APP_ID);
        let running = primary(&profile, &sandbox);
        let socket = socket_of(&running);
        assert_eq!(socket.parent(), Some(shared.as_path()));
        assert_eq!(mode(&socket), 0o600);
        let sent = handoff(&["flatpak.cbz"]);
        assert_eq!(hand_off(&running, &profile, &sandbox, &sent), sent);

        // Stale recovery after an ungraceful exit still rebinds there.
        running.kill();
        assert!(socket.exists());
        let recovered = primary(&profile, &sandbox);
        assert_eq!(socket_of(&recovered), socket);
        drop(recovered);
        assert!(!socket.exists());
    }

    #[test]
    fn untrusted_flatpak_app_symlinks_and_targets_are_refused() {
        let root = short();
        let runtime_dir = root.path().join("user/1000");
        fs::create_dir_all(&runtime_dir).unwrap();
        chmod(&runtime_dir, 0o700);
        let profile = short();
        let fallback = fallback_socket(profile.path());
        let sandbox_rt = sandbox(&runtime_dir, APP_ID);

        // An `app` symlink pointing anywhere other than Flatpak's own target
        // is refused and its target stays untouched.
        let elsewhere = short();
        symlink(elsewhere.path(), runtime_dir.join("app")).unwrap();
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        drop(running);
        fs::remove_file(runtime_dir.join("app")).unwrap();

        // A dangling `app -> ../../flatpak/app` does not create `flatpak/`.
        symlink(FLATPAK_APP_LINK, runtime_dir.join("app")).unwrap();
        let flatpak = root.path().join("flatpak");
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert!(!flatpak.exists());
        drop(running);

        // A symlinked `flatpak` directory is refused without touching its target.
        symlink(elsewhere.path(), &flatpak).unwrap();
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        drop(running);
        fs::remove_file(&flatpak).unwrap();

        // Group-writable `flatpak`, symlinked `flatpak/app`, and group-writable
        // `flatpak/app` are all refused.
        let flatpak_app = flatpak.join("app");
        fs::create_dir(&flatpak).unwrap();
        chmod(&flatpak, 0o770);
        fs::create_dir(&flatpak_app).unwrap();
        chmod(&flatpak_app, 0o700);
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(&flatpak_app).unwrap().count(), 0);
        drop(running);

        chmod(&flatpak, 0o700);
        fs::remove_dir(&flatpak_app).unwrap();
        symlink(elsewhere.path(), &flatpak_app).unwrap();
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        drop(running);
        fs::remove_file(&flatpak_app).unwrap();

        fs::create_dir(&flatpak_app).unwrap();
        chmod(&flatpak_app, 0o770);
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(&flatpak_app).unwrap().count(), 0);
        drop(running);

        // A symlinked or group/world-readable `<id>` directory is refused.
        chmod(&flatpak_app, 0o700);
        symlink(elsewhere.path(), flatpak_app.join(APP_ID)).unwrap();
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        drop(running);
        fs::remove_file(flatpak_app.join(APP_ID)).unwrap();

        let app_id_dir = flatpak_app.join(APP_ID);
        fs::create_dir(&app_id_dir).unwrap();
        chmod(&app_id_dir, 0o755);
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(&app_id_dir).unwrap().count(), 0);
        drop(running);

        // An untrusted `$XDG_RUNTIME_DIR` (open to the group) refuses the
        // `app` symlink even when `flatpak/app/<id>` itself is private.
        chmod(&app_id_dir, 0o700);
        chmod(&runtime_dir, 0o770);
        let running = primary(profile.path(), &sandbox_rt);
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(&app_id_dir).unwrap().count(), 0);
        drop(running);
        chmod(&runtime_dir, 0o700);
    }

    #[test]
    fn profiles_in_one_session_never_share_a_socket() {
        let session = short();
        let runtime = runtime(session.path());
        let (first, second) = (short(), short());
        let one = primary(first.path(), &runtime);
        let two = primary(second.path(), &runtime);
        assert_ne!(socket_of(&one), socket_of(&two));
        let sent = handoff(&["two.cbz"]);
        assert_eq!(hand_off(&two, second.path(), &runtime, &sent), sent);
    }

    #[test]
    fn a_deep_profile_still_fits_and_no_room_falls_back_to_tcp() {
        let session = short();
        let root = short();
        let deep = root.path().join(vec!["d".repeat(100); 4].join("/"));
        let running = primary(&deep, &runtime(session.path()));
        let socket = socket_of(&running);
        assert!(fits(&socket), "{}", socket.display());
        drop(running);
        // No runtime directory: the socket sits beside a short profile's lock.
        let profile = short();
        let alone = primary(profile.path(), &Runtime::default());
        assert_eq!(socket_of(&alone), fallback_socket(profile.path()));
        drop(alone);
        // Neither path fits: the hand-off uses loopback TCP.
        let long_session = session.path().join("r".repeat(100));
        DirBuilder::new().mode(0o700).create(&long_session).unwrap();
        let tcp = primary(&deep, &runtime(&long_session));
        assert!(tcp.lock.socket().is_none());
        let lock = fs::read_to_string(deep.join(LOCK_NAME)).unwrap();
        assert!(
            lock.lines().nth(1).unwrap().parse::<u16>().is_ok(),
            "{lock}"
        );
        let sent = handoff(&["tcp.cbz"]);
        assert_eq!(hand_off(&tcp, &deep, &runtime(&long_session), &sent), sent);
    }

    #[test]
    fn a_socket_left_by_a_dead_program_is_cleared() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let path = runtime_socket(&runtime, profile.path());
        // A program that died leaves its socket file behind.
        drop(UnixListener::bind(&path).unwrap());
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), path);
        // The program dies without withdrawing: its lock and socket stay.
        let lock = running.lock.address.path.clone();
        let contents = running.lock.address.contents.clone();
        running.kill();
        assert!(path.exists());
        let again = primary(profile.path(), &runtime);
        assert_ne!(fs::read_to_string(&lock).unwrap(), contents);
        assert_eq!(socket_of(&again), path);
        drop(again);
        // A lock whose socket vanished, as `/run` empties at logout, is
        // stale too, and so is one whose whole directory went.
        fs::write(&lock, &contents).unwrap();
        drop(primary(profile.path(), &runtime));
        fs::write(&lock, &contents).unwrap();
        fs::remove_dir(path.parent().unwrap()).unwrap();
        drop(primary(profile.path(), &runtime));
    }

    #[test]
    fn a_socket_that_vanishes_while_it_is_cleared_counts_as_cleared() {
        let session = short();
        let path = session.path().join("stale.sock");
        let missing = connect_within(&path, TIMEOUT).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(is_gone(&gone_if_missing(missing)));
        remove_if_present(&path).unwrap();
        // Another launch's cleanup races this one's at every step.
        for _ in 0..100 {
            drop(UnixListener::bind(&path).unwrap());
            let rival = path.clone();
            let remover = thread::spawn(move || remove_if_present(&rival));
            clear_stale(&path).unwrap();
            remover.join().unwrap().unwrap();
            assert!(!path.exists());
        }
    }

    #[test]
    fn a_tcp_program_that_stops_listening_is_not_mistaken_for_whatever_takes_its_port() {
        let session = short();
        let profile = short();
        // No socket path fits, so the program listens on loopback TCP.
        let long_session = session.path().join("r".repeat(100));
        DirBuilder::new().mode(0o700).create(&long_session).unwrap();
        let runtime = runtime(&long_session);
        let deep = profile.path().join(vec!["d".repeat(100); 4].join("/"));
        let Primary { server, lock } = primary(&deep, &runtime);
        let text = fs::read_to_string(deep.join(LOCK_NAME)).unwrap();
        let port: u16 = text.lines().nth(1).unwrap().parse().unwrap();
        drop(server);
        // Another program takes the port the lock named, unless a parallel
        // test took it first.
        let stranger = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).ok();
        if let Some(stranger) = &stranger {
            stranger.set_nonblocking(true).unwrap();
        }
        let started = std::time::Instant::now();
        let refused = claim_with(&deep, &handoff(&["late.cbz"]), &runtime);
        assert!(
            matches!(
                refused,
                Err(InstanceError::Profile(ProfileLockError::Busy { .. }))
            ),
            "{refused:?}"
        );
        // Not after the stranger failed to send the hello.
        assert!(started.elapsed() < HELLO_TIMEOUT);
        assert!(stranger.is_none_or(|stranger| {
            stranger
                .accept()
                .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
        }));
        drop(lock);
    }

    #[test]
    fn a_live_socket_the_lock_does_not_name_is_left_and_later_launches_meet() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let mut running = primary(profile.path(), &runtime);
        let socket = socket_of(&running);
        // A launch that still listens but never took the profile, as an
        // older build's did for a moment: the next launch takes the profile
        // and leaves the live socket alone.
        drop(running.lock.profile.take());
        let next = primary(profile.path(), &runtime);
        assert!(socket.exists());
        assert_eq!(socket_of(&next), fallback_socket(profile.path()));
        // Later launches reach the program the lock now names.
        let sent = handoff(&["later.cbz"]);
        assert_eq!(hand_off(&next, profile.path(), &runtime, &sent), sent);
        let error = clear_stale(&socket).unwrap_err();
        assert!(error.to_string().contains("lock does not name"), "{error}");
        drop(running);
    }

    #[test]
    fn an_untrusted_runtime_directory_gets_no_socket_and_no_subdirectory() {
        let profile = short();
        let fallback = fallback_socket(profile.path());
        // Missing: the runtime directory is the session's to make.
        let gone = short().path().to_path_buf();
        let running = primary(profile.path(), &runtime(&gone));
        assert_eq!(socket_of(&running), fallback);
        assert!(!gone.exists());
        drop(running);
        // Open to the group, as `XDG_RUNTIME_DIR=/tmp` would be.
        let session = short();
        chmod(session.path(), 0o770);
        let running = primary(profile.path(), &runtime(session.path()));
        assert_eq!(socket_of(&running), fallback);
        assert!(!session.path().join(NATIVE_DIRECTORY).exists());
        drop(running);
        // A symlink to a private directory: whoever placed it chose where
        // sockets go.
        let elsewhere = short();
        let link = session.path().join("link");
        symlink(elsewhere.path(), &link).unwrap();
        let running = primary(profile.path(), &runtime(&link));
        assert_eq!(socket_of(&running), fallback);
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        drop(running);
        // A directory another user owns, when this one is not root.
        if sys::euid() != 0 {
            let error = owned_directory(Path::new("/"), OTHERS_WRITE).unwrap_err();
            assert!(error.to_string().contains("another user"), "{error}");
        }
    }

    #[test]
    fn an_unsafe_socket_directory_is_passed_over() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let directory = session.path().join(NATIVE_DIRECTORY);
        fs::create_dir(&directory).unwrap();
        chmod(&directory, 0o770);
        let error = Step::made(directory.clone(), OTHERS).secure().unwrap_err();
        assert!(error.to_string().contains("open to other users"), "{error}");
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), fallback_socket(profile.path()));
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        drop(running);
        // A symlink to a private directory is passed over too.
        fs::remove_dir(&directory).unwrap();
        let elsewhere = short();
        symlink(elsewhere.path(), &directory).unwrap();
        let error = Step::made(directory.clone(), OTHERS).secure().unwrap_err();
        assert!(error.to_string().contains("not a directory"), "{error}");
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), fallback_socket(profile.path()));
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        drop(running);
        // A directory that cannot be made is reported with its path.
        let blocked = session.path().join("file");
        fs::write(&blocked, "").unwrap();
        let error = Step::made(blocked.join("sub"), OTHERS)
            .secure()
            .unwrap_err();
        assert!(error.to_string().contains("file/sub"), "{error}");
    }

    #[test]
    fn a_trailing_slash_app_id_cannot_reach_through_a_symlinked_app_directory() {
        let session = short();
        let profile = short();
        let app = session.path().join("app");
        DirBuilder::new().mode(0o700).create(&app).unwrap();
        let elsewhere = short();
        symlink(elsewhere.path(), app.join(APP_ID)).unwrap();
        // The plain ID finds the symlink and passes it over.
        let running = primary(profile.path(), &sandbox(session.path(), APP_ID));
        assert_eq!(socket_of(&running), fallback_socket(profile.path()));
        drop(running);
        // With a trailing slash the ID is no sandbox's at all.
        let slashed = format!("{APP_ID}/");
        let running = primary(profile.path(), &sandbox(session.path(), &slashed));
        let native = session.path().join(NATIVE_DIRECTORY);
        assert_eq!(socket_of(&running).parent(), Some(native.as_path()));
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_runtime_directory_that_cannot_hold_the_socket_is_passed_over() {
        // As when a launch under sudo left a root-owned directory: it is
        // private, but this user cannot bind in it.
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let directory = session.path().join(NATIVE_DIRECTORY);
        Step::made(directory.clone(), OTHERS).secure().unwrap();
        chmod(&directory, 0o500);
        if fs::write(directory.join("probe"), "").is_ok() {
            // Running as root, which may write anywhere: nothing to fall from.
            return;
        }
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), fallback_socket(profile.path()));
        let sent = handoff(&["book.cbz"]);
        assert_eq!(hand_off(&running, profile.path(), &runtime, &sent), sent);
        // A profile directory that cannot be resolved falls back to TCP.
        assert!(bind(&session.path().join("missing"), &runtime).is_none());
        chmod(&directory, 0o700);
    }

    #[test]
    fn an_instance_directory_others_may_write_gets_no_socket() {
        let profile = short();
        chmod(profile.path(), 0o777);
        let running = primary(profile.path(), &Runtime::default());
        assert!(running.lock.socket().is_none());
        assert!(!fallback_socket(profile.path()).exists());
        drop(running);
        chmod(profile.path(), 0o700);
    }

    #[test]
    fn something_other_than_a_socket_at_the_socket_path_is_left_alone() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let path = runtime_socket(&runtime, profile.path());
        let target = session.path().join("target");
        fs::write(&target, "keep").unwrap();
        symlink(&target, &path).unwrap();
        let error = clear_stale(&path).unwrap_err();
        assert!(error.to_string().contains("not a socket"), "{error}");
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), fallback_socket(profile.path()));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        drop(running);
        fs::remove_file(&path).unwrap();
        fs::write(&path, "plain").unwrap();
        drop(primary(profile.path(), &runtime));
        assert_eq!(fs::read_to_string(&path).unwrap(), "plain");
    }

    #[test]
    fn only_this_users_socket_in_a_safe_directory_is_sent_a_handoff() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let running = primary(profile.path(), &runtime);
        let socket = socket_of(&running);
        let metadata = fs::symlink_metadata(&socket).unwrap();
        assert!(is_users_socket(&metadata, sys::euid()));
        // A socket that another user owns is never sent the token.
        assert!(!is_users_socket(&metadata, sys::euid().wrapping_add(1)));
        let lock = running.lock.address.path.clone();
        let contents = running.lock.address.contents.clone();
        // It stays published, and holds the profile, but no longer listens.
        running.lock.address.abandon();
        std::mem::forget(running.lock);
        drop(running.server);
        // The published socket was swapped for a symlink to another one.
        fs::remove_file(&socket).unwrap();
        let other = session.path().join("other.sock");
        let listener = bystander(&other);
        symlink(&other, &socket).unwrap();
        let error = claim_with(profile.path(), &handoff(&["a.cbz"]), &runtime).unwrap_err();
        assert!(error.to_string().contains("not this user's"), "{error}");
        assert_eq!(fs::read_to_string(&lock).unwrap(), contents);
        assert!(untouched(&listener));
        // The socket's directory opened to the group is refused as well.
        fs::remove_file(&socket).unwrap();
        let _rebound = UnixListener::bind(&socket).unwrap();
        chmod(socket.parent().unwrap(), 0o770);
        let error = claim_with(profile.path(), &handoff(&["a.cbz"]), &runtime).unwrap_err();
        assert!(error.to_string().contains("open to other users"), "{error}");
        chmod(socket.parent().unwrap(), 0o700);
    }

    #[test]
    fn a_lock_that_names_another_programs_socket_is_replaced_without_sending() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let lock = profile.path().join(LOCK_NAME);
        // This user's agent socket, which a crafted lock in an unpacked
        // portable profile might name.
        let agent = session.path().join("S.agent");
        let listener = bystander(&agent);
        fs::write(&lock, lock_naming(&agent)).unwrap();
        let running = primary(profile.path(), &runtime);
        assert!(untouched(&listener));
        assert_ne!(fs::read_to_string(&lock).unwrap(), lock_naming(&agent));
        drop(running);
        // A path named for this profile but spelled to reach elsewhere.
        let named = session
            .path()
            .join(socket_name(&fs::canonicalize(profile.path()).unwrap()));
        let spelled = PathBuf::from(format!("{}/", named.display()));
        fs::write(&lock, lock_naming(&spelled)).unwrap();
        drop(primary(profile.path(), &runtime));
    }

    #[test]
    fn only_this_profiles_socket_paths_are_in_scope() {
        let profile = short();
        let canonical = fs::canonicalize(profile.path()).unwrap();
        let named = Path::new("/run/user/1000/leafturn").join(socket_name(&canonical));
        assert!(in_scope(&canonical.join(FALLBACK_NAME), profile.path()));
        assert!(in_scope(&named, profile.path()));
        let spelled = |text: String| !in_scope(Path::new(&text), profile.path());
        let named_text = named.display().to_string();
        assert!(spelled(format!("{named_text}/")), "trailing slash");
        assert!(
            spelled(named_text.replace("/leafturn/", "//leafturn/")),
            "double slash"
        );
        assert!(spelled(named_text.replace("/leafturn/", "/./")), "dot");
        assert!(
            spelled(named_text.replace("/leafturn/", "/x/../")),
            "parent"
        );
        assert!(
            spelled(named_text.trim_start_matches('/').to_owned()),
            "relative"
        );
        assert!(
            spelled(format!("{}/S.gpg-agent", canonical.display())),
            "other name"
        );
        assert!(
            spelled(format!("/{}/{}", "d".repeat(100), socket_name(&canonical))),
            "long"
        );
        let nul =
            OsString::from_vec([b"/a\0/".as_slice(), socket_name(&canonical).as_bytes()].concat());
        assert!(!in_scope(Path::new(&nul), profile.path()));
        assert!(!in_scope(&named, &profile.path().join("missing")));
    }

    #[test]
    fn a_planted_lock_is_never_followed_waited_on_or_read_whole() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let lock = profile.path().join(LOCK_NAME);
        // A symlink to this user's file: the link goes, the file stays.
        let target = session.path().join("target");
        fs::write(&target, "keep").unwrap();
        symlink(&target, &lock).unwrap();
        assert!(matches!(
            claim_in_time(profile.path(), &runtime),
            Ok(Claim::Primary(_))
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        // A FIFO no one writes to.
        sys::make_fifo(&lock);
        assert!(matches!(
            claim_in_time(profile.path(), &runtime),
            Ok(Claim::Primary(_))
        ));
        // A live program's lock with a line too many, or padded far past
        // any lock's size, is not that program's lock: nothing is handed
        // to it, and the launch cannot take the profile from it.
        let live = primary(profile.path(), &runtime);
        let real = live.lock.address.contents.clone();
        for planted in [
            format!("{real}extra\n"),
            format!("{real}{}", "#".repeat(600)),
        ] {
            fs::write(&lock, &planted).unwrap();
            assert!(matches!(
                claim_in_time(profile.path(), &runtime),
                Err(InstanceError::Profile(ProfileLockError::Busy { .. }))
            ));
        }
        drop(live);
        // A file another user owns, when this one is not root.
        if sys::euid() != 0 {
            let error = open_lock(Path::new("/etc/passwd")).unwrap_err();
            assert!(
                error.to_string().contains("not this user's lock"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_symlinked_guard_is_refused_and_its_target_is_never_made() {
        let session = short();
        let profile = short();
        let target = session.path().join("made-by-guard");
        symlink(&target, profile.path().join(GUARD_NAME)).unwrap();
        let error =
            claim_with(profile.path(), &handoff(&[]), &runtime(session.path())).unwrap_err();
        assert!(error.to_string().contains("instance guard"), "{error}");
        assert!(!target.exists());
    }

    #[test]
    fn a_listener_with_a_full_queue_times_out_instead_of_holding_the_launch() {
        let session = short();
        let path = session.path().join("full.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // A queue of one that is never accepted from: the third connect
        // would wait for ever.
        sys::listen_on(listener.as_fd(), 1).unwrap();
        let mut outcomes = (0..3).map(|_| connect_within(&path, Duration::from_millis(100)));
        assert!(outcomes.next().unwrap().is_ok());
        assert!(outcomes.next().unwrap().is_ok());
        let error = outcomes.next().unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("in time"), "{error}");
        // A deadline already past gives up before connecting.
        let error = connect_within(&path, Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn withdrawing_leaves_a_socket_another_program_bound() {
        let session = short();
        let profile = short();
        let running = primary(profile.path(), &runtime(session.path()));
        let socket = socket_of(&running);
        // Another program replaced the socket after judging it stale.
        fs::remove_file(&socket).unwrap();
        let _replacement = UnixListener::bind(&socket).unwrap();
        drop(running);
        assert!(socket.exists());
    }
}
