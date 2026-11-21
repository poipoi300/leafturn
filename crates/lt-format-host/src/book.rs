//! Dispatches archive members to installed still-image providers.

use std::{num::NonZeroUsize, path::Path, sync::Arc};

use encoding_rs::Encoding;
use lt_format_api::{
    DecodeRequest, DecodeTarget, EntryKind, Frame, FrameBuf, Limit, MediaClass, OutputContract,
    ProviderError, Session,
};

use crate::{
    registry::{OpenFailure, Registry},
    source::{FileSource, MemorySource},
};

/// Largest unpacked encoded image the reader stages for one decode.
pub const MEMBER_BYTES: u32 = 32 << 20;
const FRAME_BYTES: u64 = 64 << 20;
const WORKING_BYTES: u64 = 128 << 20;
const ENTRIES: usize = 100_000;
const LABEL_BYTES: usize = 64 << 20;
const LIST_BATCH: u32 = 256;

/// A failure to open, list, or decode a comic book.
#[derive(Debug, thiserror::Error)]
pub enum BookError {
    /// Could not open the archive file.
    #[error("{0}")]
    File(#[from] std::io::Error),
    /// No provider could open the bytes.
    #[error("{0}")]
    Open(#[from] OpenFailure),
    /// The provider could not complete the operation.
    #[error("{0}")]
    Provider(#[from] ProviderError),
    /// The archive has no entries with an installed still-image extension.
    #[error("the archive has no supported image pages")]
    Empty,
}

/// One raster page from an archive, before presentation.
pub struct DecodedPage {
    /// The validated provider pixels.
    pub frame: Frame,
    /// The EXIF transform to apply before display, 0 when unknown.
    pub orientation: u8,
    /// Physical pixel width divided by height after orientation and reader policy.
    pub pixel_aspect: f64,
}

struct Page {
    member: u64,
    name: String,
}

/// An archive and its ordered image pages.
pub struct Book {
    archive: Box<dyn Session>,
    stills: Registry,
    pages: Vec<Page>,
    count: NonZeroUsize,
}

impl Book {
    /// Opens and lists an archive. Page order is NeeView's Entry order.
    ///
    /// # Errors
    ///
    /// Returns the open or list failure, or `Empty` if no pages are supported.
    pub fn open(path: &Path, archives: &mut Registry, stills: Registry) -> Result<Self, BookError> {
        let source = Arc::new(FileSource::open(path)?);
        let hint = path.file_name().and_then(|name| name.to_str());
        let (_, mut archive) = archives.open(hint, || Box::new(ArcFile(Arc::clone(&source))))?;
        let pages = list_pages(&mut *archive, &stills)?;
        let count = NonZeroUsize::new(pages.len()).ok_or(BookError::Empty)?;
        Ok(Self {
            archive,
            stills,
            pages,
            count,
        })
    }

    /// The number of readable page entries.
    #[must_use]
    pub const fn count(&self) -> NonZeroUsize {
        self.count
    }

    /// The entry label for an index in Entry order.
    #[must_use]
    pub fn name(&self, index: usize) -> Option<&str> {
        self.pages.get(index).map(|page| page.name.as_str())
    }

    /// Reads and decodes one page. Call off the foreground thread.
    ///
    /// # Errors
    ///
    /// Returns the failure from reading the member, probing its format,
    /// validating its size, or decoding its pixels.
    pub fn decode(&mut self, index: usize) -> Result<DecodedPage, BookError> {
        let page = self
            .pages
            .get(index)
            .ok_or_else(|| ProviderError::OutputRejected("page index outside book".into()))?;
        let bytes = self.archive.read_member(page.member, MEMBER_BYTES)?;
        let bytes: Arc<[u8]> = bytes.into();
        let (_, mut still) = self.stills.open(Some(&page.name), || {
            Box::new(MemorySource(Arc::clone(&bytes)))
        })?;
        let description = still.describe()?.checked()?;
        if description.peak_working_set > WORKING_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::Memory).into());
        }
        if description.width > 16_384
            || description.height > 16_384
            || u64::from(description.width) * u64::from(description.height)
                > FRAME_BYTES / u64::from(description.format.bytes_per_pixel())
        {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
        }
        let request = DecodeRequest {
            index: 0,
            target: DecodeTarget::Full,
        };
        let contract =
            OutputContract::for_request(&description, request.index, request.target, FRAME_BYTES)?;
        let mut sink = FrameBuf::new(contract);
        still.decode(&request, &mut sink)?;
        let mut frame = sink.finish()?;
        if let Some(maximum) = self.stills.still_policy.maximum_source_size {
            crate::still::fit_frame(&mut frame, maximum);
        }
        let mut pixel_aspect = 1.0;
        if self.stills.still_policy.use_pixel_aspect {
            if let Some((width, height)) = still.pixel_aspect() {
                pixel_aspect = f64::from(width.get()) / f64::from(height.get());
            }
            // Integer resize rounding can change the physical shape of a sample.
            pixel_aspect *= (f64::from(description.width) * f64::from(frame.shape.height))
                / (f64::from(description.height) * f64::from(frame.shape.width));
            if (5..=8).contains(&description.orientation) {
                pixel_aspect = 1.0 / pixel_aspect;
            }
        }
        Ok(DecodedPage {
            frame,
            pixel_aspect,
            orientation: description.orientation,
        })
    }
}

fn list_pages(archive: &mut dyn Session, stills: &Registry) -> Result<Vec<Page>, ProviderError> {
    let mut cursor = 0;
    let mut entries = 0;
    let mut labels = 0;
    let mut pages = Vec::new();
    loop {
        let batch = archive
            .list(cursor, LIST_BATCH)?
            .checked(cursor, LIST_BATCH)?;
        entries += batch.entries.len();
        if entries > ENTRIES {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        if batch.entries.is_empty() && batch.next.is_some() {
            return Err(ProviderError::OutputRejected(
                "empty archive listing batch with a successor".into(),
            ));
        }
        for entry in batch.entries {
            if entry.kind != EntryKind::File {
                continue;
            }
            let encoding = entry
                .encoding_hint
                .as_deref()
                .and_then(|label| Encoding::for_label(label.as_bytes()))
                .unwrap_or(encoding_rs::UTF_8);
            let name = encoding.decode_without_bom_handling(&entry.raw_name).0;
            let name = name.trim_end();
            let extension = name
                .rsplit(['/', '\\'])
                .next()
                .and_then(|last| last.rsplit_once('.'))
                .map(|(_, ext)| ext);
            if extension.is_some_and(|ext| stills.supports_extension(MediaClass::Still, ext)) {
                labels += name.len();
                if labels > LABEL_BYTES {
                    return Err(ProviderError::LimitExceeded(Limit::Memory));
                }
                pages.push(Page {
                    member: entry.token,
                    name: name.into(),
                });
            }
        }
        let Some(next) = batch.next else {
            return Ok(pages);
        };
        cursor = next;
    }
}

struct ArcFile(Arc<FileSource>);

impl lt_format_api::ByteSource for ArcFile {
    fn len(&self) -> Option<u64> {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, lt_format_api::ReadError> {
        self.0.read_at(offset, buf)
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.0.descriptor()
    }
}
