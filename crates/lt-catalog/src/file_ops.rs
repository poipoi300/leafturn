//! Journaled file operations on exact places: copy, move, rename, delete and
//! moving to the trash, and the command that reveals a file in the
//! platform's file manager.
//!
//! An operation runs only on a target the catalog names exactly: a native
//! path with the evidence its caller observed there, a book a resolver
//! confirmed, a native location a resolver verified, or an exact loose page.
//! A mapping hint, an unresolved or virtual place, a page NeeView knew only
//! by name and an archive member are refused with a typed error, and so is
//! a path whose object no longer matches the evidence. Nothing is ever
//! replaced at a destination.
//!
//! Each operation is recorded in the library's `file_operation` journal
//! before it touches the filesystem and settled after it, so one that a
//! crash interrupted is found and settled on the next start. A move or
//! rename relinks the books and native places at and below the path, as
//! NeeView renames their history, bookmarks, quick access, folder settings
//! and playlists.

mod reveal;
#[cfg(all(unix, not(target_vendor = "apple")))]
mod trash;

pub use reveal::{Desktop, RevealArgument, RevealCommand, reveal_commands};
#[cfg(all(unix, not(target_vendor = "apple")))]
pub use trash::FreedesktopTrash;

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use lt_core::locator::{FileStamp, PageEvidence, PageSelector};
use lt_source::FileSource;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};
use rusqlite::{OptionalExtension, params};
use serde_json::json;

use crate::{
    library::Timestamp,
    store::{
        BookId, BookResolution, Catalog, LocationId, LocationState, SavedOccurrence, StoreError,
        codec::StoredStamp, decode_path, encode_path, is_file_name, normalize, page_place,
    },
};

/// The bytes a `file:` URI or a trash record keeps as they are: RFC 3986's
/// unreserved characters and the separator, as GIO and KDE escape paths.
/// Every other byte is percent-encoded, a comma included.
const PATH_KEEPS: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'/');

/// What an operation acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileTarget {
    /// An absolute native path and the stamp its caller observed there.
    Observed {
        /// The object.
        path: PathBuf,
        /// What was observed at `path`.
        evidence: FileStamp,
    },
    /// A catalog book a resolver confirmed, with the stamp its caller
    /// observed at the book's path.
    Book {
        /// The book.
        book: BookId,
        /// What was observed at the book's path.
        evidence: FileStamp,
    },
    /// A native location with the evidence a resolver recorded.
    Location(LocationId),
    /// A remembered page that is a file of its own.
    Page(SavedOccurrence),
}

/// What to do with the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOperation {
    /// Copies the target into the directory `into` under its own name.
    Copy {
        /// The directory that receives the copy.
        into: PathBuf,
    },
    /// Moves the target into the directory `into` under its own name.
    Move {
        /// The directory that receives the target.
        into: PathBuf,
    },
    /// Gives the target another name in its directory.
    Rename {
        /// The new file name.
        name: OsString,
    },
    /// Deletes the target, a directory with everything in it, for good.
    Delete,
    /// Moves the target to the trash.
    Trash,
}

/// The kind of a journaled operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileOperationKind {
    /// A copy.
    Copy,
    /// A move to another directory.
    Move,
    /// A new name in the same directory.
    Rename,
    /// A permanent deletion.
    Delete,
    /// A move to the trash.
    Trash,
}

impl FileOperationKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
            Self::Rename => "rename",
            Self::Delete => "delete",
            Self::Trash => "trash",
        }
    }

    fn named(name: &str) -> Option<Self> {
        [
            Self::Copy,
            Self::Move,
            Self::Rename,
            Self::Delete,
            Self::Trash,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }
}

impl FileOperation {
    const fn kind(&self) -> FileOperationKind {
        match self {
            Self::Copy { .. } => FileOperationKind::Copy,
            Self::Move { .. } => FileOperationKind::Move,
            Self::Rename { .. } => FileOperationKind::Rename,
            Self::Delete => FileOperationKind::Delete,
            Self::Trash => FileOperationKind::Trash,
        }
    }
}

/// Where a journaled operation stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileOperationState {
    /// Started and not settled: running now, or stopped by a crash and not
    /// yet recovered.
    Pending,
    /// Finished.
    Done,
    /// Refused by the filesystem; its detail says why.
    Failed,
    /// Stopped by a crash, found on a later start.
    Interrupted,
}

impl FileOperationState {
    const fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    fn named(name: &str) -> Option<Self> {
        [Self::Pending, Self::Done, Self::Failed, Self::Interrupted]
            .into_iter()
            .find(|state| state.name() == name)
    }
}

/// A journaled operation's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileOperationId(i64);

