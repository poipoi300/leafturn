//! Colour conversion a chunk at a time (#381).
//!
//! Converting a whole frame through linear light holds a 16-byte-a-pixel
//! plane beside the transform's own copies, about 48 bytes a pixel. These
//! converters take the frame [`CHUNK_PIXELS`] at a time instead: they encode
//! each chunk straight to its 8-bit output, over the frame's own bytes where
//! a pixel takes at least 4, and stream rows of linear light through the
//! pyramid's 2×2 box filter. Beside the frame and its outputs they hold one
//! chunk's transform and a few rows of linear light, which
//! [`ColorPipeline::level_sprites_workspace`] and its siblings count.
//!
//! Orientation only moves pixels, so a frame is turned in whichever form is
//! smaller: its 8-bit output, or its source when that takes under 4 bytes a
//! pixel. A pyramid is the exception. Its box filter clamps at the far edge,
//! so the frame is turned upright in its own format before it is filtered.
//!
//! The results are those of [`ColorPipeline::to_linear`],
//! [`LinearRgbaImage::orient`], [`LinearRgbaImage::downsample_2x`] and
//! [`LinearRgbaImage::encode_to_presentation`] applied to the whole frame,
//! bit for bit: the transform treats each pixel alone, and the filter sums
//! each 2×2 block in the same order.

use lt_core::pyramid::{Pyramid, TileGrid};
use lt_format_api::PixelFormat;

use super::{ColorPipeline, LinearRgbaImage, checked_count, encode_pixel};
use crate::image::{Bgra8Image, byte_len};
use crate::source::LevelSprites;

/// Pixels taken through linear light at once.
const CHUNK_PIXELS: usize = 16 * 1024;

/// Bytes one chunk's conversion holds: at most 48 a pixel (its linear
/// light, its alpha, the transform's packed input and its RGB output), with
/// room for the converter's own bookkeeping.
pub const CONVERSION_CHUNK_BYTES: u64 = 1 << 20;

const _: () = assert!(CHUNK_PIXELS as u64 * 48 <= CONVERSION_CHUNK_BYTES);

/// Bytes a pixel of linear light takes.
const LINEAR_PIXEL: u64 = 16;

/// An EXIF orientation as mirrors of the image, then a transpose for 5 to 8.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Turn {
    /// Reverse each row.
    mirror: bool,
    /// Reverse the order of the rows.
    flip: bool,
    /// Swap the axes after mirroring.
    transpose: bool,
}

impl Turn {
    /// The turn `orientation` names; 0, 1 and unknown values leave the image
    /// as it is, as [`LinearRgbaImage::orient`] does.
    pub(crate) const fn of(orientation: u8) -> Self {
        let (mirror, flip, transpose) = match orientation {
            2 => (true, false, false),
            3 => (true, true, false),
            4 => (false, true, false),
            5 => (false, false, true),
            6 => (false, true, true),
            7 => (true, true, true),
            8 => (true, false, true),
            _ => (false, false, false),
        };
        Self {
            mirror,
            flip,
            transpose,
        }
    }

