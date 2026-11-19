//! The fault provider as a native worker.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_codec_worker::run(lt_fault::FaultProvider::default())
}
#[cfg(not(target_os = "linux"))]
fn main() {}
