//! One running program per profile, and the hand-off to it.
//!
//! The first launch binds a socket and publishes where it listens and a
//! random token in the profile's instance directory. A later launch of the
//! same profile reads that file, sends its arguments over the socket and
//! exits. The token keeps another local user, or a stray program, from
//! driving the reader.
//!
//! On Linux the socket is a Unix domain socket in the session's runtime
//! directory (the `unix` module), which a Flatpak sandbox without network
//! access still reaches, and only a lock file and socket the launching user
//! owns are trusted; elsewhere, and on Linux when no socket path fits or
//! works, it is a loopback TCP port. On TCP the listener identifies the
//! protocol before the sender writes its token or arguments.
//!
//! A running program holds its profile's lock for as long as it is
//! published, and withdraws its address as soon as it stops listening, so a
//! later launch fails on the profile at once instead of waiting on a socket
//! no one reads. A launch tries that lock and publishes under one guard, so no
//! launch comes between the two. A launch that gets the lock knows that
//! whatever is published was left by a program that has ended, and replaces
//! it without asking it anything. One that cannot get it hands off to the
//! published program, and fails when nothing is published (a command or a
//! launch that runs alone holds the profile) or when it must not hand off.
//!
//! The socket carries the launch's raw arguments and working directory, never
//! parsed paths, so the running program builds the queue exactly as a cold
//! start would: a name that starts with `-`, a `file://` URI, a UNC path and
//! a non-Unicode name arrive as they were typed.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use crate::activation::{ActivationQueue, OpenRequest, OpenSource};

#[cfg(target_os = "linux")]
mod unix;

use crate::lock_file::{LockFileError, PATIENCE, User, lock_private_as, try_lock_private_as};

#[cfg(target_os = "linux")]
use unix::{Runtime, open_lock};

/// The session's say in where the socket lives; only Linux has one.
#[cfg(not(target_os = "linux"))]
struct Runtime;

#[cfg(not(target_os = "linux"))]
impl Runtime {
    fn from_env() -> Self {
        Self
    }
}

#[cfg(not(target_os = "linux"))]
fn open_lock(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// The file in the instance directory that publishes the running program.
const LOCK_NAME: &str = "instance.lock";
const LOCK_MAGIC: &str = "leafturn-instance 1";
/// More than any lock this program writes: the magic, a hex-encoded socket
/// path that fits in `sun_path`, and the token. A longer file is not a lock,
/// and reading stops there, so a planted file cannot ask for memory.
const MAX_LOCK: usize = 512;
#[cfg(target_os = "linux")]
const UNIX_MAGIC: &[u8; 4] = b"LTH1";
// A client-first launcher reads the greeting as a failed acknowledgement
// and launches locally. Require the new marker to keep its request out.
const TCP_MAGIC: &[u8; 4] = b"LTT1";
const TCP_HELLO: &[u8] = b"Leafturn handoff/1\n";
const TOKEN_BYTES: usize = 16;
/// The most a hand-off may carry, so a stray connection cannot ask for
/// memory.
const MAX_BODY: usize = 4 << 20;
const MAX_ARGUMENTS: usize = 100_000;
/// How long the sender waits for the running program to answer.
const TIMEOUT: Duration = Duration::from_secs(5);
/// The most time the running program gives one connection to send a whole
/// hand-off, so a peer that trickles bytes cannot hold the socket.
const RECEIVE: Duration = Duration::from_secs(2);
/// Gives a primary time to finish receiving an earlier connection.
const HELLO_TIMEOUT: Duration = Duration::from_secs(3);
/// The file launches take turns on while one of them decides who the running
/// program is.
const GUARD_NAME: &str = "instance.guard";
/// The file a session holds locked while it uses the profile's settings and
/// library. Earlier builds took it only around a NeeView import, hence the
/// name, which they still look for.
const PROFILE_LOCK_NAME: &str = "neeview-import-session.lock";
const ACCEPTED: u8 = 1;

/// A second launch's request: its arguments, where it ran, and `--new-window`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    /// The launch's working directory, which relative paths resolve against.
    pub directory: PathBuf,
    /// The paths and URIs the launch was given, as typed.
    pub arguments: Vec<OsString>,
    /// Whether each path opens in a window of its own.
    pub new_window: bool,
}

/// Why a hand-off could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HandoffError {
    /// The bytes end before the message does.
    #[error("hand-off ended early")]
    Truncated,
    /// A length field promises more than a hand-off may carry.
    #[error("hand-off is larger than the limit")]
    TooLarge,
    /// The message is not one this version wrote.
    #[error("not a Leafturn hand-off")]
    Foreign,
}

impl Handoff {
    /// The request this hand-off asks for. The sender's own working directory
    /// resolves a relative path.
    pub fn into_request(self) -> OpenRequest {
        let queue = ActivationQueue::from_os_strings(&self.arguments, &self.directory);
        OpenRequest::new(OpenSource::CommandLine, queue, self.new_window)
    }

    fn encode(&self) -> Vec<u8> {
        let mut body = vec![u8::from(self.new_window)];
        push_text(&mut body, self.directory.as_os_str());
        body.extend_from_slice(&length(self.arguments.len()));
        for argument in &self.arguments {
            push_text(&mut body, argument);
        }
        body
    }

    fn decode(body: &[u8]) -> Result<Self, HandoffError> {
        let mut reader = Reader(body);
        let new_window = match reader.take(1)?[0] {
            0 => false,
            1 => true,
            _ => return Err(HandoffError::Foreign),
        };
        let directory = PathBuf::from(reader.text()?);
        let count = reader.length()?;
        if count > MAX_ARGUMENTS {
            return Err(HandoffError::TooLarge);
        }
        let mut arguments = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            arguments.push(reader.text()?);
        }
        if !reader.0.is_empty() {
            return Err(HandoffError::Foreign);
        }
        Ok(Self {
            directory,
            arguments,
            new_window,
        })
    }
}

fn length(value: usize) -> [u8; 4] {
    u32::try_from(value)
        .expect("a hand-off field is bounded by MAX_BODY")
        .to_le_bytes()
}

fn push_text(body: &mut Vec<u8>, text: &OsStr) {
    let bytes = os_bytes(text);
    body.extend_from_slice(&length(bytes.len()));
    body.extend_from_slice(&bytes);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], HandoffError> {
        if self.0.len() < count {
            return Err(HandoffError::Truncated);
        }
        let (taken, rest) = self.0.split_at(count);
        self.0 = rest;
        Ok(taken)
    }

    fn length(&mut self) -> Result<usize, HandoffError> {
        let bytes: [u8; 4] = self.take(4)?.try_into().expect("four bytes taken");
        let value = usize::try_from(u32::from_le_bytes(bytes)).unwrap_or(usize::MAX);
        if value > MAX_BODY {
            return Err(HandoffError::TooLarge);
        }
        Ok(value)
    }

    fn text(&mut self) -> Result<OsString, HandoffError> {
        let count = self.length()?;
        os_from_bytes(self.take(count)?)
    }
}

/// The bytes the operating system stores `text` as.
#[cfg(unix)]
fn os_bytes(text: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    text.as_bytes().to_vec()
}

#[cfg(unix)]
fn os_from_bytes(bytes: &[u8]) -> Result<OsString, HandoffError> {
    use std::os::unix::ffi::OsStringExt as _;
    Ok(OsString::from_vec(bytes.to_vec()))
}

/// Windows names are UTF-16 code units, which need not be valid UTF-16.
#[cfg(windows)]
fn os_bytes(text: &OsStr) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt as _;
    text.encode_wide()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

#[cfg(windows)]
fn os_from_bytes(bytes: &[u8]) -> Result<OsString, HandoffError> {
    use std::os::windows::ffi::OsStringExt as _;
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(HandoffError::Foreign);
    }
    let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    Ok(OsString::from_wide(&units))
}

