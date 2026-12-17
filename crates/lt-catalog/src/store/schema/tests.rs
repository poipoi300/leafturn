use std::fs;

use crate::{
    library::Timestamp,
    store::{BookmarkEntry, BookmarkNodeKind, Catalog},
};

use super::*;

fn version(connection: &Connection) -> i32 {
    connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

/// A library exactly as a build that knew only the first `steps` migrations
/// left it.
fn library_at(path: &Path, steps: usize) -> Connection {
    let mut connection = Connection::open(path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();
    migrate(path, &mut connection, &MIGRATIONS[..steps]).unwrap();
    assert_eq!(version(&connection), i32::try_from(steps).unwrap());
    connection
}

#[test]
fn the_schema_version_counts_the_migrations() {
    assert_eq!(MIGRATIONS.len(), usize::try_from(SCHEMA_VERSION).unwrap());
}

#[test]
fn read_only_requires_an_existing_current_leafturn_database() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    assert!(Catalog::open_read_only(&path).is_err());
    assert!(!path.exists());

    drop(library_at(&path, 1));
    assert!(matches!(
        Catalog::open_read_only(&path),
        Err(StoreError::SchemaVersion(1))
    ));
    assert_eq!(version(&Connection::open(&path).unwrap()), 1);
    assert!(!directory.path().join("library.sqlite.v1.previous").exists());

    drop(Catalog::open(&path).unwrap());
    let mut readonly = Catalog::open_read_only(&path).unwrap();
    assert!(readonly.bookmarks().unwrap().is_empty());
    assert!(
        readonly
            .write(|writer| writer.add_bookmark_folder(None, "No", None))
            .is_err()
    );

    let foreign = directory.path().join("foreign.sqlite");
    Connection::open(&foreign)
        .unwrap()
        .execute("CREATE TABLE other (id INTEGER)", [])
        .unwrap();
    assert!(matches!(
        Catalog::open_read_only(&foreign),
        Err(StoreError::ForeignDatabase)
    ));
}

#[test]
fn migration_versions_and_backup_remain_consistent_after_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&path).unwrap();
    let connection = &mut catalog.connection;
    assert_eq!(version(connection), SCHEMA_VERSION);
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
         PRAGMA wal_autocheckpoint = 0;
         INSERT INTO book (resolution) VALUES ('unresolved');",
        )
        .unwrap();

    let mut migrations = MIGRATIONS.to_vec();
    migrations.extend([
        "CREATE TABLE new_data (id INTEGER);",
        "CREATE TABLE new_data (id TEXT);",
    ]);
    assert!(migrate(&path, connection, &migrations).is_err());
    assert_eq!(version(connection), SCHEMA_VERSION);
    assert!(connection.prepare("SELECT * FROM new_data").is_err());

    migrate(&path, connection, &migrations[..=MIGRATIONS.len()]).unwrap();
    assert_eq!(version(connection), SCHEMA_VERSION + 1);
    assert!(connection.prepare("SELECT * FROM new_data").is_ok());
    let backup = Catalog::open(
        &directory
            .path()
            .join(format!("library.sqlite.v{SCHEMA_VERSION}.previous")),
    )
    .unwrap();
    assert_eq!(version(&backup.connection), SCHEMA_VERSION);
    let resolution: String = backup
        .connection
        .query_row("SELECT resolution FROM book", [], |row| row.get(0))
        .unwrap();
    assert_eq!(resolution, "unresolved");
}

#[test]
fn a_version_one_library_gains_the_library_tables_and_keeps_its_books() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let first = library_at(&path, 1);
    first
        .execute_batch(
            "INSERT INTO book (id, resolution) VALUES (1, 'unresolved');
             INSERT INTO history (book_id, last_access) VALUES (1, 7);",
        )
        .unwrap();
    drop(first);

    let mut catalog = Catalog::open(&path).unwrap();
    assert_eq!(version(&catalog.connection), SCHEMA_VERSION);
    let previous = Connection::open(directory.path().join("library.sqlite.v1.previous")).unwrap();
    assert_eq!(version(&previous), 1);
    assert_eq!(catalog.history().unwrap().len(), 1);
    let id = catalog.history().unwrap()[0].book;
    assert!(!catalog.is_bookmarked(id).unwrap());
    assert_eq!(catalog.spread_shift(id).unwrap(), None);
    catalog
        .write(|writer| writer.set_bookmark(id, Some(Timestamp(9))))
        .unwrap();
    assert!(catalog.is_bookmarked(id).unwrap());
    assert_eq!(catalog.bookmark_places(id).unwrap().len(), 1);
}

