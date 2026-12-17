//! Standalone Windows JPEG XR worker for the bundled native format transport.

use std::process::ExitCode;

#[cfg(any(windows, test))]
mod bounds;
#[cfg(windows)]
mod wic;

#[cfg(windows)]
fn main() -> ExitCode {
    lt_codec_worker::run(wic::WicProvider::new())
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("the WIC worker requires Windows");
    ExitCode::FAILURE
}
