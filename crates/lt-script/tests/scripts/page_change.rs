//! The first scripting slice (#56): one reviewed page-change script driving
//! a controlled command through the broker.

use std::thread;
use std::time::{Duration, Instant};

use lt_command::{ScriptEvent, resolve_neeview};
use lt_script::{
    Batch, Call, CancelToken, Grant, Limits, Operation, Outcome, Refusal, Run, Scalar, Script,
    ScriptError, ScriptHost, Setting, Trigger,
};

use crate::common::{BACKGROUND_TYPES, Reader, page_changed, snapshot};

const ON_PAGE_CHANGED: &str = include_str!("../fixtures/luau/OnPageChanged.luau");
const TURN: &str = "-- @grant command\nnv.Command.NextPage:Execute()\n";

fn page_changed_trigger() -> Trigger {
    Trigger::Event(ScriptEvent::PageChanged)
}

fn outcomes(runs: &[Run]) -> Vec<Outcome> {
    runs.iter().map(|run| run.outcome.clone()).collect()
}

#[test]
fn approved_page_change_script_commits_one_serialized_command_batch() {
    let mut host = ScriptHost::default();
    host.insert(Script::new("OnPageChanged", ON_PAGE_CHANGED).unwrap());
    assert_eq!(host.gate("OnPageChanged"), Some(Err(Refusal::Unreviewed)));
    host.approve("OnPageChanged", Grant::ALL.into()).unwrap();
    assert_eq!(host.gate("OnPageChanged"), Some(Ok(&Grant::ALL.into())));

    let mut reader = Reader::new(snapshot());
    let runs = host.dispatch(page_changed(), &mut reader, &CancelToken::new());

    // Committing the batch relaid the pages on screen, which raised
    // OnPageChanged again; the handler does not re-enter itself.
    assert_eq!(
        runs,
        [
            Run {
                trigger: page_changed_trigger(),
                chain: Vec::new(),
                outcome: Outcome::Completed { operations: 3 },
            },
            Run {
                trigger: page_changed_trigger(),
                chain: vec![page_changed_trigger()],
                outcome: Outcome::Suppressed,
            },
        ]
    );
    // One batch, in the order the script proposed it. The message read the
    // run's own setting write back, and both pages on screen.
    let single_page = resolve_neeview("SetPageModeOne")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(
        reader.batches,
        [Batch {
            trigger: page_changed_trigger(),
            operations: vec![
                Operation::SetConfig {
                    path: "Background.BackgroundType".to_owned(),
                    value: Scalar::Text("Check".to_owned()),
                },
                Operation::Execute(single_page),
                Operation::Message("Check 3/10+4/10".to_owned()),
            ],
        }]
    );
    // The script never touched live state: the reader's settings change only
    // when it applies the batch.
    assert_eq!(
        reader.snapshot.config.get("Background.BackgroundType"),
        Some(&Setting::Enum {
            value: "Black",
            members: BACKGROUND_TYPES,
        })
    );
}

/// Dispatches `OnPageChanged` and checks it returns promptly.
fn dispatch(host: &ScriptHost, reader: &mut Reader, cancel: &CancelToken) -> Vec<Outcome> {
    let started = Instant::now();
    let runs = host.dispatch(page_changed(), reader, cancel);
    assert!(started.elapsed() < Duration::from_secs(5), "{runs:?}");
    outcomes(&runs)
}

/// Approves an `OnPageChanged` that queues a page turn, then runs `body`.
fn queue_then(
    host: &mut ScriptHost,
    reader: &mut Reader,
    body: &str,
    cancel: &CancelToken,
) -> Vec<Outcome> {
    let source = format!("{TURN}{body}\n");
    host.insert(Script::new("OnPageChanged", source).unwrap());
    host.approve("OnPageChanged", [Grant::Command].into())
        .unwrap();
    dispatch(host, reader, cancel)
}

