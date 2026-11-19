//! Host byte sources and per-session read metering.
//!
//! `lt-source` (spike C) owns the host's positional reads, with its own
//! `lt_source::ByteSource`: `io::Result` reads, a seek class, no descriptor.
//! It does not implement this crate's provider-facing [`ByteSource`], whose
//! typed `ReadError` and read-only `descriptor()` mirror the WIT. Until an
//! adapter in this module wraps `lt_source::ByteSource` (forwarding the
//! descriptor of `lt_source::FileSource`, which does not expose one yet),
//! [`FileSource`] and [`MemorySource`] adapt files and buffers directly.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lt_format_api::{ByteSource, MAX_READ_BYTES, ReadError};

fn check_len(buf: &[u8]) -> Result<(), ReadError> {
    if buf.len() > MAX_READ_BYTES as usize {
        Err(ReadError::TooLarge)
    } else {
        Ok(())
    }
}

/// A read-only file.
#[derive(Debug)]
pub struct FileSource {
    file: File,
    len: u64,
}

impl FileSource {
    /// Opens `path` read-only.
    ///
    /// # Errors
    ///
    /// The open or metadata failure.
    pub fn open(path: &std::path::Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self { file, len })
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> Option<u64> {
        Some(self.len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        check_len(buf)?;
        let mut filled = 0;
        while filled < buf.len() {
            #[cfg(unix)]
            let read = std::os::unix::fs::FileExt::read_at(
                &self.file,
                &mut buf[filled..],
                offset + filled as u64,
            );
            #[cfg(windows)]
            let read = std::os::windows::fs::FileExt::seek_read(
                &self.file,
                &mut buf[filled..],
                offset + filled as u64,
            );
            match read {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(ReadError::Io(error.to_string())),
            }
        }
        Ok(filled)
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        Some(std::os::fd::AsFd::as_fd(&self.file))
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
        let mut source = FileSource::open(file.path()).unwrap();
        source.file = File::options().write(true).open(file.path()).unwrap();
        assert!(matches!(
            source.read_at(0, &mut [0; 4]),
            Err(ReadError::Io(_))
        ));
    }
}
