//! The `native-worker` executor (PLAN §6.3): a supervised child process
//! speaking the `lt:format` wire protocol.
//!
//! The host creates a sealed shared-memory arena and passes it at hello;
//! sources travel as read-only descriptors, never paths. Every call has a
//! deadline: a worker that misses it is killed. A dead worker restarts after
//! the backoff schedule, then is disabled for the session, and sessions on
//! it reopen transparently on the next call, so the host loses no state.
//! Linux only; macOS (`shm_open`, Seatbelt) and Windows (`DuplicateHandle`,
//! Job Object) follow the same protocol and are design-only for now.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lt_format_api::transport::Channel;
use lt_format_api::wire::{
    Confinement, HostMessage, PROTOCOL_VERSION, WORKER_FD, WORKER_FD_ENV, WireError, WorkerMessage,
};
use lt_format_api::{
    ByteSource, DecodeRequest, Description, FormatProvider, FrameShape, FrameSink, Level, Limit,
    ListPage, MAX_READ_BYTES, ProbeResult, ProviderError, ProviderInfo, Session,
};
use memmap2::Mmap;
use rustix::fs::{MemfdFlags, SealFlags};

use crate::deadline::CallDeadlines;

/// Bytes of worker stderr kept for diagnostics (PLAN §6.3).
const STDERR_TAIL: usize = 4 << 10;

/// Log lines kept between [`WorkerProvider::take_logs`] calls.
const LOG_LINES: usize = 256;

/// How to start and police one worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSpec {
    /// The worker executable.
    pub program: PathBuf,
    /// Per-call deadlines.
    pub deadlines: CallDeadlines,
    /// Bytes in the shared output arena; the largest frame it can return.
    pub arena_bytes: u64,
    /// Address-space cap (`RLIMIT_AS`), if any.
    pub memory_bytes: Option<u64>,
    /// Whether the worker must confine itself.
    pub confine: bool,
    /// Delay before each restart; one more failure disables the worker.
    pub backoff: Vec<Duration>,
    /// The largest source copied into memory for a source without a
    /// descriptor.
    pub spool_bytes: u64,
}

impl WorkerSpec {
    /// PLAN §6.3 defaults: restarts after 100 ms, 400 ms and 1.6 s, a 256 MiB
    /// arena, a 1 GiB address-space cap, and confinement on.
    #[must_use]
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            deadlines: CallDeadlines::default(),
            arena_bytes: 256 << 20,
            memory_bytes: Some(1 << 30),
            confine: true,
            backoff: vec![
                Duration::from_millis(100),
                Duration::from_millis(400),
                Duration::from_millis(1600),
            ],
            spool_bytes: 512 << 20,
        }
    }
}

/// Why a worker did not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The process or its arena could not be created.
    #[error("spawn failed: {0}")]
    Spawn(#[from] std::io::Error),
    /// The hello exchange failed.
    #[error("hello failed: {0}; stderr: {1}")]
    Hello(WireError, String),
    /// A restarted worker reported a different provider.
    #[error("worker now reports {0}, expected {1}")]
    Identity(String, String),
}

/// Counters a host reads for diagnostics and measurement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerStats {
    /// Processes started.
    pub spawns: u32,
    /// Workers that died or were killed.
    pub failures: u32,
    /// Of those, kills for a missed deadline.
    pub deadline_kills: u32,
    /// Whether the worker is disabled for the session.
    pub disabled: bool,
    /// What the last worker reported about its confinement.
    pub confinement: Confinement,
    /// The last [`STDERR_TAIL`] bytes of stderr from the last failed worker.
    pub stderr_tail: String,
}

struct Process {
    child: Child,
    channel: Channel,
    arena: Mmap,
    stderr: Arc<Mutex<VecDeque<u8>>>,
    reader: Option<JoinHandle<()>>,
}

/// How long a worker may take to exit after its connection closes.
const EXIT_GRACE: Duration = Duration::from_millis(500);

