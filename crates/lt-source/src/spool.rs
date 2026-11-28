//! Cumulative ancestry budgets and private quota-charged spooling.
//!
//! Compressed and solid inner archives cannot be sliced directly out of their
//! parent container. [`Spool`] extracts them into a single private directory
//! owned by the book, using generated opaque file names (never archive member
//! names), enforcing [`AncestryBudget`] limits on every streamed chunk, and
//! removing every partial and completed spool file deterministically.

use std::{
    collections::hash_map::RandomState,
    fs,
    hash::BuildHasher as _,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use lt_core::archive_budget::{BudgetLimit, NestedArchiveLimits};

use crate::{ByteSource, FileSource, SeekClass};

const STREAM_CHUNK_BYTES: usize = 64 << 10;
const CREATE_RETRIES: usize = 16;

/// Snapshot of cumulative counters recorded by an [`AncestryBudget`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BudgetUsage {
    /// Cumulative entries examined across the ancestry.
    pub entries: u64,
    /// Cumulative bytes read across all sources in the ancestry.
    pub read_bytes: u64,
    /// Cumulative physical compressed input bytes fed into decompression.
    pub compressed_bytes: u64,
    /// Cumulative decompressed output bytes produced across the ancestry.
    pub expanded_bytes: u64,
    /// Current disk bytes held in the private spool.
    pub spool_bytes: u64,
}

/// Cumulative resource budget shared across an entire nested book ancestry.
///
/// Counters never reset when descending into an inner container or advancing
/// to a sibling container.
#[derive(Debug)]
pub struct AncestryBudget {
    limits: NestedArchiveLimits,
    entries: AtomicU64,
    read_bytes: AtomicU64,
    compressed_bytes: AtomicU64,
    expanded_bytes: AtomicU64,
    spool_bytes: AtomicU64,
}

impl AncestryBudget {
    /// Starts a fresh cumulative budget with `limits`.
    #[must_use]
    pub const fn new(limits: NestedArchiveLimits) -> Self {
        Self {
            limits,
            entries: AtomicU64::new(0),
            read_bytes: AtomicU64::new(0),
            compressed_bytes: AtomicU64::new(0),
            expanded_bytes: AtomicU64::new(0),
            spool_bytes: AtomicU64::new(0),
        }
    }

    /// Configured limits for this ancestry.
    #[must_use]
    pub const fn limits(&self) -> NestedArchiveLimits {
        self.limits
    }

    /// Snapshot of cumulative usage so far.
    #[must_use]
    pub fn usage(&self) -> BudgetUsage {
        BudgetUsage {
            entries: self.entries.load(Ordering::Acquire),
            read_bytes: self.read_bytes.load(Ordering::Acquire),
            compressed_bytes: self.compressed_bytes.load(Ordering::Acquire),
            expanded_bytes: self.expanded_bytes.load(Ordering::Acquire),
            spool_bytes: self.spool_bytes.load(Ordering::Acquire),
        }
    }

    /// Verifies that nesting level `depth` (outer container = 0) is allowed.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetLimit::Depth`] when `depth > self.limits.max_depth`.
    pub const fn check_depth(&self, depth: u32) -> Result<(), BudgetLimit> {
        if depth > self.limits.max_depth {
            Err(BudgetLimit::Depth {
                depth,
                limit: self.limits.max_depth,
            })
        } else {
            Ok(())
        }
    }

    /// Charges `count` examined entries against the cumulative entry cap.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetLimit::Entries`] if charging would exceed `max_entries`.
    pub fn charge_entries(&self, count: u64) -> Result<(), BudgetLimit> {
        charge_bounded(&self.entries, count, self.limits.max_entries).map_err(|attempted| {
            BudgetLimit::Entries {
                count: attempted,
                limit: self.limits.max_entries,
            }
        })?;
        Ok(())
    }

    /// Charges `bytes` read against the cumulative read cap.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetLimit::ReadBytes`] if charging would exceed `max_read_bytes`.
    pub fn charge_read(&self, bytes: u64) -> Result<(), BudgetLimit> {
        charge_bounded(&self.read_bytes, bytes, self.limits.max_read_bytes).map_err(
            |attempted| BudgetLimit::ReadBytes {
                bytes: attempted,
                limit: self.limits.max_read_bytes,
            },
        )?;
        Ok(())
    }

    /// Records `bytes` of physical (non-spool) compressed input read for decompression.
    pub fn record_compressed(&self, bytes: u64) {
        self.compressed_bytes.fetch_add(bytes, Ordering::AcqRel);
    }

    /// Charges `bytes` of decompressed output against `max_expanded_bytes` and
    /// `max_expansion_ratio`.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetLimit::ExpandedBytes`] or [`BudgetLimit::ExpansionRatio`].
    pub fn charge_expanded(&self, bytes: u64) -> Result<(), BudgetLimit> {
        let total = charge_bounded(&self.expanded_bytes, bytes, self.limits.max_expanded_bytes)
            .map_err(|attempted| BudgetLimit::ExpandedBytes {
                bytes: attempted,
                limit: self.limits.max_expanded_bytes,
            })?;
        if total > self.limits.ratio_grace_bytes() {
            let compressed = self.compressed_bytes.load(Ordering::Acquire);
            let allowed = compressed
                .max(1)
                .saturating_mul(u64::from(self.limits.max_expansion_ratio));
            if total > allowed {
                return Err(BudgetLimit::ExpansionRatio {
                    expanded: total,
                    compressed,
                    limit: self.limits.max_expansion_ratio,
                });
            }
        }
        Ok(())
    }

