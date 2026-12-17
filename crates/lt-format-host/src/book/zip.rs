use std::{
    borrow::Cow,
    ffi::OsStr,
    mem::size_of,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::*;
use crate::source::Medium;
use lt_provider_zip::{
    DEFAULT_INDEX_BUDGET, Encoding, EntryView, NameEncoding, NameKey, NamePolicy, ZipError,
    ZipIndex, decode_name, locate_directory, seek_by_name,
};
use lt_source::{Cached, SpanCache};

const FIRST_ROWS: usize = 100;

/// The first rows may take a quarter of the budget: the full listing is
/// built beside them and keeps the rest.
const PREVIEW_SHARE: usize = 4;

/// Built-in ZIP discovery and filename policy.
#[derive(Clone, Debug)]
pub struct ZipOptions {
    /// Whether ZIP dispatch is enabled.
    pub enabled: bool,
    /// File extensions that open as ZIP books, with or without a leading dot.
    pub extensions: Vec<String>,
    /// Name policy for the central directory.
    pub names: NamePolicy,
    /// Where the archive's bytes come from, when not straight from the file.
    pub medium: Option<Medium>,
    /// Cumulative budgets enforced when nested archives are present.
    pub nested: NestedArchiveLimits,
    /// Resident bytes for the directory index and its page order. A directory
    /// that does not fit is spilled to a private temporary file and read back
    /// through a bounded page cache.
    pub index_budget: usize,
    /// Where spilled directories and name orders are written. It should be
    /// disk-backed, such as the application's cache directory: the files are
    /// about as large as the central directory, and on tmpfs they occupy
    /// memory however little of them is mapped. Defaults to the system
    /// temporary directory.
    pub spill_dir: PathBuf,
}

/// The resident budget and spill directory of a ZIP book's index.
#[derive(Clone, Debug)]
pub(crate) struct ZipIndexing {
    pub budget: usize,
    pub spill_dir: PathBuf,
}

impl Default for ZipIndexing {
    fn default() -> Self {
        let options = ZipOptions::default();
        Self {
            budget: options.index_budget,
            spill_dir: options.spill_dir,
        }
    }
}

impl Default for ZipOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            extensions: vec!["zip".into(), "cbz".into()],
            names: NamePolicy::Auto {
                fallback: Encoding::for_label(b"windows-1252").expect("Windows-1252 is supported"),
            },
            medium: None,
            nested: NestedArchiveLimits::DEFAULT,
            index_budget: DEFAULT_INDEX_BUDGET,
            spill_dir: std::env::temp_dir(),
        }
    }
}

impl ZipOptions {
    /// Whether this path should be dispatched to the built-in ZIP reader.
    #[must_use]
    pub fn matches(&self, path: &Path) -> bool {
        self.enabled
            && path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
                self.extensions
                    .iter()
                    .any(|candidate| ext.eq_ignore_ascii_case(candidate.trim_start_matches('.')))
            })
    }
}

pub(super) struct ZipBook {
    source: Arc<crate::source::FileSource>,
    index: Arc<ZipIndex>,
    policy: NamePolicy,
    encoding: NameEncoding,
    complete: bool,
    medium: Option<Medium>,
    nested: NestedArchiveLimits,
    spool_root: Option<PathBuf>,
    solid_spool_bytes: u64,
    archives: Registry,
    /// Resident bytes for the index and the page order together.
    budget: usize,
    spill_dir: PathBuf,
    /// What opening fetched from a source where reads cost round trips, kept
    /// until the listing is finished so the directory is not fetched twice.
    cache: SpanCache,
}

pub(super) enum ZipOpen {
    Flat(Box<ZipBook>),
    HasNested,
}

pub(super) struct ZipOpenConfig {
    pub(super) policy: NamePolicy,
    pub(super) medium: Option<Medium>,
    pub(super) indexing: ZipIndexing,
    pub(super) nested: NestedArchiveLimits,
    pub(super) spool_root: Option<PathBuf>,
    pub(super) solid_spool_bytes: u64,
    pub(super) archives: Registry,
}

