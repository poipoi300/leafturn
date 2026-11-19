//! The fault Wasm guest hosted inside a worker process.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    d_provider_boundary::wasm_worker_main(conformance::FAULT_GUEST)
}
#[cfg(not(target_os = "linux"))]
fn main() {}
