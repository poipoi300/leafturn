//! PLAN §6.7 conformance for the Wasm executor, plus its cutoffs and load
//! policy.

use std::sync::Arc;
use std::time::Duration;

use conformance::{FAULT_GUEST, PNG_GUEST, fixtures};
use lt_fault::Mode;
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, Limit, ProviderError, Region,
};
use lt_format_host::CallDeadlines;
use lt_format_host::conformance::{decode, frame_hash, list_all, probe_is_pure, survives_runaway};
use lt_format_host::source::MemorySource;
use lt_format_host::wasm::{LoadError, POISON_LIMIT, WasmConfig, WasmProvider, WasmRuntime};
use lt_png::PngProvider;

fn runtime() -> Arc<WasmRuntime> {
    WasmRuntime::new(None).unwrap()
}

fn load(runtime: &Arc<WasmRuntime>, wasm: &[u8], config: WasmConfig) -> WasmProvider {
    runtime.load(wasm, config).unwrap()
}

fn memory(bytes: Vec<u8>) -> Box<dyn ByteSource> {
    Box::new(MemorySource(bytes.into()))
}

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn probe_is_pure_and_fires_no_import() {
    let runtime = runtime();
    let mut wasm = load(&runtime, PNG_GUEST, WasmConfig::default());
    let png = fixtures::png(16, 16);
    let before = wasm.stats().import_calls;
    let verdict = probe_is_pure(&mut wasm, &png[..64], Some("a.png")).unwrap();
    assert_eq!(
        verdict,
        probe_is_pure(&mut PngProvider::default(), &png[..64], Some("a.png")).unwrap()
    );
    assert_eq!(verdict.score, 100);
    assert_eq!(wasm.stats().import_calls, before);
    assert_eq!(wasm.info(), PngProvider::default().info());
}

#[test]
fn wasm_and_builtin_decode_match_the_stored_pixel_hash() {
    const STORED: &str = "63b5558970c601a7cf24d385a4a7c5d061a7866411b72ed775d18ebb240105eb";
    let runtime = runtime();
    let mut wasm = load(&runtime, PNG_GUEST, WasmConfig::default());
    let png = fixtures::png(300, 200);
    let builtin = decode(
        &mut PngProvider::default(),
        memory(png.clone()),
        FULL,
        u64::MAX,
    )
    .unwrap();
    let guest = decode(&mut wasm, memory(png), FULL, u64::MAX).unwrap();
    assert_eq!(
        builtin.pixels,
        fixtures::pixels(300, 200),
        "PNG is lossless"
    );
    assert_eq!(frame_hash(&guest), frame_hash(&builtin));
    assert_eq!(hex(frame_hash(&guest)), STORED);
}

#[test]
fn region_decodes_match_across_executors() {
    let runtime = runtime();
    let mut wasm = load(&runtime, PNG_GUEST, WasmConfig::default());
    let png = fixtures::png(640, 480);
    let request = DecodeRequest {
        index: 0,
        target: DecodeTarget::Region(Region {
            x: 100,
            y: 50,
            width: 512,
            height: 256,
        }),
    };
    let builtin = decode(
        &mut PngProvider::default(),
        memory(png.clone()),
        request,
        u64::MAX,
    )
    .unwrap();
    let guest = decode(&mut wasm, memory(png), request, u64::MAX).unwrap();
    assert_eq!(guest, builtin);
}

#[test]
fn guest_errors_cross_typed() {
    let runtime = runtime();
    let mut wasm = load(&runtime, PNG_GUEST, WasmConfig::default());
    let png = fixtures::png(32, 32);
    let truncated = png[..png.len() - 30].to_vec();
    assert_eq!(
        decode(&mut wasm, memory(truncated), FULL, u64::MAX).err(),
        Some(ProviderError::Truncated)
    );
    assert_eq!(
        wasm.open(memory(b"not png".to_vec())).err(),
        Some(ProviderError::Unsupported)
    );
    assert_eq!(
        decode(&mut wasm, memory(png), FULL, 64).err(),
        Some(ProviderError::LimitExceeded(Limit::OutputBytes)),
        "a sink rejection crosses back into the guest and out again"
    );
}

#[test]
fn a_looping_guest_is_cut_off_by_the_epoch_and_the_host_survives() {
    let runtime = runtime();
    let deadline = Duration::from_millis(200);
    let config = WasmConfig {
        deadlines: CallDeadlines {
            decode: deadline,
            ..CallDeadlines::default()
        },
        ..WasmConfig::default()
    };
    let mut wasm = load(&runtime, FAULT_GUEST, config);
    let cutoff = survives_runaway(
        &mut wasm,
        memory(Mode::Loop.source()),
        Limit::Deadline,
        deadline + Duration::from_millis(250),
        &Mode::Tile.source(),
    )
    .unwrap();
    assert!(cutoff.elapsed >= deadline, "{cutoff:?}");
    assert_eq!(wasm.stats().poisons, 1);
    assert_eq!(
        wasm.stats().instantiations,
        2,
        "the probe ran on a fresh instance"
    );
}

