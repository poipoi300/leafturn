//! Scaled IDCT for JPEG previews. Native detail stays on the standard decoder.

use std::io::Read as _;

use lt_format_api::{
    AlphaMode, ByteSource, FrameShape, FrameSink, Limit, PixelFormat, ProviderError, SourceReader,
};
use oxiarc_jpeg::{
    CodingProcess, DecodeLimits, DecodeOptions, Decoder, EntropyCoding, ImageInfo, JpegError,
    PixelFormat as JpegPixels, Scale,
};

use super::{CHUNK, check_dimensions, io_error, rgba_bytes, tiled_tiff::scaled_size};

pub(super) const MAX_WORKSPACE: u64 = 128 << 20;
pub(super) const MAX_ENCODED: u64 = 32 << 20;
// APP and COM descriptors and their transient vector growth.
pub(super) const METADATA_WORKSPACE: u64 = 128 << 10;
const MAX_METADATA_SEGMENTS: u16 = 256;

#[derive(Clone, Copy)]
pub(super) struct ScaledJpeg {
    info: ImageInfo,
    /// The first scan carries every component, so the full decoder emits
    /// pixels per MCU row instead of buffering the image's coefficients.
    interleaved: bool,
}

impl ScaledJpeg {
    pub(super) fn probe(source: &dyn ByteSource, dimensions: (u32, u32)) -> Option<Self> {
        let encoded = checked_input(source).ok()?;
        let mut decoder = decoder(&encoded, Scale::ONE_EIGHTH, MAX_WORKSPACE);
        let info = decoder.read_info().ok()?;
        if info.entropy != EntropyCoding::Huffman
            || !matches!(
                info.process,
                CodingProcess::Baseline
                    | CodingProcess::ExtendedSequential
                    | CodingProcess::Progressive
            )
        {
            return None;
        }
        let scan_components = first_scan_components(&encoded)?;
        let interleaved = scan_components == info.num_components;
        (dimensions == (u32::from(info.width), u32::from(info.height)))
            .then_some(Self { info, interleaved })
    }

    pub(super) fn supports_scaled(self) -> bool {
        matches!(
            self.info.pixel_format(),
            JpegPixels::L8 | JpegPixels::Rgb8 | JpegPixels::Cmyk8
        )
    }

    pub(super) fn is_cmyk(self) -> bool {
        matches!(
            self.info.pixel_format(),
            JpegPixels::Cmyk8 | JpegPixels::Cmyk16
        )
    }

    pub(super) fn is_progressive(self) -> bool {
        self.info.process == CodingProcess::Progressive
    }

    fn scale(self, edge: u32) -> Scale {
        let long = u32::from(self.info.width.max(self.info.height));
        let edge = edge.clamp(1, long);
        [
            Scale::ONE_EIGHTH,
            Scale::ONE_QUARTER,
            Scale::ONE_HALF,
            Scale::FULL,
        ]
        .into_iter()
        .find(|scale| (long * u32::from(scale.numerator())).div_ceil(8) >= edge)
        .unwrap()
    }

    pub(super) fn working_set(self, edge: u32) -> u64 {
        // Each plane holds u16 samples at the scaled size, followed by a
        // packed u8 RGB/L8 output. Progressive scans retain native coefficients.
        let (w, h) = (u32::from(self.info.width), u32::from(self.info.height));
        let padded = (u64::from(w) + 31) * (u64::from(h) + 31);
        let scale = u64::from(self.scale(edge).numerator());
        let channels = u64::from(self.info.num_components);
        let scaled = padded * scale * scale / 64;
        3 * scaled * channels
            + (1 << 20)
            + if self.is_progressive() {
                self.coefficient_bytes()
            } else {
                0
            }
    }

    fn coefficient_bytes(self) -> u64 {
        // The decoder stores each MCU-padded block as 64 i32 coefficients.
        self.blocks() * 64 * 4
    }

