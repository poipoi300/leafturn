//! The recent-books view of history: its order, and the record identity that
//! keys each row.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use lt_catalog::{
    journal::{Journal, JournalConfig, Reading},
    library::{LocatorKey, Timestamp},
    store::{BookId, BookOrigin, BookResolution, Catalog, ReadingMemory, RecentBook},
};
use lt_core::{
    book_setting::BookSetting,
    locator::{FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, RootLocator},
};

/// Long enough that only a listing, a flush or a close can write.
const NEVER: JournalConfig = JournalConfig {
    quiet: Duration::from_secs(3600),
    ceiling: Duration::from_secs(7200),
    save_history: true,
};

fn memory(page: &str) -> ReadingMemory {
    ReadingMemory {
        setting: BookSetting {
            page: page.into(),
            ..BookSetting::default()
        },
        shuffle: None,
        occurrence: None,
        half: None,
    }
}

/// A report that `book` shows its member `entry`.
fn reading(book: &Path, entry: &str) -> Reading {
    Reading {
        page: PageLocator {
            root: RootLocator {
                path: book.to_path_buf(),
                stamp: FileStamp {
                    id: None,
                    links: None,
                    size: 1,
                    modified: None,
                    changed: None,
                },
            },
            occurrence: OccurrenceLocator {
                selector: PageSelector::Member {
                    raw_name: Arc::from(entry.as_bytes()),
                    duplicate: 0,
                },
                evidence: PageEvidence::Member {
                    size: Some(1),
                    digest: None,
                },
            },
        },
        entry_name: entry.into(),
        half: None,
        setting: BookSetting::default(),
    }
}

fn ids(books: &[RecentBook]) -> Vec<BookId> {
    books.iter().map(|book| book.entry.book).collect()
}

fn pages(books: &[RecentBook]) -> Vec<&str> {
    books
        .iter()
        .map(|book| {
            book.book
                .memory
                .as_ref()
                .map_or("", |memory| &memory.setting.page)
        })
        .collect()
}

#[test]
fn recent_books_are_newest_first_and_keyed_by_record_identity() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&database).unwrap();
    let path = |name: &str| directory.path().join(name);
    let unresolved_origin = r"D:\Comics\Gone.cbz";
    let hint_origin = r"E:\Moved\Second.cbz";

    let (first, second, third, unresolved, virtual_place) = catalog
        .write(|writer| {
            let first = writer.native_book(&path("first.cbz"))?;
            let second = writer.native_book(&path("second.cbz"))?;
            let third = writer.native_book(&path("third.cbz"))?;
            let unresolved = writer.neeview_book(unresolved_origin, None)?;
            let virtual_place = writer.neeview_book("bookmark:/To read/", None)?;
            for (id, page, at) in [
                (first, "001.png", 30),
                (second, "002.png", 10),
                (third, "003.png", 30),
                (unresolved, "004.png", 20),
            ] {
                writer.set_memory(id, &memory(page), Some(Timestamp(at)))?;
                writer.set_history(id, Some(Timestamp(at)))?;
            }
            writer.set_history(virtual_place, Some(Timestamp(5)))?;
            Ok((first, second, third, unresolved, virtual_place))
        })
        .unwrap();

    // Equal instants keep ascending record IDs, never SQLite's row order.
    let books = catalog.recent_books().unwrap();
    assert_eq!(
        ids(&books),
        [first, third, unresolved, second, virtual_place]
    );
    assert_eq!(
        pages(&books),
        ["001.png", "003.png", "004.png", "002.png", ""]
    );
    let history: Vec<_> = books.iter().map(|book| book.entry).collect();
    assert_eq!(history, catalog.history().unwrap());
    // An unresolved book has no path and is named by its origin.
    assert_eq!(books[2].book.resolution, BookResolution::Unresolved);
    assert_eq!(
        books[2].origin,
        Some(BookOrigin {
            key: LocatorKey(unresolved_origin.into()),
            spelling: unresolved_origin.into(),
        })
    );
    assert_eq!(books[4].book.resolution, BookResolution::Virtual);
    assert_eq!(books[0].origin, None);

    // An imported alias read more recently merges into the book it turns
    // out to be: one row, under the surviving record, at the later access.
    let merged = catalog
        .write(|writer| {
            let hint = writer.neeview_book(hint_origin, Some(&path("second.cbz")))?;
            writer.set_history(hint, Some(Timestamp(40)))?;
            writer.relink(hint, &path("second.cbz"))
        })
        .unwrap();
    assert_eq!(merged, second);
    // A moved volume keeps its record and its place.
    let moved = catalog
        .write(|writer| writer.relink(third, &path("elsewhere/third.cbz")))
        .unwrap();
    assert_eq!(moved, third);
    drop(catalog);

    // The order is the catalog's own, after a restart too. A file that is
    // gone from disk keeps its row; whether it can open is the reader's call.
    let catalog = Catalog::open(&database).unwrap();
    let books = catalog.recent_books().unwrap();
    assert_eq!(
        ids(&books),
        [second, first, third, unresolved, virtual_place]
    );
    assert_eq!(books[0].entry.last_access, Timestamp(40));
    assert_eq!(
        books[0]
            .origin
            .as_ref()
            .map(|origin| origin.spelling.as_str()),
        Some(hint_origin)
    );
    assert_eq!(books[0].book.memory, Some(memory("002.png")));
    assert_eq!(
        books[2].book.resolution,
        BookResolution::Mapped {
            path: path("elsewhere/third.cbz"),
            confirmed: true,
        }
    );
    assert!(!path("elsewhere/third.cbz").exists());
    assert!(books.iter().all(|book| book.book.id == book.entry.book));
}

