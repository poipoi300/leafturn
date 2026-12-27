//! First-party PNG provider on the `png` crate.
//!
//! The same code runs compiled in (`builtin`) and inside the
//! `lt-png-guest` Wasm component, so both executors produce identical
//! pixels and spike D compares them on one algorithm.

use std::io::ErrorKind;

use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, Cicp, ColorInfo, ColorModel, DecodeModes, DecodeRequest,
    DecodeTarget, Description, FormatProvider, FrameShape, FrameSink, Limit, MAX_ICC_PROFILE_BYTES,
    MediaClass, PixelFormat, ProbeResult, ProviderError, ProviderInfo,
    READER_MAX_ICC_PROFILE_BYTES, ReadError, Region, Session, SourceReader,
};
use png::{BitDepth, ColorType, Decoder, DecodingError, Transformations};

/// Bytes each `read_at` asks for.
pub const READ_CHUNK: u32 = 256 << 10;

/// Bytes of output rows handed to the sink per call.
pub const WRITE_BATCH: usize = 256 << 10;

// A streaming region may come from a larger canvas. Adam7 needs the full
// canvas as scratch even for a region, so it shares the full-frame ceiling:
// the book's 16 Mi pixels in any format.
const MAX_RGBA_PIXELS: u64 = (64 << 20) / 4;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// The PNG provider.
#[derive(Debug)]
pub struct PngProvider {
    info: ProviderInfo,
    reader: bool,
}

impl Default for PngProvider {
    fn default() -> Self {
        Self {
            reader: false,
            info: ProviderInfo {
                id: Self::ID.into(),
                version: Self::VERSION.into(),
                media: vec![MediaClass::Still],
                extensions: vec!["png".into()],
            },
        }
    }
}

impl PngProvider {
    /// Stable registry identifier.
    pub const ID: &'static str = "org.leafturn.png";

    /// What this provider reports as its version. Kept thumbnails and
    /// cached decodes are keyed by it, so bump the `+rN` decoder revision in
    /// any change that can alter the pixels or colour metadata it returns
    /// for the same bytes, including moving a codec dependency's pin.
    pub const VERSION: &'static str = concat!(env!("CARGO_PKG_VERSION"), "+r1");

    /// Builds the reader provider with bounded metadata and ICC caps.
    #[must_use]
    pub fn reader() -> Self {
        Self {
            reader: true,
            ..Self::default()
        }
    }
}

