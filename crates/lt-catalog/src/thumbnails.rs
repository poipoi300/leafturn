//! The profile-private thumbnail cache.
//!
//! A separate SQLite file holds the JPEG thumbnails, apart from the library
//! database that remembers history and bookmarks: they never share a file,
//! a connection or a schema, and this one can be deleted at any time. A cache
//! that is corrupt, or left by an older build, is recreated. A file that is
//! some other application's database, the library's included, is refused and
//! never touched. Nothing here writes to or reads from an operating system's
//! thumbnail store: [`OsThumbnailLocations`] refuses to open the cache in one.
//!
//! Identity is durable and exact. A thumbnail belongs to a page occurrence of
//! a source path at one revision, decoded by one set of providers, under one
//! scale-and-encoding generation. A changed revision or provider set never
//! serves the old thumbnail, and
//! [`ThumbnailCache::invalidate_source`] deletes what an older revision left.

use std::{
    collections::VecDeque,
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

use lt_core::locator::{
    ContainerStep, FileId, FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};

/// File name of the cache inside the profile's cache directory.
pub const FILE_NAME: &str = "thumbnails-v1.sqlite";

// "LTTC", in SQLite's big-endian application ID field. The library uses "LTLB".
const APPLICATION_ID: u32 = 0x4c54_5443;
const VERSION: i32 = 1;
/// Bytes a row costs beyond its blob: the key, the sizes and index entries.
const ROW_OVERHEAD: u64 = 160;
/// After going over the cap, evict down to this share of it.
const RECLAIM_PERCENT: u64 = 85;

/// The cache could not be opened or used.
#[derive(Debug, thiserror::Error)]
pub enum ThumbnailCacheError {
    /// SQLite could not complete the operation.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    /// The directory or file could not be prepared.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The directory is, or lies inside, an operating system's thumbnail store.
    #[error("{0:?} is an operating system thumbnail location, which this cache never uses")]
    OsThumbnailLocation(PathBuf),
    /// The file is a different application's database, including the library's.
    #[error("{0:?} is another application's database and is left untouched")]
    ForeignDatabase(PathBuf),
}

/// The paths where the operating system keeps its own thumbnails.
///
/// Leafturn's cache is its own: it neither writes into these stores nor reads
/// from them, so a thumbnail it makes never reaches Explorer, Finder or a
/// freedesktop file manager, and one of theirs is never trusted as a page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OsThumbnailLocations {
    roots: Vec<PathBuf>,
}

/// Directory names that mark an OS thumbnail store wherever they appear.
const OS_STORE_NAMES: [&str; 3] = [
    ".thumbnails",
    "com.apple.QuickLook.thumbnailcache",
    "Thumbs.db",
];

impl OsThumbnailLocations {
    /// The stores under a home directory, the freedesktop cache directory and
    /// the Windows local application data directory. Any may be unknown.
    #[must_use]
    pub fn new(
        home: Option<&Path>,
        xdg_cache: Option<&Path>,
        local_app_data: Option<&Path>,
    ) -> Self {
        let mut roots = Vec::new();
        if let Some(home) = home {
            roots.push(home.join(".cache").join("thumbnails"));
            roots.push(home.join(".thumbnails"));
            roots.push(home.join("Library").join("Caches").join(OS_STORE_NAMES[1]));
        }
        if let Some(cache) = xdg_cache {
            roots.push(cache.join("thumbnails"));
        }
        if let Some(local) = local_app_data {
            roots.push(local.join("Microsoft").join("Windows").join("Explorer"));
        }
        Self { roots }
    }

    /// The stores of the current user, from the environment.
    #[must_use]
    pub fn from_env() -> Self {
        let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        let home = var("HOME")
            .or_else(|| var("USERPROFILE"))
            .map(PathBuf::from);
        let xdg = var("XDG_CACHE_HOME").map(PathBuf::from);
        let local = var("LOCALAPPDATA").map(PathBuf::from);
        Self::new(home.as_deref(), xdg.as_deref(), local.as_deref())
    }

