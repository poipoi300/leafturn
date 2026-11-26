//! Dispatches folder files, loose images and archive members through still-image providers.

use std::{
    borrow::Cow,
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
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
use lt_format_api::{EntryKind, Frame, Limit, MediaClass, ProviderError, Session};
use lt_provider_zip::{NameEncoding, ZipError, ZipIndex, ZipProvider};
use lt_source::{FolderSnapshot, SnapshotError};
use regex::{RegexSet, RegexSetBuilder};

pub use lt_source::{FolderLimits, FolderRecursion};
pub use zip::ZipOptions;
use zip::{FinishOutcome, ZipBook, ZipOpen};

mod decode;
mod nested;
mod zip;

pub use decode::{
    CodecInputBudget, DecodeBudget, DecodeQuality, LOCAL_STILL_BYTES, PageDecode, RegionDecode,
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
#[derive(Clone, Debug, Default)]
pub struct BookOptions {
    /// Folder scan, recursion and exclusion policy.
    pub folder: FolderOptions,
    /// Cumulative budgets shared across nested containers.
    pub nested: NestedArchiveLimits,
    /// Optional parent directory for private spools; defaults to the OS temp directory.
    pub spool_root: Option<PathBuf>,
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

/// One raster page prior to presentation.
pub struct DecodedPage {
    /// The validated provider pixels.
    pub frame: Frame,
    /// The EXIF transform to apply before display, 0 when unknown.
    pub orientation: u8,
    /// Physical pixel width divided by height after orientation and reader policy.
    pub pixel_aspect: f64,
    /// Full size after the source size policy, before orientation.
    pub detail_size: (u32, u32),
    /// Full provider output before resizing.
    pub native_frame_bytes: u64,
    /// Oriented display size at detail resolution, including pixel aspect.
    pub display_size: (f64, f64),
    /// Scratch credit required by the provider for a full decode.
    pub scratch_bytes: u64,
    /// Source-driven detail when a full frame would exceed the decode limits.
    pub regions: Option<RegionDecode>,
}

struct Page {
    member: u64,
    name: String,
    locator: OccurrenceLocator,
}

enum Contents {
    Zip(Box<ZipBook>),
    Archive {
        session: Arc<Mutex<Box<dyn Session>>>,
        source: Arc<FileSource>,
        provider: Arc<str>,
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
            } => Self::Archive {
                session: Arc::clone(session),
                source: Arc::clone(source),
                provider: Arc::clone(provider),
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
    sorting: PageOrdering,
    order: PageOrder,
    direction: ReadOrder,
    anchor: Option<(PageLocator, Resolution<PageHandle>)>,
}

impl Book {
    /// Opens a directory, supported loose image, or archive.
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
        if !archive_extension && is_still(&stills, &root.path) {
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
                }],
                PageOrdering::Entry,
            ));
        }
        let zip_names = archives.zip_names;
        let zip_medium = archives.zip_medium.clone();
        let zip_extensions = archives.zip_extensions();
        let archive_extensions = archives.archive_extensions();
        // Each provider attempt reads through its own `ArcFile`; the latest is
        // the attempt whose failure or measured physical reads are being judged.
        let latest = Mutex::new(Arc::new(BlockedAt::default()));
        let latest_meter = Mutex::new(Arc::new(AttemptMeter::default()));
        enum Opened {
            Zip(Box<ZipBook>),
            NeedsNested,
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
                    let zip = ZipBook::open(
                        &root,
                        Arc::clone(&source),
                        zip::ZipOpenConfig {
                            policy,
                            medium: zip_medium.clone(),
                            nested: options.nested,
                            spool_root: options.spool_root.clone(),
                            zip_extensions: zip_extensions.clone(),
                            archive_extensions: &archive_extensions,
                        },
                        &stills,
                    )
                    .map_err(OpenAttempt::Terminal)?;
                    return Ok(match zip {
                        ZipOpen::Flat(zip) => Opened::Zip(Box::new(zip)),
                        ZipOpen::HasNested => Opened::NeedsNested,
                    });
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
            Opened::Zip(zip) => Self::from_zip(root, stills, Contents::Zip(zip)),
            Opened::NeedsNested => {
                let (nested, pages) =
                    nested::open_archive_file(root.clone(), source, archives, &stills, options)?;
                Ok(Self::from_parts(
                    root,
                    Contents::Nested(nested),
                    stills,
                    pages,
                    PageOrdering::Entry,
                ))
            }
            Opened::Archive {
                mut session,
                source,
                provider,
                meter,
            } => {
                let listed =
                    list_pages(&mut *session, archives, &stills, &options.folder.exclusions)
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
                    return Ok(Self::from_parts(
                        root,
                        Contents::Nested(nested),
                        stills,
                        pages,
                        PageOrdering::Entry,
                    ));
                }
                if source.current_stamp()? != root.stamp {
                    return Err(BookError::Changed);
                }
                if listed.pages.is_empty() {
                    return Err(BookError::Empty);
                }
                Ok(Self::from_parts(
                    root,
                    Contents::Archive {
                        session: Arc::new(Mutex::new(session)),
                        source,
                        provider,
                    },
                    stills,
                    listed.pages,
                    PageOrdering::Entry,
                ))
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
            spool_root: None,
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
            spool_root: None,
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
                    |path| is_still(&stills, path) || nested::is_archive_path(archives, path),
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

    /// Path of this book's private spool directory, if any compressed inner archive was spooled.
    #[must_use]
    pub fn spool_directory(&self) -> Option<PathBuf> {
        match &self.contents {
            Contents::Nested(book) => book.spool_directory(),
            _ => None,
        }
    }

    /// Number of private spool files currently owned by this book.
    #[must_use]
    pub fn spool_file_count(&self) -> usize {
        match &self.contents {
            Contents::Nested(book) => book.spool_file_count(),
            _ => 0,
        }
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
        let Contents::Zip(zip) = &mut self.contents else {
            return Ok(false);
        };
        match zip.finish(
            &self.root,
            &self.stills,
            self.generation,
            self.sorting,
            self.order.resident_bytes(),
        )? {
            FinishOutcome::Unchanged => Ok(false),
            FinishOutcome::Order(order) => {
                self.order = order;
                self.reconcile_anchor();
                Ok(true)
            }
            FinishOutcome::Promoted(promoted) => {
                let zip::PromotedZip {
                    source,
                    index,
                    policy,
                    zip_extensions,
                    nested,
                    spool_root,
                } = *promoted;
                self.promote_zip_index(source, index, policy, zip_extensions, nested, spool_root)?;
                self.reconcile_anchor();
                Ok(true)
            }
        }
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
        let zip_extensions = current.zip_extensions().to_vec();
        let opened = ZipBook::open(
            &root,
            Arc::clone(&source),
            zip::ZipOpenConfig {
                policy,
                medium,
                nested: nested_limits,
                spool_root: spool_root.clone(),
                zip_extensions: zip_extensions.clone(),
                archive_extensions: &zip_extensions,
            },
            &self.stills,
        )?;
        match opened {
            ZipOpen::Flat(mut zip) => {
                let generation = PageGeneration::fresh();
                match zip.finish(&root, &self.stills, generation, self.sorting, 0)? {
                    FinishOutcome::Unchanged => {
                        let order = zip.order(&self.stills, generation, self.sorting)?;
                        self.root = root;
                        self.contents = Contents::Zip(Box::new(zip));
                        self.generation = generation;
                        self.order = order;
                    }
                    FinishOutcome::Order(order) => {
                        self.root = root;
                        self.contents = Contents::Zip(Box::new(zip));
                        self.generation = generation;
                        self.order = order;
                    }
                    FinishOutcome::Promoted(promoted) => {
                        let zip::PromotedZip {
                            source,
                            index,
                            policy,
                            zip_extensions,
                            nested,
                            spool_root,
                        } = *promoted;
                        self.root = root;
                        self.promote_zip_index(
                            source,
                            index,
                            policy,
                            zip_extensions,
                            nested,
                            spool_root,
                        )?;
                    }
                }
            }
            ZipOpen::HasNested => {
                let mut archives = Registry::default();
                archives
                    .register_zip(&ZipOptions {
                        enabled: true,
                        extensions: zip_extensions,
                        names: policy,
                        medium: None,
                        nested: nested_limits,
                    })
                    .expect("fresh registry accepts ZIP");
                let options = BookOptions {
                    nested: nested_limits,
                    spool_root,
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
        source: Arc<FileSource>,
        index: ZipIndex,
        policy: lt_provider_zip::NamePolicy,
        zip_extensions: Vec<String>,
        nested_limits: NestedArchiveLimits,
        spool_root: Option<PathBuf>,
    ) -> Result<(), BookError> {
        let (nested_book, pages) = nested::open_zip_index(
            self.root.clone(),
            source,
            index,
            policy,
            zip_extensions,
            &self.stills,
            nested_limits,
            spool_root,
        )?;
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

    /// Reorders the current table without moving its anchored occurrence.
    pub fn sort(&mut self, sorting: PageOrdering) {
        if sorting == self.sorting {
            return;
        }
        if let Contents::Zip(zip) = &self.contents {
            zip.sort(&mut self.order, sorting);
        } else {
            sort_pages(&self.pages, &mut self.order, sorting);
        }
        self.sorting = sorting;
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
        |path| is_still(stills, path),
    )?;
    let pages = pages_from_snapshot(&snapshot, stills);
    Ok((snapshot, pages))
}

fn pages_from_snapshot(snapshot: &FolderSnapshot, stills: &Registry) -> Vec<Page> {
    snapshot
        .files()
        .iter()
        .enumerate()
        .filter(|(_, file)| is_still(stills, file.relative()))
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
        })
        .collect()
}

/// Whether an enabled still-image provider and the still policy accept the extension.
#[must_use]
pub fn is_still(stills: &Registry, path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| stills.supports_extension(MediaClass::Still, ext))
}

fn handle(generation: PageGeneration, slot: usize) -> PageHandle {
    generation.handle(u32::try_from(slot).expect("book listing is bounded"))
}

fn ordered(pages: &[Page], generation: PageGeneration, sorting: PageOrdering) -> PageOrder {
    let len = u32::try_from(pages.len()).expect("book listing is bounded");
    let mut order = PageOrder::new(generation, (0..len).collect());
    if sorting != PageOrdering::Entry {
        sort_pages(pages, &mut order, sorting);
    }
    order
}

fn sort_pages(pages: &[Page], order: &mut PageOrder, sorting: PageOrdering) {
    order.reorder(|&a, &b| {
        if sorting == PageOrdering::Entry {
            return a.cmp(&b);
        }
        let (left, right) = (&pages[a as usize], &pages[b as usize]);
        let primary = match (&left.locator.selector, &right.locator.selector) {
            (PageSelector::File(left), PageSelector::File(right)) => {
                compare_folder_paths(left, right)
            }
            _ => compare_entry_paths(&sort_key(left), &sort_key(right)),
        };
        let primary = if sorting == PageOrdering::FileNameDescending {
            primary.reverse()
        } else {
            primary
        };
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

fn compare_path_parts(left: &Path, right: &Path) -> std::cmp::Ordering {
    let mut right = right.iter();
    for part in left.iter() {
        let Some(other) = right.next() else {
            return std::cmp::Ordering::Greater;
        };
        let order = compare_natural(&part.to_string_lossy(), &other.to_string_lossy());
        if !order.is_eq() {
            return order;
        }
    }
    false.cmp(&right.next().is_some())
}

fn compare_folder_paths(left: &Path, right: &Path) -> std::cmp::Ordering {
    compare_path_parts(
        left.parent().expect("relative file has a parent"),
        right.parent().expect("relative file has a parent"),
    )
    .then_with(|| compare_path_parts(left, right))
}

struct ProviderListing {
    pages: Vec<Page>,
    entries: Vec<nested::ListedEntry>,
    examined: u64,
    has_nested: bool,
}

fn list_pages(
    archive: &mut dyn Session,
    archives: &Registry,
    stills: &Registry,
    exclusions: &RegexSet,
) -> Result<ProviderListing, ProviderError> {
    let mut cursor = 0;
    let mut entries = 0;
    let mut names = 0;
    let mut duplicates = HashMap::<Arc<[u8]>, u32>::new();
    let mut pages = Vec::new();
    let mut listed = Vec::new();
    let mut has_nested = false;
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
            names += entry.raw_name.len();
            if names > NAME_BYTES {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
            let raw_name: Arc<[u8]> = entry.raw_name.into();
            let count = duplicates.entry(Arc::clone(&raw_name)).or_default();
            let duplicate = *count;
            *count += 1;
            if entry.kind != EntryKind::File {
                continue;
            }
            let encoding = entry
                .encoding_hint
                .as_deref()
                .and_then(|label| Encoding::for_label(label.as_bytes()))
                .unwrap_or(encoding_rs::UTF_8);
            let name = encoding.decode_without_bom_handling(&raw_name).0;
            let name = name.trim_end();
            let is_nested_candidate = nested::is_archive_name(archives, exclusions, name);
            let is_image = !is_nested_candidate && archive_image(stills, exclusions, name);
            if !is_nested_candidate && !is_image {
                continue;
            }
            names += name.len();
            if names > NAME_BYTES {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
            let name_owned: String = name.into();
            if is_nested_candidate {
                has_nested = true;
            } else {
                pages.push(Page {
                    member: entry.token,
                    name: name_owned.clone(),
                    locator: OccurrenceLocator {
                        selector: PageSelector::Member {
                            raw_name: Arc::clone(&raw_name),
                            duplicate,
                        },
                        evidence: PageEvidence::Member {
                            size: entry.size,
                            digest: None,
                        },
                    },
                });
            }
            listed.push(nested::ListedEntry {
                token: entry.token,
                raw_name,
                duplicate,
                name: name_owned,
                size: entry.size,
            });
        }
        let Some(next) = batch.next else {
            return Ok(ProviderListing {
                pages,
                entries: listed,
                examined: entries as u64,
                has_nested,
            });
        };
        cursor = next;
    }
}

fn archive_image(stills: &Registry, exclusions: &RegexSet, name: &str) -> bool {
    !name
        .split(['/', '\\'])
        .any(|part| exclusions.is_match(part))
        && name
            .rsplit(['/', '\\'])
            .next()
            .and_then(|last| last.rsplit_once('.'))
            .is_some_and(|(_, ext)| stills.supports_extension(MediaClass::Still, ext))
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
}