    /// The size of a `width × height` image once turned.
    pub(crate) const fn oriented(self, width: u32, height: u32) -> (u32, u32) {
        if self.transpose {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Turns a `width`-pixel-wide image of `bpp`-byte pixels: mirrors and
    /// flips where it lies, and copies it to swap the axes.
    pub(crate) fn apply(self, mut pixels: Vec<u8>, width: usize, bpp: usize) -> Vec<u8> {
        if pixels.is_empty() {
            return pixels;
        }
        let row = width * bpp;
        if self.mirror {
            for line in pixels.chunks_exact_mut(row) {
                for x in 0..width / 2 {
                    let (left, right) = line.split_at_mut((width - 1 - x) * bpp);
                    left[x * bpp..(x + 1) * bpp].swap_with_slice(&mut right[..bpp]);
                }
            }
        }
        let height = pixels.len() / row;
        if self.flip {
            for y in 0..height / 2 {
                let (top, bottom) = pixels.split_at_mut((height - 1 - y) * row);
                top[y * row..(y + 1) * row].swap_with_slice(&mut bottom[..row]);
            }
        }
        if self.transpose {
            pixels = transposed(&pixels, width, height, bpp);
        }
        pixels
    }
}

/// `pixels` with its axes swapped, in blocks that stay in cache.
fn transposed(pixels: &[u8], width: usize, height: usize, bpp: usize) -> Vec<u8> {
    const BLOCK: usize = 64;
    let mut out = vec![0; pixels.len()];
    for top in (0..height).step_by(BLOCK) {
        for left in (0..width).step_by(BLOCK) {
            for y in top..(top + BLOCK).min(height) {
                for x in left..(left + BLOCK).min(width) {
                    let (from, to) = ((y * width + x) * bpp, (x * height + y) * bpp);
                    out[to..to + bpp].copy_from_slice(&pixels[from..from + bpp]);
                }
            }
        }
    }
    out
}

fn pixel_count(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height)
}

// The models below saturate, so a frame too large to hold asks for more
// than any limit rather than wrapping to a small figure.

fn frame_bytes(width: u32, height: u32, format: PixelFormat) -> u64 {
    pixel_count(width, height).saturating_mul(u64::from(format.bytes_per_pixel()))
}

fn plane_bytes(width: u32, height: u32) -> u64 {
    pixel_count(width, height).saturating_mul(4)
}

fn doubled_if(turned: bool, bytes: u64) -> u64 {
    if turned { bytes.saturating_mul(2) } else { 0 }
}

fn bytes_per_pixel(format: PixelFormat) -> usize {
    usize::try_from(format.bytes_per_pixel()).expect("bytes per pixel fit usize")
}

/// Whether the 8-bit output can be written over the frame as it is read.
const fn in_place(format: PixelFormat) -> bool {
    format.bytes_per_pixel() >= 4
}

/// Bytes the upper levels of a `width × height` pyramid take as BGRA8.
fn upper_levels(width: u32, height: u32) -> u64 {
    let pyramid = Pyramid::new(width, height, TileGrid::DEFAULT);
    (1..=pyramid.top_level())
        .map(|level| {
            let size = pyramid.level(level);
            plane_bytes(size.width, size.height)
        })
        .fold(0, u64::saturating_add)
}

/// Bytes a conversion holds beyond its `input` at its peak: it holds the
/// input and `beside` bytes at once, and `alone` bytes in all at another
/// moment, such as while it turns its result.
fn beyond(input: u64, beside: u64, alone: u64) -> u64 {
    input.saturating_add(beside).max(alone) - input
}

/// Bytes the pass-through path holds beyond its input at its peak. It
/// narrows the frame to RGBA8 where it lies, mirrors and flips in place,
/// makes a turned copy for an orientation that swaps the axes, then adds the
/// `upper` levels when it builds a pyramid.
fn passthrough_workspace(
    width: u32,
    height: u32,
    format: PixelFormat,
    turn: Turn,
    upper: u64,
) -> u64 {
    let plane = plane_bytes(width, height);
    let turned = doubled_if(turn.transpose, plane);
    beyond(
        frame_bytes(width, height, format),
        0,
        turned.max(plane.saturating_add(upper)),
    )
}

impl ColorPipeline {
    /// Bytes [`Self::build_level_sprites`] holds beyond its input frame at
    /// its peak, the finished pyramid included.
    ///
    /// A colour-managed conversion holds no linear-light plane: beside the
    /// frame and the pyramid, it takes [`CONVERSION_CHUNK_BYTES`] and two
    /// rows of linear light a level. Level 0 is written over the frame
    /// unless its format has fewer than 4 bytes a pixel. An orientation that
    /// swaps the axes first copies the frame in its own format.
    #[must_use]
    pub fn level_sprites_workspace(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        orientation: u8,
    ) -> u64 {
        if width == 0 || height == 0 {
            return 0;
        }
        let turn = Turn::of(orientation);
        let (out_width, out_height) = turn.oriented(width, height);
        let upper = upper_levels(out_width, out_height);
        if self.is_srgb_passthrough(format) {
            return passthrough_workspace(width, height, format, turn, upper);
        }
        // Each level keeps a row awaiting its pair and pairs it with the
        // next, so at most two rows a level are live.
        let mut rows = 0;
        let mut length = u64::from(out_width);
        for _ in 0..=Pyramid::new(out_width, out_height, TileGrid::DEFAULT).top_level() {
            rows += 2 * length;
            length = length.div_ceil(2);
        }
        let level0 = if in_place(format) {
            0
        } else {
            plane_bytes(width, height)
        };
        let input = frame_bytes(width, height, format);
        let beside = [upper, rows * LINEAR_PIXEL, CONVERSION_CHUNK_BYTES]
            .into_iter()
            .fold(level0, u64::saturating_add);
        beyond(input, beside, doubled_if(turn.transpose, input))
    }

    /// Bytes [`Self::convert_to_oriented_bgra`] holds beyond its input frame
    /// at its peak, the output included.
    #[must_use]
    pub fn oriented_bgra_workspace(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        orientation: u8,
    ) -> u64 {
        if width == 0 || height == 0 {
            return 0;
        }
        let turn = Turn::of(orientation);
        if self.is_srgb_passthrough(format) {
            return passthrough_workspace(width, height, format, turn, 0);
        }
        let input = frame_bytes(width, height, format);
        let plane = plane_bytes(width, height);
        if in_place(format) {
            // Encoded over the frame, which shrinks to the output before
            // the output is turned.
            beyond(
                input,
                CONVERSION_CHUNK_BYTES,
                doubled_if(turn.transpose, plane),
            )
        } else {
            // Turned as the smaller source, then encoded beside it.
            beyond(
                input,
                plane.saturating_add(CONVERSION_CHUNK_BYTES),
                doubled_if(turn.transpose, input),
            )
        }
    }

