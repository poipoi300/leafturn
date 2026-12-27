//! The PNG provider as a native worker, for measuring the process boundary.

// The restricted Windows launcher passes pipes explicitly and cannot start a console.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn main() -> std::process::ExitCode {
    #[cfg(any(target_os = "macos", windows))]
    if let Some(path) = std::env::var_os("LT_TEST_UNGRANTED_FILE") {
        #[cfg(target_os = "macos")]
        let refused = std::fs::File::open(path);
        #[cfg(windows)]
        let refused = std::fs::OpenOptions::new().write(true).open(path);
        if !matches!(refused, Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied) {
            eprintln!("ungranted fixture was not denied before worker initialization");
            return std::process::ExitCode::FAILURE;
        }
    }
    lt_codec_worker::run(lt_png::PngProvider::default())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn main() {
    eprintln!("native worker transport is unavailable on this platform");
    std::process::exit(2);
}
