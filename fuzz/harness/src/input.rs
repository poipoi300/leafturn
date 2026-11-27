//! Plumbing the harnesses share: a reader over fuzz bytes and in-memory sources.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use lt_format_api::{ByteSource, MAX_READ_BYTES, ReadError};
use lt_source::SeekClass;

/// Fixed-width little-endian values read from the front of fuzz input.
/// Past the end every value is zero, so any input decodes to some sequence of
/// operations and a short one simply ends early.
pub(crate) struct Input<'a> {
    data: &'a [u8],
}

impl<'a> Input<'a> {
    pub(crate) const fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Up to `len` bytes, fewer at the end of the input.
    pub(crate) fn bytes(&mut self, len: usize) -> &'a [u8] {
        let (head, rest) = self.data.split_at(len.min(self.data.len()));
        self.data = rest;
        head
    }

    fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0; N];
        let head = self.bytes(N);
        out[..head.len()].copy_from_slice(head);
        out
    }

    pub(crate) fn u8(&mut self) -> u8 {
        self.array::<1>()[0]
    }

    pub(crate) fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.array())
    }

    pub(crate) fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.array())
    }

    pub(crate) fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.array())
    }

    pub(crate) fn bool(&mut self) -> bool {
        self.u8() & 1 == 1
    }

    /// A positive, finite scale: usually a ratio near the view scales the
    /// reader uses, sometimes the raw bits of an extreme double.
    pub(crate) fn scale(&mut self) -> f64 {
        let bits = self.u64();
        let raw = f64::from_bits(bits);
        if bits & 1 == 1 && raw.is_finite() && raw > 0.0 {
            raw
        } else {
            let top = u32::try_from(bits >> 40).expect("24 bits fit a u32");
            f64::from(top.max(1)) / 4096.0
        }
    }
}

/// The host's `MemorySource` behind its `MeteredSource`: reads above
/// [`MAX_READ_BYTES`] are refused and the cumulative bytes are capped, so a
/// provider that rereads its input forever stops as it would in the reader.
pub(crate) struct MemorySource {
    bytes: Vec<u8>,
    budget: u64,
    read: AtomicU64,
}

impl MemorySource {
    pub(crate) fn new(bytes: &[u8], budget: u64) -> Self {
        Self {
            bytes: bytes.to_vec(),
            budget,
            read: AtomicU64::new(0),
        }
    }
}

impl ByteSource for MemorySource {
    fn len(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if buf.len() > MAX_READ_BYTES as usize {
            return Err(ReadError::TooLarge);
        }
        if self.read.load(Ordering::Relaxed) >= self.budget {
            return Err(ReadError::BudgetExhausted);
        }
        let start =
            usize::try_from(offset).map_or(self.bytes.len(), |offset| offset.min(self.bytes.len()));
        let count = buf.len().min(self.bytes.len() - start);
        buf[..count].copy_from_slice(&self.bytes[start..start + count]);
        self.read.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

/// Bytes behind a source whose every read is a round trip, which switches
/// the ZIP reader to its growing remote windows and larger member reads.
pub(crate) struct Remote<'a>(pub(crate) &'a [u8]);

impl lt_source::ByteSource for Remote<'_> {
    fn len(&self) -> Option<u64> {
        lt_source::ByteSource::len(self.0)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        lt_source::ByteSource::read_at(self.0, offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        SeekClass::Sequential
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_past_the_end_read_as_zero() {
        let mut input = Input::new(&[1, 2, 3]);
        assert_eq!(input.u16(), 0x0201);
        assert!(!input.is_empty());
        assert_eq!(input.u32(), 3);
        assert!(input.is_empty());
        assert_eq!((input.u8(), input.u64(), input.bool()), (0, 0, false));
        assert!(input.bytes(4).is_empty());
    }

    #[test]
    fn scales_are_positive_and_finite() {
        for bits in [0, 1, u64::MAX, f64::NAN.to_bits(), (-1.0f64).to_bits() | 1] {
            let scale = Input::new(&bits.to_le_bytes()).scale();
            assert!(scale.is_finite() && scale > 0.0, "{bits:#x} gave {scale}");
        }
        let tiny = f64::from_bits(1).to_bits().to_le_bytes();
        assert_eq!(Input::new(&tiny).scale(), f64::from_bits(1));
    }

    #[test]
    fn memory_reads_are_bounded_and_metered() {
        let source = MemorySource::new(b"0123456789", 12);
        let mut buf = [0; 8];
        assert_eq!(source.read_at(4, &mut buf), Ok(6));
        assert_eq!(&buf[..6], b"456789");
        assert_eq!(source.read_at(u64::MAX, &mut buf), Ok(0));
        assert_eq!(source.read_at(0, &mut buf), Ok(8));
        assert_eq!(source.read_at(0, &mut buf), Err(ReadError::BudgetExhausted));
        let mut huge = vec![0; MAX_READ_BYTES as usize + 1];
        assert_eq!(source.read_at(0, &mut huge), Err(ReadError::TooLarge));
        assert_eq!(source.len(), Some(10));
        let remote = Remote(b"abc");
        assert_eq!(lt_source::ByteSource::len(&remote), Some(3));
        assert_eq!(
            lt_source::ByteSource::seek_class(&remote),
            SeekClass::Sequential
        );
        assert_eq!(
            lt_source::ByteSource::read_at(&remote, 1, &mut buf).unwrap(),
            2
        );
    }
}
