//! Dispatches folder files, loose images and archive members through still-image providers.

use std::{
    borrow::Cow,
    cmp::Ordering as NameOrder,
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use encoding_rs::Encoding;
pub use lt_core::archive_budget::{BudgetLimit, NestedArchiveLimits};
use lt_core::{
    book_setting::ReadOrder,
    locator::{
        DecodeMember, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, Resolution,
        RootLocator,
    },
    natural::{compare_entry_paths, compare_natural},
    page_order::{
        PageGeneration, PageHandle, PageListing, PageOrder, PageRequest, compare_page_entries,
    },
    reading::Turn,
};
use lt_format_api::{EntryKind, FormatProvider, Frame, Limit, MediaClass, ProviderError, Session};
use lt_i18n::{Language, NaturalCollator};
use lt_provider_zip::{NameEncoding, NamePolicy, ZipError, ZipIndex, ZipProvider, decode_name};
use lt_source::{FolderSnapshot, SnapshotError};
use regex::{RegexSet, RegexSetBuilder};

pub use lt_source::{FolderLimits, FolderRecursion};
use solid_spool::SolidSpool;
pub(crate) use zip::ZipIndexing;
pub use zip::ZipOptions;
use zip::{FinishOutcome, ZipBook, ZipOpen};

mod decode;
mod nested;
mod solid_spool;
#[cfg(test)]
mod solid_tests;
mod zip;

pub use solid_spool::DEFAULT_SOLID_SPOOL_BYTES;

#[cfg(target_os = "linux")]
pub use decode::VideoStartError;
pub use decode::{
    AnimationSession, CodecInputBudget, DecodeBudget, DecodeQuality, LOCAL_STILL_BYTES,
    PREVIEW_FRAME_BYTES, PageDecode, RegionDecode, frame_limit,
};

use crate::{
    registry::{Executor, OpenAttempt, OpenFailure, Registry},
    source::FileSource,
};

/// Largest encoded image the reader accepts for one decode.
pub const MEMBER_BYTES: u32 = 32 << 20;
const ENTRIES: usize = 100_000;
const NAME_BYTES: usize = 64 << 20;
const LIST_BATCH: u32 = 256;

/// A failure to open, list, or decode a book.
#[derive(Debug, thiserror::Error)]
pub enum BookError {
    /// The local source could not be read.
    #[error(transparent)]
    File(#[from] std::io::Error),
    /// The directory could not be snapshotted within its limits.
    #[error(transparent)]
    Folder(#[from] SnapshotError),
    /// No provider could open the bytes.
    #[error(transparent)]
    Open(#[from] OpenFailure),
    /// The provider could not complete the operation.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// A ZIP archive or member failed validation.
    #[error(transparent)]
    Zip(#[from] ZipError),
    /// An archive has no entries with an installed still-image extension.
    #[error("the archive has no supported image pages")]
    Empty,
    /// Provider-open staging exceeds the admitted input credit.
    #[error("decode needs {0} bytes of input memory")]
    InputRequired(u64),
    /// The provider needs a larger scratch lease before pixel decode.
    #[error("decode needs {0} bytes of scratch memory")]
    ScratchRequired(u64),
    /// The source changed while it was being read.
    #[error("the source changed since listing")]
    Changed,
    /// A cumulative nested-archive ancestry or spool budget was exceeded.
    #[error(transparent)]
    LimitExceeded(#[from] BudgetLimit),
}

impl From<lt_source::SpoolError> for BookError {
    fn from(error: lt_source::SpoolError) -> Self {
        match error {
            lt_source::SpoolError::Budget(limit) => Self::LimitExceeded(limit),
            lt_source::SpoolError::Io(io) => Self::File(io),
        }
    }
}

/// The recoverable error for a mount that stopped answering reads.
fn blocked_mount() -> BookError {
    BookError::File(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        lt_source::MountBlocked,
    ))
}

impl BookError {
    /// Whether the book's mount stopped answering reads. The failure is
    /// recoverable: the user can retry or open the book from elsewhere.
    #[must_use]
    pub fn is_mount_blocked(&self) -> bool {
        match self {
            Self::Zip(error) => error.is_mount_blocked(),
            Self::File(error) => lt_source::is_mount_blocked(error),
            _ => false,
        }
    }
}

/// Book filtering and folder recursion policy.
#[derive(Clone, Debug)]
pub struct FolderOptions {
    /// Explicit, remembered or unremembered recursion policy.
    pub recursion: FolderRecursion,
    /// Limits shared by the entire directory scan.
    pub limits: FolderLimits,
    /// Expression set matched against individual path segments.
    pub exclusions: RegexSet,
    /// Cumulative budgets enforced when nested archives are present.
    pub nested: NestedArchiveLimits,
}

impl Default for FolderOptions {
    fn default() -> Self {
        Self {
            recursion: FolderRecursion::default(),
            limits: FolderLimits::default(),
            exclusions: Self::compile_exclusions([r"^__MACOSX$", r"^\.DS_Store$"])
                .expect("NeeView's default exclusions are valid"),
            nested: NestedArchiveLimits::DEFAULT,
        }
    }
}

/// Options for opening a book, including folder traversal and nested-archive budgets.
#[derive(Clone, Debug)]
pub struct BookOptions {
    /// Folder scan, recursion and exclusion policy.
    pub folder: FolderOptions,
    /// Cumulative budgets shared across nested containers.
    pub nested: NestedArchiveLimits,
    /// Optional parent directory for private spools; defaults to the OS temp directory.
    pub spool_root: Option<PathBuf>,
    /// Disk quota for decoded members of solid and forward-only archives, so a
    /// backward page turn reads the spooled bytes instead of decompressing
    /// again from the restart point. `0` disables it. The spool directory is
    /// created on the first spooled member, under `spool_root`. For a nested
    /// book the bytes also count against `nested.max_spool_bytes`.
    pub solid_spool_bytes: u64,
}

impl Default for BookOptions {
    fn default() -> Self {
        Self {
            folder: FolderOptions::default(),
            nested: NestedArchiveLimits::default(),
            spool_root: None,
            solid_spool_bytes: DEFAULT_SOLID_SPOOL_BYTES,
        }
    }
}

impl FolderOptions {
    /// Compiles case-insensitive path-segment exclusions in the Rust regex dialect.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid or unsupported expressions.
    pub fn compile_exclusions<'a>(
        patterns: impl IntoIterator<Item = &'a str>,
    ) -> Result<RegexSet, regex::Error> {
        RegexSetBuilder::new(patterns.into_iter().filter(|pattern| !pattern.is_empty()))
            .case_insensitive(true)
            .build()
    }
}

/// The supported book orders.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageOrdering {
    /// Provider entry order.
    Entry,
    /// Natural path order.
    FileName,
    /// Reverse natural path order.
    FileNameDescending,
}

/// The comparator and direction captured for one pass over a page listing.
#[derive(Clone, Copy)]
struct PageSort {
    ordering: PageOrdering,
    collator: Option<&'static NaturalCollator>,
}

impl PageSort {
    fn is_entry(self) -> bool {
        self.ordering == PageOrdering::Entry
    }

    fn compare_entries(self, left: &str, right: &str) -> NameOrder {
        self.collator.map_or_else(
            || compare_entry_paths(left, right),
            |collator| collator.compare_entry_paths(left, right),
        )
    }

    fn compare_names(self, left: &str, right: &str) -> NameOrder {
        self.collator.map_or_else(
            || compare_natural(left, right),
            |collator| collator.compare(left, right),
        )
    }

    fn direction(self, order: NameOrder) -> NameOrder {
        if self.ordering == PageOrdering::FileNameDescending {
            order.reverse()
        } else {
            order
        }
    }
}

/// One raster page prior to presentation.
pub struct DecodedPage {
    /// The validated provider pixels.
    pub frame: Frame,
    /// The EXIF transform to apply before display, 0 when unknown.
    pub orientation: u8,
    /// Source colour metadata (model, native bit depth, CICP, cap status).
    pub color: lt_format_api::ColorInfo,
    /// Bounded embedded ICC profile bytes when present.
    pub icc_profile: Option<Arc<[u8]>>,
    /// Physical pixel width divided by height after orientation and reader policy.
    pub pixel_aspect: f64,
    /// Full size after the source size policy, before orientation.
    pub detail_size: (u32, u32),
    /// Provider size before the reader's source size and orientation policies.
    pub native_size: (u32, u32),
    /// Full provider output before resizing.
    pub native_frame_bytes: u64,
    /// Oriented display size at detail resolution, including pixel aspect.
    pub display_size: (f64, f64),
    /// Scratch credit required by the provider for a full decode.
    pub scratch_bytes: u64,
    /// Source-driven detail when a full frame would exceed the decode limits.
    pub regions: Option<RegionDecode>,
    /// Set when the page's first bytes indicate a possible animation; `frame` is then
    /// what a still provider shows of it.
    pub animation: Option<PageAnimation>,
    /// The selected provider decoded this page as a video poster.
    pub video: bool,
    /// Whether the page is drawn from vectors, so a larger target renders
    /// sharper rather than upscaled.
    pub vector: bool,
}

/// A page that may be animated, which the reader confirms with
/// [`PageDecode::open_animation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageAnimation {
    /// The container its signature shows, which picks the setting that
    /// lets it play.
    pub container: crate::animation::Container,
}

/// A chapter entry reported by a container's table of contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookChapter {
    /// Display title of the chapter.
    pub title: String,
    /// Zero-based hierarchy depth (`0` for top-level chapters).
    pub depth: u32,
    /// Zero-based page index in entry order.
    pub page_index: usize,
}

struct Page {
    member: u64,
    name: String,
    locator: OccurrenceLocator,
    /// Whether rereading the member restarts a solid group or a forward scan.
    spoolable: bool,
}

type ZipFallbackIndex = OnceLock<Result<Option<Arc<ZipIndex>>, BudgetLimit>>;

enum Contents {
    Zip(Box<ZipBook>),
    Archive {
        session: Arc<Mutex<Box<dyn Session>>>,
        source: Arc<FileSource>,
        provider: Arc<str>,
        zip_fallback: Arc<ZipFallbackIndex>,
        solid: Arc<SolidSpool>,
    },
    Folder(Arc<FolderSnapshot>),
    Loose(Arc<FileSource>),
    Nested(Arc<nested::NestedBook>),
}

/// Metadata for an immutable traversal order, independent of the decoder.
#[derive(Clone)]
pub struct BookListing {
    order: PageOrder,
    generation: PageGeneration,
    labels: PageLabels,
}

#[derive(Clone)]
enum PageLabels {
    Pages(Arc<Vec<Page>>),
    Zip(Arc<ZipIndex>, NameEncoding),
}

impl PageListing for BookListing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        let slot = self.generation.slot(handle)?;
        match &self.labels {
            PageLabels::Pages(pages) => pages.get(slot).map(|page| page.name.as_str().into()),
            PageLabels::Zip(index, encoding) => zip::label_at(index, *encoding, slot),
        }
    }
}

