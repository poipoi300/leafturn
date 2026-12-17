//! The two user-arranged trees: bookmarks and quick access.
//!
//! NeeView identifies tree nodes only by position, so the catalog allocates
//! its own node IDs and keeps an import key beside each imported node
//! (Spike F, identity item 5). Siblings are ordered by a dense position from
//! 0, with folders and leaves interleaved as NeeView interleaves them.

use rusqlite::{Connection, OptionalExtension, params};

use super::{BookId, Catalog, LocationId, StoreError, Writer, is_bookmarked};
use crate::library::Timestamp;

/// A bookmark tree node's catalog identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BookmarkNodeId(i64);

impl BookmarkNodeId {
    /// The allocated row ID, for keying views.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// Reconstructs an ID previously returned by the catalog.
    #[must_use]
    pub const fn new(id: i64) -> Self {
        Self(id)
    }
}

/// A quick-access tree node's catalog identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QuickAccessNodeId(i64);

impl QuickAccessNodeId {
    /// The allocated row ID, for keying views.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    pub(crate) const fn new(id: i64) -> Self {
        Self(id)
    }
}

/// One node of the bookmark tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkNode {
    /// Catalog identity.
    pub id: BookmarkNodeId,
    /// The folder holding the node; `None` at the root.
    pub parent: Option<BookmarkNodeId>,
    /// Order among its siblings, from 0.
    pub position: usize,
    /// What the node is.
    pub kind: BookmarkNodeKind,
}

/// What a bookmark tree node holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookmarkNodeKind {
    /// A folder.
    Folder {
        /// Its name, never blank.
        name: String,
        /// Label colour, as NeeView wrote it.
        color: Option<String>,
        /// When it was last added to.
        entry_time: Option<Timestamp>,
    },
    /// A place of a bookmarked book. A book can have places in several
    /// folders and shares one memory across all of them.
    Book {
        /// The book.
        book: BookId,
        /// User-given name; `None` shows the book's own name.
        name: Option<String>,
        /// When the place was made.
        entry_time: Option<Timestamp>,
        /// NeeView had marked the target as missing.
        unlinked: bool,
    },
}

/// One node of the quick-access tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickAccessNode {
    /// Catalog identity.
    pub id: QuickAccessNodeId,
    /// The folder holding the node; `None` at the root.
    pub parent: Option<QuickAccessNodeId>,
    /// Order among its siblings, from 0.
    pub position: usize,
    /// What the node is.
    pub kind: QuickAccessNodeKind,
}

/// What a quick-access tree node holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickAccessNodeKind {
    /// A folder.
    Folder {
        /// Its name, never blank.
        name: String,
    },
    /// A folder or saved query to go to.
    Entry {
        /// Where it goes.
        location: LocationId,
        /// User-given name.
        name: Option<String>,
        /// Search words stored with the entry.
        search: Option<String>,
    },
}

/// One of the tree tables and the column that makes a node a leaf.
#[derive(Clone, Copy)]
pub(super) struct Tree {
    pub(super) table: &'static str,
    leaf: &'static str,
}

pub(super) const BOOKMARKS: Tree = Tree {
    table: "bookmark_node",
    leaf: "book_id",
};

pub(super) const QUICK_ACCESS: Tree = Tree {
    table: "quick_access_node",
    leaf: "location_id",
};

