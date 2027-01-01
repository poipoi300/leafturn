//! PLAN §6.7 conformance for the native-worker executor, plus its cutoffs,
//! restarts and confinement.
use std::sync::Arc;
use std::time::{Duration, Instant};

use conformance::fixtures;
use lt_fault::Mode;
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, Limit, ProviderError, Region,
};
#[cfg(target_os = "linux")]
use lt_format_host::conformance::list_all;
use lt_format_host::conformance::{decode, frame_hash, probe_is_pure};
use lt_format_host::source::{FileSource, Medium, MemorySource};
use lt_format_host::worker::{DeadlineKill, WorkerProvider, WorkerSpec};
use lt_png::PngProvider;

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

/// The stored pixel hash the Wasm suite pins for the same fixture.
const STORED: &str = "63b5558970c601a7cf24d385a4a7c5d061a7866411b72ed775d18ebb240105eb";

fn spec(program: &str) -> WorkerSpec {
    let mut spec = WorkerSpec::new(program.into());
    spec.backoff = vec![BACKOFF; 3];
    #[cfg(windows)]
    {
        spec.confine = false;
    }
    spec
}

fn png_worker() -> WorkerProvider {
    WorkerProvider::start(spec(env!("CARGO_BIN_EXE_png-worker"))).unwrap()
}

fn fault_worker(adjust: impl FnOnce(&mut WorkerSpec)) -> WorkerProvider {
    let mut spec = spec(env!("CARGO_BIN_EXE_fault-worker"));
    adjust(&mut spec);
    WorkerProvider::start(spec).unwrap()
}

fn memory(bytes: Vec<u8>) -> Box<dyn ByteSource> {
    Box::new(MemorySource(bytes.into()))
}

fn file(bytes: &[u8]) -> (tempfile::NamedTempFile, Box<dyn ByteSource>) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file, bytes).unwrap();
    let source = Box::new(FileSource::open(file.path()).unwrap());
    (file, source)
}

fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Long enough that a call made right after a failure lands inside it.
const BACKOFF: Duration = Duration::from_millis(250);

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "worker did not restart");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_replacement(worker: &WorkerProvider) {
    wait_until(|| !worker.restart_pending().unwrap());
}

#[test]
fn the_png_worker_matches_the_stored_hash_from_a_descriptor_and_a_spool() {
    let mut worker = png_worker();
    let png = fixtures::png(300, 200);
    let (_file, source) = file(&png);
    let from_fd = decode(&mut worker, source, FULL, u64::MAX).unwrap();
    let spooled = decode(&mut worker, memory(png), FULL, u64::MAX).unwrap();
    assert_eq!(hex(frame_hash(&from_fd)), STORED);
    assert_eq!(spooled, from_fd);
    assert_eq!(worker.info(), PngProvider::default().info());
}

#[test]
fn the_png_worker_matches_builtin_regions_and_probes_purely() {
    let mut worker = png_worker();
    let png = fixtures::png(640, 480);
    let request = DecodeRequest {
        index: 0,
        target: DecodeTarget::Region(Region {
            x: 100,
            y: 50,
            width: 512,
            height: 256,
        }),
    };
    let builtin = decode(
        &mut PngProvider::default(),
        memory(png.clone()),
        request,
        u64::MAX,
    )
    .unwrap();
    assert_eq!(
        decode(&mut worker, memory(png.clone()), request, u64::MAX).unwrap(),
        builtin
    );
    assert_eq!(
        probe_is_pure(&mut worker, &png[..64], None).unwrap().score,
        100
    );
    let truncated = png[..png.len() - 30].to_vec();
    assert_eq!(
        decode(&mut worker, memory(truncated), FULL, u64::MAX).err(),
        Some(ProviderError::Truncated)
    );
}

#[test]
#[cfg(target_os = "linux")]
fn workers_confine_themselves_with_landlock_and_seccomp() {
    let confinement = png_worker().stats().confinement;
    assert!(confinement.no_new_privs, "{confinement:?}");
    assert!(confinement.seccomp, "{confinement:?}");
    assert!(confinement.landlock_abi >= 1, "{confinement:?}");
    let mut spec = spec(env!("CARGO_BIN_EXE_png-worker"));
    spec.confine = false;
    assert_eq!(
        WorkerProvider::start(spec).unwrap().stats().confinement,
        Default::default()
    );
}

