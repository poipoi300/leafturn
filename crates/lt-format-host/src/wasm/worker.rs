//! An opt-in Linux Wasm worker with a private, transient cgroup v2 scope.

use std::fs::{self, File};
use std::io;
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::CallDeadlines;
use crate::plugins::MAX_PAYLOAD_BYTES;
use crate::source::MemorySource;
use crate::worker::{StartError, WorkerProvider, WorkerSpec, spool};

use super::{GuestLimits, WasmConfig, WasmProvider, WasmRuntime};

/// Guest linear memory and the entire Wasmtime process have separate caps.
#[derive(Clone, Copy, Debug)]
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

impl MemoryLimits {
    pub(crate) fn verify(self, pid: u32) -> io::Result<()> {
        let membership = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
        let directory = Path::new("/sys/fs/cgroup").join(scope_path(&membership)?);
        self.check(
            &fs::read_to_string(directory.join("memory.max"))?,
            &fs::read_to_string(directory.join("memory.swap.max"))?,
            page_size()?,
        )
    }

    /// Whether a cgroup's `memory.max` and `memory.swap.max` are this
    /// launch's worker cap with swap off. The kernel keeps `memory.max` in
    /// whole pages of `page` bytes and rounds the requested cap down.
    fn check(self, max: &str, swap: &str, page: NonZeroU64) -> io::Result<()> {
        let granted = self.worker.get() - self.worker.get() % page;
        if max.trim().parse().ok() != Some(granted) || swap.trim() != "0" {
            return Err(io::Error::other(
                "worker cgroup memory limits do not match the launch",
            ));
        }
        Ok(())
    }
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

fn parse_args(
    args: &[String],
) -> Result<(MemoryLimits, CallDeadlines), Box<dyn std::error::Error>> {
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
    Ok((memory, deadlines))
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
    let mut spec = WorkerSpec::new(PathBuf::from("/usr/bin/systemd-run"));
    spec.memory_bytes = None;
    spec.deadlines = deadlines;
    spec.args = vec![
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        format!("--property=MemoryMax={}", memory.worker).into(),
        "--property=MemorySwapMax=0".into(),
        "--".into(),
        helper.into_os_string(),
    ];
    spec.args
        .extend(helper_args(memory, deadlines)?.into_iter().map(Into::into));
    WorkerProvider::start_wasm(spec, Launch { payload, memory })
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (memory, deadlines) = parse_args(&args)?;
    memory.verify(std::process::id())?;
    lt_codec_worker::run_confined_payload(|payload| load(&File::from(payload), memory, deadlines))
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
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, SeekFrom, Write};

    use super::super::LoadError;
    use super::*;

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
        MEMORY.check("201326592\n", "0\n", PAGE_4K).unwrap();
        for (max, swap) in [
            ("max\n", "0\n"),
            ("201326591\n", "0\n"),
            ("201326592\n", "max\n"),
            ("201326592\n", "1\n"),
        ] {
            assert_eq!(
                MEMORY.check(max, swap, PAGE_4K).unwrap_err().to_string(),
                "worker cgroup memory limits do not match the launch",
                "{max:?} {swap:?}"
            );
        }
    }

    #[test]
    fn the_kernel_may_round_the_cap_down_to_whole_pages_but_never_up() {
        // 200,000,000 bytes is no whole number of 4 KiB or 64 KiB pages.
        let memory = MemoryLimits {
            worker: NonZeroU64::new(200_000_000).unwrap(),
            ..MEMORY
        };
        for (page, rounded) in [(PAGE_4K, 199_999_488_u64), (PAGE_64K, 199_950_336)] {
            memory.check(&format!("{rounded}\n"), "0\n", page).unwrap();
            for (max, swap) in [
                (rounded + page.get(), "0"),
                (200_000_000, "0"),
                (rounded - page.get(), "0"),
                (rounded, "max"),
            ] {
                assert_eq!(
                    memory
                        .check(&format!("{max}\n"), swap, page)
                        .unwrap_err()
                        .to_string(),
                    "worker cgroup memory limits do not match the launch",
                    "page {page}: {max} {swap:?}"
                );
            }
        }
        // A 64 KiB-page kernel stores less than the 4 KiB rounding.
        assert!(memory.check("199999488\n", "0\n", PAGE_64K).is_err());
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
        let (memory, parsed) = parse_args(&args).unwrap();
        assert_eq!((memory.guest, memory.worker), (MEMORY.guest, MEMORY.worker));
        assert_eq!(parsed, deadlines);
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
