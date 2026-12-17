//! Which book `book.previous`, `book.next` and `book.parent` would open.
//!
//! The reader asks the command registry whether each command can run, with a
//! [`ReaderState`] built from one listing of the open book's parent directory.
//! The collection is `lt_format_host::adjacent`'s: the supported folders and
//! archives beside the open book in natural name order, which is what the
//! Reading MVP uses where NeeView uses the bookshelf's current folder list.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use gpui_kit::{App, Global, WindowId};
use lt_command::{BookState, CommandId, DisabledReason, ReaderState, WindowState};
use lt_core::book_setting::PageSortMode;
use lt_format_host::adjacent::{AdjacentBooks, AdjacentError};
use lt_i18n::Language;
use lt_platform::grant::Sandbox;
use lt_ui::reader::StartPage;

/// Whether the book a window was asked to open is ready to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Status {
    /// The loader has not finished.
    Loading,
    /// The book could not be opened, so the window shows no book. The window
    /// still knows what it tried to open, and reloading tries again.
    Failed,
    /// The window was opened with no book, or its book was closed. It has no
    /// address to reload.
    Empty,
    /// The book is open. Its root path is the one the library keys it by.
    Open(PathBuf),
}

/// Where the loader reports how opening the window's book ended.
pub(super) type Progress = Arc<Mutex<Report>>;

/// How opening a window's book ended, as its loader reports it.
#[derive(Debug)]
pub(super) struct Report {
    /// Whether the book is ready to act on.
    pub status: Status,
    /// The folder the book opened as, when the window was asked for one of
    /// its pictures.
    pub folder: Option<PathBuf>,
}

/// Where the window's reader last settled, reported while it is read, so a
/// reload returns to it with or without a library.
pub(super) type Position = Arc<Mutex<Option<(StartPage, PageSortMode)>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReloadPage {
    pub start: StartPage,
    pub sort_mode: PageSortMode,
    /// A reload uses the collation in which the ordinal was recorded.
    pub filename_language: Option<Language>,
}

/// What a reader window shows, and which book command may still act for it.
struct Shown {
    /// What the window was asked to open.
    path: PathBuf,
    progress: Progress,
    position: Position,
    filename_language: Option<Language>,
    journal: Option<crate::remember::BookJournal>,
    /// The current playlist in the book, when a library is open.
    playlist: Option<crate::playlist::BookPlaylist>,
    /// Changes whenever the book does or a move starts, so a listing that
    /// finishes after either is stale.
    generation: u64,
}

impl Shown {
    /// What a reload opens again and the book commands step from: the folder
    /// a picture opened as, or else what the window was asked to open.
    fn address(&self) -> PathBuf {
        self.progress
            .lock()
            .expect("status lock is never held across a panic")
            .folder
            .clone()
            .unwrap_or_else(|| self.path.clone())
    }
}

/// The book each reader window shows, as the address it opened from.
#[derive(Default)]
pub(super) struct ActiveBooks(HashMap<WindowId, Shown>);

impl Global for ActiveBooks {}

impl ActiveBooks {
    /// Notes that `window` now shows the book at `path`, and forgets windows
    /// that have closed. A move still listing for the old book is stale.
    /// The loader reports how opening ended, and the reader where it settled,
    /// through the returned handles.
    pub fn record(
        window: WindowId,
        path: &Path,
        filename_language: Option<Language>,
        cx: &mut App,
    ) -> (Progress, Position) {
        let open: Vec<_> = cx
            .windows()
            .iter()
            .map(|handle| handle.window_id())
            .collect();
        let books = cx.default_global::<Self>();
        books.0.retain(|id, _| open.contains(id));
        let generation = books.0.get(&window).map_or(0, |shown| shown.generation + 1);
        let progress = Progress::new(Mutex::new(Report {
            status: Status::Loading,
            folder: None,
        }));
        let position = Position::default();
        books.0.insert(
            window,
            Shown {
                path: path.to_owned(),
                progress: Arc::clone(&progress),
                position: Arc::clone(&position),
                filename_language,
                journal: None,
                playlist: None,
                generation,
            },
        );
        (progress, position)
    }

    /// Associates the active book's journal handle with `window` so replacing
    /// the reader synchronously flushes any held base-scale drag before the
    /// next book recalls it.
    pub fn set_journal(
        window: WindowId,
        journal: Option<crate::remember::BookJournal>,
        cx: &mut App,
    ) {
        if let Some(shown) = cx.default_global::<Self>().0.get_mut(&window) {
            shown.journal = journal;
        }
    }

