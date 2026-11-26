use std::sync::atomic::{AtomicU64, Ordering};

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, Entry, EntryKind, FormatProvider, FrameBuf, Limit,
    MediaClass, OutputContract, ProbeResult, ProviderError, ReadError, Session,
};

use crate::builder::{EpubZipBuilder, Storage, container_xml};
use crate::path::{normalize_zip_path, percent_decode, resolve_relative, resolve_root_path};
use crate::xml::parse_xml;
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
