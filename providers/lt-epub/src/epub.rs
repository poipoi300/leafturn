//! EPUB 2 & EPUB 3 package, spine, image-reference, and TOC parsing.

use std::collections::{HashMap, HashSet};

use lt_format_api::{ByteSource, Limit, ProviderError};
use roxmltree::Node;

use crate::path::{resolve_relative, resolve_root_path};
use crate::xml::parse_xml;
use crate::zip::{ZipArchive, ZipEntry};

const CONTAINER_PATH: &str = "META-INF/container.xml";
const ENCRYPTION_PATH: &str = "META-INF/encryption.xml";
const MIMETYPE_PATH: &str = "mimetype";
const EPUB_MIMETYPE: &[u8] = b"application/epub+zip";

const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const EPUB_OPS_NS: &str = "http://www.idpf.org/2007/ops";

const FONT_OBFUSCATION_ALGORITHMS: [&str; 2] = [
    "http://www.idpf.org/2008/embedding",
    "http://ns.adobe.com/pdf/enc#RC",
];

/// Maximum uncompressed bytes read for `META-INF/container.xml` or `encryption.xml`.
pub const MAX_CONTAINER_XML_BYTES: usize = 256 << 10;
/// Maximum uncompressed bytes read for the OPF package document.
pub const MAX_OPF_BYTES: usize = 4 << 20;
/// Maximum uncompressed bytes read for a single spine XHTML/SVG document.
pub const MAX_XHTML_BYTES: usize = 2 << 20;
/// Maximum uncompressed bytes read for a Nav or NCX table of contents.
pub const MAX_TOC_BYTES: usize = 4 << 20;
/// Cumulative uncompressed XML/XHTML bytes allowed while opening one EPUB.
pub const MAX_TOTAL_XML_BYTES: usize = 32 << 20;
/// Maximum pages admitted in one EPUB container.
pub const MAX_PAGES: usize = 100_000;
/// Maximum TOC entries admitted in one EPUB container.
pub const MAX_TOC_ENTRIES: usize = 10_000;
/// Maximum nesting depth walked in Nav/NCX trees.
const MAX_TOC_DEPTH: u32 = 32;

/// Spine reading-direction hint from `<spine page-progression-direction="...">`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReadingDirection {
    /// Right-to-left (standard Japanese manga).
    Rtl,
    /// Left-to-right.
    Ltr,
    /// No explicit progression direction declared.
    #[default]
    Default,
}

impl ReadingDirection {
    /// Canonical lowercase string token used in EPUB metadata and `list` hints.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rtl => "rtl",
            Self::Ltr => "ltr",
            Self::Default => "default",
        }
    }

    /// Parses a direction token (`rtl`, `ltr`, or `default`).
    #[must_use]
    pub fn from_token(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "rtl" => Self::Rtl,
            "ltr" => Self::Ltr,
            _ => Self::Default,
        }
    }
}

/// One ordered image page extracted from the EPUB spine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpubPage {
    /// Normalized archive-relative path of the image member inside the ZIP.
    pub archive_path: String,
    /// Underlying ZIP directory entry metadata for bounded member reads.
    pub zip_entry: ZipEntry,
}

/// One table-of-contents chapter entry mapped to an ordered page index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    /// Normalized chapter title.
    pub title: String,
    /// Zero-based hierarchy depth (`0` for top-level chapters).
    pub depth: u32,
    /// Zero-based index into [`EpubDocument::pages`].
    pub page_index: usize,
}

/// Parsed structure of an image-only EPUB container.
#[derive(Clone, Debug)]
pub struct EpubDocument {
    /// Reading-direction hint declared on `<spine>`.
    pub direction: ReadingDirection,
    /// Ordered image pages in exact spine and XHTML document order.
    pub pages: Vec<EpubPage>,
    /// Chapter TOC entries mapped to ordered page indices.
    pub toc: Vec<TocEntry>,
}

struct ManifestItem {
    path: String,
    media_type: String,
    properties: String,
}

struct ParsedManifest {
    items: HashMap<String, ManifestItem>,
    nav_path: Option<String>,
    ncx_fallback_path: Option<String>,
}

struct XmlBudget {
    remaining: usize,
}

impl XmlBudget {
    const fn new(total: usize) -> Self {
        Self { remaining: total }
    }