pub(super) struct PromotedZip {
    pub(super) source: Arc<crate::source::FileSource>,
    pub(super) index: ZipIndex,
    pub(super) policy: NamePolicy,
    pub(super) archives: Registry,
    pub(super) nested: NestedArchiveLimits,
    pub(super) spool_root: Option<PathBuf>,
    pub(super) solid_spool_bytes: u64,
}

pub(super) enum FinishOutcome {
    Unchanged,
    Order(PageOrder),
    Promoted(Box<PromotedZip>),
}

impl ZipBook {
    pub(super) fn open(
        root: &RootLocator,
        source: Arc<crate::source::FileSource>,
        config: ZipOpenConfig,
        stills: &Registry,
    ) -> Result<ZipOpen, BookError> {
        let ZipOpenConfig {
            policy,
            medium,
            indexing,
            nested,
            spool_root,
            solid_spool_bytes,
            archives,
        } = config;
        let archive_extensions = archives.archive_extensions();
        let exclusions = &FolderOptions::default().exclusions;
        let mut encoding = policy.resolve([]);
        let mut pending_fallback = match policy {
            NamePolicy::Auto { fallback } => Some(NameEncoding::Legacy(fallback)),
            _ => None,
        };
        let mut has_page = false;
        let mut has_legacy_page = false;
        let mut has_archive = false;
        let mut has_legacy_archive = false;
        let cache = SpanCache::new();
        let cached = Cached::new(source.local(), &cache);
        let reads = reads(&source, &cached);
        let ZipIndexing { budget, spill_dir } = indexing;
        let preview = budget / PREVIEW_SHARE;
        let prefix = ZipIndex::open_prefix_until(reads, preview, FIRST_ROWS, |entry| {
            // A later invalid name can change how any preceding unflagged row is filtered.
            if let Some(fallback) = pending_fallback {
                has_legacy_page = has_legacy_page || is_page(stills, exclusions, entry, fallback);
                has_legacy_archive = has_legacy_archive
                    || is_nested_archive(&archive_extensions, exclusions, entry, fallback);
                if policy.resolve([(entry.name_is_utf8(), entry.entry.name)]) == fallback {
                    encoding = fallback;
                    pending_fallback = None;
                    has_page = has_legacy_page;
                    has_archive = has_legacy_archive;
                }
            }
            has_page = has_page || is_page(stills, exclusions, entry, encoding);
            has_archive =
                has_archive || is_nested_archive(&archive_extensions, exclusions, entry, encoding);
            has_page || has_archive
        });
        check_revision(&source, root)?;
        let (index, complete) = match prefix {
            Ok(prefix) => prefix,
            // No page within the first rows' share: read the whole directory
            // now, spilled if it must be, and judge it whole.
            Err(ZipError::LimitExceeded(_)) => {
                let full = index_budget(reads, budget).and_then(|limit| {
                    ZipIndex::open_paged(reads, limit, &spill_dir).map_err(BookError::from)
                });
                check_revision(&source, root)?;
                let index = full?;
                encoding = policy.resolve_index(&index);
                has_page = index
                    .iter()
                    .any(|entry| is_page(stills, exclusions, entry, encoding));
                (index, true)
            }
            Err(error) => return Err(error.into()),
        };
        if complete {
            has_archive = index
                .iter()
                .any(|entry| is_nested_archive(&archive_extensions, exclusions, entry, encoding));
        }
        if has_archive {
            return Ok(ZipOpen::HasNested);
        }
        if complete {
            cache.clear();
        }
        if !has_page {
            return Err(BookError::Empty);
        }
        let book = Self {
            source,
            index: Arc::new(index),
            policy,
            encoding,
            complete,
            medium,
            nested,
            spool_root,
            solid_spool_bytes,
            archives,
            budget,
            spill_dir,
            cache,
        };
        Ok(ZipOpen::Flat(Box::new(book)))
    }

    pub(super) fn check_revision(&self, root: &RootLocator) -> Result<(), BookError> {
        check_revision(&self.source, root)
    }

