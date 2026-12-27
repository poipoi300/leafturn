//! The bookmark and quick-access trees, locations and folder configs of the
//! version 3 library.

use super::common;

use std::{collections::BTreeMap, path::Path};

use common::{absolute, spelled};
use lt_catalog::{
    library::{FolderState, LocatorKey, Timestamp},
    store::{
        BookId, BookmarkNode, BookmarkNodeKind, Catalog, LocationId, LocationState,
        QuickAccessNodeKind, ReadingMemory, StoreError,
    },
};
use lt_core::{
    book_setting::BookSetting,
    locator::{FileId, FileStamp},
};

fn catalog() -> (tempfile::TempDir, Catalog) {
    let directory = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    (directory, catalog)
}

fn names(nodes: &[BookmarkNode]) -> Vec<String> {
    nodes
        .iter()
        .map(|node| match &node.kind {
            BookmarkNodeKind::Folder { name, .. } => format!("[{name}]"),
            BookmarkNodeKind::Book { book, name, .. } => {
                format!("{}{}", book.get(), name.as_deref().unwrap_or_default())
            }
        })
        .collect()
}

fn positions(nodes: &[BookmarkNode]) -> Vec<usize> {
    nodes.iter().map(|node| node.position).collect()
}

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

/// IDs no row of a fresh catalog has: they come from a scratch catalog with
/// more rows.
fn foreign_ids() -> (BookId, LocationId) {
    let (_directory, mut scratch) = catalog();
    scratch
        .write(|writer| {
            let mut ids = None;
            for index in 0..5 {
                let book = writer.native_book(&absolute(&format!("/scratch/{index}")))?;
                let location = writer.native_location(&absolute(&format!("/scratch/{index}")))?;
                ids = Some((book, location));
            }
            Ok(ids.unwrap())
        })
        .unwrap()
}

fn stamp(file: u64) -> FileStamp {
    FileStamp {
        id: Some(FileId { volume: 3, file }),
        links: Some(1),
        size: 10,
        modified: None,
        changed: None,
    }
}

#[test]
fn a_book_has_places_in_several_folders_and_one_memory() {
    let (_directory, mut catalog) = catalog();
    let (manga, nested, book, other) = catalog
        .write(|writer| {
            let manga = writer.add_bookmark_folder(None, "Manga", None)?;
            let nested = writer.add_bookmark_folder(Some(manga), "Ongoing", None)?;
            let book = writer.native_book(&absolute("/books/a.cbz"))?;
            let other = writer.native_book(&absolute("/books/b.cbz"))?;
            writer.set_memory(book, &memory("004.png"), Some(Timestamp(5)))?;
            let first = writer.add_bookmark(Some(manga), book, Some("Mine"), Timestamp(10))?;
            assert_eq!(
                writer.add_bookmark(Some(manga), book, None, Timestamp(11))?,
                first,
                "a folder holds a book once"
            );
            writer.add_bookmark(Some(nested), book, None, Timestamp(12))?;
            writer.add_bookmark(None, other, None, Timestamp(13))?;
            Ok((manga, nested, book, other))
        })
        .unwrap();

    assert_eq!(
        names(&catalog.bookmark_children(None).unwrap()),
        ["[Manga]", &other.get().to_string()]
    );
    let in_manga = catalog.bookmark_children(Some(manga)).unwrap();
    assert_eq!(
        names(&in_manga),
        ["[Ongoing]", &format!("{}Mine", book.get())]
    );
    assert_eq!(positions(&in_manga), [0, 1]);
    assert!(matches!(
        in_manga[1].kind,
        BookmarkNodeKind::Book {
            entry_time: Some(Timestamp(10)),
            unlinked: false,
            ..
        }
    ));
    assert_eq!(catalog.bookmark_places(book).unwrap().len(), 2);
    assert_eq!(
        catalog
            .bookmarks()
            .unwrap()
            .iter()
            .find(|entry| entry.book == book)
            .unwrap()
            .created_at,
        Timestamp(10),
        "the membership dates from the first place"
    );
    assert_eq!(
        catalog.book(book).unwrap().unwrap().memory,
        Some(memory("004.png"))
    );
    let nested_children = catalog.bookmark_children(Some(nested)).unwrap();
    assert_eq!(nested_children[0].parent, Some(nested));
    assert!(matches!(
        catalog.bookmark_children(None).unwrap()[0].kind,
        BookmarkNodeKind::Folder { ref name, color: None, entry_time: None } if name == "Manga"
    ));
}