    /// Coefficients the native decoder keeps for the whole image: every
    /// block of a progressive frame, or of a sequential one whose first scan
    /// lacks a component, as 64 i16 values until the last scan arrives.
    pub(super) fn full_coefficient_bytes(self) -> u64 {
        if self.interleaved && !self.is_progressive() {
            return 0;
        }
        self.blocks() * 64 * 2
    }

    /// MCU-padded 8×8 blocks across all components.
    fn blocks(self) -> u64 {
        let (hmax, vmax) = self.info.subsampling;
        let cols = u64::from(self.info.width).div_ceil(8 * u64::from(hmax));
        let rows = u64::from(self.info.height).div_ceil(8 * u64::from(vmax));
        let blocks = self
            .info
            .components()
            .iter()
            .map(|c| u64::from(c.h) * u64::from(c.v))
            .sum::<u64>();
        cols * rows * blocks
    }

    pub(super) fn decode(
        self,
        source: &dyn ByteSource,
        edge: u32,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if edge == 0 {
            return Err(ProviderError::OutputRejected("scaled edge of 0".into()));
        }
        if self.working_set(edge) > MAX_WORKSPACE {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        let encoded = checked_input(source)?;
        let mut decoder = decoder(&encoded, self.scale(edge), self.working_set(edge));
        let info = decoder.read_info().map_err(error)?;
        let size = (u32::from(info.width), u32::from(info.height));
        check_dimensions(
            size,
            (u32::from(self.info.width), u32::from(self.info.height)),
        )?;
        if self.info.process != info.process
            || self.info.components() != info.components()
            || self.info.pixel_format() != info.pixel_format()
        {
            return Err(ProviderError::Corrupt(
                "JPEG coding changed after open".into(),
            ));
        }
        let (width, height) = scaled_size(size, edge);
        rgba_bytes((width, height))?;
        let (sw, sh) = (info.scaled_width, info.scaled_height);
        let format = if self.is_cmyk() {
            PixelFormat::Cmyk8
        } else {
            PixelFormat::Rgba8
        };
        sink.reserve(FrameShape {
            width,
            height,
            format,
            alpha: AlphaMode::Opaque,
        })?;
        let pixels = decoder.decode().map_err(error)?;
        let channels = info.output_components();
        if pixels.len() != sw as usize * sh as usize * channels {
            return Err(ProviderError::Corrupt("wrong JPEG sample count".into()));
        }
        let sample = |i: u32, output: u32, input: u32| {
            usize::try_from((2 * u64::from(i) + 1) * u64::from(input) / (2 * u64::from(output)))
                .unwrap()
        };
        let mut row = vec![0; width as usize * 4];
        for y in 0..height {
            let offset = sample(y, height, sh) * sw as usize * channels;
            for (x, pixel) in (0..width).zip(row.as_chunks_mut::<4>().0) {
                let i = offset + sample(x, width, sw) * channels;
                *pixel = match channels {
                    1 => [pixels[i], pixels[i], pixels[i], 255],
                    3 => [pixels[i], pixels[i + 1], pixels[i + 2], 255],
                    4 => [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]],
                    _ => {
                        return Err(ProviderError::Corrupt(format!(
                            "unexpected JPEG component count {channels}"
                        )));
                    }
                };
            }
            sink.write_rows(y, &row)?;
        }
        sink.commit()
    }

    pub(super) fn decode_full_cmyk(
        self,
        source: &dyn ByteSource,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let size = (u32::from(self.info.width), u32::from(self.info.height));
        rgba_bytes(size)?;
        let workspace = self.working_set(size.0.max(size.1)).min(MAX_WORKSPACE);
        let encoded = checked_input(source)?;
        let mut decoder = decoder(&encoded, Scale::FULL, workspace);
        let info = decoder.read_info().map_err(error)?;
        check_dimensions((u32::from(info.width), u32::from(info.height)), size)?;
        if !matches!(info.pixel_format(), JpegPixels::Cmyk8 | JpegPixels::Cmyk16) {
            return Err(ProviderError::Corrupt(
                "JPEG colour format changed after open".into(),
            ));
        }
        sink.reserve(FrameShape {
            width: size.0,
            height: size.1,
            format: PixelFormat::Cmyk8,
            alpha: AlphaMode::Opaque,
        })?;
        let pixels = decoder.decode().map_err(error)?;
        let expected = size.0 as usize * size.1 as usize * 4;
        if pixels.len() != expected {
            return Err(ProviderError::Corrupt(
                "wrong CMYK JPEG sample count".into(),
            ));
        }
        sink.write_rows(0, &pixels)?;
        sink.commit()
    }
}

