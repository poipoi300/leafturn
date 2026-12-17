//! The fault-injection provider as a native worker.

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn main() -> std::process::ExitCode {
    lt_codec_worker::run(lt_fault::FaultProvider::default())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn main() {
    eprintln!("native worker transport is unavailable on this platform");
    std::process::exit(2);
}
