//! The worker side of the `lt:format` wire protocol.

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use lt_format_api::transport::Channel;
use lt_format_api::wire::{
    Confinement, HostMessage, PROTOCOL_VERSION, WORKER_FD, WORKER_FD_ENV, WireError, WorkerMessage,
};
use lt_format_api::{
    ByteSource, FormatProvider, FrameShape, FrameSink, Limit, MAX_READ_BYTES, ProviderError,
    ReadError, Session,
};
use memmap2::MmapMut;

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
            match self
                .file
                .read_at(&mut buf[filled..], offset + filled as u64)
            {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(ReadError::Io(error.to_string())),
            }
        }
        Ok(filled)
    }
}

/// Writes rows into the shared arena and asks the host to take them.
struct ArenaSink<'a> {
    channel: &'a Channel,
    arena: &'a mut [u8],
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
        let target = self
            .row_bytes
            .and_then(|row| row.checked_mul(first_row as usize))
            .and_then(|start| self.arena.get_mut(start..start.checked_add(pixels.len())?));
        if let Some(target) = target {
            target.copy_from_slice(pixels);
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
) -> Result<MmapMut, WireError> {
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
    let arena = fds
        .pop()
        .filter(|_| fds.is_empty())
        .ok_or(WireError::Descriptors("hello needs one arena"))?;
    let arena = File::from(arena);
    if arena.metadata()?.len() < arena_bytes {
        return Err(WireError::Descriptors("arena smaller than announced"));
    }
    let len = usize::try_from(arena_bytes).map_err(|_| WireError::TooLarge(arena_bytes))?;
    // SAFETY: the host sealed the arena against shrinking before sending it,
    // so the mapping cannot lose its backing pages.
    let arena = unsafe { memmap2::MmapOptions::new().len(len).map_mut(&arena)? };
    let confinement = if confine && single_threaded()? {
        crate::confine()
    } else {
        Confinement::default()
    };
    channel.send(
        &WorkerMessage::HelloAck {
            protocol: PROTOCOL_VERSION,
            info: info.clone(),
            confinement,
        },
        &[],
    )?;
    Ok(arena)
}

/// Checks whether confinement can cover every thread in this process.
///
/// # Errors
///
/// IO errors when the process's task directory cannot be read.
pub fn single_threaded() -> std::io::Result<bool> {
    let mut tasks = std::fs::read_dir("/proc/self/task")?;
    Ok(tasks.next().transpose()?.is_some() && tasks.next().transpose()?.is_none())
}

/// Serves calls until the host closes the connection.
///
/// # Errors
///
/// Protocol failures; a clean close is `Ok`.
pub fn serve(
    provider: &mut dyn FormatProvider,
    channel: &Channel,
    arena: &mut [u8],
) -> Result<(), WireError> {
    let mut sessions: HashMap<u32, Box<dyn Session>> = HashMap::new();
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
            HostMessage::Probe { head, name_hint } => {
                WorkerMessage::Probed(provider.probe(&head, name_hint.as_deref()))
            }
            HostMessage::Open { session, len } => {
                let fd: OwnedFd = fds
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
                let result = lookup(&mut sessions, session).and_then(|session| {
                    if max_bytes as usize > arena.len() {
                        return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
                    }
                    let bytes = session.read_member(token, max_bytes)?;
                    let count = u32::try_from(bytes.len())
                        .ok()
                        .filter(|&count| count <= max_bytes)
                        .ok_or_else(|| {
                            ProviderError::OutputRejected("member exceeded requested size".into())
                        })?;
                    arena[..bytes.len()].copy_from_slice(&bytes);
                    Ok(count)
                });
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

fn lookup(
    sessions: &mut HashMap<u32, Box<dyn Session>>,
    session: u32,
) -> Result<&mut Box<dyn Session>, ProviderError> {
    sessions
        .get_mut(&session)
        .ok_or(ProviderError::SessionExpired)
}

/// A worker binary's whole `main`: connect on [`WORKER_FD`], handshake and
/// serve `provider` until the host closes the connection.
pub fn run(mut provider: impl FormatProvider) -> ExitCode {
    if std::env::var(WORKER_FD_ENV)
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        != Some(WORKER_FD)
    {
        eprintln!("{WORKER_FD_ENV} must be {WORKER_FD}; start this worker through lt-format-host");
        return ExitCode::FAILURE;
    }
    // A crashing worker must close its socket at once rather than wait for a
    // core dump (systemd-coredump holds a dying process for seconds), and a
    // non-dumpable process cannot be ptraced by its siblings either.
    // SAFETY: PR_SET_DUMPABLE takes an integer and touches no memory.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } == -1 {
        eprintln!(
            "PR_SET_DUMPABLE failed: {}",
            std::io::Error::last_os_error()
        );
        return ExitCode::FAILURE;
    }
    // SAFETY: the supervisor placed the connected socket on WORKER_FD and
    // announced it through WORKER_FD_ENV; nothing else owns that number.
    let channel = Channel::new(UnixStream::from(unsafe { OwnedFd::from_raw_fd(WORKER_FD) }));
    crate::coverage::keep_profile();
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

#[cfg(test)]
mod tests;
