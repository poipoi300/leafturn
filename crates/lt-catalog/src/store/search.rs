//! Library search: one query over history, bookmarks and their folders,
//! quick access, folder settings and playlists.
//!
//! A query splits into words at whitespace. A record matches when every
//! word occurs in its title or its detail, ignoring case, with `\` and `/`
//! matching each other. Results rank by [`MatchQuality`], then by
//! [`SearchKind`], then most recent first, then by title and record ID, so
//! the same query over the same library lists the same results in the same
//! order.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use rusqlite::{Connection, Row};

use super::{
    BookId, BookmarkNodeId, Catalog, EntryId, LocationId, PlaylistId, QuickAccessNodeId,
    StoreError, decode_path,
    locations::{PlaceFields, place_columns},
};
use crate::{library::Timestamp, playlist::loose_file_name};

/// What a result is. Results of one quality rank in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SearchKind {
    /// A book in history.
    History,
    /// A place of a bookmarked book in the bookmark tree.
    Bookmark,
    /// A bookmark folder.
    BookmarkFolder,
    /// A quick-access entry or folder.
    QuickAccess,
    /// A folder with saved folder settings.
    Folder,
    /// A playlist.
    Playlist,
    /// An entry of a playlist.
    PlaylistEntry,
}

impl SearchKind {
    /// Every kind, in ranking order.
    pub const ALL: [Self; 7] = [
        Self::History,
        Self::Bookmark,
        Self::BookmarkFolder,
        Self::QuickAccess,
        Self::Folder,
        Self::Playlist,
        Self::PlaylistEntry,
    ];
}

/// The record a result names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SearchHit {
    /// A book's history membership.
    History(BookId),
    /// A place in the bookmark tree and the book it holds.
    Bookmark {
        /// The place.
        node: BookmarkNodeId,
        /// The bookmarked book.
        book: BookId,
    },
    /// A bookmark folder.
    BookmarkFolder(BookmarkNodeId),
    /// A quick-access entry or folder.
    QuickAccess(QuickAccessNodeId),
    /// The location whose folder settings matched.
    Folder(LocationId),
    /// A playlist.
    Playlist(PlaylistId),
    /// A playlist entry and its playlist.
    PlaylistEntry {
        /// The playlist.
        playlist: PlaylistId,
        /// The entry.
        entry: EntryId,
    },
}

impl SearchHit {
    /// What the result is.
    #[must_use]
    pub const fn kind(&self) -> SearchKind {
        match self {
            Self::History(_) => SearchKind::History,
            Self::Bookmark { .. } => SearchKind::Bookmark,
            Self::BookmarkFolder(_) => SearchKind::BookmarkFolder,
            Self::QuickAccess(_) => SearchKind::QuickAccess,
            Self::Folder(_) => SearchKind::Folder,
            Self::Playlist(_) => SearchKind::Playlist,
            Self::PlaylistEntry { .. } => SearchKind::PlaylistEntry,
        }
    }

    /// The row ID, unique among results of one kind.
    const fn row(&self) -> i64 {
        match self {
            Self::History(book) => book.get(),
            Self::Bookmark { node, .. } | Self::BookmarkFolder(node) => node.get(),
            Self::QuickAccess(node) => node.get(),
            Self::Folder(location) => location.get(),
            Self::Playlist(playlist) => playlist.get(),
            Self::PlaylistEntry { entry, .. } => entry.get(),
        }
    }
}

/// How well a record matched, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchQuality {
    /// The title is the query.
    Exact,
    /// The title starts with the query.
    Prefix,
    /// The title contains the query.
    Phrase,
    /// The title contains every word of the query.
    Words,
    /// Some word occurs only in the detail.
    Detail,
}

/// One search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResult {
    /// The record.
    pub hit: SearchHit,
    /// What a list shows first: the record's name, or its place's file name.
    pub title: String,
    /// Where it is: the place's path, or the folders that hold a folder.
    pub detail: String,
    /// How well it matched.
    pub quality: MatchQuality,
    /// A history book's last access, or when a bookmark place was made.
    pub recency: Option<Timestamp>,
}

/// What to search for, and in which kinds of record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    words: Vec<String>,
    phrase: String,
    kinds: BTreeSet<SearchKind>,
}

