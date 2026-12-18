use std::io;
use std::sync::Arc;

use libheif_rs::{
    Chroma, ColorPrimaries, ColorProfileNCLX, ColorSpace, CompressionFormat, FileTypeResult,
    HeifContext, HeifError, HeifErrorCode, LibHeif, Reader, ReaderGrowStatus, RgbChroma,
    TransferCharacteristics, check_file_type,
};
use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, Cicp, ColorInfo, ColorModel, DecodeModes, DecodeRequest,
    DecodeTarget, Description, FormatProvider, FrameShape, FrameSink, Limit, MAX_ICC_PROFILE_BYTES,
    MAX_READ_BYTES, MediaClass, PixelFormat, ProbeResult, ProviderError, ProviderInfo, Region,
    Session,
};

/// Bytes of output rows handed to the sink per call.
const WRITE_BATCH: usize = 256 << 10;

/// The libheif provider. Constructing it initialises libheif and loads its
/// plugins, which must happen before the worker confines itself.
pub struct HeifProvider {
    info: ProviderInfo,
    heif: Arc<LibHeif>,
    /// Whether the loaded libheif has an AV1 decoder.
    av1: bool,
}

impl std::fmt::Debug for HeifProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeifProvider")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Default for HeifProvider {
    fn default() -> Self {
        let heif = LibHeif::new();
        let [major, minor, patch] = heif.version();
        let av1 = !heif
            .decoder_descriptors(1, Some(CompressionFormat::Av1))
            .is_empty();
        Self {
            info: ProviderInfo {
                id: "org.leafturn.heif".into(),
                version: format!(
                    "{} (libheif {major}.{minor}.{patch})",
                    env!("CARGO_PKG_VERSION")
                ),
                media: vec![MediaClass::Still],
                extensions: extensions(av1),
            },
            heif: Arc::new(heif),
            av1,
        }
    }
}

/// The file extensions this build opens: AVIF only when libheif can decode
/// AV1, so a build without one leaves `.avif` pages to another provider.
fn extensions(av1: bool) -> Vec<String> {
    let mut extensions = vec!["heic", "heif", "hif"];
    if av1 {
        extensions.push("avif");
    }
    extensions.into_iter().map(String::from).collect()
}

/// Whether the `ftyp` major brand is `avif`, the one AVIF brand libheif
/// reports as supported; its images need an AV1 decoder.
fn is_avif_brand(head: &[u8]) -> bool {
    head.get(4..8) == Some(b"ftyp") && head.get(8..12) == Some(b"avif")
}

/// libheif's reader callbacks over bounded `read_at` calls.
///
/// Any oversized `colr` box (`rICC`/`prof`) found during the pre-scan has its
/// 4-byte box type masked to `free` on the fly so libheif skips its payload
/// via `seek` without allocating multi-megabyte C++ or Rust buffers.
struct SourceReader {
    source: Box<dyn ByteSource>,
    position: u64,
    len: u64,
    masked_colr_offsets: Vec<u64>,
}

impl Reader for SourceReader {
    fn position(&mut self) -> u64 {
        self.position
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = self.position;
        let mut filled = 0;
        while filled < buf.len() {
            let end = buf.len().min(filled + MAX_READ_BYTES as usize);
            let read = self
                .source
                .read_at(self.position, &mut buf[filled..end])
                .map_err(io::Error::other)?;
            if read == 0 {
                break;
            }
            filled += read;
            self.position += read as u64;
        }
        let read_end = start.saturating_add(filled as u64);
        for &offset in &self.masked_colr_offsets {
            let mask_end = offset.saturating_add(4);
            let overlap_start = start.max(offset);
            let overlap_end = read_end.min(mask_end);
            if overlap_start < overlap_end {
                for pos in overlap_start..overlap_end {
                    let buf_idx = usize::try_from(pos - start).expect("bounded read buffer");
                    let mask_idx = usize::try_from(pos - offset).expect("4-byte mask");
                    buf[buf_idx] = b"free"[mask_idx];
                }
            }
        }
        Ok(filled)
    }

    fn seek(&mut self, position: u64) -> io::Result<u64> {
        self.position = position;
        Ok(position)
    }

    fn wait_for_file_size(&mut self, target_size: u64) -> ReaderGrowStatus {
        if target_size <= self.len {
            ReaderGrowStatus::SizeReached
        } else {
            ReaderGrowStatus::SizeBeyondEof
        }
    }
}

struct IccScan {
    /// Offsets of the 4-byte `colr` box type for every `rICC`/`prof` box whose
    /// payload exceeds the cap.
    oversized_colr_type_offsets: Vec<u64>,
    /// True when the primary item's ICC profile exceeded the cap (or when an
    /// oversized `rICC`/`prof` box exists and primary-item mapping is absent).
    primary_icc_oversized: bool,
}

