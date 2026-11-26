//! Built-in standard raster stills over the format provider contract.

mod ico;
mod scaled_jpeg;
mod tiled_tiff;

use std::io::{Read as _, Seek as _, SeekFrom};

use image::metadata::Orientation;
use image::{ColorType, DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits};
use image_webp::{DecodingError as WebpError, WebPDecoder};
use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, DecodeModes, DecodeRequest, DecodeTarget, Description,
    FormatProvider, FrameShape, FrameSink, Limit, MediaClass, PixelFormat, ProbeResult,
    ProviderError, ProviderInfo, ReadError, Session, SourceReader,
};

const CHUNK: u32 = 64 << 10;
const MAX_DECODE_BYTES: u64 = 64 << 20;
const MAX_METADATA_BYTES: usize = 1 << 20;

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
                version: env!("CARGO_PKG_VERSION").into(),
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

    /// Builds the still reader provider without copying unused ICC metadata.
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
                let profile = if self.reader {
                    None
                } else {
                    decoder.icc_profile().map_err(image_error)?
                };
                let has_alpha = decoder.color_type().has_alpha();
                let native = decoder.total_bytes();
                drop(decoder);
                jpeg = scaled_jpeg::ScaledJpeg::probe(&*source, size);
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
                let mut description = describe(
                    size,
                    peak.max(if full { jpeg_full_workspace } else { 0 }),
                    has_alpha,
                    orientation,
                    profile,
                );
                description.modes.full = full;
                description.modes.scaled = scaled;
                description
            }
            ImageFormat::WebP => {
                let mut decoder = webp_decoder(&*source, MAX_METADATA_BYTES)?;
                let dimensions = decoder.dimensions();
                let working = webp_working_set(dimensions, decoder.is_animated())?;
                let orientation = orientation(decoder.exif_metadata().map_err(webp_error)?);
                let profile = if self.reader {
                    None
                } else {
                    decoder.icc_profile().map_err(webp_error)?
                };
                describe(
                    dimensions,
                    working,
                    decoder.has_alpha(),
                    orientation,
                    profile,
                )
            }
            _ => {
                let mut decoder = raster_decoder(&*source, format)?;
                let dimensions = decoder.dimensions();
                let bytes = rgba_bytes(dimensions)?.max(decoder.total_bytes());
                let (orientation, profile) = if format == ImageFormat::Tiff {
                    let mut tiff = tiled_tiff::decoder(&*source)?;
                    (
                        tiled_tiff::orientation(&mut tiff)?,
                        tiled_tiff::profile(&mut tiff, self.reader)?,
                    )
                } else {
                    let profile = if self.reader {
                        None
                    } else {
                        decoder.icc_profile().map_err(image_error)?
                    };
                    (
                        orientation(decoder.exif_metadata().map_err(image_error)?),
                        profile,
                    )
                };
                describe(
                    dimensions,
                    bytes * 2
                        // Up to 16,384 stored samples per row, 64 channels
                        // and eight bytes per sample in the TIFF fallback.
                        + if format == ImageFormat::Tiff { 8 << 20 } else { 0 }
                        + if format == ImageFormat::Ico {
                            source
                                .len()
                                .unwrap_or(u64::MAX)
                                .min(u64::from(ico::MAX_ENTRY_BYTES))
                                + MAX_METADATA_BYTES as u64
                        } else {
                            0
                        },
                    decoder.color_type().has_alpha(),
                    orientation,
                    profile,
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
        }))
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

fn describe(
    (width, height): (u32, u32),
    peak_working_set: u64,
    has_alpha: bool,
    orientation: u8,
    icc_profile: Option<Vec<u8>>,
) -> Description {
    Description {
        width,
        height,
        format: PixelFormat::Rgba8,
        alpha: if has_alpha {
            AlphaMode::Straight
        } else {
            AlphaMode::Opaque
        },
        frames: Vec::new(),
        page_count: 0,
        orientation,
        icc_profile,
        modes: DecodeModes {
            full: true,
            ..DecodeModes::default()
        },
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

fn webp_working_set(dimensions: (u32, u32), animated: bool) -> Result<u64, ProviderError> {
    // The animated decoder also holds a compositing canvas and decoded subframe.
    let bytes = rgba_bytes(dimensions)? * if animated { 4 } else { 2 };
    if bytes > 128 << 20 {
        return Err(ProviderError::LimitExceeded(Limit::Memory));
    }
    Ok(bytes)
}

fn webp_decoder(
    source: &dyn ByteSource,
    limit: usize,
) -> Result<WebPDecoder<SourceReader<'_>>, ProviderError> {
    let mut decoder = WebPDecoder::new(SourceReader::new(source, CHUNK)).map_err(webp_error)?;
    // image's ImageDecoder limits constrain dimensions only for WebP.
    // Set the codec's limit before asking it to allocate any metadata.
    decoder.set_memory_limit(limit);
    webp_working_set(decoder.dimensions(), decoder.is_animated())?;
    if decoder.is_animated() || decoder.is_lossy() {
        check_webp_frame(source, decoder.dimensions(), decoder.is_animated())?;
    }
    Ok(decoder)
}

/// The codec allocates the VP8 planes from the frame header before it checks
/// that the frame agrees with the RIFF canvas used for the output budget.
fn check_webp_frame(
    source: &dyn ByteSource,
    canvas: (u32, u32),
    animated: bool,
) -> Result<(), ProviderError> {
    let mut input = SourceReader::new(source, CHUNK);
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
        let size = u64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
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
            return Ok(());
        }
        if (!animated || inside_frame) && &chunk[..4] == b"VP8 " {
            let mut header = [0; 10];
            if size < header.len() as u64 {
                return Err(ProviderError::Truncated);
            }
            input.read_exact(&mut header).map_err(io_error)?;
            let extent = |at| u32::from(u16::from_le_bytes([header[at], header[at + 1]]) & 0x3fff);
            return if (extent(6), extent(8)) == expected {
                Ok(())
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
            let decoder = webp_decoder(&*self.source, MAX_METADATA_BYTES)?;
            check_dimensions(decoder.dimensions(), expected)?;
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
        assert_eq!(
            webp_working_set((4096, 4096), true),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        assert_eq!(webp_working_set((4096, 4096), false), Ok(128 << 20));
        assert_eq!(webp_working_set((4096, 2048), true), Ok(128 << 20));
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
        assert_eq!(check_webp_frame(&record, (3, 2), false), Ok(()));
        assert!(matches!(
            check_webp_frame(&record, (2, 2), false),
            Err(ProviderError::Corrupt(_))
        ));
        let image = decode_webp(webp_decoder(&record, MAX_METADATA_BYTES).unwrap()).unwrap();
        assert_eq!(image.dimensions(), (3, 2));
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
}
