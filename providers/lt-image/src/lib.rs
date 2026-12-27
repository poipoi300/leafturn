//! Built-in standard raster stills, animated rasters and SVG over the
//! format provider contract.

mod animated;
mod ico;
mod scaled_jpeg;
mod svg;
mod tiled_tiff;
mod vp8;
mod vp8l;

pub use animated::AnimatedProvider;
#[cfg(feature = "fixtures")]
pub use animated::fixtures;
pub use svg::{MAX_SVG_BYTES, MAX_SVG_FRAME_BYTES, MAX_SVG_TRANSFER_BYTES, SvgFonts, SvgProvider};

use std::io::{Read, Seek, SeekFrom};

use image::metadata::Orientation;
use image::{
    ColorType, DynamicImage, ExtendedColorType, ImageDecoder, ImageError, ImageFormat, ImageReader,
    Limits,
};
use image_webp::{DecodingError as WebpError, WebPDecoder};
use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, ColorInfo, ColorModel, DecodeModes, DecodeRequest,
    DecodeTarget, Description, FormatProvider, FrameShape, FrameSink, Limit, MAX_ICC_PROFILE_BYTES,
    MediaClass, PixelFormat, ProbeResult, ProviderError, ProviderInfo,
    READER_MAX_ICC_PROFILE_BYTES, ReadError, Session, SourceReader,
};

const CHUNK: u32 = 64 << 10;
const MAX_DECODE_BYTES: u64 = 64 << 20;
const MAX_METADATA_BYTES: usize = 1 << 20;
/// What the tiff crate holds while it decodes a whole image besides the
/// image: up to 16,384 stored samples per row, 64 channels and eight bytes
/// per sample.
const TIFF_DECODER_BYTES: u64 = 8 << 20;

/// The built-in raster decoder. PNG has its own streaming provider.
pub struct ImageProvider {
    info: ProviderInfo,
    reader: bool,
}

impl Default for ImageProvider {
    fn default() -> Self {
        Self {
            reader: false,
            info: ProviderInfo {
                id: Self::ID.into(),
                version: Self::VERSION.into(),
                media: vec![MediaClass::Still],
                extensions: [
                    "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "ico", "dds", "qoi",
                ]
                .map(String::from)
                .into(),
            },
        }
    }
}

impl ImageProvider {
    /// Stable registry identifier.
    pub const ID: &'static str = "org.leafturn.image";

    /// What this provider reports as its version. Kept thumbnails and
    /// cached decodes are keyed by it, so bump the `+rN` decoder revision in
    /// any change that can alter the pixels or colour metadata it returns
    /// for the same bytes, including moving a codec dependency's pin.
    pub const VERSION: &'static str = concat!(env!("CARGO_PKG_VERSION"), "+r2");

    /// Upper bound for retained metadata and descriptor growth during open.
    #[must_use]
    pub fn metadata_credit(head: &[u8], encoded: u64) -> u64 {
        if format(head) == Some(ImageFormat::Tiff) {
            return 8 << 20;
        }
        if format(head) == Some(ImageFormat::Jpeg) {
            // Buffered input, payload copies and the capped scaled-decoder
            // descriptor table. ICC-heavy files also take this path.
            encoded
                .saturating_mul(6)
                .saturating_add(scaled_jpeg::METADATA_WORKSPACE)
        } else {
            0
        }
    }

    /// Input bytes retained while opening a local still, after probing.
    #[must_use]
    pub fn local_input_credit(head: &[u8], encoded: u64) -> u64 {
        let buffered = match format(head) {
            Some(ImageFormat::Bmp | ImageFormat::Tiff) => 0,
            _ => encoded.next_power_of_two(),
        };
        buffered + Self::metadata_credit(head, encoded)
    }

    /// Builds the still reader provider with bounded metadata and ICC caps.
    #[must_use]
    pub fn reader() -> Self {
        Self {
            reader: true,
            ..Self::default()
        }
    }
}

fn format(head: &[u8]) -> Option<ImageFormat> {
    if head.starts_with(b"II\x2b\0") || head.starts_with(b"MM\0\x2b") {
        return Some(ImageFormat::Tiff);
    }
    match image::guess_format(head).ok()? {
        format @ (ImageFormat::Jpeg
        | ImageFormat::WebP
        | ImageFormat::Gif
        | ImageFormat::Bmp
        | ImageFormat::Tiff
        | ImageFormat::Ico
        | ImageFormat::Dds
        | ImageFormat::Qoi) => Some(format),
        _ => None,
    }
}

impl FormatProvider for ImageProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(if format(head).is_some() {
            ProbeResult {
                score: 100,
                media: MediaClass::Still,
                access: AccessClass::Random,
            }
        } else {
            ProbeResult::NOT_MINE
        })
    }

    fn supports_large_source(&self, head: &[u8]) -> bool {
        format(head) == Some(ImageFormat::Tiff)
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let mut head = [0; 16];
        let read = source.read_at(0, &mut head)?;
        let format = format(&head[..read]).ok_or(ProviderError::Unsupported)?;
        let source = if format == ImageFormat::Tiff {
            match tiled_tiff::TiledTiff::open(source, self.reader)? {
                Ok(session) => return Ok(Box::new(session)),
                Err(source) => source,
            }
        } else {
            source
        };
        let mut jpeg = None;
        let mut jpeg_full_workspace = 0;
        let icc_cap = if self.reader {
            READER_MAX_ICC_PROFILE_BYTES
        } else {
            MAX_ICC_PROFILE_BYTES
        };
        if format == ImageFormat::Tiff
            && let Some((description, channels)) = deep_tiff(&*source, icc_cap)?
        {
            return Ok(Box::new(ImageSession {
                source,
                format,
                description,
                jpeg,
                jpeg_full_workspace,
                gif_aspect: None,
                deep_tiff: Some(channels),
            }));
        }
        let description = match format {
            ImageFormat::Jpeg => {
                // The full adapter checks dimensions at decode time. Obtain
                // metadata here even when only a scaled output can fit.
                let mut decoder =
                    image::codecs::jpeg::JpegDecoder::new(scaled_jpeg::reader(&*source)?)
                        .map_err(image_error)?;
                let size = decoder.dimensions();
                let rgba = rgba_bytes(size);
                let orientation = orientation(decoder.exif_metadata().map_err(image_error)?);
                let (profile, icc_oversized) =
                    bound_icc(decoder.icc_profile().map_err(image_error)?, icc_cap);
                let original = decoder.original_color_type();
                let has_alpha = decoder.color_type().has_alpha();
                let native = decoder.total_bytes();
                drop(decoder);
                jpeg = scaled_jpeg::ScaledJpeg::probe(&*source, size);
                let is_cmyk = jpeg.is_some_and(scaled_jpeg::ScaledJpeg::is_cmyk);
                let scaled =
                    jpeg.is_some_and(scaled_jpeg::ScaledJpeg::supports_scaled) && !has_alpha;
                if !scaled {
                    rgba.clone()?;
                }
                let coefficients = jpeg.map_or_else(
                    // A JPEG the scaled decoder cannot inspect may still be
                    // progressive. Fund native coefficients before decoding.
                    || 8 * (u64::from(size.0) + 31) * (u64::from(size.1) + 31),
                    scaled_jpeg::ScaledJpeg::full_coefficient_bytes,
                );
                // Decoded samples stay in their native layout and reach the
                // sink as RGBA one strip at a time.
                jpeg_full_workspace = native + coefficients + full_jpeg_rows(size.0);
                let full = rgba.is_ok() && jpeg_full_workspace <= scaled_jpeg::MAX_WORKSPACE;
                let peak = if scaled {
                    jpeg.map_or(0, |jpeg| jpeg.working_set(size.0.max(size.1)))
                        .min(scaled_jpeg::MAX_WORKSPACE)
                } else {
                    0
                };
                let (pixel_format, model, bit_depth) = if is_cmyk {
                    (PixelFormat::Cmyk8, ColorModel::Cmyk, 8)
                } else {
                    let (model, depth) = color_from_extended(original);
                    (PixelFormat::Rgba8, model, depth)
                };
                let color = ColorInfo {
                    model,
                    bit_depth,
                    cicp: None,
                    icc_oversized,
                    icc_cap_bytes: Some(u32::try_from(icc_cap).expect("ICC cap fits u32")),
                };
                let mut description = describe(
                    size,
                    peak.max(if full { jpeg_full_workspace } else { 0 }),
                    pixel_format,
                    !is_cmyk && has_alpha,
                    orientation,
                    profile,
                    color,
                );
                description.modes.full = full;
                description.modes.scaled = scaled;
                description
            }
            ImageFormat::WebP => {
                let (mut decoder, working) = webp_decoder(&*source, MAX_METADATA_BYTES)?;
                let dimensions = decoder.dimensions();
                let orientation = orientation(decoder.exif_metadata().map_err(webp_error)?);
                let (profile, icc_oversized) = if self.reader {
                    match decoder.icc_profile() {
                        Ok(raw) => bound_icc(raw, icc_cap),
                        Err(WebpError::MemoryLimitExceeded) => (None, true),
                        Err(error) => return Err(webp_error(error)),
                    }
                } else {
                    bound_icc(decoder.icc_profile().map_err(webp_error)?, icc_cap)
                };
                describe(
                    dimensions,
                    working,
                    PixelFormat::Rgba8,
                    decoder.has_alpha(),
                    orientation,
                    profile,
                    ColorInfo {
                        model: ColorModel::Rgb,
                        bit_depth: 8,
                        cicp: None,
                        icc_oversized,
                        icc_cap_bytes: Some(u32::try_from(icc_cap).expect("ICC cap fits u32")),
                    },
                )
            }
            _ => {
                // gif gathers the XMP and ICC data before the first image
                // while it opens, so data that alone would pass the host's
                // working set is refused before the decoder exists.
                let gif = if format == ImageFormat::Gif {
                    let start = gif_start(&*source)?;
                    if start.metadata_peak() > animated::MAX_WORKING_SET {
                        return Err(ProviderError::LimitExceeded(Limit::Memory));
                    }
                    Some(start)
                } else {
                    None
                };
                let mut decoder = raster_decoder(&*source, format)?;
                let dimensions = decoder.dimensions();
                let bytes = rgba_bytes(dimensions)?.max(decoder.total_bytes());
                let (
                    orientation,
                    profile,
                    icc_oversized,
                    pixel_format,
                    model,
                    bit_depth,
                    has_alpha,
                ) = if format == ImageFormat::Tiff {
                    let mut tiff = tiled_tiff::decoder(&*source)?;
                    let orientation = tiled_tiff::orientation(&mut tiff)?;
                    let (profile, icc_oversized) = tiled_tiff::profile(&mut tiff, icc_cap)?;
                    let (pixel_format, model, bit_depth, has_alpha) = match tiff.colortype().ok() {
                        Some(tiff::ColorType::CMYK(depth @ (8 | 16))) => {
                            (PixelFormat::Cmyk8, ColorModel::Cmyk, depth, false)
                        }
                        Some(tiff::ColorType::CMYK(_) | tiff::ColorType::CMYKA(_)) => {
                            return Err(ProviderError::Unsupported);
                        }
                        Some(tiff::ColorType::Gray(depth)) => {
                            (PixelFormat::Rgba8, ColorModel::Gray, depth, false)
                        }
                        Some(tiff::ColorType::GrayA(depth)) => {
                            (PixelFormat::Rgba8, ColorModel::Gray, depth, true)
                        }
                        Some(tiff::ColorType::RGB(depth) | tiff::ColorType::Palette(depth)) => {
                            (PixelFormat::Rgba8, ColorModel::Rgb, depth, false)
                        }
                        Some(tiff::ColorType::RGBA(depth)) => {
                            (PixelFormat::Rgba8, ColorModel::Rgb, depth, true)
                        }
                        _ => {
                            let (model, depth) = color_from_extended(decoder.original_color_type());
                            if model == ColorModel::Cmyk {
                                return Err(ProviderError::Unsupported);
                            }
                            (
                                PixelFormat::Rgba8,
                                model,
                                depth,
                                decoder.color_type().has_alpha(),
                            )
                        }
                    };
                    (
                        orientation,
                        profile,
                        icc_oversized,
                        pixel_format,
                        model,
                        bit_depth,
                        has_alpha,
                    )
                } else {
                    let (profile, icc_oversized) =
                        bound_icc(decoder.icc_profile().map_err(image_error)?, icc_cap);
                    let (model, bit_depth) = color_from_extended(decoder.original_color_type());
                    if model == ColorModel::Cmyk {
                        return Err(ProviderError::Unsupported);
                    }
                    (
                        orientation(decoder.exif_metadata().map_err(image_error)?),
                        profile,
                        icc_oversized,
                        PixelFormat::Rgba8,
                        model,
                        bit_depth,
                        decoder.color_type().has_alpha(),
                    )
                };
                let working = match format {
                    ImageFormat::Tiff => bytes * 2 + TIFF_DECODER_BYTES,
                    ImageFormat::Ico => {
                        bytes * 2
                            + source
                                .len()
                                .unwrap_or(u64::MAX)
                                .min(u64::from(ico::MAX_ENTRY_BYTES))
                            + MAX_METADATA_BYTES as u64
                    }
                    _ => raster_working_set(gif.as_ref(), &*decoder)?,
                };
                describe(
                    dimensions,
                    working,
                    pixel_format,
                    has_alpha,
                    orientation,
                    profile,
                    ColorInfo {
                        model,
                        bit_depth,
                        cicp: None,
                        icc_oversized,
                        icc_cap_bytes: Some(u32::try_from(icc_cap).expect("ICC cap fits u32")),
                    },
                )
            }
        };
        Ok(Box::new(ImageSession {
            source,
            format,
            description,
            jpeg,
            jpeg_full_workspace,
            gif_aspect: (format == ImageFormat::Gif)
                .then_some(head[12])
                .filter(|&aspect| aspect != 0),
            deep_tiff: None,
        }))
    }
}

