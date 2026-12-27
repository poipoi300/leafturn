//! A synthesized single-block 7z for libarchive. The envelope holds a fresh
//! plain header for one validated block, so libarchive never parses the live
//! archive's metadata and never reaches another block. Its packed bytes are
//! read straight from the validated range of the real source.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use lt_format_api::{ByteSource, Limit, ProviderError, ReadError};

use super::{MAX_SOURCE_BYTES, SharedSource};

const SIGNATURE: &[u8] = b"7z\xbc\xaf\x27\x1c\0\x04";
const START_HEADER_BYTES: u64 = 32;
const FETCH_BYTES: usize = 64 << 10;

/// One coder of the block in decode order.
pub(super) struct Coder<'a> {
    pub id: &'a [u8],
    pub properties: &'a [u8],
    pub unpack_size: u64,
}

/// A plain header and start header for one block. Member checksums are not
/// declared: the worker verifies them itself.
pub(super) struct Envelope {
    start: [u8; 32],
    header: Vec<u8>,
}

impl Envelope {
    /// `coders` run in decode order: the first reads the packed stream and each
    /// later one reads its predecessor. `extra` adds a final, unnamed member
    /// that the stream is not expected to fill.
    pub(super) fn new(coders: &[Coder], packed_len: u64, members: &[u64], extra: u64) -> Self {
        let mut header = vec![1, 4, 6];
        number(&mut header, 0);
        number(&mut header, 1);
        header.push(9);
        number(&mut header, packed_len);
        header.extend([0, 7, 11]);
        number(&mut header, 1);
        header.push(0);
        number(&mut header, coders.len() as u64);
        for coder in coders {
            let properties = !coder.properties.is_empty();
            header.push(
                u8::try_from(coder.id.len()).expect("method ids are short")
                    | u8::from(properties) << 5,
            );
            header.extend(coder.id);
            if properties {
                number(&mut header, coder.properties.len() as u64);
                header.extend(coder.properties);
            }
        }
        for coder in 1..coders.len() as u64 {
            // Each coder reads the output of the one before it.
            number(&mut header, coder);
            number(&mut header, coder - 1);
        }
        header.push(12);
        for coder in coders {
            number(&mut header, coder.unpack_size + extra);
        }
        header.extend([0, 8, 13]);
        let streams = members.len() + usize::from(extra != 0);
        number(&mut header, streams as u64);
        if streams > 1 {
            header.push(9);
            for size in members.iter().take(streams - 1) {
                number(&mut header, *size);
            }
        }
        header.extend([0, 0, 5]);
        number(&mut header, streams as u64);
        let mut names = vec![0];
        for name in (0..members.len())
            .map(|ordinal| ordinal.to_string())
            .chain((extra != 0).then(|| Self::EXTRA.to_string()))
        {
            for unit in name.encode_utf16().chain([0]) {
                names.extend(unit.to_le_bytes());
            }
        }
        header.push(17);
        number(&mut header, names.len() as u64);
        header.extend(names);
        header.extend([0, 0]);

        let mut tail = Vec::new();
        tail.extend(packed_len.to_le_bytes());
        tail.extend((header.len() as u64).to_le_bytes());
        tail.extend(crc32fast::hash(&header).to_le_bytes());
        let mut start = [0; 32];
        start[..8].copy_from_slice(SIGNATURE);
        start[8..12].copy_from_slice(&crc32fast::hash(&tail).to_le_bytes());
        start[12..].copy_from_slice(&tail);
        Self { start, header }
    }

    /// The header's length, which follows the packed range.
    pub(super) fn header_len(&self) -> u64 {
        self.header.len() as u64
    }

    /// The name of the final member that `extra` adds.
    pub(super) const EXTRA: &'static str = "extra";

    /// The name libarchive reports for the member at `ordinal`.
    pub(super) fn name(ordinal: usize) -> String {
        ordinal.to_string()
    }
}

pub(super) fn number(out: &mut Vec<u8>, value: u64) {
    let mut first = 0_u8;
    let mut mask = 0x80_u8;
    let mut extra = 0;
    while extra < 8 {
        if value < 1 << (7 * (extra + 1)) {
            first |= u8::try_from(value >> (8 * extra)).expect("the high bits fit the first byte");
            break;
        }
        first |= mask;
        mask >>= 1;
        extra += 1;
    }
    out.push(first);
    out.extend(&value.to_le_bytes()[..extra]);
}

/// Where an envelope's packed bytes come from.
pub(super) enum Packed {
    /// The real source, read as libarchive asks and charged to the budget.
    Live {
        source: SharedSource,
        budget: Arc<AtomicU64>,
        start: u64,
    },
    /// Bytes read once already, so that every pass decodes the same stream.
    Memory(Arc<Vec<u8>>),
}

