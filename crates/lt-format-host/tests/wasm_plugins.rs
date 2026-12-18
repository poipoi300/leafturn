//! Done when (#332): an enabled unsigned Wasm plugin decodes in a separate,
//! confined worker, capped by its own cgroup and filtered by seccomp, and
//! killing that worker leaves the reader working.
//! Done when (#383): the worker holds no descriptor the reader left open
//! without close-on-exec.
//! Done when (#385): without a user manager the same holds for a worker
//! started directly under an address-space limit.
//!
//! The scoped worker needs a systemd user manager that grants a
//! memory-capped scope. Without one that test says why and passes, unless
//! `LT_REQUIRE_WASM_SCOPE` is set, which makes that a failure. The worker
//! under an address-space limit needs no user manager, and always runs.

#![cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::fs;
use std::os::fd::{FromRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use conformance::{STARTER_DIR, STARTER_GUEST, fixtures};
use lt_format_api::{DecodeRequest, DecodeTarget, FrameBuf, OutputContract};
use lt_format_host::plugins::{
    Isolation, LICENSE_FILE, Loader, MANIFEST_FILE, ManagerConfig, PluginManager, Roots, Store,
    TrustLevel, WorkerBound,
};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_format_host::source::MemorySource;
use lt_format_host::wasm::worker::MemoryLimits;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{FdFlags, fcntl_setfd};

const HELPER: &str = env!("CARGO_BIN_EXE_lt-wasm-worker");
const STARTER_ID: &str = "org.example.netpbm";

/// Whether the user manager grants the helper its capped scope here.
fn scoped() -> bool {
    match Loader::probe_wasm_worker(Path::new(HELPER)) {
        Ok(WorkerBound::Scope) => true,
        found => {
            let reason = match found {
                Ok(bound) => format!("the helper runs under {bound:?} instead"),
                Err(reason) => reason.to_string(),
            };
            assert!(
                std::env::var_os("LT_REQUIRE_WASM_SCOPE").is_none(),
                "LT_REQUIRE_WASM_SCOPE is set, but the confined Wasm worker cannot run: {reason}"
            );
            eprintln!("skipped the confined Wasm worker: {reason}");
            false
        }
    }
}

/// The SDK starter, dropped into `user` as a third party ships it, and the
/// manager over it with the starter enabled as reviewed.
fn enabled_starter(dir: &Path) -> PluginManager {
    let package = dir.join("plugins/netpbm");
    fs::create_dir_all(&package).unwrap();
    let starter = Path::new(STARTER_DIR);
    fs::copy(starter.join(MANIFEST_FILE), package.join(MANIFEST_FILE)).unwrap();
    fs::copy(starter.join(LICENSE_FILE), package.join(LICENSE_FILE)).unwrap();
    fs::write(package.join("netpbm.wasm"), STARTER_GUEST).unwrap();
    let config = ManagerConfig {
        state_path: Some(dir.join("plugins.toml")),
        ..ManagerConfig::new(
            Roots::new([], None, Some(dir.join("plugins")), None),
            Store::new(dir.join("store")),
        )
    };
    let mut manager = PluginManager::open(config).unwrap();
    let review = manager.status(STARTER_ID).unwrap().review().unwrap();
    manager.enable(&review).unwrap();
    manager
}

/// Opens `bytes` as `name` through `registry` and decodes its first page.
fn decode(registry: &mut Registry, name: &str, bytes: &[u8]) -> Result<(String, Vec<u8>), String> {
    let bytes: Arc<[u8]> = bytes.into();
    let (candidate, mut session) = registry
        .open(Some(name), || Box::new(MemorySource(Arc::clone(&bytes))))
        .map_err(|error| error.to_string())?;
    let description = session.describe().map_err(|error| error.to_string())?;
    let request = DecodeRequest {
        index: 0,
        target: DecodeTarget::Full,
    };
    let contract = OutputContract::for_request(&description, 0, request.target, u64::MAX)
        .map_err(|error| error.to_string())?;
    let mut frame = FrameBuf::new(contract);
    session
        .decode(&request, &mut frame)
        .map_err(|error| error.to_string())?;
    Ok((
        candidate.id,
        frame.finish().map_err(|error| error.to_string())?.pixels,
    ))
}

/// The helper processes this test started: `systemd-run --scope` becomes
/// the helper, or the helper starts directly, so each is a direct child
/// named after the helper. A confined
/// worker is not dumpable, so its `/proc/<pid>/exe` cannot be read.
fn workers() -> Vec<u32> {
    let parent = std::process::id().to_string();
    let mut pids: Vec<u32> = fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // `pid (comm) state ppid …`; the name may hold spaces.
            let Some((head, rest)) = stat.rsplit_once(") ") else {
                return false;
            };
            head.ends_with("(lt-wasm-worker")
                && rest.split_whitespace().nth(1) == Some(parent.as_str())
        })
        .collect();
    pids.sort_unstable();
    pids
}