/// Describes a TIFF of 16-bit samples as `Rgba16` with its channel count, or
/// nothing for one the 8-bit paths decode. The tiff crate decodes it into
/// one buffer of native samples, which then reaches the sink a strip at a
/// time.
fn deep_tiff(
    source: &dyn ByteSource,
    icc_cap: usize,
) -> Result<Option<(Description, usize)>, ProviderError> {
    let mut decoder = tiled_tiff::decoder(source)?;
    let Some(channels) = tiled_tiff::deep_channels(&mut decoder)? else {
        return Ok(None);
    };
    let size = decoder.dimensions().map_err(tiled_tiff::error)?;
    let native = rgba_bytes(size)? / 4 * 2 * channels as u64;
    let orientation = tiled_tiff::orientation(&mut decoder)?;
    let (profile, icc_oversized) = tiled_tiff::profile(&mut decoder, icc_cap)?;
    let description = describe(
        size,
        native + STRIP_BYTES as u64 + TIFF_DECODER_BYTES,
        PixelFormat::Rgba16,
        channels == 4,
        orientation,
        profile,
        ColorInfo {
            model: if channels == 1 {
                ColorModel::Gray
            } else {
                ColorModel::Rgb
            },
            bit_depth: 16,
            cicp: None,
            icc_oversized,
            icc_cap_bytes: Some(u32::try_from(icc_cap).expect("ICC cap fits u32")),
        },
    );
    Ok(Some((description, channels)))
}

/// What image's BMP, QOI and DDS decoders hold besides the image and a row
/// of palette indices or blocks: 192 bytes measured for BMP, 112 for QOI
/// and 104 for DDS, and BMP's palette of 256 colours, 768 bytes.
const RASTER_STATE_BYTES: u64 = 2 << 10;

/// What gif 0.14 holds while it decodes a frame besides the frame's
/// buffers, 37,810 bytes measured: its LZW tables and read buffers.
const GIF_STATE_BYTES: u64 = 48 << 10;

/// What decoding a BMP, QOI, DDS or GIF through `image` holds beyond its
/// output, at the worse of two moments. While it decodes, the provider's
/// source reader and the decoder's state sit beside the image in the
/// decoder's layout, and a BMP's row of palette indices or a DDS's row of
/// blocks, at most four bytes a column. Once the decoder is gone, the image
/// sits beside the RGBA it becomes, unless it is RGBA already. A GIF's first
/// frame decodes through palette indices, and into a frame of its own unless
/// it spans the screen's width from its left edge, beside the XMP and ICC
/// data gif gathers while it reads the header into one buffer that doubles,
/// so that buffer peaks below three times that data and keeps below twice
/// it.
fn raster_working_set(
    gif: Option<&GifStart>,
    decoder: &dyn ImageDecoder,
) -> Result<u64, ProviderError> {
    let (width, height) = decoder.dimensions();
    let rgba = rgba_bytes((width, height))?;
    let native = decoder.total_bytes();
    let converted = if decoder.color_type() == ColorType::Rgba8 {
        native
    } else {
        native + rgba
    };
    let Some(start) = gif else {
        let decoding = u64::from(CHUNK) + RASTER_STATE_BYTES + native + 4 * u64::from(width);
        return Ok(decoding.max(converted));
    };
    let (left, top, frame_width, frame_height) = start.frame;
    let frame = u64::from(frame_width) * u64::from(frame_height);
    let spans = left == 0
        && u32::from(frame_width) == width
        && u32::from(top) + u32::from(frame_height) <= height;
    let decoding = 2 * start.kept + native + frame + if spans { 0 } else { 4 * frame };
    Ok((u64::from(CHUNK) + GIF_STATE_BYTES + decoding.max(3 * start.kept)).max(converted))
}

/// Where a GIF's first frame lies, `(left, top, width, height)`, and the
/// bytes gif 0.14 gathers from the extensions before it: XMP application
/// extensions with their sub-block lengths, and ICC profiles without.
struct GifStart {
    frame: (u16, u16, u16, u16),
    kept: u64,
}

impl GifStart {
    /// What gif holds while it gathers the metadata: its reader and state,
    /// and the gathered buffer, below three times the data as it doubles.
    const fn metadata_peak(&self) -> u64 {
        CHUNK as u64 + GIF_STATE_BYTES + 3 * self.kept
    }
}

