//! Paged documents (PDF): a book of pages that render at any size, with an
//! outline, opened through a registered `document` provider (RFC 0160).
//!
//! [`Document`] drives one provider session within the output contract.
//! [`DocumentOptions`] carries NeeView's two PDF settings and its sizing rule,
//! with the fixed 1920 × 1080 ceiling replaced by a size that follows the
//! viewport. [`DocumentBook`] opens a file and gives the reader its page
//! order, page labels and bookmarks.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use lt_core::locator::{
    OccurrenceLocator, PageEvidence, PageLocator, PageSelector, Resolution, RootLocator,
};
use lt_core::page_order::{OutlineItem, PageGeneration, PageHandle, PageListing, PageOrder};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, Description, FormatProvider, Frame, FrameBuf, Limit,
    MAX_OUTLINE_PAGE, MediaClass, OutlineEntry, OutputContract, PageGeometry, PageView,
    ProviderError, ReadError, Region, Session,
};

use crate::book::BookError;
use crate::registry::Registry;
use crate::source::FileSource;

/// NeeView's `Config.Archive.Pdf.RenderSize` default.
pub const RENDER_SIZE: (u32, u32) = (1920, 1080);

/// NeeView's `Config.Performance.MaximumSize` default.
pub const MAXIMUM_SIZE: (u32, u32) = (4096, 4096);

/// The most bookmarks a book keeps, however many the file declares.
pub const MAX_BOOKMARKS: usize = 50_000;

/// The most pages a book accepts from a provider, however many it declares.
pub const MAX_PAGES: u32 = 1 << 20;

const FRAME_BYTES: u64 = 256 << 20;

/// NeeView's PDF sizing settings and the frame budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentOptions {
    /// `Config.Archive.Pdf.RenderSize`: the size a page that would show
    /// smaller is rendered up to. At least 256 on each side.
    pub render_size: (u32, u32),
    /// `Config.Performance.MaximumSize`: the largest a render grows past the
    /// page's own size. At least 1024 on each side.
    pub maximum_size: (u32, u32),
    /// The most bytes one frame may take.
    pub frame_bytes: u64,
}

impl Default for DocumentOptions {
    fn default() -> Self {
        Self::new(RENDER_SIZE, MAXIMUM_SIZE)
    }
}

impl DocumentOptions {
    /// Settings with NeeView's lower bounds applied.
    #[must_use]
    pub fn new(render_size: (u32, u32), maximum_size: (u32, u32)) -> Self {
        Self {
            render_size: (render_size.0.max(256), render_size.1.max(256)),
            maximum_size: (maximum_size.0.max(1024), maximum_size.1.max(1024)),
            frame_bytes: FRAME_BYTES,
        }
    }

    /// The size NeeView renders a page at when `requested` is how big it will
    /// show (`PdfPictureSource.FixedSize`): the request, or the page's own size
    /// when there is none; raised to fill [`Self::render_size`] when it fits
    /// inside; then cut to the page's size or [`Self::maximum_size`],
    /// whichever is larger.
    #[must_use]
    pub fn fixed_size(&self, source: (u32, u32), requested: Option<(u32, u32)>) -> (u32, u32) {
        let size = requested.filter(|&(w, h)| w > 0 && h > 0).unwrap_or(source);
        let fits = |inner: (u32, u32), outer: (u32, u32)| inner.0 <= outer.0 && inner.1 <= outer.1;
        let uniform = |inner: (u32, u32), outer: (u32, u32)| {
            let scale = (f64::from(outer.0) / f64::from(inner.0))
                .min(f64::from(outer.1) / f64::from(inner.1));
            (scaled(inner.0, scale), scaled(inner.1, scale))
        };
        let size = if fits(size, self.render_size) {
            uniform(size, self.render_size)
        } else {
            size
        };
        let limit = (
            source.0.max(self.maximum_size.0),
            source.1.max(self.maximum_size.1),
        );
        if fits(size, limit) {
            size
        } else {
            uniform(size, limit)
        }
    }

