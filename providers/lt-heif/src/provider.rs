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

struct BoxScan {
    /// Offsets of the 4-byte `colr` box type for every `rICC`/`prof` box whose
    /// payload exceeds the cap.
    oversized_colr_type_offsets: Vec<u64>,
    /// True when the primary item's ICC profile exceeded the cap (or when an
    /// oversized `rICC`/`prof` box exists and primary-item mapping is absent).
    primary_icc_oversized: bool,
    /// Bytes of every item's data as `iloc` locates them, which bounds the
    /// coded data a decode reads; the source's length when `iloc` is missing,
    /// over [`MAX_ILOC_BYTES`] or malformed.
    item_bytes: u64,
}

/// The largest `iloc` box payload the scan reads.
const MAX_ILOC_BYTES: u64 = 64 << 10;

/// The most `iloc` extents the scan adds up.
const MAX_ILOC_EXTENTS: u32 = 1 << 16;

/// Bytes of item data an `iloc` payload locates, clamped to the source's
/// `len`; an extent of length 0 runs to the end of the source. `None` for
/// a version or field size the box cannot have, a truncated table, or more
/// than [`MAX_ILOC_EXTENTS`] extents.
fn iloc_item_bytes(iloc: &[u8], len: u64) -> Option<u64> {
    let (&[version, _, _, _, sizes, more], mut rest) = iloc.split_first_chunk()?;
    let offset_size = sizes >> 4;
    let length_size = sizes & 15;
    let base_size = more >> 4;
    let index_size = if version == 0 { 0 } else { more & 15 };
    if version > 2
        || [offset_size, length_size, base_size, index_size]
            .iter()
            .any(|size| ![0, 4, 8].contains(size))
    {
        return None;
    }
    // Reads the next big-endian field of `size` bytes.
    let mut field = |size: u8| -> Option<u64> {
        let (bytes, tail) = rest.split_at_checked(usize::from(size))?;
        rest = tail;
        Some(
            bytes
                .iter()
                .fold(0, |value, &byte| value << 8 | u64::from(byte)),
        )
    };
    let id_size = if version == 2 { 4 } else { 2 };
    let mut extents = 0;
    let mut bytes = 0u64;
    for _ in 0..field(id_size)? {
        field(id_size)?;
        if version > 0 {
            field(2)?; // construction method
        }
        field(2)?; // data reference index
        let base = field(base_size)?;
        for _ in 0..field(2)? {
            extents += 1;
            if extents > MAX_ILOC_EXTENTS {
                return None;
            }
            field(index_size)?;
            let offset = base.saturating_add(field(offset_size)?);
            let length = match field(length_size)? {
                0 => len.saturating_sub(offset),
                length => length,
            };
            bytes = bytes.saturating_add(length);
        }
    }
    Some(bytes.min(len))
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
/// them. Reads only box headers and tiny property-association tables, and
/// `iloc` to count the item data a decode may read.
///
/// Counts children per container up to `MAX_CHILDREN_PER_BOX` (above libheif's
/// 100-child default limit) plus a total header cap, and fails closed with
/// `LimitExceeded(Memory)` before `HeifContext::read_from_reader` runs if any
/// scanned container exceeds the cap. This keeps the crate compatible with
/// `libheif` 1.17 (which lacks `heif_security_limits`) while preventing
/// box-padded `colr` payloads from slipping past the pre-scan on any version.
fn scan_boxes(source: &dyn ByteSource, len: u64, cap: usize) -> Result<BoxScan, ProviderError> {
    const MAX_CHILDREN_PER_BOX: usize = 256;
    const MAX_TOTAL_BOXES: usize = 4096;
    const MAX_IPMA_BYTES: usize = 64 << 10;

    let mut scan = BoxScan {
        oversized_colr_type_offsets: Vec::new(),
        primary_icc_oversized: false,
        item_bytes: len,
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

    // libheif reads the first `iloc` of a `meta` box, and 1.23 the last
    // top-level `meta`. The item data counts only when the walk saw every box
    // and found one of each, so a decoy `iloc` can't stand in for the one
    // libheif decodes.
    let mut iloc_span: Option<(u64, u64)> = None;
    let mut metas = 0u32;
    let mut ilocs = 0u32;
    let mut walked_whole = true;
    let mut primary_item: Option<u32> = None;
    let mut oversized_props: Vec<u16> = Vec::new();
    let mut ipma_spans: Vec<(u64, u64)> = Vec::new();

    let mut pos = 0u64;
    let mut top_children = 0usize;
    while pos < len {
        step_budget(&mut top_children, &mut visited)?;
        let Some((kind, hdr_len, box_end)) = read_box_header(pos, len) else {
            walked_whole = false;
            break;
        };
        if &kind == b"meta" {
            metas += 1;
            let mut mpos = pos.saturating_add(hdr_len).saturating_add(4);
            let mut meta_children = 0usize;
            while mpos < box_end {
                step_budget(&mut meta_children, &mut visited)?;
                let Some((mkind, mhdr, mend)) = read_box_header(mpos, box_end) else {
                    walked_whole = false;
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
                } else if &mkind == b"iloc" {
                    ilocs += 1;
                    iloc_span = Some((mpos + mhdr, mend));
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

    if let Some((start, end)) = iloc_span
        && walked_whole
        && metas == 1
        && ilocs == 1
        && end - start <= MAX_ILOC_BYTES
    {
        let mut iloc = vec![0; usize::try_from(end - start).expect("a bounded iloc box")];
        if read_exact_at(source, start, &mut iloc).is_some()
            && let Some(bytes) = iloc_item_bytes(&iloc, len)
        {
            scan.item_bytes = bytes;
        }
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
        let scan = scan_boxes(&*source, len, MAX_ICC_PROFILE_BYTES)?;
        let reader = SourceReader {
            source,
            position: 0,
            len,
            masked_colr_offsets: scan.oversized_colr_type_offsets,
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
        let (icc_profile, icc_oversized) = if scan.primary_icc_oversized {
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
        let peak_working_set = peak_working_set(
            self.heif.version(),
            Decode {
                deep,
                alpha: alpha != AlphaMode::Opaque,
                planes: handle.preferred_decoding_colorspace().ok(),
            },
            u64::from(width) * u64::from(height),
            scan.item_bytes,
        );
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
            peak_working_set,
        };
        Ok(Box::new(HeifSession {
            heif: Arc::clone(&self.heif),
            context,
            description,
        }))
    }
}

/// What a decode asks of libheif, which sets its peak memory.
#[derive(Clone, Copy, Debug)]
struct Decode {
    /// 16-bit output: RGB for an opaque image, RGBA with alpha. Otherwise
    /// 8-bit RGBA.
    deep: bool,
    alpha: bool,
    /// The coded planes, as libheif prefers to decode them.
    planes: Option<ColorSpace>,
}

/// libheif's peak decode memory in bytes a pixel, for an opaque image and
/// for one with alpha.
#[derive(Clone, Copy, Debug)]
struct Peak {
    opaque: u64,
    alpha: u64,
}

const fn peak(opaque: u64, alpha: u64) -> Peak {
    Peak { opaque, alpha }
}

/// libheif's peak decode memory by coded planes.
#[derive(Debug)]
struct PeakTable {
    monochrome: Peak,
    c420: Peak,
    c422: Peak,
    c444: Peak,
}

impl PeakTable {
    /// Bytes a pixel for `planes` and `alpha`. Planes libheif can't name, as
    /// for an overlay, or reports as RGB count as the costliest entry.
    fn per_pixel(&self, planes: Option<ColorSpace>, alpha: bool) -> u64 {
        let peak = match planes {
            Some(ColorSpace::Monochrome) => self.monochrome,
            Some(ColorSpace::YCbCr(Chroma::C420)) => self.c420,
            Some(ColorSpace::YCbCr(Chroma::C422)) => self.c422,
            Some(ColorSpace::YCbCr(Chroma::C444)) => self.c444,
            _ => {
                return [self.monochrome, self.c420, self.c422, self.c444]
                    .iter()
                    .flat_map(|peak| [peak.opaque, peak.alpha])
                    .fold(0, u64::max);
            }
        };
        if alpha { peak.alpha } else { peak.opaque }
    }
}

/// 8-bit RGBA from an 8-bit image, libheif 1.23 and later.
const RGBA8: PeakTable = PeakTable {
    monochrome: peak(6, 8),
    c420: peak(7, 9),
    c422: peak(10, 13),
    c444: peak(11, 13),
};

/// 16-bit output from a deeper image, libheif 1.23 and later.
const DEEP: PeakTable = PeakTable {
    monochrome: peak(12, 18),
    c420: peak(10, 17),
    c422: peak(17, 26),
    c444: peak(21, 25),
};

/// 8-bit RGBA before libheif 1.23.
const RGBA8_BEFORE_1_23: PeakTable = PeakTable {
    monochrome: peak(11, 12),
    c420: peak(10, 11),
    c422: peak(11, 13),
    c444: peak(11, 13),
};

/// 16-bit output before libheif 1.23.
const DEEP_BEFORE_1_23: PeakTable = PeakTable {
    monochrome: peak(24, 30),
    c420: peak(22, 28),
    c422: peak(23, 29),
    c444: peak(25, 29),
};

/// Bytes of libheif's working set for each byte of item data: its copies of
/// the coded data.
const CODED_COPIES: u64 = 5;

/// The decoded image plus libheif's planes and its copies of the coded data,
/// which every decode makes whole, a region's too. The host refuses a decode
/// whose working set exceeds its budget, so a canvas too large to count
/// stays undecoded.
///
/// Each table entry is the largest growth of the peak resident set measured
/// around decoding a 4032x3024 HEVC image with little coded data, plus a
/// quarter byte, rounded up. Busier images peaked higher, by up to 4.5 times
/// their extra coded bytes a pixel, which five copies of the item data
/// cover. libheif before 1.23 takes the larger of 1.17.6's and 1.23.7's
/// readings; 1.23.1, and 1.17.6 on libde265 1.0.15, stay within the same
/// tables. AVIF images count the same, unmeasured. `docs/heif-working-set/`
/// has the method and every reading.
fn peak_working_set(libheif: [u8; 3], decode: Decode, pixels: u64, item_bytes: u64) -> u64 {
    let table = match (decode.deep, libheif >= [1, 23, 0]) {
        (false, true) => &RGBA8,
        (true, true) => &DEEP,
        (false, false) => &RGBA8_BEFORE_1_23,
        (true, false) => &DEEP_BEFORE_1_23,
    };
    pixels
        .saturating_mul(table.per_pixel(decode.planes, decode.alpha))
        .saturating_add(item_bytes.saturating_mul(CODED_COPIES))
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

    /// Bytes a pixel the working set counts for `planes`, without the source.
    fn per_pixel(libheif: [u8; 3], deep: bool, planes: Option<ColorSpace>) -> [u64; 2] {
        [false, true].map(|alpha| {
            let decode = Decode {
                deep,
                alpha,
                planes,
            };
            peak_working_set(libheif, decode, 1, 0)
        })
    }

    #[test]
    fn the_working_set_follows_the_measured_peaks() {
        let planes = [
            Some(ColorSpace::Monochrome),
            Some(ColorSpace::YCbCr(Chroma::C420)),
            Some(ColorSpace::YCbCr(Chroma::C422)),
            Some(ColorSpace::YCbCr(Chroma::C444)),
        ];
        let table = |libheif, deep| planes.map(|planes| per_pixel(libheif, deep, planes));
        for libheif in [[1, 23, 0], [1, 23, 7], [2, 0, 0]] {
            assert_eq!(table(libheif, false), [[6, 8], [7, 9], [10, 13], [11, 13]]);
            assert_eq!(
                table(libheif, true),
                [[12, 18], [10, 17], [17, 26], [21, 25]]
            );
        }
        for libheif in [[1, 17, 6], [1, 22, 9]] {
            assert_eq!(
                table(libheif, false),
                [[11, 12], [10, 11], [11, 13], [11, 13]]
            );
            assert_eq!(
                table(libheif, true),
                [[24, 30], [22, 28], [23, 29], [25, 29]]
            );
        }
        // An overlay's planes, or RGB ones, count as the costliest.
        for unknown in [None, Some(ColorSpace::Rgb(RgbChroma::C444))] {
            assert_eq!(per_pixel([1, 23, 7], false, unknown), [13, 13]);
            assert_eq!(per_pixel([1, 23, 7], true, unknown), [26, 26]);
            assert_eq!(per_pixel([1, 17, 6], true, unknown), [30, 30]);
        }
    }

    #[test]
    fn the_working_set_counts_the_item_data_and_never_overflows() {
        let decode = Decode {
            deep: true,
            alpha: false,
            planes: Some(ColorSpace::YCbCr(Chroma::C420)),
        };
        let photo = 4032 * 3024;
        assert_eq!(
            peak_working_set([1, 23, 7], decode, photo, 3 << 20),
            photo * 10 + (15 << 20)
        );
        assert!(
            peak_working_set([1, 23, 7], decode, photo, 1 << 20) < 128 << 20,
            "an opaque 12 Mpx 10-bit photo fits the host's workspace"
        );
        assert!(peak_working_set([1, 17, 6], decode, photo, 0) > 128 << 20);
        assert_eq!(peak_working_set([1, 23, 7], decode, u64::MAX, 0), u64::MAX);
        assert_eq!(peak_working_set([1, 23, 7], decode, 0, u64::MAX), u64::MAX);
        assert_eq!(
            peak_working_set([1, 23, 7], decode, u64::MAX / 2, u64::MAX / 2),
            u64::MAX
        );
    }

    /// An `iloc` payload of `version`, with 4-byte offsets and lengths, no
    /// base offsets and 4-byte extent indexes from version 1, holding one
    /// item per entry of `items`, each with those (offset, length) extents.
    fn iloc(version: u8, items: &[&[(u32, u32)]]) -> Vec<u8> {
        let mut out = vec![version, 0, 0, 0, 0x44, if version == 0 { 0 } else { 4 }];
        let id = |out: &mut Vec<u8>, value: u32| {
            if version == 2 {
                out.extend_from_slice(&value.to_be_bytes());
            } else {
                out.extend_from_slice(&u16::try_from(value).unwrap().to_be_bytes());
            }
        };
        id(&mut out, u32::try_from(items.len()).unwrap());
        for (item, extents) in (1..).zip(items) {
            id(&mut out, item);
            if version > 0 {
                out.extend_from_slice(&[0, 0]);
            }
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&u16::try_from(extents.len()).unwrap().to_be_bytes());
            for &(offset, length) in *extents {
                if version > 0 {
                    out.extend_from_slice(&7u32.to_be_bytes());
                }
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(&length.to_be_bytes());
            }
        }
        out
    }

    #[test]
    fn iloc_sums_the_extents_of_every_item() {
        let items: &[&[(u32, u32)]] = &[&[(100, 40), (200, 60)], &[(300, 5)]];
        for version in 0..=2 {
            assert_eq!(iloc_item_bytes(&iloc(version, items), 1000), Some(105));
        }
        // Length 0 runs to the end of the source; the sum never passes it.
        assert_eq!(iloc_item_bytes(&iloc(1, &[&[(900, 0)]]), 1000), Some(100));
        assert_eq!(
            iloc_item_bytes(&iloc(1, &[&[(10, 900), (20, 900)]]), 1000),
            Some(1000)
        );
        assert_eq!(iloc_item_bytes(&iloc(1, &[]), 1000), Some(0));
        // 8-byte base offsets, offsets and lengths, and 0-byte ones.
        let mut wide = vec![0, 0, 0, 0, 0x88, 0x80, 0, 1, 0, 1, 0, 0];
        wide.extend_from_slice(&1u64.to_be_bytes());
        wide.extend_from_slice(&[0, 1]);
        wide.extend_from_slice(&2u64.to_be_bytes());
        wide.extend_from_slice(&30u64.to_be_bytes());
        assert_eq!(iloc_item_bytes(&wide, 1000), Some(30));
        let bare = [0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1];
        assert_eq!(iloc_item_bytes(&bare, 1000), Some(1000));
    }

    #[test]
    fn a_malformed_iloc_is_not_read() {
        let good = iloc(1, &[&[(100, 40)]]);
        for cut in 0..good.len() {
            assert_eq!(iloc_item_bytes(&good[..cut], 1000), None, "cut at {cut}");
        }
        let mut bad_version = good.clone();
        bad_version[0] = 3;
        let mut bad_size = good.clone();
        bad_size[4] = 0x34;
        let mut bad_index = good;
        bad_index[5] = 2;
        for bad in [bad_version, bad_size, bad_index] {
            assert_eq!(iloc_item_bytes(&bad, 1000), None);
        }
        // Extents without fields cost nothing to read, so their number is capped.
        let mut empty = vec![1, 0, 0, 0, 0, 0, 0, 2];
        for item in 1..=2u8 {
            empty.extend_from_slice(&[0, item, 0, 0, 0, 0, 0xff, 0xff]);
        }
        assert_eq!(iloc_item_bytes(&empty, 1000), None);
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
        let scan = scan_boxes(&source, source.len().unwrap(), 32).unwrap();
        assert_eq!(scan.oversized_colr_type_offsets.len(), 1);
        assert!(scan.primary_icc_oversized);

        // 2. Oversized colr with NO pitm/ipma falls back conservatively to oversized=true.
        let small_colr = make_box(b"colr", &[b'r', b'I', b'C', b'C', 0, 1, 2, 3, 4]);
        let ipco_only = make_box(b"ipco", &small_colr);
        let iprp_only = make_box(b"iprp", &ipco_only);
        let mut meta_no_pitm = vec![0, 0, 0, 0];
        meta_no_pitm.extend_from_slice(&iprp_only);
        let box_no_pitm = make_box(b"meta", &meta_no_pitm);
        let scan2 = scan_boxes(&Bytes(box_no_pitm.clone()), box_no_pitm.len() as u64, 2).unwrap();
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
        let scan3 = scan_boxes(&Bytes(box_other.clone()), box_other.len() as u64, 2).unwrap();
        assert!(scan3.primary_icc_oversized);

        // 4. Truncated / malformed headers (size < 8, largesize < 16, truncated pitm/ipma, EOF).
        assert!(read_exact_at(&Bytes(vec![1, 2]), 0, &mut [0u8; 4]).is_none());
        for malformed in [
            vec![0, 0, 0, 4, b'f', b'r', b'e', b'e'], // size < 8
            vec![0, 0, 0, 1, b'f', b'r', b'e', b'e', 0, 0, 0, 0, 0, 0, 0, 12], // largesize < 16
            vec![0, 0, 0, 1, b'f', b'r', b'e', b'e', 0, 0], // truncated largesize
            vec![0, 0, 0, 1],                         // truncated header < 8
        ] {
            let s = scan_boxes(&Bytes(malformed.clone()), malformed.len() as u64, 16).unwrap();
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
            let _ = scan_boxes(&Bytes(b.clone()), b.len() as u64, 2).unwrap();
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
            let _ = scan_boxes(&Bytes(payload.clone()), payload.len() as u64, 2).unwrap();
        }
    }

    #[test]
    fn the_box_scan_counts_item_data_from_iloc_or_else_the_whole_source() {
        let make_box = |kind: &[u8; 4], payload: &[u8]| {
            let mut out = u32::try_from(8 + payload.len())
                .unwrap()
                .to_be_bytes()
                .to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        };
        // The item data a scan counts, and the source's length.
        let item_bytes = |iloc_payload: Option<&[u8]>| {
            let mut meta = vec![0, 0, 0, 0];
            if let Some(payload) = iloc_payload {
                meta.extend_from_slice(&make_box(b"iloc", payload));
            }
            let mut file = make_box(b"meta", &meta);
            file.extend_from_slice(&make_box(b"mdat", &[0; 5000]));
            let len = file.len() as u64;
            (scan_boxes(&Bytes(file), len, 16).unwrap().item_bytes, len)
        };
        assert_eq!(item_bytes(Some(&iloc(1, &[&[(100, 40)]]))).0, 40);
        for unknown in [None, Some(&[3, 0, 0, 0, 0x44, 0][..])] {
            let (bytes, len) = item_bytes(unknown);
            assert_eq!(bytes, len);
        }
        let mut oversized = iloc(1, &[&[(100, 40)]]);
        oversized.resize(usize::try_from(MAX_ILOC_BYTES).unwrap() + 1, 0);
        let (bytes, len) = item_bytes(Some(&oversized));
        assert!(len > MAX_ILOC_BYTES && bytes == len);
        let mut largest = iloc(1, &[&[(100, 40)]]);
        largest.resize(usize::try_from(MAX_ILOC_BYTES).unwrap(), 0);
        assert_eq!(item_bytes(Some(&largest)).0, 40);
    }

    #[test]
    fn a_second_iloc_or_meta_or_an_unread_box_counts_the_whole_source() {
        let make_box = |kind: &[u8; 4], payload: &[u8]| {
            let mut out = u32::try_from(8 + payload.len())
                .unwrap()
                .to_be_bytes()
                .to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        };
        let meta = |children: &[&[u8]]| {
            let mut payload = vec![0, 0, 0, 0];
            payload.extend(children.concat());
            make_box(b"meta", &payload)
        };
        let decoy = make_box(b"iloc", &iloc(1, &[&[(100, 1)]]));
        let real = make_box(b"iloc", &iloc(1, &[&[(100, 4000)]]));
        let mdat = make_box(b"mdat", &[0; 5000]);
        // A box header whose size is below its own 8 bytes stops the walk.
        let broken = vec![0, 0, 0, 3, b'f', b'r', b'e', b'e'];
        let scan = |file: Vec<u8>| {
            let len = file.len() as u64;
            (scan_boxes(&Bytes(file), len, 16).unwrap().item_bytes, len)
        };
        assert_eq!(scan([meta(&[&real]), mdat.clone()].concat()).0, 4000);
        for file in [
            [meta(&[&decoy, &real]), mdat.clone()].concat(),
            [meta(&[&real, &decoy]), mdat.clone()].concat(),
            [meta(&[&real]), meta(&[&decoy]), mdat.clone()].concat(),
            [meta(&[&decoy, &broken]), mdat.clone()].concat(),
            [meta(&[&decoy]), broken, mdat].concat(),
        ] {
            let (bytes, len) = scan(file);
            assert_eq!(bytes, len);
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
            scan_boxes(&source, source.len().unwrap(), MAX_ICC_PROFILE_BYTES).err(),
            Some(ProviderError::LimitExceeded(Limit::Memory))
        );
    }
}