impl FileOperationId {
    /// The allocated row ID.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

/// One journaled operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOperationRecord {
    /// Journal identity.
    pub id: FileOperationId,
    /// What it did.
    pub kind: FileOperationKind,
    /// The path it acted on.
    pub source: PathBuf,
    /// Where the object went: the new path of a copy, move or rename, or
    /// the object in the trash.
    pub destination: Option<PathBuf>,
    /// Where it stands.
    pub state: FileOperationState,
    /// Why it failed or how it was interrupted, or what of a moved source
    /// stayed behind.
    pub detail: Option<String>,
    /// When it started.
    pub started_at: Timestamp,
    /// When it settled.
    pub finished_at: Option<Timestamp>,
}

/// A finished operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOutcome {
    /// Its settled journal record.
    pub record: FileOperationRecord,
    /// The books a move or rename relinked, by the identity they keep.
    pub relinked: Vec<BookId>,
}

/// An operation was refused or failed.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// The target is a mapping hint: a guess nothing has checked.
    #[error("{} is only a guess at where the book is; confirm it before changing files", .0.display())]
    Guessed(PathBuf),
    /// The page was remembered only by name and could be another page.
    #[error("the page was remembered only by its name; open it before changing files")]
    NamedOnly,
    /// The target has no native place on this machine.
    #[error("the target has no place on this machine")]
    Unresolved,
    /// The target is a NeeView virtual place.
    #[error("the target is a virtual place, not a file")]
    Virtual,
    /// The page is an archive member, not a file.
    #[error("the page is inside an archive, not a file of its own")]
    InArchive,
    /// No evidence was recorded to check the object against.
    #[error("nothing has verified {}; look at it again before changing it", .0.display())]
    Unverified(PathBuf),
    /// The object at the path is not the one observed.
    #[error("{} has changed since it was looked at", .0.display())]
    Changed(PathBuf),
    /// Nothing is at the path.
    #[error("{} no longer exists", .0.display())]
    Missing(PathBuf),
    /// The destination is taken.
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    /// A new name is not one plain file name.
    #[error("{0:?} is not a file name")]
    InvalidName(OsString),
    /// A directory would go into itself.
    #[error("{} cannot go into itself", .0.display())]
    IntoItself(PathBuf),
    /// This platform has no trash this build can use, or the volume has
    /// none.
    #[error("{0}")]
    NoTrash(String),
    /// The catalog failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The filesystem refused.
    #[error("{}: {source}", .path.display())]
    Io {
        /// The path the filesystem refused.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
}

impl From<rusqlite::Error> for FileError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<serde_json::Error> for FileError {
    fn from(error: serde_json::Error) -> Self {
        Self::Store(error.into())
    }
}

/// A failure of the filesystem at `path`.
fn io_at(path: &Path) -> impl FnOnce(io::Error) -> FileError + '_ {
    move |source| FileError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Moves objects to a trash the user can restore them from.
pub trait Trash {
    /// Moves the object at `path`, which the caller verified, to the trash
    /// and returns where it went. `deleted_at` is recorded with it.
    ///
    /// # Errors
    ///
    /// Returns [`FileError::NoTrash`] when there is no trash for the path,
    /// and the filesystem failure otherwise.
    fn trash(&self, path: &Path, deleted_at: Timestamp) -> Result<PathBuf, FileError>;
}

/// The trash of a platform this build has none for: every request fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoTrash;

impl Trash for NoTrash {
    fn trash(&self, _path: &Path, _deleted_at: Timestamp) -> Result<PathBuf, FileError> {
        Err(FileError::NoTrash(
            "this platform has no trash Leafturn can use".into(),
        ))
    }
}

impl Catalog {
    /// Runs `operation` on `target`, journaled. The target is checked
    /// against its evidence first; a refused target starts nothing and is
    /// not journaled. A move or rename relinks the books at and below the
    /// path in the transaction that settles the record.
    ///
    /// # Errors
    ///
    /// Returns the refusal, the filesystem failure, which the journal
    /// records as failed, or the catalog failure.
    pub fn run_file_operation(
        &mut self,
        target: &FileTarget,
        operation: &FileOperation,
        trash: &dyn Trash,
        at: Timestamp,
    ) -> Result<FileOutcome, FileError> {
        let started = self.start_file_operation(target, operation, at)?;
        let done = started.perform(trash);
        self.finish_file_operation(&started, done)
    }

    /// Checks `target` and journals `operation` on it, refusing what
    /// [`Catalog::run_file_operation`] refuses. Nothing on disk changes
    /// until [`Started::perform`], which needs no catalog, so the catalog's
    /// writer can go on with other work meanwhile.
    pub(crate) fn start_file_operation(
        &mut self,
        target: &FileTarget,
        operation: &FileOperation,
        at: Timestamp,
    ) -> Result<Started, FileError> {
        let source = self.exact_place(target)?;
        let plan = plan(&source, operation)?;
        let id = self.begin(target, operation.kind(), &source, plan.destination(), at)?;
        Ok(Started {
            id,
            kind: operation.kind(),
            source,
            plan,
            at,
        })
    }

