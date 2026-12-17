use std::{fs::File, path::Path};

use rusqlite::{Connection, OpenFlags, TransactionBehavior, backup::NO_PROGRESS};

use super::StoreError;

// "LTLB", in SQLite's big-endian application ID field.
pub(crate) const APPLICATION_ID: u32 = 0x4c54_4c42;
const MIGRATIONS: &[&str] = &[
    include_str!("v1.sql"),
    include_str!("v2.sql"),
    include_str!("v3.sql"),
    include_str!("v4.sql"),
];
/// The `user_version` of a library this build has migrated: one step per
/// migration, applied in order.
pub const SCHEMA_VERSION: i32 = 4;

pub(super) fn open(path: &Path) -> Result<Connection, StoreError> {
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    connection.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA trusted_schema = OFF;
         PRAGMA synchronous = FULL;",
    )?;
    migrate(path, &mut connection, MIGRATIONS)?;
    Ok(connection)
}

pub(super) fn open_read_only(path: &Path) -> Result<Connection, StoreError> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.pragma_update(None, "trusted_schema", false)?;
    let application_id: u32 =
        connection.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        return Err(StoreError::ForeignDatabase);
    }
    let version: i32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        return Err(StoreError::SchemaVersion(version));
    }
    Ok(connection)
}

fn migrate(
    path: &Path,
    connection: &mut Connection,
    migrations: &[&str],
) -> Result<(), StoreError> {
    // Lock out other writers before reading the version or taking a backup.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let application_id: u32 =
        transaction.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    let version: i32 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    if application_id == 0 && version == 0 {
        let has_schema: bool =
            transaction.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
                row.get(0)
            })?;
        if has_schema {
            return Err(StoreError::ForeignDatabase);
        }
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    } else if application_id != APPLICATION_ID {
        return Err(StoreError::ForeignDatabase);
    }

    let applied = usize::try_from(version).map_err(|_| StoreError::SchemaVersion(version))?;
    let pending = migrations
        .get(applied..)
        .ok_or(StoreError::SchemaVersion(version))?;
    if application_id == APPLICATION_ID && applied == 0 {
        return Err(StoreError::SchemaVersion(version));
    }
    if applied != 0 && !pending.is_empty() {
        backup(path, version)?;
    }
    for (index, sql) in pending.iter().enumerate() {
        transaction.execute_batch(sql)?;
        let next_version =
            i32::try_from(applied + index + 1).expect("migration count fits user_version");
        transaction.pragma_update(None, "user_version", next_version)?;
    }
    transaction.commit()?;
    Ok(())
}

/// Whether the tables, indexes, views and triggers of `connection` are
/// exactly those the migrations up to `version` make, leaving out SQLite's
/// own. `version` is one from 1 to [`SCHEMA_VERSION`].
pub(crate) fn has_schema(connection: &Connection, version: i32) -> rusqlite::Result<bool> {
    let applied = usize::try_from(version).expect("a schema version from 1 up");
    let expected = Connection::open_in_memory()?;
    for sql in &MIGRATIONS[..applied] {
        expected.execute_batch(sql)?;
    }
    Ok(schema_of(&expected)? == schema_of(connection)?)
}

/// One object a database defines: its type, name, table and SQL.
type SchemaObject = (String, String, String, Option<String>);

fn schema_of(connection: &Connection) -> rusqlite::Result<Vec<SchemaObject>> {
    let mut statement = connection.prepare(
        "SELECT type, name, tbl_name, sql FROM sqlite_schema
         WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY type, name",
    )?;
    statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect()
}

fn backup(path: &Path, version: i32) -> Result<(), StoreError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut destination = path.as_os_str().to_owned();
    destination.push(format!(".v{version}.previous"));

    // Read the committed database on a second connection while the migration
    // transaction keeps other writers out. The backup API includes committed WAL pages.
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let staged = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
    source.backup("main", &staged, NO_PROGRESS)?;
    File::options().write(true).open(&staged)?.sync_all()?;
    staged.persist(&destination).map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
