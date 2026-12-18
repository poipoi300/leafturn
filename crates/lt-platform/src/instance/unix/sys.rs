//! The Linux system calls the standard library does not expose: a stream
//! socket made before it is bound, so its file is created `0600` instead of
//! being chmodded once it exists; a connect bounded by the socket's send
//! timeout; and the effective user ID.
//!
//! The constants are the kernel's `asm-generic` values, with each
//! architecture that differs named beside them (`uapi/asm/fcntl.h`,
//! `uapi/asm/errno.h` and `asm/socket.h`). Tests check them against the running kernel.

use std::{
    ffi::c_int,
    io,
    os::{
        fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd},
        unix::ffi::OsStrExt as _,
    },
    path::Path,
};

use super::SUN_PATH;

const AF_UNIX: u16 = 1;

#[cfg(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6"
))]
const SOCK_STREAM: c_int = 2;
#[cfg(not(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6"
)))]
const SOCK_STREAM: c_int = 1;

/// `SOCK_CLOEXEC`, which is `O_CLOEXEC`.
#[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
const SOCK_CLOEXEC: c_int = 0x40_0000;
#[cfg(not(any(target_arch = "sparc", target_arch = "sparc64")))]
const SOCK_CLOEXEC: c_int = 0o2_000_000;

/// `O_NOFOLLOW`.
#[cfg(any(
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "m68k"
))]
pub(in super::super) const O_NOFOLLOW: c_int = 0o100_000;
#[cfg(not(any(
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "m68k"
)))]
pub(in super::super) const O_NOFOLLOW: c_int = 0o400_000;

/// `ELOOP`, what an open with `O_NOFOLLOW` returns for a symlink.
#[cfg(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6"
))]
pub(in super::super) const ELOOP: c_int = 90;
#[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
pub(in super::super) const ELOOP: c_int = 62;
#[cfg(not(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
pub(in super::super) const ELOOP: c_int = 40;

/// `O_NONBLOCK`.
#[cfg(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6"
))]
pub(super) const O_NONBLOCK: c_int = 0x80;
#[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
pub(super) const O_NONBLOCK: c_int = 0x4000;
#[cfg(not(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
pub(super) const O_NONBLOCK: c_int = 0o4000;

/// `struct sockaddr_un`: a family and a NUL-terminated path.
#[repr(C)]
struct SockaddrUn {
    sun_family: u16,
    sun_path: [u8; SUN_PATH],
}

// `mode_t`, `socklen_t` and `uid_t` are `unsigned int` on every Linux
// architecture.
unsafe extern "C" {
    safe fn geteuid() -> u32;
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn fchmod(fd: c_int, mode: u32) -> c_int;
    fn bind(fd: c_int, address: *const SockaddrUn, length: u32) -> c_int;
    fn listen(fd: c_int, backlog: c_int) -> c_int;
    fn connect(fd: c_int, address: *const SockaddrUn, length: u32) -> c_int;
}

/// The effective user ID: the owner of every file this process makes, and
/// the only user whose lock and socket it trusts.
pub(super) fn euid() -> u32 {
    geteuid()
}

/// The system's error when a call returned -1.
fn check(result: c_int) -> io::Result<c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// The address of the socket file at `path`, and how many of its bytes
/// count: the family, the path and the closing NUL.
fn address(path: &Path) -> io::Result<(SockaddrUn, u32)> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= SUN_PATH || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} cannot be a socket address", path.display()),
        ));
    }
    let mut address = SockaddrUn {
        sun_family: AF_UNIX,
        sun_path: [0; SUN_PATH],
    };
    address.sun_path[..bytes.len()].copy_from_slice(bytes);
    let length = u32::try_from(size_of::<u16>() + bytes.len() + 1)
        .expect("sun_path bounds the address length");
    Ok((address, length))
}

