//! The provider-facing `lt:format` byte source as an `lt-source` source, so
//! the `lt:format` side of the worker reads media through the same
//! positional-read IO callbacks as the stream side, whatever the host
//! handed it: a file, an archive member it spooled, or bytes in memory.

use std::io;
use std::sync::{Mutex, PoisonError};

use lt_format_api::{MAX_READ_BYTES, ReadError};

/// An `lt:format` source behind `lt_source::ByteSource`.
///
/// `lt:format` sources are `Send` but not `Sync`, so reads take a lock;
/// FFmpeg reads from one thread at a time anyway. Each read is capped at the
/// `lt:format` bound of 1 MiB, and a short read is passed on as such.
pub struct FormatSource {
    inner: Mutex<Box<dyn lt_format_api::ByteSource>>,
    len: Option<u64>,
}

impl std::fmt::Debug for FormatSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormatSource")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl FormatSource {
    /// Wraps `source`.
    #[must_use]
    pub fn new(source: Box<dyn lt_format_api::ByteSource>) -> Self {
        let len = source.len();
        Self {
            inner: Mutex::new(source),
            len,
        }
    }
}

fn io_error(error: ReadError) -> io::Error {
    io::Error::other(error.to_string())
}

impl lt_source::ByteSource for FormatSource {
    fn len(&self) -> Option<u64> {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let cap = buf.len().min(MAX_READ_BYTES as usize);
        let source = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        source.read_at(offset, &mut buf[..cap]).map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use lt_source::ByteSource as _;

    use super::*;

    /// Bytes in memory behind the `lt:format` trait, recording read sizes.
    struct Memory {
        bytes: Vec<u8>,
        largest: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail: bool,
    }

    impl lt_format_api::ByteSource for Memory {
        fn len(&self) -> Option<u64> {
            Some(self.bytes.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            if self.fail {
                return Err(ReadError::BudgetExhausted);
            }
            if buf.len() > MAX_READ_BYTES as usize {
                return Err(ReadError::TooLarge);
            }
            self.largest
                .fetch_max(buf.len(), std::sync::atomic::Ordering::Relaxed);
            let start = usize::try_from(offset).unwrap().min(self.bytes.len());
            let count = buf.len().min(self.bytes.len() - start);
            buf[..count].copy_from_slice(&self.bytes[start..start + count]);
            Ok(count)
        }
    }

    #[test]
    fn reads_are_capped_at_the_format_bound_and_errors_become_io_errors() {
        let largest = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let source = FormatSource::new(Box::new(Memory {
            bytes: (0..=255).cycle().take(3 << 20).collect(),
            largest: std::sync::Arc::clone(&largest),
            fail: false,
        }));
        assert_eq!(source.len(), Some(3 << 20));
        let mut buf = vec![0; 2 << 20];
        assert_eq!(source.read_at(5, &mut buf).unwrap(), 1 << 20);
        assert_eq!(buf[0], 5);
        assert_eq!(largest.load(std::sync::atomic::Ordering::Relaxed), 1 << 20);
        assert_eq!(source.read_at(3 << 20, &mut buf).unwrap(), 0);
        assert!(format!("{source:?}").contains("len"));
        let broken = FormatSource::new(Box::new(Memory {
            bytes: Vec::new(),
            largest,
            fail: true,
        }));
        let error = broken.read_at(0, &mut buf).unwrap_err();
        assert!(error.to_string().contains("budget"), "{error}");
    }
}
