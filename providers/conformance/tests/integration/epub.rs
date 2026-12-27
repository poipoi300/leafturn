//! Conformance and end-to-end `lt-format-host` book tests for the image-only
//! EPUB Wasm component (`lt:format@1`).

use std::fs;
use std::sync::Arc;

use conformance::EPUB_GUEST;
use lt_core::book_setting::ReadOrder;
use lt_epub::builder::{EpubZipBuilder, Storage, container_xml};
use lt_epub::{
    CANONICAL_SCORE, EpubProvider, HINTED_SCORE, ReadingDirection, TocEntry,
    extract_listed_metadata,
};
use lt_format_api::{
    ByteSource, Entry, EntryKind, FormatProvider, Limit, MediaClass, ProbeResult, ProviderError,
    Session,
};
use lt_format_host::book::{Book, BookChapter, ZipOptions};
use lt_format_host::conformance::{list_all, probe_is_pure};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_format_host::source::{FileSource, Medium, MemorySource};
use lt_format_host::wasm::{WasmConfig, WasmProvider, WasmRuntime};
use lt_png::PngProvider;

fn runtime() -> Arc<WasmRuntime> {
    WasmRuntime::new(None).unwrap()
}

fn load_epub_wasm(runtime: &Arc<WasmRuntime>) -> WasmProvider {
    runtime.load(EPUB_GUEST, WasmConfig::default()).unwrap()
}

fn memory(bytes: Vec<u8>) -> Box<dyn ByteSource> {
    Box::new(MemorySource(bytes.into()))
}

fn solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let pixels = rgba.repeat((width * height) as usize);
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    out
}

fn collect_entries(session: &mut dyn Session, limit: u32) -> Vec<Entry> {
    let mut cursor = 0;
    let mut entries = Vec::new();
    loop {
        let page = session.list(cursor, limit).unwrap();
        entries.extend(page.entries);
        match page.next {
            Some(next) => cursor = next,
            None => return entries,
        }
    }
}

