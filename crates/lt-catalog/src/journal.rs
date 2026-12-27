//! Debounced reading memory.
//!
//! A reader reports where it is on every page turn. Writing each report would
//! make every turn wait for a durable commit, so the journal keeps only the
//! latest report per book and commits it once reading has paused, once a
//! ceiling has passed during continuous reading, when a caller flushes, and
//! when the journal closes. One thread owns the [`Catalog`] and its single
//! write connection; handles talk to it over a channel.
//!
//! The memory and the history membership go into the library database,
//! never into the thumbnail cache, so purging the cache cannot forget a page.

use std::{
    collections::{HashMap, VecDeque, hash_map::Entry},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use lt_core::{book_setting::BookSetting, locator::PageLocator, spread::Half};

use crate::{
    file_ops::{
        Failure, FileError, FileOperation, FileOperationKind, FileOutcome, FileTarget, Finished,
        Started, Trash,
    },
    library::Timestamp,
    store::{
        Catalog, PageChange, PageEntries, PageToggle, ReadingMemory, RecentBook, SavedOccurrence,
        StoreError, normalize,
    },
};

/// When the journal writes, and whether it writes at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalConfig {
    /// How long reading must pause before the latest report is written.
    pub quiet: Duration,
    /// The longest a report waits while reports keep arriving.
    pub ceiling: Duration,
    /// NeeView's `History.IsSaveHistory`. When false nothing is written, but
    /// memory already in the library still resumes books.
    pub save_history: bool,
}

impl Default for JournalConfig {
    fn default() -> Self {
        Self {
            quiet: Duration::from_secs(2),
            ceiling: Duration::from_secs(15),
            save_history: true,
        }
    }
}

/// Where reading stands in one open book.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    /// The identity of the page that is showing. Its root path identifies
    /// the book.
    pub page: PageLocator,
    /// The entry name of that page, which NeeView stores as `Page`.
    pub entry_name: String,
    /// The physical half of a divided page that is showing.
    pub half: Option<Half>,
    /// The settings of the open book, including the wide-page flag.
    pub setting: BookSetting,
}

/// A report waiting for the reading to pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
    first: Instant,
    last: Instant,
}

impl Window {
    /// The instant after which the report is written.
    fn due(self, config: &JournalConfig) -> Instant {
        (self.last + config.quiet).min(self.first + config.ceiling)
    }
}

struct Pending {
    reading: Reading,
    window: Window,
    /// When the latest report was made: the book's history access and the
    /// observation time of its memory.
    at: Timestamp,
}

enum Message {
    Record(Box<Reading>, Instant),
    Recall(
        PathBuf,
        mpsc::Sender<Result<Option<ReadingMemory>, StoreError>>,
    ),
    Bookmark(
        PathBuf,
        BookmarkChange,
        mpsc::Sender<Result<bool, StoreError>>,
    ),
    IsBookmarked(PathBuf, mpsc::Sender<Result<bool, StoreError>>),
    PlaylistPage(
        Box<PlaylistPageRequest>,
        mpsc::Sender<Result<PageToggle, StoreError>>,
    ),
    SpreadShift(PathBuf, mpsc::Sender<Result<Option<bool>, StoreError>>),
    SetSpreadShift(PathBuf, Option<bool>),
    Recent(mpsc::Sender<Result<Vec<RecentBook>, StoreError>>),
    Flush(mpsc::Sender<Result<(), StoreError>>),
    SaveHistory(bool, mpsc::Sender<()>),
    FileOperation(Box<FileRequest>, FileReply),
    FileDone(Box<FileDone>),
    Shutdown,
}

type FileReply = mpsc::Sender<Result<FileOutcome, JournalError>>;

/// A file operation for the journal's thread to run.
struct FileRequest {
    target: FileTarget,
    operation: FileOperation,
    trash: Arc<dyn Trash + Send + Sync>,
    /// Where the thread doing its filesystem work says it is done.
    back: mpsc::Sender<Message>,
}

