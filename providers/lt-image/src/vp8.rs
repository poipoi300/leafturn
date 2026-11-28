//! What image-webp 0.2.4 allocates for a lossy frame's partitions before it
//! reads them (RFC 163).
//!
//! image-webp sizes each partition's buffer from the size the stream
//! declares and allocates it before reading it: the first partition from the
//! frame tag's 19 bits, the others from 24-bit sizes after the first
//! partition, behind a count in its boolean-coded header. A payload shorter
//! than a declared size makes it hold that buffer, up to 16 MiB, beside the
//! partitions it read. The header is read here as image-webp reads it,
//! through a boolean decoder that reads zeros past the partition's end:
//! image-webp reads one zero byte there, and refuses a header that reads
//! further before it allocates a partition counted here.

/// The start of a payload that holds its layout: the frame tag, a
/// keyframe's start code and size, and 64 bytes of the first partition,
/// more than the 179 even decisions before the partition count can read.
pub(crate) const HEAD_BYTES: usize = 10 + 64;

/// How a frame's partitions are declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// Where the first partition starts in the payload, and its declared
    /// size.
    first: (u64, u32),
    /// How many partitions follow it, or nothing when image-webp refuses
    /// the header before allocating them.
    count: Option<u64>,
}

/// The layout a payload starting with `head` declares, or nothing when
/// image-webp allocates no partition for it: a payload too short for its
/// frame tag, or a keyframe too short for its size or with another start
/// code.
pub(crate) fn layout(head: &[u8]) -> Option<Layout> {
    let tag = u32::from_le_bytes([*head.first()?, *head.get(1)?, *head.get(2)?, 0]);
    let keyframe = tag & 1 == 0;
    let at = if keyframe {
        if head.get(3..6)? != [0x9d, 0x01, 0x2a] || head.len() < 10 {
            return None;
        }
        10
    } else {
        3
    };
    let first = tag >> 5;
    let partition = &head[at..];
    let partition = &partition[..partition.len().min(first as usize)];
    Some(Layout {
        first: (at as u64, first),
        count: count(partition, keyframe),
    })
}

/// The partition count a first partition's header declares, or nothing for
/// a keyframe whose colour space image-webp refuses.
fn count(partition: &[u8], keyframe: bool) -> Option<u64> {
    let mut bits = Bool::new(partition);
    if keyframe {
        let colour_space = bits.literal(1);
        // The clamping type.
        bits.literal(1);
        if colour_space != 0 {
            return None;
        }
    }
    // Segmentation: whether its map and its feature data are updated.
    if bits.flag() {
        let map = bits.flag();
        if bits.flag() {
            bits.flag();
            for _ in 0..4 {
                bits.signed(7);
            }
            for _ in 0..4 {
                bits.signed(6);
            }
        }
        if map {
            for _ in 0..3 {
                if bits.flag() {
                    bits.literal(8);
                }
            }
        }
    }
    // The loop filter's type, level and sharpness, then its adjustments.
    bits.flag();
    bits.literal(6);
    bits.literal(3);
    if bits.flag() && bits.flag() {
        for _ in 0..8 {
            bits.signed(6);
        }
    }
    Some(1 << bits.literal(2))
}

impl Layout {
    /// Where the other partitions' sizes lie in the payload, three bytes
    /// each.
    pub(crate) fn sizes(&self) -> std::ops::Range<u64> {
        let start = self.first.0 + u64::from(self.first.1);
        start..start + 3 * (self.count.unwrap_or(1) - 1)
    }

    /// The largest buffer image-webp allocates that a payload of `len`
    /// bytes cannot fill, in whole words. That is the first partition, or
    /// the first other partition, whose declared size runs past the
    /// payload's end. `sizes` are the payload's bytes at [`Layout::sizes`],
    /// as many of them as it holds.
    pub(crate) fn unbacked(&self, len: u32, sizes: &[u8]) -> u64 {
        let len = u64::from(len);
        let (at, first) = self.first;
        if at + u64::from(first) > len {
            return words(first);
        }
        let range = self.sizes();
        // A single partition has no sizes, and sizes past the end are never
        // read.
        if range.is_empty() || range.end > len || (sizes.len() as u64) < range.end - range.start {
            return 0;
        }
        let mut end = range.end;
        for &[low, middle, high] in sizes.as_chunks::<3>().0 {
            let size = u32::from_le_bytes([low, middle, high, 0]);
            if end + u64::from(size) > len {
                return words(size);
            }
            end += u64::from(size);
        }
        0
    }
}

/// The largest partition buffer a whole `VP8 ` payload declares but
/// cannot fill.
pub(crate) fn unbacked(payload: &[u8]) -> u64 {
    let Some(layout) = layout(&payload[..payload.len().min(HEAD_BYTES)]) else {
        return 0;
    };
    let range = layout.sizes();
    let end = payload
        .len()
        .min(usize::try_from(range.end).unwrap_or(usize::MAX));
    let sizes = payload
        .get(usize::try_from(range.start).unwrap_or(usize::MAX)..end)
        .unwrap_or_default();
    layout.unbacked(u32::try_from(payload.len()).unwrap_or(u32::MAX), sizes)
}

/// A partition buffer: words of four bytes.
fn words(size: u32) -> u64 {
    u64::from(size.div_ceil(4)) * 4
}

/// RFC 6386's boolean decoder over `data`, reading zeros past its end.
struct Bool<'a> {
    data: &'a [u8],
    at: usize,
    value: u32,
    range: u32,
    shifted: u32,
}

impl<'a> Bool<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut bits = Self {
            data,
            at: 0,
            value: 0,
            range: 255,
            shifted: 0,
        };
        bits.value = u32::from(bits.byte()) << 8 | u32::from(bits.byte());
        bits
    }

    fn byte(&mut self) -> u8 {
        let byte = self.data.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        byte
    }

    /// A decision with even odds.
    fn flag(&mut self) -> bool {
        let split = 1 + (((self.range - 1) * 128) >> 8);
        let set = self.value >= split << 8;
        if set {
            self.value -= split << 8;
            self.range -= split;
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.value <<= 1;
            self.range <<= 1;
            self.shifted += 1;
            if self.shifted == 8 {
                self.shifted = 0;
                self.value |= u32::from(self.byte());
            }
        }
        set
    }

    /// A value of `bits` even decisions, the first the highest.
    fn literal(&mut self, bits: u8) -> u8 {
        (0..bits).fold(0, |value, _| value << 1 | u8::from(self.flag()))
    }

    /// image-webp's optional signed value: a flag, then a magnitude of
    /// `bits` and a sign.
    fn signed(&mut self, bits: u8) {
        if self.flag() {
            self.literal(bits);
            self.flag();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