impl Contents {
    /// The same read capabilities for a container other than ZIP, which shares
    /// its own through [`zip::ZipPages`].
    fn share(&self) -> Option<Self> {
        Some(match self {
            Self::Zip(_) => return None,
            Self::Archive {
                session,
                source,
                provider,
                zip_fallback,
                solid,
            } => Self::Archive {
                solid: Arc::clone(solid),
                session: Arc::clone(session),
                source: Arc::clone(source),
                provider: Arc::clone(provider),
                zip_fallback: Arc::clone(zip_fallback),
            },
            Self::Folder(snapshot) => Self::Folder(Arc::clone(snapshot)),
            Self::Loose(source) => Self::Loose(Arc::clone(source)),
            Self::Nested(book) => Self::Nested(Arc::clone(book)),
        })
    }
}

/// Read capabilities for every page of one listing generation, apart from
/// the book's order and anchor. Work beside the reader, such as thumbnails,
/// reads pages through it without holding the book. A handle from another
/// generation is refused, so a reader made before a listing changed never
/// reads a page the new listing took the slot of.
#[derive(Clone)]
pub struct PageReader {
    root: RootLocator,
    generation: PageGeneration,
    pages: ReaderPages,
}

#[derive(Clone)]
enum ReaderPages {
    Zip(zip::ZipPages),
    Table {
        contents: Arc<Contents>,
        pages: Arc<Vec<Page>>,
    },
}

impl PageReader {
    /// The read capability for one page occurrence of this generation.
    ///
    /// # Errors
    ///
    /// Rejects a handle from another listing generation.
    pub fn page_decode(&self, handle: PageHandle) -> Result<PageDecode, BookError> {
        let slot = self.generation.slot(handle).ok_or(BookError::Changed)?;
        match &self.pages {
            ReaderPages::Zip(zip) => zip.page_decode(&self.root, slot).ok_or(BookError::Changed),
            ReaderPages::Table { contents, pages } => Ok(PageDecode::from_page(
                &self.root,
                contents,
                pages.get(slot).ok_or(BookError::Changed)?,
            )),
        }
    }

    /// The durable locator of a page occurrence of this generation.
    #[must_use]
    pub fn locator(&self, handle: PageHandle) -> Option<PageLocator> {
        let slot = self.generation.slot(handle)?;
        let occurrence = match &self.pages {
            ReaderPages::Zip(zip) => zip.locator(slot)?,
            ReaderPages::Table { pages, .. } => pages.get(slot)?.locator.clone(),
        };
        Some(PageLocator {
            root: self.root.clone(),
            occurrence,
        })
    }
}

/// One snapshot of a book's pages and its current traversal order.
pub struct Book {
    root: RootLocator,
    contents: Contents,
    stills: Registry,
    pages: Arc<Vec<Page>>,
    generation: PageGeneration,
    sorting: PageSort,
    order: PageOrder,
    direction: ReadOrder,
    chapters: Vec<BookChapter>,
    anchor: Option<(PageLocator, Resolution<PageHandle>)>,
}

impl Book {
    /// Opens a directory, a supported loose image or video, or an archive.
    ///
    /// # Errors
    ///
    /// Returns the filesystem, open or list failure.
    pub fn open(path: &Path, archives: &mut Registry, stills: Registry) -> Result<Self, BookError> {
        let options = BookOptions {
            nested: archives.zip_nested.unwrap_or_default(),
            ..BookOptions::default()
        };
        Self::open_with_options(path, archives, stills, &options)
    }