    /// Bytes [`Self::convert_to_rgba8`] holds beyond its input frame at its
    /// peak, the output included.
    #[must_use]
    pub fn rgba8_workspace(&self, width: u32, height: u32, format: PixelFormat) -> u64 {
        self.oriented_bgra_workspace(width, height, format, 1)
    }

    /// Takes the frame through linear light a chunk at a time. Each chunk's
    /// pixels go to `each`, with the index of its first pixel.
    ///
    /// # Errors
    ///
    /// The frame's length does not match its size, or the transform fails.
    pub(crate) fn linear_chunks(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: &[u8],
        mut each: impl FnMut(usize, &[[f32; 4]]),
    ) -> Result<(), String> {
        let count = checked_count(width, height, format, pixels)?;
        let bpp = bytes_per_pixel(format);
        let mut start = 0;
        while start < count {
            let end = (start + CHUNK_PIXELS).min(count);
            let linear = self.chunk(format, &pixels[start * bpp..end * bpp], end - start)?;
            each(start, &linear.pixels);
            start = end;
        }
        Ok(())
    }

    fn chunk(
        &self,
        format: PixelFormat,
        pixels: &[u8],
        count: usize,
    ) -> Result<LinearRgbaImage, String> {
        let count = u32::try_from(count).expect("a chunk's pixel count fits u32");
        self.to_linear(count, 1, format, pixels)
    }

    /// Encodes a checked frame `width` pixels wide through linear light to
    /// BGRA8, over its own bytes where a pixel takes at least 4. Each
    /// complete row of linear light goes to `rows`.
    fn encode_chunks(
        &self,
        width: u32,
        format: PixelFormat,
        mut pixels: Vec<u8>,
        mut rows: Option<&mut dyn FnMut(Vec<[f32; 4]>)>,
    ) -> Result<Vec<u8>, String> {
        let bpp = bytes_per_pixel(format);
        let count = pixels.len() / bpp;
        let row_len = usize::try_from(width).expect("width fits usize");
        let in_place = in_place(format);
        let mut plane = if in_place {
            Vec::new()
        } else {
            vec![0; count * 4]
        };
        let mut row = Vec::new();
        let mut start = 0;
        while start < count {
            let end = (start + CHUNK_PIXELS).min(count);
            let linear = self.chunk(format, &pixels[start * bpp..end * bpp], end - start)?;
            // In place, each pixel's 4 bytes land at or before its own, so
            // only pixels already converted are overwritten. Chunks must
            // therefore run in order, one at a time.
            let target = if in_place { &mut pixels } else { &mut plane };
            for (index, &value) in (start..end).zip(&linear.pixels) {
                target[index * 4..index * 4 + 4]
                    .copy_from_slice(&encode_pixel(value, self.surface));
                if let Some(rows) = rows.as_mut() {
                    if row.capacity() == 0 {
                        row.reserve_exact(row_len);
                    }
                    row.push(value);
                    if row.len() == row_len {
                        rows(std::mem::take(&mut row));
                    }
                }
            }
            start = end;
        }
        if in_place {
            // A deeper frame leaves its upper part unused. As with
            // `passthrough_rgba8`, the system allocators shrink a large
            // block where it lies.
            pixels.truncate(count * 4);
            pixels.shrink_to_fit();
            Ok(pixels)
        } else {
            drop(pixels);
            Ok(plane)
        }
    }

    pub(super) fn banded_oriented_bgra(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: Vec<u8>,
        orientation: u8,
    ) -> Result<Bgra8Image, String> {
        checked_count(width, height, format, &pixels)?;
        let turn = Turn::of(orientation);
        let row = usize::try_from(width).expect("width fits usize");
        let bytes = if in_place(format) {
            let bytes = self.encode_chunks(width, format, pixels, None)?;
            turn.apply(bytes, row, 4)
        } else {
            let pixels = turn.apply(pixels, row, bytes_per_pixel(format));
            self.encode_chunks(turn.oriented(width, height).0, format, pixels, None)?
        };
        let (width, height) = turn.oriented(width, height);
        Ok(Bgra8Image::from_raw(width, height, bytes))
    }

    pub(super) fn banded_rgba8(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        checked_count(width, height, format, &pixels)?;
        let mut rgba = self.encode_chunks(width, format, pixels, None)?;
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Ok(rgba)
    }

