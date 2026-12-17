use lt_format_api::{AlphaMode, DecodeTarget, FrameBuf, OutputContract, PixelFormat};

use super::*;
use crate::source::MemorySource;

fn pixels<'a>(arena: &'a [u8]) -> impl FnOnce(Range<usize>) -> Option<Cow<'a, [u8]>> {
    move |range| arena.get(range).map(Cow::Borrowed)
}

fn shape(width: u32, height: u32) -> FrameShape {
    FrameShape {
        width,
        height,
        format: PixelFormat::Gray8,
        alpha: AlphaMode::Opaque,
    }
}

fn buf(width: u32, height: u32) -> FrameBuf {
    let description = Description {
        width,
        height,
        format: PixelFormat::Gray8,
        alpha: AlphaMode::Opaque,
        frames: Vec::new(),
        plays: lt_format_api::PlayCount::ONCE,
        page_count: 0,
        orientation: 0,
        icc_profile: None,
        color: lt_format_api::ColorInfo::default(),
        modes: lt_format_api::DecodeModes {
            full: true,
            scaled: false,
            region: false,
        },
        vector: false,
        peak_working_set: 0,
    };
    FrameBuf::new(
        OutputContract::for_request(&description, 0, DecodeTarget::Full, u64::MAX).unwrap(),
    )
}

#[test]
fn output_copies_rows_from_the_arena_through_the_sink() {
    let arena: Vec<u8> = (0..16).collect();
    let mut sink = buf(4, 2);
    let mut output = Output::default();
    assert_eq!(
        output.reserve(Some(&mut sink), &shape(4, 2), arena.len()),
        Some(Ok(()))
    );
    assert_eq!(
        output.write_rows(Some(&mut sink), 1, 4, pixels(&arena)),
        Some(Ok(()))
    );
    assert_eq!(
        output.write_rows(Some(&mut sink), 0, 4, pixels(&arena)),
        Some(Ok(()))
    );
    assert_eq!(output.commit(Some(&mut sink)), Some(Ok(())));
    assert_eq!(sink.finish().unwrap().pixels, [0, 1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn output_rejections_are_sticky_and_bounded_by_the_arena() {
    let arena = vec![0; 8];
    let mut sink = buf(4, 4);
    let mut output = Output::default();
    assert_eq!(
        output.reserve(Some(&mut sink), &shape(4, 4), arena.len()),
        Some(Err(ProviderError::LimitExceeded(Limit::OutputBytes))),
        "a frame larger than the arena is refused before the sink sees it"
    );
    assert!(matches!(
        output.commit(Some(&mut sink)),
        Some(Err(ProviderError::LimitExceeded(_)))
    ));

    let mut sink = buf(4, 2);
    let mut output = Output::default();
    output.reserve(Some(&mut sink), &shape(4, 2), arena.len());
    let past = output.write_rows(Some(&mut sink), 2, 4, pixels(&arena));
    assert!(
        matches!(past, Some(Err(ProviderError::OutputRejected(message))) if message.contains("shared arena"))
    );
    assert!(
        output
            .write_rows(Some(&mut sink), 0, 8, pixels(&arena))
            .unwrap()
            .is_err(),
        "sticky"
    );
    assert!(
        output
            .reserve(Some(&mut sink), &shape(4, 2), arena.len())
            .unwrap()
            .is_err(),
        "sticky"
    );
    let overflow = Output {
        row_bytes: Some(u64::MAX),
        ..Output::default()
    }
    .write_rows(Some(&mut buf(1, 1)), 2, 1, pixels(&arena));
    assert!(matches!(
        overflow,
        Some(Err(ProviderError::OutputRejected(_)))
    ));
}

/// A sink that fails the test if the supervisor consults it.
struct Untouchable;

impl FrameSink for Untouchable {
    fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
        panic!("reserve reached the sink")
    }
    fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
        panic!("a write without a reservation reached the sink")
    }
    fn commit(&mut self) -> Result<(), ProviderError> {
        panic!("commit reached the sink")
    }
}

#[test]
fn a_write_without_a_reservation_is_rejected_before_the_sink() {
    let mut output = Output::default();
    let rejected = output.write_rows(Some(&mut Untouchable), 0, 1, pixels(&[0]));
    assert!(
        matches!(rejected, Some(Err(ProviderError::OutputRejected(message))) if message.contains("outside a reservation"))
    );
    assert!(
        output.commit(Some(&mut Untouchable)).unwrap().is_err(),
        "the rejection is sticky"
    );
}

#[test]
fn sink_calls_outside_a_decode_have_no_sink() {
    assert_eq!(Output::default().reserve(None, &shape(1, 1), 1), None);
    assert_eq!(Output::default().write_rows(None, 0, 1, pixels(&[0])), None);
    assert_eq!(Output::default().commit(None), None);
}

#[test]
#[cfg(target_os = "linux")]
fn confinement_needs_the_report_and_the_kernel_to_agree() {
    let full = Confinement {
        no_new_privs: true,
        landlock_abi: 9,
        seccomp: true,
    };
    assert!(confinement_holds(&full, true));
    assert!(
        !confinement_holds(&full, false),
        "the kernel must confirm the report"
    );
    let inherited = Confinement {
        seccomp: false,
        ..full
    };
    assert!(
        !confinement_holds(&inherited, true),
        "an inherited filter is not the worker's own"
    );
    assert!(!confinement_holds(
        &Confinement {
            landlock_abi: 0,
            ..full
        },
        true
    ));
    assert!(!confinement_holds(
        &Confinement {
            no_new_privs: false,
            ..full
        },
        true
    ));
}

#[test]
fn spooled_sources_are_sealed_copies() {
    let bytes: Vec<u8> = (0..=255).cycle().take(3 << 20).collect();
    let fd = spool(&MemorySource(bytes.clone().into()), 4 << 20).unwrap();
    let mut file = std::fs::File::from(fd);
    std::io::Seek::rewind(&mut file).unwrap();
    let mut copy = Vec::new();
    file.read_to_end(&mut copy).unwrap();
    assert_eq!(copy, bytes);
    assert!(
        std::io::Write::write_all(&mut file, b"x").is_err(),
        "sealed against writes"
    );
    assert_eq!(
        spool(&MemorySource(bytes.into()), 1 << 20).err(),
        Some(ProviderError::LimitExceeded(Limit::ReadBytes))
    );
}

#[test]
fn the_default_spec_follows_the_plan() {
    let spec = WorkerSpec::new("worker".into());
    assert_eq!(spec.backoff, [100, 400, 1600].map(Duration::from_millis));
    assert!(spec.confine);
    assert!(
        !spec.large_sources,
        "a worker stages large sources unless trusted not to"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn workers_that_never_say_hello_fail_to_start_with_their_stderr() {
    let missing = WorkerProvider::start(WorkerSpec::new("/nonexistent/worker".into()));
    assert!(matches!(missing, Err(StartError::Spawn(_))));
    let mut spec = WorkerSpec::new("/bin/sh".into());
    spec.memory_bytes = None;
    let silent = WorkerProvider::start(spec);
    match silent {
        Err(StartError::Hello(WireError::Closed, _)) => {}
        other => panic!("{other:?}"),
    }
}
