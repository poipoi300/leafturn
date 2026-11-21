//! `std::io` access to a [`ByteSource`] for providers built on stream decoders.

use std::io::{self, BufRead, Read, Seek, SeekFrom};

use crate::provider::{ByteSource, MAX_READ_BYTES};
use crate::types::ReadError;

/// A buffered, seekable reader that issues only bounded `read_at` calls.
pub struct SourceReader<'a> {
    source: &'a dyn ByteSource,
    position: u64,
    buffer: Vec<u8>,
    filled: usize,
    consumed: usize,
    chunk: usize,
    remaining: u64,
}

impl<'a> SourceReader<'a> {
    /// Reads `source` in chunks of `chunk` bytes, clamped to
    /// `1..=MAX_READ_BYTES`.
    #[must_use]
    pub fn new(source: &'a dyn ByteSource, chunk: u32) -> Self {
        let chunk = chunk.clamp(1, MAX_READ_BYTES) as usize;
        Self {
            source,
            position: 0,
            buffer: vec![0; chunk],
            filled: 0,
            consumed: 0,
            chunk,
            remaining: u64::MAX,
        }
    }

    /// Caps the total bytes fetched from the source, including read-ahead
    /// and repeated reads after seeking.
    #[must_use]
    pub const fn with_read_budget(mut self, bytes: u64) -> Self {
        self.remaining = bytes;
        self
    }

    /// Reads a small span without read-ahead under the same cumulative budget.
    /// Leaves the buffered cursor in place.
    ///
    /// # Errors
    ///
    /// Propagates source failures and rejects requests beyond the budget.
    pub fn read_at_bounded(&mut self, offset: u64, data: &mut [u8]) -> Result<usize, ReadError> {
        if data.len() > MAX_READ_BYTES as usize {
            return Err(ReadError::TooLarge);
        }
        if data.len() as u64 > self.remaining {
            return Err(ReadError::BudgetExhausted);
        }
        let read = self.source.read_at(offset, data)?;
        self.remaining -= read as u64;
        Ok(read)
    }

    fn discard_buffer(&mut self) {
        self.filled = 0;
        self.consumed = 0;
    }
}

impl BufRead for SourceReader<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.consumed == self.filled {
            let chunk =
                usize::try_from(self.remaining.min(self.chunk as u64)).expect("at most one buffer");
            if chunk == 0 {
                return Err(io::Error::other(ReadError::BudgetExhausted));
            }
            let read = self
                .source
                .read_at(self.position, &mut self.buffer[..chunk])
                .map_err(io::Error::other)?;
            self.remaining -= read as u64;
            self.filled = read;
            self.consumed = 0;
        }
        Ok(&self.buffer[self.consumed..self.filled])
    }

    fn consume(&mut self, amount: usize) {
        let amount = amount.min(self.filled - self.consumed);
        self.consumed += amount;
        self.position += amount as u64;
    }
}