    /// The `Scaled` edge for a page that will show about `requested` pixels
    /// in size: the viewport-following replacement for a fixed ceiling,
    /// never above the provider's own ceiling for the page.
    #[must_use]
    pub fn edge(&self, geometry: &PageGeometry, requested: Option<(u32, u32)>) -> u32 {
        let (width, height) = self.fixed_size((geometry.width, geometry.height), requested);
        width.max(height).clamp(1, geometry.max_edge)
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the product is rounded and clamped into u32 first"
)]
fn scaled(side: u32, scale: f64) -> u32 {
    (f64::from(side) * scale)
        .round()
        .clamp(1.0, f64::from(u32::MAX)) as u32
}

/// What to render of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTarget {
    /// The whole page at its own size.
    Source,
    /// The whole page with its longest edge at this many pixels, which may
    /// exceed the page's own size up to the provider's ceiling.
    Fit(u32),
    /// A rectangle of the page at its own size.
    Region(Region),
    /// A window of the page at a zoom, for crisp detail while zoomed.
    View {
        /// The longest page edge at this zoom.
        edge: u32,
        /// The part to render, in that zoom's pixels.
        window: Region,
    },
}

/// An open document.
pub struct Document {
    session: Box<dyn Session>,
    description: Description,
    geometry: HashMap<u32, PageGeometry>,
    options: DocumentOptions,
}

impl std::fmt::Debug for Document {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Document")
            .field("pages", &self.description.page_count)
            .finish_non_exhaustive()
    }
}

impl Document {
    /// Opens `source` with `provider`.
    ///
    /// # Errors
    ///
    /// The provider's open or describe failure, or `unsupported` when the
    /// session is not a document.
    pub fn open(
        provider: &mut dyn FormatProvider,
        source: Box<dyn ByteSource>,
        options: DocumentOptions,
    ) -> Result<Self, ProviderError> {
        Self::from_session(provider.open(source)?, options)
    }

