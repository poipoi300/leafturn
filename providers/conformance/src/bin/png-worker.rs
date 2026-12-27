//! The PNG provider as a native worker, for measuring the process boundary.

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