/// Why a launch could neither become the program nor reach it.
#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    /// The instance directory or socket could not be used.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: &'static str,
        /// The system's answer.
        #[source]
        source: io::Error,
    },
    /// A symbolic link, or on Windows a junction or a hard link, stands
    /// where the guard goes. The launch refuses it, so a link planted in a
    /// shared profile directory cannot make it create or lock a file
    /// elsewhere.
    #[error(
        "Could not take the instance guard: {} is a symbolic link or a hard link, which \
         Leafturn does not lock. Remove the link (not the file it leads to) and retry",
        path.display()
    )]
    GuardLink {
        /// The link.
        path: PathBuf,
    },
    /// The launch lacks permission to open the guard file.
    #[error(
        "cannot open the instance guard at {path}: {source}. Check the profile's permissions. \
         If an elevated Leafturn launch left this file, close all Leafturn instances using this \
         profile and ask an administrator to remove it before relaunching as your usual user"
    )]
    GuardAccess {
        /// The path of the inaccessible guard.
        path: PathBuf,
        /// The system's answer.
        #[source]
        source: io::Error,
    },
    /// The system has no random numbers to make a token from.
    #[error("cannot make an instance token: {0}")]
    Random(getrandom::Error),
    /// A program holds the lock and does not answer.
    #[error("the running Leafturn did not accept the request: {0}")]
    Unresponsive(io::Error),
    /// The profile could not be taken, and no running program took the
    /// request instead.
    #[error(transparent)]
    Profile(#[from] ProfileLockError),
}

/// Why a session could not take its profile.
#[derive(Debug, thiserror::Error)]
pub enum ProfileLockError {
    /// The lock file could not be made, opened or locked.
    #[error("{}: {source}", path.display())]
    Open {
        /// The lock file, or the directory that could not be made for it.
        path: PathBuf,
        /// The system's answer.
        #[source]
        source: io::Error,
    },
    /// A symbolic link, or on Windows a junction or a hard link, stands
    /// where the lock file goes. The launch refuses it, so a link planted in
    /// a shared profile directory cannot make it create or lock a file
    /// elsewhere.
    #[error(
        "Could not take the profile lock: {} is a symbolic link or a hard link, which Leafturn \
         does not lock. Remove the link (not the file it leads to) and retry",
        path.display()
    )]
    Link {
        /// The link.
        path: PathBuf,
    },
    /// Another user owns the lock file, so they could hold it whenever they
    /// liked.
    #[error(
        "Could not take the profile lock: {} belongs to another user, who could hold it and \
         block every launch. If an elevated Leafturn launch, or another computer that used this \
         profile, left it, close all Leafturn instances using this profile. Remove the file, or \
         ask an administrator to, and retry",
        path.display()
    )]
    Foreign {
        /// The lock file.
        path: PathBuf,
    },
    /// Another session holds the profile.
    #[error(
        "Could not acquire the profile lock. Close other Leafturn sessions using this profile \
         and retry. {} is held",
        path.display()
    )]
    Busy {
        /// The lock file.
        path: PathBuf,
    },
}

/// The profile's settings and library, held by one session at a time: the
/// running program, or a command that changes them. The system releases it
/// if the holder dies.
#[derive(Debug)]
pub struct ProfileLock {
    _file: File,
}

impl ProfileLock {
    /// Takes the profile whose instance directory is `directory`, without
    /// waiting for another session to let it go.
    pub fn take(directory: &Path) -> Result<Self, ProfileLockError> {
        Self::try_take(directory, User::current())?.ok_or_else(|| ProfileLockError::Busy {
            path: Self::path(directory),
        })
    }

    /// The lock file for the profile whose instance directory is
    /// `directory`.
    fn path(directory: &Path) -> PathBuf {
        directory.join(PROFILE_LOCK_NAME)
    }

    /// [`ProfileLock::take`] as `user`, with `None` when another session
    /// holds the profile.
    fn try_take(directory: &Path, user: User) -> Result<Option<Self>, ProfileLockError> {
        fs::create_dir_all(directory).map_err(|source| ProfileLockError::Open {
            path: directory.to_path_buf(),
            source,
        })?;
        let path = Self::path(directory);
        match try_lock_private_as(&path, user) {
            Ok(file) => Ok(file.map(|file| Self { _file: file })),
            Err(LockFileError::Io { source, .. } | LockFileError::Lock { source, .. }) => {
                Err(ProfileLockError::Open { path, source })
            }
            Err(LockFileError::Link { .. }) => Err(ProfileLockError::Link { path }),
            Err(LockFileError::Foreign { .. }) => Err(ProfileLockError::Foreign { path }),
            // Never returned: only a wait gives up, and this one does not wait.
            Err(error @ LockFileError::Busy { .. }) => Err(ProfileLockError::Open {
                path,
                source: error.into(),
            }),
        }
    }
}

fn io_error(what: &'static str) -> impl FnOnce(io::Error) -> InstanceError {
    move |source| InstanceError::Io { what, source }
}

/// What a launch became.
#[derive(Debug)]
pub enum Claim {
    /// This launch is the running program and receives later hand-offs.
    Primary(Primary),
    /// The running program took the request, and this launch can end.
    Delivered,
}

/// The running program: its published address, and the socket to read.
#[derive(Debug)]
pub struct Primary {
    /// Receives the hand-offs. Share it with the thread that waits on it.
    /// Dropping it withdraws the published address, as no one will read
    /// what later launches send.
    pub server: Server,
    /// Withdraws the published address when dropped, then lets the profile
    /// go.
    pub lock: InstanceLock,
}

/// Holds the profile for the running program, and withdraws its published
/// address when the program ends.
#[derive(Debug)]
pub struct InstanceLock {
    address: Arc<Address>,
    profile: Option<ProfileLock>,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _guard = self.address.withdraw();
        // Last, and still under the guard: a launch that then finds the
        // profile free finds nothing published either.
        drop(self.profile.take());
    }
}

/// Where the running program is published: the lock that names its socket
/// and, on Linux, the socket file. Its server and its lock share it, and
/// whichever ends first withdraws it.
#[derive(Debug)]
struct Address {
    path: PathBuf,
    contents: String,
    /// What is still published, until it is withdrawn.
    published: Mutex<Option<Publication>>,
}

/// What a running program published besides its lock.
#[derive(Debug)]
struct Publication {
    /// Removed when the address is withdrawn, unless another program has
    /// bound one there since.
    #[cfg(target_os = "linux")]
    socket: Option<unix::SocketFile>,
}

impl Address {
    /// Withdraws the address, once, under the guard, so no launch is
    /// deciding meanwhile. Returns the guard, for the caller to hold while it
    /// lets the profile go.
    fn withdraw(&self) -> Option<Result<File, InstanceError>> {
        let guard = self
            .path
            .parent()
            .map(|directory| guard(directory, User::current()));
        let Some(publication) = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return guard;
        };
        // Another launch may have replaced a lock it judged stale; remove
        // only the one this program wrote.
        if lock_text(&self.path).is_some_and(|current| current == self.contents)
            && let Err(error) = remove_if_present(&self.path)
        {
            eprintln!("Could not withdraw {}: {error}", self.path.display());
        }
        // The socket goes too while the guard is held, so the next launch
        // binds afresh even if this program's listener has not closed yet.
        #[cfg(target_os = "linux")]
        drop(publication.socket);
        #[cfg(not(target_os = "linux"))]
        let _ = publication;
        guard
    }

    /// Forgets what was published, so nothing withdraws it: as a killed
    /// program leaves it.
    #[cfg(test)]
    fn abandon(&self) {
        let publication = self.published.lock().unwrap().take();
        #[cfg(target_os = "linux")]
        std::mem::forget(publication.and_then(|publication| publication.socket));
        #[cfg(not(target_os = "linux"))]
        let _ = publication;
    }
}

/// Withdraws the published address when its server ends.
#[derive(Debug)]
struct Withdrawal(Arc<Address>);

impl Drop for Withdrawal {
    fn drop(&mut self) {
        let _guard = self.0.withdraw();
    }
}

#[cfg(test)]
impl InstanceLock {
    /// The socket file this program published, while it is published.
    #[cfg(target_os = "linux")]
    fn socket(&self) -> Option<PathBuf> {
        let published = self.address.published.lock().unwrap();
        let socket = published.as_ref()?.socket.as_ref()?;
        Some(socket.path().to_path_buf())
    }
}

#[cfg(test)]
impl Primary {
    /// Ends as a killed program does: the system lets the profile go, and
    /// the lock and socket stay behind.
    fn kill(self) {
        self.lock.address.abandon();
        drop(self);
    }
}

/// A socket the hand-off can travel over.
trait Connection: Read + Write {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
}