/// Reads a GIF's blocks up to its first image descriptor.
fn gif_start(source: &dyn ByteSource) -> Result<GifStart, ProviderError> {
    let mut input = SourceReader::new(source, CHUNK);
    let mut header = [0; 13];
    input.read_exact(&mut header).map_err(io_error)?;
    if header[10] & 0x80 != 0 {
        let table = 3 << ((header[10] & 7) + 1);
        let skipped =
            std::io::copy(&mut (&mut input).take(table), &mut std::io::sink()).map_err(io_error)?;
        if skipped < table {
            return Err(ProviderError::Truncated);
        }
    }
    let mut block = [0; 255];
    let mut kept = 0;
    loop {
        let mut kind = [0; 2];
        input.read_exact(&mut kind[..1]).map_err(io_error)?;
        match kind[0] {
            b',' => {
                let mut descriptor = [0; 8];
                input.read_exact(&mut descriptor).map_err(io_error)?;
                let word = |at: usize| u16::from_le_bytes([descriptor[at], descriptor[at + 1]]);
                return Ok(GifStart {
                    frame: (word(0), word(2), word(4), word(6)),
                    kept,
                });
            }
            0x21 => {
                input.read_exact(&mut kind[1..]).map_err(io_error)?;
                let mut first = true;
                let mut gathered = None;
                loop {
                    let mut size = [0];
                    input.read_exact(&mut size).map_err(io_error)?;
                    let size = usize::from(size[0]);
                    if size == 0 {
                        break;
                    }
                    input.read_exact(&mut block[..size]).map_err(io_error)?;
                    if first && kind[1] == 0xff {
                        gathered = match &block[..size] {
                            b"XMP DataXMP" => Some(1),
                            b"ICCRGBG1012" => Some(0),
                            _ => None,
                        };
                    } else if let Some(length) = gathered {
                        kept += size as u64 + length;
                    }
                    first = false;
                }
            }
            _ => return Err(ProviderError::Corrupt("no GIF image".into())),
        }
    }
}

fn rgba_bytes((width, height): (u32, u32)) -> Result<u64, ProviderError> {
    let bytes = (u64::from(width) * u64::from(height)).saturating_mul(4);
    if width == 0 || height == 0 {
        return Err(ProviderError::Corrupt("empty image".into()));
    }
    if width > 16_384 || height > 16_384 || bytes > MAX_DECODE_BYTES {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
    }
    Ok(bytes)
}

fn orientation(exif: Option<Vec<u8>>) -> u8 {
    exif.as_deref()
        .and_then(Orientation::from_exif_chunk)
        .map_or(0, Orientation::to_exif)
}

pub(crate) fn bound_icc(profile: Option<Vec<u8>>, cap: usize) -> (Option<Vec<u8>>, bool) {
    match profile {
        Some(bytes) if bytes.len() > cap => (None, true),
        Some(bytes) => (Some(bytes), false),
        None => (None, false),
    }
}

fn color_from_extended(color: ExtendedColorType) -> (ColorModel, u8) {
    let model = match color {
        ExtendedColorType::L1
        | ExtendedColorType::L2
        | ExtendedColorType::L4
        | ExtendedColorType::L8
        | ExtendedColorType::La1
        | ExtendedColorType::La2
        | ExtendedColorType::La4
        | ExtendedColorType::La8
        | ExtendedColorType::L16
        | ExtendedColorType::La16 => ColorModel::Gray,
        ExtendedColorType::Cmyk8 | ExtendedColorType::Cmyk16 => ColorModel::Cmyk,
        _ => ColorModel::Rgb,
    };
    let channels = u16::from(color.channel_count()).max(1);
    let bit_depth = u8::try_from(color.bits_per_pixel() / channels).unwrap_or(8);
    (model, bit_depth)
}

fn describe(
    (width, height): (u32, u32),
    peak_working_set: u64,
    format: PixelFormat,
    has_alpha: bool,
    orientation: u8,
    icc_profile: Option<Vec<u8>>,
    color: ColorInfo,
) -> Description {
    Description {
        width,
        height,
        format,
        alpha: if has_alpha {
            AlphaMode::Straight
        } else {
            AlphaMode::Opaque
        },
        frames: Vec::new(),
        plays: lt_format_api::PlayCount::ONCE,
        page_count: 0,
        orientation,
        icc_profile,
        color,
        modes: DecodeModes {
            full: true,
            ..DecodeModes::default()
        },
        vector: false,
        peak_working_set,
    }
}

fn raster_decoder(
    source: &dyn ByteSource,
    format: ImageFormat,
) -> Result<Box<dyn ImageDecoder + '_>, ProviderError> {
    let source_reader = if format == ImageFormat::Jpeg {
        scaled_jpeg::reader(source)?
    } else {
        SourceReader::new(source, CHUNK)
    };
    let mut reader = ImageReader::with_format(source_reader, format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    if format == ImageFormat::Ico {
        return ico::decoder(source, limits);
    }
    if format == ImageFormat::Tiff {
        let input = std::io::BufReader::new(tiled_tiff::CheckedInput::new(source)?);
        let mut decoder = image::codecs::tiff::TiffDecoder::new(input).map_err(image_error)?;
        decoder.set_limits(limits).map_err(image_error)?;
        rgba_bytes(decoder.dimensions())?;
        if decoder.total_bytes() > MAX_DECODE_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        return Ok(Box::new(decoder));
    }
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(image_error)?;
    rgba_bytes(decoder.dimensions())?;
    if decoder.total_bytes() > MAX_DECODE_BYTES {
        return Err(ProviderError::LimitExceeded(Limit::Memory));
    }
    Ok(Box::new(decoder))
}

/// What a WebP decode holds from start to end besides image-webp's buffers:
/// the decoder's source reader, and image-webp's index of the known chunks,
/// at most 11 entries in 416 bytes, 632 while it grows.
const WEBP_READING_BYTES: u64 = CHUNK as u64 + (1 << 10);

/// What the frame check or the lossless pre-scan holds beside that before
/// the decode starts: a reader of its own, and the pre-scan's prefix codes,
/// at most five of 3,136 symbols with the vectors holding them, 8,192 bytes.
const WEBP_SCAN_BYTES: u64 = CHUNK as u64 + (12 << 10);

/// What decoding a WebP still holds beyond its output. image-webp decodes
/// into a buffer of its own: RGBA for an image with alpha, kept as the
/// image, or three bytes a pixel, which an opaque image copies into RGBA;
/// an animation's first frame decodes into RGBA of its own and onto a
/// canvas beside that buffer. The lossless decoder adds its prefix codes. A
/// `lossy` keyframe decodes beside that buffer, and its alpha after it,
/// through RGBA kept as a plane beside the keyframe's YUV planes. Before
/// the decode, the frame check and the pre-scan read beside the decoder.
fn webp_working_set(
    dimensions: (u32, u32),
    animated: bool,
    lossless: u64,
    lossy: Option<Keyframe>,
    alpha: bool,
) -> Result<u64, ProviderError> {
    let rgba = rgba_bytes(dimensions)?;
    let buffers = if animated {
        3 * rgba
    } else if alpha {
        rgba
    } else {
        rgba + rgba / 4 * 3
    };
    let mut bytes = buffers.saturating_add(lossless);
    if let Some(keyframe) = lossy {
        let pixels = keyframe.pixels();
        let decoding = keyframe.decoding_bytes();
        bytes = bytes.max(if animated {
            // The canvas it composites onto, and the frame's alpha plane.
            rgba + pixels + decoding
        } else if alpha {
            (4 * pixels + decoding).max(9 * pixels + keyframe.planes() + lossless)
        } else {
            3 * pixels + decoding
        });
    }
    let bytes = WEBP_READING_BYTES.saturating_add(bytes.max(WEBP_SCAN_BYTES));
    if bytes > 128 << 20 {
        return Err(ProviderError::LimitExceeded(Limit::Memory));
    }
    Ok(bytes)
}

/// A lossy keyframe that image-webp decodes: its size, the length of its
/// `VP8 ` payload, and the largest partition buffer it declares that the
/// payload cannot fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keyframe {
    pub size: (u32, u32),
    pub len: u32,
    pub unbacked: u64,
}

/// image-webp's coefficient probability trees, 4,224 bytes, and its left
/// borders, which it allocates again for every row.
const VP8_FIXED_BYTES: u64 = 4_224 + 128;

impl Keyframe {
    fn pixels(self) -> u64 {
        u64::from(self.size.0) * u64::from(self.size.1)
    }

    /// Its macroblocks across and down.
    fn macroblocks(self) -> (u64, u64) {
        (
            u64::from(self.size.0.div_ceil(16)),
            u64::from(self.size.1.div_ceil(16)),
        )
    }

    /// The YUV planes image-webp decodes into, in whole macroblocks.
    fn planes(self) -> u64 {
        let (columns, rows) = self.macroblocks();
        384 * columns * rows
    }

    /// image-webp's copies of the partitions. It reads the last into a
    /// vector that doubles past its end, copies that into words and the
    /// words again as it trims them, so they peak below twice the payload
    /// beside the payload rounded up past a power of two. Or it allocates a
    /// partition the payload cannot fill beside those before it, and fails.
    pub(crate) fn partitions(self) -> u64 {
        let len = u64::from(self.len);
        (2 * len + (len + 1).next_power_of_two()).max(len + self.unbacked)
    }

    /// What image-webp 0.2.4 holds while it decodes the keyframe: fixed
    /// tables, a macroblock state and border pixels a column, the planes, a
    /// 30-byte state for every macroblock in a vector that doubles, the old
    /// block beside the new as it grows, and the partitions.
    pub(crate) fn decoding_bytes(self) -> u64 {
        let (columns, rows) = self.macroblocks();
        VP8_FIXED_BYTES
            + u64::from(self.size.0)
            + 46 * columns
            + self.planes()
            + 45 * (columns * rows).next_power_of_two().max(4)
            + self.partitions()
    }
}

