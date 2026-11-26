//! Where records point: imported NeeView keys and native places, with how
//! far each is resolved on this machine and the evidence a resolver saw.

use std::path::{Path, PathBuf};

use lt_core::locator::FileStamp;
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    Catalog, StoreError, Writer, absolute, codec::StoredStamp, decode_path, encode_path, normalize,
    parse_origin,
};
use crate::{
    library::{LocatorKey, Timestamp},
    neeview_location::Scheme,
};

/// What a mapping hint does to a hint its location has already.
#[derive(Clone, Copy, Debug)]
pub(super) enum Hint {
    /// It replaces the earlier hint, as a newer import's mapping does.
    Replaces,
    /// It leaves the earlier hint and only gives a location without one a
    /// hint.
    Fills,
}

/// A location's catalog identity. IDs are allocated once and never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocationId(i64);

impl LocationId {
    /// The allocated row ID, for keying views.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    pub(crate) const fn new(id: i64) -> Self {
        Self(id)
    }
}

/// How far a location is resolved on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocationState {
    /// An imported key that no mapping rule covers yet.
    Unresolved,
    /// An imported key that a mapping rule turned into this native path.
    /// Nothing has checked it and it may continue into an archive, so it is
    /// a guess and never the target of a file operation.
    MappedHint(PathBuf),
    /// An exact native path: one Leafturn named itself, or an imported key
    /// that a resolver confirmed. A confirmed key always carries the evidence
    /// the resolver observed.
    Native {
        /// Absolute, normalized native path.
        path: PathBuf,
        /// The filesystem object observed at `path` when it was verified.
        evidence: Option<FileStamp>,
        /// When it was verified.
        verified_at: Option<Timestamp>,
    },
    /// A NeeView virtual place, such as a bookmark folder query.
    Virtual,
}

/// One location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Catalog identity.
    pub id: LocationId,
    /// Normalized NeeView key; absent for a place Leafturn named natively.
    pub key: Option<LocatorKey>,
    /// The first spelling of `key`, kept for relinking and export.
    pub spelling: Option<String>,
    /// How far it is resolved.
    pub state: LocationState,
}

impl Place {
    /// The text a playlist file or a search shows for this place: the
    /// spelling of an imported key, or the native path.
    #[must_use]
    pub fn text(&self) -> String {
        self.spelling.clone().unwrap_or_else(|| {
            self.native_path()
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned())
        })
    }

    /// The native path, exact or guessed, if the place has one.
    #[must_use]
    pub fn native_path(&self) -> Option<&Path> {
        match &self.state {
            LocationState::MappedHint(path) | LocationState::Native { path, .. } => Some(path),
            LocationState::Unresolved | LocationState::Virtual => None,
        }
    }
}

impl Catalog {
    /// Loads a location.
    pub fn location(&self, id: LocationId) -> Result<Option<Place>, StoreError> {
        read_place(&self.connection, id)
    }

    /// Looks up an imported location by the NeeView normalization.
    pub fn find_location(&self, spelling: &str) -> Result<Option<LocationId>, StoreError> {
        find_key(&self.connection, &parse_origin(spelling)?.key)
    }

    /// Looks up a place Leafturn named by its native path.
    pub fn find_native_location(&self, path: &Path) -> Result<Option<LocationId>, StoreError> {
        find_native(&self.connection, &encode_path(&normalize(absolute(path)?))?)
    }
}

