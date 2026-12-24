//! Staged NeeView imports merged into the SQLite library and rolled back.
//! The in-memory `Library::merge` of Spike F is the reference: the database
//! merge must report its tallies and conflicts. A source counts as seen only
//! while a batch of it stands, so a source whose imports changed nothing is
//! unseen here although the in-memory model has seen it.

use super::common;

use std::collections::BTreeMap;

use common::{absolute, spelled};
use lt_catalog::{
    library::{
        BookRecord, Bookmark, BookmarkFolder, FolderState, Library, Located, LocatorKey,
        PlaylistItem, QuickAccess, RecordKind, Records, Resolution, SourceFingerprint, Timestamp,
        TreeLeafId,
    },
    store::{
        BookResolution, BookmarkNodeKind, Catalog, ImportError, LocationState, QuickAccessNodeKind,
        ReadingMemory, Shuffle, StoreError,
    },
};
use lt_core::book_setting::BookSetting;
use rusqlite::Connection;

fn key(path: &str) -> LocatorKey {
    LocatorKey(path.to_owned())
}

fn source(name: &str) -> SourceFingerprint {
    SourceFingerprint(name.to_owned())
}

fn located(original: &str, resolution: Resolution) -> Located {
    Located {
        original: original.to_owned(),
        resolution,
    }
}

fn book(page: &str, last_access: Option<i64>) -> BookRecord {
    BookRecord {
        setting: BookSetting {
            page: page.to_owned(),
            ..BookSetting::default()
        },
        sort_seed: 0,
        last_access: last_access.map(Timestamp),
    }
}

fn leaf(folder: &[&str], target: &str, occurrence: usize) -> TreeLeafId {
    TreeLeafId {
        folder: folder.iter().map(|&name| name.to_owned()).collect(),
        target: key(target),
        occurrence,
    }
}

