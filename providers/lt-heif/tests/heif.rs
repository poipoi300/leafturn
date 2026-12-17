//! libheif through the worker contract: in process and as a confined worker.
#![cfg(target_os = "linux")]

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use conformance::fixtures;
use lt_format_api::{
    AlphaMode, ByteSource, Cicp, DecodeRequest, DecodeTarget, FormatProvider, Frame, Limit,
    MAX_ICC_PROFILE_BYTES, PixelFormat, ProviderError, ReadError, Region,
};
use lt_format_host::conformance::{decode, probe_is_pure};
use lt_format_host::source::{FileSource, MemorySource};
use lt_format_host::worker::{WorkerProvider, WorkerSpec};
use lt_heif::HeifProvider;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gradient-512.heic"
);

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

fn source() -> Box<dyn ByteSource> {
    Box::new(FileSource::open(FIXTURE.as_ref()).unwrap())
}

fn worker() -> WorkerProvider {
    WorkerProvider::start(WorkerSpec::new(env!("CARGO_BIN_EXE_lt-heif-worker").into())).unwrap()
}

/// Peak signal-to-noise ratio of the colour channels, in dB.
fn psnr(decoded: &Frame, reference: &[u8]) -> f64 {
    let squared: f64 = decoded
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(reference.as_chunks::<4>().0)
        .flat_map(|(a, b)| {
            (0..3).map(move |channel| (f64::from(a[channel]) - f64::from(b[channel])).powi(2))
        })
        .sum();
    let mean = squared / (decoded.pixels.len() / 4 * 3) as f64;
    10.0 * (255.0_f64.powi(2) / mean).log10()
}

#[test]
fn in_process_decode_approximates_the_lossy_source() {
    let mut provider = HeifProvider::default();
    let head = std::fs::read(FIXTURE).unwrap();
    assert_eq!(
        probe_is_pure(&mut provider, &head[..4096], Some("x.heic"))
            .unwrap()
            .score,
        90
    );
    let frame = decode(&mut provider, source(), FULL, u64::MAX).unwrap();
    assert_eq!((frame.shape.width, frame.shape.height), (512, 512));
    let quality = psnr(&frame, &fixtures::pixels(512, 512));
    assert!(quality > 30.0, "PSNR {quality:.1} dB");
    let mut session = provider.open(source()).unwrap();
    let description = session.describe().unwrap();
    assert_eq!(description.color.bit_depth, 8);
    assert!(!description.color.icc_oversized);
}

#[test]
fn the_confined_worker_decodes_exactly_what_the_library_does_in_process() {
    let mut worker = worker();
    let confinement = worker.stats().confinement;
    assert!(
        confinement.seccomp && confinement.landlock_abi >= 1,
        "{confinement:?}"
    );
    let in_process = decode(&mut HeifProvider::default(), source(), FULL, u64::MAX).unwrap();
    let from_fd = decode(&mut worker, source(), FULL, u64::MAX).unwrap();
    let spooled = decode(
        &mut worker,
        Box::new(MemorySource(std::fs::read(FIXTURE).unwrap().into())),
        FULL,
        u64::MAX,
    )
    .unwrap();
    assert_eq!(from_fd, in_process);
    assert_eq!(spooled, in_process);
    assert_eq!(
        worker.stats().spawns,
        1,
        "the confined worker never crashed"
    );
}

#[test]
fn ten_bit_depth_and_icc_survive_rotation_in_process() {
    check_precision(&mut HeifProvider::default());
}

#[test]
fn the_confined_worker_reports_ten_bit_depth_and_icc_after_rotation() {
    let mut worker = worker();
    check_precision(&mut worker);
}

