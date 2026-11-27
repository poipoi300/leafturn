//! Open a Leafturn library with the shipping catalog and require its history
//! and bookmarks to survive the schema upgrade.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use lt_catalog::library::Timestamp;
use lt_catalog::store::Catalog;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

/// "LTLB", the catalog's SQLite application id (`crates/lt-catalog` schema).
const APPLICATION_ID: u32 = 0x4c54_4c42;
const HISTORY_ACCESS: i64 = 50;
const BOOKMARK_AT: i64 = 60;
const V1_SQL: &str = include_str!("../../../crates/lt-catalog/src/store/v1.sql");

/// A release-gate task failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The arguments do not select `seed` or `upgrade`.
    #[error(
        "usage: gates seed --library <path> --book <path>\n       gates upgrade --library <path> --book <path>\n\n       --book is the absolute path stored on the seeded v1 row"
    )]
    Usage,
    /// `--book` has to be absolute so the native key matches the catalog.
    #[error("book path must be absolute: {0}")]
    RelativeBook(String),
    /// There is no history row an upgrade could preserve.
    #[error("library has no history to preserve")]
    EmptyHistory,
    /// History or bookmarks changed when the catalog reopened the file.
    #[error("membership changed across the upgrade: {0}")]
    NotPreserved(String),
    /// A path could not be created or written.
    #[error("{path}: {source}")]
    Io {
        /// The path.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// SQLite rejected the seed or the snapshot read.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    /// The catalog refused the file or could not migrate it.
    #[error(transparent)]
    Store(#[from] lt_catalog::store::StoreError),
    /// The report could not be encoded.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// One history or bookmark row, ordered by book id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Member {
    /// `book.id`.
    pub book_id: i64,
    /// History access or bookmark creation time, in 100 ns ticks.
    pub at: i64,
}

/// What the catalog kept when it opened the library twice.
#[derive(Debug, PartialEq, Serialize)]
pub struct Report {
    /// `user_version` before the first open.
    pub schema_before: i32,
    /// `user_version` after the catalog migrated and reopened the file.
    pub schema_after: i32,
    /// History rows before the first open.
    pub history_before: Vec<Member>,
    /// History rows after the second open.
    pub history_after: Vec<Member>,
    /// Bookmark rows before the first open. A v1 file has none.
    pub bookmarks_before: Vec<Member>,
    /// Bookmark rows after the second open.
    pub bookmarks_after: Vec<Member>,
    /// History is unchanged and every bookmark that existed still exists.
    pub preserved: bool,
    /// Book id `Catalog::find_native` returned for the seeded path.
    pub resolved_book: i64,
}

/// One row's identity and time, read before the catalog is involved.
struct Snapshot {
    version: i32,
    history: Vec<Member>,
    bookmarks: Vec<Member>,
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.display().to_string(),
        source,
    }
}

fn table_exists(connection: &Connection, name: &str) -> Result<bool, rusqlite::Error> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )
}