#[test]
fn a_hung_worker_is_killed_at_its_deadline_and_the_host_carries_on() {
    let deadline = Duration::from_millis(200);
    let mut worker = fault_worker(|spec| spec.deadlines.decode = deadline);
    let pid = worker.pid().unwrap();
    assert_eq!(
        decode(&mut worker, memory(Mode::Loop.source()), FULL, u64::MAX).err(),
        Some(ProviderError::LimitExceeded(Limit::Deadline))
    );
    assert_eq!(
        worker.probe(&Mode::Tile.source(), None),
        Err(ProviderError::WorkerGone),
        "inside the backoff"
    );
    assert_deadline_kill(&worker, deadline, Duration::from_millis(250));
    wait_for_replacement(&worker);
    assert_eq!(worker.probe(&Mode::Tile.source(), None).unwrap().score, 100);
    let stats = worker.stats();
    assert_eq!(
        (stats.deadline_kills, stats.failures, stats.spawns),
        (1, 1, 2)
    );
    assert_ne!(
        worker.pid(),
        Some(pid),
        "a fresh process serves the next call"
    );
    #[cfg(target_os = "linux")]
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "the hung process was reaped"
    );
}

fn assert_deadline_kill(
    worker: &WorkerProvider,
    deadline: Duration,
    slack: Duration,
) -> DeadlineKill {
    let cutoff = worker.stats().last_deadline_kill.expect("supervisor kill");
    assert_eq!(cutoff.deadline - cutoff.started_at, deadline, "{cutoff:?}");
    assert!(cutoff.observed_at >= cutoff.deadline, "{cutoff:?}");
    assert!(cutoff.kill_returned_at >= cutoff.observed_at, "{cutoff:?}");
    assert!(
        cutoff.kill_returned_at - cutoff.deadline <= slack,
        "{cutoff:?} exceeded {slack:?} of slack"
    );
    cutoff
}

#[test]
fn a_hung_decode_is_cut_off_before_the_worker_respawns() {
    let deadline = Duration::from_millis(100);
    let mut worker = fault_worker(|spec| {
        spec.deadlines.decode = deadline;
        spec.backoff = vec![Duration::ZERO; 3];
    });
    assert_eq!(worker.stats().last_deadline_kill, None);
    let mut survivor = worker.open(memory(Mode::Tile.source())).unwrap();
    let before = survivor.describe().unwrap();

    assert_eq!(
        decode(&mut worker, memory(Mode::Loop.source()), FULL, u64::MAX).err(),
        Some(ProviderError::LimitExceeded(Limit::Deadline))
    );
    let cutoff = assert_deadline_kill(&worker, deadline, Duration::from_millis(300));
    assert_eq!(worker.stats().deadline_kills, 1);
    wait_for_replacement(&worker);
    assert_eq!(survivor.describe().unwrap(), before);
    assert_eq!(worker.stats().spawns, 2);
    assert_eq!(worker.stats().last_deadline_kill, Some(cutoff));
}

