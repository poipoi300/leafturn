//! The confined Linux Wasm worker: a helper process under Landlock and
//! seccomp whose memory a private, transient cgroup v2 scope caps where the
//! systemd user manager grants one, and an address-space limit otherwise.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use lt_format_api::wire::Confinement;

use crate::CallDeadlines;
use crate::plugins::{MAX_PAYLOAD_BYTES, WorkerBound, WorkerProbeError};
use crate::source::MemorySource;
use crate::worker::{ARENA_BYTES, StartError, WorkerProvider, WorkerSpec, spool};

use super::{GuestLimits, WasmConfig, WasmProvider, WasmRuntime};

/// Guest linear memory and the entire Wasmtime process have separate caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryLimits {
    /// Linear memory per Wasmtime instance.
    pub guest: NonZeroUsize,
    /// The whole worker process's cap, compiler included: its cgroup's
    /// `memory.max` in a scope, or its address-space limit.
    pub worker: NonZeroU64,
}

pub(crate) struct Launch {
    pub(crate) payload: OwnedFd,
    pub(crate) bound: WorkerBound,
    pub(crate) memory: MemoryLimits,
}

impl Launch {
    /// Whether the started worker `pid` is held as this launch asked.
    pub(crate) fn verify(&self, pid: u32) -> io::Result<()> {
        verify_bound(self.bound, self.memory.worker, pid)
    }

    /// Prepares the worker's process between fork and exec. A worker held
    /// by an address-space limit shares the reader's cgroup, so when that
    /// runs short of memory the kernel ends the worker first.
    ///
    /// # Safety
    ///
    /// Call only in the forked child before exec: it makes only
    /// async-signal-safe syscalls.
    pub(crate) unsafe fn exec(&self) -> io::Result<()> {
        match self.bound {
            WorkerBound::Scope => Ok(()),
            // SAFETY: the caller runs in the forked child.
            WorkerBound::AddressSpace => unsafe { prefer_oom_kill() },
        }
    }
}

/// Makes this process the kernel's first choice when memory runs out.
/// Raising one's own score needs no privilege.
///
/// # Safety
///
/// Async-signal-safe: it opens, writes and closes one file.
unsafe fn prefer_oom_kill() -> io::Result<()> {
    const SCORE: &[u8] = b"1000";
    // SAFETY: the path is a NUL-terminated literal.
    let fd = unsafe {
        libc::open(
            c"/proc/self/oom_score_adj".as_ptr(),
            libc::O_WRONLY | libc::O_CLOEXEC,
        )
    };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `SCORE` is readable for its length and `fd` is open.
    let written = unsafe { libc::write(fd, SCORE.as_ptr().cast(), SCORE.len()) };
    let error = io::Error::last_os_error();
    // SAFETY: `fd` is open and closed once.
    unsafe { libc::close(fd) };
    if usize::try_from(written).ok() == Some(SCORE.len()) {
        Ok(())
    } else {
        Err(error)
    }
}

/// The only `systemd-run` the launcher and the probe use, never one found
/// on `PATH`.
const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";

/// What a worker process needs besides its guest memory, its arena and its
/// component: the helper, Wasmtime and the compiler's working set. A
/// release helper serving the SDK starter (50 KB) peaked at 18 MiB, and the
/// EPUB guest (277 KB) at 61 MiB, its guest's memory included.
const WORKER_BASE_BYTES: u64 = 256 << 20;

/// What a worker's address space holds besides its guest memory, its
/// arena and its component: the helper's code and libraries, its thread
/// stacks and allocator arenas, the guard regions around linear memory,
/// Wasmtime and the compiler. With the default 256 MiB grant, a release
/// helper serving the SDK starter peaked at 661 MiB of address space and
/// one serving the EPUB guest at 669 MiB, 512 of them its guest's
/// reservation and the arena, on x86-64; debug builds took 20 MiB more.
const ADDRESS_SPACE_BASE_BYTES: u64 = 512 << 20;

impl MemoryLimits {
    /// The caps for a plugin granted `guest` bytes of linear memory whose
    /// component is `payload` bytes long, held by `bound`. The worker's cap
    /// also holds the output arena the worker writes, the component as read
    /// and the compiler's work on it, and [`WORKER_BASE_BYTES`] in a scope
    /// or [`ADDRESS_SPACE_BASE_BYTES`] of address space.
    #[must_use]
    pub fn for_plugin(bound: WorkerBound, guest: NonZeroUsize, payload: u64) -> Self {
        let guest_bytes = u64::try_from(guest.get()).unwrap_or(u64::MAX);
        let base = match bound {
            WorkerBound::Scope => WORKER_BASE_BYTES,
            WorkerBound::AddressSpace => ADDRESS_SPACE_BASE_BYTES,
        };
        let worker = guest_bytes
            .saturating_add(ARENA_BYTES)
            .saturating_add(payload.saturating_mul(COMPILE_FACTOR))
            .saturating_add(base);
        Self {
            guest,
            worker: NonZeroU64::new(worker).unwrap_or(NonZeroU64::MAX),
        }
    }
}

/// How many times its own size compiling a component may take, the bytes
/// read included.
const COMPILE_FACTOR: u64 = 4;

/// Whether process `pid` is held to `worker` bytes as `bound` says.
pub(crate) fn verify_bound(bound: WorkerBound, worker: NonZeroU64, pid: u32) -> io::Result<()> {
    match bound {
        WorkerBound::Scope => verify_scope(worker, pid),
        WorkerBound::AddressSpace => {
            check_address_space(worker, &fs::read_to_string(format!("/proc/{pid}/limits"))?)
        }
    }
}