#[test]
fn the_last_place_ends_the_bookmark_and_keeps_memory_and_history() {
    let (_directory, mut catalog) = catalog();
    let (folder, book, places) = catalog
        .write(|writer| {
            let folder = writer.add_bookmark_folder(None, "Read later", None)?;
            let book = writer.native_book(&absolute("/books/a.cbz"))?;
            writer.set_memory(book, &memory("010.png"), Some(Timestamp(3)))?;
            writer.set_history(book, Some(Timestamp(3)))?;
            let root = writer.add_bookmark(None, book, None, Timestamp(4))?;
            let inside = writer.add_bookmark(Some(folder), book, None, Timestamp(5))?;
            Ok((folder, book, [root, inside]))
        })
        .unwrap();

    catalog
        .write(|writer| writer.remove_bookmark_node(places[0]))
        .unwrap();
    assert!(
        catalog.is_bookmarked(book).unwrap(),
        "another place remains"
    );
    catalog
        .write(|writer| writer.remove_bookmark_node(folder))
        .unwrap();
    assert!(!catalog.is_bookmarked(book).unwrap());
    assert!(catalog.bookmark_children(None).unwrap().is_empty());
    assert_eq!(catalog.history().unwrap().len(), 1);
    assert_eq!(
        catalog.book(book).unwrap().unwrap().memory,
        Some(memory("010.png"))
    );
}

#[test]
fn toggling_a_bookmark_off_removes_every_place_and_on_keeps_existing_ones() {
    let (_directory, mut catalog) = catalog();
    let (folder, book) = catalog
        .write(|writer| {
            let folder = writer.add_bookmark_folder(None, "Kept", None)?;
            let book = writer.native_book(&absolute("/books/a.cbz"))?;
            writer.add_bookmark(Some(folder), book, None, Timestamp(4))?;
            writer.set_bookmark(book, Some(Timestamp(9)))?;
            Ok((folder, book))
        })
        .unwrap();
    assert_eq!(
        catalog.bookmark_places(book).unwrap().len(),
        1,
        "a bookmarked book gains no second place"
    );
    assert_eq!(catalog.bookmarks().unwrap()[0].created_at, Timestamp(4));
    catalog
        .write(|writer| writer.set_bookmark(book, None))
        .unwrap();
    assert!(catalog.bookmark_places(book).unwrap().is_empty());
    assert!(catalog.bookmark_children(Some(folder)).unwrap().is_empty());
    assert!(!catalog.is_bookmarked(book).unwrap());
}

#[test]
fn toggling_a_bookmark_off_closes_the_gaps_its_places_leave() {
    let (_directory, mut catalog) = catalog();
    let (folder, books) = catalog
        .write(|writer| {
            let folder = writer.add_bookmark_folder(None, "Kept", None)?;
            let mut books = Vec::new();
            for name in ["a", "b", "c"] {
                let book = writer.native_book(&absolute(&format!("/books/{name}.cbz")))?;
                writer.add_bookmark(None, book, None, Timestamp(1))?;
                writer.add_bookmark(Some(folder), book, None, Timestamp(1))?;
                books.push(book);
            }
            Ok((folder, books))
        })
        .unwrap();
    catalog
        .write(|writer| writer.set_bookmark(books[1], None))
        .unwrap();

    let root = catalog.bookmark_children(None).unwrap();
    let kept = [books[0].get().to_string(), books[2].get().to_string()];
    assert_eq!(names(&root), ["[Kept]", &kept[0], &kept[1]]);
    assert_eq!(positions(&root), [0, 1, 2]);
    let inside = catalog.bookmark_children(Some(folder)).unwrap();
    assert_eq!(names(&inside), kept);
    assert_eq!(positions(&inside), [0, 1]);
}