impl Tree {
    /// Fails unless `node` exists.
    fn require(self, connection: &Connection, node: i64) -> Result<(), StoreError> {
        let exists: bool = connection.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {} WHERE id = ?1)", self.table),
            [node],
            |row| row.get(0),
        )?;
        if exists {
            Ok(())
        } else {
            Err(StoreError::UnknownNode(node))
        }
    }

    /// Fails unless `parent` is the root or an existing folder.
    fn require_folder(
        self,
        connection: &Connection,
        parent: Option<i64>,
    ) -> Result<(), StoreError> {
        let Some(parent) = parent else {
            return Ok(());
        };
        let leaf: Option<bool> = connection
            .query_row(
                &format!(
                    "SELECT {} IS NOT NULL FROM {} WHERE id = ?1",
                    self.leaf, self.table
                ),
                [parent],
                |row| row.get(0),
            )
            .optional()?;
        match leaf {
            None => Err(StoreError::UnknownNode(parent)),
            Some(true) => Err(StoreError::NotAFolder(parent)),
            Some(false) => Ok(()),
        }
    }

    /// The children of `parent` in order.
    pub(super) fn children(
        self,
        connection: &Connection,
        parent: Option<i64>,
    ) -> Result<Vec<i64>, StoreError> {
        let mut statement = connection.prepare(&format!(
            "SELECT id FROM {} WHERE ifnull(parent_id, 0) = ?1 ORDER BY position, id",
            self.table
        ))?;
        let children = statement
            .query_map([level(parent)], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(children)
    }

    /// A position above every sibling of `parent`, for a row about to be
    /// renumbered into place.
    pub(super) fn spare_position(
        self,
        connection: &Connection,
        parent: Option<i64>,
    ) -> Result<i64, StoreError> {
        Ok(connection.query_row(
            &format!(
                "SELECT ifnull(max(position) + 1, 0) FROM {} WHERE ifnull(parent_id, 0) = ?1",
                self.table
            ),
            [level(parent)],
            |row| row.get(0),
        )?)
    }

    /// Gives the children of `parent` the positions 0, 1, … in the order of
    /// `ordered`. The unique sibling order is kept at every step: rows first
    /// move above every position in use, then down into place.
    pub(super) fn renumber(
        self,
        connection: &Connection,
        parent: Option<i64>,
        ordered: &[i64],
    ) -> Result<(), StoreError> {
        let spare = self.spare_position(connection, parent)?;
        connection.execute(
            &format!(
                "UPDATE {} SET position = position + ?2 WHERE ifnull(parent_id, 0) = ?1",
                self.table
            ),
            params![level(parent), spare],
        )?;
        let mut update = connection.prepare(&format!(
            "UPDATE {} SET position = ?2 WHERE id = ?1",
            self.table
        ))?;
        for (position, id) in (0_i64..).zip(ordered) {
            update.execute(params![id, position])?;
        }
        Ok(())
    }

    /// Closes the gaps among the children of `parent`, keeping their order.
    pub(super) fn compact(
        self,
        connection: &Connection,
        parent: Option<i64>,
    ) -> Result<(), StoreError> {
        let children = self.children(connection, parent)?;
        self.renumber(connection, parent, &children)
    }

    /// Moves the just-inserted `node`, last among the children of `parent`,
    /// to `position`, or leaves it last.
    fn place(
        self,
        connection: &Connection,
        node: i64,
        parent: Option<i64>,
        position: Option<usize>,
    ) -> Result<(), StoreError> {
        let mut children = self.children(connection, parent)?;
        children.retain(|&child| child != node);
        let at = position.map_or(children.len(), |at| at.min(children.len()));
        children.insert(at, node);
        self.renumber(connection, parent, &children)
    }

    fn parent_of(self, connection: &Connection, node: i64) -> Result<Option<i64>, StoreError> {
        connection
            .query_row(
                &format!("SELECT parent_id FROM {} WHERE id = ?1", self.table),
                [node],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::UnknownNode(node))
    }

    /// Moves `node` under `parent` at `position`, clamped to the end.
    fn move_node(
        self,
        connection: &Connection,
        node: i64,
        parent: Option<i64>,
        position: usize,
    ) -> Result<(), StoreError> {
        let old_parent = self.parent_of(connection, node)?;
        self.require_folder(connection, parent)?;
        let mut ancestor = parent;
        while let Some(current) = ancestor {
            if current == node {
                return Err(StoreError::Cycle(node));
            }
            ancestor = self.parent_of(connection, current)?;
        }
        if old_parent != parent {
            let spare = self.spare_position(connection, parent)?;
            connection.execute(
                &format!(
                    "UPDATE {} SET parent_id = ?2, position = ?3 WHERE id = ?1",
                    self.table
                ),
                params![node, parent, spare],
            )?;
            self.compact(connection, old_parent)?;
        }
        self.place(connection, node, parent, Some(position))
    }

    /// Removes `node` and everything under it, closing the gap it leaves.
    fn remove(self, connection: &Connection, node: i64) -> Result<(), StoreError> {
        let parent = self.parent_of(connection, node)?;
        connection.execute(&format!("DELETE FROM {} WHERE id = ?1", self.table), [node])?;
        self.compact(connection, parent)
    }
}

/// The sibling group of `parent`: node IDs start at 1, so 0 is the root.
pub(super) fn level(parent: Option<i64>) -> i64 {
    parent.unwrap_or(0)
}

pub(super) fn folder_name(name: &str) -> Result<&str, StoreError> {
    if name.trim().is_empty() {
        Err(StoreError::BlankName)
    } else {
        Ok(name)
    }
}

