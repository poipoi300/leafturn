//! Standalone archive pack executable, launched by the native format host.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
mod libarchive;
#[cfg(target_os = "linux")]
mod rar;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    // SAFETY: setlocale copies the name. This process is still single-threaded.
    let utf8 = [c"C.UTF-8", c"en_US.UTF-8", c"C.utf8"]
        .into_iter()
        .any(|name| !unsafe { libc::setlocale(libc::LC_CTYPE, name.as_ptr()) }.is_null());
    if !utf8 {
        eprintln!("lt-archive-worker needs a UTF-8 locale");
        return ExitCode::FAILURE;
    }
    lt_codec_worker::run(rar::RarProvider::default())
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("the archive worker currently requires the Linux native provider host");
    ExitCode::FAILURE
}
