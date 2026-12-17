//! Provider-facing byte sources and per-session read metering.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lt_format_api::{ByteSource, MAX_READ_BYTES, ReadError};

fn check_len(buf: &[u8]) -> Result<(), ReadError> {
    if buf.len() > MAX_READ_BYTES as usize {
        Err(ReadError::TooLarge)
    } else {
        Ok(())
    }
}

/// Adapts a host IO source to the provider read contract. A source may return
/// short reads before EOF, so this adapter fills each bounded request.
pub struct SourceAdapter<S>(pub S);

impl<S: lt_source::ByteSource> ByteSource for SourceAdapter<S> {
    fn len(&self) -> Option<u64> {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        read_source(&self.0, offset, buf, &mut None, &mut (0..0))
    }
}

fn read_source(
    source: &dyn lt_source::ByteSource,
    offset: u64,
    buf: &mut [u8],
    blocked: &mut Option<u64>,
    answered: &mut std::ops::Range<u64>,
) -> Result<usize, ReadError> {
    check_len(buf)?;
    let mut filled = 0;
    *answered = offset..offset;
    while filled < buf.len() {
        let position = answered.end;
        match source.read_at(position, &mut buf[filled..]) {
            Ok(0) => {
                // End of file answers everything from here on.
                answered.end = u64::MAX;
                break;
            }
            Ok(count) => {
                filled += count;
                answered.end = position
                    .checked_add(count as u64)
                    .ok_or_else(|| ReadError::Io("source offset overflow".into()))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                if lt_source::is_mount_blocked(&error) {
                    *blocked = Some(position);
                }
                return Err(ReadError::Io(error.to_string()));
            }
        }
    }
    Ok(filled)
}

/// How a book's file is reached when it is not read straight from disk.
///
/// The opener receives the file's path and returns the source every read of
/// that book goes through. A simulated share, a read meter or a cache sits in
/// it; the file's identity and revision are still taken from the file itself.
#[derive(Clone)]
pub struct Medium {
    open: Arc<MediumOpener>,
    remote_read: usize,
}

type MediumOpener =
    dyn Fn(&std::path::Path) -> std::io::Result<Arc<dyn lt_source::ByteSource>> + Send + Sync;

impl Medium {
    /// Reaches files through the sources `open` builds.
    pub fn new(
        open: impl Fn(&std::path::Path) -> std::io::Result<Arc<dyn lt_source::ByteSource>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            open: Arc::new(open),
            remote_read: lt_provider_zip::REMOTE_READ,
        }
    }

    /// Reads archive members from a sequential source in chunks of `bytes`
    /// instead of the default. A chunk is one read, and a cancelled decode
    /// stops at the next chunk boundary, so a smaller chunk acknowledges a
    /// cancel sooner and costs more round trips.
    #[must_use]
    pub const fn with_remote_read(mut self, bytes: usize) -> Self {
        // A zero chunk would never advance a read.
        self.remote_read = if bytes == 0 { 1 } else { bytes };
        self
    }
}

impl std::fmt::Debug for Medium {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Medium")
    }
}

/// A read-only file.
pub struct FileSource {
    inner: Arc<lt_source::FileSource>,
    /// The reads' route when they are not straight from `inner`: the medium,
    /// and the watch of a source where reads cost round trips.
    medium: Option<Arc<dyn lt_source::ByteSource>>,
    /// An injected medium may serve different bytes from the backing file.
    routed: bool,
    /// Reports the reads of a sequential source, which a mount can stop answering.
    watch: Option<Arc<lt_source::ReadWatch>>,
    remote_read: usize,
    /// ZIP members refused for want of credit, held for their resubmission.
    refused: Mutex<Vec<HeldMember>>,
}

/// Central-directory identity of a held ZIP member.
///
/// Keying only by local header offset would let two central-directory entries
/// aliasing the same offset (with different flags, methods, sizes, CRCs or
/// names) reuse held bytes and skip validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeldMemberKey {
    pub(crate) header_offset: u64,
    pub(crate) flags: u16,
    pub(crate) method: u16,
    pub(crate) crc32: u32,
    pub(crate) compressed_size: u64,
    pub(crate) uncompressed_size: u64,
    pub(crate) raw_name: Arc<[u8]>,
    pub(crate) local_name_verified: bool,
}

impl HeldMemberKey {
    pub(crate) fn same_entry(&self, other: &Self) -> bool {
        self.header_offset == other.header_offset
            && self.flags == other.flags
            && self.method == other.method
            && self.crc32 == other.crc32
            && self.compressed_size == other.compressed_size
            && self.uncompressed_size == other.uncompressed_size
            && self.raw_name == other.raw_name
    }