    /// Wraps a session that has just been opened.
    ///
    /// # Errors
    ///
    /// The describe failure, or `unsupported` for a session without pages.
    pub fn from_session(
        mut session: Box<dyn Session>,
        options: DocumentOptions,
    ) -> Result<Self, ProviderError> {
        let description = session.describe()?.checked()?;
        if description.page_count == 0 {
            return Err(ProviderError::Unsupported);
        }
        // The count comes from a provider that may be a plugin; the page table
        // is sized from it.
        if description.page_count > MAX_PAGES {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        Ok(Self {
            session,
            description,
            geometry: HashMap::new(),
            options,
        })
    }

    /// Pages in the document.
    #[must_use]
    pub fn page_count(&self) -> u32 {
        self.description.page_count
    }

    /// The sizing settings in force.
    #[must_use]
    pub const fn options(&self) -> &DocumentOptions {
        &self.options
    }

    /// How page `index` renders. Remembered after the first answer.
    ///
    /// # Errors
    ///
    /// The provider's failure for the page, including a page that does not exist.
    pub fn geometry(&mut self, index: u32) -> Result<PageGeometry, ProviderError> {
        if let Some(known) = self.geometry.get(&index) {
            return Ok(*known);
        }
        if index >= self.description.page_count {
            return Err(ProviderError::OutputRejected(format!(
                "page {index} outside {} pages",
                self.description.page_count
            )));
        }
        let found = self.session.page_geometry(index)?.checked()?;
        self.geometry.insert(index, found);
        Ok(found)
    }

    /// Renders `target` of page `index` into a validated frame.
    ///
    /// # Errors
    ///
    /// The provider's failure, or `output-rejected` for output that breaks
    /// the contract.
    pub fn render(&mut self, index: u32, target: PageTarget) -> Result<Frame, ProviderError> {
        let geometry = self.geometry(index)?;
        let max_bytes = self.options.frame_bytes;
        let (contract, call) = match target {
            PageTarget::Source => Self::whole(
                &self.description,
                &geometry,
                index,
                DecodeTarget::Full,
                max_bytes,
            )?,
            PageTarget::Fit(edge) => Self::whole(
                &self.description,
                &geometry,
                index,
                DecodeTarget::Scaled(edge),
                max_bytes,
            )?,
            PageTarget::Region(region) => Self::whole(
                &self.description,
                &geometry,
                index,
                DecodeTarget::Region(region),
                max_bytes,
            )?,
            PageTarget::View { edge, window } => {
                let view = PageView {
                    index,
                    edge,
                    window,
                };
                (
                    OutputContract::for_view(&self.description, &geometry, &view, max_bytes)?,
                    Call::View(view),
                )
            }
        };
        let mut sink = FrameBuf::new(contract);
        match call {
            Call::Decode(request) => self.session.decode(&request, &mut sink)?,
            Call::View(view) => self.session.decode_view(&view, &mut sink)?,
        }
        sink.finish()
    }

    fn whole(
        description: &Description,
        geometry: &PageGeometry,
        index: u32,
        target: DecodeTarget,
        max_bytes: u64,
    ) -> Result<(OutputContract, Call), ProviderError> {
        Ok((
            OutputContract::for_page(description, geometry, index, target, max_bytes)?,
            Call::Decode(DecodeRequest { index, target }),
        ))
    }

    /// Renders page `index` the way NeeView would when it will show about
    /// `requested` pixels, or at the page's own size for `None`.
    ///
    /// # Errors
    ///
    /// As [`Self::render`].
    pub fn render_for_display(
        &mut self,
        index: u32,
        requested: Option<(u32, u32)>,
    ) -> Result<Frame, ProviderError> {
        let geometry = self.geometry(index)?;
        self.render(
            index,
            PageTarget::Fit(self.options.edge(&geometry, requested)),
        )
    }

    /// Every bookmark, in order, checked against the page count and
    /// bounded by [`MAX_BOOKMARKS`]. A provider without an outline gives none.
    ///
    /// # Errors
    ///
    /// The provider's failure, other than having no outline.
    pub fn outline(&mut self) -> Result<Vec<OutlineEntry>, ProviderError> {
        let mut found = Vec::new();
        let mut cursor = 0;
        // Each call must advance, and the total is bounded, so a provider that
        // never ends its outline cannot hold the host.
        for _ in 0..=MAX_BOOKMARKS {
            let page = match self.session.outline(cursor, MAX_OUTLINE_PAGE.min(256)) {
                Ok(page) => page.checked(
                    cursor,
                    MAX_OUTLINE_PAGE.min(256),
                    self.description.page_count,
                )?,
                Err(ProviderError::Unsupported) => return Ok(found),
                Err(error) => return Err(error),
            };
            for mut entry in page.entries {
                // Depth alone rebuilds the tree, so a level may be at most
                // one below the entry before it; titles are one line.
                let deepest = found
                    .last()
                    .map_or(0, |last: &OutlineEntry| last.depth.saturating_add(1));
                entry.depth = entry.depth.min(deepest);
                entry.title = one_line(&entry.title);
                found.push(entry);
            }
            if found.len() >= MAX_BOOKMARKS {
                found.truncate(MAX_BOOKMARKS);
                break;
            }
            match page.next {
                Some(next) => cursor = next,
                None => break,
            }
        }
        Ok(found)
    }
}

/// A title with control characters turned into spaces.
fn one_line(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

enum Call {
    Decode(DecodeRequest),
    View(PageView),
}

/// One bookmark of a book, with its page as the reader knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    /// The label.
    pub title: String,
    /// Nesting level, 0 at the top.
    pub depth: u8,
    /// The page it opens, absent for a bookmark that points elsewhere.
    pub page: Option<PageHandle>,
}

/// A shared file as a provider source.
struct SharedFile(Arc<FileSource>);

impl ByteSource for SharedFile {
    fn len(&self) -> Option<u64> {
        ByteSource::len(&*self.0)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        self.0.read_at(offset, buf)
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.0.descriptor()
    }

    #[cfg(windows)]
    fn handle(&self) -> Option<std::os::windows::io::BorrowedHandle<'_>> {
        self.0.handle()
    }
}

/// Starts the PDF worker at `program` and registers it as the document
/// provider in `documents`. `library` names the `libpdfium` it should bind;
/// without one it looks beside itself and falls back to its pure-Rust renderer.
///
/// # Errors
///
/// A message naming the worker and why it did not start or register.
#[cfg(target_os = "linux")]
pub fn register_pdf_worker(
    documents: &mut Registry,
    program: std::path::PathBuf,
    library: Option<&Path>,
) -> Result<(), String> {
    use crate::registry::{Executor, Registration};
    use crate::worker::{WorkerProvider, WorkerSpec};

    let mut spec = WorkerSpec::new(program.clone());
    spec.arena_bytes = FRAME_BYTES;
    if let Some(library) = library {
        spec.env.push(("LT_PDFIUM_LIBRARY".into(), library.into()));
    }
    let worker = WorkerProvider::start(spec).map_err(|error| {
        format!(
            "Could not start the PDF pack at {} — {error}",
            program.display()
        )
    })?;
    documents
        .register(Registration {
            provider: Box::new(worker),
            executor: Executor::Worker,
            priority: 0,
        })
        .map_err(|error| error.to_string())
}

