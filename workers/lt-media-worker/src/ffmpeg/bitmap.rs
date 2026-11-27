//! Bitmap subtitle pictures without FFmpeg: paletted rectangles to
//! straight-alpha BGRA, and halving a cue until it fits the wire.

use lt_format_api::stream::{BitmapCue, BitmapRect, MAX_BITMAP_CUE_BYTES};

/// Rectangles one cue may carry. Real cues carry one or two; the cap keeps
/// [`fit_to_wire`] finite, since halving never shrinks a rectangle below a
/// pixel.
pub const MAX_RECTS: usize = 64;

/// Bytes a cue's rectangles may expand to before they are sampled down as
/// they expand: four times the wire limit, which [`fit_to_wire`] then
/// halves with averaging. A hostile rectangle size never reaches the
/// allocator.
pub const MAX_EXPANDED_BYTES: u64 = 4 * MAX_BITMAP_CUE_BYTES as u64;

/// The power-of-two step at which rectangles of `sizes` (width, height in
/// pixels) are sampled so that together they expand to at most
/// [`MAX_EXPANDED_BYTES`]; 1 keeps every pixel.
#[must_use]
pub fn sampling_step(sizes: &[(usize, usize)]) -> usize {
    let expanded = |step: usize| {
        sizes.iter().fold(0_u64, |sum, &(width, height)| {
            let pixels = (width.div_ceil(step) as u64).saturating_mul(height.div_ceil(step) as u64);
            sum.saturating_add(pixels.saturating_mul(4))
        })
    };
    let mut step: usize = 1;
    while expanded(step) > MAX_EXPANDED_BYTES {
        match step.checked_mul(2) {
            Some(next) => step = next,
            None => break,
        }
    }
    step
}

/// Bytes of a paletted plane of `height` rows `stride` apart whose last row
/// holds `width` indices, or `None` when that overflows.
#[must_use]
pub fn index_bytes(stride: usize, width: usize, height: usize) -> Option<usize> {
    stride
        .checked_mul(height.checked_sub(1)?)?
        .checked_add(width)
}

