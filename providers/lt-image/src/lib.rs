//! Built-in JPEG and WebP stills over the format provider contract.

use std::io::{Read as _, Seek as _, SeekFrom};

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits};
use image_webp::{DecodingError as WebpError, WebPDecoder};
use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, DecodeModes, DecodeRequest, DecodeTarget, Description,
    FormatProvider, FrameShape, FrameSink, Limit, MediaClass, PixelFormat, ProbeResult,
    ProviderError, ProviderInfo, Session, SourceReader,
};

const CHUNK: u32 = 64 << 10;
const MAX_DECODE_BYTES: u64 = 64 << 20;
const MAX_METADATA_BYTES: usize = 1 << 20;

/// The built-in JPEG and WebP decoder.
pub struct ImageProvider(ProviderInfo);

impl Default for ImageProvider {
    fn default() -> Self {
        Self(ProviderInfo {
            id: "org.leafturn.image".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            media: vec![MediaClass::Still],
            extensions: vec!["jpg".into(), "jpeg".into(), "webp".into()],
        })
    }
}

fn format(head: &[u8]) -> Option<ImageFormat> {
    match image::guess_format(head).ok()? {
        format @ (ImageFormat::Jpeg | ImageFormat::WebP) => Some(format),
        _ => None,
    }
}

impl FormatProvider for ImageProvider {
    fn info(&self) -> &ProviderInfo {
        &self.0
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

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let mut head = [0; 16];
        let read = source.read_at(0, &mut head)?;
        let format = format(&head[..read]).ok_or(ProviderError::Unsupported)?;
        let description = match format {
            ImageFormat::Jpeg => {
                let mut decoder = jpeg_decoder(&*source)?;
                let dimensions = decoder.dimensions();
                let bytes = rgba_bytes(dimensions)?;
                let orientation = orientation(decoder.exif_metadata().map_err(image_error)?);
                let profile = decoder.icc_profile().map_err(image_error)?;
                describe(
                    dimensions,
                    bytes,
                    decoder.color_type().has_alpha(),
                    orientation,
                    profile,
                )
            }
            ImageFormat::WebP => {
                let mut decoder = webp_decoder(&*source, MAX_METADATA_BYTES)?;
                let dimensions = decoder.dimensions();
                let bytes = rgba_bytes(dimensions)?;
                let orientation = orientation(decoder.exif_metadata().map_err(webp_error)?);
                let profile = decoder.icc_profile().map_err(webp_error)?;
                describe(dimensions, bytes, decoder.has_alpha(), orientation, profile)
            }
            _ => return Err(ProviderError::Unsupported),
        };
        Ok(Box::new(ImageSession {
            source,
            format,
            description,
        }))
    }
}

fn rgba_bytes((width, height): (u32, u32)) -> Result<u64, ProviderError> {
    let bytes = (u64::from(width) * u64::from(height)).saturating_mul(4);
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
    bytes: u64,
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
        peak_working_set: bytes * 2,
    }
}

fn jpeg_decoder(source: &dyn ByteSource) -> Result<impl ImageDecoder + '_, ProviderError> {
    let mut reader = ImageReader::with_format(SourceReader::new(source, CHUNK), ImageFormat::Jpeg);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    reader.into_decoder().map_err(image_error)
}

fn webp_decoder(
    source: &dyn ByteSource,
    limit: usize,
) -> Result<WebPDecoder<SourceReader<'_>>, ProviderError> {
    let mut decoder = WebPDecoder::new(SourceReader::new(source, CHUNK)).map_err(webp_error)?;
    // image's ImageDecoder limits constrain dimensions only for WebP.
    // Set the codec's limit before asking it to allocate any metadata.
    decoder.set_memory_limit(limit);
    if decoder.is_animated() {
        return Err(ProviderError::Unsupported);
    }
    if decoder.is_lossy() {
        check_lossy_frame(source, decoder.dimensions())?;
    }
    Ok(decoder)
}

/// The codec allocates the VP8 planes from the frame header before it checks
/// that the frame agrees with the RIFF canvas used for the output budget.
fn check_lossy_frame(source: &dyn ByteSource, canvas: (u32, u32)) -> Result<(), ProviderError> {
    let mut input = SourceReader::new(source, CHUNK);
    let mut riff = [0; 12];
    input.read_exact(&mut riff).map_err(io_error)?;
    let end = 8 + u64::from(u32::from_le_bytes(riff[4..8].try_into().unwrap()));
    let mut position = 12;
    while position + 8 <= end {
        let mut chunk = [0; 8];
        input.read_exact(&mut chunk).map_err(io_error)?;
        let size = u64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
        position += 8 + size.next_multiple_of(2);
        if position > end {
            return Err(ProviderError::Truncated);
        }
        if &chunk[..4] == b"VP8 " {
            let mut header = [0; 10];
            if size < header.len() as u64 {
                return Err(ProviderError::Truncated);
            }
            input.read_exact(&mut header).map_err(io_error)?;
            let extent = |at| u32::from(u16::from_le_bytes([header[at], header[at + 1]]) & 0x3fff);
            return if (extent(6), extent(8)) == canvas {
                Ok(())
            } else {
                Err(ProviderError::Corrupt(
                    "WebP frame and canvas dimensions differ".into(),
                ))
            };
        }
        input.seek(SeekFrom::Start(position)).map_err(io_error)?;
    }
    Err(ProviderError::Corrupt("WebP has no VP8 frame".into()))
}

fn io_error(error: std::io::Error) -> ProviderError {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        ProviderError::Truncated
    } else {
        ProviderError::Corrupt(error.to_string())
    }
}

fn decode_webp(source: &dyn ByteSource) -> Result<image::RgbaImage, ProviderError> {
    let mut decoder = webp_decoder(
        source,
        usize::try_from(MAX_DECODE_BYTES).expect("64 MiB fits usize"),
    )?;
    let (width, height) = decoder.dimensions();
    rgba_bytes((width, height))?;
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
}

impl Session for ImageSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if request.index != 0 || request.target != DecodeTarget::Full {
            return Err(ProviderError::Unsupported);
        }
        let Description {
            width,
            height,
            format,
            alpha,
            ..
        } = self.description;
        sink.reserve(FrameShape {
            width,
            height,
            format,
            alpha,
        })?;
        let pixels = match self.format {
            ImageFormat::Jpeg => DynamicImage::from_decoder(jpeg_decoder(&*self.source)?)
                .map_err(image_error)?
                .into_rgba8(),
            ImageFormat::WebP => decode_webp(&*self.source)?,
            _ => return Err(ProviderError::Unsupported),
        };
        sink.write_rows(0, pixels.as_raw())?;
        sink.commit()
    }
}

fn image_error(error: ImageError) -> ProviderError {
    match error {
        ImageError::Limits(_) => ProviderError::LimitExceeded(Limit::Memory),
        ImageError::Unsupported(_) => ProviderError::Unsupported,
        ImageError::IoError(ref error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            ProviderError::Truncated
        }
        other => ProviderError::Corrupt(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_format_api::{FrameBuf, OutputContract, ReadError};
    use std::io::Cursor;

    struct Bytes(Vec<u8>);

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
        assert_eq!(check_lossy_frame(&record, (3, 2)), Ok(()));
        assert!(matches!(
            check_lossy_frame(&record, (2, 2)),
            Err(ProviderError::Corrupt(_))
        ));
        let image = decode_webp(&record).unwrap();
        assert_eq!(image.dimensions(), (3, 2));
    }
}
