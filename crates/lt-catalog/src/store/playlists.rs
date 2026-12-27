//! Playlists in the library: named lists of entries that may repeat a
//! target, the page marks that pin entries to exact page occurrences, and
//! the `.nvpls` files they load from and export to.
//!
//! An entry is addressed by its ID and position, never by its target, so a
//! repeated page has neighbours of its own. Entries that show the same page
//! share a [`DecodeIdentity`] and so one decode.

use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
};

use lt_core::locator::{ContainerStep, PageLocator, PageSelector, Resolution};
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    BookId, BookResolution, Catalog, LocationId, Place, StoreError, Writer,
    codec::StoredLocator,
    is_file_name,
    locations::{Hint, PlaceFields, place_columns},
    read_book,
    trees::position_of,
};
use crate::{
    library::Timestamp,
    neeview_location::{Location, Root, Scheme},
    playlist::{
        Direction, EXTENSION, PlaylistFile, PlaylistFileItem, SliderMarks, loose_file_name,
    },
    resume::{NameMatches, OpenedPages},
};

/// A playlist's catalog identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlaylistId(i64);

impl PlaylistId {
    /// The allocated row ID, for keying views.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    pub(crate) const fn new(id: i64) -> Self {
        Self(id)
    }
}

/// A playlist entry's catalog identity, kept when the entry moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryId(i64);

impl EntryId {
    /// The allocated row ID, for keying views.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// Reconstructs the identity carried by a view. The row may be gone.
    #[must_use]
    pub const fn new(id: i64) -> Self {
        Self(id)
    }
}

/// A playlist and how many entries it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistSummary {
    /// Catalog identity.
    pub id: PlaylistId,
    /// The NeeView file name, such as `Default.nvpls`.
    pub file_name: String,
    /// Number of entries, repeats included.
    pub entries: usize,
}

/// One entry of a playlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistEntry {
    /// Catalog identity.
    pub id: EntryId,
    /// Order in the playlist, from 0.
    pub position: usize,
    /// Where the entry points.
    pub place: Place,
    /// User-given name; `None` shows the file name.
    pub name: Option<String>,
    /// NeeView found the target missing.
    pub unlinked: bool,
    /// The page occurrence the entry resolved to, if it has.
    pub mark: Option<PageMark>,
}

/// An entry pinned to one page occurrence of a catalog book. The page
/// slider draws these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageMark {
    /// The book. A relink retargets the mark with the book.
    pub book: BookId,
    /// The exact page occurrence and its evidence.
    pub locator: PageLocator,
    /// When the entry was pinned.
    pub marked_at: Timestamp,
}

/// What decodes an entry's image. Entries with equal identities show the
/// same image, so the reader decodes it once for all of them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DecodeIdentity {
    /// An entry pinned to a page occurrence, including its duplicate
    /// ordinal among members of the same name.
    Page {
        /// The book.
        book: BookId,
        /// The occurrence within it.
        selector: PageSelector,
    },
    /// An entry known only by where it points.
    Place(LocationId),
}

impl PlaylistEntry {
    /// What decodes this entry's image.
    #[must_use]
    pub fn decode_identity(&self) -> DecodeIdentity {
        match &self.mark {
            Some(mark) => DecodeIdentity::Page {
                book: mark.book,
                selector: mark.locator.occurrence.selector.clone(),
            },
            None => DecodeIdentity::Place(self.place.id),
        }
    }
}

/// An entry to insert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEntry {
    /// Where it points.
    pub location: LocationId,
    /// User-given name.
    pub name: Option<String>,
    /// Whether the target is known to be missing.
    pub unlinked: bool,
}

/// What `TogglePlaylistItem` asks of the current page, as its `ToggleMode`
/// says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageChange {
    /// Remove the page's first entry if it has one, else add it.
    Toggle,
    /// Add the page unless it already has an entry, as NeeView's `Add`
    /// returns the existing item.
    On,
    /// Remove the page's first entry, if it has one.
    Off,
}