/// A WebP decoder over `source` and the working set its decode needs.
fn webp_decoder(
    source: &dyn ByteSource,
    limit: usize,
) -> Result<(WebPDecoder<SourceReader<'_>>, u64), ProviderError> {
    let mut decoder = WebPDecoder::new(SourceReader::new(source, CHUNK)).map_err(webp_error)?;
    // image's ImageDecoder limits constrain dimensions only for WebP.
    // Set the codec's limit before asking it to allocate any metadata.
    decoder.set_memory_limit(limit);
    let (dimensions, animated) = (decoder.dimensions(), decoder.is_animated());
    webp_working_set(dimensions, animated, 0, None, decoder.has_alpha())?;
    let lossy = if animated || decoder.is_lossy() {
        check_webp_frame(SourceReader::new(source, CHUNK), dimensions, animated)?
    } else {
        None
    };
    // That limit misses the lossless decoder, whose prefix codes a short
    // stream can make huge, and the lossy one.
    let lossless = vp8l::image_peak(SourceReader::new(source, CHUNK), dimensions)?;
    let working = webp_working_set(dimensions, animated, lossless, lossy, decoder.has_alpha())?;
    Ok((decoder, working))
}

/// The codec allocates the VP8 planes from the frame header before it checks
/// that the frame agrees with the RIFF canvas used for the output budget.
/// Returns the keyframe it decodes, or nothing for an animation whose first
/// frame is lossless.
pub(crate) fn check_webp_frame(
    mut input: impl Read + Seek,
    canvas: (u32, u32),
    animated: bool,
) -> Result<Option<Keyframe>, ProviderError> {
    let mut riff = [0; 12];
    input.read_exact(&mut riff).map_err(io_error)?;
    let mut end = 8 + u64::from(u32::from_le_bytes(riff[4..8].try_into().unwrap()));
    let mut position = 12;
    let mut expected = canvas;
    let mut inside_frame = false;
    let mut after_alpha = false;
    while position + 8 <= end {
        let mut chunk = [0; 8];
        input.read_exact(&mut chunk).map_err(io_error)?;
        let len = u32::from_le_bytes(chunk[4..].try_into().unwrap());
        let size = u64::from(len);
        position += 8 + size.next_multiple_of(2);
        if position > end {
            return Err(ProviderError::Truncated);
        }
        if animated && !inside_frame && &chunk[..4] == b"ANMF" {
            if size < 16 {
                return Err(ProviderError::Truncated);
            }
            let mut frame = [0; 16];
            input.read_exact(&mut frame).map_err(io_error)?;
            let field = |i: usize| u32::from_le_bytes([frame[i], frame[i + 1], frame[i + 2], 0]);
            expected = (field(6) + 1, field(9) + 1);
            if field(0) * 2 + expected.0 > canvas.0 || field(3) * 2 + expected.1 > canvas.1 {
                return Err(ProviderError::Corrupt("WebP frame outside canvas".into()));
            }
            position = input.stream_position().map_err(io_error)?;
            end = position + size - 16;
            inside_frame = true;
            continue;
        }
        if after_alpha && &chunk[..4] != b"VP8 " {
            return Err(ProviderError::Corrupt(
                "expected VP8 after WebP alpha".into(),
            ));
        }
        if inside_frame && &chunk[..4] == b"VP8L" {
            // The lossless decoder validates the inner size before decoding.
            return Ok(None);
        }
        if (!animated || inside_frame) && &chunk[..4] == b"VP8 " {
            let mut header = [0; 10];
            if size < header.len() as u64 {
                return Err(ProviderError::Truncated);
            }
            let start = input.stream_position().map_err(io_error)?;
            input.read_exact(&mut header).map_err(io_error)?;
            return if keyframe_size(&header) == Some(expected) {
                Ok(Some(Keyframe {
                    size: expected,
                    len,
                    unbacked: unbacked_partition(&mut input, start, len, &header)?,
                }))
            } else {
                Err(ProviderError::Corrupt(
                    "WebP frame and canvas dimensions differ".into(),
                ))
            };
        }
        if inside_frame {
            if &chunk[..4] != b"ALPH" {
                return Err(ProviderError::Corrupt(
                    "unknown WebP animation frame payload".into(),
                ));
            }
            after_alpha = true;
        }
        input.seek(SeekFrom::Start(position)).map_err(io_error)?;
    }
    Err(ProviderError::Corrupt("WebP has no VP8 frame".into()))
}

/// The largest partition buffer the `VP8 ` payload of `len` bytes at
/// `start` in `input` declares but cannot fill, read on from its first
/// bytes, `header`. As image-webp reads it, a payload cut short holds only
/// what it holds.
fn unbacked_partition(
    input: &mut (impl Read + Seek),
    start: u64,
    len: u32,
    header: &[u8],
) -> Result<u64, ProviderError> {
    let mut head = header.to_vec();
    let rest = (vp8::HEAD_BYTES as u64).min(u64::from(len)) - head.len() as u64;
    Read::take(&mut *input, rest)
        .read_to_end(&mut head)
        .map_err(io_error)?;
    let Some(layout) = vp8::layout(&head) else {
        return Ok(0);
    };
    let range = layout.sizes();
    let mut sizes = Vec::new();
    if !range.is_empty() && range.end <= u64::from(len) {
        input
            .seek(SeekFrom::Start(start + range.start))
            .map_err(io_error)?;
        Read::take(&mut *input, range.end - range.start)
            .read_to_end(&mut sizes)
            .map_err(io_error)?;
    }
    Ok(layout.unbacked(len, &sizes))
}

/// The size a lossy WebP keyframe declares in its `VP8 ` payload.
/// image-webp sizes a frame's planes from it before comparing it with the
/// size the container declared.
fn keyframe_size(payload: &[u8]) -> Option<(u32, u32)> {
    let extent = |at: usize| {
        let bytes = payload.get(at..at + 2)?;
        Some(u32::from(u16::from_le_bytes([bytes[0], bytes[1]]) & 0x3fff))
    };
    Some((extent(6)?, extent(8)?))
}

fn io_error(error: std::io::Error) -> ProviderError {
    if let Some(source) = error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<ReadError>())
    {
        return source.clone().into();
    }
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        ProviderError::Truncated
    } else {
        ProviderError::Corrupt(error.to_string())
    }
}

fn decode_webp(
    mut decoder: WebPDecoder<SourceReader<'_>>,
) -> Result<image::RgbaImage, ProviderError> {
    let (width, height) = decoder.dimensions();
    decoder.set_memory_limit(usize::try_from(MAX_DECODE_BYTES).expect("64 MiB fits usize"));
    let count = decoder
        .output_buffer_size()
        .ok_or(ProviderError::LimitExceeded(Limit::OutputBytes))?;
    let mut pixels = vec![0; count];
    decoder.read_image(&mut pixels).map_err(webp_error)?;
    Ok(if decoder.has_alpha() {
        image::RgbaImage::from_raw(width, height, pixels)
            .expect("WebP RGBA size matches its dimensions")
    } else {
        let rgb = image::RgbImage::from_raw(width, height, pixels)
            .expect("WebP RGB size matches its dimensions");
        DynamicImage::ImageRgb8(rgb).into_rgba8()
    })
}

fn webp_error(error: WebpError) -> ProviderError {
    match error {
        WebpError::MemoryLimitExceeded => ProviderError::LimitExceeded(Limit::Memory),
        WebpError::IoError(cause) => io_error(cause),
        other => ProviderError::Corrupt(other.to_string()),
    }
}

struct ImageSession {
    source: Box<dyn ByteSource>,
    format: ImageFormat,
    description: Description,
    jpeg: Option<scaled_jpeg::ScaledJpeg>,
    jpeg_full_workspace: u64,
    gif_aspect: Option<u8>,
    /// The channels of a 16-bit TIFF that decodes to `Rgba16`.
    deep_tiff: Option<usize>,
}