/// Whether a `/proc/<pid>/limits` listing caps the address space at
/// `worker` bytes, with a hard limit no higher, so the process cannot
/// raise it.
fn check_address_space(worker: NonZeroU64, limits: &str) -> io::Result<()> {
    let expected = worker.to_string();
    let capped = limits
        .lines()
        .find_map(|line| line.strip_prefix("Max address space"))
        .is_some_and(|values| {
            values.split_whitespace().collect::<Vec<_>>() == [&*expected, &*expected, "bytes"]
        });
    if capped {
        Ok(())
    } else {
        Err(io::Error::other(
            "worker address-space limit does not match the launch",
        ))
    }
}

/// Whether process `pid` runs in a cgroup v2 scope capped at `worker` bytes
/// with swap off.
fn verify_scope(worker: NonZeroU64, pid: u32) -> io::Result<()> {
    let membership = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
    let directory = Path::new("/sys/fs/cgroup").join(scope_path(&membership)?);
    check_scope(
        worker,
        &fs::read_to_string(directory.join("memory.max"))?,
        &fs::read_to_string(directory.join("memory.swap.max"))?,
        page_size()?,
    )
}

/// Whether a cgroup's `memory.max` and `memory.swap.max` are the launch's
/// `worker` cap with swap off. The kernel keeps `memory.max` in whole pages
/// of `page` bytes and rounds the requested cap down.
fn check_scope(worker: NonZeroU64, max: &str, swap: &str, page: NonZeroU64) -> io::Result<()> {
    let granted = worker.get() - worker.get() % page;
    if max.trim().parse().ok() != Some(granted) || swap.trim() != "0" {
        return Err(io::Error::other(
            "worker cgroup memory limits do not match the launch",
        ));
    }
    Ok(())
}

/// The running kernel's page size.
fn page_size() -> io::Result<NonZeroU64> {
    // SAFETY: `sysconf` takes no pointers, has no preconditions and is
    // thread-safe.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(size)
        .ok()
        .and_then(NonZeroU64::new)
        .ok_or_else(|| io::Error::other("the kernel page size is unavailable"))
}

/// The cgroup v2 path in a `/proc/<pid>/cgroup` listing, relative to the
/// hierarchy's root. The root itself and paths that could leave it are refused.
fn scope_path(membership: &str) -> io::Result<&Path> {
    membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .map(Path::new)
        .filter(|path| {
            path.components().next().is_some()
                && path
                    .components()
                    .all(|component| matches!(component, std::path::Component::Normal(_)))
        })
        .ok_or_else(|| io::Error::other("worker must be in a cgroup v2 child scope"))
}

/// The helper's arguments after its path: [`ADDRESS_SPACE_FLAG`] when
/// `bound` is an address-space limit, the two memory caps, then the five
/// call deadlines in nanoseconds. [`parse_args`] reads them back.
fn helper_args(
    bound: WorkerBound,
    memory: MemoryLimits,
    deadlines: CallDeadlines,
) -> io::Result<Vec<String>> {
    let mut args = bound_args(bound);
    args.extend([memory.guest.to_string(), memory.worker.to_string()]);
    for duration in [
        deadlines.start,
        deadlines.probe,
        deadlines.open,
        deadlines.decode,
        deadlines.list,
    ] {
        let nanos = u64::try_from(duration.as_nanos())
            .map_err(|_| io::Error::other("worker call deadline exceeds its transport range"))?;
        args.push(nanos.to_string());
    }
    Ok(args)
}

/// What the helper was asked to do, and what holds its memory.
#[derive(Debug, PartialEq)]
enum Mode {
    /// Check its cap and confine itself, then exit: [`probe`].
    Probe(WorkerBound, NonZeroU64),
    /// Serve the component it is handed.
    Serve(WorkerBound, MemoryLimits, CallDeadlines),
}

/// The flag before the worker cap that asks the helper to [`probe`].
const PROBE_FLAG: &str = "--probe";

/// The first flag of a helper held by an address-space limit rather than a
/// scope.
const ADDRESS_SPACE_FLAG: &str = "--address-space";

/// The arguments that tell the helper what holds it.
fn bound_args(bound: WorkerBound) -> Vec<String> {
    match bound {
        WorkerBound::Scope => Vec::new(),
        WorkerBound::AddressSpace => vec![ADDRESS_SPACE_FLAG.into()],
    }
}

fn parse_args(args: &[String]) -> Result<Mode, Box<dyn std::error::Error>> {
    let (bound, args) = match args {
        [flag, rest @ ..] if flag == ADDRESS_SPACE_FLAG => (WorkerBound::AddressSpace, rest),
        _ => (WorkerBound::Scope, args),
    };
    if let [flag, worker] = args
        && flag == PROBE_FLAG
    {
        return Ok(Mode::Probe(bound, worker.parse()?));
    }
    let [guest, worker, start, probe, open, decode, list] = args else {
        return Err(io::Error::other("expected guest and worker limits and five deadlines").into());
    };
    let memory = MemoryLimits {
        guest: guest.parse()?,
        worker: worker.parse()?,
    };
    let duration = |value: &str| value.parse().map(Duration::from_nanos);
    let deadlines = CallDeadlines {
        start: duration(start)?,
        probe: duration(probe)?,
        open: duration(open)?,
        decode: duration(decode)?,
        list: duration(list)?,
    };
    Ok(Mode::Serve(bound, memory, deadlines))
}

