//! The profile's scripts: the folder they are read from, the reviews saved
//! beside it and the start-up hook. RFC 0009 is the contract.
//!
//! A scan reads `<stem>.luau` files and prepares each through the executor
//! off the UI thread. The host keeps its identity across scans, so a
//! dispatch in flight finishes against it; a script that left or changed is
//! refused at its commit. After each scan the host's approvals are exactly
//! the reviews whose digest matches the text now in the folder: those saved,
//! with this session's decisions over them, so a scan that read the file
//! before a decision was saved, or a save that failed, never undoes one.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use lt_command::ScriptEvent;
use lt_script::registry::{self, Review, Reviews, Store};
use lt_script::{Grant, Refusal, ReviewError, Script, ScriptHost};

use super::{Executor, ScriptsModel};

/// The time one file's preparation may take, worker start-up included.
#[cfg(target_os = "linux")]
const LOAD_TIME: std::time::Duration = std::time::Duration::from_secs(2);
/// Files prepared at once.
const LOADERS: usize = 4;

/// Where an installed registry reads scripts and saves reviews.
pub(super) struct Profile {
    folder: PathBuf,
    store: Store,
    writer: async_channel::Sender<Edit>,
    _results: Task<()>,
}

/// One change to the saved reviews, applied to the file as it is then.
#[derive(Clone)]
enum Edit {
    Approve(String, Review),
    Withdraw(String),
    /// Forgets the reviews of files that are gone.
    Forget(BTreeSet<String>),
}

/// What the last scan found, for the review page.
#[derive(Default)]
pub(super) struct Listing {
    /// Whether a scan has finished. An installed registry runs nothing
    /// before its first scan; one built in memory is loaded at once.
    pub(super) loaded: bool,
    pub(super) files: Vec<Listed>,
    pub(super) omitted: usize,
    /// The reviews as last read or saved.
    pub(super) reviews: Reviews,
    /// Why the folder or the review file could not be read.
    pub(super) problem: Option<String>,
    /// Why the last save failed.
    pub(super) save_error: Option<String>,
    /// This session's approvals (`Some`) and withdrawals (`None`), by stem,
    /// laid over the reviews each scan reads.
    decided: BTreeMap<String, Option<Review>>,
    /// Whether the start-up hook was approved when the first scan finished
    /// and has not run yet.
    startup_pending: bool,
    scanning: Option<Task<()>>,
    /// Whether another scan was asked for while one ran.
    rescan_again: bool,
}

impl Listing {
    /// A registry filled in memory: loaded, with no start-up hook to run.
    pub(super) fn in_memory() -> Self {
        Self {
            loaded: true,
            ..Self::default()
        }
    }
}

/// One file named like a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The file name.
    pub name: String,
    /// The script's stem: its command is `Script_<stem>`.
    pub stem: String,
    /// Why it cannot be reviewed or run.
    pub problem: Option<String>,
}

/// Where a file stands with its review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewState {
    /// Nobody has approved it.
    Unreviewed,
    /// Approved with these grants.
    Approved(BTreeSet<Grant>),
    /// It changed since its review and asks for nothing more.
    Changed,
    /// It changed since its review and asks for grants the review did not
    /// allow.
    MoreGrants,
    /// It cannot be reviewed or run, for this reason.
    Unloadable(String),
}

struct Installed(Entity<ScriptsModel>);

impl Global for Installed {}

/// The result of preparing a scan's files.
struct Prepared {
    files: Vec<(Listed, Option<Script>)>,
    omitted: usize,
}

impl ScriptsModel {
    /// The profile's registry: scripts from `folder`, reviews saved to
    /// `reviews`, every file prepared and run by the trusted worker
    /// executable at `program`. It is shared with every reader window
    /// opened afterwards and with the settings window, and it starts
    /// reading the folder at once.
    ///
    /// # Errors
    ///
    /// `program` is not an absolute path. The worker starts later, for the
    /// first file a scan prepares.
    #[cfg(target_os = "linux")]
    pub fn install(
        program: PathBuf,
        folder: PathBuf,
        reviews: PathBuf,
        cx: &mut App,
    ) -> io::Result<Entity<Self>> {
        let worker = lt_script::ScriptWorker::new(program)?;
        Ok(Self::install_with(
            Executor::Supervised(std::sync::Arc::new(worker)),
            folder,
            reviews,
            cx,
        ))
    }