    pub(super) fn finish(
        &mut self,
        root: &RootLocator,
        stills: &Registry,
        generation: PageGeneration,
        sorting: PageSort,
        prefix_order_bytes: usize,
        cancelled: &AtomicBool,
    ) -> Result<FinishOutcome, BookError> {
        let result = self.finish_listing(
            root,
            stills,
            generation,
            sorting,
            prefix_order_bytes,
            cancelled,
        );
        // Whatever happened, the first pass's bytes are not needed again.
        self.cache.clear();
        result
    }

    fn finish_listing(
        &mut self,
        root: &RootLocator,
        stills: &Registry,
        generation: PageGeneration,
        sorting: PageSort,
        prefix_order_bytes: usize,
        cancelled: &AtomicBool,
    ) -> Result<FinishOutcome, BookError> {
        if self.complete {
            return Ok(FinishOutcome::Unchanged);
        }
        decode::check_cancel(cancelled)?;
        self.check_revision(root)?;
        let retained = self.index.resident_bytes() + prefix_order_bytes;
        let budget = self
            .budget
            .checked_sub(retained)
            .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
        let cached = Cached::new(self.source.local(), &self.cache);
        let reads = decode::FlagSource {
            inner: reads(&self.source, &cached),
            cancelled,
        };
        let full = index_budget(&reads, budget).and_then(|limit| {
            ZipIndex::open_paged(&reads, limit, &self.spill_dir).map_err(BookError::from)
        });
        decode::check_cancel(cancelled)?;
        self.check_revision(root)?;
        let index = full?;
        let encoding = self.policy.resolve_index(&index);
        let exclusions = &FolderOptions::default().exclusions;
        let archive_extensions = self.archives.archive_extensions();
        if index
            .iter()
            .any(|entry| is_nested_archive(&archive_extensions, exclusions, entry, encoding))
        {
            return Ok(FinishOutcome::Promoted(Box::new(PromotedZip {
                source: Arc::clone(&self.source),
                index,
                policy: self.policy,
                archives: self.archives.archive_snapshot(),
                nested: self.nested,
                spool_root: self.spool_root.clone(),
                solid_spool_bytes: self.solid_spool_bytes,
            })));
        }
        let order = zip_order(
            &index,
            encoding,
            stills,
            generation,
            sorting,
            budget,
            &self.spill_dir,
        )?;
        self.check_revision(root)?;
        if order.is_empty() {
            return Err(BookError::Empty);
        }
        self.index = Arc::new(index);
        self.encoding = encoding;
        self.complete = true;
        Ok(FinishOutcome::Order(order))
    }

    pub(super) fn order(
        &self,
        stills: &Registry,
        generation: PageGeneration,
        sorting: PageSort,
    ) -> Result<PageOrder, BookError> {
        zip_order(
            &self.index,
            self.encoding,
            stills,
            generation,
            sorting,
            self.budget,
            &self.spill_dir,
        )
    }

    /// Reorders `order`, which holds every page of this index. A spilled
    /// index is sorted from its file in sequence. When that cannot run, for
    /// lack of room beside the current order or because the spill directory
    /// fails, the slots are compared in place through the page cache: the
    /// same order, reached with random reads instead of more memory or disk.
    pub(super) fn sort(
        &self,
        order: &mut PageOrder,
        sorting: PageSort,
        stills: &Registry,
        generation: PageGeneration,
    ) {
        if self.index.is_spilled()
            && !sorting.is_entry()
            && let Some(budget) = self.budget.checked_sub(order.resident_bytes())
            && let Ok(sorted) = zip_order(
                &self.index,
                self.encoding,
                stills,
                generation,
                sorting,
                budget,
                &self.spill_dir,
            )
        {
            *order = sorted;
            return;
        }
        order.reorder(|&a, &b| compare_slots(&self.index, self.encoding, sorting, a, b));
    }

    pub(super) fn bytes(&self) -> usize {
        self.index.resident_bytes()
    }

