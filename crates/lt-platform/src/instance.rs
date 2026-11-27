//! One running program per profile, and the hand-off to it.
//!
//! The first launch binds a socket and publishes where it listens and a
//! random token in the profile's instance directory. A later launch of the
//! same profile reads that file, sends its arguments over the socket and
//! exits. The token keeps another local user, or a stray program, from
//! driving the reader. A file left by a program that died is detected when
//! the socket refuses the connection, and replaced.
//!
//! On Linux the socket is a Unix domain socket in the session's runtime
//! directory (the `unix` module), which a Flatpak sandbox without network
//! access still reaches, and only a lock file and socket the launching user
//! owns are trusted; elsewhere, and on Linux when no socket path fits or
//! works, it is a loopback TCP port. On TCP the listener identifies the
//! protocol before the sender writes its token or arguments.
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
    time::{Duration, Instant},
};

use crate::activation::{ActivationQueue, OpenRequest, OpenSource};

#[cfg(target_os = "linux")]
mod unix;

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
    /// Several launches raced for the lock and none settled it.
    #[error("could not settle which launch is the running program")]
    Contended,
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
    pub server: Server,
    /// Withdraws the published address when dropped.
    pub lock: InstanceLock,
}

/// Removes the published address when the program ends.
#[derive(Debug)]
pub struct InstanceLock {
    path: PathBuf,
    contents: String,
    #[cfg(target_os = "linux")]
    socket: Option<unix::SocketFile>,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Another launch may have replaced a lock it judged stale; remove
        // only the one this program wrote, while no launch is deciding.
        let _guard = self.path.parent().map(guard);
        if lock_text(&self.path).is_some_and(|current| current == self.contents)
            && let Err(error) = remove_if_present(&self.path)
        {
            eprintln!("Could not withdraw {}: {error}", self.path.display());
        }
        // The socket goes too while the guard is held, so the next launch
        // binds afresh even if this program's listener has not closed yet.
        #[cfg(target_os = "linux")]
        drop(self.socket.take());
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

/// The socket a running program listens on.
#[derive(Debug)]
pub struct Server {
    listener: Listener,
    token: [u8; TOKEN_BYTES],
}

impl Server {
    /// Waits for the next valid hand-off. A connection that is not one, or
    /// that carries the wrong token, is dropped and the wait goes on.
    pub fn wait(&self) -> io::Result<Handoff> {
        loop {
            let handoff = match &self.listener {
                Listener::Tcp(listener) => self.receive(listener.accept()?.0, TCP_HELLO, TCP_MAGIC),
                #[cfg(target_os = "linux")]
                Listener::Unix(listener) => self.receive(listener.accept()?.0, &[], UNIX_MAGIC),
            };
            if let Some(handoff) = handoff {
                return Ok(handoff);
            }
        }
    }

    fn receive(
        &self,
        mut stream: impl Connection,
        hello: &[u8],
        magic: &[u8; 4],
    ) -> Option<Handoff> {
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
        // The sender waits for this byte, so a request that was not read
        // is never reported as delivered.
        stream.write_all(&[ACCEPTED]).ok()?;
        Some(handoff)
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
fn guard(directory: &Path) -> Result<File, InstanceError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    // Only this user may hold the guard, as only this user may read the lock.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
        // A symlink planted in a shared directory must not choose the file.
        #[cfg(target_os = "linux")]
        options.custom_flags(unix::O_NOFOLLOW);
    }
    let path = directory.join(GUARD_NAME);
    let file = options.open(&path).map_err(|source| {
        if source.kind() == io::ErrorKind::PermissionDenied {
            InstanceError::GuardAccess { path, source }
        } else {
            io_error("cannot open the instance guard")(source)
        }
    })?;
    file.lock()
        .map_err(io_error("cannot take the instance guard"))?;
    Ok(file)
}

/// Becomes the running program for the profile whose instance directory is
/// `directory`, or delivers `handoff` to the program that already is.
pub fn claim(directory: &Path, handoff: &Handoff) -> Result<Claim, InstanceError> {
    claim_with(directory, handoff, &Runtime::from_env())
}

/// [`claim`] in the session `runtime` describes.
fn claim_with(
    directory: &Path,
    handoff: &Handoff,
    runtime: &Runtime,
) -> Result<Claim, InstanceError> {
    fs::create_dir_all(directory).map_err(io_error("cannot create the instance directory"))?;
    let _guard = guard(directory)?;
    let lock_path = directory.join(LOCK_NAME);
    for _ in 0..4 {
        if let Some(published) = read_lock(&lock_path) {
            match deliver(&published, handoff) {
                Ok(()) => return Ok(Claim::Delivered),
                Err(error) if is_gone(&error) => {
                    // Only the lock that was tried is stale.
                    if lock_text(&lock_path).is_some_and(|now| now == published.text) {
                        remove_if_present(&lock_path)
                            .map_err(io_error("cannot remove a stale lock"))?;
                    }
                    continue;
                }
                Err(error) => return Err(InstanceError::Unresponsive(error)),
            }
        } else if fs::symlink_metadata(&lock_path).is_ok() {
            // Not a lock this program wrote, even a dangling symlink: nothing
            // is listening for it. Removing a symlink never touches its target.
            remove_if_present(&lock_path).map_err(io_error("cannot remove an unreadable lock"))?;
        }
        let bound = bind(directory, runtime)?;
        let mut token = [0; TOKEN_BYTES];
        getrandom::fill(&mut token).map_err(InstanceError::Random)?;
        let contents = format!("{LOCK_MAGIC}\n{}\n{}\n", bound.endpoint.line(), hex(&token));
        match create_lock(&lock_path, &contents) {
            Ok(()) => {
                return Ok(Claim::Primary(Primary {
                    server: Server {
                        listener: bound.listener,
                        token,
                    },
                    lock: InstanceLock {
                        path: lock_path,
                        contents,
                        #[cfg(target_os = "linux")]
                        socket: bound.socket,
                    },
                }));
            }
            // Another launch published first: deliver to it on the next turn.
            // Dropping `bound` removes the socket it made.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error("cannot publish the instance")(error)),
        }
    }
    Err(InstanceError::Contended)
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
    fn a_lock_with_more_than_a_lock_in_it_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join(LOCK_NAME);
        let live = primary(directory.path());
        let real = live.lock.contents.clone();
        // A live program's lock with a line too many, or padded past any
        // lock's size, names no program: the launch runs as its own.
        for planted in [
            format!("{real}extra\n"),
            format!("{real}{}", "#".repeat(MAX_LOCK)),
        ] {
            fs::write(&lock, &planted).unwrap();
            assert!(read_lock(&lock).is_none());
            assert!(matches!(
                claim_here(directory.path(), &handoff(&[])).unwrap(),
                Claim::Primary(_)
            ));
        }
        drop(live);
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
        let port = match endpoint {
            Endpoint::Tcp(port) => port,
            #[cfg(target_os = "linux")]
            Endpoint::Unix(_) => unreachable!(),
        };
        let token = [1; TOKEN_BYTES];
        let running = Server { listener, token };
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