impl Writer<'_> {
    /// Loads a location within the write transaction.
    pub fn location(&self, id: LocationId) -> Result<Option<Place>, StoreError> {
        read_place(&self.transaction, id)
    }

    /// Finds an imported location or registers it with an optional mapping
    /// hint. The first spelling of a key survives. A later hint replaces an
    /// earlier one, and never a location a resolver confirmed.
    pub fn neeview_location(
        &mut self,
        spelling: &str,
        mapped: Option<&Path>,
    ) -> Result<LocationId, StoreError> {
        self.hinted_location(spelling, mapped, Hint::Replaces)
    }

    /// Finds or registers an imported location as
    /// [`Writer::neeview_location`] does, with `rule` saying what `mapped`
    /// does to a hint the location has already.
    pub(super) fn hinted_location(
        &mut self,
        spelling: &str,
        mapped: Option<&Path>,
        rule: Hint,
    ) -> Result<LocationId, StoreError> {
        let place = parse_origin(spelling)?;
        if place.scheme != Scheme::File && mapped.is_some() {
            return Err(StoreError::VirtualPath);
        }
        let hint = mapped
            .map(|path| encode_path(absolute(path)?))
            .transpose()?;
        if let Some(id) = find_key(&self.transaction, &place.key)? {
            if let Some(hint) = hint {
                self.transaction.execute(
                    "UPDATE location SET resolution = 'mapped_hint', native_path = ?2
                     WHERE id = ?1
                       AND (resolution = 'unresolved' OR (resolution = 'mapped_hint' AND ?3))",
                    params![id.0, hint, matches!(rule, Hint::Replaces)],
                )?;
            }
            return Ok(id);
        }
        let resolution = match (place.scheme, &hint) {
            (Scheme::File, Some(_)) => "mapped_hint",
            (Scheme::File, None) => "unresolved",
            _ => "virtual",
        };
        self.transaction.execute(
            "INSERT INTO location (key, spelling, resolution, native_path) VALUES (?1, ?2, ?3, ?4)",
            params![place.key.0, spelling, resolution, hint],
        )?;
        Ok(LocationId(self.transaction.last_insert_rowid()))
    }

    /// Finds or creates the place Leafturn names by an absolute native path.
    pub fn native_location(&mut self, path: &Path) -> Result<LocationId, StoreError> {
        let path = encode_path(&normalize(absolute(path)?))?;
        if let Some(id) = find_native(&self.transaction, &path)? {
            return Ok(id);
        }
        self.transaction.execute(
            "INSERT INTO location (resolution, native_path) VALUES ('native', ?1)",
            [&path],
        )?;
        Ok(LocationId(self.transaction.last_insert_rowid()))
    }

    /// Records that a resolver found the filesystem object `evidence`
    /// describes at `path`. An imported key moves to that path; a native
    /// place keeps its own path, which `path` must name.
    pub fn verify_location(
        &mut self,
        id: LocationId,
        path: &Path,
        evidence: &FileStamp,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let place = self.location(id)?.ok_or(StoreError::UnknownLocation(id))?;
        let path = normalize(absolute(path)?);
        match (&place.key, &place.state) {
            (_, LocationState::Virtual) => return Err(StoreError::VirtualPath),
            (None, LocationState::Native { path: own, .. }) if *own != path => {
                return Err(StoreError::PlaceMismatch(path));
            }
            _ => {}
        }
        self.transaction.execute(
            "UPDATE location SET resolution = 'native', native_path = ?2, evidence = ?3,
                 verified_at = ?4
             WHERE id = ?1",
            params![
                id.0,
                encode_path(&path)?,
                serde_json::to_string(&StoredStamp(*evidence))?,
                at.0
            ],
        )?;
        Ok(())
    }

    /// Moves the native places at `from` or below it to the same places
    /// under `to`, once the files there have moved. A place Leafturn named
    /// itself for a path under `to` already, where nothing was, merges into
    /// a moved place Leafturn named itself: its quick-access entries and
    /// playlist entries follow, and its folder settings do too unless the
    /// moved place has its own. An imported place keeps its own row.
    pub(crate) fn move_places(&mut self, from: &Path, to: &Path) -> Result<(), StoreError> {
        let moved: Vec<(i64, bool, PathBuf)> = {
            let mut statement = self.transaction.prepare(
                "SELECT id, key IS NULL, native_path FROM location WHERE resolution = 'native'",
            )?;
            let mut rows = statement.query([])?;
            let mut moved = Vec::new();
            while let Some(row) = rows.next()? {
                let path = decode_path(&row.get::<_, String>(2)?)?;
                if path.starts_with(from) {
                    moved.push((row.get(0)?, row.get(1)?, path));
                }
            }
            moved
        };
        for (id, kept, path) in moved {
            let below = path.strip_prefix(from).expect("selected below `from`");
            // Joining nothing would add a separator.
            let path = encode_path(&normalize(&to.join(below)))?;
            let earlier = if kept {
                find_native(&self.transaction, &path)?
            } else {
                None
            };
            if let Some(LocationId(earlier)) = earlier {
                self.transaction.execute_batch(&format!(
                    "UPDATE quick_access_node SET location_id = {id} WHERE location_id = {earlier};
                     UPDATE playlist_entry SET location_id = {id} WHERE location_id = {earlier};
                     UPDATE OR IGNORE folder_config SET location_id = {id}
                         WHERE location_id = {earlier};
                     DELETE FROM folder_config WHERE location_id = {earlier};
                     DELETE FROM location WHERE id = {earlier};"
                ))?;
            }
            self.transaction.execute(
                "UPDATE location SET native_path = ?2 WHERE id = ?1",
                params![id, path],
            )?;
        }
        Ok(())
    }
}

