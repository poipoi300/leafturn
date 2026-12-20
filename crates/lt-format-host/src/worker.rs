//! The `native-worker` executor (PLAN §6.3): a supervised child process
//! speaking the `lt:format` wire protocol.
//!
//! The host creates a sealed shared-memory arena and passes it at hello;
//! sources travel as read-only descriptors, never paths. Every call has a
//! deadline: a worker that misses it is killed. A dead worker restarts after
//! the backoff schedule, then is disabled for the session, and sessions on
//! it reopen transparently on the next call, so the host loses no state.
//! macOS uses a POSIX shared arena and Seatbelt for bundled workers. Windows
//! uses a private pipe and section objects with process isolation. Installed
//! third-party workers still require the Linux sealed launch.

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
#[cfg(unix)]
use std::fs::File;
use std::io::Read;
#[cfg(not(target_os = "linux"))]
use std::io::Write;
use std::ops::Range;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd as BorrowedAttachment, OwnedFd as OwnedAttachment};
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::{
    AsHandle, BorrowedHandle as BorrowedAttachment, OwnedHandle as OwnedAttachment,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use lt_format_api::scene::{
    MAX_SCENE_GRANTS, MAX_SCENE_SOURCE_BYTES, SceneBounds, is_normalized_buffer_path,
};
#[cfg(windows)]
use lt_format_api::transport::Arena;
use lt_format_api::transport::Channel;
use lt_format_api::wire::{
    Confinement, HostMessage, PROTOCOL_VERSION, WireError, WorkerMessage, member_checkpoint_probe,
};
#[cfg(target_os = "linux")]
use lt_format_api::wire::{WORKER_FD, WORKER_FD_ENV};
use lt_format_api::{
    ByteSource, DecodeRequest, Description, FormatProvider, FrameShape, FrameSink, Limit, ListPage,
    MAX_READ_BYTES, MemberCheckpoint, MemberProgress, OutlinePage, PageGeometry, PageView,
    ProbeResult, ProviderError, ProviderInfo, Session,
};
#[cfg(unix)]
use memmap2::Mmap as Arena;
#[cfg(target_os = "linux")]
use rustix::fs::{FallocateFlags, MemfdFlags, SealFlags};

use crate::deadline::CallDeadlines;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod sealed;
#[cfg(target_os = "macos")]
use macos::Child;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::Child;

/// Bytes of worker stderr kept for diagnostics (PLAN §6.3).
const STDERR_TAIL: usize = 4 << 10;

/// How to start and police one worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSpec {
    /// The worker executable.
    pub program: PathBuf,
    /// Arguments the executable starts with, such as a mode a pack serves.
    pub args: Vec<std::ffi::OsString>,
    /// Per-call deadlines.
    pub deadlines: CallDeadlines,
    /// Bytes in the shared output arena; the largest frame it can return.
    pub arena_bytes: u64,
    /// Maximum bytes in each row publication. When set, discard the shared
    /// pages before acknowledging those rows, so the caller can reserve a
    /// bounded part of the arena for each active decode.
    #[cfg(target_os = "linux")]
    pub transient_output_bytes: Option<u64>,
    /// Address-space cap on Unix or process commit limit on Windows.
    pub memory_bytes: Option<u64>,
    /// Whether launch requires OS confinement. Windows currently requires an
    /// explicit opt-in to process isolation for bundled workers.
    pub confine: bool,
    /// Delay before each restart; one more failure disables the worker.
    pub backoff: Vec<Duration>,
    /// The largest source copied into memory for a source without a
    /// descriptor.
    pub spool_bytes: u64,
    /// Whether the worker reads sources of any size in place, so the host
    /// need not stage one in memory first: a media pack reading video
    /// through its descriptor does; an image codec that buffers its input
    /// does not.
    pub large_sources: bool,
    /// Negotiate request-scoped member cancellation for a bundled archive worker.
    pub archive_checkpoints: bool,
    /// Environment variables set for the worker, on top of what it inherits:
    /// how a host selects a provider's backend or names its library.
    pub env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

/// The output arena a worker gets unless its spec says otherwise.
pub(crate) const ARENA_BYTES: u64 = 256 << 20;

impl WorkerSpec {
    /// PLAN §6.3 defaults: restarts after 100 ms, 400 ms and 1.6 s, a 256 MiB
    /// arena, and confinement on. Linux and Windows start with a 1 GiB
    /// memory limit. macOS leaves the address-space limit unset because its
    /// system mappings may already exceed that size at process startup.
    #[must_use]
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            args: Vec::new(),
            deadlines: CallDeadlines::default(),
            arena_bytes: ARENA_BYTES,
            #[cfg(target_os = "linux")]
            transient_output_bytes: None,
            memory_bytes: (!cfg!(target_os = "macos")).then_some(1 << 30),
            confine: true,
            backoff: vec![
                Duration::from_millis(100),
                Duration::from_millis(400),
                Duration::from_millis(1600),
            ],
            spool_bytes: 512 << 20,
            large_sources: false,
            archive_checkpoints: false,
            env: Vec::new(),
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
    /// Confinement was required and is not in force.
    #[error("worker is not confined: {0:?}")]
    Unconfined(Confinement),
    /// Only bundled process isolation is available on this platform.
    #[cfg(windows)]
    #[error("OS confinement is unavailable for this worker")]
    ConfinementUnavailable,
}

/// Whether a worker that had to confine itself did. Its own report must
/// show every mechanism, because `/proc` also shows filters a child merely
/// inherited from an already-confined host; `/proc` must agree, because the
/// report is the worker's word.
#[cfg(target_os = "linux")]
pub(crate) const fn confinement_holds(report: &Confinement, kernel: bool) -> bool {
    report.no_new_privs && report.seccomp && report.landlock_abi >= 1 && kernel
}

/// Whether the kernel shows `child` with no-new-privs and a seccomp filter.
/// The worker's own report covers Landlock, which `/proc` does not show.
#[cfg(target_os = "linux")]
pub(crate) fn kernel_confined(child: &Child) -> bool {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{}/status", child.id())) else {
        return false;
    };
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
    };
    field("NoNewPrivs:") == Some("1") && field("Seccomp:") == Some("2")
}

/// Supervisor timestamps for a request to kill a worker after a call timed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeadlineKill {
    /// When the timed exchange began, after any worker startup.
    pub started_at: Instant,
    /// The absolute deadline for the call that timed out.
    pub deadline: Instant,
    /// When the supervisor received the timeout from the transport.
    pub observed_at: Instant,
    /// When `Child::kill` returned, an upper bound on when the kill was requested.
    pub kill_returned_at: Instant,
}

