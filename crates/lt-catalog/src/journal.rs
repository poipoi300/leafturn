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
    collections::HashMap,
    path::PathBuf,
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
    library::Timestamp,
    store::{Catalog, ReadingMemory, RecentBook, SavedOccurrence, StoreError},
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
    SpreadShift(PathBuf, mpsc::Sender<Result<Option<bool>, StoreError>>),
    SetSpreadShift(
        PathBuf,
        Option<bool>,
        mpsc::Sender<Result<Option<bool>, StoreError>>,
    ),
    Recent(mpsc::Sender<Result<Vec<RecentBook>, StoreError>>),
    Flush(mpsc::Sender<Result<(), StoreError>>),
    SaveHistory(bool, mpsc::Sender<()>),
    Shutdown,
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

/// Reading memory could not be written or read.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// The catalog failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The journal thread has stopped.
    #[error("the reading journal has stopped")]
    Stopped,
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

    /// Persists or clears the per-book `spread.shift` override for `path` in
    /// one immediate transaction. Durable on return, even when history saving
    /// is disabled. Clearing an unknown book creates no record.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, or that the journal stopped.
    pub fn set_spread_shift(
        &self,
        path: PathBuf,
        shifted: Option<bool>,
    ) -> Result<Option<bool>, JournalError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Message::SetSpreadShift(path, shifted, reply))
            .map_err(|_| JournalError::Stopped)?;
        Ok(answer.recv().map_err(|_| JournalError::Stopped)??)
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
            Ok(Message::SetSpreadShift(path, shifted, reply)) => {
                let _ = reply.send(change_spread_shift(&mut catalog, &path, shifted));
            }
            Ok(Message::Recent(reply)) => {
                let answer = write_all(&mut catalog, &mut pending, shared, |_| true)
                    .and_then(|()| catalog.recent_books());
                let _ = reply.send(answer);
            }
            Ok(Message::Flush(reply)) => {
                let _ = reply.send(write_all(&mut catalog, &mut pending, shared, |_| true));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Message::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                return write_all(&mut catalog, &mut pending, shared, |_| true);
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

/// Persists or clears the per-book `spread.shift` override for `path`.
/// Clearing an unseen book creates no row.
fn change_spread_shift(
    catalog: &mut Catalog,
    path: &std::path::Path,
    shifted: Option<bool>,
) -> Result<Option<bool>, StoreError> {
    catalog.write(|writer| {
        let Some(id) = writer.find_native(path)? else {
            let Some(value) = shifted else {
                return Ok(None);
            };
            let id = writer.native_book(path)?;
            writer.set_spread_shift(id, Some(value))?;
            return Ok(Some(value));
        };
        writer.set_spread_shift(id, shifted)?;
        Ok(shifted)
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

fn now() -> Timestamp {
    let ticks = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() / 100);
    Timestamp(i64::try_from(ticks).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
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
}