    pub(super) fn label(&self, slot: usize) -> Option<Cow<'_, str>> {
        label_at(&self.index, self.encoding, slot)
    }

    pub(super) fn labels(&self) -> PageLabels {
        PageLabels::Zip(Arc::clone(&self.index), self.encoding)
    }

    pub(super) fn locator(&self, slot: usize) -> Option<OccurrenceLocator> {
        self.pages().locator(slot)
    }

    /// The read capabilities of this index, without its mutable listing state.
    pub(super) fn pages(&self) -> ZipPages {
        ZipPages {
            source: Arc::clone(&self.source),
            index: Arc::clone(&self.index),
            encoding: self.encoding,
        }
    }

    pub(super) const fn is_complete(&self) -> bool {
        self.complete
    }

    pub(super) fn resolve(
        &self,
        root: &RootLocator,
        target: &PageLocator,
        generation: PageGeneration,
    ) -> Resolution<PageHandle> {
        let PageSelector::Member { raw_name, .. } = &target.occurrence.selector else {
            return Resolution::Missing;
        };
        let candidates = (0..self.index.len())
            .filter(|&slot| self.index.raw_name(slot) == Some(raw_name))
            .enumerate()
            .map(|(duplicate, slot)| {
                let entry = self.index.get(slot).expect("slot is within the index");
                (
                    handle(generation, slot),
                    occurrence(
                        Arc::clone(raw_name),
                        u32::try_from(duplicate).expect("ZIP index is bounded"),
                        entry,
                    ),
                )
            });
        target.resolve(root, candidates)
    }

    /// The page that is occurrence `duplicate` of `raw_name`. Before the
    /// listing is finished it is found by bounded windows of the directory
    /// (see [`seek_by_name`]), reading through the spans the opening kept;
    /// the windows join those spans until the listing is finished. Names are
    /// decoded as the listing so far decides, which a finished listing under
    /// `Auto` can still change. None for a name that is not a page.
    pub(super) fn seek_page(
        &self,
        root: &RootLocator,
        stills: &Registry,
        raw_name: &[u8],
        duplicate: u32,
    ) -> Result<Option<PageDecode>, BookError> {
        let exclusions = &FolderOptions::default().exclusions;
        if self.complete {
            let slot = (0..self.index.len())
                .filter(|&slot| self.index.raw_name(slot) == Some(raw_name))
                .nth(usize::try_from(duplicate).expect("a u32 fits a usize"));
            return Ok(slot
                .filter(|&slot| {
                    let entry = self.index.get(slot).expect("slot is within the index");
                    is_page(stills, exclusions, entry, self.encoding)
                })
                .map(|slot| self.page_decode(root, slot)));
        }
        self.check_revision(root)?;
        let cached = Cached::new(self.source.local(), &self.cache);
        let found = seek_by_name(reads(&self.source, &cached), raw_name, duplicate);
        self.check_revision(root)?;
        let Some(entry) = found? else {
            return Ok(None);
        };
        let encoding = match self.policy {
            NamePolicy::Auto { fallback }
                if !entry.name_is_utf8() && std::str::from_utf8(&entry.name).is_err() =>
            {
                NameEncoding::Legacy(fallback)
            }
            _ => self.encoding,
        };
        let label = label_of(&entry.name, entry.name_is_utf8(), encoding).into_owned();
        if entry.is_directory(encoding) || !archive_page(stills, exclusions, &label) {
            return Ok(None);
        }
        Ok(Some(PageDecode::zip_entry(
            root.clone(),
            label,
            Arc::clone(&self.source),
            entry,
            duplicate,
        )))
    }

    pub(super) fn page_decode(&self, root: &RootLocator, slot: usize) -> PageDecode {
        self.pages()
            .page_decode(root, slot)
            .expect("slot is within the index")
    }

    pub(super) fn policy(&self) -> NamePolicy {
        self.policy
    }

    pub(super) fn indexing(&self) -> ZipIndexing {
        ZipIndexing {
            budget: self.budget,
            spill_dir: self.spill_dir.clone(),
        }
    }

    pub(super) const fn medium(&self) -> Option<&Medium> {
        self.medium.as_ref()
    }

    pub(super) const fn nested(&self) -> NestedArchiveLimits {
        self.nested
    }

    pub(super) const fn solid_spool_bytes(&self) -> u64 {
        self.solid_spool_bytes
    }

    pub(super) fn spool_root(&self) -> Option<&Path> {
        self.spool_root.as_deref()
    }

    pub(super) fn archive_snapshot(&self) -> Registry {
        self.archives.archive_snapshot()
    }
}