#[test]
fn a_looping_probe_is_cut_off_too() {
    let runtime = runtime();
    let config = WasmConfig {
        deadlines: CallDeadlines {
            probe: Duration::from_millis(50),
            ..CallDeadlines::default()
        },
        ..WasmConfig::default()
    };
    let mut wasm = load(&runtime, FAULT_GUEST, config);
    assert_eq!(
        wasm.probe(&Mode::ProbeLoop.source(), None),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

#[test]
fn an_over_allocating_guest_fails_cleanly_and_a_fresh_instance_probes() {
    let runtime = runtime();
    let config = WasmConfig::default();
    let mut wasm = load(&runtime, FAULT_GUEST, config);
    survives_runaway(
        &mut wasm,
        memory(Mode::Alloc.source()),
        Limit::Memory,
        Duration::from_secs(5),
        &Mode::Tile.source(),
    )
    .unwrap();
    assert!(wasm.stats().peak_memory <= config.limits.memory_bytes);
}

#[test]
fn invalid_output_is_rejected_without_poisoning() {
    let runtime = runtime();
    let mut wasm = load(&runtime, FAULT_GUEST, WasmConfig::default());
    for (mode, expected) in [
        (Mode::BadStride, "whole number"),
        (Mode::Oversize, "does not satisfy"),
        (Mode::PastEnd, "outside height"),
        (Mode::NoCommit, "without commit"),
    ] {
        match decode(&mut wasm, memory(mode.source()), FULL, u64::MAX) {
            Err(ProviderError::OutputRejected(message)) => {
                assert!(message.contains(expected), "{mode:?}: {message}")
            }
            other => panic!("{mode:?}: {other:?}"),
        }
    }
    assert_eq!(wasm.stats().poisons, 0);
    let tile = decode(&mut wasm, memory(Mode::Tile.source()), FULL, u64::MAX).unwrap();
    assert_eq!(tile.pixels[..4], lt_fault::pixel(0, 0));
}

#[test]
fn a_trapping_guest_expires_its_sessions_and_is_disabled_after_three_poisons() {
    let runtime = runtime();
    let mut wasm = load(&runtime, FAULT_GUEST, WasmConfig::default());
    let mut survivor = wasm.open(memory(Mode::Tile.source())).unwrap();
    assert_eq!(
        decode(&mut wasm, memory(Mode::Crash.source()), FULL, u64::MAX).err(),
        Some(ProviderError::WorkerGone)
    );
    assert_eq!(
        survivor.describe().err(),
        Some(ProviderError::SessionExpired)
    );
    drop(survivor);
    for _ in 1..POISON_LIMIT {
        assert_eq!(
            decode(&mut wasm, memory(Mode::Crash.source()), FULL, u64::MAX).err(),
            Some(ProviderError::WorkerGone)
        );
    }
    assert_eq!(
        wasm.probe(&Mode::Tile.source(), None),
        Err(ProviderError::WorkerGone),
        "disabled for the session"
    );
    assert_eq!(wasm.stats().poisons, POISON_LIMIT);
}

#[test]
fn a_ten_thousand_entry_listing_pages_without_guest_memory_growth() {
    let runtime = runtime();
    let mut wasm = load(&runtime, FAULT_GUEST, WasmConfig::default());
    let one_page = {
        let mut session = wasm.open(memory(Mode::List.source())).unwrap();
        session.list(0, 256).unwrap();
        wasm.stats().peak_memory
    };
    let listing = list_all(&mut wasm, memory(Mode::List.source()), 256).unwrap();
    assert_eq!(listing.entries, lt_fault::ENTRIES);
    assert_eq!(listing.largest_page, 256);
    assert_eq!(
        wasm.stats().peak_memory,
        one_page,
        "guest memory did not grow with the listing"
    );
}

#[test]
fn sessions_close_when_dropped() {
    let runtime = runtime();
    let mut wasm = load(&runtime, PNG_GUEST, WasmConfig::default());
    let bytes: Arc<[u8]> = fixtures::png(8, 8).into();
    for _ in 0..200 {
        let session = wasm
            .open(Box::new(MemorySource(Arc::clone(&bytes))))
            .unwrap();
        assert_eq!(Arc::strong_count(&bytes), 2, "the guest holds the source");
        drop(session);
        assert_eq!(
            Arc::strong_count(&bytes),
            1,
            "dropping the session released it"
        );
    }
    assert_eq!(wasm.stats().poisons, 0);
}

#[test]
fn untrusted_pages_and_descriptions_are_checked_at_the_boundary() {
    let runtime = runtime();
    let mut wasm = load(&runtime, FAULT_GUEST, WasmConfig::default());
    let mut listing = wasm.open(memory(Mode::BadList.source())).unwrap();
    assert_eq!(
        listing.list(4, 2),
        Err(ProviderError::LimitExceeded(Limit::Entries))
    );
    let mut described = wasm.open(memory(Mode::BadDescribe.source())).unwrap();
    assert!(
        matches!(described.describe(), Err(ProviderError::OutputRejected(message)) if message.contains("orientation 9"))
    );
}

#[test]
fn the_compile_cache_hits_on_reload_and_misses_on_new_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = WasmRuntime::new(Some(dir.path().to_path_buf())).unwrap();
    let first = runtime.load(PNG_GUEST, WasmConfig::default()).unwrap();
    assert!(!first.load_report().cache_hit);
    let again = runtime.load(PNG_GUEST, WasmConfig::default()).unwrap();
    assert!(again.load_report().cache_hit);
    assert!(again.load_report().compile < first.load_report().compile);
    let other = runtime.load(FAULT_GUEST, WasmConfig::default()).unwrap();
    assert!(!other.load_report().cache_hit);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn concurrent_uncached_loads_share_one_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = WasmRuntime::new(Some(dir.path().to_path_buf())).unwrap();
    let loads: Vec<_> = (0..4)
        .map(|_| {
            let runtime = Arc::clone(&runtime);
            std::thread::spawn(move || {
                runtime
                    .load(PNG_GUEST, WasmConfig::default())
                    .map(|wasm| wasm.info().id.clone())
            })
        })
        .collect();
    for load in loads {
        assert_eq!(load.join().unwrap().unwrap(), "org.leafturn.png");
    }
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "one artifact, no stray temporaries"
    );
}