    /// Records how a started operation ended, relinking what a move or
    /// rename carried.
    pub(crate) fn finish_file_operation(
        &mut self,
        started: &Started,
        done: Result<Finished, Failure>,
    ) -> Result<FileOutcome, FileError> {
        self.settle(
            started.id,
            &started.source.path,
            started.kind,
            done,
            crate::journal::now(),
        )
    }

    /// The journal, newest first.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure.
    pub fn file_operations(&self) -> Result<Vec<FileOperationRecord>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT id, kind, source, destination, state, detail, started_at, finished_at
             FROM file_operation ORDER BY id DESC",
        )?;
        let mut rows = statement.query([])?;
        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            records.push(record_from_row(row)?);
        }
        Ok(records)
    }

    /// Settles every operation a crash left pending: a move or rename whose
    /// object already has its place, its destination there, its source gone
    /// and no partial copy staged, as done, relinking what it carried; any
    /// other as interrupted, removing the partial copy it staged. Also
    /// removes the partial copies failed operations could not remove.
    /// Returns the records it settled. Run it before anything else starts
    /// operations.
    ///
    /// # Errors
    ///
    /// Returns the catalog failure, or the first partial copy that could not
    /// be removed. Its record stays as it is, for the next start; the others
    /// are recovered all the same.
    pub fn recover_file_operations(
        &mut self,
        at: Timestamp,
    ) -> Result<Vec<FileOperationRecord>, FileError> {
        let unsettled: Vec<FileOperationRecord> = {
            let mut statement = self.connection.prepare(
                "SELECT id, kind, source, destination, state, detail, started_at, finished_at
                 FROM file_operation WHERE state = 'pending' OR left_copy = 1 ORDER BY id DESC",
            )?;
            let mut rows = statement.query([])?;
            let mut unsettled = Vec::new();
            while let Some(row) = rows.next()? {
                unsettled.push(record_from_row(row)?);
            }
            unsettled
        };
        let mut recovered = Vec::new();
        let mut stuck = None;
        for mut record in unsettled {
            if let Some(destination) = landed(&record) {
                let note = "it ended before the program stopped, and was recorded on recovery";
                let done = Finished::at(&destination, Some(note.into()));
                let outcome = self.settle(record.id, &record.source, record.kind, Ok(done), at)?;
                recovered.push(outcome.record);
                continue;
            }
            // A rename never stages a copy; a move across volumes does.
            if let (Some(destination), FileOperationKind::Copy | FileOperationKind::Move) =
                (&record.destination, record.kind)
            {
                let staging = staging_path(destination, record.id);
                if let Err(error) = discard(&staging) {
                    stuck.get_or_insert_with(|| io_at(&staging)(error));
                    continue;
                }
            }
            if record.state != FileOperationState::Pending {
                self.connection.execute(
                    "UPDATE file_operation SET left_copy = 0 WHERE id = ?1",
                    [record.id.0],
                )?;
                continue;
            }
            let detail = "interrupted before it was recorded as finished";
            self.connection.execute(
                "UPDATE file_operation SET state = 'interrupted', detail = ?2, finished_at = ?3
                 WHERE id = ?1",
                params![record.id.0, detail, at.0],
            )?;
            record.state = FileOperationState::Interrupted;
            record.detail = Some(detail.into());
            record.finished_at = Some(at);
            recovered.push(record);
        }
        stuck.map_or(Ok(recovered), Err)
    }

    /// The exact path and evidence `target` names, or the refusal.
    fn exact_place(&self, target: &FileTarget) -> Result<Verified, FileError> {
        let (path, evidence) = match target {
            FileTarget::Observed { path, evidence } => (path.clone(), *evidence),
            FileTarget::Book { book, evidence } => {
                let found = self.book(*book)?.ok_or(StoreError::UnknownBook(*book))?;
                match found.resolution {
                    BookResolution::Mapped {
                        path,
                        confirmed: true,
                    } => (path, *evidence),
                    BookResolution::Mapped { path, .. } => return Err(FileError::Guessed(path)),
                    BookResolution::Unresolved => return Err(FileError::Unresolved),
                    BookResolution::Virtual => return Err(FileError::Virtual),
                }
            }
            FileTarget::Location(location) => {
                let place = self
                    .location(*location)?
                    .ok_or(StoreError::UnknownLocation(*location))?;
                match place.state {
                    LocationState::Native {
                        path,
                        evidence: Some(evidence),
                        ..
                    } => (path, evidence),
                    LocationState::Native { path, .. } => return Err(FileError::Unverified(path)),
                    LocationState::MappedHint(path) => return Err(FileError::Guessed(path)),
                    LocationState::Unresolved => return Err(FileError::Unresolved),
                    LocationState::Virtual => return Err(FileError::Virtual),
                }
            }
            FileTarget::Page(SavedOccurrence::LegacyFirstMatch(_)) => {
                return Err(FileError::NamedOnly);
            }
            FileTarget::Page(SavedOccurrence::Exact(locator)) => {
                let (PageSelector::Loose | PageSelector::File(_), PageEvidence::File(evidence)) =
                    (&locator.occurrence.selector, locator.occurrence.evidence)
                else {
                    return Err(FileError::InArchive);
                };
                (page_place(locator)?, evidence)
            }
        };
        if !path.is_absolute() {
            return Err(StoreError::RelativePath(path).into());
        }
        let path = normalize(&path);
        match FileSource::path_stamp(&path) {
            Ok(current) if current == evidence => Ok(Verified { path, evidence }),
            Ok(_) => Err(FileError::Changed(path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(FileError::Missing(path)),
            Err(error) => Err(io_at(&path)(error)),
        }
    }

    /// Journals an operation about to start.
    fn begin(
        &mut self,
        target: &FileTarget,
        kind: FileOperationKind,
        source: &Verified,
        destination: Option<&Path>,
        at: Timestamp,
    ) -> Result<FileOperationId, FileError> {
        let path = encode_path(&source.path)?;
        let target = match target {
            FileTarget::Observed { .. } => json!({ "observed": path }),
            FileTarget::Book { book, .. } => json!({ "book": book.get() }),
            FileTarget::Location(location) => json!({ "location": location.get() }),
            FileTarget::Page(_) => json!({ "page": path }),
        };
        self.connection.execute(
            "INSERT INTO file_operation
                 (kind, target, source, destination, evidence, state, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
            params![
                kind.name(),
                target.to_string(),
                path,
                destination.map(encode_path).transpose()?,
                serde_json::to_string(&StoredStamp(source.evidence))?,
                at.0
            ],
        )?;
        Ok(FileOperationId(self.connection.last_insert_rowid()))
    }

    /// Records how an operation ended at `finished` and, after a move or
    /// rename, relinks the books and places it carried, in one transaction.
    fn settle(
        &mut self,
        id: FileOperationId,
        source: &Path,
        kind: FileOperationKind,
        done: Result<Finished, Failure>,
        finished: Timestamp,
    ) -> Result<FileOutcome, FileError> {
        let Finished { destination, note } = match done {
            Ok(done) => done,
            Err(Failure { error, left_copy }) => {
                self.connection.execute(
                    "UPDATE file_operation
                     SET state = 'failed', detail = ?2, finished_at = ?3, left_copy = ?4
                     WHERE id = ?1",
                    params![id.0, error.to_string(), finished.0, left_copy],
                )?;
                return Err(error);
            }
        };
        let relinked = self.write(|writer| {
            writer.transaction.execute(
                "UPDATE file_operation SET state = 'done', destination = ?2, detail = ?3,
                     finished_at = ?4
                 WHERE id = ?1",
                params![
                    id.0,
                    destination.as_deref().map(encode_path).transpose()?,
                    note,
                    finished.0
                ],
            )?;
            let Some(to) = destination
                .as_deref()
                .filter(|_| matches!(kind, FileOperationKind::Move | FileOperationKind::Rename))
            else {
                return Ok(Vec::new());
            };
            let mut relinked = Vec::new();
            for (book, path) in books_at_or_below(&writer.transaction, source)? {
                let below = path
                    .strip_prefix(source)
                    .expect("selected below the source");
                relinked.push(writer.relink(book, &to.join(below))?);
            }
            writer.move_places(source, to)?;
            Ok(relinked)
        })?;
        let record = self.file_operation(id)?.expect("the settled record exists");
        Ok(FileOutcome { record, relinked })
    }

    fn file_operation(
        &self,
        id: FileOperationId,
    ) -> Result<Option<FileOperationRecord>, StoreError> {
        self.connection
            .query_row(
                "SELECT id, kind, source, destination, state, detail, started_at, finished_at
                 FROM file_operation WHERE id = ?1",
                [id.0],
                |row| Ok(record_from_row(row)),
            )
            .optional()?
            .transpose()
    }
}

/// An operation journaled and checked, whose filesystem work is next.
pub(crate) struct Started {
    id: FileOperationId,
    kind: FileOperationKind,
    source: Verified,
    plan: Plan,
    at: Timestamp,
}

impl Started {
    /// Does the operation's filesystem work, which may take long and needs
    /// no catalog.
    pub(crate) fn perform(&self, trash: &dyn Trash) -> Result<Finished, Failure> {
        let source = &self.source.path;
        match &self.plan {
            Plan::Copy(destination) => {
                copy_into_place(source, destination, &staging_path(destination, self.id))
                    .map(|note| Finished::at(destination, note))
            }
            Plan::Move(destination) => move_into_place(
                &self.source,
                destination,
                &staging_path(destination, self.id),
            )
            .map(|note| Finished::at(destination, note)),
            Plan::Delete => match remove_tree(source) {
                Ok(()) => Ok(Finished {
                    destination: None,
                    note: flushed(parent(source)),
                }),
                Err(error) => Err(io_at(source)(error).into()),
            },
            Plan::Trash => match trash.trash(source, self.at) {
                Ok(trashed) => Ok(Finished::at(&trashed, None)),
                Err(error) => Err(error.into()),
            },
        }
    }
}

/// How an operation that did not go through ended.
#[derive(Debug)]
pub(crate) struct Failure {
    error: FileError,
    /// Whether its partial copy could not be removed, so recovery removes
    /// it later.
    left_copy: bool,
}

impl From<FileError> for Failure {
    fn from(error: FileError) -> Self {
        Self {
            error,
            left_copy: false,
        }
    }
}

/// How an operation that went through ended.
pub(crate) struct Finished {
    /// Where the object went.
    destination: Option<PathBuf>,
    /// What did not go as it should once the object was in its place: a
    /// moved source that stayed behind, or a folder not flushed to disk.
    note: Option<String>,
}

impl Finished {
    fn at(destination: &Path, note: Option<String>) -> Self {
        Self {
            destination: Some(destination.to_owned()),
            note,
        }
    }
}

/// The exact path an operation acts on and the evidence it matched.
struct Verified {
    path: PathBuf,
    evidence: FileStamp,
}

fn record_from_row(row: &rusqlite::Row<'_>) -> Result<FileOperationRecord, StoreError> {
    let corrupt = |detail: String| StoreError::Corrupt {
        table: "file_operation",
        detail,
    };
    let kind: String = row.get(1)?;
    let state: String = row.get(4)?;
    Ok(FileOperationRecord {
        id: FileOperationId(row.get(0)?),
        kind: FileOperationKind::named(&kind).ok_or_else(|| corrupt(format!("kind {kind:?}")))?,
        source: decode_path(&row.get::<_, String>(2)?)?,
        destination: row
            .get::<_, Option<String>>(3)?
            .as_deref()
            .map(decode_path)
            .transpose()?,
        state: FileOperationState::named(&state)
            .ok_or_else(|| corrupt(format!("state {state:?}")))?,
        detail: row.get(5)?,
        started_at: Timestamp(row.get(6)?),
        finished_at: row.get::<_, Option<i64>>(7)?.map(Timestamp),
    })
}

/// Where a pending move or rename already put its object, if it did: its
/// destination is there, its source is gone and, after a move, no partial
/// copy waits under its staging name. Something else may have taken a
/// copy's destination, so a copy never counts as landed.
fn landed(record: &FileOperationRecord) -> Option<PathBuf> {
    if record.state != FileOperationState::Pending {
        return None;
    }
    let destination = record.destination.as_ref()?;
    let gone = |path: &Path| {
        matches!(
            fs::symlink_metadata(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        )
    };
    let unstaged = match record.kind {
        FileOperationKind::Rename => true,
        FileOperationKind::Move => gone(&staging_path(destination, record.id)),
        FileOperationKind::Copy | FileOperationKind::Delete | FileOperationKind::Trash => {
            return None;
        }
    };
    (fs::symlink_metadata(destination).is_ok() && gone(&record.source) && unstaged)
        .then(|| destination.clone())
}

/// The confirmed books at `source` or below it, with their paths.
fn books_at_or_below(
    connection: &rusqlite::Connection,
    source: &Path,
) -> Result<Vec<(BookId, PathBuf)>, StoreError> {
    let mut statement =
        connection.prepare("SELECT id, mapped_path FROM book WHERE resolution = 'native'")?;
    let mut rows = statement.query([])?;
    let mut books = Vec::new();
    while let Some(row) = rows.next()? {
        let path = decode_path(&row.get::<_, String>(1)?)?;
        if path.starts_with(source) {
            books.push((BookId::new(row.get(0)?), path));
        }
    }
    books.sort();
    Ok(books)
}

/// What an operation will do, once its destination is known to be free.
enum Plan {
    /// Copy to this path.
    Copy(PathBuf),
    /// Move or rename to this path.
    Move(PathBuf),
    /// Delete for good.
    Delete,
    /// Move to the trash.
    Trash,
}

impl Plan {
    fn destination(&self) -> Option<&Path> {
        match self {
            Self::Copy(path) | Self::Move(path) => Some(path),
            Self::Delete | Self::Trash => None,
        }
    }
}

/// Where `operation` puts the object at `source`, refusing a name that is
/// not one file name, a directory going into itself and a taken name.
fn plan(source: &Verified, operation: &FileOperation) -> Result<Plan, FileError> {
    let into = |into: &Path| -> Result<PathBuf, FileError> {
        if !into.is_absolute() {
            return Err(StoreError::RelativePath(into.to_owned()).into());
        }
        let name = source
            .path
            .file_name()
            .expect("a path with a stamp ends in a name");
        // A link is moved itself, so only the folders above it are resolved.
        let real_into = fs::canonicalize(into).map_err(io_at(into))?;
        if !fs::metadata(&real_into).map_err(io_at(into))?.is_dir() {
            return Err(io_at(into)(io::ErrorKind::NotADirectory.into()));
        }
        let folder = parent(&source.path);
        let real_source = fs::canonicalize(folder).map_err(io_at(folder))?.join(name);
        if real_into.starts_with(&real_source) {
            return Err(FileError::IntoItself(source.path.clone()));
        }
        Ok(normalize(into).join(name))
    };
    let (destination, copy) = match operation {
        FileOperation::Delete => return Ok(Plan::Delete),
        FileOperation::Trash => return Ok(Plan::Trash),
        FileOperation::Rename { name } if !is_file_name(name) => {
            return Err(FileError::InvalidName(name.clone()));
        }
        FileOperation::Rename { name } => (source.path.with_file_name(name), false),
        FileOperation::Copy { into: directory } => (into(directory)?, true),
        FileOperation::Move { into: directory } => (into(directory)?, false),
    };
    match fs::symlink_metadata(&destination) {
        Ok(_) => Err(FileError::Exists(destination)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(if copy {
            Plan::Copy(destination)
        } else {
            Plan::Move(destination)
        }),
        Err(error) => Err(io_at(&destination)(error)),
    }
}

/// The name a copy is built under before it takes its place:
/// `.leafturn-copy-<operation>` beside the destination.
fn staging_path(destination: &Path, id: FileOperationId) -> PathBuf {
    destination.with_file_name(format!(".leafturn-copy-{}", id.0))
}

/// Copies `source` to `staging`, then gives the copy its place. Returns
/// what did not go as it should once it had its place.
fn copy_into_place(
    source: &Path,
    destination: &Path,
    staging: &Path,
) -> Result<Option<String>, Failure> {
    let staged = stage(source, staging)?;
    let placed = place(staging, destination).map_err(|error| discarded(staging, error))?;
    Ok(notes([staged, placed]))
}

/// Renames `source` to `destination`, or copies it and removes the source
/// when they are on different volumes. The rename, or the copy taking its
/// place, is the move: what does not go as it should after it is returned,
/// not failed.
fn move_into_place(
    source: &Verified,
    destination: &Path,
    staging: &Path,
) -> Result<Option<String>, Failure> {
    match rename_no_replace(&source.path, destination) {
        Ok(()) => {
            let (to, from) = (parent(destination), parent(&source.path));
            Ok(if to == from {
                flushed(to)
            } else {
                notes([flushed(to), flushed(from)])
            })
        }
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            move_by_copy(source, destination, staging)
        }
        Err(error) => Err(not_placed(error, destination, &source.path).into()),
    }
}

/// Copies `source` to `destination` through `staging`, checks the source
/// against its evidence again and only then removes it. Once the copy has
/// its place the move is done, so a source that cannot then be removed in
/// full is what this returns, not a failure.
fn move_by_copy(
    source: &Verified,
    destination: &Path,
    staging: &Path,
) -> Result<Option<String>, Failure> {
    let staged = stage(&source.path, staging)?;
    let placed = match FileSource::path_stamp(&source.path) {
        Ok(current) if current == source.evidence => place(staging, destination),
        Ok(_) => Err(FileError::Changed(source.path.clone())),
        Err(error) => Err(io_at(&source.path)(error)),
    };
    let placed = placed.map_err(|error| discarded(staging, error))?;
    let removed = match remove_tree(&source.path) {
        Ok(()) => flushed(parent(&source.path)),
        Err(error) => Some(format!(
            "the copy took its place, but {} could not be removed: {error}",
            source.path.display()
        )),
    };
    Ok(notes([staged, placed, removed]))
}

/// Copies `source` to `staging`, a name only this operation uses. The copy
/// creates that name exclusively, so a name already taken is reported and
/// whatever is there stays; once the name is the copy's, a partial copy is
/// removed. Returns the note that folders of the copy were not flushed to
/// disk, when they could not be.
fn stage(source: &Path, staging: &Path) -> Result<Option<String>, Failure> {
    match copy_tree(source, staging) {
        Ok(unflushed) => Ok(unflushed
            .map(|error| format!("the folders of the copy were not flushed to disk: {error}"))),
        Err(CopyFailure::Unmade(error))
            if error.kind() == io::ErrorKind::AlreadyExists
                // Windows can report ACCESS_DENIED for CREATE_NEW on a directory.
                || (cfg!(windows)
                    && error.kind() == io::ErrorKind::PermissionDenied
                    && fs::symlink_metadata(staging).is_ok()) =>
        {
            Err(FileError::Exists(staging.to_owned()).into())
        }
        Err(CopyFailure::Unmade(error)) => Err(io_at(source)(error).into()),
        Err(CopyFailure::Partial(error)) => Err(discarded(staging, io_at(source)(error))),
    }
}

/// Renames a staged copy to its destination without replacing anything.
/// The rename puts the copy in its place; a folder not flushed to disk
/// after it is returned.
fn place(staging: &Path, destination: &Path) -> Result<Option<String>, FileError> {
    rename_no_replace(staging, destination)
        .map_err(|error| not_placed(error, destination, destination))?;
    Ok(flushed(parent(destination)))
}

/// Flushes the entries of `directory` to disk, or says why they may not be.
fn flushed(directory: &Path) -> Option<String> {
    sync_directory(directory)
        .err()
        .map(|error| format!("{} was not flushed to disk: {error}", directory.display()))
}

/// The notes there are, in one.
fn notes<const N: usize>(notes: [Option<String>; N]) -> Option<String> {
    let notes: Vec<String> = notes.into_iter().flatten().collect();
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// Why a rename into `destination` failed: the name was taken after all,
/// or the filesystem refused at `path`.
fn not_placed(error: io::Error, destination: &Path, path: &Path) -> FileError {
    if error.kind() == io::ErrorKind::AlreadyExists {
        FileError::Exists(destination.to_owned())
    } else {
        io_at(path)(error)
    }
}

/// `error`, once the partial copy at `staging` is removed; a copy that
/// cannot be removed stays for recovery, and `error` is still what the
/// caller sees.
fn discarded(staging: &Path, error: FileError) -> Failure {
    Failure {
        error,
        left_copy: discard(staging).is_err(),
    }
}

/// Removes a partial copy, if there is one.
fn discard(staging: &Path) -> io::Result<()> {
    match remove_staging(staging) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Removes a staged copy. The copy keeps its source's permissions, so a
/// folder of it may be read-only on Unix, which keeps what is in it from
/// being removed, and a file read-only on Windows, which keeps it from
/// being removed: each is made writable first.
fn remove_staging(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        #[cfg(windows)]
        if metadata.permissions().readonly() {
            let mut permissions = metadata.permissions();
            #[allow(clippy::permissions_set_readonly_false)] // The only flag Windows has.
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions)?;
        }
        return fs::remove_file(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    for entry in fs::read_dir(path)? {
        remove_staging(&entry?.path())?;
    }
    fs::remove_dir(path)
}

/// How far a copy that failed got.
#[derive(Debug)]
enum CopyFailure {
    /// Its target was not made, so whatever is there is not the copy's.
    Unmade(io::Error),
    /// Its target was made, and what there is of it is the copy's.
    Partial(io::Error),
}

impl From<CopyFailure> for io::Error {
    fn from(failure: CopyFailure) -> Self {
        match failure {
            CopyFailure::Unmade(error) | CopyFailure::Partial(error) => error,
        }
    }
}

/// Copies a file, a symbolic link or a directory tree to `target`, which
/// it creates exclusively, as it does everything in it, so two names one
/// volume takes for the same name fail the copy. A file keeps its
/// modification time. Each file and directory gets its permissions last,
/// so a read-only one can be written first, and is then flushed to disk
/// with them. A folder that cannot be flushed does not fail the copy: the
/// first such failure is returned.
fn copy_tree(source: &Path, target: &Path) -> Result<Option<io::Error>, CopyFailure> {
    let metadata = fs::symlink_metadata(source).map_err(CopyFailure::Unmade)?;
    let kind = metadata.file_type();
    if kind.is_dir() {
        fs::create_dir(target).map_err(CopyFailure::Unmade)?;
        copy_entries(source, target, metadata.permissions()).map_err(CopyFailure::Partial)
    } else if kind.is_file() {
        let mut copy = fs::File::create_new(target).map_err(CopyFailure::Unmade)?;
        fill_copy(&mut copy, source, &metadata).map_err(CopyFailure::Partial)?;
        Ok(None)
    } else if kind.is_symlink() {
        copy_link(source, target).map_err(CopyFailure::Unmade)?;
        Ok(None)
    } else {
        Err(CopyFailure::Unmade(io::Error::new(
            io::ErrorKind::Unsupported,
            "only files, folders and symbolic links can be copied",
        )))
    }
}

/// Copies what the directory `source` holds into `target`, then seals it.
/// Returns why a folder could not be flushed to disk, if one could not.
fn copy_entries(
    source: &Path,
    target: &Path,
    permissions: fs::Permissions,
) -> io::Result<Option<io::Error>> {
    let mut unflushed = None;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let inner = copy_tree(&entry.path(), &target.join(entry.file_name()))?;
        unflushed = unflushed.or(inner);
    }
    Ok(unflushed.or(seal_directory(target, permissions)?))
}

/// Writes the file `source` into its new `copy` and gives the copy its time
/// and permissions.
fn fill_copy(copy: &mut fs::File, source: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    io::copy(&mut fs::File::open(source)?, copy)?;
    copy.set_modified(metadata.modified()?)?;
    copy.set_permissions(metadata.permissions())?;
    copy.sync_all()
}

/// Gives a copied directory its permissions and flushes its entries to
/// disk, through one handle, so a read-only directory is still flushed.
/// Returns why the entries could not be flushed, as some filesystems
/// cannot flush a directory at all.
#[cfg(unix)]
fn seal_directory(directory: &Path, permissions: fs::Permissions) -> io::Result<Option<io::Error>> {
    let handle = fs::File::open(directory)?;
    handle.set_permissions(permissions)?;
    Ok(sync_directory_handle(&handle).err())
}

/// Flushes an open directory's entries to disk. A unit test can make it
/// fail, as filesystems that cannot flush a directory do.
#[cfg(unix)]
fn sync_directory_handle(handle: &fs::File) -> io::Result<()> {
    #[cfg(test)]
    if tests::DIRECTORY_SYNC_FAILS.get() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    handle.sync_all()
}

/// Gives a copied directory its permissions; Windows flushes directory
/// entries with the files in them.
#[cfg(not(unix))]
fn seal_directory(directory: &Path, permissions: fs::Permissions) -> io::Result<Option<io::Error>> {
    fs::set_permissions(directory, permissions)?;
    Ok(None)
}

#[cfg(unix)]
fn copy_link(source: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(source)?, target)
}

#[cfg(not(unix))]
fn copy_link(_source: &Path, _target: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symbolic links cannot be copied on this platform",
    ))
}

/// Removes a file or symbolic link, or a directory with everything in it.
/// A symbolic link to a directory removes the link, not the directory.
fn remove_tree(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Publishes a staged directory without replacing an existing destination.
/// Filesystems without an exclusive rename primitive return an error.
pub fn publish_directory(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        rename_no_replace(from, to)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        windows
    )))]
    {
        let _ = (from, to);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Renames `from` to `to`, failing with [`io::ErrorKind::AlreadyExists`]
/// rather than replacing anything at `to`.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        // The filesystem cannot rename without replacing. `NOTSUP` and
        // `OPNOTSUPP` are one value on Linux and two elsewhere, so this
        // compares them instead of matching both.
        Err(errno) if rename_falls_back(errno) => rename_checked(from, to),
        result => result.map_err(io::Error::from),
    }
}

