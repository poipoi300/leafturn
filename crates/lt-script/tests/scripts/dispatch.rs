//! How one dispatch orders its runs: the checks before each run, the run
//! budget, and the breadth-first queue of triggers that commits raise,
//! whether the host drives it or the caller does, a step at a time.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::thread;

use lt_script::{
    Batch, Call, CancelToken, Commit, Coordinator, DispatchError, Grant, Limits, Outcome, Refusal,
    Run, Script, ScriptError, ScriptHost, Snapshot, Trigger,
};

use crate::common::snapshot;

/// One message, so every run that completes commits a batch.
const SAY: &str = "-- @grant message\nnv.ShowMessage('x')\n";
const QUIET: &str = "local quiet = 1\n";
const BROKEN: &str = "error('broken on purpose')\n";

fn command(stem: &str) -> Call {
    Call::new(Trigger::Command(stem.to_owned()))
}

/// A host with `scripts`, each approved with the grants it declares unless
/// its stem starts with `U`.
fn host(runs: usize, scripts: &[(&str, &str)]) -> ScriptHost {
    let mut host = ScriptHost::new(Limits {
        runs,
        ..Limits::default()
    });
    for &(stem, source) in scripts {
        let script = Script::new(stem, source).unwrap();
        let grants = script.header().grants.clone();
        host.insert(script);
        if !stem.starts_with('U') {
            host.approve(stem, grants).unwrap();
        }
    }
    host
}

/// Raises, for each batch, the commands listed for the script that
/// committed it. Counts the snapshots it hands out, and can raise a token
/// as it applies a batch.
#[derive(Default)]
struct Fanout {
    raises: BTreeMap<&'static str, Vec<&'static str>>,
    snapshots: Cell<usize>,
    committed: Vec<String>,
    cancel_on_commit: Option<CancelToken>,
}

impl Fanout {
    fn new(raises: &[(&'static str, &[&'static str])]) -> Self {
        Self {
            raises: raises
                .iter()
                .map(|&(stem, calls)| (stem, calls.to_vec()))
                .collect(),
            ..Self::default()
        }
    }
}

impl Coordinator for Fanout {
    fn snapshot(&self) -> Snapshot {
        self.snapshots.set(self.snapshots.get() + 1);
        snapshot()
    }

    fn commit(&mut self, batch: Batch) -> Vec<Call> {
        if let Some(cancel) = &self.cancel_on_commit {
            cancel.cancel();
        }
        let stem = batch.trigger.stem().to_owned();
        let raised = self
            .raises
            .get(stem.as_str())
            .map(|calls| calls.iter().map(|&called| command(called)).collect())
            .unwrap_or_default();
        self.committed.push(stem);
        raised
    }
}

/// Each run as its stem, the stems of its chain, and its outcome.
fn summary(runs: &[Run]) -> Vec<(String, Vec<String>, Outcome)> {
    runs.iter()
        .map(|run| {
            let chain = run
                .chain
                .iter()
                .map(|trigger| trigger.stem().to_owned())
                .collect();
            (run.trigger.stem().to_owned(), chain, run.outcome.clone())
        })
        .collect()
}

fn row(stem: &str, chain: &[&str], outcome: Outcome) -> (String, Vec<String>, Outcome) {
    (
        stem.to_owned(),
        chain.iter().map(|&earlier| earlier.to_owned()).collect(),
        outcome,
    )
}

const SAID: Outcome = Outcome::Completed { operations: 1 };

#[test]
fn commits_raise_runs_breadth_first_and_unknown_stems_leave_no_record() {
    let scripts = [("A", SAY), ("B", SAY), ("C", SAY), ("D", SAY), ("E", SAY)];
    let host = host(64, &scripts);
    // D raises A (already earlier on D's chain A -> B -> D, so suppressed)
    // and C (earlier in the dispatch, but on another branch, so C still runs).
    let mut reader = Fanout::new(&[
        ("A", &["B", "Missing", "C"]),
        ("B", &["D"]),
        ("C", &["E"]),
        ("D", &["A", "C"]),
    ]);
    let runs = host.dispatch(command("A"), &mut reader, &CancelToken::new());
    assert_eq!(
        summary(&runs),
        [
            row("A", &[], SAID),
            row("B", &["A"], SAID),
            row("C", &["A"], SAID),
            row("D", &["A", "B"], SAID),
            row("E", &["A", "C"], SAID),
            row("A", &["A", "B", "D"], Outcome::Suppressed),
            row("C", &["A", "B", "D"], SAID),
            row("E", &["A", "B", "D", "C"], SAID),
        ]
    );
    assert_eq!(reader.committed, ["A", "B", "C", "D", "E", "C", "E"]);
    assert_eq!(reader.snapshots.get(), 7);
}

