//! Tests through the catalog's file-backed API.

use std::{
    num::NonZeroU16,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use lt_catalog::{
    library::{BookRecord, LocatorKey, Timestamp},
    store::{
        BookOrigin, BookResolution, Catalog, HistoryEntry, ReadingMemory, SavedOccurrence, Shuffle,
        StoreError,
    },
};
use lt_core::{
    book_setting::{AutoRotate, BookSetting, PageMode, PageSortMode, ReadOrder},
    locator::{
        FileId, FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, RootLocator,
    },
    spread::Half,
};

fn memory(page: &str) -> ReadingMemory {
    ReadingMemory {
        setting: BookSetting {
            page: page.into(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: true,
            single_first_page: true,
            single_last_page: true,
            wide_page: false,
            recursive_folder: true,
            sort_mode: PageSortMode::Random,
            auto_rotate: AutoRotate::ForcedLeft,
            base_scale: 1.125,
            effect_profile_id: 4,
        },
        shuffle: Some(Shuffle::Leafturn {
            seed: u64::MAX,
            algorithm_version: NonZeroU16::new(2).unwrap(),
        }),
        occurrence: None,
        half: Some(Half::Right),
    }
}

#[test]
fn history_transactions_share_book_memory_and_preserve_unresolved_identity() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&database).unwrap();
    let path = directory.path().join("book");
    let replacement = directory.path().join("moved");
    let origin = r"d:/Books/Book.cbz//";
    let other_origin = r"\\SERVER\Share\Book.cbz\";
    let virtual_origin = "bookmark:/To read/";
    let newer_memory = memory("chapter/page10.jpg");
    let older_memory = memory("chapter/page02.jpg");

    let (unresolved, mapped, virtual_book) = catalog
        .write(|writer| {
            let unresolved = writer.neeview_book(origin, None)?;
            assert_eq!(writer.neeview_book(r"D:\Books\Book.cbz", None)?, unresolved);
            writer.set_memory(unresolved, &newer_memory, Some(Timestamp(40)))?;
            writer.set_history(unresolved, Some(Timestamp(10)))?;
            let mapped = writer.native_book(&path)?;
            let hint = writer.neeview_book(other_origin, Some(&path))?;
            assert_ne!(hint, mapped);
            assert_eq!(
                writer.book(hint)?.unwrap().resolution,
                BookResolution::Mapped {
                    path: path.clone(),
                    confirmed: false,
                }
            );
            assert_eq!(writer.relink(hint, &path)?, mapped);
            writer.set_memory(mapped, &older_memory, Some(Timestamp(20)))?;
            writer.set_history(mapped, Some(Timestamp(30)))?;
            let virtual_book = writer.neeview_book(virtual_origin, None)?;
            writer.set_history(virtual_book, Some(Timestamp(5)))?;
            Ok((unresolved, mapped, virtual_book))
        })
        .unwrap();

    assert_eq!(catalog.find_neeview(origin).unwrap(), Some(unresolved));
    assert_eq!(catalog.find_neeview(r"d:\Books\book.cbz").unwrap(), None);
    assert_eq!(catalog.find_native(&path.join(".")).unwrap(), Some(mapped));
    assert_eq!(
        catalog.find_neeview(r"\\server\share\Book.cbz").unwrap(),
        Some(mapped)
    );
    assert_eq!(
        catalog.book(unresolved).unwrap().unwrap().resolution,
        BookResolution::Unresolved
    );
    assert_eq!(
        catalog.book(mapped).unwrap().unwrap().resolution,
        BookResolution::Mapped {
            path: path.clone(),
            confirmed: true
        }
    );
    assert_eq!(
        catalog.book(virtual_book).unwrap().unwrap().resolution,
        BookResolution::Virtual
    );

    let before = catalog.history().unwrap();
    let aborted = catalog.write(|writer| {
        assert_eq!(writer.relink(unresolved, &path)?, mapped);
        writer.set_history(mapped, None)?;
        writer.relink(virtual_book, &path)
    });
    assert!(matches!(aborted, Err(StoreError::VirtualPath)));
    assert_eq!(catalog.find_neeview(origin).unwrap(), Some(unresolved));
    assert_eq!(
        catalog.book(mapped).unwrap().unwrap().memory,
        Some(older_memory)
    );
    assert_eq!(catalog.history().unwrap(), before);

    let id = catalog
        .write(|writer| {
            assert_eq!(writer.relink(unresolved, &path)?, mapped);
            assert_eq!(writer.relink(mapped, &path)?, mapped);
            writer.relink(mapped, &replacement)
        })
        .unwrap();
    assert_eq!(id, mapped);
    drop(catalog);

    let mut catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.book(unresolved).unwrap(), None);
    assert_eq!(catalog.find_native(&path).unwrap(), None);
    assert_eq!(catalog.find_native(&replacement).unwrap(), Some(mapped));
    assert_eq!(catalog.find_neeview(other_origin).unwrap(), Some(mapped));
    assert_eq!(
        catalog.find_neeview(r"D:\Books\Book.cbz").unwrap(),
        Some(mapped)
    );
    assert_eq!(
        catalog.origins(mapped).unwrap(),
        [
            BookOrigin {
                key: LocatorKey(r"D:\Books\Book.cbz".into()),
                spelling: origin.into()
            },
            BookOrigin {
                key: LocatorKey(r"\\server\share\Book.cbz".into()),
                spelling: other_origin.into()
            },
        ]
    );
    assert_eq!(
        catalog.history().unwrap(),
        [
            HistoryEntry {
                book: mapped,
                last_access: Timestamp(30)
            },
            HistoryEntry {
                book: virtual_book,
                last_access: Timestamp(5)
            },
        ]
    );
    catalog
        .write(|writer| writer.set_history(mapped, None))
        .unwrap();
    assert_eq!(catalog.history().unwrap().len(), 1);
    let book = catalog.book(mapped).unwrap().unwrap();
    assert_eq!(book.memory, Some(newer_memory));
    assert_eq!(book.remembered_at, Some(Timestamp(40)));
}