/// The fixture is a 64x32 image stored rotated by `irot`, with an EXIF
/// orientation of 6 that a reader must not apply on top. Its 10-bit samples
/// decode to 8 bits, as every built-in provider's deeper sources do, while
/// the description keeps the native depth and the exact ICC profile.
fn check_precision(provider: &mut dyn FormatProvider) {
    let bytes = include_bytes!("fixtures/precision-rotated-10bit.heic");
    let source = || Box::new(MemorySource(Arc::from(bytes.as_slice())));
    let description = provider.open(source()).unwrap().describe().unwrap();
    assert_eq!((description.width, description.height), (32, 64));
    assert_eq!(description.orientation, 0, "irot is applied, EXIF is not");
    assert_eq!(description.color.bit_depth, 10);
    assert_eq!(
        description.icc_profile.as_deref(),
        Some(include_bytes!("fixtures/precision-srgb.icc").as_slice())
    );
    assert_eq!(description.format, PixelFormat::Rgba8);
    assert_eq!(description.alpha, AlphaMode::Straight);

    let frame = decode(provider, source(), FULL, u64::MAX).unwrap();
    let pixel = |x: usize, y: usize| -> [u8; 4] {
        let offset = (y * 32 + x) * 4;
        frame.pixels[offset..offset + 4].try_into().unwrap()
    };
    // Source column 0 of the top row lands at the top right after rotation.
    let [red, green, blue, alpha] = pixel(31, 0);
    assert_eq!((red, alpha), (0, 0));
    assert!(
        green.abs_diff(170) <= 1 && blue.abs_diff(34) <= 1,
        "{green} {blue}"
    );
    // The brightest source column, opaque.
    let [red, green, blue, alpha] = pixel(16, 63);
    assert_eq!((red, alpha), (255, 255));
    assert!(
        green.abs_diff(170) <= 1 && blue.abs_diff(34) <= 1,
        "{green} {blue}"
    );

    let region = Region {
        x: 12,
        y: 8,
        width: 3,
        height: 2,
    };
    let crop = decode(
        provider,
        source(),
        DecodeRequest {
            index: 0,
            target: DecodeTarget::Region(region),
        },
        u64::MAX,
    )
    .unwrap();
    assert_eq!((crop.shape.width, crop.shape.height), (3, 2));
    assert_eq!(&crop.pixels[..12], &frame.pixels[(8 * 32 + 12) * 4..][..12]);
    assert_eq!(&crop.pixels[12..], &frame.pixels[(9 * 32 + 12) * 4..][..12]);
}

#[test]
fn regions_crop_the_full_decode() {
    let mut worker = worker();
    let region = Region {
        x: 64,
        y: 32,
        width: 256,
        height: 128,
    };
    let request = DecodeRequest {
        index: 0,
        target: DecodeTarget::Region(region),
    };
    let full = decode(&mut worker, source(), FULL, u64::MAX).unwrap();
    let cropped = decode(&mut worker, source(), request, u64::MAX).unwrap();
    for row in 0..region.height as usize {
        let start = ((region.y as usize + row) * 512 + region.x as usize) * 4;
        let expected = &full.pixels[start..start + region.width as usize * 4];
        assert_eq!(&cropped.pixels[row * 1024..(row + 1) * 1024], expected);
    }
}

#[test]
fn damaged_files_fail_typed_in_the_worker() {
    let mut worker = worker();
    let mut bytes = std::fs::read(FIXTURE).unwrap();
    bytes.truncate(bytes.len() / 2);
    let truncated = decode(
        &mut worker,
        Box::new(MemorySource(bytes.into())),
        FULL,
        u64::MAX,
    );
    assert!(
        matches!(
            truncated,
            Err(ProviderError::Corrupt(_) | ProviderError::Truncated)
        ),
        "{truncated:?}"
    );
    let scaled = DecodeRequest {
        index: 0,
        target: DecodeTarget::Scaled(64),
    };
    let mut session = worker.open(source()).unwrap();
    let mut buf = lt_format_api::FrameBuf::new(
        lt_format_api::OutputContract::for_request(
            &session.describe().unwrap(),
            0,
            DecodeTarget::Full,
            u64::MAX,
        )
        .unwrap(),
    );
    assert_eq!(
        session.decode(&scaled, &mut buf),
        Err(ProviderError::Unsupported)
    );
    assert_eq!(
        session.decode(
            &DecodeRequest {
                index: 1,
                target: DecodeTarget::Full
            },
            &mut buf
        ),
        Err(ProviderError::Unsupported)
    );
    assert_eq!(worker.stats().spawns, 1);
}

