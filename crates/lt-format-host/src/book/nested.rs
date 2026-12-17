//! Bounded nested book and archive expansion (`folder -> archive`, `ZIP -> ZIP`,
//! and `ZIP -> archive provider`).

use std::{
    collections::HashMap,
    io::{self, Read as _},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use encoding_rs::Encoding;
use lt_core::{
    archive_budget::BudgetLimit,
    locator::{
        ContainerStep, DecodeMember, FileStamp, OccurrenceLocator, PageEvidence, PageSelector,
        RootLocator,
    },
};
use lt_format_api::{
    ByteSource as ApiByteSource, EntryKind, Limit, MAX_READ_BYTES, MediaClass, ProviderError,
    ReadError, Session,
};
use lt_provider_zip::{Method, NameEncoding, NamePolicy, ZipError, ZipIndex, ZipProvider};
#[cfg(unix)]
use lt_source::SpooledFile;
use lt_source::{
    AncestryBudget, BudgetSource, ByteSource as LocalByteSource, FolderSnapshot, SeekClass, Spool,
    SpoolError, Window, extract_budget_limit,
};
use regex::RegexSet;

use super::{
    BookError, BookOptions, LIST_BATCH, NAME_BYTES, Page, is_page,
    solid_spool::{self, SolidSpool},
    zip,
};
use crate::{
    registry::{Executor, OpenAttempt, OpenFailure, Registry},
    source::FileSource,
};

/// Backing root used to validate nested page capabilities before decode.
pub(super) enum RootBacking {
    File(Arc<FileSource>),
    Folder(Arc<FolderSnapshot>),
}

/// One opened container in a nested book's ancestry tree.
pub(super) enum Container {
    Zip {
        source: Arc<dyn LocalByteSource>,
        index: Arc<ZipIndex>,
        from_spool: bool,
        folder_slot: Option<usize>,
    },
    Provider {
        session: Arc<Mutex<Box<dyn Session>>>,
        budget_hit: Option<Arc<Mutex<Option<BudgetLimit>>>>,
        fallback: Option<ProviderZipFallback>,
        folder_slot: Option<usize>,
    },
}

pub(super) struct ProviderZipFallback {
    source: Arc<FileSource>,
    index: super::ZipFallbackIndex,
}

impl ProviderZipFallback {
    pub(super) fn read(
        &self,
        budget: &Arc<AncestryBudget>,
        raw_name: &[u8],
        cap: u32,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, BookError> {
        super::decode::read_zip_fallback(
            &self.source,
            &self.index,
            raw_name,
            cap,
            cancelled,
            Some(budget),
        )
    }
}

impl Container {
    pub(super) const fn folder_slot(&self) -> Option<usize> {
        match self {
            Self::Zip { folder_slot, .. } | Self::Provider { folder_slot, .. } => *folder_slot,
        }
    }
}

/// Where one leaf page of a [`NestedBook`] reads its bytes from.
pub(super) enum NestedPageSource {
    FolderFile {
        slot: usize,
    },
    ZipMember {
        container: usize,
        slot: usize,
    },
    ProviderMember {
        container: usize,
        token: u64,
        raw_name: Arc<[u8]>,
        declared_size: Option<u64>,
        spoolable: bool,
    },
}

/// Read capability metadata for one page of a [`NestedBook`].
pub(super) struct NestedPage {
    pub(super) source: NestedPageSource,
    pub(super) decode_root: RootLocator,
    pub(super) decode_member: Option<DecodeMember>,
    pub(super) size: u64,
}

/// Shared state for a book containing one or more nested archives.
///
/// Dropping the last [`Arc<NestedBook>`] (from the book and all derived
/// readers/decodes) drops the owned [`Spool`], deterministically removing every
/// spooled file and private directory.
///
/// `solid` shares that spool and `budget`: spooled solid and forward-only
/// members are charged to `max_spool_bytes` beside the inner archives, and a
/// spool hit is charged to `max_expanded_bytes` like the read it replaces, so
/// the nested limits bound a book exactly as they do without it.
pub(super) struct NestedBook {
    pub(super) book_root: RootLocator,
    pub(super) spool: Arc<Spool>,
    pub(super) solid: Arc<SolidSpool>,
    pub(super) budget: Arc<AncestryBudget>,
    pub(super) root_backing: RootBacking,
    pub(super) containers: Vec<Container>,
    pub(super) pages: Vec<NestedPage>,
}

impl NestedBook {
    pub(super) fn read_guard(&self) -> Option<Arc<dyn lt_core::read_guard::ReadGuard>> {
        match &self.root_backing {
            RootBacking::File(file) => file.read_guard(),
            RootBacking::Folder(_) => None,
        }
    }

    pub(super) fn spool_directory(&self) -> Option<std::path::PathBuf> {
        self.spool.directory()
    }

    pub(super) fn spool_file_count(&self) -> usize {
        self.spool.file_count()
    }
}

/// Recovers a typed [`BudgetLimit`] wrapped inside a [`ZipError::Io`].
pub(super) fn from_zip_error(error: ZipError) -> BookError {
    if let ZipError::Io(ref io) = error
        && let Some(limit) = extract_budget_limit(io)
    {
        return BookError::LimitExceeded(limit);
    }
    BookError::Zip(error)
}

fn map_spool_zip_error(error: SpoolError) -> BookError {
    match error {
        SpoolError::Budget(limit) => BookError::LimitExceeded(limit),
        SpoolError::Io(io) => from_zip_error(ZipError::from_member_io(io)),
    }
}

/// Whether `path` has an extension claimed by an installed archive provider.
pub(super) fn is_archive_path(archives: &Registry, path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| archives.supports_extension(MediaClass::Archive, ext))
}

/// Whether an archive member name is not excluded and has an archive extension.
pub(super) fn is_archive_name(archives: &Registry, exclusions: &RegexSet, name: &str) -> bool {
    name.rsplit(['/', '\\'])
        .next()
        .and_then(|last| last.rsplit_once('.'))
        .is_some_and(|(_, ext)| archives.supports_extension(MediaClass::Archive, ext))
        && !name
            .split(['/', '\\'])
            .any(|part| exclusions.is_match(part))
}

/// Opens a folder snapshot that contains one or more nested archive files.
pub(super) fn open_folder(
    snapshot: Arc<FolderSnapshot>,
    archives: &mut Registry,
    stills: &Registry,
    options: &BookOptions,
) -> Result<(Arc<NestedBook>, Vec<Page>), BookError> {
    let budget = Arc::new(AncestryBudget::new(options.nested));
    budget.check_depth(0)?;
    budget.charge_entries(snapshot.examined_entries())?;
    let spool = Spool::new(options.spool_root.clone());
    let mut expander = Expander {
        archives,
        stills,
        exclusions: &options.folder.exclusions,
        spool: Arc::clone(&spool),
        budget: Arc::clone(&budget),
        containers: Vec::new(),
        pages: Vec::new(),
        nested_pages: Vec::new(),
    };

    let mut slots: Vec<usize> = (0..snapshot.files().len()).collect();
    slots.sort_by(|&a, &b| {
        let rel_a = snapshot.files()[a].relative();
        let rel_b = snapshot.files()[b].relative();
        let parent_a = rel_a.parent().unwrap_or_else(|| Path::new(""));
        let parent_b = rel_b.parent().unwrap_or_else(|| Path::new(""));
        let archive_a = is_archive_path(expander.archives, rel_a);
        let archive_b = is_archive_path(expander.archives, rel_b);
        super::compare_path_parts(parent_a, parent_b)
            .then_with(|| archive_a.cmp(&archive_b))
            .then_with(|| super::compare_path_parts(rel_a, rel_b))
    });

    for slot in slots {
        let file = &snapshot.files()[slot];
        let rel = file.relative();
        if is_archive_path(expander.archives, rel) {
            expander.budget.check_depth(1)?;
            let local = snapshot
                .open(slot)
                .map_err(super::decode::map_folder_open_error)?;
            let file_source = Arc::new(FileSource::from_local(local));
            let decode_root = RootLocator {
                path: snapshot.root().path.join(rel),
                stamp: file.stamp(),
            };
            let rel_display = rel.to_string_lossy().replace('\\', "/");
            let source_dyn: Arc<dyn LocalByteSource> =
                Arc::new(LocalFileRef(Arc::clone(&file_source)));
            let result = expander.open_archive_source(
                source_dyn,
                #[cfg(unix)]
                BackingFd::File(Arc::clone(&file_source)),
                &rel_display,
                1,
                false,
                Some(slot),
                &decode_root,
                Some(file.stamp()),
                vec![ContainerStep::File(rel.to_owned())],
                Vec::new(),
                &rel_display,
            );
            match result {
                Ok(()) => continue,
                Err(error) if is_skippable_non_archive(&error) => {
                    // A decoy file with an archive extension contributes no archive pages.
                }
                Err(error) => return Err(error),
            }
        }
        if is_page(expander.stills, rel) {
            let page_index = expander.nested_pages.len() as u64;
            let name = rel
                .file_name()
                .expect("scanned file has a name")
                .to_string_lossy()
                .into_owned();
            let stamp = file.stamp();
            expander.pages.push(Page {
                member: page_index,
                name,
                locator: OccurrenceLocator {
                    selector: PageSelector::File(rel.to_owned()),
                    evidence: PageEvidence::File(stamp),
                },
                spoolable: false,
            });
            expander.nested_pages.push(NestedPage {
                source: NestedPageSource::FolderFile { slot },
                decode_root: RootLocator {
                    path: snapshot.root().path.join(rel),
                    stamp,
                },
                decode_member: None,
                size: stamp.size,
            });
        }
    }

    let nested = Arc::new(NestedBook {
        book_root: snapshot.root().clone(),
        solid: SolidSpool::nested(
            Arc::clone(&spool),
            Arc::clone(&budget),
            options.solid_spool_bytes,
        ),
        spool,
        budget,
        root_backing: RootBacking::Folder(snapshot),
        containers: expander.containers,
        pages: expander.nested_pages,
    });
    Ok((nested, expander.pages))
}

/// Opens an outer archive file whose listing includes nested archives.
pub(super) fn open_archive_file(
    root: RootLocator,
    source: Arc<FileSource>,
    archives: &mut Registry,
    stills: &Registry,
    options: &BookOptions,
) -> Result<(Arc<NestedBook>, Vec<Page>), BookError> {
    let budget = Arc::new(AncestryBudget::new(options.nested));
    budget.check_depth(0)?;
    let spool = Spool::new(options.spool_root.clone());
    let mut expander = Expander {
        archives,
        stills,
        exclusions: &options.folder.exclusions,
        spool: Arc::clone(&spool),
        budget: Arc::clone(&budget),
        containers: Vec::new(),
        pages: Vec::new(),
        nested_pages: Vec::new(),
    };
    let name = root
        .path
        .file_name()
        .unwrap_or(root.path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let source_dyn: Arc<dyn LocalByteSource> = Arc::new(LocalFileRef(Arc::clone(&source)));
    expander.open_archive_source(
        source_dyn,
        #[cfg(unix)]
        BackingFd::File(Arc::clone(&source)),
        &name,
        0,
        false,
        None,
        &root,
        None,
        Vec::new(),
        Vec::new(),
        "",
    )?;
    zip::check_revision(&source, &root)?;
    if expander.pages.is_empty() {
        return Err(BookError::Empty);
    }
    let nested = Arc::new(NestedBook {
        book_root: root,
        solid: SolidSpool::nested(
            Arc::clone(&spool),
            Arc::clone(&budget),
            options.solid_spool_bytes,
        ),
        spool,
        budget,
        root_backing: RootBacking::File(source),
        containers: expander.containers,
        pages: expander.nested_pages,
    });
    Ok((nested, expander.pages))
}

/// Expands an already-indexed outer ZIP that discovered nested entries after its prefix.
pub(super) fn open_zip_index(
    root: RootLocator,
    promoted: zip::PromotedZip,
    stills: &Registry,
    cancelled: &Arc<AtomicBool>,
) -> Result<(Arc<NestedBook>, Vec<Page>), BookError> {
    let zip::PromotedZip {
        source,
        index,
        policy,
        mut archives,
        nested: limits,
        spool_root,
        solid_spool_bytes,
    } = promoted;
    let budget = Arc::new(AncestryBudget::new(limits));
    budget.check_depth(0)?;
    let spool = Spool::new(spool_root);
    let exclusions = super::FolderOptions::default().exclusions;
    let mut expander = Expander {
        archives: &mut archives,
        stills,
        exclusions: &exclusions,
        spool: Arc::clone(&spool),
        budget: Arc::clone(&budget),
        containers: Vec::new(),
        pages: Vec::new(),
        nested_pages: Vec::new(),
    };
    let promoting = Arc::new(ZipPromotionSource {
        source: LocalFileRef(Arc::clone(&source)),
        cancelled: Arc::clone(cancelled),
        expanding: AtomicBool::new(true),
    });
    let expanded = expander.expand_zip(
        Arc::clone(&promoting) as Arc<dyn LocalByteSource>,
        Arc::new(index),
        policy,
        0,
        false,
        None,
        &root,
        None,
        Vec::new(),
        Vec::new(),
        "",
    );
    promoting.expanding.store(false, Ordering::Release);
    super::decode::check_cancel(cancelled)?;
    expanded?;
    zip::check_revision(&source, &root)?;
    if expander.pages.is_empty() {
        return Err(BookError::Empty);
    }
    let nested = Arc::new(NestedBook {
        book_root: root,
        solid: SolidSpool::nested(Arc::clone(&spool), Arc::clone(&budget), solid_spool_bytes),
        spool,
        budget,
        root_backing: RootBacking::File(source),
        containers: expander.containers,
        pages: expander.nested_pages,
    });
    Ok((nested, expander.pages))
}

/// A pre-listed file entry from an outer provider session.
pub(super) struct ListedEntry {
    pub(super) token: u64,
    pub(super) raw_name: Arc<[u8]>,
    pub(super) duplicate: u32,
    pub(super) name: String,
    pub(super) size: Option<u64>,
    pub(super) spoolable: bool,
}

/// Expands an already-listed outer provider session that contains nested archives.
#[expect(
    clippy::too_many_arguments,
    reason = "outer provider expansion context"
)]
pub(super) fn open_provider_listed(
    root: RootLocator,
    source: Arc<FileSource>,
    session: Box<dyn Session>,
    provider: Arc<str>,
    meter: &super::AttemptMeter,
    examined_entries: u64,
    listed: Vec<ListedEntry>,
    archives: &mut Registry,
    stills: &Registry,
    options: &BookOptions,
) -> Result<(Arc<NestedBook>, Vec<Page>), BookError> {
    let budget = Arc::new(AncestryBudget::new(options.nested));
    budget.check_depth(0)?;
    budget.charge_entries(examined_entries)?;
    meter.attach(&budget)?;
    let spool = Spool::new(options.spool_root.clone());
    let mut expander = Expander {
        archives,
        stills,
        exclusions: &options.folder.exclusions,
        spool: Arc::clone(&spool),
        budget: Arc::clone(&budget),
        containers: Vec::new(),
        pages: Vec::new(),
        nested_pages: Vec::new(),
    };
    expander.expand_provider_listed(
        session,
        provider,
        listed,
        Some(meter.budget_hit()),
        Some(ProviderZipFallback {
            source: Arc::clone(&source),
            index: OnceLock::new(),
        }),
        0,
        None,
        &root,
        None,
        Vec::new(),
        Vec::new(),
        "",
    )?;
    if source.current_stamp()? != root.stamp {
        return Err(BookError::Changed);
    }
    if expander.pages.is_empty() {
        return Err(BookError::Empty);
    }
    let nested = Arc::new(NestedBook {
        book_root: root,
        solid: SolidSpool::nested(
            Arc::clone(&spool),
            Arc::clone(&budget),
            options.solid_spool_bytes,
        ),
        spool,
        budget,
        root_backing: RootBacking::File(source),
        containers: expander.containers,
        pages: expander.nested_pages,
    });
    Ok((nested, expander.pages))
}