    fn read_xml_member(
        &mut self,
        source: &dyn ByteSource,
        archive: &ZipArchive,
        path: &str,
        encrypted: &HashSet<String>,
        per_file_cap: usize,
    ) -> Result<Vec<u8>, ProviderError> {
        if encrypted.contains(path) {
            return Err(ProviderError::PasswordRequired);
        }
        let entry = archive
            .get_by_path(path)
            .ok_or_else(|| ProviderError::Corrupt(format!("missing EPUB member: {path}")))?;
        let limit = per_file_cap.min(self.remaining);
        if entry.uncompressed_size > limit as u64 {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        let bytes = ZipArchive::read_member(source, entry, limit as u64).map_err(|err| {
            if err == ProviderError::LimitExceeded(Limit::OutputBytes) {
                ProviderError::LimitExceeded(Limit::Memory)
            } else {
                err
            }
        })?;
        self.remaining = self.remaining.saturating_sub(bytes.len());
        Ok(bytes)
    }
}

/// Parses an EPUB container from bounded positional reads on `source`.
///
/// # Errors
///
/// Returns [`ProviderError::Unsupported`] when the input is not an EPUB
/// container (for example a plain ZIP renamed `.epub` with no EPUB mimetype
/// and no `META-INF/container.xml`), [`ProviderError::PasswordRequired`] when
/// required content is encrypted, [`ProviderError::LimitExceeded`] when any
/// size or count cap is hit, and [`ProviderError::Corrupt`] or
/// [`ProviderError::Truncated`] on malformed EPUB data.
pub fn parse_epub(source: &dyn ByteSource) -> Result<EpubDocument, ProviderError> {
    let archive = ZipArchive::open(source)?;
    let has_epub_mimetype = check_epub_mimetype(source, &archive)?;

    if !archive.contains_path(CONTAINER_PATH) {
        return Err(if has_epub_mimetype {
            ProviderError::Corrupt("EPUB missing META-INF/container.xml".into())
        } else {
            ProviderError::Unsupported
        });
    }

    let mut budget = XmlBudget::new(MAX_TOTAL_XML_BYTES);
    let encrypted = parse_encryption_xml(source, &archive, &mut budget)?;

    let container_bytes = budget.read_xml_member(
        source,
        &archive,
        CONTAINER_PATH,
        &encrypted,
        MAX_CONTAINER_XML_BYTES,
    )?;
    let opf_path = parse_container_rootfile(&container_bytes)?;

    let opf_bytes =
        budget.read_xml_member(source, &archive, &opf_path, &encrypted, MAX_OPF_BYTES)?;
    let opf_doc = parse_xml(&opf_bytes, MAX_OPF_BYTES)?;
    let package = opf_doc.root_element();
    if package.tag_name().name() != "package" {
        return Err(ProviderError::Corrupt(
            "OPF root element must be <package>".into(),
        ));
    }

    let ParsedManifest {
        items: manifest,
        nav_path,
        ncx_fallback_path,
    } = parse_manifest(package, &opf_path)?;
    let spine = package
        .children()
        .find(|node| node.is_element() && node.tag_name().name() == "spine")
        .ok_or_else(|| ProviderError::Corrupt("OPF missing <spine>".into()))?;

    let direction = spine
        .attribute("page-progression-direction")
        .map_or(ReadingDirection::Default, ReadingDirection::from_token);

    let ncx_path = spine
        .attribute("toc")
        .and_then(|id| manifest.get(id).map(|item| item.path.clone()))
        .or(ncx_fallback_path);

    let mut pages = Vec::new();
    let mut spine_records: Vec<(String, Option<usize>)> = Vec::new();
    let mut image_to_page: HashMap<String, usize> = HashMap::new();

    for itemref in spine
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "itemref")
    {
        if itemref
            .attribute("linear")
            .is_some_and(|val| val.trim().eq_ignore_ascii_case("no"))
        {
            continue;
        }
        let idref = itemref
            .attribute("idref")
            .ok_or_else(|| ProviderError::Corrupt("<itemref> missing idref".into()))?;
        let item = manifest.get(idref).ok_or_else(|| {
            ProviderError::Corrupt(format!("spine references unknown item: {idref}"))
        })?;

        let first_page_before = pages.len();
        extract_spine_item_pages(
            source,
            &archive,
            &encrypted,
            &manifest,
            item,
            &mut budget,
            &mut pages,
            &mut image_to_page,
        )?;
        let first_page = (pages.len() > first_page_before).then_some(first_page_before);
        spine_records.push((item.path.clone(), first_page));
    }

