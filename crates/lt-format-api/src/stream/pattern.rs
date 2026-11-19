//! The conformance picture every media fixture carries.
//!
//! A 24-bit frame counter is drawn as a row of blocks along the top-left of
//! the picture, and every `fps`-th frame is a white flash below that row.
//! Because the counter is in the pixels, a test or a measurement can tell
//! which frame reached the screen without trusting any timestamp, and can
//! see frames dropped, repeated or shown after a newer seek. Positions are
//! fractions of the picture, so a worker that scales the frame keeps it
//! readable: blocks are `width / 48` wide and `height / 27` tall.

/// Bits in the counter.
pub const COUNTER_BITS: u32 = 24;

/// Blocks across the full width: the counter occupies the left half.
pub const BLOCKS_ACROSS: u32 = 48;

/// Rows of blocks down the full height.
pub const BLOCK_ROWS: u32 = 27;

/// Luma threshold between a clear and a set block.
const THRESHOLD: u32 = 128;

/// Luma at or above which a sample counts as flash white.
const FLASH_LUMA: u32 = 235;

fn luma(bgra: &[u8], at: usize) -> Option<u32> {
    let pixel = bgra.get(at..at + 3)?;
    Some((u32::from(pixel[2]) * 299 + u32::from(pixel[1]) * 587 + u32::from(pixel[0]) * 114) / 1000)
}

fn sample(bgra: &[u8], stride: usize, x: usize, y: usize) -> Option<u32> {
    luma(bgra, y.checked_mul(stride)?.checked_add(x.checked_mul(4)?)?)
}

/// The pixel rectangle of counter bit `bit` in a `width` by `height`
/// picture, as `(x, y, w, h)`.
#[must_use]
pub fn bit_block(bit: u32, width: u32, height: u32) -> (u32, u32, u32, u32) {
    let w = width / BLOCKS_ACROSS;
    let h = height / BLOCK_ROWS;
    (bit * w, 0, w, h)
}

/// Reads the frame counter from a BGRA picture, or `None` when the picture
/// is too small to carry it or a block's centre is outside `bgra`.
#[must_use]
pub fn frame_index(bgra: &[u8], stride: usize, width: u32, height: u32) -> Option<u32> {
    let (_, _, block_w, block_h) = bit_block(0, width, height);
    if block_w == 0 || block_h == 0 {
        return None;
    }
    let mut index = 0_u32;
    for bit in 0..COUNTER_BITS {
        let (x, y, w, h) = bit_block(bit, width, height);
        let centre = sample(bgra, stride, (x + w / 2) as usize, (y + h / 2) as usize)?;
        if centre >= THRESHOLD {
            index |= 1 << bit;
        }
    }
    Some(index)
}

/// Whether the picture is a flash frame: the area below the counter row is
/// white at four probe points.
#[must_use]
pub fn is_flash(bgra: &[u8], stride: usize, width: u32, height: u32) -> bool {
    let (w, h) = (width as usize, height as usize);
    [
        (w / 4, h / 2),
        (3 * w / 4, h / 2),
        (w / 2, h / 4 + h / 8),
        (w / 2, 3 * h / 4),
    ]
    .iter()
    .all(|&(x, y)| sample(bgra, stride, x, y).is_some_and(|luma| luma >= FLASH_LUMA))
}

/// Draws frame `index` into a BGRA buffer: a diagonal gradient, the counter
/// blocks, and a white body when `flash`. Bytes past the picture are left.
///
/// # Panics
///
/// When `bgra` is shorter than `stride * height`.
pub fn draw(bgra: &mut [u8], stride: usize, width: u32, height: u32, index: u32, flash: bool) {
    let (w, h) = (width as usize, height as usize);
    let strip = height / BLOCK_ROWS;
    for y in 0..h {
        let row = &mut bgra[y * stride..y * stride + w * 4];
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let shade = if flash {
                255
            } else {
                // Mid-range greys stay clear of both thresholds.
                u8::try_from(40 + (x * 90 / w.max(1)) + (y * 60 / h.max(1)))
                    .expect("the gradient stays below 190")
            };
            *pixel = [shade, shade, shade, 255];
        }
    }
    for bit in 0..COUNTER_BITS {
        let (x, _, bw, _) = bit_block(bit, width, height);
        let value = if index >> bit & 1 == 1 { 255 } else { 0 };
        for y in 0..strip as usize {
            let row = &mut bgra[y * stride..];
            for px in x as usize..(x + bw) as usize {
                row[px * 4..px * 4 + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
    }
}

/// The lavfi filter chain that draws the same counter and flash onto a
/// `width` by `height` video of `fps` frames per second, for `ffmpeg -vf`.
#[must_use]
pub fn lavfi_filters(width: u32, height: u32, fps: u32) -> String {
    let strip = height / BLOCK_ROWS;
    let mut chain = vec![format!(
        "drawbox=x=0:y={strip}:w=iw:h=ih-{strip}:color=white:t=fill:enable='eq(mod(n,{fps}),0)'"
    )];
    chain.push(format!(
        "drawbox=x=0:y=0:w={}:h={strip}:color=black:t=fill",
        (width / BLOCKS_ACROSS) * COUNTER_BITS
    ));
    for bit in 0..COUNTER_BITS {
        let (x, y, w, h) = bit_block(bit, width, height);
        chain.push(format!(
            "drawbox=x={x}:y={y}:w={w}:h={h}:color=white:t=fill:enable='bitand(floor(n/{}),1)'",
            1_u64 << bit
        ));
    }
    chain.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, index: u32, flash: bool) -> (Vec<u8>, usize) {
        let stride = width as usize * 4 + 64;
        let mut bgra = vec![0; stride * height as usize];
        draw(&mut bgra, stride, width, height, index, flash);
        (bgra, stride)
    }

    #[test]
    fn counters_survive_a_round_trip_at_several_sizes() {
        for (w, h) in [(1920, 1080), (3840, 2160), (640, 360), (1280, 720)] {
            for index in [0, 1, 29, 30, 12_345, 0xff_ffff] {
                let (bgra, stride) = picture(w, h, index, false);
                assert_eq!(frame_index(&bgra, stride, w, h), Some(index), "{w}x{h}");
            }
        }
    }

    #[test]
    fn flash_frames_are_told_from_ordinary_ones() {
        let (flash, stride) = picture(1920, 1080, 30, true);
        assert!(is_flash(&flash, stride, 1920, 1080));
        assert_eq!(frame_index(&flash, stride, 1920, 1080), Some(30));
        let (plain, stride) = picture(1920, 1080, 31, false);
        assert!(!is_flash(&plain, stride, 1920, 1080));
    }

    #[test]
    fn pictures_too_small_or_truncated_have_no_counter() {
        let (bgra, stride) = picture(1920, 1080, 5, false);
        assert_eq!(frame_index(&bgra, stride, 40, 20), None);
        assert_eq!(frame_index(&bgra[..100], stride, 1920, 1080), None);
        assert!(!is_flash(&bgra[..100], stride, 1920, 1080));
    }

    #[test]
    fn the_lavfi_chain_draws_every_bit_and_the_flash() {
        let chain = lavfi_filters(1920, 1080, 30);
        assert_eq!(chain.matches("bitand").count(), COUNTER_BITS as usize);
        assert!(chain.contains("eq(mod(n,30),0)"));
        assert!(chain.contains("x=920:y=0:w=40:h=40"));
        assert!(chain.contains("floor(n/8388608)"));
    }
}
