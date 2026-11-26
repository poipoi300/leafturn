use std::{borrow::Cow, ffi::OsStr, mem::size_of, path::Path, sync::Arc};

use super::*;
use crate::source::Medium;
use lt_provider_zip::{
    DEFAULT_INDEX_BUDGET, Encoding, EntryView, NameEncoding, NamePolicy, ZipIndex, decode_name,
};
use lt_source::{Cached, SpanCache};

const FIRST_ROWS: usize = 100;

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
    zip_extensions: Vec<String>,
    /// What opening fetched from a source where reads cost round trips, kept
    /// until the listing is finished so the directory is not fetched twice.
    cache: SpanCache,
}

pub(super) enum ZipOpen {
    Flat(ZipBook),
    HasNested,
}

pub(super) struct ZipOpenConfig<'a> {
    pub(super) policy: NamePolicy,
    pub(super) medium: Option<Medium>,
    pub(super) nested: NestedArchiveLimits,
    pub(super) spool_root: Option<PathBuf>,
    pub(super) zip_extensions: Vec<String>,
    pub(super) archive_extensions: &'a [String],
}

pub(super) struct PromotedZip {
    pub(super) source: Arc<crate::source::FileSource>,
    pub(super) index: ZipIndex,
    pub(super) policy: NamePolicy,
    pub(super) zip_extensions: Vec<String>,
    pub(super) nested: NestedArchiveLimits,
    pub(super) spool_root: Option<PathBuf>,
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
        config: ZipOpenConfig<'_>,
        stills: &Registry,
    ) -> Result<ZipOpen, BookError> {
        let ZipOpenConfig {
            policy,
            medium,
            nested,
            spool_root,
            zip_extensions,
            archive_extensions,
        } = config;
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
        let prefix =
            ZipIndex::open_prefix_until(reads, DEFAULT_INDEX_BUDGET, FIRST_ROWS, |entry| {
                // A later invalid name can change how any preceding unflagged row is filtered.
                if let Some(fallback) = pending_fallback {
                    has_legacy_page =
                        has_legacy_page || is_page(stills, exclusions, entry, fallback);
                    has_legacy_archive = has_legacy_archive
                        || is_nested_archive(archive_extensions, exclusions, entry, fallback);
                    if policy.resolve([(entry.name_is_utf8(), entry.entry.name)]) == fallback {
                        encoding = fallback;
                        pending_fallback = None;
                        has_page = has_legacy_page;
                        has_archive = has_legacy_archive;
                    }
                }
                has_page = has_page || is_page(stills, exclusions, entry, encoding);
                has_archive = has_archive
                    || is_nested_archive(archive_extensions, exclusions, entry, encoding);
                has_page || has_archive
            });
        check_revision(&source, root)?;
        let (index, complete) = prefix?;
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
            zip_extensions,
            cache,
        };
        Ok(ZipOpen::Flat(book))
    }

    pub(super) fn check_revision(&self, root: &RootLocator) -> Result<(), BookError> {
        check_revision(&self.source, root)
    }

    pub(super) fn finish(
        &mut self,
        root: &RootLocator,
        stills: &Registry,
        generation: PageGeneration,
        sorting: PageOrdering,
        prefix_order_bytes: usize,
    ) -> Result<FinishOutcome, BookError> {
        let result = self.finish_listing(root, stills, generation, sorting, prefix_order_bytes);
        // Whatever happened, the first pass's bytes are not needed again.
        self.cache.clear();
        result
    }

    fn finish_listing(
        &mut self,
        root: &RootLocator,
        stills: &Registry,
        generation: PageGeneration,
        sorting: PageOrdering,
        prefix_order_bytes: usize,
    ) -> Result<FinishOutcome, BookError> {
        if self.complete {
            return Ok(FinishOutcome::Unchanged);
        }
        self.check_revision(root)?;
        let retained = self.index.resident_bytes() + prefix_order_bytes;
        let budget = DEFAULT_INDEX_BUDGET - retained;
        let cached = Cached::new(self.source.local(), &self.cache);
        let full = ZipIndex::open(reads(&self.source, &cached), budget);
        self.check_revision(root)?;
        let index = full?;
        let encoding = self.policy.resolve_index(&index);
        let exclusions = &FolderOptions::default().exclusions;
        if index
            .iter()
            .any(|entry| is_nested_archive(&self.zip_extensions, exclusions, entry, encoding))
        {
            return Ok(FinishOutcome::Promoted(Box::new(PromotedZip {
                source: Arc::clone(&self.source),
                index,
                policy: self.policy,
                zip_extensions: self.zip_extensions.clone(),
                nested: self.nested,
                spool_root: self.spool_root.clone(),
            })));
        }
        let order = zip_order(&index, encoding, stills, generation, sorting, budget)?;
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
        sorting: PageOrdering,
    ) -> Result<PageOrder, BookError> {
        zip_order(
            &self.index,
            self.encoding,
            stills,
            generation,
            sorting,
            DEFAULT_INDEX_BUDGET,
        )
    }

    pub(super) fn sort(&self, order: &mut PageOrder, sorting: PageOrdering) {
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
                        entry.entry.uncompressed_size,
                    ),
                )
            });
        target.resolve(root, candidates)
    }

    pub(super) fn page_decode(&self, root: &RootLocator, slot: usize) -> PageDecode {
        self.pages()
            .page_decode(root, slot)
            .expect("slot is within the index")
    }

    pub(super) fn policy(&self) -> NamePolicy {
        self.policy
    }

    pub(super) const fn medium(&self) -> Option<&Medium> {
        self.medium.as_ref()
    }

    pub(super) const fn nested(&self) -> NestedArchiveLimits {
        self.nested
    }

    pub(super) fn spool_root(&self) -> Option<&Path> {
        self.spool_root.as_deref()
    }

    pub(super) fn zip_extensions(&self) -> &[String] {
        &self.zip_extensions
    }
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
            entry.entry.uncompressed_size,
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

fn occurrence(raw_name: Arc<[u8]>, duplicate: u32, size: u64) -> OccurrenceLocator {
    OccurrenceLocator {
        selector: PageSelector::Member {
            raw_name,
            duplicate,
        },
        evidence: PageEvidence::Member {
            size: Some(size),
            digest: None,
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
    match decode_name(entry.entry.name, entry.name_is_utf8(), encoding) {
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
    !entry.is_directory(encoding) && archive_image(stills, exclusions, &label(entry, encoding))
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
    sorting: PageOrdering,
    budget: usize,
) -> Result<PageOrder, BookError> {
    let exclusions = &FolderOptions::default().exclusions;
    let candidates = || {
        index
            .iter()
            .filter(|&entry| is_page(stills, exclusions, entry, encoding))
    };
    let room = (budget - index.resident_bytes()) / size_of::<u32>();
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
    if sorting != PageOrdering::Entry {
        slots.sort_unstable_by(|&a, &b| compare_slots(index, encoding, sorting, a, b));
    }
    Ok(PageOrder::new(generation, slots))
}

fn compare_slots(
    index: &ZipIndex,
    encoding: NameEncoding,
    sorting: PageOrdering,
    a: u32,
    b: u32,
) -> std::cmp::Ordering {
    if sorting == PageOrdering::Entry {
        return a.cmp(&b);
    }
    let left = index.get(a as usize).expect("slot is in the index");
    let right = index.get(b as usize).expect("slot is in the index");
    let order = compare_entry_paths(&label(left, encoding), &label(right, encoding));
    let order = if sorting == PageOrdering::FileNameDescending {
        order.reverse()
    } else {
        order
    };
    compare_page_entries(order, (a, left.entry.name), (b, right.entry.name))
}
