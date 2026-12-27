//! The worker side of the `lt:format` wire protocol.

use std::collections::HashMap;
use std::fs::File;
#[cfg(windows)]
use std::io::Read;
#[cfg(unix)]
use std::os::fd::{FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use std::os::windows::{
    fs::FileExt,
    io::{AsHandle, FromRawHandle, OwnedHandle},
};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use lt_format_api::transport::Channel;
#[cfg(windows)]
use lt_format_api::transport::{OutputArena, WORKER_BOOTSTRAP_ENV};
use lt_format_api::wire::{
    Confinement, HostMessage, PROTOCOL_VERSION, WireError, WorkerMessage,
    is_member_checkpoint_probe,
};
#[cfg(unix)]
use lt_format_api::wire::{WORKER_FD, WORKER_FD_ENV};
use lt_format_api::{
    ByteSource, FormatProvider, FrameShape, FrameSink, Limit, MAX_READ_BYTES, MemberCheckpoint,
    MemberProgress, ProviderError, ReadError, Session,
};
#[cfg(unix)]
use memmap2::MmapMut as OutputArena;

#[cfg(unix)]
type Attachment = OwnedFd;
#[cfg(windows)]
type Attachment = OwnedHandle;

/// A source the host passed as a read-only descriptor.
struct FdSource {
    file: File,
    len: Option<u64>,
}

impl ByteSource for FdSource {
    fn len(&self) -> Option<u64> {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if buf.len() > MAX_READ_BYTES as usize {
            return Err(ReadError::TooLarge);
        }
        let mut filled = 0;
        while filled < buf.len() {
            let offset = offset
                .checked_add(filled as u64)
                .ok_or(ReadError::TooLarge)?;
            #[cfg(unix)]
            let read = self.file.read_at(&mut buf[filled..], offset);
            #[cfg(windows)]
            let read = self.file.seek_read(&mut buf[filled..], offset);
            match read {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(ReadError::Io(error.to_string())),
            }
        }
        Ok(filled)
    }
}

trait ArenaOutput {
    fn len(&self) -> usize;
    fn put(&mut self, offset: usize, bytes: &[u8]);
}

#[cfg(unix)]
impl ArenaOutput for &mut [u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn put(&mut self, offset: usize, bytes: &[u8]) {
        if let Some(target) = offset
            .checked_add(bytes.len())
            .and_then(|end| self.get_mut(offset..end))
        {
            target.copy_from_slice(bytes);
        }
    }
}

#[cfg(windows)]
impl ArenaOutput for OutputArena {
    fn len(&self) -> usize {
        self.capacity()
    }

    fn put(&mut self, offset: usize, bytes: &[u8]) {
        self.write(offset, bytes);
    }
}

/// Writes rows into the shared arena and asks the host to take them.
struct ArenaSink<'a> {
    channel: &'a Channel,
    arena: &'a mut dyn ArenaOutput,
    row_bytes: Option<usize>,
    broken: Option<WireError>,
}

impl ArenaSink<'_> {
    fn call(&mut self, message: &WorkerMessage) -> Result<(), ProviderError> {
        let reply = self
            .channel
            .send(message, &[])
            .and_then(|()| self.channel.recv::<HostMessage>(None));
        match reply {
            Ok((HostMessage::SinkReply(result), _)) => result,
            Ok((other, _)) => {
                self.broken = Some(WireError::Protocol(unexpected(&other)));
                Err(ProviderError::WorkerGone)
            }
            Err(error) => {
                self.broken = Some(error);
                Err(ProviderError::WorkerGone)
            }
        }
    }
}

fn unexpected(message: &HostMessage) -> &'static str {
    match message {
        HostMessage::Hello { .. } => "unexpected hello",
        HostMessage::SinkReply(_) => "sink reply outside a sink call",
        _ => "request during a sink call",
    }
}

impl FrameSink for ArenaSink<'_> {
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
        self.row_bytes = shape.row_bytes().and_then(|row| usize::try_from(row).ok());
        self.call(&WorkerMessage::Reserve(shape))
    }

    fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
        // Place what fits; the host recomputes the offset and rejects
        // anything outside the reservation or the arena.
        if let Some(start) = self
            .row_bytes
            .and_then(|row| row.checked_mul(first_row as usize))
        {
            self.arena.put(start, pixels);
        }
        self.call(&WorkerMessage::WriteRows {
            first_row,
            bytes: pixels.len() as u64,
        })
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        self.call(&WorkerMessage::Commit)
    }
}