/// A new, unbound stream socket that closes on exec, so no worker the
/// program starts inherits it.
pub(super) fn stream_socket() -> io::Result<OwnedFd> {
    // SAFETY: `socket` reads no memory, and the descriptor it returns is new.
    let fd = check(unsafe { socket(c_int::from(AF_UNIX), SOCK_STREAM | SOCK_CLOEXEC, 0) })?;
    // SAFETY: `fd` is an open descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Sets the mode the socket's file is created with when it is bound.
pub(super) fn set_mode(socket: BorrowedFd<'_>, mode: u32) -> io::Result<()> {
    // SAFETY: `fchmod` reads no memory, and `socket` is open for the call.
    check(unsafe { fchmod(socket.as_raw_fd(), mode) }).map(drop)
}

/// Binds `socket` to a new socket file at `path`.
pub(super) fn bind_to(socket: BorrowedFd<'_>, path: &Path) -> io::Result<()> {
    let (address, length) = address(path)?;
    // SAFETY: the kernel reads `length` initialized bytes of `address`,
    // which outlives the call, and `socket` is open for the call.
    check(unsafe { bind(socket.as_raw_fd(), &raw const address, length) }).map(drop)
}

/// Accepts connections on `socket`, queueing up to `backlog` of them.
pub(super) fn listen_on(socket: BorrowedFd<'_>, backlog: c_int) -> io::Result<()> {
    // SAFETY: `listen` reads no memory, and `socket` is open for the call.
    check(unsafe { listen(socket.as_raw_fd(), backlog) }).map(drop)
}

/// Connects `socket` to the socket file at `path`. While the listener's
/// queue is full the call waits up to the socket's send timeout, then fails
/// with `WouldBlock`.
pub(super) fn connect_to(socket: BorrowedFd<'_>, path: &Path) -> io::Result<()> {
    let (address, length) = address(path)?;
    // SAFETY: the kernel reads `length` initialized bytes of `address`,
    // which outlives the call, and `socket` is open for the call.
    check(unsafe { connect(socket.as_raw_fd(), &raw const address, length) }).map(drop)
}

/// Makes a FIFO at `path`, which opening for reading waits on.
#[cfg(test)]
pub(super) fn make_fifo(path: &Path) {
    unsafe extern "C" {
        fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> c_int;
    }
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a NUL-terminated path that outlives the call.
    let made = unsafe { mkfifo(name.as_ptr(), 0o600) };
    assert_eq!(made, 0, "{}", io::Error::last_os_error());
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, OpenOptions},
        os::{
            fd::AsFd as _,
            unix::{
                fs::{MetadataExt as _, OpenOptionsExt as _, symlink},
                net::{UnixListener, UnixStream},
            },
        },
        sync::mpsc,
        thread,
        time::Duration,
    };

    use super::*;

    fn short() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("lt-")
            .tempdir_in("/tmp")
            .unwrap()
    }

    #[test]
    fn the_effective_user_owns_what_this_process_makes() {
        let directory = short();
        let made = directory.path().join("made");
        fs::write(&made, "").unwrap();
        assert_eq!(fs::metadata(&made).unwrap().uid(), euid());
    }

    #[test]
    fn a_socket_is_a_stream_closed_on_exec_and_created_with_its_mode() {
        let directory = short();
        let path = directory.path().join("s.sock");
        let socket = stream_socket().unwrap();
        // The kernel lists the descriptor's flags in octal.
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", socket.as_raw_fd())).unwrap();
        let flags = info
            .lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .map(|flags| c_int::from_str_radix(flags.trim(), 8).unwrap())
            .unwrap();
        assert_ne!(flags & SOCK_CLOEXEC, 0, "{info}");
        set_mode(socket.as_fd(), 0o600).unwrap();
        bind_to(socket.as_fd(), &path).unwrap();
        assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o600);
        listen_on(socket.as_fd(), 4).unwrap();
        let listener = UnixListener::from(socket);
        // Only a stream socket can connect to a stream listener.
        let client = UnixStream::from(stream_socket().unwrap());
        connect_to(client.as_fd(), &path).unwrap();
        drop(listener.accept().unwrap());
    }

    #[test]
    fn an_address_must_fit_and_hold_no_nul() {
        assert!(address(Path::new(&"/a".repeat(SUN_PATH))).is_err());
        assert!(address(Path::new("/a\0b")).is_err());
        let (_, length) = address(Path::new("/ab")).unwrap();
        assert_eq!(length, 2 + 3 + 1);
        let socket = stream_socket().unwrap();
        let error = bind_to(socket.as_fd(), Path::new("/a\0b")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let error = connect_to(socket.as_fd(), Path::new("/a\0b")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_failed_call_reports_the_system_error() {
        let directory = short();
        let socket = stream_socket().unwrap();
        let missing = directory.path().join("missing/s.sock");
        let error = bind_to(socket.as_fd(), &missing).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(check(0).unwrap(), 0);
    }

    #[test]
    fn the_open_flags_match_the_kernel() {
        let directory = short();
        let target = directory.path().join("target");
        fs::write(&target, "x").unwrap();
        let link = directory.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(fs::File::open(&link).is_ok());
        let nofollow = OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(&link);
        assert_eq!(
            nofollow.map(drop).map_err(|error| error.raw_os_error()),
            Err(Some(ELOOP)),
            "the symlink was followed, or refused with another error"
        );
        // Opening a FIFO without a writer returns at once only with
        // `O_NONBLOCK`; wait on another thread, so a wrong flag fails the
        // test instead of hanging it.
        let fifo = directory.path().join("fifo");
        make_fifo(&fifo);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let opened = OpenOptions::new()
                .read(true)
                .custom_flags(O_NONBLOCK)
                .open(&fifo);
            let _ = sender.send(opened.map(drop));
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("opening the FIFO waited for a writer")
            .unwrap();
    }
}
