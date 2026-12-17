//! The script registry, its review gate and the queue of triggered runs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::runtime::{self, ScriptError};
use crate::script::{Approval, Refusal, Script, UndeclaredGrant};
use crate::snapshot::{Batch, Operation, Scalar, Snapshot};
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
    /// Scripts one dispatch runs, the first included, whether it blocks or
    /// goes a step at a time. Triggers raised past it are `Skipped`, so a
    /// cascade of scripts that do not re-enter themselves still ends within
    /// `runs` times `time`.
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
    /// The script's text is no longer the text the review was for.
    #[error("the script changed after it was shown; review it again")]
    Stale,
}

struct Entry {
    script: Script,
    approval: Option<Approval>,
}

impl Entry {
    fn gate(&self) -> Result<&BTreeSet<Grant>, Refusal> {
        self.approval
            .as_ref()
            .ok_or(Refusal::Unreviewed)?
            .check(&self.script)
    }
}

/// Ids that tie a dispatch to its host and a run to its dispatch, unique
/// within the process.
fn fresh_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The scripts a profile has, by stem, and their reviews.
pub struct ScriptHost {
    id: u64,
    scripts: BTreeMap<String, Entry>,
    limits: Limits,
}

impl Default for ScriptHost {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl ScriptHost {
    /// A host without scripts, running each with `limits`.
    pub fn new(limits: Limits) -> Self {
        Self {
            id: fresh_id(),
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

    /// Records an approval of the text whose SHA-256 is `digest`: the text a
    /// person was shown, or the text a saved review names. Refuses with
    /// [`ReviewError::Stale`], approving nothing, when the script's current
    /// text is another.
    pub fn approve_exact(
        &mut self,
        stem: &str,
        digest: [u8; 32],
        grants: BTreeSet<Grant>,
    ) -> Result<(), ReviewError> {
        let entry = self
            .scripts
            .get_mut(stem)
            .ok_or_else(|| ReviewError::Unknown(stem.to_owned()))?;
        if entry.script.digest() != digest {
            return Err(ReviewError::Stale);
        }
        entry.approval = Some(Approval::new(&entry.script, grants)?);
        Ok(())
    }

    /// Takes a script and its review out of the host. A run of it that is
    /// in flight is refused at its commit. Returns whether there was one.
    pub fn remove(&mut self, stem: &str) -> bool {
        self.scripts.remove(stem).is_some()
    }

    /// The script with this stem, exactly as it would run.
    pub fn script(&self, stem: &str) -> Option<&Script> {
        self.scripts.get(stem).map(|entry| &entry.script)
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

    /// Starts a dispatch of `call` that the caller drives a step at a time:
    /// the host's reviews may change between steps, and the caller takes the
    /// snapshot, executes each run where it likes and applies each batch.
    /// `cancel` stops every run of the dispatch.
    pub fn begin(&self, call: Call, cancel: CancelToken) -> Dispatch {
        Dispatch {
            host: self.id,
            id: fresh_id(),
            queue: VecDeque::from([(call, Vec::new())]),
            budget: self.limits.runs,
            cancel,
            state: State::Idle,
            runs: Vec::new(),
        }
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
        self.drive(call, coordinator, cancel, |ready, snapshot| {
            ready.run(snapshot)
        })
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
        self.drive(call, coordinator, cancel, |ready, snapshot| {
            ready.run_supervised(snapshot, worker)
        })
    }

    /// A whole dispatch on this thread, with the coordinator taking each
    /// snapshot and applying each batch as soon as its run ends.
    fn drive(
        &self,
        call: Call,
        coordinator: &mut impl Coordinator,
        cancel: &CancelToken,
        execute: impl Fn(Ready, Snapshot) -> Executed,
    ) -> Vec<Run> {
        const STEPS: &str = "this host began the dispatch and finishes each run before the next";
        let mut dispatch = self.begin(call, cancel.clone());
        while let Some(ready) = dispatch.next(self).expect(STEPS) {
            let executed = execute(ready, coordinator.snapshot());
            if let Some(Commit { batch, cause }) = dispatch.finish(self, executed).expect(STEPS) {
                let raised = coordinator.commit(batch);
                dispatch.raise(&cause, raised).expect(STEPS);
            }
        }
        dispatch.into_runs()
    }

    /// Whether the review a run started under still allows its batch: the
    /// script's current text is the text that ran, still approved with every
    /// grant the run had.
    fn recheck(
        &self,
        stem: &str,
        digest: [u8; 32],
        grants: &BTreeSet<Grant>,
    ) -> Result<(), Refusal> {
        let entry = self.scripts.get(stem).ok_or(Refusal::Unreviewed)?;
        let allowed = entry.gate()?;
        if entry.script.digest() != digest {
            Err(Refusal::Changed)
        } else if grants.is_subset(allowed) {
            Ok(())
        } else {
            Err(Refusal::GrantsExpanded)
        }
    }
}

/// Why a dispatch refused a step. Each is a mistake in the caller's loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DispatchError {
    /// The dispatch began on another host.
    #[error("the dispatch began on another host")]
    OtherHost,
    /// The run or the cause came from another dispatch.
    #[error("the run or cause belongs to another dispatch")]
    OtherDispatch,
    /// A run is still in flight, or its commit has not been applied yet.
    #[error("a run is in flight or its commit has not been applied; finish it first")]
    InFlight,
}

/// One call and the runs its commits trigger, driven by the caller one run
/// at a time: [`Dispatch::next`] hands out a [`Ready`] run, the caller runs
/// it against a snapshot, [`Dispatch::finish`] returns the batch to apply,
/// and [`Dispatch::raise`] queues what applying it raised. Within one
/// dispatch, [`Dispatch::next`] refuses until the previous run finishes and
/// any commit it returned has been applied and passed to [`Dispatch::raise`].
/// Dropping a [`Ready`], [`Executed`] or [`Commit`] without completing its
/// step leaves the dispatch waiting; drop the dispatch to abandon it. The
/// checks, the run budget and the record of runs stay with the dispatch, so
/// they match [`ScriptHost::dispatch`], which is this loop on one thread.
#[derive(Debug)]
pub struct Dispatch {
    host: u64,
    id: u64,
    queue: VecDeque<(Call, Vec<Trigger>)>,
    budget: usize,
    cancel: CancelToken,
    state: State,
    runs: Vec<Run>,
}

/// Where a dispatch is in its one-run-at-a-time cycle.
#[derive(Debug)]
enum State {
    /// Ready to hand out the next queued run.
    Idle,
    /// Waiting for [`Dispatch::finish`] on this run.
    Running(InFlight),
    /// Waiting for [`Dispatch::raise`] with this commit's [`Cause`] so the
    /// next snapshot sees its effects.
    AwaitingApply(u64),
}

/// The run a [`Ready`] stands for, as the dispatch handed it out.
#[derive(Debug)]
struct InFlight {
    ticket: u64,
    trigger: Trigger,
    chain: Vec<Trigger>,
    digest: [u8; 32],
    grants: BTreeSet<Grant>,
}

impl Dispatch {
    /// Takes queued triggers in order, records each that ends without
    /// running (suppressed, refused by the host's current review, skipped
    /// past the run budget, or cancelled before it starts), and returns the
    /// first that may run. A trigger that names no script leaves no record.
    /// `None` means nothing is queued: the dispatch ends unless a later
    /// commit raises more.
    pub fn next(&mut self, host: &ScriptHost) -> Result<Option<Ready>, DispatchError> {
        if host.id != self.host {
            return Err(DispatchError::OtherHost);
        }
        if !matches!(self.state, State::Idle) {
            return Err(DispatchError::InFlight);
        }
        while let Some((call, chain)) = self.queue.pop_front() {
            let Some(entry) = host.scripts.get(call.trigger.stem()) else {
                continue;
            };
            match self.check(entry, &call.trigger, &chain) {
                Err(outcome) => self.runs.push(Run {
                    trigger: call.trigger,
                    chain,
                    outcome,
                }),
                Ok(grants) => {
                    let ticket = fresh_id();
                    self.state = State::Running(InFlight {
                        ticket,
                        trigger: call.trigger,
                        chain,
                        digest: entry.script.digest(),
                        grants: grants.clone(),
                    });
                    return Ok(Some(Ready {
                        ticket,
                        script: entry.script.clone(),
                        grants: grants.clone(),
                        args: call.args,
                        limits: host.limits,
                        cancel: self.cancel.clone(),
                    }));
                }
            }
        }
        Ok(None)
    }

    /// The grants a run gets, or how it ends without running.
    fn check<'a>(
        &mut self,
        entry: &'a Entry,
        trigger: &Trigger,
        chain: &[Trigger],
    ) -> Result<&'a BTreeSet<Grant>, Outcome> {
        // A script is one handler, whether its event or its own command
        // started it.
        let stem = trigger.stem();
        if chain.iter().any(|earlier| earlier.stem() == stem) {
            return Err(Outcome::Suppressed);
        }
        let grants = entry.gate().map_err(Outcome::Refused)?;
        self.budget = self.budget.checked_sub(1).ok_or(Outcome::Skipped)?;
        if self.cancel.is_cancelled() {
            return Err(Outcome::Failed(ScriptError::Cancelled));
        }
        Ok(grants)
    }

