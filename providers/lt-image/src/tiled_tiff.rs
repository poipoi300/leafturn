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
    tags::{CompressionMethod, Tag},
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
const DECODE_READ_BYTES: u64 = 192 << 20;
const MAX_CHUNK_BYTES: usize = 4 << 20;
// Tile tables (including transient tag values), codec workspace and one chunk.
const WORKSPACE: u64 = 16 << 20;

pub(super) struct TiledTiff {
    source: Box<dyn ByteSource>,
    description: Description,
    limits: SampledRegionLimits,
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
        let color = ColorInfo {
            model: if layout.channels == 1 {
                ColorModel::Gray
            } else {
                ColorModel::Rgb
            },
            bit_depth: 8,
            cicp: None,
            icc_oversized,
            icc_cap_bytes: Some(u32::try_from(cap).expect("ICC cap fits u32")),
        };
        let mut description = describe(
            layout.size,
            WORKSPACE + super::MAX_DECODE_BYTES,
            PixelFormat::Rgba8,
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
            workspace: WORKSPACE + (SAMPLE_EDGE * SAMPLE_EDGE * 4) as u64,
            chunks: (!layout.raw).then(|| layout.chunk_limit()),
        };
        Ok(Ok(Self {
            source,
            description,
            limits,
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

pub(super) fn decode_cmyk(
    source: &dyn ByteSource,
    expected: (u32, u32),
) -> Result<Vec<u8>, ProviderError> {
    let mut limits = Limits::default();
    limits.decoding_buffer_size = usize::try_from(super::MAX_DECODE_BYTES * 2).expect("fits usize");
    limits.intermediate_buffer_size = limits.decoding_buffer_size;
    let mut decoder = Decoder::new(Input::new(source)?)
        .map(|decoder| decoder.with_limits(limits))
        .map_err(error)?;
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

fn error(cause: TiffError) -> ProviderError {
    match cause {
        TiffError::IoError(error) => io_error(error),
        TiffError::LimitsExceeded => ProviderError::LimitExceeded(Limit::Memory),
        TiffError::UnsupportedError(_) => ProviderError::Unsupported,
        other => ProviderError::Corrupt(other.to_string()),
    }
}

struct Layout {
    size: (u32, u32),
    tile: (u32, u32),
    cols: u32,
    channels: usize,
    raw: bool,
    invert: bool,
}

impl Layout {
    fn read(decoder: &mut Decoder<Input<'_>>) -> Result<Option<Self>, ProviderError> {
        if decoder.get_chunk_type() != ChunkType::Tile {
            return Ok(None);
        }
        let channels = match decoder.colortype().map_err(error)? {
            ColorType::Gray(8) => 1,
            ColorType::RGB(8) => 3,
            _ => return Ok(None),
        };
        let tag = |decoder: &mut Decoder<_>, tag, default| {
            decoder
                .find_tag_unsigned::<u16>(tag)
                .map(|value| value.unwrap_or(default))
                .map_err(error)
        };
        let samples = decoder
            .find_tag_unsigned_vec::<u16>(Tag::SampleFormat)
            .map_err(error)?;
        if usize::from(tag(decoder, Tag::SamplesPerPixel, 1)?) != channels
            || tag(decoder, Tag::PlanarConfiguration, 1)? != 1
            || samples.is_some_and(|values| values.iter().any(|&value| value != 1))
        {
            return Ok(None);
        }
        let compression =
            CompressionMethod::from_u16_exhaustive(tag(decoder, Tag::Compression, 1)?);
        match compression {
            CompressionMethod::None
            | CompressionMethod::LZW
            | CompressionMethod::Deflate
            | CompressionMethod::OldDeflate
            | CompressionMethod::PackBits => {}
            _ => return Ok(None),
        }
        let size = decoder.dimensions().map_err(error)?;
        let tile = decoder.chunk_dimensions();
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
        Ok(Some(Self {
            size,
            tile,
            cols,
            channels,
            raw: compression == CompressionMethod::None && tag(decoder, Tag::Predictor, 1)? == 1,
            invert: tag(decoder, Tag::PhotometricInterpretation, 1)? == 0,
        }))
    }
}

impl Session for TiledTiff {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn working_set(&self, target: DecodeTarget) -> Option<u64> {
        Some(
            WORKSPACE.saturating_add(match target {
                DecodeTarget::Full => {
                    u64::from(self.description.width) * u64::from(self.description.height) * 4
                }
                DecodeTarget::Scaled(edge) => u64::from(edge.min(MAX_SCALED_EDGE)).pow(2) * 4,
                DecodeTarget::Region(region) => u64::from(region.width)
                    .saturating_mul(u64::from(region.height))
                    .saturating_mul(4),
            }),
        )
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
        let (mut decoder, layout) = self.layout()?;
        self.write_samples(&mut decoder, &layout, xs, ys, sink)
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
            super::MAX_DECODE_BYTES,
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
        let (mut decoder, layout) = self.layout()?;
        loop {
            let xs = sample_positions(region.x, region.width, size.0);
            let ys = sample_positions(region.y, region.height, size.1);
            if layout.fits_sample_budget(&xs, &ys) {
                return self.write_samples(&mut decoder, &layout, &xs, &ys, sink);
            }
            if !matches!(request.target, DecodeTarget::Scaled(_)) {
                return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
            }
            size = scaled_size(native, size.0.max(size.1) / 2);
        }
    }
}

impl TiledTiff {
    fn layout(&self) -> Result<(Decoder<Input<'_>>, Layout), ProviderError> {
        let mut decoder = decoder(&*self.source)?;
        let layout = Layout::read(&mut decoder)?.ok_or(ProviderError::Unsupported)?;
        check_dimensions(
            layout.size,
            (self.description.width, self.description.height),
        )?;
        Ok((decoder, layout))
    }

    fn write_samples(
        &self,
        decoder: &mut Decoder<Input<'_>>,
        layout: &Layout,
        xs: &[u32],
        ys: &[u32],
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let width = u32::try_from(xs.len()).expect("bounded sample grid");
        let height = u32::try_from(ys.len()).expect("bounded sample grid");
        let length = rgba_bytes((width, height))?;
        sink.reserve(FrameShape {
            width,
            height,
            format: self.description.format,
            alpha: self.description.alpha,
        })?;
        let mut pixels = vec![0; usize::try_from(length).expect("bounded RGBA output")];
        let mut output = Output {
            xs,
            ys,
            pixels: &mut pixels,
        };
        if layout.raw {
            let offsets = decoder.get_tag_u64_vec(Tag::TileOffsets).map_err(error)?;
            let counts = decoder
                .get_tag_u64_vec(Tag::TileByteCounts)
                .map_err(error)?;
            layout.sample_raw(decoder.inner(), &offsets, &counts, &mut output)?;
        } else {
            layout.sample_chunks(decoder, &mut output)?;
        }
        sink.write_rows(0, &pixels)?;
        sink.commit()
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

struct Output<'a> {
    xs: &'a [u32],
    ys: &'a [u32],
    pixels: &'a mut [u8],
}

impl Output<'_> {
    fn row(&mut self, y: usize, x: Range<usize>) -> &mut [[u8; 4]] {
        let start = y * self.xs.len();
        self.pixels[4 * (start + x.start)..4 * (start + x.end)]
            .as_chunks_mut()
            .0
    }
}

impl Layout {
    fn sample_raw(
        &self,
        source: &mut Input<'_>,
        offsets: &[u64],
        counts: &[u64],
        output: &mut Output<'_>,
    ) -> Result<(), ProviderError> {
        let stride = self.tile.0 as usize * self.channels;
        let tile_bytes = stride * self.tile.1 as usize;
        let mut row = vec![0; stride];
        for (tx, ty, xs, ys) in self.tiles(output.xs, output.ys) {
            let index = (ty * self.cols + tx) as usize;
            let (&offset, &length) =
                offsets.get(index).zip(counts.get(index)).ok_or_else(|| {
                    ProviderError::Corrupt("TIFF tile table changed after open".into())
                })?;
            if length < tile_bytes as u64 || offset.checked_add(tile_bytes as u64).is_none() {
                return Err(ProviderError::Truncated);
            }
            let left = tx * self.tile.0;
            let top = ty * self.tile.1;
            let first = (output.xs[xs.start] - left) as usize * self.channels;
            let count = (output.xs[xs.end - 1] - output.xs[xs.start] + 1) as usize * self.channels;
            for y in ys {
                let sample = (output.ys[y] - top) as usize * stride + first;
                source.read_pixels(offset + sample as u64, &mut row[first..first + count])?;
                self.copy_row(&row, left, y, xs.clone(), output, self.invert);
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
            return row * ys.len() as u64 * self.channels as u64 <= DECODE_READ_BYTES - (8 << 20);
        }
        self.chunk_limit().fits(xs, ys)
    }

    fn chunk_limit(&self) -> RegionChunks {
        RegionChunks {
            width: self.tile.0,
            height: self.tile.1,
            count: MAX_COMPRESSED_PREVIEW_WORK
                / (u64::from(self.tile.0) * u64::from(self.tile.1) * self.channels as u64),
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
        for (tx, ty, xs, ys) in self.tiles(output.xs, output.ys) {
            let index = ty * self.cols + tx;
            let (width, _) = decoder.chunk_data_dimensions(index);
            let DecodingResult::U8(chunk) = decoder.read_chunk(index).map_err(error)? else {
                return Err(ProviderError::Unsupported);
            };
            let stride = width as usize * self.channels;
            for y in ys {
                let sample = (output.ys[y] - ty * self.tile.1) as usize * stride;
                self.copy_row(
                    &chunk[sample..sample + stride],
                    tx * self.tile.0,
                    y,
                    xs.clone(),
                    output,
                    false,
                );
            }
        }
        Ok(())
    }

    fn copy_row(
        &self,
        row: &[u8],
        left: u32,
        y: usize,
        xs: Range<usize>,
        output: &mut Output<'_>,
        invert: bool,
    ) {
        let positions = &output.xs[xs.clone()];
        for (&x, pixel) in positions.iter().zip(output.row(y, xs)) {
            let i = (x - left) as usize * self.channels;
            *pixel = if self.channels == 3 {
                [row[i], row[i + 1], row[i + 2], 255]
            } else {
                let gray = if invert { 255 - row[i] } else { row[i] };
                [gray, gray, gray, 255]
            };
        }
    }

    fn tiles<'a>(
        &self,
        xs: &'a [u32],
        ys: &'a [u32],
    ) -> impl Iterator<Item = (u32, u32, Range<usize>, Range<usize>)> + use<'a> {
        let (width, height) = self.tile;
        tile_runs(ys, height).flat_map(move |(ty, ys)| {
            tile_runs(xs, width).map(move |(tx, xs)| (tx, ty, xs, ys.clone()))
        })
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
}