fn read_exact_at(source: &dyn ByteSource, mut offset: u64, buf: &mut [u8]) -> Option<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let read = source.read_at(offset, &mut buf[filled..]).ok()?;
        if read == 0 {
            return None;
        }
        filled += read;
        offset = offset.checked_add(read as u64)?;
    }
    Some(())
}

/// Bounded ISOBMFF box header walk (`meta -> iprp -> ipco/ipma` + `pitm`) that
/// inspects `colr` (`rICC`/`prof`) payload lengths before libheif allocates
/// them. Reads only box headers and tiny property-association tables.
///
/// Counts children per container up to `MAX_CHILDREN_PER_BOX` (above libheif's
/// 100-child default limit) plus a total header cap, and fails closed with
/// `LimitExceeded(Memory)` before `HeifContext::read_from_reader` runs if any
/// scanned container exceeds the cap. This keeps the crate compatible with
/// `libheif` 1.17 (which lacks `heif_security_limits`) while preventing
/// box-padded `colr` payloads from slipping past the pre-scan on any version.
fn scan_oversized_icc_boxes(
    source: &dyn ByteSource,
    len: u64,
    cap: usize,
) -> Result<IccScan, ProviderError> {
    const MAX_CHILDREN_PER_BOX: usize = 256;
    const MAX_TOTAL_BOXES: usize = 4096;
    const MAX_IPMA_BYTES: usize = 64 << 10;

    let mut scan = IccScan {
        oversized_colr_type_offsets: Vec::new(),
        primary_icc_oversized: false,
    };
    let cap_u64 = cap as u64;
    let mut visited = 0usize;

    let step_budget = |children: &mut usize, visited: &mut usize| -> Result<(), ProviderError> {
        if *children >= MAX_CHILDREN_PER_BOX || *visited >= MAX_TOTAL_BOXES {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        *children += 1;
        *visited += 1;
        Ok(())
    };

    let read_box_header = |pos: u64, end: u64| -> Option<([u8; 4], u64, u64)> {
        if pos.checked_add(8)? > end {
            return None;
        }
        let mut hdr = [0u8; 8];
        read_exact_at(source, pos, &mut hdr)?;
        let size32 = u64::from(u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]));
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (hdr_len, box_end) = match size32 {
            0 => (8u64, end),
            1 => {
                if pos.checked_add(16)? > end {
                    return None;
                }
                let mut ext = [0u8; 8];
                read_exact_at(source, pos + 8, &mut ext)?;
                let size64 = u64::from_be_bytes(ext);
                if size64 < 16 {
                    return None;
                }
                (16u64, pos.checked_add(size64)?)
            }
            n if n >= 8 => (8u64, pos.checked_add(n)?),
            _ => return None,
        };
        (box_end <= end && box_end >= pos + hdr_len).then_some((kind, hdr_len, box_end))
    };

    let mut primary_item: Option<u32> = None;
    let mut oversized_props: Vec<u16> = Vec::new();
    let mut ipma_spans: Vec<(u64, u64)> = Vec::new();

    let mut pos = 0u64;
    let mut top_children = 0usize;
    while pos < len {
        step_budget(&mut top_children, &mut visited)?;
        let Some((kind, hdr_len, box_end)) = read_box_header(pos, len) else {
            break;
        };
        if &kind == b"meta" {
            let mut mpos = pos.saturating_add(hdr_len).saturating_add(4);
            let mut meta_children = 0usize;
            while mpos < box_end {
                step_budget(&mut meta_children, &mut visited)?;
                let Some((mkind, mhdr, mend)) = read_box_header(mpos, box_end) else {
                    break;
                };
                if &mkind == b"pitm" {
                    let payload_start = mpos + mhdr;
                    let payload_len = mend - payload_start;
                    if payload_len >= 6 {
                        let mut buf = [0u8; 8];
                        let want = usize::try_from(payload_len.min(8)).unwrap_or(6);
                        if read_exact_at(source, payload_start, &mut buf[..want]).is_some() {
                            primary_item = if buf[0] == 0 {
                                Some(u32::from(u16::from_be_bytes([buf[4], buf[5]])))
                            } else if want >= 8 {
                                Some(u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]))
                            } else {
                                None
                            };
                        }
                    }
                } else if &mkind == b"iprp" {
                    let mut rpos = mpos + mhdr;
                    let mut iprp_children = 0usize;
                    while rpos < mend {
                        step_budget(&mut iprp_children, &mut visited)?;
                        let Some((rkind, rhdr, rend)) = read_box_header(rpos, mend) else {
                            break;
                        };
                        if &rkind == b"ipco" {
                            let mut cpos = rpos + rhdr;
                            let mut ipco_children = 0usize;
                            let mut prop_index: u16 = 0;
                            while cpos < rend {
                                step_budget(&mut ipco_children, &mut visited)?;
                                let Some((ckind, chdr, cend)) = read_box_header(cpos, rend) else {
                                    break;
                                };
                                prop_index = prop_index.saturating_add(1);
                                if &ckind == b"colr" {
                                    let payload_start = cpos + chdr;
                                    if cend.saturating_sub(payload_start) >= 4 {
                                        let mut ctype = [0u8; 4];
                                        if read_exact_at(source, payload_start, &mut ctype)
                                            .is_some()
                                            && (&ctype == b"rICC" || &ctype == b"prof")
                                        {
                                            let icc_len = cend - payload_start - 4;
                                            if icc_len > cap_u64 {
                                                scan.oversized_colr_type_offsets.push(cpos + 4);
                                                oversized_props.push(prop_index);
                                            }
                                        }
                                    }
                                }
                                cpos = cend;
                            }
                        } else if &rkind == b"ipma" {
                            let start = rpos + rhdr;
                            if rend.saturating_sub(start) <= MAX_IPMA_BYTES as u64 {
                                ipma_spans.push((start, rend));
                            }
                        }
                        rpos = rend;
                    }
                }
                mpos = mend;
            }
        }
        pos = box_end;
    }

    if oversized_props.is_empty() {
        return Ok(scan);
    }

    if let Some(primary) = primary_item
        && !ipma_spans.is_empty()
    {
        let mut saw_primary = false;
        for (start, end) in ipma_spans {
            let Ok(byte_len) = usize::try_from(end - start) else {
                continue;
            };
            let mut data = vec![0u8; byte_len];
            if read_exact_at(source, start, &mut data).is_none() || data.len() < 8 {
                continue;
            }
            let version = data[0];
            let long_prop = (data[3] & 1) != 0;
            let entry_count = u32::from_be_bytes([data[4], data[5], data[6], data[7]]).min(4096);
            let mut cur = 8usize;
            for _ in 0..entry_count {
                let item_id = if version < 1 {
                    if cur + 2 > data.len() {
                        break;
                    }
                    let id = u32::from(u16::from_be_bytes([data[cur], data[cur + 1]]));
                    cur += 2;
                    id
                } else {
                    if cur + 4 > data.len() {
                        break;
                    }
                    let id = u32::from_be_bytes([
                        data[cur],
                        data[cur + 1],
                        data[cur + 2],
                        data[cur + 3],
                    ]);
                    cur += 4;
                    id
                };
                if cur >= data.len() {
                    break;
                }
                let assoc_count = usize::from(data[cur]);
                cur += 1;
                if item_id == primary {
                    saw_primary = true;
                }
                for _ in 0..assoc_count {
                    let prop = if long_prop {
                        if cur + 2 > data.len() {
                            break;
                        }
                        let raw = u16::from_be_bytes([data[cur], data[cur + 1]]);
                        cur += 2;
                        raw & 0x7fff
                    } else {
                        if cur >= data.len() {
                            break;
                        }
                        let raw = u16::from(data[cur]);
                        cur += 1;
                        raw & 0x7f
                    };
                    if item_id == primary && oversized_props.contains(&prop) {
                        scan.primary_icc_oversized = true;
                    }
                }
            }
        }
        if !saw_primary {
            scan.primary_icc_oversized = true;
        }
    } else {
        scan.primary_icc_oversized = true;
    }

    Ok(scan)
}