impl Process {
    /// Closes the connection and lets the worker exit on its own, killing it
    /// if it outlives [`EXIT_GRACE`].
    fn retire(self) {
        // Shutting down a socket the worker already closed is not an error
        // worth reporting; the wait below settles the process either way.
        let _ = self.channel.stream().shutdown(std::net::Shutdown::Both);
        // A pidfd becomes readable when the process exits; `stop` reaps it
        // or kills it if the grace period ran out.
        let pid = rustix::process::Pid::from_child(&self.child);
        if let Ok(pidfd) = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()) {
            let mut ready = [rustix::event::PollFd::new(
                &pidfd,
                rustix::event::PollFlags::IN,
            )];
            let grace = rustix::time::Timespec::try_from(EXIT_GRACE)
                .expect("half a second fits a timespec");
            let _ = rustix::event::poll(&mut ready, Some(&grace));
        }
        self.stop();
    }

    /// Kills the worker now and returns its stderr tail.
    fn stop(mut self) -> String {
        // The child may already be gone; kill and wait both report that,
        // and either way the process is reaped below.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            reader
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        }
        let tail = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&tail.iter().copied().collect::<Vec<_>>()).into_owned()
    }
}

struct Supervisor {
    spec: WorkerSpec,
    process: Option<Process>,
    info: Option<ProviderInfo>,
    generation: u64,
    restart_at: Option<Instant>,
    next_session: u32,
    stats: WorkerStats,
    logs: VecDeque<(Level, String)>,
}

fn lock(shared: &Mutex<Supervisor>) -> MutexGuard<'_, Supervisor> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn arena(bytes: u64) -> std::io::Result<(File, Mmap)> {
    let fd = rustix::fs::memfd_create(
        "lt-worker-arena",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    rustix::fs::ftruncate(&fd, bytes)?;
    rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
    let file = File::from(fd);
    // SAFETY: the memfd is sealed against shrinking, so the mapping keeps its
    // pages; the worker can change their contents, which the host treats as
    // untrusted pixels.
    let map = unsafe { Mmap::map(&file)? };
    Ok((file, map))
}

fn drain(mut stderr: impl Read, tail: &Mutex<VecDeque<u8>>) {
    let mut chunk = [0; 1024];
    while let Ok(read) = stderr.read(&mut chunk) {
        if read == 0 {
            return;
        }
        let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
        tail.extend(&chunk[..read]);
        let excess = tail.len().saturating_sub(STDERR_TAIL);
        tail.drain(..excess);
    }
}