impl SearchQuery {
    /// Searches every kind of record for the words of `text`.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let words: Vec<String> = text.split_whitespace().map(fold).collect();
        Self {
            phrase: words.join(" "),
            words,
            kinds: SearchKind::ALL.into(),
        }
    }

    /// Searches only `kinds`.
    #[must_use]
    pub fn kinds(mut self, kinds: impl IntoIterator<Item = SearchKind>) -> Self {
        self.kinds = kinds.into_iter().collect();
        self
    }

    /// Whether the query has no words, and so matches nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    fn quality(&self, title: &str, detail: &str) -> Option<MatchQuality> {
        let (title, detail) = (fold(title), fold(detail));
        let in_title = |word: &String| title.contains(word.as_str());
        if !self
            .words
            .iter()
            .all(|word| in_title(word) || detail.contains(word.as_str()))
        {
            return None;
        }
        Some(if title == self.phrase {
            MatchQuality::Exact
        } else if title.starts_with(&self.phrase) {
            MatchQuality::Prefix
        } else if title.contains(&self.phrase) {
            MatchQuality::Phrase
        } else if self.words.iter().all(in_title) {
            MatchQuality::Words
        } else {
            MatchQuality::Detail
        })
    }
}

/// Lower-cases `text` and spells both path separators as `/`.
fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|character| if character == '\\' { '/' } else { character })
        .collect()
}

impl Catalog {
    /// Searches the library and ranks the results. A query with no words
    /// finds nothing.
    pub fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>, StoreError> {
        let mut matches = Matches {
            query,
            results: Vec::new(),
        };
        if query.is_empty() {
            return Ok(matches.results);
        }
        let connection = &self.connection;
        for kind in &query.kinds {
            match kind {
                SearchKind::History => history(connection, &mut matches)?,
                SearchKind::Bookmark => bookmarks(connection, &mut matches)?,
                SearchKind::BookmarkFolder => bookmark_folders(connection, &mut matches)?,
                SearchKind::QuickAccess => quick_access(connection, &mut matches)?,
                SearchKind::Folder => folders(connection, &mut matches)?,
                SearchKind::Playlist => playlists(connection, &mut matches)?,
                SearchKind::PlaylistEntry => playlist_entries(connection, &mut matches)?,
            }
        }
        let mut results = matches.results;
        results.sort_by_cached_key(|result| {
            (
                result.quality,
                result.hit.kind(),
                Reverse(result.recency),
                fold(&result.title),
                result.title.clone(),
                result.hit.row(),
            )
        });
        Ok(results)
    }
}

/// The results found so far.
struct Matches<'q> {
    query: &'q SearchQuery,
    results: Vec<SearchResult>,
}

impl Matches<'_> {
    fn offer(&mut self, hit: SearchHit, title: String, detail: String, recency: Option<Timestamp>) {
        if let Some(quality) = self.query.quality(&title, &detail) {
            self.results.push(SearchResult {
                hit,
                title,
                detail,
                quality,
                recency,
            });
        }
    }
}

/// The columns [`book_text`] reads for a `book` table aliased as `b`.
const BOOK_TEXT: &str = "b.mapped_path,
    (SELECT spelling FROM book_origin WHERE book_id = b.id ORDER BY key LIMIT 1)";

/// A book's native path, or else its first imported spelling.
fn book_text(row: &Row<'_>, first: usize) -> Result<String, StoreError> {
    Ok(match row.get::<_, Option<String>>(first)? {
        Some(path) => decode_path(&path)?.to_string_lossy().into_owned(),
        None => row.get::<_, Option<String>>(first + 1)?.unwrap_or_default(),
    })
}

fn place_text(row: &Row<'_>, first: usize) -> Result<String, StoreError> {
    Ok(PlaceFields::read(row, first)?.decode()?.text())
}

/// The name a record shows: its own, or the file name of its place.
fn title(name: Option<String>, text: &str) -> String {
    name.unwrap_or_else(|| loose_file_name(text).to_owned())
}

fn history(connection: &Connection, matches: &mut Matches<'_>) -> Result<(), StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT h.book_id, h.last_access, {BOOK_TEXT}
         FROM history h JOIN book b ON b.id = h.book_id"
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let text = book_text(row, 2)?;
        matches.offer(
            SearchHit::History(BookId::new(row.get(0)?)),
            title(None, &text),
            text,
            Some(Timestamp(row.get(1)?)),
        );
    }
    Ok(())
}

