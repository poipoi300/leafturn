//! Where a picture lands in the bound box, and the pixel fix-up libmpv needs.

/// The size of a `src_w` by `src_h` picture scaled down to fit a box of
/// `max_w` by `max_h`, keeping its aspect ratio and never enlarging it.
/// Neither side is ever zero.
#[must_use]
pub fn fit(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (src_w, src_h) = (src_w.max(1), src_h.max(1));
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    let (sw, sh, mw, mh) = (
        u64::from(src_w),
        u64::from(src_h),
        u64::from(max_w.max(1)),
        u64::from(max_h.max(1)),
    );
    let round = |numerator: u64, denominator: u64| {
        u32::try_from(((numerator * 2 + denominator) / (denominator * 2)).max(1))
            .expect("a scaled side never exceeds its source")
    };
    // Compare aspect ratios without division: the box is wider than the
    // picture when mw / mh > sw / sh.
    if sw * mh >= sh * mw {
        (max_w.max(1), round(sh * mw, sw))
    } else {
        (round(sw * mh, sh), max_h.max(1))
    }
}

/// Sets the fourth byte of every pixel of a `bgr0` row to 255. libmpv leaves
/// that byte unspecified, and the host reads the frame as opaque BGRA.
pub fn force_opaque(row: &mut [u8]) {
    let (pixels, _) = row.as_chunks_mut::<4>();
    // SAFETY: a pixel and a u32 are both four bytes with no invalid bit
    // patterns, and `align_to_mut` keeps the three parts disjoint and inside
    // `pixels`. Rows from the arena are 64-byte aligned, so the word loop
    // covers all of them; a misaligned row falls into `head` and `tail`.
    let (head, words, tail) = unsafe { pixels.align_to_mut::<u32>() };
    let opaque = u32::from_ne_bytes([0, 0, 0, 255]);
    for word in words {
        *word |= opaque;
    }
    for pixel in head.iter_mut().chain(tail) {
        pixel[3] = 255;
    }
}

/// A cheap signature of a picture: a hash of every eighth row. Two renders of
/// the same frame match; two different frames do not, short of a static scene,
/// where sending either is the same picture anyway.
#[must_use]
pub fn signature(pixels: &[u8], stride: usize, width: u32, height: u32) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    for row in pixels
        .chunks(stride.max(1))
        .take(height as usize)
        .step_by(8)
    {
        hasher.write(&row[..(width as usize * 4).min(row.len())]);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_inside_the_box_are_left_alone() {
        assert_eq!(fit(320, 180, 640, 360), (320, 180));
        assert_eq!(fit(640, 360, 640, 360), (640, 360));
    }

    #[test]
    fn wide_boxes_and_tall_boxes_keep_the_aspect_ratio() {
        assert_eq!(fit(1280, 720, 640, 640), (640, 360));
        assert_eq!(fit(1280, 720, 1920, 360), (640, 360));
        assert_eq!(fit(720, 1280, 640, 640), (360, 640));
        assert_eq!(fit(3840, 2160, 1920, 1080), (1920, 1080));
    }

    #[test]
    fn odd_ratios_round_to_the_nearest_pixel_and_never_reach_zero() {
        // 1000 x 333 into 100 wide: 33.3 rounds down.
        assert_eq!(fit(1000, 333, 100, 100), (100, 33));
        // 1000 x 337 into 100 wide: 33.7 rounds up.
        assert_eq!(fit(1000, 337, 100, 100), (100, 34));
        assert_eq!(fit(10_000, 1, 100, 100), (100, 1));
        assert_eq!(fit(0, 0, 100, 100), (1, 1));
        assert_eq!(fit(500, 500, 0, 0), (1, 1));
    }

    #[test]
    fn a_signature_tells_pictures_apart_and_ignores_row_padding() {
        let picture = |fill: u8, pad: u8| {
            let mut bytes = vec![pad; 64 * 20];
            for row in bytes.chunks_mut(64) {
                row[..32].fill(fill);
            }
            bytes
        };
        let base = signature(&picture(1, 0), 64, 8, 20);
        assert_eq!(base, signature(&picture(1, 9), 64, 8, 20));
        assert_ne!(base, signature(&picture(2, 0), 64, 8, 20));
        // A buffer shorter than its stride is hashed as far as it goes.
        assert_eq!(signature(&[1, 2], 64, 8, 20), signature(&[1, 2], 64, 8, 20));
        assert_ne!(signature(&[1, 2], 64, 8, 20), signature(&[1, 3], 64, 8, 20));
    }

    #[test]
    fn padding_bytes_become_opaque_whatever_the_alignment() {
        for offset in 0..4 {
            for len_pixels in [0, 1, 3, 17] {
                let mut backing = vec![0_u8; len_pixels * 4 + 8];
                let row = &mut backing[offset..offset + len_pixels * 4];
                for (index, byte) in row.iter_mut().enumerate() {
                    *byte = u8::try_from(index % 4 * 10).unwrap();
                }
                force_opaque(row);
                for pixel in row.chunks(4) {
                    assert_eq!(pixel[..3], [0, 10, 20], "colour bytes are untouched");
                    assert_eq!(pixel[3], 255);
                }
            }
        }
    }
}