    /// Opens a directory, supported loose image, or archive with explicit folder
    /// and nested-archive budget options.
    ///
    /// # Errors
    ///
    /// Returns the filesystem, open, list, or cumulative budget failure.
    pub fn open_with_options(
        path: &Path,
        archives: &mut Registry,
        stills: Registry,
        options: &BookOptions,
    ) -> Result<Self, BookError> {
        let path = path.canonicalize()?;
        if path.is_dir() {
            return Self::open_folder_inner(&path, Some(archives), stills, options);
        }
        let source = Arc::new(FileSource::open_through(
            &path,
            archives.zip_medium.as_ref(),
        )?);
        let root = RootLocator {
            path,
            stamp: source.stamp(),
        };
        let name = root.path.file_name().unwrap_or(root.path.as_os_str());
        let archive_extension = root
            .path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| archives.supports_extension(MediaClass::Archive, ext));
        if !archive_extension && is_page(&stills, &root.path) {
            return Ok(Self::from_parts(
                root.clone(),
                Contents::Loose(source),
                stills,
                vec![Page {
                    member: 0,
                    name: name.to_string_lossy().into_owned(),
                    locator: OccurrenceLocator {
                        selector: PageSelector::Loose,
                        evidence: PageEvidence::File(root.stamp),
                    },
                    spoolable: false,
                }],
                PageOrdering::Entry,
            ));
        }
        let zip_names = archives.zip_names;
        // Each provider attempt reads through its own `ArcFile`; the latest is
        // the attempt whose failure or measured physical reads are being judged.
        let latest = Mutex::new(Arc::new(BlockedAt::default()));
        let latest_meter = Mutex::new(Arc::new(AttemptMeter::default()));
        enum Opened {
            BuiltinZip(NamePolicy),
            Archive {
                session: Box<dyn Session>,
                source: Arc<FileSource>,
                provider: Arc<str>,
                meter: Arc<AttemptMeter>,
            },
        }
        let opened = archives.open_using(
            name.to_str(),
            || {
                let blocked = Arc::new(BlockedAt::default());
                let meter = Arc::new(AttemptMeter::default());
                *latest.lock().expect("attempt lock") = Arc::clone(&blocked);
                *latest_meter.lock().expect("attempt meter lock") = Arc::clone(&meter);
                Box::new(ArcFile(Arc::clone(&source), blocked, meter))
            },
            |candidate, _, provider, provider_source| {
                if let Some(policy) = zip_names
                    && candidate.id == ZipProvider::ID
                    && candidate.executor == Executor::Builtin
                {
                    return Ok(Opened::BuiltinZip(policy));
                }
                let identity: Arc<str> =
                    format!("{}@{}", provider.info().id, provider.info().version).into();
                // The provider boundary carries read errors as text. A read of
                // this attempt that met a mount not answering is still
                // recoverable, so it ends the search with that cause.
                let attempt = Arc::clone(&latest.lock().expect("attempt lock"));
                let meter = Arc::clone(&latest_meter.lock().expect("attempt meter lock"));
                let session = provider.open(provider_source).map_err(|error| {
                    // A read that failed reaches the provider as `Truncated`.
                    if error == ProviderError::Truncated && attempt.is_blocked() {
                        OpenAttempt::Terminal(blocked_mount())
                    } else {
                        OpenAttempt::Provider(error)
                    }
                })?;
                Ok(Opened::Archive {
                    session,
                    source: Arc::clone(&source),
                    provider: identity,
                    meter,
                })
            },
        );
        // The provider boundary carries read errors as text. When the head
        // read itself failed on a mount that stopped answering, the typed
        // cause is recovered here; a later provider's failure keeps its own.
        let (_, opened) = opened.map_err(|failure| {
            if matches!(failure, BookError::Open(OpenFailure::Head(_)))
                && latest.lock().expect("attempt lock").is_blocked()
            {
                blocked_mount()
            } else {
                failure
            }
        })?;
        match opened {
            Opened::BuiltinZip(policy) => match ZipBook::open(
                &root,
                Arc::clone(&source),
                zip::ZipOpenConfig {
                    policy,
                    medium: archives.zip_medium.clone(),
                    indexing: archives.zip_indexing.clone().unwrap_or_default(),
                    nested: options.nested,
                    spool_root: options.spool_root.clone(),
                    solid_spool_bytes: options.solid_spool_bytes,
                    archives: archives.archive_snapshot(),
                },
                &stills,
            )? {
                ZipOpen::Flat(zip) => Self::from_zip(root, stills, Contents::Zip(zip)),
                ZipOpen::HasNested => {
                    let (nested, pages) = nested::open_archive_file(
                        root.clone(),
                        source,
                        archives,
                        &stills,
                        options,
                    )?;
                    Ok(Self::from_parts(
                        root,
                        Contents::Nested(nested),
                        stills,
                        pages,
                        PageOrdering::Entry,
                    ))
                }
            },
            Opened::Archive {
                mut session,
                source,
                provider,
                meter,
            } => {
                let listed = list_pages(
                    &mut *session,
                    &stills,
                    &options.folder.exclusions,
                    Names::Provider(archives),
                )
                // The session keeps reading through the attempt that opened it; a
                // blocked read while listing is as recoverable as one while opening.
                .map_err(|error| {
                    if error == ProviderError::Truncated
                        && latest.lock().expect("attempt lock").is_blocked()
                    {
                        blocked_mount()
                    } else {
                        BookError::from(error)
                    }
                })?;
                if listed.has_nested {
                    let (nested, pages) = nested::open_provider_listed(
                        root.clone(),
                        source,
                        session,
                        provider,
                        &meter,
                        listed.examined,
                        listed.entries,
                        archives,
                        &stills,
                        options,
                    )?;
                    // Only the direct provider pages have an EPUB page index.
                    let direct_pages: Vec<_> = pages
                        .iter()
                        .enumerate()
                        .filter_map(|(index, page)| {
                            matches!(page.locator.selector, PageSelector::Member { .. })
                                .then_some(index)
                        })
                        .collect();
                    let mut book = Self::from_parts(
                        root,
                        Contents::Nested(nested),
                        stills,
                        pages,
                        PageOrdering::Entry,
                    );
                    if let Some(direction) = listed.direction {
                        book.direction = direction;
                    }
                    book.chapters = listed
                        .chapters
                        .into_iter()
                        .filter_map(|mut chapter| {
                            chapter.page_index = *direct_pages.get(chapter.page_index)?;
                            Some(chapter)
                        })
                        .collect();
                    return Ok(book);
                }
                if source.current_stamp()? != root.stamp {
                    return Err(BookError::Changed);
                }
                if listed.pages.is_empty() {
                    return Err(BookError::Empty);
                }
                let mut book = Self::from_parts(
                    root,
                    Contents::Archive {
                        session: Arc::new(Mutex::new(session)),
                        source,
                        provider,
                        zip_fallback: Arc::new(OnceLock::new()),
                        solid: SolidSpool::standalone(
                            options.solid_spool_bytes,
                            options.spool_root.clone(),
                        ),
                    },
                    stills,
                    listed.pages,
                    PageOrdering::Entry,
                );
                if let Some(direction) = listed.direction {
                    book.direction = direction;
                }
                book.chapters = listed.chapters;
                Ok(book)
            }
        }
    }

    /// Opens a directory using the given scan and filtering policy.
    ///
    /// # Errors
    ///
    /// Returns the snapshot failure.
    pub fn open_folder(
        path: &Path,
        stills: Registry,
        options: &FolderOptions,
    ) -> Result<Self, BookError> {
        let book_options = BookOptions {
            folder: options.clone(),
            nested: options.nested,
            ..BookOptions::default()
        };
        Self::open_folder_inner(path, None, stills, &book_options)
    }

    /// Opens a directory using the given scan policy, expanding any nested
    /// archives recognised by `archives` under `options.nested`.
    ///
    /// # Errors
    ///
    /// Returns the snapshot, archive open, or cumulative budget failure.
    pub fn open_folder_with_archives(
        path: &Path,
        archives: &mut Registry,
        stills: Registry,
        options: &FolderOptions,
    ) -> Result<Self, BookError> {
        let book_options = BookOptions {
            folder: options.clone(),
            nested: options.nested,
            ..BookOptions::default()
        };
        Self::open_folder_inner(path, Some(archives), stills, &book_options)
    }

    fn open_folder_inner(
        path: &Path,
        archives: Option<&mut Registry>,
        stills: Registry,
        options: &BookOptions,
    ) -> Result<Self, BookError> {
        let (snapshot, pages) = match archives {
            Some(archives) => {
                let snapshot = FolderSnapshot::scan(
                    path,
                    options.folder.recursion,
                    options.folder.limits,
                    |name| options.folder.exclusions.is_match(&name.to_string_lossy()),
                    |path| is_page(&stills, path) || nested::is_archive_path(archives, path),
                )?;
                let has_archive = snapshot
                    .files()
                    .iter()
                    .any(|file| nested::is_archive_path(archives, file.relative()));
                if has_archive {
                    let root = snapshot.root().clone();
                    let (nested, pages) =
                        nested::open_folder(Arc::new(snapshot), archives, &stills, options)?;
                    return Ok(Self::from_parts(
                        root,
                        Contents::Nested(nested),
                        stills,
                        pages,
                        PageOrdering::Entry,
                    ));
                }
                let pages = pages_from_snapshot(&snapshot, &stills);
                (snapshot, pages)
            }
            None => folder_pages(path, &stills, &options.folder)?,
        };
        Ok(Self::from_parts(
            snapshot.root().clone(),
            Contents::Folder(Arc::new(snapshot)),
            stills,
            pages,
            PageOrdering::Entry,
        ))
    }

    /// Opens the built-in ZIP reader with a directory-order preview.
    /// Use [`Self::finish_listing`] to publish the full directory.
    ///
    /// # Errors
    ///
    /// Returns an open or directory error, or an empty result if there are no image pages.
    pub fn open_zip(
        path: &Path,
        stills: Registry,
        options: &ZipOptions,
    ) -> Result<Self, BookError> {
        if !options.matches(path) {
            return Err(ProviderError::Unsupported.into());
        }
        let mut archives = Registry::default();
        archives
            .register_zip(options)
            .expect("registry starts empty");
        let book_options = BookOptions {
            nested: options.nested,
            ..BookOptions::default()
        };
        Self::open_with_options(path, &mut archives, stills, &book_options)
    }

    /// Path of this book's private spool directory, if a compressed inner
    /// archive or a solid or forward-only member was spooled.
    #[must_use]
    pub fn spool_directory(&self) -> Option<PathBuf> {
        match &self.contents {
            Contents::Nested(book) => book.spool_directory(),
            Contents::Archive { solid, .. } => solid.directory(),
            _ => None,
        }
    }

    /// Number of private spool files currently owned by this book.
    #[must_use]
    pub fn spool_file_count(&self) -> usize {
        match &self.contents {
            Contents::Nested(book) => book.spool_file_count(),
            Contents::Archive { solid, .. } => solid.file_count(),
            _ => 0,
        }
    }

    /// Opens a ZIP whose central directory is missing, truncated or lying by
    /// streaming its local headers through `recovery`, a provider the caller
    /// starts for this purpose: the archive worker's `--zip-recovery` mode.
    ///
    /// Recovery is never chosen on the reader's own: [`Self::open`] and
    /// [`Self::open_zip`] fail on such an archive. Recovered entries keep the
    /// worker's member, size and confinement limits. A name the worker could
    /// not read as UTF-8 arrives as stored and is decoded with
    /// `options.names`, resolved over every recovered name as the ZIP reader
    /// resolves it, so a legacy name keeps its characters, `0x5C` trail bytes
    /// included. Names are untrusted: an entry whose decoded name is absolute,
    /// carries a drive or stream prefix, climbs out with `..` or holds NUL is
    /// left out, as is one whose declared size no page decode would accept.
    /// The archive is read through `options.medium` when one is set.
    ///
    /// # Errors
    ///
    /// Returns the filesystem, open or list failure, `Unsupported` if
    /// `recovery` does not claim the bytes, or [`BookError::Empty`] when no
    /// safe image entry was recovered.
    pub fn recover_zip(
        path: &Path,
        recovery: &mut dyn FormatProvider,
        stills: Registry,
        options: &ZipOptions,
    ) -> Result<Self, BookError> {
        let path = path.canonicalize()?;
        let source = Arc::new(FileSource::open_through(&path, options.medium.as_ref())?);
        let root = RootLocator {
            path,
            stamp: source.stamp(),
        };
        let mut head = vec![0; lt_format_api::MAX_PROBE_HEAD];
        let read = lt_format_api::ByteSource::read_at(&*source, 0, &mut head)
            .map_err(ProviderError::from)?;
        head.truncate(read);
        let name = root.path.file_name().and_then(OsStr::to_str);
        if recovery.probe(&head, name)?.score == 0 {
            return Err(ProviderError::Unsupported.into());
        }
        let identity: Arc<str> =
            format!("{}@{}", recovery.info().id, recovery.info().version).into();
        let session = recovery.open(Box::new(ArcFile::plain(Arc::clone(&source))))?;
        let session = Arc::new(Mutex::new(session));
        let listed = list_pages(
            &mut **session.lock().expect("session lock"),
            &stills,
            &FolderOptions::default().exclusions,
            Names::Recovered(options.names),
        )?;
        if source.current_stamp()? != root.stamp {
            return Err(BookError::Changed);
        }
        if listed.pages.is_empty() {
            return Err(BookError::Empty);
        }
        Ok(Self::from_parts(
            root,
            Contents::Archive {
                session,
                source,
                provider: identity,
                zip_fallback: Arc::new(OnceLock::new()),
                solid: SolidSpool::standalone(DEFAULT_SOLID_SPOOL_BYTES, None),
            },
            stills,
            listed.pages,
            PageOrdering::Entry,
        ))
    }

    fn from_zip(
        root: RootLocator,
        stills: Registry,
        contents: Contents,
    ) -> Result<Self, BookError> {
        let mut book = Self::from_parts(root, contents, stills, Vec::new(), PageOrdering::Entry);
        let Contents::Zip(zip) = &book.contents else {
            unreachable!("contents is a ZIP");
        };
        book.order = zip.order(&book.stills, book.generation, book.sorting)?;
        Ok(book)
    }

    /// Publishes the completed ZIP listing. A new order invalidates old
    /// decode requests, and slots observed in the prefix retain their handles.
    ///
    /// # Errors
    ///
    /// Returns an index, revision or empty archive error.
    pub fn finish_listing(&mut self) -> Result<bool, BookError> {
        self.finish_listing_cancellable(&Arc::default())
    }

    /// Completes the ZIP listing, stopping archive reads at cancellation.
    ///
    /// # Errors
    ///
    /// Returns an index, revision, empty archive or cancellation error.
    pub fn finish_listing_cancellable(
        &mut self,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<bool, BookError> {
        let Contents::Zip(zip) = &mut self.contents else {
            return Ok(false);
        };
        match zip.finish(
            &self.root,
            &self.stills,
            self.generation,
            self.sorting,
            self.order.resident_bytes(),
            cancelled,
        )? {
            FinishOutcome::Unchanged => Ok(false),
            FinishOutcome::Order(order) => {
                self.order = order;
                self.reconcile_anchor();
                Ok(true)
            }
            FinishOutcome::Promoted(promoted) => {
                decode::check_cancel(cancelled)?;
                self.promote_zip_index(self.root.clone(), *promoted, cancelled)?;
                self.reconcile_anchor();
                Ok(true)
            }
        }
    }

    /// The page of a built-in ZIP that is occurrence `duplicate` (counted in
    /// directory order) of the member named `raw_name`, as a [`PageLocator`]'s
    /// `PageSelector::Member` names it, without finishing the listing.
    ///
    /// A large directory is searched by bounded windows when its names are in
    /// byte order and scanned otherwise ([`lt_provider_zip::seek_by_name`]
    /// says what a windowed result rests on). Before the listing is finished
    /// the page stands outside the book's order, named by its provider
    /// occurrence (`DecodeMember::Provider`), and its name is decoded with the
    /// encoding resolved so far (falling back under `NamePolicy::Auto` if this
    /// entry itself is unflagged non-UTF-8; a later finished listing under
    /// `Auto` can still switch unflagged names). Once listed, the page comes
    /// from the index and is named by its `DecodeMember::ZipSlot`. Returns
    /// `Ok(None)` for a book that is not a built-in ZIP and for a name that is
    /// not a page.
    ///
    /// # Errors
    ///
    /// Returns a directory read or revision error. Member validation
    /// (encryption, compression method, local header name check, size limits)
    /// happens when the returned [`PageDecode`] is decoded.
    pub fn seek_page(
        &self,
        raw_name: &[u8],
        duplicate: u32,
    ) -> Result<Option<PageDecode>, BookError> {
        let Contents::Zip(zip) = &self.contents else {
            return Ok(None);
        };
        zip.seek_page(&self.root, &self.stills, raw_name, duplicate)
    }

    /// Whether the book already holds its complete listing.
    ///
    /// Folders, loose images, worker archives and small ZIPs are complete on
    /// open; a large built-in ZIP opens with its first rows until
    /// [`Self::finish_listing`] completes.
    #[must_use]
    pub fn is_listing_complete(&self) -> bool {
        match &self.contents {
            Contents::Zip(zip) => zip.is_complete(),
            _ => true,
        }
    }

    /// Root identity and revision of the opened book.
    #[must_use]
    pub const fn root_locator(&self) -> &RootLocator {
        &self.root
    }

    /// Heap bytes reserved for ZIP directory columns and traversal slots.
    #[must_use]
    pub fn zip_metadata_bytes(&self) -> Option<usize> {
        match &self.contents {
            Contents::Zip(zip) => Some(zip.bytes() + self.order.resident_bytes()),
            _ => None,
        }
    }

    fn from_parts(
        root: RootLocator,
        contents: Contents,
        stills: Registry,
        pages: Vec<Page>,
        sorting: PageOrdering,
    ) -> Self {
        let generation = PageGeneration::fresh();
        let sorting = PageSort {
            ordering: sorting,
            collator: None,
        };
        let order = ordered(&pages, generation, sorting);
        Self {
            root,
            contents,
            stills,
            pages: Arc::new(pages),
            generation,
            sorting,
            order,
            direction: ReadOrder::LeftToRight,
            chapters: Vec::new(),
            anchor: None,
        }
    }

    /// Rebuilds the folder snapshot and tries to keep the anchored occurrence.
    /// A missing or filtered page leaves the anchor in place for a later scan.
    ///
    /// # Errors
    ///
    /// Returns the scan failure or an error if this book is not a folder.
    pub fn refresh_folder(&mut self, options: &FolderOptions) -> Result<(), BookError> {
        if !matches!(self.contents, Contents::Folder(_)) {
            return Err(ProviderError::OutputRejected("book is not a folder".into()).into());
        }
        let (snapshot, pages) = folder_pages(&self.root.path, &self.stills, options)?;
        self.root = snapshot.root().clone();
        self.contents = Contents::Folder(Arc::new(snapshot));
        self.pages = Arc::new(pages);
        self.generation = PageGeneration::fresh();
        self.order = ordered(&self.pages, self.generation, self.sorting);
        self.reconcile_anchor();
        Ok(())
    }

    /// Rebuilds the ZIP listing for a changed root and reconciles the anchor.
    ///
    /// # Errors
    ///
    /// Returns the open or index failure, or an error if this book is not a ZIP.
    pub fn refresh_zip(&mut self) -> Result<(), BookError> {
        let Contents::Zip(current) = &self.contents else {
            return Err(ProviderError::Unsupported.into());
        };
        match current.check_revision(&self.root) {
            Ok(()) => return Ok(()),
            Err(BookError::Changed) => {}
            Err(error) => return Err(error),
        }
        let source = Arc::new(FileSource::open_through(&self.root.path, current.medium())?);
        let root = RootLocator {
            path: self.root.path.clone(),
            stamp: source.stamp(),
        };
        let policy = current.policy();
        let medium = current.medium().cloned();
        let nested_limits = current.nested();
        let spool_root = current.spool_root().map(Path::to_path_buf);
        let solid_spool_bytes = current.solid_spool_bytes();
        let opened = ZipBook::open(
            &root,
            Arc::clone(&source),
            zip::ZipOpenConfig {
                policy,
                medium,
                indexing: current.indexing(),
                nested: nested_limits,
                spool_root: spool_root.clone(),
                solid_spool_bytes,
                archives: current.archive_snapshot(),
            },
            &self.stills,
        )?;
        match opened {
            ZipOpen::Flat(mut zip) => {
                let generation = PageGeneration::fresh();
                match zip.finish(
                    &root,
                    &self.stills,
                    generation,
                    self.sorting,
                    0,
                    &AtomicBool::new(false),
                )? {
                    FinishOutcome::Unchanged => {
                        let order = zip.order(&self.stills, generation, self.sorting)?;
                        self.root = root;
                        self.contents = Contents::Zip(zip);
                        self.generation = generation;
                        self.order = order;
                    }
                    FinishOutcome::Order(order) => {
                        self.root = root;
                        self.contents = Contents::Zip(zip);
                        self.generation = generation;
                        self.order = order;
                    }
                    FinishOutcome::Promoted(promoted) => {
                        self.promote_zip_index(root, *promoted, &Arc::default())?;
                    }
                }
            }
            ZipOpen::HasNested => {
                let mut archives = current.archive_snapshot();
                let options = BookOptions {
                    nested: nested_limits,
                    spool_root,
                    solid_spool_bytes,
                    ..BookOptions::default()
                };
                let (nested_book, pages) = nested::open_archive_file(
                    root.clone(),
                    source,
                    &mut archives,
                    &self.stills,
                    &options,
                )?;
                self.root = root;
                self.install_nested(nested_book, pages);
            }
        }
        self.reconcile_anchor();
        Ok(())
    }

    fn promote_zip_index(
        &mut self,
        root: RootLocator,
        promoted: zip::PromotedZip,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<(), BookError> {
        let (nested_book, pages) =
            nested::open_zip_index(root.clone(), promoted, &self.stills, cancelled)?;
        self.root = root;
        self.install_nested(nested_book, pages);
        Ok(())
    }

    fn install_nested(&mut self, nested_book: Arc<nested::NestedBook>, pages: Vec<Page>) {
        self.contents = Contents::Nested(nested_book);
        self.pages = Arc::new(pages);
        self.generation = PageGeneration::fresh();
        self.order = ordered(&self.pages, self.generation, self.sorting);
    }

    fn reconcile_anchor(&mut self) {
        if let Some((saved, _)) = self.anchor.take() {
            let resolution = self.resolve(&saved);
            let locator = match resolution {
                Resolution::Exact(handle) | Resolution::Recovered(handle) => self
                    .locator(handle)
                    .expect("resolution references the current table"),
                _ => saved,
            };
            self.anchor = Some((locator, resolution));
        }
    }

    /// Shares the immutable order with a reader window.
    #[must_use]
    pub const fn order(&self) -> &PageOrder {
        &self.order
    }

    /// Shares the order and its metadata without reading members or copying labels.
    #[must_use]
    pub fn listing(&self) -> BookListing {
        BookListing {
            order: self.order.clone(),
            generation: self.generation,
            labels: match &self.contents {
                Contents::Zip(zip) => zip.labels(),
                _ => PageLabels::Pages(Arc::clone(&self.pages)),
            },
        }
    }

    /// The number of image occurrences in the current order.
    #[must_use]
    pub fn count(&self) -> usize {
        self.order.len()
    }

    /// Uses the language's natural filename order for this book.
    #[must_use]
    pub fn with_filename_language(mut self, language: Language) -> Self {
        self.sorting.collator = Some(NaturalCollator::for_language(language));
        if !self.sorting.is_entry() {
            self.apply_sort();
        }
        self
    }

    /// Reorders the current table without moving its anchored occurrence.
    pub fn sort(&mut self, sorting: PageOrdering) {
        if sorting == self.sorting.ordering {
            return;
        }
        self.sorting.ordering = sorting;
        self.apply_sort();
    }

    fn apply_sort(&mut self) {
        if let Contents::Zip(zip) = &self.contents {
            zip.sort(&mut self.order, self.sorting, &self.stills, self.generation);
        } else {
            sort_pages(&self.pages, &mut self.order, self.sorting);
        }
    }

    /// Current physical left/right reading direction.
    #[must_use]
    pub const fn direction(&self) -> ReadOrder {
        self.direction
    }

    /// Chapter table-of-contents entries reported by the container, if any.
    #[must_use]
    pub fn chapters(&self) -> &[BookChapter] {
        &self.chapters
    }

    /// Changes physical left/right navigation without reordering the book.
    pub const fn set_direction(&mut self, direction: ReadOrder) {
        self.direction = direction;
    }

    /// Turns to the page on the given physical side, keeping the anchor at the bounds.
    pub fn turn(&mut self, right: bool) -> bool {
        let Some(index) = self.active().and_then(|handle| self.order.ordinal(handle)) else {
            return false;
        };
        let turn = self.direction.turn_toward(right);
        match turn {
            Turn::Next => self.select(index + 1),
            Turn::Previous => index
                .checked_sub(1)
                .is_some_and(|previous| self.select(previous)),
        }
    }

    /// Anchors the page at an ordinal in the current order.
    pub fn select(&mut self, index: usize) -> bool {
        let Some(request) = self.order.request(index) else {
            return false;
        };
        let handle = request.handle();
        let locator = self
            .locator(handle)
            .expect("order references the current table");
        self.anchor = Some((locator, Resolution::Exact(handle)));
        true
    }

    /// The resolution of the current anchor, including unresolved outcomes.
    #[must_use]
    pub fn selection(&self) -> Option<Resolution<PageHandle>> {
        self.anchor.as_ref().map(|(_, resolution)| *resolution)
    }

    /// The selected occurrence in the current table, if resolved.
    #[must_use]
    pub fn active(&self) -> Option<PageHandle> {
        match self.selection()? {
            Resolution::Exact(handle) | Resolution::Recovered(handle) => Some(handle),
            _ => None,
        }
    }

    /// Whether a completion still belongs to the selected occurrence and order.
    #[must_use]
    pub fn accepts_completion(&self, request: PageRequest) -> bool {
        self.order.owns(request) && self.active() == Some(request.handle())
    }

    /// Saves the durable locator of a live page.
    #[must_use]
    pub fn locator(&self, handle: PageHandle) -> Option<PageLocator> {
        let occurrence = match &self.contents {
            Contents::Zip(zip) => zip.locator(self.generation.slot(handle)?)?,
            _ => self.page(handle)?.locator.clone(),
        };
        Some(PageLocator {
            root: self.root.clone(),
            occurrence,
        })
    }

    /// Reconciles a durable locator with this snapshot.
    #[must_use]
    pub fn resolve(&self, locator: &PageLocator) -> Resolution<PageHandle> {
        if let Contents::Zip(zip) = &self.contents {
            return zip.resolve(&self.root, locator, self.generation);
        }
        locator.resolve(
            &self.root,
            self.pages
                .iter()
                .enumerate()
                .map(|(slot, page)| (handle(self.generation, slot), &page.locator)),
        )
    }

    /// The entry label at an ordinal in the current order.
    #[must_use]
    pub fn name(&self, index: usize) -> Option<Cow<'_, str>> {
        self.label(self.order.request(index)?.handle())
    }

    /// The entry label of a live handle from this book.
    #[must_use]
    pub fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        match &self.contents {
            Contents::Zip(zip) => zip.label(self.generation.slot(handle)?),
            _ => self
                .page(handle)
                .map(|page| Cow::Borrowed(page.name.as_str())),
        }
    }

    fn page(&self, handle: PageHandle) -> Option<&Page> {
        self.pages.get(self.generation.slot(handle)?)
    }

    /// Reads and decodes an ordinal synchronously against the current book order.
    ///
    /// # Errors
    ///
    /// Returns a read or decode error, or rejects an out-of-range ordinal.
    pub fn decode(&mut self, index: usize) -> Result<DecodedPage, BookError> {
        let request = self
            .order
            .request(index)
            .ok_or_else(|| ProviderError::OutputRejected("page index outside book".into()))?;
        self.decode_request(request)
    }

    /// Reads and decodes a request from this immutable order. Call off the foreground thread.
    ///
    /// # Errors
    ///
    /// Returns a decode failure or rejects a stale request.
    pub fn decode_request(&mut self, request: PageRequest) -> Result<DecodedPage, BookError> {
        self.page_decode(request)?.decode(
            &mut self.stills,
            DecodeQuality::Detail,
            DecodeBudget::default(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
    }

    /// Shares read capabilities for every page of the current listing
    /// generation, whatever order the book is later sorted into.
    #[must_use]
    pub fn page_reader(&self) -> PageReader {
        let pages = match &self.contents {
            Contents::Zip(zip) => ReaderPages::Zip(zip.pages()),
            contents => ReaderPages::Table {
                contents: Arc::new(contents.share().expect("only ZIP shares its own pages")),
                pages: Arc::clone(&self.pages),
            },
        };
        PageReader {
            root: self.root.clone(),
            generation: self.generation,
            pages,
        }
    }

    /// Captures immutable read capabilities for a worker without moving the
    /// mutable order or holding the book across a decode.
    ///
    /// # Errors
    ///
    /// Rejects a request from a superseded order.
    pub fn page_decode(&self, request: PageRequest) -> Result<PageDecode, BookError> {
        if !self.order.owns(request) {
            return Err(BookError::Changed);
        }
        let slot = self
            .generation
            .slot(request.handle())
            .expect("request belongs to the order");
        if let Contents::Zip(zip) = &self.contents {
            return Ok(zip.page_decode(&self.root, slot));
        }
        Ok(PageDecode::from_page(
            &self.root,
            &self.contents,
            &self.pages[slot],
        ))
    }
}

fn folder_pages(
    path: &Path,
    stills: &Registry,
    options: &FolderOptions,
) -> Result<(FolderSnapshot, Vec<Page>), SnapshotError> {
    let snapshot = FolderSnapshot::scan(
        path,
        options.recursion,
        options.limits,
        |name| options.exclusions.is_match(&name.to_string_lossy()),
        |path| is_page(stills, path),
    )?;
    let pages = pages_from_snapshot(&snapshot, stills);
    Ok((snapshot, pages))
}

fn pages_from_snapshot(snapshot: &FolderSnapshot, stills: &Registry) -> Vec<Page> {
    snapshot
        .files()
        .iter()
        .enumerate()
        .filter(|(_, file)| is_page(stills, file.relative()))
        .map(|(slot, file)| Page {
            member: slot as u64,
            name: file
                .relative()
                .file_name()
                .expect("scanned file has a name")
                .to_string_lossy()
                .into_owned(),
            locator: OccurrenceLocator {
                selector: PageSelector::File(file.relative().to_owned()),
                evidence: PageEvidence::File(file.stamp()),
            },
            spoolable: false,
        })
        .collect()
}

/// Whether the file opens as a page: a still image an enabled provider and
/// the still policy accept, or a video or 3D scene an enabled provider shows
/// by its poster or preview. The same check lists folder files, ZIP and other
/// archive members and nested-archive pages.
#[must_use]
pub fn is_page(stills: &Registry, path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| page_extension(stills, ext))
}