    /// Charges `bytes` about to be written to the private spool.
    ///
    /// # Errors
    ///
    /// Returns [`BudgetLimit::SpoolBytes`] if writing would exceed `max_spool_bytes`.
    pub fn charge_spool(&self, bytes: u64) -> Result<(), BudgetLimit> {
        charge_bounded(&self.spool_bytes, bytes, self.limits.max_spool_bytes).map_err(
            |attempted| BudgetLimit::SpoolBytes {
                bytes: attempted,
                limit: self.limits.max_spool_bytes,
            },
        )?;
        Ok(())
    }

    /// Releases `bytes` from the spool counter after deleting a partial file.
    pub fn release_spool(&self, bytes: u64) {
        let _ = self
            .spool_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(bytes))
            });
    }

    /// Remaining bytes that may still be written to the private spool.
    #[must_use]
    pub fn remaining_spool_bytes(&self) -> u64 {
        self.limits
            .max_spool_bytes
            .saturating_sub(self.spool_bytes.load(Ordering::Acquire))
    }

    /// Remaining bytes that may still be produced by decompression.
    #[must_use]
    pub fn remaining_expanded_bytes(&self) -> u64 {
        self.limits
            .max_expanded_bytes
            .saturating_sub(self.expanded_bytes.load(Ordering::Acquire))
    }
}

fn charge_bounded(counter: &AtomicU64, delta: u64, limit: u64) -> Result<u64, u64> {
    let mut attempted = 0;
    counter
        .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            let next = current.checked_add(delta);
            match next {
                Some(next) if next <= limit => Some(next),
                _ => {
                    attempted = current.saturating_add(delta);
                    None
                }
            }
        })
        .map(|previous| previous + delta)
        .map_err(|_| attempted)
}

/// Recovers a [`BudgetLimit`] wrapped inside an `io::Error` by [`BudgetSource`].
#[must_use]
pub fn extract_budget_limit(error: &io::Error) -> Option<BudgetLimit> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<BudgetLimit>())
        .copied()
}

/// A [`ByteSource`] adapter that charges reads to a shared [`AncestryBudget`].
#[derive(Clone, Debug)]
pub struct BudgetSource<S> {
    inner: S,
    budget: Arc<AncestryBudget>,
    counts_as_compressed: bool,
}

impl<S> BudgetSource<S> {
    /// Wraps `inner`, charging every read to `budget`.
    ///
    /// Set `counts_as_compressed` to `true` when reading physical (non-spool)
    /// compressed bytes that feed a decompressor, and `false` for directory
    /// metadata or reads from already-spooled files.
    #[must_use]
    pub const fn new(inner: S, budget: Arc<AncestryBudget>, counts_as_compressed: bool) -> Self {
        Self {
            inner,
            budget,
            counts_as_compressed,
        }
    }
}

impl<S: ByteSource> ByteSource for BudgetSource<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read_at(offset, buf)?;
        if count > 0 {
            let bytes = count as u64;
            self.budget.charge_read(bytes).map_err(io::Error::other)?;
            if self.counts_as_compressed {
                self.budget.record_compressed(bytes);
            }
        }
        Ok(count)
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

/// Why spooling an inner archive failed.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    /// A cumulative ancestry or disk-quota budget was exceeded.
    #[error(transparent)]
    Budget(#[from] BudgetLimit),
    /// A filesystem or stream IO failure occurred.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A private, quota-charged spool directory owned by one book ancestry.
///
/// The directory is created lazily on the first [`Self::spool_reader`] call, so
/// books whose inner archives are stored uncompressed create nothing on disk.
/// All spooled files use generated opaque names and are removed along with the
/// directory when the last reference to the spool drops.
#[derive(Debug)]
pub struct Spool {
    id: u64,
    base_dir: PathBuf,
    dir: Mutex<Option<OpenDir>>,
    /// Names of the files this spool owns in its directory.
    files: Mutex<Vec<String>>,
    next_ordinal: AtomicU64,
}

static NEXT_SPOOL_ID: AtomicU64 = AtomicU64::new(1);

/// The private directory and the handle every later file operation goes
/// through, so a path that is replaced afterwards is never followed.
#[derive(Debug)]
struct OpenDir {
    path: PathBuf,
    handle: Arc<Dir>,
    #[cfg(target_os = "linux")]
    parent: Dir,
    #[cfg(target_os = "linux")]
    name: String,
}

/// An opaque name for one file written by [`Spool::write_file`], valid only
/// for the spool that wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpoolFile {
    owner: u64,
    name: String,
}

impl SpoolFile {
    /// The generated file name, never derived from archive content.
    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.name
    }
}

