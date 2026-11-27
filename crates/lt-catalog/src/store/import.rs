//! Merging a staged NeeView import into the library, and rolling it back.
//!
//! The merge applies the rules of [`Library::merge`], the in-memory model
//! Spike F settled them on, to the database in one transaction, and reports
//! the same tallies and conflicts. Tree nodes, folder configs and playlist
//! entries compare with the value the source gave them last time rather than
//! with the row as edited since, so editing in Leafturn never turns a
//! re-import into conflicts. New nodes and entries go last among their
//! siblings, in the source's order.
//!
//! Every row an import inserts or updates is recorded with its value before
//! and after. A rollback restores exactly those rows and refuses, changing
//! nothing, when anything has changed one of them since.
//!
//! [`Library::merge`]: crate::library::Library::merge

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use rusqlite::{Connection, ErrorCode, OptionalExtension, ToSql, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use super::{
    BookId, Catalog, LocationId, LocationState, ReadingMemory, Shuffle, StoreError, absolute,
    encode_path, find_origin,
    folders::read_imported_folder_config,
    locations::{find_key, read_place},
    playlists::{self, PlaylistId, find_playlist, insert_playlist},
    put_memory, read_book,
    trees::{BOOKMARKS, QUICK_ACCESS, Tree, folder_name, level},
};
use crate::library::{
    BookRecord, FolderPath, FolderState, LocatorKey, MergeConflict, MergeReport, RecordKind,
    Records, Resolution, SourceFingerprint, Tally, Timestamp, TreeLeafId, Verdict, book_verdict,
    location_verdict,
};

/// An import batch's catalog identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImportBatchId(i64);

impl ImportBatchId {
    /// The allocated row ID.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

/// What an import did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportOutcome {
    /// The batch recording what changed, for a rollback; `None` when the
    /// import changed nothing.
    pub batch: Option<ImportBatchId>,
    /// Per record kind, as [`Library::merge`](crate::library::Library::merge)
    /// reports it. `source_seen` means an earlier import of the same source
    /// changed the library and has not been rolled back.
    pub report: MergeReport,
    /// History rows inserted or updated by the batch.
    pub history_written: usize,
}

/// What a rollback restored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RollbackReport {
    /// Rows back as they were before the import.
    pub reverted: usize,
    /// Rows the import updated that have since been deleted, which leaves
    /// nothing to restore.
    pub skipped: usize,
}

/// An import or a rollback could not be applied.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// The catalog failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A record names a location neither the batch nor the library holds.
    #[error("no location is staged or known for {0:?}")]
    UnknownLocation(LocatorKey),
    /// A tree record's folder is neither staged nor imported before.
    #[error("the folder {0:?} is neither staged nor imported")]
    MissingFolder(FolderPath),
    /// A staged folder has a blank name, which no folder may have.
    #[error("the folder {0:?} has no name")]
    BlankFolder(FolderPath),
    /// A staged record cannot be stored as it is. Nothing was changed.
    #[error("the record for {key:?} cannot be stored: {source}")]
    Record {
        /// The record's key.
        key: LocatorKey,
        /// Why.
        #[source]
        source: StoreError,
    },
    /// No such batch.
    #[error("import batch {0:?} does not exist")]
    UnknownBatch(ImportBatchId),
    /// The batch was rolled back already.
    #[error("import batch {0:?} was rolled back already")]
    RolledBack(ImportBatchId),
    /// A later batch still stands; batches roll back newest first.
    #[error("import batch {0:?} is newer and must be rolled back first")]
    Later(ImportBatchId),
    /// Something changed or now depends on a row the batch wrote, so a
    /// rollback would destroy it. Nothing was changed.
    #[error("the {table} row {key} changed after the import")]
    Diverged {
        /// The table.
        table: &'static str,
        /// The row's key.
        key: String,
    },
}

impl From<rusqlite::Error> for ImportError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<serde_json::Error> for ImportError {
    fn from(error: serde_json::Error) -> Self {
        Self::Store(error.into())
    }
}

/// A table an import writes, and the column that keys its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Table {
    name: &'static str,
    key: &'static str,
}

const LOCATION: Table = Table {
    name: "location",
    key: "id",
};
const BOOK: Table = Table {
    name: "book",
    key: "id",
};
const BOOK_ORIGIN: Table = Table {
    name: "book_origin",
    key: "key",
};
const HISTORY: Table = Table {
    name: "history",
    key: "book_id",
};
const BOOKMARK: Table = Table {
    name: "bookmark",
    key: "book_id",
};
const BOOKMARK_NODE: Table = Table {
    name: "bookmark_node",
    key: "id",
};
const QUICK_ACCESS_NODE: Table = Table {
    name: "quick_access_node",
    key: "id",
};
const FOLDER_CONFIG: Table = Table {
    name: "folder_config",
    key: "location_id",
};
const PLAYLIST: Table = Table {
    name: "playlist",
    key: "id",
};
const PLAYLIST_ENTRY: Table = Table {
    name: "playlist_entry",
    key: "id",
};
const TABLES: [Table; 10] = [
    LOCATION,
    BOOK,
    BOOK_ORIGIN,
    HISTORY,
    BOOKMARK,
    BOOKMARK_NODE,
    QUICK_ACCESS_NODE,
    FOLDER_CONFIG,
    PLAYLIST,
    PLAYLIST_ENTRY,
];