/// The entries of a playlist the reader placed in a book, as a change to
/// one page sees them: the reader's view decides which entries are the
/// page's, so a toggle acts on the marks the reader draws.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageEntries {
    /// The entries the reader draws on the page, which it may have followed
    /// there by their evidence after the page was renamed or moved.
    pub here: Vec<EntryId>,
    /// The entries the reader read for the book and drew on another page or
    /// not at all. One still pinned to this page's name is not the page's:
    /// its page moved away, or its content changed.
    pub elsewhere: Vec<EntryId>,
}

/// What a [`Writer::change_page`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageToggle {
    /// The entry removed from the page.
    pub removed: Option<EntryId>,
    /// The page's entries afterwards, by position: the one appended for it,
    /// or those it kept.
    pub entries: Vec<EntryId>,
}

impl PageToggle {
    /// Whether the page is in the playlist afterwards, as it still is when
    /// it was there twice.
    #[must_use]
    pub fn marked(&self) -> bool {
        !self.entries.is_empty()
    }
}

/// The entries of `playlist` pinned to pages of `book`, by position, each
/// with the page it was pinned to.
fn page_marks(
    connection: &Connection,
    playlist: PlaylistId,
    book: BookId,
) -> Result<Vec<(EntryId, PageLocator)>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT e.id, m.locator FROM playlist_entry e JOIN page_mark m ON m.entry_id = e.id
         WHERE e.playlist_id = ?1 AND m.book_id = ?2 ORDER BY e.position",
    )?;
    let rows = statement
        .query_map(params![playlist.0, book.get()], |row| {
            Ok((EntryId(row.get(0)?), row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(entry, locator)| {
            let StoredLocator(locator) = serde_json::from_str(&locator)?;
            Ok((entry, locator))
        })
        .collect()
}

/// The pages of an open book, as the reader can name them for marking.
pub trait MarkablePages: OpenedPages {
    /// The durable locator of the page at `index` in the opened order.
    fn locator(&self, index: usize) -> PageLocator;
}

/// Fails unless `file_name` is one `.nvpls` file name with a name before
/// the extension.
fn playlist_name(file_name: &str) -> Result<&str, StoreError> {
    let refuse = || StoreError::PlaylistName(file_name.to_owned());
    let stem_length = file_name
        .len()
        .checked_sub(EXTENSION.len())
        .filter(|&length| file_name.is_char_boundary(length))
        .ok_or_else(refuse)?;
    let (stem, extension) = file_name.split_at(stem_length);
    let separator = |character: char| matches!(character, '/' | '\\' | '\0');
    if !extension.eq_ignore_ascii_case(EXTENSION)
        || stem.trim().is_empty()
        || file_name.contains(separator)
    {
        return Err(refuse());
    }
    Ok(file_name)
}

/// The native path an entry for `locator` shows: the book itself for a
/// loose page, the file below a folder book, or the archive's path
/// continued by its nested container and member names. In member names,
/// `/` and `\\` both separate and
/// empty parts are skipped. A name that would leave the book, by `..`, a
/// root or a drive, or that names nothing, is refused.
pub(crate) fn page_place(locator: &PageLocator) -> Result<PathBuf, StoreError> {
    let selector = &locator.occurrence.selector;
    let mut path = locator.root.path.clone();
    let valid = match selector {
        PageSelector::Loose => true,
        PageSelector::File(relative) => append_place_parts(&mut path, file_parts(relative)),
        PageSelector::Member { raw_name, .. } => {
            append_place_parts(&mut path, member_parts(raw_name))
        }
        PageSelector::Nested {
            containers,
            raw_name,
            ..
        } => {
            !containers.is_empty()
                && containers.iter().all(|step| match step {
                    ContainerStep::File(relative) => {
                        append_place_parts(&mut path, file_parts(relative))
                    }
                    ContainerStep::Member { raw_name, .. } => {
                        append_place_parts(&mut path, member_parts(raw_name))
                    }
                })
                && append_place_parts(&mut path, member_parts(raw_name))
        }
    };
    if !valid {
        let name = match selector {
            PageSelector::Member { raw_name, .. } => String::from_utf8_lossy(raw_name).into_owned(),
            other => format!("{other:?}"),
        };
        return Err(StoreError::PageName(name));
    }
    Ok(path)
}

fn append_place_parts(path: &mut PathBuf, parts: impl Iterator<Item = OsString>) -> bool {
    let mut parts = parts.peekable();
    parts.peek().is_some()
        && parts.all(|part| {
            if !is_file_name(&part) {
                return false;
            }
            path.push(part);
            true
        })
}

fn file_parts(relative: &Path) -> impl Iterator<Item = OsString> {
    relative
        .components()
        .map(|part| part.as_os_str().to_owned())
}

fn member_parts(raw_name: &[u8]) -> impl Iterator<Item = OsString> {
    raw_name
        .split(|byte| matches!(byte, b'/' | b'\\'))
        .filter(|part| !part.is_empty() && *part != b".")
        .map(member_part)
}

#[cfg(unix)]
fn member_part(raw: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStrExt as _;

    std::ffi::OsStr::from_bytes(raw).to_owned()
}

#[cfg(not(unix))]
fn member_part(raw: &[u8]) -> OsString {
    String::from_utf8_lossy(raw).into_owned().into()
}

/// The part of `path` after `prefix`, as a NeeView entry name.
fn entry_name_below(path: &Path, prefix: &Path) -> Option<String> {
    let relative = path.strip_prefix(prefix).ok()?;
    let parts: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    (!parts.is_empty()).then(|| parts.join("\\"))
}

fn entry_columns() -> String {
    format!(
        "e.id, e.position, e.name, e.unlinked, m.book_id, m.locator, m.marked_at, {}",
        place_columns("l")
    )
}

const ENTRY_JOINS: &str = "FROM playlist_entry e
     JOIN location l ON l.id = e.location_id
     LEFT JOIN page_mark m ON m.entry_id = e.id";

fn entry_from_row(row: &rusqlite::Row<'_>) -> Result<PlaylistEntry, StoreError> {
    let mark = match (
        row.get::<_, Option<i64>>(4)?,
        row.get::<_, Option<String>>(5)?,
        row.get::<_, Option<i64>>(6)?,
    ) {
        (Some(book), Some(locator), Some(marked_at)) => Some(PageMark {
            book: BookId(book),
            locator: serde_json::from_str::<StoredLocator>(&locator)?.0,
            marked_at: Timestamp(marked_at),
        }),
        _ => None,
    };
    Ok(PlaylistEntry {
        id: EntryId(row.get(0)?),
        position: position_of(row.get(1)?, "playlist_entry")?,
        name: row.get(2)?,
        unlinked: row.get(3)?,
        mark,
        place: PlaceFields::read(row, 7)?.decode()?,
    })
}

fn read_entries(
    connection: &Connection,
    playlist: PlaylistId,
) -> Result<Vec<PlaylistEntry>, StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {} {ENTRY_JOINS} WHERE e.playlist_id = ?1 ORDER BY e.position",
        entry_columns()
    ))?;
    let mut rows = statement.query([playlist.0])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        entries.push(entry_from_row(row)?);
    }
    Ok(entries)
}

