//! Runs a Leafturn component in the confined Linux Wasmtime worker.

#[cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn main() -> std::process::ExitCode {
    lt_format_host::wasm::worker::main()
}

#[cfg(not(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn main() {
    eprintln!("the confined Wasm helper is unavailable on this platform");
    std::process::exit(1);
}