#[test]
fn suppression_and_review_come_before_the_budget_and_the_budget_before_cancellation() {
    let scripts = [("A", SAY), ("B", SAY), ("Unreviewed", SAY)];
    // The budget is spent on A: its own trigger is still suppressed and the
    // unreviewed script still refused, and only B is skipped.
    let mut reader = Fanout::new(&[("A", &["A", "Unreviewed", "B"])]);
    let runs = host(1, &scripts).dispatch(command("A"), &mut reader, &CancelToken::new());
    assert_eq!(
        summary(&runs),
        [
            row("A", &[], SAID),
            row("A", &["A"], Outcome::Suppressed),
            row("Unreviewed", &["A"], Outcome::Refused(Refusal::Unreviewed)),
            row("B", &["A"], Outcome::Skipped),
        ]
    );
    // A raised token does not hide a refusal or an exhausted budget.
    for (runs, last) in [
        (1, Outcome::Skipped),
        (2, Outcome::Failed(ScriptError::Cancelled)),
    ] {
        let cancel = CancelToken::new();
        let mut reader = Fanout {
            cancel_on_commit: Some(cancel.clone()),
            ..Fanout::new(&[("A", &["Unreviewed", "B"])])
        };
        let ran = host(runs, &scripts).dispatch(command("A"), &mut reader, &cancel);
        assert_eq!(
            summary(&ran),
            [
                row("A", &[], SAID),
                row("Unreviewed", &["A"], Outcome::Refused(Refusal::Unreviewed)),
                row("B", &["A"], last.clone()),
            ],
            "{runs} runs"
        );
        assert_eq!(reader.snapshots.get(), 1, "{runs} runs");
    }
}

#[test]
fn every_run_that_passes_review_spends_the_budget_whatever_its_end() {
    let scripts = [
        ("A", SAY),
        ("Broken", BROKEN),
        ("Quiet", QUIET),
        ("Last", SAY),
        ("Unreviewed", SAY),
    ];
    let mut reader = Fanout::new(&[("A", &["A", "Unreviewed", "Broken", "Quiet", "Last"])]);
    let runs = host(3, &scripts).dispatch(command("A"), &mut reader, &CancelToken::new());
    let outcomes: Vec<_> = summary(&runs)
        .into_iter()
        .map(|(stem, _, outcome)| (stem, outcome))
        .collect();
    let [a, suppressed, refused, broken, quiet, last] = outcomes.try_into().unwrap();
    assert_eq!(a, ("A".to_owned(), SAID));
    assert_eq!(suppressed.1, Outcome::Suppressed);
    assert_eq!(refused.1, Outcome::Refused(Refusal::Unreviewed));
    assert!(
        matches!(&broken.1, Outcome::Failed(ScriptError::Runtime(message))
            if message.contains("broken on purpose")),
        "{broken:?}"
    );
    assert_eq!(quiet.1, Outcome::Completed { operations: 0 });
    assert_eq!(last, ("Last".to_owned(), Outcome::Skipped));
    assert_eq!(reader.committed, ["A"]);

    // A run stopped by a raised token before it starts spends it too.
    let cancel = CancelToken::new();
    let mut reader = Fanout {
        cancel_on_commit: Some(cancel.clone()),
        ..Fanout::new(&[("A", &["Broken", "Quiet", "Last"])])
    };
    let runs = host(3, &scripts).dispatch(command("A"), &mut reader, &cancel);
    let cancelled = Outcome::Failed(ScriptError::Cancelled);
    assert_eq!(
        summary(&runs),
        [
            row("A", &[], SAID),
            row("Broken", &["A"], cancelled.clone()),
            row("Quiet", &["A"], cancelled),
            row("Last", &["A"], Outcome::Skipped),
        ]
    );
}