    fn satisfies(&self, need: &Self) -> bool {
        self.same_entry(need) && (self.local_name_verified || !need.local_name_verified)
    }
}

/// A refused member, named by its central-directory identity, and its place in the range pool.
struct HeldMember {
    key: HeldMemberKey,
    bytes: Arc<[u8]>,
    _lease: lt_source::RangeLease,
}

/// Members one book holds at once, oldest dropped first.
const HELD_MEMBERS: usize = 4;

impl std::fmt::Debug for FileSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileSource")
            .field("inner", &self.inner)
            .field("routed", &self.routed)
            .field("guarded", &self.watch.is_some())
            .finish()
    }
}

impl FileSource {
    /// Opens `path` read-only.
    ///
    /// # Errors
    ///
    /// The open or metadata failure.
    pub fn open(path: &std::path::Path) -> std::io::Result<Self> {
        Ok(Self::from_local(lt_source::FileSource::open(path)?))
    }

    /// Opens `path` with its reads going through `medium`, if there is one.
    ///
    /// # Errors
    ///
    /// The open or metadata failure, or the medium's.
    pub fn open_through(path: &std::path::Path, medium: Option<&Medium>) -> std::io::Result<Self> {
        let inner = lt_source::FileSource::open(path)?;
        let remote_read = medium.map_or(lt_provider_zip::REMOTE_READ, |medium| medium.remote_read);
        let medium = medium.map(|medium| (medium.open)(path)).transpose()?;
        Ok(Self::assemble(inner, medium, remote_read))
    }

    /// Wraps a file already opened and verified by the source layer.
    #[must_use]
    pub fn from_local(inner: lt_source::FileSource) -> Self {
        Self::assemble(inner, None, lt_provider_zip::REMOTE_READ)
    }

    /// Routes the reads of `inner` through `medium`, and through a
    /// [`lt_source::ReadWatch`] when they cost round trips, as on a network mount.
    fn assemble(
        inner: lt_source::FileSource,
        medium: Option<Arc<dyn lt_source::ByteSource>>,
        remote_read: usize,
    ) -> Self {
        let inner = Arc::new(inner);
        let routed = medium.is_some();
        let sequential = medium.as_ref().map_or_else(
            || lt_source::ByteSource::seek_class(&*inner),
            |medium| medium.seek_class(),
        ) == lt_source::SeekClass::Sequential;
        let (medium, watch) = if sequential {
            let watch = lt_source::ReadWatch::new();
            let reads = medium.unwrap_or_else(|| Arc::clone(&inner) as _);
            let watched = lt_source::WatchedSource::new(reads, Arc::clone(&watch));
            (Some(Arc::new(watched) as _), Some(watch))
        } else {
            (medium, None)
        };
        Self {
            inner,
            medium,
            routed,
            watch,
            remote_read,
            refused: Mutex::new(Vec::new()),
        }
    }

    /// What a watchdog sees of this file's reads, if they can stop answering:
    /// a source where reads cost round trips reports to it. A read that
    /// outlives the mount's patience is abandoned through it, and the file
    /// then refuses every read with [`lt_source::MountBlocked`]. A reopened
    /// file has a fresh guard.
    #[must_use]
    pub fn read_guard(&self) -> Option<Arc<dyn lt_core::read_guard::ReadGuard>> {
        self.watch.clone().map(|watch| watch as _)
    }

    /// Bytes of one read when a member is fetched from a sequential source.
    pub(crate) const fn remote_read(&self) -> usize {
        self.remote_read
    }

    /// Takes the member held for `key`, if one satisfies its validation contract.
    pub(crate) fn take_refused(&self, key: &HeldMemberKey) -> Option<Arc<[u8]>> {
        let mut held = self.refused.lock().expect("refused member lock");
        let at = held.iter().position(|member| member.key.satisfies(key))?;
        Some(held.remove(at).bytes)
    }

    /// Holds a member refused for want of credit until its resubmission asks
    /// for it. The bytes are the member's own, which the retry would have
    /// fetched again; they are leased from the process-wide range pool, so
    /// all books together hold at most [`lt_source::RANGE_POOL_BYTES`], and
    /// a member the pool cannot spare is simply fetched again.
    pub(crate) fn keep_refused(&self, key: HeldMemberKey, bytes: Arc<[u8]>) {
        self.keep_refused_in(&lt_source::RANGE_POOL, key, bytes);
    }

