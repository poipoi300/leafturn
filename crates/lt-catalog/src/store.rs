//! A single-writer SQLite catalog for book memory, history and the Phase 2
//! library: bookmark and quick-access trees, folder configs, playlists and
//! their page marks, location resolution, import batches and the
//! file-operation journal.

pub(crate) mod codec;
mod folders;
mod import;
mod locations;
mod playlists;
mod schema;
mod search;
mod trees;

pub use folders::FolderConfigEntry;
pub use import::{ImportBatchId, ImportError, ImportOutcome, RollbackReport};
pub use locations::{LocationId, LocationState, Place};
pub(crate) use playlists::page_place;
pub use playlists::{
    DecodeIdentity, EntryId, MarkablePages, NewEntry, PageChange, PageEntries, PageMark,
    PageToggle, PlaylistEntry, PlaylistId, PlaylistSummary,
};
pub use schema::SCHEMA_VERSION;
pub(crate) use schema::{APPLICATION_ID, has_schema};
pub use search::{MatchQuality, SearchHit, SearchKind, SearchQuery, SearchResult};
pub use trees::{
    BookmarkNode, BookmarkNodeId, BookmarkNodeKind, QuickAccessNode, QuickAccessNodeId,
    QuickAccessNodeKind,
};

use std::{
    ffi::{OsStr, OsString},
    io,
    num::NonZeroU16,
    path::{Path, PathBuf},
};

use lt_core::{book_setting::BookSetting, locator::PageLocator, spread::Half};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::{
    library::{BookRecord, LocatorKey, Timestamp},
    neeview_location::{Location, Scheme},
};

/// A book's catalog identity. Relinking may merge this ID into another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BookId(i64);

impl BookId {
    /// The allocated row ID, which is never reused, for keying views.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    pub(crate) const fn new(id: i64) -> Self {
        Self(id)
    }
}

/// Where the catalog can try to open a book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookResolution {
    /// The legacy origin has no native mapping yet.
    Unresolved,
    /// A native path or a mapping hint that still needs an archive-boundary probe.
    Mapped {
        /// Exact path for a hint, normalized absolute filesystem path once confirmed.
        path: PathBuf,
        /// Whether the resolver has identified a filesystem book at this path.
        confirmed: bool,
    },
    /// A NeeView virtual place with no native path.
    Virtual,
}

/// A persisted legacy alias for a book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookOrigin {
    /// Normalized NeeView path or query.
    pub key: LocatorKey,
    /// First spelling supplied for this key, preserved across relinks.
    pub spelling: String,
}

/// A saved page with evidence from opening the book.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum SavedOccurrence {
    /// The reader identified the actual page occurrence.
    Exact(#[serde(with = "codec::Locator")] PageLocator),
    /// NeeView had only a name and the reader selected the first of multiple matches.
    LegacyFirstMatch(#[serde(with = "codec::Locator")] PageLocator),
}

/// Seed and algorithm used to reproduce a random page order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Shuffle {
    /// NeeView 46.3 uses the seeded .NET Random to produce keys within each folder.
    NeeView46 {
        /// Original signed 32-bit seed.
        seed: i32,
    },
    /// A Leafturn order with an explicitly versioned shuffle algorithm.
    Leafturn {
        /// Seed interpreted by the specified version.
        seed: u64,
        /// Algorithm version.
        algorithm_version: NonZeroU16,
    },
}

/// Per-book values shared by every membership of this book.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ReadingMemory {
    /// Per-book settings. The page field retains the legacy relative entry name when supplied.
    #[serde(with = "codec::Setting")]
    pub setting: BookSetting,
    /// Recorded random order, if any.
    pub shuffle: Option<Shuffle>,
    /// Saved occurrence. A nonempty page name without an occurrence is a name-only resume.
    pub occurrence: Option<SavedOccurrence>,
    /// The physical half of a divided page that was showing. NeeView 46.3
    /// stores only the page and reopens on its first part; an absent half is
    /// a whole page, a page that was not divided or a record from before
    /// halves were kept.
    #[serde(default, with = "codec::displayed_half")]
    pub half: Option<Half>,
}

