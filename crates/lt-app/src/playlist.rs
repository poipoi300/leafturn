//! The current playlist in the reader: the marks it draws on the page slider
//! of each window's book, and `playlist.page.toggle`.
//!
//! The current playlist is `Default.nvpls`, NeeView's default
//! `Playlist.CurrentPlaylist`, created the first time a page is added. Each
//! window keeps the entries of that playlist pinned to pages of its book,
//! each with the occurrence the book resolved it to, if any. They are read
//! on the book's thread once its listing is complete, so a large archive is
//! never listed early for them, and the reader that receives that listing
//! draws them. A page that moved inside the book is followed by its
//! evidence, as a remembered page is.
//!
//! A toggle names the page the book last reported on screen, and only when
//! the reader still shows it. It acts on the entries drawn on that page, so
//! a page that was followed to a new name is removed rather than added a
//! second time, and never on an entry drawn elsewhere or left undrawn, so
//! a page that took a moved page's old name is not mistaken for it. The
//! change is durable on return, made through the journal as a bookmark is.

use std::sync::{Arc, Mutex, MutexGuard};

use lt_catalog::{
    journal::PlaylistPageRequest,
    store::{EntryId, PageChange, PageEntries, PageToggle},
};
use lt_command::{DisabledReason, ToggleMode};
use lt_core::{
    locator::{PageLocator, Resolution},
    page_order::PageHandle,
};
use lt_ui::reader::PlaylistMarks;

use crate::{OpenedBook, remember::Library};

/// The playlist the reader marks and adds to.
pub(super) const CURRENT: &str = "Default.nvpls";

/// What a window knows of the current playlist in its book.
#[derive(Default)]
struct State {
    /// The entries pinned to pages of the book, by position, each with the
    /// page it resolved to: none when that page is missing, changed or
    /// ambiguous.
    entries: Vec<(EntryId, Option<PageHandle>)>,
    /// Whether `entries` has been read from the library.
    resolved: bool,
    /// The page the book last reported on screen.
    shown: Option<(PageHandle, PageLocator)>,
    /// `entries` as the reader draws them.
    marks: Option<Arc<PlaylistMarks>>,
}

impl State {
    fn publish(&mut self) {
        self.marks = Some(Arc::new(PlaylistMarks::new(
            self.entries.iter().filter_map(|&(_, handle)| handle),
        )));
    }
}

/// The playlist of one window's book: shared by the book, which resolves
/// the marks and reports its page, and the application, which toggles.
#[derive(Clone)]
pub(super) struct BookPlaylist {
    library: Library,
    state: Arc<Mutex<State>>,
}

/// What a playlist command did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The library changed as the toggle asked.
    Done(PageToggle),
    /// The command cannot run now.
    Refused(DisabledReason),
    /// The library could not save the change.
    Failed(String),
}

impl BookPlaylist {
    /// The playlist of a book about to open, read from `library`.
    pub fn new(library: Library) -> Self {
        Self {
            library,
            state: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("the playlist lock is never held across a panic")
    }

    /// The marks the reader draws, once they are resolved.
    pub fn marks(&self) -> Option<Arc<PlaylistMarks>> {
        self.lock().marks.clone()
    }

    /// Reads the entries of the current playlist pinned to pages of `book`
    /// and finds those pages in it, once. Entries whose page is missing,
    /// changed or ambiguous are left undrawn. A library that cannot be read
    /// is reported, and the book shows no marks; a toggle then finds the
    /// page's entries by the page's name alone.
    pub fn resolve(&self, book: &OpenedBook) {
        if self.lock().resolved {
            return;
        }
        let entries = match self.read(book) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("Could not read the playlist — {error}");
                Vec::new()
            }
        };
        let mut state = self.lock();
        if !state.resolved {
            state.entries = entries;
            state.resolved = true;
            state.publish();
        }
    }

    fn read(
        &self,
        book: &OpenedBook,
    ) -> Result<Vec<(EntryId, Option<PageHandle>)>, lt_catalog::store::StoreError> {
        let Some(root) = crate::remember::root(book) else {
            return Ok(Vec::new());
        };
        let catalog = self.library.read_only()?;
        let (Some(book_id), Some(playlist)) =
            (catalog.find_native(&root)?, catalog.find_playlist(CURRENT)?)
        else {
            return Ok(Vec::new());
        };
        Ok(catalog
            .page_marks(playlist, book_id)?
            .into_iter()
            .map(|(entry, locator)| {
                let page = match book.resolve(&locator) {
                    Resolution::Exact(handle) | Resolution::Recovered(handle) => {
                        book.order().ordinal(handle).map(|_| handle)
                    }
                    Resolution::Missing | Resolution::Changed | Resolution::Ambiguous => None,
                };
                (entry, page)
            })
            .collect())
    }

    /// Notes the page at `index` that `book` shows, for a toggle to name.
    pub fn shown(&self, book: &OpenedBook, index: usize) {
        let shown = book.order().request(index).and_then(|request| {
            let handle = request.handle();
            book.locator(handle).map(|locator| (handle, locator))
        });
        self.lock().shown = shown;
    }

    /// `playlist.page.toggle` with `mode` on `current`, the page the reader
    /// acts on. Refused while the marks are unread or the book has not yet
    /// reported that page on screen, which a toggle would otherwise miss.
    pub fn toggle(&self, current: Option<PageHandle>, mode: ToggleMode) -> Outcome {
        let request = {
            let state = self.lock();
            let shown = state
                .shown
                .as_ref()
                .filter(|(handle, _)| state.resolved && Some(*handle) == current);
            let Some((handle, locator)) = shown else {
                return Outcome::Refused(DisabledReason::Loading);
            };
            let (here, elsewhere) = state
                .entries
                .iter()
                .partition::<Vec<_>, _>(|(_, page)| page.as_ref() == Some(handle));
            let request = PlaylistPageRequest {
                playlist: CURRENT.to_owned(),
                locator: locator.clone(),
                placed: PageEntries {
                    here: here.into_iter().map(|&(entry, _)| entry).collect(),
                    elsewhere: elsewhere.into_iter().map(|&(entry, _)| entry).collect(),
                },
                change: match mode {
                    ToggleMode::Toggle => PageChange::Toggle,
                    ToggleMode::On => PageChange::On,
                    ToggleMode::Off => PageChange::Off,
                },
            };
            (request, *handle)
        };
        let (request, page) = request;
        match self.library.handle().playlist_page(request) {
            Ok(toggle) => {
                // The library's answer is the whole page: entries another
                // window pinned to it since the book was read are drawn here
                // now, and those it removed are not.
                let mut state = self.lock();
                state.entries.retain(|(entry, drawn)| {
                    *drawn != Some(page)
                        && Some(*entry) != toggle.removed
                        && !toggle.entries.contains(entry)
                });
                state
                    .entries
                    .extend(toggle.entries.iter().map(|&entry| (entry, Some(page))));
                state.publish();
                Outcome::Done(toggle)
            }
            Err(error) => Outcome::Failed(format!("Could not change the playlist — {error}")),
        }
    }
}

#[cfg(test)]
mod tests;