impl FormatProvider for PngProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        _name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        Ok(if head.starts_with(&SIGNATURE) {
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
        let mut head = [0; SIGNATURE.len()];
        let read = source.read_at(0, &mut head)?;
        if head[..read] != SIGNATURE {
            return Err(ProviderError::Unsupported);
        }
        let (description, pixel_aspect) = {
            let icc_cap = if self.reader {
                READER_MAX_ICC_PROFILE_BYTES
            } else {
                MAX_ICC_PROFILE_BYTES
            };
            let (reader, skipped_iccp) = match bounded_reader(&*source, None, self.reader, false) {
                Ok(reader) => (reader, false),
                Err(ProviderError::LimitExceeded(Limit::Memory)) => {
                    (bounded_reader(&*source, None, self.reader, true)?, true)
                }
                Err(error) => return Err(error),
            };
            let info = reader.info();
            let alpha = if info.color_type.samples() == 4
                || info.color_type == ColorType::GrayscaleAlpha
                || info.trns.is_some()
            {
                AlphaMode::Straight
            } else {
                AlphaMode::Opaque
            };
            let pixel_aspect = info.pixel_dims.and_then(|density| {
                // Density is pixels per unit, the reciprocal of pixel size.
                Some((density.yppu.try_into().ok()?, density.xppu.try_into().ok()?))
            });
            let (icc_profile, icc_oversized) = if skipped_iccp {
                (None, true)
            } else if let Some(profile) = info.icc_profile.as_ref() {
                if profile.len() > icc_cap {
                    (None, true)
                } else {
                    (Some(profile.to_vec()), false)
                }
            } else if has_iccp_chunk_before_idat(&*source) {
                // `png` silently drops an `iCCP` chunk when bounded inflation
                // exceeds `Limits::bytes`; record the cap hit for diagnostics.
                (None, true)
            } else {
                (None, false)
            };
            let cicp = info
                .coding_independent_code_points
                .map(|c| Cicp {
                    primaries: c.color_primaries,
                    transfer: c.transfer_function,
                    matrix: c.matrix_coefficients,
                    full_range: c.is_video_full_range_image,
                })
                .or_else(|| {
                    (info.srgb.is_some() && icc_profile.is_none() && !icc_oversized)
                        .then_some(Cicp::SRGB)
                });
            let model = match info.color_type {
                ColorType::Grayscale | ColorType::GrayscaleAlpha => ColorModel::Gray,
                _ => ColorModel::Rgb,
            };
            let color = ColorInfo {
                model,
                bit_depth: info.bit_depth as u8,
                cicp,
                icc_oversized,
                icc_cap_bytes: Some(u32::try_from(icc_cap).expect("ICC cap fits u32")),
            };
            (
                Description {
                    width: info.width,
                    height: info.height,
                    format: if info.bit_depth == BitDepth::Sixteen {
                        PixelFormat::Rgba16
                    } else {
                        PixelFormat::Rgba8
                    },
                    alpha,
                    frames: Vec::new(),
                    plays: lt_format_api::PlayCount::ONCE,
                    page_count: 0,
                    orientation: 0,
                    icc_profile,
                    color,
                    modes: DecodeModes {
                        full: true,
                        scaled: false,
                        region: true,
                    },
                    vector: false,
                    peak_working_set: working_set(info.width, info.height, info.interlaced),
                },
                pixel_aspect,
            )
        };
        Ok(Box::new(PngSession {
            source,
            reader: self.reader,
            description,
            pixel_aspect,
        }))
    }
}

/// Two rows of up to 16-bit RGBA and an output batch; an interlaced image
/// also deinterlaces into a whole-frame buffer.
fn working_set(width: u32, height: u32, interlaced: bool) -> u64 {
    let row = u64::from(width) * 8;
    let frame = if interlaced {
        row * u64::from(height)
    } else {
        0
    };
    frame + 2 * row + WRITE_BATCH as u64
}

fn decoder(source: &dyn ByteSource) -> Decoder<SourceReader<'_>> {
    let mut decoder = Decoder::new(SourceReader::new(source, READ_CHUNK));
    // 16-bit samples stay 16-bit, for `Rgba16`.
    decoder.set_transformations(Transformations::EXPAND | Transformations::ALPHA);
    decoder
}

/// Walks PNG chunk headers prior to `IDAT` (bounded) to detect an `iCCP`
/// chunk that the `png` crate dropped under its decompression byte limit.
fn has_iccp_chunk_before_idat(source: &dyn ByteSource) -> bool {
    const MAX_CHUNKS: usize = 256;
    let mut offset = SIGNATURE.len() as u64;
    let mut header = [0u8; 8];
    for _ in 0..MAX_CHUNKS {
        let Ok(read) = source.read_at(offset, &mut header) else {
            return false;
        };
        if read < header.len() {
            return false;
        }
        let length = u64::from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]));
        let kind = &header[4..8];
        if kind == b"iCCP" {
            return true;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        let Some(next) = offset
            .checked_add(8)
            .and_then(|pos| pos.checked_add(length))
            .and_then(|pos| pos.checked_add(4))
        else {
            return false;
        };
        offset = next;
    }
    false
}

