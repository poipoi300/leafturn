//! Headless round trips through the real script worker.
#![cfg(unix)]

use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use lt_command::{Argument, CommandId, Direction, ScriptEvent};
use lt_script::{
    Batch, Book, Call, CancelToken, Coordinator, Grant, Limits, LoadError, Operation, Outcome,
    Page, Refusal, Scalar, ScriptError, ScriptHost, ScriptWorker, Setting, Snapshot, Trigger,
    ViewPage, WorkerLoadError,
};

const TIME: Duration = Duration::from_secs(3);
const CHECK_REQUEST: &[u8] =
    br#"{"version":1,"body":{"Check":{"stem":"Sample","source":"return"}}}"#;

fn worker() -> ScriptWorker {
    ScriptWorker::new(env!("CARGO_BIN_EXE_lt-script-worker")).unwrap()
}

#[derive(Default)]
struct Reader {
    snapshot: Snapshot,
    snapshots: Cell<usize>,
    batches: Vec<Batch>,
}

impl Coordinator for Reader {
    fn snapshot(&self) -> Snapshot {
        self.snapshots.set(self.snapshots.get() + 1);
        self.snapshot.clone()
    }

    fn commit(&mut self, batch: Batch) -> Vec<Call> {
        self.batches.push(batch);
        vec![Call::new(Trigger::Event(ScriptEvent::PageChanged))]
    }
}

fn call(stem: &str) -> Call {
    Call::new(Trigger::Command(stem.to_owned()))
}

