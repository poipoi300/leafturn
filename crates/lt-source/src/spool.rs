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

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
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
    base_dir: PathBuf,
    dir: Mutex<Option<PathBuf>>,
    files: Mutex<Vec<PathBuf>>,
    next_ordinal: AtomicU64,
}

impl Spool {
    /// Prepares a lazy private spool under `base_dir` (or the OS temp directory).
    #[must_use]
    pub fn new(base_dir: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            base_dir: base_dir.unwrap_or_else(std::env::temp_dir),
            dir: Mutex::new(None),
            files: Mutex::new(Vec::new()),
            next_ordinal: AtomicU64::new(0),
        })
    }

    /// Path of the private spool directory, if any file has been spooled.
    #[must_use]
    pub fn directory(&self) -> Option<PathBuf> {
        self.dir.lock().expect("spool dir lock").clone()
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
        let dir_path = self.ensure_dir()?;
        let cap_dir = Dir::open_ambient_dir(&dir_path, ambient_authority())?;
        let (file_name, path, writer) = self.create_file(&cap_dir, &dir_path)?;
        let mut buf = vec![0_u8; STREAM_CHUNK_BYTES];
        let mut guard = PartialFileGuard {
            path: path.clone(),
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

        self.files
            .lock()
            .expect("spool files lock")
            .push(path.clone());
        guard.committed = true;
        Ok(SpooledFile {
            _spool: Arc::clone(self),
            source: Arc::new(readonly),
            path,
        })
    }

    /// Writes `bytes` to a fresh opaque spool file and returns its path.
    ///
    /// The file is complete before it is registered with this spool, so a
    /// caller never sees a partial file: on any write failure the file is
    /// unlinked and nothing is registered. The file stays until
    /// [`Self::remove_file`] or until the spool drops.
    ///
    /// # Errors
    ///
    /// Returns the directory, create or write failure.
    pub fn write_file(&self, bytes: &[u8]) -> io::Result<PathBuf> {
        let dir_path = self.ensure_dir()?;
        let cap_dir = Dir::open_ambient_dir(&dir_path, ambient_authority())?;
        let (_, path, mut file) = self.create_file(&cap_dir, &dir_path)?;
        let written = file.write_all(bytes).and_then(|()| file.flush());
        drop(file);
        if let Err(error) = written {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        self.files
            .lock()
            .expect("spool files lock")
            .push(path.clone());
        Ok(path)
    }

    /// Unlinks one file written by [`Self::write_file`] or
    /// [`Self::spool_reader`] and stops owning it. A file that is already gone
    /// counts as removed.
    ///
    /// # Errors
    ///
    /// Returns the unlink failure. The file stays owned, so the spool's drop
    /// retries it.
    pub fn remove_file(&self, path: &Path) -> io::Result<()> {
        let mut files = self.files.lock().expect("spool files lock");
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        files.retain(|owned| owned != path);
        Ok(())
    }

    fn ensure_dir(&self) -> io::Result<PathBuf> {
        let mut guard = self.dir.lock().expect("spool dir lock");
        if let Some(existing) = guard.as_ref() {
            return Ok(existing.clone());
        }
        fs::create_dir_all(&self.base_dir)?;
        let pid = std::process::id();
        for attempt in 0..CREATE_RETRIES {
            let token = random_token(attempt as u64);
            let candidate = self
                .base_dir
                .join(format!("leafturn-spool-{pid}-{token:016x}"));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            match builder.create(&candidate) {
                Ok(()) => {
                    *guard = Some(candidate.clone());
                    return Ok(candidate);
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

struct PartialFileGuard<'a> {
    path: PathBuf,
    writer: Option<fs::File>,
    budget: &'a AncestryBudget,
    charged: u64,
    committed: bool,
}

impl Drop for PartialFileGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            drop(self.writer.take());
            let _ = fs::remove_file(&self.path);
            self.budget.release_spool(self.charged);
        }
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let mut files = self
            .files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for path in files.drain(..) {
            let _ = fs::remove_file(&path);
        }
        let mut dir = self
            .dir
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(path) = dir.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// A read-only spooled inner archive backed by an opaque file in a [`Spool`].
#[derive(Clone, Debug)]
pub struct SpooledFile {
    _spool: Arc<Spool>,
    source: Arc<FileSource>,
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

    #[test]
    fn write_file_registers_complete_files_and_remove_file_unlinks_them() {
        let base = tempfile::tempdir().unwrap();
        let spool = Spool::new(Some(base.path().to_path_buf()));
        assert!(spool.directory().is_none());
        let first = spool.write_file(b"first").unwrap();
        let second = spool.write_file(b"second").unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(spool.file_count(), 2);
        let dir = spool.directory().unwrap();
        assert_eq!(first.parent(), Some(dir.as_path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(&first).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        spool.remove_file(&first).unwrap();
        assert!(!first.exists());
        assert_eq!(spool.file_count(), 1);
        // A file that is already gone is removed, not an error.
        spool.remove_file(&first).unwrap();
        assert_eq!(spool.file_count(), 1);
        drop(spool);
        assert!(!dir.exists());
    }

    #[test]
    fn write_file_failure_leaves_no_file_registered() {
        let base = tempfile::tempdir().unwrap();
        let blocked = base.path().join("file");
        fs::write(&blocked, b"x").unwrap();
        // The base directory cannot be created below a regular file.
        let spool = Spool::new(Some(blocked.join("under")));
        assert!(spool.write_file(b"data").is_err());
        assert_eq!(spool.file_count(), 0);
        assert!(spool.directory().is_none());
    }
}