impl Session for ImageSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn pixel_aspect(&self) -> Option<(std::num::NonZeroU32, std::num::NonZeroU32)> {
        Some((
            (u32::from(self.gif_aspect?) + 15).try_into().unwrap(),
            64.try_into().unwrap(),
        ))
    }

    fn working_set(&self, target: DecodeTarget) -> Option<u64> {
        match target {
            DecodeTarget::Scaled(edge) => self.jpeg.map(|jpeg| jpeg.working_set(edge)),
            DecodeTarget::Full if self.format == ImageFormat::Jpeg => {
                Some(self.jpeg_full_workspace)
            }
            _ => None,
        }
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if request.index != 0 || !self.description.modes.supports(&request.target) {
            return Err(ProviderError::Unsupported);
        }
        if let DecodeTarget::Scaled(edge) = request.target {
            return self
                .jpeg
                .ok_or(ProviderError::Unsupported)?
                .decode(&*self.source, edge, sink);
        }
        let Description {
            width,
            height,
            format,
            alpha,
            ..
        } = self.description;
        let expected = (width, height);
        let shape = FrameShape {
            width,
            height,
            format,
            alpha,
        };
        if self.format == ImageFormat::Jpeg && format == PixelFormat::Cmyk8 {
            return self
                .jpeg
                .ok_or(ProviderError::Unsupported)?
                .decode_full_cmyk(&*self.source, sink);
        }
        if let Some(channels) = self.deep_tiff {
            return tiled_tiff::decode_deep(&*self.source, channels, shape, sink);
        }
        if self.format == ImageFormat::Tiff && format == PixelFormat::Cmyk8 {
            let pixels = tiled_tiff::decode_cmyk(&*self.source, expected)?;
            sink.reserve(shape)?;
            sink.write_rows(0, &pixels)?;
            return sink.commit();
        }
        if self.format == ImageFormat::Jpeg {
            let decoder = raster_decoder(&*self.source, self.format)?;
            check_dimensions(decoder.dimensions(), expected)?;
            if decoder.total_bytes().saturating_add(full_jpeg_rows(width))
                > self.jpeg_full_workspace
            {
                return Err(ProviderError::Corrupt(
                    "JPEG coding changed after open".into(),
                ));
            }
            sink.reserve(shape)?;
            return decode_jpeg_rows(decoder, width, sink);
        }
        let pixels = if self.format == ImageFormat::WebP {
            let (decoder, working) = webp_decoder(&*self.source, MAX_METADATA_BYTES)?;
            check_dimensions(decoder.dimensions(), expected)?;
            if working > self.description.peak_working_set {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
            sink.reserve(shape)?;
            decode_webp(decoder)?
        } else {
            let decoder = raster_decoder(&*self.source, self.format)?;
            check_dimensions(decoder.dimensions(), expected)?;
            sink.reserve(shape)?;
            DynamicImage::from_decoder(decoder)
                .map_err(image_error)?
                .into_rgba8()
        };
        sink.write_rows(0, pixels.as_raw())?;
        sink.commit()
    }
}

/// RGBA bytes per strip that full JPEG decodes expand into the sink.
const STRIP_BYTES: usize = 256 << 10;

/// The full JPEG decoder's per-MCU-row planes and upsampled rows, at most
/// four components of 32 rows of i16 samples in four buffers per column,
/// and the RGBA strip that carries decoded rows to the sink.
fn full_jpeg_rows(width: u32) -> u64 {
    1024 * (u64::from(width) + 31) + STRIP_BYTES as u64
}

/// Decodes a JPEG in its native sample layout and expands it to RGBA one
/// strip at a time, so no full-size RGBA copy coexists with the samples.
fn decode_jpeg_rows(
    decoder: Box<dyn ImageDecoder + '_>,
    width: u32,
    sink: &mut dyn FrameSink,
) -> Result<(), ProviderError> {
    let color = decoder.color_type();
    let expand: fn(&[u8]) -> [u8; 4] = match color {
        ColorType::L8 => |luma| [luma[0], luma[0], luma[0], 255],
        ColorType::Rgb8 => |rgb| [rgb[0], rgb[1], rgb[2], 255],
        _ => return Err(ProviderError::Unsupported),
    };
    let channels = usize::from(color.channel_count());
    let mut samples = vec![0; usize::try_from(decoder.total_bytes()).expect("JPEG fits memory")];
    decoder.read_image(&mut samples).map_err(image_error)?;
    let width = width as usize;
    let rows = (STRIP_BYTES / (width * 4)).max(1);
    let mut strip = Vec::with_capacity(rows * width * 4);
    for (index, chunk) in samples.chunks(rows * width * channels).enumerate() {
        strip.clear();
        strip.extend(chunk.chunks_exact(channels).flat_map(expand));
        let first = u32::try_from(index * rows).expect("JPEG rows fit u32");
        sink.write_rows(first, &strip)?;
    }
    sink.commit()
}

fn check_dimensions(actual: (u32, u32), expected: (u32, u32)) -> Result<(), ProviderError> {
    if actual != expected {
        return Err(ProviderError::Corrupt(
            "image dimensions changed after open".into(),
        ));
    }
    Ok(())
}

