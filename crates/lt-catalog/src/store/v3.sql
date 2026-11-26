CREATE TABLE location (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    key TEXT UNIQUE,
    spelling TEXT,
    resolution TEXT NOT NULL CHECK (resolution IN ('unresolved', 'mapped_hint', 'native', 'virtual')),
    native_path TEXT CHECK ((resolution IN ('mapped_hint', 'native')) = (native_path IS NOT NULL)),
    evidence TEXT CHECK (evidence IS NULL OR json_valid(evidence)),
    verified_at INTEGER,
    CHECK ((key IS NULL) = (spelling IS NULL)),
    CHECK (key IS NOT NULL OR resolution = 'native'),
    CHECK ((evidence IS NULL) = (verified_at IS NULL)),
    CHECK (resolution = 'native' OR evidence IS NULL),
    CHECK (key IS NULL OR resolution <> 'native' OR evidence IS NOT NULL)
) STRICT;

CREATE UNIQUE INDEX location_native_place ON location (native_path) WHERE key IS NULL;

CREATE TABLE bookmark_node (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    parent_id INTEGER REFERENCES bookmark_node(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    book_id INTEGER REFERENCES bookmark(book_id) ON DELETE CASCADE,
    name TEXT,
    color TEXT,
    entry_time INTEGER,
    unlinked INTEGER NOT NULL DEFAULT 0 CHECK (unlinked IN (0, 1)),
    import_key TEXT UNIQUE,
    import_value TEXT CHECK (import_value IS NULL OR json_valid(import_value)),
    CHECK (book_id IS NOT NULL OR name IS NOT NULL),
    CHECK (book_id IS NULL OR color IS NULL),
    CHECK (book_id IS NOT NULL OR unlinked = 0),
    CHECK ((import_key IS NULL) = (import_value IS NULL))
) STRICT;

CREATE UNIQUE INDEX bookmark_node_order ON bookmark_node (ifnull(parent_id, 0), position);
CREATE INDEX bookmark_node_by_parent ON bookmark_node (parent_id);
CREATE INDEX bookmark_node_by_book ON bookmark_node (book_id) WHERE book_id IS NOT NULL;

CREATE TRIGGER bookmark_node_parent_is_folder_on_insert
BEFORE INSERT ON bookmark_node
WHEN NEW.parent_id IS NOT NULL
    AND (SELECT book_id IS NOT NULL FROM bookmark_node WHERE id = NEW.parent_id)
BEGIN
    SELECT RAISE(ABORT, 'a bookmark parent must be a folder');
END;

CREATE TRIGGER bookmark_node_parent_is_folder_on_move
BEFORE UPDATE OF parent_id ON bookmark_node
WHEN NEW.parent_id IS NOT NULL
    AND (SELECT book_id IS NOT NULL FROM bookmark_node WHERE id = NEW.parent_id)
BEGIN
    SELECT RAISE(ABORT, 'a bookmark parent must be a folder');
END;

-- A bookmark membership lasts while the book has a place in the tree.
CREATE TRIGGER bookmark_node_last_place
AFTER DELETE ON bookmark_node
WHEN OLD.book_id IS NOT NULL
    AND NOT EXISTS (SELECT 1 FROM bookmark_node WHERE book_id = OLD.book_id)
BEGIN
    DELETE FROM bookmark WHERE book_id = OLD.book_id;
END;

-- Version 2 memberships become places at the root, in the order they were made.
INSERT INTO bookmark_node (parent_id, position, book_id, entry_time)
SELECT NULL, row_number() OVER (ORDER BY created_at, book_id) - 1, book_id, created_at
FROM bookmark;

CREATE TABLE quick_access_node (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    parent_id INTEGER REFERENCES quick_access_node(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    location_id INTEGER REFERENCES location(id),
    name TEXT,
    search TEXT,
    import_key TEXT UNIQUE,
    import_value TEXT CHECK (import_value IS NULL OR json_valid(import_value)),
    CHECK (location_id IS NOT NULL OR name IS NOT NULL),
    CHECK (location_id IS NOT NULL OR search IS NULL),
    CHECK ((import_key IS NULL) = (import_value IS NULL))
) STRICT;

CREATE UNIQUE INDEX quick_access_node_order ON quick_access_node (ifnull(parent_id, 0), position);
CREATE INDEX quick_access_node_by_parent ON quick_access_node (parent_id);
CREATE INDEX quick_access_node_by_location ON quick_access_node (location_id)
WHERE location_id IS NOT NULL;

CREATE TRIGGER quick_access_node_parent_is_folder_on_insert
BEFORE INSERT ON quick_access_node
WHEN NEW.parent_id IS NOT NULL
    AND (SELECT location_id IS NOT NULL FROM quick_access_node WHERE id = NEW.parent_id)
BEGIN
    SELECT RAISE(ABORT, 'a quick access parent must be a folder');
END;

CREATE TRIGGER quick_access_node_parent_is_folder_on_move
BEFORE UPDATE OF parent_id ON quick_access_node
WHEN NEW.parent_id IS NOT NULL
    AND (SELECT location_id IS NOT NULL FROM quick_access_node WHERE id = NEW.parent_id)
BEGIN
    SELECT RAISE(ABORT, 'a quick access parent must be a folder');
END;

CREATE TABLE folder_config (
    location_id INTEGER PRIMARY KEY REFERENCES location(id),
    folder_order TEXT,
    recursive INTEGER CHECK (recursive IS NULL OR recursive IN (0, 1)),
    seed INTEGER NOT NULL DEFAULT 0,
    thumbnails TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(thumbnails)),
    import_value TEXT CHECK (import_value IS NULL OR json_valid(import_value))
) STRICT;

CREATE TABLE playlist (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    file_name TEXT NOT NULL UNIQUE CHECK (file_name <> '')
) STRICT;

CREATE TABLE playlist_entry (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id INTEGER NOT NULL REFERENCES playlist(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    location_id INTEGER NOT NULL REFERENCES location(id),
    name TEXT,
    unlinked INTEGER NOT NULL DEFAULT 0 CHECK (unlinked IN (0, 1)),
    import_value TEXT CHECK (import_value IS NULL OR json_valid(import_value)),
    UNIQUE (playlist_id, position)
) STRICT;

CREATE INDEX playlist_entry_by_location ON playlist_entry (location_id);

CREATE TABLE page_mark (
    entry_id INTEGER PRIMARY KEY REFERENCES playlist_entry(id) ON DELETE CASCADE,
    book_id INTEGER NOT NULL REFERENCES book(id),
    locator TEXT NOT NULL CHECK (json_valid(locator)),
    marked_at INTEGER NOT NULL
) STRICT;

CREATE INDEX page_mark_by_book ON page_mark (book_id, entry_id);

CREATE TABLE import_batch (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    fingerprint TEXT NOT NULL,
    imported_at INTEGER NOT NULL,
    report TEXT NOT NULL CHECK (json_valid(report)),
    rolled_back_at INTEGER
) STRICT;

CREATE INDEX import_batch_by_source ON import_batch (fingerprint) WHERE rolled_back_at IS NULL;

CREATE TABLE import_change (
    batch_id INTEGER NOT NULL REFERENCES import_batch(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq >= 0),
    table_name TEXT NOT NULL CHECK (table_name IN (
        'location', 'book', 'book_origin', 'history', 'bookmark', 'bookmark_node',
        'quick_access_node', 'folder_config', 'playlist', 'playlist_entry'
    )),
    row_key TEXT NOT NULL CHECK (json_valid(row_key)),
    old_row TEXT CHECK (old_row IS NULL OR json_valid(old_row)),
    new_row TEXT NOT NULL CHECK (json_valid(new_row)),
    PRIMARY KEY (batch_id, seq)
) STRICT;

CREATE TABLE file_operation (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN ('copy', 'move', 'rename', 'delete', 'trash')),
    target TEXT NOT NULL CHECK (json_valid(target)),
    source TEXT NOT NULL CHECK (json_valid(source)),
    destination TEXT CHECK (destination IS NULL OR json_valid(destination)),
    evidence TEXT NOT NULL CHECK (json_valid(evidence)),
    state TEXT NOT NULL CHECK (state IN ('pending', 'done', 'failed', 'interrupted')),
    detail TEXT,
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    -- A failed operation's partial copy that could not be removed.
    left_copy INTEGER NOT NULL DEFAULT 0 CHECK (left_copy IN (0, 1)),
    CHECK ((state = 'pending') = (finished_at IS NULL)),
    CHECK (kind IN ('delete', 'trash') OR destination IS NOT NULL),
    CHECK (kind <> 'delete' OR destination IS NULL),
    CHECK (left_copy = 0 OR state = 'failed')
) STRICT;

CREATE INDEX file_operation_unsettled ON file_operation (id)
    WHERE state = 'pending' OR left_copy = 1;