/// Whether `renameat2` refused because this filesystem has no
/// no-replace rename, rather than because the name is taken.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_falls_back(errno: rustix::io::Errno) -> bool {
    errno == rustix::io::Errno::INVAL
        || errno == rustix::io::Errno::NOSYS
        || errno == rustix::io::Errno::NOTSUP
        || errno == rustix::io::Errno::OPNOTSUPP
}

#[cfg(windows)]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;

    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<u16>>()
    };
    let (from, to) = (wide(from), wide(to));
    // Without MOVEFILE_REPLACE_EXISTING an existing `to` fails the move, and
    // without MOVEFILE_COPY_ALLOWED another volume does.
    // SAFETY: both strings are NUL-terminated and outlive the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    rename_checked(from, to)
}

/// A rename that replaces nothing on a filesystem with no such rename. A
/// file is linked under its new name, which fails if the name is taken,
/// then unlinked from the old one. A directory is renamed once the name is
/// seen to be free; a directory made under that name in between would be
/// replaced only if empty, as a rename never replaces a full one.
#[cfg(not(windows))]
fn rename_checked(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(from)?.is_dir() {
        match fs::symlink_metadata(to) {
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        return fs::rename(from, to);
    }
    // `AT_SYMLINK_FOLLOW` is not set, so a symbolic link is linked as
    // itself. `hard_link` is not used: on some platforms it follows one.
    #[cfg(unix)]
    rustix::fs::linkat(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::AtFlags::empty(),
    )?;
    #[cfg(not(unix))]
    fs::hard_link(from, to)?;
    if let Err(error) = unlink_file(from) {
        // The new name was created. Drop it unless it is already gone, so
        // a failed rename does not leave a second link.
        match fs::remove_file(to) {
            Ok(()) => {}
            Err(cleanup) if cleanup.kind() == io::ErrorKind::NotFound => {}
            Err(cleanup) => return Err(cleanup),
        }
        return Err(error);
    }
    Ok(())
}

/// Removes `path`. A unit test can make removing the source fail after
/// the new name exists.
#[cfg(not(windows))]
fn unlink_file(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    if tests::SOURCE_UNLINK_FAILS.with(|fails| fails.get()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the source could not be unlinked",
        ));
    }
    fs::remove_file(path)
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

/// Makes the entries of `directory` durable.
#[cfg(unix)]
fn sync_directory(directory: &Path) -> io::Result<()> {
    fs::File::open(directory)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_directory: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