/// A pipe whose write end stays open across exec, as a C library linked into
/// the reader might leave a descriptor: the read end, then the write end.
fn leaked_pipe() -> (OwnedFd, OwnedFd) {
    let mut ends = [0; 2];
    // SAFETY: `pipe2` writes two descriptors into the two-element array.
    assert_eq!(
        unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    // SAFETY: both descriptors are new and owned by nothing else.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    fcntl_setfd(&write, FdFlags::empty()).unwrap();
    (read, write)
}

/// Whether every write end of the pipe whose read end is `read` closed
/// within `timeout`. The worker is not dumpable, so its `/proc/<pid>/fd` is
/// closed to this test; a write end it still held would keep the pipe open.
fn hung_up(read: &OwnedFd, timeout: Duration) -> bool {
    let mut fds = [PollFd::new(read, PollFlags::IN)];
    let timeout = Timespec::try_from(timeout).unwrap();
    poll(&mut fds, Some(&timeout)).unwrap() == 1 && fds[0].revents().contains(PollFlags::HUP)
}

/// `/proc/<pid>/status`'s value for `field`.
fn status_field(pid: u32, field: &str) -> String {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix(field))
        .unwrap_or_else(|| panic!("no {field} for {pid}"))
        .trim()
        .to_owned()
}

/// The cgroup v2 directory process `pid` runs in.
fn cgroup(pid: u32) -> PathBuf {
    let membership = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let path = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .unwrap();
    Path::new("/sys/fs/cgroup").join(path)
}

fn cgroup_value(pid: u32, file: &str) -> String {
    fs::read_to_string(cgroup(pid).join(file))
        .unwrap()
        .trim()
        .to_owned()
}

/// `/proc/<pid>/limits`' soft and hard address-space limits.
fn address_space(pid: u32) -> (String, String) {
    let limits = fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let values: Vec<_> = limits
        .lines()
        .find_map(|line| line.strip_prefix("Max address space"))
        .unwrap()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let [soft, hard, unit] = &values[..] else {
        panic!("{values:?}");
    };
    assert_eq!(unit, "bytes");
    (soft.clone(), hard.clone())
}

/// The worker cap the SDK starter gets with the default grant, held by `bound`.
fn starter_cap(bound: WorkerBound) -> u64 {
    MemoryLimits::for_plugin(
        bound,
        std::num::NonZeroUsize::new(256 << 20).unwrap(),
        STARTER_GUEST.len() as u64,
    )
    .worker
    .get()
}

#[test]
fn an_enabled_unsigned_wasm_plugin_decodes_in_a_confined_worker_that_may_die() {
    if !scoped() {
        return;
    }
    decodes_in_a_worker_that_may_die(WorkerBound::Scope, |worker| {
        let cap = starter_cap(WorkerBound::Scope);
        let max: u64 = cgroup_value(worker, "memory.max").parse().unwrap();
        assert!(
            max <= cap && cap - max < 64 << 10,
            "memory.max {max} is the {cap}-byte cap in whole pages"
        );
        assert_eq!(cgroup_value(worker, "memory.swap.max"), "0");
        assert_ne!(cgroup(worker), cgroup(std::process::id()));
    });
}