/// What a full index may take of `budget`. The rest is kept for its page
/// order, one four-byte slot per entry at most, so a resident index always
/// leaves room for its order and a directory that would not spills instead.
/// The reservation stops at half the budget; past it a spilled index's order
/// is judged by its actual pages.
fn index_budget(source: &dyn lt_source::ByteSource, budget: usize) -> Result<usize, BookError> {
    let entries = locate_directory(source)?.entry_count;
    let slots = usize::try_from(entries)
        .unwrap_or(usize::MAX)
        .saturating_mul(size_of::<u32>());
    Ok(budget - slots.min(budget / 2))
}

/// The source a listing reads through: the cache over a sequential one, else the file.
fn reads<'a>(
    source: &'a crate::source::FileSource,
    cached: &'a Cached<'a, dyn lt_source::ByteSource + 'a>,
) -> &'a dyn lt_source::ByteSource {
    if source.seek_class() == lt_source::SeekClass::Sequential {
        cached
    } else {
        source.local()
    }
}

pub(super) fn check_revision(
    source: &crate::source::FileSource,
    root: &RootLocator,
) -> Result<(), BookError> {
    let named = match lt_source::FileSource::path_stamp(&root.path) {
        Ok(named) => named,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(BookError::Changed);
        }
        Err(error) => return Err(error.into()),
    };
    if named != root.stamp || source.current_stamp()? != root.stamp {
        return Err(BookError::Changed);
    }
    Ok(())
}

/// A ZIP book's immutable read capabilities: its source and central
/// directory index, shareable with background work.
#[derive(Clone)]
pub(super) struct ZipPages {
    source: Arc<crate::source::FileSource>,
    index: Arc<ZipIndex>,
    encoding: NameEncoding,
}

impl ZipPages {
    pub(super) fn locator(&self, slot: usize) -> Option<OccurrenceLocator> {
        let entry = self.index.get(slot)?;
        let raw_name = entry.entry.name;
        let preceding = (0..slot)
            .filter(|&other| self.index.raw_name(other) == Some(raw_name))
            .count();
        Some(occurrence(
            Arc::from(raw_name),
            u32::try_from(preceding).expect("ZIP index is bounded"),
            entry,
        ))
    }

    /// None for a slot past this index, which a completed listing of the same
    /// generation can name while this index is still its first rows.
    pub(super) fn page_decode(&self, root: &RootLocator, slot: usize) -> Option<PageDecode> {
        let entry = self.index.get(slot)?;
        Some(PageDecode::zip(
            root.clone(),
            label(entry, self.encoding).into_owned(),
            Arc::clone(&self.source),
            Arc::clone(&self.index),
            slot,
            entry.entry.uncompressed_size,
        ))
    }
}

fn occurrence(raw_name: Arc<[u8]>, duplicate: u32, entry: EntryView<'_>) -> OccurrenceLocator {
    OccurrenceLocator {
        selector: PageSelector::Member {
            raw_name,
            duplicate,
        },
        evidence: PageEvidence::ZipMember {
            size: entry.entry.uncompressed_size,
            header_offset: entry.entry.header_offset,
            crc32: entry.entry.crc32,
        },
    }
}

pub(super) fn label_at(
    index: &ZipIndex,
    encoding: NameEncoding,
    slot: usize,
) -> Option<Cow<'_, str>> {
    index.get(slot).map(|entry| label(entry, encoding))
}

fn label(entry: EntryView<'_>, encoding: NameEncoding) -> Cow<'_, str> {
    label_of(entry.entry.name, entry.name_is_utf8(), encoding)
}

fn label_of(name: &[u8], utf8: bool, encoding: NameEncoding) -> Cow<'_, str> {
    match decode_name(name, utf8, encoding) {
        Cow::Borrowed(text) => Cow::Borrowed(text.trim_end()),
        Cow::Owned(mut text) => {
            text.truncate(text.trim_end().len());
            Cow::Owned(text)
        }
    }
}

fn is_page(
    stills: &Registry,
    exclusions: &RegexSet,
    entry: EntryView<'_>,
    encoding: NameEncoding,
) -> bool {
    !entry.is_directory(encoding) && archive_page(stills, exclusions, &label(entry, encoding))
}