/// What a book place carries besides its book and folder.
pub(super) struct BookPlace<'a> {
    pub(super) name: Option<&'a str>,
    pub(super) entry_time: Option<Timestamp>,
    pub(super) unlinked: bool,
}

/// Places `book` last in `parent`, creating its bookmark membership at
/// `created` if it has none, and returns the new node.
pub(super) fn insert_book_place(
    connection: &Connection,
    parent: Option<i64>,
    book: BookId,
    place: &BookPlace<'_>,
    created: Timestamp,
) -> Result<i64, StoreError> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM book WHERE id = ?1)",
        [book.0],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(StoreError::UnknownBook(book));
    }
    if !is_bookmarked(connection, book)? {
        connection.execute(
            "INSERT INTO bookmark (book_id, created_at) VALUES (?1, ?2)",
            params![book.0, created.0],
        )?;
    }
    let spare = BOOKMARKS.spare_position(connection, parent)?;
    connection.execute(
        "INSERT INTO bookmark_node (parent_id, position, book_id, name, entry_time, unlinked)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            parent,
            spare,
            book.0,
            place.name,
            place.entry_time.map(|at| at.0),
            place.unlinked
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

/// The folders holding a place of `book`, the root as `None`.
pub(super) fn place_folders(
    connection: &Connection,
    book: BookId,
) -> Result<Vec<Option<i64>>, StoreError> {
    let mut statement =
        connection.prepare("SELECT parent_id FROM bookmark_node WHERE book_id = ?1 ORDER BY id")?;
    let folders = statement
        .query_map([book.0], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(folders)
}

pub(super) fn position_of(value: i64, table: &'static str) -> Result<usize, StoreError> {
    usize::try_from(value).map_err(|_| StoreError::Corrupt {
        table,
        detail: format!("negative position {value}"),
    })
}

impl Catalog {
    /// The children of a bookmark folder, or of the root, in order.
    pub fn bookmark_children(
        &self,
        parent: Option<BookmarkNodeId>,
    ) -> Result<Vec<BookmarkNode>, StoreError> {
        bookmark_children(&self.connection, parent)
    }

    /// The book at a bookmark placement, if the leaf still exists.
    pub fn bookmarked_book(&self, node: BookmarkNodeId) -> Result<Option<BookId>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT book_id FROM bookmark_node WHERE id = ?1 AND book_id IS NOT NULL",
                [node.0],
                |row| row.get(0).map(BookId::new),
            )
            .optional()?)
    }

    /// Every place a book has in the bookmark tree, in node ID order.
    pub fn bookmark_places(&self, book: BookId) -> Result<Vec<BookmarkNodeId>, StoreError> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM bookmark_node WHERE book_id = ?1 ORDER BY id")?;
        let places = statement
            .query_map([book.0], |row| row.get(0).map(BookmarkNodeId))?
            .collect::<Result<_, _>>()?;
        Ok(places)
    }

    /// The children of a quick-access folder, or of the root, in order.
    pub fn quick_access_children(
        &self,
        parent: Option<QuickAccessNodeId>,
    ) -> Result<Vec<QuickAccessNode>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT id, parent_id, position, location_id, name, search FROM quick_access_node
             WHERE ifnull(parent_id, 0) = ?1 ORDER BY position, id",
        )?;
        let mut rows = statement.query([level(parent.map(|parent| parent.0))])?;
        let mut nodes = Vec::new();
        while let Some(row) = rows.next()? {
            let name: Option<String> = row.get(4)?;
            let kind = match (row.get::<_, Option<i64>>(3)?, name) {
                (Some(location), name) => QuickAccessNodeKind::Entry {
                    location: LocationId::new(location),
                    name,
                    search: row.get(5)?,
                },
                (None, Some(name)) => QuickAccessNodeKind::Folder { name },
                (None, None) => {
                    return Err(StoreError::Corrupt {
                        table: QUICK_ACCESS.table,
                        detail: "a folder without a name".into(),
                    });
                }
            };
            nodes.push(QuickAccessNode {
                id: QuickAccessNodeId(row.get(0)?),
                parent: row.get::<_, Option<i64>>(1)?.map(QuickAccessNodeId),
                position: position_of(row.get(2)?, QUICK_ACCESS.table)?,
                kind,
            });
        }
        Ok(nodes)
    }
}

