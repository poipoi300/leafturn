//! An opt-in Linux Wasm worker with a private, transient cgroup v2 scope.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use crate::CallDeadlines;
use crate::plugins::{MAX_PAYLOAD_BYTES, WorkerProbeError};
use crate::source::MemorySource;
use crate::worker::{ARENA_BYTES, StartError, WorkerProvider, WorkerSpec, spool};

use super::{GuestLimits, WasmConfig, WasmProvider, WasmRuntime};

/// Guest linear memory and the entire Wasmtime process have separate caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryLimits {
    /// Linear memory per Wasmtime instance.
    pub guest: NonZeroUsize,
    /// Memory charged to the whole worker cgroup, compiler included.
    pub worker: NonZeroU64,
}

pub(crate) struct Launch {
    pub(crate) payload: OwnedFd,
    pub(crate) memory: MemoryLimits,
}

/// The only `systemd-run` the launcher and the probe use, never one found
/// on `PATH`.
const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";

/// What a worker process needs besides its guest memory, its arena and its
/// component: the helper, Wasmtime and the compiler's working set. A
/// release helper serving the SDK starter (50 KB) peaked at 18 MiB, and the
/// EPUB guest (277 KB) at 61 MiB, its guest's memory included.
const WORKER_BASE_BYTES: u64 = 256 << 20;

impl MemoryLimits {
    /// The caps for a plugin granted `guest` bytes of linear memory whose
    /// component is `payload` bytes long. The worker cgroup also holds the
    /// output arena the worker writes, the component as read and the
    /// compiler's work on it, and [`WORKER_BASE_BYTES`].
    #[must_use]
    pub fn for_plugin(guest: NonZeroUsize, payload: u64) -> Self {
        let guest_bytes = u64::try_from(guest.get()).unwrap_or(u64::MAX);
        let worker = guest_bytes
            .saturating_add(ARENA_BYTES)
            .saturating_add(payload.saturating_mul(COMPILE_FACTOR))
            .saturating_add(WORKER_BASE_BYTES);
        Self {
            guest,
            worker: NonZeroU64::new(worker).unwrap_or(NonZeroU64::MAX),
        }
    }
}

/// How many times its own size compiling a component may take, the bytes
/// read included.
const COMPILE_FACTOR: u64 = 4;

