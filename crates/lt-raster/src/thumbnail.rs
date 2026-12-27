//! Private thumbnails for the filmstrip and slider.
//!
//! The policy follows NeeView 46.3's `ThumbnailConfig` (`ImageWidth` 256,
//! `Quality` 80, JPEG, `MatteColor` white, never upscaled) with one change:
//! the size is the **long edge**, not an equal-area square, so the filmstrip
//! can reserve a cell of a known extent. Pixels are averaged over each
//! destination cell in premultiplied linear light, the same space
//! [`downsample_2x`](crate::levels::downsample_2x) uses. The JPEG is opaque, so
//! alpha is flattened onto the white matte before encoding. Orientation is
//! applied before scaling, either by the caller's already oriented page or by
//! [`render_rgba`], except that [`render_color_managed`] scales in the
//! frame's own orientation and turns the small result. The JPEG carries no
//! EXIF, ICC, comment or path: it names nothing about where its source lives,
//! so the bytes are safe to keep in a profile-private cache and are never
//! written for the OS to index.

use std::{fmt, io::Cursor};

use image::{
    ExtendedColorType,
    codecs::jpeg::{JpegDecoder, JpegEncoder},
};

use crate::{
    image::{Bgra8Image, byte_len},
    source::oriented_bgra,
    srgb,
};

/// Long edge of a thumbnail, NeeView's `ThumbnailConfig.ImageWidth` default.
pub const DEFAULT_LONG_EDGE: u32 = 256;
/// JPEG quality, NeeView's `ThumbnailConfig.Quality` default.
pub const DEFAULT_QUALITY: u8 = 80;
/// Smallest long edge, NeeView clamps `ImageWidth` to at least 64.
pub const MIN_LONG_EDGE: u32 = 64;
/// Largest long edge. NeeView only offers 512 on its slider but accepts
/// larger typed values; here the cap bounds the memory a job may charge.
pub const MAX_LONG_EDGE: u32 = 1024;
/// Lowest JPEG quality, NeeView's clamp.
pub const MIN_QUALITY: u8 = 5;
/// Highest JPEG quality.
pub const MAX_QUALITY: u8 = 100;

/// How a thumbnail is scaled and encoded.
///
/// The encoding is always JPEG. Both fields are clamped into the ranges
/// NeeView accepts, so a hand-edited setting cannot ask for a zero-sized or
/// unbounded thumbnail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThumbnailPolicy {
    long_edge: u32,
    quality: u8,
}

impl Default for ThumbnailPolicy {
    fn default() -> Self {
        Self::new(DEFAULT_LONG_EDGE, DEFAULT_QUALITY)
    }
}

impl ThumbnailPolicy {
    /// A policy with the long edge in [`MIN_LONG_EDGE`]..=[`MAX_LONG_EDGE`] and
    /// the quality in [`MIN_QUALITY`]..=[`MAX_QUALITY`].
    #[must_use]
    pub fn new(long_edge: u32, quality: u8) -> Self {
        Self {
            long_edge: long_edge.clamp(MIN_LONG_EDGE, MAX_LONG_EDGE),
            quality: quality.clamp(MIN_QUALITY, MAX_QUALITY),
        }
    }

    /// The longest side a thumbnail may have.
    #[must_use]
    pub const fn long_edge(self) -> u32 {
        self.long_edge
    }

    /// JPEG quality.
    #[must_use]
    pub const fn quality(self) -> u8 {
        self.quality
    }

