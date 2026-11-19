//! The libheif provider as a supervised native worker.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_codec_worker::run(lt_heif::HeifProvider::default())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("native workers are Linux-only in spike D");
    std::process::exit(2);
}