#[cfg(unix)]
#[derive(Clone)]
enum BackingFd {
    None,
    File(Arc<FileSource>),
    Spooled(SpooledFile),
}

enum OpenedArchive {
    Zip {
        index: Arc<ZipIndex>,
        policy: NamePolicy,
    },
    Provider {
        session: Box<dyn Session>,
        provider: Arc<str>,
    },
}

struct Expander<'a> {
    archives: &'a mut Registry,
    stills: &'a Registry,
    exclusions: &'a RegexSet,
    spool: Arc<Spool>,
    budget: Arc<AncestryBudget>,
    containers: Vec<Container>,
    pages: Vec<Page>,
    nested_pages: Vec<NestedPage>,
}

impl Expander<'_> {
    #[expect(clippy::too_many_arguments, reason = "recursive container context")]
    fn open_archive_source(
        &mut self,
        source: Arc<dyn LocalByteSource>,
        #[cfg(unix)] backing_fd: BackingFd,
        name_hint: &str,
        depth: u32,
        from_spool: bool,
        folder_slot: Option<usize>,
        decode_root: &RootLocator,
        outer_archive_stamp: Option<FileStamp>,
        container_steps: Vec<ContainerStep>,
        decode_steps: Vec<DecodeMember>,
        label_prefix: &str,
    ) -> Result<(), BookError> {
        self.budget.check_depth(depth)?;
        let zip_names = self.archives.zip_names;
        let zip_indexing = self.archives.zip_indexing.clone().unwrap_or_default();
        let budget_hit: Arc<Mutex<Option<BudgetLimit>>> = Arc::new(Mutex::new(None));
        let budget = Arc::clone(&self.budget);
        let source_for_open = Arc::clone(&source);
        let hit_for_open = Arc::clone(&budget_hit);
        let opened = self.archives.open_using(
            Some(name_hint),
            || {
                Box::new(BudgetApiSource {
                    inner: Arc::clone(&source_for_open),
                    #[cfg(unix)]
                    backing_fd: backing_fd.clone(),
                    budget: Arc::clone(&budget),
                    budget_hit: Arc::clone(&hit_for_open),
                    counts_as_compressed: !from_spool,
                })
            },
            |candidate, _, provider, provider_source| {
                if let Some(policy) = zip_names
                    && candidate.id == ZipProvider::ID
                    && candidate.executor == Executor::Builtin
                {
                    let metered =
                        BudgetSource::new(Arc::clone(&source_for_open), Arc::clone(&budget), false);
                    let index = ZipIndex::open_paged(
                        &metered,
                        zip_indexing.budget,
                        &zip_indexing.spill_dir,
                    )
                    .map_err(from_zip_error)
                    .map_err(|error| match error {
                        BookError::Zip(ZipError::NotZip) => {
                            OpenAttempt::Provider(ProviderError::Unsupported)
                        }
                        other => OpenAttempt::Terminal(other),
                    })?;
                    return Ok(OpenedArchive::Zip {
                        index: Arc::new(index),
                        policy,
                    });
                }
                let identity: Arc<str> =
                    format!("{}@{}", provider.info().id, provider.info().version).into();
                let session = provider.open(provider_source).map_err(|error| {
                    if let Some(limit) = hit_for_open.lock().expect("budget hit lock").take() {
                        OpenAttempt::Terminal(BookError::LimitExceeded(limit))
                    } else {
                        OpenAttempt::Provider(error)
                    }
                })?;
                Ok(OpenedArchive::Provider {
                    session,
                    provider: identity,
                })
            },
        );
        let (_, opened) = opened.map_err(|error| {
            if let Some(limit) = budget_hit.lock().expect("budget hit lock").take() {
                BookError::LimitExceeded(limit)
            } else {
                error
            }
        })?;
        match opened {
            OpenedArchive::Zip { index, policy } => self.expand_zip(
                source,
                index,
                policy,
                depth,
                from_spool,
                folder_slot,
                decode_root,
                outer_archive_stamp,
                container_steps,
                decode_steps,
                label_prefix,
            ),
            OpenedArchive::Provider { session, provider } => self.expand_provider(
                session,
                provider,
                Some(budget_hit),
                depth,
                folder_slot,
                decode_root,
                outer_archive_stamp,
                container_steps,
                decode_steps,
                label_prefix,
            ),
        }
    }

    #[expect(clippy::too_many_arguments, reason = "recursive ZIP container context")]
    fn expand_zip(
        &mut self,
        source: Arc<dyn LocalByteSource>,
        index: Arc<ZipIndex>,
        policy: NamePolicy,
        depth: u32,
        from_spool: bool,
        folder_slot: Option<usize>,
        decode_root: &RootLocator,
        outer_archive_stamp: Option<FileStamp>,
        container_steps: Vec<ContainerStep>,
        decode_steps: Vec<DecodeMember>,
        label_prefix: &str,
    ) -> Result<(), BookError> {
        self.budget.charge_entries(index.len() as u64)?;
        let encoding = policy.resolve_index(&index);
        let container_id = self.containers.len();
        self.containers.push(Container::Zip {
            source: Arc::clone(&source),
            index: Arc::clone(&index),
            from_spool,
            folder_slot,
        });
        let meta_source = BudgetSource::new(Arc::clone(&source), Arc::clone(&self.budget), false);
        let mut duplicates = HashMap::<Arc<[u8]>, u32>::new();
        for entry in index.iter() {
            let raw_name: Arc<[u8]> = Arc::from(entry.entry.name);
            let count = duplicates.entry(Arc::clone(&raw_name)).or_default();
            let duplicate = *count;
            *count += 1;
            if entry.is_directory(encoding) {
                continue;
            }
            let member_label = zip_entry_label(entry, encoding);
            if is_excluded(self.exclusions, &member_label) {
                continue;
            }
            let full_label = join_label(label_prefix, &member_label);
            if is_archive_name(self.archives, self.exclusions, &member_label) {
                self.budget.check_depth(depth + 1)?;
                let location = index
                    .locate_member(&meta_source, entry.ordinal)
                    .map_err(from_zip_error)?;
                #[cfg(unix)]
                let child_fd;
                let (child_source, child_from_spool) = match location.method {
                    Method::Stored => {
                        let window = Window::new(
                            Arc::clone(&source),
                            location.data_offset,
                            location.compressed_size,
                        )?;
                        #[cfg(unix)]
                        {
                            child_fd = BackingFd::None;
                        }
                        (Arc::new(window) as Arc<dyn LocalByteSource>, from_spool)
                    }
                    Method::Deflate => {
                        let comp_source = BudgetSource::new(
                            Arc::clone(&source),
                            Arc::clone(&self.budget),
                            !from_spool,
                        );
                        let mut reader = index
                            .open_member(&comp_source, entry.ordinal)
                            .map_err(from_zip_error)?;
                        let spooled = self
                            .spool
                            .spool_reader(&mut reader, &self.budget)
                            .map_err(map_spool_zip_error)?;
                        #[cfg(unix)]
                        {
                            child_fd = BackingFd::Spooled(spooled.clone());
                        }
                        (Arc::new(spooled) as Arc<dyn LocalByteSource>, true)
                    }
                };
                let mut child_steps = container_steps.clone();
                child_steps.push(ContainerStep::Member {
                    raw_name,
                    duplicate,
                });
                let mut child_decode = decode_steps.clone();
                child_decode.push(DecodeMember::ZipSlot(entry.ordinal as u64));
                match self.open_archive_source(
                    child_source,
                    #[cfg(unix)]
                    child_fd,
                    &member_label,
                    depth + 1,
                    child_from_spool,
                    folder_slot,
                    decode_root,
                    outer_archive_stamp,
                    child_steps,
                    child_decode,
                    &full_label,
                ) {
                    Ok(()) => {}
                    Err(error) if is_skippable_non_archive(&error) => {}
                    Err(error) => return Err(error),
                }
            } else if super::archive_page(self.stills, self.exclusions, &member_label) {
                let page_index = self.nested_pages.len() as u64;
                let (selector, evidence) = make_locator(
                    &container_steps,
                    raw_name,
                    duplicate,
                    outer_archive_stamp,
                    Some(entry.entry.uncompressed_size),
                );
                let decode_member =
                    make_decode_member(&decode_steps, DecodeMember::ZipSlot(entry.ordinal as u64));
                self.pages.push(Page {
                    member: page_index,
                    name: full_label,
                    locator: OccurrenceLocator { selector, evidence },
                    spoolable: false,
                });
                self.nested_pages.push(NestedPage {
                    source: NestedPageSource::ZipMember {
                        container: container_id,
                        slot: entry.ordinal,
                    },
                    decode_root: decode_root.clone(),
                    decode_member: Some(decode_member),
                    size: entry.entry.uncompressed_size,
                });
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "recursive provider container context"
    )]
    fn expand_provider(
        &mut self,
        mut session: Box<dyn Session>,
        provider: Arc<str>,
        budget_hit: Option<Arc<Mutex<Option<BudgetLimit>>>>,
        depth: u32,
        folder_slot: Option<usize>,
        decode_root: &RootLocator,
        outer_archive_stamp: Option<FileStamp>,
        container_steps: Vec<ContainerStep>,
        decode_steps: Vec<DecodeMember>,
        label_prefix: &str,
    ) -> Result<(), BookError> {
        let mut cursor = 0;
        let mut names = 0;
        let mut duplicates = HashMap::<Arc<[u8]>, u32>::new();
        let mut listed = Vec::new();
        loop {
            let batch = session
                .list(cursor, LIST_BATCH)
                .map_err(|error| recover_budget_hit(&budget_hit, error))?
                .checked(cursor, LIST_BATCH)?;
            self.budget.charge_entries(batch.entries.len() as u64)?;
            if batch.entries.is_empty() && batch.next.is_some() {
                return Err(ProviderError::OutputRejected(
                    "empty archive listing batch with a successor".into(),
                )
                .into());
            }
            for entry in batch.entries {
                names += entry.raw_name.len();
                if names > NAME_BYTES {
                    return Err(ProviderError::LimitExceeded(Limit::Memory).into());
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
                let name = encoding
                    .decode_without_bom_handling(&raw_name)
                    .0
                    .trim_end()
                    .to_owned();
                names += name.len();
                if names > NAME_BYTES {
                    return Err(ProviderError::LimitExceeded(Limit::Memory).into());
                }
                if is_excluded(self.exclusions, &name) {
                    continue;
                }
                listed.push(ListedEntry {
                    token: entry.token,
                    raw_name,
                    duplicate,
                    name,
                    size: entry.size,
                    spoolable: solid_spool::spoolable(entry.access),
                });
            }
            let Some(next) = batch.next else {
                break;
            };
            cursor = next;
        }
        self.expand_provider_listed(
            session,
            provider,
            listed,
            budget_hit,
            None,
            depth,
            folder_slot,
            decode_root,
            outer_archive_stamp,
            container_steps,
            decode_steps,
            label_prefix,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "recursive provider entry expansion"
    )]
    fn expand_provider_listed(
        &mut self,
        session: Box<dyn Session>,
        provider: Arc<str>,
        listed: Vec<ListedEntry>,
        budget_hit: Option<Arc<Mutex<Option<BudgetLimit>>>>,
        fallback: Option<ProviderZipFallback>,
        depth: u32,
        folder_slot: Option<usize>,
        decode_root: &RootLocator,
        outer_archive_stamp: Option<FileStamp>,
        container_steps: Vec<ContainerStep>,
        decode_steps: Vec<DecodeMember>,
        label_prefix: &str,
    ) -> Result<(), BookError> {
        let shared_session = Arc::new(Mutex::new(session));
        let container_id = self.containers.len();
        self.containers.push(Container::Provider {
            session: Arc::clone(&shared_session),
            budget_hit: budget_hit.clone(),
            fallback,
            folder_slot,
        });

        for ListedEntry {
            token,
            raw_name,
            duplicate,
            name,
            size,
            spoolable,
        } in listed
        {
            let full_label = join_label(label_prefix, &name);
            if is_archive_name(self.archives, self.exclusions, &name) {
                self.budget.check_depth(depth + 1)?;
                let rem_exp = self.budget.remaining_expanded_bytes();
                let rem_spool = self.budget.remaining_spool_bytes();
                let budget_cap = rem_spool.min(rem_exp);
                let cap_u64 = match size {
                    Some(declared) => {
                        if declared > rem_exp {
                            return Err(BookError::LimitExceeded(BudgetLimit::ExpandedBytes {
                                bytes: self.budget.usage().expanded_bytes.saturating_add(declared),
                                limit: self.budget.limits().max_expanded_bytes,
                            }));
                        }
                        if declared > rem_spool {
                            return Err(BookError::LimitExceeded(BudgetLimit::SpoolBytes {
                                bytes: self.budget.usage().spool_bytes.saturating_add(declared),
                                limit: self.budget.limits().max_spool_bytes,
                            }));
                        }
                        declared.min(budget_cap)
                    }
                    None => budget_cap,
                };
                let cap = u32::try_from(cap_u64).unwrap_or(u32::MAX);
                let bytes = match shared_session
                    .lock()
                    .expect("provider session lock")
                    .read_member(token, cap)
                {
                    Ok(bytes) => bytes,
                    Err(ProviderError::Unsupported) => {
                        let Container::Provider {
                            fallback: Some(fallback),
                            ..
                        } = &self.containers[container_id]
                        else {
                            return Err(ProviderError::Unsupported.into());
                        };
                        fallback.read(&self.budget, &raw_name, cap, &AtomicBool::new(false))?
                    }
                    Err(ProviderError::LimitExceeded(Limit::OutputBytes)) => {
                        if size.is_some_and(|declared| declared <= budget_cap) {
                            return Err(ProviderError::OutputRejected(
                                "archive member exceeded declared size".into(),
                            )
                            .into());
                        }
                        return Err(BookError::LimitExceeded(if rem_spool <= rem_exp {
                            BudgetLimit::SpoolBytes {
                                bytes: self.budget.limits().max_spool_bytes.saturating_add(1),
                                limit: self.budget.limits().max_spool_bytes,
                            }
                        } else {
                            BudgetLimit::ExpandedBytes {
                                bytes: self.budget.limits().max_expanded_bytes.saturating_add(1),
                                limit: self.budget.limits().max_expanded_bytes,
                            }
                        }));
                    }
                    Err(error) => return Err(recover_budget_hit(&budget_hit, error)),
                };
                if bytes.len() as u64 > cap_u64 {
                    return Err(ProviderError::OutputRejected(
                        "archive member exceeded declared size".into(),
                    )
                    .into());
                }
                // Never credit provider-declared `packed_size` into `compressed_bytes`;
                // physical compressed input is measured strictly from host source reads.
                let spooled = self
                    .spool
                    .spool_reader(&mut bytes.as_slice(), &self.budget)?;
                #[cfg(unix)]
                let child_fd = BackingFd::Spooled(spooled.clone());
                let child_source: Arc<dyn LocalByteSource> = Arc::new(spooled);
                let mut child_steps = container_steps.clone();
                child_steps.push(ContainerStep::Member {
                    raw_name: Arc::clone(&raw_name),
                    duplicate,
                });
                let mut child_decode = decode_steps.clone();
                child_decode.push(DecodeMember::Provider {
                    provider: Arc::clone(&provider),
                    occurrence: PageSelector::Member {
                        raw_name,
                        duplicate,
                    },
                });
                match self.open_archive_source(
                    child_source,
                    #[cfg(unix)]
                    child_fd,
                    &name,
                    depth + 1,
                    true,
                    folder_slot,
                    decode_root,
                    outer_archive_stamp,
                    child_steps,
                    child_decode,
                    &full_label,
                ) {
                    Ok(()) => {}
                    Err(error) if is_skippable_non_archive(&error) => {}
                    Err(error) => return Err(error),
                }
            } else if super::archive_page(self.stills, self.exclusions, &name) {
                let page_index = self.nested_pages.len() as u64;
                let leaf_selector = PageSelector::Member {
                    raw_name: Arc::clone(&raw_name),
                    duplicate,
                };
                let (selector, evidence) = make_locator(
                    &container_steps,
                    Arc::clone(&raw_name),
                    duplicate,
                    outer_archive_stamp,
                    size,
                );
                let decode_member = make_decode_member(
                    &decode_steps,
                    DecodeMember::Provider {
                        provider: Arc::clone(&provider),
                        occurrence: leaf_selector,
                    },
                );
                self.pages.push(Page {
                    member: page_index,
                    name: full_label,
                    locator: OccurrenceLocator { selector, evidence },
                    spoolable: false,
                });
                self.nested_pages.push(NestedPage {
                    source: NestedPageSource::ProviderMember {
                        container: container_id,
                        token,
                        raw_name,
                        declared_size: size,
                        spoolable,
                    },
                    decode_root: decode_root.clone(),
                    decode_member: Some(decode_member),
                    size: size.unwrap_or(u64::from(super::MEMBER_BYTES)),
                });
            }
        }
        Ok(())
    }
}

pub(super) fn recover_budget_hit(
    budget_hit: &Option<Arc<Mutex<Option<BudgetLimit>>>>,
    error: ProviderError,
) -> BookError {
    if let Some(hit) = budget_hit
        && let Some(limit) = hit.lock().expect("budget hit lock").take()
    {
        return BookError::LimitExceeded(limit);
    }
    BookError::from(error)
}

fn is_skippable_non_archive(error: &BookError) -> bool {
    matches!(
        error,
        BookError::Open(
            OpenFailure::NoCandidate
                | OpenFailure::Provider {
                    error: ProviderError::Unsupported,
                    ..
                }
        ) | BookError::Provider(ProviderError::Unsupported)
            | BookError::Zip(ZipError::NotZip)
    )
}

fn is_excluded(exclusions: &RegexSet, name: &str) -> bool {
    name.split(['/', '\\'])
        .any(|part| exclusions.is_match(part))
}

fn join_label(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

fn make_locator(
    container_steps: &[ContainerStep],
    raw_name: Arc<[u8]>,
    duplicate: u32,
    outer_archive_stamp: Option<FileStamp>,
    size: Option<u64>,
) -> (PageSelector, PageEvidence) {
    if container_steps.is_empty() {
        (
            PageSelector::Member {
                raw_name,
                duplicate,
            },
            PageEvidence::Member { size, digest: None },
        )
    } else {
        (
            PageSelector::Nested {
                containers: Arc::from(container_steps),
                raw_name,
                duplicate,
            },
            PageEvidence::NestedMember {
                archive: outer_archive_stamp,
                size,
                digest: None,
            },
        )
    }
}

fn make_decode_member(prefix: &[DecodeMember], leaf: DecodeMember) -> DecodeMember {
    if prefix.is_empty() {
        leaf
    } else {
        let mut chain = Vec::with_capacity(prefix.len() + 1);
        chain.extend_from_slice(prefix);
        chain.push(leaf);
        DecodeMember::Nested(Arc::from(chain))
    }
}

fn zip_entry_label(entry: lt_provider_zip::EntryView<'_>, encoding: NameEncoding) -> String {
    lt_provider_zip::decode_name(entry.entry.name, entry.name_is_utf8(), encoding)
        .trim_end()
        .to_owned()
}

/// Adapts an `Arc<FileSource>` (from `lt-format-host`) to `lt_source::ByteSource`.
struct LocalFileRef(Arc<FileSource>);

impl LocalByteSource for LocalFileRef {
    fn len(&self) -> Option<u64> {
        ApiByteSource::len(&*self.0)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.0.local().read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        self.0.seek_class()
    }
}

/// The indexed outer ZIP can become the long-lived backing of the expanded
/// book. Its cancellation flag applies only during listing expansion.
struct ZipPromotionSource {
    source: LocalFileRef,
    cancelled: Arc<AtomicBool>,
    expanding: AtomicBool,
}

impl LocalByteSource for ZipPromotionSource {
    fn len(&self) -> Option<u64> {
        self.source.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if self.expanding.load(Ordering::Acquire) && self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other(lt_source::Cancelled));
        }
        self.source.read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        self.source.seek_class()
    }
}

