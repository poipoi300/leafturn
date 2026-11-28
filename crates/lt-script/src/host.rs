//! The script registry, its review gate and the queue of triggered runs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::runtime::{self, ScriptError};
use crate::script::{Approval, Refusal, Script, UndeclaredGrant};
use crate::snapshot::{Batch, Scalar, Snapshot};
use crate::{Grant, Trigger};

/// Resource limits for one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "worker", serde(deny_unknown_fields))]
pub struct Limits {
    /// Bytes the run's Luau heap may hold, the host's own tables included.
    /// Zero leaves no heap: the run ends as out of memory before it starts.
    pub memory: usize,
    /// Wall-time budget, including compilation. Supervision includes worker
    /// startup and transport. An unrepresentable duration is unlimited for
    /// in-process dispatch and rejected by supervised dispatch.
    pub time: Duration,
    /// Operations one batch may hold.
    pub operations: usize,
    /// Bytes of text one batch may hold, across setting values and messages.
    pub text: usize,
    /// Scripts one `dispatch` runs, the first included. Triggers raised
    /// past it are `Skipped`, so a cascade of scripts that do not re-enter
    /// themselves still ends within `runs` times `time`.
    pub runs: usize,
}

impl Default for Limits {
    /// 16 MiB, 100 ms, 256 operations, 64 KiB of text and 64 runs.
    fn default() -> Self {
        Self {
            memory: 16 << 20,
            time: Duration::from_millis(100),
            operations: 256,
            text: 64 << 10,
            runs: 64,
        }
    }
}

/// Stops runs in progress. Clones share one signal, which any thread may
/// raise. In-process runs check it at Luau safepoints. Supervised runs
/// check it in the parent. Both check it before committing.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token nobody has raised.
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises the signal for every clone.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether the signal is raised.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// A trigger with the values `nv.Args` holds for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// What starts the run.
    pub trigger: Trigger,
    /// Arguments in order, from position 1.
    pub args: Vec<Scalar>,
}

impl Call {
    /// A call without arguments.
    pub fn new(trigger: Trigger) -> Self {
        Self {
            trigger,
            args: Vec::new(),
        }
    }
}

/// The single coordinator that owns reader state.
pub trait Coordinator {
    /// The state the next callback reads.
    fn snapshot(&self) -> Snapshot;

    /// Applies a batch in order, without interleaving other changes, and
    /// returns the script triggers applying it raised, such as the
    /// `OnPageChanged` that a page turn causes.
    fn commit(&mut self, batch: Batch) -> Vec<Call>;
}

/// What became of one attempted run.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The script ended cleanly. A non-empty batch went to the coordinator.
    Completed {
        /// Operations committed.
        operations: usize,
    },
    /// The review gate kept the script from running.
    Refused(Refusal),
    /// The run failed; its batch was discarded.
    Failed(ScriptError),
    /// The script already ran earlier in this chain, so the run would feed
    /// itself.
    Suppressed,
    /// The dispatch had already run `Limits::runs` scripts.
    Skipped,
}

/// One attempted run.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// What asked for the run.
    pub trigger: Trigger,
    /// The triggers whose commits led here, oldest first. Empty for the
    /// call the host was given.
    pub chain: Vec<Trigger>,
    /// What happened.
    pub outcome: Outcome,
}

/// Why a review could not be recorded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReviewError {
    /// No script has this stem.
    #[error("there is no script `{0}`")]
    Unknown(String),
    /// The review allows a grant the script does not declare.
    #[error(transparent)]
    Undeclared(#[from] UndeclaredGrant),
}

struct Entry {
    script: Script,
    approval: Option<Approval>,
}

enum Executor<'a> {
    InProcess(&'a CancelToken),
    #[cfg(all(unix, feature = "worker"))]
    Worker(&'a crate::ScriptWorker, &'a CancelToken),
}

impl Executor<'_> {
    fn cancel(&self) -> &CancelToken {
        match self {
            Self::InProcess(cancel) => cancel,
            #[cfg(all(unix, feature = "worker"))]
            Self::Worker(_, cancel) => cancel,
        }
    }
}

impl Entry {
    fn gate(&self) -> Result<&BTreeSet<Grant>, Refusal> {
        self.approval
            .as_ref()
            .ok_or(Refusal::Unreviewed)?
            .check(&self.script)
    }
}

/// The scripts a profile has, by stem, and their reviews.
#[derive(Default)]
pub struct ScriptHost {
    scripts: BTreeMap<String, Entry>,
    limits: Limits,
}

impl ScriptHost {
    /// A host without scripts, running each with `limits`.
    pub fn new(limits: Limits) -> Self {
        Self {
            scripts: BTreeMap::new(),
            limits,
        }
    }

    /// Adds a script, or replaces the one with its stem. Nothing a script
    /// brings approves it: a new one starts unreviewed, and a replacement
    /// keeps the earlier approval, which no longer matches changed text.
    pub fn insert(&mut self, script: Script) {
        let stem = script.stem().to_owned();
        let approval = self.scripts.remove(&stem).and_then(|entry| entry.approval);
        self.scripts.insert(stem, Entry { script, approval });
    }