    /// Whether `path` is an OS thumbnail store or lies inside one. A relative
    /// path is taken from the current directory, `.` and `..` are folded, and
    /// symbolic links in the existing part of the path and of each store are
    /// resolved, so neither a link nor a `..` can disguise a store. Paths are
    /// compared by component, ignoring case where the platform's file
    /// systems usually do.
    #[must_use]
    pub fn contains(&self, path: &Path) -> bool {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let folded = fold_dots(&absolute);
        let candidates = [walk_links(&absolute), resolve_existing(&folded), folded];
        let roots: Vec<PathBuf> = self
            .roots
            .iter()
            .flat_map(|root| {
                let absolute = std::path::absolute(root).unwrap_or_else(|_| root.clone());
                let folded = fold_dots(&absolute);
                [walk_links(&absolute), resolve_existing(&folded), folded]
            })
            .collect();
        candidates.iter().any(|path| {
            path.components().any(|component| match component {
                Component::Normal(name) => OS_STORE_NAMES
                    .iter()
                    .any(|store| name.eq_ignore_ascii_case(store)),
                _ => false,
            }) || roots.iter().any(|root| starts_with(path, root))
        })
    }
}

/// Removes `.` and applies `..` to the component before it, without touching
/// the file system.
fn fold_dots(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match folded.components().next_back() {
                Some(Component::Normal(_)) => {
                    folded.pop();
                }
                // Nothing is above a root, and a leading `..` stays.
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => folded.push(component),
            },
            other => folded.push(other),
        }
    }
    folded
}

fn starts_with(path: &Path, root: &Path) -> bool {
    let mut path = path.components();
    root.components().all(|expected| {
        path.next().is_some_and(|actual| {
            if cfg!(any(windows, target_os = "macos")) {
                actual
                    .as_os_str()
                    .eq_ignore_ascii_case(expected.as_os_str())
            } else {
                actual == expected
            }
        })
    })
}

/// One owned component of a path being resolved.
enum Part {
    Root(OsString),
    Current,
    Parent,
    Name(OsString),
}

fn parts(path: &Path) -> impl DoubleEndedIterator<Item = Part> {
    path.components()
        .map(|component| match component {
            Component::Prefix(_) | Component::RootDir => {
                Part::Root(component.as_os_str().to_owned())
            }
            Component::CurDir => Part::Current,
            Component::ParentDir => Part::Parent,
            Component::Normal(name) => Part::Name(name.to_owned()),
        })
        .collect::<Vec<_>>()
        .into_iter()
}

/// Resolves `path` component by component, as the file system would: a
/// symbolic link, whether its target exists yet or not, is replaced by its
/// target before the next component, so a `..` after a link steps out of the
/// link's target, not out of the link's own directory. What does not exist
/// is kept as written.
fn walk_links(path: &Path) -> PathBuf {
    const MAX_LINKS: u8 = 40;
    let mut pending: VecDeque<Part> = parts(path).collect();
    let mut resolved = PathBuf::new();
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        match part {
            Part::Root(root) => resolved.push(root),
            Part::Current => {}
            Part::Parent => {
                resolved.pop();
            }
            Part::Name(name) => {
                let next = resolved.join(name);
                match fs::read_link(&next) {
                    Ok(target) if links < MAX_LINKS => {
                        links += 1;
                        // The target's components go in front of the rest.
                        for part in parts(&target).rev() {
                            pending.push_front(part);
                        }
                    }
                    _ => resolved = next,
                }
            }
        }
    }
    resolved
}

