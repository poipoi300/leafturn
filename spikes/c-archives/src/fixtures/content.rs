//! Deterministic member bytes.

/// Steele, Lea and Flood's SplitMix64, whose output for a seed is fixed by
/// the published reference implementation (see the test vectors).
#[derive(Clone, Debug)]
pub struct SplitMix64(u64);

impl SplitMix64 {
    /// Starts the stream at `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Fills `buf` with the stream, eight bytes at a time, little endian.
    pub fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let word = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
}

/// Bytes per block of generated content.
pub const BLOCK: usize = 4096;

/// A mixture of fresh random blocks and repeats of the previous block.
///
/// `freshness` of 256 is incompressible noise (a JPEG's worth of entropy);
/// lower values repeat the previous block more often, which LZ-style
/// compressors turn into matches. The result depends only on the arguments.
pub fn member_bytes(seed: u64, ordinal: u64, len: usize, freshness: u16) -> Vec<u8> {
    let mut rng = SplitMix64::new(seed ^ ordinal.wrapping_mul(0xD6E8_FEB8_6659_FD93));
    let mut out = vec![0_u8; len];
    let mut previous: Option<(usize, usize)> = None;
    for start in (0..len).step_by(BLOCK) {
        let end = (start + BLOCK).min(len);
        let fresh = previous.is_none() || (rng.next_u64() & 0xFF) < u64::from(freshness);
        match previous {
            Some((from, to)) if !fresh => {
                for offset in 0..end - start {
                    out[start + offset] = out[from + offset % (to - from)];
                }
            }
            _ => rng.fill(&mut out[start..end]),
        }
        previous = Some((start, end));
    }
    out
}

/// Noise that LZMA2 still codes rather than stores: the low bit of every other
/// byte is cleared, which leaves about 7.5 bits of entropy per byte, the 5 to
/// 7 percent saving a JPEG shows under a general-purpose compressor. Pure
/// noise is stored raw by LZMA2 and decodes at memory speed, which no real
/// archive of photographs does.
pub fn jpeg_like_bytes(seed: u64, ordinal: u64, len: usize) -> Vec<u8> {
    let mut bytes = member_bytes(seed, ordinal, len, 256);
    for byte in bytes.iter_mut().step_by(2) {
        *byte &= 0xFE;
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_matches_the_reference_vectors() {
        let mut rng = SplitMix64::new(1_234_567);
        let expected = [
            6_457_827_717_110_365_317_u64,
            3_203_168_211_198_807_973,
            9_817_491_932_198_370_423,
            4_593_380_528_125_082_431,
            16_408_922_859_458_223_821,
        ];
        for value in expected {
            assert_eq!(rng.next_u64(), value);
        }
    }

    #[test]
    fn fill_writes_little_endian_words_and_a_partial_tail() {
        let mut whole = [0_u8; 16];
        SplitMix64::new(7).fill(&mut whole);
        let mut rng = SplitMix64::new(7);
        assert_eq!(&whole[..8], &rng.next_u64().to_le_bytes());
        assert_eq!(&whole[8..], &rng.next_u64().to_le_bytes());
        let mut tail = [0_u8; 11];
        SplitMix64::new(7).fill(&mut tail);
        assert_eq!(&tail[..], &whole[..11]);
    }

    #[test]
    fn member_bytes_are_reproducible_and_depend_on_the_ordinal() {
        let a = member_bytes(1, 0, 10_000, 128);
        assert_eq!(a, member_bytes(1, 0, 10_000, 128));
        assert_ne!(a, member_bytes(1, 1, 10_000, 128));
        assert_ne!(a, member_bytes(2, 0, 10_000, 128));
        assert_eq!(a.len(), 10_000);
        assert!(member_bytes(1, 0, 0, 128).is_empty());
    }

    #[test]
    fn jpeg_like_bytes_clear_one_bit_in_every_other_byte_and_stay_reproducible() {
        let bytes = jpeg_like_bytes(5, 2, 4096);
        assert_eq!(bytes, jpeg_like_bytes(5, 2, 4096));
        assert!(bytes.iter().step_by(2).all(|byte| byte & 1 == 0));
        let noise = member_bytes(5, 2, 4096, 256);
        assert!(
            bytes
                .iter()
                .skip(1)
                .step_by(2)
                .zip(noise.iter().skip(1).step_by(2))
                .all(|(a, b)| a == b)
        );
    }

    #[test]
    fn freshness_controls_how_often_blocks_repeat() {
        let noisy = member_bytes(3, 0, BLOCK * 64, 256);
        let repeated = member_bytes(3, 0, BLOCK * 64, 0);
        let distinct = |bytes: &[u8]| {
            let mut blocks: Vec<&[u8]> = bytes.chunks(BLOCK).collect();
            blocks.sort_unstable();
            blocks.dedup();
            blocks.len()
        };
        assert_eq!(distinct(&noisy), 64);
        assert_eq!(distinct(&repeated), 1);
    }
}