impl ReadingMemory {
    /// Uses NeeView's algorithm for a seed carried by staged legacy book memory.
    /// The record's access time belongs to the history write.
    #[must_use]
    pub fn from_neeview(record: BookRecord) -> Self {
        Self {
            setting: record.setting,
            shuffle: (record.sort_seed != 0).then_some(Shuffle::NeeView46 {
                seed: record.sort_seed,
            }),
            occurrence: None,
            half: None,
        }
    }
}

/// One book's state independently of its history membership.
#[derive(Clone, Debug, PartialEq)]
pub struct Book {
    /// Stable ID for use in other tables and views.
    pub id: BookId,
    /// Current resolution.
    pub resolution: BookResolution,
    /// Reading memory, if written.
    pub memory: Option<ReadingMemory>,
    /// When the memory was recorded, if known. Independent of history ordering.
    pub remembered_at: Option<Timestamp>,
    /// Explicit per-book `spread.shift` (`single_first_page`) override, if set.
    pub spread_shift: Option<bool>,
}

/// A book listed in history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    /// Identity of the shared book memory.
    pub book: BookId,
    /// Last access, stored in 100 ns ticks since the Unix epoch.
    pub last_access: Timestamp,
}

/// A book in history with what a recent-books view shows of it.
#[derive(Clone, Debug, PartialEq)]
pub struct RecentBook {
    /// The history membership: the book's record identity and last access.
    pub entry: HistoryEntry,
    /// Where the book is and its shared reading memory.
    pub book: Book,
    /// The imported origin first in canonical key order, if the book came
    /// from NeeView. It names a book that has no native path.
    pub origin: Option<BookOrigin>,
}

/// A book kept as a bookmark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BookmarkEntry {
    /// Identity of the shared book memory.
    pub book: BookId,
    /// When the bookmark was made, in 100 ns ticks since the Unix epoch.
    pub created_at: Timestamp,
}

/// A catalog operation failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite could not complete the operation.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    /// A backup could not be staged or persisted.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// Book data could not be encoded or decoded.
    #[error(transparent)]
    Data(#[from] serde_json::Error),
    /// The file is a different application's database.
    #[error("file is not a Leafturn library database")]
    ForeignDatabase,
    /// The catalog's version cannot be opened by this build.
    #[error("unsupported library schema version {0}")]
    SchemaVersion(i32),
    /// A legacy path does not identify a place.
    #[error("empty NeeView origin")]
    EmptyOrigin,
    /// A mapped path must be absolute.
    #[error("expected an absolute native path: {0:?}")]
    RelativePath(PathBuf),
    /// A virtual origin cannot be mapped to a filesystem path.
    #[error("a virtual origin cannot be mapped to a native path")]
    VirtualPath,
    /// A write referred to an ID that no longer exists.
    #[error("book {0:?} does not exist")]
    UnknownBook(BookId),
    /// Reading memory cannot represent this scale.
    #[error("book base scale must be finite and positive")]
    BaseScale,
    /// A write referred to a location that does not exist.
    #[error("location {0:?} does not exist")]
    UnknownLocation(LocationId),
    /// A native place keeps its own path; verifying it found another.
    #[error("a native place cannot be verified at another path: {0:?}")]
    PlaceMismatch(PathBuf),
    /// A write referred to a tree node that does not exist.
    #[error("tree node {0} does not exist")]
    UnknownNode(i64),
    /// A tree node was given a parent that is not a folder.
    #[error("tree node {0} is not a folder")]
    NotAFolder(i64),
    /// A folder cannot move into itself or one of its descendants.
    #[error("tree node {0} cannot move inside itself")]
    Cycle(i64),
    /// A folder needs a name that is not blank.
    #[error("a folder name must not be blank")]
    BlankName,
    /// A page name that leaves its book or names nothing in it.
    #[error("page {0:?} names no place inside its book")]
    PageName(String),
    /// A write referred to a playlist that does not exist.
    #[error("playlist {0:?} does not exist")]
    UnknownPlaylist(PlaylistId),
    /// A write referred to a playlist entry that does not exist.
    #[error("playlist entry {0:?} does not exist")]
    UnknownEntry(EntryId),
    /// A playlist with this file name exists already.
    #[error("a playlist named {0:?} exists already")]
    PlaylistExists(String),
    /// A playlist file name must be one `.nvpls` file name.
    #[error("{0:?} is not a playlist file name")]
    PlaylistName(String),
    /// A native path with no Unicode spelling cannot be written to a
    /// playlist file.
    #[error("{0:?} is not Unicode and has no playlist spelling")]
    NotUnicode(PathBuf),
    /// A stored row holds a value this build cannot decode.
    #[error("corrupt {table} row: {detail}")]
    Corrupt {
        /// The table holding the row.
        table: &'static str,
        /// What could not be decoded.
        detail: String,
    },
}