fn bounded_reader(
    source: &dyn ByteSource,
    expected: Option<(u32, u32)>,
    reader: bool,
    ignore_iccp: bool,
) -> Result<png::Reader<SourceReader<'_>>, ProviderError> {
    let mut decoder = decoder(source);
    // Bound parser metadata inflation before reading chunks on BOTH reader and
    // default paths. The headroom covers palette and chunk scratch, and the
    // output line `read_info` reserves last, at most 16,384 pixels of 16-bit
    // RGBA, so profiles right at the exact byte cap still fit.
    const PARSER_HEADROOM: usize = (64 << 10) + 16_384 * 8;
    let icc_cap = if reader {
        READER_MAX_ICC_PROFILE_BYTES
    } else {
        MAX_ICC_PROFILE_BYTES
    };
    decoder.set_limits(png::Limits {
        bytes: icc_cap + PARSER_HEADROOM,
    });
    decoder.set_ignore_iccp_chunk(ignore_iccp);
    if reader {
        decoder.set_ignore_text_chunk(true);
    }
    let header = decoder.read_header_info().map_err(map_error)?;
    if header.width > 16_384
        || header.height > 16_384
        || (header.interlaced
            && u64::from(header.width) * u64::from(header.height) > MAX_RGBA_PIXELS)
    {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
    }
    if expected.is_some_and(|shape| shape != (header.width, header.height)) {
        return Err(ProviderError::Corrupt(
            "PNG dimensions changed after open".into(),
        ));
    }
    decoder.read_info().map_err(map_error)
}

fn map_error(error: DecodingError) -> ProviderError {
    match error {
        DecodingError::IoError(io) => match io
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ReadError>())
        {
            Some(read) => read.clone().into(),
            None if io.kind() == ErrorKind::UnexpectedEof => ProviderError::Truncated,
            None => ProviderError::Corrupt(io.to_string()),
        },
        DecodingError::LimitsExceeded => ProviderError::LimitExceeded(Limit::Memory),
        DecodingError::Format(format) => ProviderError::Corrupt(format.to_string()),
        DecodingError::Parameter(parameter) => ProviderError::Corrupt(parameter.to_string()),
    }
}

struct PngSession {
    reader: bool,
    source: Box<dyn ByteSource>,
    description: Description,
    pixel_aspect: Option<(std::num::NonZeroU32, std::num::NonZeroU32)>,
}

impl Session for PngSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn pixel_aspect(&self) -> Option<(std::num::NonZeroU32, std::num::NonZeroU32)> {
        self.pixel_aspect
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let (width, height) = (self.description.width, self.description.height);
        let region = match request.target {
            DecodeTarget::Full => Region {
                x: 0,
                y: 0,
                width,
                height,
            },
            DecodeTarget::Region(region) => region,
            DecodeTarget::Scaled(_) => return Err(ProviderError::Unsupported),
        };
        if request.index != 0 {
            return Err(ProviderError::Unsupported);
        }
        if u64::from(region.width) * u64::from(region.height) > MAX_RGBA_PIXELS {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        let format = self.description.format;
        lt_format_api::OutputContract::for_request(
            &self.description,
            request.index,
            request.target,
            MAX_RGBA_PIXELS * u64::from(format.bytes_per_pixel()),
        )?;
        let mut reader = bounded_reader(&*self.source, Some((width, height)), self.reader, true)?;
        let layout = match (reader.output_color_type(), format) {
            ((ColorType::Rgba, BitDepth::Eight), PixelFormat::Rgba8) => Layout::Rgba8,
            ((ColorType::GrayscaleAlpha, BitDepth::Eight), PixelFormat::Rgba8) => {
                Layout::GrayAlpha8
            }
            ((ColorType::Rgba, BitDepth::Sixteen), PixelFormat::Rgba16) => Layout::Rgba16,
            ((ColorType::GrayscaleAlpha, BitDepth::Sixteen), PixelFormat::Rgba16) => {
                Layout::GrayAlpha16
            }
            other => {
                return Err(ProviderError::Corrupt(format!(
                    "unexpected output layout {other:?}"
                )));
            }
        };
        sink.reserve(FrameShape {
            width: region.width,
            height: region.height,
            format,
            alpha: self.description.alpha,
        })?;
        let mut out = RowBatch::new(sink, region, layout);
        if reader.info().interlaced {
            let size = reader
                .output_buffer_size()
                .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
            let mut frame = vec![0; size];
            let layout = reader.next_frame(&mut frame).map_err(map_error)?;
            let stride = layout.line_size;
            for y in region.y..region.y + region.height {
                let start = y as usize * stride;
                out.push(&frame[start..start + stride])?;
            }
        } else {
            for _ in 0..region.y {
                reader
                    .next_row()
                    .map_err(map_error)?
                    .ok_or(ProviderError::Truncated)?;
            }
            for _ in 0..region.height {
                let row = reader
                    .next_row()
                    .map_err(map_error)?
                    .ok_or(ProviderError::Truncated)?;
                out.push(row.data())?;
            }
        }
        out.finish()?;
        sink.commit()
    }
}