/// A started file operation whose filesystem work has ended, or panicked.
struct FileDone {
    started: Started,
    done: thread::Result<Result<Finished, Failure>>,
    reply: FileReply,
}

/// How a bookmark request changes the book's membership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookmarkChange {
    /// Bookmark an unmarked book and clear a bookmarked one.
    Toggle,
    /// Bookmark the book, keeping an existing bookmark as it is.
    On,
    /// Clear the book's bookmark.
    Off,
}

/// A `TogglePlaylistItem` for the page a reader shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistPageRequest {
    /// The playlist's file name, such as `Default.nvpls`. It is created on
    /// first use.
    pub playlist: String,
    /// The page. Its root is the book, which is recorded if it is new.
    pub locator: PageLocator,
    /// The entries the reader placed in the book, on the page and off it.
    pub placed: PageEntries,
    /// What to do to the page.
    pub change: PageChange,
}

/// Reading memory could not be written or read.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// The catalog failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The journal thread has stopped.
    #[error("the reading journal has stopped")]
    Stopped,
    /// A file operation was refused or failed.
    #[error(transparent)]
    File(#[from] FileError),
    /// A file operation's work stopped before it ended. Its journal row
    /// stays pending, for recovery on the next start.
    #[error("the file operation stopped before it ended")]
    Interrupted,
}

struct Shared {
    save_history: AtomicBool,
    commits: AtomicU64,
    failed_writes: AtomicU64,
    failure: Mutex<Option<String>>,
}

/// The thread that owns the catalog's writer. Closing it, or dropping it,
/// writes whatever is still waiting.
pub struct Journal {
    handle: JournalHandle,
    thread: Option<JoinHandle<Result<(), StoreError>>>,
}

/// A cloneable way to report reading and recall memory.
#[derive(Clone)]
pub struct JournalHandle {
    sender: mpsc::Sender<Message>,
    shared: Arc<Shared>,
}

impl Journal {
    /// Takes the catalog's writer onto its own thread.
    #[must_use]
    pub fn start(catalog: Catalog, config: JournalConfig) -> Self {
        let (sender, receiver) = mpsc::channel();
        let shared = Arc::new(Shared {
            save_history: AtomicBool::new(config.save_history),
            commits: AtomicU64::new(0),
            failed_writes: AtomicU64::new(0),
            failure: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("reading-journal".into())
            .spawn(move || run(catalog, config, &receiver, &worker))
            .expect("the OS can start a thread");
        Self {
            handle: JournalHandle { sender, shared },
            thread: Some(thread),
        }
    }

    /// A handle for reporting and recalling.
    #[must_use]
    pub fn handle(&self) -> JournalHandle {
        self.handle.clone()
    }

    /// Writes what is waiting and stops the thread.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure of the last write.
    pub fn close(mut self) -> Result<(), JournalError> {
        self.stop()
    }

    fn stop(&mut self) -> Result<(), JournalError> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        // Handles hold senders too, so closing is a message, not a hang-up.
        let sent = self.handle.sender.send(Message::Shutdown);
        let written = thread.join().map_err(|_| JournalError::Stopped)?;
        sent.map_err(|_| JournalError::Stopped)?;
        Ok(written?)
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("Could not save reading memory — {error}");
        }
    }
}

impl JournalHandle {
    /// Reports where reading stands. A later report for the same book
    /// replaces this one before it is written. Does nothing when the journal
    /// does not save history.
    pub fn record(&self, reading: Reading) {
        if self.shared.save_history.load(Ordering::Acquire) {
            let _ = self
                .sender
                .send(Message::Record(Box::new(reading), Instant::now()));
        }
    }

    /// Turns writing on or off while the journal runs, as `History.IsSaveHistory`
    /// changes, and returns once the journal thread has applied it. Reports
    /// still waiting when it is turned off are dropped, not written; one that
    /// was already past its deadline has been written while history was on.
    pub fn set_save_history(&self, save: bool) {
        self.shared.save_history.store(save, Ordering::Release);
        // Wait for the thread, so a later call or report is ordered after it.
        let (done, answer) = mpsc::channel();
        if self.sender.send(Message::SaveHistory(save, done)).is_ok() {
            let _ = answer.recv();
        }
    }

