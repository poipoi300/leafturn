//! The PNG provider as a native worker, for measuring the process boundary.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_codec_worker::run(lt_png::PngProvider::default())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("native workers are Linux-only in spike D");
    std::process::exit(2);
}