fn folder(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn item(path: &str, name: Option<&str>) -> PlaylistItem {
    PlaylistItem {
        target: key(path),
        name: name.map(str::to_owned),
        unlinked: false,
    }
}

/// A batch with every kind of record, shaped as the staging importer
/// produces it from a NeeView 46.3 profile.
fn batch() -> Records {
    let mut records = Records::default();
    for (path, original, resolution) in [
        (
            r"D:\a.zip",
            r"d:\a.zip",
            Resolution::Mapped(spelled("/mnt/d/a.zip")),
        ),
        (r"D:\b.zip", r"D:\b.zip", Resolution::Unresolved),
        (
            r"D:\a.zip\001.jpg",
            r"D:\a.zip\001.jpg",
            Resolution::Mapped(spelled("/mnt/d/a.zip/001.jpg")),
        ),
        (r"D:\", r"D:\", Resolution::Mapped(spelled("/mnt/d"))),
        ("bookmark:Manga", "bookmark:Manga", Resolution::Virtual),
    ] {
        records
            .locations
            .insert(key(path), located(original, resolution));
    }
    records
        .books
        .insert(key(r"D:\a.zip"), book("003.jpg", Some(10)));
    records.books.insert(
        key(r"D:\b.zip"),
        BookRecord {
            sort_seed: 42,
            ..book("009.jpg", None)
        },
    );
    records.bookmark_folders.insert(
        folder(&["Manga"]),
        BookmarkFolder {
            position: 1,
            color: Some("#FF0000".into()),
            entry_time: Some(Timestamp(3)),
        },
    );
    records.bookmark_folders.insert(
        folder(&["Manga", "Ongoing"]),
        BookmarkFolder {
            position: 2,
            color: None,
            entry_time: None,
        },
    );
    for (id, position, name) in [
        (leaf(&[], r"D:\b.zip", 0), 0, None),
        (leaf(&["Manga"], r"D:\a.zip", 0), 0, Some("first")),
        (leaf(&["Manga"], r"D:\a.zip", 1), 1, Some("again")),
        (leaf(&["Manga", "Ongoing"], r"D:\b.zip", 0), 0, None),
    ] {
        records.bookmarks.insert(
            id,
            Bookmark {
                position,
                name: name.map(str::to_owned),
                entry_time: Some(Timestamp(5)),
                unlinked: false,
            },
        );
    }
    records.quick_access_folders.insert(folder(&["Pinned"]), 0);
    records.quick_access.insert(
        leaf(&[], r"D:\", 0),
        QuickAccess {
            position: 1,
            name: Some("Drive".into()),
            search: None,
        },
    );
    records.quick_access.insert(
        leaf(&["Pinned"], "bookmark:Manga", 0),
        QuickAccess {
            position: 0,
            name: None,
            search: Some("vol".into()),
        },
    );
    records.folders.insert(
        key(r"D:\"),
        FolderState {
            order: Some("TimeStamp".into()),
            recursive: None,
            seed: 7,
            thumbnails: BTreeMap::from([("a.zip".to_owned(), r"D:\a.zip\001.jpg".to_owned())]),
        },
    );
    records.playlists.insert(
        "Default.nvpls".into(),
        vec![
            item(r"D:\a.zip\001.jpg", None),
            item(r"D:\a.zip\001.jpg", Some("again")),
        ],
    );
    records
}

fn open() -> (tempfile::TempDir, Catalog) {
    let directory = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    (directory, catalog)
}

/// Every library table, row by row, for comparing whole states.
fn dump(directory: &tempfile::TempDir) -> Vec<String> {
    let connection = Connection::open(directory.path().join("library.sqlite")).unwrap();
    let mut rows = Vec::new();
    for table in [
        "book",
        "book_origin",
        "history",
        "bookmark",
        "location",
        "bookmark_node",
        "quick_access_node",
        "folder_config",
        "playlist",
        "playlist_entry",
        "page_mark",
    ] {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
            .unwrap();
        let width = statement.column_count();
        let mut query = statement.query([]).unwrap();
        while let Some(row) = query.next().unwrap() {
            let values: Vec<String> = (0..width)
                .map(|index| format!("{:?}", row.get_ref(index).unwrap()))
                .collect();
            rows.push(format!("{table}: {}", values.join(" | ")));
        }
    }
    rows
}

#[test]
fn an_import_writes_every_kind_of_record_as_the_source_arranged_it() {
    let (_directory, mut catalog) = open();
    let outcome = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap();
    assert!(outcome.batch.is_some());
    assert!(!outcome.report.source_seen);
    assert!(outcome.report.conflicts.is_empty());

    let a = catalog.find_neeview(r"D:\a.zip").unwrap().unwrap();
    let b = catalog.find_neeview(r"D:\b.zip").unwrap().unwrap();
    let stored_a = catalog.book(a).unwrap().unwrap();
    assert_eq!(
        stored_a.resolution,
        BookResolution::Mapped {
            path: absolute("/mnt/d/a.zip"),
            confirmed: false,
        }
    );
    assert_eq!(stored_a.remembered_at, Some(Timestamp(10)));
    assert_eq!(stored_a.memory.unwrap().setting.page, "003.jpg");
    assert_eq!(catalog.origins(a).unwrap()[0].spelling, r"d:\a.zip");
    let stored_b = catalog.book(b).unwrap().unwrap();
    assert_eq!(stored_b.resolution, BookResolution::Unresolved);
    assert_eq!(
        stored_b.memory.unwrap().shuffle,
        Some(Shuffle::NeeView46 { seed: 42 })
    );
    let history: Vec<_> = catalog
        .history()
        .unwrap()
        .iter()
        .map(|entry| entry.book)
        .collect();
    assert_eq!(
        history,
        [a],
        "a book known only through a bookmark has no history"
    );

    let root = catalog.bookmark_children(None).unwrap();
    assert_eq!(root.len(), 2);
    assert!(matches!(&root[0].kind, BookmarkNodeKind::Book { book, .. } if *book == b));
    let BookmarkNodeKind::Folder {
        name,
        color,
        entry_time,
    } = &root[1].kind
    else {
        panic!("Manga is a folder");
    };
    assert_eq!(
        (name.as_str(), color.as_deref(), *entry_time),
        ("Manga", Some("#FF0000"), Some(Timestamp(3)))
    );
    let manga: Vec<_> = catalog
        .bookmark_children(Some(root[1].id))
        .unwrap()
        .into_iter()
        .map(|node| match node.kind {
            BookmarkNodeKind::Book { name, .. } => name.unwrap_or_default(),
            BookmarkNodeKind::Folder { name, .. } => format!("[{name}]"),
        })
        .collect();
    assert_eq!(manga, ["first", "again", "[Ongoing]"], "the source's order");
    assert_eq!(catalog.bookmark_places(a).unwrap().len(), 2);
    assert_eq!(catalog.bookmark_places(b).unwrap().len(), 2);

    let quick = catalog.quick_access_children(None).unwrap();
    assert!(matches!(&quick[0].kind, QuickAccessNodeKind::Folder { name } if name == "Pinned"));
    assert!(
        matches!(&quick[1].kind, QuickAccessNodeKind::Entry { name: Some(name), .. } if name == "Drive")
    );
    let pinned = catalog.quick_access_children(Some(quick[0].id)).unwrap();
    assert!(
        matches!(&pinned[0].kind, QuickAccessNodeKind::Entry { search: Some(words), .. } if words == "vol")
    );

    let drive = catalog.find_location(r"D:\").unwrap().unwrap();
    assert_eq!(catalog.folder_config(drive).unwrap().unwrap().seed, 7);
    let shelf = catalog
        .location(catalog.find_location("bookmark:Manga").unwrap().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(shelf.state, LocationState::Virtual);

    let playlist = catalog.find_playlist("Default.nvpls").unwrap().unwrap();
    let entries = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].place.id, entries[1].place.id);
    assert_eq!(entries[1].name.as_deref(), Some("again"));
}

#[test]
fn the_database_merge_reports_what_the_in_memory_merge_reports() {
    let (_directory, mut catalog) = open();
    let mut library = Library::default();

    let mut newer = batch();
    newer
        .books
        .insert(key(r"D:\a.zip"), book("020.jpg", Some(30)));
    newer
        .books
        .insert(key(r"D:\b.zip"), book("001.jpg", Some(5)));
    for bookmark in newer.bookmarks.values_mut() {
        bookmark.position += 4;
    }
    newer.locations.insert(
        key(r"D:\b.zip"),
        located(r"D:\b.zip", Resolution::Mapped(spelled("/mnt/d/b.zip"))),
    );
    newer.locations.insert(
        key(r"D:\a.zip"),
        located(r"D:\A.ZIP", Resolution::Unresolved),
    );
    newer.folders.get_mut(&key(r"D:\")).unwrap().seed = 8;
    newer.quick_access_folders.insert(folder(&["Pinned"]), 3);
    newer
        .bookmark_folders
        .get_mut(&folder(&["Manga"]))
        .unwrap()
        .color = None;
    newer.playlists.insert(
        "Default.nvpls".into(),
        vec![
            item(r"D:\a.zip\001.jpg", None),
            item(r"D:\a.zip\001.jpg", Some("renamed")),
            item(r"D:\a.zip\001.jpg", None),
        ],
    );
    newer
        .playlists
        .insert("Other.nvpls".into(), vec![item(r"D:\b.zip", None)]);
    newer.locations.insert(
        key(r"D:\b.zip"),
        located(r"D:\b.zip", Resolution::Mapped(spelled("/mnt/d/b.zip"))),
    );

    let mut older = batch();
    older
        .books
        .insert(key(r"D:\a.zip"), book("002.jpg", Some(15)));
    older
        .books
        .insert(key(r"D:\b.zip"), book("002.jpg", Some(5)));

    for (name, records) in [
        ("s1", batch()),
        ("s1", batch()),
        ("s2", newer),
        ("s3", older),
        ("s2", Records::default()),
    ] {
        let expected = library.merge(source(name), records.clone());
        let outcome = catalog
            .import(&source(name), &records, Timestamp(100))
            .unwrap();
        assert_eq!(outcome.report.tallies, expected.tallies, "{name}");
        assert_eq!(outcome.report.conflicts, expected.conflicts, "{name}");
        assert_eq!(outcome.report.source_seen, expected.source_seen, "{name}");
        assert_eq!(outcome.batch.is_none(), expected.is_noop(), "{name}");
    }
    let a = catalog.find_neeview(r"D:\a.zip").unwrap().unwrap();
    assert_eq!(
        catalog
            .book(a)
            .unwrap()
            .unwrap()
            .memory
            .unwrap()
            .setting
            .page,
        "020.jpg"
    );
    assert_eq!(
        library.records.books[&key(r"D:\a.zip")].setting.page,
        "020.jpg"
    );
    assert_eq!(catalog.origins(a).unwrap()[0].spelling, r"d:\a.zip");
}

#[test]
fn importing_the_same_batch_twice_changes_nothing() {
    let (directory, mut catalog) = open();
    let first = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap();
    assert_eq!(first.report.tallies[&RecordKind::PlaylistItem].inserted, 2);
    let before = dump(&directory);
    let second = catalog
        .import(&source("s1"), &batch(), Timestamp(200))
        .unwrap();
    assert!(second.report.source_seen);
    assert!(second.report.is_noop());
    assert!(second.report.conflicts.is_empty());
    assert_eq!(second.batch, None);
    assert_eq!(dump(&directory), before);
}

#[test]
fn edits_made_in_leafturn_never_turn_a_reimport_into_conflicts() {
    let (_directory, mut catalog) = open();
    catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap();
    let manga = catalog.bookmark_children(None).unwrap()[1].id;
    let drive = catalog.find_location(r"D:\").unwrap().unwrap();
    let playlist = catalog.find_playlist("Default.nvpls").unwrap().unwrap();
    let entry = catalog.playlist_entries(playlist).unwrap()[1].id;
    catalog
        .write(|writer| {
            writer.rename_bookmark_node(manga, Some("Comics"))?;
            writer.move_bookmark_node(manga, None, 0)?;
            writer.set_folder_config(
                drive,
                Some(&FolderState {
                    order: None,
                    recursive: Some(false),
                    seed: 0,
                    thumbnails: BTreeMap::new(),
                }),
            )?;
            writer.rename_entry(entry, Some("mine"))
        })
        .unwrap();
    let again = catalog
        .import(&source("s1"), &batch(), Timestamp(200))
        .unwrap();
    assert!(
        again.report.conflicts.is_empty(),
        "{:?}",
        again.report.conflicts
    );
    assert!(again.report.is_noop());
    let root = catalog.bookmark_children(None).unwrap();
    assert!(matches!(&root[0].kind, BookmarkNodeKind::Folder { name, .. } if name == "Comics"));

    let mut changed = batch();
    changed
        .bookmark_folders
        .get_mut(&folder(&["Manga"]))
        .unwrap()
        .color = Some("#00FF00".into());
    let report = catalog
        .import(&source("s2"), &changed, Timestamp(300))
        .unwrap()
        .report;
    assert_eq!(report.tallies[&RecordKind::BookmarkFolder].conflicts, 1);
    let root = catalog.bookmark_children(None).unwrap();
    assert!(
        matches!(&root[0].kind, BookmarkNodeKind::Folder { color: Some(color), .. } if color == "#FF0000"),
        "the existing arrangement is kept"
    );
}

#[test]
fn natively_made_records_compare_with_their_own_values() {
    let (_directory, mut catalog) = open();
    let drive_state = batch().folders[&key(r"D:\")].clone();
    let (playlist, drive) = catalog
        .write(|writer| {
            let drive = writer.neeview_location(r"D:\", Some(&absolute("/mnt/d")))?;
            writer.set_folder_config(drive, Some(&drive_state))?;
            let playlist = writer.create_playlist("Default.nvpls")?;
            let page = writer.neeview_location(r"D:\a.zip\001.jpg", None)?;
            writer.insert_entries(
                playlist,
                None,
                &[lt_catalog::store::NewEntry {
                    location: page,
                    name: Some("other".into()),
                    unlinked: false,
                }],
            )?;
            Ok((playlist, drive))
        })
        .unwrap();
    let report = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap()
        .report;
    assert_eq!(report.tallies[&RecordKind::Folder].unchanged, 1);
    let items = report.tallies[&RecordKind::PlaylistItem];
    assert_eq!((items.conflicts, items.inserted), (1, 1));
    assert_eq!(catalog.playlist_entries(playlist).unwrap().len(), 2);
    assert!(catalog.folder_config(drive).unwrap().is_some());
}

#[test]
fn a_confirmed_location_outranks_every_import() {
    let (directory, mut catalog) = open();
    catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap();
    let drive = catalog.find_location(r"D:\").unwrap().unwrap();
    let stamp = lt_core::locator::FileStamp {
        id: None,
        links: None,
        size: 0,
        modified: None,
        changed: None,
    };
    catalog
        .write(|writer| writer.verify_location(drive, directory.path(), &stamp, Timestamp(150)))
        .unwrap();
    let mut remapped = batch();
    remapped.locations.insert(
        key(r"D:\"),
        located(r"D:\", Resolution::Mapped(spelled("/media/d"))),
    );
    let report = catalog
        .import(&source("s2"), &remapped, Timestamp(200))
        .unwrap()
        .report;
    assert_eq!(report.tallies[&RecordKind::Location].stale, 1);
    assert!(matches!(
        catalog.location(drive).unwrap().unwrap().state,
        LocationState::Native { .. }
    ));
}

#[test]
fn a_rollback_restores_the_library_as_it_was() {
    let (directory, mut catalog) = open();
    let book_a = catalog
        .write(|writer| {
            let id = writer.neeview_book(r"D:\a.zip", None)?;
            let memory = ReadingMemory::from_neeview(book("001.jpg", Some(4)));
            writer.set_memory(id, &memory, Some(Timestamp(4)))?;
            writer.set_history(id, Some(Timestamp(4)))?;
            Ok(id)
        })
        .unwrap();
    let before = dump(&directory);
    let outcome = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap();
    assert_eq!(
        catalog
            .book(book_a)
            .unwrap()
            .unwrap()
            .memory
            .unwrap()
            .setting
            .page,
        "003.jpg"
    );
    assert_ne!(dump(&directory), before);

    let batch_id = outcome.batch.unwrap();
    let report = catalog.rollback_import(batch_id, Timestamp(200)).unwrap();
    assert!(report.reverted > 0);
    assert_eq!(report.skipped, 0);
    assert_eq!(dump(&directory), before);
    assert!(matches!(
        catalog.rollback_import(batch_id, Timestamp(300)),
        Err(ImportError::RolledBack(_))
    ));

    let again = catalog
        .import(&source("s1"), &batch(), Timestamp(400))
        .unwrap();
    assert!(
        !again.report.source_seen,
        "a rolled back source counts as unseen"
    );
    assert!(again.batch.is_some());
}

#[test]
fn a_rollback_refuses_to_overwrite_later_changes_and_changes_nothing() {
    let (directory, mut catalog) = open();
    let outcome = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap();
    let batch_id = outcome.batch.unwrap();
    let a = catalog.find_neeview(r"D:\a.zip").unwrap().unwrap();
    catalog
        .write(|writer| writer.set_history(a, Some(Timestamp(500))))
        .unwrap();
    let after_reading = dump(&directory);
    assert!(matches!(
        catalog.rollback_import(batch_id, Timestamp(600)),
        Err(ImportError::Diverged {
            table: "history",
            ..
        })
    ));
    assert_eq!(dump(&directory), after_reading);
}

#[test]
fn a_rollback_refuses_to_delete_what_was_added_under_or_onto_imported_rows() {
    let (_directory, mut catalog) = open();
    let batch_id = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap()
        .batch
        .unwrap();
    let ongoing = {
        let manga = catalog.bookmark_children(None).unwrap()[1].id;
        catalog.bookmark_children(Some(manga)).unwrap()[2].id
    };
    let note = catalog
        .write(|writer| writer.add_bookmark_folder(Some(ongoing), "Mine", None))
        .unwrap();
    assert!(matches!(
        catalog.rollback_import(batch_id, Timestamp(200)),
        Err(ImportError::Diverged {
            table: "bookmark_node",
            ..
        })
    ));
    catalog
        .write(|writer| writer.remove_bookmark_node(note))
        .unwrap();

    let shelf = catalog.find_location("bookmark:Manga").unwrap().unwrap();
    let mine = catalog
        .write(|writer| writer.add_quick_access(None, shelf, Some("mine"), None))
        .unwrap();
    assert!(matches!(
        catalog.rollback_import(batch_id, Timestamp(200)),
        Err(ImportError::Diverged {
            table: "location",
            ..
        })
    ));
    catalog
        .write(|writer| writer.remove_quick_access_node(mine))
        .unwrap();

    let playlist = catalog.find_playlist("Default.nvpls").unwrap().unwrap();
    let page = catalog.find_location(r"D:\a.zip\001.jpg").unwrap().unwrap();
    let added = catalog
        .write(|writer| {
            let other = writer.native_location(&absolute("/srv/x.jpg"))?;
            let _ = page;
            writer.insert_entries(
                playlist,
                None,
                &[lt_catalog::store::NewEntry {
                    location: other,
                    name: None,
                    unlinked: false,
                }],
            )
        })
        .unwrap();
    assert!(matches!(
        catalog.rollback_import(batch_id, Timestamp(200)),
        Err(ImportError::Diverged {
            table: "playlist",
            ..
        })
    ));
    catalog
        .write(|writer| writer.remove_entry(added[0]))
        .unwrap();

    let b = catalog.find_neeview(r"D:\b.zip").unwrap().unwrap();
    let place = catalog
        .write(|writer| {
            let folder = writer.add_bookmark_folder(None, "Native", None)?;
            writer.add_bookmark(Some(folder), b, None, Timestamp(150))
        })
        .unwrap();
    assert!(matches!(
        catalog.rollback_import(batch_id, Timestamp(200)),
        Err(ImportError::Diverged {
            table: "bookmark",
            ..
        })
    ));
    catalog
        .write(|writer| writer.remove_bookmark_node(place))
        .unwrap();
    catalog.rollback_import(batch_id, Timestamp(200)).unwrap();
    assert!(catalog.bookmark_children(None).unwrap().iter().all(
        |node| matches!(&node.kind, BookmarkNodeKind::Folder { name, .. } if name == "Native")
    ));
}

#[test]
fn a_rollback_skips_rows_deleted_since_and_closes_the_gaps_they_leave() {
    let (_directory, mut catalog) = open();
    let existing = catalog
        .write(|writer| {
            let id = writer.neeview_book(r"D:\a.zip", None)?;
            writer.set_memory(
                id,
                &ReadingMemory::from_neeview(book("001.jpg", Some(4))),
                Some(Timestamp(4)),
            )?;
            writer.set_history(id, Some(Timestamp(4)))?;
            writer.add_bookmark_folder(None, "Before", None)?;
            Ok(id)
        })
        .unwrap();
    let batch_id = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap()
        .batch
        .unwrap();
    let after = catalog
        .write(|writer| writer.add_bookmark_folder(None, "After", None))
        .unwrap();
    let imported_root_book = catalog.bookmark_children(None).unwrap()[1].id;
    catalog
        .write(|writer| {
            writer.remove_bookmark_node(imported_root_book)?;
            writer.set_history(existing, None)
        })
        .unwrap();
    let report = catalog.rollback_import(batch_id, Timestamp(200)).unwrap();
    assert_eq!(
        report.skipped, 1,
        "the history row the import updated is gone"
    );
    let root = catalog.bookmark_children(None).unwrap();
    assert_eq!(
        root.iter().map(|node| node.position).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(root[1].id, after);
    assert_eq!(
        catalog
            .book(existing)
            .unwrap()
            .unwrap()
            .memory
            .unwrap()
            .setting
            .page,
        "001.jpg",
        "the memory the import replaced is back"
    );
}

#[test]
fn a_batch_that_names_unstaged_places_or_folders_changes_nothing() {
    let (directory, mut catalog) = open();
    let before = dump(&directory);

    let mut unknown = batch();
    unknown.locations.remove(&key(r"D:\b.zip"));
    assert!(matches!(
        catalog.import(&source("s1"), &unknown, Timestamp(1)),
        Err(ImportError::UnknownLocation(found)) if found == key(r"D:\b.zip")
    ));
    let mut orphan = batch();
    orphan.bookmark_folders.remove(&folder(&["Manga"]));
    assert!(matches!(
        catalog.import(&source("s1"), &orphan, Timestamp(1)),
        Err(ImportError::MissingFolder(found)) if found == folder(&["Manga"])
    ));
    let mut relative = batch();
    relative.locations.insert(
        key(r"D:\b.zip"),
        located(r"D:\b.zip", Resolution::Mapped("b.zip".into())),
    );
    assert!(matches!(
        catalog.import(&source("s1"), &relative, Timestamp(1)),
        Err(ImportError::Store(StoreError::RelativePath(_)))
    ));
    let mut misnamed = batch();
    misnamed.playlists.insert("Default".into(), Vec::new());
    assert!(matches!(
        catalog.import(&source("s1"), &misnamed, Timestamp(1)),
        Err(ImportError::Store(StoreError::PlaylistName(_)))
    ));
    assert_eq!(dump(&directory), before);
    let valid = catalog
        .import(&source("s1"), &batch(), Timestamp(2))
        .unwrap();
    catalog
        .rollback_import(valid.batch.unwrap(), Timestamp(3))
        .unwrap();
    assert_eq!(dump(&directory), before);
}

#[test]
fn an_unknown_batch_cannot_be_rolled_back() {
    let (_directory, mut catalog) = open();
    let (_other_directory, mut other) = open();
    let mut foreign = None;
    for name in ["a", "b", "c"] {
        let mut records = Records::default();
        records.locations.insert(
            key(&format!(r"D:\{name}")),
            located(name, Resolution::Unresolved),
        );
        foreign = other
            .import(&source(name), &records, Timestamp(1))
            .unwrap()
            .batch;
    }
    assert!(matches!(
        catalog.rollback_import(foreign.unwrap(), Timestamp(2)),
        Err(ImportError::UnknownBatch(_))
    ));
}

#[test]
fn an_import_after_a_hint_moves_unconfirmed_books_with_their_location() {
    let (_directory, mut catalog) = open();
    let b = catalog
        .write(|writer| writer.neeview_book(r"D:\b.zip", None))
        .unwrap();
    let mut mapped = batch();
    mapped.locations.insert(
        key(r"D:\b.zip"),
        located(r"D:\b.zip", Resolution::Mapped(spelled("/mnt/d/b.zip"))),
    );
    let batch_id = catalog
        .import(&source("s1"), &mapped, Timestamp(10))
        .unwrap()
        .batch
        .unwrap();
    assert_eq!(
        catalog.book(b).unwrap().unwrap().resolution,
        BookResolution::Mapped {
            path: absolute("/mnt/d/b.zip"),
            confirmed: false,
        }
    );
    catalog.rollback_import(batch_id, Timestamp(20)).unwrap();
    assert_eq!(
        catalog.book(b).unwrap().unwrap().resolution,
        BookResolution::Unresolved
    );
}

#[test]
fn corrupt_change_records_stop_a_rollback_before_it_changes_anything() {
    let (directory, mut catalog) = open();
    let batch_id = catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap()
        .batch
        .unwrap();
    assert!(batch_id.get() > 0);
    let imported = dump(&directory);
    let raw = Connection::open(directory.path().join("library.sqlite")).unwrap();
    raw.execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    for (corruption, repair) in [
        (
            "UPDATE import_change SET table_name = 'bogus' WHERE seq = 0",
            "UPDATE import_change SET table_name = 'location' WHERE seq = 0",
        ),
        (
            "UPDATE import_change SET row_key = '[1]' WHERE seq = 0",
            "UPDATE import_change SET row_key = '1' WHERE seq = 0",
        ),
        (
            "UPDATE import_change SET row_key = '{' WHERE seq = 0",
            "UPDATE import_change SET row_key = '1' WHERE seq = 0",
        ),
    ] {
        raw.execute_batch(corruption).unwrap();
        let error = catalog
            .rollback_import(batch_id, Timestamp(200))
            .unwrap_err();
        assert!(
            matches!(
                error,
                ImportError::Store(StoreError::Corrupt { .. } | StoreError::Data(_))
            ),
            "{corruption}: {error}"
        );
        assert_eq!(dump(&directory), imported, "{corruption}");
        raw.execute_batch(repair).unwrap();
    }
    catalog.rollback_import(batch_id, Timestamp(300)).unwrap();
}

/// One NeeView book at `path` with no mapping, last read at time 10.
fn single(path: &str) -> Records {
    let mut records = Records::default();
    records
        .locations
        .insert(key(path), located(path, Resolution::Unresolved));
    records.books.insert(key(path), book("001.jpg", Some(10)));
    records
}

#[test]
fn a_reimport_never_replaces_memory_read_since_even_out_of_history() {
    let (_directory, mut catalog) = open();
    let records = single(r"D:\h.zip");
    catalog
        .import(&source("s1"), &records, Timestamp(100))
        .unwrap();
    let id = catalog.find_neeview(r"D:\h.zip").unwrap().unwrap();
    catalog
        .write(|writer| {
            let memory = ReadingMemory::from_neeview(book("050.jpg", Some(500)));
            writer.set_memory(id, &memory, Some(Timestamp(500)))?;
            writer.set_history(id, Some(Timestamp(500)))?;
            writer.set_history(id, None)
        })
        .unwrap();

    let again = catalog
        .import(&source("s2"), &records, Timestamp(600))
        .unwrap();
    assert_eq!(again.report.tallies[&RecordKind::Book].stale, 1);
    assert_eq!(again.batch, None);
    let stored = catalog.book(id).unwrap().unwrap();
    assert_eq!(stored.memory.unwrap().setting.page, "050.jpg");
    assert_eq!(stored.remembered_at, Some(Timestamp(500)));
    assert!(
        catalog.history().unwrap().is_empty(),
        "the removal from history stands"
    );
}

#[test]
fn a_scale_the_library_refuses_fails_the_import_and_changes_nothing() {
    let (directory, mut catalog) = open();
    let before = dump(&directory);
    for scale in [f64::NAN, f64::INFINITY, 0.0, -1.0] {
        let mut records = batch();
        records
            .books
            .get_mut(&key(r"D:\b.zip"))
            .unwrap()
            .setting
            .base_scale = scale;
        let error = catalog
            .import(&source("s1"), &records, Timestamp(1))
            .unwrap_err();
        assert!(
            matches!(
                &error,
                ImportError::Record { key: found, source: StoreError::BaseScale }
                    if *found == key(r"D:\b.zip")
            ),
            "{scale}: {error}"
        );
        assert_eq!(dump(&directory), before, "{scale}");
    }
}

#[test]
fn a_reimport_keeps_a_hint_given_to_its_book_since() {
    let (_directory, mut catalog) = open();
    let mut records = single(r"D:\b.zip");
    records.locations.insert(
        key(r"D:\b.zip"),
        located(r"D:\b.zip", Resolution::Mapped(spelled("/mnt/d/b.zip"))),
    );
    catalog
        .import(&source("s1"), &records, Timestamp(100))
        .unwrap();
    let id = catalog
        .write(|writer| writer.neeview_book(r"D:\b.zip", Some(&absolute("/media/usb/b.zip"))))
        .unwrap();
    let hinted = BookResolution::Mapped {
        path: absolute("/media/usb/b.zip"),
        confirmed: false,
    };
    assert_eq!(catalog.book(id).unwrap().unwrap().resolution, hinted);

    let again = catalog
        .import(&source("s1"), &records, Timestamp(200))
        .unwrap();
    assert!(again.report.is_noop());
    assert_eq!(again.batch, None);
    assert_eq!(catalog.book(id).unwrap().unwrap().resolution, hinted);
}

#[test]
fn an_imported_bookmark_takes_the_place_made_in_leafturn_for_its_book() {
    let (directory, mut catalog) = open();
    let mark = |position| Bookmark {
        position,
        name: None,
        entry_time: Some(Timestamp(5)),
        unlinked: false,
    };
    let mut first = Records::default();
    for path in [r"D:\x.zip", r"D:\y.zip"] {
        first
            .locations
            .insert(key(path), located(path, Resolution::Unresolved));
    }
    first.bookmark_folders.insert(
        folder(&["Manga"]),
        BookmarkFolder {
            position: 0,
            color: None,
            entry_time: None,
        },
    );
    first
        .bookmarks
        .insert(leaf(&["Manga"], r"D:\x.zip", 0), mark(0));
    catalog
        .import(&source("s1"), &first, Timestamp(100))
        .unwrap();
    let manga = catalog.bookmark_children(None).unwrap()[0].id;
    let (y, own) = catalog
        .write(|writer| {
            let y = writer.neeview_book(r"D:\y.zip", None)?;
            Ok((
                y,
                writer.add_bookmark(Some(manga), y, Some("mine"), Timestamp(150))?,
            ))
        })
        .unwrap();
    let before = dump(&directory);

    let mut second = first.clone();
    second
        .bookmarks
        .insert(leaf(&["Manga"], r"D:\y.zip", 0), mark(1));
    second
        .bookmarks
        .insert(leaf(&["Manga"], r"D:\y.zip", 1), mark(2));
    let outcome = catalog
        .import(&source("s2"), &second, Timestamp(200))
        .unwrap();
    let tally = &outcome.report.tallies[&RecordKind::Bookmark];
    assert_eq!((tally.unchanged, tally.updated, tally.inserted), (1, 1, 1));
    let places = catalog.bookmark_places(y).unwrap();
    assert_eq!(places.len(), 2, "the source's own repeat is kept");
    assert_eq!(places[0], own);
    let shelf = catalog.bookmark_children(Some(manga)).unwrap();
    assert!(
        matches!(&shelf[1].kind, BookmarkNodeKind::Book { name: Some(name), .. } if name == "mine"),
        "the place keeps its own fields"
    );

    catalog
        .rollback_import(outcome.batch.unwrap(), Timestamp(300))
        .unwrap();
    assert_eq!(dump(&directory), before);
    let again = catalog
        .import(&source("s2"), &second, Timestamp(400))
        .unwrap();
    assert!(again.batch.is_some());
    assert_eq!(catalog.bookmark_places(y).unwrap().len(), 2);
}

#[test]
fn an_imported_folder_needs_a_name_as_every_folder_does() {
    let (directory, mut catalog) = open();
    let before = dump(&directory);
    for name in ["", "  "] {
        let mut bookmarks = Records::default();
        bookmarks.bookmark_folders.insert(
            folder(&[name]),
            BookmarkFolder {
                position: 0,
                color: None,
                entry_time: None,
            },
        );
        let mut quick_access = Records::default();
        quick_access.quick_access_folders.insert(folder(&[name]), 0);
        for records in [bookmarks, quick_access] {
            assert!(matches!(
                catalog.import(&source("s1"), &records, Timestamp(1)),
                Err(ImportError::BlankFolder(found)) if found == folder(&[name])
            ));
        }
    }
    assert_eq!(dump(&directory), before);
}

#[test]
fn batches_roll_back_newest_first() {
    let (directory, mut catalog) = open();
    let before = dump(&directory);
    let first = single(r"D:\k.zip");
    let mut second = first.clone();
    second.locations.insert(
        key(r"D:\extra.zip"),
        located(r"D:\extra.zip", Resolution::Unresolved),
    );
    let older = catalog
        .import(&source("A"), &first, Timestamp(100))
        .unwrap()
        .batch
        .unwrap();
    let newer = catalog
        .import(&source("B"), &second, Timestamp(200))
        .unwrap()
        .batch
        .unwrap();
    let standing = dump(&directory);

    assert!(matches!(
        catalog.rollback_import(older, Timestamp(300)),
        Err(ImportError::Later(later)) if later == newer
    ));
    assert_eq!(dump(&directory), standing);
    catalog.rollback_import(newer, Timestamp(300)).unwrap();
    catalog.rollback_import(older, Timestamp(400)).unwrap();
    assert_eq!(dump(&directory), before);
}

#[test]
fn a_rollback_checks_and_restores_only_the_columns_it_logged() {
    let (directory, mut catalog) = open();
    let existing = catalog
        .write(|writer| writer.neeview_location(r"D:\b.zip", None))
        .unwrap();
    let mut records = Records::default();
    records.locations.insert(
        key(r"D:\b.zip"),
        located(r"D:\b.zip", Resolution::Mapped(spelled("/mnt/d/b.zip"))),
    );
    records.locations.insert(
        key(r"D:\c.zip"),
        located(r"D:\c.zip", Resolution::Unresolved),
    );
    let batch_id = catalog
        .import(&source("s1"), &records, Timestamp(1))
        .unwrap()
        .batch
        .unwrap();
    let raw = Connection::open(directory.path().join("library.sqlite")).unwrap();
    raw.execute_batch(
        "ALTER TABLE location ADD COLUMN extra TEXT;
         UPDATE location SET extra = 'kept';",
    )
    .unwrap();

    let report = catalog.rollback_import(batch_id, Timestamp(2)).unwrap();
    assert_eq!((report.reverted, report.skipped), (2, 0));
    assert_eq!(
        catalog.location(existing).unwrap().unwrap().state,
        LocationState::Unresolved
    );
    assert_eq!(catalog.find_location(r"D:\c.zip").unwrap(), None);
    let extra: String = raw
        .query_row(
            "SELECT extra FROM location WHERE id = ?1",
            [existing.get()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(extra, "kept");
}

#[test]
fn a_source_counts_as_seen_only_while_a_batch_of_it_stands() {
    let (_directory, mut catalog) = open();
    catalog
        .import(&source("s1"), &batch(), Timestamp(100))
        .unwrap();
    for at in [200, 300] {
        let outcome = catalog
            .import(&source("s2"), &batch(), Timestamp(at))
            .unwrap();
        assert_eq!(outcome.batch, None);
        assert!(
            !outcome.report.source_seen,
            "an import that changed nothing leaves no batch to be seen by"
        );
    }
}

#[test]
fn a_place_reorders_among_repeats_of_its_book_without_merging() {
    let (_directory, mut catalog) = open();
    let mut records = Records::default();
    for path in [r"D:\x.zip", r"D:\y.zip"] {
        records
            .locations
            .insert(key(path), located(path, Resolution::Unresolved));
    }
    records.bookmark_folders.insert(
        folder(&["Manga"]),
        BookmarkFolder {
            position: 0,
            color: None,
            entry_time: None,
        },
    );
    for (target, occurrence, position) in [
        (r"D:\x.zip", 0, 0),
        (r"D:\y.zip", 0, 1),
        (r"D:\x.zip", 1, 2),
    ] {
        records.bookmarks.insert(
            leaf(&["Manga"], target, occurrence),
            Bookmark {
                position,
                name: None,
                entry_time: None,
                unlinked: false,
            },
        );
    }
    catalog
        .import(&source("s1"), &records, Timestamp(1))
        .unwrap();
    let manga = catalog.bookmark_children(None).unwrap()[0].id;
    let ids = |catalog: &Catalog| {
        catalog
            .bookmark_children(Some(manga))
            .unwrap()
            .iter()
            .map(|node| node.id)
            .collect::<Vec<_>>()
    };
    let [first, middle, repeat] = ids(&catalog)[..] else {
        panic!("the source's three places");
    };

    catalog
        .write(|writer| writer.move_bookmark_node(repeat, Some(manga), 0))
        .unwrap();
    assert_eq!(ids(&catalog), [repeat, first, middle]);
    let x = catalog.find_neeview(r"D:\x.zip").unwrap().unwrap();
    assert_eq!(catalog.bookmark_places(x).unwrap().len(), 2);
}