/// A connection to the library database. Hand a writable connection to the
/// library coordinator.
pub struct Catalog {
    pub(crate) connection: Connection,
}

impl Catalog {
    /// Opens or creates the database at `path` and applies any pending schema migrations.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Ok(Self {
            connection: schema::open(path)?,
        })
    }

    /// Opens a current library without creating it or applying migrations.
    pub fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        Ok(Self {
            connection: schema::open_read_only(path)?,
        })
    }

    /// Commits the operation as a unit on success and rolls back on error or unwinding.
    pub fn write<T>(
        &mut self,
        operation: impl FnOnce(&mut Writer<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut writer = Writer {
            transaction: self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?,
        };
        let result = operation(&mut writer)?;
        writer.transaction.commit()?;
        Ok(result)
    }

    /// Looks up a book by the same NeeView normalization used by the importer.
    pub fn find_neeview(&self, spelling: &str) -> Result<Option<BookId>, StoreError> {
        find_origin(&self.connection, &parse_origin(spelling)?.key)
    }

    /// Looks up the confirmed absolute filesystem path.
    pub fn find_native(&self, path: &Path) -> Result<Option<BookId>, StoreError> {
        find_path(&self.connection, &native_path_key(path)?)
    }

    /// Loads a book's location and memory.
    pub fn book(&self, id: BookId) -> Result<Option<Book>, StoreError> {
        read_book(&self.connection, id)
    }

    /// Returns every imported origin attached to the book, in canonical key order.
    pub fn origins(&self, id: BookId) -> Result<Vec<BookOrigin>, StoreError> {
        let mut statement = self
            .connection
            .prepare("SELECT key, spelling FROM book_origin WHERE book_id = ?1 ORDER BY key")?;
        let origins = statement
            .query_map([id.0], |row| {
                Ok(BookOrigin {
                    key: LocatorKey(row.get(0)?),
                    spelling: row.get(1)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(origins)
    }

    /// Lists history newest first. Equal instants are ordered by ascending book ID.
    pub fn history(&self) -> Result<Vec<HistoryEntry>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT book_id, last_access FROM history ORDER BY last_access DESC, book_id",
        )?;
        let entries = statement
            .query_map([], |row| {
                Ok(HistoryEntry {
                    book: BookId(row.get(0)?),
                    last_access: Timestamp(row.get(1)?),
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(entries)
    }

    /// The most recent access in history, if any book is in it.
    pub fn latest_access(&self) -> Result<Option<Timestamp>, StoreError> {
        Ok(self
            .connection
            .query_row("SELECT max(last_access) FROM history", [], |row| {
                row.get::<_, Option<i64>>(0)
            })?
            .map(Timestamp))
    }

    /// Lists history in the order of [`Self::history`], newest first with
    /// equal instants by ascending book ID, with each book's location, memory
    /// and first origin. Rows are keyed by record identity: a relinked book
    /// keeps its ID, and an unresolved, virtual or vanished book stays listed.
    pub fn recent_books(&self) -> Result<Vec<RecentBook>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT h.book_id, h.last_access,
                    b.resolution, b.mapped_path, b.memory, b.remembered_at, b.spread_shift,
                    o.key, o.spelling
             FROM history h
             JOIN book b ON b.id = h.book_id
             LEFT JOIN book_origin o ON o.key = (
                 SELECT key FROM book_origin WHERE book_id = h.book_id ORDER BY key LIMIT 1
             )
             ORDER BY h.last_access DESC, h.book_id",
        )?;
        let mut rows = statement.query([])?;
        let mut books = Vec::new();
        while let Some(row) = rows.next()? {
            let id = BookId(row.get(0)?);
            let origin = match (row.get::<_, Option<String>>(7)?, row.get(8)?) {
                (Some(key), Some(spelling)) => Some(BookOrigin {
                    key: LocatorKey(key),
                    spelling,
                }),
                _ => None,
            };
            books.push(RecentBook {
                entry: HistoryEntry {
                    book: id,
                    last_access: Timestamp(row.get(1)?),
                },
                book: book_from_fields(
                    id,
                    BookFields {
                        state: row.get(2)?,
                        path: row.get(3)?,
                        memory: row.get(4)?,
                        remembered_at: row.get(5)?,
                        spread_shift: row.get(6)?,
                    },
                )?,
                origin,
            });
        }
        Ok(books)
    }

    /// Whether the book has a bookmark. A bookmark does not depend on history
    /// membership or on any memory.
    pub fn is_bookmarked(&self, id: BookId) -> Result<bool, StoreError> {
        is_bookmarked(&self.connection, id)
    }

    /// The book's persisted `spread.shift` override, or `None` when unset.
    pub fn spread_shift(&self, id: BookId) -> Result<Option<bool>, StoreError> {
        read_spread_shift(&self.connection, id)
    }

    /// Lists bookmarks newest first. Equal instants are ordered by ascending book ID.
    pub fn bookmarks(&self) -> Result<Vec<BookmarkEntry>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT book_id, created_at FROM bookmark ORDER BY created_at DESC, book_id",
        )?;
        let entries = statement
            .query_map([], |row| {
                Ok(BookmarkEntry {
                    book: BookId(row.get(0)?),
                    created_at: Timestamp(row.get(1)?),
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(entries)
    }
}

/// Operations on the catalog's current write transaction.
pub struct Writer<'a> {
    pub(crate) transaction: Transaction<'a>,
}

impl Writer<'_> {
    /// Finds or creates the book for a confirmed absolute filesystem path.
    pub fn native_book(&mut self, path: &Path) -> Result<BookId, StoreError> {
        let path = native_path_key(path)?;
        find_path(&self.transaction, &path)?
            .map_or_else(|| insert_book(&self.transaction, "native", Some(&path)), Ok)
    }

    /// Looks up the confirmed absolute filesystem path without creating a book.
    pub fn find_native(&self, path: &Path) -> Result<Option<BookId>, StoreError> {
        find_path(&self.transaction, &native_path_key(path)?)
    }

    /// Finds an imported origin or registers it with an optional mapping hint.
    /// A hint preserves its spelling while the resolver identifies the filesystem
    /// root and any archive selectors. A later hint can replace an unconfirmed
    /// mapping. A confirmed filesystem book changes location through `relink`.
    pub fn neeview_book(
        &mut self,
        spelling: &str,
        mapped: Option<&Path>,
    ) -> Result<BookId, StoreError> {
        let place = parse_origin(spelling)?;
        if place.scheme != Scheme::File && mapped.is_some() {
            return Err(StoreError::VirtualPath);
        }
        let hint = match mapped {
            Some(path) => Some(serde_json::to_string(absolute(path)?.as_os_str())?),
            None => None,
        };
        if let Some(id) = find_origin(&self.transaction, &place.key)? {
            if let Some(hint) = hint {
                self.transaction.execute(
                    "UPDATE book SET resolution = 'mapped_hint', mapped_path = ?2
                     WHERE id = ?1 AND resolution IN ('unresolved', 'mapped_hint')",
                    params![id.0, hint],
                )?;
            }
            return Ok(id);
        }

        let (resolution, path) = match (place.scheme, hint.as_deref()) {
            (Scheme::File, Some(path)) => ("mapped_hint", Some(path)),
            (Scheme::File, None) => ("unresolved", None),
            _ => ("virtual", None),
        };
        let transaction = self.transaction.savepoint()?;
        let id = insert_book(&transaction, resolution, path)?;
        transaction.execute(
            "INSERT INTO book_origin (key, spelling, book_id) VALUES (?1, ?2, ?3)",
            params![place.key.0, spelling, id.0],
        )?;
        transaction.commit()?;
        Ok(id)
    }

    /// Loads the current memory within the write transaction.
    pub fn book(&self, id: BookId) -> Result<Option<Book>, StoreError> {
        read_book(&self.transaction, id)
    }

    /// Replaces the book's memory independently of history membership.
    pub fn set_memory(
        &mut self,
        id: BookId,
        memory: &ReadingMemory,
        remembered_at: Option<Timestamp>,
    ) -> Result<(), StoreError> {
        put_memory(&self.transaction, id, memory, remembered_at)
    }

    /// Sets or removes history membership without changing the book's memory.
    pub fn set_history(&mut self, id: BookId, access: Option<Timestamp>) -> Result<(), StoreError> {
        match access {
            Some(access) => {
                self.transaction.execute(
                    "INSERT INTO history (book_id, last_access) VALUES (?1, ?2)
                     ON CONFLICT (book_id) DO UPDATE SET last_access = excluded.last_access",
                    params![id.0, access.0],
                )?;
            }
            None => {
                self.transaction
                    .execute("DELETE FROM history WHERE book_id = ?1", [id.0])?;
            }
        }
        Ok(())
    }

    /// Whether the book has a bookmark, as seen within the write transaction.
    pub fn is_bookmarked(&self, id: BookId) -> Result<bool, StoreError> {
        is_bookmarked(&self.transaction, id)
    }

    /// The book's persisted `spread.shift` override within the write transaction.
    pub fn spread_shift(&self, id: BookId) -> Result<Option<bool>, StoreError> {
        read_spread_shift(&self.transaction, id)
    }

    /// Persists or clears the book's per-book `spread.shift` override
    /// independently of history membership or reading memory.
    pub fn set_spread_shift(
        &mut self,
        id: BookId,
        shifted: Option<bool>,
    ) -> Result<(), StoreError> {
        put_spread_shift(&self.transaction, id, shifted)
    }

    /// Sets or removes the book's bookmark without changing its memory or its
    /// history membership. Setting an existing bookmark keeps the time it was
    /// first made and every place it has in the bookmark tree; a new one is
    /// placed last at the root of the tree. Removing it removes every place
    /// and closes the gaps they leave.
    pub fn set_bookmark(&mut self, id: BookId, at: Option<Timestamp>) -> Result<(), StoreError> {
        match at {
            Some(at) => {
                if !is_bookmarked(&self.transaction, id)? {
                    self.add_bookmark(None, id, None, at)?;
                }
            }
            None => {
                let folders = trees::place_folders(&self.transaction, id)?;
                self.transaction
                    .execute("DELETE FROM bookmark WHERE book_id = ?1", [id.0])?;
                for folder in folders {
                    trees::BOOKMARKS.compact(&self.transaction, folder)?;
                }
            }
        }
        Ok(())
    }

    /// Applies a confirmed filesystem book path. If that path names another catalog book,
    /// that ID survives. The newest memory and newest history access win independently,
    /// the destination wins memory ties, and every imported alias follows the survivor. A bookmark on either book remains,
    /// and the survivor keeps the older of two bookmark times, every page mark
    /// of both and every place of both in the bookmark tree, except that a
    /// folder holding both keeps only the survivor's place.
    pub fn relink(&mut self, id: BookId, path: &Path) -> Result<BookId, StoreError> {
        let from = self.book(id)?.ok_or(StoreError::UnknownBook(id))?;
        if from.resolution == BookResolution::Virtual {
            return Err(StoreError::VirtualPath);
        }
        let path = native_path_key(path)?;
        let other = find_path(&self.transaction, &path)?.filter(|&other| other != id);
        let Some(other) = other else {
            self.transaction.execute(
                "UPDATE book SET resolution = 'native', mapped_path = ?2 WHERE id = ?1",
                params![id.0, path],
            )?;
            return Ok(id);
        };

        let to = self.book(other)?.ok_or(StoreError::UnknownBook(other))?;
        let transaction = self.transaction.savepoint()?;
        let from_wins_memory =
            from.memory.is_some() && (to.memory.is_none() || from.remembered_at > to.remembered_at);
        if let Some(memory) = &from.memory
            && from_wins_memory
        {
            put_memory(&transaction, other, memory, from.remembered_at)?;
        }
        if let Some(shifted) = from.spread_shift
            && (to.spread_shift.is_none() || from_wins_memory)
        {
            put_spread_shift(&transaction, other, Some(shifted))?;
        }
        transaction.execute(
            "INSERT INTO history (book_id, last_access)
             SELECT ?2, last_access FROM history WHERE book_id = ?1
             ON CONFLICT (book_id) DO UPDATE
             SET last_access = max(history.last_access, excluded.last_access)",
            params![id.0, other.0],
        )?;
        transaction.execute(
            "INSERT INTO bookmark (book_id, created_at)
             SELECT ?2, created_at FROM bookmark WHERE book_id = ?1
             ON CONFLICT (book_id) DO UPDATE
             SET created_at = min(bookmark.created_at, excluded.created_at)",
            params![id.0, other.0],
        )?;
        let held = trees::place_folders(&transaction, other)?;
        let shared: Vec<_> = trees::place_folders(&transaction, id)?
            .into_iter()
            .filter(|folder| held.contains(folder))
            .collect();
        for folder in &shared {
            transaction.execute(
                "DELETE FROM bookmark_node WHERE book_id = ?1 AND ifnull(parent_id, 0) = ?2",
                params![id.0, trees::level(*folder)],
            )?;
            trees::BOOKMARKS.compact(&transaction, *folder)?;
        }
        transaction.execute(
            "UPDATE bookmark_node SET book_id = ?2 WHERE book_id = ?1",
            params![id.0, other.0],
        )?;
        transaction.execute(
            "UPDATE page_mark SET book_id = ?2 WHERE book_id = ?1",
            params![id.0, other.0],
        )?;
        transaction.execute(
            "UPDATE book_origin SET book_id = ?2 WHERE book_id = ?1",
            params![id.0, other.0],
        )?;
        transaction.execute("DELETE FROM history WHERE book_id = ?1", [id.0])?;
        transaction.execute("DELETE FROM bookmark WHERE book_id = ?1", [id.0])?;
        transaction.execute("DELETE FROM book WHERE id = ?1", [id.0])?;
        transaction.commit()?;
        Ok(other)
    }
}

fn parse_origin(spelling: &str) -> Result<Location, StoreError> {
    Location::parse(spelling).ok_or(StoreError::EmptyOrigin)
}

fn absolute(path: &Path) -> Result<&Path, StoreError> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(StoreError::RelativePath(path.to_owned()))
    }
}

fn native_path_key(path: &Path) -> Result<String, StoreError> {
    encode_path(&normalize(absolute(path)?))
}

/// Whether `name` is one plain component of a path: not empty, `.` or
/// `..`, with no separator, root or drive.
pub(crate) fn is_file_name(name: &OsStr) -> bool {
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(only)), None) if only == name
    )
}