#[test]
fn nclx_decoded_rgb_cicp_avoids_double_conversion_and_range_stretch() {
    let original = std::fs::read(FIXTURE).unwrap();
    let needle = b"nclx\x00\x01\x00\x0d\x00\x06\x80";
    let tag_at = original
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("fixture contains nclx colr box");

    // 1. Display P3 full-range NCLX (primaries=12, transfer=13, matrix=6, full_range=1):
    // libheif does not convert primaries on YCbCr->RGB, so decoded pixels match
    // the BT.709/BT.601 decode byte-for-byte while Description reports
    // Cicp::DISPLAY_P3 (matrix=0 Identity, full_range=true) so downstream
    // ColorPipeline applies Display P3 -> sRGB exactly once.
    let mut p3_full = original.clone();
    p3_full[tag_at + 4..tag_at + 11].copy_from_slice(&[0, 12, 0, 13, 0, 6, 0x80]);

    let mut provider = HeifProvider::default();
    let srgb_frame = decode(
        &mut provider,
        Box::new(MemorySource(original.clone().into())),
        FULL,
        u64::MAX,
    )
    .unwrap();
    let p3_frame = decode(
        &mut provider,
        Box::new(MemorySource(p3_full.clone().into())),
        FULL,
        u64::MAX,
    )
    .unwrap();
    assert_eq!(
        p3_frame.pixels, srgb_frame.pixels,
        "libheif preserves source primaries; downstream CMS converts Display P3 once"
    );
    let mut p3_session = provider
        .open(Box::new(MemorySource(p3_full.into())))
        .unwrap();
    assert_eq!(
        p3_session.describe().unwrap().color.cicp,
        Some(Cicp::DISPLAY_P3)
    );

    // 2. Narrow-range Display P3 NCLX (primaries=12, transfer=13, matrix=1, full_range=0):
    // libheif ALREADY expands narrow range [16..235] -> full range [0..255] during
    // YCbCr->RGB, so Description must report full_range=true and matrix=0 to
    // prevent downstream ColorPipeline from applying a second range stretch.
    let mut p3_narrow = original;
    p3_narrow[tag_at + 4..tag_at + 11].copy_from_slice(&[0, 12, 0, 13, 0, 1, 0x00]);
    let narrow_frame = decode(
        &mut provider,
        Box::new(MemorySource(p3_narrow.clone().into())),
        FULL,
        u64::MAX,
    )
    .unwrap();
    assert_ne!(
        narrow_frame.pixels, srgb_frame.pixels,
        "libheif applied narrow-range YCbCr->full-range RGB conversion"
    );
    let mut narrow_session = provider
        .open(Box::new(MemorySource(p3_narrow.into())))
        .unwrap();
    let narrow_desc = narrow_session.describe().unwrap();
    assert_eq!(narrow_desc.color.cicp, Some(Cicp::DISPLAY_P3));
}