fn read_entry(
    connection: &Connection,
    entry: EntryId,
) -> Result<Option<PlaylistEntry>, StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {} {ENTRY_JOINS} WHERE e.id = ?1",
        entry_columns()
    ))?;
    let mut rows = statement.query([entry.0])?;
    rows.next()?.map(entry_from_row).transpose()
}

fn entry_owner(connection: &Connection, entry: EntryId) -> Result<(PlaylistId, i64), StoreError> {
    connection
        .query_row(
            "SELECT playlist_id, position FROM playlist_entry WHERE id = ?1",
            [entry.0],
            |row| Ok((PlaylistId(row.get(0)?), row.get(1)?)),
        )
        .optional()?
        .ok_or(StoreError::UnknownEntry(entry))
}

fn require_playlist(connection: &Connection, playlist: PlaylistId) -> Result<(), StoreError> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM playlist WHERE id = ?1)",
        [playlist.0],
        |row| row.get(0),
    )?;
    if exists {
        Ok(())
    } else {
        Err(StoreError::UnknownPlaylist(playlist))
    }
}

fn entry_ids(connection: &Connection, playlist: PlaylistId) -> Result<Vec<i64>, StoreError> {
    let mut statement = connection
        .prepare("SELECT id FROM playlist_entry WHERE playlist_id = ?1 ORDER BY position")?;
    let ids = statement
        .query_map([playlist.0], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// Gives the entries of `playlist` the positions 0, 1, … in the order of
/// `ordered`, keeping positions unique at every step.
fn renumber(
    connection: &Connection,
    playlist: PlaylistId,
    ordered: &[i64],
) -> Result<(), StoreError> {
    let spare = spare_position(connection, playlist)?;
    connection.execute(
        "UPDATE playlist_entry SET position = position + ?2 WHERE playlist_id = ?1",
        params![playlist.0, spare],
    )?;
    let mut update = connection.prepare("UPDATE playlist_entry SET position = ?2 WHERE id = ?1")?;
    for (position, id) in (0_i64..).zip(ordered) {
        update.execute(params![id, position])?;
    }
    Ok(())
}

pub(super) fn spare_position(
    connection: &Connection,
    playlist: PlaylistId,
) -> Result<i64, StoreError> {
    Ok(connection.query_row(
        "SELECT ifnull(max(position) + 1, 0) FROM playlist_entry WHERE playlist_id = ?1",
        [playlist.0],
        |row| row.get(0),
    )?)
}

pub(super) fn compact(connection: &Connection, playlist: PlaylistId) -> Result<(), StoreError> {
    let ids = entry_ids(connection, playlist)?;
    renumber(connection, playlist, &ids)
}

pub(super) fn find_playlist(
    connection: &Connection,
    file_name: &str,
) -> Result<Option<PlaylistId>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT id FROM playlist WHERE file_name = ?1",
            [file_name],
            |row| row.get(0).map(PlaylistId),
        )
        .optional()?)
}