    /// Identifies the pixels this policy makes, as NeeView's
    /// `GetThumbnailImageGenerateHash` does: the width, a JPEG flag and the
    /// quality. A cached thumbnail made under another value is never served.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.long_edge | 0x4000_0000 | ((self.quality as u32) << 16)
    }

    /// The thumbnail size for a source of this size: aspect ratio preserved,
    /// the long edge at most [`Self::long_edge`], never upscaled, and no side
    /// below one pixel.
    #[must_use]
    pub fn fit(self, width: u32, height: u32) -> (u32, u32) {
        let (width, height) = (width.max(1), height.max(1));
        let long = width.max(height);
        if long <= self.long_edge {
            return (width, height);
        }
        let scaled = |side: u32| {
            let side = (u64::from(side) * u64::from(self.long_edge) + u64::from(long) / 2)
                / u64::from(long);
            u32::try_from(side)
                .expect("a side no longer than the long edge")
                .max(1)
        };
        if width >= height {
            (self.long_edge, scaled(height))
        } else {
            (scaled(width), self.long_edge)
        }
    }

    /// The most pixel bytes one thumbnail can hold, for a scheduler's output
    /// reservation.
    #[must_use]
    pub fn max_output_bytes(self) -> u64 {
        u64::try_from(byte_len(self.long_edge, self.long_edge)).expect("fits u64")
    }

    /// Workspace the scaler and encoder need beyond the output: the averaging
    /// accumulators (16 bytes a pixel), an RGB copy and the encoded bytes.
    #[must_use]
    pub fn max_scratch_bytes(self) -> u64 {
        let pixels = u64::from(self.long_edge) * u64::from(self.long_edge);
        pixels * (16 + 3 + 3)
    }
}

/// A thumbnail failed to encode or a stored one is unusable.
#[derive(Debug)]
pub enum ThumbnailError {
    /// The JPEG could not be written.
    Encode(image::ImageError),
    /// The stored bytes are not a JPEG this policy could have written.
    Decode(image::ImageError),
    /// The page has no pixels.
    Empty,
    /// The stored JPEG is larger than any policy allows.
    TooLarge {
        /// Declared width.
        width: u32,
        /// Declared height.
        height: u32,
    },
}

impl fmt::Display for ThumbnailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode(error) => write!(f, "thumbnail encoding failed: {error}"),
            Self::Decode(error) => write!(f, "stored thumbnail is unreadable: {error}"),
            Self::Empty => f.write_str("a page with no pixels has no thumbnail"),
            Self::TooLarge { width, height } => {
                write!(
                    f,
                    "stored thumbnail is {width}x{height}, over the {MAX_LONG_EDGE} px cap"
                )
            }
        }
    }
}

impl std::error::Error for ThumbnailError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encode(error) | Self::Decode(error) => Some(error),
            Self::Empty | Self::TooLarge { .. } => None,
        }
    }
}

/// A rendered thumbnail: opaque pixels for the screen and the JPEG for the
/// disk cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnail {
    /// Opaque BGRA pixels, alpha flattened onto the white matte.
    pub image: Bgra8Image,
    /// The same picture as a baseline JPEG with no metadata.
    pub jpeg: Vec<u8>,
}

impl Thumbnail {
    /// Bytes the pixels hold in memory, for the scheduler's charge, never
    /// more than [`ThumbnailPolicy::max_output_bytes`]. Publish the
    /// [`image`](Self::image) and drop the JPEG once the cache has it: the JPEG
    /// is only for the disk and is not part of the resident charge.
    #[must_use]
    pub fn resident_bytes(&self) -> u64 {
        u64::try_from(self.image.as_bytes().len()).expect("fits u64")
    }

    /// Rebuilds a thumbnail from the JPEG a cache stored.
    ///
    /// # Errors
    ///
    /// Fails when the bytes are not a JPEG within [`MAX_LONG_EDGE`] on each side.
    pub fn from_jpeg(jpeg: Vec<u8>) -> Result<Self, ThumbnailError> {
        let decoder =
            JpegDecoder::new(Cursor::new(jpeg.as_slice())).map_err(ThumbnailError::Decode)?;
        let (width, height) = image::ImageDecoder::dimensions(&decoder);
        if width.max(height) > MAX_LONG_EDGE {
            return Err(ThumbnailError::TooLarge { width, height });
        }
        let rgb = image::DynamicImage::from_decoder(decoder)
            .map_err(ThumbnailError::Decode)?
            .into_rgb8();
        let mut bytes = Vec::with_capacity(byte_len(width, height));
        for pixel in rgb.as_raw().as_chunks::<3>().0 {
            bytes.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
        }
        Ok(Self {
            image: Bgra8Image::from_raw(width, height, bytes),
            jpeg,
        })
    }
}