/// Reads the whole component from offset zero: descriptor transfers share
/// the file position across restarts.
fn read_payload(payload: &File) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let length = payload.metadata()?.len();
    if length > MAX_PAYLOAD_BYTES {
        return Err(io::Error::other("component exceeds the payload cap").into());
    }
    let mut bytes = vec![0; usize::try_from(length)?];
    payload.read_exact_at(&mut bytes, 0)?;
    Ok(bytes)
}

/// Starts the trusted Leafturn helper, held by `bound`: through the systemd
/// user manager in a capped scope, or directly as this process's child
/// under an address-space limit. It receives a sealed descriptor with raw
/// component bytes and installs Landlock and seccomp before reading them or
/// initializing Wasmtime.
///
/// # Errors
///
/// Fails if the payload cannot be staged, the user manager cannot create a
/// capped cgroup v2 scope, or the helper cannot confine or load the component.
pub fn start(
    helper: &Path,
    bound: WorkerBound,
    component: MemorySource,
    memory: MemoryLimits,
    deadlines: CallDeadlines,
) -> Result<WorkerProvider, StartError> {
    let helper = helper.canonicalize()?;
    let payload = spool(&component, MAX_PAYLOAD_BYTES)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let mut spec = match bound {
        WorkerBound::Scope => {
            let mut spec = WorkerSpec::new(PathBuf::from(SYSTEMD_RUN));
            spec.memory_bytes = None;
            spec.args = scope_args(memory.worker)
                .into_iter()
                .map(Into::into)
                .collect();
            spec.args.push(helper.into_os_string());
            spec
        }
        WorkerBound::AddressSpace => {
            let mut spec = WorkerSpec::new(helper);
            spec.memory_bytes = Some(memory.worker.get());
            spec
        }
    };
    spec.deadlines = deadlines;
    spec.args.extend(
        helper_args(bound, memory, deadlines)?
            .into_iter()
            .map(Into::into),
    );
    WorkerProvider::start_wasm(
        spec,
        Launch {
            payload,
            bound,
            memory,
        },
    )
}

/// `systemd-run`'s arguments for a transient user scope capped at `worker`
/// bytes with swap off, up to the program it runs. The scope is collected
/// even when its worker was killed, so no failed unit is left behind.
fn scope_args(worker: NonZeroU64) -> [String; 7] {
    [
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        format!("--property=MemoryMax={worker}"),
        "--property=MemorySwapMax=0".into(),
        "--".into(),
    ]
}

/// The worker cap the probe's scope gets.
const PROBE_MEMORY: NonZeroU64 = NonZeroU64::new(64 << 20).unwrap();

/// The address space the probe gets without a scope: the least any plugin's
/// worker gets, so a helper that passes can at least start for every plugin.
fn probe_address_space() -> NonZeroU64 {
    // One MiB is the smallest memory grant.
    let least = NonZeroUsize::new(1 << 20).unwrap();
    MemoryLimits::for_plugin(WorkerBound::AddressSpace, least, 0).worker
}

/// Whether and how [`start`] can run `helper` here, within `timeout`:
/// preferably the user manager grants it a transient scope with a finite
/// memory cap and swap off, and the helper confines itself there with
/// no-new-privileges, Landlock and seccomp; otherwise it confines itself
/// the same way as this process's child under an address-space limit. Both
/// are asked at once. The answer depends on the system alone, never on a
/// plugin.
///
/// # Errors
///
/// Why the helper cannot run either way, in one line:
/// [`WorkerProbeError::NoAnswer`] when neither passed and either got no
/// answer.
pub fn probe(helper: &Path, timeout: Duration) -> Result<WorkerBound, WorkerProbeError> {
    let mut scope = Command::new(SYSTEMD_RUN);
    scope
        .args(scope_args(PROBE_MEMORY))
        .arg(helper)
        .args([PROBE_FLAG, &PROBE_MEMORY.to_string()]);
    probe_both(scope, helper, timeout)
}

/// Asks `scope`, a command that probes `helper` in a capped scope, and
/// `helper` itself under an address-space limit, both at once and both
/// within `timeout`.
fn probe_both(
    scope: Command,
    helper: &Path,
    timeout: Duration,
) -> Result<WorkerBound, WorkerProbeError> {
    let space = probe_address_space();
    let mut direct = Command::new(helper);
    direct
        .args(bound_args(WorkerBound::AddressSpace))
        .args([PROBE_FLAG, &space.to_string()]);
    let deadline = Instant::now() + timeout;
    let scope = Probe::spawn(scope, None);
    let direct = Probe::spawn(direct, Some(space));
    either_bound(
        || scope?.wait(deadline, timeout),
        || direct?.wait(deadline, timeout),
    )
}

/// The first way that holds the worker: a `scope` if its probe passes, or
/// else an address-space limit if the `direct` probe passes. When neither
/// does, the system answered only if both probes got an answer.
fn either_bound(
    scope: impl FnOnce() -> Result<(), WorkerProbeError>,
    direct: impl FnOnce() -> Result<(), WorkerProbeError>,
) -> Result<WorkerBound, WorkerProbeError> {
    let Err(scope) = scope() else {
        return Ok(WorkerBound::Scope);
    };
    let Err(direct) = direct() else {
        return Ok(WorkerBound::AddressSpace);
    };
    let reason = format!("no capped scope: {scope}; no address-space limit: {direct}");
    Err(if scope.is_definite() && direct.is_definite() {
        WorkerProbeError::Unavailable(reason)
    } else {
        WorkerProbeError::NoAnswer(reason)
    })
}