/// Observations a host reads for diagnostics and measurement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerStats {
    /// Processes started.
    pub spawns: u32,
    /// Workers that died or were killed.
    pub failures: u32,
    /// Of those, kills for a missed deadline.
    pub deadline_kills: u32,
    /// Controlled reads ended with a cancellation acknowledged by the worker.
    pub member_cancellations: u32,
    /// The last exchange timeout that led to a kill request, retained across restarts.
    pub last_deadline_kill: Option<DeadlineKill>,
    /// Whether the worker is disabled for the session.
    pub disabled: bool,
    /// The last worker's host-applied or self-reported confinement.
    pub confinement: Confinement,
    /// Why the last worker failed: the last [`STDERR_TAIL`] bytes of its
    /// stderr, or the host-side reason the supervisor gave up.
    pub stderr_tail: String,
}

/// A started worker child with its stderr tail: the part of a worker that
/// does not depend on which protocol it speaks.
pub(crate) struct ChildProcess {
    #[cfg(target_os = "linux")]
    pub(crate) child: Child,
    #[cfg(not(target_os = "linux"))]
    child: Child,
    stderr: Arc<Mutex<VecDeque<u8>>>,
    reader: Option<mpsc::Receiver<()>>,
}

struct Process {
    process: ChildProcess,
    channel: Channel,
    arena: Arena,
    #[cfg(target_os = "linux")]
    arena_backing: Option<File>,
    member_checkpoints: bool,
}

/// How long a worker may take to exit after its connection closes.
const EXIT_GRACE: Duration = Duration::from_millis(500);

#[cfg(target_os = "linux")]
#[derive(Clone)]
enum WorkerLaunch {
    Bundled,
    #[cfg(all(
        target_os = "linux",
        feature = "wasm",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    Wasm(Arc<crate::wasm::worker::Launch>),
    #[cfg(all(
        target_os = "linux",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    Sealed(Arc<sealed::SealedLaunch>),
}

#[cfg(target_os = "linux")]
impl WorkerLaunch {
    #[cfg(target_os = "linux")]
    fn report(&self) -> Option<Confinement> {
        match self {
            Self::Bundled => None,
            #[cfg(all(
                target_os = "linux",
                feature = "wasm",
                target_pointer_width = "64",
                target_endian = "little",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            Self::Wasm(_) => None,
            #[cfg(all(
                target_os = "linux",
                target_pointer_width = "64",
                target_endian = "little",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            Self::Sealed(launch) => Some(launch.report()),
        }
    }

    /// Runs with stdio, IPC and resource limits installed in the child.
    #[cfg(target_os = "linux")]
    unsafe fn exec(&self) -> std::io::Result<()> {
        match self {
            Self::Bundled => Ok(()),
            #[cfg(all(
                target_os = "linux",
                feature = "wasm",
                target_pointer_width = "64",
                target_endian = "little",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            // SAFETY: the caller runs in the prepared single-threaded child.
            Self::Wasm(launch) => unsafe { launch.exec() },
            #[cfg(all(
                target_os = "linux",
                target_pointer_width = "64",
                target_endian = "little",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            // SAFETY: the caller runs in the prepared single-threaded child.
            Self::Sealed(launch) => unsafe { launch.exec() },
        }
    }
}

impl ChildProcess {
    /// Starts `program` with `connection` on [`WORKER_FD`], no core dumps, a
    /// parent-death signal and, when given, an address-space cap and a CPU
    /// affinity mask. The worker inherits no other descriptor, even one the
    /// host left open without close-on-exec.
    #[cfg(target_os = "linux")]
    pub(crate) fn spawn(
        program: &std::path::Path,
        args: &[std::ffi::OsString],
        connection: &UnixStream,
        memory: Option<u64>,
        cpus: &[usize],
    ) -> std::io::Result<Self> {
        Self::spawn_with(program, args, connection, memory, cpus, &[])
    }