/// Receives the hello, maps the arena, confines the process when asked and
/// acknowledges with `info`.
///
/// Confinement applies only when this process has a single thread, so every
/// later thread inherits it; otherwise the acknowledgement reports none.
///
/// # Errors
///
/// Protocol failures, a missing or undersized arena, or a version mismatch.
pub fn handshake(
    channel: &Channel,
    info: &lt_format_api::ProviderInfo,
) -> Result<OutputArena, WireError> {
    let (arena, confine, _) = receive_hello(channel, false)?;
    #[cfg(target_os = "linux")]
    let confinement = if confine && single_threaded()? {
        crate::confine().report
    } else {
        Confinement::default()
    };
    #[cfg(not(target_os = "linux"))]
    let confinement = {
        if confine {
            return Err(WireError::Protocol("worker-side confinement is Linux-only"));
        }
        Confinement::default()
    };
    acknowledge_hello(channel, info, confinement)?;
    Ok(arena)
}

fn receive_hello(
    channel: &Channel,
    has_payload: bool,
) -> Result<(OutputArena, bool, Option<Attachment>), WireError> {
    let (hello, mut fds) = channel.recv::<HostMessage>(None)?;
    let HostMessage::Hello {
        protocol,
        arena_bytes,
        confine,
    } = hello
    else {
        return Err(WireError::Protocol("expected hello"));
    };
    if protocol != PROTOCOL_VERSION {
        return Err(WireError::Version(protocol));
    }
    if fds.len() != 1 + usize::from(has_payload) {
        return Err(WireError::Descriptors("unexpected hello attachments"));
    }
    let payload = if has_payload { fds.pop() } else { None };
    let arena = fds.pop().expect("hello needs an arena");
    let len = usize::try_from(arena_bytes).map_err(|_| WireError::TooLarge(arena_bytes))?;
    #[cfg(unix)]
    let arena = {
        let arena = File::from(arena);
        if arena.metadata()?.len() < arena_bytes {
            return Err(WireError::Descriptors("arena smaller than announced"));
        }
        // SAFETY: Linux seals the arena against shrinking. Darwin's POSIX
        // shared-memory object has fixed size after its first ftruncate.
        unsafe { memmap2::MmapOptions::new().len(len).map_mut(&arena)? }
    };
    #[cfg(windows)]
    // SAFETY: the trusted supervisor created a fresh section for this
    // process and waits for protocol publication before reading it.
    let arena = unsafe { OutputArena::map(arena.as_handle(), len)? };
    Ok((arena, confine, payload))
}

fn acknowledge_hello(
    channel: &Channel,
    info: &lt_format_api::ProviderInfo,
    confinement: Confinement,
) -> Result<(), WireError> {
    channel.send(
        &WorkerMessage::HelloAck {
            protocol: PROTOCOL_VERSION,
            info: info.clone(),
            confinement,
        },
        &[],
    )
}

/// Initializes a provider from an attached payload after installing Linux
/// confinement, then acknowledges the worker hello and serves requests.
///
/// # Errors
///
/// A failed handshake, incomplete confinement or provider initialization.
#[cfg(target_os = "linux")]
pub fn run_confined_payload<P: FormatProvider>(
    load: impl FnOnce(OwnedFd) -> Result<P, Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let channel = worker_channel()?;
    let (mut arena, confine, payload) = receive_hello(&channel, true)?;
    if !confine || !single_threaded()? {
        return Err(WireError::Protocol("payload requires worker-side confinement").into());
    }
    let report = crate::confine().report;
    if !report.no_new_privs || !report.seccomp || report.landlock_abi < 1 {
        return Err(WireError::Protocol("payload confinement failed").into());
    }
    let mut provider = load(payload.expect("received the payload descriptor"))?;
    acknowledge_hello(&channel, provider.info(), report)?;
    serve(&mut provider, &channel, &mut arena)?;
    Ok(())
}

/// Checks whether confinement can cover every thread in this process.
///
/// # Errors
///
/// IO errors when the process's task directory cannot be read.
#[cfg(target_os = "linux")]
pub fn single_threaded() -> std::io::Result<bool> {
    let mut tasks = std::fs::read_dir("/proc/self/task")?;
    Ok(tasks.next().transpose()?.is_some() && tasks.next().transpose()?.is_none())
}

/// Serves calls until the host closes the connection.
///
/// # Errors
///
/// Protocol failures; a clean close is `Ok`.
#[cfg(unix)]
pub fn serve(
    provider: &mut dyn FormatProvider,
    channel: &Channel,
    mut arena: &mut [u8],
) -> Result<(), WireError> {
    serve_calls(provider, channel, &mut arena)
}