/// Provider-facing `lt_format_api::ByteSource` over any `lt_source::ByteSource`,
/// charging reads to the shared [`AncestryBudget`] and preserving the exact
/// [`BudgetLimit`] when exhausted.
struct BudgetApiSource {
    inner: Arc<dyn LocalByteSource>,
    #[cfg(unix)]
    backing_fd: BackingFd,
    budget: Arc<AncestryBudget>,
    budget_hit: Arc<Mutex<Option<BudgetLimit>>>,
    counts_as_compressed: bool,
}

impl ApiByteSource for BudgetApiSource {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if buf.len() > MAX_READ_BYTES as usize {
            return Err(ReadError::TooLarge);
        }
        let mut filled = 0;
        while filled < buf.len() {
            let position = offset
                .checked_add(filled as u64)
                .ok_or_else(|| ReadError::Io("source offset overflow".into()))?;
            match self.inner.read_at(position, &mut buf[filled..]) {
                Ok(0) => break,
                Ok(count) => {
                    let bytes = count as u64;
                    if let Err(limit) = self.budget.charge_read(bytes) {
                        *self.budget_hit.lock().expect("budget hit lock") = Some(limit);
                        return Err(ReadError::BudgetExhausted);
                    }
                    if self.counts_as_compressed {
                        self.budget.record_compressed(bytes);
                    }
                    filled += count;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    if let Some(limit) = extract_budget_limit(&error) {
                        *self.budget_hit.lock().expect("budget hit lock") = Some(limit);
                        return Err(ReadError::BudgetExhausted);
                    }
                    return Err(ReadError::Io(error.to_string()));
                }
            }
        }
        Ok(filled)
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        match &self.backing_fd {
            BackingFd::None => None,
            BackingFd::File(file) => ApiByteSource::descriptor(&**file),
            BackingFd::Spooled(spooled) => Some(spooled.descriptor()),
        }
    }
}

