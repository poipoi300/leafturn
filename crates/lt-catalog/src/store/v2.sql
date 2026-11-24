CREATE TABLE bookmark (
    book_id INTEGER PRIMARY KEY REFERENCES book(id),
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX bookmark_newest ON bookmark (created_at DESC, book_id);
