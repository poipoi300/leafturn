//! The reader-side coordinator for reviewed Luau handlers.

use std::collections::{BTreeSet, VecDeque};
#[cfg(target_os = "linux")]
use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, Entity, Subscription, Task, Window};
use lt_command::ScriptEvent;
use lt_core::{page_order::PageHandle, reading::Turn, spread::PagePortion};
use lt_script::{
    Call, CancelToken, Cause, Commit, Dispatch, Executed, Grant, Ready, Refusal, ReviewError, Run,
    Scalar, Script, ScriptHost, Snapshot, Trigger,
};

use super::{LoadedFrame, ReaderView};

mod bridge;
mod profile;
#[cfg(test)]
pub(crate) mod test_profile;

pub use profile::{Listed, ReviewState};

const QUEUED_CALLS: usize = 64;
const RECENT_RUNS: usize = 128;
const DISPATCH_ORDER: &str = "one reader drives its host and dispatch in order";

/// The scripts and reviews shared with a reader. A script must be inserted
/// and explicitly approved before it can run. Replacing source never approves it.
pub struct ScriptsModel {
    host: ScriptHost,
    executor: Executor,
    /// The folder and review file of an installed registry.
    profile: Option<profile::Profile>,
    listing: profile::Listing,
}

#[derive(Clone)]
enum Executor {
    #[cfg(target_os = "linux")]
    Supervised(Arc<lt_script::ScriptWorker>),
    #[cfg(test)]
    InProcess(Option<async_channel::Receiver<()>>),
}

impl Executor {
    async fn run(self, ready: Ready, snapshot: Snapshot) -> Executed {
        match self {
            #[cfg(target_os = "linux")]
            Self::Supervised(worker) => ready.run_supervised(snapshot, &worker),
            #[cfg(test)]
            Self::InProcess(gate) => {
                if let Some(gate) = gate {
                    let _ = gate.recv().await;
                }
                ready.run(snapshot)
            }
        }
    }
}

impl ScriptsModel {
    /// Uses a trusted executable for every run. Prepare source separately
    /// with the worker off the UI thread before requesting approval.
    #[cfg(target_os = "linux")]
    pub fn supervised(worker: lt_script::ScriptWorker, limits: lt_script::Limits) -> Self {
        Self::in_memory(
            ScriptHost::new(limits),
            Executor::Supervised(Arc::new(worker)),
        )
    }

    fn in_memory(host: ScriptHost, executor: Executor) -> Self {
        Self {
            host,
            executor,
            profile: None,
            listing: profile::Listing::in_memory(),
        }
    }

    /// Adds source to review, keeping any prior approval tied to its old digest.
    pub fn insert(&mut self, script: Script) {
        self.host.insert(script);
    }

    /// Records the user's review of the current source and selected grants.
    ///
    /// # Errors
    ///
    /// The stem must exist and the source must declare every selected grant.
    pub fn approve(&mut self, stem: &str, grants: BTreeSet<Grant>) -> Result<(), ReviewError> {
        self.host.approve(stem, grants)
    }

    /// Withdraws approval. An in-flight handler loses permission to commit.
    pub fn revoke(&mut self, stem: &str) -> bool {
        self.host.revoke(stem)
    }

    /// The current review result, or no result if the stem is unknown.
    pub fn gate(&self, stem: &str) -> Option<Result<&BTreeSet<Grant>, Refusal>> {
        self.host.gate(stem)
    }
}

#[derive(Default)]
pub(super) struct ScriptCoordinator {
    model: Option<Entity<ScriptsModel>>,
    /// Runs the start-up hook and queued triggers once the registry loads.
    observed: Option<Subscription>,
    active: Option<ActiveDispatch>,
    queued: VecDeque<Call>,
    runs: VecDeque<Run>,
    /// Events raised synchronously by the operations currently applying.
    applying: Option<Vec<BatchEvent>>,
    applying_frame: bool,
    awaiting_book_loaded: bool,
    pages: bridge::Pages,
}

struct ActiveDispatch {
    dispatch: Dispatch,
    cancel: CancelToken,
    worker: Option<Task<()>>,
    navigation: Option<PendingNavigation>,
}

impl Drop for ActiveDispatch {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct PendingNavigation {
    cause: Cause,
    last: u64,
    events: Vec<BatchEvent>,
}

enum BatchEvent {
    Immediate(Call),
    Frame { intent: u64, calls: Vec<Call> },
}

fn batch_calls(events: Vec<BatchEvent>) -> Vec<Call> {
    let mut calls = Vec::new();
    for event in events {
        match event {
            BatchEvent::Immediate(call) => calls.push(call),
            BatchEvent::Frame { calls: frame, .. } => calls.extend(frame),
        }
    }
    calls
}

impl ScriptCoordinator {
    pub(super) fn attached(&self) -> bool {
        self.model.is_some()
    }