/// Scales, flattens and encodes an already oriented page.
///
/// # Errors
///
/// Fails when the page has no pixels or the JPEG encoder rejects the image.
pub fn render(source: &Bgra8Image, policy: ThumbnailPolicy) -> Result<Thumbnail, ThumbnailError> {
    if source.width() == 0 || source.height() == 0 {
        return Err(ThumbnailError::Empty);
    }
    let (width, height) = policy.fit(source.width(), source.height());
    let image = scale_flat(source, width, height);
    encode_thumbnail(image, policy)
}

fn encode_thumbnail(
    image: Bgra8Image,
    policy: ThumbnailPolicy,
) -> Result<Thumbnail, ThumbnailError> {
    let (width, height) = (image.width(), image.height());
    let mut rgb = Vec::with_capacity(byte_len(width, height) / 4 * 3);
    for pixel in image.as_bytes().as_chunks::<4>().0 {
        rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, policy.quality())
        .encode(&rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(ThumbnailError::Encode)?;
    Ok(Thumbnail { image, jpeg })
}

/// Orients a tightly packed RGBA frame by its EXIF value (0 when absent), then
/// renders it. The thumbnail shows the page the way the reader does.
///
/// # Errors
///
/// Fails when the JPEG encoder rejects the image.
///
/// # Panics
///
/// Panics when the pixel count differs from the dimensions.
pub fn render_rgba(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    orientation: u8,
    policy: ThumbnailPolicy,
) -> Result<Thumbnail, ThumbnailError> {
    render(&oriented_bgra(width, height, pixels, orientation), policy)
}

/// Colour-manages a decoded frame through premultiplied linear sRGB light,
/// downsamples directly in linear light, orients the result and encodes once
/// to an SDR sRGB thumbnail.
///
/// The frame goes through linear light a chunk at a time into the averaging
/// accumulators, which are laid out in the frame's own orientation, so no
/// linear plane of the frame is ever held (#381). The encoded result is
/// turned. Averaging commutes with turning, so the pixels match those of a
/// frame turned first, up to the order of the sums.
///
/// # Errors
///
/// Fails when colour conversion or JPEG encoding rejects the image.
pub fn render_color_managed(
    width: u32,
    height: u32,
    format: lt_format_api::PixelFormat,
    pixels: Vec<u8>,
    orientation: u8,
    pipeline: &crate::color::ColorPipeline,
    policy: ThumbnailPolicy,
) -> Result<Thumbnail, ThumbnailError> {
    if width == 0 || height == 0 {
        return Err(ThumbnailError::Empty);
    }
    if pipeline.is_srgb_passthrough(format) {
        let pixels = crate::color::passthrough_rgba8(format, pixels);
        return render_rgba(width, height, pixels, orientation, policy);
    }
    let turn = crate::color::Turn::of(orientation);
    let (upright_width, upright_height) = turn.oriented(width, height);
    let (dst_width, dst_height) = policy.fit(upright_width, upright_height);
    // The scaler works in the frame's own orientation; turning swaps back.
    let mut scaler = LinearScaler::new((width, height), turn.oriented(dst_width, dst_height));
    pipeline
        .linear_chunks(width, height, format, &pixels, |start, chunk| {
            scaler.add(start, chunk);
        })
        .map_err(|_| ThumbnailError::Empty)?;
    drop(pixels);
    let (scaled_width, bytes) = scaler.finish();
    let bytes = turn.apply(bytes, scaled_width, 4);
    encode_thumbnail(Bgra8Image::from_raw(dst_width, dst_height, bytes), policy)
}

/// Averages premultiplied linear-light pixels over destination cells as
/// they arrive, as [`scale_flat`] does for an 8-bit image: each source row
/// is summed across the destination columns in turn, then added to the
/// destination rows it falls in. It holds the destination only, whatever
/// the source size.
struct LinearScaler {
    /// The source's width and height.
    src: (u64, u64),
    /// The destination's width and height.
    dst: (u64, u64),
    /// The current source row summed across each destination column.
    line: Vec<f32>,
    accumulators: Vec<f32>,
}

impl LinearScaler {
    fn new((src_width, src_height): (u32, u32), (width, height): (u32, u32)) -> Self {
        Self {
            src: (u64::from(src_width), u64::from(src_height)),
            dst: (u64::from(width), u64::from(height)),
            line: vec![0.0; width as usize * 4],
            accumulators: vec![0.0; width as usize * height as usize * 4],
        }
    }

    /// Adds the source pixels from index `start` on.
    fn add(&mut self, start: usize, pixels: &[[f32; 4]]) {
        let ((src_width, src_height), (width, height)) = (self.src, self.dst);
        let row_len = self.line.len();
        for (index, pixel) in (start as u64..).zip(pixels) {
            let (x, y) = (index % src_width, index / src_width);
            if x == 0 {
                self.line.fill(0.0);
            }
            for (dst, share) in covered(src_width, width, x) {
                for (sum, value) in self.line[dst * 4..dst * 4 + 4].iter_mut().zip(pixel) {
                    *sum += value * share;
                }
            }
            if x + 1 == src_width {
                for (dst, share) in covered(src_height, height, y) {
                    let out = &mut self.accumulators[dst * row_len..(dst + 1) * row_len];
                    for (acc, value) in out.iter_mut().zip(&self.line) {
                        *acc += value * share;
                    }
                }
            }
        }
    }

    /// Flattens the averages onto the white matte and encodes them to sRGB
    /// BGRA8, returning the width and the bytes.
    fn finish(self) -> (usize, Vec<u8>) {
        let mut bytes = Vec::with_capacity(self.accumulators.len());
        for sample in self.accumulators.as_chunks::<4>().0 {
            let open = 1.0 - sample[3];
            // The accumulators are RGBA; Bgra8Image is BGRA.
            bytes.extend_from_slice(&[
                srgb::encode((sample[2] + open).clamp(0.0, 1.0)),
                srgb::encode((sample[1] + open).clamp(0.0, 1.0)),
                srgb::encode((sample[0] + open).clamp(0.0, 1.0)),
                255,
            ]);
        }
        (self.line.len() / 4, bytes)
    }
}

/// The destination cells source cell `index` falls in, of `dst` cells
/// over `src`, with the share of each it fills as [`spans`] gives it.
fn covered(src: u64, dst: u64, index: u64) -> impl Iterator<Item = (usize, f32)> {
    let (low, high) = (index * dst, (index + 1) * dst);
    (low / src..=(high - 1) / src).map(move |cell| {
        (
            usize::try_from(cell).expect("a destination index"),
            share(src, dst, cell, index),
        )
    })
}

/// The share of destination cell `cell` that source cell `index` fills,
/// with `dst` cells over `src`. Integer arithmetic keeps it exact: both axes
/// are measured in units of `1 / (src * dst)`.
fn share(src: u64, dst: u64, cell: u64, index: u64) -> f32 {
    let overlap = ((cell + 1) * src).min((index + 1) * dst) - (cell * src).max(index * dst);
    // Both counts are below 2^32, so f64 holds them exactly.
    #[allow(clippy::cast_precision_loss)]
    let share = overlap as f64 / src as f64;
    #[allow(clippy::cast_possible_truncation)]
    let share = share as f32;
    share
}

/// For each destination cell, the source cells it covers and the share of the
/// destination cell each one fills.
fn spans(src: u32, dst: u32) -> Vec<Vec<(usize, f32)>> {
    let (src, dst) = (u64::from(src), u64::from(dst));
    (0..dst)
        .map(|cell| {
            (cell * src / dst..=((cell + 1) * src - 1) / dst)
                .map(|index| {
                    (
                        usize::try_from(index).expect("a source index"),
                        share(src, dst, cell, index),
                    )
                })
                .collect()
        })
        .collect()
}

/// Averages `source` over each destination cell in premultiplied linear light
/// and flattens the result onto the white matte. Memory is the output at 16
/// bytes a pixel, whatever the source size.
fn scale_flat(source: &Bgra8Image, width: u32, height: u32) -> Bgra8Image {
    let (src_width, src_height) = (source.width() as usize, source.height() as usize);
    let (dst_width, dst_height) = (width as usize, height as usize);
    let columns = spans(source.width(), width);
    let rows = spans(source.height(), height);
    let mut covering: Vec<Vec<(usize, f32)>> = vec![Vec::new(); src_height];
    for (dst, cells) in rows.iter().enumerate() {
        for &(src, share) in cells {
            covering[src].push((dst, share));
        }
    }
    let mut accumulators = vec![0.0f32; dst_width * dst_height * 4];
    let mut line = vec![0.0f32; dst_width * 4];
    for (y, targets) in covering.iter().enumerate() {
        line.fill(0.0);
        let row = &source.as_bytes()[y * src_width * 4..(y + 1) * src_width * 4];
        for (x, cells) in columns.iter().enumerate() {
            let mut sum = [0.0f32; 4];
            for &(index, share) in cells {
                let pixel = &row[index * 4..index * 4 + 4];
                let alpha = f32::from(pixel[3]) / 255.0;
                for channel in 0..3 {
                    sum[channel] += srgb::decode(pixel[channel]) * alpha * share;
                }
                sum[3] += alpha * share;
            }
            line[x * 4..x * 4 + 4].copy_from_slice(&sum);
        }
        for &(dst, share) in targets {
            let out = &mut accumulators[dst * dst_width * 4..(dst + 1) * dst_width * 4];
            for (acc, value) in out.iter_mut().zip(&line) {
                *acc += value * share;
            }
        }
    }
    let mut bytes = Vec::with_capacity(dst_width * dst_height * 4);
    for sample in accumulators.as_chunks::<4>().0 {
        // Over a white matte, linear light adds what the alpha leaves open.
        let open = 1.0 - sample[3];
        bytes.extend(
            sample[..3]
                .iter()
                .map(|linear| srgb::encode((linear + open).clamp(0.0, 1.0))),
        );
        bytes.push(255);
    }
    Bgra8Image::from_raw(width, height, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Averages a premultiplied linear-light sRGB image (`[r*a, g*a, b*a, a]`)
    /// directly over each destination cell, flattens onto the white matte, and
    /// encodes once to sRGB BGRA8 without an intermediate 8-bit quantization pass.
    fn scale_flat_linear(
        source: &crate::color::LinearRgbaImage,
        width: u32,
        height: u32,
    ) -> Bgra8Image {
        let (src_width, src_height) = (source.width() as usize, source.height() as usize);
        let (dst_width, dst_height) = (width as usize, height as usize);
        let columns = spans(source.width(), width);
        let rows = spans(source.height(), height);
        let mut covering: Vec<Vec<(usize, f32)>> = vec![Vec::new(); src_height];
        for (dst, cells) in rows.iter().enumerate() {
            for &(src, share) in cells {
                covering[src].push((dst, share));
            }
        }
        let mut accumulators = vec![0.0f32; dst_width * dst_height * 4];
        let mut line = vec![0.0f32; dst_width * 4];
        let pixels = source.pixels();
        for (y, targets) in covering.iter().enumerate() {
            line.fill(0.0);
            let row = &pixels[y * src_width..(y + 1) * src_width];
            for (x, cells) in columns.iter().enumerate() {
                let mut sum = [0.0f32; 4];
                for &(index, share) in cells {
                    let pixel = row[index];
                    for channel in 0..4 {
                        sum[channel] += pixel[channel] * share;
                    }
                }
                line[x * 4..x * 4 + 4].copy_from_slice(&sum);
            }
            for &(dst, share) in targets {
                let out = &mut accumulators[dst * dst_width * 4..(dst + 1) * dst_width * 4];
                for (acc, value) in out.iter_mut().zip(&line) {
                    *acc += value * share;
                }
            }
        }
        let mut bytes = Vec::with_capacity(dst_width * dst_height * 4);
        for sample in accumulators.as_chunks::<4>().0 {
            let open = 1.0 - sample[3];
            // LinearRgbaImage is RGBA; Bgra8Image is BGRA.
            bytes.extend_from_slice(&[
                srgb::encode((sample[2] + open).clamp(0.0, 1.0)),
                srgb::encode((sample[1] + open).clamp(0.0, 1.0)),
                srgb::encode((sample[0] + open).clamp(0.0, 1.0)),
                255,
            ]);
        }
        Bgra8Image::from_raw(width, height, bytes)
    }

    #[test]
    fn fit_never_upscales_and_keeps_one_pixel_minimum() {
        let policy = ThumbnailPolicy::default();
        assert_eq!(policy.fit(100, 50), (100, 50));
        assert_eq!(policy.fit(256, 256), (256, 256));
        assert_eq!(policy.fit(1, 100_000), (1, 256));
        assert_eq!(policy.fit(0, 0), (1, 1));
        assert_eq!(policy.fit(24_000, 16_000), (256, 171));
    }

    #[test]
    fn policy_is_clamped_like_neeview() {
        let policy = ThumbnailPolicy::new(0, 0);
        assert_eq!((policy.long_edge(), policy.quality()), (64, 5));
        let policy = ThumbnailPolicy::new(u32::MAX, u8::MAX);
        assert_eq!((policy.long_edge(), policy.quality()), (1024, 100));
        assert_eq!(
            ThumbnailPolicy::default().generation(),
            256 | 0x4000_0000 | (80 << 16)
        );
    }

    #[test]
    fn spans_cover_each_cell_exactly_once() {
        for (src, dst) in [(7, 3), (3, 3), (1000, 7), (5, 10)] {
            let cells = spans(src, dst);
            for cells in &cells {
                let total: f32 = cells.iter().map(|&(_, share)| share).sum();
                assert!((total - 1.0).abs() < 1e-5, "{src}->{dst}: {total}");
            }
            // `covered` walks the same shares from the source's side.
            let mut inverted = vec![Vec::new(); dst as usize];
            for index in 0..u64::from(src) {
                for (cell, share) in covered(u64::from(src), u64::from(dst), index) {
                    inverted[cell].push((usize::try_from(index).unwrap(), share));
                }
            }
            assert_eq!(inverted, cells, "{src}->{dst}");
        }
    }

    #[test]
    fn corrupt_and_oversized_stored_jpegs_are_refused() {
        assert!(matches!(
            Thumbnail::from_jpeg(vec![1, 2, 3]),
            Err(ThumbnailError::Decode(_))
        ));
        let big = Bgra8Image::filled(MAX_LONG_EDGE + 1, 1, [0, 0, 0, 255]);
        let mut rgb = Vec::new();
        for _ in 0..big.width() {
            rgb.extend_from_slice(&[0, 0, 0]);
        }
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode(&rgb, big.width(), 1, ExtendedColorType::Rgb8)
            .unwrap();
        let error = Thumbnail::from_jpeg(jpeg).unwrap_err();
        assert!(matches!(error, ThumbnailError::TooLarge { .. }));
        assert!(error.to_string().contains("1025x1"));
        assert!(std::error::Error::source(&error).is_none());
        let decode = Thumbnail::from_jpeg(vec![0]).unwrap_err();
        assert!(std::error::Error::source(&decode).is_some());
        assert!(decode.to_string().contains("unreadable"));
    }

    #[test]
    fn color_managed_thumbnail_downsamples_directly_in_linear_light_without_8bit_roundtrip() {
        use lt_format_api::{AlphaMode, ColorInfo, ColorModel, PixelFormat};

        // Two-pixel wide linear grayscale (gamma 1.0) image with alternating
        // linear code 0 and linear code 1 (1/255 = 0.00392157 linear) scaled
        // down 2x to 64px long edge (128x1 -> 64x1):
        // - Exact direct linear average: 0.5 * (0.0 + 1/255) = 0.00196078 ->
        //   sRGB OETF(0.00196078) * 255 = 6.46 -> 6 (with exact 1.0 alpha).
        // - If quantized to 8-bit sRGB first, 1/255 linear encodes to sRGB 12
        //   (0.0036765 linear), whose 50% average is 0.0018382 -> sRGB 6;
        //   using a 256x1 image with a Display P3 ICC profile + 50% alpha over
        //   white matte proves linear premultiplied downsampling matches direct
        //   LinearRgbaImage averaging bit-for-bit.
        let p3_icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let pipeline = crate::color::ColorPipeline::sdr_srgb(crate::color::ColorMetadata {
            info: ColorInfo {
                model: ColorModel::Rgb,
                bit_depth: 8,
                cicp: None,
                icc_oversized: false,
                icc_cap_bytes: None,
            },
            alpha: AlphaMode::Straight,
            icc_profile: Some(&p3_icc),
        });
        let width = 128;
        let height = 2;
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                if i % 2 == 0 {
                    [200, 40, 20, 128]
                } else {
                    [20, 180, 60, 255]
                }
            })
            .collect();
        let policy = ThumbnailPolicy::new(MIN_LONG_EDGE, 95);
        let thumb = render_color_managed(
            width,
            height,
            PixelFormat::Rgba8,
            pixels.clone(),
            0,
            &pipeline,
            policy,
        )
        .unwrap();
        assert_eq!((thumb.image.width(), thumb.image.height()), (64, 1));

        // Compare directly against scale_flat_linear on the LinearRgbaImage.
        let linear = pipeline
            .to_linear(width, height, PixelFormat::Rgba8, &pixels)
            .unwrap();
        let expected = scale_flat_linear(&linear, 64, 1);
        assert_eq!(thumb.image, expected);
    }

    #[test]
    fn a_color_managed_frame_of_the_wrong_length_has_no_thumbnail() {
        use lt_format_api::{AlphaMode, ColorInfo, ColorModel, PixelFormat};

        let pipeline = crate::color::ColorPipeline::sdr_srgb(crate::color::ColorMetadata {
            info: ColorInfo {
                model: ColorModel::Gray,
                ..ColorInfo::default()
            },
            alpha: AlphaMode::Opaque,
            icc_profile: None,
        });
        let short = render_color_managed(
            4,
            4,
            PixelFormat::Gray8,
            vec![0; 15],
            6,
            &pipeline,
            ThumbnailPolicy::default(),
        );
        assert!(matches!(short, Err(ThumbnailError::Empty)));
    }

    #[test]
    fn a_turned_color_managed_thumbnail_scales_before_turning_to_the_same_pixels() {
        use lt_format_api::{AlphaMode, ColorInfo, ColorModel, PixelFormat};

        let p3_icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let pipeline = crate::color::ColorPipeline::sdr_srgb(crate::color::ColorMetadata {
            info: ColorInfo {
                model: ColorModel::Rgb,
                bit_depth: 8,
                cicp: None,
                icc_oversized: false,
                icc_cap_bytes: None,
            },
            alpha: AlphaMode::Straight,
            icc_profile: Some(&p3_icc),
        });
        // More pixels than one conversion chunk, so chunks start mid-row,
        // and not a multiple of the destination size on either axis.
        let (width, height) = (301, 157);
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|index| u8::try_from((index * 31 + index / 5) % 253).unwrap())
            .collect();
        let policy = ThumbnailPolicy::new(MIN_LONG_EDGE, 95);
        for orientation in 0..=8 {
            let thumb = render_color_managed(
                width,
                height,
                PixelFormat::Rgba8,
                pixels.clone(),
                orientation,
                &pipeline,
                policy,
            )
            .unwrap();
            let linear = pipeline
                .to_linear(width, height, PixelFormat::Rgba8, &pixels)
                .unwrap()
                .orient(orientation);
            let (w, h) = policy.fit(linear.width(), linear.height());
            let expected = scale_flat_linear(&linear, w, h);
            assert_eq!(
                (thumb.image.width(), thumb.image.height()),
                (w, h),
                "orientation {orientation}"
            );
            // Averaging in another order may round a level apart.
            for (got, want) in thumb.image.as_bytes().iter().zip(expected.as_bytes()) {
                assert!(
                    got.abs_diff(*want) <= 1,
                    "orientation {orientation}: {got} vs {want}"
                );
            }
            if matches!(orientation, 0 | 1) {
                assert_eq!(thumb.image, expected);
            }
        }
    }
}