    fn keep_refused_in(
        &self,
        pool: &'static lt_source::RangePool,
        key: HeldMemberKey,
        bytes: Arc<[u8]>,
    ) {
        if bytes.len() > pool.capacity() {
            // No amount of rotation would make room; keep what is held.
            return;
        }
        let mut held = self.refused.lock().expect("refused member lock");
        held.retain(|member| member.key != key);
        // The book's own older members make room first: it may rotate its
        // oldest out for its newest, and never be pinned by them.
        while held.len() >= HELD_MEMBERS {
            held.remove(0);
        }
        let lease = loop {
            match pool.lease(bytes.len()) {
                Some(lease) => break lease,
                None if held.is_empty() => return,
                None => {
                    held.remove(0);
                }
            }
        };
        held.push(HeldMember {
            key,
            bytes,
            _lease: lease,
        });
    }

    /// The source a ZIP reads through: the medium when one was given, else the file.
    pub(crate) fn local(&self) -> &dyn lt_source::ByteSource {
        self.medium
            .as_deref()
            .unwrap_or(&*self.inner as &dyn lt_source::ByteSource)
    }

    /// A provider-facing read. The provider boundary carries errors as text,
    /// so `blocked` receives the offset at which the mount stopped answering,
    /// and `answered` the offsets this read got an answer for: every byte it
    /// returned, and everything from the end of the file on when it stopped
    /// short there.
    pub(crate) fn read_providing(
        &self,
        offset: u64,
        buf: &mut [u8],
        blocked: &mut Option<u64>,
        answered: &mut std::ops::Range<u64>,
    ) -> Result<usize, ReadError> {
        read_source(self.local(), offset, buf, blocked, answered)
    }

    /// Whether distant reads from this file are expensive, as on a network mount.
    #[must_use]
    pub fn seek_class(&self) -> lt_source::SeekClass {
        lt_source::ByteSource::seek_class(self.local())
    }

    /// Evidence captured when the file was opened.
    #[must_use]
    pub fn stamp(&self) -> lt_core::locator::FileStamp {
        self.inner.stamp()
    }

    /// Evidence sampled again from the same open file.
    ///
    /// # Errors
    ///
    /// Returns the error from reading filesystem metadata.
    pub fn current_stamp(&self) -> std::io::Result<lt_core::locator::FileStamp> {
        self.inner.current_stamp()
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> Option<u64> {
        self.local().len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        self.read_providing(offset, buf, &mut None, &mut (0..0))
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        (!self.routed).then(|| self.inner.descriptor())
    }

    #[cfg(windows)]
    fn handle(&self) -> Option<std::os::windows::io::BorrowedHandle<'_>> {
        (!self.routed).then(|| self.inner.handle())
    }
}

/// Bytes already in memory.
#[derive(Clone, Debug)]
pub struct MemorySource(pub Arc<[u8]>);

impl ByteSource for MemorySource {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        check_len(buf)?;
        let start = usize::try_from(offset).map_or(self.0.len(), |offset| offset.min(self.0.len()));
        let count = buf.len().min(self.0.len() - start);
        buf[..count].copy_from_slice(&self.0[start..start + count]);
        Ok(count)
    }
}

/// Reads one session made, shared with the host while the provider owns the
/// source.
#[derive(Debug, Default)]
pub struct ReadMeter {
    calls: AtomicU64,
    bytes: AtomicU64,
}

impl ReadMeter {
    /// `read_at` calls so far.
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }

    /// Bytes returned so far.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// Counts reads and enforces a per-session byte budget.
///
/// A worker reads the forwarded descriptor directly, so neither the count
/// nor the budget covers worker executors; their limits are the call
/// deadlines and the worker's own caps.
pub struct MeteredSource {
    inner: Box<dyn ByteSource>,
    meter: Arc<ReadMeter>,
    budget: u64,
}

impl MeteredSource {
    /// Wraps `inner`, failing reads once `budget` bytes have been returned.
    #[must_use]
    pub fn new(inner: Box<dyn ByteSource>, budget: u64) -> (Self, Arc<ReadMeter>) {
        let meter = Arc::new(ReadMeter::default());
        (
            Self {
                inner,
                meter: Arc::clone(&meter),
                budget,
            },
            meter,
        )
    }
}