/// Whether process `pid` runs in a cgroup v2 scope capped at `worker` bytes
/// with swap off.
pub(crate) fn verify_scope(worker: NonZeroU64, pid: u32) -> io::Result<()> {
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

/// The helper's arguments after its path: the two memory caps, then the
/// five call deadlines in nanoseconds. [`parse_args`] reads them back.
fn helper_args(memory: MemoryLimits, deadlines: CallDeadlines) -> io::Result<Vec<String>> {
    let mut args = vec![memory.guest.to_string(), memory.worker.to_string()];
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

/// What the helper was asked to do.
#[derive(Debug, PartialEq)]
enum Mode {
    /// Check its scope's cap and confine itself, then exit: [`probe`].
    Probe(NonZeroU64),
    /// Serve the component it is handed.
    Serve(MemoryLimits, CallDeadlines),
}

/// The flag before the worker cap that asks the helper to [`probe`].
const PROBE_FLAG: &str = "--probe";

fn parse_args(args: &[String]) -> Result<Mode, Box<dyn std::error::Error>> {
    if let [flag, worker] = args
        && flag == PROBE_FLAG
    {
        return Ok(Mode::Probe(worker.parse()?));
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
    Ok(Mode::Serve(memory, deadlines))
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

/// Starts the trusted Leafturn helper through the systemd user manager. It
/// receives a sealed descriptor with raw component bytes and installs
/// Landlock and seccomp before reading them or initializing Wasmtime.
///
/// # Errors
///
/// Fails if the payload cannot be staged, the user manager cannot create a
/// capped cgroup v2 scope, or the helper cannot confine or load the component.
pub fn start(
    helper: &Path,
    component: MemorySource,
    memory: MemoryLimits,
    deadlines: CallDeadlines,
) -> Result<WorkerProvider, StartError> {
    let helper = helper.canonicalize()?;
    let payload = spool(&component, MAX_PAYLOAD_BYTES)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let mut spec = WorkerSpec::new(PathBuf::from(SYSTEMD_RUN));
    spec.memory_bytes = None;
    spec.deadlines = deadlines;
    spec.args = scope_args(memory.worker)
        .into_iter()
        .map(Into::into)
        .collect();
    spec.args.push(helper.into_os_string());
    spec.args
        .extend(helper_args(memory, deadlines)?.into_iter().map(Into::into));
    WorkerProvider::start_wasm(spec, Launch { payload, memory })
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

/// Whether [`start`] can run `helper` here: the user manager grants it a
/// transient scope with a finite memory cap and swap off, and the helper
/// confines itself there with no-new-privileges, Landlock and seccomp,
/// within `timeout`. The answer depends on the system alone, never on a
/// plugin.
///
/// # Errors
///
/// Why the helper cannot run, in one line: [`WorkerProbeError::NoAnswer`]
/// when nothing answered in time.
pub fn probe(helper: &Path, timeout: Duration) -> Result<(), WorkerProbeError> {
    let mut command = Command::new(SYSTEMD_RUN);
    command
        .args(scope_args(PROBE_MEMORY))
        .arg(helper)
        .args([PROBE_FLAG, &PROBE_MEMORY.to_string()]);
    probe_with(command, timeout)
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
/// succeed. A command that exits with a failure answered; one that runs out
/// of time, is killed by a signal or exits [`SHORT_OF_RESOURCES`] did not.
fn probe_with(mut command: Command, timeout: Duration) -> Result<(), WorkerProbeError> {
    let program = command.get_program().to_string_lossy().into_owned();
    // SAFETY: the hook runs between fork and exec and makes two
    // async-signal-safe syscalls.
    unsafe {
        command.pre_exec(|| {
            crate::worker::close_on_exec_from(libc::STDERR_FILENO + 1)?;
            // The probing thread waits for the probe, so a reader that
            // quits meanwhile takes it along.
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| not_started(&program, &error))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            waited => {
                // Ending it closes its scope with it.
                let _ = child.kill();
                let _ = child.wait();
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
    if let Some(mut pipe) = child.stderr.take() {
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

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match parse_args(&args)? {
        Mode::Probe(worker) => {
            verify_scope(worker, std::process::id())?;
            confine_alone()
        }
        Mode::Serve(memory, deadlines) => {
            verify_scope(memory.worker, std::process::id())?;
            lt_codec_worker::run_confined_payload(|payload| {
                load(&File::from(payload), memory, deadlines)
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
    let report = lt_codec_worker::confine();
    if report.no_new_privs && report.seccomp && report.landlock_abi >= 1 {
        Ok(())
    } else {
        Err(io::Error::other(format!("confinement is incomplete: {report:?}")).into())
    }
}

/// Compiles the payload's component under the launch's guest memory cap
/// and deadlines.
fn load(
    payload: &File,
    memory: MemoryLimits,
    deadlines: CallDeadlines,
) -> Result<WasmProvider, Box<dyn std::error::Error>> {
    let bytes = read_payload(payload)?;
    // Initialize guest memory by copying so Wasmtime does not need to
    // create a memfd under the worker's seccomp filter.
    let runtime = WasmRuntime::configured(None, false)?;
    let config = WasmConfig {
        limits: GuestLimits {
            memory_bytes: memory.guest.get(),
            ..GuestLimits::default()
        },
        deadlines,
    };
    Ok(runtime.load(&bytes, config)?)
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
        let args = helper_args(MEMORY, deadlines).unwrap();
        assert_eq!(args.len(), 7);
        assert_eq!(parse_args(&args).unwrap(), Mode::Serve(MEMORY, deadlines));
    }

    #[test]
    fn the_probe_flag_asks_only_for_the_scope_cap() {
        let probe = [PROBE_FLAG.to_owned(), PROBE_MEMORY.to_string()];
        assert_eq!(parse_args(&probe).unwrap(), Mode::Probe(PROBE_MEMORY));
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
        let memory = MemoryLimits::for_plugin(guest, 1 << 20);
        assert_eq!(memory.guest, guest);
        assert_eq!(
            memory.worker.get(),
            (256 << 20) + ARENA_BYTES + COMPILE_FACTOR * (1 << 20) + WORKER_BASE_BYTES
        );
        // The largest grant and payload stay finite.
        let largest =
            MemoryLimits::for_plugin(NonZeroUsize::new(1 << 30).unwrap(), MAX_PAYLOAD_BYTES);
        assert!(largest.worker.get() < 4 << 30, "{largest:?}");
        assert_eq!(
            MemoryLimits::for_plugin(guest, u64::MAX).worker,
            NonZeroU64::MAX
        );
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
    fn deadlines_past_the_transport_range_are_refused_at_launch() {
        let deadlines = CallDeadlines {
            decode: Duration::from_nanos(u64::MAX) + Duration::from_nanos(1),
            ..CallDeadlines::default()
        };
        assert_eq!(
            helper_args(MEMORY, deadlines).unwrap_err().to_string(),
            "worker call deadline exceeds its transport range"
        );
    }

    #[test]
    fn malformed_helper_arguments_are_refused() {
        let valid = helper_args(MEMORY, CallDeadlines::default()).unwrap();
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
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"(component)").unwrap();
        let Err(error) = load(&file, MEMORY, CallDeadlines::default()) else {
            panic!("a component without exports is no provider");
        };
        assert!(
            matches!(error.downcast_ref(), Some(LoadError::MissingExport)),
            "{error}"
        );
        file.set_len(0).unwrap();
        let Err(error) = load(&file, MEMORY, CallDeadlines::default()) else {
            panic!("an empty payload is no component");
        };
        assert!(
            matches!(error.downcast_ref(), Some(LoadError::Compile(_))),
            "{error}"
        );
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
