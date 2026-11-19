//! Spike D measurement harness: adapter overhead, throughput, reload, reads,
//! cutoffs and limits for the built-in, Wasm and worker executors.
//!
//! Every scenario drives providers only through `FormatProvider`. Results
//! are rewritten to the output file after each scenario, so an interrupted
//! run keeps everything measured so far.
#![cfg(target_os = "linux")]

pub mod report;
pub mod scenarios;
pub mod stats;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lt_format_host::wasm::{WasmConfig, WasmRuntime};

/// Paths of the worker binaries the scenarios start.
#[derive(Clone, Debug)]
pub struct Workers {
    /// The PNG provider as a native worker.
    pub png: PathBuf,
    /// The fault provider as a native worker.
    pub fault: PathBuf,
    /// libheif as a native worker.
    pub heif: PathBuf,
    /// The PNG guest inside a worker process.
    pub wasm_png: PathBuf,
    /// The fault guest inside a worker process.
    pub wasm_fault: PathBuf,
}

impl Workers {
    /// The binaries built next to `dir` (Cargo's output directory).
    #[must_use]
    pub fn beside(dir: &Path) -> Self {
        Self {
            png: dir.join("spike-d-png-worker"),
            fault: dir.join("spike-d-fault-worker"),
            heif: dir.join("spike-d-heif-worker"),
            wasm_png: dir.join("spike-d-wasm-png-worker"),
            wasm_fault: dir.join("spike-d-wasm-fault-worker"),
        }
    }

    fn missing(&self) -> Vec<&Path> {
        [
            &self.png,
            &self.fault,
            &self.heif,
            &self.wasm_png,
            &self.wasm_fault,
        ]
        .into_iter()
        .map(PathBuf::as_path)
        .filter(|path| !path.is_file())
        .collect()
    }
}

/// Serves `guest` from a worker process: Wasm inside a native worker.
pub fn wasm_worker_main(guest: &[u8]) -> ExitCode {
    let provider =
        WasmRuntime::new(None).and_then(|runtime| runtime.load(guest, WasmConfig::default()));
    match provider {
        Ok(provider) => lt_codec_worker::run(provider),
        Err(error) => {
            eprintln!("loading the guest failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `<results.json> [scale]`: runs every scenario `scale` times the default
/// sample counts (default 1).
pub fn bench_main(args: Vec<String>) -> ExitCode {
    let Some(output) = args.first() else {
        eprintln!("usage: d-provider-boundary <results.json> [scale]");
        return ExitCode::FAILURE;
    };
    let scale = match args.get(1).map(|scale| scale.parse::<usize>()) {
        None => 1,
        Some(Ok(scale)) if scale > 0 => scale,
        Some(_) => {
            eprintln!("scale must be a positive integer");
            return ExitCode::FAILURE;
        }
    };
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let workers = Workers::beside(&dir.unwrap_or_default());
    let missing = workers.missing();
    if !missing.is_empty() {
        eprintln!(
            "build the workers first (cargo build --release -p d-provider-boundary --bins): {missing:?}"
        );
        return ExitCode::FAILURE;
    }
    match scenarios::run_all(&workers, scenarios::Plan::full(scale), Path::new(output)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