impl Table {
    fn named(name: &str) -> Result<Self, StoreError> {
        TABLES
            .into_iter()
            .find(|table| table.name == name)
            .ok_or_else(|| StoreError::Corrupt {
                table: "import_change",
                detail: format!("unknown table {name:?}"),
            })
    }

    /// Ordering among siblings is derived, so it is not part of what a
    /// rollback compares or restores.
    fn ordered(self) -> bool {
        matches!(
            self.name,
            "bookmark_node" | "quick_access_node" | "playlist_entry"
        )
    }

    fn tree(self) -> Option<Tree> {
        match self.name {
            "bookmark_node" => Some(BOOKMARKS),
            "quick_access_node" => Some(QUICK_ACCESS),
            _ => None,
        }
    }
}

/// A row's key value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RowKey {
    Id(i64),
    Text(String),
}

impl RowKey {
    fn to_json(&self) -> Value {
        match self {
            Self::Id(id) => json!(id),
            Self::Text(text) => json!(text),
        }
    }

    fn from_json(value: Value) -> Result<Self, StoreError> {
        match value {
            Value::Number(number) => number.as_i64().map(Self::Id),
            Value::String(text) => Some(Self::Text(text)),
            _ => None,
        }
        .ok_or_else(|| StoreError::Corrupt {
            table: "import_change",
            detail: "a row key that is neither an integer nor text".into(),
        })
    }

    fn as_sql(&self) -> &dyn ToSql {
        match self {
            Self::Id(id) => id,
            Self::Text(text) => text,
        }
    }
}

/// Reads whole rows as JSON objects, one key per column.
#[derive(Default)]
struct Images {
    columns: HashMap<&'static str, Vec<String>>,
}

