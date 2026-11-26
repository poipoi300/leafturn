//! The Linux hand-off socket: a Unix domain socket in the session's runtime
//! directory, so a sandbox without network access still reaches the running
//! program.
//!
//! Flatpak shares `$XDG_RUNTIME_DIR/app/$FLATPAK_ID` between every instance
//! of an app, and a native launch uses `$XDG_RUNTIME_DIR/leafturn`. The
//! socket's name is a hash of the canonical instance directory, so profiles
//! never share a socket and the path stays short however deep the profile
//! lies. When the session has no runtime directory, or the socket cannot be
//! made there, it sits in the instance directory itself, and when neither
//! works the caller falls back to loopback TCP. Senders follow the path the
//! lock names, so a launch that fell back is still reached.
//!
//! The socket is `0600` and its directory must belong to this user; the
//! runtime subdirectory must also be a real directory no one else can enter.
//! A sender connects only to a socket owned by whoever wrote the lock, which
//! trusts the instance directory exactly as much as the TCP lock did.
//!
//! A sender that cannot see the published socket, such as a sandbox given
//! a native launch's profile, takes it for stale, as it does after logout
//! empties `/run`; the two then run apart.

use std::{
    ffi::OsString,
    fs::{self, DirBuilder},
    io,
    os::unix::{
        ffi::OsStrExt as _,
        fs::{DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _},
        net::{UnixListener, UnixStream},
    },
    path::{Component, Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use super::TIMEOUT;

/// The bytes in `sockaddr_un.sun_path`, which must also hold the closing NUL.
const SUN_PATH: usize = 108;
/// The socket's name in the instance directory when the runtime directory
/// cannot hold it.
const FALLBACK_NAME: &str = "instance.sock";
/// The runtime subdirectory a native launch keeps its sockets in.
const NATIVE_DIRECTORY: &str = "leafturn";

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

    /// The directory sockets live in, when the session has one. A relative
    /// `XDG_RUNTIME_DIR` is ignored, as the XDG specification asks, and an
    /// app ID that is not a single name is not a sandbox's.
    fn socket_directory(&self) -> Option<PathBuf> {
        let base = self.directory.as_ref().filter(|base| base.is_absolute())?;
        let sandbox = self.flatpak_id.as_deref().map(Path::new).filter(|id| {
            matches!(
                id.components().collect::<Vec<_>>()[..],
                [Component::Normal(_)]
            )
        });
        Some(match sandbox {
            Some(id) => base.join("app").join(id),
            None => base.join(NATIVE_DIRECTORY),
        })
    }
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

/// Names what failed, keeping the system's kind of error.
fn context(what: &'static str) -> impl FnOnce(io::Error) -> io::Error {
    move |error| io::Error::new(error.kind(), format!("{what}: {error}"))
}

/// Makes `directory` if it is missing, and refuses one that is a symlink,
/// not a directory, or open to other users.
fn private_directory(directory: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(context("cannot create the runtime socket directory"))?;
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.file_type().is_dir() {
        return Err(refused(directory, "is not a directory"));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(refused(directory, "is open to other users"));
    }
    Ok(())
}

/// Connects to `path`, giving up after `timeout`: a listener whose queue is
/// full holds a connect, and with it the instance guard, until it accepts.
/// The standard library has no connect timeout for Unix sockets, so the
/// connect runs on a thread of its own; one that gives up is left blocked
/// until that listener accepts or closes, and its connection is then dropped.
fn connect_within(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let (sender, receiver) = mpsc::channel();
    let target = path.to_path_buf();
    thread::Builder::new()
        .name("lt-instance-connect".to_owned())
        .spawn(move || sender.send(UnixStream::connect(target)))?;
    receiver.recv_timeout(timeout).unwrap_or_else(|error| {
        let reason = match error {
            mpsc::RecvTimeoutError::Timeout => "did not accept a connection in time",
            mpsc::RecvTimeoutError::Disconnected => "could not be connected to",
        };
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{} {reason}", path.display()),
        ))
    })
}

/// Removes a socket left at `path` by a program that died. Only a socket that
/// refuses connections is removed: anything else at the path is refused, and
/// a socket that answers belongs to a program this profile's lock does not
/// name.
fn clear_stale(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    if !metadata.file_type().is_socket() {
        return Err(refused(path, "is not a socket"));
    }
    match connect_within(path, TIMEOUT) {
        Ok(_) => Err(refused(path, "is held by a program the lock does not name")),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(path),
        Err(error) => Err(error),
    }
}

