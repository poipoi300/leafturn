//! The PDFium backend, bound at run time with `pdfium-render`.
//!
//! The crate loads `libpdfium` with `dlopen`, so the build links nothing and
//! a machine without the library falls back to hayro. PDFium is not
//! thread-safe: every call into it takes one process-wide lock, and a
//! document is only ever used under that lock. PDF JavaScript cannot run: the
//! pinned build is configured `pdf_enable_v8 = false`, and `pdfium-render`
//! never installs a JavaScript platform in the form-fill environment
//! (`m_pJsPlatform` is null). Form widgets draw as their stored appearance, and a bookmark whose action
//! is anything but a same-document `GoTo` gets no page and is not followed.
//!
//! The file is read through the source, not into memory: PDFium asks for the
//! parts it needs.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use lt_format_api::{ByteSource, Limit, MAX_READ_BYTES, ProviderError};
use pdfium_render::prelude::{
    PdfAction, PdfActionType, PdfBitmap, PdfBitmapFormat, PdfBookmark, PdfColor, PdfDocument,
    PdfRenderConfig, Pdfium, PdfiumError, PdfiumInternalError,
};

use crate::backend::{Backend, BackendDocument, Outline, OutlineItem, RenderJob};
use crate::config::PdfConfig;
use crate::text::one_line;

/// Why PDFium could not be bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfiumLoadError(String);

impl fmt::Display for PdfiumLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "PDFium is not available: {}", self.0)
    }
}

impl std::error::Error for PdfiumLoadError {}

/// The one PDFium of this process. `pdfium-render` binds a global once, so the
/// first library that loads wins and later attempts reuse it.
struct Library(&'static Pdfium);

// SAFETY: PDFium is thread-hostile, not thread-bound: it may be called from
// any thread so long as calls never overlap. Every use of the `Pdfium` and of
// the documents and pages made from it happens under `lock()`. `pdfium-render`
// is built with `thread_safe`, so each of its calls also takes its own
// non-reentrant mutex inside ours: nothing reached from a PDFium call, such as
// the `ByteSource` reads of `Cursor`, may call PDFium again.
unsafe impl Send for Library {}
// SAFETY: as above; shared references are only dereferenced under the lock.
unsafe impl Sync for Library {}

static LIBRARY: OnceLock<Library> = OnceLock::new();
static LOCK: Mutex<()> = Mutex::new(());

/// The process-wide PDFium lock. A panic inside PDFium calls poisons nothing
/// that matters: the lock guards no data, only exclusion.
fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bind(library: Option<&Path>) -> Result<Library, PdfiumLoadError> {
    let candidates: Vec<std::path::PathBuf> = match library {
        Some(path) => vec![path.to_path_buf()],
        None => {
            let name = Pdfium::pdfium_platform_library_name();
            let beside = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join(&name)));
            beside
                .into_iter()
                .chain(std::iter::once(std::path::PathBuf::from(name)))
                .collect()
        }
    };
    let mut last = String::from("no candidate library");
    for candidate in candidates {
        match Pdfium::bind_to_library(&candidate) {
            Ok(bindings) => {
                let pdfium: &'static Pdfium = Box::leak(Box::new(Pdfium::new(bindings)));
                return Ok(Library(pdfium));
            }
            Err(error) => last = format!("{}: {error}", candidate.display()),
        }
    }
    Err(PdfiumLoadError(last))
}

/// The PDFium rasteriser.
#[derive(Clone, Copy)]
pub struct PdfiumBackend {
    pdfium: &'static Pdfium,
}

impl fmt::Debug for PdfiumBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PdfiumBackend")
            .finish_non_exhaustive()
    }
}

impl PdfiumBackend {
    /// Loads PDFium from `library`, or from beside the running executable and
    /// then the system search path when none is given. The first call in a
    /// process decides which library every later call shares.
    ///
    /// # Errors
    ///
    /// [`PdfiumLoadError`] when no library loads.
    pub fn load(library: Option<&Path>) -> Result<Self, PdfiumLoadError> {
        let _guard = lock();
        // Only a success is remembered, so a later call may name another path.
        if let Some(Library(pdfium)) = LIBRARY.get() {
            return Ok(Self { pdfium });
        }
        let bound = bind(library)?;
        let Library(pdfium) = LIBRARY.get_or_init(|| bound);
        Ok(Self { pdfium })
    }
}

impl Backend for PdfiumBackend {
    fn name(&self) -> &'static str {
        "pdfium"
    }

    fn streams(&self) -> bool {
        true
    }

    fn open(
        &self,
        source: Box<dyn ByteSource>,
        config: &PdfConfig,
    ) -> Result<Box<dyn BackendDocument>, ProviderError> {
        let length = source.len().ok_or(ProviderError::Unsupported)?;
        if length == 0 {
            return Err(ProviderError::Truncated);
        }
        let reader = Cursor::new(source, length);
        let _guard = lock();
        let opened = guarded(|| self.pdfium.load_pdf_from_reader(reader, None))?;
        let document = opened.map_err(open_error)?;
        let pages = u32::try_from(document.pages().len())
            .map_err(|_| ProviderError::LimitExceeded(Limit::Entries))?;
        if pages > config.max_pages {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        Ok(Box::new(PdfiumDocument {
            document: Some(document),
            pages,
        }))
    }
}

