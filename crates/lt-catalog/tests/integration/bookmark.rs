//! Bookmark membership shares one book record with history and reading memory.

use std::{num::NonZeroU16, path::Path, sync::Arc};

use lt_catalog::{
    library::Timestamp,
    store::{BookmarkEntry, Catalog, HistoryEntry, ReadingMemory, SavedOccurrence, Shuffle},
};
use lt_core::{
    book_setting::BookSetting,
    locator::{
        FileId, FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, RootLocator,
    },
    spread::Half,
};

fn memory(directory: &Path, page: &str) -> ReadingMemory {
    let root = RootLocator {
        path: directory.join("book.cbz"),
        stamp: FileStamp {
            id: Some(FileId { volume: 1, file: 7 }),
            links: Some(1),
            size: 10,
            modified: None,
            changed: None,
        },
    };
    let setting = BookSetting {
        page: page.into(),
        ..BookSetting::default()
    };
    ReadingMemory {
        setting,
        shuffle: Some(Shuffle::Leafturn {
            seed: 9,
            algorithm_version: NonZeroU16::new(1).unwrap(),
        }),
        occurrence: Some(SavedOccurrence::Exact(PageLocator {
            root,
            occurrence: OccurrenceLocator {
                selector: PageSelector::Member {
                    raw_name: Arc::from(b"page.png".as_slice()),
                    duplicate: 0,
                },
                evidence: PageEvidence::Member {
                    size: Some(5),
                    digest: None,
                },
            },
        })),
        half: Some(Half::Left),
    }
}

#[test]
fn bookmark_toggle_shares_book_memory_with_history() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let path = directory.path().join("book.cbz");
    let saved = memory(directory.path(), "chapter/page 7.png");

    // The book is read first, so it is recent and remembers its page.
    let mut catalog = Catalog::open(&database).unwrap();
    let id = catalog
        .write(|writer| {
            let id = writer.native_book(&path)?;
            writer.set_memory(id, &saved, Some(Timestamp(40)))?;
            writer.set_history(id, Some(Timestamp(50)))?;
            Ok(id)
        })
        .unwrap();
    assert!(!catalog.is_bookmarked(id).unwrap());

    // Bookmarking finds the same book. It adds no second record for the
    // path and does not touch the memory or the history time.
    let bookmarked = catalog
        .write(|writer| {
            let found = writer.find_native(&path)?.unwrap();
            writer.set_bookmark(found, Some(Timestamp(60)))?;
            assert_eq!(writer.native_book(&path)?, found);
            writer.is_bookmarked(found)
        })
        .unwrap();
    assert!(bookmarked);
    assert!(catalog.is_bookmarked(id).unwrap());
    assert_eq!(
        catalog.bookmarks().unwrap(),
        [BookmarkEntry {
            book: id,
            created_at: Timestamp(60),
        }]
    );
    let book = catalog.book(id).unwrap().unwrap();
    assert_eq!(book.memory.as_ref(), Some(&saved));
    assert_eq!(book.remembered_at, Some(Timestamp(40)));
    assert_eq!(
        catalog.history().unwrap(),
        [HistoryEntry {
            book: id,
            last_access: Timestamp(50),
        }]
    );

    // Setting it again keeps the first time it was made.
    catalog
        .write(|writer| writer.set_bookmark(id, Some(Timestamp(99))))
        .unwrap();
    assert_eq!(catalog.bookmarks().unwrap()[0].created_at, Timestamp(60));

    // After a restart the checked state is still on.
    drop(catalog);
    let mut catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.find_native(&path).unwrap(), Some(id));
    assert!(catalog.is_bookmarked(id).unwrap());

    // Clearing the bookmark leaves the book recent and on its saved page.
    catalog
        .write(|writer| writer.set_bookmark(id, None))
        .unwrap();
    assert!(!catalog.is_bookmarked(id).unwrap());
    assert!(catalog.bookmarks().unwrap().is_empty());
    drop(catalog);
    let catalog = Catalog::open(&database).unwrap();
    assert!(!catalog.is_bookmarked(id).unwrap());
    assert_eq!(catalog.find_native(&path).unwrap(), Some(id));
    let book = catalog.book(id).unwrap().unwrap();
    assert_eq!(book.memory, Some(saved));
    assert_eq!(book.remembered_at, Some(Timestamp(40)));
    assert_eq!(
        catalog.history().unwrap(),
        [HistoryEntry {
            book: id,
            last_access: Timestamp(50),
        }]
    );
}

#[test]
fn a_bookmark_survives_leaving_history_and_history_survives_a_cleared_bookmark() {
    let directory = tempfile::tempdir().unwrap();
    let mut catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    let path = directory.path().join("book.cbz");
    let id = catalog
        .write(|writer| {
            let id = writer.native_book(&path)?;
            writer.set_memory(id, &memory(directory.path(), "a.png"), Some(Timestamp(1)))?;
            writer.set_history(id, Some(Timestamp(2)))?;
            writer.set_bookmark(id, Some(Timestamp(3)))?;
            writer.set_history(id, None)?;
            Ok(id)
        })
        .unwrap();
    assert!(catalog.history().unwrap().is_empty());
    assert!(catalog.is_bookmarked(id).unwrap());
    assert!(catalog.book(id).unwrap().unwrap().memory.is_some());

    // A bookmark may exist for a book that was never read.
    let unread = directory.path().join("unread.cbz");
    let other = catalog
        .write(|writer| {
            let other = writer.native_book(&unread)?;
            writer.set_bookmark(other, Some(Timestamp(4)))?;
            Ok(other)
        })
        .unwrap();
    assert_eq!(catalog.book(other).unwrap().unwrap().memory, None);
    assert_eq!(
        catalog
            .bookmarks()
            .unwrap()
            .iter()
            .map(|entry| entry.book)
            .collect::<Vec<_>>(),
        [other, id]
    );
}

#[test]
fn relinking_a_bookmarked_book_keeps_one_bookmark_with_the_older_time() {
    let directory = tempfile::tempdir().unwrap();
    let mut catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    let path = directory.path().join("book.cbz");

    // Both books are bookmarked, so the survivor keeps the older time.
    let (source, target) = catalog
        .write(|writer| {
            let source = writer.neeview_book(r"C:\source.cbz", None)?;
            let target = writer.native_book(&path)?;
            writer.set_bookmark(source, Some(Timestamp(5)))?;
            writer.set_bookmark(target, Some(Timestamp(9)))?;
            assert_eq!(writer.relink(source, &path)?, target);
            Ok((source, target))
        })
        .unwrap();
    assert_eq!(
        catalog.bookmarks().unwrap(),
        [BookmarkEntry {
            book: target,
            created_at: Timestamp(5),
        }]
    );
    assert!(!catalog.is_bookmarked(source).unwrap());

    // Only the merged-away book was bookmarked: the survivor takes it.
    let second = directory.path().join("second.cbz");
    let (source, target) = catalog
        .write(|writer| {
            let source = writer.neeview_book(r"C:\second.cbz", None)?;
            let target = writer.native_book(&second)?;
            writer.set_bookmark(source, Some(Timestamp(7)))?;
            assert_eq!(writer.relink(source, &second)?, target);
            Ok((source, target))
        })
        .unwrap();
    assert!(catalog.is_bookmarked(target).unwrap());
    assert!(!catalog.is_bookmarked(source).unwrap());
}
