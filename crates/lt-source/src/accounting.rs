use crate::byte_source::{ByteSource, SeekClass};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

/// What a source has served so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoStats {
    /// Bytes returned by successful reads.
    pub bytes_read: u64,
    /// Calls to `read_at`, including failed and empty ones.
    pub read_calls: u64,
}

/// Counts the bytes and calls that pass through a source.
///
/// Bytes read is the evidence behind "distant ZIP seek costs no more than the
/// member plus the directory" (PLAN §12), so every provider reads through one.
#[derive(Debug)]
pub struct CountingSource<S> {
    inner: S,
    bytes_read: AtomicU64,
    read_calls: AtomicU64,
}

impl<S> CountingSource<S> {
    /// Starts counting at zero.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            bytes_read: AtomicU64::new(0),
            read_calls: AtomicU64::new(0),
        }
    }

    /// The totals so far.
    pub fn stats(&self) -> IoStats {
        IoStats {
            bytes_read: self.bytes_read.load(Ordering::Relaxed),
            read_calls: self.read_calls.load(Ordering::Relaxed),
        }
    }

    /// Returns the totals so far and starts again from zero.
    pub fn take_stats(&self) -> IoStats {
        IoStats {
            bytes_read: self.bytes_read.swap(0, Ordering::Relaxed),
            read_calls: self.read_calls.swap(0, Ordering::Relaxed),
        }
    }
}

impl<S: ByteSource> ByteSource for CountingSource<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.read_calls.fetch_add(1, Ordering::Relaxed);
        let count = self.inner.read_at(offset, buf)?;
        self.bytes_read.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counting_source_totals_bytes_and_calls() {
        let source = CountingSource::new(b"0123456789".to_vec());
        let mut buf = [0_u8; 4];
        source.read_at(0, &mut buf).unwrap();
        source.read_at(8, &mut buf).unwrap();
        source.read_at(20, &mut buf).unwrap();
        assert_eq!(
            source.stats(),
            IoStats {
                bytes_read: 6,
                read_calls: 3
            }
        );
        assert_eq!(source.len(), Some(10));
        assert_eq!(source.seek_class(), SeekClass::Random);
    }

    #[test]
    fn take_stats_resets_the_totals() {
        let source = CountingSource::new(b"abcdef".to_vec());
        let mut buf = [0_u8; 6];
        source.read_at(0, &mut buf).unwrap();
        assert_eq!(source.take_stats().bytes_read, 6);
        assert_eq!(source.stats(), IoStats::default());
    }

    #[test]
    fn failed_reads_count_as_calls_but_not_bytes() {
        struct Broken;
        impl ByteSource for Broken {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::TimedOut.into())
            }
        }
        let source = CountingSource::new(Broken);
        let mut buf = [0_u8; 1];
        assert!(source.read_at(0, &mut buf).is_err());
        assert_eq!(
            source.stats(),
            IoStats {
                bytes_read: 0,
                read_calls: 1
            }
        );
    }
}