    /// As [`Self::spawn`], with extra environment variables.
    #[cfg(target_os = "linux")]
    pub(crate) fn spawn_with(
        program: &std::path::Path,
        args: &[std::ffi::OsString],
        connection: &UnixStream,
        memory: Option<u64>,
        cpus: &[usize],
        env: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> std::io::Result<Self> {
        Self::spawn_command(
            program,
            args,
            connection,
            memory,
            cpus,
            env,
            WorkerLaunch::Bundled,
        )
    }

    #[cfg(target_os = "linux")]
    fn spawn_command(
        program: &std::path::Path,
        args: &[std::ffi::OsString],
        connection: &UnixStream,
        memory: Option<u64>,
        cpus: &[usize],
        env: &[(std::ffi::OsString, std::ffi::OsString)],
        launch: WorkerLaunch,
    ) -> std::io::Result<Self> {
        // If a standard descriptor was closed in the host, Command's stdio
        // setup may overwrite it before our pre_exec hook runs.
        let sealed = launch.report().is_some();
        let reserved = (connection.as_raw_fd() < WORKER_FD)
            .then(|| rustix::io::fcntl_dupfd_cloexec(connection, WORKER_FD + 1))
            .transpose()?;
        let child_fd = reserved
            .as_ref()
            .map_or_else(|| connection.as_raw_fd(), AsRawFd::as_raw_fd);
        let mut command = Command::new(program);
        if sealed {
            command.env_clear();
        } else {
            command
                .args(args)
                .envs(env.iter().map(|(name, value)| (name, value)))
                .env(WORKER_FD_ENV, WORKER_FD.to_string());
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // Built before the fork: the closure below may only call
        // async-signal-safe functions.
        // SAFETY: an all-zero cpu_set_t is the empty set.
        let mut affinity: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        for cpu in cpus {
            // SAFETY: CPU_SET writes one bit of the set; out-of-range CPUs
            // are ignored by the libc macro's bounds check.
            unsafe { libc::CPU_SET(*cpu, &mut affinity) };
        }
        let pinned = !cpus.is_empty();
        // SAFETY: the closure runs between fork and exec and calls only
        // async-signal-safe functions (dup2, fcntl, close_range, prctl,
        // setrlimit, sched_setaffinity) and the sealed launch's prebuilt
        // syscall setup.
        unsafe {
            command.pre_exec(move || {
                if child_fd == WORKER_FD {
                    if libc::fcntl(WORKER_FD, libc::F_SETFD, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                } else if libc::dup2(child_fd, WORKER_FD) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                close_on_exec_from(WORKER_FD + 1)?;
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                // Core dumps delay crash detection and may hold decoded content.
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
                if pinned
                    && libc::sched_setaffinity(
                        0,
                        std::mem::size_of_val(&affinity),
                        &raw const affinity,
                    ) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                launch.exec()
            });
        }
        let mut child = spawn_child(command)?;
        let pipe = child.stderr.take();
        Ok(Self::with_stderr(child, pipe))
    }

    fn with_stderr(child: Child, pipe: Option<impl Read + Send + 'static>) -> Self {
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let reader = pipe.map(|pipe| {
            let tail = Arc::clone(&stderr);
            let (done, finished) = mpsc::sync_channel(1);
            std::thread::spawn(move || {
                drain(pipe, &tail);
                // `stop` may have stopped waiting; nobody needs to hear this.
                let _ = done.send(());
            });
            finished
        });
        Self {
            child,
            stderr,
            reader,
        }
    }

    /// Lets the worker exit on its own, killing it if it outlives
    /// [`EXIT_GRACE`], and returns its stderr tail.
    pub(crate) fn retire(#[cfg_attr(target_os = "linux", allow(unused_mut))] mut self) -> String {
        // A pidfd becomes readable when the process exits; `stop` reaps it
        // or kills it if the grace period ran out.
        #[cfg(target_os = "linux")]
        {
            let pid = rustix::process::Pid::from_child(&self.child);
            if let Ok(pidfd) =
                rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())
            {
                let mut ready = [rustix::event::PollFd::new(
                    &pidfd,
                    rustix::event::PollFlags::IN,
                )];
                let grace = rustix::time::Timespec::try_from(EXIT_GRACE)
                    .expect("half a second fits a timespec");
                let _ = rustix::event::poll(&mut ready, Some(&grace));
            }
        }
        #[cfg(not(target_os = "linux"))]
        self.child.wait_grace(EXIT_GRACE);
        self.stop()
    }

    /// Kills the worker now and returns its stderr tail.
    pub(crate) fn stop(self) -> String {
        self.stop_with_kill_time().0
    }

    fn stop_with_kill_time(mut self) -> (String, Instant) {
        // The child may already be gone; kill and wait both report that,
        // and either way the process is reaped below.
        let _ = self.child.kill();
        let kill_returned_at = Instant::now();
        let _ = self.child.wait();
        // The pipe reaches end of file once every holder exits. A grandchild
        // of an unconfined worker could keep it open, so the reader gets a
        // grace period and is otherwise left to finish on its own.
        if let Some(reader) = self.reader.take() {
            let _ = reader.recv_timeout(STDERR_GRACE);
        }
        let tail = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let tail = String::from_utf8_lossy(&tail.iter().copied().collect::<Vec<_>>()).into_owned();
        (tail, kill_returned_at)
    }
}

impl Process {
    #[cfg(target_os = "linux")]
    fn discard_output(&self) -> Result<(), WireError> {
        if let Some(backing) = &self.arena_backing {
            rustix::fs::fallocate(
                backing,
                FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE,
                0,
                self.arena.len() as u64,
            )
            .map_err(std::io::Error::from)?;
        }
        Ok(())
    }

    fn negotiate_member_checkpoints(&self, deadline: Instant) -> Result<bool, WireError> {
        self.channel
            .send_until(&member_checkpoint_probe(), &[], Some(deadline))?;
        match self.channel.recv::<WorkerMessage>(Some(deadline))? {
            (WorkerMessage::MemberCheckpoints, attachments) if attachments.is_empty() => Ok(true),
            (WorkerMessage::Probed(Ok(ProbeResult::NOT_MINE)), attachments)
                if attachments.is_empty() =>
            {
                Ok(false)
            }
            _ => Err(WireError::Protocol(
                "invalid member checkpoint capability reply",
            )),
        }
    }

    fn arena_capacity(&self) -> usize {
        #[cfg(unix)]
        {
            self.arena.len()
        }
        #[cfg(windows)]
        {
            self.arena.capacity()
        }
    }

    fn published_pixels(&self, range: Range<usize>) -> Option<Cow<'_, [u8]>> {
        #[cfg(unix)]
        {
            self.arena.get(range).map(Cow::Borrowed)
        }
        #[cfg(windows)]
        {
            self.arena.snapshot(range).map(Cow::Owned)
        }
    }

    /// Closes the connection and lets the worker exit on its own, killing it
    /// if it outlives the grace period.
    fn retire(self) {
        drop(self.channel);
        self.process.retire();
    }

    /// Kills the worker now and returns its stderr tail.
    fn stop(self) -> String {
        self.process.stop()
    }
}

struct Supervisor {
    owner: Weak<Mutex<Supervisor>>,
    cancel_recovery: Option<mpsc::Sender<()>>,
    spec: WorkerSpec,
    #[cfg(target_os = "linux")]
    launch: WorkerLaunch,
    process: Option<Process>,
    id: String,
    generation: u64,
    /// Full metadata that a bundled worker launched in the background must
    /// report in every hello; other launches are checked by id.
    expected_info: Option<ProviderInfo>,
    next_session: u32,
    stats: WorkerStats,
}

fn lock(shared: &Mutex<Supervisor>) -> MutexGuard<'_, Supervisor> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(target_os = "linux")]
fn arena(bytes: u64) -> std::io::Result<(File, Arena)> {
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
    let map = unsafe { Arena::map(&file)? };
    Ok((file, map))
}

/// Marks every descriptor from `first` up close-on-exec, so a child keeps
/// only the descriptors below `first` across exec, whatever the host left
/// open: C libraries in the reader may leave a display connection, a GPU
/// node or an audio socket without close-on-exec. Marking rather than
/// closing keeps `Command`'s failure pipe open until the exec succeeds.
///
/// Async-signal-safe, for a `pre_exec` hook. `CLOSE_RANGE_CLOEXEC` needs
/// Linux 5.11, so every Linux worker launch does, unconfined media backends
/// included; confined workers need 5.13 for Landlock anyway. On an older
/// kernel the spawn fails rather than leak.
#[cfg(target_os = "linux")]
pub(crate) fn close_on_exec_from(first: i32) -> std::io::Result<()> {
    // SAFETY: close_range takes integers and touches no memory.
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first.cast_unsigned(),
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A spawn request for the spawner thread.
#[cfg(target_os = "linux")]
type SpawnRequest = (Command, mpsc::SyncSender<std::io::Result<Child>>);

/// Spawns `command` from one thread that lives as long as the process.
///
/// `PR_SET_PDEATHSIG` fires when the *thread* that forked the child exits,
/// so a worker started from a short-lived loader or pool thread would die
/// with that thread. The spawner thread never exits: its sender is a static.
#[cfg(target_os = "linux")]
fn spawn_child(command: Command) -> std::io::Result<Child> {
    static SPAWNER: Spawner = Spawner::new();
    SPAWNER.spawn(
        command,
        std::thread::Builder::new().name("lt-worker-spawner".into()),
    )
}

/// The request queue of a thread that forks workers.
#[cfg(target_os = "linux")]
struct Spawner(Mutex<Option<mpsc::Sender<SpawnRequest>>>);

#[cfg(target_os = "linux")]
impl Spawner {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// Spawns `command` on this spawner's thread, starting the thread from
    /// `thread` on first use.
    ///
    /// A thread that fails to start is an error like a failed fork, and the
    /// next spawn tries again.
    fn spawn(&self, command: Command, thread: std::thread::Builder) -> std::io::Result<Child> {
        let spawner = {
            // Held until the thread is stored: a second thread would replace
            // the first, which then exits and kills every worker it forked.
            let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(sender) = &*slot {
                sender.clone()
            } else {
                let (sender, requests) = mpsc::channel::<SpawnRequest>();
                thread.spawn(move || {
                    for (mut command, reply) in requests {
                        // The requester blocks on this reply, so it is listening.
                        let _ = reply.send(command.spawn());
                    }
                })?;
                slot.insert(sender).clone()
            }
        };
        let (reply, spawned) = mpsc::sync_channel(1);
        spawner
            .send((command, reply))
            .map_err(|_| std::io::Error::other("worker spawner thread is gone"))?;
        spawned
            .recv()
            .map_err(|_| std::io::Error::other("worker spawner thread is gone"))?
    }
}

/// How long `stop` waits for the stderr reader to see end of file.
const STDERR_GRACE: Duration = Duration::from_millis(100);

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

/// The text of a panic payload, or a placeholder when it carries none.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-text panic payload")
}

fn replace_worker(
    owner: Weak<Mutex<Supervisor>>,
    cancel: mpsc::Receiver<()>,
    spec: WorkerSpec,
    #[cfg(target_os = "linux")] launch: WorkerLaunch,
    id: String,
    expected_info: Option<ProviderInfo>,
    mut delay: Duration,
) {
    loop {
        if cancel.recv_timeout(delay) != Err(mpsc::RecvTimeoutError::Timeout) {
            return;
        }
        let mut spawns = 0;
        let result = Supervisor::start_process(
            &spec,
            #[cfg(target_os = "linux")]
            &launch,
            Some(&id),
            &mut spawns,
        )
        .and_then(|(process, info, confinement)| match &expected_info {
            Some(known) if *known != info => Err(StartError::Hello(
                WireError::Protocol("unexpected bundled provider metadata"),
                process.stop(),
            )),
            _ => Ok((process, info, confinement)),
        });
        let Some(shared) = owner.upgrade() else {
            if let Ok((process, _, _)) = result {
                process.retire();
            }
            return;
        };
        let mut supervisor = lock(&shared);
        supervisor.stats.spawns += spawns;
        match result {
            Ok((process, _, confinement)) => {
                supervisor.stats.confinement = confinement;
                supervisor.generation += 1;
                supervisor.process = Some(process);
                supervisor.cancel_recovery = None;
                return;
            }
            Err(error) => supervisor.stats.stderr_tail = error.to_string(),
        }
        let Some(next) = supervisor.record_failure() else {
            supervisor.cancel_recovery = None;
            return;
        };
        delay = next;
    }
}

impl Supervisor {
    fn hosts_component(&self) -> bool {
        #[cfg(all(
            target_os = "linux",
            feature = "wasm",
            target_pointer_width = "64",
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            matches!(self.launch, WorkerLaunch::Wasm(_))
        }
        #[cfg(not(all(
            target_os = "linux",
            feature = "wasm",
            target_pointer_width = "64",
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        {
            false
        }
    }