pub(super) fn find_key(
    connection: &Connection,
    key: &LocatorKey,
) -> Result<Option<LocationId>, StoreError> {
    Ok(connection
        .query_row("SELECT id FROM location WHERE key = ?1", [&key.0], |row| {
            row.get(0).map(LocationId)
        })
        .optional()?)
}

fn find_native(connection: &Connection, path: &str) -> Result<Option<LocationId>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT id FROM location WHERE key IS NULL AND native_path = ?1",
            [path],
            |row| row.get(0).map(LocationId),
        )
        .optional()?)
}

/// The columns of one `location` row, before decoding.
pub(crate) struct PlaceFields {
    pub(crate) id: i64,
    pub(crate) key: Option<String>,
    pub(crate) spelling: Option<String>,
    pub(crate) resolution: String,
    pub(crate) native_path: Option<String>,
    pub(crate) evidence: Option<String>,
    pub(crate) verified_at: Option<i64>,
}

/// The columns [`PlaceFields::read`] expects, in order, for a `location`
/// table aliased as `alias`.
pub(crate) fn place_columns(alias: &str) -> String {
    [
        "id",
        "key",
        "spelling",
        "resolution",
        "native_path",
        "evidence",
        "verified_at",
    ]
    .map(|column| format!("{alias}.{column}"))
    .join(", ")
}

impl PlaceFields {
    /// Reads the columns of [`place_columns`] starting at `first`.
    pub(crate) fn read(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(first)?,
            key: row.get(first + 1)?,
            spelling: row.get(first + 2)?,
            resolution: row.get(first + 3)?,
            native_path: row.get(first + 4)?,
            evidence: row.get(first + 5)?,
            verified_at: row.get(first + 6)?,
        })
    }

    pub(crate) fn decode(self) -> Result<Place, StoreError> {
        let state = match (self.resolution.as_str(), self.native_path) {
            ("unresolved", None) => LocationState::Unresolved,
            ("virtual", None) => LocationState::Virtual,
            ("mapped_hint", Some(path)) => LocationState::MappedHint(decode_path(&path)?),
            ("native", Some(path)) => LocationState::Native {
                path: decode_path(&path)?,
                evidence: self
                    .evidence
                    .as_deref()
                    .map(serde_json::from_str::<StoredStamp>)
                    .transpose()?
                    .map(|StoredStamp(stamp)| stamp),
                verified_at: self.verified_at.map(Timestamp),
            },
            (other, _) => {
                return Err(StoreError::Corrupt {
                    table: "location",
                    detail: format!("resolution {other:?} with an inconsistent path"),
                });
            }
        };
        Ok(Place {
            id: LocationId(self.id),
            key: self.key.map(LocatorKey),
            spelling: self.spelling,
            state,
        })
    }
}

pub(crate) fn read_place(
    connection: &Connection,
    id: LocationId,
) -> Result<Option<Place>, StoreError> {
    connection
        .query_row(
            &format!(
                "SELECT {} FROM location l WHERE l.id = ?1",
                place_columns("l")
            ),
            [id.0],
            |row| PlaceFields::read(row, 0),
        )
        .optional()?
        .map(PlaceFields::decode)
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filling_hint_reaches_only_a_location_without_one() {
        let directory = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
        let mapped = directory.path().join("mapped");
        let given = directory.path().join("given");
        let (hinted, bare) = catalog
            .write(|writer| {
                let hinted = writer.neeview_location(r"D:\a.zip", Some(&mapped))?;
                let bare = writer.neeview_location(r"D:\b.zip", None)?;
                for spelling in [r"D:\a.zip", r"D:\b.zip"] {
                    writer.hinted_location(spelling, Some(&given), Hint::Fills)?;
                }
                Ok((hinted, bare))
            })
            .unwrap();
        let state = |id| catalog.location(id).unwrap().unwrap().state;
        assert_eq!(state(hinted), LocationState::MappedHint(mapped));
        assert_eq!(state(bare), LocationState::MappedHint(given));
    }
}