#[test]
fn oversized_ricc_profile_is_skipped_without_reading_payload() {
    struct CountingSource {
        data: Vec<u8>,
        bytes_read: Arc<AtomicU64>,
    }
    impl ByteSource for CountingSource {
        fn len(&self) -> Option<u64> {
            Some(self.data.len() as u64)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let start = usize::try_from(offset).unwrap().min(self.data.len());
            let count = buf.len().min(self.data.len() - start);
            buf[..count].copy_from_slice(&self.data[start..start + count]);
            self.bytes_read.fetch_add(count as u64, Ordering::Relaxed);
            Ok(count)
        }
    }

    // Splice a 3 MiB rICC colr box in place of the 19-byte nclx colr box at @331,
    // updating meta/iprp/ipco lengths and iloc base offsets so the HEIC stays valid.
    let original = std::fs::read(FIXTURE).unwrap();
    let icc_len = MAX_ICC_PROFILE_BYTES + (1 << 20); // 3 MiB
    let new_colr_size = 8 + 4 + icc_len;
    let delta = u32::try_from(new_colr_size - 19).unwrap();

    let mut huge = Vec::with_capacity(original.len() + delta as usize);
    huge.extend_from_slice(&original[..331]);
    huge.extend_from_slice(&u32::try_from(new_colr_size).unwrap().to_be_bytes());
    huge.extend_from_slice(b"colrrICC");
    huge.resize(huge.len() + icc_len, 0xAB);
    huge.extend_from_slice(&original[350..]);

    let bump_be_u32 = |buf: &mut [u8], at: usize| {
        let cur = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
        buf[at..at + 4].copy_from_slice(&(cur + delta).to_be_bytes());
    };
    bump_be_u32(&mut huge, 28); // meta box size
    bump_be_u32(&mut huge, 195); // iprp box size
    bump_be_u32(&mut huge, 203); // ipco box size
    bump_be_u32(&mut huge, 93); // iloc item 1 base_offset
    bump_be_u32(&mut huge, 111); // iloc item 2 base_offset

    let bytes_read = Arc::new(AtomicU64::new(0));
    let source = CountingSource {
        data: huge,
        bytes_read: Arc::clone(&bytes_read),
    };
    let mut provider = HeifProvider::default();
    let mut session = provider.open(Box::new(source)).unwrap();
    let desc = session.describe().unwrap();
    assert!(desc.icc_profile.is_none());
    assert!(desc.color.icc_oversized);
    assert_eq!(
        desc.color.icc_cap_bytes,
        Some(u32::try_from(MAX_ICC_PROFILE_BYTES).unwrap())
    );
    let contract =
        lt_format_api::OutputContract::for_request(&desc, 0, DecodeTarget::Full, u64::MAX).unwrap();
    let mut sink = lt_format_api::FrameBuf::new(contract);
    session.decode(&FULL, &mut sink).unwrap();
    let frame = sink.finish().unwrap();
    assert_eq!((frame.shape.width, frame.shape.height), (512, 512));

    // The 3 MiB rICC payload must never have been read into C++ or Rust memory:
    // total bytes read stays well under the 3 MiB ICC payload size.
    let read_total = bytes_read.load(Ordering::Relaxed);
    assert!(
        read_total < (1 << 20),
        "oversized rICC payload should be skipped without reading it (read {read_total} bytes)"
    );
}