#[test]
fn a_session_decodes_after_a_hung_probe_kills_its_worker() {
    let deadline = Duration::from_millis(100);
    let mut worker = fault_worker(|spec| {
        spec.deadlines.probe = deadline;
        spec.backoff = vec![Duration::ZERO; 3];
    });
    let mut survivor = worker.open(memory(Mode::Tile.source())).unwrap();
    let before = survivor.describe().unwrap();

    assert_eq!(
        worker.probe(&Mode::ProbeLoop.source(), None),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    assert_deadline_kill(&worker, deadline, Duration::from_millis(300));
    wait_for_replacement(&worker);

    let contract =
        lt_format_api::OutputContract::for_request(&before, 0, DecodeTarget::Full, u64::MAX)
            .unwrap();
    let mut frame = lt_format_api::FrameBuf::new(contract);
    survivor.decode(&FULL, &mut frame).unwrap();
    assert_eq!(frame.finish().unwrap().pixels[..4], lt_fault::pixel(0, 0));
    assert_eq!(worker.stats().spawns, 2);
}

#[test]
fn a_crash_restarts_the_worker_and_open_sessions_reopen_without_host_state_loss() {
    let mut worker = fault_worker(|_| {});
    let (backing, source) = file(&Mode::Tile.source());
    let mut survivor = worker.open(source).unwrap();
    backing.close().unwrap();
    let before = survivor.describe().unwrap();
    assert_eq!(
        decode(&mut worker, memory(Mode::Crash.source()), FULL, u64::MAX).err(),
        Some(ProviderError::WorkerGone)
    );
    assert_eq!(worker.stats().last_deadline_kill, None);
    wait_for_replacement(&worker);
    assert_eq!(
        survivor.describe().unwrap(),
        before,
        "the session reopened on the new worker"
    );
    let contract =
        lt_format_api::OutputContract::for_request(&before, 0, DecodeTarget::Full, u64::MAX)
            .unwrap();
    let mut frame = lt_format_api::FrameBuf::new(contract);
    survivor.decode(&FULL, &mut frame).unwrap();
    assert_eq!(frame.finish().unwrap().pixels[..4], lt_fault::pixel(0, 0));
    assert_eq!(worker.stats().spawns, 2);
}

fn restart_gate() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        use std::path::PathBuf;
        use std::process::Command;

        // Only these temporary markers are meant to be writable by the worker's
        // Restricted Code SID. The other conformance fixtures retain their ACLs.
        let icacls = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows system root"))
            .join("System32")
            .join("icacls.exe");
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = Command::new(icacls)
            .arg(dir.path())
            .args(["/grant", "*S-1-5-12:(OI)(CI)M"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .expect("grant access to the restart gate");
        assert!(
            output.status.success(),
            "could not grant access to the restart gate: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    dir
}

/// A fault worker whose replacements wait on, or fail through, files in `gate`.
fn gated_fault_worker(
    gate: &std::path::Path,
    adjust: impl FnOnce(&mut WorkerSpec),
) -> WorkerProvider {
    fault_worker(|spec| {
        spec.confine = false;
        spec.env.push((
            "LT_FAULT_WORKER_RESTART_GATE".into(),
            gate.as_os_str().to_owned(),
        ));
        adjust(spec);
    })
}

#[test]
fn a_probe_fails_fast_while_the_replacement_is_waiting_to_send_hello() {
    let gate = restart_gate();
    std::fs::write(gate.path().join("fail-next"), []).unwrap();
    let mut worker = gated_fault_worker(gate.path(), |spec| spec.spool_bytes = 256);
    let mut survivor = worker.open(memory(Mode::Tile.source())).unwrap();
    let before = survivor.describe().unwrap();
    assert_eq!(
        decode(&mut worker, memory(Mode::Crash.source()), FULL, u64::MAX).err(),
        Some(ProviderError::WorkerGone)
    );
    // One replacement fails before its hello. The next starts even though
    // no provider call has been made since the crash.
    wait_until(|| gate.path().join("starting").is_file());
    assert!(worker.restart_pending().unwrap());
    assert_eq!(worker.stats().failures, 2);
    let start = Instant::now();
    assert_eq!(
        worker.probe(&Mode::Tile.source(), None),
        Err(ProviderError::WorkerGone)
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    let backing = tempfile::NamedTempFile::new().unwrap();
    let medium = Medium::new(|_| Ok(Arc::new(vec![0; 512])));
    let routed = FileSource::open_through(backing.path(), Some(&medium)).unwrap();
    // A spool would exceed the cap. Recovery fails before touching the medium.
    assert_eq!(
        worker.open(Box::new(routed)).err(),
        Some(ProviderError::WorkerGone)
    );
    std::fs::write(gate.path().join("release"), []).unwrap();
    wait_for_replacement(&worker);
    assert_eq!(survivor.describe().unwrap(), before);
    assert_eq!(worker.stats().spawns, 3);
}

#[test]
fn a_replacement_that_fails_after_the_last_backoff_disables_the_worker() {
    let gate = restart_gate();
    std::fs::write(gate.path().join("fail-next"), []).unwrap();
    let mut worker = gated_fault_worker(gate.path(), |spec| spec.backoff = vec![Duration::ZERO]);
    assert_eq!(
        decode(&mut worker, memory(Mode::Crash.source()), FULL, u64::MAX).err(),
        Some(ProviderError::WorkerGone)
    );
    wait_until(|| worker.stats().disabled);
    assert!(
        !gate.path().join("fail-next").exists(),
        "the replacement ran"
    );
    assert_eq!(worker.stats().failures, 2);
    assert_eq!(worker.restart_pending(), Err(ProviderError::WorkerGone));
    assert_eq!(
        worker.probe(&Mode::Tile.source(), None),
        Err(ProviderError::WorkerGone)
    );
}

#[test]
fn dropping_the_provider_cancels_its_pending_restart() {
    let gate = restart_gate();
    let mut worker = gated_fault_worker(gate.path(), |spec| spec.backoff = vec![BACKOFF]);
    assert_eq!(
        decode(&mut worker, memory(Mode::Crash.source()), FULL, u64::MAX).err(),
        Some(ProviderError::WorkerGone)
    );
    assert!(worker.restart_pending().unwrap());
    drop(worker);
    // Well past the backoff plus a spawn on a loaded machine.
    std::thread::sleep(BACKOFF * 8);
    // A replacement would have announced itself before its hello.
    let started = gate.path().join("starting").exists();
    std::fs::write(gate.path().join("release"), []).unwrap();
    assert!(!started, "a replacement started for a dropped provider");
}

#[test]
#[cfg(target_os = "linux")]
fn an_externally_killed_worker_is_replaced_too() {
    let mut worker = fault_worker(|_| {});
    let pid = worker.pid().unwrap();
    std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(
        worker.probe(&Mode::Tile.source(), None),
        Err(ProviderError::WorkerGone)
    );
    wait_for_replacement(&worker);
    assert_eq!(worker.probe(&Mode::Tile.source(), None).unwrap().score, 100);
}

#[test]
fn repeated_failures_disable_the_worker_for_the_session() {
    let mut worker = fault_worker(|spec| spec.backoff = vec![Duration::ZERO; 3]);
    for attempt in 0..4 {
        assert_eq!(
            decode(&mut worker, memory(Mode::Crash.source()), FULL, u64::MAX).err(),
            Some(ProviderError::WorkerGone)
        );
        if attempt < 3 {
            wait_for_replacement(&worker);
        }
    }
    let stats = worker.stats();
    assert!(stats.disabled, "{stats:?}");
    assert_eq!(stats.spawns, 4);
    assert_eq!(worker.restart_pending(), Err(ProviderError::WorkerGone));
    assert_eq!(
        worker.probe(&Mode::Tile.source(), None),
        Err(ProviderError::WorkerGone)
    );
}

#[test]
#[cfg(any(target_os = "linux", windows))]
fn a_worker_over_its_memory_cap_dies_and_is_replaced() {
    let mut worker = fault_worker(|spec| spec.memory_bytes = Some(512 << 20));
    assert_eq!(
        decode(&mut worker, memory(Mode::Alloc.source()), FULL, u64::MAX).err(),
        Some(ProviderError::WorkerGone)
    );
    assert!(
        worker.stats().stderr_tail.contains("memory allocation"),
        "{:?}",
        worker.stats().stderr_tail
    );
    wait_for_replacement(&worker);
    assert_eq!(worker.probe(&Mode::Tile.source(), None).unwrap().score, 100);
}

#[test]
fn invalid_output_is_rejected_without_killing_the_worker() {
    let mut worker = fault_worker(|_| {});
    for (mode, expected) in [
        (Mode::BadStride, "whole number"),
        (Mode::Oversize, "does not satisfy"),
        (Mode::PastEnd, "outside"),
        (Mode::NoCommit, "without commit"),
    ] {
        match decode(&mut worker, memory(mode.source()), FULL, u64::MAX) {
            Err(ProviderError::OutputRejected(message)) => {
                assert!(message.contains(expected), "{mode:?}: {message}")
            }
            other => panic!("{mode:?}: {other:?}"),
        }
    }
    assert_eq!(worker.stats().spawns, 1);
    let tile = decode(&mut worker, memory(Mode::Tile.source()), FULL, u64::MAX).unwrap();
    assert_eq!(tile.pixels[..4], lt_fault::pixel(0, 0));
}

#[test]
fn output_larger_than_the_arena_is_a_limit_error() {
    let mut worker = fault_worker(|spec| spec.arena_bytes = 4096);
    assert_eq!(
        decode(&mut worker, memory(Mode::Tile.source()), FULL, u64::MAX).err(),
        Some(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
}

#[cfg(target_os = "linux")]
fn resident_kib(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with("VmRSS:"))
        .unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
#[cfg(target_os = "linux")]
fn a_ten_thousand_entry_listing_pages_without_worker_memory_growth() {
    let mut worker = fault_worker(|_| {});
    let pid = worker.pid().unwrap();
    list_all(&mut worker, memory(Mode::List.source()), 256).unwrap();
    let after_one = resident_kib(pid);
    let listing = list_all(&mut worker, memory(Mode::List.source()), 256).unwrap();
    assert_eq!(
        (listing.entries, listing.largest_page),
        (lt_fault::ENTRIES, 256)
    );
    let growth = resident_kib(pid).saturating_sub(after_one);
    assert!(
        growth < 1024,
        "worker grew by {growth} KiB across a second full listing"
    );
}

#[test]
fn a_source_spooled_past_its_limit_is_refused() {
    let mut worker = fault_worker(|spec| spec.spool_bytes = 4);
    assert_eq!(
        worker.open(memory(Mode::Tile.source())).err(),
        Some(ProviderError::LimitExceeded(Limit::ReadBytes))
    );
}

#[test]
fn untrusted_pages_and_descriptions_are_checked_at_the_boundary() {
    let mut worker = fault_worker(|_| {});
    let mut listing = worker.open(memory(Mode::BadList.source())).unwrap();
    assert_eq!(
        listing.list(4, 2),
        Err(ProviderError::LimitExceeded(Limit::Entries))
    );
    let mut described = worker.open(memory(Mode::BadDescribe.source())).unwrap();
    assert!(
        matches!(described.describe(), Err(ProviderError::OutputRejected(message)) if message.contains("orientation 9"))
    );
}

#[test]
fn a_worker_outlives_the_thread_that_started_it() {
    // PR_SET_PDEATHSIG follows the forking thread, so workers fork from a
    // process-lifetime spawner thread instead of the caller's.
    let mut worker = std::thread::spawn(|| fault_worker(|_| {})).join().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(worker.probe(&Mode::Tile.source(), None).unwrap().score, 100);
    assert_eq!(worker.stats().spawns, 1);
}

#[test]
#[cfg(unix)]
fn writable_source_descriptors_are_refused() {
    struct Writable(std::fs::File);
    impl ByteSource for Writable {
        fn len(&self) -> Option<u64> {
            Some(0)
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, lt_format_api::ReadError> {
            Ok(0)
        }
        fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
            Some(std::os::fd::AsFd::as_fd(&self.0))
        }
    }
    let file = tempfile::tempfile().unwrap();
    let error = fault_worker(|_| {}).open(Box::new(Writable(file))).err();
    assert_eq!(
        error,
        Some(ProviderError::DependencyMissing(
            "source descriptor is writable".into()
        ))
    );
}

#[test]
fn the_hello_runs_under_the_start_deadline_not_the_probe_deadline() {
    let mut spec = spec(env!("CARGO_BIN_EXE_fault-worker"));
    spec.deadlines.probe = Duration::from_nanos(1);
    assert!(
        WorkerProvider::start(spec.clone()).is_ok(),
        "provider initialisation may outlast a probe"
    );
    spec.deadlines.start = Duration::from_nanos(1);
    assert!(matches!(
        WorkerProvider::start(spec),
        Err(lt_format_host::worker::StartError::Hello(
            lt_format_api::wire::WireError::Timeout,
            _
        ))
    ));
}

#[cfg(windows)]
#[test]
fn requiring_os_confinement_refuses_a_process_isolation_launch() {
    let spec = WorkerSpec::new(env!("CARGO_BIN_EXE_png-worker").into());
    assert!(matches!(
        WorkerProvider::start(spec),
        Err(lt_format_host::worker::StartError::ConfinementUnavailable)
    ));
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn an_ungranted_file_operation_is_denied_before_the_hello() {
    let bytes = fixtures::png(300, 200);
    let (fixture, source) = file(&bytes);
    let mut spec = spec(env!("CARGO_BIN_EXE_png-worker"));
    spec.env.push((
        "LT_TEST_UNGRANTED_FILE".into(),
        fixture.path().as_os_str().into(),
    ));
    let mut worker = WorkerProvider::start(spec).unwrap();
    let frame = decode(&mut worker, source, FULL, u64::MAX).unwrap();
    assert_eq!(hex(frame_hash(&frame)), STORED);
}

#[cfg(windows)]
#[test]
fn a_loose_reader_page_keeps_its_file_handle() {
    use lt_format_host::book::Book;
    use lt_format_host::registry::{Executor, Registration, Registry};

    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("image.png");
    std::fs::write(&path, fixtures::png(300, 200)).unwrap();
    let mut spec = spec(env!("CARGO_BIN_EXE_png-worker"));
    spec.spool_bytes = 0;
    let mut stills = Registry::default();
    stills
        .register(Registration {
            provider: Box::new(WorkerProvider::start(spec).unwrap()),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    let mut book = Book::open(&path, &mut Registry::default(), stills).unwrap();
    assert_eq!(hex(frame_hash(&book.decode(0).unwrap().frame)), STORED);
}