impl Spool {
    /// Prepares a lazy private spool under `base_dir` (or the OS temp directory).
    #[must_use]
    pub fn new(base_dir: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_SPOOL_ID.fetch_add(1, Ordering::Relaxed),
            base_dir: base_dir.unwrap_or_else(std::env::temp_dir),
            dir: Mutex::new(None),
            files: Mutex::new(Vec::new()),
            next_ordinal: AtomicU64::new(0),
        })
    }

    /// Path of the private spool directory, if any file has been spooled.
    #[must_use]
    pub fn directory(&self) -> Option<PathBuf> {
        self.dir
            .lock()
            .expect("spool dir lock")
            .as_ref()
            .map(|open| open.path.clone())
    }

    /// Number of completed spool files currently owned by this spool.
    #[must_use]
    pub fn file_count(&self) -> usize {
        self.files.lock().expect("spool files lock").len()
    }

    /// Streams `reader` into a fresh opaque spool file while enforcing `budget`
    /// on every chunk before writing to disk.
    ///
    /// On any budget breach or read/write failure, the partial file is deleted
    /// immediately and its disk charge is refunded.
    ///
    /// # Errors
    ///
    /// Returns [`SpoolError::Budget`] or [`SpoolError::Io`].
    pub fn spool_reader(
        self: &Arc<Self>,
        reader: &mut dyn Read,
        budget: &AncestryBudget,
    ) -> Result<SpooledFile, SpoolError> {
        let (dir_path, cap_dir) = self.ensure_dir()?;
        let (file_name, path, writer) = self.create_file(&cap_dir, &dir_path)?;
        let mut buf = vec![0_u8; STREAM_CHUNK_BYTES];
        let mut guard = PartialFileGuard {
            spool: self,
            dir: Arc::clone(&cap_dir),
            name: file_name.clone(),
            writer: Some(writer),
            budget,
            charged: 0,
            committed: false,
        };

        loop {
            let count = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(match extract_budget_limit(&error) {
                        Some(limit) => SpoolError::Budget(limit),
                        None => SpoolError::Io(error),
                    });
                }
            };
            let chunk = count as u64;
            budget.charge_expanded(chunk)?;
            budget.charge_spool(chunk)?;
            guard.charged += chunk;
            guard
                .writer
                .as_mut()
                .expect("writer open during streaming")
                .write_all(&buf[..count])?;
        }
        guard
            .writer
            .as_mut()
            .expect("writer open before flush")
            .flush()?;
        drop(guard.writer.take());

        let mut read_opts = OpenOptions::new();
        read_opts.read(true).follow(FollowSymlinks::No);
        let readonly = cap_dir
            .open_with(&file_name, &read_opts)
            .and_then(|file| FileSource::from_file(file.into_std()))?;

        self.files.lock().expect("spool files lock").push(file_name);
        guard.committed = true;
        Ok(SpooledFile {
            _spool: Arc::clone(self),
            source: Arc::new(readonly),
            path,
        })
    }

    /// Writes `bytes` to a fresh opaque spool file and returns its handle.
    ///
    /// The file is complete before it is returned, so a caller never sees a
    /// partial file. `created` is set to the file's handle as soon as the
    /// file exists and cleared once the file is either returned or unlinked.
    /// So when this fails, or unwinds, and the unlink of the partial file
    /// fails too, `created` still names the leftover file: it stays owned by
    /// the spool, and the caller keeps its bytes charged and retries
    /// [`Self::remove_file`]. The writer is always closed before the unlink.
    ///
    /// # Errors
    ///
    /// Returns the directory, create or write failure.
    pub fn write_file(
        &self,
        bytes: &[u8],
        created: &mut Option<SpoolFile>,
    ) -> io::Result<SpoolFile> {
        self.write_with(created, |file| {
            file.write_all(bytes).and_then(|()| file.flush())
        })
    }

    fn write_with(
        &self,
        created: &mut Option<SpoolFile>,
        fill: impl FnOnce(&mut fs::File) -> io::Result<()>,
    ) -> io::Result<SpoolFile> {
        let (dir_path, dir) = self.ensure_dir()?;
        let (name, _, file) = self.create_file(&dir, &dir_path)?;
        let handle = SpoolFile {
            owner: self.id,
            name,
        };
        *created = Some(handle.clone());
        // Owns the writer so that it closes before the unlink on every exit,
        // including an unwind out of `fill`.
        let mut unwritten = UnwrittenFile {
            spool: self,
            dir: &dir,
            created,
            file: Some(file),
        };
        let written = fill(unwritten.file.as_mut().expect("writer is open"));
        if written.is_ok() {
            drop(unwritten.file.take());
            self.files
                .lock()
                .expect("spool files lock")
                .push(handle.name.clone());
            unwritten.created.take();
            return Ok(handle);
        }
        drop(unwritten);
        written.map(|()| handle)
    }

    /// Opens a file written by [`Self::write_file`] for reading. The name is
    /// resolved against the private directory's handle and never follows a
    /// link, so an entry replaced by a symlink fails to open.
    ///
    /// # Errors
    ///
    /// Returns `PermissionDenied` for a file another spool wrote, without
    /// touching the filesystem, or the open failure.
    pub fn open_file(&self, file: &SpoolFile) -> io::Result<fs::File> {
        let dir = self.owned_dir(file)?;
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        dir.open_with(&file.name, &options)
            .map(cap_std::fs::File::into_std)
    }

    /// Unlinks one file written by [`Self::write_file`] and stops owning it.
    /// A file that is already gone counts as removed.
    ///
    /// # Errors
    ///
    /// Returns `PermissionDenied` for a file another spool wrote, without
    /// touching the filesystem, or the unlink failure. A file that failed to
    /// unlink stays owned, so the spool's drop removes it.
    pub fn remove_file(&self, file: &SpoolFile) -> io::Result<()> {
        let dir = self.owned_dir(file)?;
        let mut files = self.files.lock().expect("spool files lock");
        match dir.remove_file(&file.name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        files.retain(|owned| *owned != file.name);
        Ok(())
    }

    fn owned_dir(&self, file: &SpoolFile) -> io::Result<Arc<Dir>> {
        if file.owner != self.id {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file belongs to another spool",
            ));
        }
        self.dir
            .lock()
            .expect("spool dir lock")
            .as_ref()
            .map(|open| Arc::clone(&open.handle))
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn ensure_dir(&self) -> io::Result<(PathBuf, Arc<Dir>)> {
        let mut guard = self.dir.lock().expect("spool dir lock");
        if let Some(existing) = guard.as_ref() {
            return Ok((existing.path.clone(), Arc::clone(&existing.handle)));
        }
        fs::create_dir_all(&self.base_dir)?;
        let base = Dir::open_ambient_dir(&self.base_dir, ambient_authority())?;
        let pid = std::process::id();
        for attempt in 0..CREATE_RETRIES {
            let token = random_token(attempt as u64);
            let name = format!("leafturn-spool-{pid}-{token:016x}");
            let mut builder = cap_std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use cap_std::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            match base.create_dir_with(&name, &builder) {
                Ok(()) => {
                    // Opened through the base handle, so the directory just
                    // made is the one held, whatever happens to its path.
                    let handle = Arc::new(base.open_dir_nofollow(&name)?);
                    let path = self.base_dir.join(&name);
                    *guard = Some(OpenDir {
                        path: path.clone(),
                        handle: Arc::clone(&handle),
                        #[cfg(target_os = "linux")]
                        parent: base,
                        #[cfg(target_os = "linux")]
                        name,
                    });
                    return Ok((path, handle));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique private spool directory",
        ))
    }

    fn create_file(
        &self,
        cap_dir: &Dir,
        dir_path: &Path,
    ) -> io::Result<(String, PathBuf, fs::File)> {
        let ordinal = self.next_ordinal.fetch_add(1, Ordering::Relaxed);
        for attempt in 0..CREATE_RETRIES {
            let token = random_token(ordinal.wrapping_add(attempt as u64));
            let name = format!("spool-{ordinal:016x}-{token:016x}.bin");
            let mut opts = OpenOptions::new();
            opts.read(true)
                .write(true)
                .create_new(true)
                .follow(FollowSymlinks::No);
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            match cap_dir.open_with(&name, &opts) {
                Ok(file) => return Ok((name.clone(), dir_path.join(name), file.into_std())),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique private spool file",
        ))
    }
}

