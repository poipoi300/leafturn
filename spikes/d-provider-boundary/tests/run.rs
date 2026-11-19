//! Runs every scenario at the smallest sizes against the real workers.
#![cfg(target_os = "linux")]

use std::path::PathBuf;

use d_provider_boundary::Workers;
use d_provider_boundary::scenarios::{Plan, run_all};

fn workers() -> Workers {
    Workers {
        png: PathBuf::from(env!("CARGO_BIN_EXE_spike-d-png-worker")),
        fault: PathBuf::from(env!("CARGO_BIN_EXE_spike-d-fault-worker")),
        heif: PathBuf::from(env!("CARGO_BIN_EXE_spike-d-heif-worker")),
        wasm_png: PathBuf::from(env!("CARGO_BIN_EXE_spike-d-wasm-png-worker")),
        wasm_fault: PathBuf::from(env!("CARGO_BIN_EXE_spike-d-wasm-fault-worker")),
    }
}

#[test]
fn a_small_run_records_every_scenario() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("results.json");
    let plan = Plan {
        tiles: 3,
        reloads: 2,
        throughput_edge: 256,
        throughput: 2,
        heif: 2,
        cutoffs: 1,
    };
    run_all(&workers(), plan, &output).unwrap();
    let results: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&output).unwrap()).unwrap();
    for key in [
        "environment",
        "plan",
        "limits",
        "reload",
        "reads",
        "tiles",
        "throughput",
        "heif",
        "cutoffs",
    ] {
        assert!(results.get(key).is_some(), "{key} missing");
    }
    assert_eq!(results["tiles"]["png_512"]["wasm"]["overhead"]["count"], 3);
    assert_eq!(results["reload"]["cache_hits"], true);
    assert_eq!(results["limits"]["min_memories"], 1);
    assert!(
        results["cutoffs"]["worker_confinement"]["seccomp"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(results["throughput"]["builtin"]["relative_to_builtin"], 1.0);
    assert!(!output.with_extension("cwasm-cache").exists());
}

#[test]
fn bench_main_refuses_bad_arguments_and_missing_workers() {
    use std::process::ExitCode;
    assert_eq!(
        d_provider_boundary::bench_main(Vec::new()),
        ExitCode::FAILURE
    );
    assert_eq!(
        d_provider_boundary::bench_main(vec!["x.json".into(), "0".into()]),
        ExitCode::FAILURE
    );
    assert_eq!(
        d_provider_boundary::bench_main(vec!["x.json".into(), "two".into()]),
        ExitCode::FAILURE
    );
    assert_eq!(
        d_provider_boundary::bench_main(vec!["x.json".into()]),
        ExitCode::FAILURE,
        "test binaries have no workers beside them"
    );
}

#[test]
fn a_guest_that_fails_to_load_ends_the_worker() {
    assert_eq!(
        d_provider_boundary::wasm_worker_main(b"not wasm"),
        std::process::ExitCode::FAILURE
    );
}

#[test]
fn a_worker_required_to_confine_that_cannot_is_refused() {
    use lt_format_host::worker::{StartError, WorkerProvider, WorkerSpec};
    // The Wasm worker starts Wasmtime's threads before its hello, so it never
    // confines; a spec that requires confinement must not accept it.
    let mut spec = WorkerSpec::new(workers().wasm_fault);
    spec.memory_bytes = None;
    match WorkerProvider::start(spec) {
        Err(StartError::Unconfined(confinement)) => {
            assert!(!confinement.seccomp, "{confinement:?}")
        }
        other => panic!("{other:?}"),
    }
}
