use super::*;

#[test]
fn versions_parse_only_as_interface_at_semver() {
    assert_eq!(
        parse_version("lt:format/log@1.2.3"),
        Some(("lt:format/log", ApiVersion { major: 1, minor: 2 }))
    );
    for bad in [
        "lt:format/log",
        "lt:format/log@1.2",
        "lt:format/log@1.2.3.4",
        "lt:format/log@x.0.0",
    ] {
        assert_eq!(parse_version(bad), None, "{bad}");
    }
}

#[test]
fn deadlines_round_up_to_whole_ticks_plus_one() {
    assert_eq!(ticks(Duration::ZERO), 1);
    assert_eq!(ticks(Duration::from_millis(1)), 2);
    assert_eq!(ticks(Duration::from_millis(10)), 2);
    assert_eq!(ticks(Duration::from_millis(11)), 3);
    assert_eq!(ticks(Duration::from_secs(15)), 1501);
    assert_eq!(ticks(Duration::MAX), u64::MAX);
}

#[test]
fn traps_classify_into_typed_limits() {
    assert_eq!(
        classify(&Trap::Interrupt.into()),
        ProviderError::LimitExceeded(lt_format_api::Limit::Deadline)
    );
    let memory: wasmtime::Error = MemoryCap {
        desired: 2,
        limit: 1,
    }
    .into();
    assert_eq!(
        classify(&memory),
        ProviderError::LimitExceeded(lt_format_api::Limit::Memory)
    );
    assert_eq!(
        classify(&Trap::UnreachableCodeReached.into()),
        ProviderError::WorkerGone
    );
}

#[test]
fn hex_is_lowercase_and_padded() {
    assert_eq!(hex(&[0x00, 0x0f, 0xab]), "000fab");
}

#[test]
fn the_ticker_idles_without_calls_and_stops_with_the_runtime() {
    let runtime = WasmRuntime::new(None).unwrap();
    assert_eq!(runtime.ticker.lock().active, 0);
    {
        let _call = ActiveCall::new(&runtime.ticker);
        assert_eq!(runtime.ticker.lock().active, 1);
    }
    assert_eq!(runtime.ticker.lock().active, 0);
    assert!(format!("{runtime:?}").contains("cache_dir"));
    drop(runtime);
}