#[test]
fn a_worker_exits_unsuccessfully_if_its_reply_cannot_be_written() {
    let mut program = Command::new(env!("CARGO_BIN_EXE_lt-script-worker"));
    program
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(coverage)]
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        program.env("LLVM_PROFILE_FILE", profile);
    }
    let mut child = program.spawn().unwrap();
    drop(child.stdout.take().unwrap());
    {
        let mut input = child.stdin.take().unwrap();
        input.write_all(CHECK_REQUEST).unwrap();
    }
    assert!(!child.wait().unwrap().success());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_worker_confines_itself_before_receiving_a_request() {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::time::Instant;

    let filter_count = |status: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix("Seccomp_filters:\t"))
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    let inherited_filters =
        filter_count(&std::fs::read_to_string("/proc/thread-self/status").unwrap());
    let (mut observer, inherited) = UnixStream::pair().unwrap();
    observer.set_read_timeout(Some(TIME)).unwrap();
    let inherited_fd = inherited.as_raw_fd();
    let mut program = Command::new(env!("CARGO_BIN_EXE_lt-script-worker"));
    program
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: `inherited` stays open through spawn. fcntl is async-signal-safe
    // and here changes only the child's copy of this descriptor.
    unsafe {
        program.pre_exec(move || {
            if libc::fcntl(inherited_fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = program.spawn().unwrap();
    drop(inherited);
    let proc = std::path::PathBuf::from(format!("/proc/{}", child.id()));
    let start = Instant::now();
    let status = loop {
        let status = std::fs::read_to_string(proc.join("status")).unwrap();
        if filter_count(&status) > inherited_filters {
            break status;
        }
        if start.elapsed() >= TIME {
            let _ = child.kill();
            let exit = child.wait().unwrap();
            panic!("worker did not install no_new_privs and seccomp before reading stdin ({exit})");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let limits = std::fs::read_to_string(proc.join("limits")).unwrap();
    let inherited_read = observer.read(&mut [0]);
    child
        .stdin
        .take()
        .unwrap()
        .write_all(CHECK_REQUEST)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        br#"{"version":1,"body":{"Checked":{"Ok":null}}}"#
    );
    assert!(status.contains("NoNewPrivs:\t1"));
    assert!(status.contains("Seccomp:\t2"));
    assert!(status.contains("Threads:\t1"));
    let mut fatal_signals = 0;
    for signal in [libc::SIGABRT, libc::SIGBUS, libc::SIGSEGV] {
        fatal_signals |= 1_u64 << (signal - 1);
    }
    for field in ["SigCgt:\t", "SigIgn:\t"] {
        let mask = status
            .lines()
            .find_map(|line| line.strip_prefix(field))
            .unwrap();
        assert_eq!(
            u64::from_str_radix(mask, 16).unwrap() & fatal_signals,
            0,
            "{field} contains a fatal signal"
        );
    }
    assert_eq!(
        inherited_read.unwrap(),
        0,
        "worker retained an ambient descriptor"
    );
    for (resource, value) in [
        ("Max address space", "268435456"),
        ("Max core file size", "0"),
    ] {
        let limits = limits
            .lines()
            .find_map(|line| line.strip_prefix(resource))
            .unwrap();
        assert_eq!(
            limits.split_whitespace().collect::<Vec<_>>(),
            [value, value, "bytes"]
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_startup_refusal_reaches_the_supervisor_even_with_a_full_input_pipe() {
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};

    // Install the parent filter on a disposable thread. The child inherits
    // the denial when that thread launches the regular worker executable.
    std::thread::spawn(|| {
        let filter: BpfProgram = SeccompFilter::new(
            [(libc::SYS_landlock_restrict_self, Vec::new())].into(),
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EPERM as u32),
            std::env::consts::ARCH.try_into().unwrap(),
        )
        .unwrap()
        .try_into()
        .unwrap();
        seccompiler::apply_filter(&filter).unwrap();

        let worker = worker();
        let cancel = CancelToken::new();
        for source in [
            "return".to_owned(),
            format!("-- {}\nreturn", "a".repeat(512 << 10)),
        ] {
            assert!(matches!(
                worker.load("Refused", source, TIME, &cancel),
                Err(WorkerLoadError::Run(ScriptError::Worker(message)))
                    if message.contains("could not install Linux confinement or resource limits")
            ));
        }
    })
    .join()
    .unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_address_space_exhaustion_discards_effects_without_dumping_core() {
    let worker = worker();
    let cancel = CancelToken::new();
    let mut host = ScriptHost::new(Limits {
        time: TIME,
        memory: 512 << 20,
        ..Limits::default()
    });
    let mut reader = Reader::default();
    let source = "-- @grant message\nnv.ShowMessage('pending')\nlocal text = string.rep('a', 264 * 1024 * 1024)";
    host.insert(worker.load("Memory", source, TIME, &cancel).unwrap());
    host.approve("Memory", BTreeSet::from([Grant::Message]))
        .unwrap();
    let runs = host.dispatch_supervised(call("Memory"), &mut reader, &cancel, &worker);
    assert!(
        matches!(&runs[0].outcome, Outcome::Failed(ScriptError::OutOfMemory))
            || matches!(&runs[0].outcome, Outcome::Failed(ScriptError::Worker(message))
                if message.contains("process exited with signal") && !message.contains("core dumped")),
        "{:?}",
        runs[0].outcome
    );
    assert!(reader.batches.is_empty());
    assert!(worker.load("AfterLimit", "return", TIME, &cancel).is_ok());
}

#[test]
fn cancellation_of_a_looping_worker_discards_pending_effects() {
    let worker = worker();
    let cancel = CancelToken::new();
    let mut host = ScriptHost::new(Limits {
        time: TIME,
        ..Limits::default()
    });
    let mut reader = Reader::default();
    let source = "-- @grant message\nnv.ShowMessage('pending')\nwhile true do end";
    host.insert(worker.load("Loop", source, TIME, &cancel).unwrap());
    host.approve("Loop", BTreeSet::from([Grant::Message]))
        .unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        assert_eq!(
            host.dispatch_supervised(call("Loop"), &mut reader, &cancel, &worker)[0].outcome,
            Outcome::Failed(ScriptError::Cancelled)
        );
    });
    assert_eq!(reader.snapshots.get(), 1);
    assert!(reader.batches.is_empty());
}

#[test]
fn reviewed_source_runs_in_the_worker_against_one_snapshot_per_callback() {
    let worker = worker();
    let cancel = CancelToken::new();
    let mut host = ScriptHost::new(Limits {
        time: TIME,
        ..Limits::default()
    });
    let source = r#"-- @grant config, command, message
assert(os == nil and require == nil and coroutine == nil)
assert(previous_run == nil)
previous_run = true
assert(nv.Book.IsBookmarked and nv.Book.Path == "shelf/book")
assert(#nv.Book.Pages == 2 and nv.Book.Pages[2].RawPath == "second.png")
assert(nv.Book.ViewPages[1].Index == 1 and nv.Book.ViewPages[1].Width == 720)
assert(nv.Config.View.Mode == "Old")
nv.Config.View.Mode = "New"
assert(nv.Config.View.Mode == "New")
nv.Command["view.pan"]:Execute({direction = "Left", fraction = 0.3, allow_cross_scroll = false})
nv.ShowToast(nv.Args[1])
nv.Command.SetPageOrientationVertical:Execute()
"#;
    host.insert(worker.load("Pan", source, TIME, &cancel).unwrap());
    host.insert(worker.load("OnPageChanged", "", TIME, &cancel).unwrap());
    host.approve("OnPageChanged", BTreeSet::new()).unwrap();
    let first = Page {
        index: 0,
        path: "shelf/book/first.png".into(),
        raw_path: "first.png".into(),
        size: 1024,
        is_book: false,
    };
    let second = Page {
        index: 1,
        path: "shelf/book/second.png".into(),
        raw_path: "second.png".into(),
        ..first.clone()
    };
    let mut reader = Reader {
        snapshot: Snapshot {
            book: Some(Book {
                path: "shelf/book".into(),
                is_media: false,
                is_new: false,
                is_bookmarked: true,
                pages: Arc::from([first, second.clone()]),
                view_pages: vec![ViewPage {
                    page: second,
                    width: 720.0,
                    height: 1024.0,
                }],
            }),
            config: Arc::new(
                [(
                    "View.Mode".to_owned(),
                    Setting::Enum {
                        value: "Old",
                        members: &["Old", "New"],
                    },
                )]
                .into_iter()
                .collect(),
            ),
        },
        ..Reader::default()
    };
    let mut pan = call("Pan");
    pan.args.push(Scalar::Text("本文".into()));
    let refused = host.dispatch_supervised(pan.clone(), &mut reader, &cancel, &worker);
    assert_eq!(refused[0].outcome, Outcome::Refused(Refusal::Unreviewed));
    assert_eq!(reader.snapshots.get(), 0);

    host.approve("Pan", Grant::ALL.into_iter().collect())
        .unwrap();
    for _ in 0..2 {
        let runs = host.dispatch_supervised(pan.clone(), &mut reader, &cancel, &worker);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].outcome, Outcome::Completed { operations: 4 });
        assert_eq!(runs[1].chain, vec![pan.trigger.clone()]);
        assert_eq!(runs[1].outcome, Outcome::Completed { operations: 0 });
    }
    assert_eq!(reader.snapshots.get(), 4);
    assert_eq!(
        reader.batches,
        vec![
            Batch {
                trigger: pan.trigger,
                operations: vec![
                    Operation::SetConfig {
                        path: "View.Mode".into(),
                        value: Scalar::Text("New".into())
                    },
                    Operation::Execute(
                        CommandId::PanView
                            .spec()
                            .invocation(Some(Argument::Pan {
                                direction: Direction::Left,
                                fraction: 0.3,
                                allow_cross_scroll: false,
                            }))
                            .unwrap()
                    ),
                    Operation::Toast("本文".into()),
                    Operation::Execute(
                        CommandId::SetStripOrientation
                            .spec()
                            .invocation(Some(Argument::StripOrientation(
                                lt_command::StripOrientation::Vertical
                            )))
                            .unwrap()
                    ),
                ],
            };
            2
        ]
    );
}

#[test]
fn syntax_is_checked_before_review_and_edits_keep_the_previous_approval() {
    let worker = worker();
    let cancel = CancelToken::new();
    let unavailable = std::path::Path::new(env!("CARGO_BIN_EXE_lt-script-worker"))
        .with_extension("unavailable-fixture");
    assert!(matches!(
        ScriptWorker::new(unavailable)
            .unwrap()
            .load("Invalid", "if then", TIME, &cancel),
        Err(WorkerLoadError::Run(ScriptError::Worker(_)))
    ));
    assert!(matches!(
        worker.load("Invalid", "if then", TIME, &cancel),
        Err(WorkerLoadError::Load(LoadError::Syntax(message))) if message.contains("syntax error")
    ));
    assert!(matches!(
        worker.load("Invalid", "local value = 1\0", TIME, &cancel),
        Err(WorkerLoadError::Load(LoadError::Syntax(message))) if message.contains("NUL")
    ));
    let mut host = ScriptHost::default();
    let mut reader = Reader::default();
    host.insert(
        worker
            .load("Changed", "\u{feff}return 1", TIME, &cancel)
            .unwrap(),
    );
    host.approve("Changed", BTreeSet::new()).unwrap();
    for (source, expected) in [
        ("return 2", Refusal::Changed),
        ("-- @grant message\nreturn 2", Refusal::GrantsExpanded),
    ] {
        host.insert(worker.load("Changed", source, TIME, &cancel).unwrap());
        let runs = host.dispatch_supervised(call("Changed"), &mut reader, &cancel, &worker);
        assert_eq!(runs[0].outcome, Outcome::Refused(expected));
    }
    assert_eq!(reader.snapshots.get(), 0);
    assert!(reader.batches.is_empty());
}

#[test]
fn runtime_grants_limits_and_cancellation_discard_effects() {
    let worker = worker();
    let cancel = CancelToken::new();
    let limits = Limits {
        time: TIME,
        operations: 1,
        text: 4,
        ..Limits::default()
    };
    let mut host = ScriptHost::new(limits);
    let mut reader = Reader::default();
    for (source, expected) in [
        (
            "-- @grant message, command\nnv.ShowToast('sent')\nnv.Command.NextPage:Execute()",
            None,
        ),
        (
            "-- @grant message\nnv.ShowToast('one')\nnv.ShowToast('two')",
            Some(ScriptError::BatchLimit),
        ),
        (
            "-- @grant message\nnv.ShowToast('longer than four')",
            Some(ScriptError::BatchLimit),
        ),
        (
            "-- @grant message\nnv.ShowToast('sent')\nlocal text = string.rep('a', 32 * 1024 * 1024)",
            Some(ScriptError::OutOfMemory),
        ),
    ] {
        host.insert(worker.load("Run", source, TIME, &cancel).unwrap());
        host.approve("Run", BTreeSet::from([Grant::Message]))
            .unwrap();
        let runs = host.dispatch_supervised(call("Run"), &mut reader, &cancel, &worker);
        match expected {
            Some(error) => assert_eq!(runs[0].outcome, Outcome::Failed(error)),
            None => assert!(matches!(
                &runs[0].outcome,
                Outcome::Failed(ScriptError::Runtime(message)) if message.contains("`command` grant")
            )),
        }
        assert!(reader.batches.is_empty());
    }
    cancel.cancel();
    let snapshots = reader.snapshots.get();
    assert_eq!(
        host.dispatch_supervised(call("Run"), &mut reader, &cancel, &worker)[0].outcome,
        Outcome::Failed(ScriptError::Cancelled)
    );
    assert_eq!(reader.snapshots.get(), snapshots);

    let cancel = CancelToken::new();
    host.insert(
        worker
            .load(
                "Run",
                "-- @grant message\nnv.ShowMessage('done')",
                TIME,
                &cancel,
            )
            .unwrap(),
    );
    host.approve("Run", BTreeSet::from([Grant::Message]))
        .unwrap();
    assert_eq!(
        host.dispatch_supervised(call("Run"), &mut reader, &cancel, &worker)[0].outcome,
        Outcome::Completed { operations: 1 }
    );
}

#[test]
fn effects_can_raise_an_event_without_reentering_its_handler() {
    let worker = worker();
    let cancel = CancelToken::new();
    let mut host = ScriptHost::new(Limits {
        time: TIME,
        ..Limits::default()
    });
    let mut reader = Reader::default();
    host.insert(
        worker
            .load(
                "OnPageChanged",
                "-- @grant message\nnv.ShowMessage('changed')",
                TIME,
                &cancel,
            )
            .unwrap(),
    );
    host.approve("OnPageChanged", BTreeSet::from([Grant::Message]))
        .unwrap();

    let runs = host.dispatch_supervised(
        Call::new(Trigger::Event(ScriptEvent::PageChanged)),
        &mut reader,
        &cancel,
        &worker,
    );
    assert_eq!(runs[0].outcome, Outcome::Completed { operations: 1 });
    assert_eq!(runs[1].outcome, Outcome::Suppressed);
    assert_eq!(reader.snapshots.get(), 1);
    assert_eq!(reader.batches.len(), 1);
}

#[test]
fn populating_the_vm_with_arguments_respects_its_heap_limit() {
    let worker = worker();
    let cancel = CancelToken::new();
    let mut host = ScriptHost::new(Limits {
        time: TIME,
        memory: 2 << 20,
        ..Limits::default()
    });
    host.insert(worker.load("Read", "return", TIME, &cancel).unwrap());
    host.approve("Read", BTreeSet::new()).unwrap();
    let mut reader = Reader::default();
    assert_eq!(
        host.dispatch_supervised(call("Read"), &mut reader, &cancel, &worker)[0].outcome,
        Outcome::Completed { operations: 0 }
    );
    let mut read = call("Read");
    read.args.push(Scalar::Text("a".repeat(3 << 20)));
    assert_eq!(
        host.dispatch_supervised(read, &mut reader, &cancel, &worker)[0].outcome,
        Outcome::Failed(ScriptError::OutOfMemory)
    );
    assert!(reader.batches.is_empty());
}

#[test]
fn step_wise_supervised_runs_recheck_review_and_skip_cancelled_spawns() {
    let worker = worker();
    let mut host = ScriptHost::new(Limits {
        time: TIME,
        ..Limits::default()
    });
    let source = "-- @grant message\nnv.ShowMessage('stepped')";
    let script = worker
        .load("Step", source, TIME, &CancelToken::new())
        .unwrap();
    host.insert(script);
    host.approve("Step", BTreeSet::from([Grant::Message]))
        .unwrap();

    // Normal supervised step on a background thread commits and drains via take_runs.
    let mut dispatch = host.begin(call("Step"), CancelToken::new());
    let ready = dispatch.next(&host).unwrap().unwrap();
    let executed = std::thread::scope(|scope| {
        scope
            .spawn(|| ready.run_supervised(Snapshot::default(), &worker))
            .join()
            .unwrap()
    });
    let commit = dispatch.finish(&host, executed).unwrap().unwrap();
    assert_eq!(
        commit.batch.operations,
        [Operation::Message("stepped".to_owned())]
    );
    assert_eq!(
        dispatch.take_runs()[0].outcome,
        Outcome::Completed { operations: 1 }
    );
    dispatch.raise(&commit.cause, []).unwrap();
    assert!(dispatch.next(&host).unwrap().is_none());

    // Revoking mid-run refuses the supervised batch on finish.
    let mut dispatch = host.begin(call("Step"), CancelToken::new());
    let ready = dispatch.next(&host).unwrap().unwrap();
    let executed = std::thread::scope(|scope| {
        scope
            .spawn(|| ready.run_supervised(Snapshot::default(), &worker))
            .join()
            .unwrap()
    });
    assert!(host.revoke("Step"));
    assert!(dispatch.finish(&host, executed).unwrap().is_none());
    assert_eq!(
        dispatch.into_runs()[0].outcome,
        Outcome::Refused(Refusal::Unreviewed)
    );

    // Raising the token between next and run_supervised skips spawning the worker.
    host.approve("Step", BTreeSet::from([Grant::Message]))
        .unwrap();
    let unavailable = ScriptWorker::new(
        std::path::Path::new(env!("CARGO_BIN_EXE_lt-script-worker"))
            .with_extension("unavailable-fixture"),
    )
    .unwrap();
    let cancel = CancelToken::new();
    let mut dispatch = host.begin(call("Step"), cancel.clone());
    let ready = dispatch.next(&host).unwrap().unwrap();
    cancel.cancel();
    let executed = ready.run_supervised(Snapshot::default(), &unavailable);
    assert!(dispatch.finish(&host, executed).unwrap().is_none());
    assert_eq!(
        dispatch.into_runs()[0].outcome,
        Outcome::Failed(ScriptError::Cancelled)
    );
}
