use std::sync::atomic::{AtomicU64, Ordering};

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, Entry, EntryKind, FormatProvider, FrameBuf, Limit,
    MediaClass, OutputContract, ProbeResult, ProviderError, ReadError, Session,
};

use crate::builder::{EpubZipBuilder, Storage, container_xml};
use crate::path::{
    has_uri_scheme, normalize_zip_path, percent_decode, resolve_relative, resolve_root_path,
};
use crate::xml::parse_xml;
use crate::zip::{MAX_CENTRAL_DIR_BYTES, MAX_ZIP_ENTRIES, ZipArchive, ZipEntry, read_exact_at};
use crate::{
    CANONICAL_SCORE, EpubProvider, HINTED_SCORE, ReadingDirection, TocEntry,
    extract_listed_metadata, parse_epub, probe_epub,
};

struct MemSource {
    bytes: Vec<u8>,
    bytes_read: AtomicU64,
    read_calls: AtomicU64,
}

impl MemSource {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            bytes_read: AtomicU64::new(0),
            read_calls: AtomicU64::new(0),
        }
    }
}

impl ByteSource for MemSource {
    fn len(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        self.read_calls.fetch_add(1, Ordering::Relaxed);
        let start = usize::try_from(offset)
            .unwrap_or(self.bytes.len())
            .min(self.bytes.len());
        let count = buf.len().min(self.bytes.len() - start);
        buf[..count].copy_from_slice(&self.bytes[start..start + count]);
        self.bytes_read.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

fn tiny_png(rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 2, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let pixels = [rgba; 4].concat();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    out
}

fn list_all_entries(session: &mut dyn Session, limit: u32) -> Vec<Entry> {
    let mut cursor = 0;
    let mut all = Vec::new();
    loop {
        let page = session.list(cursor, limit).unwrap();
        all.extend(page.entries);
        match page.next {
            Some(next) => {
                assert!(next > cursor);
                cursor = next;
            }
            None => return all,
        }
    }
}

/// Builds a rich EPUB 3 RTL manga fixture exercising non-alphabetical spine
/// order, `<svg><image xlink:href/href>`, multi-image `<img>` XHTML,
/// intra-page duplicate deduplication, direct image spine item, direct SVG
/// spine item, percent-encoded paths, text-only divider XHTML, `linear="no"`,
/// and nested EPUB 3 Nav TOC.
fn build_epub3_rtl_manga() -> (Vec<u8>, Vec<Vec<u8>>) {
    let img_cover = tiny_png([255, 0, 0, 255]);
    let img_ch1_1 = tiny_png([0, 255, 0, 255]);
    let img_ch1_2 = tiny_png([0, 0, 255, 255]);
    let img_ch1_3 = tiny_png([255, 255, 0, 255]);
    let img_ch2_1 = tiny_png([255, 0, 255, 255]);
    let img_direct = tiny_png([0, 255, 255, 255]);

    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Test Manga Vol. 1</dc:title>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="p_cover" href="text/z_cover.xhtml" media-type="application/xhtml+xml" properties="svg"/>
    <item id="p_divider" href="text/ch1_title.xhtml" media-type="application/xhtml+xml"/>
    <item id="p_ch1_multi" href="text/a_multi.xhtml" media-type="application/xhtml+xml"/>
    <item id="p_ch2" href="text/m_ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="p_direct" href="images/00_direct.png" media-type="image/png"/>
    <item id="p_notes" href="text/notes.xhtml" media-type="application/xhtml+xml"/>
    <item id="img_cover" href="images/z_cover.png" media-type="image/png"/>
    <item id="img_ch1_1" href="images/page%201.png" media-type="image/png"/>
    <item id="img_ch1_2" href="images/page%202.png" media-type="image/png"/>
    <item id="img_ch1_3" href="images/page%203.png" media-type="image/png"/>
    <item id="img_ch2_1" href="images/%E7%AC%AC2%E8%A9%B1.png" media-type="image/png"/>
  </manifest>
  <spine page-progression-direction="rtl">
    <itemref idref="p_cover"/>
    <itemref idref="p_divider"/>
    <itemref idref="p_ch1_multi"/>
    <itemref idref="p_ch2"/>
    <itemref idref="p_direct"/>
    <itemref idref="p_notes" linear="no"/>
  </spine>
</package>"#;

    let nav = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <head><title>Contents</title></head>
  <body>
    <nav epub:type="toc">
      <ol>
        <li><a href="text/z_cover.xhtml">Cover</a></li>
        <li>
          <a href="text/ch1_title.xhtml#top">Chapter 1:   Awakening</a>
          <ol>
            <li><a href="text/a_multi.xhtml">Scene 1.1</a></li>
          </ol>
        </li>
        <li><a href="text/m_ch2.xhtml">Chapter 2</a></li>
        <li><a href="images/00_direct.png">Bonus Art</a></li>
      </ol>
    </nav>
  </body>
</html>"#;

    // SVG wrapper with xlink:href AND duplicate fallback img -> deduplicated to 1 page!
    let cover_xhtml = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:xlink="http://www.w3.org/1999/xlink">
  <body>
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 2">
      <image xlink:href="../images/z_cover.png" width="2" height="2"/>
    </svg>
    <img src="../images/z_cover.png" alt="fallback"/>
    <img src="https://example.invalid/ignore-remote.png" alt="remote"/>
  </body>
</html>"#;

    // Text-only divider page (0 images; TOC targeting this must land on next page).
    let divider_xhtml = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body><h1>Chapter 1</h1></body>
</html>"#;

    // Multi-image XHTML preserving document order (img, SVG href, object image).
    let multi_xhtml = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body>
    <img src="../images/page%201.png"/>
    <svg xmlns="http://www.w3.org/2000/svg"><image href="../images/page%202.png"/></svg>
    <object type="image/png" data="../images/page%203.png"/>
  </body>
</html>"#;

    // Percent-encoded UTF-8 Japanese filename.
    let ch2_xhtml = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body><img src="../images/%E7%AC%AC2%E8%A9%B1.png"/></body>
</html>"#;

    // Non-linear notes page should be skipped.
    let notes_xhtml = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body><img src="../images/z_cover.png"/></body>
</html>"#;

    // Include font obfuscation encryption.xml (must NOT fail open).
    let encryption_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container"
            xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
  <enc:EncryptedData>
    <enc:EncryptionMethod Algorithm="http://www.idpf.org/2008/embedding"/>
    <enc:CipherData><enc:CipherReference URI="OEBPS/fonts/sample.otf"/></enc:CipherData>
  </enc:EncryptedData>
</encryption>"#;

    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("OEBPS/package.opf"),
            Storage::Deflated,
            0,
        )
        .add_entry(
            "META-INF/encryption.xml",
            encryption_xml.as_bytes(),
            Storage::Deflated,
            0,
        )
        .add_entry("OEBPS/package.opf", opf.as_bytes(), Storage::Deflated, 0)
        .add_entry("OEBPS/nav.xhtml", nav.as_bytes(), Storage::Deflated, 0)
        .add_entry(
            "OEBPS/text/z_cover.xhtml",
            cover_xhtml.as_bytes(),
            Storage::Deflated,
            0,
        )
        .add_entry(
            "OEBPS/text/ch1_title.xhtml",
            divider_xhtml.as_bytes(),
            Storage::Deflated,
            0,
        )
        .add_entry(
            "OEBPS/text/a_multi.xhtml",
            multi_xhtml.as_bytes(),
            Storage::Deflated,
            0,
        )
        .add_entry(
            "OEBPS/text/m_ch2.xhtml",
            ch2_xhtml.as_bytes(),
            Storage::Deflated,
            0,
        )
        .add_entry(
            "OEBPS/text/notes.xhtml",
            notes_xhtml.as_bytes(),
            Storage::Deflated,
            0,
        )
        .add_entry("OEBPS/images/z_cover.png", &img_cover, Storage::Stored, 0)
        .add_entry("OEBPS/images/page 1.png", &img_ch1_1, Storage::Deflated, 0)
        .add_entry("OEBPS/images/page 2.png", &img_ch1_2, Storage::Stored, 0)
        .add_entry("OEBPS/images/page 3.png", &img_ch1_3, Storage::Deflated, 0)
        .add_entry(
            "OEBPS/images/第2話.png",
            &img_ch2_1,
            Storage::Stored,
            1 << 11,
        )
        .add_entry(
            "OEBPS/images/00_direct.png",
            &img_direct,
            Storage::Deflated,
            0,
        );

    (
        zip.finish(),
        vec![
            img_cover, img_ch1_1, img_ch1_2, img_ch1_3, img_ch2_1, img_direct,
        ],
    )
}

fn build_epub2_ncx_artbook() -> Vec<u8> {
    let img_a = tiny_png([10, 20, 30, 255]);
    let img_b = tiny_png([40, 50, 60, 255]);

    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata/>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="p1" href="pages/p2.xhtml" media-type="application/xhtml+xml"/>
    <item id="p2" href="pages/p1.xhtml" media-type="application/xhtml+xml"/>
    <item id="i1" href="img/b.png" media-type="image/png"/>
    <item id="i2" href="img/a.png" media-type="image/png"/>
  </manifest>
  <spine toc="ncx" page-progression-direction="ltr">
    <itemref idref="p1"/>
    <itemref idref="p2"/>
  </spine>
</package>"#;

    let ncx = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE ncx PUBLIC "-//NISO//DTD ncx 2005-1//EN" "http://www.daisy.org/z3986/2005/ncx-2005-1.dtd">
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Part I: Landscapes</text></navLabel>
      <content src="pages/p2.xhtml#start"/>
      <navPoint id="np2" playOrder="2">
        <navLabel><text>Plate 2</text></navLabel>
        <content src="pages/p1.xhtml"/>
      </navPoint>
    </navPoint>
  </navMap>
</ncx>"#;

    let p1 = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <body><img src="../img/b.png"/></body>
</html>"#;

    let p2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body><img src="../img/a.png"/></body>
</html>"#;

    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("toc.ncx", ncx.as_bytes(), Storage::Deflated, 0)
        .add_entry("pages/p2.xhtml", p1.as_bytes(), Storage::Stored, 0)
        .add_entry("pages/p1.xhtml", p2.as_bytes(), Storage::Stored, 0)
        .add_entry("img/b.png", &img_a, Storage::Stored, 0)
        .add_entry("img/a.png", &img_b, Storage::Stored, 0);
    zip.finish()
}

#[test]
fn probe_detects_epubs_and_never_collides_with_cbz_or_zip() {
    let (epub_bytes, _) = build_epub3_rtl_manga();
    let verdict = probe_epub(&epub_bytes, None);
    assert_eq!(verdict.score, CANONICAL_SCORE);
    assert_eq!(verdict.media, MediaClass::Archive);
    assert_eq!(probe_epub(&epub_bytes, Some("manga.epub")), verdict);

    // Non-canonical EPUB (deflated mimetype) requires `.epub` hint.
    let mut deflated_mime = EpubZipBuilder::new();
    deflated_mime.add_entry("mimetype", b"application/epub+zip", Storage::Deflated, 0);
    let non_canonical = deflated_mime.finish();
    assert_eq!(probe_epub(&non_canonical, None), ProbeResult::NOT_MINE);
    assert_eq!(
        probe_epub(&non_canonical, Some("folder/Manga.EPUB")).score,
        HINTED_SCORE
    );

    // Plain CBZ/ZIP must NEVER match EPUB.
    let mut cbz = EpubZipBuilder::new();
    cbz.add_entry("001.png", b"png", Storage::Stored, 0);
    let cbz_bytes = cbz.finish();
    assert_eq!(
        probe_epub(&cbz_bytes, Some("comic.cbz")),
        ProbeResult::NOT_MINE
    );
    assert_eq!(
        probe_epub(&cbz_bytes, Some("archive.zip")),
        ProbeResult::NOT_MINE
    );
    assert_eq!(probe_epub(&cbz_bytes, None), ProbeResult::NOT_MINE);

    // ODT archive with a different uncompressed mimetype must NOT match EPUB.
    let mut odt = EpubZipBuilder::new();
    odt.add_entry(
        "mimetype",
        b"application/vnd.oasis.opendocument.text",
        Storage::Stored,
        0,
    );
    assert_eq!(
        probe_epub(&odt.finish(), Some("doc.odt")),
        ProbeResult::NOT_MINE
    );

    // Non-ZIP bytes even with `.epub` extension must NOT match.
    assert_eq!(
        probe_epub(b"not a zip at all", Some("fake.epub")),
        ProbeResult::NOT_MINE
    );
    // Truncated ZIP header with `.epub` hint gets hinted score; without hint NOT_MINE.
    assert_eq!(
        probe_epub(b"PK\x03\x04short", Some("cut.epub")).score,
        HINTED_SCORE
    );
    assert_eq!(probe_epub(b"PK\x03\x04short", None), ProbeResult::NOT_MINE);
}

#[test]
fn epub3_manga_preserves_spine_order_direction_toc_and_reads_members() {
    let (epub_bytes, expected_images) = build_epub3_rtl_manga();
    let mut provider = EpubProvider::default();
    assert_eq!(provider.info().id, EpubProvider::ID);
    assert_eq!(provider.info().extensions, ["epub"]);

    let mut session = provider.open(Box::new(MemSource::new(epub_bytes))).unwrap();
    assert_eq!(session.describe(), Err(ProviderError::Unsupported));
    let dummy_contract = OutputContract {
        size: lt_format_api::ExpectedSize::Exact {
            width: 1,
            height: 1,
        },
        format: lt_format_api::PixelFormat::Rgba8,
        alpha: lt_format_api::AlphaMode::Opaque,
        max_bytes: 4,
    };
    assert_eq!(
        session.decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut FrameBuf::new(dummy_contract)
        ),
        Err(ProviderError::Unsupported)
    );