    let doc_to_page = build_doc_page_map(&spine_records, pages.len());

    let mut toc = Vec::new();
    if let Some(nav) = &nav_path {
        let nav_bytes = budget.read_xml_member(source, &archive, nav, &encrypted, MAX_TOC_BYTES)?;
        toc = parse_epub3_nav(&nav_bytes, nav, &doc_to_page, &image_to_page)?;
    }
    if toc.is_empty()
        && let Some(ncx) = &ncx_path
    {
        let ncx_bytes = budget.read_xml_member(source, &archive, ncx, &encrypted, MAX_TOC_BYTES)?;
        toc = parse_epub2_ncx(&ncx_bytes, ncx, &doc_to_page, &image_to_page)?;
    }

    Ok(EpubDocument {
        direction,
        pages,
        toc,
    })
}

fn check_epub_mimetype(
    source: &dyn ByteSource,
    archive: &ZipArchive,
) -> Result<bool, ProviderError> {
    let Some(entry) = archive.get_by_path(MIMETYPE_PATH) else {
        return Ok(false);
    };
    if entry.uncompressed_size > 256 {
        return Ok(false);
    }
    let bytes = ZipArchive::read_member(source, entry, 256)?;
    Ok(bytes.trim_ascii() == EPUB_MIMETYPE)
}

fn parse_encryption_xml(
    source: &dyn ByteSource,
    archive: &ZipArchive,
    budget: &mut XmlBudget,
) -> Result<HashSet<String>, ProviderError> {
    let mut encrypted = HashSet::new();
    if !archive.contains_path(ENCRYPTION_PATH) {
        return Ok(encrypted);
    }
    let empty = HashSet::new();
    let bytes = budget.read_xml_member(
        source,
        archive,
        ENCRYPTION_PATH,
        &empty,
        MAX_CONTAINER_XML_BYTES,
    )?;
    let doc = parse_xml(&bytes, MAX_CONTAINER_XML_BYTES)?;
    for data in doc
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "EncryptedData")
    {
        let algorithm = data
            .descendants()
            .find(|node| node.is_element() && node.tag_name().name() == "EncryptionMethod")
            .and_then(|node| node.attribute("Algorithm"))
            .unwrap_or("")
            .trim();
        let is_font_obfuscation = FONT_OBFUSCATION_ALGORITHMS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(algorithm));
        for cipher_ref in data
            .descendants()
            .filter(|node| node.is_element() && node.tag_name().name() == "CipherReference")
        {
            let uri = cipher_ref
                .attribute("URI")
                .ok_or(ProviderError::PasswordRequired)?;
            let path = resolve_cipher_reference(uri)?;
            if is_font_obfuscation && is_font_path(&path) {
                continue;
            }
            encrypted.insert(path);
        }
    }
    Ok(encrypted)
}

fn resolve_cipher_reference(uri: &str) -> Result<String, ProviderError> {
    let trimmed = uri.trim();
    let stripped = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if stripped.is_empty() {
        return Err(ProviderError::PasswordRequired);
    }
    match resolve_relative("", stripped) {
        Ok(Some(path)) => Ok(path),
        Ok(None) | Err(_) => Err(ProviderError::PasswordRequired),
    }
}

fn is_font_path(path: &str) -> bool {
    matches!(
        extension_of(path).as_deref(),
        Some("otf" | "ttf" | "woff" | "woff2" | "ttc")
    )
}

fn parse_container_rootfile(bytes: &[u8]) -> Result<String, ProviderError> {
    let doc = parse_xml(bytes, MAX_CONTAINER_XML_BYTES)?;
    let root = doc.root_element();
    if root.tag_name().name() != "container" {
        return Err(ProviderError::Corrupt(
            "META-INF/container.xml root must be <container>".into(),
        ));
    }
    let mut fallback: Option<&str> = None;
    for node in doc
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "rootfile")
    {
        let Some(full_path) = node.attribute("full-path") else {
            continue;
        };
        if node.attribute("media-type").is_some_and(|mt| {
            mt.trim()
                .eq_ignore_ascii_case("application/oebps-package+xml")
        }) {
            return resolve_root_path(full_path);
        }
        if fallback.is_none() {
            fallback = Some(full_path);
        }
    }
    let path = fallback.ok_or_else(|| {
        ProviderError::Corrupt("META-INF/container.xml has no <rootfile full-path>".into())
    })?;
    resolve_root_path(path)
}