impl Supervisor {
    fn spawn(&mut self) -> Result<(), StartError> {
        let (arena_file, arena_map) = arena(self.spec.arena_bytes)?;
        let (ours, theirs) = UnixStream::pair()?;
        let child_fd = theirs.as_raw_fd();
        let memory = self.spec.memory_bytes;
        let mut command = Command::new(&self.spec.program);
        command
            .env(WORKER_FD_ENV, WORKER_FD.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // SAFETY: the closure runs between fork and exec and calls only
        // async-signal-safe functions (dup2, fcntl, prctl, setrlimit). A
        // worker gets no core dumps: they would delay crash detection and
        // could hold decoded user content.
        unsafe {
            command.pre_exec(move || {
                if child_fd == WORKER_FD {
                    if libc::fcntl(WORKER_FD, libc::F_SETFD, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                } else if libc::dup2(child_fd, WORKER_FD) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                let no_core = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &raw const no_core) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(bytes) = memory {
                    let limit = libc::rlimit {
                        rlim_cur: bytes,
                        rlim_max: bytes,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &raw const limit) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        drop(theirs);
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let reader = child.stderr.take().map(|pipe| {
            let tail = Arc::clone(&stderr);
            std::thread::spawn(move || drain(pipe, &tail))
        });
        let process = Process {
            child,
            channel: Channel::new(ours),
            arena: arena_map,
            stderr,
            reader,
        };
        self.stats.spawns += 1;
        let hello = HostMessage::Hello {
            protocol: PROTOCOL_VERSION,
            arena_bytes: self.spec.arena_bytes,
            confine: self.spec.confine,
        };
        let deadline = Instant::now() + self.spec.deadlines.probe;
        let ack = process
            .channel
            .send(&hello, &[arena_file.as_fd()])
            .and_then(|()| process.channel.recv::<WorkerMessage>(Some(deadline)));
        let (protocol, info, confinement) = match ack {
            Ok((
                WorkerMessage::HelloAck {
                    protocol,
                    info,
                    confinement,
                },
                _,
            )) => (protocol, info, confinement),
            Ok(_) => {
                return Err(StartError::Hello(
                    WireError::Protocol("expected hello ack"),
                    process.stop(),
                ));
            }
            Err(error) => return Err(StartError::Hello(error, process.stop())),
        };
        if protocol != PROTOCOL_VERSION {
            return Err(StartError::Hello(
                WireError::Version(protocol),
                process.stop(),
            ));
        }
        if let Some(known) = &self.info
            && known.id != info.id
        {
            process.stop();
            return Err(StartError::Identity(info.id, known.id.clone()));
        }
        self.info = Some(info);
        self.stats.confinement = confinement;
        self.generation += 1;
        self.restart_at = None;
        self.process = Some(process);
        Ok(())
    }

    fn ensure_running(&mut self) -> Result<(), ProviderError> {
        if self.stats.disabled {
            return Err(ProviderError::WorkerGone);
        }
        if self.process.is_some() {
            return Ok(());
        }
        if self.restart_at.is_some_and(|at| Instant::now() < at) {
            return Err(ProviderError::WorkerGone);
        }
        self.spawn().map_err(|error| {
            self.stats.stderr_tail = error.to_string();
            self.record_failure();
            ProviderError::WorkerGone
        })
    }

    fn record_failure(&mut self) {
        self.stats.failures += 1;
        match self.spec.backoff.get(self.stats.failures as usize - 1) {
            Some(delay) => self.restart_at = Some(Instant::now() + *delay),
            None => self.stats.disabled = true,
        }
    }

    /// Kills the worker after a failed call and maps the failure.
    fn fail(&mut self, error: &WireError) -> ProviderError {
        if let Some(process) = self.process.take() {
            self.stats.stderr_tail = process.stop();
        }
        self.record_failure();
        if matches!(error, WireError::Timeout) {
            self.stats.deadline_kills += 1;
            ProviderError::LimitExceeded(Limit::Deadline)
        } else {
            ProviderError::WorkerGone
        }
    }

    /// Sends one request and runs its exchange to the terminal reply,
    /// serving sink calls on the way.
    fn exchange(
        &mut self,
        request: &HostMessage,
        fd: Option<BorrowedFd<'_>>,
        deadline: Duration,
        mut sink: Option<&mut dyn FrameSink>,
    ) -> Result<WorkerMessage, ProviderError> {
        self.ensure_running()?;
        let deadline = Instant::now() + deadline;
        let mut output = Output::default();
        let result = loop {
            let process = self.process.as_ref().expect("running");
            let send = match (output.sent, fd) {
                (true, _) => Ok(()),
                (false, Some(fd)) => process.channel.send(request, &[fd]),
                (false, None) => process.channel.send(request, &[]),
            };
            output.sent = true;
            let step = send.and_then(|()| process.channel.recv::<WorkerMessage>(Some(deadline)));
            let message = match step {
                Ok((message, fds)) if fds.is_empty() => message,
                Ok(_) => break Err(WireError::Protocol("worker sent a descriptor")),
                Err(error) => break Err(error),
            };
            let reply = match message {
                WorkerMessage::Log { level, message } => {
                    if self.logs.len() == LOG_LINES {
                        self.logs.pop_front();
                    }
                    self.logs.push_back((level, message));
                    continue;
                }
                WorkerMessage::Reserve(shape) => {
                    output.reserve(sink.as_deref_mut(), &shape, process.arena.len())
                }
                WorkerMessage::WriteRows { first_row, bytes } => {
                    output.write_rows(sink.as_deref_mut(), first_row, bytes, &process.arena)
                }
                WorkerMessage::Commit => output.commit(sink.as_deref_mut()),
                terminal => break Ok(terminal),
            };
            match reply {
                Some(reply) => {
                    if let Err(error) = process.channel.send(&HostMessage::SinkReply(reply), &[]) {
                        break Err(error);
                    }
                }
                None => break Err(WireError::Protocol("sink call outside decode")),
            }
        };
        result.map_err(|error| self.fail(&error))
    }

    /// A protocol violation by a live worker: kill it like a crash.
    fn violation(&mut self, what: &'static str) -> ProviderError {
        self.fail(&WireError::Protocol(what))
    }
}

/// Host-side state of one decode's output.
#[derive(Default)]
struct Output {
    sent: bool,
    row_bytes: Option<u64>,
    rejected: Option<ProviderError>,
}

impl Output {
    fn settle(&mut self, result: Result<(), ProviderError>) -> Result<(), ProviderError> {
        if let Err(error) = &result {
            self.rejected = Some(error.clone());
        }
        result
    }

    fn reserve(
        &mut self,
        sink: Option<&mut (dyn FrameSink + '_)>,
        shape: &FrameShape,
        arena: usize,
    ) -> Option<Result<(), ProviderError>> {
        let sink = sink?;
        if let Some(error) = &self.rejected {
            return Some(Err(error.clone()));
        }
        let fits = shape
            .frame_bytes()
            .is_some_and(|bytes| bytes <= arena as u64);
        let result = if fits {
            sink.reserve(*shape)
        } else {
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        };
        if result.is_ok() {
            self.row_bytes = shape.row_bytes();
        }
        Some(self.settle(result))
    }

    fn write_rows(
        &mut self,
        sink: Option<&mut (dyn FrameSink + '_)>,
        first_row: u32,
        bytes: u64,
        arena: &[u8],
    ) -> Option<Result<(), ProviderError>> {
        let sink = sink?;
        if let Some(error) = &self.rejected {
            return Some(Err(error.clone()));
        }
        let Some(row_bytes) = self.row_bytes else {
            return Some(self.settle(sink.write_rows(first_row, &[])));
        };
        let range = row_bytes
            .checked_mul(u64::from(first_row))
            .and_then(|start| {
                Some(
                    usize::try_from(start).ok()?
                        ..usize::try_from(start.checked_add(bytes)?).ok()?,
                )
            });
        let result = match range.and_then(|range| arena.get(range)) {
            Some(pixels) => sink.write_rows(first_row, pixels),
            None => Err(ProviderError::OutputRejected(format!(
                "{bytes} bytes at row {first_row} lie outside the shared arena"
            ))),
        };
        Some(self.settle(result))
    }

    fn commit(
        &mut self,
        sink: Option<&mut (dyn FrameSink + '_)>,
    ) -> Option<Result<(), ProviderError>> {
        let sink = sink?;
        if let Some(error) = &self.rejected {
            return Some(Err(error.clone()));
        }
        Some(self.settle(sink.commit()))
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if let Some(process) = self.process.take() {
            process.retire();
        }
    }
}

/// A provider served by a supervised worker process.
pub struct WorkerProvider {
    shared: Arc<Mutex<Supervisor>>,
    info: ProviderInfo,
}

impl std::fmt::Debug for WorkerProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkerProvider")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl WorkerProvider {
    /// Starts the worker and reads its identity from the hello.
    ///
    /// # Errors
    ///
    /// [`StartError`] when the first worker does not come up.
    pub fn start(spec: WorkerSpec) -> Result<Self, StartError> {
        let mut supervisor = Supervisor {
            spec,
            process: None,
            info: None,
            generation: 0,
            restart_at: None,
            next_session: 0,
            stats: WorkerStats::default(),
            logs: VecDeque::new(),
        };
        supervisor.spawn()?;
        let info = supervisor.info.clone().expect("spawn records the identity");
        Ok(Self {
            shared: Arc::new(Mutex::new(supervisor)),
            info,
        })
    }

    /// Counters since start.
    #[must_use]
    pub fn stats(&self) -> WorkerStats {
        lock(&self.shared).stats.clone()
    }

    /// The running worker's process ID.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        lock(&self.shared)
            .process
            .as_ref()
            .map(|process| process.child.id())
    }

    /// Takes the log lines kept so far.
    #[must_use]
    pub fn take_logs(&self) -> Vec<(Level, String)> {
        lock(&self.shared).logs.drain(..).collect()
    }
}

/// Copies a source without a descriptor into a sealed memfd.
fn spool(source: &dyn ByteSource, limit: u64) -> Result<OwnedFd, ProviderError> {
    let io = |error: std::io::Error| ProviderError::DependencyMissing(format!("spool: {error}"));
    let fd = rustix::fs::memfd_create(
        "lt-worker-source",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .map_err(|error| io(error.into()))?;
    let file = File::from(fd);
    let mut buf = vec![0; MAX_READ_BYTES as usize];
    let mut offset = 0;
    loop {
        let read = source.read_at(offset, &mut buf)?;
        if read == 0 {
            break;
        }
        if offset + read as u64 > limit {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        std::os::unix::fs::FileExt::write_all_at(&file, &buf[..read], offset).map_err(io)?;
        offset += read as u64;
    }
    rustix::fs::fcntl_add_seals(
        &file,
        SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL,
    )
    .map_err(|error| io(error.into()))?;
    Ok(file.into())
}

impl FormatProvider for WorkerProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        let mut supervisor = lock(&self.shared);
        let request = HostMessage::Probe {
            head: head.to_vec(),
            name_hint: name_hint.map(Into::into),
        };
        let deadline = supervisor.spec.deadlines.probe;
        match supervisor.exchange(&request, None, deadline, None)? {
            WorkerMessage::Probed(result) => result,
            _ => Err(supervisor.violation("probe answered out of turn")),
        }
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let len = source.len();
        let fd = match source.descriptor() {
            Some(fd) => fd
                .try_clone_to_owned()
                .map_err(|error| ProviderError::DependencyMissing(error.to_string()))?,
            None => spool(&*source, lock(&self.shared).spec.spool_bytes)?,
        };
        let mut session = WorkerSession {
            shared: Arc::clone(&self.shared),
            fd,
            len,
            remote: None,
        };
        session.remote(&mut lock(&self.shared))?;
        Ok(Box::new(session))
    }
}

/// A session that survives worker restarts by reopening its descriptor.
struct WorkerSession {
    shared: Arc<Mutex<Supervisor>>,
    fd: OwnedFd,
    len: Option<u64>,
    remote: Option<(u64, u32)>,
}

impl WorkerSession {
    fn remote(&mut self, supervisor: &mut Supervisor) -> Result<u32, ProviderError> {
        supervisor.ensure_running()?;
        if let Some((generation, id)) = self.remote
            && generation == supervisor.generation
        {
            return Ok(id);
        }
        let id = supervisor.next_session;
        supervisor.next_session = id.wrapping_add(1);
        let request = HostMessage::Open {
            session: id,
            len: self.len,
        };
        let deadline = supervisor.spec.deadlines.open;
        match supervisor.exchange(&request, Some(self.fd.as_fd()), deadline, None)? {
            WorkerMessage::Opened(result) => result?,
            _ => return Err(supervisor.violation("open answered out of turn")),
        }
        self.remote = Some((supervisor.generation, id));
        Ok(id)
    }
}

impl Session for WorkerSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        let shared = Arc::clone(&self.shared);
        let mut supervisor = lock(&shared);
        let session = self.remote(&mut supervisor)?;
        let deadline = supervisor.spec.deadlines.open;
        match supervisor.exchange(&HostMessage::Describe { session }, None, deadline, None)? {
            WorkerMessage::Described(result) => result,
            _ => Err(supervisor.violation("describe answered out of turn")),
        }
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let shared = Arc::clone(&self.shared);
        let mut supervisor = lock(&shared);
        let session = self.remote(&mut supervisor)?;
        let deadline = supervisor.spec.deadlines.decode;
        let message = HostMessage::Decode {
            session,
            request: *request,
        };
        match supervisor.exchange(&message, None, deadline, Some(sink))? {
            WorkerMessage::Decoded(result) => result,
            _ => Err(supervisor.violation("decode answered out of turn")),
        }
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let shared = Arc::clone(&self.shared);
        let mut supervisor = lock(&shared);
        let session = self.remote(&mut supervisor)?;
        let deadline = supervisor.spec.deadlines.list;
        match supervisor.exchange(
            &HostMessage::List {
                session,
                cursor,
                limit,
            },
            None,
            deadline,
            None,
        )? {
            WorkerMessage::Listed(result) => result,
            _ => Err(supervisor.violation("list answered out of turn")),
        }
    }
}

impl Drop for WorkerSession {
    fn drop(&mut self) {
        let supervisor = lock(&self.shared);
        let Some((generation, session)) = self.remote else {
            return;
        };
        if generation != supervisor.generation {
            return;
        }
        if let Some(process) = &supervisor.process {
            // Close has no reply. A send that fails means the worker is gone,
            // which the next call detects and handles.
            let _ = process.channel.send(&HostMessage::Close { session }, &[]);
        }
    }
}

#[cfg(test)]
mod tests;