    /// Ends the run in flight and records it. A failed run, a raised token
    /// or a review that no longer allows the text and grants that ran
    /// commits nothing; otherwise returns the run's batch, unless it is
    /// empty, for the caller to apply before the next run. When a commit is
    /// returned, [`Dispatch::next`] refuses until [`Dispatch::raise`] is
    /// called with its [`Cause`].
    pub fn finish(
        &mut self,
        host: &ScriptHost,
        executed: Executed,
    ) -> Result<Option<Commit>, DispatchError> {
        if host.id != self.host {
            return Err(DispatchError::OtherHost);
        }
        let InFlight {
            trigger,
            chain,
            digest,
            grants,
            ..
        } = match std::mem::replace(&mut self.state, State::Idle) {
            State::Running(in_flight) if in_flight.ticket == executed.ticket => in_flight,
            other => {
                self.state = other;
                return Err(DispatchError::OtherDispatch);
            }
        };
        // A cancellation that lands after the last safepoint still keeps the
        // batch from the coordinator.
        let result = match executed.result {
            Ok(_) if self.cancel.is_cancelled() => Err(ScriptError::Cancelled),
            other => other,
        };
        let (outcome, commit) = match result {
            Err(error) => (Outcome::Failed(error), None),
            Ok(operations) => match host.recheck(trigger.stem(), digest, &grants) {
                Err(refusal) => (Outcome::Refused(refusal), None),
                Ok(()) if operations.is_empty() => (Outcome::Completed { operations: 0 }, None),
                Ok(()) => {
                    let mut caused = chain.clone();
                    caused.push(trigger.clone());
                    let outcome = Outcome::Completed {
                        operations: operations.len(),
                    };
                    let commit_id = fresh_id();
                    self.state = State::AwaitingApply(commit_id);
                    let commit = Commit {
                        batch: Batch {
                            trigger: trigger.clone(),
                            operations,
                        },
                        cause: Cause {
                            dispatch: self.id,
                            commit: commit_id,
                            chain: caused,
                        },
                    };
                    (outcome, Some(commit))
                }
            },
        };
        self.runs.push(Run {
            trigger,
            chain,
            outcome,
        });
        Ok(commit)
    }