fn page_extension(stills: &Registry, ext: &str) -> bool {
    stills.supports_extension(MediaClass::Still, ext)
        || stills.supports_extension(MediaClass::Video, ext)
        || stills.supports_extension(MediaClass::Model3d, ext)
}

fn handle(generation: PageGeneration, slot: usize) -> PageHandle {
    generation.handle(u32::try_from(slot).expect("book listing is bounded"))
}

fn ordered(pages: &[Page], generation: PageGeneration, sorting: PageSort) -> PageOrder {
    let len = u32::try_from(pages.len()).expect("book listing is bounded");
    let mut order = PageOrder::new(generation, (0..len).collect());
    if !sorting.is_entry() {
        sort_pages(pages, &mut order, sorting);
    }
    order
}

fn sort_pages(pages: &[Page], order: &mut PageOrder, sorting: PageSort) {
    order.reorder(|&a, &b| {
        if sorting.is_entry() {
            return a.cmp(&b);
        }
        let (left, right) = (&pages[a as usize], &pages[b as usize]);
        let primary = match (&left.locator.selector, &right.locator.selector) {
            (PageSelector::File(left), PageSelector::File(right)) => {
                compare_folder_paths(left, right, sorting)
            }
            _ => sorting.compare_entries(&sort_key(left), &sort_key(right)),
        };
        let primary = sorting.direction(primary);
        compare_page_entries(primary, (a, raw_name(left)), (b, raw_name(right)))
    });
}

