//! libheif through the worker contract: in process and as a confined worker.
#![cfg(target_os = "linux")]

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use conformance::fixtures;
use lt_format_api::{
    ByteSource, Cicp, DecodeRequest, DecodeTarget, FormatProvider, Frame, MAX_ICC_PROFILE_BYTES,
    ProviderError, ReadError, Region,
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
