use super::*;

#[test]
fn member_reads_are_bounded_and_cover_the_entire_advertised_length() {
    let size = MAX_READ_BYTES + 2;
    let bytes = collect_member(u64::from(size), size, |offset, len| {
        let byte = match offset {
            0 => {
                assert_eq!(len, MAX_READ_BYTES);
                7
            }
            offset if offset == u64::from(MAX_READ_BYTES) => {
                assert_eq!(len, 2);
                9
            }
            offset => panic!("unexpected read at {offset}"),
        };
        Ok(Ok(vec![byte; len as usize]))
    })
    .unwrap()
    .unwrap();
    assert_eq!(bytes.len(), size as usize);
    assert_eq!(&bytes[MAX_READ_BYTES as usize..], &[9, 9]);
    assert_eq!(
        collect_member(0, 0, |_, _| unreachable!()).unwrap(),
        Ok(Vec::new())
    );
    assert_eq!(
        collect_member(1, 0, |_, _| unreachable!()).unwrap(),
        Err(ProviderError::LimitExceeded(
            lt_format_api::Limit::OutputBytes
        ))
    );
}

#[test]
fn member_reads_reject_short_and_oversized_chunks_and_preserve_read_failures() {
    for chunk in [vec![0], vec![0; 3]] {
        assert!(matches!(
            collect_member(2, 2, |_, _| Ok(Ok(chunk.clone()))).unwrap(),
            Err(ProviderError::OutputRejected(_))
        ));
    }
    assert_eq!(
        collect_member(2, 2, |_, _| Ok(Err(wit::ReadError::Cancelled))).unwrap(),
        Err(ProviderError::Cancelled)
    );
}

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
fn guests_stop_only_once_the_wall_clock_deadline_passes() {
    let now = Instant::now();
    let later = now + Duration::from_millis(5);
    assert!(matches!(
        on_epoch(Some(later), now),
        UpdateDeadline::Continue(1)
    ));
    assert!(matches!(
        on_epoch(Some(now), now),
        UpdateDeadline::Interrupt
    ));
    assert!(matches!(
        on_epoch(Some(now), later),
        UpdateDeadline::Interrupt
    ));
    assert!(
        matches!(on_epoch(None, now), UpdateDeadline::Interrupt),
        "no call, no running guest"
    );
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

#[test]
fn guest_logs_are_bounded_per_call_and_in_total() {
    let mut state = State {
        table: ResourceTable::new(),
        limiter: GuestLimiter {
            limits: GuestLimits::default(),
            peak_memory: 0,
        },
        sink: SinkSlot(None),
        imports: 0,
        logs: std::collections::VecDeque::new(),
        logs_this_call: 0,
        deadline: None,
    };
    for call in 0..10 {
        state.logs_this_call = 0;
        for line in 0..100 {
            log::Host::log(
                &mut state,
                log::Level::Info,
                format!("{call}:{line}:{}", "é".repeat(LOG_LINE_BYTES)),
            );
        }
    }
    assert_eq!(state.imports, 1000);
    assert_eq!(state.logs.len(), LOG_LINES_KEPT);
    assert!(
        state
            .logs
            .iter()
            .all(|(_, line)| line.len() <= LOG_LINE_BYTES)
    );
    assert!(
        state.logs.back().unwrap().1.starts_with("9:49:"),
        "each call keeps its first lines, newest last"
    );
}

#[test]
fn the_frame_sink_is_unreachable_outside_decode() {
    let mut state = State {
        table: ResourceTable::new(),
        limiter: GuestLimiter {
            limits: GuestLimits::default(),
            peak_memory: 0,
        },
        sink: SinkSlot(None),
        imports: 0,
        logs: std::collections::VecDeque::new(),
        logs_this_call: 0,
        deadline: None,
    };
    assert!(matches!(
        state.sink(),
        Err(wit::ProviderError::OutputRejected(_))
    ));
}

#[test]
fn checking_a_component_compiles_it_without_running_it() {
    let runtime = WasmRuntime::new(None).unwrap();
    // The component would trap on instantiation if anything in it ran.
    let start_traps = r#"(component
        (core module $m (func $start unreachable) (start $start))
        (core instance (instantiate $m)))"#;
    assert!(matches!(
        runtime.check(start_traps.as_bytes()),
        Err(LoadError::MissingExport)
    ));
    let wasi = r#"(component (import "wasi:cli/environment@0.2.0" (instance)))"#;
    assert!(matches!(
        runtime.check(wasi.as_bytes()),
        Err(LoadError::ForbiddenImport(name)) if name == "wasi:cli/environment@0.2.0"
    ));
    assert!(matches!(
        runtime.check(b"\0asm garbage"),
        Err(LoadError::Compile(_))
    ));
}