#[test]
fn a_raised_token_stops_a_run_before_its_snapshot() {
    let host = host(64, &[("A", SAY)]);
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut reader = Fanout::default();
    let runs = host.dispatch(command("A"), &mut reader, &cancel);
    assert_eq!(
        summary(&runs),
        [row("A", &[], Outcome::Failed(ScriptError::Cancelled))]
    );
    assert_eq!(reader.snapshots.get(), 0);
    assert!(reader.committed.is_empty());
}

#[test]
fn grants_the_review_left_out_stay_out_of_the_run() {
    let mut host = host(64, &[]);
    host.insert(Script::new("Narrow", "-- @grant config, message\nnv.ShowMessage('x')\n").unwrap());
    host.approve("Narrow", [Grant::Config].into()).unwrap();
    let mut reader = Fanout::default();
    let runs = host.dispatch(command("Narrow"), &mut reader, &CancelToken::new());
    assert!(
        matches!(&runs[0].outcome, Outcome::Failed(ScriptError::Runtime(message))
            if message.contains("needs the `message` grant")),
        "{runs:?}"
    );
    assert!(reader.committed.is_empty());
}

#[test]
fn a_reader_can_run_each_script_on_another_thread_and_apply_its_batch_after() {
    let scripts = [("A", SAY), ("B", SAY), ("C", SAY), ("D", SAY), ("E", SAY)];
    let host = host(64, &scripts);
    let raises: [(&str, &[&str]); 3] =
        [("A", &["B", "Missing", "C"]), ("B", &["D"]), ("C", &["E"])];
    let mut blocking = Fanout::new(&raises);
    let expected = host.dispatch(command("A"), &mut blocking, &CancelToken::new());

    // The reader's loop: it checks and commits on its own thread and runs
    // each script elsewhere, so a run and its snapshot must be `Send`.
    let mut reader = Fanout::new(&raises);
    let mut dispatch = host.begin(command("A"), CancelToken::new());
    while let Some(ready) = dispatch.next(&host).unwrap() {
        let snapshot = reader.snapshot();
        let executed = thread::spawn(move || ready.run(snapshot)).join().unwrap();
        if let Some(Commit { batch, cause }) = dispatch.finish(&host, executed).unwrap() {
            let raised = reader.commit(batch);
            dispatch.raise(&cause, raised).unwrap();
        }
    }
    assert!(dispatch.next(&host).unwrap().is_none());
    assert_eq!(dispatch.into_runs(), expected);
    assert_eq!(reader.committed, blocking.committed);
}

#[test]
fn triggers_raised_after_later_runs_keep_the_chain_of_their_commit() {
    let mut host = host(64, &[("A", SAY), ("B", SAY), ("C", SAY)]);
    let mut dispatch = host.begin(command("A"), CancelToken::new());
    let ready = dispatch.next(&host).unwrap().unwrap();
    let first = dispatch
        .finish(&host, ready.run(snapshot()))
        .unwrap()
        .unwrap();
    // Outcomes can be drained as each run ends without dropping the dispatch.
    assert_eq!(summary(&dispatch.take_runs()), [row("A", &[], SAID)]);
    assert!(dispatch.take_runs().is_empty());

    dispatch.raise(&first.cause, [command("B")]).unwrap();
    let ready_b = dispatch.next(&host).unwrap().unwrap();
    // A's late triggers may arrive while B is still in flight; A is still
    // suppressed on A's chain even with its review withdrawn meanwhile.
    assert!(host.revoke("A"));
    dispatch
        .raise(&first.cause, [command("A"), command("C")])
        .unwrap();
    let second = dispatch
        .finish(&host, ready_b.run(snapshot()))
        .unwrap()
        .unwrap();
    // Raising from an earlier commit queues triggers without unlocking the
    // commit that is currently awaiting apply.
    dispatch.raise(&first.cause, []).unwrap();
    assert_eq!(dispatch.next(&host).unwrap_err(), DispatchError::InFlight);
    // Raising A from B's commit tests indirect (2-hop) suppression A -> B -> A.
    dispatch.raise(&second.cause, [command("A")]).unwrap();

    let ready_c = dispatch.next(&host).unwrap().unwrap();
    let third = dispatch
        .finish(&host, ready_c.run(snapshot()))
        .unwrap()
        .unwrap();
    dispatch.raise(&third.cause, []).unwrap();
    assert!(dispatch.next(&host).unwrap().is_none());
    assert_eq!(
        summary(&dispatch.into_runs()),
        [
            row("B", &["A"], SAID),
            row("A", &["A"], Outcome::Suppressed),
            row("C", &["A"], SAID),
            row("A", &["A", "B"], Outcome::Suppressed),
        ]
    );
}