    pub(super) fn install_with(
        executor: Executor,
        folder: PathBuf,
        reviews: PathBuf,
        cx: &mut App,
    ) -> Entity<Self> {
        let store = Store::new(reviews);
        let (results_sender, results) = async_channel::unbounded();
        let writer = {
            let store = store.clone();
            // Edits that could not be saved are tried again, before the
            // next ones, so a later save records them too.
            let mut unsaved: Vec<Edit> = Vec::new();
            crate::reader::settings::spawn_writer(
                cx,
                "the script reviews",
                Some(results_sender),
                move |edits: Vec<Edit>| {
                    unsaved.extend(edits);
                    store
                        .update(|reviews| {
                            for edit in &unsaved {
                                edit.apply(reviews);
                            }
                        })
                        .map(|_| unsaved.clear())
                        .map_err(|error| error.to_string())
                },
            )
        };
        let model = cx.new(|cx: &mut Context<Self>| {
            let results = cx.spawn(async move |model, cx| {
                while let Ok(result) = results.recv().await {
                    let updated = model.update(cx, |model, cx| {
                        model.listing.save_error = result.err();
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            });
            let mut model = Self {
                host: ScriptHost::default(),
                executor,
                profile: Some(Profile {
                    folder,
                    store,
                    writer,
                    _results: results,
                }),
                listing: Listing::default(),
            };
            model.rescan(cx);
            model
        });
        cx.set_global(Installed(model.clone()));
        model
    }

    /// The installed registry, if any.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<Installed>()
            .map(|Installed(model)| model.clone())
    }

    /// The folder scripts are read from, for an installed registry.
    pub fn folder(&self) -> Option<&Path> {
        self.profile
            .as_ref()
            .map(|profile| profile.folder.as_path())
    }

    /// The file reviews are saved to, for an installed registry.
    pub fn reviews_file(&self) -> Option<&Path> {
        self.profile.as_ref().map(|profile| profile.store.path())
    }

    /// Whether the folder has been read, so scripts can run.
    pub fn loaded(&self) -> bool {
        self.listing.loaded
    }

    /// The files the last scan found, in name order.
    pub fn files(&self) -> &[Listed] {
        &self.listing.files
    }

    /// Script files past the scan's limit, which were not read.
    pub fn omitted(&self) -> usize {
        self.listing.omitted
    }

    /// Why the folder or the review file could not be read.
    pub fn problem(&self) -> Option<&str> {
        self.listing.problem.as_deref()
    }

    /// Why the last save of the reviews failed.
    pub fn save_error(&self) -> Option<&str> {
        self.listing.save_error.as_deref()
    }

    /// The script with this stem, exactly as it would run.
    pub fn script(&self, stem: &str) -> Option<&Script> {
        self.host.script(stem)
    }

    /// Where the file with this stem stands with its review.
    pub fn state(&self, stem: &str) -> ReviewState {
        match self.listing.files.iter().find(|listed| listed.stem == stem) {
            Some(listed) => self.state_of(listed),
            None => self.script_state(stem),
        }
    }

    /// Where a file the last scan listed stands with its review.
    pub fn state_of(&self, listed: &Listed) -> ReviewState {
        match &listed.problem {
            Some(problem) => ReviewState::Unloadable(problem.clone()),
            None => self.script_state(&listed.stem),
        }
    }

    fn script_state(&self, stem: &str) -> ReviewState {
        let Some(script) = self.host.script(stem) else {
            return ReviewState::Unloadable("the script is not loaded".to_owned());
        };
        match self.host.gate(stem) {
            Some(Ok(grants)) => ReviewState::Approved(grants.clone()),
            Some(Err(Refusal::Changed)) => ReviewState::Changed,
            Some(Err(Refusal::GrantsExpanded)) => ReviewState::MoreGrants,
            _ => match self.listing.reviews.get(stem) {
                Some(review) if review.digest != script.digest() => {
                    if script.header().grants.is_subset(&review.grants) {
                        ReviewState::Changed
                    } else {
                        ReviewState::MoreGrants
                    }
                }
                _ => ReviewState::Unreviewed,
            },
        }
    }

    /// Reads the folder and the saved reviews again. Nothing runs from the
    /// new files until the scan has finished. One scan runs at a time: asked
    /// for during one, the next starts when it ends.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = &self.profile else { return };
        if self.listing.scanning.is_some() {
            self.listing.rescan_again = true;
            return;
        }
        let folder = profile.folder.clone();
        let store = profile.store.clone();
        let executor = self.executor.clone();
        let work = cx.background_spawn(async move {
            let prepared = registry::scan(&folder).map(|scan| prepare(&executor, scan));
            (prepared, store.load())
        });
        self.listing.scanning = Some(cx.spawn(async move |model, cx| {
            let (prepared, reviews) = work.await;
            let _ = model.update(cx, |model, cx| model.finish_scan(prepared, reviews, cx));
        }));
    }

    fn finish_scan(
        &mut self,
        prepared: io::Result<Prepared>,
        reviews: io::Result<Reviews>,
        cx: &mut Context<Self>,
    ) {
        self.listing.scanning = None;
        let folder = self.folder().map(Path::to_path_buf).unwrap_or_default();
        let mut problems = Vec::new();
        let (files, omitted) = match prepared {
            Ok(Prepared { files, omitted }) => (files, Some(omitted)),
            Err(error) => {
                problems.push(format!("Could not read {} — {error}", folder.display()));
                (Vec::new(), None)
            }
        };
        let mut reviews = reviews.unwrap_or_else(|error| {
            let file = self
                .reviews_file()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            problems.push(format!("Could not read {} — {error}", file.display()));
            Reviews::default()
        });
        for (stem, decision) in &self.listing.decided {
            match decision {
                Some(review) => reviews.insert(stem.clone(), review.clone()),
                None => {
                    reviews.remove(stem);
                }
            }
        }
        let previous: Vec<String> = self
            .listing
            .files
            .iter()
            .map(|listed| listed.stem.clone())
            .collect();
        let mut listed = Vec::with_capacity(files.len());
        let mut present = BTreeSet::new();
        for (entry, script) in files {
            if let Some(script) = script {
                present.insert(entry.stem.clone());
                self.host.insert(script);
            }
            listed.push(entry);
        }
        for stem in previous {
            if !present.contains(&stem) {
                self.host.remove(&stem);
            }
        }
        for stem in &present {
            let restored = reviews.get(stem).is_some_and(|review| {
                self.host
                    .approve_exact(stem, review.digest, review.grants.clone())
                    .is_ok()
            });
            if !restored {
                self.host.revoke(stem);
            }
        }
        // A review whose file is gone is forgotten, so a file that comes
        // back is reviewed again. Files past the limit still exist.
        if omitted == Some(0) {
            let gone: BTreeSet<String> = reviews
                .stems()
                .filter(|stem| !listed.iter().any(|listed| listed.stem == *stem))
                .map(str::to_owned)
                .collect();
            self.listing
                .decided
                .retain(|stem, _| listed.iter().any(|listed| listed.stem == *stem));
            if !gone.is_empty() {
                reviews.retain(|stem| !gone.contains(stem));
                self.save(Edit::Forget(gone));
            }
        }
        if !self.listing.loaded {
            self.listing.startup_pending =
                matches!(self.host.gate(ScriptEvent::Startup.stem()), Some(Ok(_)));
        }
        self.listing.files = listed;
        self.listing.omitted = omitted.unwrap_or(0);
        self.listing.reviews = reviews;
        self.listing.problem = (!problems.is_empty()).then(|| problems.join("\n"));
        self.listing.loaded = true;
        if self.listing.save_error.is_some() {
            // Edits that could not be saved wait for the next one; a scan,
            // say after the file was fixed, tries them again.
            self.save(Edit::Forget(BTreeSet::new()));
        }
        if std::mem::take(&mut self.listing.rescan_again) {
            self.rescan(cx);
        }
        cx.notify();
    }

    /// Approves the text whose SHA-256 is `shown`, the text the review page
    /// displayed, with every grant it declares, and saves the review.
    ///
    /// # Errors
    ///
    /// The script is gone, or its text is no longer the text shown.
    pub fn approve_shown(
        &mut self,
        stem: &str,
        shown: [u8; 32],
        cx: &mut Context<Self>,
    ) -> Result<(), ReviewError> {
        let grants = self
            .host
            .script(stem)
            .ok_or_else(|| ReviewError::Unknown(stem.to_owned()))?
            .header()
            .grants
            .clone();
        self.host.approve_exact(stem, shown, grants.clone())?;
        let review = Review {
            digest: shown,
            grants,
        };
        self.listing.reviews.insert(stem.to_owned(), review.clone());
        self.listing
            .decided
            .insert(stem.to_owned(), Some(review.clone()));
        self.save(Edit::Approve(stem.to_owned(), review));
        cx.notify();
        Ok(())
    }

    /// Withdraws the review of `stem`, saved or in effect, so it stops
    /// running.
    pub fn withdraw(&mut self, stem: &str, cx: &mut Context<Self>) {
        self.host.revoke(stem);
        self.listing.reviews.remove(stem);
        self.listing.decided.insert(stem.to_owned(), None);
        self.save(Edit::Withdraw(stem.to_owned()));
        cx.notify();
    }

    /// Whether the start-up hook should run now. True once per process,
    /// and only when it was approved as Leafturn started.
    pub(super) fn take_startup(&mut self) -> bool {
        std::mem::take(&mut self.listing.startup_pending)
    }

    fn save(&self, edit: Edit) {
        if let Some(profile) = &self.profile {
            // The writer outlives the model until the app quits.
            let _ = profile.writer.send_blocking(edit);
        }
    }
}

impl Edit {
    fn apply(&self, reviews: &mut Reviews) {
        match self {
            Self::Approve(stem, review) => reviews.insert(stem.clone(), review.clone()),
            Self::Withdraw(stem) => {
                reviews.remove(stem);
            }
            Self::Forget(stems) => reviews.retain(|stem| !stems.contains(stem)),
        }
    }
}

/// Prepares each readable file through the executor, a few at a time.
fn prepare(executor: &Executor, scan: registry::Scan) -> Prepared {
    let chunk = scan.files.len().div_ceil(LOADERS).max(1);
    let files = std::thread::scope(|scope| {
        let workers: Vec<_> = scan
            .files
            .chunks(chunk)
            .map(|files| {
                scope.spawn(move || {
                    files
                        .iter()
                        .map(|found| prepare_one(executor, found))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("preparing a script does not panic"))
            .collect()
    });
    Prepared {
        files,
        omitted: scan.omitted,
    }
}

fn prepare_one(executor: &Executor, found: &registry::Found) -> (Listed, Option<Script>) {
    let script = found
        .text
        .as_ref()
        .map_err(ToString::to_string)
        .and_then(|text| executor.load(&found.stem, text));
    let (problem, script) = match script {
        Ok(script) => (None, Some(script)),
        Err(problem) => (Some(problem), None),
    };
    (
        Listed {
            name: found.name.clone(),
            stem: found.stem.clone(),
            problem,
        },
        script,
    )
}

impl Executor {
    /// Prepares source for review: the worker checks its syntax.
    fn load(&self, stem: &str, text: &str) -> Result<Script, String> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Supervised(worker) => worker
                .load(stem, text, LOAD_TIME, &lt_script::CancelToken::new())
                .map_err(|error| error.to_string()),
            #[cfg(test)]
            Self::InProcess(_) => Script::new(stem, text).map_err(|error| error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests;
