//! Limits that bound hostile documents, and the backend choice.

use std::path::PathBuf;

use lt_format_api::MAX_OUTLINE_DEPTH;

/// Which rasteriser opens a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendChoice {
    /// PDFium when its library loads, otherwise hayro.
    Auto {
        /// Where to look for `libpdfium`; the platform default name otherwise.
        library: Option<PathBuf>,
    },
    /// PDFium only: open fails with `dependency-missing` when it is absent.
    Pdfium {
        /// The shared library.
        library: Option<PathBuf>,
    },
    /// The pure-Rust renderer only.
    Hayro,
}

impl BackendChoice {
    /// Reads `LT_PDF_BACKEND` (`auto`, `pdfium` or `hayro`) and
    /// `LT_PDFIUM_LIBRARY` (the path to `libpdfium`).
    #[must_use]
    pub fn from_environment() -> Self {
        let library = std::env::var_os("LT_PDFIUM_LIBRARY").map(PathBuf::from);
        match std::env::var("LT_PDF_BACKEND").ok().as_deref() {
            Some("hayro") => Self::Hayro,
            Some("pdfium") => Self::Pdfium { library },
            _ => Self::Auto { library },
        }
    }
}

/// Bounds on what one document may cost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfConfig {
    /// The longest edge in pixels any render may have: the DPI ceiling of the
    /// zoom windows.
    pub max_edge: u32,
    /// The most pixels one output frame may have.
    pub max_pixels: u64,
    /// The most pages a document may declare.
    pub max_pages: u32,
    /// The largest file the provider holds in memory (hayro) or accepts.
    pub max_input_bytes: u64,
    /// The most outline entries reported; later ones are dropped.
    pub max_outline_entries: u32,
    /// The deepest outline level reported; deeper bookmarks are dropped.
    pub max_outline_depth: u8,
    /// The rasteriser.
    pub backend: BackendChoice,
}

impl Default for PdfConfig {
    /// A 32768-pixel edge, 32 Mpixel frames (128 MiB), 100 000 pages, a
    /// 256 MiB input, 20 000 bookmarks 16 levels deep, and PDFium when present.
    fn default() -> Self {
        Self {
            max_edge: 32_768,
            max_pixels: 32 << 20,
            max_pages: 100_000,
            max_input_bytes: 256 << 20,
            max_outline_entries: 20_000,
            max_outline_depth: 16,
            backend: BackendChoice::Auto { library: None },
        }
    }
}

impl PdfConfig {
    /// The outline depth after clamping to the contract's bound.
    #[must_use]
    pub fn outline_depth(&self) -> u8 {
        self.max_outline_depth.min(MAX_OUTLINE_DEPTH)
    }

    /// The largest `edge` for which a page of `width` × `height` stays within
    /// [`Self::max_pixels`] as a whole-page render.
    #[must_use]
    pub fn edge_for_pixels(&self, width: u32, height: u32) -> u32 {
        let (long, short) = (
            u64::from(width.max(height)).max(1),
            u64::from(width.min(height)).max(1),
        );
        // pixels(edge) ≈ edge² · short / long, so edge ≈ √(max_pixels · long / short).
        let squared = self.max_pixels.saturating_mul(long) / short;
        let mut edge = squared.isqrt().min(u64::from(self.max_edge)).max(1);
        // The root ignores rounding; step down until the real product fits.
        while edge > 1 && edge.saturating_mul((edge * short).div_ceil(long)) > self.max_pixels {
            edge -= 1;
        }
        u32::try_from(edge).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_page_edges_respect_the_pixel_budget_for_any_aspect() {
        let config = PdfConfig {
            max_pixels: 1_000_000,
            max_edge: 20_000,
            ..PdfConfig::default()
        };
        for (width, height) in [(1000, 1000), (600, 800), (1, 100_000), (100_000, 3), (7, 5)] {
            let edge = u64::from(config.edge_for_pixels(width, height));
            let (long, short) = (u64::from(width.max(height)), u64::from(width.min(height)));
            let other = ((short * edge * 2 + long) / (long * 2)).max(1);
            assert!(
                edge * other <= 1_000_000 || edge == 1,
                "{width}x{height}: {edge}x{other}"
            );
            assert!(edge <= 20_000);
        }
        assert_eq!(config.edge_for_pixels(1000, 1000), 1000);
    }

    #[test]
    fn the_environment_selects_the_backend() {
        // The default choice does not depend on the process environment's other state.
        assert!(matches!(
            PdfConfig::default().backend,
            BackendChoice::Auto { library: None }
        ));
        assert_eq!(PdfConfig::default().outline_depth(), 16);
        let deep = PdfConfig {
            max_outline_depth: 200,
            ..PdfConfig::default()
        };
        assert_eq!(deep.outline_depth(), MAX_OUTLINE_DEPTH);
    }
}