impl Connection for TcpStream {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        Self::set_read_timeout(self, timeout)
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        Self::set_write_timeout(self, timeout)
    }
}

#[cfg(target_os = "linux")]
impl Connection for std::os::unix::net::UnixStream {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        Self::set_read_timeout(self, timeout)
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        Self::set_write_timeout(self, timeout)
    }
}

/// Where a running program listens.
#[derive(Debug)]
enum Listener {
    Tcp(TcpListener),
    #[cfg(target_os = "linux")]
    Unix(std::os::unix::net::UnixListener),
}

/// Where the lock says a running program listens.
#[derive(Debug)]
enum Endpoint {
    /// A loopback port.
    Tcp(u16),
    /// A Unix socket's path.
    #[cfg(target_os = "linux")]
    Unix(PathBuf),
}

/// The prefix that marks a Unix socket's hex-encoded path in the lock, which
/// a port never starts with.
#[cfg(target_os = "linux")]
const UNIX_PREFIX: &str = "unix:";

impl Endpoint {
    /// The endpoint's line in the lock. A path is hex-encoded, so a newline
    /// or a name that is not Unicode survives the text file.
    fn line(&self) -> String {
        match self {
            Self::Tcp(port) => port.to_string(),
            #[cfg(target_os = "linux")]
            Self::Unix(path) => {
                use std::os::unix::ffi::OsStrExt as _;
                format!("{UNIX_PREFIX}{}", hex(path.as_os_str().as_bytes()))
            }
        }
    }

    fn parse(line: &str) -> Option<Self> {
        #[cfg(target_os = "linux")]
        if let Some(encoded) = line.strip_prefix(UNIX_PREFIX) {
            use std::os::unix::ffi::OsStringExt as _;
            return Some(Self::Unix(OsString::from_vec(unhex_bytes(encoded)?).into()));
        }
        line.parse().ok().map(Self::Tcp)
    }
}

/// The socket a running program listens on. Dropping it withdraws the
/// program's published address.
#[derive(Debug)]
pub struct Server {
    listener: Listener,
    token: [u8; TOKEN_BYTES],
    /// After the listener, so it closes first: a launch whose connection
    /// was never accepted fails at once instead of holding the guard the
    /// withdrawal needs until it times out.
    _withdrawal: Withdrawal,
}

impl Server {
    /// Waits for the next valid hand-off. A connection that is not one, or
    /// that carries the wrong token, is dropped and the wait goes on.
    pub fn wait(&self) -> io::Result<Handoff> {
        loop {
            if let Some((handoff, ack)) = self.next()? {
                ack.accept();
                return Ok(handoff);
            }
        }
    }

    /// Gives each valid hand-off to `forward`, and tells its sender that it
    /// arrived only once `forward` took it. Returns when `forward` refuses
    /// one, whose sender then fails instead of reporting it delivered, and
    /// fails when the socket does. A hand-off `forward` took stays taken even
    /// if its sender stopped waiting before the answer.
    pub fn serve(&self, mut forward: impl FnMut(Handoff) -> bool) -> io::Result<()> {
        loop {
            if let Some((handoff, ack)) = self.next()? {
                if !forward(handoff) {
                    return Ok(());
                }
                ack.accept();
            }
        }
    }

    /// Takes the next connection, and the hand-off it carries if it carries
    /// one.
    fn next(&self) -> io::Result<Option<(Handoff, Ack)>> {
        Ok(match &self.listener {
            Listener::Tcp(listener) => {
                self.receive(accept_next(|| listener.accept())?.0, TCP_HELLO, TCP_MAGIC)
            }
            #[cfg(target_os = "linux")]
            Listener::Unix(listener) => {
                self.receive(accept_next(|| listener.accept())?.0, &[], UNIX_MAGIC)
            }
        })
    }

    fn receive(
        &self,
        mut stream: impl Connection + 'static,
        hello: &[u8],
        magic: &[u8; 4],
    ) -> Option<(Handoff, Ack)> {
        let deadline = Instant::now() + RECEIVE;
        stream.set_write_timeout(Some(TIMEOUT)).ok()?;
        stream.write_all(hello).ok()?;
        let mut header = [0; 4 + TOKEN_BYTES + 4];
        read_by(&mut stream, &mut header, deadline).ok()?;
        if &header[..4] != magic || header[4..4 + TOKEN_BYTES] != self.token {
            return None;
        }
        let size = u32::from_le_bytes(header[4 + TOKEN_BYTES..].try_into().ok()?);
        let size = usize::try_from(size)
            .ok()
            .filter(|size| *size <= MAX_BODY)?;
        let mut body = vec![0; size];
        read_by(&mut stream, &mut body, deadline).ok()?;
        let handoff = Handoff::decode(&body).ok()?;
        Some((handoff, Ack(Box::new(stream))))
    }

    /// A raw connection to the program, as a stray peer would make.
    #[cfg(test)]
    fn connect(&self) -> io::Result<(&'static [u8; 4], Box<dyn Write + Send>)> {
        Ok(match &self.listener {
            Listener::Tcp(listener) => {
                let mut stream = TcpStream::connect(listener.local_addr()?)?;
                expect_tcp_hello(&mut stream)?;
                (TCP_MAGIC, Box::new(stream))
            }
            #[cfg(target_os = "linux")]
            Listener::Unix(listener) => {
                let address = listener.local_addr()?;
                let path = address.as_pathname().expect("the socket has a path");
                (
                    UNIX_MAGIC,
                    Box::new(std::os::unix::net::UnixStream::connect(path)?),
                )
            }
        })
    }
}

/// The connection a hand-off arrived on, until the program takes it. The
/// sender waits for the answer, so a hand-off that was not taken is never
/// reported as delivered: dropping this refuses it.
struct Ack(Box<dyn Write>);

impl Ack {
    /// Tells the sender that its hand-off arrived.
    fn accept(mut self) {
        // A sender that stopped waiting learns nothing, but its hand-off
        // was taken all the same.
        let _ = self.0.write_all(&[ACCEPTED]);
    }
}

/// Accepts the next connection through `accept`. A connection its peer
/// gave up on before it was accepted is no reason to stop listening:
/// Unix reports one as aborted, Windows as reset. A lack of file
/// descriptors is, as the queued connection would fail again at once.
fn accept_next<T>(mut accept: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match accept() {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
                ) => {}
            result => return result,
        }
    }
}

/// Fills `buffer` from `stream` before `deadline`, however the bytes arrive.
fn read_by(
    stream: &mut impl Connection,
    mut buffer: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !buffer.is_empty() {
        let read = read_chunk_by(stream, buffer, deadline)?;
        buffer = &mut buffer[read..];
    }
    Ok(())
}

fn read_chunk_by(
    stream: &mut impl Connection,
    buffer: &mut [u8],
    deadline: Instant,
) -> io::Result<usize> {
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?;
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => return Ok(read),
            // A signal is not the peer's silence: read again before the deadline.
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Held while a launch reads, probes and publishes the lock, so two launches
/// never decide at once which of them is the running program. The system
/// releases it if the holder dies.
fn guard(directory: &Path, user: User) -> Result<File, InstanceError> {
    let path = directory.join(GUARD_NAME);
    lock_private_as(&path, user, PATIENCE).map_err(|error| match error {
        LockFileError::Io { source, .. } if source.kind() == io::ErrorKind::PermissionDenied => {
            InstanceError::GuardAccess { path, source }
        }
        LockFileError::Io { source, .. } => io_error("cannot open the instance guard")(source),
        LockFileError::Link { .. } => InstanceError::GuardLink { path },
        LockFileError::Lock { source, .. } => io_error("cannot take the instance guard")(source),
        error @ LockFileError::Busy { .. } => {
            io_error("cannot take the instance guard")(error.into())
        }
        LockFileError::Foreign { .. } => InstanceError::GuardAccess {
            path,
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                "it belongs to another user, who could hold it, or to an account of another \
                 computer that used this profile",
            ),
        },
    })
}

/// Becomes the running program for the profile whose instance directory is
/// `directory`, or delivers `handoff` to the program that already is.
pub fn claim(directory: &Path, handoff: &Handoff) -> Result<Claim, InstanceError> {
    claim_with(directory, handoff, &Runtime::from_env())
}