/// A file being written whose handle is in `created`. Dropping it closes the
/// writer, then unlinks the file through the directory handle. A file that
/// cannot be unlinked stays named in `created` and in the spool's files.
struct UnwrittenFile<'a> {
    spool: &'a Spool,
    dir: &'a Dir,
    created: &'a mut Option<SpoolFile>,
    file: Option<fs::File>,
}

impl Drop for UnwrittenFile<'_> {
    fn drop(&mut self) {
        drop(self.file.take());
        let Some(handle) = self.created.as_ref() else {
            return;
        };
        match self.dir.remove_file(&handle.name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                self.spool
                    .files
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(handle.name.clone());
                return;
            }
        }
        *self.created = None;
    }
}

struct PartialFileGuard<'a> {
    spool: &'a Spool,
    dir: Arc<Dir>,
    name: String,
    writer: Option<fs::File>,
    budget: &'a AncestryBudget,
    charged: u64,
    committed: bool,
}

impl Drop for PartialFileGuard<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        // Closed first, so the unlink also works where an open file cannot be
        // removed.
        drop(self.writer.take());
        match self.dir.remove_file(&self.name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            // Owned until the spool drops, which retries the unlink.
            Err(_) => self
                .spool
                .files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(self.name.clone()),
        }
        self.budget.release_spool(self.charged);
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let files = std::mem::take(
            &mut *self
                .files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let open = self
            .dir
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(open) = open else {
            return;
        };
        // Every file is unlinked through the handle taken when the directory
        // was made, so a directory that was renamed or replaced at its path
        // is never searched or removed by that path.
        for name in &files {
            let _ = open.handle.remove_file(name);
        }
        #[cfg(target_os = "linux")]
        let OpenDir {
            handle,
            parent,
            name,
            ..
        } = open;
        #[cfg(not(target_os = "linux"))]
        let OpenDir { handle, .. } = open;
        // Prefer handle-based removal (follows renames on Unix, closes the
        // handle first on Windows). On Linux only (where `O_PATH` allows
        // non-listable roots such as mode 0300, unlike macOS where Apple ACLs
        // also bypass `st_mode`), fall back to removing via the retained
        // parent handle only when the parent is exclusively owner-writable
        // (same UID, no group/other write bits, and no ACL xattrs), our
        // directory inode stays pinned open, and the entry still matches this
        // directory's (dev, ino).
        if let Some(dir) = Arc::into_inner(handle) {
            #[cfg(target_os = "linux")]
            let pin = dir.try_clone().ok();
            #[cfg(target_os = "linux")]
            let dir_id = {
                use cap_std::fs::MetadataExt as _;
                pin.as_ref()
                    .and_then(|pinned| pinned.dir_metadata().ok())
                    .map(|meta| (meta.dev(), meta.ino(), meta.uid()))
            };
            if let Err(err) = dir.remove_open_dir() {
                #[cfg(target_os = "linux")]
                if err.kind() == io::ErrorKind::PermissionDenied
                    && let Some((dev, ino, uid)) = dir_id
                {
                    use cap_std::fs::MetadataExt as _;
                    let parent_exclusive = parent
                        .dir_metadata()
                        .ok()
                        .is_some_and(|meta| meta.uid() == uid && meta.mode() & 0o022 == 0)
                        && parent_has_no_acl(&parent);
                    if parent_exclusive
                        && parent
                            .symlink_metadata(&name)
                            .ok()
                            .is_some_and(|meta| meta.dev() == dev && meta.ino() == ino)
                    {
                        let _ = parent.remove_dir(&name);
                    }
                }
                #[cfg(not(target_os = "linux"))]
                let _ = err;
            }
            #[cfg(target_os = "linux")]
            drop(pin);
        }
    }
}