/// Reads real source bytes under a budget, which a short budget clamps and an
/// empty one refuses.
fn read_budgeted(
    source: &SharedSource,
    budget: &AtomicU64,
    offset: u64,
    buf: &mut [u8],
) -> Result<usize, ReadError> {
    let remaining = budget.load(Ordering::Relaxed);
    let count = buf
        .len()
        .min(usize::try_from(remaining).unwrap_or(usize::MAX));
    if count == 0 && !buf.is_empty() {
        return Err(ReadError::BudgetExhausted);
    }
    let read = source
        .lock()
        .expect("archive source lock poisoned")
        .read_at(offset, &mut buf[..count])?;
    budget.store(remaining - read as u64, Ordering::Relaxed);
    Ok(read)
}

/// Reads a packed range into memory, in bounded steps that each give the
/// source a chance to cancel.
pub(super) fn fetch(
    source: &SharedSource,
    budget: &AtomicU64,
    start: u64,
    len: u64,
    mut poll: impl FnMut() -> Result<(), ProviderError>,
) -> Result<Arc<Vec<u8>>, ProviderError> {
    let len = usize::try_from(len).map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
    let mut chunk = vec![0; FETCH_BYTES];
    while bytes.len() < len {
        poll()?;
        let count = chunk.len().min(len - bytes.len());
        let offset = start + bytes.len() as u64;
        let read = read_budgeted(source, budget, offset, &mut chunk[..count])?;
        if read == 0 {
            return Err(ProviderError::Truncated);
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(Arc::new(bytes))
}

/// The envelope's bytes: its start header, the block's packed range, then its
/// header.
pub(super) struct EnvelopeSource {
    packed: Packed,
    packed_len: u64,
    envelope: Envelope,
}

impl EnvelopeSource {
    /// Fails when the envelope would be longer than a source may be.
    pub(super) fn new(
        packed: Packed,
        packed_len: u64,
        envelope: Envelope,
    ) -> Result<Self, ProviderError> {
        START_HEADER_BYTES
            .checked_add(packed_len)
            .and_then(|end| end.checked_add(envelope.header_len()))
            .filter(|&len| len <= MAX_SOURCE_BYTES)
            .ok_or(ProviderError::LimitExceeded(Limit::ReadBytes))?;
        Ok(Self {
            packed,
            packed_len,
            envelope,
        })
    }

    fn packed_end(&self) -> u64 {
        START_HEADER_BYTES + self.packed_len
    }
}

impl ByteSource for EnvelopeSource {
    fn len(&self) -> Option<u64> {
        Some(self.packed_end() + self.envelope.header.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let copy = |bytes: &[u8], from: u64, buf: &mut [u8]| {
            let from = usize::try_from(from).unwrap_or(usize::MAX).min(bytes.len());
            let count = buf.len().min(bytes.len() - from);
            buf[..count].copy_from_slice(&bytes[from..from + count]);
            Ok(count)
        };
        if offset < START_HEADER_BYTES {
            return copy(&self.envelope.start, offset, buf);
        }
        if offset >= self.packed_end() {
            return copy(&self.envelope.header, offset - self.packed_end(), buf);
        }
        let within = offset - START_HEADER_BYTES;
        let len = buf
            .len()
            .min(usize::try_from(self.packed_len - within).unwrap_or(usize::MAX));
        let buf = &mut buf[..len];
        match &self.packed {
            Packed::Memory(bytes) => copy(bytes, within, buf),
            Packed::Live {
                source,
                budget,
                start,
            } => read_budgeted(source, budget, start + within, buf),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct Bytes(Vec<u8>);

    impl ByteSource for Bytes {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let start = usize::try_from(offset).unwrap().min(self.0.len());
            let count = buf.len().min(self.0.len() - start);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    fn envelope_source(budget: u64) -> (EnvelopeSource, Arc<AtomicU64>) {
        let coders = [Coder {
            id: &[0],
            properties: &[],
            unpack_size: 3,
        }];
        let envelope = Envelope::new(&coders, 3, &[3], 0);
        // The packed stream sits at offset 5 of the real source.
        let source: SharedSource = Arc::new(Mutex::new(Box::new(Bytes(b"01234abc56".to_vec()))));
        let budget = Arc::new(AtomicU64::new(budget));
        let packed = Packed::Live {
            source,
            budget: Arc::clone(&budget),
            start: 5,
        };
        let source = EnvelopeSource::new(packed, 3, envelope).unwrap();
        (source, budget)
    }

    #[test]
    fn numbers_use_the_seven_zip_encoding() {
        for (value, bytes) in [
            (0, vec![0]),
            (0x7f, vec![0x7f]),
            (0x80, vec![0x80, 0x80]),
            (0x3fff, vec![0xbf, 0xff]),
            (0x4000, vec![0xc0, 0x00, 0x40]),
            (1 << 28, vec![0xf0, 0, 0, 0, 0x10]),
            (u64::MAX, vec![0xff; 9]),
        ] {
            let mut out = Vec::new();
            number(&mut out, value);
            assert_eq!(out, bytes, "{value}");
        }
    }

    #[test]
    fn the_source_serves_the_start_header_the_packed_range_and_the_header() {
        let (source, budget) = envelope_source(10);
        let total = usize::try_from(source.len().unwrap()).unwrap();
        let mut all = vec![0; total];
        // Reads that cross no region boundary, one byte at a time.
        for (offset, byte) in all.iter_mut().enumerate() {
            assert_eq!(
                source.read_at(offset as u64, std::slice::from_mut(byte)),
                Ok(1)
            );
        }
        assert_eq!(&all[..8], SIGNATURE);
        assert_eq!(&all[32..35], b"abc");
        assert_eq!(budget.load(Ordering::Relaxed), 7);
        let header = &all[35..];
        assert_eq!(header[0], 1);
        assert_eq!(
            u64::from_le_bytes(all[20..28].try_into().unwrap()),
            header.len() as u64
        );
        // Start of a region read across the boundary returns what the region holds.
        let mut buf = [0; 64];
        assert_eq!(source.read_at(30, &mut buf), Ok(2));
        assert_eq!(source.read_at(33, &mut buf), Ok(2));
        assert_eq!(source.read_at(35, &mut buf), Ok(header.len()));
        // Past the end is end of input.
        assert_eq!(source.read_at(total as u64, &mut buf), Ok(0));
        assert_eq!(source.read_at(u64::MAX, &mut buf), Ok(0));
    }

    #[test]
    fn packed_reads_spend_one_shared_budget() {
        let (source, budget) = envelope_source(2);
        let mut buf = [0; 3];
        assert_eq!(source.read_at(32, &mut buf), Ok(2));
        assert_eq!(&buf[..2], b"ab");
        assert_eq!(budget.load(Ordering::Relaxed), 0);
        assert_eq!(
            source.read_at(34, &mut buf),
            Err(ReadError::BudgetExhausted)
        );
        // Headers stay readable once the budget is spent.
        assert_eq!(source.read_at(0, &mut buf), Ok(3));
        assert_eq!(source.read_at(34, &mut []), Ok(0));
    }

    #[test]
    fn an_envelope_longer_than_a_source_may_be_is_refused() {
        let coders = [Coder {
            id: &[0],
            properties: &[],
            unpack_size: 3,
        }];
        let source: SharedSource = Arc::new(Mutex::new(Box::new(Bytes(Vec::new()))));
        for packed_len in [MAX_SOURCE_BYTES, u64::MAX] {
            let envelope = Envelope::new(&coders, packed_len, &[3], 0);
            assert!(matches!(
                EnvelopeSource::new(
                    Packed::Live {
                        source: SharedSource::clone(&source),
                        budget: Arc::new(AtomicU64::new(0)),
                        start: 0,
                    },
                    packed_len,
                    envelope
                ),
                Err(ProviderError::LimitExceeded(Limit::ReadBytes))
            ));
        }
    }

    #[test]
    fn fetched_bytes_are_served_from_memory_and_spend_the_budget_once() {
        let source: SharedSource = Arc::new(Mutex::new(Box::new(Bytes(b"01234abc56".to_vec()))));
        let budget = AtomicU64::new(10);
        let packed = fetch(&source, &budget, 5, 3, || Ok(())).unwrap();
        assert_eq!(&*packed, b"abc");
        assert_eq!(budget.load(Ordering::Relaxed), 7);
        for (start, len, expected) in [
            (5, 6, ProviderError::Truncated),
            (0, 8, ProviderError::LimitExceeded(Limit::ReadBytes)),
        ] {
            let budget = AtomicU64::new(if start == 0 { 4 } else { 10 });
            assert_eq!(
                fetch(&source, &budget, start, len, || Ok(())).err(),
                Some(expected)
            );
        }
        let coders = [Coder {
            id: &[0],
            properties: &[],
            unpack_size: 3,
        }];
        let envelope = Envelope::new(&coders, 3, &[3], 0);
        let memory = EnvelopeSource::new(Packed::Memory(packed), 3, envelope).unwrap();
        let mut buf = [0; 8];
        // Only the packed range is served from the bytes held.
        assert_eq!(memory.read_at(32, &mut buf), Ok(3));
        assert_eq!(&buf[..3], b"abc");
        assert_eq!(memory.read_at(33, &mut buf[..1]), Ok(1));
        assert_eq!(buf[0], b'b');
    }
}