/// Becomes the running program for the profile whose instance directory is
/// `directory`, for a launch that must not hand its request to another: it
/// fails while another session holds the profile.
pub fn claim_alone(directory: &Path) -> Result<Primary, InstanceError> {
    claim_alone_with(directory, &Runtime::from_env())
}

/// [`claim`] in the session `runtime` describes.
fn claim_with(
    directory: &Path,
    handoff: &Handoff,
    runtime: &Runtime,
) -> Result<Claim, InstanceError> {
    let (_guard, profile) = decide(directory)?;
    match profile {
        Some(profile) => publish(directory, profile, runtime).map(Claim::Primary),
        None => hand_off(directory, handoff),
    }
}

/// [`claim_alone`] in the session `runtime` describes.
fn claim_alone_with(directory: &Path, runtime: &Runtime) -> Result<Primary, InstanceError> {
    let (_guard, profile) = decide(directory)?;
    let profile = profile.ok_or_else(|| busy(directory))?;
    publish(directory, profile, runtime)
}

/// Another session holds the profile whose instance directory is
/// `directory`.
fn busy(directory: &Path) -> InstanceError {
    ProfileLockError::Busy {
        path: ProfileLock::path(directory),
    }
    .into()
}

/// Takes the guard, then tries the profile: `None` beside the guard means
/// another session holds it.
fn decide(directory: &Path) -> Result<(File, Option<ProfileLock>), InstanceError> {
    let user = User::current();
    fs::create_dir_all(directory).map_err(io_error("cannot create the instance directory"))?;
    let guard = guard(directory, user)?;
    Ok((guard, ProfileLock::try_take(directory, user)?))
}

/// Delivers `handoff` to the program that holds the profile, for a launch
/// that found the profile taken.
fn hand_off(directory: &Path, handoff: &Handoff) -> Result<Claim, InstanceError> {
    let lock_path = directory.join(LOCK_NAME);
    // A session that publishes nothing holds the profile: a command that
    // changes it, or a launch that runs alone.
    let Some(published) = read_lock(&lock_path) else {
        return Err(busy(directory));
    };
    match deliver(&published, handoff) {
        Ok(()) => Ok(Claim::Delivered),
        Err(error) if is_gone(&error) => {
            // Its program died, and the session holding the profile is
            // another; it will not answer either. Only the lock that was
            // tried is stale.
            if lock_text(&lock_path).is_some_and(|now| now == published.text) {
                remove_if_present(&lock_path).map_err(io_error("cannot remove a stale lock"))?;
            }
            Err(busy(directory))
        }
        Err(error) => Err(InstanceError::Unresponsive(error)),
    }
}

/// Publishes this launch as the running program, which holds `profile`.
fn publish(
    directory: &Path,
    profile: ProfileLock,
    runtime: &Runtime,
) -> Result<Primary, InstanceError> {
    let lock_path = directory.join(LOCK_NAME);
    // A published program holds the profile until it withdraws, and this
    // launch holds it now: whatever the lock names has ended, or is a
    // launch that lost the profile and is about to. Nothing there is asked.
    // Removing a symlink never touches its target.
    remove_if_present(&lock_path).map_err(io_error("cannot remove a stale lock"))?;
    let bound = bind(directory, runtime)?;
    let mut token = [0; TOKEN_BYTES];
    getrandom::fill(&mut token).map_err(InstanceError::Random)?;
    let contents = format!("{LOCK_MAGIC}\n{}\n{}\n", bound.endpoint.line(), hex(&token));
    create_lock(&lock_path, &contents).map_err(io_error("cannot publish the instance"))?;
    let address = Arc::new(Address {
        path: lock_path,
        contents,
        published: Mutex::new(Some(Publication {
            #[cfg(target_os = "linux")]
            socket: bound.socket,
        })),
    });
    Ok(Primary {
        server: Server {
            listener: bound.listener,
            token,
            _withdrawal: Withdrawal(Arc::clone(&address)),
        },
        lock: InstanceLock {
            address,
            profile: Some(profile),
        },
    })
}

/// A socket bound but not yet published.
struct Bound {
    listener: Listener,
    endpoint: Endpoint,
    #[cfg(target_os = "linux")]
    socket: Option<unix::SocketFile>,
}

fn bind_tcp() -> Result<Bound, InstanceError> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(io_error("cannot listen on the loopback address"))?;
    let port = listener
        .local_addr()
        .map_err(io_error("cannot read the listening port"))?
        .port();
    Ok(Bound {
        listener: Listener::Tcp(listener),
        endpoint: Endpoint::Tcp(port),
        #[cfg(target_os = "linux")]
        socket: None,
    })
}

/// Binds a Unix socket, or loopback TCP when no socket path fits or works.
#[cfg(target_os = "linux")]
fn bind(directory: &Path, runtime: &Runtime) -> Result<Bound, InstanceError> {
    let Some((listener, socket)) = unix::bind(directory, runtime) else {
        return bind_tcp();
    };
    Ok(Bound {
        listener: Listener::Unix(listener),
        endpoint: Endpoint::Unix(socket.path().to_path_buf()),
        socket: Some(socket),
    })
}

#[cfg(not(target_os = "linux"))]
fn bind(_directory: &Path, _runtime: &Runtime) -> Result<Bound, InstanceError> {
    bind_tcp()
}

/// Removes a file; one that is already gone is what was wanted.
fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn create_lock(path: &Path, contents: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file: File = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

struct Published {
    endpoint: Endpoint,
    token: [u8; TOKEN_BYTES],
    text: String,
}

/// The text of the lock at `path`, when it is a file that may be a lock.
fn lock_text(path: &Path) -> Option<String> {
    let mut text = String::new();
    open_lock(path)
        .ok()?
        .take(MAX_LOCK as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= MAX_LOCK).then_some(text)
}

fn read_lock(path: &Path) -> Option<Published> {
    let text = lock_text(path)?;
    let mut lines = text.lines();
    if lines.next()? != LOCK_MAGIC {
        return None;
    }
    let endpoint = Endpoint::parse(lines.next()?)?;
    let token = unhex(lines.next()?)?;
    if lines.next().is_some() {
        return None;
    }
    // A socket outside this profile was not published by this profile's
    // program, so a lock naming one is no lock of this program's.
    #[cfg(target_os = "linux")]
    if let Endpoint::Unix(socket) = &endpoint
        && !unix::in_scope(socket, path.parent()?)
    {
        return None;
    }
    Some(Published {
        endpoint,
        token,
        text,
    })
}

/// Whether the socket's refusal means no program is behind it.
fn is_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::ConnectionRefused
}

fn deliver(published: &Published, handoff: &Handoff) -> io::Result<()> {
    match &published.endpoint {
        Endpoint::Tcp(port) => {
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, *port));
            let mut stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
            expect_tcp_hello(&mut stream)?;
            send(stream, published, handoff, TCP_MAGIC)
        }
        #[cfg(target_os = "linux")]
        Endpoint::Unix(path) => send(unix::connect(path)?, published, handoff, UNIX_MAGIC),
    }
}

fn expect_tcp_hello(stream: &mut TcpStream) -> io::Result<()> {
    let deadline = Instant::now() + HELLO_TIMEOUT;
    let mut buffer = [0; TCP_HELLO.len()];
    let mut expected = TCP_HELLO;
    while !expected.is_empty() {
        let read =
            read_chunk_by(stream, &mut buffer[..expected.len()], deadline).map_err(|error| {
                match error.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for the Leafturn TCP hello",
                    ),
                    kind => {
                        io::Error::new(kind, format!("cannot read the Leafturn TCP hello: {error}"))
                    }
                }
            })?;
        if buffer[..read] != expected[..read] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the loopback peer sent an invalid Leafturn TCP hello",
            ));
        }
        expected = &expected[read..];
    }
    Ok(())
}

fn send(
    mut stream: impl Connection,
    published: &Published,
    handoff: &Handoff,
    magic: &[u8; 4],
) -> io::Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let body = handoff.encode();
    let mut message = Vec::with_capacity(4 + TOKEN_BYTES + 4 + body.len());
    message.extend_from_slice(magic);
    message.extend_from_slice(&published.token);
    message.extend_from_slice(&length(body.len()));
    message.extend_from_slice(&body);
    stream.write_all(&message)?;
    let mut reply = [0];
    stream.read_exact(&mut reply)?;
    if reply[0] == ACCEPTED {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the running program refused the request",
        ))
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn unhex(text: &str) -> Option<[u8; TOKEN_BYTES]> {
    unhex_bytes(text)?.try_into().ok()
}