pub(crate) fn bookmark_children(
    connection: &Connection,
    parent: Option<BookmarkNodeId>,
) -> Result<Vec<BookmarkNode>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT id, parent_id, position, book_id, name, color, entry_time, unlinked
         FROM bookmark_node WHERE ifnull(parent_id, 0) = ?1 ORDER BY position, id",
    )?;
    let mut rows = statement.query([level(parent.map(|parent| parent.0))])?;
    let mut nodes = Vec::new();
    while let Some(row) = rows.next()? {
        let name: Option<String> = row.get(4)?;
        let entry_time = row.get::<_, Option<i64>>(6)?.map(Timestamp);
        let kind = match (row.get::<_, Option<i64>>(3)?, name) {
            (Some(book), name) => BookmarkNodeKind::Book {
                book: BookId(book),
                name,
                entry_time,
                unlinked: row.get(7)?,
            },
            (None, Some(name)) => BookmarkNodeKind::Folder {
                name,
                color: row.get(5)?,
                entry_time,
            },
            (None, None) => {
                return Err(StoreError::Corrupt {
                    table: BOOKMARKS.table,
                    detail: "a folder without a name".into(),
                });
            }
        };
        nodes.push(BookmarkNode {
            id: BookmarkNodeId(row.get(0)?),
            parent: row.get::<_, Option<i64>>(1)?.map(BookmarkNodeId),
            position: position_of(row.get(2)?, BOOKMARKS.table)?,
            kind,
        });
    }
    Ok(nodes)
}

