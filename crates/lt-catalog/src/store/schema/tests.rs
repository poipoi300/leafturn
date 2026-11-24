use std::fs;

use crate::store::Catalog;

use super::*;

fn version(connection: &Connection) -> i32 {
    connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn migration_versions_and_backup_remain_consistent_after_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let mut catalog = Catalog::open(&path).unwrap();
    let connection = &mut catalog.connection;
    assert_eq!(version(connection), 2);
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
         PRAGMA wal_autocheckpoint = 0;
         INSERT INTO book (resolution) VALUES ('unresolved');",
        )
        .unwrap();

    let migrations = [
        MIGRATIONS[0],
        MIGRATIONS[1],
        "CREATE TABLE new_data (id INTEGER);",
        "CREATE TABLE new_data (id TEXT);",
    ];
    assert!(migrate(&path, connection, &migrations).is_err());
    assert_eq!(version(connection), 2);
    assert!(connection.prepare("SELECT * FROM new_data").is_err());

    migrate(&path, connection, &migrations[..3]).unwrap();
    assert_eq!(version(connection), 3);
    assert!(connection.prepare("SELECT * FROM new_data").is_ok());
    let backup = Catalog::open(&directory.path().join("library.sqlite.v2.previous")).unwrap();
    assert_eq!(version(&backup.connection), 2);
    let resolution: String = backup
        .connection
        .query_row("SELECT resolution FROM book", [], |row| row.get(0))
        .unwrap();
    assert_eq!(resolution, "unresolved");
}

#[test]
fn a_version_one_library_gains_bookmarks_and_keeps_its_books() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    // What the first release wrote: a book in history and no bookmark table.
    let mut first = Catalog::open(&path).unwrap();
    first
        .write(|writer| {
            let id = writer.native_book(Path::new("/books/a"))?;
            writer.set_history(id, Some(crate::library::Timestamp(7)))
        })
        .unwrap();
    first
        .connection
        .execute_batch("DROP TABLE bookmark; PRAGMA user_version = 1;")
        .unwrap();
    drop(first);

    let mut catalog = Catalog::open(&path).unwrap();
    assert_eq!(version(&catalog.connection), 2);
    let id = catalog.find_native(Path::new("/books/a")).unwrap().unwrap();
    assert_eq!(catalog.history().unwrap().len(), 1);
    assert!(!catalog.is_bookmarked(id).unwrap());
    catalog
        .write(|writer| writer.set_bookmark(id, Some(crate::library::Timestamp(9))))
        .unwrap();
    assert!(catalog.is_bookmarked(id).unwrap());
    assert!(directory.path().join("library.sqlite.v1.previous").exists());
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