#[test]
fn a_relink_that_merges_books_keeps_one_place_per_folder() {
    let (directory, mut catalog) = catalog();
    let path = directory.path().join("a.cbz");
    let (folder, other, survivor) = catalog
        .write(|writer| {
            let folder = writer.add_bookmark_folder(None, "Shared", None)?;
            let native = writer.native_book(&path)?;
            let imported = writer.neeview_book(r"D:\a.cbz", None)?;
            let other = writer.native_book(&absolute("/books/other.cbz"))?;
            writer.add_bookmark(Some(folder), imported, Some("old"), Timestamp(1))?;
            writer.add_bookmark(Some(folder), other, None, Timestamp(2))?;
            writer.add_bookmark(Some(folder), native, Some("new"), Timestamp(3))?;
            writer.add_bookmark(None, imported, None, Timestamp(4))?;
            Ok((folder, other, writer.relink(imported, &path)?))
        })
        .unwrap();

    let inside = catalog.bookmark_children(Some(folder)).unwrap();
    assert_eq!(
        names(&inside),
        [other.get().to_string(), format!("{}new", survivor.get())],
        "the surviving book's own place stays"
    );
    assert_eq!(positions(&inside), [0, 1]);
    let root = catalog.bookmark_children(None).unwrap();
    assert_eq!(
        names(&root),
        ["[Shared]".to_owned(), survivor.get().to_string()],
        "a place in a folder the survivor lacked carries over"
    );
    assert_eq!(catalog.bookmark_places(survivor).unwrap().len(), 2);
}

#[test]
fn moving_a_place_into_a_folder_that_holds_its_book_merges_it_away() {
    let (_directory, mut catalog) = catalog();
    let (folder, book, other, places) = catalog
        .write(|writer| {
            let folder = writer.add_bookmark_folder(None, "Shelf", None)?;
            let book = writer.native_book(&absolute("/books/a.cbz"))?;
            let other = writer.native_book(&absolute("/books/b.cbz"))?;
            let inside = writer.add_bookmark(Some(folder), book, None, Timestamp(1))?;
            writer.add_bookmark(Some(folder), other, None, Timestamp(2))?;
            let loose = writer.add_bookmark(None, book, None, Timestamp(3))?;
            writer.add_bookmark(None, other, None, Timestamp(4))?;
            Ok((folder, book, other, [inside, loose]))
        })
        .unwrap();
    let [inside, loose] = places;

    catalog
        .write(|writer| writer.move_bookmark_node(loose, Some(folder), 0))
        .unwrap();
    assert_eq!(catalog.bookmark_places(book).unwrap(), [inside]);
    let root = catalog.bookmark_children(None).unwrap();
    assert_eq!(
        names(&root),
        ["[Shelf]".to_owned(), other.get().to_string()]
    );
    assert_eq!(positions(&root), [0, 1]);

    catalog
        .write(|writer| writer.move_bookmark_node(inside, Some(folder), 1))
        .unwrap();
    let shelf = catalog.bookmark_children(Some(folder)).unwrap();
    assert_eq!(
        names(&shelf),
        [other.get().to_string(), book.get().to_string()],
        "a place reorders among its siblings without merging into itself"
    );
    assert_eq!(positions(&shelf), [0, 1]);
}