    /// What the library remembers of the book at `path`, including a report
    /// not yet written. The path must be the one the reader's page locators
    /// carry as their root.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, or that the journal stopped.
    pub fn recall(&self, path: PathBuf) -> Result<Option<ReadingMemory>, JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::Recall(path, reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
    }

    /// Changes the bookmark of the book at `path` and returns whether it is
    /// bookmarked afterwards. The book shares its record with history, so
    /// bookmarking keeps the saved page and history, and clearing the
    /// bookmark does too. The change is durable on return and is made even
    /// when the journal does not save history. The path must be the one the
    /// reader's page locators carry as their root.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, or that the journal stopped.
    pub fn bookmark(&self, path: PathBuf, change: BookmarkChange) -> Result<bool, JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::Bookmark(path, change, reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
    }

    /// Whether the book at `path` is bookmarked.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, or that the journal stopped.
    pub fn is_bookmarked(&self, path: PathBuf) -> Result<bool, JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::IsBookmarked(path, reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
    }

    /// Adds the page a reader shows to a playlist or removes it, as
    /// [`crate::store::Writer::change_page`] does, recording the book and
    /// creating the playlist when they are new. The change is durable on
    /// return and is made even when the journal does not save history, as
    /// a bookmark is.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, including a refused playlist or page
    /// name, or that the journal stopped.
    pub fn playlist_page(&self, request: PlaylistPageRequest) -> Result<PageToggle, JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::PlaylistPage(Box::new(request), reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
    }

    /// Returns the persisted per-book `spread.shift` override for `path`, or
    /// `None` if no override has been saved.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, or that the journal stopped.
    pub fn spread_shift(&self, path: PathBuf) -> Result<Option<bool>, JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::SpreadShift(path, reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
    }

    /// Queues a per-book spread shift write while saving history is enabled.
    /// The path must be the root carried by the book's page locators.
    ///
    /// # Errors
    ///
    /// Returns an error if the journal has stopped.
    pub fn set_spread_shift(
        &self,
        path: PathBuf,
        shifted: Option<bool>,
    ) -> Result<(), JournalError> {
        if self.shared.save_history.load(Ordering::Acquire) {
            self.sender
                .send(Message::SetSpreadShift(path, shifted))
                .map_err(|_| JournalError::Stopped)?;
        }
        Ok(())
    }

    /// The books in history, newest first, as [`Catalog::recent_books`]
    /// lists them. Reports still waiting are written first, so a book read a
    /// moment ago is listed in its place. When the journal does not save
    /// history, nothing is written and the history already saved is listed.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, including a failed write of the waiting
    /// reports, or that the journal stopped.
    pub fn recent_books(&self) -> Result<Vec<RecentBook>, JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::Recent(reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
    }

    /// Writes everything waiting and returns once it is durable.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, or that the journal stopped.
    pub fn flush(&self) -> Result<(), JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::Flush(reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
    }

    /// Runs a journaled file operation, as [`Catalog::run_file_operation`]
    /// does. The journal's thread, which owns the catalog's writer, checks
    /// and journals it and settles it, writing every waiting report first
    /// each time, so the memory of a book that moves follows it. The
    /// filesystem work runs on a thread of its own meanwhile, so reports
    /// are still written on time. Operations run one at a time, in the
    /// order they were asked for.
    ///
    /// # Errors
    ///
    /// Returns the failed write of the waiting reports, which leaves the
    /// file alone, the operation's refusal or failure, that its work
    /// stopped before it ended, or that the journal stopped. Reports that
    /// cannot be written once the work is done stay waiting, as after any
    /// failed write, and the operation is settled all the same; those for
    /// what a move or rename carried follow it.
    pub fn file_operation(
        &self,
        target: FileTarget,
        operation: FileOperation,
        trash: Arc<dyn Trash + Send + Sync>,
    ) -> Result<FileOutcome, JournalError> {
        let (reply, answer) = mpsc::channel();
        let request = FileRequest {
            target,
            operation,
            trash,
            back: self.sender.clone(),
        };
        self.sender
            .send(Message::FileOperation(Box::new(request), reply))
            .map_err(|_| JournalError::Stopped)?;
        answer.recv().map_err(|_| JournalError::Stopped)?
    }