impl Read for SourceReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let count = available.len().min(out.len());
        out[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

impl Seek for SourceReader<'_> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "seek outside the source");
        let position = match target {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => {
                let len = self.source.len().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "source length unknown")
                })?;
                len.checked_add_signed(delta)
            }
        }
        .ok_or_else(invalid)?;
        let buffered_start = self.position - self.consumed as u64;
        let buffered_end = buffered_start + self.filled as u64;
        if (buffered_start..=buffered_end).contains(&position) {
            self.consumed = usize::try_from(position - buffered_start).map_err(|_| invalid())?;
        } else {
            self.discard_buffer();
        }
        self.position = position;
        Ok(position)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Counted {
        bytes: Vec<u8>,
        reads: std::sync::Mutex<Vec<(u64, usize)>>,
        known_len: bool,
    }

    impl Counted {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                bytes,
                reads: std::sync::Mutex::default(),
                known_len: true,
            }
        }
    }

    impl ByteSource for Counted {
        fn len(&self) -> Option<u64> {
            self.known_len.then_some(self.bytes.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            if buf.len() > MAX_READ_BYTES as usize {
                return Err(ReadError::TooLarge);
            }
            self.reads.lock().unwrap().push((offset, buf.len()));
            let start = usize::try_from(offset).unwrap().min(self.bytes.len());
            let count = buf.len().min(self.bytes.len() - start);
            buf[..count].copy_from_slice(&self.bytes[start..start + count]);
            Ok(count)
        }
    }

    #[test]
    fn read_ahead_and_exact_spans_share_one_budget() {
        let source = Counted::new((0..64).collect());
        let mut reader = SourceReader::new(&source, 8).with_read_budget(13);
        let mut bytes = [0; 4];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0, 1, 2, 3]);
        assert_eq!(reader.read_at_bounded(20, &mut bytes), Ok(4));
        assert_eq!(bytes, [20, 21, 22, 23]);
        assert_eq!(
            reader.read_at_bounded(30, &mut bytes),
            Err(ReadError::BudgetExhausted)
        );
        reader.seek(SeekFrom::Start(30)).unwrap();
        assert_eq!(reader.read(&mut bytes).unwrap(), 1);
        let error = reader.read(&mut bytes).unwrap_err();
        assert_eq!(
            error.get_ref().unwrap().downcast_ref::<ReadError>(),
            Some(&ReadError::BudgetExhausted)
        );
        assert_eq!(
            source.reads.lock().unwrap().as_slice(),
            &[(0, 8), (20, 4), (30, 1)]
        );
    }

    #[test]
    fn reads_stream_the_source_in_bounded_chunks() {
        let source = Counted::new((0..=255).cycle().take(10_000).collect());
        let mut reader = SourceReader::new(&source, 4096);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, source.bytes);
        let reads = source.reads.lock().unwrap();
        assert_eq!(
            *reads,
            [(0, 4096), (4096, 4096), (8192, 4096), (10_000, 4096)]
        );
    }

    #[test]
    fn chunk_size_is_clamped_to_the_per_call_bound() {
        let source = Counted::new(vec![7; 3 << 20]);
        let mut reader = SourceReader::new(&source, u32::MAX);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out.len(), 3 << 20);
        assert!(
            source
                .reads
                .lock()
                .unwrap()
                .iter()
                .all(|&(_, len)| len == MAX_READ_BYTES as usize)
        );
        let mut tiny = SourceReader::new(&source, 0);
        let mut byte = [0];
        tiny.read_exact(&mut byte).unwrap();
        assert_eq!(source.reads.lock().unwrap().last(), Some(&(0, 1)));
    }

    #[test]
    fn seeks_inside_the_buffer_reuse_it() {
        let source = Counted::new((0..100).collect());
        let mut reader = SourceReader::new(&source, 64);
        let mut two = [0; 2];
        reader.read_exact(&mut two).unwrap();
        assert_eq!(reader.seek(SeekFrom::Current(10)).unwrap(), 12);
        reader.read_exact(&mut two).unwrap();
        assert_eq!(two, [12, 13]);
        assert_eq!(reader.seek(SeekFrom::Start(0)).unwrap(), 0);
        reader.read_exact(&mut two).unwrap();
        assert_eq!(two, [0, 1]);
        assert_eq!(source.reads.lock().unwrap().len(), 1);
        assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), 99);
        reader.read_exact(&mut [0]).unwrap();
        assert_eq!(*source.reads.lock().unwrap().last().unwrap(), (99, 64));
    }

    #[test]
    fn invalid_seeks_fail() {
        let mut source = Counted::new(vec![0; 4]);
        let mut reader = SourceReader::new(&source, 4);
        assert_eq!(
            reader.seek(SeekFrom::Current(-1)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        source.known_len = false;
        let mut reader = SourceReader::new(&source, 4);
        assert_eq!(
            reader.seek(SeekFrom::End(0)).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn source_failures_surface_as_io_errors() {
        struct Failing(AtomicUsize);
        impl ByteSource for Failing {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(ReadError::Io("gone".into()))
            }
        }
        let source = Failing(AtomicUsize::new(0));
        let error = SourceReader::new(&source, 8).read(&mut [0; 4]).unwrap_err();
        assert!(error.to_string().contains("gone"));
        assert_eq!(source.0.load(Ordering::Relaxed), 1);
    }
}