#[test]
fn disabled_or_cancelled_script_cannot_publish_commands() {
    let mut host = ScriptHost::new(Limits {
        time: Duration::from_millis(50),
        ..Limits::default()
    });
    let mut reader = Reader::new(snapshot());
    let idle = CancelToken::new();

    // Disabled by default: a script nobody reviewed never runs.
    host.insert(Script::new("OnPageChanged", TURN).unwrap());
    assert_eq!(
        dispatch(&host, &mut reader, &idle),
        [Outcome::Refused(Refusal::Unreviewed)]
    );

    // Changed text, and text asking for more grants, need a new review.
    host.approve("OnPageChanged", [Grant::Command].into())
        .unwrap();
    host.insert(Script::new("OnPageChanged", format!("{TURN}-- edited\n")).unwrap());
    assert_eq!(
        dispatch(&host, &mut reader, &idle),
        [Outcome::Refused(Refusal::Changed)]
    );
    let wider = "-- @grant command, message\nnv.Command.NextPage:Execute()\n";
    host.insert(Script::new("OnPageChanged", wider).unwrap());
    assert_eq!(
        dispatch(&host, &mut reader, &idle),
        [Outcome::Refused(Refusal::GrantsExpanded)]
    );

    // Recursive feedback: the reviewed text turns the page once, and the
    // page change that causes does not run the handler again, whether the
    // event or the script's own `Script_OnPageChanged` command started it.
    host.insert(Script::new("OnPageChanged", TURN).unwrap());
    assert_eq!(
        dispatch(&host, &mut reader, &idle),
        [Outcome::Completed { operations: 1 }, Outcome::Suppressed]
    );
    let command = Call::new(Trigger::Command("OnPageChanged".to_owned()));
    assert_eq!(
        outcomes(&host.dispatch(command, &mut reader, &idle)),
        [Outcome::Completed { operations: 1 }, Outcome::Suppressed]
    );
    assert_eq!(reader.batches.len(), 2);
    // Withdrawing the review disables it again.
    assert!(host.revoke("OnPageChanged"));
    assert_eq!(
        dispatch(&host, &mut reader, &idle),
        [Outcome::Refused(Refusal::Unreviewed)]
    );

    // Bounded execution: after queuing a command, an endless loop stops at
    // the time limit and an endless allocation at the heap limit. The script
    // cannot catch either end, not with an error handler that replaces the
    // error, nor inside an error handler. The heap runs get a time limit
    // only the heap can beat.
    let mut small = ScriptHost::new(Limits {
        memory: 2 << 20,
        time: Duration::from_secs(4),
        ..Limits::default()
    });
    let spin = "while true do end";
    let hoard = "local t = {} while true do t[#t + 1] = string.rep('x', 4096) .. #t end";
    for (limited, body, error) in [
        (&mut host, spin, ScriptError::TimedOut),
        (&mut small, hoard, ScriptError::OutOfMemory),
    ] {
        for body in [
            body.to_owned(),
            format!("pcall(function() {body} end)"),
            format!("xpcall(function() {body} end, function() return 'handled' end)"),
            format!("xpcall(function() error('boom') end, function(e) {body} return e end)"),
        ] {
            assert_eq!(
                queue_then(limited, &mut reader, &body, &idle),
                [Outcome::Failed(error.clone())],
                "{body}"
            );
        }
    }

    // Cancellation from another thread stops a run well inside its time
    // limit, and a cancelled token stops a run before it starts.
    let mut patient = ScriptHost::new(Limits {
        time: Duration::from_secs(60),
        ..Limits::default()
    });
    let cancel = CancelToken::new();
    let signal = cancel.clone();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        signal.cancel();
    });
    assert_eq!(
        queue_then(&mut patient, &mut reader, spin, &cancel),
        [Outcome::Failed(ScriptError::Cancelled)]
    );
    canceller.join().unwrap();
    assert!(cancel.is_cancelled());
    assert_eq!(
        queue_then(&mut patient, &mut reader, "", &cancel),
        [Outcome::Failed(ScriptError::Cancelled)]
    );

    // Nothing that failed reached the reader.
    assert_eq!(reader.batches.len(), 2);
}