    pub(super) fn applying_batch(&self) -> bool {
        self.applying.is_some()
    }

    fn cancel(&mut self) {
        self.queued.clear();
        if let Some(active) = &self.active
            && active.navigation.is_some()
        {
            // The commands already ran. Keep their frame answers in this
            // dispatch so they cannot restart a handler as new root events.
            active.cancel.cancel();
        } else {
            self.active = None;
        }
    }

    fn record(&mut self, runs: Vec<Run>) {
        for run in runs {
            if self.runs.len() == RECENT_RUNS {
                self.runs.pop_front();
            }
            self.runs.push_back(run);
        }
    }
}

impl ReaderView {
    /// Gives this reader a reviewed script registry and its execution backend.
    /// Replacing the registry cancels work queued against the old one.
    /// Triggers wait for an installed registry's first scan, and the first
    /// reader to see it finish runs the start-up hook.
    pub fn attach_scripts(
        &mut self,
        model: Entity<ScriptsModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_scripts();
        self.scripts.observed = Some(cx.observe_in(&model, window, |view, _, window, cx| {
            view.scripts_changed(window, cx);
        }));
        self.scripts.model = Some(model);
        self.scripts_changed(window, cx);
    }

    fn scripts_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.scripts.model.clone() else {
            return;
        };
        if model.update(cx, |model, _| model.take_startup()) {
            self.trigger_script(Call::new(Trigger::Event(ScriptEvent::Startup)), window, cx);
        }
        self.pump_scripts(window, cx);
    }

    /// Whether a script registry is attached to this reader.
    pub fn has_scripts(&self) -> bool {
        self.scripts.attached()
    }

    /// Stops further callbacks and discards queued triggers. A turn already
    /// sent to the loader is tracked until its answer can be consumed.
    pub fn cancel_scripts(&mut self) {
        self.scripts.cancel();
    }

    pub(super) fn detach_scripts(&mut self) {
        self.cancel_scripts();
        self.scripts.active = None;
        self.scripts.model = None;
        self.scripts.observed = None;
        self.scripts.awaiting_book_loaded = false;
        self.scripts.pages = bridge::Pages::default();
    }

    /// Returns recent script results in completion order and clears the log.
    pub fn take_script_runs(&mut self) -> Vec<Run> {
        self.scripts.runs.drain(..).collect()
    }

    /// Queues a command script by file stem. Returns whether it was queued.
    /// The review still has to allow the run and its eventual commit.
    pub fn run_script_command(
        &mut self,
        stem: String,
        args: Vec<Scalar>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.trigger_script(
            Call {
                trigger: Trigger::Command(stem),
                args,
            },
            window,
            cx,
        )
    }

    fn trigger_script(&mut self, call: Call, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(model) = &self.scripts.model else {
            return false;
        };
        let model = model.read(cx);
        // Before the first scan no stem is known yet; the call waits.
        if (model.loaded() && model.gate(call.trigger.stem()).is_none())
            || self.scripts.queued.len() == QUEUED_CALLS
        {
            return false;
        }
        self.scripts.queued.push_back(call);
        self.pump_scripts(window, cx);
        true
    }

    pub(super) fn script_event(&mut self, call: Call, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(raised) = &mut self.scripts.applying {
            raised.push(BatchEvent::Immediate(call));
        } else {
            self.trigger_script(call, window, cx);
        }
    }