    /// Associates the playlist of the book `window` is about to show.
    pub fn set_playlist(
        window: WindowId,
        playlist: Option<crate::playlist::BookPlaylist>,
        cx: &mut App,
    ) {
        if let Some(shown) = cx.default_global::<Self>().0.get_mut(&window) {
            shown.playlist = playlist;
        }
    }

    /// The current playlist in the book `window` shows, if a library is open.
    pub fn playlist(window: WindowId, cx: &App) -> Option<crate::playlist::BookPlaylist> {
        cx.try_global::<Self>()?.0.get(&window)?.playlist.clone()
    }

    /// Records an explicitly committed `base_scale` on the outgoing book's
    /// journal synchronously before the reader is replaced or closed.
    pub fn set_base_scale(window: WindowId, base_scale: f64, cx: &App) {
        if let Some(journal) = cx
            .try_global::<Self>()
            .and_then(|books| books.0.get(&window))
            .and_then(|shown| shown.journal.as_ref())
        {
            journal.set_base_scale(base_scale);
        }
    }

    #[cfg(test)]
    pub fn seed_reading_from(source: WindowId, target: WindowId, cx: &App) {
        let books = cx.try_global::<Self>();
        let reading = books
            .and_then(|books| books.0.get(&source))
            .and_then(|shown| shown.journal.as_ref())
            .and_then(crate::remember::BookJournal::last_reading);
        if let (Some(reading), Some(journal)) = (
            reading,
            books
                .and_then(|books| books.0.get(&target))
                .and_then(|shown| shown.journal.as_ref()),
        ) {
            journal.record(reading);
        }
    }

    /// What a reload of `window` opens again: what it was asked to open, or
    /// the folder a picture opened as. A window opened without a book has
    /// nothing to reopen.
    pub fn address(window: WindowId, cx: &App) -> Option<PathBuf> {
        let shown = cx.try_global::<Self>()?.0.get(&window)?;
        (!shown.path.as_os_str().is_empty()).then(|| shown.address())
    }

    /// Where the reader of `window` last settled.
    pub fn position(window: WindowId, cx: &App) -> Option<ReloadPage> {
        let shown = cx.try_global::<Self>()?.0.get(&window)?;
        let (start, sort_mode) = (*shown
            .position
            .lock()
            .expect("position lock is never held across a panic"))?;
        Some(ReloadPage {
            start,
            sort_mode,
            filename_language: shown.filename_language,
        })
    }

    /// How opening the book `window` shows has gone, or `None` for a window
    /// that shows nothing.
    pub fn status(window: WindowId, cx: &App) -> Option<Status> {
        let shown = cx.try_global::<Self>()?.0.get(&window)?;
        Some(
            shown
                .progress
                .lock()
                .expect("status lock is never held across a panic")
                .status
                .clone(),
        )
    }

    /// Starts a move from the book `window` shows, which supersedes any move
    /// still listing, and returns that book with the move's ticket. A book
    /// still loading has no place to move from yet, as the registry's book
    /// commands say: a picture's folder is known only once it has opened.
    pub fn begin_move(window: WindowId, cx: &mut App) -> Option<(PathBuf, u64)> {
        if !cx.has_global::<Self>() {
            return None;
        }
        let shown = cx.global_mut::<Self>().0.get_mut(&window)?;
        if shown.path.as_os_str().is_empty() {
            return None;
        }
        let address = {
            let report = shown
                .progress
                .lock()
                .expect("status lock is never held across a panic");
            if report.status == Status::Loading {
                return None;
            }
            report.folder.clone().unwrap_or_else(|| shown.path.clone())
        };
        shown.generation += 1;
        Some((address, shown.generation))
    }

    /// Whether the move that took `ticket` is still the latest for `window`.
    pub fn is_current(window: WindowId, ticket: u64, cx: &App) -> bool {
        cx.try_global::<Self>()
            .and_then(|books| books.0.get(&window))
            .is_some_and(|shown| shown.generation == ticket)
    }
}

/// The books around one open book, and what the commands may do with them.
pub(super) struct Neighbours {
    book: BookState,
    previous: Option<PathBuf>,
    next: Option<PathBuf>,
    parent: Option<PathBuf>,
}

