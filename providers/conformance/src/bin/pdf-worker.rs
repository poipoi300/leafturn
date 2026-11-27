//! The PDF provider on its pure-Rust backend as a native worker, so the
//! suite's results do not depend on a PDFium being installed. The shipped
//! worker, `lt-pdf-worker`, chooses its backend at start.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use lt_pdf::{BackendChoice, HayroBackend, PdfConfig, PdfProvider};
    lt_codec_worker::run(PdfProvider::with_backend(
        PdfConfig {
            backend: BackendChoice::Hayro,
            ..PdfConfig::default()
        },
        Box::new(HayroBackend),
    ))
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("native workers are Linux-only in spike D");
    std::process::exit(2);
}