/// Checks via `/proc/self/fd` (which works on Linux `O_PATH` directory handles)
/// that the parent directory carries no ACL extended attribute that could grant
/// another user write permission despite `mode & 0o022 == 0`. Fails closed on
/// any error other than `ENODATA` / `EOPNOTSUPP`.
#[cfg(target_os = "linux")]
fn parent_has_no_acl(parent: &Dir) -> bool {
    use std::os::fd::{AsFd as _, AsRawFd as _};

    let fd_path = format!("/proc/self/fd/{}", parent.as_fd().as_raw_fd());
    [
        "system.posix_acl_access",
        "system.nfs4_acl",
        "system.richacl",
    ]
    .into_iter()
    .all(|attr| {
        matches!(
            rustix::fs::getxattr_query(&fd_path, attr),
            Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP)
        )
    })
}

/// A read-only spooled inner archive backed by an opaque file in a [`Spool`].
#[derive(Clone, Debug)]
pub struct SpooledFile {
    // Declared before the spool, so the descriptor closes before the spool's
    // last owner removes its directory.
    source: Arc<FileSource>,
    _spool: Arc<Spool>,
    path: PathBuf,
}

impl SpooledFile {
    /// Underlying read-only [`FileSource`].
    #[must_use]
    pub const fn file_source(&self) -> &Arc<FileSource> {
        &self.source
    }

    /// Path of the private opaque spool file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Borrows the read-only native file descriptor on Unix.
    #[cfg(unix)]
    #[must_use]
    pub fn descriptor(&self) -> std::os::fd::BorrowedFd<'_> {
        self.source.descriptor()
    }
}

impl ByteSource for SpooledFile {
    fn len(&self) -> Option<u64> {
        self.source.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.source.read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        self.source.seek_class()
    }
}

