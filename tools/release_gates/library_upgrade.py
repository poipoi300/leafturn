"""SQLite library fixtures that match the catalog's version-1 and version-2 SQL."""

import json
import os
import sqlite3
from pathlib import Path, PurePath, PurePosixPath

from tools.release_gates import GateError

# "LTLB", the same application id `crates/lt-catalog` writes.
APPLICATION_ID = 0x4C544C42
HISTORY_ACCESS = 50
BOOKMARK_AT = 60


def catalog_sql(root: Path) -> Path:
    """Directory of `v1.sql` and `v2.sql` in a Leafturn checkout."""

    return root / "crates" / "lt-catalog" / "src" / "store"


def native_path_key(book: PurePath) -> str:
    """JSON `lt-catalog` stores for an absolute native path on Unix.

    Matches `native_path_key` in `crates/lt-catalog` when `OsStr` serializes
    as `{"Unix":[...]}`: absolute, `.` and `..` collapsed the way
    `Path::components` collects into a `PathBuf`, then the raw path bytes.
    Windows uses a different `OsStr` encoding, so that host seeds through
    `xtask gates seed`.
    """

    if not isinstance(book, PurePosixPath):
        raise GateError("native path keys are seeded by xtask off POSIX")
    if not book.is_absolute():
        raise GateError(f"book path must be absolute: {book}")
    # pathlib already drops empty and "." segments. ".." is kept, and
    # PathBuf::from(components()) pops it, so this loop does that pop.
    parts: list[str] = []
    for part in book.parts[1:]:
        if part == ".." and parts:
            parts.pop()
            continue
        if part != "..":
            parts.append(part)
    normalized = "/" + "/".join(parts)
    return json.dumps({"Unix": list(os.fsencode(normalized))}, separators=(",", ":"))


def seed_v1(library: Path, book: PurePath, sql_dir: Path) -> None:
    """Create a version-1 library with one native book and one history row.

    `mapped_path` is the catalog's Unix `OsStr` key for an absolute path.
    History access is [`HISTORY_ACCESS`], the value the xtask upgrade expects.
    """

    mapped = native_path_key(book)
    library.parent.mkdir(parents=True, exist_ok=True)
    connection = sqlite3.connect(library)
    try:
        connection.executescript((sql_dir / "v1.sql").read_text(encoding="utf-8"))
        connection.execute(
            "INSERT INTO book (resolution, mapped_path) VALUES ('native', ?)",
            (mapped,),
        )
        connection.execute(
            "INSERT INTO history (book_id, last_access) VALUES (1, ?)",
            (HISTORY_ACCESS,),
        )
        connection.execute(f"PRAGMA application_id = {APPLICATION_ID}")
        connection.execute("PRAGMA user_version = 1")
        connection.commit()
    finally:
        connection.close()


def read_membership(library: Path) -> dict[str, object]:
    """Return schema version, history rows and bookmark rows."""

    connection = sqlite3.connect(library)
    try:
        version = connection.execute("PRAGMA user_version").fetchone()[0]
        application_id = connection.execute("PRAGMA application_id").fetchone()[0]
        history = connection.execute(
            "SELECT book_id, last_access FROM history ORDER BY book_id"
        ).fetchall()
        has_bookmark = connection.execute(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'bookmark'"
        ).fetchone()
        bookmarks = []
        if has_bookmark:
            bookmarks = connection.execute(
                "SELECT book_id, created_at FROM bookmark ORDER BY book_id"
            ).fetchall()
    finally:
        connection.close()
    return {
        "schema": version,
        "application_id": application_id,
        "history": [tuple(row) for row in history],
        "bookmarks": [tuple(row) for row in bookmarks],
    }


def upgrade_v1(library: Path, sql_dir: Path) -> dict[str, object]:
    """Apply the catalog's v2 SQL and require history and the new bookmark to remain.

    This is the SQL the catalog executes. The xtask gate runs the same files
    through `Catalog::open`, including its backup of the previous version.
    """

    before = read_membership(library)
    if before["schema"] != 1:
        raise GateError(f"SQL upgrade expected user_version 1, found {before['schema']}")
    if not before["history"]:
        raise GateError("library has no history to preserve")
    connection = sqlite3.connect(library)
    try:
        connection.executescript((sql_dir / "v2.sql").read_text(encoding="utf-8"))
        connection.execute("PRAGMA user_version = 2")
        connection.execute(
            "INSERT INTO bookmark (book_id, created_at) VALUES (?, ?)",
            (before["history"][0][0], BOOKMARK_AT),
        )
        connection.commit()
    finally:
        connection.close()
    after = read_membership(library)
    after["preserved"] = (
        after["schema"] == 2
        and after["history"] == before["history"]
        and after["bookmarks"] == [(before["history"][0][0], BOOKMARK_AT)]
    )
    if not after["preserved"]:
        raise GateError(f"SQL upgrade changed membership: {after}")
    return after
