//! Chunk-addressed TIFF. The full-image adapter still handles other TIFF layouts.

mod input;

use std::{
    io::{Read, Seek},
    ops::Range,
};

use lt_format_api::{
    ByteSource, ColorInfo, ColorModel, DecodeModes, DecodeRequest, DecodeTarget, Description,
    FrameShape, FrameSink, Limit, MAX_ICC_PROFILE_BYTES, OutputContract, PixelFormat,
    ProviderError, READER_MAX_ICC_PROFILE_BYTES, Region, RegionChunks, SampledRegionLimits,
    Session,
};
use tiff::{
    ColorType, TiffError,
    decoder::{ChunkType, Decoder, DecodingResult, Limits},
    tags::{ByteOrder, CompressionMethod, Tag},
};

use super::{check_dimensions, describe, io_error, rgba_bytes};
use input::Input;

pub(super) use input::Input as CheckedInput;

const READ_CHUNK: u32 = 16 << 10;
const MAX_TILE: u32 = 1024;
const MAX_EDGE: u32 = 65_536;
const MAX_SCALED_EDGE: u32 = 2048;
const SAMPLE_EDGE: usize = 512;
const MAX_COMPRESSED_PREVIEW_WORK: u64 = 128 << 20;
// A raw preview reads one span per sampled row of each tile column it crosses.
// From a cold file each span costs one storage round trip whatever its length,
// about 0.1 ms on NVMe (docs/atlas-budget), so the read count bounds the
// latency: 8192 reads take about 0.8 s where 1024 × 683 of a 24k × 16k page
// took 32,101 reads and 3.1 s (#105).
const MAX_PREVIEW_READS: u64 = 8 << 10;
const DECODE_READ_BYTES: u64 = 192 << 20;
const MAX_CHUNK_BYTES: usize = 4 << 20;
// Tile tables (including transient tag values), codec workspace and one chunk.
const WORKSPACE: u64 = 16 << 20;
/// Output rows a raw decode hands the sink at once. Each span read completes
/// a row, so a strip of rows is all it holds.
const RAW_BAND_BYTES: u64 = 256 << 10;

pub(super) struct TiledTiff {
    source: Box<dyn ByteSource>,
    description: Description,
    limits: SampledRegionLimits,
    /// The layout it opened with, which every decode must find again.
    layout: Layout,
}

impl TiledTiff {
    pub(super) fn open(
        source: Box<dyn ByteSource>,
        reader: bool,
    ) -> Result<Result<Self, Box<dyn ByteSource>>, ProviderError> {
        let mut decoder = decoder(&*source)?;
        let Some(layout) = Layout::read(&mut decoder)? else {
            return Ok(Err(source));
        };
        let orientation = orientation(&mut decoder)?;
        let cap = if reader {
            READER_MAX_ICC_PROFILE_BYTES
        } else {
            MAX_ICC_PROFILE_BYTES
        };
        let (profile, icc_oversized) = profile(&mut decoder, cap)?;
        let full = rgba_bytes(layout.size).is_ok();
        let format = layout.format();
        let pixel = format.bytes_per_pixel();
        let color = ColorInfo {
            model: if layout.channels == 1 {
                ColorModel::Gray
            } else {
                ColorModel::Rgb
            },
            bit_depth: 8 * u8::try_from(layout.depth).expect("one or two bytes"),
            cicp: None,
            icc_oversized,
            icc_cap_bytes: Some(u32::try_from(cap).expect("ICC cap fits u32")),
        };
        // No output is wider or taller than the frame's edge limit.
        let widest = (layout.size.0.min(16_384), layout.size.1.min(16_384));
        let mut description = describe(
            layout.size,
            WORKSPACE + layout.band_bytes(widest.0, widest.1),
            format,
            false,
            orientation,
            profile,
            color,
        );
        description.modes = DecodeModes {
            full,
            scaled: true,
            region: true,
        };
        let limits = SampledRegionLimits {
            workspace: WORKSPACE + (SAMPLE_EDGE * SAMPLE_EDGE) as u64 * u64::from(pixel),
            chunks: (!layout.raw).then(|| layout.chunk_limit()),
        };
        Ok(Ok(Self {
            source,
            description,
            limits,
            layout,
        }))
    }
}

pub(super) fn decoder(source: &dyn ByteSource) -> Result<Decoder<Input<'_>>, ProviderError> {
    let mut limits = Limits::default();
    limits.decoding_buffer_size = MAX_CHUNK_BYTES;
    limits.intermediate_buffer_size = MAX_CHUNK_BYTES;
    Decoder::new(Input::new(source)?)
        .map(|decoder| decoder.with_limits(limits))
        .map_err(error)
}

pub(super) fn orientation(decoder: &mut Decoder<impl Read + Seek>) -> Result<u8, ProviderError> {
    Ok(decoder
        .find_tag_unsigned::<u8>(Tag::Orientation)
        .map_err(error)?
        .filter(|tag| (1..=8).contains(tag))
        .unwrap_or(0))
}

pub(super) fn profile(
    decoder: &mut Decoder<Input<'_>>,
    cap: usize,
) -> Result<(Option<Vec<u8>>, bool), ProviderError> {
    match decoder.get_tag_u8_vec(Tag::IccProfile).map_err(error) {
        Ok(data) => Ok(super::bound_icc(Some(data), cap)),
        Err(ProviderError::LimitExceeded(Limit::Memory)) => Ok((None, true)),
        Err(
            error @ (ProviderError::Cancelled | ProviderError::LimitExceeded(Limit::ReadBytes)),
        ) => Err(error),
        Err(_) => Ok((None, false)),
    }
}

/// A decoder of a whole image of up to 16 Mi pixels of four 16-bit samples.
fn whole_image_decoder(source: &dyn ByteSource) -> Result<Decoder<Input<'_>>, ProviderError> {
    let mut limits = Limits::default();
    limits.decoding_buffer_size = usize::try_from(super::MAX_DECODE_BYTES * 2).expect("fits usize");
    limits.intermediate_buffer_size = limits.decoding_buffer_size;
    Decoder::new(Input::new(source)?)
        .map(|decoder| decoder.with_limits(limits))
        .map_err(error)
}

pub(super) fn decode_cmyk(
    source: &dyn ByteSource,
    expected: (u32, u32),
) -> Result<Vec<u8>, ProviderError> {
    let mut decoder = whole_image_decoder(source)?;
    check_dimensions(decoder.dimensions().map_err(error)?, expected)?;
    let count = usize::try_from(rgba_bytes(expected)?).expect("bounded CMYK output");
    match decoder.read_image().map_err(error)? {
        DecodingResult::U8(bytes) if bytes.len() == count => Ok(bytes),
        DecodingResult::U16(samples) if samples.len() == count => {
            Ok(samples.into_iter().map(|v| (v >> 8) as u8).collect())
        }
        _ => Err(ProviderError::Corrupt(
            "unexpected CMYK TIFF sample layout".into(),
        )),
    }
}

/// Whether every sample is an unsigned integer, the default.
fn unsigned_samples(decoder: &mut Decoder<Input<'_>>) -> Result<bool, ProviderError> {
    let formats = decoder
        .find_tag_unsigned_vec::<u16>(Tag::SampleFormat)
        .map_err(error)?;
    Ok(!formats.is_some_and(|values| values.iter().any(|&value| value != 1)))
}