fn sort_key(page: &Page) -> Cow<'_, str> {
    match &page.locator.selector {
        PageSelector::File(path) => path.to_string_lossy(),
        _ => Cow::Borrowed(page.name.as_str()),
    }
}

fn raw_name(page: &Page) -> &[u8] {
    match &page.locator.selector {
        PageSelector::File(path) => path.as_os_str().as_encoded_bytes(),
        PageSelector::Member { raw_name, .. } | PageSelector::Nested { raw_name, .. } => raw_name,
        PageSelector::Loose => page.name.as_bytes(),
    }
}

fn compare_path_parts(left: &Path, right: &Path) -> NameOrder {
    compare_path_parts_with(left, right, compare_natural)
}

fn compare_path_parts_with(
    left: &Path,
    right: &Path,
    compare: impl Fn(&str, &str) -> NameOrder,
) -> NameOrder {
    let mut right = right.iter();
    for part in left.iter() {
        let Some(other) = right.next() else {
            return std::cmp::Ordering::Greater;
        };
        let order = compare(&part.to_string_lossy(), &other.to_string_lossy());
        if !order.is_eq() {
            return order;
        }
    }
    false.cmp(&right.next().is_some())
}

fn compare_folder_paths(left: &Path, right: &Path, sorting: PageSort) -> NameOrder {
    let compare = |a: &str, b: &str| sorting.compare_names(a, b);
    compare_path_parts_with(
        left.parent().expect("relative file has a parent"),
        right.parent().expect("relative file has a parent"),
        compare,
    )
    .then_with(|| compare_path_parts_with(left, right, compare))
}