/// Why `program` did not start: missing or forbidden is an answer, any
/// other failure (too many processes or descriptors, no memory) is not.
fn not_started(program: &str, error: &io::Error) -> WorkerProbeError {
    let reason = format!("{program} did not start: {error}");
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => {
            WorkerProbeError::Unavailable(reason)
        }
        _ => WorkerProbeError::NoAnswer(reason),
    }
}

/// Runs `command` with stdio alone and waits up to `timeout` for it to
/// succeed, as [`Probe::wait`] judges.
#[cfg(test)]
fn probe_with(command: Command, timeout: Duration) -> Result<(), WorkerProbeError> {
    Probe::spawn(command, None)?.wait(Instant::now() + timeout, timeout)
}

/// One probe's running command. Dropping it ends the command, and with it
/// any scope it made.
struct Probe {
    program: String,
    child: std::process::Child,
}

impl Probe {
    /// Starts `command` with stdio alone, and when `address_space` is given
    /// with its address space limited to that many bytes and the kernel's
    /// out-of-memory preference a worker held that way gets.
    fn spawn(
        mut command: Command,
        address_space: Option<NonZeroU64>,
    ) -> Result<Self, WorkerProbeError> {
        let program = command.get_program().to_string_lossy().into_owned();
        // SAFETY: the hook runs between fork and exec and makes only
        // async-signal-safe syscalls.
        unsafe {
            command.pre_exec(move || {
                crate::worker::close_on_exec_from(libc::STDERR_FILENO + 1)?;
                // The probing thread waits for the probe, so a reader that
                // quits meanwhile takes it along.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(bytes) = address_space {
                    let limit = libc::rlimit {
                        rlim_cur: bytes.get(),
                        rlim_max: bytes.get(),
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &raw const limit) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    prefer_oom_kill()?;
                }
                Ok(())
            });
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| not_started(&program, &error))?;
        Ok(Self { program, child })
    }

    /// Waits until `deadline`, `timeout` after the probes started, for the
    /// command to succeed. A command that exits with a failure answered;
    /// one that runs out of time, is killed by a signal or exits
    /// [`SHORT_OF_RESOURCES`] did not.
    fn wait(mut self, deadline: Instant, timeout: Duration) -> Result<(), WorkerProbeError> {
        let program = &self.program;
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                waited => {
                    return Err(WorkerProbeError::NoAnswer(match waited {
                        Err(error) => format!("{program} could not be waited for: {error}"),
                        Ok(_) => format!("{program} did not finish within {timeout:?}"),
                    }));
                }
            }
        };
        if status.success() {
            return Ok(());
        }
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let reason = stderr
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .map_or_else(|| format!("{program} failed: {status}"), str::to_owned);
        // A signal, the OOM killer's included, ends it without an answer, as
        // does a helper that ran short of resources.
        Err(match status.code() {
            Some(code) if code != i32::from(SHORT_OF_RESOURCES) => {
                WorkerProbeError::Unavailable(reason)
            }
            _ => WorkerProbeError::NoAnswer(reason),
        })
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        // A command that already exited is only reaped; one still running
        // is ended, and closes its scope with it.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match parse_args(&args)? {
        Mode::Probe(bound, worker) => {
            verify_bound(bound, worker, std::process::id())?;
            confine_alone()
        }
        Mode::Serve(bound, memory, deadlines) => {
            verify_bound(bound, memory.worker, std::process::id())?;
            lt_codec_worker::run_confined_payload(|payload| {
                load(&File::from(payload), bound, memory, deadlines)
            })
        }
    }
}

/// Confines this single-threaded process as a served payload would be.
fn confine_alone() -> Result<(), Box<dyn std::error::Error>> {
    if !lt_codec_worker::single_threaded()? {
        return Err(
            io::Error::other("the helper must confine itself before starting threads").into(),
        );
    }
    Ok(require_complete(lt_codec_worker::confine())?)
}

/// Accepts `confined` only with every mechanism in force.
fn require_complete(confined: lt_codec_worker::Confined) -> Result<(), Incomplete> {
    let report = confined.report;
    if report.no_new_privs && report.seccomp && report.landlock_abi >= 1 {
        Ok(())
    } else {
        Err(Incomplete {
            report,
            failure: confined.failure,
        })
    }
}

/// Confinement that is not complete. The step that failed stays the
/// source, so [`exit_code`] tells a system short of resources from one
/// that refuses.
#[derive(Debug)]
struct Incomplete {
    report: Confinement,
    failure: Option<io::Error>,
}

impl std::fmt::Display for Incomplete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "confinement is incomplete: {:?}", self.report)?;
        match &self.failure {
            Some(failure) => write!(f, ": {failure}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for Incomplete {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.failure.as_ref().map(|failure| failure as _)
    }
}

/// Compiles the payload's component under the launch's guest memory cap
/// and deadlines, within the address space `bound` may limit.
fn load(
    payload: &File,
    bound: WorkerBound,
    memory: MemoryLimits,
    deadlines: CallDeadlines,
) -> Result<WasmProvider, Box<dyn std::error::Error>> {
    let bytes = read_payload(payload)?;
    // Initialize guest memory by copying so Wasmtime does not need to
    // create a memfd under the worker's seccomp filter.
    let runtime = WasmRuntime::configured(None, false, |config| {
        if bound == WorkerBound::AddressSpace {
            fit_address_space(config, memory.guest);
        }
    })?;
    let config = WasmConfig {
        limits: GuestLimits {
            memory_bytes: memory.guest.get(),
            ..GuestLimits::default()
        },
        deadlines,
    };
    Ok(runtime.load(&bytes, config)?)
}