/// Binds a socket at `path`, first making `private` the private directory
/// that holds it when the path is in the runtime directory.
fn bind_at(path: &Path, private: Option<&Path>) -> io::Result<(UnixListener, SocketFile)> {
    if let Some(directory) = private {
        private_directory(directory)?;
    }
    clear_stale(path)?;
    let listener = UnixListener::bind(path).map_err(context("cannot listen"))?;
    // Own the file at once, so a step below that fails removes it.
    let mut socket = SocketFile {
        path: path.to_path_buf(),
        identity: identity(&fs::symlink_metadata(path)?),
    };
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let metadata = fs::symlink_metadata(path)?;
    socket.identity = identity(&metadata);
    // The socket was made by this process, so its owner is this user: a
    // directory someone else owns could swap it after it is published.
    let parent = path.parent().unwrap_or(Path::new("/"));
    if fs::metadata(parent)?.uid() != metadata.uid() {
        return Err(refused(parent, "belongs to another user"));
    }
    Ok((listener, socket))
}

/// Binds the hand-off socket for the instance directory `instance`: in the
/// runtime directory, else in the instance directory. `None` means neither
/// path fits or works, and the caller should use TCP. The caller holds the
/// instance guard, so no other launch of this profile binds at once.
pub(super) fn bind(instance: &Path, runtime: &Runtime) -> Option<(UnixListener, SocketFile)> {
    // Two spellings of one profile reach one program.
    let instance = fs::canonicalize(instance).ok()?;
    let in_runtime = runtime
        .socket_directory()
        .map(|directory| (directory.join(socket_name(&instance)), Some(directory)));
    let candidates = in_runtime
        .into_iter()
        .chain([(instance.join(FALLBACK_NAME), None)]);
    for (path, private) in candidates.filter(|(path, _)| fits(path)) {
        match bind_at(&path, private.as_deref()) {
            Ok(bound) => return Some(bound),
            Err(error) => eprintln!("Not handing off through {} — {error}", path.display()),
        }
    }
    None
}