    fn pump_scripts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A remembered ZIP preview uses a synthetic ordinal and page count.
        // Wait for the completed listing before giving scripts a book snapshot.
        if self.provisional || self.scripts.applying_batch() {
            return;
        }
        let Some(model) = self.scripts.model.clone() else {
            return;
        };
        if !model.read(cx).loaded() {
            return;
        }
        loop {
            let mut opening_pages = None;
            if self.scripts.active.is_none() {
                opening_pages = self.take_opening_pages(window, cx);
                let call = if opening_pages.is_some() {
                    Some(Call::new(Trigger::Event(ScriptEvent::BookLoaded)))
                } else {
                    self.scripts.queued.pop_front()
                };
                let Some(call) = call else {
                    return;
                };
                let cancel = CancelToken::new();
                self.scripts.active = Some(ActiveDispatch {
                    dispatch: model.read(cx).host.begin(call, cancel.clone()),
                    cancel,
                    worker: None,
                    navigation: None,
                });
            }
            let active = self.scripts.active.as_mut().expect(DISPATCH_ORDER);
            if active.worker.is_some() || active.navigation.is_some() {
                return;
            }
            let ready = active
                .dispatch
                .next(&model.read(cx).host)
                .expect(DISPATCH_ORDER);
            let cancel = active.cancel.clone();
            let runs = active.dispatch.take_runs();
            self.scripts.record(runs);
            let Some(ready) = ready else {
                self.scripts.active = None;
                continue;
            };
            let pages = opening_pages
                .unwrap_or_else(|| self.script_view_pages(self.viewport_rect(window), cx));
            let snapshot = self.script_snapshot(pages);
            let executor = model.read(cx).executor.clone();
            let run = cx.background_spawn(executor.run(ready, snapshot));
            let task = cx.spawn_in(window, async move |reader, cx| {
                let executed = run.await;
                if !cancel.is_cancelled() {
                    let _ = reader.update_in(cx, |view, window, cx| {
                        view.finish_script_run(executed, window, cx);
                    });
                }
            });
            self.scripts.active.as_mut().expect(DISPATCH_ORDER).worker = Some(task);
            return;
        }
    }

    fn finish_script_run(
        &mut self,
        executed: Executed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = self.scripts.model.as_ref().expect(DISPATCH_ORDER).read(cx);
        let active = self.scripts.active.as_mut().expect(DISPATCH_ORDER);
        active.worker = None;
        let commit = active
            .dispatch
            .finish(&model.host, executed)
            .expect(DISPATCH_ORDER);
        let mut runs = active.dispatch.take_runs();
        if let Some(commit) = commit
            && let Err(error) = self.apply_script_commit(commit, window, cx)
        {
            runs.last_mut().expect(DISPATCH_ORDER).outcome = lt_script::Outcome::Failed(error);
        }
        self.scripts.record(runs);
        self.pump_scripts(window, cx);
    }

    fn apply_script_commit(
        &mut self,
        commit: Commit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), lt_script::ScriptError> {
        let Commit { batch, cause } = commit;
        let operations = match bridge::operations(batch.operations) {
            Ok(operations) => operations,
            Err(error) => {
                self.raise_script_events(&cause, Vec::new());
                return Err(error);
            }
        };
        let before = self.intent;
        self.scripts.applying = Some(Vec::new());
        for operation in operations {
            let intent = self.intent;
            self.apply_script_operation(operation, window, cx);
            self.scripts
                .applying
                .as_mut()
                .expect(DISPATCH_ORDER)
                .extend((intent + 1..=self.intent).map(|intent| BatchEvent::Frame {
                    intent,
                    calls: Vec::new(),
                }));
        }
        let events = self.scripts.applying.take().expect(DISPATCH_ORDER);
        if before == self.intent {
            self.raise_script_events(&cause, batch_calls(events));
        } else {
            self.scripts
                .active
                .as_mut()
                .expect(DISPATCH_ORDER)
                .navigation = Some(PendingNavigation {
                cause,
                last: self.intent,
                events,
            });
        }
        Ok(())
    }

    fn raise_script_events(&mut self, cause: &Cause, calls: Vec<Call>) {
        self.scripts
            .active
            .as_mut()
            .expect(DISPATCH_ORDER)
            .dispatch
            .raise(cause, calls)
            .expect(DISPATCH_ORDER);
    }

    /// Routes frame events through the commit that caused them. An answer
    /// to the final navigation or a superseding one releases the commit wait.
    fn script_frame_applied(
        &mut self,
        answer: Option<u64>,
        calls: Vec<Call>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pending = self
            .scripts
            .active
            .as_mut()
            .and_then(|active| active.navigation.as_mut());
        if let Some(pending) = pending {
            let slot = pending.events.iter_mut().find_map(|event| match event {
                BatchEvent::Frame { intent, calls } if Some(*intent) == answer => Some(calls),
                _ => None,
            });
            if let Some(slot) = slot {
                slot.extend(calls);
            } else {
                for call in calls {
                    self.trigger_script(call, window, cx);
                }
            }
            let active = self.scripts.active.as_mut().expect(DISPATCH_ORDER);
            if answer.is_some_and(|id| id >= active.navigation.as_ref().expect(DISPATCH_ORDER).last)
            {
                if active.cancel.is_cancelled() {
                    self.scripts.active = None;
                } else {
                    let pending = active.navigation.take().expect(DISPATCH_ORDER);
                    self.raise_script_events(&pending.cause, batch_calls(pending.events));
                }
                self.pump_scripts(window, cx);
            }
        } else {
            for call in calls {
                self.script_event(call, window, cx);
            }
        }
    }
}