#[test]
fn box_padded_oversized_ricc_past_old_global_cap_is_still_masked() {
    struct CountingSource {
        data: Vec<u8>,
        bytes_read: Arc<AtomicU64>,
    }
    impl ByteSource for CountingSource {
        fn len(&self) -> Option<u64> {
            Some(self.data.len() as u64)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let start = usize::try_from(offset).unwrap().min(self.data.len());
            let count = buf.len().min(self.data.len() - start);
            buf[..count].copy_from_slice(&self.data[start..start + count]);
            self.bytes_read.fetch_add(count as u64, Ordering::Relaxed);
            Ok(count)
        }
    }

    // Pad top-level, meta, and iprp each with 90 `free` boxes (<100 per parent
    // so libheif accepts the file, >270 total boxes before `colr`) and splice a
    // 3 MiB rICC box at @331. Per-parent box accounting must reach and mask it.
    let original = std::fs::read(FIXTURE).unwrap();
    let pad_count = 90usize;
    let pad_bytes = u32::try_from(pad_count * 8).unwrap();
    let mut free_pad = Vec::with_capacity(pad_bytes as usize);
    for _ in 0..pad_count {
        free_pad.extend_from_slice(&8u32.to_be_bytes());
        free_pad.extend_from_slice(b"free");
    }

    let icc_len = MAX_ICC_PROFILE_BYTES + (1 << 20); // 3 MiB
    let new_colr_size = 8 + 4 + icc_len;
    let colr_delta = u32::try_from(new_colr_size - 19).unwrap();

    let mut padded = Vec::with_capacity(original.len() + 3 * free_pad.len() + colr_delta as usize);
    padded.extend_from_slice(&original[..28]);
    padded.extend_from_slice(&free_pad); // 90 top-level `free` boxes before `meta`
    padded.extend_from_slice(&original[28..195]);
    padded.extend_from_slice(&free_pad); // 90 `free` boxes inside `meta` before `iprp`
    padded.extend_from_slice(&original[195..203]);
    padded.extend_from_slice(&free_pad); // 90 `free` boxes inside `iprp` before `ipco`
    padded.extend_from_slice(&original[203..331]);
    padded.extend_from_slice(&u32::try_from(new_colr_size).unwrap().to_be_bytes());
    padded.extend_from_slice(b"colrrICC");
    padded.resize(padded.len() + icc_len, 0xAB);
    padded.extend_from_slice(&original[350..]);

    let bump_be_u32 = |buf: &mut [u8], at: usize, add: u32| {
        let cur = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
        buf[at..at + 4].copy_from_slice(&(cur + add).to_be_bytes());
    };
    let top_shift = pad_bytes as usize;
    let meta_shift = (pad_bytes * 2) as usize;
    let iprp_shift = (pad_bytes * 3) as usize;
    bump_be_u32(&mut padded, 28 + top_shift, pad_bytes * 2 + colr_delta); // meta size
    bump_be_u32(&mut padded, 93 + top_shift, pad_bytes * 3 + colr_delta); // iloc item 1
    bump_be_u32(&mut padded, 111 + top_shift, pad_bytes * 3 + colr_delta); // iloc item 2
    bump_be_u32(&mut padded, 195 + meta_shift, pad_bytes + colr_delta); // iprp size
    bump_be_u32(&mut padded, 203 + iprp_shift, colr_delta); // ipco size

    let bytes_read = Arc::new(AtomicU64::new(0));
    let source = CountingSource {
        data: padded,
        bytes_read: Arc::clone(&bytes_read),
    };
    let mut provider = HeifProvider::default();
    let mut session = provider.open(Box::new(source)).unwrap();
    let desc = session.describe().unwrap();
    assert!(desc.icc_profile.is_none());
    assert!(desc.color.icc_oversized);
    let read_total = bytes_read.load(Ordering::Relaxed);
    assert!(
        read_total < (1 << 20),
        "box-padded oversized rICC should be masked without reading payload (read {read_total} bytes)"
    );
}

#[test]
fn excessive_container_box_count_fails_closed_before_libheif_open() {
    let mut hostile = Vec::with_capacity(260 * 8);
    for _ in 0..260 {
        hostile.extend_from_slice(&8u32.to_be_bytes());
        hostile.extend_from_slice(b"free");
    }
    let mut provider = HeifProvider::default();
    assert_eq!(
        provider.open(Box::new(MemorySource(hostile.into()))).err(),
        Some(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn bounded_ricc_profile_is_preserved_in_description() {
    let original = std::fs::read(FIXTURE).unwrap();
    let icc_payload = vec![0x42u8; 256];
    let new_colr_size = 8 + 4 + icc_payload.len();
    let delta = u32::try_from(new_colr_size - 19).unwrap();

    let mut with_icc = Vec::with_capacity(original.len() + delta as usize);
    with_icc.extend_from_slice(&original[..331]);
    with_icc.extend_from_slice(&u32::try_from(new_colr_size).unwrap().to_be_bytes());
    with_icc.extend_from_slice(b"colrrICC");
    with_icc.extend_from_slice(&icc_payload);
    with_icc.extend_from_slice(&original[350..]);

    let bump_be_u32 = |buf: &mut [u8], at: usize| {
        let cur = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
        buf[at..at + 4].copy_from_slice(&(cur + delta).to_be_bytes());
    };
    bump_be_u32(&mut with_icc, 28); // meta
    bump_be_u32(&mut with_icc, 195); // iprp
    bump_be_u32(&mut with_icc, 203); // ipco
    bump_be_u32(&mut with_icc, 93); // iloc item 1
    bump_be_u32(&mut with_icc, 111); // iloc item 2

    let mut provider = HeifProvider::default();
    let mut session = provider
        .open(Box::new(MemorySource(with_icc.into())))
        .unwrap();
    let desc = session.describe().unwrap();
    assert_eq!(desc.icc_profile.as_deref(), Some(icc_payload.as_slice()));
    assert!(!desc.color.icc_oversized);
}
