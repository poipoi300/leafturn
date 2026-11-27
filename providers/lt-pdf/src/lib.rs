//! The first-party PDF provider: a paged-document `lt:format` provider with a
//! PDFium backend bound at run time and a pure-Rust backend (hayro) that
//! needs nothing installed.
//!
//! Two layers:
//!
//! * [`PdfProvider`] and its session speak `lt:format`: a pure probe, page
//!   geometry, whole-page and region decode, zoom windows ([`PageView`]) and
//!   the outline, all bounded by [`PdfConfig`].
//! * A [`Backend`] opens the bytes and rasterises. [`HayroBackend`] is always
//!   present; [`PdfiumBackend`] (feature `pdfium`) loads `libpdfium` with
//!   `dlopen` through `pdfium-render`, so a host without the library still has
//!   a working reader. `docs/pdf-provider.md` compares the two.
//!
//! The worker binary `lt-pdf-worker` serves a provider over the wire protocol
//! with OS confinement; see `lt-codec-worker`.
//!
//! [`PageView`]: lt_format_api::PageView

mod backend;
mod config;
mod hayro_backend;
#[cfg(feature = "pdfium")]
mod pdfium_backend;
mod provider;
mod session;
mod text;

pub use backend::{Backend, BackendDocument, Outline, OutlineItem, RenderJob};
pub use config::{BackendChoice, PdfConfig};
pub use hayro_backend::HayroBackend;
#[cfg(feature = "pdfium")]
pub use pdfium_backend::{PdfiumBackend, PdfiumLoadError};
pub use provider::{PROVIDER_ID, PdfProvider, probe_head};