pub(super) fn reader(source: &dyn ByteSource) -> Result<SourceReader<'_>, ProviderError> {
    let size = source.len().unwrap_or(MAX_ENCODED);
    if size > MAX_ENCODED {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    // One extra byte allows an EOF check and rejects a source that grows.
    Ok(SourceReader::new(source, CHUNK).with_read_budget(size + 1))
}

fn checked_input(source: &dyn ByteSource) -> Result<Vec<u8>, ProviderError> {
    let mut encoded = Vec::new();
    reader(source)?
        .read_to_end(&mut encoded)
        .map_err(io_error)?;
    let mut input = encoded.as_slice();
    let mut remaining = MAX_METADATA_SEGMENTS;
    // The decoder retains APP and COM records across scans. Inspect all marker
    // segments, including those following entropy-coded data.
    while let Some(start) = input.iter().position(|&byte| byte == 0xff) {
        input = &input[start + 1..];
        let Some(marker) = input.iter().position(|&byte| byte != 0xff) else {
            break;
        };
        let kind = input[marker];
        input = &input[marker + 1..];
        match kind {
            0xd9 => break,
            // Stuffed byte, temporary marker, restart markers and SOI have no payload.
            0 | 1 | 0xd0..=0xd8 => continue,
            0xe0..=0xef | 0xfe => {
                remaining = remaining
                    .checked_sub(1)
                    .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
            }
            _ => {}
        }
        let length = input
            .first_chunk::<2>()
            .copied()
            .map(u16::from_be_bytes)
            .ok_or(ProviderError::Truncated)?;
        if length < 2 {
            return Err(ProviderError::Corrupt("invalid JPEG marker length".into()));
        }
        input = input
            .get(usize::from(length)..)
            .ok_or(ProviderError::Truncated)?;
    }
    Ok(encoded)
}