/// Resolves links in the longest existing prefix with the platform's own
/// canonicalisation, which also sees what a plain link walk cannot, such as
/// Windows junctions. The rest of the path is kept as written.
fn resolve_existing(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut head = path;
    loop {
        if let Ok(resolved) = fs::canonicalize(head) {
            return tail
                .iter()
                .rev()
                .fold(resolved, |path, name| path.join(name));
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                head = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// A thumbnail's durable identity.
///
/// `source` and `page` name the occurrence; `revision` is the evidence that the
/// bytes are the ones that were thumbnailed, by the providers that decoded
/// them; `generation` is the scale and encoding that made it
/// (`ThumbnailPolicy::generation` in `lt-raster`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThumbnailId {
    /// The source's path, whatever its revision.
    pub source: [u8; 32],
    /// The occurrence inside the source.
    pub page: [u8; 32],
    /// The stamp of the source alone: it changes for every page at once.
    pub source_revision: [u8; 32],
    /// The stamp of the source, of the occurrence's own evidence and of the
    /// providers that decoded it.
    pub revision: [u8; 32],
    /// Scale and encoding that make the pixels.
    pub generation: u32,
}

impl ThumbnailId {
    /// Identity of one page occurrence under one generation, decoded by
    /// `providers`: a stamp naming the providers, and their versions, that
    /// make the pixels. Any other stamp is another revision, so a provider's
    /// update or removal never serves what it made. Paths are hashed as the
    /// platform stores them, so a different build may miss; the cache is
    /// disposable and a miss only costs a regeneration.
    #[must_use]
    pub fn of(locator: &PageLocator, generation: u32, providers: &str) -> Self {
        let root = &locator.root;
        let mut source_revision = Sha256::new();
        source_revision.update(b"lt-thumbnail-source-revision-v1");
        hash_stamp(&mut source_revision, &root.stamp);
        let mut revision = source_revision.clone();
        revision.update(b"lt-thumbnail-revision-v2");
        hash_evidence(&mut revision, &locator.occurrence);
        revision.update(
            u64::try_from(providers.len())
                .expect("fits u64")
                .to_le_bytes(),
        );
        revision.update(providers.as_bytes());
        Self {
            source: Sha256::digest(
                [
                    b"lt-thumbnail-source-v1".as_slice(),
                    root.path.as_os_str().as_encoded_bytes(),
                ]
                .concat(),
            )
            .into(),
            page: page_digest(&locator.occurrence.selector),
            source_revision: source_revision.finalize().into(),
            revision: revision.finalize().into(),
            generation,
        }
    }
}

fn page_digest(selector: &PageSelector) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"lt-thumbnail-page-v1");
    match selector {
        PageSelector::Loose => hash.update([0]),
        PageSelector::File(path) => {
            hash.update([1]);
            hash.update(path.as_os_str().as_encoded_bytes());
        }
        PageSelector::Member {
            raw_name,
            duplicate,
        } => {
            hash.update([2]);
            hash.update(
                u64::try_from(raw_name.len())
                    .expect("fits u64")
                    .to_le_bytes(),
            );
            hash.update(raw_name);
            hash.update(duplicate.to_le_bytes());
        }
        PageSelector::Nested {
            containers,
            raw_name,
            duplicate,
        } => {
            hash.update([3]);
            hash.update(
                u64::try_from(containers.len())
                    .expect("fits u64")
                    .to_le_bytes(),
            );
            for step in containers.iter() {
                match step {
                    ContainerStep::File(path) => {
                        let bytes = path.as_os_str().as_encoded_bytes();
                        hash.update([1]);
                        hash.update(u64::try_from(bytes.len()).expect("fits u64").to_le_bytes());
                        hash.update(bytes);
                    }
                    ContainerStep::Member {
                        raw_name,
                        duplicate,
                    } => {
                        hash.update([2]);
                        hash.update(
                            u64::try_from(raw_name.len())
                                .expect("fits u64")
                                .to_le_bytes(),
                        );
                        hash.update(raw_name);
                        hash.update(duplicate.to_le_bytes());
                    }
                }
            }
            hash.update(
                u64::try_from(raw_name.len())
                    .expect("fits u64")
                    .to_le_bytes(),
            );
            hash.update(raw_name);
            hash.update(duplicate.to_le_bytes());
        }
    }
    hash.finalize().into()
}

fn hash_stamp(hash: &mut Sha256, stamp: &FileStamp) {
    let FileStamp {
        id,
        links,
        size,
        modified,
        changed,
    } = stamp;
    match id {
        Some(FileId { volume, file }) => {
            hash.update([1]);
            hash.update(volume.to_le_bytes());
            hash.update(file.to_le_bytes());
        }
        None => hash.update([0]),
    }
    hash.update(links.unwrap_or(u64::MAX).to_le_bytes());
    hash.update(size.to_le_bytes());
    match modified.map(|time| time.duration_since(std::time::UNIX_EPOCH)) {
        Some(Ok(after)) => {
            hash.update([1]);
            hash.update(after.as_nanos().to_le_bytes());
        }
        Some(Err(before)) => {
            hash.update([2]);
            hash.update(before.duration().as_nanos().to_le_bytes());
        }
        None => hash.update([0]),
    }
    match changed {
        Some((seconds, nanos)) => {
            hash.update([1]);
            hash.update(seconds.to_le_bytes());
            hash.update(nanos.to_le_bytes());
        }
        None => hash.update([0]),
    }
}

