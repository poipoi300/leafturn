//! The `lt:format` provider: probe, open and the backend choice.

use lt_format_api::{
    AccessClass, ByteSource, FormatProvider, MAX_PROBE_HEAD, MediaClass, ProbeResult,
    ProviderError, ProviderInfo, Session,
};

use crate::backend::Backend;
use crate::config::{BackendChoice, PdfConfig};
use crate::hayro_backend::HayroBackend;
use crate::session::PdfSession;

/// The provider's reverse-DNS ID.
pub const PROVIDER_ID: &str = "org.leafturn.pdf";

/// How far into the file a conforming reader looks for the `%PDF-` header.
const HEADER_WINDOW: usize = 1024;

/// Scores a head of bytes. Pure: it reads nothing but `head`, never parses
/// the file, and looks at no more than the first kilobyte.
///
/// A header at offset 0 scores 95; one after leading junk, which readers
/// accept, scores 60; anything else is not a PDF.
#[must_use]
pub fn probe_head(head: &[u8]) -> u8 {
    let window = &head[..head.len().min(HEADER_WINDOW.min(MAX_PROBE_HEAD))];
    let Some(at) = window.windows(5).position(|bytes| bytes == b"%PDF-") else {
        return 0;
    };
    // `%PDF-1.7`, `%PDF-2.0`: a digit must follow.
    if !window.get(at + 5).is_some_and(u8::is_ascii_digit) {
        return 0;
    }
    if at == 0 { 95 } else { 60 }
}

/// The PDF provider over one backend.
pub struct PdfProvider {
    info: ProviderInfo,
    config: PdfConfig,
    backend: Box<dyn Backend>,
}

impl std::fmt::Debug for PdfProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PdfProvider")
            .field("info", &self.info)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl PdfProvider {
    /// A provider over the backend `config` chooses. Loading PDFium happens
    /// here, so a worker constructs the provider before it confines itself.
    ///
    /// # Errors
    ///
    /// [`ProviderError::DependencyMissing`] when the choice requires PDFium
    /// and its library does not load.
    pub fn new(config: PdfConfig) -> Result<Self, ProviderError> {
        let backend: Box<dyn Backend> = match config.backend.clone() {
            BackendChoice::Hayro => Box::new(HayroBackend),
            #[cfg(feature = "pdfium")]
            BackendChoice::Pdfium { library } => Box::new(
                crate::pdfium_backend::PdfiumBackend::load(library.as_deref())
                    .map_err(|error| ProviderError::DependencyMissing(error.to_string()))?,
            ),
            #[cfg(feature = "pdfium")]
            BackendChoice::Auto { library } => {
                match crate::pdfium_backend::PdfiumBackend::load(library.as_deref()) {
                    Ok(pdfium) => Box::new(pdfium),
                    Err(_) => Box::new(HayroBackend),
                }
            }
            #[cfg(not(feature = "pdfium"))]
            BackendChoice::Pdfium { .. } => {
                return Err(ProviderError::DependencyMissing(
                    "this build has no PDFium support".into(),
                ));
            }
            #[cfg(not(feature = "pdfium"))]
            BackendChoice::Auto { .. } => Box::new(HayroBackend),
        };
        Ok(Self::with_backend(config, backend))
    }

    /// A provider over an explicit backend.
    #[must_use]
    pub fn with_backend(config: PdfConfig, backend: Box<dyn Backend>) -> Self {
        let info = ProviderInfo {
            id: PROVIDER_ID.into(),
            version: format!("{} ({})", env!("CARGO_PKG_VERSION"), backend.name()),
            media: vec![MediaClass::Document],
            extensions: vec!["pdf".into()],
        };
        Self {
            info,
            config,
            backend,
        }
    }

    /// The backend in use: `pdfium` or `hayro`.
    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }
}

impl Default for PdfProvider {
    /// The environment's backend choice, falling back to hayro when a
    /// requested PDFium does not load.
    fn default() -> Self {
        let config = PdfConfig {
            backend: BackendChoice::from_environment(),
            ..PdfConfig::default()
        };
        Self::new(config).unwrap_or_else(|_| {
            Self::with_backend(
                PdfConfig {
                    backend: BackendChoice::Hayro,
                    ..PdfConfig::default()
                },
                Box::new(HayroBackend),
            )
        })
    }
}

impl FormatProvider for PdfProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        _name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        Ok(match probe_head(head) {
            0 => ProbeResult::NOT_MINE,
            score => ProbeResult {
                score,
                media: MediaClass::Document,
                access: AccessClass::Random,
            },
        })
    }

    fn supports_large_source(&self, head: &[u8]) -> bool {
        self.backend.streams() && probe_head(head) > 0
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let document = self.backend.open(source, &self.config)?;
        Ok(Box::new(PdfSession::new(document, self.config.clone())?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_score_by_position_and_need_a_version_digit() {
        assert_eq!(probe_head(b"%PDF-1.7\n"), 95);
        assert_eq!(probe_head(b"%PDF-2.0"), 95);
        assert_eq!(probe_head(b"junk\r\n%PDF-1.4\n"), 60);
        assert_eq!(probe_head(b"%PDF-"), 0, "no digit");
        assert_eq!(probe_head(b"%PDF-x"), 0);
        assert_eq!(probe_head(b"%PDF"), 0);
        assert_eq!(probe_head(b""), 0);
        assert_eq!(probe_head(b"PK\x03\x04"), 0);
        let mut late = vec![b' '; 1020];
        late.extend_from_slice(b"%PDF-1.7");
        assert_eq!(probe_head(&late), 0, "past the first kilobyte");
        let mut edge = vec![b' '; 1018];
        edge.extend_from_slice(b"%PDF-1.7");
        assert_eq!(probe_head(&edge), 60);
    }

    #[test]
    fn probing_is_pure_and_names_the_document_class() {
        let mut provider = PdfProvider::with_backend(PdfConfig::default(), Box::new(HayroBackend));
        let verdict = provider.probe(b"%PDF-1.7", Some("a.txt")).unwrap();
        assert_eq!(
            verdict,
            ProbeResult {
                score: 95,
                media: MediaClass::Document,
                access: AccessClass::Random
            }
        );
        assert_eq!(
            provider.probe(b"%PDF-1.7", Some("a.txt")).unwrap(),
            verdict,
            "the name hint does not matter"
        );
        assert_eq!(
            provider.probe(b"hello", None).unwrap(),
            ProbeResult::NOT_MINE
        );
        assert_eq!(provider.info().id, PROVIDER_ID);
        assert_eq!(provider.info().media, [MediaClass::Document]);
        assert_eq!(provider.info().extensions, ["pdf"]);
        assert!(provider.info().version.ends_with("(hayro)"));
        assert!(!provider.supports_large_source(b"%PDF-1.7"));
        assert!(format!("{provider:?}").contains("org.leafturn.pdf"));
    }
}