/// The compression, if tiff decodes it a strip or tile at a time into the
/// output. JPEG sizes its output from its own header, past any budget for
/// the page.
fn streaming_compression(
    decoder: &mut Decoder<Input<'_>>,
) -> Result<Option<CompressionMethod>, ProviderError> {
    let tag = decoder
        .find_tag_unsigned::<u16>(Tag::Compression)
        .map_err(error)?
        .unwrap_or(1);
    let compression = CompressionMethod::from_u16_exhaustive(tag);
    Ok(matches!(
        compression,
        CompressionMethod::None
            | CompressionMethod::LZW
            | CompressionMethod::Deflate
            | CompressionMethod::OldDeflate
            | CompressionMethod::PackBits
    )
    .then_some(compression))
}

/// Channels of a TIFF of unsigned 16-bit gray, RGB or RGBA samples in a
/// streaming codec, which decodes to `Rgba16`. Others keep the 8-bit paths.
pub(super) fn deep_channels(
    decoder: &mut Decoder<Input<'_>>,
) -> Result<Option<usize>, ProviderError> {
    let channels = match decoder.colortype() {
        Ok(ColorType::Gray(16)) => 1,
        Ok(ColorType::RGB(16)) => 3,
        Ok(ColorType::RGBA(16)) => 4,
        _ => return Ok(None),
    };
    let deep = unsigned_samples(decoder)? && streaming_compression(decoder)?.is_some();
    Ok(deep.then_some(channels))
}

/// Decodes a TIFF that [`deep_channels`] took to `Rgba16` with `channels`,
/// expanding its native samples into the sink a strip at a time.
pub(super) fn decode_deep(
    source: &dyn ByteSource,
    channels: usize,
    shape: FrameShape,
    sink: &mut dyn FrameSink,
) -> Result<(), ProviderError> {
    let mut decoder = whole_image_decoder(source)?;
    check_dimensions(
        decoder.dimensions().map_err(error)?,
        (shape.width, shape.height),
    )?;
    let changed = || ProviderError::Corrupt("TIFF layout changed after open".into());
    if deep_channels(&mut decoder)? != Some(channels) {
        return Err(changed());
    }
    let pixels = shape.width as usize * shape.height as usize;
    let mut result = DecodingResult::U16(Vec::new());
    let layout = decoder.read_image_to_buffer(&mut result).map_err(error)?;
    let DecodingResult::U16(samples) = result else {
        return Err(changed());
    };
    // tiff reads only the first plane of a planar image it cannot hold whole.
    if samples.len() != pixels * channels {
        return Err(changed());
    }
    // Planar samples lie a plane apart; chunky ones a pixel's channels apart.
    let (pixel_step, channel_step) = if layout.planes > 1 {
        (1, pixels)
    } else {
        (channels, 1)
    };
    let sample =
        |pixel: usize, channel: usize| samples[pixel * pixel_step + channel * channel_step];
    let rgba = |pixel| match channels {
        1 => {
            let gray = sample(pixel, 0);
            [gray, gray, gray, u16::MAX]
        }
        3 => [
            sample(pixel, 0),
            sample(pixel, 1),
            sample(pixel, 2),
            u16::MAX,
        ],
        _ => [0, 1, 2, 3].map(|channel| sample(pixel, channel)),
    };
    sink.reserve(shape)?;
    let width = shape.width as usize;
    let rows = (super::STRIP_BYTES / (width * 8)).max(1);
    let mut strip = Vec::with_capacity(rows * width * 8);
    for first in (0..shape.height as usize).step_by(rows) {
        strip.clear();
        let end = (first + rows).min(shape.height as usize);
        strip.extend(
            (first * width..end * width)
                .flat_map(rgba)
                .flat_map(u16::to_le_bytes),
        );
        sink.write_rows(u32::try_from(first).expect("TIFF rows fit u32"), &strip)?;
    }
    sink.commit()
}