    fn start_process(
        spec: &WorkerSpec,
        #[cfg(target_os = "linux")] launch: &WorkerLaunch,
        expected_id: Option<&str>,
        spawns: &mut u32,
    ) -> Result<(Process, ProviderInfo, Confinement), StartError> {
        #[cfg(target_os = "linux")]
        let (child, channel, backing, arena) = {
            let (backing, arena) = arena(spec.arena_bytes)?;
            let (ours, theirs) = UnixStream::pair()?;
            let child = ChildProcess::spawn_command(
                &spec.program,
                &spec.args,
                &theirs,
                spec.memory_bytes,
                &[],
                &spec.env,
                launch.clone(),
            )?;
            (child, Channel::new(ours), backing, arena)
        };
        #[cfg(target_os = "macos")]
        let (child, channel, backing, arena) = macos::start(spec)?;
        #[cfg(windows)]
        let (child, channel, backing, arena) = windows::start(spec)?;
        let mut process = Process {
            process: child,
            channel,
            arena,
            #[cfg(target_os = "linux")]
            arena_backing: None,
            member_checkpoints: false,
        };
        *spawns += 1;
        #[cfg(target_os = "linux")]
        let host_confinement = launch.report();
        #[cfg(target_os = "linux")]
        let confine = host_confinement.is_none() && spec.confine;
        #[cfg(not(target_os = "linux"))]
        let confine = false;
        #[cfg(unix)]
        let attachment = backing.as_fd();
        #[cfg(windows)]
        let attachment = backing.as_handle();
        let hello = HostMessage::Hello {
            protocol: PROTOCOL_VERSION,
            arena_bytes: spec.arena_bytes,
            confine,
        };
        let attachments: Vec<_> = [
            Some(attachment),
            #[cfg(all(
                target_os = "linux",
                feature = "wasm",
                target_pointer_width = "64",
                target_endian = "little",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            match launch {
                WorkerLaunch::Wasm(launch) => Some(launch.payload.as_fd()),
                _ => None,
            },
        ]
        .into_iter()
        .flatten()
        .collect();
        let deadline = Instant::now() + spec.deadlines.start;
        let ack = process
            .channel
            .send_until(&hello, &attachments, Some(deadline))
            .and_then(|()| process.channel.recv::<WorkerMessage>(Some(deadline)));
        let (protocol, info, confinement) = match ack {
            Ok((
                WorkerMessage::HelloAck {
                    protocol,
                    info,
                    confinement,
                },
                attachments,
            )) if attachments.is_empty() => (protocol, info, confinement),
            Ok(_) => {
                return Err(StartError::Hello(
                    WireError::Protocol("expected hello ack"),
                    process.stop(),
                ));
            }
            Err(error) => {
                // A worker that hung up is exiting, and says why on stderr
                // as it does; one that is still silent is ended now.
                let stderr = if matches!(error, WireError::Closed) {
                    process.process.retire()
                } else {
                    process.stop()
                };
                return Err(StartError::Hello(error, stderr));
            }
        };
        if protocol != PROTOCOL_VERSION {
            return Err(StartError::Hello(
                WireError::Version(protocol),
                process.stop(),
            ));
        }
        if let Some(expected) = expected_id
            && expected != info.id
        {
            process.stop();
            return Err(StartError::Identity(info.id, expected.into()));
        }
        #[cfg(target_os = "linux")]
        let confinement = host_confinement.unwrap_or(confinement);
        // The unreaped child retains its PID for this check. For sealed launches,
        // Landlock is attested by the successful pre-exec setup syscall.
        #[cfg(target_os = "linux")]
        if (spec.confine || host_confinement.is_some())
            && !confinement_holds(&confinement, kernel_confined(&process.process.child))
        {
            process.stop();
            return Err(StartError::Unconfined(confinement));
        }
        #[cfg(all(
            target_os = "linux",
            feature = "wasm",
            target_pointer_width = "64",
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if let WorkerLaunch::Wasm(launch) = launch
            && let Err(error) = launch.verify(process.process.child.id())
        {
            process.stop();
            return Err(error.into());
        }
        if spec.archive_checkpoints {
            match process.negotiate_member_checkpoints(deadline) {
                Ok(supported) => process.member_checkpoints = supported,
                Err(error) => return Err(StartError::Hello(error, process.stop())),
            }
        }
        #[cfg(target_os = "linux")]
        let process = Process {
            arena_backing: spec.transient_output_bytes.map(|_| backing),
            ..process
        };
        Ok((process, info, confinement))
    }

