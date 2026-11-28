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
        input
            .write_all(br#"{"version":1,"body":{"Check":{"stem":"Sample","source":"return"}}}"#)
            .unwrap();
    }
    assert!(!child.wait().unwrap().success());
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