pub(super) fn error(cause: TiffError) -> ProviderError {
    match cause {
        TiffError::IoError(error) => io_error(error),
        TiffError::LimitsExceeded => ProviderError::LimitExceeded(Limit::Memory),
        TiffError::UnsupportedError(_) => ProviderError::Unsupported,
        other => ProviderError::Corrupt(other.to_string()),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Layout {
    size: (u32, u32),
    tile: (u32, u32),
    cols: u32,
    channels: usize,
    /// Bytes a stored sample: 1, or 2 for 16-bit samples.
    depth: usize,
    big_endian: bool,
    raw: bool,
    invert: bool,
}

impl Layout {
    /// Output rows a decode holds before writing them to the sink, for an
    /// output `width` samples wide and `height` rows tall: a strip on the
    /// raw path, whose span reads complete a row each, or a tile row of
    /// samples when tiles decode whole.
    fn band_rows(&self, width: u32, height: u32) -> u32 {
        let rows = if self.raw {
            let row = u64::from(width) * u64::from(self.format().bytes_per_pixel());
            let rows = (RAW_BAND_BYTES / row.max(1)).max(1);
            u32::try_from(rows).expect("a band is at most 256 Ki rows")
        } else {
            self.tile.1
        };
        rows.min(height)
    }

    fn band_bytes(&self, width: u32, height: u32) -> u64 {
        u64::from(self.band_rows(width, height))
            * u64::from(width)
            * u64::from(self.format().bytes_per_pixel())
    }

    /// The output format: `Rgba16` for 16-bit samples, else `Rgba8`.
    fn format(&self) -> PixelFormat {
        if self.depth == 2 {
            PixelFormat::Rgba16
        } else {
            PixelFormat::Rgba8
        }
    }

    fn read(decoder: &mut Decoder<Input<'_>>) -> Result<Option<Self>, ProviderError> {
        if decoder.get_chunk_type() != ChunkType::Tile {
            return Ok(None);
        }
        let tag = |decoder: &mut Decoder<_>, tag, default| {
            decoder
                .find_tag_unsigned::<u16>(tag)
                .map(|value| value.unwrap_or(default))
                .map_err(error)
        };
        let size = decoder.dimensions().map_err(error)?;
        let tile = decoder.chunk_dimensions();
        // tiff 0.11 asserts, and so panics, reading a partial bottom tile of
        // separate sample planes. The full-image adapter would reach it.
        if tag(decoder, Tag::PlanarConfiguration, 1)? == 2
            && tag(decoder, Tag::SamplesPerPixel, 1)? > 1
            && !size.1.is_multiple_of(tile.1)
        {
            return Err(ProviderError::Unsupported);
        }
        let (channels, depth) = match decoder.colortype().map_err(error)? {
            ColorType::Gray(8) => (1, 1),
            ColorType::RGB(8) => (3, 1),
            ColorType::Gray(16) => (1, 2),
            ColorType::RGB(16) => (3, 2),
            _ => return Ok(None),
        };
        if usize::from(tag(decoder, Tag::SamplesPerPixel, 1)?) != channels
            || tag(decoder, Tag::PlanarConfiguration, 1)? != 1
            || !unsigned_samples(decoder)?
        {
            return Ok(None);
        }
        let Some(compression) = streaming_compression(decoder)? else {
            return Ok(None);
        };
        if size.0 == 0 || size.1 == 0 {
            return Err(ProviderError::Corrupt("empty TIFF".into()));
        }
        if size.0.max(size.1) > MAX_EDGE || tile.0.max(tile.1) > MAX_TILE {
            return Ok(None);
        }
        let cols = size.0.div_ceil(tile.0);
        let rows = size.1.div_ceil(tile.1);
        if cols * rows != decoder.tile_count().map_err(error)? {
            return Err(ProviderError::Corrupt("TIFF tile count mismatch".into()));
        }
        let raw = compression == CompressionMethod::None && tag(decoder, Tag::Predictor, 1)? == 1;
        // tiff refuses to decode a tile past its chunk limit; such tiles of
        // 16-bit RGB are left to the full-image adapter.
        let tile_bytes = u64::from(tile.0) * u64::from(tile.1) * (channels * depth) as u64;
        if !raw && tile_bytes > MAX_CHUNK_BYTES as u64 {
            return Ok(None);
        }
        Ok(Some(Self {
            size,
            tile,
            cols,
            channels,
            depth,
            big_endian: decoder.byte_order() == ByteOrder::BigEndian,
            raw,
            invert: tag(decoder, Tag::PhotometricInterpretation, 1)? == 0,
        }))
    }
}

impl Session for TiledTiff {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn working_set(&self, target: DecodeTarget) -> Option<u64> {
        let (width, height) = match target {
            DecodeTarget::Full => (self.description.width, self.description.height),
            DecodeTarget::Scaled(edge) => {
                let edge = edge.min(MAX_SCALED_EDGE);
                (edge, edge)
            }
            DecodeTarget::Region(region) => (region.width, region.height),
        };
        Some(WORKSPACE.saturating_add(self.layout.band_bytes(width, height)))
    }

    fn sampled_region_limits(&self) -> Option<SampledRegionLimits> {
        Some(self.limits)
    }

    fn decode_samples(
        &mut self,
        xs: &[u32],
        ys: &[u32],
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let valid = |values: &[u32], extent: u32| {
            values.len() <= SAMPLE_EDGE
                && values.last().is_some_and(|&last| last < extent)
                && values.is_sorted()
        };
        if !valid(xs, self.description.width) || !valid(ys, self.description.height) {
            return Err(ProviderError::OutputRejected(
                "invalid TIFF sample grid".into(),
            ));
        }
        let mut decoder = self.decoder()?;
        self.write_samples(&mut decoder, xs, ys, sink)
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        OutputContract::for_request(
            &self.description,
            request.index,
            request.target,
            super::MAX_DECODE_BYTES / 4 * u64::from(self.description.format.bytes_per_pixel()),
        )?;
        let native = (self.description.width, self.description.height);
        let source = Region {
            x: 0,
            y: 0,
            width: native.0,
            height: native.1,
        };
        let (region, mut size) = match request.target {
            DecodeTarget::Full => (source, native),
            DecodeTarget::Region(region) => (region, (region.width, region.height)),
            DecodeTarget::Scaled(edge) => (source, scaled_size(native, edge.min(MAX_SCALED_EDGE))),
        };
        rgba_bytes(size)?;
        let mut decoder = self.decoder()?;
        let layout = &self.layout;
        let preview = matches!(request.target, DecodeTarget::Scaled(_));
        loop {
            let xs = sample_positions(region.x, region.width, size.0);
            let ys = sample_positions(region.y, region.height, size.1);
            if layout.fits_sample_budget(&xs, &ys)
                && (!preview || layout.fits_preview_reads(&xs, &ys))
            {
                return self.write_samples(&mut decoder, &xs, &ys, sink);
            }
            if !preview {
                return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
            }
            size = scaled_size(native, size.0.max(size.1) / 2);
        }
    }
}

impl TiledTiff {
    /// A decoder over the source, if it still has the layout it opened
    /// with: the sample type, the path and the band all come from that.
    fn decoder(&self) -> Result<Decoder<Input<'_>>, ProviderError> {
        let mut decoder = decoder(&*self.source)?;
        if Layout::read(&mut decoder)?.as_ref() != Some(&self.layout) {
            return Err(ProviderError::Corrupt(
                "TIFF layout changed after open".into(),
            ));
        }
        Ok(decoder)
    }

    fn write_samples(
        &self,
        decoder: &mut Decoder<Input<'_>>,
        xs: &[u32],
        ys: &[u32],
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let width = u32::try_from(xs.len()).expect("bounded sample grid");
        let height = u32::try_from(ys.len()).expect("bounded sample grid");
        rgba_bytes((width, height))?;
        sink.reserve(FrameShape {
            width,
            height,
            format: self.description.format,
            alpha: self.description.alpha,
        })?;
        let mut output = Output {
            xs,
            ys,
            sink,
            pixel: self.description.format.bytes_per_pixel() as usize,
            first: 0,
            pixels: Vec::new(),
        };
        let layout = &self.layout;
        if layout.raw {
            let offsets = decoder.get_tag_u64_vec(Tag::TileOffsets).map_err(error)?;
            let counts = decoder
                .get_tag_u64_vec(Tag::TileByteCounts)
                .map_err(error)?;
            let band = layout.band_rows(width, height) as usize;
            layout.sample_raw(decoder.inner(), &offsets, &counts, band, &mut output)?;
        } else {
            layout.sample_chunks(decoder, &mut output)?;
        }
        output.flush()?;
        output.sink.commit()
    }
}

pub(super) fn scaled_size((width, height): (u32, u32), edge: u32) -> (u32, u32) {
    let long = u64::from(width.max(height));
    let scale = |extent| {
        let value = (u64::from(extent) * u64::from(edge.min(width.max(height))) + long / 2) / long;
        u32::try_from(value.max(1)).expect("scale only shrinks")
    };
    (scale(width), scale(height))
}

fn sample_positions(origin: u32, extent: u32, count: u32) -> Vec<u32> {
    (0..count)
        .map(|i| {
            origin
                + u32::try_from((2 * u64::from(i) + 1) * u64::from(extent) / (2 * u64::from(count)))
                    .expect("sample is within the source")
        })
        .collect()
}

/// The sample grid, and the band of its rows not yet in the sink.
struct Output<'a> {
    xs: &'a [u32],
    ys: &'a [u32],
    sink: &'a mut dyn FrameSink,
    /// Output bytes a pixel.
    pixel: usize,
    /// The grid row of the band's first row.
    first: usize,
    pixels: Vec<u8>,
}

impl Output<'_> {
    /// Writes the band out and starts one of `rows`.
    fn start(&mut self, rows: Range<usize>) -> Result<(), ProviderError> {
        self.flush()?;
        self.first = rows.start;
        self.pixels
            .resize(rows.len() * self.xs.len() * self.pixel, 0);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), ProviderError> {
        if !self.pixels.is_empty() {
            let first = u32::try_from(self.first).expect("bounded sample grid");
            self.sink.write_rows(first, &self.pixels)?;
            self.pixels.clear();
        }
        Ok(())
    }

    fn row(&mut self, y: usize, x: Range<usize>) -> std::slice::ChunksExactMut<'_, u8> {
        let start = (y - self.first) * self.xs.len();
        self.pixels[self.pixel * (start + x.start)..self.pixel * (start + x.end)]
            .chunks_exact_mut(self.pixel)
    }
}

/// A stored sample, and how a pixel of them lands in the output.
trait Sample: Copy + std::ops::Sub<Output = Self> {
    const MAX: Self;