fn stamp(modified: SystemTime) -> FileStamp {
    FileStamp {
        id: Some(FileId {
            volume: u64::MAX,
            file: 2,
        }),
        links: Some(1),
        size: u64::MAX,
        modified: Some(modified),
        changed: Some((28, 413)),
    }
}

fn member(root: &RootLocator, ordinal: u32) -> PageLocator {
    PageLocator {
        root: root.clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::Member {
                raw_name: Arc::from(b"ch\xff/001.jpg".as_slice()),
                duplicate: ordinal,
            },
            evidence: PageEvidence::Member {
                size: Some(u64::MAX),
                digest: Some([42; 32]),
            },
        },
    }
}

#[test]
fn reading_memory_retains_duplicate_occurrence_and_orders_access_instants() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&database).unwrap();
    let root = RootLocator {
        path: directory.path().join("native.cbz"),
        stamp: stamp(SystemTime::UNIX_EPOCH - Duration::new(10, 45_000)),
    };
    let mut exact = memory("chapter/001.jpg");
    exact.occurrence = Some(SavedOccurrence::Exact(member(&root, 2)));
    let mut first_match = ReadingMemory::from_neeview(BookRecord {
        setting: exact.setting.clone(),
        sort_seed: -53,
        last_access: None,
    });
    assert_eq!(first_match.shuffle, Some(Shuffle::NeeView46 { seed: -53 }));
    first_match.occurrence = Some(SavedOccurrence::LegacyFirstMatch(member(&root, 0)));
    // These are consecutive 100 ns instants, beyond f64's integer precision.
    let earlier = Timestamp(17_700_000_000_000_001);
    let later = Timestamp(earlier.0 + 1);
    let (native, legacy, unresolved, older) = catalog
        .write(|writer| {
            let native = writer.native_book(&root.path)?;
            writer.set_memory(native, &exact, Some(later))?;
            writer.set_history(native, Some(later))?;
            let legacy = writer.neeview_book(r"E:\legacy.cbz", None)?;
            writer.set_memory(legacy, &first_match, Some(later))?;
            writer.set_history(legacy, Some(later))?;
            let unresolved = writer.neeview_book(r"E:\unknown.cbz", None)?;
            writer.set_memory(unresolved, &memory("001.jpg"), None)?;
            writer.set_history(unresolved, Some(earlier))?;
            let older = writer.neeview_book(r"E:\old.cbz", None)?;
            writer.set_history(older, Some(Timestamp(-1)))?;
            Ok((native, legacy, unresolved, older))
        })
        .unwrap();
    // Reinsert in reverse tie order to make insertion order irrelevant.
    catalog
        .write(|writer| {
            writer.set_history(native, None)?;
            writer.set_history(native, Some(later))
        })
        .unwrap();
    drop(catalog);

    let catalog = Catalog::open(&database).unwrap();
    assert_eq!(
        catalog.history().unwrap(),
        [
            HistoryEntry {
                book: native,
                last_access: later
            },
            HistoryEntry {
                book: legacy,
                last_access: later
            },
            HistoryEntry {
                book: unresolved,
                last_access: earlier
            },
            HistoryEntry {
                book: older,
                last_access: Timestamp(-1)
            },
        ]
    );
    assert_eq!(catalog.book(native).unwrap().unwrap().memory, Some(exact));
    assert_eq!(
        catalog.book(legacy).unwrap().unwrap().memory,
        Some(first_match)
    );
    assert_eq!(
        catalog.book(unresolved).unwrap().unwrap().memory,
        Some(memory("001.jpg"))
    );
}