const EPUB_DIRECTION_HINT: &str = "lt:epub-direction";
const EPUB_TOC_HINT: &str = "lt:epub-toc";
/// Separate cap for EPUB metadata hint directories (1 direction + up to 10,000 TOC entries)
/// so they never crowd out the `ENTRIES` page budget while staying strictly bounded.
const MAX_HINT_DIRECTORIES: usize = 10_001;

struct ListedArchive {
    pages: Vec<Page>,
    direction: Option<ReadOrder>,
    chapters: Vec<BookChapter>,
    entries: Vec<nested::ListedEntry>,
    examined: u64,
    has_nested: bool,
}

/// How a listing decodes and trusts the member names a provider reports.
#[derive(Clone, Copy)]
enum Names<'a> {
    /// Names from a provider reading a sound archive, kept as labels and
    /// decoded by their hint, UTF-8 without one.
    Provider(&'a Registry),
    /// Names recovered from a damaged ZIP: those without a hint are decoded
    /// with this policy, resolved over every name, and unsafe paths are left out.
    Recovered(NamePolicy),
}

/// One listed entry, held until every name is known.
struct Listed {
    token: u64,
    kind: EntryKind,
    raw_name: Arc<[u8]>,
    duplicate: u32,
    hint: Option<String>,
    size: Option<u64>,
    spoolable: bool,
}