    fn restart_pending(&self) -> Result<bool, ProviderError> {
        if self.stats.disabled {
            return Err(ProviderError::WorkerGone);
        }
        Ok(self.process.is_none())
    }

    fn ensure_running(&self) -> Result<(), ProviderError> {
        self.process
            .as_ref()
            .map(|_| ())
            .ok_or(ProviderError::WorkerGone)
    }

    fn record_failure(&mut self) -> Option<Duration> {
        self.stats.failures += 1;
        let delay = self
            .spec
            .backoff
            .get(self.stats.failures as usize - 1)
            .copied();
        self.stats.disabled = delay.is_none();
        delay
    }

    fn start_recovery(&mut self, delay: Duration) {
        let owner = self.owner.clone();
        let spec = self.spec.clone();
        #[cfg(target_os = "linux")]
        let launch = self.launch.clone();
        let id = self.id.clone();
        let expected_info = self.expected_info.clone();
        self.spawn_recovery(move |cancel| {
            replace_worker(
                owner,
                cancel,
                spec,
                #[cfg(target_os = "linux")]
                launch,
                id,
                expected_info,
                delay,
            );
        });
    }

    /// Runs `recover` on the recovery thread with the receiver that cancels it.
    ///
    /// A recovery that panics before it installs a worker disables the
    /// worker, so callers polling [`Self::restart_pending`] get an error
    /// instead of waiting forever.
    fn spawn_recovery(&mut self, recover: impl FnOnce(mpsc::Receiver<()>) + Send + 'static) {
        let (sender, cancel) = mpsc::channel();
        self.cancel_recovery = Some(sender);
        let owner = self.owner.clone();
        let generation = self.generation;
        let thread = std::thread::Builder::new().name("lt-worker-recovery".into());
        let spawned = thread.spawn(move || {
            // The handler only writes plain fields, and `lock` takes the
            // supervisor back from a panic that poisoned it.
            let Err(panic) = catch_unwind(AssertUnwindSafe(|| recover(cancel))) else {
                return;
            };
            let Some(shared) = owner.upgrade() else {
                return;
            };
            let mut supervisor = lock(&shared);
            // A recovery that installed its worker finished its job, and a
            // later failure may already have started the next recovery.
            if supervisor.generation == generation {
                supervisor.disable(format!(
                    "worker recovery panicked: {}",
                    panic_message(&*panic)
                ));
            }
        });
        if let Err(error) = spawned {
            self.disable(error.to_string());
        }
    }

    /// Disables the worker for the session, recording why.
    fn disable(&mut self, reason: String) {
        self.cancel_recovery = None;
        self.stats.stderr_tail = reason;
        self.stats.disabled = true;
    }

    /// Kills the worker after a failed call and maps the failure.
    fn fail(
        &mut self,
        error: &WireError,
        exchange_times: Option<(Instant, Instant)>,
    ) -> ProviderError {
        let observed_at = Instant::now();
        let process = self.process.take().expect("failed exchange has a worker");
        let (stderr_tail, kill_returned_at) = process.process.stop_with_kill_time();
        self.stats.stderr_tail = stderr_tail;
        if let Some(delay) = self.record_failure() {
            self.start_recovery(delay);
        }
        if matches!(error, WireError::Timeout) {
            let (started_at, deadline) = exchange_times.expect("a timed-out exchange has times");
            self.stats.deadline_kills += 1;
            self.stats.last_deadline_kill = Some(DeadlineKill {
                started_at,
                deadline,
                observed_at,
                kill_returned_at,
            });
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
        fd: Option<BorrowedAttachment<'_>>,
        deadline: Duration,
        sink: Option<&mut dyn FrameSink>,
    ) -> Result<WorkerMessage, ProviderError> {
        self.exchange_inner(request, fd, deadline, sink, None, None)
            .map(|(message, _)| message)
    }

    fn exchange_inner(
        &mut self,
        request: &HostMessage,
        fd: Option<BorrowedAttachment<'_>>,
        deadline: Duration,
        mut sink: Option<&mut dyn FrameSink>,
        grants: Option<&BTreeMap<String, OwnedAttachment>>,
        mut checkpoint: Option<&mut MemberCheckpoint<'_>>,
    ) -> Result<(WorkerMessage, Option<SceneBounds>), ProviderError> {
        self.ensure_running()?;
        let started_at = Instant::now();
        let mut deadline = started_at + deadline;
        let mut output = Output::default();
        let process = self.process.as_ref().expect("running");
        let fds: &[BorrowedAttachment<'_>] = match &fd {
            Some(fd) => std::slice::from_ref(fd),
            None => &[],
        };
        let sent = process.channel.send_until(request, fds, Some(deadline));
        let mut grant_requests = 0_usize;
        let mut seen_bounds = None;
        let mut checkpoint_rejection = None;
        let result = sent.and_then(|()| {
            loop {
                let message = match process.channel.recv::<WorkerMessage>(Some(deadline)) {
                    Ok((message, fds)) if fds.is_empty() => message,
                    Ok(_) => break Err(WireError::Protocol("worker sent a descriptor")),
                    Err(error) => break Err(error),
                };
                if let Some(expected) = &checkpoint_rejection {
                    match &message {
                        WorkerMessage::MemberRead(Err(error)) if error == expected => {
                            if *error == ProviderError::Cancelled {
                                self.stats.member_cancellations += 1;
                            }
                            break Ok(message);
                        }
                        _ => break Err(WireError::Protocol("member ignored checkpoint rejection")),
                    }
                }
                if let WorkerMessage::GrantRequest { uri } = &message {
                    let Some(grants) = grants else {
                        break Err(WireError::Protocol("grant request outside open"));
                    };
                    grant_requests += 1;
                    if grant_requests > MAX_SCENE_GRANTS {
                        break Err(WireError::Protocol("too many grant requests during open"));
                    }
                    let granted = is_normalized_buffer_path(uri)
                        .then(|| grants.get(uri))
                        .flatten();
                    let sent = if let Some(granted) = granted {
                        process.channel.send_until(
                            &HostMessage::Grant { ok: true },
                            &[borrow_attachment(granted)],
                            Some(deadline),
                        )
                    } else {
                        process.channel.send_until(
                            &HostMessage::Grant { ok: false },
                            &[],
                            Some(deadline),
                        )
                    };
                    if let Err(error) = sent {
                        break Err(error);
                    }
                    continue;
                }
                if let WorkerMessage::SceneMeta(bounds) = message {
                    if grants.is_none() || seen_bounds.is_some() {
                        break Err(WireError::Protocol("unexpected scene metadata"));
                    }
                    seen_bounds = Some(bounds);
                    continue;
                }
                if let WorkerMessage::MemberCheckpoint(progress) = message {
                    let Some(checkpoint) = checkpoint.as_deref_mut() else {
                        break Err(WireError::Protocol(
                            "checkpoint outside controlled member read",
                        ));
                    };
                    if progress.total != 0 && progress.packed > progress.total {
                        break Err(WireError::Protocol("invalid packed progress"));
                    }
                    let decision = checkpoint(progress);
                    if let Err(error) = &decision {
                        checkpoint_rejection = Some(error.clone());
                        deadline = deadline.min(Instant::now() + Duration::from_millis(50));
                    }
                    let reply = HostMessage::SinkReply(decision);
                    if let Err(error) = process.channel.send_until(&reply, &[], Some(deadline)) {
                        break Err(error);
                    }
                    continue;
                }
                let reply = match message {
                    WorkerMessage::Reserve(shape) => {
                        output.reserve(sink.as_deref_mut(), &shape, process.arena_capacity())
                    }
                    WorkerMessage::WriteRows { first_row, bytes } => {
                        #[cfg(target_os = "linux")]
                        if self
                            .spec
                            .transient_output_bytes
                            .is_some_and(|limit| bytes > limit)
                        {
                            break Err(WireError::Protocol("row publication exceeds its limit"));
                        }
                        let reply =
                            output.write_rows(sink.as_deref_mut(), first_row, bytes, |range| {
                                process.published_pixels(range)
                            });
                        #[cfg(target_os = "linux")]
                        if let Err(error) = process.discard_output() {
                            break Err(error);
                        }
                        reply
                    }
                    WorkerMessage::Commit => output.commit(sink.as_deref_mut()),
                    terminal => break Ok(terminal),
                };
                match reply {
                    Some(reply) => {
                        if let Err(error) = process.channel.send_until(
                            &HostMessage::SinkReply(reply),
                            &[],
                            Some(deadline),
                        ) {
                            break Err(error);
                        }
                    }
                    None => break Err(WireError::Protocol("sink call outside decode")),
                }
            }
        });
        #[cfg(target_os = "linux")]
        let result = result.and_then(|message| {
            if sink.is_some() {
                process.discard_output()?;
            }
            Ok(message)
        });
        result
            .map(|message| (message, seen_bounds))
            .map_err(|error| self.fail(&error, Some((started_at, deadline))))
    }

    /// A protocol violation by a live worker: kill it like a crash.
    fn violation(&mut self, what: &'static str) -> ProviderError {
        self.fail(&WireError::Protocol(what), None)
    }
}

/// Host-side state of one decode's output.
#[derive(Default)]
struct Output {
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