impl Images {
    fn columns(&mut self, connection: &Connection, table: Table) -> Result<&[String], StoreError> {
        if !self.columns.contains_key(table.name) {
            let mut statement =
                connection.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
            let columns: Vec<String> = statement
                .query_map([table.name], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let columns = columns
                .into_iter()
                .filter(|column| !(table.ordered() && column == "position"))
                .collect();
            self.columns.insert(table.name, columns);
        }
        Ok(&self.columns[table.name])
    }

    /// The row as a JSON object, or `None` when it does not exist.
    fn read(
        &mut self,
        connection: &Connection,
        table: Table,
        key: &RowKey,
    ) -> Result<Option<String>, StoreError> {
        let pairs = self
            .columns(connection, table)?
            .iter()
            .map(|column| format!("'{column}', {column}"))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(connection
            .query_row(
                &format!(
                    "SELECT json_object({pairs}) FROM {} WHERE {} = ?1",
                    table.name, table.key
                ),
                [key.as_sql()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Writes the columns an image read by [`Self::read`] holds back over
    /// the row. A column added since the image was taken keeps its value.
    fn restore(
        &mut self,
        connection: &Connection,
        table: Table,
        key: &RowKey,
        image: &str,
    ) -> Result<(), StoreError> {
        let image: Map<String, Value> = serde_json::from_str(image)?;
        let columns = self.columns(connection, table)?;
        let mut assignments = Vec::with_capacity(image.len());
        for column in image.keys().filter(|column| **column != table.key) {
            if !columns.contains(column) {
                return Err(StoreError::Corrupt {
                    table: "import_change",
                    detail: format!("{} has no column {column:?}", table.name),
                });
            }
            assignments.push(format!("{column} = json_extract(?2, '$.{column}')"));
        }
        let assignments = assignments.join(", ");
        connection.execute(
            &format!(
                "UPDATE {} SET {assignments} WHERE {} = ?1",
                table.name, table.key
            ),
            params![key.as_sql(), Value::Object(image).to_string()],
        )?;
        Ok(())
    }
}

/// Whether every column `logged` holds still has its logged value in
/// `current`. A column added since the log was written is not compared.
fn still_holds(current: &str, logged: &str) -> Result<bool, StoreError> {
    let current: Map<String, Value> = serde_json::from_str(current)?;
    let logged: Map<String, Value> = serde_json::from_str(logged)?;
    Ok(logged
        .iter()
        .all(|(column, value)| current.get(column) == Some(value)))
}

/// The rows an import has touched, in the order it first touched them,
/// with each row's value before the import.
#[derive(Default)]
struct Log {
    images: Images,
    order: Vec<(Table, RowKey)>,
    before: HashMap<(Table, RowKey), Option<String>>,
}

impl Log {
    /// Records the row's current value, the first time only. Call before
    /// changing a row, or right after inserting it.
    fn touch(
        &mut self,
        connection: &Connection,
        table: Table,
        key: RowKey,
    ) -> Result<(), StoreError> {
        let slot = (table, key);
        if self.before.contains_key(&slot) {
            return Ok(());
        }
        let image = self.images.read(connection, table, &slot.1)?;
        self.order.push(slot.clone());
        self.before.insert(slot, image);
        Ok(())
    }

    fn inserted(&mut self, table: Table, key: RowKey) {
        let slot = (table, key);
        if !self.before.contains_key(&slot) {
            self.order.push(slot.clone());
            self.before.insert(slot, None);
        }
    }
}

/// An imported tree node waiting for its place, last among its siblings.
enum NewNode<'a> {
    Folder {
        path: &'a FolderPath,
        position: usize,
        value: Value,
        color: Option<&'a str>,
        entry_time: Option<Timestamp>,
    },
    Leaf {
        id: &'a TreeLeafId,
        position: usize,
        value: Value,
        name: Option<&'a str>,
        entry_time: Option<Timestamp>,
        unlinked: bool,
        search: Option<&'a str>,
    },
}

impl NewNode<'_> {
    fn value(&self) -> &Value {
        match self {
            Self::Folder { value, .. } | Self::Leaf { value, .. } => value,
        }
    }

    fn position(&self) -> usize {
        match self {
            Self::Folder { position, .. } | Self::Leaf { position, .. } => *position,
        }
    }

    fn import_key(&self, prefix: &str) -> String {
        match self {
            Self::Folder { path, .. } => folder_key(path),
            Self::Leaf { id, .. } => leaf_key(prefix, id),
        }
    }
}

fn folder_key(path: &FolderPath) -> String {
    json!(["folder", path]).to_string()
}

fn leaf_key(prefix: &str, id: &TreeLeafId) -> String {
    json!([prefix, id.folder, id.target.0, id.occurrence]).to_string()
}

/// The stored resolution of an imported key, in [`Resolution`]'s terms.
/// A confirmed location has no equivalent: no import outranks it.
fn as_resolution(state: &LocationState) -> Option<Resolution> {
    match state {
        LocationState::Unresolved => Some(Resolution::Unresolved),
        LocationState::MappedHint(path) => {
            Some(Resolution::Mapped(path.to_string_lossy().into_owned()))
        }
        LocationState::Virtual => Some(Resolution::Virtual),
        LocationState::Native { .. } => None,
    }
}

struct Merge<'c> {
    connection: &'c Connection,
    log: Log,
    report: MergeReport,
    history_written: usize,
    /// The keys whose location this import inserted or changed.
    moved: BTreeSet<LocatorKey>,
}

impl Merge<'_> {
    fn tally(&mut self, kind: RecordKind) -> &mut Tally {
        self.report.tallies.entry(kind).or_default()
    }

    fn conflict(&mut self, kind: RecordKind, identity: String) {
        self.tally(kind).conflicts += 1;
        self.report.conflicts.push(MergeConflict { kind, identity });
    }

    fn location(&self, key: &LocatorKey) -> Result<LocationId, ImportError> {
        find_key(self.connection, key)?.ok_or_else(|| ImportError::UnknownLocation(key.clone()))
    }

    fn merge_locations(&mut self, records: &Records) -> Result<(), ImportError> {
        self.tally(RecordKind::Location);
        for (key, located) in &records.locations {
            let hint = match &located.resolution {
                Resolution::Mapped(path) => Some(encode_path(absolute(Path::new(path))?)?),
                Resolution::Unresolved | Resolution::Virtual => None,
            };
            let resolution = match &located.resolution {
                Resolution::Unresolved => "unresolved",
                Resolution::Mapped(_) => "mapped_hint",
                Resolution::Virtual => "virtual",
            };
            let Some(id) = find_key(self.connection, key)? else {
                self.connection.execute(
                    "INSERT INTO location (key, spelling, resolution, native_path)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![key.0, located.original, resolution, hint],
                )?;
                let id = self.connection.last_insert_rowid();
                self.log.inserted(LOCATION, RowKey::Id(id));
                self.moved.insert(key.clone());
                self.tally(RecordKind::Location).inserted += 1;
                continue;
            };
            let stored = read_place(self.connection, id)?.ok_or(StoreError::UnknownLocation(id))?;
            let Some(old) = as_resolution(&stored.state) else {
                self.tally(RecordKind::Location).stale += 1;
                continue;
            };
            if old == located.resolution {
                self.tally(RecordKind::Location).unchanged += 1;
                continue;
            }
            match location_verdict(located) {
                Verdict::Stale => self.tally(RecordKind::Location).stale += 1,
                Verdict::Conflict => self.conflict(RecordKind::Location, format!("{key:?}")),
                Verdict::Replace => {
                    self.log
                        .touch(self.connection, LOCATION, RowKey::Id(id.get()))?;
                    self.connection.execute(
                        "UPDATE location SET resolution = ?2, native_path = ?3 WHERE id = ?1",
                        params![id.get(), resolution, hint],
                    )?;
                    self.moved.insert(key.clone());
                    self.tally(RecordKind::Location).updated += 1;
                }
            }
        }
        Ok(())
    }

    /// The book an imported key names, created from its location if new.
    /// An unconfirmed book follows its location's mapping hint when this
    /// import moved the location, and keeps a hint given to the book itself
    /// otherwise.
    fn book(&mut self, key: &LocatorKey) -> Result<BookId, ImportError> {
        let location = self.location(key)?;
        let place =
            read_place(self.connection, location)?.ok_or(StoreError::UnknownLocation(location))?;
        let hint = match &place.state {
            LocationState::MappedHint(path) | LocationState::Native { path, .. } => {
                Some(encode_path(path)?)
            }
            LocationState::Unresolved | LocationState::Virtual => None,
        };
        if let Some(book) = find_origin(self.connection, key)? {
            if let Some(hint) = hint.filter(|_| self.moved.contains(key)) {
                let unconfirmed: bool = self.connection.query_row(
                    "SELECT resolution IN ('unresolved', 'mapped_hint') AND mapped_path IS NOT ?2
                     FROM book WHERE id = ?1",
                    params![book.get(), hint],
                    |row| row.get(0),
                )?;
                if unconfirmed {
                    self.log
                        .touch(self.connection, BOOK, RowKey::Id(book.get()))?;
                    self.connection.execute(
                        "UPDATE book SET resolution = 'mapped_hint', mapped_path = ?2 WHERE id = ?1",
                        params![book.get(), hint],
                    )?;
                }
            }
            return Ok(book);
        }
        let resolution = match (&place.state, &hint) {
            (LocationState::Virtual, _) => "virtual",
            (_, Some(_)) => "mapped_hint",
            (_, None) => "unresolved",
        };
        self.connection.execute(
            "INSERT INTO book (resolution, mapped_path) VALUES (?1, ?2)",
            params![resolution, hint],
        )?;
        let book = BookId::new(self.connection.last_insert_rowid());
        self.log.inserted(BOOK, RowKey::Id(book.get()));
        let spelling = place
            .spelling
            .expect("a location with a key keeps its spelling");
        self.connection.execute(
            "INSERT INTO book_origin (key, spelling, book_id) VALUES (?1, ?2, ?3)",
            params![key.0, spelling, book.get()],
        )?;
        self.log.inserted(BOOK_ORIGIN, RowKey::Text(key.0.clone()));
        Ok(book)
    }

    fn write_memory(
        &mut self,
        key: &LocatorKey,
        book: BookId,
        record: &BookRecord,
    ) -> Result<(), ImportError> {
        let memory = ReadingMemory::from_neeview(record.clone());
        self.log
            .touch(self.connection, BOOK, RowKey::Id(book.get()))?;
        put_memory(self.connection, book, &memory, record.last_access).map_err(|source| {
            ImportError::Record {
                key: key.clone(),
                source,
            }
        })?;
        if let Some(access) = record.last_access {
            self.log
                .touch(self.connection, HISTORY, RowKey::Id(book.get()))?;
            self.history_written += self.connection.execute(
                "INSERT INTO history (book_id, last_access) VALUES (?1, ?2)
                 ON CONFLICT (book_id) DO UPDATE SET last_access = excluded.last_access
                 WHERE excluded.last_access > history.last_access",
                params![book.get(), access.0],
            )?;
        }
        Ok(())
    }

    fn merge_books(&mut self, records: &Records) -> Result<(), ImportError> {
        self.tally(RecordKind::Book);
        for (key, record) in &records.books {
            let book = self.book(key)?;
            let stored = read_book(self.connection, book)?.ok_or(StoreError::UnknownBook(book))?;
            let Some(memory) = stored.memory else {
                self.write_memory(key, book, record)?;
                self.tally(RecordKind::Book).inserted += 1;
                continue;
            };
            // The memory's own observation time decides, whatever history
            // holds now, as the version 1 rules ask.
            let existing = BookRecord {
                setting: memory.setting,
                sort_seed: match memory.shuffle {
                    Some(Shuffle::NeeView46 { seed }) => seed,
                    Some(Shuffle::Leafturn { .. }) | None => 0,
                },
                last_access: stored.remembered_at,
            };
            if existing == *record {
                self.tally(RecordKind::Book).unchanged += 1;
                continue;
            }
            match book_verdict(&existing, record) {
                Verdict::Replace => {
                    self.write_memory(key, book, record)?;
                    self.tally(RecordKind::Book).updated += 1;
                }
                Verdict::Stale => self.tally(RecordKind::Book).stale += 1,
                Verdict::Conflict => self.conflict(RecordKind::Book, format!("{key:?}")),
            }
        }
        Ok(())
    }

    /// Compares an imported record with the value its source gave it last
    /// time, or with the row when it was never imported.
    fn compare(
        &mut self,
        kind: RecordKind,
        stored: &str,
        value: &Value,
        identity: String,
    ) -> Result<(), ImportError> {
        if serde_json::from_str::<Value>(stored)? == *value {
            self.tally(kind).unchanged += 1;
        } else {
            self.conflict(kind, identity);
        }
        Ok(())
    }

    fn existing_node(
        &self,
        tree: Tree,
        import_key: &str,
    ) -> Result<Option<(i64, String)>, ImportError> {
        Ok(self
            .connection
            .query_row(
                &format!(
                    "SELECT id, import_value FROM {} WHERE import_key = ?1",
                    tree.table
                ),
                [import_key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Classifies the staged nodes of one tree: existing nodes are compared
    /// in key order, as the in-memory merge reports them, and new nodes are
    /// returned grouped by their folder.
    fn classify_tree<'r>(
        &mut self,
        tree: Tree,
        leaf_prefix: &str,
        kinds: (RecordKind, RecordKind),
        folders: Vec<(&'r FolderPath, NewNode<'r>)>,
        leaves: Vec<(&'r TreeLeafId, NewNode<'r>)>,
    ) -> Result<BTreeMap<FolderPath, Vec<NewNode<'r>>>, ImportError> {
        let mut pending: BTreeMap<FolderPath, Vec<NewNode<'r>>> = BTreeMap::new();
        self.tally(kinds.0);
        for (path, node) in folders {
            let key = node.import_key(leaf_prefix);
            match self.existing_node(tree, &key)? {
                Some((_, stored)) => {
                    self.compare(kinds.0, &stored, node.value(), format!("{path:?}"))?;
                }
                None => {
                    self.tally(kinds.0).inserted += 1;
                    let parent = path[..path.len() - 1].to_vec();
                    pending.entry(parent).or_default().push(node);
                }
            }
        }
        self.tally(kinds.1);
        for (id, node) in leaves {
            let key = node.import_key(leaf_prefix);
            match self.existing_node(tree, &key)? {
                Some((_, stored)) => {
                    self.compare(kinds.1, &stored, node.value(), format!("{id:?}"))?;
                }
                None => match self.native_place(tree, id)? {
                    Some(place) => {
                        self.adopt(place, &key, node.value())?;
                        self.tally(kinds.1).updated += 1;
                    }
                    None => {
                        self.tally(kinds.1).inserted += 1;
                        pending.entry(id.folder.clone()).or_default().push(node);
                    }
                },
            }
        }
        Ok(pending)
    }

    /// The first place made in Leafturn that the folder of an imported
    /// bookmark leaf has for its book. Leafturn's commands put a book in a
    /// folder once, so the import takes that place rather than adding a
    /// second; repeats the source itself holds are kept.
    fn native_place(&self, tree: Tree, id: &TreeLeafId) -> Result<Option<i64>, ImportError> {
        if tree.table != BOOKMARKS.table {
            return Ok(None);
        }
        let Some(book) = find_origin(self.connection, &id.target)? else {
            return Ok(None);
        };
        let parent = if id.folder.is_empty() {
            None
        } else {
            match self.existing_node(tree, &folder_key(&id.folder))? {
                Some((folder, _)) => Some(folder),
                None => return Ok(None),
            }
        };
        Ok(self
            .connection
            .query_row(
                "SELECT id FROM bookmark_node
                 WHERE book_id = ?1 AND ifnull(parent_id, 0) = ?2 AND import_key IS NULL
                 ORDER BY position LIMIT 1",
                params![book.get(), level(parent)],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Gives a place made in Leafturn the identity of the imported leaf
    /// that names it, keeping the place's own fields.
    fn adopt(&mut self, place: i64, key: &str, value: &Value) -> Result<(), ImportError> {
        self.log
            .touch(self.connection, BOOKMARK_NODE, RowKey::Id(place))?;
        self.connection.execute(
            "UPDATE bookmark_node SET import_key = ?2, import_value = ?3 WHERE id = ?1",
            params![place, key, value.to_string()],
        )?;
        Ok(())
    }

    /// Inserts new nodes, folder by folder from the root down, each group
    /// last among its siblings in the source's order.
    fn insert_tree(
        &mut self,
        tree: Tree,
        leaf_prefix: &str,
        pending: BTreeMap<FolderPath, Vec<NewNode<'_>>>,
        imported_at: Timestamp,
    ) -> Result<(), ImportError> {
        let table = if tree.table == BOOKMARKS.table {
            BOOKMARK_NODE
        } else {
            QUICK_ACCESS_NODE
        };
        for (folder, mut nodes) in pending {
            let parent = if folder.is_empty() {
                None
            } else {
                let key = folder_key(&folder);
                Some(
                    self.existing_node(tree, &key)?
                        .ok_or_else(|| ImportError::MissingFolder(folder.clone()))?
                        .0,
                )
            };
            nodes.sort_by_cached_key(|node| (node.position(), node.import_key(leaf_prefix)));
            for node in nodes {
                let import_key = node.import_key(leaf_prefix);
                let position = tree.spare_position(self.connection, parent)?;
                match node {
                    NewNode::Folder {
                        path,
                        value,
                        color,
                        entry_time,
                        ..
                    } => {
                        let name = folder_name(path.last().map_or("", String::as_str))
                            .map_err(|_| ImportError::BlankFolder(path.to_vec()))?;
                        if table == BOOKMARK_NODE {
                            self.connection.execute(
                                "INSERT INTO bookmark_node (parent_id, position, name, color,
                                     entry_time, import_key, import_value)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                                params![
                                    parent,
                                    position,
                                    name,
                                    color,
                                    entry_time.map(|at| at.0),
                                    import_key,
                                    value.to_string()
                                ],
                            )?;
                        } else {
                            self.connection.execute(
                                "INSERT INTO quick_access_node (parent_id, position, name,
                                     import_key, import_value)
                                 VALUES (?1, ?2, ?3, ?4, ?5)",
                                params![parent, position, name, import_key, value.to_string()],
                            )?;
                        }
                        let id = self.connection.last_insert_rowid();
                        self.log.inserted(table, RowKey::Id(id));
                    }
                    NewNode::Leaf {
                        id,
                        value,
                        name,
                        entry_time,
                        unlinked,
                        search,
                        ..
                    } => {
                        let node = if table == BOOKMARK_NODE {
                            let book = self.book(&id.target)?;
                            self.log
                                .touch(self.connection, BOOKMARK, RowKey::Id(book.get()))?;
                            self.connection.execute(
                                "INSERT INTO bookmark (book_id, created_at) VALUES (?1, ?2)
                                 ON CONFLICT (book_id) DO NOTHING",
                                params![book.get(), entry_time.unwrap_or(imported_at).0],
                            )?;
                            self.connection.execute(
                                "INSERT INTO bookmark_node (parent_id, position, book_id, name,
                                     entry_time, unlinked, import_key, import_value)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                                params![
                                    parent,
                                    position,
                                    book.get(),
                                    name,
                                    entry_time.map(|at| at.0),
                                    unlinked,
                                    import_key,
                                    value.to_string()
                                ],
                            )?;
                            self.connection.last_insert_rowid()
                        } else {
                            let location = self.location(&id.target)?;
                            self.connection.execute(
                                "INSERT INTO quick_access_node (parent_id, position, location_id,
                                     name, search, import_key, import_value)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                                params![
                                    parent,
                                    position,
                                    location.get(),
                                    name,
                                    search,
                                    import_key,
                                    value.to_string()
                                ],
                            )?;
                            self.connection.last_insert_rowid()
                        };
                        self.log.inserted(table, RowKey::Id(node));
                    }
                }
            }
        }
        Ok(())
    }

    fn merge_bookmarks(
        &mut self,
        records: &Records,
        imported_at: Timestamp,
    ) -> Result<(), ImportError> {
        let folders = records
            .bookmark_folders
            .iter()
            .map(|(path, folder)| {
                let node = NewNode::Folder {
                    path,
                    position: folder.position,
                    value: json!({
                        "position": folder.position,
                        "color": folder.color,
                        "entry_time": folder.entry_time.map(|at| at.0),
                    }),
                    color: folder.color.as_deref(),
                    entry_time: folder.entry_time,
                };
                (path, node)
            })
            .collect();
        let leaves = records
            .bookmarks
            .iter()
            .map(|(id, bookmark)| {
                let node = NewNode::Leaf {
                    id,
                    position: bookmark.position,
                    value: json!({
                        "position": bookmark.position,
                        "name": bookmark.name,
                        "entry_time": bookmark.entry_time.map(|at| at.0),
                        "unlinked": bookmark.unlinked,
                    }),
                    name: bookmark.name.as_deref(),
                    entry_time: bookmark.entry_time,
                    unlinked: bookmark.unlinked,
                    search: None,
                };
                (id, node)
            })
            .collect();
        let pending = self.classify_tree(
            BOOKMARKS,
            "bookmark",
            (RecordKind::BookmarkFolder, RecordKind::Bookmark),
            folders,
            leaves,
        )?;
        self.insert_tree(BOOKMARKS, "bookmark", pending, imported_at)
    }

    fn merge_quick_access(
        &mut self,
        records: &Records,
        imported_at: Timestamp,
    ) -> Result<(), ImportError> {
        let folders = records
            .quick_access_folders
            .iter()
            .map(|(path, &position)| {
                let node = NewNode::Folder {
                    path,
                    position,
                    value: json!({ "position": position }),
                    color: None,
                    entry_time: None,
                };
                (path, node)
            })
            .collect();
        let leaves = records
            .quick_access
            .iter()
            .map(|(id, entry)| {
                let node = NewNode::Leaf {
                    id,
                    position: entry.position,
                    value: json!({
                        "position": entry.position,
                        "name": entry.name,
                        "search": entry.search,
                    }),
                    name: entry.name.as_deref(),
                    entry_time: None,
                    unlinked: false,
                    search: entry.search.as_deref(),
                };
                (id, node)
            })
            .collect();
        let pending = self.classify_tree(
            QUICK_ACCESS,
            "entry",
            (RecordKind::QuickAccessFolder, RecordKind::QuickAccess),
            folders,
            leaves,
        )?;
        self.insert_tree(QUICK_ACCESS, "entry", pending, imported_at)
    }

    fn merge_folders(&mut self, records: &Records) -> Result<(), ImportError> {
        self.tally(RecordKind::Folder);
        for (key, state) in &records.folders {
            let location = self.location(key)?;
            let value = folder_value(state);
            let Some((config, import_value)) =
                read_imported_folder_config(self.connection, location)?
            else {
                self.connection.execute(
                    "INSERT INTO folder_config (location_id, folder_order, recursive, seed,
                         thumbnails, import_value)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        location.get(),
                        state.order,
                        state.recursive,
                        state.seed,
                        serde_json::to_string(&state.thumbnails)?,
                        value.to_string()
                    ],
                )?;
                self.log.inserted(FOLDER_CONFIG, RowKey::Id(location.get()));
                self.tally(RecordKind::Folder).inserted += 1;
                continue;
            };
            let compared = import_value.unwrap_or_else(|| folder_value(&config).to_string());
            self.compare(RecordKind::Folder, &compared, &value, format!("{key:?}"))?;
        }
        Ok(())
    }