fn members(connection: &Connection, table: &str) -> Result<Vec<Member>, Error> {
    if !table_exists(connection, table)? {
        return Ok(Vec::new());
    }
    let sql = if table == "history" {
        "SELECT book_id, last_access FROM history ORDER BY book_id"
    } else {
        "SELECT book_id, created_at FROM bookmark ORDER BY book_id"
    };
    let mut statement = connection.prepare(sql)?;
    let rows = statement
        .query_map([], |row| {
            Ok(Member {
                book_id: row.get(0)?,
                at: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn snapshot(path: &Path) -> Result<Snapshot, Error> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version: i32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok(Snapshot {
        version,
        history: members(&connection, "history")?,
        bookmarks: members(&connection, "bookmark")?,
    })
}

/// Write a version-1 library with one native book and one history row.
///
/// The catalog's v2 migration is what adds the bookmark table. The row values
/// are the fixture the Python gate seeds too: history access `50`.
pub fn seed_v1(library: &Path, book: &Path) -> Result<(), Error> {
    let mapped = mapped_path(book)?;
    if let Some(parent) = library
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(io(parent))?;
    }
    let connection = Connection::open(library)?;
    connection.execute_batch(V1_SQL)?;
    connection.execute(
        "INSERT INTO book (resolution, mapped_path) VALUES ('native', ?1)",
        [mapped],
    )?;
    let book_id = connection.last_insert_rowid();
    connection.execute(
        "INSERT INTO history (book_id, last_access) VALUES (?1, ?2)",
        [book_id, HISTORY_ACCESS],
    )?;
    connection.pragma_update(None, "application_id", APPLICATION_ID)?;
    connection.pragma_update(None, "user_version", 1_i32)?;
    Ok(())
}

fn mapped_path(book: &Path) -> Result<String, Error> {
    if !book.is_absolute() {
        return Err(Error::RelativeBook(book.display().to_string()));
    }
    let normalized: PathBuf = book.components().collect();
    Ok(serde_json::to_string(normalized.as_os_str())?)
}

fn preserved(before: &Snapshot, after: &Snapshot) -> bool {
    before.history == after.history
        && !after.bookmarks.is_empty()
        && (before.bookmarks.is_empty() || before.bookmarks == after.bookmarks)
}

/// Migrate `library` with [`Catalog::open`] and require history to survive.
///
/// A v1 file gains one bookmark on its history book. A file that already has
/// bookmarks keeps their original times. The catalog then opens the file a
/// second time, which is the upgraded package rereading the same library.
pub fn upgrade_library(library: &Path, book: &Path) -> Result<Report, Error> {
    let before = snapshot(library)?;
    if before.history.is_empty() {
        // A foreign file fails here. An empty Leafturn library migrates and is
        // still refused, because there is nothing to carry forward.
        let _catalog = Catalog::open(library)?;
        return Err(Error::EmptyHistory);
    }
    {
        let mut catalog = Catalog::open(library)?;
        if catalog.bookmarks()?.is_empty() {
            let book = catalog.history()?[0].book;
            catalog.write(|writer| writer.set_bookmark(book, Some(Timestamp(BOOKMARK_AT))))?;
        }
    }
    // The second open is the upgraded build reading what the first one wrote.
    // The native path key has to resolve to the history book, not merely share
    // a row id by coincidence.
    let resolved_book = {
        let catalog = Catalog::open(library)?;
        let resolved = catalog.find_native(book)?.ok_or_else(|| {
            Error::NotPreserved(format!("catalog did not resolve {}", book.display()))
        })?;
        let history_book = catalog.history()?[0].book;
        if resolved != history_book {
            return Err(Error::NotPreserved(format!(
                "resolved book {} is not history book {}",
                resolved.get(),
                history_book.get()
            )));
        }
        resolved.get()
    };
    let after = snapshot(library)?;
    Ok(Report {
        schema_before: before.version,
        schema_after: after.version,
        preserved: preserved(&before, &after),
        history_before: before.history,
        history_after: after.history,
        bookmarks_before: before.bookmarks,
        bookmarks_after: after.bookmarks,
        resolved_book,
    })
}

/// Fail when [`upgrade_library`] reports that membership moved.
pub fn require_preserved(report: &Report) -> Result<(), Error> {
    if report.preserved {
        Ok(())
    } else {
        Err(Error::NotPreserved(format!("{report:?}")))
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Result<&'a str, Error> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].as_str())
        .ok_or(Error::Usage)
}

/// `gates seed|upgrade --library <path> --book <path>`.
///
/// `seed` writes the version-1 fixture and prints `{"seeded":true}`.
/// `upgrade` seeds a missing library, then prints one JSON report on `out`.
pub fn run(args: &[String], out: &mut dyn Write) -> Result<(), Error> {
    let Some((command, rest)) = args.split_first().map(|(cmd, rest)| (cmd.as_str(), rest)) else {
        return Err(Error::Usage);
    };
    if !matches!(command, "seed" | "upgrade") || rest.iter().any(|arg| arg == "--help") {
        return Err(Error::Usage);
    }
    let library = PathBuf::from(flag(rest, "--library")?);
    let book = PathBuf::from(flag(rest, "--book")?);
    if command == "seed" {
        seed_v1(&library, &book)?;
        let line = serde_json::to_string(&serde_json::json!({"seeded": true}))?;
        writeln!(out, "{line}").map_err(io(Path::new("<output>")))?;
        return Ok(());
    }
    if !library.exists() {
        seed_v1(&library, &book)?;
    }
    let report = upgrade_library(&library, &book)?;
    require_preserved(&report)?;
    writeln!(out, "{}", serde_json::to_string(&report)?).map_err(io(Path::new("<output>")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use super::*;

    struct Boom;

    impl Write for Boom {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn scratch(name: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join(name);
        let book = dir.path().join("book.cbz");
        fs::write(&book, b"cbz").unwrap();
        (dir, library, book)
    }

    #[test]
    fn a_v1_library_keeps_history_and_gains_a_bookmark_that_survives_reopen() {
        let (dir, library, book) = scratch("library.sqlite");
        seed_v1(&library, &book).unwrap();
        let report = upgrade_library(&library, &book).unwrap();
        assert!(report.preserved, "{report:?}");
        assert_eq!(report.schema_before, 1);
        assert_eq!(report.schema_after, lt_catalog::store::SCHEMA_VERSION);
        assert_eq!(
            report.history_after,
            [Member {
                book_id: 1,
                at: HISTORY_ACCESS,
            }]
        );
        assert!(report.bookmarks_before.is_empty());
        assert_eq!(
            report.bookmarks_after,
            [Member {
                book_id: 1,
                at: BOOKMARK_AT,
            }]
        );
        assert!(dir.path().join("library.sqlite.v1.previous").is_file());
        assert_eq!(report.resolved_book, 1);
        require_preserved(&report).unwrap();
    }

    #[test]
    fn an_existing_bookmark_keeps_its_time_across_a_second_open() {
        let (dir, library, book) = scratch("current.sqlite");
        seed_v1(&library, &book).unwrap();
        upgrade_library(&library, &book).unwrap();
        let again = upgrade_library(&library, &book).unwrap();
        assert!(again.preserved, "{again:?}");
        assert_eq!(again.schema_before, lt_catalog::store::SCHEMA_VERSION);
        assert_eq!(again.bookmarks_before, again.bookmarks_after);
        assert_eq!(again.bookmarks_after[0].at, BOOKMARK_AT);
        assert!(dir.path().join("current.sqlite.v1.previous").is_file());
    }

    #[test]
    fn a_relative_book_and_an_empty_history_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let error = seed_v1(&library, Path::new("book.cbz")).unwrap_err();
        assert!(error.to_string().contains("absolute"), "{error}");

        let (_dir, library, book) = scratch("empty.sqlite");
        seed_v1(&library, &book).unwrap();
        let connection = Connection::open(&library).unwrap();
        connection.execute("DELETE FROM history", []).unwrap();
        drop(connection);
        let error = upgrade_library(&library, &book).unwrap_err();
        assert!(error.to_string().contains("no history"), "{error}");
    }

    #[test]
    fn a_foreign_database_is_refused_and_a_changed_report_fails_the_gate() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("other.sqlite");
        let connection = Connection::open(&library).unwrap();
        connection
            .execute_batch("CREATE TABLE notes (id INTEGER);")
            .unwrap();
        drop(connection);
        let error = upgrade_library(&library, Path::new("/unused.cbz")).unwrap_err();
        assert!(
            error.to_string().contains("not a Leafturn library"),
            "{error}"
        );

        let report = Report {
            schema_before: 1,
            schema_after: 2,
            history_before: vec![Member { book_id: 1, at: 50 }],
            history_after: Vec::new(),
            bookmarks_before: Vec::new(),
            bookmarks_after: Vec::new(),
            preserved: false,
            resolved_book: 0,
        };
        assert!(!preserved(
            &Snapshot {
                version: 1,
                history: report.history_before.clone(),
                bookmarks: Vec::new(),
            },
            &Snapshot {
                version: 2,
                history: Vec::new(),
                bookmarks: Vec::new(),
            },
        ));
        assert!(
            require_preserved(&report)
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
        assert!(!preserved(
            &Snapshot {
                version: 2,
                history: vec![Member { book_id: 1, at: 50 }],
                bookmarks: vec![Member { book_id: 1, at: 60 }],
            },
            &Snapshot {
                version: 2,
                history: vec![Member { book_id: 1, at: 50 }],
                bookmarks: vec![Member { book_id: 1, at: 61 }],
            },
        ));
    }

    #[test]
    fn the_cli_seeds_a_missing_library_and_rejects_bad_arguments() {
        let (dir, library, book) = scratch("cli.sqlite");
        let args = [
            "upgrade",
            "--book",
            book.to_str().unwrap(),
            "--library",
            library.to_str().unwrap(),
        ]
        .map(str::to_owned);
        let mut out = Vec::new();
        run(&args, &mut out).unwrap();
        let report: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert!(report["preserved"].as_bool().unwrap());

        let mut out = Vec::new();
        let missing = run(&["upgrade".to_owned()], &mut out).unwrap_err();
        let missing_text = missing.to_string();
        assert!(missing_text.contains("gates seed"), "{missing_text}");
        assert!(missing_text.contains("gates upgrade"), "{missing_text}");
        let help = run(
            &["upgrade".to_owned(), "--help".to_owned()],
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(help.to_string().contains("gates upgrade"));
        assert!(
            run(&[], &mut Vec::new())
                .unwrap_err()
                .to_string()
                .contains("usage")
        );

        let parent = dir.path().join("blocked");
        fs::write(&parent, b"not a directory").unwrap();
        let nested = parent.join("library.sqlite");
        let io_error = seed_v1(&nested, &book).unwrap_err();
        assert!(io_error.to_string().contains("blocked"), "{io_error}");

        let directory = dir.path().join("directory.sqlite");
        fs::create_dir(&directory).unwrap();
        let sqlite_error = seed_v1(&directory, &book).unwrap_err();
        assert!(matches!(sqlite_error, Error::Sqlite(_)), "{sqlite_error}");

        let mut sink = Boom;
        let write_error = run(&args, &mut sink).unwrap_err();
        assert!(
            write_error.to_string().contains("<output>"),
            "{write_error}"
        );

        let mut out = Vec::new();
        let args = vec![
            "gates".to_owned(),
            "upgrade".to_owned(),
            "--library".to_owned(),
            library.display().to_string(),
            "--book".to_owned(),
            book.display().to_string(),
        ];
        crate::run(&args, Path::new("."), &mut out).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("\"preserved\":true")
        );
    }

    #[test]
    fn a_dotdot_book_resolves_and_a_rewritten_key_does_not() {
        let (dir, library, book) = scratch("resolved.sqlite");
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        let via = nested.join("..").join(book.file_name().unwrap());
        seed_v1(&library, &via).unwrap();
        let report = upgrade_library(&library, &via).unwrap();
        assert_eq!(report.resolved_book, report.history_after[0].book_id);

        let (dir, library, book) = scratch("missing.sqlite");
        seed_v1(&library, &book).unwrap();
        let missing = upgrade_library(&library, &dir.path().join("other.cbz")).unwrap_err();
        assert!(missing.to_string().contains("did not resolve"), "{missing}");

        let (dir, library, book) = scratch("swapped.sqlite");
        seed_v1(&library, &book).unwrap();
        let other = dir.path().join("other.cbz");
        let key = serde_json::to_string(other.as_os_str()).unwrap();
        let connection = Connection::open(&library).unwrap();
        connection
            .execute(
                "INSERT INTO book (resolution, mapped_path) VALUES ('native', ?1)",
                [key],
            )
            .unwrap();
        let other_id = connection.last_insert_rowid();
        connection
            .execute("UPDATE history SET book_id = ?1", [other_id])
            .unwrap();
        drop(connection);
        let swapped = upgrade_library(&library, &book).unwrap_err();
        assert!(
            swapped.to_string().contains("is not history book"),
            "{swapped}"
        );
    }

    #[test]
    fn gates_seed_writes_a_library_the_upgrade_resolves() {
        let (dir, library, book) = scratch("from-seed.sqlite");
        let seed_args = [
            "seed",
            "--library",
            library.to_str().unwrap(),
            "--book",
            book.to_str().unwrap(),
        ]
        .map(str::to_owned);
        let mut out = Vec::new();
        run(&seed_args, &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("\"seeded\":true"));

        let mut out = Vec::new();
        let upgrade_args = [
            "upgrade",
            "--library",
            library.to_str().unwrap(),
            "--book",
            book.to_str().unwrap(),
        ]
        .map(str::to_owned);
        run(&upgrade_args, &mut out).unwrap();
        let report: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(report["resolved_book"], 1);
        assert!(report["preserved"].as_bool().unwrap());

        let relative = run(
            &[
                "seed".to_owned(),
                "--library".to_owned(),
                dir.path().join("other.sqlite").display().to_string(),
                "--book".to_owned(),
                "book.cbz".to_owned(),
            ],
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(relative.to_string().contains("absolute"), "{relative}");
        assert!(
            run(&["seed".to_owned(), "--help".to_owned()], &mut Vec::new())
                .unwrap_err()
                .to_string()
                .contains("usage: gates seed")
        );
        assert!(
            run(&["nope".to_owned()], &mut Vec::new())
                .unwrap_err()
                .to_string()
                .contains("usage")
        );

        let fresh = dir.path().join("boom.sqlite");
        let boom_args = [
            "seed",
            "--library",
            fresh.to_str().unwrap(),
            "--book",
            book.to_str().unwrap(),
        ]
        .map(str::to_owned);
        let write_error = run(&boom_args, &mut Boom).unwrap_err();
        assert!(
            write_error.to_string().contains("<output>"),
            "{write_error}"
        );
    }
}
