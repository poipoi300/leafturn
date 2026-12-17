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

use super::{GuestLimits, WasmConfig, WasmRuntime};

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
        let path = membership
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))
            .filter(|path| {
                !path.is_empty()
                    && Path::new(path)
                        .components()
                        .all(|component| matches!(component, std::path::Component::Normal(_)))
            })
            .ok_or_else(|| io::Error::other("worker must be in a cgroup v2 child scope"))?;
        let directory = Path::new("/sys/fs/cgroup").join(path);
        let max = fs::read_to_string(directory.join("memory.max"))?;
        let swap = fs::read_to_string(directory.join("memory.swap.max"))?;
        if max.trim().parse().ok() != Some(self.worker.get()) || swap.trim() != "0" {
            return Err(io::Error::other(
                "worker cgroup memory limits do not match the launch",
            ));
        }
        Ok(())
    }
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
        memory.guest.to_string().into(),
        memory.worker.to_string().into(),
    ];
    for duration in [
        deadlines.start,
        deadlines.probe,
        deadlines.open,
        deadlines.decode,
        deadlines.list,
    ] {
        let nanos = u64::try_from(duration.as_nanos())
            .map_err(|_| io::Error::other("worker call deadline exceeds its transport range"))?;
        spec.args.push(nanos.to_string().into());
    }
    WorkerProvider::start_wasm(spec, Launch { payload, memory })
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [guest, worker, start, probe, open, decode, list] = args.as_slice() else {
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
    memory.verify(std::process::id())?;
    lt_codec_worker::run_confined_payload(|payload| {
        let payload = File::from(payload);
        let length = payload.metadata()?.len();
        if length > MAX_PAYLOAD_BYTES {
            return Err(io::Error::other("component exceeds the payload cap").into());
        }
        let mut bytes = vec![0; usize::try_from(length)?];
        // Descriptor transfers share the file position across restarts.
        payload.read_exact_at(&mut bytes, 0)?;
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
    })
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