/// Maps NCLX metadata fields into the CICP metadata of the decoded RGBA pixels
/// produced by [`HeifSession::decode`].
///
/// `libheif` (`v1_17`–`v1_23`) decodes YCbCr into full-range RGB using the
/// source NCLX `matrix_coefficients` and `full_range_flag`, while leaving
/// `color_primaries` and `transfer_characteristics` unconverted. On `v1_17`,
/// `preferred_decoding_colorspace()` also reports `ColorSpace::Rgb(_)` for
/// identity-matrix (`matrix_coefficients == 0`) YCbCr where `Op_YCbCr_to_RGB`
/// still expands limited range, so decoded RGBA output always reports
/// `matrix = 0` and `full_range = true` to avoid double range expansion.
fn cicp_from_nclx_fields(primaries: ColorPrimaries, transfer: TransferCharacteristics) -> Cicp {
    let primaries = match primaries {
        ColorPrimaries::Unknown => 2,
        other => u8::try_from(other as u32).unwrap_or(2),
    };
    let transfer = match transfer {
        TransferCharacteristics::Unknown => 2,
        other => u8::try_from(other as u32).unwrap_or(2),
    };
    Cicp {
        primaries,
        transfer,
        matrix: 0,
        full_range: true,
    }
}

fn nclx_to_decoded_rgb_cicp(nclx: &ColorProfileNCLX) -> Cicp {
    cicp_from_nclx_fields(nclx.color_primaries(), nclx.transfer_characteristics())
}