    fn write_rows<'a>(
        &mut self,
        sink: Option<&mut (dyn FrameSink + '_)>,
        first_row: u32,
        bytes: u64,
        pixels: impl FnOnce(Range<usize>) -> Option<Cow<'a, [u8]>>,
    ) -> Option<Result<(), ProviderError>> {
        let sink = sink?;
        if let Some(error) = &self.rejected {
            return Some(Err(error.clone()));
        }
        let Some(row_bytes) = self.row_bytes else {
            let outside = ProviderError::OutputRejected("write outside a reservation".into());
            return Some(self.settle(Err(outside)));
        };
        let range = row_bytes
            .checked_mul(u64::from(first_row))
            .and_then(|start| {
                Some(
                    usize::try_from(start).ok()?
                        ..usize::try_from(start.checked_add(bytes)?).ok()?,
                )
            });
        let result = match range.and_then(pixels) {
            Some(pixels) => sink.write_rows(first_row, &pixels),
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

/// A provider served by a supervised worker process. A clone shares the
/// process, so several registries can use one worker.
#[derive(Clone)]
pub struct WorkerProvider {
    shared: Arc<Mutex<Supervisor>>,
    info: ProviderInfo,
    large_sources: bool,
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
    /// Launches a bundled provider with known metadata on the recovery
    /// thread, so the caller does not wait for its hello. Calls fail with
    /// `WorkerGone` until [`Self::restart_pending`] clears. Every hello must
    /// report `info`, and failed launches use the restart backoff.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn start_bundled_in_background(spec: WorkerSpec, info: ProviderInfo) -> Self {
        let large_sources = spec.large_sources;
        let shared = Arc::new_cyclic(|owner| {
            Mutex::new(Supervisor {
                owner: owner.clone(),
                cancel_recovery: None,
                spec,
                launch: WorkerLaunch::Bundled,
                process: None,
                id: info.id.clone(),
                expected_info: Some(info.clone()),
                generation: 0,
                next_session: 0,
                stats: WorkerStats::default(),
            })
        });
        lock(&shared).start_recovery(Duration::ZERO);
        Self {
            shared,
            info,
            large_sources,
        }
    }

    /// Starts the worker and reads its identity from the hello.
    ///
    /// # Errors
    ///
    /// [`StartError`] when the first worker does not come up.
    pub fn start(spec: WorkerSpec) -> Result<Self, StartError> {
        #[cfg(windows)]
        if spec.confine {
            return Err(StartError::ConfinementUnavailable);
        }
        Self::start_supervisor(
            spec,
            #[cfg(target_os = "linux")]
            WorkerLaunch::Bundled,
        )
    }

    #[cfg(all(
        target_os = "linux",
        feature = "wasm",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub(crate) fn start_wasm(
        spec: WorkerSpec,
        launch: crate::wasm::worker::Launch,
    ) -> Result<Self, StartError> {
        Self::start_supervisor(spec, WorkerLaunch::Wasm(Arc::new(launch)))
    }

    /// Starts an installed plugin with a sealed executable and a mandatory memory cap.
    #[cfg(all(
        target_os = "linux",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub(crate) fn start_sealed(
        payload: OwnedAttachment,
        memory_bytes: u64,
        deadlines: CallDeadlines,
    ) -> Result<Self, StartError> {
        let sealed = Arc::new(sealed::SealedLaunch::prepare(payload)?);
        let spec = WorkerSpec {
            memory_bytes: Some(memory_bytes),
            deadlines,
            // Command needs an executable path. The pre-exec hook enters the sealed
            // payload or returns an error, and this directory cannot be executed.
            ..WorkerSpec::new(PathBuf::from("/"))
        };
        Self::start_supervisor(spec, WorkerLaunch::Sealed(sealed))
    }

    fn start_supervisor(
        spec: WorkerSpec,
        #[cfg(target_os = "linux")] launch: WorkerLaunch,
    ) -> Result<Self, StartError> {
        let mut spawns = 0;
        let (process, info, confinement) = Supervisor::start_process(
            &spec,
            #[cfg(target_os = "linux")]
            &launch,
            None,
            &mut spawns,
        )?;
        let large_sources = spec.large_sources;
        let shared = Arc::new_cyclic(|owner| {
            Mutex::new(Supervisor {
                owner: owner.clone(),
                cancel_recovery: None,
                spec,
                #[cfg(target_os = "linux")]
                launch,
                process: Some(process),
                id: info.id.clone(),
                expected_info: None,
                generation: 1,
                next_session: 0,
                stats: WorkerStats {
                    spawns,
                    confinement,
                    ..WorkerStats::default()
                },
            })
        });
        Ok(Self {
            shared,
            info,
            large_sources,
        })
    }

    /// Counters and the last deadline kill since start.
    #[must_use]
    pub fn stats(&self) -> WorkerStats {
        lock(&self.shared).stats.clone()
    }

    /// Whether a replacement is still in backoff or waiting for its hello.
    ///
    /// # Errors
    ///
    /// Returns `WorkerGone` when the supervisor has exhausted its attempts.
    pub fn restart_pending(&self) -> Result<bool, ProviderError> {
        lock(&self.shared).restart_pending()
    }

    /// Opens a logical session with its own set of canonical relative buffer grants.
    ///
    /// Grants stay with this session and are reused if the worker restarts.
    ///
    /// # Errors
    ///
    /// Source preparation, grant validation or worker open failures.
    pub fn open_with_grants(
        &self,
        source: Box<dyn ByteSource>,
        grants: BTreeMap<String, OwnedAttachment>,
    ) -> Result<WorkerSession, ProviderError> {
        let mut spool_bytes = {
            let supervisor = lock(&self.shared);
            supervisor.ensure_running()?;
            supervisor.spec.spool_bytes
        };
        #[cfg(target_os = "linux")]
        crate::scene::validate_grants(&grants)?;
        #[cfg(not(target_os = "linux"))]
        if !grants.is_empty() {
            return Err(ProviderError::Unsupported);
        }
        let len = source.len();
        let scene = self.info.media == [lt_format_api::MediaClass::Model3d];
        if scene {
            spool_bytes = spool_bytes.min(MAX_SCENE_SOURCE_BYTES as u64);
            if len.is_some_and(|len| len > MAX_SCENE_SOURCE_BYTES as u64) {
                return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
            }
        }
        #[cfg(unix)]
        let fd = match source.descriptor() {
            Some(fd) => {
                // Seccomp allows write on held descriptors, so a writable one
                // would hand the worker the user's file.
                let mode = rustix::fs::fcntl_getfl(fd)
                    .map_err(|error| ProviderError::DependencyMissing(error.to_string()))?;
                if mode & rustix::fs::OFlags::ACCMODE != rustix::fs::OFlags::RDONLY {
                    return Err(ProviderError::DependencyMissing(
                        "source descriptor is writable".into(),
                    ));
                }
                fd.try_clone_to_owned()
                    .map_err(|error| ProviderError::DependencyMissing(error.to_string()))?
            }
            None => spool(&*source, spool_bytes)?,
        };
        #[cfg(windows)]
        let fd = if let Some(handle) = source.handle() {
            windows::read_only(handle)
                .map_err(|error| ProviderError::DependencyMissing(error.to_string()))?
        } else {
            spool(&*source, spool_bytes)?
        };
        let mut session = WorkerSession {
            shared: Arc::clone(&self.shared),
            fd,
            len,
            remote: None,
            listed_members: false,
            grants,
            scene_bounds: None,
        };
        session.remote(&mut lock(&self.shared))?;
        Ok(session)
    }

    /// The running worker's process ID.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        lock(&self.shared)
            .process
            .as_ref()
            .map(|process| process.process.child.id())
    }
}

fn borrow_attachment(attachment: &OwnedAttachment) -> BorrowedAttachment<'_> {
    #[cfg(unix)]
    {
        attachment.as_fd()
    }
    #[cfg(windows)]
    {
        attachment.as_handle()
    }
}

/// Copies a source without a descriptor into an anonymous read-only spool.
pub(crate) fn spool(source: &dyn ByteSource, limit: u64) -> Result<OwnedAttachment, ProviderError> {
    let io = |error: std::io::Error| ProviderError::DependencyMissing(format!("spool: {error}"));
    #[cfg(target_os = "linux")]
    let file = File::from(
        rustix::fs::memfd_create(
            "lt-worker-source",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .map_err(|error| io(error.into()))?,
    );
    #[cfg(target_os = "macos")]
    let (directory, path, mut file) = {
        let directory = tempfile::tempdir().map_err(io)?;
        let path = directory.path().join("source");
        let file = File::create_new(&path).map_err(io)?;
        (directory, path, file)
    };
    #[cfg(windows)]
    let mut file = tempfile::tempfile().map_err(io)?;
    let mut buf = vec![0; MAX_READ_BYTES as usize];
    let mut offset = 0_u64;
    loop {
        let read = source.read_at(offset, &mut buf)?;
        if read == 0 {
            break;
        }
        let next = offset
            .checked_add(read as u64)
            .filter(|&next| next <= limit)
            .ok_or(ProviderError::LimitExceeded(Limit::ReadBytes))?;
        #[cfg(target_os = "linux")]
        std::os::unix::fs::FileExt::write_all_at(&file, &buf[..read], offset).map_err(io)?;
        #[cfg(not(target_os = "linux"))]
        file.write_all(&buf[..read]).map_err(io)?;
        offset = next;
    }
    #[cfg(target_os = "linux")]
    {
        rustix::fs::fcntl_add_seals(
            &file,
            SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL,
        )
        .map_err(|error| io(error.into()))?;
        Ok(file.into())
    }
    #[cfg(target_os = "macos")]
    {
        let reader = File::open(path).map_err(io)?;
        drop(file);
        directory.close().map_err(io)?;
        Ok(reader.into())
    }
    #[cfg(windows)]
    windows::read_only(file.as_handle()).map_err(io)
}

impl FormatProvider for WorkerProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn supports_large_source(&self, _head: &[u8]) -> bool {
        self.large_sources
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
        self.open_with_grants(source, BTreeMap::new())
            .map(|session| Box::new(session) as Box<dyn Session>)
    }
}

/// An open worker session. Its descriptor allows reopening after a restart
/// unless a component session has issued session-local member tokens.
pub struct WorkerSession {
    shared: Arc<Mutex<Supervisor>>,
    fd: OwnedAttachment,
    len: Option<u64>,
    remote: Option<(u64, u32)>,
    listed_members: bool,
    grants: BTreeMap<String, OwnedAttachment>,
    scene_bounds: Option<SceneBounds>,
}

impl WorkerSession {
    /// Whether this session's worker is being replaced; see
    /// [`WorkerProvider::restart_pending`].
    ///
    /// # Errors
    ///
    /// Returns `WorkerGone` when the supervisor has exhausted its attempts.
    pub fn restart_pending(&self) -> Result<bool, ProviderError> {
        lock(&self.shared).restart_pending()
    }

