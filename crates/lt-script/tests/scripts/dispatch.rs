//! How one dispatch orders its runs: the checks before each run, the run
//! budget, and the breadth-first queue of triggers that commits raise.

use std::cell::Cell;
use std::collections::BTreeMap;

use lt_script::{
    Batch, Call, CancelToken, Coordinator, Grant, Limits, Outcome, Refusal, Run, Script,
    ScriptError, ScriptHost, Snapshot, Trigger,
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
    let mut reader = Fanout::new(&[("A", &["B", "Missing", "C"]), ("B", &["D"]), ("C", &["E"])]);
    let runs = host.dispatch(command("A"), &mut reader, &CancelToken::new());
    assert_eq!(
        summary(&runs),
        [
            row("A", &[], SAID),
            row("B", &["A"], SAID),
            row("C", &["A"], SAID),
            row("D", &["A", "B"], SAID),
            row("E", &["A", "C"], SAID),
        ]
    );
    assert_eq!(reader.committed, ["A", "B", "C", "D", "E"]);
    assert_eq!(reader.snapshots.get(), 5);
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