/// An absolute path with redundant separators and inner `.` components
/// removed, the form every confirmed native key takes.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    path.components().collect()
}

/// The stored form of a native path: its platform-tagged units as JSON.
pub(crate) fn encode_path(path: &Path) -> Result<String, StoreError> {
    Ok(serde_json::to_string(path.as_os_str())?)
}

/// Reads a path stored by [`encode_path`].
pub(crate) fn decode_path(text: &str) -> Result<PathBuf, StoreError> {
    Ok(serde_json::from_str::<OsString>(text)?.into())
}

fn find_origin(connection: &Connection, key: &LocatorKey) -> Result<Option<BookId>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT book_id FROM book_origin WHERE key = ?1",
            [&key.0],
            |row| row.get(0).map(BookId),
        )
        .optional()?)
}

fn find_path(connection: &Connection, path: &str) -> Result<Option<BookId>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT id FROM book WHERE resolution = 'native' AND mapped_path = ?1",
            [path],
            |row| row.get(0).map(BookId),
        )
        .optional()?)
}

fn is_bookmarked(connection: &Connection, id: BookId) -> Result<bool, StoreError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM bookmark WHERE book_id = ?1)",
        [id.0],
        |row| row.get(0),
    )?)
}

fn read_spread_shift(connection: &Connection, id: BookId) -> Result<Option<bool>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT spread_shift FROM book WHERE id = ?1",
            [id.0],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten()
        .map(|value| value != 0))
}