/// Fits Wasmtime under an address-space limit sized from the `guest` grant.
/// By default each linear memory reserves 4 GiB, with more on growth, and
/// compiling starts a thread per processor, each with its own stack and
/// allocator arena. Instead each memory reserves its grant and stays there,
/// with explicit bounds checks, and the component compiles on this thread.
fn fit_address_space(config: &mut wasmtime::Config, guest: NonZeroUsize) {
    config.memory_reservation(u64::try_from(guest.get()).unwrap_or(u64::MAX));
    config.memory_reservation_for_growth(0);
    config.memory_may_move(false);
    config.parallel_compilation(false);
}

/// Entry point for the bundled Linux Wasmtime helper.
pub fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Wasm worker: {error}");
            ExitCode::from(exit_code(error.as_ref()))
        }
    }
}

/// The exit code that tells a probe the helper ran short of processes,
/// descriptors or memory (`EX_TEMPFAIL`): the system did not answer whether
/// it can confine the worker.
const SHORT_OF_RESOURCES: u8 = 75;

/// The helper's exit code for `error`: [`SHORT_OF_RESOURCES`] when the
/// system ran short of something, and 1 when it answered that it cannot.
fn exit_code(error: &(dyn std::error::Error + 'static)) -> u8 {
    if short_of_resources(error) {
        SHORT_OF_RESOURCES
    } else {
        1
    }
}

/// Whether `error`, or an error it wraps, is the system running short of
/// processes, descriptors or memory.
fn short_of_resources(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(error) = error.downcast_ref::<io::Error>() {
        if let Some(code) = error.raw_os_error() {
            return [libc::EAGAIN, libc::EMFILE, libc::ENFILE, libc::ENOMEM].contains(&code);
        }
        if let Some(inner) = error.get_ref() {
            return short_of_resources(inner);
        }
    }
    error.source().is_some_and(short_of_resources)
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, SeekFrom, Write};

    use super::super::LoadError;
    use super::*;
    use crate::plugins::WorkerProbeError::{NoAnswer, Unavailable};

    const PAGE_4K: NonZeroU64 = NonZeroU64::new(4 << 10).unwrap();
    const PAGE_64K: NonZeroU64 = NonZeroU64::new(64 << 10).unwrap();

    const MEMORY: MemoryLimits = MemoryLimits {
        guest: NonZeroUsize::new(64 << 20).unwrap(),
        worker: NonZeroU64::new(192 << 20).unwrap(),
    };

    #[test]
    fn the_scope_is_the_unified_hierarchy_path_below_its_root() {
        let membership = "1:name=systemd:/ignored\n0::/user.slice/run-p1.scope\n";
        assert_eq!(
            scope_path(membership).unwrap(),
            Path::new("user.slice/run-p1.scope")
        );
        for refused in [
            "",
            "0::/\n",
            "1:memory:/legacy.scope\n",
            "0::/user.slice/../escape\n",
            "0::/../../etc\n",
            "0::/user.slice//./run.scope/..\n",
        ] {
            assert_eq!(
                scope_path(refused).unwrap_err().to_string(),
                "worker must be in a cgroup v2 child scope",
                "{refused:?}"
            );
        }
    }

    #[test]
    fn only_the_launch_cap_without_swap_is_accepted() {
        check_scope(MEMORY.worker, "201326592\n", "0\n", PAGE_4K).unwrap();
        for (max, swap) in [
            ("max\n", "0\n"),
            ("201326591\n", "0\n"),
            ("201326592\n", "max\n"),
            ("201326592\n", "1\n"),
        ] {
            assert_eq!(
                check_scope(MEMORY.worker, max, swap, PAGE_4K)
                    .unwrap_err()
                    .to_string(),
                "worker cgroup memory limits do not match the launch",
                "{max:?} {swap:?}"
            );
        }
    }

    #[test]
    fn the_kernel_may_round_the_cap_down_to_whole_pages_but_never_up() {
        // 200,000,000 bytes is no whole number of 4 KiB or 64 KiB pages.
        let worker = NonZeroU64::new(200_000_000).unwrap();
        for (page, rounded) in [(PAGE_4K, 199_999_488_u64), (PAGE_64K, 199_950_336)] {
            check_scope(worker, &format!("{rounded}\n"), "0\n", page).unwrap();
            for (max, swap) in [
                (rounded + page.get(), "0"),
                (200_000_000, "0"),
                (rounded - page.get(), "0"),
                (rounded, "max"),
            ] {
                assert_eq!(
                    check_scope(worker, &format!("{max}\n"), swap, page)
                        .unwrap_err()
                        .to_string(),
                    "worker cgroup memory limits do not match the launch",
                    "page {page}: {max} {swap:?}"
                );
            }
        }
        // A 64 KiB-page kernel stores less than the 4 KiB rounding.
        assert!(check_scope(worker, "199999488\n", "0\n", PAGE_64K).is_err());
    }

    #[test]
    fn the_page_size_is_a_power_of_two() {
        assert!(page_size().unwrap().is_power_of_two());
    }

    #[test]
    fn the_helper_reads_back_the_limits_and_deadlines_it_was_launched_with() {
        let deadlines = CallDeadlines {
            start: Duration::from_nanos(1),
            probe: Duration::from_millis(2),
            open: Duration::from_secs(3),
            decode: Duration::new(4, 5),
            list: Duration::from_nanos(u64::MAX),
        };
        let args = helper_args(WorkerBound::Scope, MEMORY, deadlines).unwrap();
        assert_eq!(args.len(), 7);
        assert_eq!(
            parse_args(&args).unwrap(),
            Mode::Serve(WorkerBound::Scope, MEMORY, deadlines)
        );
        let args = helper_args(WorkerBound::AddressSpace, MEMORY, deadlines).unwrap();
        assert_eq!(args.len(), 8);
        assert_eq!(args[0], ADDRESS_SPACE_FLAG);
        assert_eq!(
            parse_args(&args).unwrap(),
            Mode::Serve(WorkerBound::AddressSpace, MEMORY, deadlines)
        );
    }

    #[test]
    fn the_probe_flag_asks_only_for_the_cap_of_its_bound() {
        let probe = [PROBE_FLAG.to_owned(), PROBE_MEMORY.to_string()];
        assert_eq!(
            parse_args(&probe).unwrap(),
            Mode::Probe(WorkerBound::Scope, PROBE_MEMORY)
        );
        let space = probe_address_space();
        let direct = [
            ADDRESS_SPACE_FLAG.to_owned(),
            PROBE_FLAG.to_owned(),
            space.to_string(),
        ];
        assert_eq!(
            parse_args(&direct).unwrap(),
            Mode::Probe(WorkerBound::AddressSpace, space)
        );
        // The bound comes first, once.
        for refused in [
            vec![
                PROBE_FLAG.to_owned(),
                ADDRESS_SPACE_FLAG.to_owned(),
                "1".into(),
            ],
            vec![
                ADDRESS_SPACE_FLAG.to_owned(),
                ADDRESS_SPACE_FLAG.to_owned(),
                PROBE_FLAG.to_owned(),
                "1".into(),
            ],
        ] {
            assert!(parse_args(&refused).is_err(), "{refused:?}");
        }
        for refused in [
            vec![PROBE_FLAG.to_owned()],
            vec![PROBE_FLAG.to_owned(), "0".into()],
            vec![PROBE_FLAG.to_owned(), "1".into(), "2".into()],
        ] {
            assert!(parse_args(&refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_plugin_worker_holds_its_guest_arena_compiler_and_runtime() {
        let guest = NonZeroUsize::new(256 << 20).unwrap();
        for (bound, base) in [
            (WorkerBound::Scope, WORKER_BASE_BYTES),
            (WorkerBound::AddressSpace, ADDRESS_SPACE_BASE_BYTES),
        ] {
            let memory = MemoryLimits::for_plugin(bound, guest, 1 << 20);
            assert_eq!(memory.guest, guest);
            assert_eq!(
                memory.worker.get(),
                (256 << 20) + ARENA_BYTES + COMPILE_FACTOR * (1 << 20) + base
            );
            // The largest grant and payload stay finite.
            let largest = MemoryLimits::for_plugin(
                bound,
                NonZeroUsize::new(1 << 30).unwrap(),
                MAX_PAYLOAD_BYTES,
            );
            assert!(largest.worker.get() < 4 << 30, "{largest:?}");
            assert_eq!(
                MemoryLimits::for_plugin(bound, guest, u64::MAX).worker,
                NonZeroU64::MAX
            );
        }
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn the_probe_passes_only_when_its_command_succeeds_in_time() {
        probe_with(shell("exit 0"), Duration::from_secs(5)).unwrap();
        assert_eq!(
            probe_with(
                shell("echo first >&2; echo 'scope refused' >&2; echo >&2; exit 3"),
                Duration::from_secs(5)
            ),
            Err(Unavailable("scope refused".into()))
        );
        assert_eq!(
            probe_with(shell("exit 4"), Duration::from_secs(5)),
            Err(Unavailable("/bin/sh failed: exit status: 4".into()))
        );
        let missing = probe_with(
            Command::new("/nonexistent/systemd-run"),
            Duration::from_secs(5),
        )
        .unwrap_err();
        let Unavailable(missing) = missing else {
            panic!("{missing}");
        };
        assert!(
            missing.starts_with("/nonexistent/systemd-run did not start: "),
            "{missing}"
        );
    }

    #[test]
    fn a_probe_that_gets_no_answer_is_not_told_the_worker_cannot_run() {
        // Out of time: the user manager may still be starting.
        assert_eq!(
            probe_with(shell("exec sleep 10"), Duration::from_millis(50)),
            Err(NoAnswer("/bin/sh did not finish within 50ms".into()))
        );
        // A helper short of resources did not answer either.
        assert_eq!(
            probe_with(
                shell("echo 'Too many open files' >&2; exit 75"),
                Duration::from_secs(5)
            ),
            Err(NoAnswer("Too many open files".into()))
        );
        // Killed by a signal, as the kernel's OOM killer would: nothing
        // answered either.
        assert_eq!(
            probe_with(shell("kill -9 $$"), Duration::from_secs(5)),
            Err(NoAnswer("/bin/sh failed: signal: 9 (SIGKILL)".into()))
        );
    }

    #[test]
    fn a_helper_short_of_resources_exits_without_answering() {
        for code in [libc::EAGAIN, libc::EMFILE, libc::ENFILE, libc::ENOMEM] {
            assert_eq!(
                exit_code(&io::Error::from_raw_os_error(code)),
                SHORT_OF_RESOURCES
            );
        }
        // Wrapped, as a later caller might.
        let wrapped = io::Error::other(io::Error::from_raw_os_error(libc::EMFILE));
        assert_eq!(exit_code(&wrapped), SHORT_OF_RESOURCES);
        for refusal in [
            io::Error::from_raw_os_error(libc::ENOENT),
            io::Error::other("worker must be in a cgroup v2 child scope"),
        ] {
            assert_eq!(exit_code(&refusal), 1, "{refusal}");
        }
        let parsed: Box<dyn std::error::Error> = "x".parse::<u64>().unwrap_err().into();
        assert_eq!(exit_code(parsed.as_ref()), 1);
    }

    #[test]
    fn incomplete_confinement_exits_by_the_step_that_failed() {
        let complete = Confinement {
            no_new_privs: true,
            landlock_abi: 1,
            seccomp: true,
        };
        let partial = Confinement {
            seccomp: false,
            ..complete
        };
        let confined = |report, failure| lt_codec_worker::Confined { report, failure };
        assert!(require_complete(confined(complete, None)).is_ok());
        // A step that ran short of memory: the system did not answer.
        let short = io::Error::other(io::Error::from_raw_os_error(libc::ENOMEM));
        let error = require_complete(confined(partial, Some(short))).unwrap_err();
        assert_eq!(exit_code(&error), SHORT_OF_RESOURCES);
        assert_eq!(
            error.to_string(),
            format!(
                "confinement is incomplete: {partial:?}: {}",
                io::Error::from_raw_os_error(libc::ENOMEM)
            )
        );
        // A step the kernel refused, or a mechanism it lacks, is an answer.
        let refused = io::Error::other(io::Error::from_raw_os_error(libc::EPERM));
        let error = require_complete(confined(partial, Some(refused))).unwrap_err();
        assert_eq!(exit_code(&error), 1);
        let error = require_complete(confined(partial, None)).unwrap_err();
        assert_eq!(exit_code(&error), 1);
        assert_eq!(
            error.to_string(),
            format!("confinement is incomplete: {partial:?}")
        );
    }

    #[test]
    fn only_a_missing_or_forbidden_program_is_a_spawn_failure_that_answers() {
        for (kind, definite) in [
            (io::ErrorKind::NotFound, true),
            (io::ErrorKind::PermissionDenied, true),
            (io::ErrorKind::WouldBlock, false),
            (io::ErrorKind::OutOfMemory, false),
            (io::ErrorKind::Other, false),
        ] {
            let error = not_started("/usr/bin/systemd-run", &io::Error::from(kind));
            assert_eq!(error.is_definite(), definite, "{kind:?}");
            assert!(
                error
                    .to_string()
                    .starts_with("/usr/bin/systemd-run did not start: "),
                "{error}"
            );
        }
    }

    #[test]
    fn the_probe_drops_descriptors_left_open() {
        use std::os::fd::AsRawFd as _;

        use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_setfd};

        let leaked = fcntl_dupfd_cloexec(File::open("/dev/null").unwrap(), 100).unwrap();
        fcntl_setfd(&leaked, FdFlags::empty()).unwrap();
        let fd = leaked.as_raw_fd();
        assert_eq!(
            probe_with(
                shell(&format!(
                    "if [ -e /proc/$$/fd/{fd} ]; then echo 'holds {fd}' >&2; exit 1; fi"
                )),
                Duration::from_secs(5)
            ),
            Ok(())
        );
    }

    #[test]
    fn only_the_launch_cap_soft_and_hard_is_an_address_space_limit() {
        let limits = |soft: &str, hard: &str| {
            format!(
                "Limit                     Soft Limit           Hard Limit           Units     \n\
                 Max data size             unlimited            unlimited            bytes     \n\
                 Max address space         {soft:<20} {hard:<20} bytes     \n"
            )
        };
        let cap = MEMORY.worker;
        check_address_space(cap, &limits("201326592", "201326592")).unwrap();
        for (soft, hard) in [
            ("unlimited", "unlimited"),
            ("201326592", "unlimited"),
            ("201326591", "201326592"),
            ("201326592", "201326593"),
        ] {
            assert_eq!(
                check_address_space(cap, &limits(soft, hard))
                    .unwrap_err()
                    .to_string(),
                "worker address-space limit does not match the launch",
                "{soft} {hard}"
            );
        }
        assert!(check_address_space(cap, "").is_err());
    }

    #[test]
    fn a_scope_wins_and_only_two_refusals_answer_that_the_worker_cannot_run() {
        let pass = || Ok(());
        let refuse = |why: &str| Err(Unavailable(why.into()));
        let silent = |why: &str| Err(NoAnswer(why.into()));
        assert_eq!(
            either_bound(pass, || panic!("a passing scope is enough")),
            Ok(WorkerBound::Scope)
        );
        for scope in [refuse("no bus"), silent("timed out")] {
            assert_eq!(
                either_bound(|| scope.clone(), pass),
                Ok(WorkerBound::AddressSpace)
            );
        }
        let reason = "no capped scope: no bus; no address-space limit: no Landlock".to_owned();
        assert_eq!(
            either_bound(|| refuse("no bus"), || refuse("no Landlock")),
            Err(Unavailable(reason.clone()))
        );
        for (scope, direct) in [
            (silent("no bus"), refuse("no Landlock")),
            (refuse("no bus"), silent("no Landlock")),
            (silent("no bus"), silent("no Landlock")),
        ] {
            assert_eq!(
                either_bound(|| scope.clone(), || direct.clone()),
                Err(NoAnswer(reason.clone()))
            );
        }
    }

    /// A stand-in helper in `dir` that runs the shell `script`.
    fn stand_in(dir: &Path, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let helper = dir.join("lt-wasm-worker");
        fs::write(&helper, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        helper
    }

    /// A stand-in helper that passes its probe only when its address space
    /// is limited to the cap it was given, soft and hard.
    fn limited_helper(dir: &Path) -> PathBuf {
        stand_in(
            dir,
            "[ \"$1 $2\" = '--address-space --probe' ] || exit 2\n\
             set -- $(grep '^Max address space' /proc/$$/limits) \"$3\"\n\
             [ \"$4 $5\" = \"$7 $7\" ] || { echo \"limited to $4 $5\" >&2; exit 1; }",
        )
    }

    #[test]
    fn without_a_scope_the_helper_is_probed_under_the_least_address_space_a_plugin_gets() {
        let dir = tempfile::tempdir().unwrap();
        let helper = limited_helper(dir.path());
        assert_eq!(
            probe_both(
                shell("echo 'Failed to connect to bus' >&2; exit 1"),
                &helper,
                Duration::from_secs(5)
            ),
            Ok(WorkerBound::AddressSpace)
        );
        assert_eq!(
            probe_both(shell("exit 0"), &helper, Duration::from_secs(5)),
            Ok(WorkerBound::Scope)
        );
        assert_eq!(
            probe_address_space().get(),
            (1 << 20) + ARENA_BYTES + ADDRESS_SPACE_BASE_BYTES
        );
        // A helper that cannot run either way answers both ways.
        let missing = dir.path().join("missing");
        let Err(Unavailable(reason)) =
            probe_both(shell("exit 1"), &missing, Duration::from_secs(5))
        else {
            panic!("a missing helper is an answer");
        };
        assert!(
            reason.starts_with(
                "no capped scope: /bin/sh failed: exit status: 1; no address-space limit: "
            ),
            "{reason}"
        );
    }

    #[test]
    fn both_ways_are_asked_at_once_within_one_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let helper = stand_in(dir.path(), "exec sleep 10");
        let timeout = Duration::from_millis(500);
        let started = Instant::now();
        let Err(NoAnswer(reason)) = probe_both(shell("exec sleep 10"), &helper, timeout) else {
            panic!("neither way answered");
        };
        assert!(
            started.elapsed() < 2 * timeout,
            "the probes waited {:?} in turn",
            started.elapsed()
        );
        assert_eq!(
            reason,
            format!(
                "no capped scope: /bin/sh did not finish within 500ms; \
                 no address-space limit: {} did not finish within 500ms",
                helper.display()
            )
        );
        // A helper the scope never answered for still runs without one.
        let quick = limited_helper(dir.path());
        assert_eq!(
            probe_both(shell("exec sleep 10"), &quick, timeout),
            Ok(WorkerBound::AddressSpace)
        );
    }

    /// Runs in its own process under nextest, whose score it raises.
    #[test]
    fn a_worker_under_an_address_space_limit_goes_first_when_memory_runs_out() {
        let score = || fs::read_to_string("/proc/self/oom_score_adj").unwrap();
        let launch = |bound| Launch {
            payload: tempfile::tempfile().unwrap().into(),
            bound,
            memory: MEMORY,
        };
        let before = score();
        // SAFETY: the calls are async-signal-safe and safe here too.
        unsafe { launch(WorkerBound::Scope).exec() }.unwrap();
        assert_eq!(score(), before, "a scoped worker keeps its score");
        // SAFETY: as above.
        unsafe { launch(WorkerBound::AddressSpace).exec() }.unwrap();
        assert_eq!(score(), "1000\n");
    }

    #[test]
    fn deadlines_past_the_transport_range_are_refused_at_launch() {
        let deadlines = CallDeadlines {
            decode: Duration::from_nanos(u64::MAX) + Duration::from_nanos(1),
            ..CallDeadlines::default()
        };
        assert_eq!(
            helper_args(WorkerBound::Scope, MEMORY, deadlines)
                .unwrap_err()
                .to_string(),
            "worker call deadline exceeds its transport range"
        );
    }

    #[test]
    fn malformed_helper_arguments_are_refused() {
        let valid = helper_args(WorkerBound::Scope, MEMORY, CallDeadlines::default()).unwrap();
        assert_eq!(
            parse_args(&valid[..6]).unwrap_err().to_string(),
            "expected guest and worker limits and five deadlines"
        );
        for (index, value) in [(0, "0"), (1, "-1"), (2, "1.5"), (6, "")] {
            let mut args = valid.clone();
            args[index] = value.into();
            assert!(parse_args(&args).is_err(), "{index}: {value:?}");
        }
    }

    #[test]
    fn the_payload_is_read_whole_from_its_start_whatever_the_file_position() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"\0asm component").unwrap();
        file.seek(SeekFrom::Start(5)).unwrap();
        assert_eq!(read_payload(&file).unwrap(), b"\0asm component");
        assert_eq!(read_payload(&file).unwrap(), b"\0asm component");
    }

    #[test]
    fn the_loader_compiles_the_whole_payload_from_its_start() {
        let file = tempfile::tempfile().unwrap();
        for bound in [WorkerBound::Scope, WorkerBound::AddressSpace] {
            file.write_all_at(b"(component)", 0).unwrap();
            let Err(error) = load(&file, bound, MEMORY, CallDeadlines::default()) else {
                panic!("a component without exports is no provider");
            };
            assert!(
                matches!(error.downcast_ref(), Some(LoadError::MissingExport)),
                "{bound:?}: {error}"
            );
            file.set_len(0).unwrap();
            let Err(error) = load(&file, bound, MEMORY, CallDeadlines::default()) else {
                panic!("an empty payload is no component");
            };
            assert!(
                matches!(error.downcast_ref(), Some(LoadError::Compile(_))),
                "{bound:?}: {error}"
            );
        }
    }

    #[test]
    fn a_payload_over_the_cap_is_refused_before_it_is_read() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(MAX_PAYLOAD_BYTES + 1).unwrap();
        assert_eq!(
            read_payload(&file).unwrap_err().to_string(),
            "component exceeds the payload cap"
        );
    }
}