/// Whether a recovered member name stays inside the book and shows as what
/// it is: relative, without a drive or stream prefix, NUL or other control
/// characters, bidirectional overrides, or a component that some systems
/// read as `..` (dots, with trailing dots or spaces).
fn is_contained(name: &str) -> bool {
    let climbs = |part: &str| part.contains("..") && part.trim_end_matches(['.', ' ']).is_empty();
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    !name.is_empty()
        && !name.starts_with(['/', '\\'])
        && !name.chars().any(hidden)
        && name
            .split(['/', '\\'])
            .all(|part| !climbs(part) && !part.contains(':'))
}

fn list_pages(
    archive: &mut dyn Session,
    stills: &Registry,
    exclusions: &RegexSet,
    trust: Names<'_>,
) -> Result<ListedArchive, ProviderError> {
    let mut cursor = 0;
    let mut hint_directories = 0;
    let mut examined = 0;
    let mut names = 0;
    let mut duplicates = HashMap::<Arc<[u8]>, u32>::new();
    let mut listed = Vec::new();
    let mut direction = None;
    let mut raw_chapters: Vec<(String, u32, usize)> = Vec::new();
    loop {
        let batch = archive
            .list(cursor, LIST_BATCH)?
            .checked(cursor, LIST_BATCH)?;
        if batch.entries.is_empty() && batch.next.is_some() {
            return Err(ProviderError::OutputRejected(
                "empty archive listing batch with a successor".into(),
            ));
        }
        examined += batch.entries.len() as u64;
        for entry in batch.entries {
            names += entry.raw_name.len();
            if names > NAME_BYTES {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
            if matches!(trust, Names::Provider(_))
                && entry.kind == EntryKind::Directory
                && matches!(
                    entry.encoding_hint.as_deref(),
                    Some(EPUB_DIRECTION_HINT | EPUB_TOC_HINT)
                )
            {
                hint_directories += 1;
                if hint_directories > MAX_HINT_DIRECTORIES {
                    return Err(ProviderError::LimitExceeded(Limit::Entries));
                }
                match entry.encoding_hint.as_deref() {
                    Some(EPUB_DIRECTION_HINT) => match entry.raw_name.as_slice() {
                        b"rtl" => direction = Some(ReadOrder::RightToLeft),
                        b"ltr" => direction = Some(ReadOrder::LeftToRight),
                        _ => {}
                    },
                    Some(EPUB_TOC_HINT) => {
                        if let Ok(title) = std::str::from_utf8(&entry.raw_name)
                            && let Some(target) = entry.size.and_then(|v| usize::try_from(v).ok())
                        {
                            let depth = entry
                                .packed_size
                                .and_then(|v| u32::try_from(v).ok())
                                .unwrap_or(0);
                            raw_chapters.push((title.to_owned(), depth, target));
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if listed.len() >= ENTRIES {
                return Err(ProviderError::LimitExceeded(Limit::Entries));
            }
            let raw_name: Arc<[u8]> = entry.raw_name.into();
            let count = duplicates.entry(Arc::clone(&raw_name)).or_default();
            let duplicate = *count;
            *count += 1;
            listed.push(Listed {
                token: entry.token,
                kind: entry.kind,
                raw_name,
                duplicate,
                hint: entry.encoding_hint,
                size: entry.size,
                spoolable: solid_spool::spoolable(entry.access),
            });
        }
        let Some(next) = batch.next else {
            break;
        };
        cursor = next;
    }
    drop(duplicates);
    // How a recovered listing reads its unhinted names, which are the stored
    // bytes of unflagged ZIP names: one that is not UTF-8 decides for all of
    // them. A sound archive's listing has none.
    let recovered = match trust {
        Names::Provider(_) => None,
        Names::Recovered(policy) => Some(
            policy.resolve(
                listed
                    .iter()
                    .map(|entry| (entry.hint.is_some(), &*entry.raw_name)),
            ),
        ),
    };
    let mut pages = Vec::new();
    let mut file_to_page: Vec<Option<usize>> = Vec::new();
    let mut entries = Vec::new();
    let mut has_nested = false;
    for entry in listed {
        if entry.kind != EntryKind::File {
            continue;
        }
        let name = match (&entry.hint, recovered) {
            (Some(label), _) => {
                Encoding::for_label(label.as_bytes())
                    .unwrap_or(encoding_rs::UTF_8)
                    .decode_without_bom_handling(&entry.raw_name)
                    .0
            }
            (None, Some(encoding)) => decode_name(&entry.raw_name, false, encoding),
            (None, None) => {
                encoding_rs::UTF_8
                    .decode_without_bom_handling(&entry.raw_name)
                    .0
            }
        };
        let name = name.trim_end();
        if recovered.is_some()
            && (!is_contained(name)
                || entry
                    .size
                    .is_some_and(|size| size > u64::from(MEMBER_BYTES)))
        {
            file_to_page.push(None);
            continue;
        }
        let nested_candidate = matches!(trust, Names::Provider(archives)
            if nested::is_archive_name(archives, exclusions, name));
        if !nested_candidate && !archive_page(stills, exclusions, name) {
            file_to_page.push(None);
            continue;
        }
        names += name.len();
        if names > NAME_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        if matches!(trust, Names::Provider(_)) {
            entries.push(nested::ListedEntry {
                token: entry.token,
                raw_name: Arc::clone(&entry.raw_name),
                duplicate: entry.duplicate,
                name: name.into(),
                size: entry.size,
                spoolable: entry.spoolable,
            });
        }
        if nested_candidate {
            has_nested = true;
            file_to_page.push(None);
            continue;
        }
        file_to_page.push(Some(pages.len()));
        pages.push(Page {
            member: entry.token,
            name: name.into(),
            locator: OccurrenceLocator {
                selector: PageSelector::Member {
                    raw_name: entry.raw_name,
                    duplicate: entry.duplicate,
                },
                evidence: PageEvidence::Member {
                    size: entry.size,
                    digest: None,
                },
            },
            spoolable: entry.spoolable,
        });
    }
    let chapters = raw_chapters
        .into_iter()
        .filter_map(|(title, depth, target)| {
            let mapped = file_to_page
                .get(target..)
                .and_then(|tail| tail.iter().copied().flatten().next())?;
            Some(BookChapter {
                title,
                depth,
                page_index: mapped,
            })
        })
        .collect();
    Ok(ListedArchive {
        pages,
        direction,
        chapters,
        entries,
        examined,
        has_nested,
    })
}

fn archive_page(stills: &Registry, exclusions: &RegexSet, name: &str) -> bool {
    !name
        .split(['/', '\\'])
        .any(|part| exclusions.is_match(part))
        && name
            .rsplit(['/', '\\'])
            .next()
            .and_then(|last| last.rsplit_once('.'))
            .is_some_and(|(_, ext)| page_extension(stills, ext))
}

/// Host-measured physical reads for an outer provider attempt, upgraded to an
/// [`lt_source::AncestryBudget`] if the provider listing discovers nested archives.
#[derive(Default)]
struct AttemptMeter {
    reads: AtomicU64,
    budget: OnceLock<Arc<lt_source::AncestryBudget>>,
    budget_hit: Arc<Mutex<Option<BudgetLimit>>>,
}

impl AttemptMeter {
    fn attach(&self, budget: &Arc<lt_source::AncestryBudget>) -> Result<(), BudgetLimit> {
        let initial = self.reads.load(Ordering::Acquire);
        if initial > 0 {
            budget.charge_read(initial)?;
            budget.record_compressed(initial);
        }
        let _ = self.budget.set(Arc::clone(budget));
        Ok(())
    }

    fn budget_hit(&self) -> Arc<Mutex<Option<BudgetLimit>>> {
        Arc::clone(&self.budget_hit)
    }
}

/// One provider attempt's view of the file, which remembers the reads that
/// met a mount not answering and have not since been retried successfully.
struct ArcFile(Arc<FileSource>, Arc<BlockedAt>, Arc<AttemptMeter>);

impl ArcFile {
    /// A view whose blocked reads nobody asks about.
    fn plain(file: Arc<FileSource>) -> Self {
        Self(file, Arc::default(), Arc::default())
    }
}

/// Offsets of an attempt's blocked reads that no read at the same offset has since answered.
#[derive(Default)]
struct BlockedAt(Mutex<Vec<u64>>);

impl BlockedAt {
    fn is_blocked(&self) -> bool {
        !self.0.lock().expect("blocked offsets lock").is_empty()
    }
}

impl lt_format_api::ByteSource for ArcFile {
    fn len(&self) -> Option<u64> {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, lt_format_api::ReadError> {
        let (mut blocked, mut answered) = (None, 0..0);
        let result = self
            .0
            .read_providing(offset, buf, &mut blocked, &mut answered);
        let mut at = self.1.0.lock().expect("blocked offsets lock");
        // A read answers the offsets it returned bytes for, or runs to the
        // end of the file; a read elsewhere, or for nothing, answers none.
        at.retain(|listed| !answered.contains(listed));
        if let Some(position) = blocked
            && !at.contains(&position)
        {
            at.push(position);
        }
        drop(at);
        if let Ok(count) = result
            && count > 0
        {
            let bytes = count as u64;
            if let Some(budget) = self.2.budget.get() {
                if let Err(limit) = budget.charge_read(bytes) {
                    *self.2.budget_hit.lock().expect("budget hit lock") = Some(limit);
                    return Err(lt_format_api::ReadError::BudgetExhausted);
                }
                budget.record_compressed(bytes);
            } else {
                self.2.reads.fetch_add(bytes, Ordering::AcqRel);
            }
        }
        result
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

#[cfg(test)]
mod page_tests {
    use lt_format_api::{
        ByteSource, FormatProvider, ProbeResult, ProviderError, ProviderInfo, Session,
    };

    use super::*;
    use crate::registry::Registration;

    struct Shows(ProviderInfo);

    impl FormatProvider for Shows {
        fn info(&self) -> &ProviderInfo {
            &self.0
        }

        fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            Ok(ProbeResult::NOT_MINE)
        }

        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            Err(ProviderError::Unsupported)
        }
    }

    fn showing(media: MediaClass, extension: &str) -> Registry {
        let mut registry = Registry::default();
        registry
            .register(Registration {
                provider: Box::new(Shows(ProviderInfo {
                    id: format!("test.{extension}"),
                    version: "1".into(),
                    media: vec![media],
                    extensions: vec![extension.into()],
                })),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        registry
    }

    #[test]
    fn stills_videos_and_scenes_are_pages_and_archives_are_not() {
        for (media, extension) in [
            (MediaClass::Still, "png"),
            (MediaClass::Video, "mp4"),
            (MediaClass::Model3d, "glb"),
        ] {
            let registry = showing(media, extension);
            let page = format!("dir/page.{extension}");
            assert!(is_page(&registry, Path::new(&page)), "{media:?}");
            assert!(page_extension(&registry, &extension.to_ascii_uppercase()));
            assert!(!is_page(&registry, Path::new("dir/page.txt")));
            assert!(!is_page(&registry, Path::new("dir/page")));
        }
        let archives = showing(MediaClass::Archive, "zip");
        assert!(!is_page(&archives, Path::new("book.zip")));
        assert!(!is_page(&Registry::default(), Path::new("scene.glb")));
    }
}