impl ByteSource for MeteredSource {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        check_len(buf)?;
        if self.meter.bytes() >= self.budget {
            return Err(ReadError::BudgetExhausted);
        }
        let read = self.inner.read_at(offset, buf)?;
        self.meter.calls.fetch_add(1, Ordering::Relaxed);
        self.meter.bytes.fetch_add(read as u64, Ordering::Relaxed);
        Ok(read)
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.inner.descriptor()
    }

    #[cfg(windows)]
    fn handle(&self) -> Option<std::os::windows::io::BorrowedHandle<'_>> {
        self.inner.handle()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn files_read_positionally_up_to_their_end() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"0123456789").unwrap();
        let source = FileSource::open(file.path()).unwrap();
        assert_eq!(source.len(), Some(10));
        let mut buf = [0; 4];
        assert_eq!(source.read_at(8, &mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"89");
        assert_eq!(source.read_at(20, &mut buf).unwrap(), 0);
        #[cfg(unix)]
        assert!(source.descriptor().is_some());
        assert!(FileSource::open(&file.path().join("missing")).is_err());
    }

    #[test]
    fn the_adapter_fills_short_reads_and_preserves_eof() {
        struct Trickle;

        impl lt_source::ByteSource for Trickle {
            fn len(&self) -> Option<u64> {
                Some(5)
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                lt_source::ByteSource::read_at(b"ABCDE".as_slice(), offset, &mut buf[..1])
            }
        }

        let source = SourceAdapter(Trickle);
        let mut buf = [0; 4];
        assert_eq!(source.len(), Some(5));
        assert_eq!(source.read_at(1, &mut buf), Ok(4));
        assert_eq!(&buf, b"BCDE");
        assert_eq!(source.read_at(3, &mut buf), Ok(2));
        assert_eq!(&buf[..2], b"DE");
    }

    #[test]
    fn reads_above_the_bound_are_refused_everywhere() {
        let memory = MemorySource(vec![0; 8].into());
        let mut big = vec![0; MAX_READ_BYTES as usize + 1];
        assert_eq!(memory.read_at(0, &mut big), Err(ReadError::TooLarge));
        let file = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(
            FileSource::open(file.path()).unwrap().read_at(0, &mut big),
            Err(ReadError::TooLarge)
        );
        let (metered, meter) = MeteredSource::new(Box::new(memory), u64::MAX);
        assert_eq!(metered.read_at(0, &mut big), Err(ReadError::TooLarge));
        assert_eq!(meter.calls(), 0);
    }

    #[test]
    fn memory_reads_clamp_to_the_buffer() {
        let memory = MemorySource(b"abc".to_vec().into());
        let mut buf = [0; 8];
        assert_eq!(memory.read_at(1, &mut buf).unwrap(), 2);
        assert_eq!(memory.read_at(u64::MAX, &mut buf).unwrap(), 0);
        assert_eq!(memory.len(), Some(3));
    }

    #[test]
    fn metering_counts_reads_and_stops_at_the_budget() {
        let (metered, meter) = MeteredSource::new(Box::new(MemorySource(vec![1; 100].into())), 64);
        let mut buf = [0; 40];
        assert_eq!(metered.read_at(0, &mut buf).unwrap(), 40);
        assert_eq!(metered.read_at(40, &mut buf).unwrap(), 40);
        assert_eq!(
            metered.read_at(80, &mut buf),
            Err(ReadError::BudgetExhausted)
        );
        assert_eq!((meter.calls(), meter.bytes()), (2, 80));
        assert_eq!(metered.len(), Some(100));
        #[cfg(unix)]
        assert!(metered.descriptor().is_none());
    }

    #[test]
    fn io_failures_are_reported() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let write_only = std::fs::File::options()
            .write(true)
            .open(file.path())
            .unwrap();
        let source = FileSource::assemble(
            lt_source::FileSource::from_file(write_only).unwrap(),
            None,
            0,
        );
        assert!(matches!(
            source.read_at(0, &mut [0; 4]),
            Err(ReadError::Io(_))
        ));
    }

    #[test]
    fn a_full_pool_rotates_a_books_oldest_member_out_for_its_newest() {
        let pool: &'static lt_source::RangePool =
            Box::leak(Box::new(lt_source::RangePool::new(40)));
        let file = tempfile::NamedTempFile::new().unwrap();
        let source = FileSource::open(file.path()).unwrap();
        let member = |byte: u8, len: usize| -> Arc<[u8]> { vec![byte; len].into() };
        let key = |header_offset: u64| HeldMemberKey {
            header_offset,
            flags: 0,
            method: 0,
            crc32: 0,
            compressed_size: 10,
            uncompressed_size: 10,
            raw_name: Arc::from(b"p.png".as_slice()),
            local_name_verified: false,
        };
        for slot in 0..4 {
            source.keep_refused_in(pool, key(slot), member(1, 10));
        }
        assert_eq!(pool.used(), 40);
        // Four are held and the pool is full: the newest still gets in.
        source.keep_refused_in(pool, key(9), member(9, 10));
        assert!(source.take_refused(&key(0)).is_none(), "the oldest went");
        assert_eq!(source.take_refused(&key(9)).unwrap()[0], 9);
        // Taking returns the lease; a member larger than the pool is not kept.
        source.keep_refused_in(pool, key(10), member(2, 41));
        assert!(source.take_refused(&key(10)).is_none());
        assert_eq!(pool.used(), 30, "an oversized member evicts nothing");
        assert!(source.take_refused(&key(1)).is_some() && source.take_refused(&key(3)).is_some());
    }
}