/// Serves calls from the Windows supervisor until it closes the pipe.
///
/// # Errors
///
/// Protocol failures. A clean close is `Ok`.
#[cfg(windows)]
fn serve(
    provider: &mut dyn FormatProvider,
    channel: &Channel,
    arena: &mut OutputArena,
) -> Result<(), WireError> {
    serve_calls(provider, channel, arena)
}

fn serve_calls(
    provider: &mut dyn FormatProvider,
    channel: &Channel,
    arena: &mut dyn ArenaOutput,
) -> Result<(), WireError> {
    let mut sessions: HashMap<u32, Box<dyn Session>> = HashMap::new();
    let mut member_checkpoints = false;
    loop {
        let (message, mut fds) = match channel.recv::<HostMessage>(None) {
            Ok(received) => received,
            Err(WireError::Closed) => return Ok(()),
            Err(error) => return Err(error),
        };
        if !fds.is_empty() && !matches!(message, HostMessage::Open { .. }) {
            return Err(WireError::Descriptors(
                "descriptor on a message that takes none",
            ));
        }
        let reply = match message {
            HostMessage::Probe { head, name_hint }
                if provider.member_checkpoints()
                    && is_member_checkpoint_probe(&head, name_hint.as_deref()) =>
            {
                member_checkpoints = true;
                WorkerMessage::MemberCheckpoints
            }
            HostMessage::Probe { head, name_hint } => {
                WorkerMessage::Probed(provider.probe(&head, name_hint.as_deref()))
            }
            HostMessage::Open { session, len } => {
                let fd = fds
                    .pop()
                    .filter(|_| fds.is_empty())
                    .ok_or(WireError::Descriptors("open needs one source"))?;
                let source = FdSource {
                    file: File::from(fd),
                    len,
                };
                let opened = provider.open(Box::new(source)).map(|opened| {
                    sessions.insert(session, opened);
                });
                WorkerMessage::Opened(opened)
            }
            HostMessage::Describe { session } => WorkerMessage::Described(
                lookup(&mut sessions, session).and_then(|session| session.describe()),
            ),
            HostMessage::Decode { session, request } => {
                let mut sink = ArenaSink {
                    channel,
                    arena,
                    row_bytes: None,
                    broken: None,
                };
                let decoded = lookup(&mut sessions, session)
                    .and_then(|session| session.decode(&request, &mut sink));
                if let Some(error) = sink.broken {
                    return Err(error);
                }
                WorkerMessage::Decoded(decoded)
            }
            HostMessage::DecodeView { session, view } => {
                let mut sink = ArenaSink {
                    channel,
                    arena,
                    row_bytes: None,
                    broken: None,
                };
                let decoded = lookup(&mut sessions, session)
                    .and_then(|session| session.decode_view(&view, &mut sink));
                if let Some(error) = sink.broken {
                    return Err(error);
                }
                WorkerMessage::Decoded(decoded)
            }
            HostMessage::PageGeometry { session, index } => WorkerMessage::Geometry(
                lookup(&mut sessions, session).and_then(|session| session.page_geometry(index)),
            ),
            HostMessage::Outline {
                session,
                cursor,
                limit,
            } => WorkerMessage::Outlined(
                lookup(&mut sessions, session).and_then(|session| session.outline(cursor, limit)),
            ),
            HostMessage::List {
                session,
                cursor,
                limit,
            } => WorkerMessage::Listed(
                lookup(&mut sessions, session).and_then(|session| session.list(cursor, limit)),
            ),
            HostMessage::ReadMember {
                session,
                token,
                max_bytes,
            } => {
                let result = lookup(&mut sessions, session)
                    .and_then(|session| read_member(&mut **session, token, max_bytes, arena, None));
                WorkerMessage::MemberRead(result)
            }
            HostMessage::ReadMemberWith {
                session,
                token,
                max_bytes,
            } => {
                if !member_checkpoints {
                    return Err(WireError::Protocol(
                        "member checkpoints were not negotiated",
                    ));
                }
                let mut broken = None;
                let mut last = None;
                let mut reported_data = false;
                let mut checkpoint = |progress: MemberProgress| {
                    let first_data = progress.packed != 0 && !reported_data;
                    if !first_data
                        && last.is_some_and(|at: Instant| at.elapsed() < CHECKPOINT_INTERVAL)
                    {
                        return Ok(());
                    }
                    last = Some(Instant::now());
                    reported_data |= first_data;
                    member_checkpoint(channel, progress).map_err(|error| {
                        broken = Some(error);
                        ProviderError::WorkerGone
                    })?
                };
                let result = lookup(&mut sessions, session).and_then(|session| {
                    read_member(
                        &mut **session,
                        token,
                        max_bytes,
                        arena,
                        Some(&mut checkpoint),
                    )
                });
                if let Some(error) = broken {
                    return Err(error);
                }
                WorkerMessage::MemberRead(result)
            }
            HostMessage::Close { session } => {
                sessions.remove(&session);
                continue;
            }
            HostMessage::Grant { .. } => {
                return Err(WireError::Protocol("grant outside a buffer request"));
            }
            other @ (HostMessage::Hello { .. } | HostMessage::SinkReply(_)) => {
                return Err(WireError::Protocol(unexpected(&other)));
            }
        };
        channel.send(&reply, &[])?;
    }
}

