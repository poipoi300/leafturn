use std::path::Path;

use super::*;
use crate::{OpenOptions, open, stills};

fn opened(path: &Path) -> OpenedBook {
    OpenedBook::Standard(Box::new(
        open(
            path,
            &OpenOptions::default(),
            stills(lt_format_host::still::StillPolicy::default()),
        )
        .unwrap(),
    ))
}

/// A copy of the three-page sample book, and a library beside it.
fn fixture(directory: &Path) -> (OpenedBook, Library) {
    let path = directory.join("sample.cbz");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz"),
        &path,
    )
    .unwrap();
    let library = Library::open(&directory.join("library.sqlite"), true).unwrap();
    (opened(&path), library)
}

fn playlist(library: &Library) -> BookPlaylist {
    BookPlaylist::new(library.clone())
}

fn handle(book: &OpenedBook, index: usize) -> PageHandle {
    book.order().request(index).unwrap().handle()
}

fn marked(playlist: &BookPlaylist) -> Vec<PageHandle> {
    playlist
        .marks()
        .map(|marks| marks.handles().to_vec())
        .unwrap_or_default()
}

#[test]
fn a_toggle_needs_resolved_marks_and_the_page_the_book_reported() {
    let directory = tempfile::tempdir().unwrap();
    let (book, library) = fixture(directory.path());
    let playlist = playlist(&library);
    let toggle = |current| playlist.toggle(current, ToggleMode::Toggle);
    let loading = Outcome::Refused(DisabledReason::Loading);

    playlist.shown(&book, 1);
    assert_eq!(toggle(Some(handle(&book, 1))), loading, "marks unread");
    assert!(playlist.marks().is_none());
    playlist.resolve(&book);
    assert!(marked(&playlist).is_empty(), "a new library marks nothing");
    assert_eq!(
        toggle(Some(handle(&book, 2))),
        loading,
        "not the page shown"
    );
    assert_eq!(toggle(None), loading);

    let Outcome::Done(added) = toggle(Some(handle(&book, 1))) else {
        panic!("the shown page is added");
    };
    let [entry] = added.entries[..] else {
        panic!("one entry is added: {added:?}");
    };
    assert_eq!(marked(&playlist), [handle(&book, 1)]);
    let catalog = library.read_only().unwrap();
    let current = catalog.find_playlist(CURRENT).unwrap().unwrap();
    assert_eq!(catalog.playlist_entries(current).unwrap()[0].id, entry);

    // On keeps the page; Off removes the entry the reader drew there.
    assert_eq!(
        playlist.toggle(Some(handle(&book, 1)), ToggleMode::On),
        Outcome::Done(PageToggle {
            removed: None,
            entries: vec![entry],
        })
    );
    assert_eq!(
        playlist.toggle(Some(handle(&book, 1)), ToggleMode::Off),
        Outcome::Done(PageToggle {
            removed: Some(entry),
            entries: Vec::new(),
        })
    );
    assert!(marked(&playlist).is_empty());
}

#[test]
fn a_book_draws_the_pages_its_entries_were_pinned_to_and_no_other_books() {
    let directory = tempfile::tempdir().unwrap();
    let (book, library) = fixture(directory.path());
    let first = playlist(&library);
    first.resolve(&book);
    for index in [2, 0] {
        first.shown(&book, index);
        assert!(matches!(
            first.toggle(Some(handle(&book, index)), ToggleMode::Toggle),
            Outcome::Done(_)
        ));
    }

    // Opened again, the book finds both pages, in the playlist's order.
    let reopened = opened(&directory.path().join("sample.cbz"));
    let again = playlist(&library);
    again.resolve(&reopened);
    assert_eq!(marked(&again), [handle(&reopened, 2), handle(&reopened, 0)]);
    // Resolving is done once; a second listing keeps the toggles since.
    again.shown(&reopened, 2);
    assert!(matches!(
        again.toggle(Some(handle(&reopened, 2)), ToggleMode::Toggle),
        Outcome::Done(_)
    ));
    again.resolve(&reopened);
    assert_eq!(marked(&again), [handle(&reopened, 0)]);

    // Another copy of the book is another book, with no marks.
    let copy = directory.path().join("copy.cbz");
    std::fs::copy(directory.path().join("sample.cbz"), &copy).unwrap();
    let other = playlist(&library);
    other.resolve(&opened(&copy));
    assert!(marked(&other).is_empty());

    // A library that cannot be read leaves the book unmarked.
    let broken = directory.path().join("broken");
    std::fs::create_dir(&broken).unwrap();
    let broken_path = broken.join("library.sqlite");
    let unreadable = Library::open(&broken_path, true).unwrap();
    // Keep the database open while making its playlist queries fail.
    rusqlite::Connection::open(&broken_path)
        .unwrap()
        .execute_batch("ALTER TABLE playlist RENAME TO unavailable_playlist")
        .unwrap();
    let lost = playlist(&unreadable);
    lost.resolve(&reopened);
    assert!(marked(&lost).is_empty());
    lost.shown(&reopened, 0);
    assert!(matches!(
        lost.toggle(Some(handle(&reopened, 0)), ToggleMode::Toggle),
        Outcome::Failed(_)
    ));
}

#[test]
fn a_page_another_window_added_since_the_book_was_read_is_drawn_once_toggled() {
    let directory = tempfile::tempdir().unwrap();
    let (book, library) = fixture(directory.path());
    let (first, second) = (playlist(&library), playlist(&library));
    for window in [&first, &second] {
        window.resolve(&book);
        window.shown(&book, 1);
    }
    let Outcome::Done(added) = second.toggle(Some(handle(&book, 1)), ToggleMode::On) else {
        panic!("the other window adds the page");
    };
    assert!(
        marked(&first).is_empty(),
        "read before the other window added"
    );

    // The library finds the other window's entry on this page: On adds no
    // second one, and this window draws the page from then on.
    assert_eq!(
        first.toggle(Some(handle(&book, 1)), ToggleMode::On),
        Outcome::Done(added.clone())
    );
    assert_eq!(marked(&first), [handle(&book, 1)]);
    assert_eq!(
        first.toggle(Some(handle(&book, 1)), ToggleMode::Toggle),
        Outcome::Done(PageToggle {
            removed: Some(added.entries[0]),
            entries: Vec::new(),
        })
    );
    assert!(marked(&first).is_empty());

    // The other window still draws the entry this one removed. Its toggle
    // finds the page empty and adds it again, and it draws only that entry.
    assert_eq!(marked(&second), [handle(&book, 1)]);
    let Outcome::Done(again) = second.toggle(Some(handle(&book, 1)), ToggleMode::Toggle) else {
        panic!("the page is added again");
    };
    assert_eq!(again.removed, None);
    assert_eq!(marked(&second), [handle(&book, 1)]);
    assert_eq!(
        second.toggle(Some(handle(&book, 1)), ToggleMode::Off),
        Outcome::Done(PageToggle {
            removed: Some(again.entries[0]),
            entries: Vec::new(),
        })
    );
    assert!(marked(&second).is_empty(), "no stale mark is left");
}
