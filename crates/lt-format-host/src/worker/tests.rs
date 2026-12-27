use lt_format_api::{AlphaMode, DecodeTarget, FrameBuf, OutputContract, PixelFormat};

use super::*;
use crate::source::MemorySource;

fn pixels<'a>(arena: &'a [u8]) -> impl FnOnce(Range<usize>) -> Option<Cow<'a, [u8]>> {
    move |range| arena.get(range).map(Cow::Borrowed)
}

fn shape(width: u32, height: u32) -> FrameShape {
    FrameShape {
        width,
        height,
        format: PixelFormat::Gray8,
        alpha: AlphaMode::Opaque,
    }
}

fn buf(width: u32, height: u32) -> FrameBuf {
    let description = Description {
        width,
        height,
        format: PixelFormat::Gray8,
        alpha: AlphaMode::Opaque,
        frames: Vec::new(),
        plays: lt_format_api::PlayCount::ONCE,
        page_count: 0,
        orientation: 0,
        icc_profile: None,
        color: lt_format_api::ColorInfo::default(),
        modes: lt_format_api::DecodeModes {
            full: true,
            scaled: false,
            region: false,
        },
        vector: false,
        peak_working_set: 0,
    };
    FrameBuf::new(
        OutputContract::for_request(&description, 0, DecodeTarget::Full, u64::MAX).unwrap(),
    )
}