#[test]
fn folder_and_loose_memory_retain_native_selectors() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&database).unwrap();
    let root = RootLocator {
        path: directory.path().join("catalog book"),
        stamp: stamp(SystemTime::UNIX_EPOCH + Duration::from_secs(201)),
    };
    #[cfg(unix)]
    let relative = {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

        PathBuf::from(OsString::from_vec(b"page-\xff.jpg".to_vec()))
    };
    #[cfg(windows)]
    let relative = {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

        PathBuf::from(OsString::from_wide(&[0xd800, u16::from(b'a')]))
    };
    let file = FileStamp {
        id: None,
        links: None,
        size: 22,
        modified: None,
        changed: None,
    };
    let id = catalog
        .write(|writer| writer.native_book(&root.path))
        .unwrap();
    for selector in [PageSelector::File(relative), PageSelector::Loose] {
        let mut saved = memory("");
        saved.occurrence = Some(SavedOccurrence::Exact(PageLocator {
            root: root.clone(),
            occurrence: OccurrenceLocator {
                selector,
                evidence: PageEvidence::File(file),
            },
        }));
        catalog
            .write(|writer| writer.set_memory(id, &saved, None))
            .unwrap();
        drop(catalog);
        catalog = Catalog::open(&database).unwrap();
        assert_eq!(catalog.book(id).unwrap().unwrap().memory, Some(saved));
    }

    let nested = PageLocator {
        root: root.clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::Nested {
                containers: Arc::from([
                    lt_core::locator::ContainerStep::File(std::path::PathBuf::from(
                        "vol 1/ch01.cbz",
                    )),
                    lt_core::locator::ContainerStep::Member {
                        raw_name: Arc::from(b"inner.zip".as_slice()),
                        duplicate: 1,
                    },
                ]),
                raw_name: Arc::from(b"001.png".as_slice()),
                duplicate: 2,
            },
            evidence: PageEvidence::NestedMember {
                archive: Some(file),
                size: Some(128),
                digest: Some([0x5a; 32]),
            },
        },
    };
    let mut saved_nested = memory("vol 1/ch01.cbz/inner.zip/001.png");
    saved_nested.occurrence = Some(SavedOccurrence::Exact(nested));
    catalog
        .write(|writer| writer.set_memory(id, &saved_nested, None))
        .unwrap();
    drop(catalog);
    catalog = Catalog::open(&database).unwrap();
    assert_eq!(
        catalog.book(id).unwrap().unwrap().memory,
        Some(saved_nested)
    );
}

#[test]
fn invalid_writes_leave_the_existing_memory_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let mut catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    let path = directory.path().join("book.cbz");
    let id = catalog.write(|writer| writer.native_book(&path)).unwrap();

    for scale in [f64::NAN, f64::INFINITY, 0.0] {
        let mut invalid = memory("page.jpg");
        invalid.setting.base_scale = scale;
        assert!(matches!(
            catalog.write(|writer| writer.set_memory(id, &invalid, None)),
            Err(StoreError::BaseScale)
        ));
    }
    assert!(matches!(
        catalog.find_native(Path::new("relative")),
        Err(StoreError::RelativePath(_))
    ));
    assert!(matches!(
        catalog.find_neeview(" "),
        Err(StoreError::EmptyOrigin)
    ));
    assert!(matches!(
        catalog.write(|writer| writer.neeview_book("root:", Some(&path))),
        Err(StoreError::VirtualPath)
    ));
    assert!(catalog.book(id).unwrap().unwrap().memory.is_none());
}