fn hash_evidence(hash: &mut Sha256, occurrence: &OccurrenceLocator) {
    match &occurrence.evidence {
        PageEvidence::File(stamp) => {
            hash.update([1]);
            hash_stamp(hash, stamp);
        }
        PageEvidence::Member { size, digest } => {
            hash.update([2]);
            hash.update(size.unwrap_or(u64::MAX).to_le_bytes());
            match digest {
                Some(digest) => {
                    hash.update([1]);
                    hash.update(digest);
                }
                None => hash.update([0]),
            }
        }
        PageEvidence::ZipMember { size, .. } => {
            // The root revision and exact occurrence already identify the
            // cached image. Preserve keys from records saved without a hint.
            hash.update([2]);
            hash.update(size.to_le_bytes());
            hash.update([0]);
        }
        PageEvidence::NestedMember {
            archive,
            size,
            digest,
        } => {
            hash.update([3]);
            match archive {
                Some(stamp) => {
                    hash.update([1]);
                    hash_stamp(hash, stamp);
                }
                None => hash.update([0]),
            }
            hash.update(size.unwrap_or(u64::MAX).to_le_bytes());
            match digest {
                Some(digest) => {
                    hash.update([1]);
                    hash.update(digest);
                }
                None => hash.update([0]),
            }
        }
    }
}

struct Inner {
    connection: Connection,
    bytes: u64,
    clock: i64,
}

/// A disposable, size-bounded store of JPEG thumbnails.
///
/// Every operation takes one lock, so worker threads may share it.
pub struct ThumbnailCache {
    inner: Mutex<Inner>,
    cap: u64,
}

/// How full a cache is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStats {
    /// Thumbnails stored.
    pub entries: u64,
    /// Bytes charged against the cap: each blob plus a fixed row cost.
    pub bytes: u64,
}

impl ThumbnailCache {
    /// Opens or creates the cache in `dir`, a directory private to the profile.
    ///
    /// # Errors
    ///
    /// Fails, before creating anything, when `dir` is an OS thumbnail store
    /// (see [`OsThumbnailLocations`]). Fails when the file is another
    /// application's database. A corrupt or outdated cache is recreated.
    pub fn open(
        dir: &Path,
        cap: u64,
        os: &OsThumbnailLocations,
    ) -> Result<Self, ThumbnailCacheError> {
        let path = dir.join(FILE_NAME);
        if os.contains(dir) || os.contains(&path) {
            return Err(ThumbnailCacheError::OsThumbnailLocation(dir.to_owned()));
        }
        fs::create_dir_all(dir)?;
        let (connection, bytes, clock) = match open_current(&path) {
            Ok(opened) => opened,
            Err(Unusable::Foreign) => return Err(ThumbnailCacheError::ForeignDatabase(path)),
            Err(Unusable::Other(error)) => return Err(error),
            Err(Unusable::Disposable) => {
                for suffix in ["", "-journal", "-wal", "-shm"] {
                    let mut name = path.clone().into_os_string();
                    name.push(suffix);
                    match fs::remove_file(&name) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                }
                match open_current(&path) {
                    Ok(opened) => opened,
                    Err(Unusable::Other(error)) => return Err(error),
                    Err(_) => return Err(ThumbnailCacheError::ForeignDatabase(path)),
                }
            }
        };
        Ok(Self {
            inner: Mutex::new(Inner {
                connection,
                bytes,
                clock,
            }),
            cap,
        })
    }

    /// The disk budget this cache keeps to.
    #[must_use]
    pub const fn cap(&self) -> u64 {
        self.cap
    }

    /// What the cache holds now.
    ///
    /// # Errors
    ///
    /// Fails when SQLite does.
    pub fn stats(&self) -> Result<CacheStats, ThumbnailCacheError> {
        let inner = self.lock();
        let entries: i64 =
            inner
                .connection
                .query_row("SELECT COUNT(*) FROM thumbnail", [], |row| row.get(0))?;
        Ok(CacheStats {
            entries: u64::try_from(entries).unwrap_or(0),
            bytes: inner.bytes,
        })
    }