    let entries = list_all_entries(&mut *session, 2);
    let page_names: Vec<String> = entries
        .iter()
        .filter(|e| e.kind == EntryKind::File)
        .map(|e| String::from_utf8(e.raw_name.clone()).unwrap())
        .collect();
    assert_eq!(
        page_names,
        [
            "OEBPS/images/z_cover.png",
            "OEBPS/images/page 1.png",
            "OEBPS/images/page 2.png",
            "OEBPS/images/page 3.png",
            "OEBPS/images/第2話.png",
            "OEBPS/images/00_direct.png",
        ]
    );

    let meta = extract_listed_metadata(&entries);
    assert_eq!(meta.direction, ReadingDirection::Rtl);
    assert_eq!(
        meta.chapters,
        vec![
            TocEntry {
                title: "Cover".into(),
                depth: 0,
                page_index: 0,
            },
            TocEntry {
                title: "Chapter 1: Awakening".into(),
                depth: 0,
                page_index: 1,
            },
            TocEntry {
                title: "Scene 1.1".into(),
                depth: 1,
                page_index: 1,
            },
            TocEntry {
                title: "Chapter 2".into(),
                depth: 0,
                page_index: 4,
            },
            TocEntry {
                title: "Bonus Art".into(),
                depth: 0,
                page_index: 5,
            },
        ]
    );