pub(super) fn insert_playlist(
    connection: &Connection,
    file_name: &str,
) -> Result<PlaylistId, StoreError> {
    if find_playlist(connection, file_name)?.is_some() {
        return Err(StoreError::PlaylistExists(file_name.to_owned()));
    }
    connection.execute(
        "INSERT INTO playlist (file_name) VALUES (?1)",
        [playlist_name(file_name)?],
    )?;
    Ok(PlaylistId(connection.last_insert_rowid()))
}

/// Appends one entry and returns its row ID.
pub(super) fn append_entry(
    connection: &Connection,
    playlist: PlaylistId,
    entry: &NewEntry,
) -> Result<i64, StoreError> {
    let position = spare_position(connection, playlist)?;
    connection.execute(
        "INSERT INTO playlist_entry (playlist_id, position, location_id, name, unlinked)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            playlist.0,
            position,
            entry.location.get(),
            entry.name,
            entry.unlinked
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

impl Catalog {
    /// Every playlist, by file name.
    pub fn playlists(&self) -> Result<Vec<PlaylistSummary>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT p.id, p.file_name, count(e.id) FROM playlist p
             LEFT JOIN playlist_entry e ON e.playlist_id = p.id
             GROUP BY p.id ORDER BY p.file_name, p.id",
        )?;
        let mut rows = statement.query([])?;
        let mut playlists = Vec::new();
        while let Some(row) = rows.next()? {
            playlists.push(PlaylistSummary {
                id: PlaylistId(row.get(0)?),
                file_name: row.get(1)?,
                entries: position_of(row.get(2)?, "playlist")?,
            });
        }
        Ok(playlists)
    }

    /// The playlist with this file name.
    pub fn find_playlist(&self, file_name: &str) -> Result<Option<PlaylistId>, StoreError> {
        find_playlist(&self.connection, file_name)
    }

    /// A playlist's entries in order.
    pub fn playlist_entries(&self, playlist: PlaylistId) -> Result<Vec<PlaylistEntry>, StoreError> {
        require_playlist(&self.connection, playlist)?;
        read_entries(&self.connection, playlist)
    }

    /// One entry.
    pub fn playlist_entry(&self, entry: EntryId) -> Result<Option<PlaylistEntry>, StoreError> {
        read_entry(&self.connection, entry)
    }

    /// The entry next to `entry` in its playlist, as `NextPlaylistItem` and
    /// `PrevPlaylistItem` move: by position, so a repeated target moves on
    /// from where this entry stands. `None` at either end.
    pub fn playlist_neighbour(
        &self,
        entry: EntryId,
        direction: Direction,
    ) -> Result<Option<PlaylistEntry>, StoreError> {
        let (playlist, position) = entry_owner(&self.connection, entry)?;
        let next = match direction {
            Direction::Forward => position + 1,
            Direction::Backward if position == 0 => return Ok(None),
            Direction::Backward => position - 1,
        };
        let neighbour: Option<i64> = self
            .connection
            .query_row(
                "SELECT id FROM playlist_entry WHERE playlist_id = ?1 AND position = ?2",
                params![playlist.0, next],
                |row| row.get(0),
            )
            .optional()?;
        neighbour
            .map(|id| read_entry(&self.connection, EntryId(id)))
            .transpose()
            .map(Option::flatten)
    }

    /// The playlist as a NeeView 2.0.1 file. A native path that is not
    /// Unicode has no JSON spelling and is refused.
    pub fn export_playlist(&self, playlist: PlaylistId) -> Result<PlaylistFile, StoreError> {
        let items = self
            .playlist_entries(playlist)?
            .into_iter()
            .map(|entry| {
                let path = match (&entry.place.spelling, entry.place.native_path()) {
                    (Some(spelling), _) => spelling.clone(),
                    (None, Some(path)) => path
                        .to_str()
                        .ok_or_else(|| StoreError::NotUnicode(path.to_owned()))?
                        .to_owned(),
                    (None, None) => {
                        return Err(StoreError::Corrupt {
                            table: "location",
                            detail: "a native place without a path".into(),
                        });
                    }
                };
                // NeeView's save names every item, by its file name when
                // the user gave none.
                let name = entry
                    .name
                    .unwrap_or_else(|| loose_file_name(&path).to_owned());
                Ok(PlaylistFileItem {
                    path,
                    name: Some(name),
                    invalid: entry.unlinked,
                })
            })
            .collect::<Result<_, StoreError>>()?;
        Ok(PlaylistFile::new(items))
    }

    /// The entries of `playlist` pinned to pages of `book`, by position,
    /// each with the page it was pinned to.
    pub fn page_marks(
        &self,
        playlist: PlaylistId,
        book: BookId,
    ) -> Result<Vec<(EntryId, PageLocator)>, StoreError> {
        page_marks(&self.connection, playlist, book)
    }

    /// The marks `playlist` draws on the page slider of `book`, open as
    /// `pages`: every entry pinned to a page of this book that the reader
    /// can still verify. A page that moved within the book is followed by
    /// its evidence; one that is missing, changed or ambiguous is not drawn.
    pub fn slider_marks(
        &self,
        playlist: PlaylistId,
        book: BookId,
        pages: &impl OpenedPages,
    ) -> Result<SliderMarks, StoreError> {
        let ordinals: Vec<usize> = self
            .page_marks(playlist, book)?
            .iter()
            .filter_map(|(_, locator)| match pages.resolve(locator) {
                Resolution::Exact(index) | Resolution::Recovered(index) => Some(index),
                Resolution::Missing | Resolution::Changed | Resolution::Ambiguous => None,
            })
            .collect();
        Ok(SliderMarks::new(pages.count(), ordinals))
    }
}