fn is_nested_archive(
    archive_extensions: &[String],
    exclusions: &RegexSet,
    entry: EntryView<'_>,
    encoding: NameEncoding,
) -> bool {
    if entry.is_directory(encoding) {
        return false;
    }
    let name = label(entry, encoding);
    name.rsplit(['/', '\\'])
        .next()
        .and_then(|last| last.rsplit_once('.'))
        .is_some_and(|(_, ext)| {
            archive_extensions
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate.trim_start_matches('.')))
        })
        && !name
            .split(['/', '\\'])
            .any(|part| exclusions.is_match(part))
}

fn zip_order(
    index: &ZipIndex,
    encoding: NameEncoding,
    stills: &Registry,
    generation: PageGeneration,
    sorting: PageSort,
    budget: usize,
    spill_dir: &Path,
) -> Result<PageOrder, BookError> {
    let exclusions = &FolderOptions::default().exclusions;
    if index.is_spilled() && !sorting.is_entry() {
        // Comparing slots would read two random rows per comparison; sort
        // the pages' names from the file in sequence instead, in half of
        // what the index leaves, so the slots fit in the other half.
        let room = budget
            .checked_sub(index.resident_bytes())
            .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
        let sorted = index.sorted_ordinals(
            room / 2,
            spill_dir,
            |entry| is_page(stills, exclusions, entry, encoding),
            |a, b| compare_keys(encoding, sorting, a, b),
        )?;
        if sorted.len() * size_of::<u32>() + sorted.resident_bytes() > room {
            return Err(ProviderError::LimitExceeded(Limit::Memory).into());
        }
        let mut slots = Vec::with_capacity(sorted.len());
        slots.extend(
            sorted
                .iter()
                .map(|ordinal| u32::try_from(ordinal).expect("ZIP index is bounded")),
        );
        return Ok(PageOrder::new(generation, slots));
    }
    let candidates = || {
        index
            .iter()
            .filter(|&entry| is_page(stills, exclusions, entry, encoding))
    };
    let room = budget
        .checked_sub(index.resident_bytes())
        .ok_or(ProviderError::LimitExceeded(Limit::Memory))?
        / size_of::<u32>();
    let capacity = if index.len() <= room {
        index.len()
    } else {
        let count = candidates().count();
        if count > room {
            return Err(ProviderError::LimitExceeded(Limit::Memory).into());
        }
        count
    };
    let mut slots = Vec::with_capacity(capacity);
    slots.extend(
        candidates().map(|entry| u32::try_from(entry.ordinal).expect("ZIP index is bounded")),
    );
    if !sorting.is_entry() {
        slots.sort_unstable_by(|&a, &b| compare_slots(index, encoding, sorting, a, b));
    }
    Ok(PageOrder::new(generation, slots))
}

fn compare_slots(
    index: &ZipIndex,
    encoding: NameEncoding,
    sorting: PageSort,
    a: u32,
    b: u32,
) -> std::cmp::Ordering {
    if sorting.is_entry() {
        return a.cmp(&b);
    }
    let key = |slot: u32| {
        let view = index.get(slot as usize).expect("slot is in the index");
        NameKey {
            ordinal: view.ordinal,
            name: view.entry.name,
            flags: view.entry.flags,
        }
    };
    compare_keys(encoding, sorting, key(a), key(b))
}

/// The page order of two entries by name: natural path order, reversed for
/// a descending sort, with ties broken by ordinal and raw name.
fn compare_keys(
    encoding: NameEncoding,
    sorting: PageSort,
    left: NameKey<'_>,
    right: NameKey<'_>,
) -> std::cmp::Ordering {
    let order = sorting.compare_entries(
        &label_of(left.name, left.name_is_utf8(), encoding),
        &label_of(right.name, right.name_is_utf8(), encoding),
    );
    let order = sorting.direction(order);
    let ordinal = |key: &NameKey<'_>| u32::try_from(key.ordinal).expect("ZIP index is bounded");
    compare_page_entries(
        order,
        (ordinal(&left), left.name),
        (ordinal(&right), right.name),
    )
}