    for (idx, expected) in expected_images.iter().enumerate() {
        let bytes = session.read_member(idx as u64, 1 << 20).unwrap();
        assert_eq!(&bytes, expected, "page {idx} bytes match");
    }
    assert_eq!(
        session.read_member(0, 4),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert!(matches!(
        session.read_member(999, 1 << 20),
        Err(ProviderError::OutputRejected(_))
    ));
}

#[test]
fn open_reads_bounded_metadata_without_reading_large_image_payloads() {
    let huge_payload = vec![0xABu8; 256 << 10];
    let opf = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <manifest>
    <item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/>
    <item id="img" href="big.png" media-type="image/png"/>
  </manifest>
  <spine><itemref idref="p1"/></spine>
</package>"#;
    let xhtml =
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="big.png"/></body></html>"#;

    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("p1.xhtml", xhtml.as_bytes(), Storage::Stored, 0)
        .add_entry("big.png", &huge_payload, Storage::Stored, 0);
    let epub = zip.finish();
    let total_len = epub.len() as u64;

    let source = MemSource::new(epub);
    let doc = parse_epub(&source).unwrap();
    assert_eq!(doc.pages.len(), 1);
    assert_eq!(doc.direction, ReadingDirection::Default);
    let read = source.bytes_read.load(Ordering::Relaxed);
    assert!(
        read < total_len / 2,
        "open read {read} bytes out of {total_len}; must not read image payloads"
    );
}

#[test]
fn epub2_ncx_artbook_parses_doctype_ltr_and_nested_navpoints() {
    let epub = build_epub2_ncx_artbook();
    let doc = parse_epub(&MemSource::new(epub)).unwrap();
    assert_eq!(doc.direction, ReadingDirection::Ltr);
    let paths: Vec<&str> = doc.pages.iter().map(|p| p.archive_path.as_str()).collect();
    assert_eq!(paths, ["img/b.png", "img/a.png"]);
    assert_eq!(
        doc.toc,
        vec![
            TocEntry {
                title: "Part I: Landscapes".into(),
                depth: 0,
                page_index: 0,
            },
            TocEntry {
                title: "Plate 2".into(),
                depth: 1,
                page_index: 1,
            },
        ]
    );
}

#[test]
fn svg_spine_item_extracts_embedded_image_and_falls_back_for_pure_svg() {
    let img = tiny_png([1, 2, 3, 255]);
    let opf = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <manifest>
    <item id="s1" href="wrap.svg" media-type="image/svg+xml"/>
    <item id="s2" href="vector.svg" media-type="image/svg+xml"/>
    <item id="i1" href="raster.png" media-type="image/png"/>
  </manifest>
  <spine><itemref idref="s1"/><itemref idref="s2"/></spine>
</package>"#;
    let wrap_svg = r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="raster.png"/></svg>"#;
    let pure_svg =
        r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"/></svg>"#;

    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("wrap.svg", wrap_svg.as_bytes(), Storage::Stored, 0)
        .add_entry("vector.svg", pure_svg.as_bytes(), Storage::Stored, 0)
        .add_entry("raster.png", &img, Storage::Stored, 0);

    let doc = parse_epub(&MemSource::new(zip.finish())).unwrap();
    let paths: Vec<&str> = doc.pages.iter().map(|p| p.archive_path.as_str()).collect();
    assert_eq!(paths, ["raster.png", "vector.svg"]);
}

#[test]
fn hostile_xml_entity_expansion_and_corrupt_xml_are_rejected() {
    let billion_laughs = br#"<?xml version="1.0"?>
<!DOCTYPE lolz [
  <!ENTITY lol "lol">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
]>
<container><rootfiles><rootfile full-path="&lol2;"/></rootfiles></container>"#;
    assert!(matches!(
        parse_xml(billion_laughs, 1 << 20),
        Err(ProviderError::Corrupt(_))
    ));

    let xxe = br#"<?xml version="1.0"?>
<!DOCTYPE foo [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
<package>&xxe;</package>"#;
    assert!(matches!(
        parse_xml(xxe, 1 << 20),
        Err(ProviderError::Corrupt(_))
    ));

    // Put billion laughs inside an EPUB's container.xml.
    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry("META-INF/container.xml", billion_laughs, Storage::Stored, 0);
    assert!(matches!(
        parse_epub(&MemSource::new(zip.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // Corrupt OPF XML.
    let mut bad_opf = EpubZipBuilder::new();
    bad_opf
        .add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("bad.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("bad.opf", b"<package><unclosed", Storage::Stored, 0);
    assert!(matches!(
        parse_epub(&MemSource::new(bad_opf.finish())),
        Err(ProviderError::Corrupt(_))
    ));
}

#[test]
fn hostile_path_traversal_is_blocked_at_every_layer() {
    assert_eq!(percent_decode("a%20b").unwrap(), "a b");
    assert!(percent_decode("bad%2").is_err());
    assert!(percent_decode("bad%ZZ").is_err());
    assert!(percent_decode("%FF").is_err());
    assert_eq!(
        normalize_zip_path("OEBPS\\img\\1.png").as_deref(),
        Some("OEBPS/img/1.png")
    );
    assert_eq!(normalize_zip_path("../evil.png"), None);
    assert_eq!(normalize_zip_path("/abs.png"), None);
    assert_eq!(normalize_zip_path("a\0b.png"), None);
    assert!(resolve_root_path("https://evil/a.opf").is_err());
    assert!(resolve_root_path("../escape.opf").is_err());
    assert!(resolve_relative("OEBPS/p.xhtml", "../../etc/passwd").is_err());
    assert!(resolve_relative("OEBPS/p.xhtml", "/etc/passwd").is_err());
    assert_eq!(
        resolve_relative("OEBPS/p.xhtml", "https://example.com/a.png").unwrap(),
        None
    );

    // Traversal inside container.xml full-path.
    let mut z1 = EpubZipBuilder::new();
    z1.add_mimetype().add_entry(
        "META-INF/container.xml",
        &container_xml("../escape.opf"),
        Storage::Stored,
        0,
    );
    assert!(matches!(
        parse_epub(&MemSource::new(z1.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // Traversal inside XHTML <img src>.
    let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest><item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/></manifest>
      <spine><itemref idref="p1"/></spine>
    </package>"#;
    let evil_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="../../secret.png"/></body></html>"#;
    let mut z2 = EpubZipBuilder::new();
    z2.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("p1.xhtml", evil_xhtml.as_bytes(), Storage::Stored, 0);
    assert!(matches!(
        parse_epub(&MemSource::new(z2.finish())),
        Err(ProviderError::Corrupt(_))
    ));
}

#[test]
fn hostile_zip_bomb_encrypted_missing_spine_and_truncated_are_rejected() {
    // 1. Decompression bomb: forged uncompressed size of 100 bytes for a 5 MiB payload in OPF.
    let bomb_data = vec![b' '; 5 << 20];
    let mut bomb = EpubZipBuilder::new();
    bomb.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_forged_deflate("content.opf", &bomb_data, 100);
    let err = parse_epub(&MemSource::new(bomb.finish())).unwrap_err();
    assert!(
        matches!(
            err,
            ProviderError::Corrupt(_) | ProviderError::LimitExceeded(Limit::Memory)
        ),
        "unexpected bomb error: {err:?}"
    );

    // 2. Declared oversized OPF (> 4 MiB) rejected before inflation.
    let mut big_declared = EpubZipBuilder::new();
    big_declared
        .add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_forged_deflate("content.opf", b"<package/>", 10 << 20);
    assert_eq!(
        parse_epub(&MemSource::new(big_declared.finish())).unwrap_err(),
        ProviderError::LimitExceeded(Limit::Memory)
    );

    // 3. Encrypted ZIP entry (bit 0 set).
    let mut enc_zip = EpubZipBuilder::new();
    enc_zip.add_mimetype().add_entry(
        "META-INF/container.xml",
        &container_xml("content.opf"),
        Storage::Stored,
        1,
    );
    assert_eq!(
        parse_epub(&MemSource::new(enc_zip.finish())).unwrap_err(),
        ProviderError::PasswordRequired
    );

    // 4. DRM encryption.xml protecting an image page.
    let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest>
        <item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/>
        <item id="i1" href="p1.png" media-type="image/png"/>
      </manifest>
      <spine><itemref idref="p1"/></spine>
    </package>"#;
    let p1 =
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="p1.png"/></body></html>"#;
    let drm = r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container"
      xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
      <enc:EncryptedData>
        <enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/>
        <enc:CipherData><enc:CipherReference URI="p1.png"/></enc:CipherData>
      </enc:EncryptedData>
    </encryption>"#;
    let mut enc_drm = EpubZipBuilder::new();
    enc_drm
        .add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry(
            "META-INF/encryption.xml",
            drm.as_bytes(),
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("p1.xhtml", p1.as_bytes(), Storage::Stored, 0)
        .add_entry("p1.png", b"ciphertext", Storage::Stored, 0);
    assert_eq!(
        parse_epub(&MemSource::new(enc_drm.finish())).unwrap_err(),
        ProviderError::PasswordRequired
    );

    // 5. Missing spine target.
    let mut missing = EpubZipBuilder::new();
    missing
        .add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0);
    assert!(matches!(
        parse_epub(&MemSource::new(missing.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // 6. Truncated ZIP.
    let (valid, _) = build_epub3_rtl_manga();
    let cut = valid[..valid.len() / 2].to_vec();
    assert_eq!(
        parse_epub(&MemSource::new(cut)).unwrap_err(),
        ProviderError::Truncated
    );

    // 7. Plain ZIP without mimetype/container.xml -> Unsupported (lets ZipProvider handle it).
    let mut plain_zip = EpubZipBuilder::new();
    plain_zip.add_entry("001.png", b"png", Storage::Stored, 0);
    assert_eq!(
        parse_epub(&MemSource::new(plain_zip.finish())).unwrap_err(),
        ProviderError::Unsupported
    );

    // 8. EPUB mimetype present but container.xml missing -> Corrupt.
    let mut no_container = EpubZipBuilder::new();
    no_container.add_mimetype();
    assert!(matches!(
        parse_epub(&MemSource::new(no_container.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // 9. Non-ZIP bytes -> Unsupported.
    assert_eq!(
        parse_epub(&MemSource::new(b"hello world".to_vec())).unwrap_err(),
        ProviderError::Unsupported
    );
}

#[test]
fn xml_edge_cases_and_internal_dtd_subsets_are_handled() {
    // UTF-8 BOM is accepted.
    let bom_xml = "\u{feff}<root><child/></root>".as_bytes();
    assert_eq!(
        parse_xml(bom_xml, 1024)
            .unwrap()
            .root_element()
            .tag_name()
            .name(),
        "root"
    );

    // Byte cap rejects oversized XML before parsing.
    assert_eq!(
        parse_xml(b"<root/>", 2).unwrap_err(),
        ProviderError::LimitExceeded(Limit::Memory)
    );

    // Invalid UTF-8 rejected.
    assert!(matches!(
        parse_xml(&[0xFF, 0xFE], 1024),
        Err(ProviderError::Corrupt(_))
    ));

    // Internal DTD subset without `<!ENTITY` is still rejected.
    let subset = br#"<!DOCTYPE root [ <!ELEMENT root EMPTY> ]><root/>"#;
    assert!(matches!(
        parse_xml(subset, 1024),
        Err(ProviderError::Corrupt(_))
    ));

    // Quoted `[` inside a PUBLIC identifier is NOT misidentified as an internal subset.
    let quoted_bracket = br#"<!DOCTYPE html PUBLIC "-//W3C//DTD [XHTML] 1.1//EN" "http://example.invalid/x.dtd"><html/>"#;
    assert!(parse_xml(quoted_bracket, 1024).is_ok());
}

#[test]
fn zip_crc_mismatch_and_epub_toc_fallbacks_are_covered() {
    // CRC mismatch in a stored member is caught.
    let (mut valid, _) = build_epub3_rtl_manga();
    // Flip a byte inside `OEBPS/images/z_cover.png` PNG header or `mimetype` payload?
    // Build a minimal EPUB with a stored OPF and corrupt one byte of its body.
    let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest>
        <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
        <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
        <item id="p1" href="p1.png" media-type="image/png"/>
      </manifest>
      <spine page-progression-direction="default">
        <itemref idref="p1"/>
      </spine>
    </package>"#;
    // Nav without `epub:type="toc"` -> falls back to NCX via media-type!
    let nav_no_toc = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><nav role="doc-landmarks"><ol/></nav></body></html>"#;
    let ncx = r#"<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/">
      <navMap>
        <navPoint id="n1"><navLabel><text>Fallback Chapter</text></navLabel><content src="p1.png"/></navPoint>
      </navMap>
    </ncx>"#;

    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("nav.xhtml", nav_no_toc.as_bytes(), Storage::Stored, 0)
        .add_entry("toc.ncx", ncx.as_bytes(), Storage::Stored, 0)
        .add_entry("p1.png", &tiny_png([7, 8, 9, 255]), Storage::Stored, 0);
    let epub = zip.finish();

    let mut provider = EpubProvider::default();
    let mut session = provider
        .open(Box::new(MemSource::new(epub.clone())))
        .unwrap();
    // `limit == 0` and cursor past end return empty page with `next = None`.
    assert_eq!(session.list(0, 0).unwrap().next, None);
    assert!(session.list(100, 10).unwrap().entries.is_empty());
    let entries = list_all_entries(&mut *session, 10);
    let meta = extract_listed_metadata(&entries);
    assert_eq!(meta.direction, ReadingDirection::Default);
    assert_eq!(
        meta.chapters,
        vec![TocEntry {
            title: "Fallback Chapter".into(),
            depth: 0,
            page_index: 0,
        }]
    );

    // Flip a byte inside the stored `content.opf` payload to trigger CRC mismatch.
    let needle = b"Fallback";
    let mut damaged = epub;
    let pos = damaged
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    damaged[pos] ^= 0x01;
    assert!(matches!(
        parse_epub(&MemSource::new(damaged)),
        Err(ProviderError::Corrupt(_))
    ));

    // Sanity check `EpubProvider::probe` on valid bytes.
    valid.truncate(128);
    assert_eq!(provider.probe(&valid, None).unwrap().score, CANONICAL_SCORE);
}

#[test]
fn zip64_epub_role_doc_toc_and_unknown_length_source_are_handled() {
    struct UnknownLen;
    impl ByteSource for UnknownLen {
        fn len(&self) -> Option<u64> {
            None
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
            Ok(0)
        }
    }
    assert_eq!(
        parse_epub(&UnknownLen).unwrap_err(),
        ProviderError::Unsupported
    );

    // Pure fragment link resolves to base file itself.
    assert_eq!(
        resolve_relative("OEBPS/p1.xhtml", "#top")
            .unwrap()
            .as_deref(),
        Some("OEBPS/p1.xhtml")
    );
    assert_eq!(resolve_relative("OEBPS/p1.xhtml", "   ").unwrap(), None);

    // Container XML without media-type attribute uses fallback rootfile, and
    // Nav uses `role="doc-toc"` instead of `epub:type="toc"`, packaged as ZIP64.
    let container = br#"<container version="1.0"><rootfiles><rootfile full-path="pkg.opf"/></rootfiles></container>"#;
    let opf = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest>
        <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
        <item id="p1" href="p1.png" media-type="image/png"/>
      </manifest>
      <spine page-progression-direction="rtl">
        <itemref idref="p1"/>
      </spine>
    </package>"#;
    let nav = br#"<html xmlns="http://www.w3.org/1999/xhtml">
      <body><nav role="doc-toc"><ol><li><a href="p1.png">ZIP64 Page</a></li></ol></nav></body>
    </html>"#;
    let png = tiny_png([12, 34, 56, 255]);

    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry("META-INF/container.xml", container, Storage::Stored, 0)
        .add_entry("pkg.opf", opf, Storage::Deflated, 0)
        .add_entry("nav.xhtml", nav, Storage::Deflated, 0)
        .add_entry("p1.png", &png, Storage::Stored, 0);
    let zip64_bytes = zip.finish_zip64();

    let doc = parse_epub(&MemSource::new(zip64_bytes.clone())).unwrap();
    assert_eq!(doc.direction, ReadingDirection::Rtl);
    assert_eq!(doc.pages.len(), 1);
    assert_eq!(doc.pages[0].archive_path, "p1.png");
    assert_eq!(
        doc.toc,
        vec![TocEntry {
            title: "ZIP64 Page".into(),
            depth: 0,
            page_index: 0,
        }]
    );
    let mut session = EpubProvider::default()
        .open(Box::new(MemSource::new(zip64_bytes)))
        .unwrap();
    assert_eq!(session.read_member(0, 1 << 20).unwrap(), png);
}

fn minimal_epub_with_encryption(encryption_xml: &str) -> Vec<u8> {
    let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest>
        <item id="p1" href="text/p1.xhtml" media-type="application/xhtml+xml"/>
        <item id="i1" href="images/page.png" media-type="image/png"/>
      </manifest>
      <spine><itemref idref="p1"/></spine>
    </package>"#;
    let p1 = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="../images/page.png"/></body></html>"#;
    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("OEBPS/content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry(
            "META-INF/encryption.xml",
            encryption_xml.as_bytes(),
            Storage::Stored,
            0,
        )
        .add_entry("OEBPS/content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("OEBPS/text/p1.xhtml", p1.as_bytes(), Storage::Stored, 0)
        .add_entry(
            "OEBPS/images/page.png",
            &tiny_png([10, 20, 30, 255]),
            Storage::Stored,
            0,
        );
    zip.finish()
}

#[test]
fn encryption_xml_resolves_leading_slash_and_fails_closed_on_malformed_uris() {
    let make_xml = |uri: &str| {
        format!(
            r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container"
              xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
              <enc:EncryptedData>
                <enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/>
                <enc:CipherData><enc:CipherReference URI="{uri}"/></enc:CipherData>
              </enc:EncryptedData>
            </encryption>"#
        )
    };

    // Leading slash resolves relative to container root and blocks the referenced image.
    assert_eq!(
        parse_epub(&MemSource::new(minimal_epub_with_encryption(&make_xml(
            "/OEBPS/images/page.png"
        ))))
        .unwrap_err(),
        ProviderError::PasswordRequired
    );

    // Escaping, scheme-prefixed, double-slash, and empty URIs fail closed as PasswordRequired.
    for uri in [
        "../page.png",
        "%2e%2e/page.png",
        "file:///OEBPS/images/page.png",
        "//OEBPS/images/page.png",
        "",
        "/",
    ] {
        assert_eq!(
            parse_epub(&MemSource::new(minimal_epub_with_encryption(&make_xml(
                uri
            ))))
            .unwrap_err(),
            ProviderError::PasswordRequired,
            "URI `{uri}` must fail closed as PasswordRequired"
        );
    }
}

#[test]
fn font_obfuscation_skips_only_genuine_fonts_and_rejects_obfuscated_content() {
    let make_xml = |algo: &str, uri: &str| {
        format!(
            r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container"
              xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
              <enc:EncryptedData>
                <enc:EncryptionMethod Algorithm="{algo}"/>
                <enc:CipherData><enc:CipherReference URI="{uri}"/></enc:CipherData>
              </enc:EncryptedData>
            </encryption>"#
        )
    };

    // Genuine obfuscated font targets (IDPF and Adobe) open cleanly.
    for (algo, uri) in [
        ("http://www.idpf.org/2008/embedding", "OEBPS/fonts/a.otf"),
        ("http://www.idpf.org/2008/embedding", "/OEBPS/fonts/b.woff2"),
        ("http://ns.adobe.com/pdf/enc#RC", "OEBPS/fonts/c.ttf"),
        ("http://ns.adobe.com/pdf/enc#RC", "OEBPS/fonts/d.woff"),
        ("http://www.idpf.org/2008/embedding", "OEBPS/fonts/e.ttc"),
    ] {
        let doc = parse_epub(&MemSource::new(minimal_epub_with_encryption(&make_xml(
            algo, uri,
        ))))
        .unwrap();
        assert_eq!(doc.pages.len(), 1);
    }

    // Font obfuscation algorithm targeting non-font content (image, OPF, XHTML)
    // or an unresolvable URI must still reject with PasswordRequired.
    for (algo, uri) in [
        (
            "http://www.idpf.org/2008/embedding",
            "OEBPS/images/page.png",
        ),
        ("http://ns.adobe.com/pdf/enc#RC", "/OEBPS/images/page.png"),
        ("http://www.idpf.org/2008/embedding", "OEBPS/content.opf"),
        ("http://www.idpf.org/2008/embedding", "OEBPS/text/p1.xhtml"),
        ("http://www.idpf.org/2008/embedding", "../fonts/a.otf"),
    ] {
        assert_eq!(
            parse_epub(&MemSource::new(minimal_epub_with_encryption(&make_xml(
                algo, uri
            ))))
            .unwrap_err(),
            ProviderError::PasswordRequired,
            "({algo}, {uri}) must reject as PasswordRequired"
        );
    }
}

#[test]
fn duplicate_normalized_zip_paths_are_rejected_as_corrupt() {
    let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest><item id="i1" href="page.png" media-type="image/png"/></manifest>
      <spine><itemref idref="i1"/></spine>
    </package>"#;
    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        // Earlier cleartext-looking entry colliding with authoritative encryption.xml.
        .add_entry(
            "META-INF/./encryption.xml",
            b"<encryption/>",
            Storage::Stored,
            0,
        )
        .add_entry(
            "META-INF/encryption.xml",
            b"<encryption/>",
            Storage::Stored,
            0,
        )
        .add_entry("content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("page.png", &tiny_png([1, 2, 3, 255]), Storage::Stored, 0);
    assert!(matches!(
        parse_epub(&MemSource::new(zip.finish())),
        Err(ProviderError::Corrupt(msg)) if msg.contains("duplicate normalized ZIP entry path")
    ));

    // Backslash/slash normalized path collision is also rejected.
    let mut slash_collision = EpubZipBuilder::new();
    slash_collision
        .add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("OEBPS/content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("OEBPS\\content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("OEBPS/content.opf", opf.as_bytes(), Storage::Stored, 0);
    assert!(matches!(
        parse_epub(&MemSource::new(slash_collision.finish())),
        Err(ProviderError::Corrupt(msg)) if msg.contains("duplicate normalized ZIP entry path")
    ));
}

#[test]
fn probe_and_path_edge_cases_are_handled() {
    // Probe: truncated filename in 30+ byte local header.
    let mut trunc_name = vec![0u8; 34];
    trunc_name[..4].copy_from_slice(b"PK\x03\x04");
    trunc_name[26..28].copy_from_slice(&20u16.to_le_bytes());
    assert_eq!(probe_epub(&trunc_name, None), ProbeResult::NOT_MINE);

    // Probe: data-descriptor variant (flag bit 3, compressed_size == 0) with stored mimetype.
    let mut dd_epub = vec![0u8; 30];
    dd_epub[..4].copy_from_slice(b"PK\x03\x04");
    dd_epub[6..8].copy_from_slice(&(1u16 << 3).to_le_bytes());
    dd_epub[26..28].copy_from_slice(&8u16.to_le_bytes());
    dd_epub.extend_from_slice(b"mimetype");
    dd_epub.extend_from_slice(b"application/epub+zip");
    assert_eq!(probe_epub(&dd_epub, None).score, CANONICAL_SCORE);

    // Probe: truncated mimetype payload (declared compressed_size exceeds head).
    let mut trunc_payload = vec![0u8; 30];
    trunc_payload[..4].copy_from_slice(b"PK\x03\x04");
    trunc_payload[18..22].copy_from_slice(&20u32.to_le_bytes());
    trunc_payload[26..28].copy_from_slice(&8u16.to_le_bytes());
    trunc_payload.extend_from_slice(b"mimetype");
    trunc_payload.extend_from_slice(b"application/");
    assert_eq!(probe_epub(&trunc_payload, None), ProbeResult::NOT_MINE);
    // Probe: name hint without an extension does not match `.epub`.
    assert_eq!(
        probe_epub(&trunc_payload, Some("noextension")),
        ProbeResult::NOT_MINE
    );

    // Path edge cases: empty normalized segments, empty scheme, empty/fragment root path,
    // percent-encoded NUL, repeated slashes in base, dot segments, and resolving to root.
    assert_eq!(normalize_zip_path("."), None);
    assert_eq!(normalize_zip_path("./"), None);
    assert!(!has_uri_scheme(":noscheme"));
    assert!(resolve_root_path("   ").is_err());
    assert!(resolve_root_path("#fragment-only").is_err());
    assert!(resolve_relative("OEBPS/p.xhtml", "img%00.png").is_err());
    assert_eq!(
        resolve_relative("a//b/p.xhtml", "./c.png")
            .unwrap()
            .as_deref(),
        Some("a/b/c.png")
    );
    assert!(resolve_relative("OEBPS/p.xhtml", "..").is_err());
}

fn make_eocd(this_disk: u16, cd_disk: u16, count: u16, cd_size: u32, cd_offset: u32) -> Vec<u8> {
    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(b"PK\x05\x06");
    eocd.extend_from_slice(&this_disk.to_le_bytes());
    eocd.extend_from_slice(&cd_disk.to_le_bytes());
    eocd.extend_from_slice(&count.to_le_bytes());
    eocd.extend_from_slice(&count.to_le_bytes());
    eocd.extend_from_slice(&cd_size.to_le_bytes());
    eocd.extend_from_slice(&cd_offset.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    eocd
}

fn make_zip64_record(
    this_disk: u32,
    cd_disk: u32,
    on_disk: u64,
    total: u64,
    cd_size: u64,
    cd_offset: u64,
) -> Vec<u8> {
    let mut rec = Vec::with_capacity(56);
    rec.extend_from_slice(b"PK\x06\x06");
    rec.extend_from_slice(&44u64.to_le_bytes());
    rec.extend_from_slice(&45u16.to_le_bytes());
    rec.extend_from_slice(&45u16.to_le_bytes());
    rec.extend_from_slice(&this_disk.to_le_bytes());
    rec.extend_from_slice(&cd_disk.to_le_bytes());
    rec.extend_from_slice(&on_disk.to_le_bytes());
    rec.extend_from_slice(&total.to_le_bytes());
    rec.extend_from_slice(&cd_size.to_le_bytes());
    rec.extend_from_slice(&cd_offset.to_le_bytes());
    rec
}

fn make_zip64_locator(disk: u32, record_offset: u64, total_disks: u32) -> Vec<u8> {
    let mut loc = Vec::with_capacity(20);
    loc.extend_from_slice(b"PK\x06\x07");
    loc.extend_from_slice(&disk.to_le_bytes());
    loc.extend_from_slice(&record_offset.to_le_bytes());
    loc.extend_from_slice(&total_disks.to_le_bytes());
    loc
}

fn make_cd_entry(
    method: u16,
    compressed: u32,
    uncompressed: u32,
    disk: u16,
    header_offset: u32,
    name: &[u8],
    extra: &[u8],
) -> Vec<u8> {
    let mut cd = Vec::with_capacity(46 + name.len() + extra.len());
    cd.extend_from_slice(b"PK\x01\x02");
    cd.extend_from_slice(&45u16.to_le_bytes());
    cd.extend_from_slice(&45u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&method.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&compressed.to_le_bytes());
    cd.extend_from_slice(&uncompressed.to_le_bytes());
    cd.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
    cd.extend_from_slice(&u16::try_from(extra.len()).unwrap().to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&disk.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&header_offset.to_le_bytes());
    cd.extend_from_slice(name);
    cd.extend_from_slice(extra);
    cd
}

/// Sparse virtual source serving `tail` at the end of a `total_len`-byte file.
struct TailSource {
    total_len: u64,
    tail: Vec<u8>,
}

impl ByteSource for TailSource {
    fn len(&self) -> Option<u64> {
        Some(self.total_len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if offset >= self.total_len {
            return Ok(0);
        }
        let avail = usize::try_from(self.total_len - offset)
            .unwrap_or(buf.len())
            .min(buf.len());
        buf[..avail].fill(0);
        let tail_start = self.total_len - self.tail.len() as u64;
        let read_end = offset + avail as u64;
        if read_end > tail_start {
            let from = offset.max(tail_start);
            let to = read_end.min(self.total_len);
            let src_start = usize::try_from(from - tail_start).unwrap();
            let dst_start = usize::try_from(from - offset).unwrap();
            let len = usize::try_from(to - from).unwrap();
            buf[dst_start..dst_start + len].copy_from_slice(&self.tail[src_start..src_start + len]);
        }
        Ok(avail)
    }
}

#[test]
fn zip_eocd_and_zip64_error_paths_are_validated() {
    // Too short (< 4 bytes) -> Unsupported.
    assert_eq!(
        ZipArchive::open(&MemSource::new(b"PK".to_vec())).unwrap_err(),
        ProviderError::Unsupported
    );

    // IO failure while checking missing_end_record propagates as Truncated.
    struct FailingShortSource;
    impl ByteSource for FailingShortSource {
        fn len(&self) -> Option<u64> {
            Some(10)
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
            Err(ReadError::Io("disk error".into()))
        }
    }
    assert_eq!(
        ZipArchive::open(&FailingShortSource).unwrap_err(),
        ProviderError::Truncated
    );

    // Multi-disk EOCD -> Unsupported.
    assert_eq!(
        ZipArchive::open(&MemSource::new(make_eocd(1, 0, 0, 0, 0))).unwrap_err(),
        ProviderError::Unsupported
    );

    // EOCD with 0xFFFF_FFFF sentinel and eocd_start < 20 (no room for ZIP64 locator) -> Corrupt.
    assert!(matches!(
        ZipArchive::open(&MemSource::new(make_eocd(0, 0, 0, u32::MAX, 0))),
        Err(ProviderError::Corrupt(_))
    ));

    // EOCD with 0xFFFF_FFFF sentinel preceded by 20 zero bytes (no ZIP64 locator sig) -> Corrupt.
    let mut no_locator = vec![0u8; 20];
    no_locator.extend_from_slice(&make_eocd(0, 0, 0, u32::MAX, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(no_locator)),
        Err(ProviderError::Corrupt(_))
    ));

    // Directory extends past EOCD -> Corrupt.
    assert!(matches!(
        ZipArchive::open(&MemSource::new(make_eocd(0, 0, 0, 100, 10))),
        Err(ProviderError::Corrupt(_))
    ));

    // Entry count cannot fit in directory size -> Corrupt.
    let mut too_many_for_size = vec![0u8; 64];
    too_many_for_size.extend_from_slice(&make_eocd(0, 0, 5, 46, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(too_many_for_size)),
        Err(ProviderError::Corrupt(_))
    ));

    // ZIP64 locator on another disk -> Unsupported.
    let mut bad_loc_disk = make_zip64_record(0, 0, 0, 0, 0, 0);
    bad_loc_disk.extend_from_slice(&make_zip64_locator(1, 0, 2));
    bad_loc_disk.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    assert_eq!(
        ZipArchive::open(&MemSource::new(bad_loc_disk)).unwrap_err(),
        ProviderError::Unsupported
    );

    // ZIP64 locator pointing outside archive -> Corrupt.
    let mut bad_loc_offset = make_zip64_record(0, 0, 0, 0, 0, 0);
    bad_loc_offset.extend_from_slice(&make_zip64_locator(0, 500, 1));
    bad_loc_offset.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(bad_loc_offset)),
        Err(ProviderError::Corrupt(_))
    ));

    // ZIP64 end record with bad signature -> Corrupt.
    let mut bad_rec_sig = make_zip64_record(0, 0, 0, 0, 0, 0);
    bad_rec_sig[0..4].copy_from_slice(b"XXXX");
    bad_rec_sig.extend_from_slice(&make_zip64_locator(0, 0, 1));
    bad_rec_sig.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(bad_rec_sig)),
        Err(ProviderError::Corrupt(_))
    ));

    // ZIP64 end record multi-disk -> Unsupported.
    let mut bad_rec_disk = make_zip64_record(1, 0, 0, 0, 0, 0);
    bad_rec_disk.extend_from_slice(&make_zip64_locator(0, 0, 1));
    bad_rec_disk.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    assert_eq!(
        ZipArchive::open(&MemSource::new(bad_rec_disk)).unwrap_err(),
        ProviderError::Unsupported
    );

    // ZIP64 end record disagreeing counts -> Corrupt.
    let mut bad_rec_count = make_zip64_record(0, 0, 1, 2, 0, 0);
    bad_rec_count.extend_from_slice(&make_zip64_locator(0, 0, 1));
    bad_rec_count.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(bad_rec_count)),
        Err(ProviderError::Corrupt(_))
    ));

    // ZIP64 directory span overflow (`offset + size` overflows u64) -> Corrupt.
    let mut span_overflow = make_zip64_record(0, 0, 0, 0, 10, u64::MAX);
    span_overflow.extend_from_slice(&make_zip64_locator(0, 0, 1));
    span_overflow.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(span_overflow)),
        Err(ProviderError::Corrupt(_))
    ));

    // Exceeding MAX_ZIP_ENTRIES via virtual tail source -> LimitExceeded(Entries).
    let over_entries = MAX_ZIP_ENTRIES + 1;
    let cd_size_entries = over_entries * 46;
    let rec_offset_entries = cd_size_entries;
    let mut tail_entries = make_zip64_record(0, 0, over_entries, over_entries, cd_size_entries, 0);
    tail_entries.extend_from_slice(&make_zip64_locator(0, rec_offset_entries, 1));
    tail_entries.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    let total_entries = rec_offset_entries + tail_entries.len() as u64;
    assert_eq!(
        ZipArchive::open(&TailSource {
            total_len: total_entries,
            tail: tail_entries,
        })
        .unwrap_err(),
        ProviderError::LimitExceeded(Limit::Entries)
    );

    // Exceeding MAX_CENTRAL_DIR_BYTES via virtual tail source -> LimitExceeded(Memory).
    let over_cd_bytes = MAX_CENTRAL_DIR_BYTES + 1;
    let mut tail_mem = make_zip64_record(0, 0, 1, 1, over_cd_bytes, 0);
    tail_mem.extend_from_slice(&make_zip64_locator(0, over_cd_bytes, 1));
    tail_mem.extend_from_slice(&make_eocd(0, 0, u16::MAX, u32::MAX, u32::MAX));
    let total_mem = over_cd_bytes + tail_mem.len() as u64;
    assert_eq!(
        ZipArchive::open(&TailSource {
            total_len: total_mem,
            tail: tail_mem,
        })
        .unwrap_err(),
        ProviderError::LimitExceeded(Limit::Memory)
    );
}

#[test]
fn zip_central_entry_and_extra_field_edge_cases_are_validated() {
    // 1. Bad central directory entry signature -> Corrupt.
    let mut bad_sig = vec![0u8; 46];
    bad_sig.extend_from_slice(&make_eocd(0, 0, 1, 46, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(bad_sig)),
        Err(ProviderError::Corrupt(_))
    ));

    // 2. Entry name exceeding MAX_ENTRY_NAME_BYTES -> LimitExceeded(Memory).
    let long_name = vec![b'a'; 5000];
    let mut long_cd = make_cd_entry(0, 0, 0, 0, 0, &long_name, &[]);
    let cd_len = u32::try_from(long_cd.len()).unwrap();
    long_cd.extend_from_slice(&make_eocd(0, 0, 1, cd_len, 0));
    assert_eq!(
        ZipArchive::open(&MemSource::new(long_cd)).unwrap_err(),
        ProviderError::LimitExceeded(Limit::Memory)
    );

    // 3. Central directory entry runs past directory end (ensure_window fails).
    let mut trunc_cd = make_cd_entry(0, 0, 0, 0, 0, b"abcdefghij", &[]);
    trunc_cd.truncate(48); // header claims 10-byte name, only 2 bytes present
    trunc_cd.extend_from_slice(&make_eocd(0, 0, 1, 48, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(trunc_cd)),
        Err(ProviderError::Corrupt(_))
    ));

    // 4. Hidden extra entry past announced count -> Corrupt.
    let mut hidden = make_cd_entry(0, 0, 0, 0, 0, b"a.txt", &[]);
    hidden.extend_from_slice(&make_cd_entry(0, 0, 0, 0, 0, b"b.txt", &[]));
    let hidden_len = u32::try_from(hidden.len()).unwrap();
    hidden.extend_from_slice(&make_eocd(0, 0, 1, hidden_len, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(hidden)),
        Err(ProviderError::Corrupt(_))
    ));

    // 5. Entry on another disk -> Unsupported.
    let mut multi_disk = make_cd_entry(0, 0, 0, 1, 0, b"a.txt", &[]);
    let md_len = u32::try_from(multi_disk.len()).unwrap();
    multi_disk.extend_from_slice(&make_eocd(0, 0, 1, md_len, 0));
    assert_eq!(
        ZipArchive::open(&MemSource::new(multi_disk)).unwrap_err(),
        ProviderError::Unsupported
    );

    // 6. Directory entry ending in `/` is indexed with `path = None`.
    let mut dir_only = make_cd_entry(0, 0, 0, 0, 0, b"OEBPS/", &[]);
    let dir_len = u32::try_from(dir_only.len()).unwrap();
    dir_only.extend_from_slice(&make_eocd(0, 0, 1, dir_len, 0));
    let archive = ZipArchive::open(&MemSource::new(dir_only)).unwrap();
    assert!(!archive.contains_path("OEBPS"));

    // 7. Extra field block overrun -> Corrupt.
    let bad_extra = [0x55u8, 0x54, 0x20, 0x00, 0x01]; // claims 32 bytes, only 1 follows
    let mut overrun = make_cd_entry(0, u32::MAX, 0, 0, 0, b"a", &bad_extra);
    let overrun_len = u32::try_from(overrun.len()).unwrap();
    overrun.extend_from_slice(&make_eocd(0, 0, 1, overrun_len, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(overrun)),
        Err(ProviderError::Corrupt(_))
    ));

    // 8. Non-ZIP64 extra skipped, then missing ZIP64 extra -> Corrupt.
    let other_extra = [0x55u8, 0x54, 0x02, 0x00, 0xAA, 0xBB];
    let mut missing_z64 = make_cd_entry(0, u32::MAX, 0, 0, 0, b"a", &other_extra);
    let mz_len = u32::try_from(missing_z64.len()).unwrap();
    missing_z64.extend_from_slice(&make_eocd(0, 0, 1, mz_len, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(missing_z64)),
        Err(ProviderError::Corrupt(_))
    ));

    // 9. ZIP64 extra too short for u64 -> Corrupt.
    let short_u64 = [0x01u8, 0x00, 0x04, 0x00, 1, 2, 3, 4];
    let mut su64 = make_cd_entry(0, 0, u32::MAX, 0, 0, b"a", &short_u64);
    let su64_len = u32::try_from(su64.len()).unwrap();
    su64.extend_from_slice(&make_eocd(0, 0, 1, su64_len, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(su64)),
        Err(ProviderError::Corrupt(_))
    ));

    // 10. ZIP64 extra too short for u32 disk field -> Corrupt.
    let short_u32 = [0x01u8, 0x00, 0x02, 0x00, 0, 0];
    let mut su32 = make_cd_entry(0, 0, 0, u16::MAX, 0, b"a", &short_u32);
    let su32_len = u32::try_from(su32.len()).unwrap();
    su32.extend_from_slice(&make_eocd(0, 0, 1, su32_len, 0));
    assert!(matches!(
        ZipArchive::open(&MemSource::new(su32)),
        Err(ProviderError::Corrupt(_))
    ));
}

#[test]
fn zip_read_member_and_deflate_error_paths_are_validated() {
    let base_entry = ZipEntry {
        path: Some("x".into()),
        flags: 0,
        method: 0,
        crc32: 0,
        compressed_size: 4,
        uncompressed_size: 4,
        header_offset: 0,
    };

    // Stored size mismatch -> Corrupt.
    let mut stored_mismatch = base_entry.clone();
    stored_mismatch.compressed_size = 2;
    assert!(matches!(
        ZipArchive::read_member(&MemSource::new(vec![0; 64]), &stored_mismatch, 64),
        Err(ProviderError::Corrupt(_))
    ));

    // Unsupported compression method (12 = bzip2) -> Unsupported.
    let mut bad_method = base_entry.clone();
    bad_method.method = 12;
    assert_eq!(
        ZipArchive::read_member(&MemSource::new(vec![0; 64]), &bad_method, 64).unwrap_err(),
        ProviderError::Unsupported
    );

    // Local header past end of archive -> Corrupt.
    let mut past_eof = base_entry.clone();
    past_eof.header_offset = 60;
    assert!(matches!(
        ZipArchive::read_member(&MemSource::new(vec![0; 64]), &past_eof, 64),
        Err(ProviderError::Corrupt(_))
    ));

    // Bad local header signature -> Corrupt.
    assert!(matches!(
        ZipArchive::read_member(&MemSource::new(vec![0; 64]), &base_entry, 64),
        Err(ProviderError::Corrupt(_))
    ));

    // Local vs central compression method mismatch -> Corrupt.
    let mut local_diff_method = vec![0u8; 64];
    local_diff_method[..4].copy_from_slice(b"PK\x03\x04");
    local_diff_method[8..10].copy_from_slice(&8u16.to_le_bytes());
    assert!(matches!(
        ZipArchive::read_member(&MemSource::new(local_diff_method), &base_entry, 64),
        Err(ProviderError::Corrupt(_))
    ));

    // Member data span runs past end of archive -> Corrupt.
    let mut local_past_end = vec![0u8; 32];
    local_past_end[..4].copy_from_slice(b"PK\x03\x04");
    assert!(matches!(
        ZipArchive::read_member(&MemSource::new(local_past_end), &base_entry, 64),
        Err(ProviderError::Corrupt(_))
    ));

    // `read_exact_at` hitting EOF returns Truncated.
    let mut buf = [0u8; 8];
    assert_eq!(
        read_exact_at(&MemSource::new(vec![1, 2, 3]), 0, &mut buf).unwrap_err(),
        ProviderError::Truncated
    );

    // Deflate bomb where forged uncompressed_size <= max_bytes, but inflated output > max_bytes.
    let mut bomb = EpubZipBuilder::new();
    bomb.add_forged_deflate("x", &[b'A'; 200], 10);
    let bomb_bytes = bomb.finish();
    let bomb_archive = ZipArchive::open(&MemSource::new(bomb_bytes.clone())).unwrap();
    let bomb_entry = bomb_archive.get_by_path("x").unwrap().clone();
    assert_eq!(
        ZipArchive::read_member(&MemSource::new(bomb_bytes), &bomb_entry, 50).unwrap_err(),
        ProviderError::LimitExceeded(Limit::OutputBytes)
    );

    // Deflate stream shorter than declared uncompressed_size -> Corrupt.
    let mut short_deflate = EpubZipBuilder::new();
    short_deflate.add_forged_deflate("x", b"short", 50);
    let short_bytes = short_deflate.finish();
    let short_archive = ZipArchive::open(&MemSource::new(short_bytes.clone())).unwrap();
    let short_entry = short_archive.get_by_path("x").unwrap().clone();
    assert!(matches!(
        ZipArchive::read_member(&MemSource::new(short_bytes), &short_entry, 100),
        Err(ProviderError::Corrupt(_))
    ));

    // Damaged deflate stream bytes -> Corrupt.
    let mut damaged_local = vec![0u8; 40];
    damaged_local[..4].copy_from_slice(b"PK\x03\x04");
    damaged_local[8..10].copy_from_slice(&8u16.to_le_bytes());
    damaged_local[30..40].copy_from_slice(&[0xFF; 10]);
    let damaged_entry = ZipEntry {
        path: Some("x".into()),
        flags: 0,
        method: 8,
        crc32: 0,
        compressed_size: 10,
        uncompressed_size: 10,
        header_offset: 0,
    };
    assert!(matches!(
        ZipArchive::read_member(&MemSource::new(damaged_local.clone()), &damaged_entry, 64),
        Err(ProviderError::Corrupt(_))
    ));

    // Underlying ByteSource returning 0 during deflate read -> Truncated.
    struct EofAfterHeader(Vec<u8>);
    impl ByteSource for EofAfterHeader {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            if offset >= 30 {
                return Ok(0);
            }
            let start = usize::try_from(offset).unwrap();
            let count = buf.len().min(30 - start);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }
    assert_eq!(
        ZipArchive::read_member(&EofAfterHeader(damaged_local.clone()), &damaged_entry, 64)
            .unwrap_err(),
        ProviderError::Truncated
    );

    // Underlying ByteSource returning ReadError::Cancelled during deflate -> Cancelled.
    struct CancelAfterHeader(Vec<u8>);
    impl ByteSource for CancelAfterHeader {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            if offset >= 30 {
                return Err(ReadError::Cancelled);
            }
            let start = usize::try_from(offset).unwrap();
            let count = buf.len().min(30 - start);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }
    assert_eq!(
        ZipArchive::read_member(&CancelAfterHeader(damaged_local), &damaged_entry, 64).unwrap_err(),
        ProviderError::Cancelled
    );
}