/// Components in the first scan, from the marker segments that precede it.
fn first_scan_components(encoded: &[u8]) -> Option<u8> {
    if encoded.get(..2) != Some(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2;
    loop {
        match *encoded.get(at..at + 5)? {
            // Fill bytes may pad any marker.
            [0xff, 0xff, ..] => at += 1,
            [0xff, 0xda, high, low, count]
                if (1..=4).contains(&count)
                    && u16::from_be_bytes([high, low]) == 6 + 2 * u16::from(count) =>
            {
                return Some(count);
            }
            // zune-jpeg 0.5.15 consumes one byte too many on a 6-byte APP0 segment.
            [0xff, 0xe0, 0, 6, _] => return None,
            [0xff, marker, high, low, _]
                if !matches!(
                    marker,
                    0 | 1 | 0xc3 | 0xc5..=0xcb | 0xcd..=0xcf | 0xd0..=0xda | 0xde | 0xdf
                ) =>
            {
                let length = u16::from_be_bytes([high, low]);
                if length < 2 {
                    return None;
                }
                at += 2 + usize::from(length);
            }
            _ => return None,
        }
    }
}

fn decoder(encoded: &[u8], scale: Scale, workspace: u64) -> Decoder<&[u8]> {
    Decoder::with_options(
        encoded,
        DecodeOptions {
            limits: DecodeLimits {
                max_input_bytes: encoded.len() as u64,
                max_coefficient_bytes: workspace,
                max_output_bytes: workspace,
                ..DecodeLimits::strict()
            },
            scale,
            ..DecodeOptions::default()
        },
    )
}

fn error(cause: JpegError) -> ProviderError {
    match cause {
        JpegError::Io(error) => io_error(error),
        JpegError::UnexpectedEof { .. } => ProviderError::Truncated,
        JpegError::LimitExceeded(_) => ProviderError::LimitExceeded(Limit::Memory),
        other => ProviderError::Corrupt(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use oxiarc_jpeg::{
        EncodeOptions, EncodeProcess, InputColor, Subsampling, encode_to_vec_with_options,
    };

    use super::{ScaledJpeg, first_scan_components};
    use crate::tests::Bytes;

    #[test]
    fn the_first_scan_header_names_its_components() {
        // SOI, a COM segment, a fill byte and SOS with three components.
        let interleaved = [
            0xff, 0xd8, 0xff, 0xfe, 0, 3, b'x', 0xff, 0xff, 0xda, 0, 12, 3,
        ];
        assert_eq!(first_scan_components(&interleaved), Some(3));
        let single = [0xff, 0xd8, 0xff, 0xda, 0, 8, 1];
        assert_eq!(first_scan_components(&single), Some(1));
        // Restart marker before scan, missing marker, truncation, missing SOI,
        // 6-byte APP0 (zune-jpeg desync), bad SOS length, zero components, short segment.
        for malformed in [
            &[0xff, 0xd8, 0xff, 0xd0, 0, 8, 1][..],
            &[0xff, 0xd8, 0, 0xda, 0, 8, 1],
            &[0xff, 0xd8, 0xff, 0xfe, 0, 9, 0, 0, 0],
            &[0x00, 0xd8, 0xff, 0xda, 0, 8, 1],
            &[
                0xff, 0xd8, 0xff, 0xe0, 0, 6, 0, 0, 0, 0, 0xff, 0xda, 0, 12, 3,
            ],
            &[
                0xff, 0xd8, 0xff, 0xda, 0, 10, 3, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xda, 0, 8, 1,
            ],
            &[
                0xff, 0xd8, 0xff, 0xda, 0, 6, 0, 0, 0, 0, 0xff, 0xda, 0, 8, 1,
            ],
            &[0xff, 0xd8, 0xff, 0xfe, 0, 1, 0],
            &[
                0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0, 16, 0, 16, 1, 1, 0x11, 0, 0xff, 0xc3, 0, 11,
                8, 0, 16, 0, 16, 1, 1, 0x11, 0, 0xff, 0xda, 0, 8, 1,
            ],
        ] {
            assert_eq!(first_scan_components(malformed), None);
        }
    }

    #[test]
    fn leading_lossless_or_desync_markers_fall_back_from_scaled_probe() {
        let rgb = vec![128_u8; 16 * 16 * 3];
        let options = EncodeOptions {
            process: EncodeProcess::Progressive,
            subsampling: Subsampling::S420,
            ..EncodeOptions::default()
        };
        let progressive =
            encode_to_vec_with_options(&rgb, 16, 16, InputColor::Rgb, &options).unwrap();
        // Leading 3-component SOF3 (lossless) segment right after SOI.
        let sof3 = [
            0xff, 0xc3, 0x00, 17, 8, 0, 16, 0, 16, 3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1,
        ];
        // Pre-SOF TEM (0xff 0x01) or 6-byte APP0 desync smuggling a 1-component SOF0
        // ahead of a multi-component progressive frame.
        let sof0_luma = [0xff, 0xc0, 0x00, 11, 8, 0, 16, 0, 16, 1, 1, 0x11, 0];
        let mut tem_smuggle = vec![0xff, 0x01, 0x00, 0x0f];
        tem_smuggle.extend_from_slice(&sof0_luma);
        let mut app0_smuggle = vec![0xff, 0xe0, 0x00, 0x06, 0, 0, 0, 0];
        app0_smuggle.extend_from_slice(&sof0_luma);
        for prefix in [&sof3[..], &tem_smuggle[..], &app0_smuggle[..]] {
            let mut crafted = Vec::with_capacity(progressive.len() + prefix.len());
            crafted.extend_from_slice(&progressive[..2]);
            crafted.extend_from_slice(prefix);
            crafted.extend_from_slice(&progressive[2..]);
            assert!(ScaledJpeg::probe(&Bytes(crafted), (16, 16)).is_none());
        }
    }
}
