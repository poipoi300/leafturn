//! First-party PNG provider on the `png` crate.
//!
//! The same code runs compiled in (`builtin`) and inside the
//! `lt-png-guest` Wasm component, so both executors produce identical
//! pixels and spike D compares them on one algorithm.

use std::io::ErrorKind;

use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, DecodeModes, DecodeRequest, DecodeTarget, Description,
    FormatProvider, FrameShape, FrameSink, Limit, MediaClass, PixelFormat, ProbeResult,
    ProviderError, ProviderInfo, ReadError, Region, Session, SourceReader,
};
use png::{BitDepth, ColorType, Decoder, DecodingError, Transformations};

/// Bytes each `read_at` asks for.
pub const READ_CHUNK: u32 = 256 << 10;

/// Bytes of output rows handed to the sink per call.
pub const WRITE_BATCH: usize = 256 << 10;

// A streaming region may come from a larger canvas. Adam7 needs the full
// canvas as scratch even for a region, so it shares the full-frame ceiling.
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
                id: "org.leafturn.png".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                media: vec![MediaClass::Still],
                extensions: vec!["png".into()],
            },
        }
    }
}

impl PngProvider {
    /// Builds the preview reader provider. The reader uses pixel density and
    /// alpha metadata and does not request text or an ICC transform.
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
            let reader = bounded_reader(&*source, None, self.reader)?;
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
            (
                Description {
                    width: info.width,
                    height: info.height,
                    format: PixelFormat::Rgba8,
                    alpha,
                    frames: Vec::new(),
                    plays: lt_format_api::PlayCount::ONCE,
                    page_count: 0,
                    orientation: 0,
                    icc_profile: info.icc_profile.as_ref().map(|profile| profile.to_vec()),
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

/// Interlaced images deinterlace into a whole-frame buffer; others stream
/// two rows.
fn working_set(width: u32, height: u32, interlaced: bool) -> u64 {
    let row = u64::from(width) * 8;
    if interlaced {
        row * u64::from(height)
    } else {
        2 * row + WRITE_BATCH as u64
    }
}

fn decoder(source: &dyn ByteSource) -> Decoder<SourceReader<'_>> {
    let mut decoder = Decoder::new(SourceReader::new(source, READ_CHUNK));
    decoder.set_transformations(
        Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA,
    );
    decoder
}

fn bounded_reader(
    source: &dyn ByteSource,
    expected: Option<(u32, u32)>,
    reader: bool,
) -> Result<png::Reader<SourceReader<'_>>, ProviderError> {
    let mut decoder = decoder(source);
    if reader {
        // Enforce the reader's parser allowance before reading metadata.
        decoder.set_limits(png::Limits { bytes: 1 << 20 });
        decoder.set_ignore_iccp_chunk(true);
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
        lt_format_api::OutputContract::for_request(
            &self.description,
            request.index,
            request.target,
            MAX_RGBA_PIXELS * 4,
        )?;
        let mut reader = bounded_reader(&*self.source, Some((width, height)), self.reader)?;
        let (color, depth) = reader.output_color_type();
        let samples = match (color, depth) {
            (ColorType::Rgba, BitDepth::Eight) => 4,
            (ColorType::GrayscaleAlpha, BitDepth::Eight) => 2,
            other => {
                return Err(ProviderError::Corrupt(format!(
                    "unexpected output layout {other:?}"
                )));
            }
        };
        sink.reserve(FrameShape {
            width: region.width,
            height: region.height,
            format: PixelFormat::Rgba8,
            alpha: self.description.alpha,
        })?;
        let mut out = RowBatch::new(sink, region, samples);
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

/// Converts decoded rows to RGBA8 and hands them to the sink in batches.
struct RowBatch<'a> {
    sink: &'a mut dyn FrameSink,
    columns: std::ops::Range<usize>,
    samples: usize,
    rows: Vec<u8>,
    first_row: u32,
    pending: u32,
    row_bytes: usize,
}

impl<'a> RowBatch<'a> {
    fn new(sink: &'a mut dyn FrameSink, region: Region, samples: usize) -> Self {
        let row_bytes = region.width as usize * 4;
        let batch_rows = (WRITE_BATCH / row_bytes).max(1);
        Self {
            sink,
            columns: region.x as usize..(region.x + region.width) as usize,
            samples,
            rows: Vec::with_capacity(batch_rows * row_bytes),
            first_row: 0,
            pending: 0,
            row_bytes,
        }
    }

    fn push(&mut self, decoded: &[u8]) -> Result<(), ProviderError> {
        let pixels = decoded
            .get(self.columns.start * self.samples..self.columns.end * self.samples)
            .ok_or(ProviderError::Truncated)?;
        if self.samples == 4 {
            self.rows.extend_from_slice(pixels);
        } else {
            for &[gray, alpha] in pixels.as_chunks::<2>().0 {
                self.rows.extend_from_slice(&[gray, gray, gray, alpha]);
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