fn put_spread_shift(
    connection: &Connection,
    id: BookId,
    shifted: Option<bool>,
) -> Result<(), StoreError> {
    let encoded = shifted.map(i64::from);
    let changed = connection.execute(
        "UPDATE book SET spread_shift = ?2 WHERE id = ?1",
        params![id.0, encoded],
    )?;
    if changed == 0 {
        return Err(StoreError::UnknownBook(id));
    }
    Ok(())
}

fn insert_book(
    connection: &Connection,
    resolution: &str,
    path: Option<&str>,
) -> Result<BookId, StoreError> {
    connection.execute(
        "INSERT INTO book (resolution, mapped_path) VALUES (?1, ?2)",
        params![resolution, path],
    )?;
    Ok(BookId(connection.last_insert_rowid()))
}

/// The columns of one `book` row, before decoding.
struct BookFields {
    state: String,
    path: Option<String>,
    memory: Option<String>,
    remembered_at: Option<i64>,
    spread_shift: Option<i64>,
}

fn read_book(connection: &Connection, id: BookId) -> Result<Option<Book>, StoreError> {
    let fields = connection
        .query_row(
            "SELECT resolution, mapped_path, memory, remembered_at, spread_shift FROM book WHERE id = ?1",
            [id.0],
            |row| {
                Ok(BookFields {
                    state: row.get(0)?,
                    path: row.get(1)?,
                    memory: row.get(2)?,
                    remembered_at: row.get(3)?,
                    spread_shift: row.get(4)?,
                })
            },
        )
        .optional()?;
    fields
        .map(|fields| book_from_fields(id, fields))
        .transpose()
}