fn open_error(error: PdfiumError) -> ProviderError {
    match error {
        PdfiumError::PdfiumLibraryInternalError(
            PdfiumInternalError::PasswordError | PdfiumInternalError::SecurityError,
        ) => ProviderError::PasswordRequired,
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FileError) => {
            ProviderError::Truncated
        }
        other => ProviderError::Corrupt(format!("PDFium could not open the file: {other}")),
    }
}

/// Runs `work`, turning a panic into a typed failure.
fn guarded<T>(work: impl FnOnce() -> T) -> Result<T, ProviderError> {
    catch_unwind(AssertUnwindSafe(work))
        .map_err(|_| ProviderError::Corrupt("PDFium failed on this document".into()))
}

/// An open PDFium document.
struct PdfiumDocument {
    /// Taken out under the lock when the document drops.
    document: Option<PdfDocument<'static>>,
    pages: u32,
}


impl PdfiumDocument {
    fn open(&self) -> Result<&PdfDocument<'static>, ProviderError> {
        self.document.as_ref().ok_or(ProviderError::SessionExpired)
    }
}

impl Drop for PdfiumDocument {
    /// Closing a document calls into PDFium, so it takes the lock like any call.
    fn drop(&mut self) {
        let _guard = lock();
        drop(self.document.take());
    }
}

impl BackendDocument for PdfiumDocument {
    fn page_count(&self) -> u32 {
        self.pages
    }

    fn page_points(&mut self, index: u32) -> Result<(f32, f32), ProviderError> {
        let _guard = lock();
        let document = self.open()?;
        let size = guarded(|| {
            let page = document.pages().get(index_of(index))?;
            Ok::<_, PdfiumError>((page.width().value, page.height().value))
        })?;
        size.map_err(|error| ProviderError::Corrupt(format!("page {index}: {error}")))
    }

    fn outline(&mut self, config: &PdfConfig) -> Result<Outline, ProviderError> {
        let _guard = lock();
        let document = self.open()?;
        guarded(|| read_outline(document, config))
    }

    fn render(
        &mut self,
        job: &RenderJob,
        emit: &mut dyn FnMut(&[u8]) -> Result<(), ProviderError>,
    ) -> Result<(), ProviderError> {
        let too_big = || ProviderError::LimitExceeded(Limit::OutputBytes);
        let to_pixels = |value: u32| i32::try_from(value).map_err(|_| too_big());
        let (page_width, page_height) = (to_pixels(job.page.0)?, to_pixels(job.page.1)?);
        let (width, height) = (to_pixels(job.window.width)?, to_pixels(job.window.height)?);
        let (left, top) = (to_pixels(job.window.x)?, to_pixels(job.window.y)?);
        let _guard = lock();
        let document = self.open()?;
        let rendered = guarded(|| {
            let page = document.pages().get(index_of(job.index))?;
            let mut bitmap = PdfBitmap::empty(width, height, PdfBitmapFormat::BGRA)?;
            let config = PdfRenderConfig::new()
                .set_target_size(page_width, page_height)
                .set_origin(-left, -top)
                .set_format(PdfBitmapFormat::BGRA)
                .clear_before_rendering(true)
                .set_clear_color(PdfColor::WHITE)
                // The page and its form widgets share one call that honours the
                // window offset; the matrix path used without form data ignores it.
                .render_form_data(true)
                .render_annotations(true)
                .use_lcd_text_rendering(false)
                .set_reverse_byte_order(true);
            page.render_into_bitmap_with_config(&mut bitmap, &config)?;
            Ok::<_, PdfiumError>(bitmap.as_raw_bytes())
        })?;
        let mut rgba = rendered.map_err(|error| {
            ProviderError::Corrupt(format!("page {} did not render: {error}", job.index))
        })?;
        // PDFium leaves the alpha of untouched pixels at what the fill wrote
        // (opaque white), but make the opacity a guarantee, not an assumption.
        let (pixels, _) = rgba.as_chunks_mut::<4>();
        for pixel in pixels {
            pixel[3] = 255;
        }
        emit(&rgba)
    }
}

const fn index_of(index: u32) -> i32 {
    index.cast_signed()
}

/// One level of the bookmark walk.
struct Level<'a> {
    next: Option<PdfBookmark<'a>>,
    depth: u8,
}

fn read_outline(document: &PdfDocument<'static>, config: &PdfConfig) -> Outline {
    let limit = config.max_outline_entries as usize;
    let depth_limit = config.outline_depth();
    // PDFium follows `/Next` links as the file gives them, so bound the walk
    // in case a hostile file loops.
    let mut visits = limit.saturating_mul(4).saturating_add(64);
    let mut found = Vec::new();
    let mut stack = vec![Level {
        next: document.bookmarks().root(),
        depth: 0,
    }];
    while let Some(level) = stack.last_mut() {
        let Some(item) = level.next.take() else {
            stack.pop();
            continue;
        };
        let depth = level.depth;
        visits -= 1;
        if found.len() >= limit || visits == 0 {
            break;
        }
        found.push(OutlineItem {
            depth,
            title: one_line(&item.title().unwrap_or_default()),
            page: page_of(&item),
        });
        level.next = item.next_sibling();
        if depth < depth_limit
            && let Some(child) = item.first_child()
        {
            stack.push(Level {
                next: Some(child),
                depth: depth + 1,
            });
        }
    }
    found
}