const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(10);

fn member_checkpoint(
    channel: &Channel,
    progress: MemberProgress,
) -> Result<Result<(), ProviderError>, WireError> {
    channel.send(&WorkerMessage::MemberCheckpoint(progress), &[])?;
    match channel.recv::<HostMessage>(None)? {
        (HostMessage::SinkReply(result), attachments) if attachments.is_empty() => Ok(result),
        _ => Err(WireError::Protocol("expected member checkpoint reply")),
    }
}

fn read_member(
    session: &mut dyn Session,
    token: u64,
    max_bytes: u32,
    arena: &mut dyn ArenaOutput,
    checkpoint: Option<&mut MemberCheckpoint<'_>>,
) -> Result<u32, ProviderError> {
    if max_bytes as usize > arena.len() {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
    }
    let bytes = match checkpoint {
        Some(checkpoint) => session.read_member_with(token, max_bytes, checkpoint)?,
        None => session.read_member(token, max_bytes)?,
    };
    let count = u32::try_from(bytes.len())
        .ok()
        .filter(|&count| count <= max_bytes)
        .ok_or_else(|| ProviderError::OutputRejected("member exceeded requested size".into()))?;
    arena.put(0, &bytes);
    Ok(count)
}

fn lookup(
    sessions: &mut HashMap<u32, Box<dyn Session>>,
    session: u32,
) -> Result<&mut Box<dyn Session>, ProviderError> {
    sessions
        .get_mut(&session)
        .ok_or(ProviderError::SessionExpired)
}

/// Connects to the supervisor, then serves `provider` until the connection closes.
pub fn run(mut provider: impl FormatProvider) -> ExitCode {
    let channel = match worker_channel() {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("worker setup failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let info = provider.info().clone();
    let result =
        handshake(&channel, &info).and_then(|mut arena| serve(&mut provider, &channel, &mut arena));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}: {error}", info.id);
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn worker_channel() -> Result<Channel, WireError> {
    if std::env::var(WORKER_FD_ENV)
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        != Some(WORKER_FD)
    {
        return Err(WireError::Protocol(
            "start this worker through lt-format-host",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: PR_SET_DUMPABLE takes an integer and touches no memory.
        if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } == -1 {
            return Err(std::io::Error::last_os_error().into());
        }
        crate::coverage::keep_profile();
    }
    // SAFETY: the supervisor placed the dedicated socket on WORKER_FD and
    // announced it through WORKER_FD_ENV. This adopts it once.
    Ok(Channel::new(UnixStream::from(unsafe {
        OwnedFd::from_raw_fd(WORKER_FD)
    })))
}

#[cfg(windows)]
fn worker_channel() -> Result<Channel, WireError> {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
    };
    // Windows runs its error reporter with a crashed worker's own restricted
    // token and error mode. The reporter cannot initialize under that token, and
    // without SEM_FAILCRITICALERRORS it raises a dialog about it, which keeps
    // the dead worker, and the connection its host waits on, open.
    // SAFETY: changes only this process's error mode.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    let bootstrap = std::env::var(WORKER_BOOTSTRAP_ENV)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value != 0 && value != usize::MAX)
        .ok_or(WireError::Protocol(
            "start this worker through lt-format-host",
        ))?;
    // SAFETY: the supervisor placed the read-only bootstrap endpoint in this
    // child's handle list. It is separate from the actual worker connection.
    let mut bootstrap = File::from(unsafe { OwnedHandle::from_raw_handle(bootstrap as _) });
    let mut raw = [0; 8];
    bootstrap.read_exact(&mut raw)?;
    let pipe = usize::try_from(u64::from_le_bytes(raw))
        .ok()
        .filter(|&value| value != 0 && value != usize::MAX)
        .ok_or(WireError::Protocol("invalid worker connection"))?;
    // SAFETY: the trusted host duplicated this endpoint into our process
    // and published it exactly once.
    unsafe { Ok(Channel::worker(OwnedHandle::from_raw_handle(pipe as _))?) }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
