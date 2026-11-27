//! Remembered bookshelf folder state (NeeView's `Foldres.json`), keyed by
//! location.

use std::collections::BTreeMap;

use rusqlite::{Connection, params};

use super::{Catalog, LocationId, StoreError, Writer};
use crate::library::FolderState;

/// One folder's remembered state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderConfigEntry {
    /// The folder.
    pub location: LocationId,
    /// Its state.
    pub config: FolderState,
}

impl Catalog {
    /// The remembered state of a folder.
    pub fn folder_config(&self, location: LocationId) -> Result<Option<FolderState>, StoreError> {
        read_folder_config(&self.connection, location)
    }

    /// Every remembered folder, in location ID order.
    pub fn folder_configs(&self) -> Result<Vec<FolderConfigEntry>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT location_id, folder_order, recursive, seed, thumbnails FROM folder_config
             ORDER BY location_id",
        )?;
        let mut rows = statement.query([])?;
        let mut configs = Vec::new();
        while let Some(row) = rows.next()? {
            configs.push(FolderConfigEntry {
                location: LocationId::new(row.get(0)?),
                config: config_from_row(row, 1)?,
            });
        }
        Ok(configs)
    }
}

impl Writer<'_> {
    /// Sets or forgets a folder's state. A later import compares with what
    /// it imported before, so editing here never turns into a conflict.
    pub fn set_folder_config(
        &mut self,
        location: LocationId,
        config: Option<&FolderState>,
    ) -> Result<(), StoreError> {
        let Some(config) = config else {
            self.transaction.execute(
                "DELETE FROM folder_config WHERE location_id = ?1",
                [location.get()],
            )?;
            return Ok(());
        };
        if self.location(location)?.is_none() {
            return Err(StoreError::UnknownLocation(location));
        }
        self.transaction.execute(
            "INSERT INTO folder_config (location_id, folder_order, recursive, seed, thumbnails)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (location_id) DO UPDATE SET folder_order = excluded.folder_order,
                 recursive = excluded.recursive, seed = excluded.seed,
                 thumbnails = excluded.thumbnails",
            params![
                location.get(),
                config.order,
                config.recursive,
                config.seed,
                serde_json::to_string(&config.thumbnails)?
            ],
        )?;
        Ok(())
    }
}

pub(super) fn read_folder_config(
    connection: &Connection,
    location: LocationId,
) -> Result<Option<FolderState>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT folder_order, recursive, seed, thumbnails FROM folder_config
         WHERE location_id = ?1",
    )?;
    let mut rows = statement.query([location.get()])?;
    rows.next()?.map(|row| config_from_row(row, 0)).transpose()
}

/// A location's folder config with the value its import source gave it,
/// if it was imported.
pub(super) fn read_imported_folder_config(
    connection: &Connection,
    location: LocationId,
) -> Result<Option<(FolderState, Option<String>)>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT folder_order, recursive, seed, thumbnails, import_value FROM folder_config
         WHERE location_id = ?1",
    )?;
    let mut rows = statement.query([location.get()])?;
    rows.next()?
        .map(|row| Ok((config_from_row(row, 0)?, row.get(4)?)))
        .transpose()
}

fn config_from_row(row: &rusqlite::Row<'_>, first: usize) -> Result<FolderState, StoreError> {
    let thumbnails: String = row.get(first + 3)?;
    Ok(FolderState {
        order: row.get(first)?,
        recursive: row.get(first + 1)?,
        seed: row.get(first + 2)?,
        thumbnails: serde_json::from_str::<BTreeMap<String, String>>(&thumbnails)?,
    })
}