/// A PDF, or another paged document, as a book.
pub struct DocumentBook {
    document: Document,
    meta: DocumentMetadata,
}

/// Immutable page-table, outline, and locator metadata for an open [`DocumentBook`].
#[derive(Clone, Debug)]
pub struct DocumentMetadata {
    root: RootLocator,
    generation: PageGeneration,
    order: PageOrder,
    bookmarks: Vec<Bookmark>,
    outline: Arc<[OutlineItem]>,
    provider: String,
}

impl DocumentMetadata {
    /// The file root and observed filesystem stamp.
    #[must_use]
    pub const fn root(&self) -> &RootLocator {
        &self.root
    }

    /// The provider that opened the book.
    #[must_use]
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// The pages in reading order.
    #[must_use]
    pub const fn order(&self) -> &PageOrder {
        &self.order
    }

    /// Number of pages in the document.
    #[must_use]
    pub fn count(&self) -> usize {
        self.order.len()
    }

    /// The immutable page list with its labels and outline.
    #[must_use]
    pub fn listing(&self) -> DocumentListing {
        DocumentListing {
            order: self.order.clone(),
            generation: self.generation,
            outline: Arc::clone(&self.outline),
        }
    }

    /// The bookmarks, parents before their children.
    #[must_use]
    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    /// The page a handle names, if it belongs to this book.
    #[must_use]
    pub fn page_index(&self, handle: PageHandle) -> Option<u32> {
        self.generation
            .slot(handle)
            .and_then(|slot| u32::try_from(slot).ok())
    }

    /// The entry label at an ordinal in the current order.
    #[must_use]
    pub fn name(&self, index: usize) -> Option<String> {
        self.label(self.order.request(index)?.handle())
    }

    /// The entry label of a live handle from this book.
    #[must_use]
    pub fn label(&self, handle: PageHandle) -> Option<String> {
        Some(page_name(self.page_index(handle)?))
    }

    /// The durable locator for a live page handle.
    #[must_use]
    pub fn locator(&self, handle: PageHandle) -> Option<PageLocator> {
        let index = self.page_index(handle)?;
        Some(PageLocator {
            root: self.root.clone(),
            occurrence: occurrence_for(index),
        })
    }

    /// Reconciles a saved locator against this document's pages.
    #[must_use]
    pub fn resolve(&self, locator: &PageLocator) -> Resolution<PageHandle> {
        let matched = match &locator.occurrence.selector {
            PageSelector::Member { raw_name, .. } => {
                parse_page_name(raw_name).filter(|&index| (index as usize) < self.order.len())
            }
            _ => None,
        };
        if let Some(index) = matched {
            let occ = occurrence_for(index);
            locator.resolve(
                &self.root,
                std::iter::once((self.generation.handle(index), &occ)),
            )
        } else {
            locator.resolve(
                &self.root,
                std::iter::empty::<(PageHandle, &OccurrenceLocator)>(),
            )
        }
    }
}

fn occurrence_for(index: u32) -> OccurrenceLocator {
    OccurrenceLocator {
        selector: PageSelector::Member {
            raw_name: Arc::from(page_name(index).into_bytes()),
            duplicate: 0,
        },
        evidence: PageEvidence::Member {
            size: None,
            digest: None,
        },
    }
}

fn parse_page_name(raw: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(raw).ok()?;
    let stem = text.strip_suffix(".png")?;
    let one_based = stem.parse::<u64>().ok()?;
    let index = u32::try_from(one_based.checked_sub(1)?).ok()?;
    (page_name(index) == text).then_some(index)
}

impl std::fmt::Debug for DocumentBook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DocumentBook")
            .field("provider", &self.meta.provider)
            .field("pages", &self.meta.order.len())
            .field("bookmarks", &self.meta.bookmarks.len())
            .finish_non_exhaustive()
    }
}

