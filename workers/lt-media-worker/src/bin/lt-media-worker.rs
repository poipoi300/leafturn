//! The media worker executable; the supervisor in `lt-format-host` starts it.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_media_worker::run()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("native workers are Linux-only in spike E");
    std::process::exit(2);
}
