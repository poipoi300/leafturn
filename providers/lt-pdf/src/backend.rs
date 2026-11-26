//! The seam between the provider and a rasteriser.

use lt_format_api::{ByteSource, ProviderError, Region};

use crate::config::PdfConfig;

/// One bookmark as a backend found it, before the provider bounds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineItem {
    /// Nesting level, 0 at the top.
    pub depth: u8,
    /// The label.
    pub title: String,
    /// The page opened, when the bookmark points at one in this document.
    pub page: Option<u32>,
}

/// A document's bookmarks in reading order, parents before children.
pub type Outline = Vec<OutlineItem>;

/// What to rasterise: one page at one scale, cut to one window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderJob {
    /// Page index.
    pub index: u32,
    /// The whole page's size in pixels at this scale.
    pub page: (u32, u32),
    /// The part to produce, in the coordinates of `page`.
    pub window: Region,
}

/// An opened document. All calls on one document are serialised by the
/// session; PDFium additionally serialises across documents.
pub trait BackendDocument: Send {
    /// Pages in the document, at least one.
    fn page_count(&self) -> u32;

    /// Width and height of page `index` in points after rotation and
    /// cropping, finite and positive.
    ///
    /// # Errors
    ///
    /// A typed error for a page that cannot be loaded.
    fn page_points(&mut self, index: u32) -> Result<(f32, f32), ProviderError>;

    /// The bookmarks, bounded by the configuration.
    ///
    /// # Errors
    ///
    /// A typed error when the structure cannot be read at all; a damaged
    /// outline otherwise yields what could be read.
    fn outline(&mut self, config: &PdfConfig) -> Result<Outline, ProviderError>;

    /// Renders the window as tightly packed, opaque RGBA8 rows over white and
    /// passes them to `emit` as one slice of `window.width * window.height * 4`
    /// bytes.
    ///
    /// # Errors
    ///
    /// A typed error when the page cannot be drawn or memory cannot be had.
    fn render(
        &mut self,
        job: &RenderJob,
        emit: &mut dyn FnMut(&[u8]) -> Result<(), ProviderError>,
    ) -> Result<(), ProviderError>;
}

/// A rasteriser that can open documents.
pub trait Backend: Send {
    /// A short name for logs and the provider version: `hayro` or `pdfium`.
    fn name(&self) -> &'static str;

    /// Whether the backend reads a large file through the source instead of
    /// holding it all.
    fn streams(&self) -> bool;

    /// The longest page edge in pixels the backend can render in one window.
    fn max_edge(&self) -> u32 {
        u32::MAX
    }

    /// Opens a document, taking ownership of the source.
    ///
    /// # Errors
    ///
    /// `password-required`, `corrupt`, `truncated`, or a limit.
    fn open(
        &self,
        source: Box<dyn ByteSource>,
        config: &PdfConfig,
    ) -> Result<Box<dyn BackendDocument>, ProviderError>;
}