    /// The pixel in the output format: `Rgba8`, or little-endian `Rgba16`.
    fn write(rgba: [Self; 4], pixel: &mut [u8]);
}

impl Sample for u8 {
    const MAX: Self = Self::MAX;

    fn write(rgba: [Self; 4], pixel: &mut [u8]) {
        pixel.copy_from_slice(&rgba);
    }
}

impl Sample for u16 {
    const MAX: Self = Self::MAX;

    fn write(rgba: [Self; 4], pixel: &mut [u8]) {
        for (bytes, sample) in pixel.as_chunks_mut::<2>().0.iter_mut().zip(rgba) {
            *bytes = sample.to_le_bytes();
        }
    }
}

impl Layout {
    fn sample_raw(
        &self,
        source: &mut Input<'_>,
        offsets: &[u64],
        counts: &[u64],
        band: usize,
        output: &mut Output<'_>,
    ) -> Result<(), ProviderError> {
        let stride = self.tile.0 as usize * self.channels;
        let tile_bytes = stride * self.tile.1 as usize * self.depth;
        let mut row = vec![0; stride * self.depth];
        // 16-bit samples in the host's order.
        let mut wide = vec![0_u16; if self.depth == 2 { stride } else { 0 }];
        let (grid_xs, grid_ys) = (output.xs, output.ys);
        for (ty, ys) in tile_runs(grid_ys, self.tile.1) {
            let top = ty * self.tile.1;
            // Each tile the run crosses: its left edge, its pixels and the
            // grid columns it holds.
            let tiles = tile_runs(grid_xs, self.tile.0)
                .map(|(tx, xs)| {
                    let index = (ty * self.cols + tx) as usize;
                    let (&offset, &length) =
                        offsets.get(index).zip(counts.get(index)).ok_or_else(|| {
                            ProviderError::Corrupt("TIFF tile table changed after open".into())
                        })?;
                    if length < tile_bytes as u64 || offset.checked_add(tile_bytes as u64).is_none()
                    {
                        return Err(ProviderError::Truncated);
                    }
                    Ok((tx * self.tile.0, offset, xs))
                })
                .collect::<Result<Vec<_>, _>>()?;
            for start in ys.clone().step_by(band) {
                let rows = start..(start + band).min(ys.end);
                output.start(rows.clone())?;
                for y in rows {
                    for (left, offset, xs) in &tiles {
                        let first = (grid_xs[xs.start] - left) as usize * self.channels;
                        let count =
                            (grid_xs[xs.end - 1] - grid_xs[xs.start] + 1) as usize * self.channels;
                        let sample = (grid_ys[y] - top) as usize * stride + first;
                        let span = first * self.depth..(first + count) * self.depth;
                        source.read_pixels(
                            offset + (sample * self.depth) as u64,
                            &mut row[span.clone()],
                        )?;
                        if self.depth == 1 {
                            self.copy_row(&row, *left, y, xs.clone(), output, self.invert);
                            continue;
                        }
                        let decode = if self.big_endian {
                            u16::from_be_bytes
                        } else {
                            u16::from_le_bytes
                        };
                        for (value, bytes) in wide[first..first + count]
                            .iter_mut()
                            .zip(row[span].as_chunks::<2>().0)
                        {
                            *value = decode(*bytes);
                        }
                        self.copy_row(&wide, *left, y, xs.clone(), output, self.invert);
                    }
                }
            }
        }
        Ok(())
    }

    fn fits_sample_budget(&self, xs: &[u32], ys: &[u32]) -> bool {
        if self.raw {
            let row: u64 = tile_runs(xs, self.tile.0)
                .map(|(_, run)| u64::from(xs[run.end - 1] - xs[run.start] + 1))
                .sum();
            // Leave room for directory tables and their read-ahead.
            return row * ys.len() as u64 * (self.channels * self.depth) as u64
                <= DECODE_READ_BYTES - (8 << 20);
        }
        self.chunk_limit().fits(xs, ys)
    }

    /// Whether `sample_raw` reads this grid in at most [`MAX_PREVIEW_READS`]
    /// spans. Compressed tiles are bounded by their decode work instead.
    fn fits_preview_reads(&self, xs: &[u32], ys: &[u32]) -> bool {
        !self.raw
            || tile_runs(xs, self.tile.0).count() as u64 * ys.len() as u64 <= MAX_PREVIEW_READS
    }

    fn chunk_limit(&self) -> RegionChunks {
        RegionChunks {
            width: self.tile.0,
            height: self.tile.1,
            count: MAX_COMPRESSED_PREVIEW_WORK
                / (u64::from(self.tile.0)
                    * u64::from(self.tile.1)
                    * (self.channels * self.depth) as u64),
        }
    }

    fn sample_chunks(
        &self,
        decoder: &mut Decoder<Input<'_>>,
        output: &mut Output<'_>,
    ) -> Result<(), ProviderError> {
        if !self.chunk_limit().fits(output.xs, output.ys) {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        let (grid_xs, grid_ys) = (output.xs, output.ys);
        for (ty, ys) in tile_runs(grid_ys, self.tile.1) {
            output.start(ys.clone())?;
            for (tx, xs) in tile_runs(grid_xs, self.tile.0) {
                let index = ty * self.cols + tx;
                let (width, _) = decoder.chunk_data_dimensions(index);
                let tile = (tx, ty, width);
                // tiff gives samples in the host's order, already inverted.
                match decoder.read_chunk(index).map_err(error)? {
                    DecodingResult::U8(chunk) => {
                        self.copy_chunk(&chunk, tile, xs.clone(), ys.clone(), output);
                    }
                    DecodingResult::U16(chunk) => {
                        self.copy_chunk(&chunk, tile, xs.clone(), ys.clone(), output);
                    }
                    _ => return Err(ProviderError::Unsupported),
                }
            }
        }
        Ok(())
    }

    /// Copies the grid's samples from a decoded tile, `(tx, ty, width)`.
    fn copy_chunk<T: Sample>(
        &self,
        chunk: &[T],
        (tx, ty, width): (u32, u32, u32),
        xs: Range<usize>,
        ys: Range<usize>,
        output: &mut Output<'_>,
    ) {
        let stride = width as usize * self.channels;
        for y in ys {
            let sample = (output.ys[y] - ty * self.tile.1) as usize * stride;
            let row = &chunk[sample..sample + stride];
            self.copy_row(row, tx * self.tile.0, y, xs.clone(), output, false);
        }
    }

    fn copy_row<T: Sample>(
        &self,
        row: &[T],
        left: u32,
        y: usize,
        xs: Range<usize>,
        output: &mut Output<'_>,
        invert: bool,
    ) {
        let positions = &output.xs[xs.clone()];
        for (&x, pixel) in positions.iter().zip(output.row(y, xs)) {
            let i = (x - left) as usize * self.channels;
            let rgba = if self.channels == 3 {
                [row[i], row[i + 1], row[i + 2], T::MAX]
            } else {
                let gray = if invert { T::MAX - row[i] } else { row[i] };
                [gray, gray, gray, T::MAX]
            };
            T::write(rgba, pixel);
        }
    }
}

fn tile_runs(points: &[u32], step: u32) -> impl Iterator<Item = (u32, Range<usize>)> + '_ {
    let mut start = 0;
    std::iter::from_fn(move || {
        let tile = *points.get(start)? / step;
        let end = start + points[start..].partition_point(|&point| point / step == tile);
        let range = start..end;
        start = end;
        Some((tile, range))
    })
}