fn map_error(error: &HeifError) -> ProviderError {
    match error.code {
        HeifErrorCode::InputDoesNotExist => ProviderError::Truncated,
        HeifErrorCode::UnsupportedFileType => ProviderError::Unsupported,
        HeifErrorCode::UnsupportedFeature => {
            ProviderError::DependencyMissing(error.message.clone())
        }
        HeifErrorCode::MemoryAllocationError => ProviderError::LimitExceeded(Limit::Memory),
        _ => ProviderError::Corrupt(error.to_string()),
    }
}

impl FormatProvider for HeifProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        _name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        // libheif says AVIF is supported whether or not it has an AV1 decoder.
        if !self.av1 && is_avif_brand(head) {
            return Ok(ProbeResult::NOT_MINE);
        }
        Ok(match check_file_type(head) {
            FileTypeResult::Supported => ProbeResult {
                score: 90,
                media: MediaClass::Still,
                access: AccessClass::Random,
            },
            FileTypeResult::No | FileTypeResult::Unsupported | FileTypeResult::MayBe => {
                ProbeResult::NOT_MINE
            }
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let len = source.len().ok_or(ProviderError::Unsupported)?;
        let icc_scan = scan_oversized_icc_boxes(&*source, len, MAX_ICC_PROFILE_BYTES)?;
        let reader = SourceReader {
            source,
            position: 0,
            len,
            masked_colr_offsets: icc_scan.oversized_colr_type_offsets,
        };
        let context =
            HeifContext::read_from_reader(Box::new(reader)).map_err(|error| map_error(&error))?;
        let handle = context
            .primary_image_handle()
            .map_err(|error| map_error(&error))?;
        let alpha = match (handle.has_alpha_channel(), handle.is_premultiplied_alpha()) {
            (false, _) => AlphaMode::Opaque,
            (true, false) => AlphaMode::Straight,
            (true, true) => AlphaMode::Premultiplied,
        };
        let (width, height) = (handle.width(), handle.height());
        let (icc_profile, icc_oversized) = if icc_scan.primary_icc_oversized {
            (None, true)
        } else {
            match handle.color_profile_raw() {
                Some(profile) if profile.data.len() > MAX_ICC_PROFILE_BYTES => (None, true),
                Some(profile) => (Some(profile.data), false),
                None => (None, false),
            }
        };
        let cicp = handle
            .color_profile_nclx()
            .map(|nclx| nclx_to_decoded_rgb_cicp(&nclx));
        let bit_depth = handle.luma_bits_per_pixel();
        // libheif reports -1, read here as 255, when it cannot tell, as for
        // an overlay it composes at 8 bits.
        let deep = [bit_depth, handle.chroma_bits_per_pixel()]
            .iter()
            .any(|bits| (9..=16).contains(bits));
        // Only a deep decode's working set depends on the coded planes.
        let planes = if deep {
            handle.preferred_decoding_colorspace().ok()
        } else {
            None
        };
        let description = Description {
            width,
            height,
            format: if deep {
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
            color: ColorInfo {
                model: ColorModel::Rgb,
                bit_depth,
                cicp,
                icc_oversized,
                icc_cap_bytes: Some(
                    u32::try_from(MAX_ICC_PROFILE_BYTES).expect("ICC cap fits u32"),
                ),
            },
            modes: DecodeModes {
                full: true,
                scaled: false,
                region: true,
            },
            vector: false,
            peak_working_set: peak_working_set(width, height, deep, alpha, planes),
        };
        Ok(Box::new(HeifSession {
            heif: Arc::clone(&self.heif),
            context,
            description,
        }))
    }
}

/// The decoded RGBA image plus libheif's YCbCr planes, which every decode
/// makes whole, a region's too. The host refuses a decode whose working set
/// exceeds its budget, so a canvas too large to count stays undecoded.
///
/// A deep image decodes to 16-bit RGB. libheif 1.23.7 peaked at 9.4 bytes a
/// pixel converting an opaque 10-bit 4:2:0 photo of 4032x3024, and at 15.6
/// with alpha and 18.3 at 4:4:4, which convert through a planar RGB copy;
/// other or unknown planes count as the latter.
fn peak_working_set(
    width: u32,
    height: u32,
    deep: bool,
    alpha: AlphaMode,
    planes: Option<ColorSpace>,
) -> u64 {
    let per_pixel = match (deep, alpha, planes) {
        (false, ..) => 6,
        (true, AlphaMode::Opaque, Some(ColorSpace::YCbCr(Chroma::C420))) => 10,
        (true, ..) => 19,
    };
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(per_pixel)
}

struct HeifSession {
    heif: Arc<LibHeif>,
    context: HeifContext<'static>,
    description: Description,
}

impl Session for HeifSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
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
        let handle = self
            .context
            .primary_image_handle()
            .map_err(|error| map_error(&error))?;
        let format = self.description.format;
        let opaque = self.description.alpha == AlphaMode::Opaque;
        // An opaque deep image skips libheif's alpha plane; the sink fills it.
        let (chroma, storage) = match (format, opaque) {
            (PixelFormat::Rgba16, true) => (RgbChroma::HdrRgbLe, 48),
            (PixelFormat::Rgba16, false) => (RgbChroma::HdrRgbaLe, 64),
            _ => (RgbChroma::Rgba, 32),
        };
        let image = self
            .heif
            .decode(&handle, ColorSpace::Rgb(chroma), None)
            .map_err(|error| map_error(&error))?;
        let planes = image.planes();
        let plane = planes.interleaved.ok_or_else(|| {
            ProviderError::Corrupt("libheif returned no interleaved plane".into())
        })?;
        let bits = plane.bits_per_pixel;
        let depth_matches = if format == PixelFormat::Rgba16 {
            (9..=16).contains(&bits)
        } else {
            bits == 8
        };
        if (plane.width, plane.height) != (width, height)
            || plane.storage_bits_per_pixel != storage
            || !depth_matches
        {
            return Err(ProviderError::Corrupt(format!(
                "decoded {}x{} at {bits} of {} bits, described {width}x{height} {format:?}",
                plane.width, plane.height, plane.storage_bits_per_pixel
            )));
        }
        sink.reserve(FrameShape {
            width: region.width,
            height: region.height,
            format,
            alpha: self.description.alpha,
        })?;
        let pixel_bytes = usize::from(storage / 8);
        let row_bytes = region.width as usize * format.bytes_per_pixel() as usize;
        let batch_rows = (WRITE_BATCH / row_bytes).max(1);
        let columns =
            region.x as usize * pixel_bytes..(region.x + region.width) as usize * pixel_bytes;
        let mut rows = Vec::with_capacity(batch_rows * row_bytes);
        for first in (0..region.height).step_by(batch_rows) {
            rows.clear();
            let last = region
                .height
                .min(first + u32::try_from(batch_rows).unwrap_or(u32::MAX));
            for y in first..last {
                let start = (region.y + y) as usize * plane.stride;
                let decoded = &plane.data[start + columns.start..start + columns.end];
                if format == PixelFormat::Rgba16 {
                    widen_row(decoded, bits, opaque, &mut rows);
                } else {
                    rows.extend_from_slice(decoded);
                }
            }
            sink.write_rows(first, &rows)?;
        }
        sink.commit()
    }
}