impl Writer<'_> {
    /// Adds a bookmark folder under `parent`, at `position` or last.
    pub fn add_bookmark_folder(
        &mut self,
        parent: Option<BookmarkNodeId>,
        name: &str,
        position: Option<usize>,
    ) -> Result<BookmarkNodeId, StoreError> {
        let parent = parent.map(|parent| parent.0);
        BOOKMARKS.require_folder(&self.transaction, parent)?;
        let spare = BOOKMARKS.spare_position(&self.transaction, parent)?;
        self.transaction.execute(
            "INSERT INTO bookmark_node (parent_id, position, name) VALUES (?1, ?2, ?3)",
            params![parent, spare, folder_name(name)?],
        )?;
        let node = self.transaction.last_insert_rowid();
        BOOKMARKS.place(&self.transaction, node, parent, position)?;
        Ok(BookmarkNodeId(node))
    }

    /// Places `book` last in the folder `parent` at `at`, bookmarking it if
    /// it was not. As in NeeView, a folder holds a book once: if the book is
    /// already in `parent`, that place is returned unchanged.
    pub fn add_bookmark(
        &mut self,
        parent: Option<BookmarkNodeId>,
        book: BookId,
        name: Option<&str>,
        at: Timestamp,
    ) -> Result<BookmarkNodeId, StoreError> {
        let parent = parent.map(|parent| parent.0);
        BOOKMARKS.require_folder(&self.transaction, parent)?;
        if let Some(existing) = self
            .transaction
            .query_row(
                "SELECT id FROM bookmark_node WHERE ifnull(parent_id, 0) = ?1 AND book_id = ?2
                 ORDER BY position LIMIT 1",
                params![level(parent), book.0],
                |row| row.get(0),
            )
            .optional()?
        {
            return Ok(BookmarkNodeId(existing));
        }
        let place = BookPlace {
            name,
            entry_time: Some(at),
            unlinked: false,
        };
        insert_book_place(&self.transaction, parent, book, &place, at).map(BookmarkNodeId)
    }

    /// Moves a bookmark node, with everything under it, to `position` in
    /// `parent`. A folder cannot move into itself. A place moved into
    /// another folder that already holds its book is removed instead, as
    /// NeeView's `MoveToChild` merges it; within its own folder it only
    /// reorders.
    pub fn move_bookmark_node(
        &mut self,
        node: BookmarkNodeId,
        parent: Option<BookmarkNodeId>,
        position: usize,
    ) -> Result<(), StoreError> {
        let (book, current): (Option<i64>, Option<i64>) = self
            .transaction
            .query_row(
                "SELECT book_id, parent_id FROM bookmark_node WHERE id = ?1",
                [node.0],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(StoreError::UnknownNode(node.0))?;
        if let Some(book) = book.filter(|_| current != parent.map(|parent| parent.0)) {
            let taken: bool = self.transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM bookmark_node
                     WHERE book_id = ?1 AND ifnull(parent_id, 0) = ?2 AND id <> ?3)",
                params![book, level(parent.map(|parent| parent.0)), node.0],
                |row| row.get(0),
            )?;
            if taken {
                return BOOKMARKS.remove(&self.transaction, node.0);
            }
        }
        BOOKMARKS.move_node(
            &self.transaction,
            node.0,
            parent.map(|parent| parent.0),
            position,
        )
    }

    /// Renames a folder, or sets or clears a book place's own name.
    pub fn rename_bookmark_node(
        &mut self,
        node: BookmarkNodeId,
        name: Option<&str>,
    ) -> Result<(), StoreError> {
        BOOKMARKS.require(&self.transaction, node.0)?;
        let is_folder: bool = self.transaction.query_row(
            "SELECT book_id IS NULL FROM bookmark_node WHERE id = ?1",
            [node.0],
            |row| row.get(0),
        )?;
        let name = match (is_folder, name) {
            (true, name) => Some(folder_name(name.unwrap_or_default())?),
            (false, name) => name,
        };
        self.transaction.execute(
            "UPDATE bookmark_node SET name = ?2 WHERE id = ?1",
            params![node.0, name],
        )?;
        Ok(())
    }

    /// Removes a bookmark node and everything under it. A book whose last
    /// place goes stops being bookmarked; its memory and history stay.
    pub fn remove_bookmark_node(&mut self, node: BookmarkNodeId) -> Result<(), StoreError> {
        BOOKMARKS.remove(&self.transaction, node.0)
    }

    /// Adds a quick-access folder under `parent`, at `position` or last.
    pub fn add_quick_access_folder(
        &mut self,
        parent: Option<QuickAccessNodeId>,
        name: &str,
        position: Option<usize>,
    ) -> Result<QuickAccessNodeId, StoreError> {
        let parent = parent.map(|parent| parent.0);
        QUICK_ACCESS.require_folder(&self.transaction, parent)?;
        let spare = QUICK_ACCESS.spare_position(&self.transaction, parent)?;
        self.transaction.execute(
            "INSERT INTO quick_access_node (parent_id, position, name) VALUES (?1, ?2, ?3)",
            params![parent, spare, folder_name(name)?],
        )?;
        let node = self.transaction.last_insert_rowid();
        QUICK_ACCESS.place(&self.transaction, node, parent, position)?;
        Ok(QuickAccessNodeId(node))
    }

    /// Adds a quick-access entry for `location` under `parent`, at
    /// `position` or last.
    pub fn add_quick_access(
        &mut self,
        parent: Option<QuickAccessNodeId>,
        location: LocationId,
        name: Option<&str>,
        position: Option<usize>,
    ) -> Result<QuickAccessNodeId, StoreError> {
        let parent = parent.map(|parent| parent.0);
        QUICK_ACCESS.require_folder(&self.transaction, parent)?;
        if self.location(location)?.is_none() {
            return Err(StoreError::UnknownLocation(location));
        }
        let spare = QUICK_ACCESS.spare_position(&self.transaction, parent)?;
        self.transaction.execute(
            "INSERT INTO quick_access_node (parent_id, position, location_id, name)
             VALUES (?1, ?2, ?3, ?4)",
            params![parent, spare, location.get(), name],
        )?;
        let node = self.transaction.last_insert_rowid();
        QUICK_ACCESS.place(&self.transaction, node, parent, position)?;
        Ok(QuickAccessNodeId(node))
    }

    /// Moves a quick-access node, with everything under it, to `position`
    /// in `parent`. A folder cannot move into itself.
    pub fn move_quick_access_node(
        &mut self,
        node: QuickAccessNodeId,
        parent: Option<QuickAccessNodeId>,
        position: usize,
    ) -> Result<(), StoreError> {
        QUICK_ACCESS.move_node(
            &self.transaction,
            node.0,
            parent.map(|parent| parent.0),
            position,
        )
    }

    /// Renames a quick-access folder, or sets or clears an entry's name.
    pub fn rename_quick_access_node(
        &mut self,
        node: QuickAccessNodeId,
        name: Option<&str>,
    ) -> Result<(), StoreError> {
        QUICK_ACCESS.require(&self.transaction, node.0)?;
        let is_folder: bool = self.transaction.query_row(
            "SELECT location_id IS NULL FROM quick_access_node WHERE id = ?1",
            [node.0],
            |row| row.get(0),
        )?;
        let name = match (is_folder, name) {
            (true, name) => Some(folder_name(name.unwrap_or_default())?),
            (false, name) => name,
        };
        self.transaction.execute(
            "UPDATE quick_access_node SET name = ?2 WHERE id = ?1",
            params![node.0, name],
        )?;
        Ok(())
    }

    /// Removes a quick-access node and everything under it.
    pub fn remove_quick_access_node(&mut self, node: QuickAccessNodeId) -> Result<(), StoreError> {
        QUICK_ACCESS.remove(&self.transaction, node.0)
    }
}