fn book_from_fields(id: BookId, fields: BookFields) -> Result<Book, StoreError> {
    let BookFields {
        state,
        path,
        memory,
        remembered_at,
        spread_shift,
    } = fields;
    let resolution = match (state.as_str(), path) {
        ("unresolved", None) => BookResolution::Unresolved,
        ("virtual", None) => BookResolution::Virtual,
        ("mapped_hint" | "native", Some(path)) => BookResolution::Mapped {
            path: decode_path(&path)?,
            confirmed: state == "native",
        },
        _ => return Err(rusqlite::Error::InvalidQuery.into()),
    };
    Ok(Book {
        id,
        resolution,
        memory: memory.as_deref().map(serde_json::from_str).transpose()?,
        remembered_at: remembered_at.map(Timestamp),
        spread_shift: spread_shift.map(|value| value != 0),
    })
}

fn put_memory(
    connection: &Connection,
    id: BookId,
    memory: &ReadingMemory,
    remembered_at: Option<Timestamp>,
) -> Result<(), StoreError> {
    let scale = memory.setting.base_scale;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(StoreError::BaseScale);
    }
    let changed = connection.execute(
        "UPDATE book SET memory = ?2, remembered_at = ?3 WHERE id = ?1",
        params![
            id.0,
            serde_json::to_string(memory)?,
            remembered_at.map(|time| time.0)
        ],
    )?;
    if changed == 0 {
        return Err(StoreError::UnknownBook(id));
    }
    Ok(())
}