/// The page of a bookmark that opens one in this document.
fn page_of(item: &PdfBookmark<'_>) -> Option<u32> {
    let local = match item.action() {
        None => true,
        Some(action) => action_is_local(&action),
    };
    if !local {
        return None;
    }
    let index = item.destination()?.page_index().ok()?;
    u32::try_from(index).ok()
}

fn action_is_local(action: &PdfAction<'_>) -> bool {
    action.action_type() == PdfActionType::GoToDestinationInSameDocument
}

/// A bounded, buffered `Read + Seek` over a source, for PDFium's reader.
struct Cursor {
    source: Box<dyn ByteSource>,
    length: u64,
    position: u64,
    block: Vec<u8>,
    block_start: u64,
}

impl Cursor {
    const BLOCK: usize = 64 << 10;

    fn new(source: Box<dyn ByteSource>, length: u64) -> Self {
        Self {
            source,
            length,
            position: 0,
            block: Vec::new(),
            block_start: 0,
        }
    }

    fn fill(&mut self) -> io::Result<()> {
        let want = Self::BLOCK.min(MAX_READ_BYTES as usize);
        self.block.resize(want, 0);
        let read = self
            .source
            .read_at(self.position, &mut self.block)
            .map_err(io::Error::other)?;
        self.block.truncate(read);
        self.block_start = self.position;
        Ok(())
    }
}

impl Read for Cursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.position >= self.length {
            return Ok(0);
        }
        let inside = self.position >= self.block_start
            && self.position < self.block_start + self.block.len() as u64;
        if !inside {
            self.fill()?;
            if self.block.is_empty() {
                return Ok(0);
            }
        }
        let offset = usize::try_from(self.position - self.block_start)
            .map_err(|_| io::Error::other("offset overflow"))?;
        let count = buf.len().min(self.block.len() - offset);
        buf[..count].copy_from_slice(&self.block[offset..offset + count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Cursor {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        self.position = target.ok_or_else(|| io::Error::other("seek before the start"))?;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::ReadError;

    use super::*;

    struct Counting(Vec<u8>, std::sync::atomic::AtomicUsize);

    impl ByteSource for Counting {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let start = usize::try_from(offset).unwrap().min(self.0.len());
            let count = buf.len().min(self.0.len() - start);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    #[test]
    fn the_cursor_reads_and_seeks_like_a_file_with_few_source_calls() {
        let data: Vec<u8> = (0..200_000_u32).map(|n| n.to_le_bytes()[0]).collect();
        let mut cursor = Cursor::new(Box::new(Counting(data.clone(), 0.into())), 200_000);
        let mut small = [0; 10];
        cursor.read_exact(&mut small).unwrap();
        assert_eq!(small, data[..10]);
        cursor.seek(SeekFrom::Start(100_000)).unwrap();
        cursor.read_exact(&mut small).unwrap();
        assert_eq!(small, data[100_000..100_010]);
        assert_eq!(cursor.seek(SeekFrom::End(-5)).unwrap(), 199_995);
        let mut tail = Vec::new();
        cursor.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data[199_995..]);
        assert_eq!(cursor.read(&mut small).unwrap(), 0, "past the end");
        assert_eq!(cursor.seek(SeekFrom::Current(-199_000)).unwrap(), 1000);
        assert!(cursor.seek(SeekFrom::Current(-2000)).is_err());
        assert!(cursor.seek(SeekFrom::End(i64::MIN)).is_err());
        let mut everything = Vec::new();
        cursor.seek(SeekFrom::Start(0)).unwrap();
        cursor.read_to_end(&mut everything).unwrap();
        assert_eq!(everything, data);
    }

    #[test]
    fn a_missing_library_is_a_typed_dependency_error_not_a_panic() {
        let missing = Path::new("/nonexistent/libpdfium.so");
        let error = bind(Some(missing)).err().unwrap();
        assert!(error.to_string().contains("libpdfium.so"), "{error}");
        assert!(error.to_string().starts_with("PDFium is not available"));
        assert_eq!(
            open_error(PdfiumError::PdfiumLibraryInternalError(
                PdfiumInternalError::PasswordError
            )),
            ProviderError::PasswordRequired
        );
        assert_eq!(
            open_error(PdfiumError::PdfiumLibraryInternalError(
                PdfiumInternalError::FileError
            )),
            ProviderError::Truncated
        );
        assert!(matches!(
            open_error(PdfiumError::PdfiumLibraryInternalError(
                PdfiumInternalError::FormatError
            )),
            ProviderError::Corrupt(_)
        ));
    }
}