fn bookmarks(connection: &Connection, matches: &mut Matches<'_>) -> Result<(), StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT n.id, n.book_id, n.name, n.entry_time, {BOOK_TEXT}
         FROM bookmark_node n JOIN book b ON b.id = n.book_id"
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let text = book_text(row, 4)?;
        matches.offer(
            SearchHit::Bookmark {
                node: BookmarkNodeId::new(row.get(0)?),
                book: BookId::new(row.get(1)?),
            },
            title(row.get(2)?, &text),
            text,
            row.get::<_, Option<i64>>(3)?.map(Timestamp),
        );
    }
    Ok(())
}

fn bookmark_folders(connection: &Connection, matches: &mut Matches<'_>) -> Result<(), StoreError> {
    let folders = Folders::read(connection, "bookmark_node", "book_id")?;
    for (&id, (parent, name)) in &folders.by_id {
        matches.offer(
            SearchHit::BookmarkFolder(BookmarkNodeId::new(id)),
            name.clone(),
            folders.path(*parent)?,
            None,
        );
    }
    Ok(())
}

fn quick_access(connection: &Connection, matches: &mut Matches<'_>) -> Result<(), StoreError> {
    let folders = Folders::read(connection, "quick_access_node", "location_id")?;
    for (&id, (parent, name)) in &folders.by_id {
        matches.offer(
            SearchHit::QuickAccess(QuickAccessNodeId::new(id)),
            name.clone(),
            folders.path(*parent)?,
            None,
        );
    }
    let mut statement = connection.prepare(&format!(
        "SELECT q.id, q.name, {} FROM quick_access_node q JOIN location l ON l.id = q.location_id",
        place_columns("l")
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let text = place_text(row, 2)?;
        matches.offer(
            SearchHit::QuickAccess(QuickAccessNodeId::new(row.get(0)?)),
            title(row.get(1)?, &text),
            text,
            None,
        );
    }
    Ok(())
}

fn folders(connection: &Connection, matches: &mut Matches<'_>) -> Result<(), StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {} FROM folder_config f JOIN location l ON l.id = f.location_id",
        place_columns("l")
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let place = PlaceFields::read(row, 0)?.decode()?;
        let text = place.text();
        matches.offer(SearchHit::Folder(place.id), title(None, &text), text, None);
    }
    Ok(())
}

fn playlists(connection: &Connection, matches: &mut Matches<'_>) -> Result<(), StoreError> {
    let mut statement = connection.prepare("SELECT id, file_name FROM playlist")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let file_name: String = row.get(1)?;
        // NeeView lists a playlist by its file name without the extension.
        let name = file_name
            .rfind('.')
            .map_or(file_name.as_str(), |dot| &file_name[..dot]);
        matches.offer(
            SearchHit::Playlist(PlaylistId::new(row.get(0)?)),
            name.to_owned(),
            file_name.clone(),
            None,
        );
    }
    Ok(())
}

fn playlist_entries(connection: &Connection, matches: &mut Matches<'_>) -> Result<(), StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT e.id, e.playlist_id, e.name, {}
         FROM playlist_entry e JOIN location l ON l.id = e.location_id",
        place_columns("l")
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let text = place_text(row, 3)?;
        matches.offer(
            SearchHit::PlaylistEntry {
                playlist: PlaylistId::new(row.get(1)?),
                entry: EntryId::new(row.get(0)?),
            },
            title(row.get(2)?, &text),
            text,
            None,
        );
    }
    Ok(())
}

/// The folders of one tree, by ID, with their parent and name.
struct Folders {
    table: &'static str,
    by_id: BTreeMap<i64, (Option<i64>, String)>,
}

impl Folders {
    /// Reads the rows of `table` whose `leaf` column is null.
    fn read(connection: &Connection, table: &'static str, leaf: &str) -> Result<Self, StoreError> {
        let mut statement = connection.prepare(&format!(
            "SELECT id, parent_id, name FROM {table} WHERE {leaf} IS NULL"
        ))?;
        let by_id = statement
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self { table, by_id })
    }

    /// The names of the folders from the root down to `parent`, joined by
    /// `/`; empty at the root.
    fn path(&self, parent: Option<i64>) -> Result<String, StoreError> {
        let mut names = Vec::new();
        let mut next = parent;
        while let Some(id) = next {
            let corrupt = |detail: String| StoreError::Corrupt {
                table: self.table,
                detail,
            };
            if names.len() == self.by_id.len() {
                return Err(corrupt(format!("folder {id} is its own ancestor")));
            }
            let (parent, name) = self
                .by_id
                .get(&id)
                .ok_or_else(|| corrupt(format!("folder {id} is missing")))?;
            names.push(name.as_str());
            next = *parent;
        }
        names.reverse();
        Ok(names.join("/"))
    }
}