/// #385 done when: without a user manager, the plugin decodes in a separate,
/// confined process under an address-space limit, and killing it leaves the
/// reader working.
#[test]
fn an_enabled_unsigned_wasm_plugin_decodes_in_an_address_space_limited_worker_that_may_die() {
    decodes_in_a_worker_that_may_die(WorkerBound::AddressSpace, |worker| {
        let cap = starter_cap(WorkerBound::AddressSpace).to_string();
        assert_eq!(address_space(worker), (cap.clone(), cap));
        // It shares this process's cgroup, so it goes first when that runs
        // short of memory.
        assert_eq!(
            fs::read_to_string(format!("/proc/{worker}/oom_score_adj"))
                .unwrap()
                .trim(),
            "1000"
        );
    });
}

/// Enables the SDK starter, runs it in the confined worker held by `bound`
/// beside a built-in provider, checks the worker with `held` and its
/// confinement, then kills it: the built-in still decodes, and the plugin
/// comes back in a new worker.
fn decodes_in_a_worker_that_may_die(bound: WorkerBound, held: impl Fn(u32)) {
    // Tests sharing a process would see each other's workers.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _alone = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Made after the probe, so only the worker's own launch could carry it.
    let (sentinel, leaked) = leaked_pipe();
    let dir = tempfile::tempdir().unwrap();
    let manager = enabled_starter(dir.path());
    let loader = Loader::new().with_wasm_worker(HELPER.into(), bound);
    let (running, failures) = manager.start_active(&loader, |_, _| true);
    assert!(failures.is_empty(), "{failures:?}");
    let [started] = running.plugins() else {
        panic!("one plugin runs: {running:?}");
    };
    assert_eq!(
        (started.id(), started.trust, started.isolation),
        (STARTER_ID, TrustLevel::UserWasm, Isolation::Worker)
    );
    assert_eq!(
        running.banner().as_deref(),
        Some("Unsigned plugins are running: Netpbm images (org.example.netpbm, Unsigned Wasm)"),
        "a confined plugin's banner says nothing more"
    );

    // The reader's registry: a built-in provider beside the plugin.
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(lt_png::PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    assert!(running.register_into(&mut registry).is_empty());
    let ppm = fixtures::ppm(6, 4);
    assert_eq!(
        decode(&mut registry, "page.ppm", &ppm).unwrap(),
        (STARTER_ID.to_owned(), fixtures::ppm_rgba(6, 4))
    );

    // It ran in its own process, held as asked, under seccomp.
    let [worker] = workers()[..] else {
        panic!("one helper runs: {:?}", workers());
    };
    held(worker);
    assert_eq!(status_field(worker, "Seccomp:"), "2");
    assert_eq!(status_field(worker, "NoNewPrivs:"), "1");

    // The descriptor the reader leaked did not reach the worker, which is
    // still running.
    drop(leaked);
    assert!(
        hung_up(&sentinel, Duration::from_secs(5)),
        "the worker holds a descriptor the reader left open"
    );
    assert!(
        !status_field(worker, "State:").starts_with('Z'),
        "the worker died before the check"
    );

    // Killing the worker leaves this process and the built-in working, and
    // the plugin comes back in a new worker.
    // SAFETY: `kill` takes no pointers; the pid is this test's own child.
    assert_eq!(
        unsafe { libc::kill(i32::try_from(worker).unwrap(), libc::SIGKILL) },
        0
    );
    let (provider, _) = decode(&mut registry, "page.png", &fixtures::png(2, 2)).unwrap();
    assert_eq!(provider, "org.leafturn.png");
    let deadline = Instant::now() + Duration::from_secs(30);
    let decoded = loop {
        match decode(&mut registry, "page.ppm", &ppm) {
            Ok(decoded) => break decoded,
            Err(error) if Instant::now() < deadline => {
                eprintln!("waiting for the replacement worker: {error}");
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("the plugin never came back: {error}"),
        }
    };
    assert_eq!(decoded, (STARTER_ID.to_owned(), fixtures::ppm_rgba(6, 4)));
    let [replacement] = workers()[..] else {
        panic!("one helper runs: {:?}", workers());
    };
    assert_ne!(replacement, worker);
    held(replacement);
    assert_eq!(status_field(replacement, "Seccomp:"), "2");
}
