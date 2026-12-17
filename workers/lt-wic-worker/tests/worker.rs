//! Exercise Microsoft WIC through the real Windows native-worker launcher.
#![cfg(windows)]

use lt_format_api::{
    AlphaMode, ByteSource, DecodeRequest, DecodeTarget, FormatProvider, FrameShape, FrameSink,
    Limit, PixelFormat, ProbeResult, ProviderError,
};
use lt_format_host::conformance::{decode, probe_is_pure};
use lt_format_host::source::{FileSource, MemorySource};
use lt_format_host::worker::{WorkerProvider, WorkerSpec};

const PHOTO: &[u8] = include_bytes!("fixtures/rgba-17x19.jxr");
const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

fn worker() -> WorkerProvider {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-wic-worker").into());
    spec.confine = false;
    WorkerProvider::start(spec).unwrap()
}

fn memory(bytes: &[u8]) -> Box<dyn ByteSource> {
    Box::new(MemorySource(bytes.into()))
}

#[test]
fn the_wic_worker_decodes_a_jpeg_xr_still_to_straight_rgba() {
    let mut worker = worker();
    assert_eq!(worker.info().id, "org.leafturn.wic");
    assert_eq!(
        probe_is_pure(&mut worker, &PHOTO[..4], Some("photo.jxr"))
            .unwrap()
            .score,
        100
    );
    assert_eq!(
        worker.probe(b"II*\0", Some("photo.jxr")).unwrap(),
        ProbeResult::NOT_MINE
    );
    let mut malformed = PHOTO[..4].to_vec();
    malformed.extend_from_slice(&[0; 4]);
    assert!(matches!(
        worker.open(memory(&malformed)).err(),
        Some(ProviderError::Corrupt(_))
    ));

    let frame = decode(&mut worker, memory(PHOTO), FULL, 17 * 19 * 4).unwrap();
    assert_eq!(
        frame.shape,
        FrameShape {
            width: 17,
            height: 19,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
        }
    );
    let expected: Vec<_> = (0..19)
        .flat_map(|y| {
            (0..17).flat_map(move |x| [32 + 3 * x, 96 + 2 * y, 160 - x - y, 128 + 2 * x + y])
        })
        .collect();
    assert_eq!(frame.pixels, expected);
    assert_eq!(worker.stats().spawns, 1);
}

#[test]
fn the_wic_worker_applies_its_read_limit_to_file_handles() {
    let file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len((32 << 20) + 1).unwrap();
    let source = Box::new(FileSource::open(file.path()).unwrap());
    assert_eq!(
        worker().open(source).err(),
        Some(ProviderError::LimitExceeded(Limit::ReadBytes))
    );
}

#[test]
fn the_wic_worker_returns_a_sink_refusal_before_writing() {
    struct Reject;

    impl FrameSink for Reject {
        fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        }

        fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
            panic!("a refused reservation must prevent writes")
        }

        fn commit(&mut self) -> Result<(), ProviderError> {
            panic!("a refused reservation must prevent commit")
        }
    }

    let mut worker = worker();
    let mut session = worker.open(memory(PHOTO)).unwrap();
    assert_eq!(
        session.decode(&FULL, &mut Reject),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert_eq!(worker.stats().spawns, 1);
}
