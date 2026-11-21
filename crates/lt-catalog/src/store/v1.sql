CREATE TABLE book (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    resolution TEXT NOT NULL CHECK (resolution IN ('unresolved', 'mapped_hint', 'native', 'virtual')),
    mapped_path TEXT CHECK ((resolution IN ('mapped_hint', 'native')) = (mapped_path IS NOT NULL)),
    memory TEXT CHECK (memory IS NULL OR json_valid(memory)),
    remembered_at INTEGER CHECK (remembered_at IS NULL OR memory IS NOT NULL)
) STRICT;

CREATE UNIQUE INDEX book_native_key ON book (mapped_path) WHERE resolution = 'native';

CREATE TABLE book_origin (
    key TEXT PRIMARY KEY,
    spelling TEXT NOT NULL,
    book_id INTEGER NOT NULL REFERENCES book(id)
) STRICT;

CREATE INDEX book_origin_by_book ON book_origin (book_id, key);

CREATE TABLE history (
    book_id INTEGER PRIMARY KEY REFERENCES book(id),
    last_access INTEGER NOT NULL
) STRICT;

CREATE INDEX history_most_recent ON history (last_access DESC, book_id);