    /// Queues the triggers that applying a commit raised, in order, each
    /// with the chain behind that commit. Calling this with the pending
    /// commit's [`Cause`] marks the commit applied so [`Dispatch::next`] may
    /// proceed. Later triggers for the same commit (such as a page change
    /// once its page has loaded) may be passed with a cloned cause at any
    /// time, even while another run is in flight.
    pub fn raise(
        &mut self,
        cause: &Cause,
        calls: impl IntoIterator<Item = Call>,
    ) -> Result<(), DispatchError> {
        if cause.dispatch != self.id {
            return Err(DispatchError::OtherDispatch);
        }
        if matches!(self.state, State::AwaitingApply(id) if id == cause.commit) {
            self.state = State::Idle;
        }
        self.queue
            .extend(calls.into_iter().map(|call| (call, cause.chain.clone())));
        Ok(())
    }

    /// Takes the runs recorded so far, in the order they ended, without
    /// ending the dispatch.
    pub fn take_runs(&mut self) -> Vec<Run> {
        std::mem::take(&mut self.runs)
    }

    /// The remaining recorded runs, in the order they ended.
    pub fn into_runs(self) -> Vec<Run> {
        self.runs
    }
}

/// An approved run waiting for its snapshot. It owns what the run needs,
/// so it can execute on another thread while the host stays free.
#[derive(Debug)]
pub struct Ready {
    ticket: u64,
    script: Script,
    grants: BTreeSet<Grant>,
    args: Vec<Scalar>,
    limits: Limits,
    cancel: CancelToken,
}

impl Ready {
    /// Runs the script in this process against `snapshot`. A raised token
    /// ends the run before it starts.
    pub fn run(self, snapshot: Snapshot) -> Executed {
        self.execute(|ready| {
            runtime::run(
                &ready.script,
                &ready.grants,
                snapshot,
                &ready.args,
                &ready.limits,
                &ready.cancel,
            )
        })
    }

    /// Runs the script in a fresh supervised worker against `snapshot`. A
    /// raised token ends the run before the worker starts.
    #[cfg(all(unix, feature = "worker"))]
    pub fn run_supervised(self, snapshot: Snapshot, worker: &crate::ScriptWorker) -> Executed {
        self.execute(|ready| {
            worker.run(
                &ready.script,
                &ready.grants,
                &snapshot,
                &ready.args,
                ready.limits,
                &ready.cancel,
            )
        })
    }

    fn execute(self, run: impl FnOnce(&Self) -> Result<Vec<Operation>, ScriptError>) -> Executed {
        let result = if self.cancel.is_cancelled() {
            Err(ScriptError::Cancelled)
        } else {
            run(&self)
        };
        Executed {
            ticket: self.ticket,
            result,
        }
    }
}

/// What a [`Ready`] run produced, for [`Dispatch::finish`] to judge. Only a
/// run makes one.
#[derive(Debug)]
pub struct Executed {
    ticket: u64,
    result: Result<Vec<Operation>, ScriptError>,
}

/// A batch to apply, with what caused it.
#[derive(Debug)]
pub struct Commit {
    /// The operations to apply in order, without interleaving other changes.
    pub batch: Batch,
    /// What to pass to [`Dispatch::raise`] with the triggers applying the
    /// batch raises.
    pub cause: Cause,
}

/// The chain of triggers behind a commit, so the triggers it raises keep
/// suppression however late they arrive.
#[derive(Clone, Debug)]
pub struct Cause {
    dispatch: u64,
    commit: u64,
    chain: Vec<Trigger>,
}