    pub(super) fn banded_level_sprites(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: Vec<u8>,
        orientation: u8,
    ) -> Result<LevelSprites, String> {
        checked_count(width, height, format, &pixels)?;
        if width == 0 || height == 0 {
            return Err("a frame without pixels has no pyramid".into());
        }
        // Turning copies the frame for an orientation that swaps the axes,
        // so nothing else is taken until it is upright.
        let turn = Turn::of(orientation);
        let pixels = turn.apply(
            pixels,
            usize::try_from(width).expect("width fits usize"),
            bytes_per_pixel(format),
        );
        let (width, height) = turn.oriented(width, height);
        let pyramid = Pyramid::new(width, height, TileGrid::DEFAULT);
        let mut filter = BoxFilter::new(&pyramid, self);
        let mut push = |row| filter.push(0, row);
        let rows: Option<&mut dyn FnMut(Vec<[f32; 4]>)> =
            (pyramid.top_level() > 0).then_some(&mut push);
        let level0 = self.encode_chunks(width, format, pixels, rows)?;
        let mut levels = vec![Bgra8Image::from_raw(width, height, level0)];
        levels.extend(filter.finish());
        Ok(LevelSprites::from_levels(pyramid, levels))
    }
}

/// One upper level being written, a row at a time.
struct LevelPlane {
    width: u32,
    height: u32,
    bytes: Vec<u8>,
    written: usize,
}

/// Builds the pyramid's upper levels from level 0's rows of linear light
/// with [`LinearRgbaImage::downsample_2x`]'s 2×2 box filter.
struct BoxFilter<'a> {
    pipeline: &'a ColorPipeline,
    /// Levels 1 and up.
    levels: Vec<LevelPlane>,
    /// For each level below the top, a row awaiting its pair.
    pending: Vec<Option<Vec<[f32; 4]>>>,
}

impl<'a> BoxFilter<'a> {
    fn new(pyramid: &Pyramid, pipeline: &'a ColorPipeline) -> Self {
        let levels: Vec<_> = (1..=pyramid.top_level())
            .map(|level| {
                let size = pyramid.level(level);
                LevelPlane {
                    width: size.width,
                    height: size.height,
                    bytes: vec![0; byte_len(size.width, size.height)],
                    written: 0,
                }
            })
            .collect();
        let pending = vec![None; levels.len()];
        Self {
            pipeline,
            levels,
            pending,
        }
    }

    /// Takes the next row of `level`.
    fn push(&mut self, level: usize, row: Vec<[f32; 4]>) {
        let Some(pending) = self.pending.get_mut(level) else {
            return;
        };
        match pending.take() {
            None => *pending = Some(row),
            Some(top) => {
                let half = halve(&top, &row);
                drop((top, row));
                self.emit(level + 1, half);
            }
        }
    }

    /// Writes the next row of `level` and passes it up.
    fn emit(&mut self, level: usize, row: Vec<[f32; 4]>) {
        let plane = &mut self.levels[level - 1];
        let start = plane.written * row.len() * 4;
        plane.written += 1;
        let bytes = &mut plane.bytes[start..start + row.len() * 4];
        for (pixel, &value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&row) {
            *pixel = encode_pixel(value, self.pipeline.surface);
        }
        self.push(level, row);
    }

    /// Pairs each level's odd last row with itself, as the filter clamps at
    /// the edge, and returns the levels.
    fn finish(mut self) -> Vec<Bgra8Image> {
        for level in 0..self.pending.len() {
            if let Some(last) = self.pending[level].take() {
                let half = halve(&last, &last);
                drop(last);
                self.emit(level + 1, half);
            }
        }
        self.levels
            .into_iter()
            .map(|plane| {
                debug_assert_eq!(
                    plane.written, plane.height as usize,
                    "every row of the level is written"
                );
                Bgra8Image::from_raw(plane.width, plane.height, plane.bytes)
            })
            .collect()
    }
}

/// Averages two adjacent rows into one of half the length, summing each
/// block as [`LinearRgbaImage::downsample_2x`] does: the top row's left and
/// right, then the bottom's.
fn halve(top: &[[f32; 4]], bottom: &[[f32; 4]]) -> Vec<[f32; 4]> {
    let last = top.len() - 1;
    (0..top.len().div_ceil(2))
        .map(|index| {
            let (left, right) = (2 * index, (2 * index + 1).min(last));
            let mut sum = [0.0f32; 4];
            for pixel in [top[left], top[right], bottom[left], bottom[right]] {
                for (total, value) in sum.iter_mut().zip(pixel) {
                    *total += value;
                }
            }
            sum.map(|value| value * 0.25)
        })
        .collect()
}

#[cfg(test)]
mod tests;