pub(super) fn page_changed() -> Call {
    Call::new(Trigger::Event(ScriptEvent::PageChanged))
}

pub(super) fn page_end(turn: Turn) -> Call {
    Call {
        trigger: Trigger::Event(ScriptEvent::PageEnd),
        args: vec![Scalar::Integer(match turn {
            Turn::Previous => -1,
            Turn::Next => 1,
        })],
    }
}

pub(super) struct ScriptFrame {
    previous: Vec<SeenPage>,
    opening: bool,
    answer: Option<u64>,
    edge: Option<Turn>,
}

struct SeenPage {
    index: usize,
    portion: PagePortion,
    handle: Option<PageHandle>,
}

impl SeenPage {
    fn same_page(&self, other: &Self) -> bool {
        self.portion == other.portion
            && match (self.handle, other.handle) {
                (Some(left), Some(right)) => left == right,
                // A provisional frame can acquire its listing without
                // changing what the reader is showing.
                _ => self.index == other.index,
            }
    }
}

impl ReaderView {
    fn take_opening_pages(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Vec<bridge::ScriptPage>> {
        if !self.scripts.awaiting_book_loaded {
            return None;
        }
        let pages = self.script_view_pages(self.viewport_rect(window), cx);
        if pages.is_empty() {
            return None;
        }
        self.scripts.awaiting_book_loaded = false;
        Some(pages)
    }

    pub(super) fn script_boundary(
        &mut self,
        turn: Turn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scripts.attached() && self.frame.is_some() && !self.scripts.awaiting_book_loaded {
            self.script_event(page_end(turn), window, cx);
        }
    }

    pub(super) fn before_script_frame(
        &mut self,
        update: &Result<LoadedFrame, String>,
    ) -> Option<ScriptFrame> {
        if !self.scripts.attached() {
            return None;
        }
        // Listing errors may be followed by successful navigation. Only
        // navigation answers and the loader's shutdown settle script turns.
        let frame = update.as_ref().ok()?;
        if frame.refinement && !self.scripts.awaiting_book_loaded {
            return None;
        }
        let (answer, edge) = if frame.refinement {
            (None, None)
        } else {
            (
                frame.intent.or(frame.answers),
                frame
                    .edge
                    .filter(|_| frame.intent.is_none_or(|intent| intent == self.intent)),
            )
        };
        self.scripts.applying_frame = true;
        Some(ScriptFrame {
            previous: self.script_visible_pages(),
            opening: self.frame.is_none(),
            answer,
            edge,
        })
    }

    pub(super) fn after_script_frame(
        &mut self,
        frame: Option<ScriptFrame>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(frame) = frame else { return };
        self.scripts.applying_frame = false;
        let current = self.script_visible_pages();
        let mut calls = Vec::new();
        let was_open = !frame.opening && !self.scripts.awaiting_book_loaded;
        if frame.opening && self.frame.is_some() {
            self.scripts.awaiting_book_loaded = true;
        }
        if was_open
            && !current.is_empty()
            && (current.len() != frame.previous.len()
                || !current
                    .iter()
                    .zip(&frame.previous)
                    .all(|(left, right)| left.same_page(right)))
        {
            calls.push(page_changed());
        }
        if was_open {
            calls.extend(frame.edge.map(page_end));
        }
        self.script_frame_applied(frame.answer, calls, window, cx);
        self.pump_scripts(window, cx);
    }

    fn script_visible_pages(&self) -> Vec<SeenPage> {
        let at = |index, portion| SeenPage {
            index,
            portion,
            handle: self
                .page_list
                .listing
                .as_ref()
                .and_then(|listing| listing.order().request(index))
                .map(lt_core::page_order::PageRequest::handle),
        };
        if self.strip.enabled {
            self.frame
                .iter()
                .map(|_| at(self.strip_active_page(), PagePortion::Whole))
                .collect()
        } else {
            self.visible
                .iter()
                .flatten()
                .map(|page| at(page.placement.index, page.placement.portion))
                .collect()
        }
    }

    pub(super) fn sync_strip_scripts(
        &mut self,
        changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.scripts.attached() || self.scripts.applying_frame {
            return;
        }
        if self.scripts.awaiting_book_loaded {
            self.pump_scripts(window, cx);
        } else if changed {
            self.script_event(page_changed(), window, cx);
        }
    }
}

#[cfg(test)]
mod tests;
