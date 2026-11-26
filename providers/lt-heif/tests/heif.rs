//! libheif through the worker contract: in process and as a confined worker.
#![cfg(target_os = "linux")]

use conformance::fixtures;
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, Frame, ProviderError, Region,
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