fn parse_manifest(package: Node<'_, '_>, opf_path: &str) -> Result<ParsedManifest, ProviderError> {
    let manifest_node = package
        .children()
        .find(|node| node.is_element() && node.tag_name().name() == "manifest")
        .ok_or_else(|| ProviderError::Corrupt("OPF missing <manifest>".into()))?;

    let mut items = HashMap::new();
    let mut nav_path = None;
    let mut ncx_fallback_path = None;

    for item in manifest_node
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "item")
    {
        let id = item
            .attribute("id")
            .ok_or_else(|| ProviderError::Corrupt("manifest <item> missing id".into()))?;
        let href = item
            .attribute("href")
            .ok_or_else(|| ProviderError::Corrupt(format!("manifest item {id} missing href")))?;
        let media_type = item.attribute("media-type").unwrap_or("").trim().to_owned();
        let properties = item.attribute("properties").unwrap_or("").trim().to_owned();

        let Some(path) = resolve_relative(opf_path, href)? else {
            // Skip remote manifest items (not local archive files).
            continue;
        };

        if nav_path.is_none()
            && properties
                .split_ascii_whitespace()
                .any(|token| token == "nav")
        {
            nav_path = Some(path.clone());
        }
        if ncx_fallback_path.is_none()
            && media_type.eq_ignore_ascii_case("application/x-dtbncx+xml")
        {
            ncx_fallback_path = Some(path.clone());
        }

        items.insert(
            id.to_owned(),
            ManifestItem {
                path,
                media_type,
                properties,
            },
        );
    }

    Ok(ParsedManifest {
        items,
        nav_path,
        ncx_fallback_path,
    })
}

#[allow(clippy::too_many_arguments)]
fn extract_spine_item_pages(
    source: &dyn ByteSource,
    archive: &ZipArchive,
    encrypted: &HashSet<String>,
    manifest: &HashMap<String, ManifestItem>,
    item: &ManifestItem,
    budget: &mut XmlBudget,
    pages: &mut Vec<EpubPage>,
    image_to_page: &mut HashMap<String, usize>,
) -> Result<(), ProviderError> {
    if encrypted.contains(&item.path) {
        return Err(ProviderError::PasswordRequired);
    }
    let entry = archive.get_by_path(&item.path).ok_or_else(|| {
        ProviderError::Corrupt(format!("missing spine target in archive: {}", item.path))
    })?;
    if entry.is_encrypted() {
        return Err(ProviderError::PasswordRequired);
    }

    if is_raster_image(&item.media_type, &item.path) {
        push_page(item.path.clone(), entry.clone(), pages, image_to_page)?;
        return Ok(());
    }

    if item.media_type.eq_ignore_ascii_case("image/svg+xml") {
        let svg_bytes =
            budget.read_xml_member(source, archive, &item.path, encrypted, MAX_XHTML_BYTES)?;
        let before = pages.len();
        extract_xml_image_refs(
            &svg_bytes,
            &item.path,
            archive,
            encrypted,
            manifest,
            pages,
            image_to_page,
        )?;
        if pages.len() == before {
            // Pure vector SVG spine item with no embedded raster `<image>`.
            push_page(item.path.clone(), entry.clone(), pages, image_to_page)?;
        }
        return Ok(());
    }

    if is_xhtml_item(item) {
        let xhtml_bytes =
            budget.read_xml_member(source, archive, &item.path, encrypted, MAX_XHTML_BYTES)?;
        extract_xml_image_refs(
            &xhtml_bytes,
            &item.path,
            archive,
            encrypted,
            manifest,
            pages,
            image_to_page,
        )?;
    }

    Ok(())
}