/// The decoder's expanded row layout.
#[derive(Clone, Copy)]
enum Layout {
    Rgba8,
    GrayAlpha8,
    /// Big-endian samples.
    Rgba16,
    /// Big-endian samples.
    GrayAlpha16,
}

impl Layout {
    /// Bytes of one decoded pixel.
    const fn decoded_bytes(self) -> usize {
        match self {
            Self::GrayAlpha8 => 2,
            Self::Rgba8 | Self::GrayAlpha16 => 4,
            Self::Rgba16 => 8,
        }
    }

    /// Bytes of one output pixel.
    const fn output_bytes(self) -> usize {
        match self {
            Self::Rgba8 | Self::GrayAlpha8 => 4,
            Self::Rgba16 | Self::GrayAlpha16 => 8,
        }
    }
}

/// Converts decoded rows to RGBA8 or little-endian RGBA16 and hands them
/// to the sink in batches.
struct RowBatch<'a> {
    sink: &'a mut dyn FrameSink,
    columns: std::ops::Range<usize>,
    layout: Layout,
    rows: Vec<u8>,
    first_row: u32,
    pending: u32,
    row_bytes: usize,
}

impl<'a> RowBatch<'a> {
    fn new(sink: &'a mut dyn FrameSink, region: Region, layout: Layout) -> Self {
        let row_bytes = region.width as usize * layout.output_bytes();
        let batch_rows = (WRITE_BATCH / row_bytes).max(1);
        Self {
            sink,
            columns: region.x as usize..(region.x + region.width) as usize,
            layout,
            rows: Vec::with_capacity(batch_rows * row_bytes),
            first_row: 0,
            pending: 0,
            row_bytes,
        }
    }

    fn push(&mut self, decoded: &[u8]) -> Result<(), ProviderError> {
        let bytes = self.layout.decoded_bytes();
        let pixels = decoded
            .get(self.columns.start * bytes..self.columns.end * bytes)
            .ok_or(ProviderError::Truncated)?;
        match self.layout {
            Layout::Rgba8 => self.rows.extend_from_slice(pixels),
            Layout::GrayAlpha8 => {
                for &[gray, alpha] in pixels.as_chunks::<2>().0 {
                    self.rows.extend_from_slice(&[gray, gray, gray, alpha]);
                }
            }
            Layout::Rgba16 => {
                for &[high, low] in pixels.as_chunks::<2>().0 {
                    self.rows.extend_from_slice(&[low, high]);
                }
            }
            Layout::GrayAlpha16 => {
                for &[gray_high, gray_low, alpha_high, alpha_low] in pixels.as_chunks::<4>().0 {
                    self.rows.extend_from_slice(&[
                        gray_low, gray_high, gray_low, gray_high, gray_low, gray_high, alpha_low,
                        alpha_high,
                    ]);
                }
            }
        }
        self.pending += 1;
        if self.rows.len() + self.row_bytes > self.rows.capacity() {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), ProviderError> {
        if self.pending == 0 {
            return Ok(());
        }
        self.sink.write_rows(self.first_row, &self.rows)?;
        self.first_row += self.pending;
        self.pending = 0;
        self.rows.clear();
        Ok(())
    }

    fn finish(mut self) -> Result<(), ProviderError> {
        self.flush()
    }
}

#[cfg(test)]
mod tests;