#[test]
fn output_copies_rows_from_the_arena_through_the_sink() {
    let arena: Vec<u8> = (0..16).collect();
    let mut sink = buf(4, 2);
    let mut output = Output::default();
    assert_eq!(
        output.reserve(Some(&mut sink), &shape(4, 2), arena.len()),
        Some(Ok(()))
    );
    assert_eq!(
        output.write_rows(Some(&mut sink), 1, 4, pixels(&arena)),
        Some(Ok(()))
    );
    assert_eq!(
        output.write_rows(Some(&mut sink), 0, 4, pixels(&arena)),
        Some(Ok(()))
    );
    assert_eq!(output.commit(Some(&mut sink)), Some(Ok(())));
    assert_eq!(sink.finish().unwrap().pixels, [0, 1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn output_rejections_are_sticky_and_bounded_by_the_arena() {
    let arena = vec![0; 8];
    let mut sink = buf(4, 4);
    let mut output = Output::default();
    assert_eq!(
        output.reserve(Some(&mut sink), &shape(4, 4), arena.len()),
        Some(Err(ProviderError::LimitExceeded(Limit::OutputBytes))),
        "a frame larger than the arena is refused before the sink sees it"
    );
    assert!(matches!(
        output.commit(Some(&mut sink)),
        Some(Err(ProviderError::LimitExceeded(_)))
    ));

    let mut sink = buf(4, 2);
    let mut output = Output::default();
    output.reserve(Some(&mut sink), &shape(4, 2), arena.len());
    let past = output.write_rows(Some(&mut sink), 2, 4, pixels(&arena));
    assert!(
        matches!(past, Some(Err(ProviderError::OutputRejected(message))) if message.contains("shared arena"))
    );
    assert!(
        output
            .write_rows(Some(&mut sink), 0, 8, pixels(&arena))
            .unwrap()
            .is_err(),
        "sticky"
    );
    assert!(
        output
            .reserve(Some(&mut sink), &shape(4, 2), arena.len())
            .unwrap()
            .is_err(),
        "sticky"
    );
    let overflow = Output {
        row_bytes: Some(u64::MAX),
        ..Output::default()
    }
    .write_rows(Some(&mut buf(1, 1)), 2, 1, pixels(&arena));
    assert!(matches!(
        overflow,
        Some(Err(ProviderError::OutputRejected(_)))
    ));
}

/// A sink that fails the test if the supervisor consults it.
struct Untouchable;

impl FrameSink for Untouchable {
    fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
        panic!("reserve reached the sink")
    }
    fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
        panic!("a write without a reservation reached the sink")
    }
    fn commit(&mut self) -> Result<(), ProviderError> {
        panic!("commit reached the sink")
    }
}

#[test]
fn a_write_without_a_reservation_is_rejected_before_the_sink() {
    let mut output = Output::default();
    let rejected = output.write_rows(Some(&mut Untouchable), 0, 1, pixels(&[0]));
    assert!(
        matches!(rejected, Some(Err(ProviderError::OutputRejected(message))) if message.contains("outside a reservation"))
    );
    assert!(
        output.commit(Some(&mut Untouchable)).unwrap().is_err(),
        "the rejection is sticky"
    );
}

#[test]
fn sink_calls_outside_a_decode_have_no_sink() {
    assert_eq!(Output::default().reserve(None, &shape(1, 1), 1), None);
    assert_eq!(Output::default().write_rows(None, 0, 1, pixels(&[0])), None);
    assert_eq!(Output::default().commit(None), None);
}

#[test]
#[cfg(target_os = "linux")]
fn confinement_needs_the_report_and_the_kernel_to_agree() {
    let full = Confinement {
        no_new_privs: true,
        landlock_abi: 9,
        seccomp: true,
    };
    assert!(confinement_holds(&full, true));
    assert!(
        !confinement_holds(&full, false),
        "the kernel must confirm the report"
    );
    let inherited = Confinement {
        seccomp: false,
        ..full
    };
    assert!(
        !confinement_holds(&inherited, true),
        "an inherited filter is not the worker's own"
    );
    assert!(!confinement_holds(
        &Confinement {
            landlock_abi: 0,
            ..full
        },
        true
    ));
    assert!(!confinement_holds(
        &Confinement {
            no_new_privs: false,
            ..full
        },
        true
    ));
}

#[test]
fn spooled_sources_are_sealed_copies() {
    let bytes: Vec<u8> = (0..=255).cycle().take(3 << 20).collect();
    let fd = spool(&MemorySource(bytes.clone().into()), 4 << 20).unwrap();
    let mut file = std::fs::File::from(fd);
    std::io::Seek::rewind(&mut file).unwrap();
    let mut copy = Vec::new();
    file.read_to_end(&mut copy).unwrap();
    assert_eq!(copy, bytes);
    assert!(
        std::io::Write::write_all(&mut file, b"x").is_err(),
        "sealed against writes"
    );
    assert_eq!(
        spool(&MemorySource(bytes.into()), 1 << 20).err(),
        Some(ProviderError::LimitExceeded(Limit::ReadBytes))
    );
}

#[test]
fn the_default_spec_follows_the_plan() {
    let spec = WorkerSpec::new("worker".into());
    assert_eq!(spec.backoff, [100, 400, 1600].map(Duration::from_millis));
    assert!(spec.confine);
    assert!(
        !spec.large_sources,
        "a worker stages large sources unless trusted not to"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn workers_that_never_say_hello_fail_to_start_with_their_stderr() {
    let missing = WorkerProvider::start(WorkerSpec::new("/nonexistent/worker".into()));
    assert!(matches!(missing, Err(StartError::Spawn(_))));
    let mut spec = WorkerSpec::new("/bin/sh".into());
    spec.memory_bytes = None;
    let silent = WorkerProvider::start(spec);
    match silent {
        Err(StartError::Hello(WireError::Closed, _)) => {}
        other => panic!("{other:?}"),
    }
}

/// A worker that hangs up before its hello and then says why on stderr, as
/// a helper whose payload fails to load does, is given the time to say it.
#[test]
#[cfg(target_os = "linux")]
fn a_worker_that_hangs_up_before_its_hello_has_its_reason_kept() {
    let mut spec = WorkerSpec::new("/bin/sh".into());
    spec.memory_bytes = None;
    spec.args = vec![
        "-c".into(),
        format!("exec {WORKER_FD}>&-; sleep 0.1; echo 'compile failed' >&2").into(),
    ];
    match WorkerProvider::start(spec) {
        Err(StartError::Hello(WireError::Closed, stderr)) => assert_eq!(stderr, "compile failed\n"),
        other => panic!("{other:?}"),
    }
}

/// A supervisor with no worker, as it is while a replacement starts.
fn idle_supervisor() -> Arc<Mutex<Supervisor>> {
    Arc::new_cyclic(|owner| {
        Mutex::new(Supervisor {
            owner: owner.clone(),
            cancel_recovery: None,
            spec: WorkerSpec::new("worker".into()),
            #[cfg(target_os = "linux")]
            launch: WorkerLaunch::Bundled,
            process: None,
            id: "worker".into(),
            expected_info: None,
            generation: 0,
            next_session: 0,
            stats: WorkerStats::default(),
        })
    })
}

/// Polls `restart_pending` the way callers do, failing the test if it never settles.
fn settled_restart(shared: &Mutex<Supervisor>) -> Result<bool, ProviderError> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match lock(shared).restart_pending() {
            Ok(true) => {}
            settled => return settled,
        }
        assert!(Instant::now() < deadline, "restart_pending never settled");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Waits for the recovery thread to finish, which drops its handle on the supervisor.
fn join_recovery(shared: &Arc<Mutex<Supervisor>>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Arc::weak_count(shared) > 1 {
        assert!(
            Instant::now() < deadline,
            "the recovery thread never finished"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_panicking_recovery_disables_the_worker() {
    let shared = idle_supervisor();
    lock(&shared).spawn_recovery(|_| panic!("injected recovery panic {}", 339));
    assert_eq!(settled_restart(&shared), Err(ProviderError::WorkerGone));
    let supervisor = lock(&shared);
    assert!(supervisor.stats.disabled);
    assert!(supervisor.cancel_recovery.is_none());
    assert_eq!(
        supervisor.stats.stderr_tail,
        "worker recovery panicked: injected recovery panic 339"
    );
}

#[test]
fn a_recovery_that_panics_holding_the_lock_disables_the_worker() {
    let shared = idle_supervisor();
    let owner = Arc::downgrade(&shared);
    lock(&shared).spawn_recovery(move |_| {
        let shared = owner.upgrade().expect("the test holds the supervisor");
        let _held = lock(&shared);
        panic!("injected while locked");
    });
    assert_eq!(settled_restart(&shared), Err(ProviderError::WorkerGone));
    assert_eq!(
        lock(&shared).stats.stderr_tail,
        "worker recovery panicked: injected while locked"
    );
}

#[test]
fn a_recovery_that_returns_leaves_the_worker_enabled() {
    let shared = idle_supervisor();
    lock(&shared).spawn_recovery(|_| {});
    join_recovery(&shared);
    assert_eq!(lock(&shared).restart_pending(), Ok(true));
    assert!(!lock(&shared).stats.disabled);
}

#[test]
fn a_panic_after_a_worker_was_installed_leaves_it_enabled() {
    let shared = idle_supervisor();
    let owner = Arc::downgrade(&shared);
    lock(&shared).spawn_recovery(move |_| {
        let shared = owner.upgrade().expect("the test holds the supervisor");
        // What `replace_worker` does when it installs a worker.
        lock(&shared).generation += 1;
        panic!("injected after the install");
    });
    join_recovery(&shared);
    let supervisor = lock(&shared);
    assert!(!supervisor.stats.disabled);
    assert!(supervisor.cancel_recovery.is_some());
}

#[test]
fn panic_messages_read_text_payloads() {
    assert_eq!(panic_message(&"static"), "static");
    assert_eq!(panic_message(&String::from("formatted")), "formatted");
    assert_eq!(panic_message(&339_u32), "non-text panic payload");
}

/// Every Linux worker launch, the confined Wasm worker's included (#383),
/// starts with stdio and its channel and none of the descriptors the host
/// left open without close-on-exec.
#[test]
#[cfg(target_os = "linux")]
fn a_worker_inherits_only_stdio_and_its_channel() {
    use std::io::Write as _;
    use std::os::fd::{FromRawFd as _, OwnedFd};

    use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_setfd};

    const NAME: &str = "worker::tests::a_worker_inherits_only_stdio_and_its_channel";
    const CHILD: &str = "LEAFTURN_TEST_INHERITED_DESCRIPTORS";
    if std::env::var_os(CHILD).is_some() {
        // The worker side: say it is ready, then hold still until the host
        // closes the channel, so the host lists a settled descriptor table.
        // SAFETY: the host placed the channel on WORKER_FD; this adopts it once.
        let mut channel = UnixStream::from(unsafe { OwnedFd::from_raw_fd(WORKER_FD) });
        channel.write_all(b"r").unwrap();
        let _ = channel.read(&mut [0]);
        return;
    }

    // As a C library linked into the reader would leave it.
    let leaked = fcntl_dupfd_cloexec(File::open("/dev/null").unwrap(), 100).unwrap();
    fcntl_setfd(&leaked, FdFlags::empty()).unwrap();
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let child = ChildProcess::spawn_with(
        &std::env::current_exe().unwrap(),
        &["--exact".into(), NAME.into()],
        &theirs,
        None,
        &[],
        &[(CHILD.into(), "1".into())],
    )
    .unwrap();
    drop(theirs);
    ours.set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut ready = [0];
    if let Err(error) = ours.read_exact(&mut ready) {
        panic!(
            "the worker never said it was ready: {error}\n{}",
            child.stop()
        );
    }

    let mut held: Vec<i32> = std::fs::read_dir(format!("/proc/{}/fd", child.child.id()))
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_str()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    held.sort_unstable();
    drop(ours);
    let stderr = child.retire();
    assert_eq!(held, [0, 1, 2, WORKER_FD], "{stderr}");
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[test]
fn a_spawner_thread_that_fails_to_start_is_an_error_and_the_next_spawn_retries() {
    let spawner = Spawner::new();
    // No address space holds a 4 EiB stack, so the thread cannot start.
    let failed = spawner.spawn(
        Command::new("true"),
        std::thread::Builder::new().stack_size(1 << 62),
    );
    assert!(failed.is_err());
    let mut child = spawner
        .spawn(Command::new("true"), std::thread::Builder::new())
        .unwrap();
    assert!(child.wait().unwrap().success());
}