    /// Backed bytes in the shared arena for a frame published in bounded
    /// chunks. A publication starting partway through a page can touch an
    /// extra page. The total never exceeds the frame rounded up to a page.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn transient_output_workspace(&self, frame_bytes: u64) -> Option<u64> {
        let limit = lock(&self.shared).spec.transient_output_bytes?;
        let page = rustix::param::page_size() as u64;
        frame_bytes
            .min(limit.saturating_add(page - 1))
            .checked_next_multiple_of(page)
    }

    /// Bounds reported on the most recent successful open of this session.
    #[must_use]
    pub const fn scene_bounds(&self) -> Option<SceneBounds> {
        self.scene_bounds
    }

    fn remote(&mut self, supervisor: &mut Supervisor) -> Result<u32, ProviderError> {
        supervisor.ensure_running()?;
        if let Some((generation, id)) = self.remote {
            if generation == supervisor.generation {
                return Ok(id);
            }
            if self.listed_members && supervisor.hosts_component() {
                return Err(ProviderError::SessionExpired);
            }
        }
        let id = supervisor.next_session;
        supervisor.next_session = id.wrapping_add(1);
        let request = HostMessage::Open {
            session: id,
            len: self.len,
        };
        let deadline = supervisor.spec.deadlines.open;
        let (reply, bounds) = supervisor.exchange_inner(
            &request,
            Some(borrow_attachment(&self.fd)),
            deadline,
            None,
            Some(&self.grants),
            None,
        )?;
        match reply {
            WorkerMessage::Opened(result) => result?,
            _ => return Err(supervisor.violation("open answered out of turn")),
        }
        self.scene_bounds = bounds
            .map(SceneBounds::checked)
            .transpose()
            .inspect_err(|_| {
                supervisor.violation("invalid scene metadata");
            })?;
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
            WorkerMessage::Described(result) => result?.checked(),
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

    fn page_geometry(&mut self, index: u32) -> Result<PageGeometry, ProviderError> {
        let shared = Arc::clone(&self.shared);
        let mut supervisor = lock(&shared);
        let session = self.remote(&mut supervisor)?;
        let deadline = supervisor.spec.deadlines.open;
        match supervisor.exchange(
            &HostMessage::PageGeometry { session, index },
            None,
            deadline,
            None,
        )? {
            WorkerMessage::Geometry(result) => result?.checked(),
            _ => Err(supervisor.violation("page geometry answered out of turn")),
        }
    }

    fn decode_view(
        &mut self,
        view: &PageView,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let shared = Arc::clone(&self.shared);
        let mut supervisor = lock(&shared);
        let session = self.remote(&mut supervisor)?;
        let deadline = supervisor.spec.deadlines.decode;
        let message = HostMessage::DecodeView {
            session,
            view: *view,
        };
        match supervisor.exchange(&message, None, deadline, Some(sink))? {
            WorkerMessage::Decoded(result) => result,
            _ => Err(supervisor.violation("decode view answered out of turn")),
        }
    }

    fn outline(&mut self, cursor: u64, limit: u32) -> Result<OutlinePage, ProviderError> {
        let shared = Arc::clone(&self.shared);
        let mut supervisor = lock(&shared);
        let session = self.remote(&mut supervisor)?;
        let deadline = supervisor.spec.deadlines.list;
        match supervisor.exchange(
            &HostMessage::Outline {
                session,
                cursor,
                limit,
            },
            None,
            deadline,
            None,
        )? {
            // The page count is the book's to know: it checks targets again.
            WorkerMessage::Outlined(result) => result?.checked(cursor, limit, u32::MAX),
            _ => Err(supervisor.violation("outline answered out of turn")),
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
            WorkerMessage::Listed(result) => {
                let page = result?.checked(cursor, limit)?;
                self.listed_members |= !page.entries.is_empty();
                Ok(page)
            }
            _ => Err(supervisor.violation("list answered out of turn")),
        }
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        self.member(token, max_bytes, None)
    }

    fn read_member_with(
        &mut self,
        token: u64,
        max_bytes: u32,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        self.member(token, max_bytes, Some(checkpoint))
    }
}

impl WorkerSession {
    fn member(
        &mut self,
        token: u64,
        max_bytes: u32,
        mut checkpoint: Option<&mut MemberCheckpoint<'_>>,
    ) -> Result<Vec<u8>, ProviderError> {
        let shared = Arc::clone(&self.shared);
        let mut supervisor = lock(&shared);
        let component = supervisor.hosts_component();
        if let Some(checkpoint) = checkpoint.as_deref_mut() {
            checkpoint(MemberProgress::default())?;
        }
        let max_bytes = if u64::from(max_bytes) <= supervisor.spec.arena_bytes {
            max_bytes
        } else if component {
            u32::try_from(supervisor.spec.arena_bytes)
                .expect("arena is smaller than the u32 ceiling")
        } else {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        };
        let session = self.remote(&mut supervisor)?;
        let deadline = if component {
            supervisor.spec.deadlines.open
        } else {
            supervisor.spec.deadlines.decode
        };
        let controlled = checkpoint.is_some()
            && supervisor
                .process
                .as_ref()
                .expect("running")
                .member_checkpoints;
        if let Some(checkpoint) = checkpoint.as_deref_mut() {
            checkpoint(MemberProgress::default())?;
        }
        let reply = if controlled {
            let request = HostMessage::ReadMemberWith {
                session,
                token,
                max_bytes,
            };
            supervisor
                .exchange_inner(
                    &request,
                    None,
                    deadline,
                    None,
                    None,
                    checkpoint.as_deref_mut(),
                )?
                .0
        } else {
            let request = HostMessage::ReadMember {
                session,
                token,
                max_bytes,
            };
            supervisor.exchange(&request, None, deadline, None)?
        };
        match reply {
            WorkerMessage::MemberRead(result) => {
                let count = result?;
                if count > max_bytes {
                    return Err(supervisor.violation("member exceeded requested size"));
                }
                if let Some(checkpoint) = checkpoint {
                    checkpoint(MemberProgress::default())?;
                }
                supervisor
                    .process
                    .as_ref()
                    .expect("worker just replied")
                    .published_pixels(0..count as usize)
                    .map(Cow::into_owned)
                    .ok_or_else(|| supervisor.violation("member exceeds shared arena"))
            }
            _ => Err(supervisor.violation("member read answered out of turn")),
        }
    }
}

impl Drop for WorkerSession {
    fn drop(&mut self) {
        let mut supervisor = lock(&self.shared);
        let Some((generation, session)) = self.remote else {
            return;
        };
        if generation != supervisor.generation {
            return;
        }
        if let Some(process) = &supervisor.process {
            // Close has no reply. A failed write may leave a partial frame,
            // so the connection cannot be used for another request.
            let started = Instant::now();
            let deadline = started + supervisor.spec.deadlines.open;
            if let Err(error) =
                process
                    .channel
                    .send_until(&HostMessage::Close { session }, &[], Some(deadline))
            {
                supervisor.fail(&error, Some((started, deadline)));
            }
        }
    }
}

#[cfg(test)]
mod tests;