    fn merge_playlists(&mut self, records: &Records) -> Result<(), ImportError> {
        for (file_name, items) in &records.playlists {
            self.tally(RecordKind::PlaylistItem);
            let playlist = match find_playlist(self.connection, file_name)? {
                Some(playlist) => playlist,
                None => {
                    let playlist = insert_playlist(self.connection, file_name)?;
                    self.log.inserted(PLAYLIST, RowKey::Id(playlist.get()));
                    playlist
                }
            };
            // Entries present before this merge, by target key, so the n-th
            // repeat of a target matches the n-th entry with it.
            let mut by_target: BTreeMap<String, Vec<(Option<String>, Value)>> = BTreeMap::new();
            {
                let mut statement = self.connection.prepare(
                    "SELECT l.key, e.import_value, e.name, e.unlinked FROM playlist_entry e
                     JOIN location l ON l.id = e.location_id
                     WHERE e.playlist_id = ?1 AND l.key IS NOT NULL ORDER BY e.position",
                )?;
                let mut rows = statement.query([playlist.get()])?;
                while let Some(row) = rows.next()? {
                    let name: Option<String> = row.get(2)?;
                    let unlinked: bool = row.get(3)?;
                    by_target
                        .entry(row.get(0)?)
                        .or_default()
                        .push((row.get(1)?, json!({ "name": name, "unlinked": unlinked })));
                }
            }
            let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
            for item in items {
                let occurrence = seen.entry(item.target.0.as_str()).or_default();
                let matched = by_target
                    .get(&item.target.0)
                    .and_then(|entries| entries.get(*occurrence));
                *occurrence += 1;
                let value = json!({ "name": item.name, "unlinked": item.unlinked });
                match matched {
                    Some((import_value, live)) => {
                        let stored = import_value.clone().unwrap_or_else(|| live.to_string());
                        self.compare(
                            RecordKind::PlaylistItem,
                            &stored,
                            &value,
                            format!("{file_name}: {}", item.target.0),
                        )?;
                    }
                    None => {
                        let location = self.location(&item.target)?;
                        let id = playlists::append_entry(
                            self.connection,
                            playlist,
                            &playlists::NewEntry {
                                location,
                                name: item.name.clone(),
                                unlinked: item.unlinked,
                            },
                        )?;
                        self.connection.execute(
                            "UPDATE playlist_entry SET import_value = ?2 WHERE id = ?1",
                            params![id, value.to_string()],
                        )?;
                        self.log.inserted(PLAYLIST_ENTRY, RowKey::Id(id));
                        self.tally(RecordKind::PlaylistItem).inserted += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// Writes the batch and its change records, if anything changed.
    fn finish(
        mut self,
        source: &SourceFingerprint,
        imported_at: Timestamp,
    ) -> Result<(Option<ImportBatchId>, MergeReport), ImportError> {
        let mut changes = Vec::with_capacity(self.log.order.len());
        for slot in &self.log.order {
            let (table, key) = slot;
            let after = self.log.images.read(self.connection, *table, key)?;
            let before = &self.log.before[slot];
            match after {
                Some(after) if before.as_ref() != Some(&after) => {
                    changes.push((*table, key.clone(), before.clone(), after));
                }
                _ => {}
            }
        }
        if changes.is_empty() {
            return Ok((None, self.report));
        }
        self.connection.execute(
            "INSERT INTO import_batch (fingerprint, imported_at, report) VALUES (?1, ?2, ?3)",
            params![
                source.0,
                imported_at.0,
                report_json(&self.report).to_string()
            ],
        )?;
        let batch = self.connection.last_insert_rowid();
        let mut insert = self.connection.prepare(
            "INSERT INTO import_change (batch_id, seq, table_name, row_key, old_row, new_row)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for (seq, (table, key, before, after)) in (0_i64..).zip(changes) {
            insert.execute(params![
                batch,
                seq,
                table.name,
                key.to_json().to_string(),
                before,
                after
            ])?;
        }
        Ok((Some(ImportBatchId(batch)), self.report))
    }
}

/// What a folder config's import image holds.
fn folder_value(state: &FolderState) -> Value {
    json!({
        "order": state.order,
        "recursive": state.recursive,
        "seed": state.seed,
        "thumbnails": state.thumbnails,
    })
}

fn report_json(report: &MergeReport) -> Value {
    let tallies: serde_json::Map<String, Value> = report
        .tallies
        .iter()
        .map(|(kind, tally)| {
            (
                format!("{kind:?}"),
                json!({
                    "inserted": tally.inserted,
                    "updated": tally.updated,
                    "unchanged": tally.unchanged,
                    "stale": tally.stale,
                    "conflicts": tally.conflicts,
                }),
            )
        })
        .collect();
    let conflicts: Vec<Value> = report
        .conflicts
        .iter()
        .map(|conflict| json!({ "kind": format!("{:?}", conflict.kind), "identity": conflict.identity }))
        .collect();
    json!({ "tallies": tallies, "conflicts": conflicts })
}

impl Catalog {
    /// Merges a staged import into the library in one transaction and
    /// records what it changed as a batch for [`Self::rollback_import`].
    /// Importing the same records again changes nothing and records no
    /// batch.
    pub fn import(
        &mut self,
        source: &SourceFingerprint,
        records: &Records,
        imported_at: Timestamp,
    ) -> Result<ImportOutcome, ImportError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source_seen: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM import_batch WHERE fingerprint = ?1
                 AND rolled_back_at IS NULL)",
            [&source.0],
            |row| row.get(0),
        )?;
        let mut merge = Merge {
            connection: &transaction,
            log: Log::default(),
            report: MergeReport {
                source_seen,
                ..MergeReport::default()
            },
            history_written: 0,
            moved: BTreeSet::new(),
        };
        merge.merge_locations(records)?;
        merge.merge_books(records)?;
        merge.merge_bookmarks(records, imported_at)?;
        merge.merge_quick_access(records, imported_at)?;
        merge.merge_folders(records)?;
        merge.merge_playlists(records)?;
        let history_written = merge.history_written;
        let (batch, report) = merge.finish(source, imported_at)?;
        transaction.commit()?;
        Ok(ImportOutcome {
            batch,
            report,
            history_written,
        })
    }

    /// Undoes an import batch in one transaction: rows it inserted are
    /// deleted and rows it updated get their earlier value back. Batches
    /// roll back newest first. If anything has changed one of those rows
    /// since, or added something under or referring to a row it inserted,
    /// nothing is changed.
    pub fn rollback_import(
        &mut self,
        batch: ImportBatchId,
        at: Timestamp,
    ) -> Result<RollbackReport, ImportError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rolled_back: Option<Option<i64>> = transaction
            .query_row(
                "SELECT rolled_back_at FROM import_batch WHERE id = ?1",
                [batch.0],
                |row| row.get(0),
            )
            .optional()?;
        match rolled_back {
            None => return Err(ImportError::UnknownBatch(batch)),
            Some(Some(_)) => return Err(ImportError::RolledBack(batch)),
            Some(None) => {}
        }
        let later: Option<i64> = transaction.query_row(
            "SELECT max(id) FROM import_batch WHERE id > ?1 AND rolled_back_at IS NULL",
            [batch.0],
            |row| row.get(0),
        )?;
        if let Some(later) = later {
            return Err(ImportError::Later(ImportBatchId(later)));
        }
        let changes: Vec<(String, String, Option<String>, String)> = {
            let mut statement = transaction.prepare(
                "SELECT table_name, row_key, old_row, new_row FROM import_change
                 WHERE batch_id = ?1 ORDER BY seq DESC",
            )?;
            statement
                .query_map([batch.0], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<Result<_, _>>()?
        };
        let mut images = Images::default();
        let mut report = RollbackReport::default();
        let mut parents: Vec<(Tree, Option<i64>)> = Vec::new();
        let mut playlists: Vec<PlaylistId> = Vec::new();
        for (table, key, before, after) in changes {
            let table = Table::named(&table)?;
            let key = RowKey::from_json(serde_json::from_str(&key)?)?;
            let diverged = || ImportError::Diverged {
                table: table.name,
                key: key.to_json().to_string(),
            };
            let Some(current) = images.read(&transaction, table, &key)? else {
                if before.is_some() {
                    report.skipped += 1;
                } else {
                    report.reverted += 1;
                }
                continue;
            };
            if !still_holds(&current, &after)? {
                return Err(diverged());
            }
            match before {
                Some(before) => images.restore(&transaction, table, &key, &before)?,
                None => {
                    if let Some(tree) = table.tree() {
                        let (parent, has_children): (Option<i64>, bool) = transaction.query_row(
                            &format!(
                                "SELECT parent_id, EXISTS(SELECT 1 FROM {0} WHERE parent_id = ?1)
                                 FROM {0} WHERE id = ?1",
                                tree.table
                            ),
                            [key.as_sql()],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )?;
                        if has_children {
                            return Err(diverged());
                        }
                        parents.push((tree, parent));
                    }
                    if table == PLAYLIST_ENTRY {
                        playlists.push(PlaylistId::new(transaction.query_row(
                            "SELECT playlist_id FROM playlist_entry WHERE id = ?1",
                            [key.as_sql()],
                            |row| row.get(0),
                        )?));
                    }
                    let dependents = match table.name {
                        "bookmark" => {
                            Some("SELECT EXISTS(SELECT 1 FROM bookmark_node WHERE book_id = ?1)")
                        }
                        "playlist" => Some(
                            "SELECT EXISTS(SELECT 1 FROM playlist_entry WHERE playlist_id = ?1)",
                        ),
                        _ => None,
                    };
                    if let Some(query) = dependents {
                        let depended: bool =
                            transaction.query_row(query, [key.as_sql()], |row| row.get(0))?;
                        if depended {
                            return Err(diverged());
                        }
                    }
                    let deleted = transaction.execute(
                        &format!("DELETE FROM {} WHERE {} = ?1", table.name, table.key),
                        [key.as_sql()],
                    );
                    match deleted {
                        Err(rusqlite::Error::SqliteFailure(failure, _))
                            if failure.code == ErrorCode::ConstraintViolation =>
                        {
                            return Err(diverged());
                        }
                        other => {
                            other?;
                        }
                    }
                }
            }
            report.reverted += 1;
        }
        for (tree, parent) in parents {
            tree.compact(&transaction, parent)?;
        }
        playlists.sort_unstable();
        playlists.dedup();
        for playlist in playlists {
            playlists::compact(&transaction, playlist)?;
        }
        transaction.execute(
            "UPDATE import_batch SET rolled_back_at = ?2 WHERE id = ?1",
            params![batch.0, at.0],
        )?;
        transaction.commit()?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_and_data_failures_surface_as_store_errors() {
        assert!(matches!(
            ImportError::from(rusqlite::Error::InvalidQuery),
            ImportError::Store(StoreError::Sqlite(_))
        ));
        let malformed = serde_json::from_str::<Value>("{").unwrap_err();
        assert!(matches!(
            ImportError::from(malformed),
            ImportError::Store(StoreError::Data(_))
        ));
    }
}