    /// How many transactions the journal has committed.
    #[must_use]
    pub fn commits(&self) -> u64 {
        self.shared.commits.load(Ordering::Acquire)
    }

    /// How many writes have failed.
    #[must_use]
    pub fn failed_writes(&self) -> u64 {
        self.shared.failed_writes.load(Ordering::Acquire)
    }

    /// The most recent write failure, if the last attempt failed. A failed
    /// report stays waiting and is tried again after the next quiet period.
    #[must_use]
    pub fn last_failure(&self) -> Option<String> {
        self.shared
            .failure
            .lock()
            .expect("failure lock is never held across a panic")
            .clone()
    }
}

fn run(
    mut catalog: Catalog,
    config: JournalConfig,
    receiver: &mpsc::Receiver<Message>,
    shared: &Shared,
) -> Result<(), StoreError> {
    let mut pending: HashMap<PathBuf, Pending> = HashMap::new();
    // Reports are stamped here, in the order they arrive, and every stamp is
    // past the last one and past every access the library already holds. So
    // books read one after another keep that order in history when one
    // transaction writes them together, the clock is coarse or it stepped back.
    let mut clock = catalog.latest_access()?.map_or(i64::MIN, |latest| latest.0);
    // A file operation runs while the next ones wait their turn.
    let mut busy = false;
    let mut waiting: VecDeque<(Box<FileRequest>, FileReply)> = VecDeque::new();
    let mut stopping = false;
    loop {
        // Reports past their deadline are written before more messages are
        // read, so a steady stream of reports cannot starve the ceiling.
        let now = Instant::now();
        if pending
            .values()
            .any(|waiting| waiting.window.due(&config) <= now)
        {
            let _ = write_all(&mut catalog, &mut pending, shared, |waiting| {
                waiting.window.due(&config) <= now
            });
        }
        let wake = pending
            .values()
            .map(|waiting| waiting.window.due(&config))
            .min();
        let message = match wake {
            Some(due) => receiver.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match message {
            Ok(Message::SaveHistory(save, done)) => {
                if !save {
                    pending.clear();
                }
                let _ = done.send(());
            }
            Ok(Message::Record(..)) if !shared.save_history.load(Ordering::Acquire) => {}
            Ok(Message::Record(reading, at)) => {
                clock = self::now().0.max(clock.saturating_add(1));
                let key = reading.page.root.path.clone();
                let window = match pending.get(&key) {
                    Some(waiting) => Window {
                        last: at,
                        ..waiting.window
                    },
                    None => Window {
                        first: at,
                        last: at,
                    },
                };
                pending.insert(
                    key,
                    Pending {
                        reading: *reading,
                        window,
                        at: Timestamp(clock),
                    },
                );
            }
            Ok(Message::Recall(path, reply)) => {
                let answer =
                    stored_memory(&catalog, &path).map(|stored| match pending.get(&path) {
                        Some(waiting) => Some(memory_of(
                            &waiting.reading,
                            stored.and_then(|memory| memory.shuffle),
                        )),
                        None => stored,
                    });
                let _ = reply.send(answer);
            }
            Ok(Message::Bookmark(path, change, reply)) => {
                let _ = reply.send(change_bookmark(&mut catalog, &path, change));
            }
            Ok(Message::PlaylistPage(request, reply)) => {
                let _ = reply.send(change_playlist_page(&mut catalog, &request));
            }
            Ok(Message::IsBookmarked(path, reply)) => {
                let answer = catalog.find_native(&path).and_then(|found| match found {
                    Some(id) => catalog.is_bookmarked(id),
                    None => Ok(false),
                });
                let _ = reply.send(answer);
            }
            Ok(Message::SpreadShift(path, reply)) => {
                let answer = catalog.find_native(&path).and_then(|found| match found {
                    Some(id) => catalog.spread_shift(id),
                    None => Ok(None),
                });
                let _ = reply.send(answer);
            }
            Ok(Message::SetSpreadShift(path, shifted)) => {
                if shared.save_history.load(Ordering::Acquire)
                    && let Err(error) = change_spread_shift(&mut catalog, &path, shifted)
                {
                    eprintln!("Could not save spread.shift — {error}");
                }
            }
            Ok(Message::Recent(reply)) => {
                let answer = write_all(&mut catalog, &mut pending, shared, |_| true)
                    .and_then(|()| catalog.recent_books());
                let _ = reply.send(answer);
            }
            Ok(Message::Flush(reply)) => {
                let _ = reply.send(write_all(&mut catalog, &mut pending, shared, |_| true));
            }
            Ok(Message::FileOperation(request, reply)) => {
                if busy {
                    waiting.push_back((request, reply));
                } else {
                    busy = start_file(&mut catalog, &mut pending, shared, *request, reply);
                }
            }
            Ok(Message::FileDone(file)) => {
                let FileDone {
                    started,
                    done,
                    reply,
                } = *file;
                let answer = match done {
                    Ok(done) => {
                        // The work is done, so it is settled even when the
                        // reports cannot be written: they stay waiting,
                        // following what moved, and the failed write is
                        // reported as any other is.
                        let _ = write_all(&mut catalog, &mut pending, shared, |_| true);
                        let settled = catalog.finish_file_operation(&started, done);
                        if let Ok(FileOutcome { record, .. }) = &settled
                            && let (FileOperationKind::Move | FileOperationKind::Rename, Some(to)) =
                                (record.kind, &record.destination)
                        {
                            follow(&mut pending, &record.source, to);
                        }
                        settled.map_err(JournalError::from)
                    }
                    Err(_) => Err(JournalError::Interrupted),
                };
                let _ = reply.send(answer);
                busy = false;
                if stopping {
                    return write_all(&mut catalog, &mut pending, shared, |_| true);
                }
                while !busy && let Some((request, reply)) = waiting.pop_front() {
                    busy = start_file(&mut catalog, &mut pending, shared, *request, reply);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Message::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                // An operation in flight is settled before the thread stops;
                // the ones still waiting are not started.
                if !busy {
                    return write_all(&mut catalog, &mut pending, shared, |_| true);
                }
                stopping = true;
                waiting.clear();
            }
        }
    }
}

/// Moves the reports still waiting for books at or below `from`, which a
/// move or rename carried to `to`, to the paths those books went to, as the
/// books were relinked there. Where a report already waits at a new path,
/// the newer of the two stays.
fn follow(pending: &mut HashMap<PathBuf, Pending>, from: &Path, to: &Path) {
    let moved: Vec<PathBuf> = pending
        .keys()
        .filter(|path| path.starts_with(from))
        .cloned()
        .collect();
    for path in moved {
        let waiting = pending.remove(&path).expect("listed above");
        let below = path.strip_prefix(from).expect("selected below `from`");
        match pending.entry(normalize(&to.join(below))) {
            Entry::Occupied(mut there) => {
                if there.get().at < waiting.at {
                    there.insert(waiting);
                }
            }
            Entry::Vacant(there) => {
                there.insert(waiting);
            }
        }
    }
}

/// Writes the waiting reports `due` selects in one transaction. A failure
/// leaves them waiting, pushed back by a quiet period so a broken disk is
/// not retried in a loop.
fn write_all(
    catalog: &mut Catalog,
    pending: &mut HashMap<PathBuf, Pending>,
    shared: &Shared,
    due: impl Fn(&Pending) -> bool,
) -> Result<(), StoreError> {
    let selected: Vec<PathBuf> = pending
        .iter()
        .filter(|(_, waiting)| due(waiting))
        .map(|(path, _)| path.clone())
        .collect();
    if selected.is_empty() {
        return Ok(());
    }
    if !shared.save_history.load(Ordering::Acquire) {
        for path in &selected {
            pending.remove(path);
        }
        return Ok(());
    }
    let result = catalog.write(|writer| {
        for path in &selected {
            let Pending { reading, at, .. } = &pending[path];
            let id = writer.native_book(path)?;
            let shuffle = writer
                .book(id)?
                .and_then(|book| book.memory)
                .and_then(|memory| memory.shuffle);
            writer.set_memory(id, &memory_of(reading, shuffle), Some(*at))?;
            writer.set_history(id, Some(*at))?;
        }
        Ok(())
    });
    let mut failure = shared
        .failure
        .lock()
        .expect("failure lock is never held across a panic");
    match &result {
        Ok(()) => {
            for path in &selected {
                pending.remove(path);
            }
            shared.commits.fetch_add(1, Ordering::Release);
            *failure = None;
        }
        Err(error) => {
            let retry = Instant::now();
            for path in &selected {
                if let Some(waiting) = pending.get_mut(path) {
                    waiting.window = Window {
                        first: retry,
                        last: retry,
                    };
                }
            }
            shared.failed_writes.fetch_add(1, Ordering::Release);
            *failure = Some(error.to_string());
        }
    }
    result
}

/// Applies `change` to the bookmark of the book at `path` in one transaction
/// and returns whether the book is bookmarked afterwards. Clearing a bookmark
/// of a book the catalog has never seen creates nothing.
fn change_bookmark(
    catalog: &mut Catalog,
    path: &std::path::Path,
    change: BookmarkChange,
) -> Result<bool, StoreError> {
    catalog.write(|writer| {
        let Some(id) = writer.find_native(path)? else {
            return match change {
                BookmarkChange::Off => Ok(false),
                BookmarkChange::Toggle | BookmarkChange::On => {
                    let id = writer.native_book(path)?;
                    writer.set_bookmark(id, Some(now()))?;
                    Ok(true)
                }
            };
        };
        let bookmarked = match change {
            BookmarkChange::Toggle => !writer.is_bookmarked(id)?,
            BookmarkChange::On => true,
            BookmarkChange::Off => false,
        };
        writer.set_bookmark(id, bookmarked.then(now))?;
        Ok(bookmarked)
    })
}

fn change_playlist_page(
    catalog: &mut Catalog,
    request: &PlaylistPageRequest,
) -> Result<PageToggle, StoreError> {
    catalog.write(|writer| {
        let playlist = writer.playlist_named(&request.playlist)?;
        let book = writer.native_book(&request.locator.root.path)?;
        writer.change_page(
            playlist,
            book,
            &request.locator,
            &request.placed,
            request.change,
            now(),
        )
    })
}

/// Persists or clears the per-book `spread.shift` override for `path`.
/// Clearing an unseen book creates no row.
fn change_spread_shift(
    catalog: &mut Catalog,
    path: &std::path::Path,
    shifted: Option<bool>,
) -> Result<(), StoreError> {
    catalog.write(|writer| {
        let id = match writer.find_native(path)? {
            Some(id) => id,
            None if shifted.is_some() => writer.native_book(path)?,
            None => return Ok(()),
        };
        writer.set_spread_shift(id, shifted)
    })
}

fn memory_of(reading: &Reading, shuffle: Option<crate::store::Shuffle>) -> ReadingMemory {
    let mut setting = reading.setting.clone();
    setting.page.clone_from(&reading.entry_name);
    ReadingMemory {
        setting,
        shuffle,
        occurrence: Some(SavedOccurrence::Exact(reading.page.clone())),
        half: reading.half,
    }
}

fn stored_memory(
    catalog: &Catalog,
    path: &std::path::Path,
) -> Result<Option<ReadingMemory>, StoreError> {
    let Some(id) = catalog.find_native(path)? else {
        return Ok(None);
    };
    Ok(catalog.book(id)?.and_then(|book| book.memory))
}

/// Starts a file operation. The reports waiting are written first, so the
/// memory of a book that moves follows it; the operation is then checked
/// and journaled here, and its filesystem work runs on a thread of its own,
/// which reports back over `request.back`. Returns whether it started.
fn start_file(
    catalog: &mut Catalog,
    pending: &mut HashMap<PathBuf, Pending>,
    shared: &Shared,
    request: FileRequest,
    reply: FileReply,
) -> bool {
    let started = write_all(catalog, pending, shared, |_| true)
        .map_err(JournalError::from)
        .and_then(|()| {
            Ok(catalog.start_file_operation(&request.target, &request.operation, self::now())?)
        });
    let started = match started {
        Ok(started) => started,
        Err(error) => {
            let _ = reply.send(Err(error));
            return false;
        }
    };
    let FileRequest { trash, back, .. } = request;
    thread::Builder::new()
        .name("file-operation".into())
        .spawn(move || {
            // A panic leaves the row pending, as a crash would.
            let done = panic::catch_unwind(AssertUnwindSafe(|| started.perform(trash.as_ref())));
            let _ = back.send(Message::FileDone(Box::new(FileDone {
                started,
                done,
                reply,
            })));
        })
        .expect("the OS can start a thread");
    true
}

/// The current UTC time in the catalog's 100 ns units since the Unix epoch.
#[must_use]
pub fn now() -> Timestamp {
    let ticks = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() / 100);
    Timestamp(i64::try_from(ticks).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use lt_core::locator::{FileStamp, OccurrenceLocator, PageEvidence, PageSelector, RootLocator};

    use super::*;

    #[test]
    fn a_report_is_due_after_a_pause_or_at_the_ceiling() {
        let config = JournalConfig {
            quiet: Duration::from_secs(2),
            ceiling: Duration::from_secs(15),
            save_history: true,
        };
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let paused = Window {
            first: at(0),
            last: at(1),
        };
        assert_eq!(paused.due(&config), at(3));
        // A page turn every second never pauses; the ceiling still writes.
        let reading = Window {
            first: at(0),
            last: at(14),
        };
        assert_eq!(reading.due(&config), at(15));
    }

    fn waiting(at: i64) -> Pending {
        let now = Instant::now();
        let stamp = FileStamp {
            id: None,
            links: None,
            size: 0,
            modified: None,
            changed: None,
        };
        Pending {
            reading: Reading {
                page: PageLocator {
                    root: RootLocator {
                        path: PathBuf::from("book.cbz"),
                        stamp,
                    },
                    occurrence: OccurrenceLocator {
                        selector: PageSelector::Loose,
                        evidence: PageEvidence::File(stamp),
                    },
                },
                entry_name: "001.jpg".into(),
                half: None,
                setting: BookSetting::default(),
            },
            window: Window {
                first: now,
                last: now,
            },
            at: Timestamp(at),
        }
    }

    #[test]
    fn reports_waiting_for_what_moved_follow_it_and_the_newer_report_stays() {
        let mut pending = HashMap::from([
            (PathBuf::from("/books/series"), waiting(2)),
            (PathBuf::from("/books/series/vol1.zip"), waiting(5)),
            (PathBuf::from("/books/series/vol2.zip"), waiting(3)),
            (PathBuf::from("/shelf/series/vol2.zip"), waiting(9)),
            (PathBuf::from("/shelf/series/vol3.zip"), waiting(1)),
            (PathBuf::from("/books/series/vol3.zip"), waiting(4)),
            (PathBuf::from("/books/series-two/x.zip"), waiting(6)),
        ]);
        follow(
            &mut pending,
            Path::new("/books/series"),
            Path::new("/shelf/series"),
        );
        let mut left: Vec<_> = pending
            .iter()
            .map(|(path, waiting)| (path.as_path(), waiting.at.0))
            .collect();
        left.sort_unstable();
        assert_eq!(
            left,
            [
                (Path::new("/books/series-two/x.zip"), 6),
                (Path::new("/shelf/series"), 2),
                (Path::new("/shelf/series/vol1.zip"), 5),
                (Path::new("/shelf/series/vol2.zip"), 9),
                (Path::new("/shelf/series/vol3.zip"), 4),
            ]
        );
    }
}
