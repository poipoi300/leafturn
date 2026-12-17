//! The png Wasm guest hosted inside a worker process.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    #[cfg(all(
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    if std::env::args_os().len() > 1 {
        return lt_format_host::wasm::worker::main();
    }
    d_provider_boundary::wasm_worker_main(conformance::PNG_GUEST)
}
#[cfg(not(target_os = "linux"))]
fn main() {}
