//! `bookmark.toggle` for the book a reader window shows.
//!
//! The registry decides whether the command can run, from a [`ReaderState`]
//! that says whether the book is open, can be bookmarked and already is. The
//! bookmark is the library's, and shares the book's record with history, so
//! turning it on or off never moves or forgets the saved page. A shortcut and
//! the command palette both come through [`run`], which names the book by the
//! root path the loader confirmed, as history does.

use lt_catalog::journal::BookmarkChange;
use lt_command::{
    Argument, BookState, CommandId, DisabledReason, ReaderState, ToggleMode, WindowState,
};

use crate::{adjacent::Status, remember::Library};

/// The state the registry decides availability from. A window whose book is
/// still loading is busy, and one that has none, or whose book failed to open,
/// has nothing to bookmark. Without a library nothing can be kept, so the
/// command is refused rather than appearing to work.
fn availability_state(library: Option<&Library>, status: Option<&Status>) -> ReaderState {
    let book = match status {
        None | Some(Status::Failed | Status::Empty) => None,
        Some(Status::Loading | Status::Open(_)) => Some(BookState {
            can_bookmark: library.is_some(),
            ..BookState::default()
        }),
    };
    ReaderState {
        book,
        window: Some(WindowState::default()),
        loading: status == Some(&Status::Loading),
        ..ReaderState::default()
    }
}

/// What a bookmark command did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The book is bookmarked or not, as requested.
    Done { bookmarked: bool },
    /// The registry says the command cannot run.
    Refused(DisabledReason),
    /// The library could not save the change.
    Failed(String),
}

/// Runs `bookmark.toggle` with `mode` against the book a reader window shows,
/// or nothing when it shows none. The change is durable on return and ordered
/// with every other command, which is why the caller does not defer it.
pub(super) fn run(library: Option<&Library>, status: Option<&Status>, mode: ToggleMode) -> Outcome {
    let invocation = CommandId::BookmarkToggle
        .spec()
        .invocation(Some(Argument::Toggle(mode)))
        .expect("the bookmark command takes a toggle mode");
    if let Err(reason) = invocation.enabled(&availability_state(library, status)) {
        return Outcome::Refused(reason);
    }
    let (Some(library), Some(Status::Open(root))) = (library, status) else {
        return Outcome::Refused(DisabledReason::NoBook);
    };
    let change = match mode {
        ToggleMode::Toggle => BookmarkChange::Toggle,
        ToggleMode::On => BookmarkChange::On,
        ToggleMode::Off => BookmarkChange::Off,
    };
    match library.bookmark(root, change) {
        Ok(bookmarked) => Outcome::Done { bookmarked },
        Err(error) => Outcome::Failed(error),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use lt_catalog::store::Catalog;

    use super::*;

    /// The state with the active book's checkmark.
    fn reader_state(library: Option<&Library>, status: Option<&Status>) -> ReaderState {
        let mut state = availability_state(library, status);
        if let (Some(library), Some(Status::Open(root)), Some(book)) =
            (library, status, state.book.as_mut())
        {
            book.bookmarked = library.is_bookmarked(root);
        }
        state
    }

    fn library(directory: &Path) -> Library {
        Library::open(&directory.join("library.sqlite"), true).unwrap()
    }

    #[test]
    fn without_an_open_book_or_a_library_the_registry_refuses() {
        let directory = tempfile::tempdir().unwrap();
        let library = library(directory.path());
        let root = directory.path().join("book");
        let open = Status::Open(root.clone());
        for mode in [ToggleMode::Toggle, ToggleMode::On, ToggleMode::Off] {
            for (status, reason) in [
                (None, DisabledReason::NoBook),
                (Some(Status::Failed), DisabledReason::NoBook),
                (Some(Status::Loading), DisabledReason::Loading),
            ] {
                assert_eq!(
                    run(Some(&library), status.as_ref(), mode),
                    Outcome::Refused(reason)
                );
            }
            assert_eq!(
                run(None, Some(&open), mode),
                Outcome::Refused(DisabledReason::CannotBookmark)
            );
        }
        assert!(!library.is_bookmarked(&root));
        assert!(
            Catalog::open(&directory.path().join("library.sqlite"))
                .unwrap()
                .bookmarks()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn modes_change_the_active_book_and_the_state_follows() {
        let directory = tempfile::tempdir().unwrap();
        let library = library(directory.path());
        let one = Status::Open(directory.path().join("one"));
        let two = Status::Open(directory.path().join("two"));
        let checked = |status: &Status| {
            CommandId::BookmarkToggle
                .spec()
                .checked(&reader_state(Some(&library), Some(status)))
        };
        assert_eq!(checked(&one), Some(false));
        let done = |bookmarked| Outcome::Done { bookmarked };
        assert_eq!(
            run(Some(&library), Some(&one), ToggleMode::Toggle),
            done(true)
        );
        // The other book is not the active one and is left alone.
        assert_eq!((checked(&one), checked(&two)), (Some(true), Some(false)));
        // On and Off are idempotent; Toggle flips.
        assert_eq!(run(Some(&library), Some(&one), ToggleMode::On), done(true));
        assert_eq!(
            run(Some(&library), Some(&one), ToggleMode::Toggle),
            done(false)
        );
        assert_eq!(
            run(Some(&library), Some(&one), ToggleMode::Off),
            done(false)
        );
        assert_eq!(checked(&one), Some(false));
    }
}