/// Reads a single leaf member out of a ZIP container while enforcing the shared
/// ancestry budget and cancellation flag.
pub(super) fn read_zip_member(
    book: &NestedBook,
    container_id: usize,
    slot: usize,
    size: u64,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<Arc<[u8]>, BookError> {
    let Container::Zip {
        source,
        index,
        from_spool,
        ..
    } = &book.containers[container_id]
    else {
        unreachable!("zip member points to a ZIP container");
    };
    let entry = index
        .get(slot)
        .ok_or_else(|| ProviderError::OutputRejected("unknown ZIP member".into()))?;
    let deflated = entry.entry.method == 8;
    let guarded = GuardedBudgetSource {
        inner: source.as_ref(),
        budget: &book.budget,
        cancelled,
        counts_as_compressed: deflated && !*from_spool,
    };
    let mut reader = index.open_member(&guarded, slot).map_err(from_zip_error)?;
    let len = usize::try_from(size).expect("member size is bounded");
    let mut bytes = vec![0_u8; len];
    let mut offset = 0;
    while offset < len {
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ProviderError::Cancelled.into());
        }
        let end = (offset + super::decode::ARCHIVE_CHUNK).min(len);
        let n = reader
            .read(&mut bytes[offset..end])
            .map_err(|error| from_zip_error(ZipError::from_member_io(error)))?;
        if n == 0 {
            return Err(
                ZipError::Corrupt("member is shorter than its directory entry says").into(),
            );
        }
        if deflated {
            book.budget.charge_expanded(n as u64)?;
        }
        offset += n;
    }
    reader
        .read(&mut [0])
        .map_err(|error| from_zip_error(ZipError::from_member_io(error)))?;
    Ok(Arc::from(bytes))
}

struct GuardedBudgetSource<'a> {
    inner: &'a dyn LocalByteSource,
    budget: &'a AncestryBudget,
    cancelled: &'a std::sync::atomic::AtomicBool,
    counts_as_compressed: bool,
}

impl LocalByteSource for GuardedBudgetSource<'_> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(io::Error::other(lt_source::Cancelled));
        }
        let count = self.inner.read_at(offset, buf)?;
        if count > 0 {
            let bytes = count as u64;
            self.budget.charge_read(bytes).map_err(io::Error::other)?;
            if self.counts_as_compressed {
                self.budget.record_compressed(bytes);
            }
        }
        Ok(count)
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}