/// A load that just placed the artifact can still hold it open for writing
/// when the next load finds it.
#[test]
fn an_artifact_still_open_for_writing_loads() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = WasmRuntime::new(Some(dir.path().to_path_buf())).unwrap();
    runtime.load(PNG_GUEST, WasmConfig::default()).unwrap();
    let artifact = std::fs::read_dir(dir.path()).unwrap().next().unwrap();
    let writer = std::fs::File::options()
        .write(true)
        .open(artifact.unwrap().path())
        .unwrap();
    let again = runtime.load(PNG_GUEST, WasmConfig::default()).unwrap();
    assert!(again.load_report().cache_hit);
    drop(writer);
}

#[test]
fn guest_limits_too_tight_for_the_component_fail_at_load() {
    let runtime = runtime();
    let mut config = WasmConfig::default();
    config.limits.instances = 1;
    assert!(matches!(
        runtime.load(PNG_GUEST, config),
        Err(LoadError::Instantiate(_))
    ));
}

#[test]
fn components_outside_the_world_are_refused_with_the_import_named() {
    let runtime = runtime();
    let wasi = r#"(component (import "wasi:cli/environment@0.2.0" (instance)))"#;
    match runtime.load(wasi.as_bytes(), WasmConfig::default()) {
        Err(LoadError::ForbiddenImport(name)) => assert_eq!(name, "wasi:cli/environment@0.2.0"),
        other => panic!("{other:?}"),
    }
    let unversioned = r#"(component (import "lt:format/log" (instance)))"#;
    assert!(matches!(
        runtime.load(unversioned.as_bytes(), WasmConfig::default()),
        Err(LoadError::ForbiddenImport(_))
    ));
    let newer = r#"(component (import "lt:format/log@1.1.0" (instance)))"#;
    assert!(matches!(
        runtime.load(newer.as_bytes(), WasmConfig::default()),
        Err(LoadError::IncompatibleApi { .. })
    ));
    let empty = "(component)";
    assert!(matches!(
        runtime.load(empty.as_bytes(), WasmConfig::default()),
        Err(LoadError::MissingExport)
    ));
    let next_major =
        r#"(component (instance $i) (export "lt:format/provider@2.0.0" (instance $i)))"#;
    match runtime.load(next_major.as_bytes(), WasmConfig::default()) {
        Err(LoadError::IncompatibleApi { name, .. }) => {
            assert_eq!(name, "lt:format/provider@2.0.0")
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        runtime.load(b"\0asm garbage", WasmConfig::default()),
        Err(LoadError::Compile(_))
    ));
}