#[cfg(test)]
#[path = "../../../fixtures/large-stills/tiled_tiff.rs"]
mod fixture;

#[cfg(test)]
mod tests {
    use super::{fixture::*, *};
    use crate::ImageProvider;
    use lt_format_api::{FormatProvider as _, FrameBuf, ReadError};

    struct Generated(GeneratedTiff);

    impl ByteSource for Generated {
        fn len(&self) -> Option<u64> {
            Some(self.0.len())
        }

        fn read_at(&self, offset: u64, data: &mut [u8]) -> Result<usize, ReadError> {
            Ok(self.0.read(offset, data))
        }
    }

    #[test]
    fn excessive_directory_values_are_rejected_before_the_decoder() {
        let fixture = GeneratedTiff::new(799, 671, 256, 6);
        let mut bytes = vec![0; 32768];
        fixture.read(0, &mut bytes);
        let mut entry = 10 + 5 * 12;
        bytes[entry..entry + 2].copy_from_slice(&Tag::ChromaSubsampling.to_u16().to_le_bytes());
        bytes[entry + 4..entry + 8].copy_from_slice(&100_000_u32.to_le_bytes());
        let mut provider = ImageProvider::reader();
        assert!(matches!(
            provider.open(Box::new(crate::tests::Bytes(bytes.clone()))),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        ));
        entry = 10;
        bytes[entry + 8..entry + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            provider.open(Box::new(crate::tests::Bytes(bytes))),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        ));
    }

    #[test]
    fn native_scaled_and_region_requests_read_the_same_tiff() {
        for packbits in [false, true] {
            let fixture = if packbits {
                GeneratedTiff::with_compression(799, 671, 256, 6, true)
            } else {
                GeneratedTiff::new(799, 671, 256, 6)
            };
            let mut session = ImageProvider::default()
                .open(Box::new(Generated(fixture)))
                .unwrap();
            let description = session.describe().unwrap();
            assert_eq!(description.orientation, 6);
            assert_eq!(
                description.modes,
                DecodeModes {
                    full: true,
                    scaled: true,
                    region: true
                }
            );
            let region = Region {
                x: 253,
                y: 507,
                width: 10,
                height: 11,
            };
            for (target, size, sample) in [
                (DecodeTarget::Region(region), (10, 11), (262, 517)),
                (DecodeTarget::Scaled(100), (100, 84), (795, 667)),
                (DecodeTarget::Full, (799, 671), (798, 670)),
            ] {
                let contract =
                    OutputContract::for_request(&description, 0, target, 4 << 20).unwrap();
                let mut sink = FrameBuf::new(contract);
                session
                    .decode(&DecodeRequest { index: 0, target }, &mut sink)
                    .unwrap();
                let frame = sink.finish().unwrap();
                assert_eq!((frame.shape.width, frame.shape.height), size);
                let [r, g, b] = pixel_at(sample.0, sample.1);
                assert_eq!(frame.pixels[frame.pixels.len() - 4..], [r, g, b, 255]);
            }
        }
    }

    #[test]
    fn grayscale_tiled_tiff_reports_gray_color_model() {
        // Minimal 16x16 uncompressed 8-bit tiled grayscale TIFF (tile 16x16).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II\x2a\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD @ 8
        let entries: &[(u16, u16, u32, u32)] = &[
            (256, 4, 1, 16),  // ImageWidth
            (257, 4, 1, 16),  // ImageLength
            (258, 3, 1, 8),   // BitsPerSample = 8
            (259, 3, 1, 1),   // Compression = None
            (262, 3, 1, 1),   // PhotometricInterpretation = BlackIsZero
            (277, 3, 1, 1),   // SamplesPerPixel = 1
            (322, 4, 1, 16),  // TileWidth
            (323, 4, 1, 16),  // TileLength
            (324, 4, 1, 134), // TileOffsets
            (325, 4, 1, 256), // TileByteCounts
        ];
        tiff.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
        for &(tag, ty, count, val) in entries {
            tiff.extend_from_slice(&tag.to_le_bytes());
            tiff.extend_from_slice(&ty.to_le_bytes());
            tiff.extend_from_slice(&count.to_le_bytes());
            tiff.extend_from_slice(&val.to_le_bytes());
        }
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        assert_eq!(tiff.len(), 134);
        tiff.resize(134 + 256, 0x80);

        let mut session = ImageProvider::default()
            .open(Box::new(crate::tests::Bytes(tiff)))
            .unwrap();
        let desc = session.describe().unwrap();
        assert_eq!(desc.color.model, ColorModel::Gray);
        assert!(desc.modes.region && desc.modes.scaled);
    }

    /// Every span the provider fetched, after the directory.
    struct Counted {
        fixture: GeneratedTiff,
        reads: std::sync::Arc<std::sync::Mutex<Vec<(u64, usize)>>>,
    }

    impl ByteSource for Counted {
        fn len(&self) -> Option<u64> {
            Some(self.fixture.len())
        }

        fn read_at(&self, offset: u64, data: &mut [u8]) -> Result<usize, ReadError> {
            let read = self.fixture.read(offset, data);
            self.reads.lock().unwrap().push((offset, read));
            Ok(read)
        }
    }

    fn decode(session: &mut dyn Session, target: DecodeTarget) -> lt_format_api::Frame {
        let description = session.describe().unwrap();
        let contract = OutputContract::for_request(&description, 0, target, 4 << 20).unwrap();
        let mut sink = FrameBuf::new(contract);
        session
            .decode(&DecodeRequest { index: 0, target }, &mut sink)
            .unwrap();
        sink.finish().unwrap()
    }

    /// A [`FrameBuf`] that keeps the largest write it was handed.
    struct Widest {
        frame: FrameBuf,
        widest: usize,
    }

    impl FrameSink for Widest {
        fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
            self.frame.reserve(shape)
        }

        fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
            self.widest = self.widest.max(pixels.len());
            self.frame.write_rows(first_row, pixels)
        }

        fn commit(&mut self) -> Result<(), ProviderError> {
            self.frame.commit()
        }
    }

    #[test]
    fn a_full_decode_holds_a_band_of_rows_not_the_frame() {
        let row = 799 * 4;
        // Raw tiles complete a row with each span, so rows go out in strips;
        // compressed tiles decode whole, so a tile row of samples does.
        for (packbits, band) in [(false, (256 << 10) / row * row), (true, 256 * row)] {
            let fixture = GeneratedTiff::with_compression(799, 671, 256, 1, packbits);
            let mut session = ImageProvider::reader()
                .open(Box::new(Generated(fixture)))
                .unwrap();
            let band = u64::try_from(band).unwrap();
            assert_eq!(
                session.working_set(DecodeTarget::Full),
                Some(WORKSPACE + band)
            );
            assert_eq!(
                session.describe().unwrap().peak_working_set,
                WORKSPACE + band
            );
            // A target with no width holds no band, and sizing it never
            // divides by its zero-byte row.
            let empty = Region {
                x: 0,
                y: 0,
                width: 0,
                height: 5,
            };
            for target in [DecodeTarget::Scaled(0), DecodeTarget::Region(empty)] {
                assert_eq!(session.working_set(target), Some(WORKSPACE));
            }
            let description = session.describe().unwrap();
            let contract =
                OutputContract::for_request(&description, 0, DecodeTarget::Full, 4 << 20).unwrap();
            let mut sink = Widest {
                frame: FrameBuf::new(contract),
                widest: 0,
            };
            let request = DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            };
            session.decode(&request, &mut sink).unwrap();
            assert_eq!(sink.widest as u64, band, "packbits {packbits}");
            let frame = sink.frame.finish().unwrap();
            let all = (0..671).flat_map(|y| (0..799).map(move |x| (x, y)));
            for (pixel, (x, y)) in frame.pixels.as_chunks::<4>().0.iter().zip(all) {
                let [r, g, b] = pixel_at(x, y);
                assert_eq!(*pixel, [r, g, b, 255], "packbits {packbits} ({x}, {y})");
            }
        }
    }

    #[test]
    fn a_tiff_whose_layout_changed_after_open_is_refused() {
        let bytes = |packbits| {
            let fixture = GeneratedTiff::with_compression(64, 64, 32, 1, packbits);
            let mut bytes = vec![0; usize::try_from(fixture.len()).unwrap()];
            fixture.read(0, &mut bytes);
            bytes
        };
        let shared = std::sync::Arc::new(std::sync::Mutex::new(bytes(false)));
        let mut session = ImageProvider::reader()
            .open(Box::new(crate::tests::Replaced(std::sync::Arc::clone(
                &shared,
            ))))
            .unwrap();
        let description = session.describe().unwrap();
        // Raw tiles, budgeted as a strip of rows, become compressed ones,
        // which would hold a whole tile row.
        *shared.lock().unwrap() = bytes(true);
        let target = DecodeTarget::Full;
        let contract = OutputContract::for_request(&description, 0, target, 1 << 20).unwrap();
        let mut sink = FrameBuf::new(contract);
        assert!(matches!(
            session.decode(&DecodeRequest { index: 0, target }, &mut sink),
            Err(ProviderError::Corrupt(_))
        ));
        assert!(matches!(
            session.decode_samples(&[0], &[0], &mut sink),
            Err(ProviderError::Corrupt(_))
        ));
    }

    #[test]
    fn a_16_bit_tiff_that_became_8_bit_after_open_is_refused() {
        let rgb = |bits| {
            let config = Config {
                photometric: 2,
                samples: 3,
                bits,
                ..Config::default()
            };
            tiled(64, 64, 32, config)
        };
        let shared = std::sync::Arc::new(std::sync::Mutex::new(rgb(16)));
        let mut session = ImageProvider::reader()
            .open(Box::new(crate::tests::Replaced(std::sync::Arc::clone(
                &shared,
            ))))
            .unwrap();
        let description = session.describe().unwrap();
        // Its 4-byte pixels would not fill the 8-byte ones it opened with.
        *shared.lock().unwrap() = rgb(8);
        let target = DecodeTarget::Full;
        let contract = OutputContract::for_request(&description, 0, target, 1 << 20).unwrap();
        let mut sink = FrameBuf::new(contract);
        assert!(matches!(
            session.decode(&DecodeRequest { index: 0, target }, &mut sink),
            Err(ProviderError::Corrupt(_))
        ));
        assert!(matches!(
            session.decode_samples(&[0], &[0], &mut sink),
            Err(ProviderError::Corrupt(_))
        ));
    }

    #[test]
    fn a_raw_preview_is_bounded_by_its_read_count() {
        let size = (24_000, 16_000);
        let reads = std::sync::Arc::default();
        let mut session = ImageProvider::reader()
            .open(Box::new(Counted {
                fixture: GeneratedTiff::new(size.0, size.1, 512, 1),
                reads: std::sync::Arc::clone(&reads),
            }))
            .unwrap();
        let frame = decode(&mut *session, DecodeTarget::Scaled(1024));
        // 1024 × 683 would read 683 rows from each of 47 tile columns: 32,101 spans.
        assert_eq!((frame.shape.width, frame.shape.height), (256, 171));
        let xs = sample_positions(0, size.0, 256);
        let ys = sample_positions(0, size.1, 171);
        for (pixel, (x, y)) in frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y))))
        {
            let [r, g, b] = pixel_at(x, y);
            assert_eq!(*pixel, [r, g, b, 255], "sample ({x}, {y})");
        }
        let reads = reads.lock().unwrap();
        let bytes: usize = reads.iter().map(|&(_, read)| read).sum();
        let pages: std::collections::HashSet<_> = reads
            .iter()
            .filter(|&&(_, read)| read != 0)
            .flat_map(|&(offset, read)| offset >> 12..=(offset + read as u64 - 1) >> 12)
            .collect();
        // The directory takes a few reads; the rest is one span per tile row sample.
        assert!(
            reads.len() as u64 <= MAX_PREVIEW_READS + 8,
            "{} reads",
            reads.len()
        );
        assert!(bytes < 12 << 20, "{bytes} bytes");
        // The page cache keeps whole pages: under 4% of the 1.1 GiB file.
        assert!(pages.len() << 12 < 48 << 20, "{} pages", pages.len());
    }

    /// A tiled TIFF whose sample `channel` at (x, y) is [`sample`], or
    /// [`level`] when 16 bits deep, stored raw or as literal PackBits runs.
    fn tiled(width: u32, height: u32, tile: u32, config: Config) -> Vec<u8> {
        let Config {
            photometric,
            samples,
            bits,
            planar,
            big_endian,
            packbits,
        } = config;
        let depth = u32::from(bits / 8);
        let (planes, interleaved) = if planar {
            (u32::from(samples), 1)
        } else {
            (1, u32::from(samples))
        };
        let cols = width.div_ceil(tile);
        let grid = cols * height.div_ceil(tile);
        let raw_bytes = tile * tile * interleaved * depth;
        let tile_bytes = if packbits {
            raw_bytes + raw_bytes.div_ceil(128)
        } else {
            raw_bytes
        };
        let count = usize::try_from(grid * planes).unwrap();
        let mut fields: Vec<(u16, u16, Vec<u32>)> = vec![
            (256, 4, vec![width]),
            (257, 4, vec![height]),
            (258, 3, vec![u32::from(bits); usize::from(samples)]),
            (259, 3, vec![if packbits { 32_773 } else { 1 }]),
            (262, 3, vec![u32::from(photometric)]),
            (277, 3, vec![u32::from(samples)]),
            (284, 3, vec![if planar { 2 } else { 1 }]),
            (322, 4, vec![tile]),
            (323, 4, vec![tile]),
            (324, 4, vec![0; count]),
            (325, 4, vec![tile_bytes; count]),
        ];
        if photometric != 5 && samples % 2 == 0 {
            fields.push((338, 3, vec![2]));
        }
        let short = |value: u16| {
            if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            }
        };
        let long = |value: u32| {
            if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            }
        };
        let width_of = |kind: u16| if kind == 3 { 2 } else { 4 };
        let outside = |(_, kind, values): &(u16, u16, Vec<u32>)| {
            let len = values.len() * width_of(*kind);
            if len > 4 { len } else { 0 }
        };
        let directory = 8 + 2 + 12 * fields.len() + 4;
        let data = directory + fields.iter().map(outside).sum::<usize>();
        let data = u32::try_from(data).unwrap();
        fields[9].2 = (0..grid * planes).map(|i| data + i * tile_bytes).collect();
        let mut head = if big_endian {
            b"MM\0\x2a".to_vec()
        } else {
            b"II\x2a\0".to_vec()
        };
        head.extend(long(8));
        let mut values = Vec::new();
        head.extend(short(u16::try_from(fields.len()).unwrap()));
        for (tag, kind, field) in &fields {
            let mut bytes: Vec<u8> = field
                .iter()
                .flat_map(|&value| match kind {
                    3 => short(u16::try_from(value).unwrap()).to_vec(),
                    _ => long(value).to_vec(),
                })
                .collect();
            head.extend(short(*tag));
            head.extend(short(*kind));
            head.extend(long(u32::try_from(field.len()).unwrap()));
            if bytes.len() > 4 {
                let at = u32::try_from(directory + values.len()).unwrap();
                head.extend(long(at));
                values.append(&mut bytes);
            } else {
                bytes.resize(4, 0);
                head.extend(bytes);
            }
        }
        head.extend([0; 4]);
        head.extend(values);
        assert_eq!(head.len(), data as usize);
        for plane in 0..planes {
            for ty in 0..height.div_ceil(tile) {
                for tx in 0..cols {
                    let mut raw = Vec::new();
                    for y in ty * tile..(ty + 1) * tile {
                        for x in tx * tile..(tx + 1) * tile {
                            for channel in 0..interleaved {
                                let channel = u16::try_from(plane + channel).unwrap();
                                let inside = x < width && y < height;
                                if depth == 1 {
                                    raw.push(if inside { sample(x, y, channel) } else { 0 });
                                } else {
                                    let value = if inside { level(x, y, channel) } else { 0 };
                                    raw.extend(short(value));
                                }
                            }
                        }
                    }
                    if packbits {
                        for run in raw.chunks(128) {
                            head.push(u8::try_from(run.len() - 1).unwrap());
                            head.extend(run);
                        }
                    } else {
                        head.extend(raw);
                    }
                }
            }
        }
        head
    }

    #[derive(Clone, Copy, Debug, Default)]
    struct Config {
        photometric: u16,
        samples: u16,
        bits: u16,
        planar: bool,
        big_endian: bool,
        packbits: bool,
    }

    fn sample(x: u32, y: u32, channel: u16) -> u8 {
        let [r, g, b] = pixel_at(x, y);
        [r, g, b, u8::try_from((x + 2 * y) % 256).unwrap()][usize::from(channel)]
    }

    /// The 16-bit sample of `channel` at (x, y): [`sample`] above a low
    /// byte of its own, so 8 bits cannot carry it.
    fn level(x: u32, y: u32, channel: u16) -> u16 {
        let low = u16::try_from((3 * x + 5 * y + u32::from(channel)) % 256).unwrap();
        u16::from(sample(x, y, channel)) << 8 | low
    }

    #[test]
    fn raw_tiled_layouts_sample_exact_pixels_and_others_fall_back() {
        let (width, height, tile) = (300, 200, 64);
        let config = |photometric, samples, bits, planar| Config {
            photometric,
            samples,
            bits,
            planar,
            ..Config::default()
        };
        // The sampled path, with partial tiles along the right and bottom.
        for (config, expected) in [
            (
                config(2, 3, 8, false),
                (|x, y| {
                    let [r, g, b] = pixel_at(x, y);
                    [r, g, b, 255]
                }) as fn(u32, u32) -> [u8; 4],
            ),
            (config(1, 1, 8, false), |x, y| {
                let gray = sample(x, y, 0);
                [gray, gray, gray, 255]
            }),
            (config(0, 1, 8, false), |x, y| {
                let gray = 255 - sample(x, y, 0);
                [gray, gray, gray, 255]
            }),
        ] {
            let bytes = tiled(width, height, tile, config);
            let mut session = ImageProvider::reader()
                .open(Box::new(crate::tests::Bytes(bytes)))
                .unwrap();
            assert!(session.sampled_region_limits().is_some(), "{config:?}");
            let full = decode(&mut *session, DecodeTarget::Full);
            let all = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
            for (pixel, (x, y)) in full.pixels.as_chunks::<4>().0.iter().zip(all) {
                assert_eq!(*pixel, expected(x, y), "{config:?} ({x}, {y})");
            }
            let scaled = decode(&mut *session, DecodeTarget::Scaled(100));
            assert_eq!((scaled.shape.width, scaled.shape.height), (100, 67));
            let xs = sample_positions(0, width, 100);
            let ys = sample_positions(0, height, 67);
            let grid = ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y)));
            for (pixel, (x, y)) in scaled.pixels.as_chunks::<4>().0.iter().zip(grid) {
                assert_eq!(*pixel, expected(x, y), "{config:?} ({x}, {y})");
            }
            let (xs, ys) = ([0, 63, 64, 255, 256, 299], [1, 127, 128, 199]);
            let mut sink = FrameBuf::new(OutputContract {
                size: lt_format_api::ExpectedSize::Exact {
                    width: 6,
                    height: 4,
                },
                format: lt_format_api::PixelFormat::Rgba8,
                alpha: lt_format_api::AlphaMode::Opaque,
                max_bytes: 1 << 10,
            });
            session.decode_samples(&xs, &ys, &mut sink).unwrap();
            let frame = sink.finish().unwrap();
            let grid = ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y)));
            for (pixel, (x, y)) in frame.pixels.as_chunks::<4>().0.iter().zip(grid) {
                assert_eq!(*pixel, expected(x, y), "{config:?} ({x}, {y})");
            }
        }
        // An alpha layout keeps the full-image adapter, which must agree
        // with the image crate's own decode.
        {
            let config = config(2, 4, 8, false);
            let bytes = tiled(width, height, tile, config);
            let expected = image::load_from_memory(&bytes).unwrap().to_rgba8();
            let mut session = ImageProvider::reader()
                .open(Box::new(crate::tests::Bytes(bytes)))
                .unwrap();
            assert!(session.sampled_region_limits().is_none(), "{config:?}");
            let full = decode(&mut *session, DecodeTarget::Full);
            assert_eq!((full.shape.width, full.shape.height), (width, height));
            assert_eq!(full.pixels, expected.into_raw(), "{config:?}");
        }
        // Tiled CMYK also keeps the full-image path, preserving raw Cmyk8 channels
        // for downstream ICC / colour management rather than naive RGBA expansion.
        {
            let config = config(5, 4, 8, false);
            let bytes = tiled(width, height, tile, config);
            let mut session = ImageProvider::reader()
                .open(Box::new(crate::tests::Bytes(bytes)))
                .unwrap();
            assert!(session.sampled_region_limits().is_none(), "{config:?}");
            let full = decode(&mut *session, DecodeTarget::Full);
            assert_eq!(full.shape.format, lt_format_api::PixelFormat::Cmyk8);
            assert_eq!((full.shape.width, full.shape.height), (width, height));
            let all = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
            for (pixel, (x, y)) in full.pixels.as_chunks::<4>().0.iter().zip(all) {
                assert_eq!(
                    *pixel,
                    [
                        sample(x, y, 0),
                        sample(x, y, 1),
                        sample(x, y, 2),
                        sample(x, y, 3),
                    ],
                    "{config:?} ({x}, {y})"
                );
            }
        }
    }

    /// The `Rgba16` pixel, little-endian, that a 16-bit `config` holds at
    /// (x, y): gray spread to three channels, opaque without alpha.
    fn deep_pixel(config: Config, x: u32, y: u32) -> [u8; 8] {
        let level = |channel| level(x, y, channel);
        let samples = match config.samples {
            1 => {
                let gray = if config.photometric == 0 {
                    u16::MAX - level(0)
                } else {
                    level(0)
                };
                [gray, gray, gray, u16::MAX]
            }
            3 => [level(0), level(1), level(2), u16::MAX],
            _ => [level(0), level(1), level(2), level(3)],
        };
        let mut pixel = [0; 8];
        for (bytes, sample) in pixel.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
            *bytes = sample.to_le_bytes();
        }
        pixel
    }

    #[test]
    fn sixteen_bit_tiled_tiffs_decode_to_rgba16_with_every_level() {
        let deep = |photometric, samples| Config {
            photometric,
            samples,
            bits: 16,
            ..Config::default()
        };
        let (width, height, tile) = (300, 200, 64);
        // Chunky gray and RGB take the sampled path, in either byte order,
        // raw or compressed; alpha and planar keep the full-image adapter.
        for (config, sampled) in [
            (deep(2, 3), true),
            (deep(1, 1), true),
            (deep(0, 1), true),
            (
                Config {
                    big_endian: true,
                    ..deep(2, 3)
                },
                true,
            ),
            (
                Config {
                    big_endian: true,
                    ..deep(0, 1)
                },
                true,
            ),
            (
                Config {
                    packbits: true,
                    ..deep(2, 3)
                },
                true,
            ),
            (deep(2, 4), false),
            (
                Config {
                    planar: true,
                    big_endian: true,
                    ..deep(2, 3)
                },
                false,
            ),
        ] {
            // Planar tiles need whole tile rows.
            let height = if config.planar { 192 } else { height };
            let bytes = tiled(width, height, tile, config);
            let mut session = ImageProvider::reader()
                .open(Box::new(crate::tests::Bytes(bytes)))
                .unwrap();
            let description = session.describe().unwrap();
            assert_eq!(description.format, PixelFormat::Rgba16, "{config:?}");
            assert_eq!(description.color.bit_depth, 16, "{config:?}");
            assert_eq!(
                session
                    .sampled_region_limits()
                    .map(|limits| limits.workspace),
                sampled.then_some(WORKSPACE + 512 * 512 * 8),
                "{config:?}"
            );
            let full = decode(&mut *session, DecodeTarget::Full);
            assert_eq!(full.shape.format, PixelFormat::Rgba16);
            let all = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
            for (pixel, (x, y)) in full.pixels.as_chunks::<8>().0.iter().zip(all) {
                assert_eq!(*pixel, deep_pixel(config, x, y), "{config:?} ({x}, {y})");
            }
            if !sampled {
                continue;
            }
            let scaled = decode(&mut *session, DecodeTarget::Scaled(100));
            assert_eq!((scaled.shape.width, scaled.shape.height), (100, 67));
            let xs = sample_positions(0, width, 100);
            let ys = sample_positions(0, height, 67);
            let grid = ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y)));
            for (pixel, (x, y)) in scaled.pixels.as_chunks::<8>().0.iter().zip(grid) {
                assert_eq!(*pixel, deep_pixel(config, x, y), "{config:?} ({x}, {y})");
            }
            let (xs, ys) = ([0, 63, 64, 255, 256, 299], [1, 127, 128, 199]);
            let mut sink = FrameBuf::new(OutputContract {
                size: lt_format_api::ExpectedSize::Exact {
                    width: 6,
                    height: 4,
                },
                format: PixelFormat::Rgba16,
                alpha: lt_format_api::AlphaMode::Opaque,
                max_bytes: 6 * 4 * 8,
            });
            session.decode_samples(&xs, &ys, &mut sink).unwrap();
            let frame = sink.finish().unwrap();
            let grid = ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y)));
            for (pixel, (x, y)) in frame.pixels.as_chunks::<8>().0.iter().zip(grid) {
                assert_eq!(*pixel, deep_pixel(config, x, y), "{config:?} ({x}, {y})");
            }
        }
    }

    #[test]
    fn a_16_bit_tiled_tiff_counts_8_bytes_a_pixel() {
        let config = Config {
            photometric: 2,
            samples: 3,
            bits: 16,
            ..Config::default()
        };
        let session = ImageProvider::reader()
            .open(Box::new(crate::tests::Bytes(tiled(300, 200, 64, config))))
            .unwrap();
        // A raw band of 256 KiB holds 109 rows of 300 Rgba16 pixels.
        assert_eq!(
            session.working_set(DecodeTarget::Full),
            Some(WORKSPACE + 109 * 300 * 8)
        );
        // A compressed band is a tile row of samples.
        let packed = Config {
            packbits: true,
            ..config
        };
        let session = ImageProvider::reader()
            .open(Box::new(crate::tests::Bytes(tiled(300, 200, 64, packed))))
            .unwrap();
        assert_eq!(
            session.working_set(DecodeTarget::Full),
            Some(WORKSPACE + 64 * 300 * 8)
        );
        assert_eq!(
            session.working_set(DecodeTarget::Scaled(100)),
            Some(WORKSPACE + 64 * 100 * 8)
        );
        // 1024-pixel compressed RGB16 tiles decode past the tiff crate's
        // 4 MiB chunk limit, so they keep the full-image adapter; gray ones
        // fit and are sampled.
        for (samples, sampled) in [(3, false), (1, true)] {
            let config = Config {
                photometric: if samples == 3 { 2 } else { 1 },
                samples,
                ..packed
            };
            let mut session = ImageProvider::reader()
                .open(Box::new(crate::tests::Bytes(tiled(1024, 40, 1024, config))))
                .unwrap();
            assert_eq!(session.sampled_region_limits().is_some(), sampled);
            let full = decode(&mut *session, DecodeTarget::Full);
            let all = (0..40).flat_map(|y| (0..1024).map(move |x| (x, y)));
            for (pixel, (x, y)) in full.pixels.as_chunks::<8>().0.iter().zip(all) {
                assert_eq!(*pixel, deep_pixel(config, x, y), "{config:?} ({x}, {y})");
            }
        }
    }

    #[test]
    fn planar_tiles_with_a_partial_bottom_row_are_refused_not_panicked_on() {
        let planar = |height| {
            tiled(
                300,
                height,
                64,
                Config {
                    photometric: 2,
                    samples: 3,
                    bits: 8,
                    planar: true,
                    ..Config::default()
                },
            )
        };
        let bytes = planar(200);
        assert!(std::panic::catch_unwind(|| image::load_from_memory(&bytes)).is_err());
        assert!(matches!(
            ImageProvider::reader().open(Box::new(crate::tests::Bytes(bytes))),
            Err(ProviderError::Unsupported)
        ));
        // Whole tile rows (with a partial right column) still decode.
        let bytes = planar(192);
        let expected = image::load_from_memory(&bytes).unwrap().to_rgba8();
        let mut session = ImageProvider::reader()
            .open(Box::new(crate::tests::Bytes(bytes)))
            .unwrap();
        let full = decode(&mut *session, DecodeTarget::Full);
        assert_eq!(full.pixels, expected.into_raw());
        let [r, g, b] = pixel_at(299, 191);
        assert_eq!(full.pixels[full.pixels.len() - 4..], [r, g, b, 255]);
    }
}