/// Expands `width` by `height` palette indices, rows `stride` bytes apart,
/// through `palette` (FFmpeg's 32-bit ARGB entries) into tightly packed
/// straight-alpha BGRA, taking every `step`th pixel of every `step`th row:
/// `width.div_ceil(step)` by `height.div_ceil(step)` pixels. An index past
/// the palette is transparent. `step` comes from [`sampling_step`], which
/// bounds the output.
#[must_use]
pub fn paletted_to_bgra(
    indices: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    palette: &[u32],
    step: usize,
) -> Vec<u8> {
    let step = step.max(1);
    let (out_w, out_h) = (width.div_ceil(step), height.div_ceil(step));
    let bytes = out_w.saturating_mul(out_h).saturating_mul(4);
    let mut out = Vec::with_capacity(bytes);
    for row in indices.chunks(stride.max(1)).step_by(step).take(out_h) {
        for column in (0..width).step_by(step) {
            let argb = row
                .get(column)
                .and_then(|&index| palette.get(usize::from(index)))
                .copied()
                .unwrap_or(0);
            let [b, g, r, a] = argb.to_le_bytes();
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
    out.resize(bytes, 0);
    out
}

/// Halves `rect` in both directions, averaging each 2×2 block weighted by
/// alpha so edges do not darken.
fn halve(rect: &BitmapRect) -> BitmapRect {
    let (w, h) = (rect.width as usize, rect.height as usize);
    let (out_w, out_h) = (w.div_ceil(2), h.div_ceil(2));
    let mut bgra = Vec::with_capacity(out_w * out_h * 4);
    for y in 0..out_h {
        for x in 0..out_w {
            let mut sum = [0_u32; 4];
            let mut count = 0;
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (sx, sy) = (2 * x + dx, 2 * y + dy);
                if sx < w && sy < h {
                    let at = (sy * w + sx) * 4;
                    let alpha = u32::from(rect.bgra[at + 3]);
                    for channel in 0..3 {
                        sum[channel] += u32::from(rect.bgra[at + channel]) * alpha;
                    }
                    sum[3] += alpha;
                    count += 1;
                }
            }
            let alpha = sum[3];
            let colour = |channel: usize| {
                sum[channel]
                    .checked_div(alpha)
                    .map_or(0, |value| u8::try_from(value).unwrap_or(u8::MAX))
            };
            bgra.extend_from_slice(&[
                colour(0),
                colour(1),
                colour(2),
                u8::try_from(alpha / count).unwrap_or(u8::MAX),
            ]);
        }
    }
    BitmapRect {
        x: rect.x / 2,
        y: rect.y / 2,
        width: u32::try_from(out_w).unwrap_or(u32::MAX),
        height: u32::try_from(out_h).unwrap_or(u32::MAX),
        bgra,
    }
}

/// Halves the cue and its canvas until its pixels fit
/// [`MAX_BITMAP_CUE_BYTES`]; the host stretches the canvas back over the
/// picture, so only detail is lost.
pub fn fit_to_wire(cue: &mut BitmapCue) {
    // A rectangle inside the canvas stays inside it: with x = 2a + p and
    // w = 2b + q, floor(x / 2) + ceil(w / 2) = a + b + q, which is at most
    // ceil((x + w) / 2) = a + b + ceil((p + q) / 2).
    while cue.bytes() > MAX_BITMAP_CUE_BYTES {
        cue.rects = cue.rects.iter().map(halve).collect();
        cue.canvas_width = cue.canvas_width.div_ceil(2).max(1);
        cue.canvas_height = cue.canvas_height.div_ceil(2).max(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_rectangles_are_sampled_down_before_they_expand() {
        assert_eq!(sampling_step(&[]), 1);
        assert_eq!(sampling_step(&[(720, 576)]), 1);
        assert_eq!(sampling_step(&[(1920, 1080)]), 1);
        // A 2160p PGS picture expands to 33 MB: every other pixel fits.
        assert_eq!(sampling_step(&[(3840, 2160)]), 2);
        let hostile = [(2_000_000_000, 2_000_000_000), (usize::MAX, usize::MAX)];
        for sizes in [&hostile[..1], &hostile[1..], &hostile[..]] {
            let step = sampling_step(sizes);
            let bytes: u64 = sizes
                .iter()
                .map(|&(w, h)| {
                    (w.div_ceil(step) as u64 * h.div_ceil(step) as u64).saturating_mul(4)
                })
                .fold(0, u64::saturating_add);
            assert!(bytes <= MAX_EXPANDED_BYTES, "{sizes:?} at {step}");
        }
        // Every other pixel of every other row, from a 3x3 plane.
        let palette = [0x0000_0000, 0xFF00_0001, 0xFF00_0002];
        let indices = [1, 0, 2, 0, 0, 0, 2, 0, 1];
        let out = paletted_to_bgra(&indices, 3, 3, 3, &palette, 2);
        assert_eq!(
            out,
            [
                [1, 0, 0, 255],
                [2, 0, 0, 255],
                [2, 0, 0, 255],
                [1, 0, 0, 255]
            ]
            .concat()
        );
        assert_eq!(index_bytes(4, 3, 2), Some(7));
        assert_eq!(index_bytes(usize::MAX, 2, 3), None);
        assert_eq!(index_bytes(2, usize::MAX, 2), None);
        assert_eq!(index_bytes(2, 2, 0), None);
    }

    #[test]
    fn palette_entries_become_straight_alpha_bgra() {
        let palette = [0x0000_0000, 0xFF10_2030, 0x8040_5060];
        // Two rows of three, with a padded stride and an index past the
        // palette.
        let indices = [1, 2, 9, 0xAA, 0, 1, 2, 0xAA];
        let out = paletted_to_bgra(&indices, 4, 3, 2, &palette, 1);
        assert_eq!(
            out,
            [
                0x30, 0x20, 0x10, 0xFF, 0x60, 0x50, 0x40, 0x80, 0, 0, 0, 0, //
                0, 0, 0, 0, 0x30, 0x20, 0x10, 0xFF, 0x60, 0x50, 0x40, 0x80,
            ]
        );
        // Fewer rows than promised are padded transparent.
        assert_eq!(paletted_to_bgra(&[1], 1, 1, 2, &palette, 1).len(), 8);
    }

    fn cue(width: u32, height: u32, pixel: [u8; 4]) -> BitmapCue {
        BitmapCue {
            generation: 0,
            start_us: 0,
            end_us: 1,
            canvas_width: width + 3,
            canvas_height: height + 1,
            rects: vec![BitmapRect {
                x: 3,
                y: 1,
                width,
                height,
                bgra: pixel.repeat((width * height) as usize),
            }],
        }
    }

    #[test]
    fn an_oversized_cue_is_halved_until_it_fits_and_stays_valid() {
        let mut big = cue(1920, 1080, [10, 20, 30, 255]);
        assert!(big.bytes() > MAX_BITMAP_CUE_BYTES);
        fit_to_wire(&mut big);
        assert!(big.bytes() <= MAX_BITMAP_CUE_BYTES);
        assert_eq!(big.check(), Ok(()));
        assert_eq!(big.rects[0].width, 960);
        assert_eq!(&big.rects[0].bgra[..4], &[10, 20, 30, 255]);
        let mut small = cue(4, 4, [1, 2, 3, 4]);
        let before = small.clone();
        fit_to_wire(&mut small);
        assert_eq!(small, before);
    }

    #[test]
    fn halving_weights_colour_by_alpha() {
        let rect = BitmapRect {
            x: 5,
            y: 3,
            width: 3,
            height: 1,
            bgra: vec![200, 200, 200, 255, 0, 0, 0, 0, 0, 0, 255, 255],
        };
        let half = halve(&rect);
        assert_eq!((half.x, half.y, half.width, half.height), (2, 1, 2, 1));
        // A white pixel next to a transparent one stays white, half as opaque.
        assert_eq!(&half.bgra[..4], &[200, 200, 200, 127]);
        assert_eq!(&half.bgra[4..], &[0, 0, 255, 255]);
        let clear = halve(&BitmapRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            bgra: vec![9, 9, 9, 0],
        });
        assert_eq!(clear.bgra, [0, 0, 0, 0]);
    }
}