impl Writer<'_> {
    /// Creates an empty playlist.
    pub fn create_playlist(&mut self, file_name: &str) -> Result<PlaylistId, StoreError> {
        insert_playlist(&self.transaction, file_name)
    }

    /// Gives a playlist another file name.
    pub fn rename_playlist(
        &mut self,
        playlist: PlaylistId,
        file_name: &str,
    ) -> Result<(), StoreError> {
        require_playlist(&self.transaction, playlist)?;
        if find_playlist(&self.transaction, file_name)?.is_some_and(|other| other != playlist) {
            return Err(StoreError::PlaylistExists(file_name.to_owned()));
        }
        self.transaction.execute(
            "UPDATE playlist SET file_name = ?2 WHERE id = ?1",
            params![playlist.0, playlist_name(file_name)?],
        )?;
        Ok(())
    }

    /// Deletes a playlist with its entries and their page marks.
    pub fn delete_playlist(&mut self, playlist: PlaylistId) -> Result<(), StoreError> {
        require_playlist(&self.transaction, playlist)?;
        self.transaction
            .execute("DELETE FROM playlist WHERE id = ?1", [playlist.0])?;
        Ok(())
    }

    /// Inserts entries at `position`, or last, in the order given. A target
    /// may repeat, within `entries` or with entries already there.
    pub fn insert_entries(
        &mut self,
        playlist: PlaylistId,
        position: Option<usize>,
        entries: &[NewEntry],
    ) -> Result<Vec<EntryId>, StoreError> {
        require_playlist(&self.transaction, playlist)?;
        let mut order = entry_ids(&self.transaction, playlist)?;
        let at = position.map_or(order.len(), |at| at.min(order.len()));
        for entry in entries {
            if self.location(entry.location)?.is_none() {
                return Err(StoreError::UnknownLocation(entry.location));
            }
        }
        let mut inserted = Vec::with_capacity(entries.len());
        for entry in entries {
            inserted.push(append_entry(&self.transaction, playlist, entry)?);
        }
        order.splice(at..at, inserted.iter().copied());
        renumber(&self.transaction, playlist, &order)?;
        Ok(inserted.into_iter().map(EntryId).collect())
    }

    /// Removes one entry; other entries with the same target stay.
    pub fn remove_entry(&mut self, entry: EntryId) -> Result<(), StoreError> {
        let (playlist, _) = entry_owner(&self.transaction, entry)?;
        self.transaction
            .execute("DELETE FROM playlist_entry WHERE id = ?1", [entry.0])?;
        compact(&self.transaction, playlist)
    }

    /// Moves one entry to `position`, clamped to the end.
    pub fn move_entry(&mut self, entry: EntryId, position: usize) -> Result<(), StoreError> {
        let (playlist, _) = entry_owner(&self.transaction, entry)?;
        let mut order = entry_ids(&self.transaction, playlist)?;
        order.retain(|&id| id != entry.0);
        order.insert(position.min(order.len()), entry.0);
        renumber(&self.transaction, playlist, &order)
    }

    /// Names an entry as `PlaylistSourceItem.Name` does: the name is
    /// trimmed, and a blank name or the target's own file name clears it.
    pub fn rename_entry(&mut self, entry: EntryId, name: Option<&str>) -> Result<(), StoreError> {
        let current =
            read_entry(&self.transaction, entry)?.ok_or(StoreError::UnknownEntry(entry))?;
        let text = current.place.text();
        let file_name = loose_file_name(&text);
        let name = name
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != file_name);
        self.transaction.execute(
            "UPDATE playlist_entry SET name = ?2 WHERE id = ?1",
            params![entry.0, name],
        )?;
        Ok(())
    }

    /// Marks an entry's target as missing or found.
    pub fn set_entry_unlinked(&mut self, entry: EntryId, unlinked: bool) -> Result<(), StoreError> {
        entry_owner(&self.transaction, entry)?;
        self.transaction.execute(
            "UPDATE playlist_entry SET unlinked = ?2 WHERE id = ?1",
            params![entry.0, unlinked],
        )?;
        Ok(())
    }

    /// Pins an entry to an exact page occurrence of `book`.
    pub fn set_page_mark(
        &mut self,
        entry: EntryId,
        book: BookId,
        locator: &PageLocator,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        entry_owner(&self.transaction, entry)?;
        if self.book(book)?.is_none() {
            return Err(StoreError::UnknownBook(book));
        }
        self.transaction.execute(
            "INSERT INTO page_mark (entry_id, book_id, locator, marked_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (entry_id) DO UPDATE SET book_id = excluded.book_id,
                 locator = excluded.locator, marked_at = excluded.marked_at",
            params![
                entry.0,
                book.get(),
                serde_json::to_string(&StoredLocator(locator.clone()))?,
                at.0
            ],
        )?;
        Ok(())
    }

    /// Unpins an entry, keeping it in its playlist.
    pub fn clear_page_mark(&mut self, entry: EntryId) -> Result<(), StoreError> {
        entry_owner(&self.transaction, entry)?;
        self.transaction
            .execute("DELETE FROM page_mark WHERE entry_id = ?1", [entry.0])?;
        Ok(())
    }

    /// `TogglePlaylistItem` on the page `locator` of `book`. If an entry of
    /// the playlist is pinned to that occurrence, the first such entry is
    /// removed, as NeeView removes the first entry it finds; otherwise an
    /// entry pinned to it is appended. Returns whether the page is still in
    /// the playlist afterwards, as it is when it was there twice.
    pub fn toggle_page(
        &mut self,
        playlist: PlaylistId,
        book: BookId,
        locator: &PageLocator,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        self.change_page(
            playlist,
            book,
            locator,
            &PageEntries::default(),
            PageChange::Toggle,
            at,
        )
        .map(|toggle| toggle.marked())
    }

    /// `TogglePlaylistItem` with its toggle mode on the page `locator` of
    /// `book`. The page's entries are those of `playlist` the reader draws
    /// there, and those pinned to that occurrence that the reader placed
    /// nowhere else, such as one another window added since it read the
    /// playlist. Removing takes the first of them by position; adding
    /// appends an entry pinned to the page. Entries of other playlists are
    /// left alone.
    pub fn change_page(
        &mut self,
        playlist: PlaylistId,
        book: BookId,
        locator: &PageLocator,
        placed: &PageEntries,
        change: PageChange,
        at: Timestamp,
    ) -> Result<PageToggle, StoreError> {
        require_playlist(&self.transaction, playlist)?;
        if self.book(book)?.is_none() {
            return Err(StoreError::UnknownBook(book));
        }
        let place = page_place(locator)?;
        let (here, elsewhere): (HashSet<_>, HashSet<_>) = (
            placed.here.iter().collect(),
            placed.elsewhere.iter().collect(),
        );
        let mut entries: Vec<EntryId> = page_marks(&self.transaction, playlist, book)?
            .into_iter()
            .filter(|(entry, pinned)| {
                here.contains(entry)
                    || (!elsewhere.contains(entry)
                        && pinned.occurrence.selector == locator.occurrence.selector)
            })
            .map(|(entry, _)| entry)
            .collect();
        let remove = match change {
            PageChange::Toggle | PageChange::Off if !entries.is_empty() => Some(entries.remove(0)),
            PageChange::Toggle | PageChange::Off | PageChange::On => None,
        };
        if let Some(first) = remove {
            self.remove_entry(first)?;
            return Ok(PageToggle {
                removed: Some(first),
                entries,
            });
        }
        if change == PageChange::Off || !entries.is_empty() {
            return Ok(PageToggle {
                removed: None,
                entries,
            });
        }
        let location = self.native_location(&place)?;
        let entry = NewEntry {
            location,
            name: None,
            unlinked: false,
        };
        let entry = EntryId(append_entry(&self.transaction, playlist, &entry)?);
        self.set_page_mark(entry, book, locator, at)?;
        Ok(PageToggle {
            removed: None,
            entries: vec![entry],
        })
    }

    /// The playlist named `file_name`, created empty if there is none, as
    /// NeeView creates its current playlist on first use.
    pub fn playlist_named(&mut self, file_name: &str) -> Result<PlaylistId, StoreError> {
        match find_playlist(&self.transaction, file_name)? {
            Some(playlist) => Ok(playlist),
            None => insert_playlist(&self.transaction, file_name),
        }
    }

    /// Creates the playlist `file_name`, or empties it, and fills it from a
    /// playlist file. A path with a NeeView drive or share root is a NeeView
    /// location, as an import makes it, on every platform; where such a
    /// path is absolute, on Windows, it is also the mapping hint of a
    /// location that has none. Any other absolute native path names a
    /// native place, and anything else is a NeeView location that waits to
    /// be resolved. A name equal to the entry's file name is the one shown
    /// anyway, so it is not kept.
    pub fn load_playlist(
        &mut self,
        file_name: &str,
        file: &PlaylistFile,
    ) -> Result<PlaylistId, StoreError> {
        let playlist = match find_playlist(&self.transaction, file_name)? {
            Some(playlist) => {
                self.transaction.execute(
                    "DELETE FROM playlist_entry WHERE playlist_id = ?1",
                    [playlist.0],
                )?;
                playlist
            }
            None => insert_playlist(&self.transaction, file_name)?,
        };
        let mut entries = Vec::with_capacity(file.items.len());
        for item in &file.items {
            let path = Path::new(&item.path);
            let neeview_root = Location::parse(&item.path).is_some_and(|location| {
                location.scheme == Scheme::File && location.root != Root::None
            });
            let location = if !neeview_root && path.is_absolute() {
                self.native_location(path)?
            } else {
                // On Windows a drive or share path also says where the entry
                // is here, unless an import's mapping or a resolver said so.
                self.hinted_location(&item.path, path.is_absolute().then_some(path), Hint::Fills)?
            };
            entries.push(NewEntry {
                location,
                name: item.given_name().map(str::to_owned),
                unlinked: item.invalid,
            });
        }
        self.insert_entries(playlist, None, &entries)?;
        Ok(playlist)
    }

    /// Pins the unpinned entries of `playlist` that lie in `book` to the
    /// pages of `pages`, as NeeView's markers take entries whose path starts
    /// with the book's. An entry is pinned only when exactly one page has
    /// its entry name; a name several pages share is left for the reader.
    /// Returns how many entries were pinned.
    pub fn resolve_page_marks(
        &mut self,
        playlist: PlaylistId,
        book: BookId,
        pages: &impl MarkablePages,
        at: Timestamp,
    ) -> Result<usize, StoreError> {
        require_playlist(&self.transaction, playlist)?;
        let stored = read_book(&self.transaction, book)?.ok_or(StoreError::UnknownBook(book))?;
        let book_path = match stored.resolution {
            BookResolution::Mapped { path, .. } => Some(path),
            BookResolution::Unresolved | BookResolution::Virtual => None,
        };
        let origins: Vec<String> = {
            let mut statement = self
                .transaction
                .prepare("SELECT key FROM book_origin WHERE book_id = ?1 ORDER BY key")?;
            statement
                .query_map([book.get()], |row| row.get(0))?
                .collect::<Result<_, _>>()?
        };
        let mut pinned = 0;
        for entry in read_entries(&self.transaction, playlist)? {
            if entry.mark.is_some() {
                continue;
            }
            let by_key = entry.place.key.as_ref().and_then(|key| {
                origins.iter().find_map(|origin| {
                    key.0
                        .strip_prefix(origin.as_str())
                        .and_then(|rest| {
                            // A drive root's key keeps its separator.
                            if origin.ends_with('\\') {
                                Some(rest)
                            } else {
                                rest.strip_prefix('\\')
                            }
                        })
                        .filter(|rest| !rest.is_empty())
                        .map(str::to_owned)
                })
            });
            let by_path = || {
                let path = entry.place.native_path()?;
                entry_name_below(path, book_path.as_deref()?)
            };
            let Some(name) = by_key.or_else(by_path) else {
                continue;
            };
            if let NameMatches::One(index) = pages.named(&name) {
                self.set_page_mark(entry.id, book, &pages.locator(index), at)?;
                pinned += 1;
            }
        }
        Ok(pinned)
    }
}
