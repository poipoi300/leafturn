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
    assert_eq!(version(connection), 3);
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
        MIGRATIONS[2],
        "CREATE TABLE new_data (id INTEGER);",
        "CREATE TABLE new_data (id TEXT);",
    ];
    assert!(migrate(&path, connection, &migrations).is_err());
    assert_eq!(version(connection), 3);
    assert!(connection.prepare("SELECT * FROM new_data").is_err());

    migrate(&path, connection, &migrations[..4]).unwrap();
    assert_eq!(version(connection), 4);
    assert!(connection.prepare("SELECT * FROM new_data").is_ok());
    let backup = Catalog::open(&directory.path().join("library.sqlite.v3.previous")).unwrap();
    assert_eq!(version(&backup.connection), 3);
    let resolution: String = backup
        .connection
        .query_row("SELECT resolution FROM book", [], |row| row.get(0))
        .unwrap();
    assert_eq!(resolution, "unresolved");
}

#[test]
fn a_version_one_library_gains_bookmarks_and_spread_shift_and_keeps_its_books() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    // Build a genuine v1 database using only v1.sql.
    let first = Connection::open(&path).unwrap();
    first
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA application_id = 0x4c544c42;",
        )
        .unwrap();
    first.execute_batch(MIGRATIONS[0]).unwrap();
    first.pragma_update(None, "user_version", 1).unwrap();
    first
        .execute(
            "INSERT INTO book (resolution, mapped_path) VALUES ('native', ?1)",
            [serde_json::to_string(Path::new("/books/a").as_os_str()).unwrap()],
        )
        .unwrap();
    let id = first.last_insert_rowid();
    first
        .execute(
            "INSERT INTO history (book_id, last_access) VALUES (?1, 7)",
            [id],
        )
        .unwrap();
    drop(first);

    let mut catalog = Catalog::open(&path).unwrap();
    assert_eq!(version(&catalog.connection), 3);
    let id = catalog.find_native(Path::new("/books/a")).unwrap().unwrap();
    assert_eq!(catalog.history().unwrap().len(), 1);
    assert!(!catalog.is_bookmarked(id).unwrap());
    assert_eq!(catalog.spread_shift(id).unwrap(), None);
    catalog
        .write(|writer| {
            writer.set_bookmark(id, Some(crate::library::Timestamp(9)))?;
            writer.set_spread_shift(id, Some(true))
        })
        .unwrap();
    assert!(catalog.is_bookmarked(id).unwrap());
    assert_eq!(catalog.spread_shift(id).unwrap(), Some(true));
    assert!(directory.path().join("library.sqlite.v1.previous").exists());
}

#[test]
fn a_version_two_library_gains_spread_shift_and_preserves_books_history_and_bookmarks() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let second = Connection::open(&path).unwrap();
    second
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA application_id = 0x4c544c42;",
        )
        .unwrap();
    second.execute_batch(MIGRATIONS[0]).unwrap();
    second.execute_batch(MIGRATIONS[1]).unwrap();
    second.pragma_update(None, "user_version", 2).unwrap();
    second
        .execute(
            "INSERT INTO book (resolution, mapped_path) VALUES ('native', ?1)",
            [serde_json::to_string(Path::new("/books/v2").as_os_str()).unwrap()],
        )
        .unwrap();
    let id = second.last_insert_rowid();
    second
        .execute(
            "INSERT INTO history (book_id, last_access) VALUES (?1, 11)",
            [id],
        )
        .unwrap();
    second
        .execute(
            "INSERT INTO bookmark (book_id, created_at) VALUES (?1, 12)",
            [id],
        )
        .unwrap();
    drop(second);

    let mut catalog = Catalog::open(&path).unwrap();
    assert_eq!(version(&catalog.connection), 3);
    assert!(directory.path().join("library.sqlite.v2.previous").exists());
    let id = catalog
        .find_native(Path::new("/books/v2"))
        .unwrap()
        .unwrap();
    assert_eq!(catalog.history().unwrap().len(), 1);
    assert!(catalog.is_bookmarked(id).unwrap());
    assert_eq!(catalog.spread_shift(id).unwrap(), None);
    catalog
        .write(|writer| writer.set_spread_shift(id, Some(true)))
        .unwrap();
    assert_eq!(catalog.spread_shift(id).unwrap(), Some(true));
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