impl DocumentBook {
    /// Opens the document at `path` with the document provider in `documents`
    /// that claims it.
    ///
    /// # Errors
    ///
    /// The file's, the registry's or the provider's failure.
    pub fn open(
        path: &Path,
        documents: &mut Registry,
        options: DocumentOptions,
    ) -> Result<Self, BookError> {
        let path = path.canonicalize()?;
        let file = Arc::new(FileSource::open(&path)?);
        let root = RootLocator {
            path: path.clone(),
            stamp: file.stamp(),
        };
        let name = path.file_name().and_then(std::ffi::OsStr::to_str);
        let (candidate, session) =
            documents.open(name, || Box::new(SharedFile(Arc::clone(&file))))?;
        if candidate.probe.media != MediaClass::Document {
            return Err(ProviderError::Unsupported.into());
        }
        let mut document = Document::from_session(session, options)?;
        let generation = PageGeneration::fresh();
        let order = PageOrder::new(generation, (0..document.page_count()).collect());
        // A damaged outline must not keep the book from opening.
        let bookmarks: Vec<Bookmark> = document
            .outline()
            .unwrap_or_default()
            .into_iter()
            .map(|entry| Bookmark {
                title: entry.title,
                depth: entry.depth,
                page: entry.page.map(|page| generation.handle(page)),
            })
            .collect();
        let outline: Arc<[OutlineItem]> = bookmarks
            .iter()
            .map(|bookmark| OutlineItem {
                title: bookmark.title.clone(),
                depth: bookmark.depth,
                page: bookmark.page,
            })
            .collect();
        Ok(Self {
            document,
            meta: DocumentMetadata {
                root,
                generation,
                order,
                bookmarks,
                outline,
                provider: candidate.id,
            },
        })
    }

    /// Splits the open book into its mutable [`Document`] and immutable [`DocumentMetadata`].
    #[must_use]
    pub fn split(self) -> (Document, DocumentMetadata) {
        (self.document, self.meta)
    }

    /// The file root and observed filesystem stamp.
    #[must_use]
    pub const fn root(&self) -> &RootLocator {
        self.meta.root()
    }

    /// The provider that opened the book.
    #[must_use]
    pub fn provider(&self) -> &str {
        self.meta.provider()
    }

    /// The pages in reading order.
    #[must_use]
    pub const fn order(&self) -> &PageOrder {
        self.meta.order()
    }

    /// Number of pages in the document.
    #[must_use]
    pub fn count(&self) -> usize {
        self.meta.count()
    }

    /// The immutable page list with its labels and outline.
    #[must_use]
    pub fn listing(&self) -> DocumentListing {
        self.meta.listing()
    }

    /// The bookmarks, parents before their children.
    #[must_use]
    pub fn bookmarks(&self) -> &[Bookmark] {
        self.meta.bookmarks()
    }

    /// The page a handle names, if it belongs to this book.
    #[must_use]
    pub fn page_index(&self, handle: PageHandle) -> Option<u32> {
        self.meta.page_index(handle)
    }

    /// The entry label at an ordinal in the current order.
    #[must_use]
    pub fn name(&self, index: usize) -> Option<String> {
        self.meta.name(index)
    }

    /// The entry label of a live handle from this book.
    #[must_use]
    pub fn label(&self, handle: PageHandle) -> Option<String> {
        self.meta.label(handle)
    }

    /// The durable locator for a live page handle.
    #[must_use]
    pub fn locator(&self, handle: PageHandle) -> Option<PageLocator> {
        self.meta.locator(handle)
    }

    /// Reconciles a saved locator against this document's pages.
    #[must_use]
    pub fn resolve(&self, locator: &PageLocator) -> Resolution<PageHandle> {
        self.meta.resolve(locator)
    }

    /// The document, for geometry and rendering.
    pub fn document(&mut self) -> &mut Document {
        &mut self.document
    }
}

/// A page's name, as NeeView names PDF entries.
#[must_use]
pub fn page_name(index: u32) -> String {
    format!("{:03}.png", u64::from(index) + 1)
}

/// The labels and outline of a document's pages.
#[derive(Clone, Debug)]
pub struct DocumentListing {
    order: PageOrder,
    generation: PageGeneration,
    outline: Arc<[OutlineItem]>,
}

impl PageListing for DocumentListing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        let slot = self.generation.slot(handle)?;
        Some(Cow::Owned(page_name(u32::try_from(slot).ok()?)))
    }

    fn outline(&self) -> &[OutlineItem] {
        &self.outline
    }
}

#[cfg(test)]
mod tests;