fn extract_xml_image_refs(
    xml_bytes: &[u8],
    doc_path: &str,
    archive: &ZipArchive,
    encrypted: &HashSet<String>,
    manifest: &HashMap<String, ManifestItem>,
    pages: &mut Vec<EpubPage>,
    image_to_page: &mut HashMap<String, usize>,
) -> Result<(), ProviderError> {
    let doc = parse_xml(xml_bytes, MAX_XHTML_BYTES)?;
    let root = doc
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("body"))
        .unwrap_or_else(|| doc.root_element());

    // Deduplicate repeated references to the exact same image within one spine
    // wrapper (for example `<svg><image/></svg>` paired with a fallback `<img>`)
    // while preserving multi-image XHTML pages in exact document order.
    let mut seen_in_doc: HashSet<String> = HashSet::new();

    for node in root.descendants().filter(Node::is_element) {
        let tag = node.tag_name().name();
        let raw_href = if tag.eq_ignore_ascii_case("img") {
            node.attribute("src")
        } else if tag.eq_ignore_ascii_case("image") {
            node.attribute("href")
                .or_else(|| node.attribute((XLINK_NS, "href")))
        } else if tag.eq_ignore_ascii_case("object")
            && node
                .attribute("type")
                .is_some_and(|mt| mt.trim().to_ascii_lowercase().starts_with("image/"))
        {
            node.attribute("data")
        } else {
            None
        };

        let Some(raw_href) = raw_href else {
            continue;
        };
        let Some(resolved) = resolve_relative(doc_path, raw_href)? else {
            // External URI (http/https/data): ignore cleanly.
            continue;
        };
        if !seen_in_doc.insert(resolved.clone()) {
            continue;
        }
        if encrypted.contains(&resolved) {
            return Err(ProviderError::PasswordRequired);
        }
        let entry = archive.get_by_path(&resolved).ok_or_else(|| {
            ProviderError::Corrupt(format!(
                "missing image referenced by {doc_path}: {resolved}"
            ))
        })?;
        if entry.is_encrypted() {
            return Err(ProviderError::PasswordRequired);
        }
        let declared_media = manifest
            .values()
            .find(|item| item.path == resolved)
            .map_or("", |item| item.media_type.as_str());
        if !is_any_image(declared_media, &resolved) {
            continue;
        }
        push_page(resolved, entry.clone(), pages, image_to_page)?;
    }

    Ok(())
}

fn push_page(
    archive_path: String,
    zip_entry: ZipEntry,
    pages: &mut Vec<EpubPage>,
    image_to_page: &mut HashMap<String, usize>,
) -> Result<(), ProviderError> {
    if pages.len() >= MAX_PAGES {
        return Err(ProviderError::LimitExceeded(Limit::Entries));
    }
    let index = pages.len();
    image_to_page.entry(archive_path.clone()).or_insert(index);
    pages.push(EpubPage {
        archive_path,
        zip_entry,
    });
    Ok(())
}

fn build_doc_page_map(
    spine_records: &[(String, Option<usize>)],
    total_pages: usize,
) -> HashMap<String, usize> {
    let mut map = HashMap::with_capacity(spine_records.len());
    let mut next_known: Option<usize> = None;
    for (doc_path, first_page) in spine_records.iter().rev() {
        let resolved = match first_page {
            Some(page) => {
                next_known = Some(*page);
                Some(*page)
            }
            None => next_known.or_else(|| total_pages.checked_sub(1)),
        };
        if let Some(page) = resolved {
            map.insert(doc_path.clone(), page);
        }
    }
    map
}

fn parse_epub3_nav(
    bytes: &[u8],
    nav_path: &str,
    doc_to_page: &HashMap<String, usize>,
    image_to_page: &HashMap<String, usize>,
) -> Result<Vec<TocEntry>, ProviderError> {
    let doc = parse_xml(bytes, MAX_TOC_BYTES)?;
    let toc_nav = doc.descendants().find(|node| {
        node.is_element() && node.tag_name().name().eq_ignore_ascii_case("nav") && is_toc_nav(*node)
    });
    let Some(toc_nav) = toc_nav else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    for ol in toc_nav
        .children()
        .filter(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("ol"))
    {
        walk_nav_list(ol, nav_path, 0, doc_to_page, image_to_page, &mut entries)?;
    }
    Ok(entries)
}

fn is_toc_nav(node: Node<'_, '_>) -> bool {
    node.attribute((EPUB_OPS_NS, "type"))
        .is_some_and(|val| val.split_ascii_whitespace().any(|t| t == "toc"))
        || node
            .attribute("role")
            .is_some_and(|val| val.split_ascii_whitespace().any(|t| t == "doc-toc"))
}

