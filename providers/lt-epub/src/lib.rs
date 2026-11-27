//! Image-only EPUB format provider (`lt:format@1`).
//!
//! Parses EPUB 2 and EPUB 3 containers over bounded positional [`ByteSource`]
//! reads without loading the full archive into memory. Exposes image pages in
//! exact OPF spine and document order as [`EntryKind::File`] members, plus
//! reading-direction and chapter TOC metadata as namespaced
//! [`EntryKind::Directory`] entries so the same contract works identically
//! natively and across the `lt:format@1` Wasm component boundary.

#![forbid(unsafe_code)]

#[cfg(any(test, feature = "builder"))]
pub mod builder;
mod epub;
mod path;
mod probe;
mod xml;
mod zip;

#[cfg(test)]
mod tests;

use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};

pub use epub::{
    EpubDocument, EpubPage, MAX_CONTAINER_XML_BYTES, MAX_OPF_BYTES, MAX_PAGES, MAX_TOC_BYTES,
    MAX_TOC_ENTRIES, MAX_TOTAL_XML_BYTES, MAX_XHTML_BYTES, ReadingDirection, TocEntry, parse_epub,
};
pub use probe::{CANONICAL_SCORE, HINTED_SCORE, probe_epub};
pub use zip::{MAX_CENTRAL_DIR_BYTES, MAX_ZIP_ENTRIES, ZipArchive, ZipEntry};

/// `Entry::encoding_hint` tag for the spine reading-direction metadata entry.
///
/// Carried on a trailing [`EntryKind::Directory`] entry whose `raw_name` is
/// UTF-8 `"rtl"`, `"ltr"`, or `"default"`.
pub const DIRECTION_HINT: &str = "lt:epub-direction";

/// `Entry::encoding_hint` tag for a chapter TOC metadata entry.
///
/// Carried on trailing [`EntryKind::Directory`] entries whose `raw_name` is the
/// UTF-8 chapter title, `size` is the zero-based target page index, and
/// `packed_size` is the zero-based hierarchy depth.
pub const TOC_HINT: &str = "lt:epub-toc";

/// Parsed metadata decoded from a provider's [`Session::list`] entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListedMetadata {
    /// Reading direction reported by the provider.
    pub direction: ReadingDirection,
    /// Chapter TOC entries reported by the provider.
    pub chapters: Vec<TocEntry>,
}

/// Extracts reading-direction and chapter TOC metadata from a listed entry slice.
#[must_use]
pub fn extract_listed_metadata(entries: &[Entry]) -> ListedMetadata {
    let mut meta = ListedMetadata::default();
    for entry in entries {
        if entry.kind != EntryKind::Directory {
            continue;
        }
        match entry.encoding_hint.as_deref() {
            Some(DIRECTION_HINT) => {
                if let Ok(token) = std::str::from_utf8(&entry.raw_name) {
                    meta.direction = ReadingDirection::from_token(token);
                }
            }
            Some(TOC_HINT) => {
                if let Ok(title) = std::str::from_utf8(&entry.raw_name)
                    && let Some(page_index) = entry.size.and_then(|v| usize::try_from(v).ok())
                {
                    let depth = entry
                        .packed_size
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(0);
                    meta.chapters.push(TocEntry {
                        title: title.to_owned(),
                        depth,
                        page_index,
                    });
                }
            }
            _ => {}
        }
    }
    meta
}

/// First-party image-only EPUB format provider.
#[derive(Debug)]
pub struct EpubProvider {
    info: ProviderInfo,
}

impl EpubProvider {
    /// Reverse-DNS registry ID of Leafturn's EPUB provider.
    pub const ID: &str = "org.leafturn.epub";
}

impl Default for EpubProvider {
    fn default() -> Self {
        Self {
            info: ProviderInfo {
                id: Self::ID.into(),
                version: env!("CARGO_PKG_VERSION").into(),
                media: vec![MediaClass::Archive],
                extensions: vec!["epub".into()],
            },
        }
    }
}

impl FormatProvider for EpubProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        Ok(probe_epub(head, name_hint))
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let doc = parse_epub(&*source)?;
        Ok(Box::new(EpubSession { source, doc }))
    }
}

/// An open image-only EPUB session.
pub struct EpubSession {
    source: Box<dyn ByteSource>,
    doc: EpubDocument,
}

impl EpubSession {
    /// Returns the parsed EPUB document structure (direction, pages, and TOC).
    #[must_use]
    pub const fn document(&self) -> &EpubDocument {
        &self.doc
    }

    fn total_listed_entries(&self) -> usize {
        // Ordered image pages + 1 direction entry + TOC entries.
        self.doc.pages.len() + 1 + self.doc.toc.len()
    }

    fn entry_at(&self, ordinal: usize) -> Option<Entry> {
        let page_count = self.doc.pages.len();
        if let Some(page) = self.doc.pages.get(ordinal) {
            return Some(Entry {
                token: ordinal as u64,
                raw_name: page.archive_path.as_bytes().to_vec(),
                encoding_hint: Some("utf-8".into()),
                kind: EntryKind::File,
                size: Some(page.zip_entry.uncompressed_size),
                packed_size: Some(page.zip_entry.compressed_size),
                access: AccessClass::Random,
            });
        }
        if ordinal == page_count {
            return Some(Entry {
                token: ordinal as u64,
                raw_name: self.doc.direction.as_str().as_bytes().to_vec(),
                encoding_hint: Some(DIRECTION_HINT.into()),
                kind: EntryKind::Directory,
                size: None,
                packed_size: None,
                access: AccessClass::Random,
            });
        }
        let toc_index = ordinal.checked_sub(page_count + 1)?;
        let chapter = self.doc.toc.get(toc_index)?;
        Some(Entry {
            token: ordinal as u64,
            raw_name: chapter.title.as_bytes().to_vec(),
            encoding_hint: Some(TOC_HINT.into()),
            kind: EntryKind::Directory,
            size: Some(chapter.page_index as u64),
            packed_size: Some(u64::from(chapter.depth)),
            access: AccessClass::Random,
        })
    }
}

impl Session for EpubSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let total = self.total_listed_entries();
        let start = usize::try_from(cursor).unwrap_or(usize::MAX).min(total);
        let end = start.saturating_add(limit as usize).min(total);
        let entries = (start..end)
            .filter_map(|ordinal| self.entry_at(ordinal))
            .collect();
        Ok(ListPage {
            entries,
            next: (end > start && end < total).then_some(end as u64),
        })
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        let ordinal = usize::try_from(token).unwrap_or(usize::MAX);
        let page = self
            .doc
            .pages
            .get(ordinal)
            .ok_or_else(|| ProviderError::OutputRejected("unknown EPUB member".into()))?;
        ZipArchive::read_member(&*self.source, &page.zip_entry, u64::from(max_bytes))
    }
}
