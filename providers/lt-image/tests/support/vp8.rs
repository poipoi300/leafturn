//! Lossy WebP (VP8) keyframes for tests, whose first partition's header and
//! declared partition sizes are chosen field by field, so a test can make a
//! decoder allocate partitions the payload cannot fill.
//!
//! Generated inputs under MIT OR Apache-2.0.

#![allow(dead_code, reason = "each test binary uses part of the writer")]

/// RFC 6386's boolean encoder.
pub struct BoolWriter {
    out: Vec<u8>,
    range: u32,
    bottom: u32,
    count: i32,
}

impl Default for BoolWriter {
    fn default() -> Self {
        Self {
            out: Vec::new(),
            range: 255,
            bottom: 0,
            count: 24,
        }
    }
}

impl BoolWriter {
    /// Adds one to what is written, carrying through bytes of 255.
    fn carry(&mut self) {
        for byte in self.out.iter_mut().rev() {
            if *byte == 255 {
                *byte = 0;
            } else {
                *byte += 1;
                return;
            }
        }
    }

    /// A decision with even odds.
    pub fn flag(&mut self, set: bool) {
        let split = 1 + (((self.range - 1) * 128) >> 8);
        if set {
            self.bottom = self.bottom.wrapping_add(split);
            self.range -= split;
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.range <<= 1;
            if self.bottom & (1 << 31) != 0 {
                self.carry();
            }
            self.bottom <<= 1;
            self.count -= 1;
            if self.count == 0 {
                self.out.push((self.bottom >> 24) as u8);
                self.bottom &= (1 << 24) - 1;
                self.count = 8;
            }
        }
    }

    /// `value` in `bits` even decisions, the highest first.
    pub fn literal(&mut self, value: u32, bits: u8) {
        for bit in (0..bits).rev() {
            self.flag(value >> bit & 1 == 1);
        }
    }

    pub fn finish(mut self) -> Vec<u8> {
        let mut count = self.count;
        let mut value = self.bottom;
        if value & (1 << (32 - count)) != 0 {
            self.carry();
        }
        value <<= count & 7;
        count >>= 3;
        for _ in 0..count {
            value <<= 8;
        }
        for _ in 0..4 {
            self.out.push((value >> 24) as u8);
            value <<= 8;
        }
        self.out
    }
}

/// A first partition's header fields, each a value and its bits: a
/// keyframe's colour space and clamping type, no segmentation, the loop
/// filter's type, level and sharpness, no adjustments, and `log2_count` for
/// the partition count.
pub fn plain_header(log2_count: u32) -> Vec<(u32, u8)> {
    vec![
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 6),
        (0, 3),
        (0, 1),
        (log2_count, 2),
    ]
}

/// `fields` written as a first partition reads them.
pub fn partition(fields: &[(u32, u8)]) -> Vec<u8> {
    let mut writer = BoolWriter::default();
    for &(value, bits) in fields {
        writer.literal(value, bits);
    }
    writer.finish()
}

/// The `VP8 ` payload of a keyframe of `width` × `height` whose first
/// partition is `first`, declared as `declared` bytes, followed by `rest`.
pub fn keyframe(width: u16, height: u16, first: &[u8], declared: u32, rest: &[u8]) -> Vec<u8> {
    // Version 0, shown.
    let tag = declared << 5 | 1 << 4;
    let mut payload = tag.to_le_bytes()[..3].to_vec();
    payload.extend([0x9d, 0x01, 0x2a]);
    payload.extend(width.to_le_bytes());
    payload.extend(height.to_le_bytes());
    payload.extend(first);
    payload.extend(rest);
    payload
}

/// A keyframe of `width` × `height` declaring `sizes` for the partitions
/// after its first, each three bytes, followed by `data` bytes of them.
pub fn declaring(width: u16, height: u16, sizes: &[u32], data: usize) -> Vec<u8> {
    let count = sizes.len() + 1;
    let first = partition(&plain_header(count.trailing_zeros()));
    let mut rest: Vec<u8> = sizes
        .iter()
        .flat_map(|size| size.to_le_bytes()[..3].to_vec())
        .collect();
    rest.resize(rest.len() + data, 0);
    keyframe(
        width,
        height,
        &first,
        u32::try_from(first.len()).unwrap(),
        &rest,
    )
}
