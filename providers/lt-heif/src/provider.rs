use std::io;
use std::sync::Arc;

use libheif_rs::{
    ColorPrimaries, ColorProfileNCLX, ColorSpace, FileTypeResult, HeifContext, HeifError,
    HeifErrorCode, LibHeif, Reader, ReaderGrowStatus, RgbChroma, TransferCharacteristics,
    check_file_type,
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
        Self {
            info: ProviderInfo {
                id: "org.leafturn.heif".into(),
                version: format!(
                    "{} (libheif {major}.{minor}.{patch})",
                    env!("CARGO_PKG_VERSION")
                ),
                media: vec![MediaClass::Still],
                extensions: ["heic", "heif", "hif", "avif"].map(String::from).to_vec(),
            },
            heif: Arc::new(heif),
        }
    }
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

/// Maps NCLX metadata fields into the CICP metadata of the decoded RGBA8 pixels
/// produced by [`HeifSession::decode`].
///
/// `libheif` (`v1_17`–`v1_23`) decodes YCbCr into full-range RGB using the
/// source NCLX `matrix_coefficients` and `full_range_flag`, while leaving
/// `color_primaries` and `transfer_characteristics` unconverted. When the
/// encoded image is already RGB (`source_is_rgb`), libheif's decode is a
/// no-op on narrow-range codes, so the source `full_range_flag` is preserved.
fn cicp_from_nclx_fields(
    primaries: ColorPrimaries,
    transfer: TransferCharacteristics,
    full_range_flag: u8,
    source_is_rgb: bool,
) -> Cicp {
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
        full_range: if source_is_rgb {
            full_range_flag != 0
        } else {
            true
        },
    }
}

fn nclx_to_decoded_rgb_cicp(nclx: &ColorProfileNCLX, source_is_rgb: bool) -> Cicp {
    cicp_from_nclx_fields(
        nclx.color_primaries(),
        nclx.transfer_characteristics(),
        nclx.full_range_flag(),
        source_is_rgb,
    )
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
        let source_is_rgb = matches!(
            handle.preferred_decoding_colorspace(),
            Ok(ColorSpace::Rgb(_))
        );
        let cicp = handle
            .color_profile_nclx()
            .map(|nclx| nclx_to_decoded_rgb_cicp(&nclx, source_is_rgb));
        let bit_depth = handle.luma_bits_per_pixel();
        let description = Description {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha,
            frames: Vec::new(),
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
            // The decoded RGBA image plus libheif's YCbCr planes.
            peak_working_set: u64::from(width) * u64::from(height) * 6,
        };
        Ok(Box::new(HeifSession {
            heif: Arc::clone(&self.heif),
            context,
            description,
        }))
    }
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
        let image = self
            .heif
            .decode(&handle, ColorSpace::Rgb(RgbChroma::Rgba), None)
            .map_err(|error| map_error(&error))?;
        let planes = image.planes();
        let plane = planes.interleaved.ok_or_else(|| {
            ProviderError::Corrupt("libheif returned no interleaved plane".into())
        })?;
        if (plane.width, plane.height) != (width, height) || plane.storage_bits_per_pixel != 32 {
            return Err(ProviderError::Corrupt(format!(
                "decoded {}x{} at {} bits, described {width}x{height}",
                plane.width, plane.height, plane.storage_bits_per_pixel
            )));
        }
        sink.reserve(FrameShape {
            width: region.width,
            height: region.height,
            format: PixelFormat::Rgba8,
            alpha: self.description.alpha,
        })?;
        let row_bytes = region.width as usize * 4;
        let batch_rows = (WRITE_BATCH / row_bytes).max(1);
        let columns = region.x as usize * 4..region.x as usize * 4 + row_bytes;
        let mut rows = Vec::with_capacity(batch_rows * row_bytes);
        for first in (0..region.height).step_by(batch_rows) {
            rows.clear();
            let last = region
                .height
                .min(first + u32::try_from(batch_rows).unwrap_or(u32::MAX));
            for y in first..last {
                let start = (region.y + y) as usize * plane.stride;
                rows.extend_from_slice(&plane.data[start + columns.start..start + columns.end]);
            }
            sink.write_rows(first, &rows)?;
        }
        sink.commit()
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::ReadError;

    use super::*;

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
    fn nclx_preserves_narrow_range_only_when_source_is_already_rgb() {
        let narrow_rgb = cicp_from_nclx_fields(
            ColorPrimaries::SMPTE_EG_432_1,
            TransferCharacteristics::IEC_61966_2_1,
            0,
            true,
        );
        assert_eq!(
            narrow_rgb,
            Cicp {
                primaries: 12,
                transfer: 13,
                matrix: 0,
                full_range: false,
            }
        );

        let full_rgb = cicp_from_nclx_fields(
            ColorPrimaries::SMPTE_EG_432_1,
            TransferCharacteristics::IEC_61966_2_1,
            1,
            true,
        );
        assert!(full_rgb.full_range);

        let narrow_ycbcr = cicp_from_nclx_fields(
            ColorPrimaries::Unknown,
            TransferCharacteristics::Unknown,
            0,
            false,
        );
        assert_eq!(
            narrow_ycbcr,
            Cicp {
                primaries: 2,
                transfer: 2,
                matrix: 0,
                full_range: true,
            }
        );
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