fn walk_nav_list(
    ol: Node<'_, '_>,
    nav_path: &str,
    depth: u32,
    doc_to_page: &HashMap<String, usize>,
    image_to_page: &HashMap<String, usize>,
    out: &mut Vec<TocEntry>,
) -> Result<(), ProviderError> {
    if depth > MAX_TOC_DEPTH {
        return Err(ProviderError::LimitExceeded(Limit::Memory));
    }
    for li in ol
        .children()
        .filter(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("li"))
    {
        if let Some(anchor) = li
            .children()
            .find(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("a"))
            && let Some(href) = anchor.attribute("href")
        {
            let title = normalized_text(anchor);
            if !title.is_empty()
                && let Some(target) = resolve_relative(nav_path, href)?
                && let Some(&page_index) = doc_to_page
                    .get(&target)
                    .or_else(|| image_to_page.get(&target))
            {
                if out.len() >= MAX_TOC_ENTRIES {
                    return Err(ProviderError::LimitExceeded(Limit::Entries));
                }
                out.push(TocEntry {
                    title,
                    depth,
                    page_index,
                });
            }
        }
        for child_ol in li
            .children()
            .filter(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("ol"))
        {
            walk_nav_list(
                child_ol,
                nav_path,
                depth + 1,
                doc_to_page,
                image_to_page,
                out,
            )?;
        }
    }
    Ok(())
}

fn parse_epub2_ncx(
    bytes: &[u8],
    ncx_path: &str,
    doc_to_page: &HashMap<String, usize>,
    image_to_page: &HashMap<String, usize>,
) -> Result<Vec<TocEntry>, ProviderError> {
    let doc = parse_xml(bytes, MAX_TOC_BYTES)?;
    let Some(nav_map) = doc
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "navMap")
    else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    walk_ncx_points(
        nav_map,
        ncx_path,
        0,
        doc_to_page,
        image_to_page,
        &mut entries,
    )?;
    Ok(entries)
}

fn walk_ncx_points(
    parent: Node<'_, '_>,
    ncx_path: &str,
    depth: u32,
    doc_to_page: &HashMap<String, usize>,
    image_to_page: &HashMap<String, usize>,
    out: &mut Vec<TocEntry>,
) -> Result<(), ProviderError> {
    if depth > MAX_TOC_DEPTH {
        return Err(ProviderError::LimitExceeded(Limit::Memory));
    }
    for point in parent
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "navPoint")
    {
        let label = point
            .children()
            .find(|node| node.is_element() && node.tag_name().name() == "navLabel")
            .and_then(|label_node| {
                label_node
                    .children()
                    .find(|node| node.is_element() && node.tag_name().name() == "text")
            })
            .map(normalized_text)
            .unwrap_or_default();
        let src = point
            .children()
            .find(|node| node.is_element() && node.tag_name().name() == "content")
            .and_then(|content| content.attribute("src"));

        if !label.is_empty()
            && let Some(src) = src
            && let Some(target) = resolve_relative(ncx_path, src)?
            && let Some(&page_index) = doc_to_page
                .get(&target)
                .or_else(|| image_to_page.get(&target))
        {
            if out.len() >= MAX_TOC_ENTRIES {
                return Err(ProviderError::LimitExceeded(Limit::Entries));
            }
            out.push(TocEntry {
                title: label,
                depth,
                page_index,
            });
        }
        walk_ncx_points(point, ncx_path, depth + 1, doc_to_page, image_to_page, out)?;
    }
    Ok(())
}

fn normalized_text(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for piece in node
        .descendants()
        .filter(Node::is_text)
        .filter_map(|n| n.text())
    {
        for word in piece.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}

fn is_xhtml_item(item: &ManifestItem) -> bool {
    let mt = item.media_type.to_ascii_lowercase();
    if mt == "application/xhtml+xml" || mt == "text/html" {
        return true;
    }
    if item.properties.split_ascii_whitespace().any(|p| p == "svg") {
        return true;
    }
    matches!(
        extension_of(&item.path).as_deref(),
        Some("xhtml" | "html" | "htm")
    )
}

fn is_raster_image(media_type: &str, path: &str) -> bool {
    let mt = media_type.to_ascii_lowercase();
    if mt.starts_with("image/") && mt != "image/svg+xml" {
        return true;
    }
    matches!(
        extension_of(path).as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "bmp"
                | "avif"
                | "heic"
                | "heif"
                | "jxl"
                | "tif"
                | "tiff"
        )
    )
}

fn is_any_image(media_type: &str, path: &str) -> bool {
    media_type.to_ascii_lowercase().starts_with("image/")
        || is_raster_image(media_type, path)
        || matches!(extension_of(path).as_deref(), Some("svg"))
}

fn extension_of(path: &str) -> Option<String> {
    let file = path.rsplit('/').next()?;
    let (_, ext) = file.rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}
