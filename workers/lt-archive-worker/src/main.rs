//! Standalone archive pack executable, launched by the native format host.
//!
//! Without arguments it serves RAR. `--7z` serves 7z/CB7, `--tar` serves
//! TAR/CBT, `--lha` serves LHA/LZH, and `--zip-recovery` serves damaged ZIPs.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
mod libarchive;
#[cfg(target_os = "linux")]
mod rar;
#[cfg(target_os = "linux")]
mod sevenz;
#[cfg(target_os = "linux")]
mod stream;
#[cfg(target_os = "linux")]
mod tar_lha;
#[cfg(target_os = "linux")]
mod zip_recovery;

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
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => lt_codec_worker::run(rar::RarProvider::default()),
        [mode] if mode == "--7z" => lt_codec_worker::run(sevenz::SevenzProvider::default()),
        [mode] if mode == "--tar" => lt_codec_worker::run(tar_lha::Provider::tar()),
        [mode] if mode == "--lha" => tar_lha::run_lha(),
        [mode] if mode == "--zip-recovery" => {
            lt_codec_worker::run(zip_recovery::ZipRecoveryProvider::default())
        }
        _ => {
            eprintln!("usage: lt-archive-worker [--7z | --tar | --lha | --zip-recovery]");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("the archive worker currently requires the Linux native provider host");
    ExitCode::FAILURE
}
