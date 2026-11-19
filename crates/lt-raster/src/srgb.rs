//! Exact sRGB transfer for 8-bit channels.
//!
//! Decoding uses a 256-entry table. Encoding rounds to the nearest 8-bit code
//! in the encoded domain by searching the 255 linear-light midpoints, so the
//! round trip of every code is the identity and no table quantisation leaks
//! into the reference output.

use std::sync::LazyLock;

struct Tables {
    decode: [f32; 256],
    midpoints: [f32; 255],
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let mut decode = [0.0; 256];
    for (code, value) in (0u8..=255).zip(decode.iter_mut()) {
        *value = to_linear(f64::from(code) / 255.0);
    }
    let mut midpoints = [0.0; 255];
    for (code, value) in (0u8..255).zip(midpoints.iter_mut()) {
        *value = to_linear((f64::from(code) + 0.5) / 255.0);
    }
    Tables { decode, midpoints }
});

#[allow(clippy::cast_possible_truncation)] // Narrowing to f32 is the table's precision.
fn to_linear(encoded: f64) -> f32 {
    let linear = if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    };
    linear as f32
}

/// Linear-light value of an 8-bit sRGB code.
#[must_use]
pub fn decode(code: u8) -> f32 {
    TABLES.decode[usize::from(code)]
}

/// The 8-bit sRGB code nearest to a linear-light value; out-of-range input
/// saturates.
#[must_use]
pub fn encode(linear: f32) -> u8 {
    let code = TABLES.midpoints.partition_point(|&mid| mid <= linear);
    u8::try_from(code).expect("255 midpoints yield codes 0..=255")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_round_trips() {
        for code in 0..=255u8 {
            assert_eq!(encode(decode(code)), code);
        }
    }

    #[test]
    fn encoding_saturates_and_is_monotonic() {
        assert_eq!(encode(-1.0), 0);
        assert_eq!(encode(2.0), 255);
        assert!((decode(255) - 1.0).abs() < 1e-6);
        let mut previous = 0;
        for step in 0..=1000u16 {
            let code = encode(f32::from(step) / 1000.0);
            assert!(code >= previous);
            previous = code;
        }
        // Linear mid-grey is sRGB 188, not 128.
        assert_eq!(encode(0.5), 188);
    }
}