impl Neighbours {
    /// What one listing of the open book's parent directory found. A listing
    /// that failed leaves every move disabled, and a refusal by the system is
    /// reported as the missing folder grant.
    pub fn new(listing: Result<AdjacentBooks, AdjacentError>, sandbox: Sandbox) -> Self {
        let mut book = BookState::default();
        let (previous, next, parent) = match listing {
            Ok(books) => (
                books.previous(),
                books.next(),
                books.parent().map(Path::to_owned),
            ),
            Err(error) => {
                // A sandbox that withdraws a portal path says either "denied"
                // or "not found".
                book.folder_grant_denied = error.is_access_denied()
                    || (sandbox == Sandbox::Flatpak
                        && matches!(&error, AdjacentError::Unreadable(failure)
                            if failure.kind() == io::ErrorKind::NotFound));
                (None, None, None)
            }
        };
        book.has_previous_book = previous.is_some();
        book.has_next_book = next.is_some();
        book.has_parent = parent.is_some();
        Self {
            book,
            previous,
            next,
            parent,
        }
    }

    /// The state the registry decides availability from.
    pub fn reader_state(&self) -> ReaderState {
        ReaderState {
            book: Some(self.book.clone()),
            window: Some(WindowState::default()),
            loading: false,
            ..ReaderState::default()
        }
    }

    /// The book `id` opens, or the reason it cannot run.
    pub fn target(&self, id: CommandId) -> Result<&Path, DisabledReason> {
        id.spec().enabled(&self.reader_state())?;
        let target = match id {
            CommandId::PreviousBook => &self.previous,
            CommandId::NextBook => &self.next,
            CommandId::ParentBook => &self.parent,
            _ => &None,
        };
        target.as_deref().ok_or(DisabledReason::NoBook)
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use lt_format_host::{adjacent::AdjacentLimits, book::FolderOptions};

    use super::*;

    fn listing(active: &Path) -> Neighbours {
        Neighbours::new(
            AdjacentBooks::scan(
                active,
                &FolderOptions::default().exclusions,
                AdjacentLimits::default(),
                |_| false,
                |path| path.extension().is_some_and(|extension| extension == "png"),
            ),
            Sandbox::None,
        )
    }

    #[test]
    fn the_registry_decides_each_move_from_one_listing() {
        use CommandId::{NextBook, ParentBook, PreviousBook};

        let directory = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::create_dir(directory.path().join(name)).unwrap();
        }
        let middle = listing(&directory.path().join("b"));
        assert_eq!(
            middle.target(PreviousBook),
            Ok(directory.path().join("a").as_path())
        );
        assert_eq!(
            middle.target(NextBook),
            Ok(directory.path().join("c").as_path())
        );
        assert_eq!(middle.target(ParentBook), Err(DisabledReason::NoParent));
        // The ends do not wrap.
        assert_eq!(
            listing(&directory.path().join("a")).target(PreviousBook),
            Err(DisabledReason::NoAdjacentBook)
        );
        assert_eq!(
            listing(&directory.path().join("c")).target(NextBook),
            Err(DisabledReason::NoAdjacentBook)
        );
        // A page beside the books makes the parent a book of its own.
        std::fs::write(directory.path().join("cover.png"), b"x").unwrap();
        let covered = listing(&directory.path().join("b"));
        assert_eq!(covered.target(ParentBook), Ok(directory.path()));
        // Commands that do not move between books have no book to open.
        assert_eq!(
            covered.target(CommandId::OpenBook),
            Err(DisabledReason::NoBook)
        );
    }

    #[test]
    fn a_listing_that_failed_disables_every_move() {
        use CommandId::{NextBook, ParentBook, PreviousBook};

        let denied = Neighbours::new(
            Err(AdjacentError::Unreadable(io::Error::from(
                io::ErrorKind::PermissionDenied,
            ))),
            Sandbox::None,
        );
        for id in [PreviousBook, NextBook, ParentBook] {
            assert_eq!(denied.target(id), Err(DisabledReason::FolderGrantDenied));
        }
        // A root has neither neighbours nor a parent, and the state reports no
        // grant problem.
        // A folder that is not there is a missing grant only under a sandbox.
        let missing = || {
            Err(AdjacentError::Unreadable(io::Error::from(
                io::ErrorKind::NotFound,
            )))
        };
        assert!(
            !Neighbours::new(missing(), Sandbox::None)
                .reader_state()
                .book
                .unwrap()
                .folder_grant_denied
        );
        assert!(
            Neighbours::new(missing(), Sandbox::Flatpak)
                .reader_state()
                .book
                .unwrap()
                .folder_grant_denied
        );
        let root = Neighbours::new(Err(AdjacentError::NoParent), Sandbox::None);
        assert_eq!(
            root.target(PreviousBook),
            Err(DisabledReason::NoAdjacentBook)
        );
        assert_eq!(root.target(NextBook), Err(DisabledReason::NoAdjacentBook));
        assert_eq!(root.target(ParentBook), Err(DisabledReason::NoParent));
        assert!(!root.reader_state().book.unwrap().folder_grant_denied);
    }
}