#[test]
fn nodes_move_reorder_and_rename_and_a_folder_never_moves_into_itself() {
    let (_directory, mut catalog) = catalog();
    let ids = catalog
        .write(|writer| {
            let a = writer.add_bookmark_folder(None, "A", None)?;
            let b = writer.add_bookmark_folder(None, "B", None)?;
            let c = writer.add_bookmark_folder(None, "C", Some(0))?;
            let inner = writer.add_bookmark_folder(Some(a), "Inner", None)?;
            let book = writer.native_book(&absolute("/books/a.cbz"))?;
            let place = writer.add_bookmark(Some(a), book, None, Timestamp(1))?;
            Ok((a, b, c, inner, place))
        })
        .unwrap();
    let (a, b, c, inner, place) = ids;
    assert_eq!(
        names(&catalog.bookmark_children(None).unwrap()),
        ["[C]", "[A]", "[B]"]
    );

    catalog
        .write(|writer| {
            writer.move_bookmark_node(b, None, 0)?;
            writer.move_bookmark_node(a, Some(c), 99)?;
            writer.rename_bookmark_node(c, Some("Comics"))?;
            writer.rename_bookmark_node(place, Some("Favourite"))?;
            writer.rename_bookmark_node(place, None)
        })
        .unwrap();
    let root = catalog.bookmark_children(None).unwrap();
    assert_eq!(names(&root), ["[B]", "[Comics]"]);
    assert_eq!(positions(&root), [0, 1]);
    assert_eq!(names(&catalog.bookmark_children(Some(c)).unwrap()), ["[A]"]);

    let refused = |result: Result<(), StoreError>| result.unwrap_err();
    assert!(matches!(
        refused(catalog.write(|writer| writer.move_bookmark_node(c, Some(inner), 0))),
        StoreError::Cycle(_)
    ));
    assert!(matches!(
        refused(catalog.write(|writer| writer.move_bookmark_node(c, Some(c), 0))),
        StoreError::Cycle(_)
    ));
    assert!(matches!(
        refused(catalog.write(|writer| writer.move_bookmark_node(b, Some(place), 0))),
        StoreError::NotAFolder(_)
    ));
    assert!(matches!(
        refused(catalog.write(|writer| writer.rename_bookmark_node(c, Some("  ")))),
        StoreError::BlankName
    ));
    assert!(matches!(
        refused(catalog.write(|writer| writer.rename_bookmark_node(c, None))),
        StoreError::BlankName
    ));
    assert!(matches!(
        refused(
            catalog.write(|writer| writer.add_bookmark_folder(Some(place), "x", None).map(drop))
        ),
        StoreError::NotAFolder(_)
    ));
    let (unknown_book, _) = foreign_ids();
    assert!(matches!(
        refused(catalog.write(|writer| {
            writer
                .add_bookmark(None, unknown_book, None, Timestamp(1))
                .map(drop)
        })),
        StoreError::UnknownBook(_)
    ));
    assert_eq!(
        names(&catalog.bookmark_children(Some(a)).unwrap()).len(),
        2,
        "refusals change nothing"
    );
    catalog
        .write(|writer| writer.remove_bookmark_node(place))
        .unwrap();
    for result in [
        catalog.write(|writer| writer.rename_bookmark_node(place, None)),
        catalog.write(|writer| writer.remove_bookmark_node(place)),
        catalog.write(|writer| writer.move_bookmark_node(place, None, 0)),
        catalog.write(|writer| writer.add_bookmark_folder(Some(place), "x", None).map(drop)),
    ] {
        assert!(
            matches!(result, Err(StoreError::UnknownNode(_))),
            "{result:?}"
        );
    }
}

