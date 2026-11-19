use lt_format_api::{AlphaMode, DecodeTarget, FrameBuf, OutputContract, PixelFormat};

use super::*;
use crate::source::MemorySource;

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
        page_count: 0,
        orientation: 0,
        icc_profile: None,
        modes: lt_format_api::DecodeModes {
            full: true,
            scaled: false,
            region: false,
        },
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
        output.write_rows(Some(&mut sink), 1, 4, &arena),
        Some(Ok(()))
    );
    assert_eq!(
        output.write_rows(Some(&mut sink), 0, 4, &arena),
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
    let past = output.write_rows(Some(&mut sink), 2, 4, &arena);
    assert!(
        matches!(past, Some(Err(ProviderError::OutputRejected(message))) if message.contains("shared arena"))
    );
    assert!(
        output
            .write_rows(Some(&mut sink), 0, 8, &arena)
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
    .write_rows(Some(&mut buf(1, 1)), 2, 1, &arena);
    assert!(matches!(
        overflow,
        Some(Err(ProviderError::OutputRejected(_)))
    ));
}

#[test]
fn output_without_a_reservation_lets_the_sink_refuse() {
    let mut output = Output::default();
    let mut sink = buf(1, 1);
    assert!(matches!(
        output.write_rows(Some(&mut sink), 0, 1, &[0]),
        Some(Err(ProviderError::OutputRejected(_)))
    ));
    assert_eq!(
        Output::default().reserve(None, &shape(1, 1), 1),
        None,
        "sink calls outside decode"
    );
    assert_eq!(Output::default().write_rows(None, 0, 1, &[0]), None);
    assert_eq!(Output::default().commit(None), None);
}

#[test]
fn spooled_sources_are_sealed_copies() {
    let bytes: Vec<u8> = (0..=255).cycle().take(3 << 20).collect();
    let fd = spool(&MemorySource(bytes.clone().into()), 4 << 20).unwrap();
    let mut file = File::from(fd);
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
}

#[test]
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