#[test]
fn a_review_withdrawn_or_changed_during_a_run_commits_nothing() {
    const SOURCE: &str = "-- @grant config, message\nnv.ShowMessage('x')\n";
    let edited = || Script::new("A", format!("{SOURCE}-- edited\n")).unwrap();
    let both = || [Grant::Config, Grant::Message].into();
    type Change = Box<dyn Fn(&mut ScriptHost)>;
    let changes: [(&str, Change, Option<Refusal>); 6] = [
        (
            "revoked",
            Box::new(|host| assert!(host.revoke("A"))),
            Some(Refusal::Unreviewed),
        ),
        (
            "edited",
            Box::new(move |host| host.insert(edited())),
            Some(Refusal::Changed),
        ),
        (
            "edited and approved",
            Box::new(move |host| {
                host.insert(edited());
                host.approve("A", both()).unwrap();
            }),
            Some(Refusal::Changed),
        ),
        (
            "asking for more",
            Box::new(|host| {
                let wider = format!("-- @grant command\n{SOURCE}");
                host.insert(Script::new("A", wider).unwrap());
            }),
            Some(Refusal::GrantsExpanded),
        ),
        (
            "narrowed",
            Box::new(|host| host.approve("A", [Grant::Message].into()).unwrap()),
            Some(Refusal::GrantsExpanded),
        ),
        (
            "approved again",
            Box::new(move |host| host.approve("A", both()).unwrap()),
            None,
        ),
    ];
    for (label, change, refusal) in changes {
        let mut host = host(64, &[("A", SOURCE)]);
        let mut dispatch = host.begin(command("A"), CancelToken::new());
        let ready = dispatch.next(&host).unwrap().unwrap();
        change(&mut host);
        let commit = dispatch.finish(&host, ready.run(snapshot())).unwrap();
        let outcome = refusal.map_or(SAID, Outcome::Refused);
        assert_eq!(commit.is_some(), outcome == SAID, "{label}");
        assert_eq!(
            summary(&dispatch.into_runs()),
            [row("A", &[], outcome)],
            "{label}"
        );
    }

    // Widening a review on unchanged text still allows the in-flight run.
    let mut widened = host(64, &[]);
    widened.insert(Script::new("A", SOURCE).unwrap());
    widened.approve("A", [Grant::Message].into()).unwrap();
    let mut dispatch = widened.begin(command("A"), CancelToken::new());
    let ready = dispatch.next(&widened).unwrap().unwrap();
    widened.approve("A", both()).unwrap();
    let commit = dispatch.finish(&widened, ready.run(snapshot())).unwrap();
    assert!(commit.is_some());
    assert_eq!(summary(&dispatch.into_runs()), [row("A", &[], SAID)]);

    // A quiet run whose review was withdrawn mid-flight is refused, not completed.
    let mut quiet = host(64, &[("Q", QUIET)]);
    let mut dispatch = quiet.begin(command("Q"), CancelToken::new());
    let ready = dispatch.next(&quiet).unwrap().unwrap();
    assert!(quiet.revoke("Q"));
    assert!(
        dispatch
            .finish(&quiet, ready.run(snapshot()))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        summary(&dispatch.into_runs()),
        [row("Q", &[], Outcome::Refused(Refusal::Unreviewed))]
    );
}