#[test]
fn quick_access_holds_folders_and_entries_in_order() {
    let (_directory, mut catalog) = catalog();
    let (folder, entry, location) = catalog
        .write(|writer| {
            let location = writer.neeview_location(r"d:\Manga?search=vol", None)?;
            let shelf = writer.native_location(&absolute("/srv/books/."))?;
            let folder = writer.add_quick_access_folder(None, "Pinned", None)?;
            let entry = writer.add_quick_access(Some(folder), location, Some("Volumes"), None)?;
            writer.add_quick_access(None, shelf, None, Some(0))?;
            Ok((folder, entry, location))
        })
        .unwrap();
    let root = catalog.quick_access_children(None).unwrap();
    assert_eq!(root.len(), 2);
    assert!(matches!(
        root[0].kind,
        QuickAccessNodeKind::Entry { name: None, .. }
    ));
    assert!(matches!(&root[1].kind, QuickAccessNodeKind::Folder { name } if name == "Pinned"));
    let inside = catalog.quick_access_children(Some(folder)).unwrap();
    assert_eq!(inside.len(), 1);
    assert_eq!(inside[0].parent, Some(folder));
    assert!(matches!(
        &inside[0].kind,
        QuickAccessNodeKind::Entry { location: at, name: Some(name), search: None } if *at == location && name == "Volumes"
    ));

    catalog
        .write(|writer| {
            writer.move_quick_access_node(entry, None, 1)?;
            writer.rename_quick_access_node(folder, Some("Shelves"))?;
            writer.rename_quick_access_node(entry, None)
        })
        .unwrap();
    let root = catalog.quick_access_children(None).unwrap();
    assert_eq!(
        root.iter().map(|node| node.position).collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert!(matches!(
        root[1].kind,
        QuickAccessNodeKind::Entry { name: None, .. }
    ));
    assert!(matches!(&root[2].kind, QuickAccessNodeKind::Folder { name } if name == "Shelves"));
    assert!(matches!(
        catalog.write(|writer| writer.move_quick_access_node(folder, Some(entry), 0)),
        Err(StoreError::NotAFolder(_))
    ));
    assert!(matches!(
        catalog.write(|writer| writer.rename_quick_access_node(folder, Some(""))),
        Err(StoreError::BlankName)
    ));
    catalog
        .write(|writer| writer.remove_quick_access_node(folder))
        .unwrap();
    assert_eq!(catalog.quick_access_children(None).unwrap().len(), 2);
}

#[test]
fn locations_keep_their_first_spelling_and_move_from_guess_to_verified() {
    let (directory, mut catalog) = catalog();
    let verified_path = directory.path().join("Manga");
    let (location, place, virtual_place) = catalog
        .write(|writer| {
            let location = writer.neeview_location(r"d:/Manga//", None)?;
            assert_eq!(
                writer.neeview_location(r"D:\Manga", Some(&absolute("/mnt/d/Manga")))?,
                location
            );
            assert!(matches!(
                writer.neeview_location("bookmark:/Later", Some(&absolute("/x"))),
                Err(StoreError::VirtualPath)
            ));
            assert!(matches!(
                writer.neeview_location(r"D:\Manga", Some(Path::new("relative"))),
                Err(StoreError::RelativePath(_))
            ));
            let virtual_place = writer.neeview_location("bookmark:/Later", None)?;
            let place = writer.native_location(&absolute("/srv//books/./a.cbz"))?;
            assert_eq!(
                writer.native_location(&absolute("/srv/books/a.cbz"))?,
                place
            );
            Ok((location, place, virtual_place))
        })
        .unwrap();
    let hinted = catalog.location(location).unwrap().unwrap();
    assert_eq!(hinted.key, Some(LocatorKey(r"D:\Manga".into())));
    assert_eq!(hinted.spelling.as_deref(), Some(r"d:/Manga//"));
    assert_eq!(
        hinted.state,
        LocationState::MappedHint(absolute("/mnt/d/Manga"))
    );
    assert_eq!(hinted.text(), r"d:/Manga//");
    assert_eq!(
        hinted.native_path(),
        Some(absolute("/mnt/d/Manga").as_path())
    );
    assert_eq!(
        catalog.find_location(r"D:\MANGA").unwrap(),
        None,
        "case below the root is kept"
    );
    assert_eq!(catalog.find_location(r"d:\Manga\").unwrap(), Some(location));
    assert_eq!(
        catalog
            .find_native_location(&absolute("/srv/books/a.cbz"))
            .unwrap(),
        Some(place)
    );
    let native = catalog.location(place).unwrap().unwrap();
    assert_eq!(native.text(), spelled("/srv/books/a.cbz"));
    assert!(native.key.is_none());
    let virtual_row = catalog.location(virtual_place).unwrap().unwrap();
    assert_eq!(virtual_row.state, LocationState::Virtual);
    assert_eq!(virtual_row.native_path(), None);

    catalog
        .write(|writer| {
            writer.verify_location(location, &verified_path, &stamp(7), Timestamp(20))?;
            // A hint never replaces what a resolver confirmed.
            writer.neeview_location(r"D:\Manga", Some(&absolute("/elsewhere")))?;
            writer.verify_location(
                place,
                &absolute("/srv/books/a.cbz"),
                &stamp(8),
                Timestamp(21),
            )
        })
        .unwrap();
    assert_eq!(
        catalog.location(location).unwrap().unwrap().state,
        LocationState::Native {
            path: verified_path,
            evidence: Some(stamp(7)),
            verified_at: Some(Timestamp(20)),
        }
    );
    assert!(matches!(
        catalog.write(|writer| writer.verify_location(
            place,
            &absolute("/srv/other.cbz"),
            &stamp(9),
            Timestamp(22)
        )),
        Err(StoreError::PlaceMismatch(_))
    ));
    assert!(matches!(
        catalog.write(|writer| writer.verify_location(
            virtual_place,
            &absolute("/srv"),
            &stamp(9),
            Timestamp(22)
        )),
        Err(StoreError::VirtualPath)
    ));
    let (_, unknown_location) = foreign_ids();
    assert!(matches!(
        catalog.write(|writer| writer.verify_location(
            unknown_location,
            &absolute("/srv"),
            &stamp(9),
            Timestamp(22)
        )),
        Err(StoreError::UnknownLocation(_))
    ));
    assert!(matches!(
        catalog.write(|writer| writer
            .add_quick_access(None, unknown_location, None, None)
            .map(drop)),
        Err(StoreError::UnknownLocation(_))
    ));
    assert!(matches!(
        catalog.find_location(""),
        Err(StoreError::EmptyOrigin)
    ));
}

#[test]
fn folder_configs_are_remembered_per_location() {
    let (_directory, mut catalog) = catalog();
    let config = FolderState {
        order: Some("TimeStamp".into()),
        recursive: Some(true),
        seed: -4,
        thumbnails: BTreeMap::from([("a.zip".to_owned(), r"D:\a.zip\cover.jpg".to_owned())]),
    };
    let (first, second) = catalog
        .write(|writer| {
            let first = writer.neeview_location(r"D:\Manga", None)?;
            let second = writer.native_location(&absolute("/srv/books"))?;
            writer.set_folder_config(first, Some(&config))?;
            writer.set_folder_config(
                second,
                Some(&FolderState {
                    order: None,
                    recursive: None,
                    seed: 0,
                    thumbnails: BTreeMap::new(),
                }),
            )?;
            writer.set_folder_config(second, Some(&config))?;
            Ok((first, second))
        })
        .unwrap();
    assert_eq!(catalog.folder_config(first).unwrap(), Some(config.clone()));
    let all = catalog.folder_configs().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!((all[1].location, &all[1].config), (second, &config));

    catalog
        .write(|writer| writer.set_folder_config(first, None))
        .unwrap();
    assert_eq!(catalog.folder_config(first).unwrap(), None);
    let (_, unknown_location) = foreign_ids();
    assert!(matches!(
        catalog.write(|writer| writer.set_folder_config(unknown_location, Some(&config))),
        Err(StoreError::UnknownLocation(_))
    ));
}

#[test]
fn rows_that_break_the_schema_are_reported_as_corrupt_not_trusted() {
    let (directory, mut catalog) = catalog();
    let (folder, quick, location) = catalog
        .write(|writer| {
            let folder = writer.add_bookmark_folder(None, "A", None)?;
            let quick = writer.add_quick_access_folder(None, "Q", None)?;
            let location = writer.neeview_location(r"D:\x", None)?;
            Ok((folder, quick, location))
        })
        .unwrap();
    assert!(folder.get() > 0 && quick.get() > 0 && location.get() > 0);
    let raw = rusqlite::Connection::open(directory.path().join("library.sqlite")).unwrap();
    raw.execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    let corrupt = |sql: &str| raw.execute_batch(sql).unwrap();
    let table_of = |error: StoreError| match error {
        StoreError::Corrupt { table, .. } => table,
        other => panic!("{other}"),
    };

    corrupt(&format!(
        "UPDATE bookmark_node SET name = NULL WHERE id = {}",
        folder.get()
    ));
    assert_eq!(
        table_of(catalog.bookmark_children(None).unwrap_err()),
        "bookmark_node"
    );
    corrupt(&format!(
        "UPDATE bookmark_node SET name = 'A', position = -1 WHERE id = {}",
        folder.get()
    ));
    assert_eq!(
        table_of(catalog.bookmark_children(None).unwrap_err()),
        "bookmark_node"
    );

    corrupt(&format!(
        "UPDATE quick_access_node SET name = NULL WHERE id = {}",
        quick.get()
    ));
    assert_eq!(
        table_of(catalog.quick_access_children(None).unwrap_err()),
        "quick_access_node"
    );

    corrupt(&format!(
        "UPDATE location SET resolution = 'native' WHERE id = {}",
        location.get()
    ));
    assert_eq!(
        table_of(catalog.location(location).unwrap_err()),
        "location"
    );
    corrupt(&format!(
        "UPDATE location SET key = NULL, spelling = NULL, resolution = 'unresolved' WHERE id = {}",
        location.get()
    ));
    let keyless = catalog.location(location).unwrap().unwrap();
    assert_eq!(
        (keyless.text(), keyless.native_path()),
        (String::new(), None)
    );
}