    /// The JPEG stored for this identity, if its revision still matches. A row
    /// left by another revision is deleted rather than served.
    ///
    /// # Errors
    ///
    /// Fails when SQLite does.
    pub fn get(&self, id: &ThumbnailId) -> Result<Option<Vec<u8>>, ThumbnailCacheError> {
        let mut inner = self.lock();
        let row: Option<(Vec<u8>, Vec<u8>, i64)> = inner
            .connection
            .query_row(
                "SELECT revision, bytes, size FROM thumbnail
                 WHERE source = ?1 AND page = ?2 AND generation = ?3",
                params![id.source, id.page, id.generation],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((revision, bytes, size)) = row else {
            return Ok(None);
        };
        if revision != id.revision {
            inner.connection.execute(
                "DELETE FROM thumbnail WHERE source = ?1 AND page = ?2 AND generation = ?3",
                params![id.source, id.page, id.generation],
            )?;
            inner.bytes = inner.bytes.saturating_sub(u64::try_from(size).unwrap_or(0));
            return Ok(None);
        }
        let used = inner.tick();
        inner.connection.execute(
            "UPDATE thumbnail SET used = ?4 WHERE source = ?1 AND page = ?2 AND generation = ?3",
            params![id.source, id.page, id.generation, used],
        )?;
        Ok(Some(bytes))
    }

    /// Stores a thumbnail, replacing any under the same page and generation,
    /// then evicts the least recently used until the cache is back to 85% of
    /// its cap. Returns false, storing nothing, when this one alone would not
    /// fit.
    ///
    /// # Errors
    ///
    /// Fails when SQLite does.
    pub fn put(&self, id: &ThumbnailId, jpeg: &[u8]) -> Result<bool, ThumbnailCacheError> {
        let size = u64::try_from(jpeg.len()).expect("fits u64") + ROW_OVERHEAD;
        if size > self.cap {
            return Ok(false);
        }
        let mut inner = self.lock();
        let old: Option<i64> = inner
            .connection
            .query_row(
                "SELECT size FROM thumbnail WHERE source = ?1 AND page = ?2 AND generation = ?3",
                params![id.source, id.page, id.generation],
                |row| row.get(0),
            )
            .optional()?;
        let used = inner.tick();
        let transaction = inner.connection.unchecked_transaction()?;
        transaction.execute(
            "INSERT OR REPLACE INTO thumbnail
                 (source, page, generation, source_revision, revision, bytes, size, used)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id.source,
                id.page,
                id.generation,
                id.source_revision,
                id.revision,
                jpeg,
                i64::try_from(size).expect("fits i64"),
                used
            ],
        )?;
        transaction.commit()?;
        inner.bytes = inner
            .bytes
            .saturating_sub(old.map_or(0, |old| u64::try_from(old).unwrap_or(0)))
            + size;
        if inner.bytes > self.cap {
            // The row just stored is the newest and is never its own victim.
            inner.evict((self.cap / 100 * RECLAIM_PERCENT).max(size))?;
        }
        Ok(true)
    }

    /// Deletes what any source revision other than `current` left for a
    /// source, for every page at once. Call it when a source is seen to have
    /// changed, with the `source_revision` of its new thumbnail ids.
    ///
    /// # Errors
    ///
    /// Fails when SQLite does.
    pub fn invalidate_source(
        &self,
        source: &[u8; 32],
        current: &[u8; 32],
    ) -> Result<u64, ThumbnailCacheError> {
        self.delete_where(
            "source = ?1 AND source_revision <> ?2",
            params![source, current],
        )
    }

    /// Deletes every thumbnail of a source, for example when it is removed.
    ///
    /// # Errors
    ///
    /// Fails when SQLite does.
    pub fn forget_source(&self, source: &[u8; 32]) -> Result<u64, ThumbnailCacheError> {
        self.delete_where("source = ?1", params![source])
    }

    /// Deletes everything.
    ///
    /// # Errors
    ///
    /// Fails when SQLite does.
    pub fn clear(&self) -> Result<u64, ThumbnailCacheError> {
        self.delete_where("1 = 1", [])
    }