/// Connects to the published socket at `path` once it is a socket that
/// `owner`, the user who wrote the lock, owns. A socket that is gone reads as
/// a refused connection: nothing is running behind the lock.
pub(super) fn connect(path: &Path, owner: u32) -> io::Result<UnixStream> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(io::ErrorKind::ConnectionRefused, error)
        } else {
            error
        }
    })?;
    if !metadata.file_type().is_socket() || metadata.uid() != owner {
        return Err(refused(path, "is not this user's instance socket"));
    }
    connect_within(path, TIMEOUT)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::{
        super::{Claim, Handoff, LOCK_NAME, Primary, claim_with},
        *,
    };

    const APP_ID: &str = "io.github.poipoi300.Leafturn";

    /// A directory with a short path, so a socket inside it always fits in
    /// `sun_path` however long `TMPDIR` is.
    fn short() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("lt-")
            .tempdir_in("/tmp")
            .unwrap()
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

    fn primary(instance: &Path, runtime: &Runtime) -> Primary {
        match claim_with(instance, &handoff(&[]), runtime).unwrap() {
            Claim::Primary(primary) => primary,
            Claim::Delivered => panic!("nothing was running"),
        }
    }

    fn socket_of(primary: &Primary) -> PathBuf {
        primary.lock.socket.as_ref().unwrap().path().to_path_buf()
    }

    /// Where the runtime directory puts the socket for `profile`.
    fn runtime_socket(runtime: &Runtime, profile: &Path) -> PathBuf {
        runtime
            .socket_directory()
            .unwrap()
            .join(socket_name(&fs::canonicalize(profile).unwrap()))
    }

    /// Where the socket for `profile` goes when the runtime directory fails.
    fn fallback_socket(profile: &Path) -> PathBuf {
        fs::canonicalize(profile).unwrap().join(FALLBACK_NAME)
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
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

    #[test]
    fn the_session_decides_the_socket_directory() {
        let base = PathBuf::from("/run/user/1000");
        let with = |directory: Option<&str>, id: Option<&str>| {
            Runtime {
                directory: directory.map(PathBuf::from),
                flatpak_id: id.map(OsString::from),
            }
            .socket_directory()
        };
        assert_eq!(with(None, None), None);
        assert_eq!(with(Some("run/user"), Some(APP_ID)), None, "relative");
        assert_eq!(
            with(Some("/run/user/1000"), None),
            Some(base.join("leafturn"))
        );
        assert_eq!(
            with(Some("/run/user/1000"), Some(APP_ID)),
            Some(base.join("app").join(APP_ID))
        );
        for odd in ["", "..", ".", "a/b", "/abs"] {
            assert_eq!(
                with(Some("/run/user/1000"), Some(odd)),
                Some(base.join("leafturn")),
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
        let sandbox = Runtime {
            flatpak_id: Some(APP_ID.into()),
            ..runtime(session.path())
        };
        let running = primary(profile.path(), &sandbox);
        let shared = session.path().join("app").join(APP_ID);
        assert_eq!(socket_of(&running).parent(), Some(shared.as_path()));
        assert_eq!(mode(&shared), 0o700);
        // A second `flatpak run` sees the same runtime and profile.
        let sent = handoff(&["book.cbz"]);
        assert_eq!(hand_off(&running, profile.path(), &sandbox, &sent), sent);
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
        let tcp = primary(&deep, &runtime(&long_session));
        assert!(tcp.lock.socket.is_none());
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
        private_directory(path.parent().unwrap()).unwrap();
        // A program that died leaves its socket file behind.
        drop(UnixListener::bind(&path).unwrap());
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), path);
        // The program dies without withdrawing: its lock and socket stay.
        let lock = running.lock.path.clone();
        let contents = running.lock.contents.clone();
        std::mem::forget(running.lock);
        drop(running.server);
        assert!(path.exists());
        let again = primary(profile.path(), &runtime);
        assert_ne!(fs::read_to_string(&lock).unwrap(), contents);
        assert_eq!(socket_of(&again), path);
        drop(again);
        // A lock whose socket vanished, as `/run` empties at logout, is
        // stale too.
        fs::write(&lock, &contents).unwrap();
        drop(primary(profile.path(), &runtime));
    }

    #[test]
    fn a_live_socket_the_lock_does_not_name_is_left_and_later_launches_meet() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let running = primary(profile.path(), &runtime);
        let socket = socket_of(&running);
        // Someone removed the lock, but the program still listens.
        fs::remove_file(profile.path().join(LOCK_NAME)).unwrap();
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
    fn an_unsafe_runtime_directory_is_passed_over() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let directory = session.path().join(NATIVE_DIRECTORY);
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o770)).unwrap();
        let error = private_directory(&directory).unwrap_err();
        assert!(error.to_string().contains("open to other users"), "{error}");
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), fallback_socket(profile.path()));
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        drop(running);
        // A symlink to a private directory is passed over too: whoever
        // placed it chose where the socket goes.
        fs::remove_dir(&directory).unwrap();
        let elsewhere = short();
        fs::set_permissions(elsewhere.path(), fs::Permissions::from_mode(0o700)).unwrap();
        symlink(elsewhere.path(), &directory).unwrap();
        let error = private_directory(&directory).unwrap_err();
        assert!(error.to_string().contains("not a directory"), "{error}");
        let running = primary(profile.path(), &runtime);
        assert_eq!(socket_of(&running), fallback_socket(profile.path()));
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
        private_directory(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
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
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn something_other_than_a_socket_at_the_socket_path_is_left_alone() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let path = runtime_socket(&runtime, profile.path());
        private_directory(path.parent().unwrap()).unwrap();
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
    fn a_published_socket_that_is_not_the_lock_owners_is_refused_not_replaced() {
        let session = short();
        let profile = short();
        let runtime = runtime(session.path());
        let running = primary(profile.path(), &runtime);
        let socket = socket_of(&running);
        let owner = fs::metadata(&socket).unwrap().uid();
        let lock = running.lock.path.clone();
        let contents = running.lock.contents.clone();
        // A socket that another user owns is never sent the token.
        let error = connect(&socket, owner.wrapping_add(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        std::mem::forget(running.lock);
        drop(running.server);
        // The published socket was swapped for a symlink to another one.
        fs::remove_file(&socket).unwrap();
        let other = session.path().join("other.sock");
        let _listener = UnixListener::bind(&other).unwrap();
        symlink(&other, &socket).unwrap();
        let error = claim_with(profile.path(), &handoff(&["a.cbz"]), &runtime).unwrap_err();
        assert!(error.to_string().contains("not this user's"), "{error}");
        assert_eq!(fs::read_to_string(&lock).unwrap(), contents);
        assert_eq!(
            connect(&session.path().join("missing.sock"), owner)
                .unwrap_err()
                .kind(),
            io::ErrorKind::ConnectionRefused
        );
    }

    #[test]
    fn a_listener_with_a_full_queue_times_out_instead_of_holding_the_launch() {
        let session = short();
        let path = session.path().join("full.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        // The listener never accepts, so its queue fills and the next
        // connect would wait for ever. The standard library listens with the
        // system's largest queue.
        let queue: usize = fs::read_to_string("/proc/sys/net/core/somaxconn")
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(4096);
        let timed_out = (0..queue + 2).find_map(|_| {
            connect_within(&path, Duration::from_millis(200))
                .err()
                .filter(|error| error.kind() == io::ErrorKind::TimedOut)
        });
        let error = timed_out.expect("the queue never filled");
        assert!(error.to_string().contains("in time"), "{error}");
    }

    #[test]
    fn withdrawing_leaves_a_socket_another_program_bound() {
        let session = short();
        let profile = short();
        let running = primary(profile.path(), &runtime(session.path()));
        let socket = socket_of(&running);
        let Primary { server, lock } = running;
        drop(server);
        // Another program replaced the socket after judging it stale.
        fs::remove_file(&socket).unwrap();
        let _replacement = UnixListener::bind(&socket).unwrap();
        drop(lock);
        assert!(socket.exists());
    }
}