    /// Records the user's approval of the script's current text with
    /// `grants`.
    pub fn approve(&mut self, stem: &str, grants: BTreeSet<Grant>) -> Result<(), ReviewError> {
        let entry = self
            .scripts
            .get_mut(stem)
            .ok_or_else(|| ReviewError::Unknown(stem.to_owned()))?;
        entry.approval = Some(Approval::new(&entry.script, grants)?);
        Ok(())
    }

    /// Withdraws a script's approval, which disables it until it is
    /// reviewed again. Returns whether there was one.
    pub fn revoke(&mut self, stem: &str) -> bool {
        self.scripts
            .get_mut(stem)
            .is_some_and(|entry| entry.approval.take().is_some())
    }

    /// The grants a script would run with, or why it may not run. `None`
    /// when there is no such script.
    pub fn gate(&self, stem: &str) -> Option<Result<&BTreeSet<Grant>, Refusal>> {
        self.scripts.get(stem).map(Entry::gate)
    }

    /// Runs the script `call` names, then each script its commits trigger,
    /// in order. A run whose script already ran earlier in its chain is
    /// suppressed, so no handler re-enters itself through what it caused and
    /// no chain holds a script twice.
    pub fn dispatch(
        &self,
        call: Call,
        coordinator: &mut impl Coordinator,
        cancel: &CancelToken,
    ) -> Vec<Run> {
        self.dispatch_with(call, coordinator, Executor::InProcess(cancel))
    }

    /// Runs approved source in a fresh supervised worker for each callback.
    /// The caller owns the snapshot and the only commit point. This blocking
    /// headless API includes worker startup and transport in each run's deadline.
    #[cfg(all(unix, feature = "worker"))]
    pub fn dispatch_supervised(
        &self,
        call: Call,
        coordinator: &mut impl Coordinator,
        cancel: &CancelToken,
        worker: &crate::ScriptWorker,
    ) -> Vec<Run> {
        self.dispatch_with(call, coordinator, Executor::Worker(worker, cancel))
    }

    fn dispatch_with(
        &self,
        call: Call,
        coordinator: &mut impl Coordinator,
        executor: Executor<'_>,
    ) -> Vec<Run> {
        let mut runs = Vec::new();
        let mut budget = self.limits.runs;
        let mut queue = VecDeque::from([(call, Vec::new())]);
        while let Some((call, chain)) = queue.pop_front() {
            let Some(entry) = self.scripts.get(call.trigger.stem()) else {
                continue;
            };
            let (outcome, raised) =
                self.attempt(entry, &call, &chain, coordinator, &executor, &mut budget);
            if !raised.is_empty() {
                let mut next = chain.clone();
                next.push(call.trigger.clone());
                queue.extend(raised.into_iter().map(|raised| (raised, next.clone())));
            }
            runs.push(Run {
                trigger: call.trigger,
                chain,
                outcome,
            });
        }
        runs
    }

    fn attempt(
        &self,
        entry: &Entry,
        call: &Call,
        chain: &[Trigger],
        coordinator: &mut impl Coordinator,
        executor: &Executor<'_>,
        budget: &mut usize,
    ) -> (Outcome, Vec<Call>) {
        // A script is one handler, whether its event or its own command
        // started it.
        let stem = call.trigger.stem();
        if chain.iter().any(|earlier| earlier.stem() == stem) {
            return (Outcome::Suppressed, Vec::new());
        }
        let grants = match entry.gate() {
            Ok(grants) => grants,
            Err(refusal) => return (Outcome::Refused(refusal), Vec::new()),
        };
        let Some(left) = budget.checked_sub(1) else {
            return (Outcome::Skipped, Vec::new());
        };
        *budget = left;
        let cancel = executor.cancel();
        if cancel.is_cancelled() {
            return (Outcome::Failed(ScriptError::Cancelled), Vec::new());
        }
        let snapshot = coordinator.snapshot();
        let result = match executor {
            Executor::InProcess(_) => runtime::run(
                &entry.script,
                grants,
                snapshot,
                &call.args,
                &self.limits,
                cancel,
            ),
            #[cfg(all(unix, feature = "worker"))]
            Executor::Worker(worker, _) => worker.run(
                &entry.script,
                grants,
                &snapshot,
                &call.args,
                self.limits,
                cancel,
            ),
        };
        // A cancellation that lands after the last safepoint still keeps the
        // batch from the coordinator.
        let operations = match result {
            Ok(_) if cancel.is_cancelled() => Err(ScriptError::Cancelled),
            other => other,
        };
        match operations {
            Err(error) => (Outcome::Failed(error), Vec::new()),
            Ok(operations) if operations.is_empty() => {
                (Outcome::Completed { operations: 0 }, Vec::new())
            }
            Ok(operations) => {
                let count = operations.len();
                let raised = coordinator.commit(Batch {
                    trigger: call.trigger.clone(),
                    operations,
                });
                (Outcome::Completed { operations: count }, raised)
            }
        }
    }
}