fn random_token(salt: u64) -> u64 {
    let state = RandomState::new();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    state.hash_one((std::process::id(), salt, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_tracks_cumulative_limits_and_recursive_expansion_ratio() {
        let limits = NestedArchiveLimits {
            max_depth: 2,
            max_entries: 10,
            max_read_bytes: 1_000,
            max_expanded_bytes: 200_000,
            max_expansion_ratio: 10,
            max_spool_bytes: 1_000,
        };
        let budget = AncestryBudget::new(limits);
        assert_eq!(budget.limits(), limits);
        assert!(budget.check_depth(2).is_ok());
        assert_eq!(
            budget.check_depth(3),
            Err(BudgetLimit::Depth { depth: 3, limit: 2 })
        );

        budget.charge_entries(6).unwrap();
        budget.charge_entries(4).unwrap();
        assert_eq!(
            budget.charge_entries(1),
            Err(BudgetLimit::Entries {
                count: 11,
                limit: 10
            })
        );

        budget.charge_read(600).unwrap();
        assert_eq!(
            budget.charge_read(401),
            Err(BudgetLimit::ReadBytes {
                bytes: 1001,
                limit: 1000
            })
        );

        // 1 KiB of physical compressed input expands past the 64 KiB grace floor:
        // ratio = 70_000 / 1_024 > 10x -> rejected.
        budget.record_compressed(1_024);
        assert!(matches!(
            budget.charge_expanded(70_000),
            Err(BudgetLimit::ExpansionRatio {
                expanded: 70_000,
                compressed: 1_024,
                limit: 10
            })
        ));
        assert_eq!(
            budget.charge_expanded(150_000),
            Err(BudgetLimit::ExpandedBytes {
                bytes: 220_000,
                limit: 200_000
            })
        );
        assert_eq!(budget.usage().entries, 10);
        assert_eq!(budget.usage().read_bytes, 600);
        assert_eq!(budget.usage().compressed_bytes, 1_024);
    }

    #[test]
    fn budget_source_charges_reads_and_reports_typed_limit() {
        let budget = Arc::new(AncestryBudget::new(NestedArchiveLimits {
            max_read_bytes: 5,
            ..NestedArchiveLimits::DEFAULT
        }));
        let source = BudgetSource::new(b"0123456789".to_vec(), Arc::clone(&budget), true);
        assert_eq!(source.len(), Some(10));
        assert_eq!(source.seek_class(), SeekClass::Random);
        let mut buf = [0_u8; 4];
        assert_eq!(source.read_at(0, &mut buf).unwrap(), 4);
        assert_eq!(budget.usage().compressed_bytes, 4);
        let err = source.read_at(4, &mut buf).unwrap_err();
        assert_eq!(
            extract_budget_limit(&err),
            Some(BudgetLimit::ReadBytes { bytes: 8, limit: 5 })
        );
    }

    #[test]
    fn spool_creates_private_opaque_files_and_cleans_up_on_drop() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        assert!(spool.directory().is_none());
        assert_eq!(spool.file_count(), 0);

        let budget = AncestryBudget::new(NestedArchiveLimits::DEFAULT);
        budget.record_compressed(16);
        let payload = b"nested archive payload";
        let spooled = spool
            .spool_reader(&mut payload.as_slice(), &budget)
            .unwrap();
        let dir = spool.directory().expect("lazy spool dir created");
        assert!(dir.starts_with(base.path()));
        assert!(spooled.path().starts_with(&dir));
        assert_eq!(spool.file_count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = fs::metadata(spooled.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let _fd = spooled.descriptor();
        }
        assert_eq!(spooled.len(), Some(payload.len() as u64));
        assert_eq!(spooled.file_source().len(), Some(payload.len() as u64));
        let mut out = vec![0_u8; payload.len()];
        assert_eq!(spooled.read_at(0, &mut out).unwrap(), payload.len());
        assert_eq!(out, payload);

        let file_path = spooled.path().to_path_buf();
        drop(spooled);
        assert!(file_path.exists(), "spool holds file until spool drops");
        drop(spool);
        assert!(!file_path.exists());
        assert!(!dir.exists());
    }

    #[test]
    fn spool_quota_breach_mid_stream_deletes_partial_file_and_refunds_quota() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let budget = AncestryBudget::new(NestedArchiveLimits {
            max_spool_bytes: 80 << 10,
            ..NestedArchiveLimits::DEFAULT
        });
        budget.record_compressed(200 << 10);
        let big = vec![0xAB_u8; 160 << 10];
        let err = spool
            .spool_reader(&mut big.as_slice(), &budget)
            .unwrap_err();
        assert!(matches!(
            err,
            SpoolError::Budget(BudgetLimit::SpoolBytes { .. })
        ));
        assert_eq!(budget.usage().spool_bytes, 0);
        assert_eq!(budget.remaining_spool_bytes(), 80 << 10);
        assert_eq!(spool.file_count(), 0);
        let dir = spool.directory().unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        drop(spool);
        assert!(!dir.exists());
    }

    #[test]
    fn spool_reader_io_error_removes_partial_file() {
        struct FailAfter {
            sent: bool,
        }
        impl Read for FailAfter {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if !self.sent {
                    self.sent = true;
                    buf[..4].copy_from_slice(b"test");
                    return Ok(4);
                }
                Err(io::Error::other("broken stream"))
            }
        }
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let budget = AncestryBudget::new(NestedArchiveLimits::DEFAULT);
        let err = spool
            .spool_reader(&mut FailAfter { sent: false }, &budget)
            .unwrap_err();
        assert!(matches!(err, SpoolError::Io(_)));
        assert_eq!(budget.usage().spool_bytes, 0);
        let dir = spool.directory().unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        drop(spool);
        assert!(!dir.exists());
    }

    #[test]
    fn spool_reader_panic_mid_stream_removes_partial_file_and_refunds_quota() {
        struct PanicAfter {
            sent: bool,
        }
        impl Read for PanicAfter {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if !self.sent {
                    self.sent = true;
                    buf[..8].copy_from_slice(b"partial!");
                    return Ok(8);
                }
                panic!("simulated reader panic mid-stream");
            }
        }
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let budget = AncestryBudget::new(NestedArchiveLimits::DEFAULT);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = spool.spool_reader(&mut PanicAfter { sent: false }, &budget);
        }));
        assert!(outcome.is_err());
        assert_eq!(budget.usage().spool_bytes, 0);
        assert_eq!(spool.file_count(), 0);
        let dir = spool.directory().unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        drop(spool);
        assert!(!dir.exists());
    }

    fn path_of(spool: &Spool, file: &SpoolFile) -> PathBuf {
        spool.directory().unwrap().join(file.file_name())
    }

    #[test]
    fn write_file_registers_complete_files_and_remove_file_unlinks_them() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        assert!(spool.directory().is_none());
        let first = write(&spool, b"first");
        let second = write(&spool, b"second");
        assert_ne!(first, second);
        let (first_path, second_path) = (path_of(&spool, &first), path_of(&spool, &second));
        assert_eq!(fs::read(&first_path).unwrap(), b"first");
        let mut contents = String::new();
        spool
            .open_file(&second)
            .unwrap()
            .read_to_string(&mut contents)
            .unwrap();
        assert_eq!(contents, "second");
        assert_eq!(spool.file_count(), 2);
        let dir = spool.directory().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(&first_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        spool.remove_file(&first).unwrap();
        assert!(!first_path.exists());
        assert_eq!(spool.file_count(), 1);
        // A file that is already gone is removed, not an error.
        spool.remove_file(&first).unwrap();
        assert_eq!(spool.file_count(), 1);
        assert!(second_path.exists());
        drop(spool);
        assert!(!dir.exists());
    }

    fn write(spool: &Spool, bytes: &[u8]) -> SpoolFile {
        spool.write_file(bytes, &mut None).unwrap()
    }

    #[test]
    fn write_file_failure_leaves_no_file_registered() {
        let base = tempfile::tempdir().unwrap();
        let blocked = base.path().join("file");
        fs::write(&blocked, b"x").unwrap();
        // The base directory cannot be created below a regular file.
        let spool = Spool::new(Some(blocked.join("under")));
        let mut created = None;
        spool.write_file(b"data", &mut created).unwrap_err();
        assert!(created.is_none());
        assert_eq!(spool.file_count(), 0);
        assert!(spool.directory().is_none());
    }

    #[test]
    fn a_failed_fill_is_unlinked_and_leaves_nothing_created() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let mut created = None;
        let error = spool
            .write_with(&mut created, |file| {
                file.write_all(b"partial")?;
                Err(io::Error::other("disk full"))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "disk full");
        assert!(created.is_none());
        assert_eq!(spool.file_count(), 0);
        assert_eq!(fs::read_dir(spool.directory().unwrap()).unwrap().count(), 0);
    }

    #[test]
    fn a_panicking_fill_unlinks_the_partial_file() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let mut created = None;
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = spool.write_with(&mut created, |file| {
                file.write_all(b"partial")?;
                panic!("fill panics");
            });
        }));
        assert!(unwound.is_err());
        assert!(created.is_none());
        assert_eq!(fs::read_dir(spool.directory().unwrap()).unwrap().count(), 0);
        assert_eq!(spool.file_count(), 0);
    }

    /// Whether directory permissions bind this process.
    #[cfg(unix)]
    fn permissions_bind(dir: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o500)).unwrap();
        let bound = fs::File::create(dir.join("probe-write")).is_err();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_file(dir.join("probe-write"));
        bound
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_or_unwinding_write_whose_unlink_fails_names_the_leftover_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let probe = write(&spool, b"probe");
        let dir = spool.directory().unwrap();
        if !permissions_bind(&dir) {
            return;
        }
        let lock = |mode| fs::set_permissions(&dir, fs::Permissions::from_mode(mode));

        // An error, then an unwind: each leaves the file and says so.
        for unwind in [false, true] {
            let mut created = None;
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                spool.write_with(&mut created, |file| {
                    file.write_all(b"partial")?;
                    lock(0o500)?;
                    if unwind {
                        panic!("fill panics");
                    }
                    Err(io::Error::other("disk full"))
                })
            }));
            lock(0o700).unwrap();
            assert_eq!(attempt.is_err(), unwind);
            let leftover = created.expect("the unlink failed, so the file is left");
            assert!(dir.join(leftover.file_name()).exists());
            // It stays owned and can be removed once the directory allows it.
            assert_eq!(spool.file_count(), 2);
            spool.remove_file(&leftover).unwrap();
            assert!(!dir.join(leftover.file_name()).exists());
            assert_eq!(spool.file_count(), 1);
        }
        spool.remove_file(&probe).unwrap();
        assert_eq!(spool.file_count(), 0);
    }

    #[test]
    fn a_spool_reader_failure_unlinks_its_partial_file_and_releases_budget() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let budget = AncestryBudget::new(NestedArchiveLimits::DEFAULT);
        let mut failing = FailAfterOne(false);
        spool.spool_reader(&mut failing, &budget).unwrap_err();
        let dir = spool.directory().unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(spool.file_count(), 0);
        assert_eq!(budget.usage().spool_bytes, 0);
        drop(spool);
        assert!(!dir.exists());
    }

    // Windows opens cap-std directory handles without FILE_SHARE_DELETE, so an
    // active spool directory cannot be renamed out from under the handle there.
    #[cfg(unix)]
    #[test]
    fn dropping_a_spool_unlinks_through_its_handle_and_spares_a_replacement() {
        for populated in [true, false] {
            let base = tempfile::tempdir().unwrap();
            let spool = Spool::new(Some(base.path().to_path_buf()));
            let file = write(&spool, b"mine");
            let dir = spool.directory().unwrap();
            // The directory moves away and another one (populated or empty) takes its path.
            let moved = base.path().join("moved-away");
            fs::rename(&dir, &moved).unwrap();
            fs::create_dir(&dir).unwrap();
            if populated {
                fs::write(dir.join("keep.txt"), b"not ours").unwrap();
                fs::create_dir(dir.join("keep-dir")).unwrap();
                fs::write(dir.join("keep-dir").join("deep.txt"), b"not ours").unwrap();
            }
            assert!(moved.join(file.file_name()).exists());
            drop(spool);
            // Both our file and the moved spool directory went via the handle.
            assert!(!moved.exists());
            assert!(dir.is_dir());
            if populated {
                assert_eq!(fs::read(dir.join("keep.txt")).unwrap(), b"not ours");
                assert_eq!(
                    fs::read(dir.join("keep-dir").join("deep.txt")).unwrap(),
                    b"not ours"
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_a_spool_under_a_non_listable_root_cleans_up_and_spares_replacements() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            }
        }

        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("root-0300");
        fs::create_dir(&root).unwrap();
        let _restore = RestoreMode(root.clone());

        // Check whether removing read permission binds this process before
        // running the non-listable cleanup cases.
        fs::set_permissions(&root, fs::Permissions::from_mode(0o300)).unwrap();
        if fs::read_dir(&root).is_ok() {
            return;
        }
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();

        // Create each spool while the root is readable so macOS (which lacks
        // O_PATH) opens the parent cleanly, then drop it under mode 0300.
        let spool = Spool::new(Some(root.clone()));
        let file = write(&spool, b"mine");
        let dir = spool.directory().unwrap();
        assert!(dir.join(file.file_name()).exists());
        fs::set_permissions(&root, fs::Permissions::from_mode(0o300)).unwrap();
        drop(spool);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!dir.exists());

        // Renamed spool with an empty replacement at the old path spares the
        // replacement while still unlinking our owned file via the handle.
        let spool = Spool::new(Some(root.clone()));
        let file = write(&spool, b"mine");
        let dir = spool.directory().unwrap();
        let moved = root.join("moved-away");
        fs::rename(&dir, &moved).unwrap();
        fs::create_dir(&dir).unwrap();
        assert!(moved.join(file.file_name()).exists());
        fs::set_permissions(&root, fs::Permissions::from_mode(0o300)).unwrap();
        drop(spool);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!moved.join(file.file_name()).exists());
        assert!(dir.is_dir());

        // A non-listable root writable by group/others is not under exclusive
        // control: owned files are still unlinked, while the empty directory
        // is left in place rather than risking a cross-user rename race.
        let spool = Spool::new(Some(root.clone()));
        let file = write(&spool, b"mine");
        let dir = spool.directory().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o333)).unwrap();
        drop(spool);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!dir.join(file.file_name()).exists());
        assert!(dir.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_spool_reader_failure_unlinks_through_the_handle_after_closing_the_file() {
        struct Fails;
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("broken stream"))
            }
        }
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let budget = AncestryBudget::new(NestedArchiveLimits::DEFAULT);
        let dir = {
            spool.spool_reader(&mut Fails, &budget).unwrap_err();
            spool.directory().unwrap()
        };
        // The directory moves away and another takes its path, as above: the
        // partial file is found by its handle, so nothing at the path is hit.
        let moved = base.path().join("moved-away");
        fs::rename(&dir, &moved).unwrap();
        fs::create_dir(&dir).unwrap();
        let decoy = dir.join("decoy");
        fs::write(&decoy, b"keep").unwrap();
        let mut failing = FailAfterOne(false);
        spool.spool_reader(&mut failing, &budget).unwrap_err();
        assert_eq!(fs::read_dir(&moved).unwrap().count(), 0);
        assert_eq!(fs::read(&decoy).unwrap(), b"keep");
        assert_eq!(budget.usage().spool_bytes, 0);
    }

    struct FailAfterOne(bool);

    impl Read for FailAfterOne {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                return Err(io::Error::other("broken stream"));
            }
            self.0 = true;
            buf[..4].copy_from_slice(b"data");
            Ok(4)
        }
    }

    #[test]
    fn a_file_another_spool_wrote_is_neither_opened_nor_removed() {
        let base = tempfile::tempdir().unwrap();
        let ours = Spool::new(Some(base.path().to_path_buf()));
        let theirs = Spool::new(Some(base.path().to_path_buf()));
        let foreign = write(&theirs, b"theirs");
        write(&ours, b"ours");
        let foreign_path = path_of(&theirs, &foreign);
        assert_eq!(
            ours.open_file(&foreign).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            ours.remove_file(&foreign).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(&foreign_path).unwrap(), b"theirs");
        assert_eq!(theirs.file_count(), 1);
        // A spool that never wrote anything has no directory to touch.
        let empty = Spool::new(Some(base.path().to_path_buf()));
        assert!(empty.open_file(&foreign).is_err());
        assert!(foreign_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_replaced_by_a_symlink_is_not_followed() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        let file = write(&spool, b"mine");
        let sibling = write(&spool, b"sibling");
        let path = path_of(&spool, &file);
        fs::remove_file(&path).unwrap();
        // A link to a file inside the same directory would resolve there.
        std::os::unix::fs::symlink(sibling.file_name(), &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"sibling");
        assert!(spool.open_file(&file).is_err());
        // Removal unlinks the link itself, never its target.
        spool.remove_file(&file).unwrap();
        assert!(path.symlink_metadata().is_err());
        assert_eq!(fs::read(path_of(&spool, &sibling)).unwrap(), b"sibling");
    }
}