fn unhex_bytes(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() {
        return None;
    }
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn handoff(arguments: &[&str]) -> Handoff {
        Handoff {
            directory: std::env::temp_dir(),
            arguments: arguments.iter().map(OsString::from).collect(),
            new_window: false,
        }
    }

    /// Claims `directory` in a session of its own, so no test reaches the
    /// real runtime directory.
    fn claim_here(directory: &Path, handoff: &Handoff) -> Result<Claim, InstanceError> {
        claim_with(directory, handoff, &isolated(directory))
    }

    /// A private runtime directory inside the test's own directory.
    #[cfg(target_os = "linux")]
    fn isolated(directory: &Path) -> Runtime {
        use std::os::unix::fs::DirBuilderExt as _;
        let session = directory.join("run");
        // Launches that start together make it together.
        let _ = fs::DirBuilder::new().mode(0o700).create(&session);
        Runtime {
            directory: Some(session),
            flatpak_id: None,
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn isolated(_directory: &Path) -> Runtime {
        Runtime
    }

    fn primary(directory: &Path) -> Primary {
        match claim_here(directory, &handoff(&[])).unwrap() {
            Claim::Primary(primary) => primary,
            Claim::Delivered => panic!("nothing was running"),
        }
    }

    /// [`claim_alone`] in a session of its own.
    fn claim_alone_here(directory: &Path) -> Result<Primary, InstanceError> {
        claim_alone_with(directory, &isolated(directory))
    }

    fn is_busy<T: std::fmt::Debug>(result: Result<T, InstanceError>) -> bool {
        matches!(
            result,
            Err(InstanceError::Profile(ProfileLockError::Busy { .. }))
        )
    }

    /// Whether another session could take the profile now.
    fn profile_is_free(directory: &Path) -> bool {
        match ProfileLock::take(directory) {
            Ok(_) => true,
            Err(ProfileLockError::Busy { .. }) => false,
            Err(error) => panic!("{error}"),
        }
    }

    /// A lock naming a loopback listener that is never asked anything.
    fn plant_bystander(directory: &Path) -> TcpListener {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        fs::write(
            directory.join(LOCK_NAME),
            format!("{LOCK_MAGIC}\n{port}\n{}\n", hex(&[1; TOKEN_BYTES])),
        )
        .unwrap();
        listener
    }

    fn untouched(listener: &TcpListener) -> bool {
        listener
            .accept()
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
    }

    /// Delivers `sent` from a plain launch to `running`, and returns what it
    /// received.
    fn deliver_to(running: &Primary, directory: &Path, sent: &Handoff) -> Handoff {
        thread::scope(|scope| {
            let receiver = scope.spawn(|| running.server.wait().unwrap());
            assert!(matches!(
                claim_here(directory, sent).unwrap(),
                Claim::Delivered
            ));
            receiver.join().unwrap()
        })
    }

    #[test]
    fn a_running_program_holds_the_profile_so_a_lock_first_launch_is_refused_and_a_plain_one_delivers()
     {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        // A plain launch claims the role, and with it the profile: there is
        // no moment when it is published without the profile.
        let plain = primary(path);
        assert!(is_busy(claim_alone_here(path)));
        assert!(
            !profile_is_free(path),
            "the running program holds the profile"
        );
        let later = handoff(&["later.cbz"]);
        assert_eq!(deliver_to(&plain, path, &later), later);
        drop(plain);

        // The other way round: a lock-first launch runs, and a plain launch
        // hands it its books.
        let alone = claim_alone_here(path).unwrap();
        assert!(!profile_is_free(path));
        let plain = handoff(&["plain.cbz"]);
        assert_eq!(deliver_to(&alone, path, &plain), plain);
        drop(alone);
        assert!(profile_is_free(path));
    }

    #[test]
    fn plain_and_lock_first_launches_that_start_together_leave_one_program_holding_the_profile() {
        const PLAINS: usize = 4;
        const LOCK_FIRSTS: usize = 4;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let (sender, receiver) = std::sync::mpsc::channel();
        // A launch that went wrong would leave the running program waiting
        // for its hand-off: the test fails instead of hanging.
        thread::spawn(move || {
            let outcomes: Vec<(&str, Option<Primary>)> = thread::scope(|scope| {
                let path = path.as_path();
                let launches: Vec<_> = (0..PLAINS + LOCK_FIRSTS)
                    .map(|number| {
                        scope.spawn(move || {
                            let (label, running) = if number < PLAINS {
                                match claim_here(path, &handoff(&[&format!("{number}.cbz")])) {
                                    Ok(Claim::Delivered) => return ("delivered", None),
                                    Ok(Claim::Primary(running)) => ("plain primary", running),
                                    Err(error) => panic!("a plain launch failed: {error}"),
                                }
                            } else {
                                match claim_alone_here(path) {
                                    Ok(running) => ("lock-first primary", running),
                                    Err(error) => {
                                        assert!(is_busy(Err::<(), _>(error)));
                                        return ("busy", None);
                                    }
                                }
                            };
                            assert!(!profile_is_free(path));
                            // Every other plain launch delivers to this one.
                            for _ in 0..PLAINS - usize::from(number < PLAINS) {
                                running.server.wait().unwrap();
                            }
                            // It stays until every launch is done, as a
                            // running program does.
                            (label, Some(running))
                        })
                    })
                    .collect();
                launches
                    .into_iter()
                    .map(|launch| launch.join().unwrap())
                    .collect()
            });
            let labels: Vec<&str> = outcomes.iter().map(|(label, _)| *label).collect();
            drop(outcomes);
            let _ = sender.send((labels, profile_is_free(&path)));
        });
        let (labels, freed) = receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("the launches settled");
        let count = |label| labels.iter().filter(|seen| **seen == label).count();
        let plain_primaries = count("plain primary");
        assert_eq!(
            plain_primaries + count("lock-first primary"),
            1,
            "{labels:?}"
        );
        // Every plain launch but a running one delivers, and every
        // lock-first launch but a running one is refused.
        assert_eq!(count("delivered"), PLAINS - plain_primaries, "{labels:?}");
        assert_eq!(
            count("busy"),
            LOCK_FIRSTS - (1 - plain_primaries),
            "{labels:?}"
        );
        assert!(freed, "the program let the profile go when it ended");
    }

    #[test]
    fn a_launch_that_takes_the_profile_never_asks_a_published_lock() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        // The lock names a program that no longer holds the profile, such
        // as a launch that lost it and is about to exit.
        let bystander = plant_bystander(path);
        let alone = claim_alone_here(path).unwrap();
        assert!(untouched(&bystander));
        drop(alone);
        let bystander = plant_bystander(path);
        drop(primary(path));
        assert!(untouched(&bystander));
    }

    #[test]
    fn a_launch_fails_while_a_session_that_publishes_nothing_holds_the_profile() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let command = ProfileLock::take(path).unwrap();
        let error = claim_here(path, &handoff(&["a.cbz"])).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Could not acquire the profile lock"),
            "{error}"
        );
        assert!(is_busy(claim_alone_here(path)));
        assert!(!path.join(LOCK_NAME).exists());
        // A lock its dead program left is cleared, but the profile is still
        // the command's.
        let dead = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        fs::write(
            path.join(LOCK_NAME),
            format!("{LOCK_MAGIC}\n{port}\n{}\n", hex(&[7; TOKEN_BYTES])),
        )
        .unwrap();
        assert!(is_busy(claim_here(path, &handoff(&["a.cbz"]))));
        assert!(!path.join(LOCK_NAME).exists());
        drop(command);
        drop(primary(path));
    }

    #[test]
    fn a_program_withdraws_its_address_before_it_lets_the_profile_go() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let running = primary(path);
        assert!(!profile_is_free(path));
        let lock = running.lock.address.path.clone();
        drop(running);
        assert!(!lock.exists());
        assert!(profile_is_free(path));
        // A killed program leaves its lock, but the system lets the profile
        // go, and the next launch replaces the lock.
        let killed = primary(path);
        let contents = killed.lock.address.contents.clone();
        killed.kill();
        assert!(profile_is_free(path));
        let next = primary(path);
        assert_ne!(next.lock.address.contents, contents);
    }

    #[test]
    fn a_program_that_stops_listening_withdraws_its_address_and_keeps_the_profile() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let Primary { server, lock } = primary(path);
        let published = read_lock(&path.join(LOCK_NAME)).unwrap();
        // The listener ends, as when its thread stops, and the program runs on.
        drop(server);
        assert!(!path.join(LOCK_NAME).exists());
        #[cfg(target_os = "linux")]
        if let Endpoint::Unix(socket) = &published.endpoint {
            assert!(!socket.exists(), "{}", socket.display());
        }
        #[cfg(not(target_os = "linux"))]
        let _ = published;
        assert!(!profile_is_free(path));
        // Later launches meet the profile lock at once, not a timeout.
        let started = Instant::now();
        assert!(is_busy(claim_here(path, &handoff(&["late.cbz"]))));
        assert!(is_busy(claim_alone_here(path)));
        assert!(started.elapsed() < HELLO_TIMEOUT);
        drop(lock);
        assert!(profile_is_free(path));
    }

    #[test]
    fn a_served_hand_off_is_acknowledged_only_once_it_is_taken() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let running = primary(path);
        let mut received = Vec::new();
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                running.server.serve(|handoff| {
                    received.push(handoff);
                    received.len() < 2
                })
            });
            assert!(matches!(
                claim_here(path, &handoff(&["a.cbz"])).unwrap(),
                Claim::Delivered
            ));
            // The program read this one but could not take it: its sender
            // fails instead of ending as if the books had opened.
            let refused = claim_here(path, &handoff(&["b.cbz"]));
            assert!(
                matches!(refused, Err(InstanceError::Unresponsive(_))),
                "{refused:?}"
            );
            server.join().unwrap().unwrap();
        });
        assert_eq!(received, [handoff(&["a.cbz"]), handoff(&["b.cbz"])]);
    }

    #[test]
    fn a_socket_that_fails_ends_the_serving() {
        let directory = tempfile::tempdir().unwrap();
        let running = primary(directory.path());
        match &running.server.listener {
            Listener::Tcp(listener) => listener.set_nonblocking(true),
            #[cfg(target_os = "linux")]
            Listener::Unix(listener) => listener.set_nonblocking(true),
        }
        .unwrap();
        let error = running.server.serve(|_| true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn only_a_connection_given_up_before_it_was_accepted_is_skipped() {
        let mut errors = vec![
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
        ];
        assert_eq!(
            accept_next(|| errors.pop().map_or(Ok(7), |kind| Err(kind.into()))).unwrap(),
            7
        );
        // Any other failure, such as running out of file descriptors, would
        // come again at once, so the program stops listening instead of
        // spinning.
        let mut calls = 0;
        let error = accept_next(|| -> io::Result<()> {
            calls += 1;
            Err(io::Error::other("no file descriptors left"))
        })
        .unwrap_err();
        assert_eq!((calls, error.kind()), (1, io::ErrorKind::Other));
    }

    #[test]
    fn a_profile_lock_that_cannot_be_made_says_where() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("file");
        fs::write(&file, "").unwrap();
        let error = ProfileLock::take(&file.join("profile")).unwrap_err();
        assert!(matches!(error, ProfileLockError::Open { .. }), "{error:?}");
        assert!(
            error.to_string().contains(&file.display().to_string()),
            "{error}"
        );
        // A claim reports it rather than handing off.
        let error = claim_here(&file.join("profile"), &handoff(&[])).unwrap_err();
        assert!(matches!(error, InstanceError::Io { .. }), "{error:?}");
        fs::create_dir(directory.path().join("lock")).unwrap();
        fs::create_dir(directory.path().join("lock").join(PROFILE_LOCK_NAME)).unwrap();
        let error = claim_alone_here(&directory.path().join("lock")).unwrap_err();
        assert!(
            matches!(error, InstanceError::Profile(ProfileLockError::Open { .. })),
            "{error:?}"
        );
    }

    /// A link planted where the profile lock goes, in a profile directory
    /// others can write to, must not make a launch create or lock a file
    /// where it points.
    #[test]
    fn a_symlink_where_the_profile_lock_goes_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let lock = directory.path().join(PROFILE_LOCK_NAME);
        if !crate::lock_file::plant_symlink(&elsewhere, &lock) {
            return;
        }
        let says_how_to_recover = |message: String| {
            assert!(message.contains(&lock.display().to_string()), "{message}");
            assert!(message.contains("symbolic link"), "{message}");
            assert!(message.contains("Remove the link"), "{message}");
        };
        let refused = ProfileLock::take(directory.path()).unwrap_err();
        assert!(
            matches!(refused, ProfileLockError::Link { .. }),
            "{refused:?}"
        );
        says_how_to_recover(refused.to_string());
        says_how_to_recover(
            claim_here(directory.path(), &handoff(&[]))
                .unwrap_err()
                .to_string(),
        );
        says_how_to_recover(claim_alone_here(directory.path()).unwrap_err().to_string());
        assert!(!elsewhere.exists());
        assert!(
            fs::symlink_metadata(&lock)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!directory.path().join(LOCK_NAME).exists());
    }

    /// The same for the guard. A launch that cannot take it still runs
    /// alone, so the refusal must say what stands in the way and how to
    /// clear it.
    #[test]
    fn a_symlink_where_the_guard_goes_is_refused_with_how_to_recover() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        let guard_path = directory.path().join(GUARD_NAME);
        if !crate::lock_file::plant_symlink(&elsewhere, &guard_path) {
            return;
        }
        let says_how_to_recover = |message: String| {
            assert!(
                message.contains(&guard_path.display().to_string()),
                "{message}"
            );
            assert!(message.contains("symbolic link"), "{message}");
            assert!(message.contains("Remove the link"), "{message}");
        };
        says_how_to_recover(
            claim_here(directory.path(), &handoff(&[]))
                .unwrap_err()
                .to_string(),
        );
        let refused = claim_alone_here(directory.path()).unwrap_err();
        assert!(
            matches!(refused, InstanceError::GuardLink { .. }),
            "{refused:?}"
        );
        says_how_to_recover(refused.to_string());
        assert!(!elsewhere.exists());
        assert!(fs::symlink_metadata(&guard_path).unwrap().is_symlink());
        // Nothing was decided: the profile was not taken, nor anything
        // published.
        assert!(!directory.path().join(PROFILE_LOCK_NAME).exists());
        assert!(!directory.path().join(LOCK_NAME).exists());
    }

    /// The profile directory can be shared, and a user who can open the lock
    /// can hold it.
    #[cfg(unix)]
    #[test]
    fn a_new_profile_lock_is_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        drop(ProfileLock::take(directory.path()).unwrap());
        let mode = fs::metadata(directory.path().join(PROFILE_LOCK_NAME))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    }

    /// An earlier build, or a loose umask, left both files open to others,
    /// who could hold either and block every launch.
    #[cfg(unix)]
    #[test]
    fn a_launch_makes_a_guard_and_profile_lock_that_others_can_open_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let files = [GUARD_NAME, PROFILE_LOCK_NAME].map(|name| directory.path().join(name));
        for file in &files {
            fs::write(file, "").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let running = primary(directory.path());
        for file in &files {
            let mode = fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, 0o600, "{}: {mode:o}", file.display());
        }
        drop(running);
    }

    /// A user who owns the guard or the profile lock can hold it whenever
    /// they like, so a launch refuses both and says how to recover.
    #[test]
    fn a_guard_and_profile_lock_another_user_owns_are_refused_with_how_to_recover() {
        let directory = tempfile::tempdir().unwrap();
        let names = |message: &str, path: &Path| {
            assert!(message.contains(&path.display().to_string()), "{message}");
            assert!(message.contains("another user"), "{message}");
            assert!(message.contains("administrator"), "{message}");
        };
        let refused = guard(directory.path(), User::someone_else()).unwrap_err();
        assert!(
            matches!(refused, InstanceError::GuardAccess { .. }),
            "{refused:?}"
        );
        names(&refused.to_string(), &directory.path().join(GUARD_NAME));
        let refused = ProfileLock::try_take(directory.path(), User::someone_else()).unwrap_err();
        assert!(
            matches!(refused, ProfileLockError::Foreign { .. }),
            "{refused:?}"
        );
        names(&refused.to_string(), &ProfileLock::path(directory.path()));
        assert!(refused.to_string().contains("Remove the file"), "{refused}");
    }

    /// A hard link planted at either path, to a file others can open, gives
    /// up its name, and the file it shares keeps its mode.
    #[cfg(unix)]
    #[test]
    fn a_launch_never_changes_a_file_a_guard_or_profile_lock_is_linked_to() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        fs::write(&elsewhere, "kept").unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o644)).unwrap();
        let files = [GUARD_NAME, PROFILE_LOCK_NAME].map(|name| directory.path().join(name));
        for file in &files {
            fs::hard_link(&elsewhere, file).unwrap();
        }
        let running = primary(directory.path());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        for file in &files {
            assert_eq!(mode(file), 0o600, "{}", file.display());
        }
        assert_eq!(mode(&elsewhere), 0o644);
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
        drop(running);
    }

    /// A hard link planted at either path shares a file with another name.
    /// Windows locks stop other programs reading and writing what they
    /// cover, so a launch refuses it, names it, and locks nothing; once the
    /// name is removed, as the refusal says, a launch runs.
    #[cfg(windows)]
    #[test]
    fn a_hard_link_where_the_guard_or_profile_lock_goes_is_refused_with_how_to_recover() {
        for name in [GUARD_NAME, PROFILE_LOCK_NAME] {
            let directory = tempfile::tempdir().unwrap();
            let elsewhere = directory.path().join("elsewhere");
            let planted = directory.path().join(name);
            fs::write(&elsewhere, "kept").unwrap();
            fs::hard_link(&elsewhere, &planted).unwrap();
            let says_how_to_recover = |message: String| {
                assert!(
                    message.contains(&planted.display().to_string()),
                    "{message}"
                );
                assert!(message.contains("hard link"), "{message}");
                assert!(message.contains("Remove the link"), "{message}");
            };
            says_how_to_recover(
                claim_here(directory.path(), &handoff(&[]))
                    .unwrap_err()
                    .to_string(),
            );
            says_how_to_recover(claim_alone_here(directory.path()).unwrap_err().to_string());
            if name == PROFILE_LOCK_NAME {
                let refused = ProfileLock::take(directory.path()).unwrap_err();
                assert!(
                    matches!(refused, ProfileLockError::Link { .. }),
                    "{refused:?}"
                );
                says_how_to_recover(refused.to_string());
            }
            assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
            File::open(&elsewhere).unwrap().try_lock().unwrap();
            if name == GUARD_NAME {
                // Nothing was decided: the profile was not taken.
                assert!(!directory.path().join(PROFILE_LOCK_NAME).exists());
            }
            assert!(!directory.path().join(LOCK_NAME).exists());
            fs::remove_file(&planted).unwrap();
            drop(primary(directory.path()));
            assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
        }
    }

    /// A command takes the profile without a launch's guard. A lock another
    /// session holds is left alone, as that session may be an earlier build
    /// that would not see a new file in its place, and is made private once
    /// it is let go.
    #[cfg(unix)]
    #[test]
    fn taking_the_profile_makes_its_lock_private_once_no_session_holds_it() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join(PROFILE_LOCK_NAME);
        let mode = || fs::metadata(&lock).unwrap().permissions().mode() & 0o7777;
        fs::write(&lock, "").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o666)).unwrap();
        let held = ProfileLock::take(directory.path()).unwrap();
        assert_eq!(mode(), 0o600);
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(
            ProfileLock::take(directory.path()),
            Err(ProfileLockError::Busy { .. })
        ));
        assert_eq!(mode(), 0o640);
        drop(held);
        drop(ProfileLock::take(directory.path()).unwrap());
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn a_handoff_round_trips_every_argument_as_typed() {
        let sent = Handoff {
            directory: PathBuf::from("/work dir/ü"),
            arguments: [
                "-x.cbz",
                "--",
                "a b.cbz",
                "file:///a%20b/c.cbz",
                "",
                "漫画/ペ.cbz",
            ]
            .iter()
            .map(OsString::from)
            .collect(),
            new_window: true,
        };
        assert_eq!(Handoff::decode(&sent.encode()), Ok(sent));
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_unicode_survives_the_handoff() {
        use std::os::unix::ffi::OsStringExt as _;
        let sent = Handoff {
            directory: PathBuf::from("/work"),
            arguments: vec![OsString::from_vec(b"caf\xe9.cbz".to_vec())],
            new_window: false,
        };
        let request = Handoff::decode(&sent.encode()).unwrap().into_request();
        assert_eq!(
            request.paths(),
            [PathBuf::from(OsString::from_vec(
                b"/work/caf\xe9.cbz".to_vec()
            ))]
        );
    }

    #[test]
    fn a_malformed_handoff_is_refused_with_a_reason() {
        let good = handoff(&["a.cbz"]).encode();
        assert_eq!(Handoff::decode(&good[..3]), Err(HandoffError::Truncated));
        let mut extra = good.clone();
        extra.push(0);
        assert_eq!(Handoff::decode(&extra), Err(HandoffError::Foreign));
        let mut flag = good.clone();
        flag[0] = 7;
        assert_eq!(Handoff::decode(&flag), Err(HandoffError::Foreign));
        let mut huge = vec![0];
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Handoff::decode(&huge), Err(HandoffError::TooLarge));
        let mut many = vec![0, 0, 0, 0, 0];
        many.extend_from_slice(&u32::try_from(MAX_ARGUMENTS + 1).unwrap().to_le_bytes());
        assert_eq!(Handoff::decode(&many), Err(HandoffError::TooLarge));
    }

    #[test]
    fn the_first_launch_is_the_program_and_the_second_delivers_to_it() {
        let directory = tempfile::tempdir().unwrap();
        let running = primary(directory.path());
        let sent = Handoff {
            new_window: true,
            ..handoff(&["-x.cbz", "b c.cbz"])
        };
        let waiting = thread::scope(|scope| {
            let receiver = scope.spawn(|| running.server.wait().unwrap());
            assert!(matches!(
                claim_here(directory.path(), &sent).unwrap(),
                Claim::Delivered
            ));
            receiver.join().unwrap()
        });
        assert_eq!(waiting, sent);
    }

    #[test]
    fn dropping_the_program_withdraws_the_address_and_the_next_launch_takes_over() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join(LOCK_NAME);
        drop(primary(directory.path()));
        assert!(!lock.exists());
        let again = primary(directory.path());
        assert!(lock.exists());
        drop(again);
    }

    #[test]
    fn a_lock_left_by_a_dead_program_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        // A port nothing listens on: bind one, note it, and close it.
        let dead = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        let lock = directory.path().join(LOCK_NAME);
        fs::write(
            &lock,
            format!("{LOCK_MAGIC}\n{port}\n{}\n", hex(&[7; TOKEN_BYTES])),
        )
        .unwrap();
        let running = primary(directory.path());
        assert_ne!(
            fs::read_to_string(&lock).unwrap(),
            format!("{LOCK_MAGIC}\n{port}\n{}\n", hex(&[7; TOKEN_BYTES]))
        );
        drop(running);
    }

    #[test]
    fn a_lock_that_is_not_ours_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(LOCK_NAME), "garbage").unwrap();
        drop(primary(directory.path()));
    }

    #[test]
    fn a_lock_with_more_than_a_lock_in_it_names_no_program() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join(LOCK_NAME);
        let live = primary(directory.path());
        let real = live.lock.address.contents.clone();
        // A live program's lock with a line too many, or padded past any
        // lock's size, names no program: nothing is handed to it, and the
        // profile stays with the program that holds it.
        for planted in [
            format!("{real}extra\n"),
            format!("{real}{}", "#".repeat(MAX_LOCK)),
        ] {
            fs::write(&lock, &planted).unwrap();
            assert!(read_lock(&lock).is_none());
            assert!(is_busy(claim_here(directory.path(), &handoff(&[]))));
        }
        // Once that program ends, the next launch replaces the lock.
        drop(live);
        assert!(lock.exists());
        drop(primary(directory.path()));
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_where_the_lock_goes_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join(LOCK_NAME);
        std::os::unix::fs::symlink(directory.path().join("nowhere"), &lock).unwrap();
        let running = primary(directory.path());
        assert!(fs::symlink_metadata(&lock).unwrap().file_type().is_file());
        assert!(!directory.path().join("nowhere").exists());
        drop(running);
    }

    #[test]
    fn a_connection_without_the_token_is_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let running = primary(directory.path());
        let real = handoff(&["real.cbz"]);
        let received = thread::scope(|scope| {
            let receiver = scope.spawn(|| running.server.wait().unwrap());
            // Wrong token, foreign bytes, and a body larger than allowed.
            let (magic, mut wrong) = running.server.connect().unwrap();
            wrong.write_all(magic).unwrap();
            wrong.write_all(&[0; TOKEN_BYTES]).unwrap();
            wrong.write_all(&length(0)).unwrap();
            let (_, mut foreign) = running.server.connect().unwrap();
            foreign.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
            let (magic, mut large) = running.server.connect().unwrap();
            large.write_all(magic).unwrap();
            large.write_all(&running.server.token).unwrap();
            large.write_all(&u32::MAX.to_le_bytes()).unwrap();
            drop((wrong, foreign, large));
            assert!(matches!(
                claim_here(directory.path(), &real).unwrap(),
                Claim::Delivered
            ));
            receiver.join().unwrap()
        });
        assert_eq!(received, real);
    }

    fn refused_tcp_handoff(hello: &'static [u8]) -> io::Error {
        let directory = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let lock = directory.path().join(LOCK_NAME);
        let text = format!("{LOCK_MAGIC}\n{port}\n{}\n", hex(&[1; TOKEN_BYTES]));
        fs::write(&lock, &text).unwrap();
        // The program the lock names holds the profile.
        let _profile = ProfileLock::take(directory.path()).unwrap();
        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            stream.write_all(hello).unwrap();
            stream.read(&mut [0]).unwrap()
        });
        let error = claim_here(directory.path(), &handoff(&["a.cbz"])).unwrap_err();
        let InstanceError::Unresponsive(error) = error else {
            panic!("{error}");
        };
        assert_eq!(peer.join().unwrap(), 0, "the sender wrote to the peer");
        assert_eq!(fs::read_to_string(&lock).unwrap(), text);
        error
    }

    #[test]
    fn a_foreign_tcp_listener_gets_no_request() {
        // One unexpected byte is enough to refuse the peer immediately.
        let error = refused_tcp_handoff(b"?");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
    }

    #[test]
    fn a_silent_tcp_listener_times_out_without_receiving_a_request() {
        let error = refused_tcp_handoff(b"");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
    }

    #[test]
    fn a_partial_tcp_hello_times_out_without_receiving_a_request() {
        let error = refused_tcp_handoff(&TCP_HELLO[..TCP_HELLO.len() - 1]);
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn an_inaccessible_guard_reports_how_to_recover() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(GUARD_NAME);
        File::create(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let Err(denied) = File::open(&path) else {
            // A process that can bypass file permissions cannot exercise this case.
            return;
        };
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);

        let error = claim_here(directory.path(), &handoff(&[])).unwrap_err();
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("elevated Leafturn launch"), "{message}");
        assert!(message.contains("administrator to remove it"), "{message}");
        assert!(path.exists());
        assert!(!directory.path().join(LOCK_NAME).exists());
    }

    #[test]
    fn an_old_tcp_launcher_does_not_deliver_a_second_copy() {
        let Bound {
            listener, endpoint, ..
        } = bind_tcp().unwrap();
        // A loopback endpoint's line is its port.
        let port: u16 = endpoint.line().parse().unwrap();
        let token = [1; TOKEN_BYTES];
        let directory = tempfile::tempdir().unwrap();
        let running = Server {
            listener,
            token,
            _withdrawal: Withdrawal(Arc::new(Address {
                path: directory.path().join(LOCK_NAME),
                contents: String::new(),
                published: Mutex::new(None),
            })),
        };
        let current = handoff(&["current.cbz"]);
        thread::scope(|scope| {
            let receiver = scope.spawn(|| running.wait().unwrap());
            let mut old = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            // Drain the greeting separately so the test can observe whether
            // the primary also acknowledges a request from the old launcher.
            expect_tcp_hello(&mut old).unwrap();
            let body = handoff(&["old.cbz"]).encode();
            let mut request = b"LTH1".to_vec();
            request.extend_from_slice(&token);
            request.extend_from_slice(&length(body.len()));
            request.extend_from_slice(&body);
            old.write_all(&request).unwrap();
            old.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut reply = [0];
            let result = old.read(&mut reply);
            assert!(
                matches!(result, Ok(0))
                    || result.as_ref().is_err_and(|error| matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                    )),
                "legacy request received {result:?} with reply {reply:?}"
            );
            drop(old);

            let published = Published {
                endpoint: Endpoint::Tcp(port),
                token,
                text: String::new(),
            };
            deliver(&published, &current).unwrap();
            assert_eq!(receiver.join().unwrap(), current);
        });
    }

    #[test]
    fn launches_that_start_together_agree_on_one_running_program() {
        let directory = tempfile::tempdir().unwrap();
        let launches = 8;
        let primaries: usize = thread::scope(|scope| {
            let workers: Vec<_> = (0..launches)
                .map(|number| {
                    let path = directory.path();
                    scope.spawn(move || {
                        let sent = handoff(&[&format!("{number}.cbz")]);
                        match claim_here(path, &sent).unwrap() {
                            Claim::Delivered => 0,
                            Claim::Primary(running) => {
                                // Every other launch delivers to this one.
                                for _ in 1..launches {
                                    running.server.wait().unwrap();
                                }
                                1
                            }
                        }
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .sum()
        });
        assert_eq!(primaries, 1);
    }

    #[test]
    fn a_peer_that_trickles_bytes_cannot_hold_the_socket_past_its_deadline() {
        let directory = tempfile::tempdir().unwrap();
        let running = primary(directory.path());
        let real = handoff(&["real.cbz"]);
        let started = Instant::now();
        let received = thread::scope(|scope| {
            let receiver = scope.spawn(|| running.server.wait().unwrap());
            // A peer that sends one byte of a header every quarter second,
            // which a per-read timeout would never end.
            let (magic, mut slow) = running.server.connect().unwrap();
            let trickle = scope.spawn(move || {
                while slow.write_all(&magic[..1]).is_ok() {
                    thread::sleep(Duration::from_millis(250));
                }
            });
            assert!(matches!(
                claim_here(directory.path(), &real).unwrap(),
                Claim::Delivered
            ));
            let received = receiver.join().unwrap();
            trickle.join().unwrap();
            received
        });
        assert_eq!(received, real);
        assert!(started.elapsed() < TIMEOUT, "{:?}", started.elapsed());
    }

    #[test]
    fn the_token_text_round_trips_and_rejects_damage() {
        let token = [0xab; TOKEN_BYTES];
        assert_eq!(unhex(&hex(&token)), Some(token));
        assert_eq!(unhex("ab"), None);
        assert_eq!(unhex(&"zz".repeat(TOKEN_BYTES)), None);
        assert_eq!(unhex(&"é".repeat(TOKEN_BYTES)), None);
        assert_eq!(unhex(&"a".repeat(TOKEN_BYTES * 2 + 1)), None);
        assert_eq!(unhex(&"ab".repeat(TOKEN_BYTES + 1)), None);
        assert_eq!(unhex_bytes(""), Some(Vec::new()));
    }

    #[test]
    fn an_endpoint_line_round_trips_and_rejects_damage() {
        let port = Endpoint::parse(&Endpoint::Tcp(4321).line());
        assert!(matches!(port, Some(Endpoint::Tcp(4321))), "{port:?}");
        assert!(Endpoint::parse("not a port").is_none());
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStringExt as _;
            let odd = PathBuf::from(OsString::from_vec(b"/run/a\nb\xff.sock".to_vec()));
            let line = Endpoint::Unix(odd.clone()).line();
            assert!(!line.contains('\n'));
            assert!(matches!(Endpoint::parse(&line), Some(Endpoint::Unix(path)) if path == odd));
            assert!(Endpoint::parse("unix:zz").is_none());
        }
    }
}