#[test]
fn relinking_keeps_destination_memory_at_the_same_instant() {
    let directory = tempfile::tempdir().unwrap();
    let mut catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    let path = directory.path().join("book.cbz");
    let destination = memory("selected.jpg");
    let (source, target) = catalog
        .write(|writer| {
            let source = writer.neeview_book(r"C:\source.cbz", None)?;
            let target = writer.native_book(&path)?;
            writer.set_memory(source, &memory("other.jpg"), Some(Timestamp(10)))?;
            writer.set_memory(target, &destination, Some(Timestamp(10)))?;
            assert_eq!(writer.relink(source, &path)?, target);
            Ok((source, target))
        })
        .unwrap();

    assert_eq!(
        catalog.book(target).unwrap().unwrap().memory,
        Some(destination)
    );
    assert!(matches!(
        catalog.write(|writer| writer.set_memory(source, &memory("stale.jpg"), Some(Timestamp(20)))),
        Err(StoreError::UnknownBook(id)) if id == source
    ));
}

#[test]
fn archive_mapping_hints_keep_distinct_compound_paths() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&database).unwrap();
    let archive = directory.path().join("book.zip");
    let first_path = archive.join("ch").join("nested.cbz");
    let second_path = archive.join("ch").join(".").join("nested.cbz");
    let first_origin = r"D:\book.zip\ch\nested.cbz";
    let second_origin = r"D:\book.zip\ch\.\nested.cbz";
    let (first, second) = catalog
        .write(|writer| {
            let first = writer.neeview_book(first_origin, Some(&first_path))?;
            writer.set_history(first, Some(Timestamp(10)))?;
            let second = writer.neeview_book(second_origin, Some(&second_path))?;
            writer.set_history(second, Some(Timestamp(20)))?;
            Ok((first, second))
        })
        .unwrap();
    assert_ne!(first, second);
    drop(catalog);

    let mut catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.find_neeview(first_origin).unwrap(), Some(first));
    assert_eq!(catalog.find_neeview(second_origin).unwrap(), Some(second));
    assert_eq!(catalog.history().unwrap().len(), 2);
    assert_eq!(catalog.find_native(&first_path).unwrap(), None);
    for (id, expected) in [(first, &first_path), (second, &second_path)] {
        let BookResolution::Mapped {
            path,
            confirmed: false,
        } = catalog.book(id).unwrap().unwrap().resolution
        else {
            panic!("expected an unconfirmed mapping");
        };
        assert_eq!(path.as_os_str(), expected.as_os_str());
    }
    let extracted = directory.path().join("nested.cbz");
    catalog
        .write(|writer| {
            let native = writer.native_book(&extracted)?;
            assert_eq!(writer.relink(first, &extracted)?, native);
            assert_eq!(
                writer.book(second)?.unwrap().resolution,
                BookResolution::Mapped {
                    path: second_path,
                    confirmed: false,
                }
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(catalog.history().unwrap().len(), 2);
}

#[test]
fn reimport_updates_mapping_hints_until_a_filesystem_book_is_confirmed() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&database).unwrap();
    let original = "d:/book.zip/ch/nested.cbz/";
    let canonical = r"D:\book.zip\ch\nested.cbz";
    let obsolete = directory.path().join("obsolete");
    let hint = directory
        .path()
        .join("new")
        .join("book.zip")
        .join("ch")
        .join("nested.cbz");

    let id = catalog
        .write(|writer| {
            let id = writer.neeview_book(original, None)?;
            assert_eq!(writer.neeview_book(canonical, Some(&obsolete))?, id);
            assert_eq!(writer.neeview_book(canonical, Some(&hint))?, id);
            assert_eq!(writer.neeview_book(canonical, None)?, id);
            writer.set_history(id, Some(Timestamp(10)))?;
            Ok(id)
        })
        .unwrap();
    drop(catalog);

    let mut catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.find_neeview(canonical).unwrap(), Some(id));
    assert_eq!(catalog.origins(id).unwrap()[0].spelling, original);
    assert_eq!(
        catalog.book(id).unwrap().unwrap().resolution,
        BookResolution::Mapped {
            path: hint,
            confirmed: false,
        },
    );

    let confirmed = directory.path().join("native.cbz");
    catalog
        .write(|writer| {
            assert_eq!(writer.relink(id, &confirmed)?, id);
            assert_eq!(writer.neeview_book(canonical, Some(&obsolete))?, id);
            Ok(())
        })
        .unwrap();
    assert_eq!(catalog.find_native(&confirmed).unwrap(), Some(id));
    assert_eq!(catalog.history().unwrap()[0].book, id);
}