/// Synthetic EPUB 3 RTL manga: non-alphabetical spine, SVG + `<img>` wrappers,
/// multi-image XHTML, percent-encoded filename, nested paths, EPUB 3 Nav TOC.
fn epub3_rtl_manga() -> (Vec<u8>, Vec<([u8; 4], &'static str)>) {
    epub3_rtl_manga_with_cover(None)
}

fn epub3_rtl_manga_with_cover(cover_png: Option<&[u8]>) -> (Vec<u8>, Vec<([u8; 4], &'static str)>) {
    let pages_spec = [
        ([220, 40, 40, 255], "OEBPS/images/z_cover.png"),
        ([40, 200, 60, 255], "OEBPS/images/page 01.png"),
        ([50, 90, 230, 255], "OEBPS/images/page 02.png"),
        ([240, 210, 30, 255], "OEBPS/images/chapter2/a_001.png"),
        ([180, 60, 220, 255], "OEBPS/images/00_direct.png"),
    ];

    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Conforming Manga</dc:title>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="s_cover" href="text/z_cover.xhtml" media-type="application/xhtml+xml"/>
    <item id="s_ch1" href="text/a_ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="s_ch2" href="text/m_ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="s_direct" href="images/00_direct.png" media-type="image/png"/>
    <item id="i_cover" href="images/z_cover.png" media-type="image/png"/>
    <item id="i_p1" href="images/page%2001.png" media-type="image/png"/>
    <item id="i_p2" href="images/page%2002.png" media-type="image/png"/>
    <item id="i_c2" href="images/chapter2/a_001.png" media-type="image/png"/>
  </manifest>
  <spine page-progression-direction="rtl">
    <itemref idref="s_cover"/>
    <itemref idref="s_ch1"/>
    <itemref idref="s_ch2"/>
    <itemref idref="s_direct"/>
  </spine>
</package>"#;

    let nav = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <body>
    <nav epub:type="toc">
      <ol>
        <li><a href="text/z_cover.xhtml">Cover</a></li>
        <li>
          <a href="text/a_ch1.xhtml">Chapter 1</a>
          <ol>
            <li><a href="text/m_ch2.xhtml#scene">Chapter 2</a></li>
          </ol>
        </li>
        <li><a href="images/00_direct.png">Afterword</a></li>
      </ol>
    </nav>
  </body>
</html>"#;

    let cover = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:xlink="http://www.w3.org/1999/xlink">
      <body><svg xmlns="http://www.w3.org/2000/svg"><image xlink:href="../images/z_cover.png"/></svg></body>
    </html>"#;
    let ch1 = r#"<html xmlns="http://www.w3.org/1999/xhtml">
      <body>
        <img src="../images/page%2001.png"/>
        <svg xmlns="http://www.w3.org/2000/svg"><image href="../images/page%2002.png"/></svg>
      </body>
    </html>"#;
    let ch2 = r#"<html xmlns="http://www.w3.org/1999/xhtml">
      <body><img src="../images/chapter2/a_001.png"/></body>
    </html>"#;

    let mut zip = EpubZipBuilder::new();
    zip.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("OEBPS/content.opf"),
            Storage::Deflated,
            0,
        )
        .add_entry("OEBPS/content.opf", opf.as_bytes(), Storage::Deflated, 0)
        .add_entry("OEBPS/nav.xhtml", nav.as_bytes(), Storage::Deflated, 0)
        .add_entry(
            "OEBPS/text/z_cover.xhtml",
            cover.as_bytes(),
            Storage::Stored,
            0,
        )
        .add_entry(
            "OEBPS/text/a_ch1.xhtml",
            ch1.as_bytes(),
            Storage::Deflated,
            0,
        )
        .add_entry("OEBPS/text/m_ch2.xhtml", ch2.as_bytes(), Storage::Stored, 0);
    for (idx, (rgba, path)) in pages_spec.iter().enumerate() {
        let storage = if idx % 2 == 0 {
            Storage::Stored
        } else {
            Storage::Deflated
        };
        let cover = if idx == 0 { cover_png } else { None };
        let image = cover.map_or_else(|| solid_png(8, 12, *rgba), <[u8]>::to_vec);
        zip.add_entry(path, &image, storage, 0);
    }
    (zip.finish(), pages_spec.to_vec())
}

/// Synthetic EPUB 2 LTR artbook with NCX TOC and DOCTYPE headers.
fn epub2_ltr_artbook() -> (Vec<u8>, Vec<([u8; 4], &'static str)>) {
    let pages_spec = [
        ([11, 22, 33, 255], "art/plate_z.png"),
        ([44, 55, 66, 255], "art/plate_a.png"),
    ];

    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata/>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="p1" href="xhtml/first.xhtml" media-type="application/xhtml+xml"/>
    <item id="p2" href="xhtml/second.xhtml" media-type="application/xhtml+xml"/>
    <item id="i1" href="art/plate_z.png" media-type="image/png"/>
    <item id="i2" href="art/plate_a.png" media-type="image/png"/>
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
    <navPoint id="n1" playOrder="1">
      <navLabel><text>Gallery I</text></navLabel>
      <content src="xhtml/first.xhtml"/>
      <navPoint id="n2" playOrder="2">
        <navLabel><text>Plate A</text></navLabel>
        <content src="xhtml/second.xhtml"/>
      </navPoint>
    </navPoint>
  </navMap>
</ncx>"#;

    let first = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="../art/plate_z.png"/></body></html>"#;
    let second = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="../art/plate_a.png"/></body></html>"#;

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
        .add_entry("xhtml/first.xhtml", first.as_bytes(), Storage::Stored, 0)
        .add_entry("xhtml/second.xhtml", second.as_bytes(), Storage::Stored, 0);
    for (rgba, path) in &pages_spec {
        zip.add_entry(path, &solid_png(6, 6, *rgba), Storage::Deflated, 0);
    }
    (zip.finish(), pages_spec.to_vec())
}

#[test]
fn epub_wasm_probe_is_pure_and_matches_builtin_without_imports() {
    let runtime = runtime();
    let mut wasm = load_epub_wasm(&runtime);
    let mut builtin = EpubProvider::default();
    assert_eq!(wasm.info(), builtin.info());

    let (epub, _) = epub3_rtl_manga();
    let head = &epub[..epub.len().min(64 << 10)];
    let before = wasm.stats().import_calls;

    let verdict = probe_is_pure(&mut wasm, head, Some("manga.epub")).unwrap();
    assert_eq!(
        verdict,
        probe_is_pure(&mut builtin, head, Some("manga.epub")).unwrap()
    );
    assert_eq!(verdict.score, CANONICAL_SCORE);
    assert_eq!(verdict.media, MediaClass::Archive);

    // Canonical probe works without any name hint.
    assert_eq!(
        probe_is_pure(&mut wasm, head, None).unwrap().score,
        CANONICAL_SCORE
    );

    // Plain CBZ / ZIP must NEVER match EPUB.
    let mut cbz = EpubZipBuilder::new();
    cbz.add_entry(
        "001.png",
        &solid_png(4, 4, [1, 2, 3, 255]),
        Storage::Stored,
        0,
    );
    let cbz_bytes = cbz.finish();
    assert_eq!(
        probe_is_pure(&mut wasm, &cbz_bytes, Some("comic.cbz")).unwrap(),
        ProbeResult::NOT_MINE
    );
    assert_eq!(
        probe_is_pure(&mut wasm, &cbz_bytes, Some("archive.zip")).unwrap(),
        ProbeResult::NOT_MINE
    );

    // Non-canonical ZIP with `.epub` extension gets hinted score.
    assert_eq!(
        probe_is_pure(&mut wasm, &cbz_bytes, Some("repacked.epub"))
            .unwrap()
            .score,
        HINTED_SCORE
    );

    assert_eq!(
        wasm.stats().import_calls,
        before,
        "pure probes must fire zero host imports"
    );
}

#[test]
fn listed_stored_and_deflated_members_can_be_read_from_the_component() {
    let large_cover = conformance::fixtures::png(800, 800);
    assert!(large_cover.len() > lt_format_api::MAX_READ_BYTES as usize);
    let (epub, pages) = epub3_rtl_manga_with_cover(Some(&large_cover));
    let mut provider = load_epub_wasm(&runtime());
    let backing = tempfile::NamedTempFile::new().unwrap();
    let medium = Medium::new(move |_| Ok(Arc::new(epub.clone())));
    let source = FileSource::open_through(backing.path(), Some(&medium)).unwrap();
    #[cfg(unix)]
    assert!(source.descriptor().is_none());
    #[cfg(windows)]
    assert!(source.handle().is_none());
    let mut session = provider.open(Box::new(source)).unwrap();
    let entries = collect_entries(&mut *session, 2);
    let images = [large_cover, solid_png(8, 12, pages[1].0)];
    assert!(entries.len() >= images.len());
    for (entry, expected) in entries.iter().zip(images) {
        let len = u32::try_from(expected.len()).unwrap();
        assert_eq!(
            session.read_member(entry.token, len - 1),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(session.read_member(entry.token, len).unwrap(), expected);
    }
    assert!(session.read_member(u64::MAX, 1 << 20).is_err());
}

#[test]
fn epub_wasm_and_builtin_listings_match_spine_direction_and_toc() {
    let runtime = runtime();
    let mut wasm = load_epub_wasm(&runtime);
    let mut builtin = EpubProvider::default();

    for (epub_bytes, expected_dir, expected_chapters) in [
        (
            epub3_rtl_manga().0,
            ReadingDirection::Rtl,
            vec![
                TocEntry {
                    title: "Cover".into(),
                    depth: 0,
                    page_index: 0,
                },
                TocEntry {
                    title: "Chapter 1".into(),
                    depth: 0,
                    page_index: 1,
                },
                TocEntry {
                    title: "Chapter 2".into(),
                    depth: 1,
                    page_index: 3,
                },
                TocEntry {
                    title: "Afterword".into(),
                    depth: 0,
                    page_index: 4,
                },
            ],
        ),
        (
            epub2_ltr_artbook().0,
            ReadingDirection::Ltr,
            vec![
                TocEntry {
                    title: "Gallery I".into(),
                    depth: 0,
                    page_index: 0,
                },
                TocEntry {
                    title: "Plate A".into(),
                    depth: 1,
                    page_index: 1,
                },
            ],
        ),
    ] {
        // Conformance `list_all` across small page limits.
        let summary = list_all(&mut wasm, memory(epub_bytes.clone()), 2).unwrap();
        assert_eq!(summary.largest_page, 2);

        let mut wasm_session = wasm.open(memory(epub_bytes.clone())).unwrap();
        let mut builtin_session = builtin.open(memory(epub_bytes)).unwrap();

        let wasm_entries = collect_entries(&mut *wasm_session, 2);
        let builtin_entries = collect_entries(&mut *builtin_session, 2);
        assert_eq!(wasm_entries, builtin_entries);

        let meta = extract_listed_metadata(&wasm_entries);
        assert_eq!(meta.direction, expected_dir);
        assert_eq!(meta.chapters, expected_chapters);
    }

    assert_eq!(wasm.stats().poisons, 0);
    assert!(
        wasm.stats().peak_memory <= WasmConfig::default().limits.memory_bytes,
        "guest memory stayed bounded"
    );
}

#[test]
fn epub_wasm_rejects_hostile_fixtures_cleanly_and_keeps_serving() {
    let runtime = runtime();
    let mut wasm = load_epub_wasm(&runtime);

    // 1. Billion-laughs entity expansion in container.xml.
    let mut billion_laughs = EpubZipBuilder::new();
    billion_laughs.add_mimetype().add_entry(
        "META-INF/container.xml",
        br#"<?xml version="1.0"?>
<!DOCTYPE lolz [
  <!ENTITY lol "lol">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;">
]>
<container><rootfiles><rootfile full-path="&lol2;"/></rootfiles></container>"#,
        Storage::Stored,
        0,
    );
    assert!(matches!(
        wasm.open(memory(billion_laughs.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // 2. Path traversal in container.xml.
    let mut traversal = EpubZipBuilder::new();
    traversal.add_mimetype().add_entry(
        "META-INF/container.xml",
        &container_xml("../../etc/passwd"),
        Storage::Stored,
        0,
    );
    assert!(matches!(
        wasm.open(memory(traversal.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // 3. Decompression bomb in OPF (forged uncompressed size).
    let mut bomb = EpubZipBuilder::new();
    bomb.add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("content.opf"),
            Storage::Stored,
            0,
        )
        .add_forged_deflate("content.opf", &vec![b' '; 5 << 20], 64);
    assert!(matches!(
        wasm.open(memory(bomb.finish())),
        Err(ProviderError::Corrupt(_) | ProviderError::LimitExceeded(Limit::Memory))
    ));

    // 4. Encrypted entry.
    let mut encrypted = EpubZipBuilder::new();
    encrypted.add_mimetype().add_entry(
        "META-INF/container.xml",
        &container_xml("content.opf"),
        Storage::Stored,
        1,
    );
    assert_eq!(
        wasm.open(memory(encrypted.finish())).err(),
        Some(ProviderError::PasswordRequired)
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
        .add_entry(
            "content.opf",
            br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
              <manifest><item id="p1" href="missing.xhtml" media-type="application/xhtml+xml"/></manifest>
              <spine><itemref idref="p1"/></spine>
            </package>"#,
            Storage::Stored,
            0,
        );
    assert!(matches!(
        wasm.open(memory(missing.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // 6. Encryption XML edge cases (R1/R2): leading slash, escaping URI, and
    // font-obfuscation algorithm targeting an image must reject as PasswordRequired.
    let minimal_opf = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest><item id="i1" href="page.png" media-type="image/png"/></manifest>
      <spine><itemref idref="i1"/></spine>
    </package>"#;
    for enc_xml in [
        r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container"
             xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
          <enc:EncryptedData>
            <enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/>
            <enc:CipherData><enc:CipherReference URI="/OEBPS/page.png"/></enc:CipherData>
          </enc:EncryptedData>
        </encryption>"#,
        r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container"
             xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
          <enc:EncryptedData>
            <enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/>
            <enc:CipherData><enc:CipherReference URI="../page.png"/></enc:CipherData>
          </enc:EncryptedData>
        </encryption>"#,
        r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container"
             xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
          <enc:EncryptedData>
            <enc:EncryptionMethod Algorithm="http://www.idpf.org/2008/embedding"/>
            <enc:CipherData><enc:CipherReference URI="OEBPS/page.png"/></enc:CipherData>
          </enc:EncryptedData>
        </encryption>"#,
    ] {
        let mut z = EpubZipBuilder::new();
        z.add_mimetype()
            .add_entry(
                "META-INF/container.xml",
                &container_xml("OEBPS/content.opf"),
                Storage::Stored,
                0,
            )
            .add_entry(
                "META-INF/encryption.xml",
                enc_xml.as_bytes(),
                Storage::Stored,
                0,
            )
            .add_entry("OEBPS/content.opf", minimal_opf, Storage::Stored, 0)
            .add_entry(
                "OEBPS/page.png",
                &solid_png(2, 2, [1, 2, 3, 255]),
                Storage::Stored,
                0,
            );
        assert_eq!(
            wasm.open(memory(z.finish())).err(),
            Some(ProviderError::PasswordRequired)
        );
    }

    // 7. Duplicate normalized ZIP entry paths (R4) must reject as Corrupt.
    let mut colliding = EpubZipBuilder::new();
    colliding
        .add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("OEBPS/content.opf"),
            Storage::Stored,
            0,
        )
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
        .add_entry("OEBPS/content.opf", minimal_opf, Storage::Stored, 0)
        .add_entry(
            "OEBPS/page.png",
            &solid_png(2, 2, [1, 2, 3, 255]),
            Storage::Stored,
            0,
        );
    assert!(matches!(
        wasm.open(memory(colliding.finish())),
        Err(ProviderError::Corrupt(_))
    ));

    // Zero poisons after all hostile fixtures, and healthy EPUB still opens!
    assert_eq!(wasm.stats().poisons, 0);
    let (healthy, _) = epub3_rtl_manga();
    let mut session = wasm.open(memory(healthy)).unwrap();
    let entries = collect_entries(&mut *session, 64);
    assert_eq!(
        entries.iter().filter(|e| e.kind == EntryKind::File).count(),
        5
    );
}

#[test]
fn lt_format_host_opens_and_decodes_epubs_through_the_wasm_plugin() {
    let runtime = runtime();
    let tmp = tempfile::tempdir().unwrap();

    let (manga_bytes, manga_pages) = epub3_rtl_manga();
    let manga_path = tmp.path().join("manga.epub");
    fs::write(&manga_path, &manga_bytes).unwrap();

    let (art_bytes, art_pages) = epub2_ltr_artbook();
    let art_path = tmp.path().join("artbook.epub");
    fs::write(&art_path, &art_bytes).unwrap();

    // Plain CBZ alongside EPUBs to verify built-in ZIP still handles CBZ.
    let mut cbz = EpubZipBuilder::new();
    let cbz_rgba = [99, 88, 77, 255];
    cbz.add_entry("page01.png", &solid_png(4, 4, cbz_rgba), Storage::Stored, 0);
    let cbz_path = tmp.path().join("comic.cbz");
    fs::write(&cbz_path, cbz.finish()).unwrap();

    let make_stills = || {
        let mut stills = Registry::default();
        stills
            .register(Registration {
                provider: Box::new(PngProvider::default()),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        stills
    };

    let mut archives = Registry::default();
    archives.register_zip(&ZipOptions::default()).unwrap();
    archives
        .register(Registration {
            provider: Box::new(load_epub_wasm(&runtime)),
            executor: Executor::Wasm,
            priority: 0,
        })
        .unwrap();

    // Open EPUB 3 RTL manga via Wasm component (beats built-in ZIP).
    let mut manga = Book::open(&manga_path, &mut archives, make_stills()).unwrap();
    assert_eq!(manga.direction(), ReadOrder::RightToLeft);
    assert_eq!(manga.count(), manga_pages.len());
    assert_eq!(
        manga.chapters(),
        &[
            BookChapter {
                title: "Cover".into(),
                depth: 0,
                page_index: 0,
            },
            BookChapter {
                title: "Chapter 1".into(),
                depth: 0,
                page_index: 1,
            },
            BookChapter {
                title: "Chapter 2".into(),
                depth: 1,
                page_index: 3,
            },
            BookChapter {
                title: "Afterword".into(),
                depth: 0,
                page_index: 4,
            },
        ]
    );
    for (idx, (expected_rgba, expected_name)) in manga_pages.iter().enumerate() {
        assert_eq!(manga.name(idx).as_deref(), Some(*expected_name));
        let decoded = manga.decode(idx).unwrap();
        assert_eq!(
            (decoded.frame.shape.width, decoded.frame.shape.height),
            (8, 12)
        );
        assert_eq!(&decoded.frame.pixels[..4], expected_rgba);
    }

    // Open EPUB 2 LTR artbook via Wasm component.
    let mut artbook = Book::open(&art_path, &mut archives, make_stills()).unwrap();
    assert_eq!(artbook.direction(), ReadOrder::LeftToRight);
    assert_eq!(artbook.count(), art_pages.len());
    assert_eq!(
        artbook.chapters(),
        &[
            BookChapter {
                title: "Gallery I".into(),
                depth: 0,
                page_index: 0,
            },
            BookChapter {
                title: "Plate A".into(),
                depth: 1,
                page_index: 1,
            },
        ]
    );
    for (idx, (expected_rgba, expected_name)) in art_pages.iter().enumerate() {
        assert_eq!(artbook.name(idx).as_deref(), Some(*expected_name));
        let decoded = artbook.decode(idx).unwrap();
        assert_eq!(&decoded.frame.pixels[..4], expected_rgba);
    }

    // Plain CBZ still opens cleanly via built-in ZIP without colliding with EPUB.
    let mut comic = Book::open(&cbz_path, &mut archives, make_stills()).unwrap();
    assert_eq!(comic.direction(), ReadOrder::LeftToRight);
    assert!(comic.chapters().is_empty());
    assert_eq!(comic.count(), 1);
    assert_eq!(&comic.decode(0).unwrap().frame.pixels[..4], &cbz_rgba);

    // Regression (R3): directory entry `OEBPS/images/page.png/` preceding file
    // `OEBPS/images/page.png` must not shadow the real PNG during Wasm book decode.
    let expected_rgba = [12, 134, 210, 255];
    let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
      <manifest>
        <item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/>
        <item id="i1" href="images/page.png" media-type="image/png"/>
      </manifest>
      <spine><itemref idref="p1"/></spine>
    </package>"#;
    let p1 = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="images/page.png"/></body></html>"#;
    let mut shadowed = EpubZipBuilder::new();
    shadowed
        .add_mimetype()
        .add_entry(
            "META-INF/container.xml",
            &container_xml("OEBPS/content.opf"),
            Storage::Stored,
            0,
        )
        .add_entry("OEBPS/content.opf", opf.as_bytes(), Storage::Stored, 0)
        .add_entry("OEBPS/p1.xhtml", p1.as_bytes(), Storage::Stored, 0)
        .add_entry("OEBPS/images/page.png/", b"not-a-png", Storage::Stored, 0)
        .add_entry(
            "OEBPS/images/page.png",
            &solid_png(4, 4, expected_rgba),
            Storage::Stored,
            0,
        );
    let shadowed_path = tmp.path().join("shadowed.epub");
    fs::write(&shadowed_path, shadowed.finish()).unwrap();

    let mut shadowed_book = Book::open(&shadowed_path, &mut archives, make_stills()).unwrap();
    assert_eq!(shadowed_book.count(), 1);
    let decoded = shadowed_book.decode(0).unwrap();
    assert_eq!(&decoded.frame.pixels[..4], &expected_rgba);
}