#[test]
fn a_token_raised_between_steps_commits_nothing() {
    // A run with no heap ends as out of memory once it starts, so its
    // outcome shows the token stopped it first.
    let cancel = CancelToken::new();
    let mut empty = ScriptHost::new(Limits {
        memory: 0,
        ..Limits::default()
    });
    empty.insert(Script::new("A", SAY).unwrap());
    empty.approve("A", [Grant::Message].into()).unwrap();
    let mut dispatch = empty.begin(command("A"), cancel.clone());
    let ready = dispatch.next(&empty).unwrap().unwrap();
    cancel.cancel();
    assert!(
        dispatch
            .finish(&empty, ready.run(snapshot()))
            .unwrap()
            .is_none()
    );
    let cancelled = Outcome::Failed(ScriptError::Cancelled);
    assert_eq!(
        summary(&dispatch.into_runs()),
        [row("A", &[], cancelled.clone())]
    );

    // A token raised after a clean run takes precedence over a review withdrawal.
    let cancel = CancelToken::new();
    let mut host = host(64, &[("A", SAY), ("Broken", BROKEN)]);
    let mut dispatch = host.begin(command("A"), cancel.clone());
    let executed = dispatch.next(&host).unwrap().unwrap().run(snapshot());
    cancel.cancel();
    assert!(host.revoke("A"));
    assert!(dispatch.finish(&host, executed).unwrap().is_none());
    assert_eq!(summary(&dispatch.into_runs()), [row("A", &[], cancelled)]);

    // A token raised after a script failed preserves the script's own error.
    let cancel = CancelToken::new();
    let mut dispatch = host.begin(command("Broken"), cancel.clone());
    let executed = dispatch.next(&host).unwrap().unwrap().run(snapshot());
    cancel.cancel();
    assert!(dispatch.finish(&host, executed).unwrap().is_none());
    let runs = dispatch.into_runs();
    assert!(
        matches!(&runs[0].outcome, Outcome::Failed(ScriptError::Runtime(message))
            if message.contains("broken on purpose")),
        "{runs:?}"
    );
}

#[test]
fn steps_must_come_from_the_dispatch_its_host_and_one_run_at_a_time() {
    // Two default hosts still carry distinct ids.
    assert_eq!(
        ScriptHost::default()
            .begin(command("A"), CancelToken::new())
            .next(&ScriptHost::default())
            .unwrap_err(),
        DispatchError::OtherHost
    );

    let host = host(64, &[("A", SAY), ("B", SAY)]);
    let other = self::host(64, &[("A", SAY)]);
    // A run, and a commit, of another dispatch on the same host.
    let foreign = || {
        host.begin(command("B"), CancelToken::new())
            .next(&host)
            .unwrap()
            .unwrap()
            .run(snapshot())
    };
    let mut stranger = host.begin(command("B"), CancelToken::new());
    let ready = stranger.next(&host).unwrap().unwrap();
    let strange = stranger
        .finish(&host, ready.run(snapshot()))
        .unwrap()
        .unwrap();

    let mut dispatch = host.begin(command("A"), CancelToken::new());
    assert_eq!(dispatch.next(&other).unwrap_err(), DispatchError::OtherHost);
    assert_eq!(
        dispatch.finish(&host, foreign()).unwrap_err(),
        DispatchError::OtherDispatch
    );
    let ready = dispatch.next(&host).unwrap().unwrap();
    assert_eq!(dispatch.next(&host).unwrap_err(), DispatchError::InFlight);
    assert_eq!(
        dispatch.finish(&other, foreign()).unwrap_err(),
        DispatchError::OtherHost
    );
    assert_eq!(
        dispatch.finish(&host, foreign()).unwrap_err(),
        DispatchError::OtherDispatch
    );
    // None of that disturbed the run in flight.
    let commit = dispatch
        .finish(&host, ready.run(snapshot()))
        .unwrap()
        .unwrap();
    // Next refuses until this commit's cause is passed to raise.
    assert_eq!(dispatch.next(&host).unwrap_err(), DispatchError::InFlight);
    assert_eq!(
        dispatch.finish(&host, foreign()).unwrap_err(),
        DispatchError::OtherDispatch
    );
    assert_eq!(
        dispatch.raise(&strange.cause, [command("B")]).unwrap_err(),
        DispatchError::OtherDispatch
    );
    assert_eq!(dispatch.next(&host).unwrap_err(), DispatchError::InFlight);
    dispatch.raise(&commit.cause, []).unwrap();
    assert_eq!(
        dispatch.finish(&host, foreign()).unwrap_err(),
        DispatchError::OtherDispatch
    );
    assert!(dispatch.next(&host).unwrap().is_none());
    assert_eq!(summary(&dispatch.into_runs()), [row("A", &[], SAID)]);
    for (error, text) in [
        (
            DispatchError::OtherHost,
            "the dispatch began on another host",
        ),
        (
            DispatchError::OtherDispatch,
            "the run or cause belongs to another dispatch",
        ),
        (
            DispatchError::InFlight,
            "a run is in flight or its commit has not been applied; finish it first",
        ),
    ] {
        assert_eq!(error.to_string(), text);
    }
}