#[test]
fn version_two_bookmarks_become_root_places_in_the_order_they_were_made() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let second = library_at(&path, 2);
    second
        .execute_batch(
            "INSERT INTO book (id, resolution) VALUES (1, 'unresolved'), (2, 'unresolved'),
                 (3, 'unresolved');
             INSERT INTO bookmark (book_id, created_at) VALUES (1, 30), (2, 10), (3, 10);",
        )
        .unwrap();
    drop(second);

    let catalog = Catalog::open(&path).unwrap();
    let places: Vec<_> = catalog
        .bookmark_children(None)
        .unwrap()
        .into_iter()
        .map(|node| match node.kind {
            BookmarkNodeKind::Book {
                book, entry_time, ..
            } => (node.position, book.get(), entry_time),
            BookmarkNodeKind::Folder { .. } => panic!("no folders before version 3"),
        })
        .collect();
    assert_eq!(
        places,
        [
            (0, 2, Some(Timestamp(10))),
            (1, 3, Some(Timestamp(10))),
            (2, 1, Some(Timestamp(30)))
        ]
    );
    let bookmarks: Vec<_> = catalog
        .bookmarks()
        .unwrap()
        .into_iter()
        .map(|BookmarkEntry { book, created_at }| (book.get(), created_at))
        .collect();
    assert_eq!(
        bookmarks,
        [(1, Timestamp(30)), (2, Timestamp(10)), (3, Timestamp(10))],
        "the membership list keeps its version 2 order"
    );
    let previous = Connection::open(directory.path().join("library.sqlite.v2.previous")).unwrap();
    assert_eq!(version(&previous), 2);
    let mut catalog = catalog;
    let id = catalog.bookmarks().unwrap()[0].book;
    assert_eq!(catalog.spread_shift(id).unwrap(), None);
    catalog
        .write(|writer| writer.set_spread_shift(id, Some(true)))
        .unwrap();
    assert_eq!(catalog.spread_shift(id).unwrap(), Some(true));
}

#[test]
fn a_version_three_library_gains_spread_shift_and_keeps_its_library_tree() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let third = library_at(&path, 3);
    third
        .execute_batch(
            "INSERT INTO book (id, resolution) VALUES (1, 'unresolved');
             INSERT INTO history (book_id, last_access) VALUES (1, 7);
             INSERT INTO bookmark (book_id, created_at) VALUES (1, 8);
             INSERT INTO bookmark_node (id, position, name) VALUES (1, 0, 'Comics');
             INSERT INTO bookmark_node (parent_id, position, book_id) VALUES (1, 0, 1);",
        )
        .unwrap();
    drop(third);

    let mut catalog = Catalog::open(&path).unwrap();
    assert_eq!(version(&catalog.connection), SCHEMA_VERSION);
    let previous = Connection::open(directory.path().join("library.sqlite.v3.previous")).unwrap();
    assert_eq!(version(&previous), 3);
    assert!(has_schema(&previous, 3).unwrap());
    assert!(previous.prepare("SELECT spread_shift FROM book").is_err());
    let book = catalog.history().unwrap()[0].book;
    let places = catalog.bookmark_places(book).unwrap();
    let root = catalog.bookmark_children(None).unwrap();
    assert_eq!(root.len(), 1);
    assert_eq!(places.len(), 1);
    let children = catalog.bookmark_children(Some(root[0].id)).unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, places[0]);
    assert_eq!(catalog.spread_shift(book).unwrap(), None);
    catalog
        .write(|writer| writer.set_spread_shift(book, Some(false)))
        .unwrap();
    assert_eq!(catalog.spread_shift(book).unwrap(), Some(false));
}

#[test]
fn reopening_a_current_library_migrates_nothing_and_writes_no_backup() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    drop(Catalog::open(&path).unwrap());
    let created = fs::read(&path).unwrap();
    drop(Catalog::open(&path).unwrap());
    assert_eq!(fs::read(&path).unwrap(), created);
    let names: Vec<_> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["library.sqlite"]);
}

#[test]
fn unreadable_foreign_and_future_databases_are_left_in_place() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let unreadable = b"this is not sqlite";
    fs::write(&path, unreadable).unwrap();
    assert!(Catalog::open(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), unreadable);

    fs::remove_file(&path).unwrap();
    let foreign = Connection::open(&path).unwrap();
    foreign
        .execute_batch("CREATE TABLE another_app (precious TEXT)")
        .unwrap();
    drop(foreign);
    let foreign_bytes = fs::read(&path).unwrap();
    assert!(matches!(
        Catalog::open(&path),
        Err(StoreError::ForeignDatabase)
    ));
    assert_eq!(fs::read(&path).unwrap(), foreign_bytes);

    fs::remove_file(&path).unwrap();
    let future = Catalog::open(&path).unwrap();
    future
        .connection
        .pragma_update(None, "user_version", 99)
        .unwrap();
    drop(future);
    let future_bytes = fs::read(&path).unwrap();
    assert!(matches!(
        Catalog::open(&path),
        Err(StoreError::SchemaVersion(99))
    ));
    assert_eq!(fs::read(&path).unwrap(), future_bytes);
}