fn image_error(error: ImageError) -> ProviderError {
    match error {
        ImageError::Limits(_) => ProviderError::LimitExceeded(Limit::Memory),
        ImageError::Unsupported(_) => ProviderError::Unsupported,
        ImageError::IoError(error) => io_error(error),
        other => ProviderError::Corrupt(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_format_api::{FrameBuf, OutputContract};
    use std::io::Cursor;

    pub(super) struct Bytes(pub(super) Vec<u8>);

    impl ByteSource for Bytes {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let rest = self
                .0
                .get(usize::try_from(offset).unwrap()..)
                .unwrap_or_default();
            let read = buf.len().min(rest.len());
            buf[..read].copy_from_slice(&rest[..read]);
            Ok(read)
        }
    }

    #[test]
    fn jpeg_and_webp_claim_and_decode_stills_through_the_same_contract() {
        let mut provider = ImageProvider::default();
        assert_eq!(provider.info().media, [MediaClass::Still]);
        assert_eq!(
            provider.probe(b"garbage", None).unwrap(),
            ProbeResult::NOT_MINE
        );
        assert!(matches!(
            provider.open(Box::new(Bytes(vec![0]))),
            Err(ProviderError::Unsupported)
        ));
        for format in [ImageFormat::Jpeg, ImageFormat::WebP] {
            let raster = image::RgbImage::from_pixel(3, 2, image::Rgb([100, 100, 100]));
            let mut encoded = Cursor::new(Vec::new());
            raster.write_to(&mut encoded, format).unwrap();
            let source = encoded.into_inner();
            assert_eq!(
                provider.probe(&source, None).unwrap().media,
                MediaClass::Still
            );
            let mut session = provider.open(Box::new(Bytes(source))).unwrap();
            let description = session.describe().unwrap();
            assert_eq!((description.width, description.height), (3, 2));
            assert_eq!(description.alpha, AlphaMode::Opaque);
            assert_eq!(description.orientation, 0);
            let request = DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            };
            let contract =
                OutputContract::for_request(&description, request.index, request.target, 24)
                    .unwrap();
            let mut sink = FrameBuf::new(contract);
            assert_eq!(
                session.decode(
                    &DecodeRequest {
                        index: 1,
                        ..request
                    },
                    &mut sink
                ),
                Err(ProviderError::Unsupported)
            );
            session.decode(&request, &mut sink).unwrap();
            let frame = sink.finish().unwrap();
            assert_eq!(frame.pixels, [100, 100, 100, 255].repeat(6));
        }
    }

    #[test]
    fn first_frame_compositing_fits_the_working_set() {
        let pixels = 4096 * 4096;
        assert_eq!(
            webp_working_set((4096, 4096), true, 0, None, false),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        // An opaque still copies its three bytes a pixel into RGBA; one
        // with alpha is decoded as RGBA and kept.
        assert_eq!(
            webp_working_set((4096, 4096), false, 0, None, false),
            Ok(7 * pixels + WEBP_READING_BYTES)
        );
        assert_eq!(
            webp_working_set((4096, 4096), false, 0, None, true),
            Ok(4 * pixels + WEBP_READING_BYTES)
        );
        // An animation's first frame, its RGBA and the canvas.
        assert_eq!(
            webp_working_set((4096, 2048), true, 0, None, false),
            Ok(12 * pixels / 2 + WEBP_READING_BYTES)
        );
        // A small image holds most while the pre-scan reads beside the
        // decoder.
        assert_eq!(
            webp_working_set((1, 1), false, 77, None, true),
            Ok(WEBP_READING_BYTES + WEBP_SCAN_BYTES)
        );
    }

    #[test]
    fn lossy_stills_count_what_decoding_them_holds() {
        let keyframe = |size: (u32, u32), len| {
            Some(Keyframe {
                size,
                len,
                unbacked: 0,
            })
        };
        // A 16-megapixel photo decodes within its two RGBA buffers, but its
        // alpha, decoded beside the YUV planes, takes more than the limit.
        let photo = keyframe((4096, 4096), 3_000_000);
        assert_eq!(
            webp_working_set((4096, 4096), false, 0, photo, false),
            Ok(7 * 4096 * 4096 + WEBP_READING_BYTES)
        );
        assert_eq!(
            webp_working_set((4096, 4096), false, 0, photo, true),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        // 30 by 20 pixels: two macroblocks a side.
        let small = Keyframe {
            size: (30, 20),
            len: 1000,
            unbacked: 0,
        };
        assert_eq!(small.planes(), 4 * 384);
        assert_eq!(small.partitions(), 2000 + 1024);
        assert_eq!(
            small.decoding_bytes(),
            VP8_FIXED_BYTES + 30 + 2 * 46 + 4 * 384 + 45 * 4 + 2000 + 1024
        );
        // A partition of a power of two grows its vector once more.
        assert_eq!(keyframe((1, 1), 1024).unwrap().partitions(), 2048 + 2048);
        // A partition the payload cannot fill is held beside the payload.
        let starved = Keyframe {
            unbacked: 16 << 20,
            ..small
        };
        assert_eq!(starved.partitions(), 1000 + (16 << 20));
        // 300 by 200 pixels, which hold more than the pre-scan does.
        let large = Keyframe {
            size: (300, 200),
            len: 100_000,
            unbacked: 0,
        };
        let (pixels, rgba) = (300 * 200, 300 * 200 * 4);
        let decoding = large.decoding_bytes();
        for (alpha, animated, keyframe, buffers) in [
            (false, false, 3 * pixels + decoding, rgba + 3 * pixels),
            (
                true,
                false,
                (4 * pixels + decoding).max(9 * pixels + large.planes() + 77),
                rgba,
            ),
            (true, true, rgba + pixels + decoding, 3 * rgba),
        ] {
            assert_eq!(
                webp_working_set((300, 200), animated, 77, Some(large), alpha),
                Ok(WEBP_READING_BYTES + keyframe.max(buffers + 77))
            );
        }
    }

    #[test]
    fn untagged_tiff_has_unknown_orientation() {
        let mut data = Cursor::new(Vec::new());
        image::RgbImage::new(3, 2)
            .write_to(&mut data, ImageFormat::Tiff)
            .unwrap();
        let mut session = ImageProvider::default()
            .open(Box::new(Bytes(data.into_inner())))
            .unwrap();
        assert_eq!(session.describe().unwrap().orientation, 0);
    }

    #[test]
    fn webp_metadata_over_the_budget_is_rejected() {
        let mut encoded = Vec::new();
        let mut encoder = image_webp::WebPEncoder::new(&mut encoded);
        encoder.set_icc_profile(vec![0; MAX_METADATA_BYTES + 1]);
        encoder
            .encode(&[32, 64, 128], 1, 1, image_webp::ColorType::Rgb8)
            .unwrap();
        let result = ImageProvider::default().open(Box::new(Bytes(encoded)));
        assert!(matches!(
            result,
            Err(ProviderError::LimitExceeded(Limit::Memory))
        ));
    }

    #[test]
    fn lossy_webp_frames_must_match_the_budgeted_canvas() {
        // A generated flat 3 by 2 gray bitmap encoded as lossy WebP.
        let record = Bytes(b"RIFF\x24\0\0\0WEBPVP8 \x18\0\0\0\x30\x01\0\x9d\x01\x2a\x03\0\x02\0\0\xc0\x12\x25\xa4\0\x03\x70\0\xfe\xf1\xd3\x80\0".to_vec());
        assert_eq!(
            check_webp_frame(Cursor::new(&record.0), (3, 2), false),
            Ok(Some(Keyframe {
                size: (3, 2),
                len: 0x18,
                unbacked: 0
            }))
        );
        assert!(matches!(
            check_webp_frame(Cursor::new(&record.0), (2, 2), false),
            Err(ProviderError::Corrupt(_))
        ));
        let image = decode_webp(webp_decoder(&record, MAX_METADATA_BYTES).unwrap().0).unwrap();
        assert_eq!(image.dimensions(), (3, 2));
    }

    #[test]
    fn reader_preserves_bounded_icc_and_flags_oversized_icc_across_formats() {
        // Bounded ICC in WebP reader mode is preserved.
        let mut webp = Vec::new();
        let mut encoder = image_webp::WebPEncoder::new(&mut webp);
        encoder.set_icc_profile(vec![11; 256]);
        encoder
            .encode(&[32, 64, 128], 1, 1, image_webp::ColorType::Rgb8)
            .unwrap();
        let mut session = ImageProvider::reader().open(Box::new(Bytes(webp))).unwrap();
        let desc = session.describe().unwrap();
        assert_eq!(desc.icc_profile.as_deref(), Some(&[11u8; 256][..]));
        assert!(!desc.color.icc_oversized);
        assert_eq!(desc.color.model, ColorModel::Rgb);
        assert_eq!(desc.color.bit_depth, 8);

        // Oversized ICC in WebP reader mode is dropped safely with icc_oversized = true.
        let mut huge_webp = Vec::new();
        let mut encoder = image_webp::WebPEncoder::new(&mut huge_webp);
        encoder.set_icc_profile(vec![9; READER_MAX_ICC_PROFILE_BYTES + 1]);
        encoder
            .encode(&[32, 64, 128], 1, 1, image_webp::ColorType::Rgb8)
            .unwrap();
        let mut session = ImageProvider::reader()
            .open(Box::new(Bytes(huge_webp)))
            .unwrap();
        let desc = session.describe().unwrap();
        assert!(desc.icc_profile.is_none());
        assert!(desc.color.icc_oversized);

        // CMYK TIFF preserves raw Cmyk8 channels and optional embedded ICC.
        let mut cmyk_tiff = Cursor::new(Vec::new());
        {
            let mut encoder = tiff::encoder::TiffEncoder::new(&mut cmyk_tiff).unwrap();
            let mut img = encoder
                .new_image::<tiff::encoder::colortype::CMYK8>(2, 1)
                .unwrap();
            img.encoder()
                .write_tag(tiff::tags::Tag::IccProfile, &[3u8; 128][..])
                .unwrap();
            img.write_data(&[255, 0, 0, 0, 0, 255, 255, 64]).unwrap();
        }
        let mut session = ImageProvider::reader()
            .open(Box::new(Bytes(cmyk_tiff.into_inner())))
            .unwrap();
        let desc = session.describe().unwrap();
        assert_eq!(desc.format, PixelFormat::Cmyk8);
        assert_eq!(desc.alpha, AlphaMode::Opaque);
        assert_eq!(desc.color.model, ColorModel::Cmyk);
        assert_eq!(desc.color.bit_depth, 8);
        assert_eq!(desc.icc_profile.as_deref(), Some(&[3u8; 128][..]));
        let contract = OutputContract::for_request(&desc, 0, DecodeTarget::Full, 16).unwrap();
        let mut sink = FrameBuf::new(contract);
        session
            .decode(
                &DecodeRequest {
                    index: 0,
                    target: DecodeTarget::Full,
                },
                &mut sink,
            )
            .unwrap();
        assert_eq!(
            sink.finish().unwrap().pixels,
            [255, 0, 0, 0, 0, 255, 255, 64]
        );
    }

    #[test]
    fn cmyka_tiff_is_rejected_without_mismatched_pixel_format() {
        // Minimal 1x1 8-bit CMYKA little-endian TIFF: PhotometricInterpretation=5 (CMYK),
        // SamplesPerPixel=5, BitsPerSample=[8,8,8,8,8], ExtraSamples=2 (unassociated alpha).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II\x2a\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD offset = 8
        let entries: &[(u16, u16, u32, u32)] = &[
            (256, 4, 1, 1),   // ImageWidth = 1
            (257, 4, 1, 1),   // ImageLength = 1
            (258, 3, 5, 134), // BitsPerSample = 5 x SHORT @ 134
            (259, 3, 1, 1),   // Compression = None
            (262, 3, 1, 5),   // PhotometricInterpretation = Separated (CMYK)
            (273, 4, 1, 144), // StripOffsets = 144
            (277, 3, 1, 5),   // SamplesPerPixel = 5
            (278, 4, 1, 1),   // RowsPerStrip = 1
            (279, 4, 1, 5),   // StripByteCounts = 5
            (338, 3, 1, 2),   // ExtraSamples = UnassociatedAlpha
        ];
        tiff.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
        for &(tag, ty, count, val) in entries {
            tiff.extend_from_slice(&tag.to_le_bytes());
            tiff.extend_from_slice(&ty.to_le_bytes());
            tiff.extend_from_slice(&count.to_le_bytes());
            tiff.extend_from_slice(&val.to_le_bytes());
        }
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
        assert_eq!(tiff.len(), 134);
        for _ in 0..5 {
            tiff.extend_from_slice(&8u16.to_le_bytes());
        }
        assert_eq!(tiff.len(), 144);
        tiff.extend_from_slice(&[255, 0, 0, 0, 128]); // 1 CMYKA pixel

        let result = ImageProvider::default().open(Box::new(Bytes(tiff)));
        assert_eq!(result.err(), Some(ProviderError::Unsupported));
    }

    /// Builds a minimal valid 8x8 4-component baseline CMYK JPEG (Adobe APP14 transform=0).
    fn minimal_cmyk_jpeg() -> Vec<u8> {
        let mut out = Vec::new();
        // SOI
        out.extend_from_slice(&[0xff, 0xd8]);
        // APP14 Adobe (length=14, "Adobe", ver=100, flags0=0, flags1=0, transform=0 CMYK)
        out.extend_from_slice(&[
            0xff, 0xee, 0x00, 0x0e, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ]);
        // DQT table 0: all 1s
        out.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        out.extend_from_slice(&[1u8; 64]);
        // SOF0: 8-bit, 8x8, 4 components (1..=4), 1x1 sampling, qt 0
        out.extend_from_slice(&[
            0xff, 0xc0, 0x00, 0x14, 0x08, 0x00, 0x08, 0x00, 0x08, 0x04, 1, 0x11, 0, 2, 0x11, 0, 3,
            0x11, 0, 4, 0x11, 0,
        ]);
        // DHT DC table 0: 1 symbol of length 1 -> symbol 0 (zero DC diff)
        out.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        ]);
        // DHT AC table 0: 1 symbol of length 1 -> symbol 0x00 (EOB)
        out.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        ]);
        // SOS: 4 components, DC=0/AC=0, Ss=0, Se=63, Ah/Al=0
        out.extend_from_slice(&[
            0xff, 0xda, 0x00, 0x0e, 0x04, 1, 0x00, 2, 0x00, 3, 0x00, 4, 0x00, 0x00, 0x3f, 0x00,
        ]);
        // 4 blocks x (DC=0 bit 0, AC=EOB bit 0) = 8 zero bits -> 0x00
        out.push(0x00);
        // EOI
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    }

    #[test]
    fn cmyk_jpeg_decodes_full_and_scaled_as_cmyk8() {
        let jpeg = minimal_cmyk_jpeg();
        let mut session = ImageProvider::default()
            .open(Box::new(Bytes(jpeg)))
            .unwrap();
        let desc = session.describe().unwrap();
        assert_eq!((desc.width, desc.height), (8, 8));
        assert_eq!(desc.format, PixelFormat::Cmyk8);
        assert_eq!(desc.alpha, AlphaMode::Opaque);
        assert_eq!(desc.color.model, ColorModel::Cmyk);
        assert!(desc.modes.full && desc.modes.scaled);

        // Full CMYK8 decode path (`scaled_jpeg::decode_full_cmyk`).
        let full_contract =
            OutputContract::for_request(&desc, 0, DecodeTarget::Full, 8 * 8 * 4).unwrap();
        let mut full_sink = FrameBuf::new(full_contract);
        session
            .decode(
                &DecodeRequest {
                    index: 0,
                    target: DecodeTarget::Full,
                },
                &mut full_sink,
            )
            .unwrap();
        let full = full_sink.finish().unwrap();
        assert_eq!(full.shape.format, PixelFormat::Cmyk8);
        assert_eq!(full.pixels.len(), 8 * 8 * 4);

        // Scaled CMYK8 decode path (`scaled_jpeg::decode`).
        let scaled_contract =
            OutputContract::for_request(&desc, 0, DecodeTarget::Scaled(4), 4 * 4 * 4).unwrap();
        let mut scaled_sink = FrameBuf::new(scaled_contract);
        session
            .decode(
                &DecodeRequest {
                    index: 0,
                    target: DecodeTarget::Scaled(4),
                },
                &mut scaled_sink,
            )
            .unwrap();
        let scaled = scaled_sink.finish().unwrap();
        assert_eq!(scaled.shape.format, PixelFormat::Cmyk8);
        assert_eq!((scaled.shape.width, scaled.shape.height), (4, 4));
    }

    #[test]
    fn tiff_color_models_cmyk16_and_oversized_icc_are_preserved_and_bounded() {
        // 1. Grayscale, GrayA, and RGBA TIFF metadata preservation.
        let mut gray_buf = Cursor::new(Vec::new());
        {
            let mut enc = tiff::encoder::TiffEncoder::new(&mut gray_buf).unwrap();
            enc.write_image::<tiff::encoder::colortype::Gray8>(2, 1, &[10, 200])
                .unwrap();
        }
        let gray_desc = ImageProvider::default()
            .open(Box::new(Bytes(gray_buf.into_inner())))
            .unwrap()
            .describe()
            .unwrap();
        assert_eq!(gray_desc.color.model, ColorModel::Gray);
        assert_eq!(gray_desc.alpha, AlphaMode::Opaque);

        let mut rgba_buf = Cursor::new(Vec::new());
        {
            let mut enc = tiff::encoder::TiffEncoder::new(&mut rgba_buf).unwrap();
            enc.write_image::<tiff::encoder::colortype::RGBA8>(1, 1, &[1, 2, 3, 128])
                .unwrap();
        }
        let rgba_desc = ImageProvider::default()
            .open(Box::new(Bytes(rgba_buf.into_inner())))
            .unwrap()
            .describe()
            .unwrap();
        assert_eq!(rgba_desc.color.model, ColorModel::Rgb);
        assert_eq!(rgba_desc.alpha, AlphaMode::Straight);

        // 2. 16-bit CMYK TIFF decodes down to 8-bit Cmyk8 (`DecodingResult::U16`).
        let mut cmyk16_buf = Cursor::new(Vec::new());
        {
            let mut enc = tiff::encoder::TiffEncoder::new(&mut cmyk16_buf).unwrap();
            enc.write_image::<tiff::encoder::colortype::CMYK16>(
                1,
                1,
                &[0xffff, 0x8000, 0x0000, 0x4000],
            )
            .unwrap();
        }
        let mut cmyk16_session = ImageProvider::default()
            .open(Box::new(Bytes(cmyk16_buf.into_inner())))
            .unwrap();
        let cmyk16_desc = cmyk16_session.describe().unwrap();
        assert_eq!(cmyk16_desc.format, PixelFormat::Cmyk8);
        assert_eq!(cmyk16_desc.color.model, ColorModel::Cmyk);
        assert_eq!(cmyk16_desc.color.bit_depth, 16);
        let contract = OutputContract::for_request(&cmyk16_desc, 0, DecodeTarget::Full, 4).unwrap();
        let mut sink = FrameBuf::new(contract);
        cmyk16_session
            .decode(
                &DecodeRequest {
                    index: 0,
                    target: DecodeTarget::Full,
                },
                &mut sink,
            )
            .unwrap();
        assert_eq!(sink.finish().unwrap().pixels, [255, 128, 0, 64]);

        // 3. Oversized (> 4 MiB TIFF decoder buffer limit) ICC tag sets icc_oversized = true
        //    without failing open (`tiled_tiff::profile` LimitExceeded(Memory) branch).
        let mut huge_icc_tiff = Cursor::new(Vec::new());
        {
            let mut enc = tiff::encoder::TiffEncoder::new(&mut huge_icc_tiff).unwrap();
            let mut img = enc
                .new_image::<tiff::encoder::colortype::RGB8>(1, 1)
                .unwrap();
            img.encoder()
                .write_tag(tiff::tags::Tag::IccProfile, &vec![5u8; (4 << 20) + 16][..])
                .unwrap();
            img.write_data(&[10, 20, 30]).unwrap();
        }
        let huge_desc = ImageProvider::reader()
            .open(Box::new(Bytes(huge_icc_tiff.into_inner())))
            .unwrap()
            .describe()
            .unwrap();
        assert!(huge_desc.icc_profile.is_none());
        assert!(huge_desc.color.icc_oversized);

        // 4. Direct check of `color_from_extended` for CMYK and Gray types.
        assert_eq!(
            color_from_extended(ExtendedColorType::Cmyk8),
            (ColorModel::Cmyk, 8)
        );
        assert_eq!(
            color_from_extended(ExtendedColorType::La16),
            (ColorModel::Gray, 16)
        );
    }

    #[test]
    fn full_jpeg_rejects_coding_growth_after_open() {
        use oxiarc_jpeg::{EncodeOptions, InputColor, Subsampling, encode_to_vec_with_options};
        use std::sync::{Arc, Mutex};

        struct Swapping(Arc<Mutex<Vec<u8>>>);

        impl ByteSource for Swapping {
            fn len(&self) -> Option<u64> {
                Some(self.0.lock().unwrap().len() as u64)
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
                let guard = self.0.lock().unwrap();
                let rest = guard
                    .get(usize::try_from(offset).unwrap()..)
                    .unwrap_or_default();
                let read = buf.len().min(rest.len());
                buf[..read].copy_from_slice(&rest[..read]);
                Ok(read)
            }
        }

        let options = EncodeOptions {
            subsampling: Subsampling::S444,
            ..EncodeOptions::default()
        };
        let luma =
            encode_to_vec_with_options(&[64; 16 * 16], 16, 16, InputColor::Luma, &options).unwrap();
        let rgb = encode_to_vec_with_options(&[64; 16 * 16 * 3], 16, 16, InputColor::Rgb, &options)
            .unwrap();
        let shared = Arc::new(Mutex::new(luma));
        let mut session = ImageProvider::reader()
            .open(Box::new(Swapping(Arc::clone(&shared))))
            .unwrap();
        let description = session.describe().unwrap();
        let target = DecodeTarget::Full;
        let contract = OutputContract::for_request(&description, 0, target, 16 * 16 * 4).unwrap();
        let mut sink = FrameBuf::new(contract);
        *shared.lock().unwrap() = rgb;
        assert_eq!(
            session.decode(&DecodeRequest { index: 0, target }, &mut sink),
            Err(ProviderError::Corrupt(
                "JPEG coding changed after open".into()
            ))
        );
    }

    #[test]
    fn lossy_frames_declaring_partitions_past_their_payload_count_them() {
        use crate::vp8::tests::writer::declaring;
        let still = |payload: &[u8]| {
            let mut chunk = b"VP8 ".to_vec();
            chunk.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
            chunk.extend(payload);
            if payload.len() % 2 == 1 {
                chunk.push(0);
            }
            let mut riff = b"RIFF".to_vec();
            riff.extend(u32::try_from(chunk.len() + 4).unwrap().to_le_bytes());
            riff.extend(b"WEBP");
            riff.extend(chunk);
            riff
        };
        let unbacked = |payload: &[u8]| {
            check_webp_frame(Cursor::new(still(payload)), (16, 16), false)
                .unwrap()
                .unwrap()
                .unbacked
        };
        // image-webp allocates seven partitions' worth of a 16 MiB size
        // one at a time, failing at the first.
        assert_eq!(unbacked(&declaring(16, 16, &[0xff_ffff; 7], 4)), 16 << 20);
        assert_eq!(unbacked(&declaring(16, 16, &[2, 2, 2], 6)), 0);
        // A payload whose sizes run past its end allocates none of them.
        let cut = declaring(16, 16, &[0xff_ffff; 7], 0);
        assert_eq!(unbacked(&cut[..cut.len() - 2]), 0);
    }

    /// A little-endian TIFF of one uncompressed strip of `samples` 16-bit
    /// channels, all zero past its directory, which alone is resident.
    struct ZeroStrip {
        head: Vec<u8>,
        len: u64,
    }

    impl ZeroStrip {
        fn new(width: u32, height: u32, samples: u16) -> Self {
            Self::with_tags(width, height, samples, &[])
        }

        /// With these one-value SHORT tags added or replacing its own.
        fn with_tags(width: u32, height: u32, samples: u16, tags: &[(u16, u32)]) -> Self {
            let bytes = u64::from(width) * u64::from(height) * u64::from(samples) * 2;
            let mut entries = vec![
                (256_u16, 4_u16, 1, width),
                (257, 4, 1, height),
                (258, 3, u32::from(samples), 16),
                (259, 3, 1, 1),
                (262, 3, 1, if samples < 3 { 1 } else { 2 }),
                (273, 4, 1, 0),
                (277, 3, 1, u32::from(samples)),
                (278, 4, 1, height),
                (279, 4, 1, u32::try_from(bytes).unwrap()),
            ];
            if samples == 4 {
                entries.push((338, 3, 1, 2));
            }
            for &(tag, value) in tags {
                entries.retain(|entry| entry.0 != tag);
                entries.push((tag, 3, 1, value));
            }
            entries.sort_by_key(|entry| entry.0);
            let bits = 8 + 2 + 12 * u32::try_from(entries.len()).unwrap() + 4;
            let data = bits + 2 * u32::from(samples);
            for entry in &mut entries {
                match entry.0 {
                    273 => entry.3 = data,
                    258 if samples > 2 => entry.3 = bits,
                    _ => {}
                }
            }
            let mut head = b"II\x2a\0\x08\0\0\0".to_vec();
            head.extend(u16::try_from(entries.len()).unwrap().to_le_bytes());
            for (tag, kind, count, value) in entries {
                head.extend(tag.to_le_bytes());
                head.extend(kind.to_le_bytes());
                head.extend(count.to_le_bytes());
                head.extend(value.to_le_bytes());
            }
            head.extend([0; 4]);
            for _ in 0..samples {
                head.extend(16_u16.to_le_bytes());
            }
            Self {
                len: u64::from(data) + bytes,
                head,
            }
        }
    }

    impl ByteSource for ZeroStrip {
        fn len(&self) -> Option<u64> {
            Some(self.len)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let read = usize::try_from(self.len.saturating_sub(offset))
                .unwrap_or(usize::MAX)
                .min(buf.len());
            buf[..read].fill(0);
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if let Some(head) = self.head.get(start..) {
                let count = head.len().min(read);
                buf[..count].copy_from_slice(&head[..count]);
            }
            Ok(read)
        }
    }

    #[test]
    fn a_16_bit_tiff_counts_its_native_samples_not_rgba8() {
        // 128 MiB of native RGBA16, twice the 8-bit frame of the same size.
        let mut session = ImageProvider::reader()
            .open(Box::new(ZeroStrip::new(4096, 4096, 4)))
            .unwrap();
        let description = session.describe().unwrap();
        assert_eq!(description.format, PixelFormat::Rgba16);
        assert_eq!(description.alpha, AlphaMode::Straight);
        assert_eq!(
            description.peak_working_set,
            (128 << 20) + STRIP_BYTES as u64 + TIFF_DECODER_BYTES
        );
        // 16 Mi pixels is the frame limit in any format.
        assert!(matches!(
            ImageProvider::reader().open(Box::new(ZeroStrip::new(4097, 4096, 4))),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        ));
        // A zero gray strip, read through the whole decode.
        let mut session = ImageProvider::reader()
            .open(Box::new(ZeroStrip::new(300, 2, 1)))
            .unwrap();
        let description = session.describe().unwrap();
        assert_eq!(
            (description.color.model, description.alpha),
            (ColorModel::Gray, AlphaMode::Opaque)
        );
        let target = DecodeTarget::Full;
        let contract = OutputContract::for_request(&description, 0, target, 300 * 2 * 8).unwrap();
        let mut sink = FrameBuf::new(contract);
        session
            .decode(&DecodeRequest { index: 0, target }, &mut sink)
            .unwrap();
        assert_eq!(
            sink.finish().unwrap().pixels,
            [0, 0, 0, 0, 0, 0, 255, 255].repeat(600)
        );
    }

    #[test]
    fn sixteen_bit_strip_tiffs_decode_to_rgba16_with_every_level() {
        use tiff::encoder::{Compression, Predictor, TiffEncoder, colortype};

        let (width, height) = (61_u32, 37_u32);
        // Neighbours differ below the top byte, so 8 bits would merge them.
        let level = |x: u32, y: u32, channel: u32| {
            u16::try_from((x * 1031 + y * 257 + channel * 4099) % 65_536).unwrap()
        };
        let samples = |channels: u32| -> Vec<u16> {
            (0..height)
                .flat_map(|y| (0..width).flat_map(move |x| (0..channels).map(move |c| (x, y, c))))
                .map(|(x, y, c)| level(x, y, c))
                .collect()
        };
        for (channels, packed) in [(1, false), (3, false), (4, false), (3, true)] {
            let mut file = Cursor::new(Vec::new());
            let mut encoder = TiffEncoder::new(&mut file).unwrap();
            if packed {
                encoder = encoder
                    .with_compression(Compression::Packbits)
                    .with_predictor(Predictor::Horizontal);
            }
            let data = samples(channels);
            match channels {
                1 => encoder.write_image::<colortype::Gray16>(width, height, &data),
                3 => encoder.write_image::<colortype::RGB16>(width, height, &data),
                _ => encoder.write_image::<colortype::RGBA16>(width, height, &data),
            }
            .unwrap();
            let mut session = ImageProvider::reader()
                .open(Box::new(Bytes(file.into_inner())))
                .unwrap();
            let description = session.describe().unwrap();
            assert_eq!(description.format, PixelFormat::Rgba16, "{channels}");
            assert_eq!(description.color.bit_depth, 16);
            assert_eq!(
                description.alpha,
                if channels == 4 {
                    AlphaMode::Straight
                } else {
                    AlphaMode::Opaque
                }
            );
            let target = DecodeTarget::Full;
            let contract = OutputContract::for_request(&description, 0, target, 1 << 20).unwrap();
            let mut sink = FrameBuf::new(contract);
            session
                .decode(&DecodeRequest { index: 0, target }, &mut sink)
                .unwrap();
            let frame = sink.finish().unwrap();
            assert_eq!(frame.shape.format, PixelFormat::Rgba16);
            let expected: Vec<u8> = (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .flat_map(|(x, y)| match channels {
                    1 => [level(x, y, 0); 3]
                        .into_iter()
                        .chain([u16::MAX])
                        .collect::<Vec<_>>(),
                    3 => vec![level(x, y, 0), level(x, y, 1), level(x, y, 2), u16::MAX],
                    _ => (0..4).map(|c| level(x, y, c)).collect(),
                })
                .flat_map(u16::to_le_bytes)
                .collect();
            assert!(
                frame.pixels == expected,
                "{channels} channels, packed {packed}"
            );
        }
    }

    /// A source whose bytes a test replaces after the provider opened it.
    pub(super) struct Replaced(pub(super) std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl ByteSource for Replaced {
        fn len(&self) -> Option<u64> {
            Bytes(self.0.lock().unwrap().clone()).len()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            Bytes(self.0.lock().unwrap().clone()).read_at(offset, buf)
        }
    }

    #[test]
    fn only_unsigned_16_bit_tiffs_in_streaming_codecs_take_rgba16() {
        // Signed samples, and JPEG strips, whose decoder sizes its output
        // from its own header, keep the 8-bit paths.
        for tags in [[(339, 2)], [(259, 7)]] {
            let opened = ImageProvider::reader()
                .open(Box::new(ZeroStrip::with_tags(16, 16, 3, &tags)))
                .and_then(|mut session| session.describe());
            assert!(
                !matches!(
                    opened,
                    Ok(Description {
                        format: PixelFormat::Rgba16,
                        ..
                    })
                ),
                "{tags:?}"
            );
        }
        // LZW is decoded a strip at a time like the rest.
        let mut session = ImageProvider::reader()
            .open(Box::new(ZeroStrip::with_tags(16, 16, 3, &[(259, 5)])))
            .unwrap();
        assert_eq!(session.describe().unwrap().format, PixelFormat::Rgba16);
    }

    #[test]
    fn a_16_bit_tiff_whose_channels_changed_after_open_is_refused() {
        use tiff::encoder::{TiffEncoder, colortype};

        let encode = |alpha: bool| {
            let mut file = Cursor::new(Vec::new());
            let mut encoder = TiffEncoder::new(&mut file).unwrap();
            if alpha {
                encoder.write_image::<colortype::RGBA16>(4, 3, &[7; 48])
            } else {
                encoder.write_image::<colortype::RGB16>(4, 3, &[7; 36])
            }
            .unwrap();
            file.into_inner()
        };
        let shared = std::sync::Arc::new(std::sync::Mutex::new(encode(false)));
        let mut session = ImageProvider::reader()
            .open(Box::new(Replaced(std::sync::Arc::clone(&shared))))
            .unwrap();
        let description = session.describe().unwrap();
        // An opaque page would gain the alpha of the file that replaced it.
        *shared.lock().unwrap() = encode(true);
        let target = DecodeTarget::Full;
        let contract = OutputContract::for_request(&description, 0, target, 1 << 10).unwrap();
        let mut sink = FrameBuf::new(contract);
        assert!(matches!(
            session.decode(&DecodeRequest { index: 0, target }, &mut sink),
            Err(ProviderError::Corrupt(_))
        ));
    }
}
