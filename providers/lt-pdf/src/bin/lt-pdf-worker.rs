//! The PDF provider as a supervised, confined native worker.
//!
//! The provider is built before `run` confines the process, because loading
//! `libpdfium` needs to open and map files, which confinement forbids. Set
//! `LT_PDFIUM_LIBRARY` to the library, or place `libpdfium.so` beside this
//! executable; with neither the worker renders with the pure-Rust backend.
//! `LT_PDF_BACKEND` (`auto`, `pdfium` or `hayro`) forces a choice, and a
//! forced `pdfium` that does not load stops the worker at startup.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match lt_pdf::PdfProvider::from_environment() {
        Ok(provider) => lt_codec_worker::run(provider),
        Err(error) => {
            eprintln!("lt-pdf-worker: {error}");
            std::process::ExitCode::from(2)
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("native workers are Linux-only for now");
    std::process::exit(2);
}