/// Appends libheif's little-endian `bits`-deep RGB or RGBA samples to `out`
/// as full-scale 16-bit RGBA, repeating the top bits below so that the
/// deepest level becomes 65535, and opaque alpha when `opaque`.
fn widen_row(decoded: &[u8], bits: u8, opaque: bool, out: &mut Vec<u8>) {
    let mask = u16::MAX >> (16 - bits);
    let widen = |pair: &[u8; 2]| {
        let sample = u16::from_le_bytes(*pair) & mask;
        let wide = (u32::from(sample) << (16 - bits)) | (u32::from(sample) >> (2 * bits - 16));
        u16::try_from(wide)
            .expect("a widened sample fits 16 bits")
            .to_le_bytes()
    };
    let channels = if opaque { 3 } else { 4 };
    for pixel in decoded.chunks_exact(channels * 2) {
        for pair in pixel.as_chunks::<2>().0 {
            out.extend_from_slice(&widen(pair));
        }
        if opaque {
            out.extend_from_slice(&[0xff, 0xff]);
        }
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::ReadError;

    use super::*;

    #[test]
    fn the_working_set_of_any_canvas_is_counted_without_overflow() {
        let c420 = Some(ColorSpace::YCbCr(Chroma::C420));
        let shallow =
            |width, height| peak_working_set(width, height, false, AlphaMode::Opaque, c420);
        assert_eq!(shallow(16, 12), 16 * 12 * 6);
        assert_eq!(shallow(32_768, 32_768), 6 << 30);
        assert_eq!(shallow(u32::MAX, u32::MAX), u64::MAX);
        let opaque = peak_working_set(4032, 3024, true, AlphaMode::Opaque, c420);
        assert_eq!(opaque, 4032 * 3024 * 10);
        assert!(
            opaque < 128 << 20,
            "an opaque 12 Mpx photo fits the host's workspace"
        );
        for (alpha, planes) in [
            (AlphaMode::Straight, c420),
            (AlphaMode::Opaque, Some(ColorSpace::YCbCr(Chroma::C444))),
            (AlphaMode::Opaque, Some(ColorSpace::Monochrome)),
            (AlphaMode::Opaque, None),
        ] {
            assert_eq!(peak_working_set(16, 12, true, alpha, planes), 16 * 12 * 19);
        }
    }

    #[test]
    fn deep_samples_widen_to_full_scale_16_bits() {
        let le = |samples: &[u16]| -> Vec<u8> {
            samples
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect()
        };
        let mut out = Vec::new();
        widen_row(&le(&[0, 1023, 512, 0xfc00 | 513]), 10, false, &mut out);
        assert_eq!(out, le(&[0, 0xffff, 0x8020, 0x8060]));
        out.clear();
        widen_row(&le(&[4095, 1, 2048]), 12, true, &mut out);
        assert_eq!(out, le(&[0xffff, 0x0010, 0x8008, 0xffff]));
        out.clear();
        widen_row(&le(&[0xabcd, 0, 1, 0xffff]), 16, false, &mut out);
        assert_eq!(out, le(&[0xabcd, 0, 1, 0xffff]));
    }

    struct Bytes(Vec<u8>);

    impl ByteSource for Bytes {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            if buf.len() > MAX_READ_BYTES as usize {
                return Err(ReadError::TooLarge);
            }
            let start = usize::try_from(offset).unwrap().min(self.0.len());
            let count = buf.len().min(self.0.len() - start);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    #[test]
    fn readers_stay_within_the_read_bound_and_report_growth() {
        let mut reader = SourceReader {
            source: Box::new(Bytes(vec![5; 3 << 20])),
            position: 0,
            len: 3 << 20,
            masked_colr_offsets: Vec::new(),
        };
        let mut buf = vec![0; (3 << 20) + 10];
        #[expect(
            deprecated,
            reason = "libheif-rs still calls `read` through `read_exact`"
        )]
        let read = reader.read(&mut buf).unwrap();
        assert_eq!(read, 3 << 20);
        assert_eq!(reader.position(), 3 << 20);
        assert_eq!(reader.seek(7).unwrap(), 7);
        assert!(matches!(
            reader.wait_for_file_size(3 << 20),
            ReaderGrowStatus::SizeReached
        ));
        assert!(matches!(
            reader.wait_for_file_size((3 << 20) + 1),
            ReaderGrowStatus::SizeBeyondEof
        ));
    }

    #[test]
    fn libheif_errors_map_to_typed_errors() {
        let error = |code| HeifError {
            code,
            sub_code: libheif_rs::HeifErrorSubCode::Unspecified,
            message: "m".into(),
        };
        assert_eq!(
            map_error(&error(HeifErrorCode::InputDoesNotExist)),
            ProviderError::Truncated
        );
        assert_eq!(
            map_error(&error(HeifErrorCode::UnsupportedFileType)),
            ProviderError::Unsupported
        );
        assert_eq!(
            map_error(&error(HeifErrorCode::UnsupportedFeature)),
            ProviderError::DependencyMissing("m".into())
        );
        assert_eq!(
            map_error(&error(HeifErrorCode::MemoryAllocationError)),
            ProviderError::LimitExceeded(Limit::Memory)
        );
        assert!(matches!(
            map_error(&error(HeifErrorCode::InvalidInput)),
            ProviderError::Corrupt(_)
        ));
    }

    #[test]
    fn sources_without_a_length_or_heif_bytes_are_refused() {
        struct Unsized;
        impl ByteSource for Unsized {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
                Ok(0)
            }
        }
        let mut provider = HeifProvider::default();
        assert_eq!(
            provider.open(Box::new(Unsized)).err(),
            Some(ProviderError::Unsupported)
        );
        assert!(
            provider
                .open(Box::new(Bytes(b"\0\0\0\x18ftypheic garbage".to_vec())))
                .is_err()
        );
        assert_eq!(
            provider.probe(b"\x89PNG\r\n\x1a\n", None).unwrap(),
            ProbeResult::NOT_MINE
        );
        assert!(format!("{provider:?}").contains("org.leafturn.heif"));
        assert!(provider.info().version.contains("libheif 1."));
    }

    #[test]
    fn avif_is_claimed_only_with_an_av1_decoder() {
        assert_eq!(extensions(false), ["heic", "heif", "hif"]);
        assert_eq!(extensions(true), ["heic", "heif", "hif", "avif"]);
        let avif = b"\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf";
        let heic = b"\0\0\0\x1cftypheic\0\0\0\0heicmif1miaf";
        assert!(is_avif_brand(avif));
        assert!(!is_avif_brand(heic) && !is_avif_brand(b"\0\0\0\x1cftyp"));
        assert!(!is_avif_brand(b"\0\0\0\x1cmoovavif"));

        let mut provider = HeifProvider {
            av1: false,
            ..HeifProvider::default()
        };
        assert_eq!(provider.probe(avif, None).unwrap(), ProbeResult::NOT_MINE);
        assert_eq!(provider.probe(heic, None).unwrap().score, 90);
        provider.av1 = true;
        assert_eq!(provider.probe(avif, None).unwrap().score, 90);
    }

    #[test]
    fn nclx_maps_primaries_and_transfer_to_full_range_decoded_rgb() {
        let p3 = cicp_from_nclx_fields(
            ColorPrimaries::SMPTE_EG_432_1,
            TransferCharacteristics::IEC_61966_2_1,
        );
        assert_eq!(
            p3,
            Cicp {
                primaries: 12,
                transfer: 13,
                matrix: 0,
                full_range: true,
            }
        );

        let unknown =
            cicp_from_nclx_fields(ColorPrimaries::Unknown, TransferCharacteristics::Unknown);
        assert_eq!(
            unknown,
            Cicp {
                primaries: 2,
                transfer: 2,
                matrix: 0,
                full_range: true,
            }
        );
    }

    #[test]
    fn icc_box_scanner_handles_box_sizes_pitm_v1_ipma_v1_and_truncations() {
        fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let size = u32::try_from(8 + payload.len()).unwrap();
            let mut out = Vec::with_capacity(size as usize);
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        }

        fn make_large_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let size = u64::try_from(16 + payload.len()).unwrap();
            let mut out = Vec::with_capacity(usize::try_from(size).unwrap());
            out.extend_from_slice(&1u32.to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(payload);
            out
        }

        // 1. Version-1 pitm (4-byte item_id=42), largesize-1 colr (prof, oversized),
        //    and version-1 ipma with long_prop (flags=1, 2-byte property index=1).
        let mut colr_payload = b"prof".to_vec();
        colr_payload.extend_from_slice(&[1u8; 64]);
        let colr = make_large_box(b"colr", &colr_payload);
        let ipco = make_box(b"ipco", &colr);
        let mut ipma_payload = vec![1, 0, 0, 1]; // version=1, flags=1 (long_prop)
        ipma_payload.extend_from_slice(&1u32.to_be_bytes()); // entry_count = 1
        ipma_payload.extend_from_slice(&42u32.to_be_bytes()); // item_id = 42
        ipma_payload.push(1); // assoc_count = 1
        ipma_payload.extend_from_slice(&(0x8000u16 | 1).to_be_bytes()); // essential + prop 1
        let ipma = make_box(b"ipma", &ipma_payload);
        let mut iprp_payload = ipco;
        iprp_payload.extend_from_slice(&ipma);
        let iprp = make_box(b"iprp", &iprp_payload);

        let mut pitm_payload = vec![1, 0, 0, 0]; // version=1
        pitm_payload.extend_from_slice(&42u32.to_be_bytes());
        let pitm = make_box(b"pitm", &pitm_payload);

        // Size-0 to-EOF meta box!
        let mut meta = Vec::new();
        meta.extend_from_slice(&0u32.to_be_bytes());
        meta.extend_from_slice(b"meta\0\0\0\0");
        meta.extend_from_slice(&pitm);
        meta.extend_from_slice(&iprp);

        let source = Bytes(meta);
        let scan = scan_oversized_icc_boxes(&source, source.len().unwrap(), 32).unwrap();
        assert_eq!(scan.oversized_colr_type_offsets.len(), 1);
        assert!(scan.primary_icc_oversized);

        // 2. Oversized colr with NO pitm/ipma falls back conservatively to oversized=true.
        let small_colr = make_box(b"colr", &[b'r', b'I', b'C', b'C', 0, 1, 2, 3, 4]);
        let ipco_only = make_box(b"ipco", &small_colr);
        let iprp_only = make_box(b"iprp", &ipco_only);
        let mut meta_no_pitm = vec![0, 0, 0, 0];
        meta_no_pitm.extend_from_slice(&iprp_only);
        let box_no_pitm = make_box(b"meta", &meta_no_pitm);
        let scan2 =
            scan_oversized_icc_boxes(&Bytes(box_no_pitm.clone()), box_no_pitm.len() as u64, 2)
                .unwrap();
        assert!(scan2.primary_icc_oversized);

        // 3. Oversized colr with ipma that does NOT list the primary item -> saw_primary=false.
        let mut ipma_other = vec![0, 0, 0, 0]; // version=0, short prop
        ipma_other.extend_from_slice(&1u32.to_be_bytes());
        ipma_other.extend_from_slice(&99u16.to_be_bytes()); // different item_id
        ipma_other.push(1);
        ipma_other.push(1);
        let mut iprp_other_p = make_box(b"ipco", &small_colr);
        iprp_other_p.extend_from_slice(&make_box(b"ipma", &ipma_other));
        let mut meta_other = vec![0, 0, 0, 0];
        meta_other.extend_from_slice(&make_box(b"pitm", &[0, 0, 0, 0, 0, 1])); // primary = 1
        meta_other.extend_from_slice(&make_box(b"iprp", &iprp_other_p));
        let box_other = make_box(b"meta", &meta_other);
        let scan3 =
            scan_oversized_icc_boxes(&Bytes(box_other.clone()), box_other.len() as u64, 2).unwrap();
        assert!(scan3.primary_icc_oversized);

        // 4. Truncated / malformed headers (size < 8, largesize < 16, truncated pitm/ipma, EOF).
        assert!(read_exact_at(&Bytes(vec![1, 2]), 0, &mut [0u8; 4]).is_none());
        for malformed in [
            vec![0, 0, 0, 4, b'f', b'r', b'e', b'e'], // size < 8
            vec![0, 0, 0, 1, b'f', b'r', b'e', b'e', 0, 0, 0, 0, 0, 0, 0, 12], // largesize < 16
            vec![0, 0, 0, 1, b'f', b'r', b'e', b'e', 0, 0], // truncated largesize
            vec![0, 0, 0, 1],                         // truncated header < 8
        ] {
            let s = scan_oversized_icc_boxes(&Bytes(malformed.clone()), malformed.len() as u64, 16)
                .unwrap();
            assert!(!s.primary_icc_oversized);
        }

        // Truncated pitm v1 (only 6 bytes instead of 8) + truncated ipma variants.
        for ipma_bad in [
            vec![0, 0, 0, 0],                         // < 8 bytes
            vec![0, 0, 0, 0, 0, 0, 0, 1, 0],          // v0 truncated item_id
            vec![1, 0, 0, 0, 0, 0, 0, 1, 0, 0],       // v1 truncated item_id
            vec![0, 0, 0, 0, 0, 0, 0, 1, 0, 1],       // missing assoc_count
            vec![0, 0, 0, 1, 0, 0, 0, 1, 0, 1, 1, 0], // long_prop truncated
            vec![0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1],    // short_prop truncated
        ] {
            let mut r = make_box(b"ipco", &small_colr);
            r.extend_from_slice(&make_box(b"ipma", &ipma_bad));
            let mut m = vec![0, 0, 0, 0];
            m.extend_from_slice(&make_box(b"pitm", &[0, 0, 0, 0, 0, 1]));
            m.extend_from_slice(&make_box(b"iprp", &r));
            let b = make_box(b"meta", &m);
            let _ = scan_oversized_icc_boxes(&Bytes(b.clone()), b.len() as u64, 2).unwrap();
        }
        // Truncated child inside meta/iprp/ipco and pitm v1 short payload.
        let mut m_trunc = vec![0, 0, 0, 0];
        m_trunc.extend_from_slice(&make_box(b"pitm", &[1, 0, 0, 0, 0, 1])); // v1 with only 6 bytes
        m_trunc.extend_from_slice(&make_box(b"iprp", &[0, 0, 0, 4, b'x', b'x', b'x', b'x']));
        let mut ipco_bad = vec![0, 0, 0, 4, b'x', b'x', b'x', b'x'];
        ipco_bad.insert(0, 0);
        let mut m2 = vec![0, 0, 0, 0];
        m2.extend_from_slice(&make_box(
            b"iprp",
            &make_box(b"ipco", &[0, 0, 0, 4, b'a', b'b', b'c', b'd']),
        ));
        m2.extend_from_slice(&[0, 0, 0, 4, b'b', b'a', b'd', b'!']);
        for payload in [make_box(b"meta", &m_trunc), make_box(b"meta", &m2)] {
            let _ =
                scan_oversized_icc_boxes(&Bytes(payload.clone()), payload.len() as u64, 2).unwrap();
        }
    }

    #[test]
    fn icc_box_scanner_fails_closed_when_child_budget_exceeded() {
        let mut inner = Vec::new();
        for _ in 0..257 {
            inner.extend_from_slice(&8u32.to_be_bytes());
            inner.extend_from_slice(b"free");
        }
        // Wrap 257 `free` boxes inside `meta` (FullBox: 8-byte header + 4-byte version/flags).
        let meta_size = u32::try_from(12 + inner.len()).unwrap();
        let mut meta = Vec::with_capacity(meta_size as usize);
        meta.extend_from_slice(&meta_size.to_be_bytes());
        meta.extend_from_slice(b"meta\0\0\0\0");
        meta.extend_from_slice(&inner);

        let source = Bytes(meta);
        assert_eq!(
            scan_oversized_icc_boxes(&source, source.len().unwrap(), MAX_ICC_PROFILE_BYTES).err(),
            Some(ProviderError::LimitExceeded(Limit::Memory))
        );
    }
}