/// `history-order-on-disk`: open A, B and C, exit, and read the order the
/// history keeps. 46.3 saves `History.json` newest first
/// (`BookHistoryCollection.CreateMemento`, commit 686a433) and reverses an
/// oldest-first file on load. Leafturn's comparison reads the native catalog.
#[test]
fn source_case_history_order_on_disk() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let [a, b, c] = ["A.cbz", "B.cbz", "C.cbz"].map(|name| directory.path().join(name));

    // The three reports wait together and one transaction writes them, so
    // only the instant each was read can order them.
    let journal = Journal::start(Catalog::open(&database).unwrap(), NEVER);
    let handle = journal.handle();
    for book in [&a, &b, &c] {
        handle.record(reading(book, "001.png"));
    }
    journal.close().unwrap();
    assert_eq!(order(&database), [c.clone(), b.clone(), a.clone()]);

    // Reading A again brings it to the top and keeps its record.
    let before = Catalog::open(&database)
        .unwrap()
        .find_native(&a)
        .unwrap()
        .unwrap();
    let journal = Journal::start(Catalog::open(&database).unwrap(), NEVER);
    journal.handle().record(reading(&a, "007.png"));
    // Listing writes what is waiting first.
    let listed = journal.handle().recent_books().unwrap();
    assert_eq!(listed[0].entry.book, before);
    assert_eq!(pages(&listed), ["007.png", "001.png", "001.png"]);
    journal.close().unwrap();
    assert_eq!(order(&database), [a, c, b]);
}

/// The native paths of the catalog's history, newest first.
fn order(database: &Path) -> Vec<PathBuf> {
    Catalog::open(database)
        .unwrap()
        .recent_books()
        .unwrap()
        .into_iter()
        .map(|book| match book.book.resolution {
            BookResolution::Mapped { path, .. } => path,
            other => panic!("a read book has a native path, not {other:?}"),
        })
        .collect()
}

#[test]
fn turning_history_off_keeps_the_list_and_adds_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let [a, b] = ["A.cbz", "B.cbz"].map(|name| directory.path().join(name));
    let journal = Journal::start(Catalog::open(&database).unwrap(), NEVER);
    let handle = journal.handle();
    handle.record(reading(&a, "003.png"));
    let saved = handle.recent_books().unwrap();
    assert_eq!(pages(&saved), ["003.png"]);

    // Off: a waiting report is dropped, new reads are not kept, and the
    // history already saved is still listed and still resumes.
    handle.record(reading(&a, "009.png"));
    handle.set_save_history(false);
    handle.record(reading(&b, "001.png"));
    handle.record(reading(&a, "010.png"));
    assert_eq!(handle.recent_books().unwrap(), saved);
    assert_eq!(
        handle.recall(a.clone()).unwrap().unwrap().setting.page,
        "003.png"
    );

    handle.set_save_history(true);
    handle.record(reading(&b, "002.png"));
    let listed = handle.recent_books().unwrap();
    assert_eq!(pages(&listed), ["002.png", "003.png"]);
    assert!(listed[0].entry.last_access > listed[1].entry.last_access);
    journal.close().unwrap();
}

#[test]
fn a_new_report_is_newer_than_every_access_the_library_holds() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let [a, b] = ["A.cbz", "B.cbz"].map(|name| directory.path().join(name));
    // B was read at an instant the clock has not reached, as after the
    // clock stepped back.
    let mut catalog = Catalog::open(&database).unwrap();
    let future = Timestamp(i64::MAX / 2);
    let b_id = catalog
        .write(|writer| {
            let id = writer.native_book(&b)?;
            writer.set_history(id, Some(future))?;
            Ok(id)
        })
        .unwrap();
    assert_eq!(catalog.latest_access().unwrap(), Some(future));

    let journal = Journal::start(catalog, NEVER);
    journal.handle().record(reading(&a, "001.png"));
    let listed = journal.handle().recent_books().unwrap();
    assert_eq!(listed[1].entry.book, b_id);
    assert_eq!(listed[0].entry.last_access, Timestamp(future.0 + 1));
    journal.close().unwrap();

    let empty = Catalog::open(&directory.path().join("empty.sqlite")).unwrap();
    assert_eq!(empty.latest_access().unwrap(), None);
}