    fn delete_where(
        &self,
        condition: &str,
        arguments: impl rusqlite::Params + Copy,
    ) -> Result<u64, ThumbnailCacheError> {
        let mut inner = self.lock();
        let freed: i64 = inner.connection.query_row(
            &format!("SELECT COALESCE(SUM(size), 0) FROM thumbnail WHERE {condition}"),
            arguments,
            |row| row.get(0),
        )?;
        let removed = inner.connection.execute(
            &format!("DELETE FROM thumbnail WHERE {condition}"),
            arguments,
        )?;
        inner.bytes = inner
            .bytes
            .saturating_sub(u64::try_from(freed).unwrap_or(0));
        inner.shrink()?;
        Ok(u64::try_from(removed).expect("row count"))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Inner {
    fn tick(&mut self) -> i64 {
        self.clock += 1;
        self.clock
    }

    fn evict(&mut self, target: u64) -> Result<(), ThumbnailCacheError> {
        while self.bytes > target {
            let victim: Option<(Vec<u8>, Vec<u8>, i64, i64)> = self
                .connection
                .query_row(
                    "SELECT source, page, generation, size FROM thumbnail ORDER BY used LIMIT 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((source, page, generation, size)) = victim else {
                self.bytes = 0;
                break;
            };
            self.connection.execute(
                "DELETE FROM thumbnail WHERE source = ?1 AND page = ?2 AND generation = ?3",
                params![source, page, generation],
            )?;
            self.bytes = self.bytes.saturating_sub(u64::try_from(size).unwrap_or(0));
        }
        self.shrink()
    }

    /// Returns freed pages to the file system so the file follows the cap.
    fn shrink(&self) -> Result<(), ThumbnailCacheError> {
        self.connection
            .execute_batch("PRAGMA incremental_vacuum;")?;
        Ok(())
    }
}

enum Unusable {
    /// Not this cache's file, and not ours to delete.
    Foreign,
    /// A cache this build cannot use: corrupt, or from another version.
    Disposable,
    Other(ThumbnailCacheError),
}

/// Opens the file as this cache and totals what it holds. Damage in the
/// tables, not only in the header, makes the file disposable.
fn open_current(path: &Path) -> Result<(Connection, u64, i64), Unusable> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )
    .map_err(classify)?;
    // A file that is not a database fails on the first statement.
    let application_id: u32 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(classify)?;
    let version: i32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(classify)?;
    let has_schema: bool = connection
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
            row.get(0)
        })
        .map_err(classify)?;
    match (application_id, version, has_schema) {
        (0, 0, false) => create(&connection).map_err(classify)?,
        (APPLICATION_ID, VERSION, true) => {}
        (APPLICATION_ID, _, _) => return Err(Unusable::Disposable),
        _ => return Err(Unusable::Foreign),
    }
    connection
        .execute_batch(
            "PRAGMA synchronous = OFF;
             PRAGMA journal_mode = MEMORY;
             PRAGMA trusted_schema = OFF;",
        )
        .map_err(classify)?;
    let (bytes, clock): (i64, i64) = connection
        .query_row(
            "SELECT COALESCE(SUM(size), 0), COALESCE(MAX(used), 0) FROM thumbnail",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(classify)?;
    Ok((connection, u64::try_from(bytes).unwrap_or(0), clock))
}

/// A file that SQLite calls corrupt or not a database is a cache to recreate.
fn classify(error: rusqlite::Error) -> Unusable {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    match error.sqlite_error_code() {
        Some(NotADatabase | DatabaseCorrupt) => Unusable::Disposable,
        _ => Unusable::Other(ThumbnailCacheError::Sqlite(error)),
    }
}

fn create(connection: &Connection) -> rusqlite::Result<()> {
    // Incremental vacuum must be chosen before the first table exists.
    connection.execute_batch(&format!(
        "PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA application_id = {APPLICATION_ID};
         CREATE TABLE thumbnail (
             source BLOB NOT NULL,
             page BLOB NOT NULL,
             generation INTEGER NOT NULL,
             source_revision BLOB NOT NULL,
             revision BLOB NOT NULL,
             bytes BLOB NOT NULL,
             size INTEGER NOT NULL,
             used INTEGER NOT NULL,
             PRIMARY KEY (source, page, generation)
         ) WITHOUT ROWID;
         CREATE INDEX thumbnail_used ON thumbnail (used);
         CREATE INDEX thumbnail_revision ON thumbnail (source, source_revision);
         PRAGMA user_version = {VERSION};"
    ))
}

#[cfg(test)]
#[path = "thumbnails/tests.rs"]
mod tests;
