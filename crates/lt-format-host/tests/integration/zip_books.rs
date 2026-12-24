//! ZIP and CBZ through the reader's bounded directory and page decode path.

use std::{
    fs,
    io::{BufWriter, Cursor},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use lt_core::{
    locator::{PageSelector, Resolution},
    page_order::PageListing as _,
};
use lt_format_api::{Limit, ProviderError};
use lt_format_host::{
    book::{
        Book, BookError, FolderOptions, FolderRecursion, MEMBER_BYTES, PageOrdering, ZipOptions,
    },
    registry::{Executor, Registration, Registry},
};
use lt_provider_zip::{
    DEFAULT_INDEX_BUDGET, Encoding, NamePolicy, ZipError,
    builder::{MemberSpec, Storage, Zip64, ZipBuilder},
    locate_directory,
};

const PNG: &[u8] = include_bytes!("../../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
const WIDE: &[u8] = include_bytes!("../../../../providers/lt-png/tests/fixtures/rgba-64-adam7.png");
const SJIS: &[u8] = b"\x89\xe6\x91\x9c.png"; // 画像.png in Windows-31J.

fn stills() -> Registry {
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(lt_png::PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    registry
}

fn local_zip(path: &Path, options: &ZipOptions) -> Book {
    Book::open_zip(path, stills(), options).unwrap()
}

fn fixture<'a>(members: impl IntoIterator<Item = (MemberSpec<'a>, &'a [u8])>) -> Vec<u8> {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for (spec, bytes) in members {
        zip.add(spec, bytes).unwrap();
    }
    zip.finish(b"", Zip64::Always).unwrap().into_inner()
}

#[test]
fn replay_sort_natural_corpus() {
    replay_source_orders(&[
        "digits-prefix-then-number",
        "zero-padded-mixed-values",
        "dotted-three-components",
        "paths-directory-then-file",
        "paths-root-files-first",
        "long-digits-at-int64-edge",
    ]);
}

#[test]
fn replay_sort_jp_names() {
    replay_source_orders(&[
        "fullwidth-digits-in-names",
        "fullwidth-dotted-versions",
        "kana-width-and-script-fold",
        "kana-dakuten-compose",
        "kana-handakuten-compose",
        "kanji-numerals-in-titles",
    ]);
}

/// Replays corpus cases whose expected order was verified against the pinned
/// managed NeeView source. The same labels and occurrence IDs go through
/// both product listings. Filesystem Entry order comes from the folder
/// snapshot, while ZIP Entry order follows the fixture's central directory.
fn replay_source_orders(ids: &[&str]) {
    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/natural-sort/corpus.json"
    ))
    .unwrap();
    let cases = corpus["cases"].as_array().unwrap();
    for id in ids {
        let case = cases.iter().find(|case| case["id"] == *id).unwrap();
        assert_eq!(case["comparator"], "natural");
        assert_eq!(case["status"], "source-derived");
        let paths: Vec<_> = case["names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| {
                let name = name.as_str().unwrap();
                format!("{}.png", name.strip_suffix(".jpg").unwrap_or(name))
            })
            .collect();
        let expected: Vec<_> = case["order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|index| usize::try_from(index.as_u64().unwrap()).unwrap())
            .collect();

        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("folder");
        let zip_path = temp.path().join("fixture.cbz");
        let mut zip = ZipBuilder::new(BufWriter::new(fs::File::create(&zip_path).unwrap()));
        for path in &paths {
            let file = folder.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, PNG).unwrap();
            let mut member = MemberSpec::stored(path.as_bytes());
            member.utf8_flag = true;
            zip.add(member, PNG).unwrap();
        }
        zip.finish(b"", Zip64::Always)
            .unwrap()
            .into_inner()
            .unwrap();

        let zip_book = local_zip(&zip_path, &ZipOptions::default());
        let options = FolderOptions {
            recursion: FolderRecursion::On,
            ..FolderOptions::default()
        };
        let folder_book = Book::open_folder(&folder, stills(), &options).unwrap();
        let zip_entries = 0..paths.len();
        let mut folder_entries: Vec<_> = zip_entries.clone().collect();
        folder_entries.sort_by_key(|&index| PathBuf::from(&paths[index]));
        for (mut book, entries) in [
            (zip_book, zip_entries.collect()),
            (folder_book, folder_entries),
        ] {
            assert_eq!(book.count(), paths.len(), "{id}");
            let mut handles = vec![None; paths.len()];
            for (ordinal, entry) in entries.into_iter().enumerate() {
                let handle = book.order().request(ordinal).unwrap().handle();
                let occurrence = book.locator(handle).unwrap().occurrence;
                let path = &paths[entry];
                match occurrence.selector {
                    PageSelector::File(relative) => assert_eq!(relative, Path::new(path), "{id}"),
                    PageSelector::Member {
                        raw_name,
                        duplicate,
                    } => {
                        assert_eq!(&*raw_name, path.as_bytes(), "{id}");
                        assert_eq!(duplicate, 0, "{id}");
                    }
                    PageSelector::Loose | PageSelector::Nested { .. } => {
                        panic!("expected a folder or ZIP page")
                    }
                }
                handles[entry] = Some(handle);
            }
            assert!(book.select(0), "{id}");
            let selected = book.active();
            book.sort(PageOrdering::FileName);
            for (ordinal, &entry) in expected.iter().enumerate() {
                assert_eq!(
                    Some(book.order().request(ordinal).unwrap().handle()),
                    handles[entry],
                    "{id} at ordinal {ordinal}"
                );
            }
            assert_eq!(book.active(), selected, "{id}");
        }
    }
}

#[test]
fn zip_reader_streams_first_entries_and_preserves_raw_duplicate_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.CBZ");
    let duplicate = MemberSpec {
        zip64: Zip64::Always,
        ..MemberSpec::stored(b"page 2.png")
    };
    let filler = (0..98).map(|_| (MemberSpec::stored(b"note.txt"), b"".as_slice()));
    let bytes = fixture(
        [(MemberSpec::stored(b"page 10.png"), PNG), (duplicate, WIDE)]
            .into_iter()
            .chain(filler)
            .chain([(duplicate, WIDE)]),
    );
    fs::write(&path, &bytes).unwrap();
    assert!(locate_directory(bytes.as_slice()).unwrap().zip64);
    let mut book = local_zip(&path, &ZipOptions::default());
    assert_eq!(book.count(), 2);
    assert_eq!(book.name(0).as_deref(), Some("page 10.png"));
    assert!(book.select(1));
    let prefix = book.order().request(1).unwrap();
    let provisional = book.listing();
    let early = book.page_reader();
    let saved = book.locator(prefix.handle()).unwrap();
    assert!(book.accepts_completion(prefix));
    assert_eq!(book.decode_request(prefix).unwrap().frame.shape.width, 64);

    assert!(book.finish_listing().unwrap());
    assert!(!book.finish_listing().unwrap());
    assert_eq!(book.count(), 3);
    assert_eq!(book.active(), Some(prefix.handle()));
    assert!(!book.accepts_completion(prefix));
    assert!(matches!(
        book.decode_request(prefix),
        Err(BookError::Changed)
    ));
    assert_eq!(book.resolve(&saved), Resolution::Exact(prefix.handle()));

    let later = book.order().request(2).unwrap().handle();
    let complete = book.listing();
    // The generation outlives the first rows, so a reader made from them
    // refuses a page past them instead of reading it.
    assert!(matches!(early.page_decode(later), Err(BookError::Changed)));
    assert_eq!(early.locator(later), None);
    assert_eq!(
        early.page_decode(prefix.handle()).unwrap().name(),
        "page 2.png"
    );
    assert_eq!(
        book.page_reader().page_decode(later).unwrap().name(),
        "page 2.png"
    );
    assert_eq!(provisional.order().len(), 2);
    assert_eq!(
        provisional.label(prefix.handle()).as_deref(),
        Some("page 2.png")
    );
    assert_eq!(provisional.label(later), None);
    assert_eq!(complete.label(later), complete.label(prefix.handle()));
    let saved_later = book.locator(later).unwrap();
    assert_eq!(
        saved_later.occurrence.selector,
        PageSelector::Member {
            raw_name: Arc::from(b"page 2.png".as_slice()),
            duplicate: 1
        },
    );
    assert_eq!(book.resolve(&saved_later), Resolution::Exact(later));
    book.sort(PageOrdering::FileName);
    assert_eq!(complete.order().request(2).unwrap().handle(), later);
    assert_eq!(book.order().ordinal(prefix.handle()), Some(0));
    assert_eq!(book.order().ordinal(later), Some(1));
    book.sort(PageOrdering::FileNameDescending);
    assert_eq!(book.order().ordinal(later), Some(2));
    book.sort(PageOrdering::Entry);
    let old = book.order().request(1).unwrap();
    assert_eq!(old.handle(), prefix.handle());
    book.refresh_zip().unwrap();
    assert!(book.accepts_completion(old));

    let replacement = dir.path().join("replacement.cbz");
    fs::write(&replacement, &bytes).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert!(matches!(book.decode_request(old), Err(BookError::Changed)));
    book.refresh_zip().unwrap();
    assert!(!book.accepts_completion(old));
    assert_eq!(book.listing().label(later), None);
    assert_eq!(book.selection(), Some(Resolution::Ambiguous));
    assert!(book.locator(old.handle()).is_none());
    assert!(book.select(2));
    assert_eq!(book.decode(2).unwrap().frame.shape.width, 64);
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn zip_reader_applies_name_policy_and_surfaces_typed_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("names.zip");
    let flagged = MemberSpec {
        utf8_flag: true,
        storage: Storage::Deflated,
        ..MemberSpec::stored("漫画.png".as_bytes())
    };
    let valid = MemberSpec::stored("é.png".as_bytes());
    let sjis = MemberSpec::stored(SJIS);
    let page = MemberSpec::stored(b"page.png");
    let windows_1252 = MemberSpec::stored(b"caf\xe9.png");
    let names = |policy, expected: &[&str]| {
        let options = ZipOptions {
            names: policy,
            ..ZipOptions::default()
        };
        let book = local_zip(&path, &options);
        let actual: Vec<_> = (0..book.count()).map(|i| book.name(i).unwrap()).collect();
        assert_eq!(actual, expected);
    };
    let japanese = Encoding::for_label(b"shift_jis").unwrap();
    let auto = NamePolicy::Auto { fallback: japanese };
    fs::write(&path, fixture([(flagged, PNG), (valid, PNG)])).unwrap();
    names(auto, &["漫画.png", "é.png"]);
    fs::write(&path, fixture([(flagged, PNG), (valid, PNG), (sjis, PNG)])).unwrap();
    for policy in [auto, NamePolicy::Legacy(japanese)] {
        names(policy, &["漫画.png", "ﾃｩ.png", "画像.png"]);
    }
    names(NamePolicy::Utf8, &["漫画.png", "é.png", "�摜.png"]);
    fs::write(&path, fixture([(windows_1252, PNG)])).unwrap();
    let default_book = local_zip(&path, &ZipOptions::default());
    assert_eq!(default_book.name(0).as_deref(), Some("café.png"));

    let mut bytes = fixture([
        (flagged, PNG),
        (MemberSpec::stored(b"bad.png"), PNG),
        (MemberSpec::stored(b"password.png"), PNG),
        (MemberSpec::stored(b"method.png"), PNG),
        (page, WIDE),
    ]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let central: Vec<_> = bytes
        .windows(4)
        .enumerate()
        .filter_map(|(at, signature)| (signature == b"PK\x01\x02").then_some(at))
        .collect();
    assert_eq!(central.len(), 5);
    bytes[central[1] + 16] ^= 1; // CRC.
    bytes[central[2] + 8] |= 1; // Encryption.
    bytes[central[3] + 10] = 9; // Deflate64.
    fs::write(&path, &bytes).unwrap();
    let mut book = local_zip(&path, &ZipOptions::default());
    assert_eq!(book.count(), 5);
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert!(matches!(
        book.decode(1),
        Err(BookError::Zip(ZipError::Corrupt(_)))
    ));
    assert!(matches!(
        book.decode(2),
        Err(BookError::Zip(ZipError::PasswordRequired))
    ));
    assert!(
        matches!(book.decode(3), Err(BookError::Zip(ZipError::Unsupported(method))) if method == "compression method 9")
    );
    assert_eq!(book.decode(4).unwrap().frame.shape.width, 64);
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    drop(book);

    for (bad, error) in [
        (b"not a ZIP".as_slice(), "not_zip"),
        (
            &bytes[..usize::try_from(location.offset).unwrap()],
            "truncated",
        ),
    ] {
        fs::write(&path, bad).unwrap();
        let result = Book::open_zip(&path, stills(), &ZipOptions::default());
        assert!(match error {
            "not_zip" => matches!(result, Err(BookError::Zip(ZipError::NotZip))),
            _ => matches!(result, Err(BookError::Zip(ZipError::Truncated(_)))),
        });
    }
    bytes[central[0]] = 0;
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        Book::open_zip(&path, stills(), &ZipOptions::default()),
        Err(BookError::Zip(ZipError::Corrupt(_))),
    ));

    let mut large = ZipBuilder::new(Cursor::new(Vec::<u8>::new()));
    large
        .add_hole(page, u64::from(MEMBER_BYTES) + 1, 0)
        .unwrap();
    fs::write(&path, large.finish(b"", Zip64::Auto).unwrap().into_inner()).unwrap();
    assert!(matches!(
        local_zip(&path, &ZipOptions::default()).decode(0),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
}

#[test]
fn auto_reapplies_filtering_and_preserves_the_first_page_handle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auto.cbz");
    let alias = MemberSpec::stored(b"\xc2\x95\\__MACOSX/page.png");
    let bytes = fixture(
        [(alias, WIDE), (MemberSpec::stored(b"first.png"), PNG)]
            .into_iter()
            .chain((0..98).map(|_| (MemberSpec::stored(b"note.txt"), b"".as_slice())))
            .chain([(MemberSpec::stored(SJIS), PNG)]),
    );
    fs::write(&path, bytes).unwrap();
    let mut book = local_zip(
        &path,
        &ZipOptions {
            names: NamePolicy::Auto {
                fallback: Encoding::for_label(b"shift_jis").unwrap(),
            },
            ..ZipOptions::default()
        },
    );
    assert_eq!(book.count(), 1);
    assert!(book.select(0));
    let first = book.active().unwrap();
    assert!(book.finish_listing().unwrap());
    assert_eq!(book.count(), 3);
    assert_eq!(book.order().ordinal(first), Some(1));
    assert_eq!(book.active(), Some(first));
    assert_eq!(book.name(2).as_deref(), Some("画像.png"));
}

#[test]
fn listing_searches_past_non_pages_and_rejects_a_changed_or_corrupt_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.cbz");
    let irrelevant = MemberSpec::stored(b"note.txt");
    let page = MemberSpec::stored(b"page.png");
    let build = |first| {
        fixture(
            std::iter::once((first, PNG))
                .chain((0..100).map(|_| (irrelevant, b"".as_slice())))
                .chain([(page, WIDE), (MemberSpec::stored(b"tail.png"), PNG)]),
        )
    };
    fs::write(&path, fixture([(irrelevant, PNG)])).unwrap();
    assert!(matches!(
        Book::open_zip(&path, stills(), &ZipOptions::default()),
        Err(BookError::Empty)
    ));
    fs::write(&path, build(irrelevant)).unwrap();
    let mut book = local_zip(&path, &ZipOptions::default());
    assert_eq!(book.count(), 1);
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 64);
    assert!(book.finish_listing().unwrap());
    assert_eq!(book.count(), 2);
    drop(book);

    let mut bytes = build(page);
    fs::write(&path, &bytes).unwrap();
    let mut book = local_zip(&path, &ZipOptions::default());
    let last = bytes
        .windows(4)
        .rposition(|signature| signature == b"PK\x01\x02")
        .unwrap();
    bytes[last] = 0;
    fs::write(&path, &bytes).unwrap();
    assert!(matches!(book.finish_listing(), Err(BookError::Changed)));
    let mut book = local_zip(&path, &ZipOptions::default());
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert!(matches!(
        book.finish_listing(),
        Err(BookError::Zip(ZipError::Corrupt(_)))
    ));
    fs::remove_file(&path).unwrap();
    assert!(matches!(book.decode(0), Err(BookError::Changed)));

    let mut bytes = build(irrelevant);
    let tail = bytes
        .windows(4)
        .rposition(|signature| signature == b"PK\x01\x02")
        .unwrap();
    bytes[tail] = 0;
    fs::write(&path, bytes).unwrap();
    let mut book = local_zip(&path, &ZipOptions::default());
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 64);
    assert!(matches!(
        book.finish_listing(),
        Err(BookError::Zip(ZipError::Corrupt(_)))
    ));
}

#[test]
fn a_replacement_archive_without_pages_fails_before_publication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.cbz");
    fs::write(&path, fixture([(MemberSpec::stored(b"page.png"), PNG)])).unwrap();
    let mut book = local_zip(&path, &ZipOptions::default());
    fs::write(
        &path,
        fixture([(MemberSpec::stored(b"note.txt"), b"".as_slice())]),
    )
    .unwrap();
    assert!(matches!(book.refresh_zip(), Err(BookError::Empty)));
    assert_eq!(book.count(), 1);
    assert!(matches!(book.decode(0), Err(BookError::Changed)));
}

#[test]
fn million_zip64_pages_publish_the_first_hundred_within_the_reader_budget() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("million.cbz");
    const ENTRIES: usize = 1_000_000;
    let mut zip = ZipBuilder::new(BufWriter::new(fs::File::create(&path).unwrap()));
    for index in 0..ENTRIES {
        // A fixed permutation makes the full sort do work while keeping the
        // storage footprint and expected order independent of a shuffle RNG.
        let page = (index as u64 * 618_033) % ENTRIES as u64;
        let name = format!("volume/chapter/page-{page:08}.png");
        assert_eq!(name.len(), 32);
        let body = if index == 0 { PNG } else { b"" };
        zip.add(MemberSpec::stored(name.as_bytes()), body).unwrap();
    }
    zip.finish(b"", Zip64::Auto).unwrap().into_inner().unwrap();

    let options = ZipOptions::default();
    let registry = stills();
    let start = Instant::now();
    let mut book = Book::open_zip(&path, registry, &options).unwrap();
    let first = start.elapsed();
    assert_eq!(book.count(), 100);
    assert_eq!(
        book.name(99).as_deref(),
        Some("volume/chapter/page-00185267.png")
    );
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert!(first <= Duration::from_millis(500), "prefix {first:?}");
    assert!(book.finish_listing().unwrap());
    assert_eq!(book.count(), ENTRIES);
    let metadata = book.zip_metadata_bytes().unwrap();
    assert!(metadata <= DEFAULT_INDEX_BUDGET, "{metadata} bytes");
    assert!(metadata + book.order().resident_bytes() > DEFAULT_INDEX_BUDGET);
    assert!(book.select(99));
    let original = book.order().request(99).unwrap();
    let start = Instant::now();
    book.sort(PageOrdering::FileName);
    let sort = start.elapsed();
    assert!(!book.order().owns(original));
    assert_eq!(book.active(), Some(original.handle()));
    assert_eq!(book.order().ordinal(original.handle()), Some(185_267));
    for index in 0..ENTRIES {
        let name = book.name(index).unwrap();
        assert_eq!(name[20..28].parse::<usize>().unwrap(), index);
    }
    assert_eq!(book.zip_metadata_bytes(), Some(metadata));
    if !cfg!(debug_assertions) {
        assert!(sort <= Duration::from_secs(10), "natural sort {sort:?}");
    }
    eprintln!(
        "ZIP64 reader: first 100 {first:?}, {ENTRIES} pages, {metadata} resident metadata bytes, natural sort {sort:?}"
    );
}

#[test]
fn a_zip_read_through_a_shaped_medium_is_serial_and_billed_to_the_link() {
    use lt_format_host::source::Medium;
    use lt_source::{ByteSource, FileSource, Link, LinkProfile, ShapedSource};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("remote.cbz");
    let bytes = fixture([(MemberSpec::stored(b"page 1.png"), PNG)]);
    fs::write(&path, &bytes).unwrap();
    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let medium = {
        let link = Arc::clone(&link);
        Medium::new(move |path| {
            let source = ShapedSource::new(FileSource::open(path)?, Arc::clone(&link));
            Ok(Arc::new(source) as Arc<dyn ByteSource>)
        })
    };
    let options = ZipOptions {
        medium: Some(medium),
        ..ZipOptions::default()
    };
    let mut book = local_zip(&path, &options);
    let opened = link.bytes();
    assert!(opened > 0, "opening reads through the medium");
    let request = book.order().request(0).unwrap();
    assert!(book.page_decode(request).unwrap().serial());
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert!(link.bytes() > opened, "the member is read through it too");

    // A refresh reopens the file through the same medium.
    let replacement = dir.path().join("replacement.cbz");
    fs::write(&replacement, &bytes).unwrap();
    fs::rename(&replacement, &path).unwrap();
    let before = link.bytes();
    book.refresh_zip().unwrap();
    assert!(link.bytes() > before);

    // The same archive straight from disk is serial only if its filesystem is
    // a network mount, which the temp directory might be.
    let local = local_zip(&path, &ZipOptions::default());
    let request = local.order().request(0).unwrap();
    let remote = lt_source::FileSource::open(&path).unwrap().seek_class()
        == lt_source::SeekClass::Sequential;
    assert_eq!(local.page_decode(request).unwrap().serial(), remote);
}

#[test]
fn a_zip_on_a_sequential_mount_reports_its_reads_to_a_guard_that_abandons_them() {
    use lt_source::{Link, LinkProfile};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("remote.cbz");
    fs::write(&path, fixture([(MemberSpec::stored(b"page 1.png"), PNG)])).unwrap();
    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let mut book = local_zip(&path, &shaped_options(&link));
    let request = book.order().request(0).unwrap();
    let page = book.page_decode(request).unwrap();
    let guard = page.read_guard().expect("a sequential mount is watched");
    assert!(guard.stalled_for(Instant::now()).is_none(), "between reads");
    guard.abandon();
    let error = book.decode(0).err().unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");

    // A book opened again reads through a fresh guard.
    let mut again = local_zip(&path, &shaped_options(&link));
    let request = again.order().request(0).unwrap();
    assert!(!Arc::ptr_eq(
        &page.read_guard().unwrap(),
        &again.page_decode(request).unwrap().read_guard().unwrap()
    ));
    assert_eq!(again.decode(0).unwrap().frame.shape.width, 41);
}

#[test]
fn a_zip_on_a_random_access_disk_has_no_guard() {
    use lt_source::ByteSource as _;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.cbz");
    fs::write(&path, fixture([(MemberSpec::stored(b"page 1.png"), PNG)])).unwrap();
    let book = local_zip(&path, &ZipOptions::default());
    let request = book.order().request(0).unwrap();
    let page = book.page_decode(request).unwrap();
    // The temp directory may itself be a network mount.
    let remote = lt_source::FileSource::open(&path).unwrap().seek_class()
        == lt_source::SeekClass::Sequential;
    assert_eq!(page.read_guard().is_some(), remote);
}

fn shaped_options(link: &Arc<lt_source::Link>) -> ZipOptions {
    use lt_format_host::source::Medium;
    use lt_source::{ByteSource, FileSource, ShapedSource};

    let link = Arc::clone(link);
    ZipOptions {
        medium: Some(Medium::new(move |path| {
            let source = ShapedSource::new(FileSource::open(path)?, Arc::clone(&link));
            Ok(Arc::new(source) as Arc<dyn ByteSource>)
        })),
        ..ZipOptions::default()
    }
}

#[test]
fn a_directory_longer_than_the_first_window_is_still_read_once() {
    // Long names push the first hundred entries past the 64 KiB first
    // window, so opening reads past it and finishing the listing would read
    // it again without the span cache.
    read_a_long_directory_once(120, 1800, 200_000);
}

#[test]
fn an_opening_prefix_of_several_megabytes_is_still_read_once() {
    // A hundred names of 40 KB: the opening alone reads about 4 MB, which a
    // four-megabyte cache could not hold.
    read_a_long_directory_once(150, 40_000, 5_000_000);
}

#[test]
fn a_remote_book_shows_its_first_page_before_listing_the_directory() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use lt_source::{Link, LinkProfile};

    let names: Vec<&'static str> = (0..20_000)
        .map(|n| &*Box::leak(format!("page-{n:07}.png").into_boxed_str()))
        .collect();
    let members = names
        .iter()
        .map(|name| (MemberSpec::stored(name.as_bytes()), PNG));
    let bytes = fixture(members);
    let location = locate_directory(bytes.as_slice()).unwrap();
    assert!(location.size > 1 << 20, "{}", location.size);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.cbz");
    fs::write(&path, &bytes).unwrap();

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let mut book = Book::open_zip(&path, stills(), &shaped_options(&link)).unwrap();
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    // The head probe, the end record, the directory's first window and one
    // read for the member with its header: the rest of the directory waits.
    let reads = link.reads();
    assert_eq!(reads.len(), 4, "{reads:?}");
    let member = 30 + names[0].len() as u64 + PNG.len() as u64 + lt_provider_zip::LOCAL_EXTRA_SLACK;
    assert!(link.bytes() <= 65_536 + 65_557 + (64 << 10) + member);
    assert!(
        link.elapsed() <= Duration::from_millis(200),
        "{:?}",
        link.elapsed()
    );
    let shown = book.locator(book.order().request(0).unwrap().handle());
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = Arc::clone(&cancelled);
    link.trigger_at(link.elapsed() + Duration::from_nanos(1), move || {
        cancel.store(true, Ordering::Release);
    });
    assert!(matches!(
        book.finish_listing_cancellable(&cancelled),
        Err(BookError::Provider(ProviderError::Cancelled))
    ));
    assert_eq!(link.reads().len(), reads.len() + 1);
    assert!(!book.is_listing_complete());
    assert!(book.finish_listing().unwrap());
    assert_eq!(
        book.locator(book.order().request(0).unwrap().handle()),
        shown
    );
}

fn read_a_long_directory_once(entries: usize, name_len: usize, min_directory: u64) {
    use lt_source::{Link, LinkProfile};

    let names: Vec<&'static str> = (0..entries)
        .map(|n| &*Box::leak(format!("{n:0>name_len$}.png").into_boxed_str()))
        .collect();
    let members = names
        .iter()
        .map(|name| (MemberSpec::stored(name.as_bytes()), PNG));
    let bytes = fixture(members);
    let location = locate_directory(bytes.as_slice()).unwrap();
    assert!(location.size > min_directory, "{}", location.size);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.cbz");
    fs::write(&path, &bytes).unwrap();

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let mut book = Book::open_zip(&path, stills(), &shaped_options(&link)).unwrap();
    assert!(book.finish_listing().unwrap());
    assert_eq!(book.decode(entries - 1).unwrap().frame.shape.width, 41);
    let read = link.bytes();
    // The registry's 64 KiB head probe, the end record, the directory and
    // the member's header, name and data: each once. The member's first read
    // may reach a little past it, into the directory.
    let name = names[entries - 1].len() as u64;
    let member = 30 + name + PNG.len() as u64 + lt_provider_zip::LOCAL_EXTRA_SLACK;
    let once = 65_536 + 65_557 + location.size + member;
    assert!(read <= once, "{read} > {once}");
    assert!(read <= PNG.len() as u64 + location.size + (512 << 10));
}

#[test]
fn a_mount_that_stops_answering_on_the_first_read_is_reported_as_blocked() {
    use lt_format_host::source::Medium;
    use lt_source::{ByteSource, FileSource, ReadWatch, WatchedSource};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hung.cbz");
    fs::write(&path, fixture([(MemberSpec::stored(b"page 1.png"), PNG)])).unwrap();
    let watch = ReadWatch::new();
    watch.abandon();
    let medium = {
        let watch = Arc::clone(&watch);
        Medium::new(move |path| {
            let source = WatchedSource::new(FileSource::open(path)?, Arc::clone(&watch));
            Ok(Arc::new(source) as Arc<dyn ByteSource>)
        })
    };
    let options = ZipOptions {
        medium: Some(medium),
        ..ZipOptions::default()
    };
    let error = Book::open_zip(&path, stills(), &options).err().unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");
    // A zero-sized chunk is raised to one byte rather than looping or panicking.
    let _ = Medium::new(|_| unreachable!("never opened")).with_remote_read(0);
}

type OpenFn = fn(
    Box<dyn lt_format_api::ByteSource>,
) -> Result<Box<dyn lt_format_api::Session>, lt_format_api::ProviderError>;

/// Opens `path` with an archive provider that runs `open` against a source
/// whose reads at the listed offsets fail once with a blocked mount.
fn open_with_archive_provider(
    path: &Path,
    fail_once: &[u64],
    open: OpenFn,
) -> Result<Book, BookError> {
    use lt_format_api::{
        AccessClass, ByteSource as ProviderSource, FormatProvider, MediaClass, ProbeResult,
        ProviderError, ProviderInfo, Session,
    };
    use lt_format_host::source::Medium;
    use lt_source::{ByteSource, FileSource};
    use std::sync::Mutex;

    /// Fails the listed offsets once each with a mount not answering.
    struct Flaky {
        inner: FileSource,
        fail_once: Mutex<Vec<u64>>,
    }

    impl ByteSource for Flaky {
        fn len(&self) -> Option<u64> {
            self.inner.len()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut pending = self.fail_once.lock().unwrap();
            if let Some(at) = pending.iter().position(|&listed| listed == offset) {
                pending.remove(at);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    lt_source::MountBlocked,
                ));
            }
            drop(pending);
            // A short read, as a share returns: two bytes at this offset.
            let take = if offset == 7777 {
                buf.len().min(2)
            } else {
                buf.len()
            };
            self.inner.read_at(offset, &mut buf[..take])
        }
    }

    /// An archive provider that reads past the head when it opens, as most do.
    struct Reads(ProviderInfo, OpenFn);

    impl FormatProvider for Reads {
        fn info(&self) -> &ProviderInfo {
            &self.0
        }

        fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            Ok(ProbeResult {
                score: 100,
                media: MediaClass::Archive,
                access: AccessClass::Random,
            })
        }

        fn open(
            &mut self,
            source: Box<dyn ProviderSource>,
        ) -> Result<Box<dyn Session>, ProviderError> {
            (self.1)(source)
        }
    }

    let fail_once = fail_once.to_vec();
    let mut archives = Registry::default();
    archives
        .register_zip(&ZipOptions {
            medium: Some(Medium::new(move |path| {
                Ok(Arc::new(Flaky {
                    inner: FileSource::open(path)?,
                    fail_once: Mutex::new(fail_once.clone()),
                }) as Arc<dyn ByteSource>)
            })),
            ..ZipOptions::default()
        })
        .unwrap();
    archives
        .register(Registration {
            provider: Box::new(Reads(
                ProviderInfo {
                    id: "test.archive".into(),
                    version: "1".into(),
                    media: vec![MediaClass::Archive],
                    extensions: vec!["cbz".into()],
                },
                open,
            )),
            executor: Executor::Builtin,
            priority: 1,
        })
        .unwrap();
    Book::open(path, &mut archives, stills())
}

#[test]
fn a_selected_provider_whose_own_read_meets_a_blocked_mount_fails_recoverably() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opaque.cbz");
    fs::write(&path, vec![0_u8; 100_000]).unwrap();
    // The provider propagates the failed read.
    let error = open_with_archive_provider(&path, &[70_000], |source| {
        source.read_at(70_000, &mut [0; 16])?;
        Err(lt_format_api::ProviderError::Unsupported)
    })
    .err()
    .unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");
    // The provider keeps the failure, reads elsewhere successfully, then
    // reports the failure: the other read proves nothing about the first.
    let error = open_with_archive_provider(&path, &[70_000], |source| {
        let failed = source.read_at(70_000, &mut [0; 16]).unwrap_err();
        source.read_at(80_000, &mut [0; 16]).unwrap();
        Err(failed.into())
    })
    .err()
    .unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");
    // Two blocked reads, only the second retried: the first is still unanswered.
    let error = open_with_archive_provider(&path, &[70_000, 80_000], |source| {
        let failed = source.read_at(70_000, &mut [0; 16]).unwrap_err();
        source.read_at(80_000, &mut [0; 16]).unwrap_err();
        source.read_at(80_000, &mut [0; 16]).unwrap();
        Err(failed.into())
    })
    .err()
    .unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");
    // A short read that stopped where the mount blocked: the retry that
    // stops short of that offset has not answered it.
    let error = open_with_archive_provider(&path, &[7779], |source| {
        let failed = source.read_at(7777, &mut [0; 8]).unwrap_err();
        assert_eq!(source.read_at(7777, &mut [0; 1]).unwrap(), 1);
        Err(failed.into())
    })
    .err()
    .unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");
    // A retry that reaches it has; a provider's own unrelated failure is its own.
    let error = open_with_archive_provider(&path, &[7779], |source| {
        source.read_at(7777, &mut [0; 8]).unwrap_err();
        source.read_at(7777, &mut [0; 8]).unwrap();
        Err(lt_format_api::ProviderError::OutputRejected(
            "not a read".into(),
        ))
    })
    .err()
    .unwrap();
    assert!(!error.is_mount_blocked(), "{error:?}");
    // A read that asks for nothing is not an answer to the one that failed.
    let error = open_with_archive_provider(&path, &[70_000], |source| {
        let failed = source.read_at(70_000, &mut [0; 16]).unwrap_err();
        source.read_at(70_000, &mut []).unwrap();
        Err(failed.into())
    })
    .err()
    .unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");
}

#[test]
fn a_blocked_read_while_listing_an_opened_archive_is_recoverable() {
    use lt_format_api::{Description, ListPage, ProviderError, Session};

    struct Lists(Box<dyn lt_format_api::ByteSource>);

    impl Session for Lists {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn decode(
            &mut self,
            _: &lt_format_api::DecodeRequest,
            _: &mut dyn lt_format_api::FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn list(&mut self, _: u64, _: u32) -> Result<ListPage, ProviderError> {
            self.0.read_at(70_000, &mut [0; 16])?;
            Err(ProviderError::Unsupported)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opaque.cbz");
    fs::write(&path, vec![0_u8; 100_000]).unwrap();
    let error = open_with_archive_provider(&path, &[70_000], |source| Ok(Box::new(Lists(source))))
        .err()
        .unwrap();
    assert!(error.is_mount_blocked(), "{error:?}");

    // A blocked optional read the provider ignored does not make its own
    // invalid listing a mount problem.
    struct Rejects;

    impl Session for Rejects {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn decode(
            &mut self,
            _: &lt_format_api::DecodeRequest,
            _: &mut dyn lt_format_api::FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn list(&mut self, _: u64, _: u32) -> Result<ListPage, ProviderError> {
            Err(ProviderError::OutputRejected(
                "cursor did not advance".into(),
            ))
        }
    }

    let error = open_with_archive_provider(&path, &[70_000], |source| {
        let _ = source.read_at(70_000, &mut [0; 16]);
        Ok(Box::new(Rejects))
    })
    .err()
    .unwrap();
    assert!(!error.is_mount_blocked(), "{error:?}");
}

#[test]
fn a_provider_whose_blocked_read_recovered_on_retry_still_falls_back_to_zip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fine.cbz");
    fs::write(&path, fixture([(MemberSpec::stored(b"page.png"), PNG)])).unwrap();
    // The same offset answers on retry, with bytes or with end of file.
    for offset in [64, 1_000_000] {
        let book = open_with_archive_provider(&path, &[offset], |source| {
            for at in [64, 1_000_000] {
                // Each offset may fail once; its retry answers, with bytes or end of file.
                if source.read_at(at, &mut [0; 8]).is_err() {
                    source.read_at(at, &mut [0; 8])?;
                }
            }
            Err(lt_format_api::ProviderError::Unsupported)
        })
        .unwrap_or_else(|error| panic!("offset {offset}: {error:?}"));
        assert_eq!(book.count(), 1);
    }
}

#[test]
fn a_member_refused_for_credit_is_not_fetched_again_on_resubmission() {
    use lt_format_host::book::{CodecInputBudget, DecodeBudget, DecodeQuality};
    use lt_source::{Link, LinkProfile};
    use std::sync::atomic::AtomicBool;

    fn required(_: &str, _: &[u8], _: u64, _: bool) -> u64 {
        10 << 20
    }

    for storage in [Storage::Stored, Storage::Deflated] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refused.cbz");
        let member = MemberSpec {
            storage,
            ..MemberSpec::stored(b"page.png")
        };
        fs::write(&path, fixture([(member, WIDE), (member, PNG)])).unwrap();
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let mut book = Book::open_zip(&path, stills(), &shaped_options(&link)).unwrap();
        book.finish_listing().unwrap();
        let request = book.order().request(0).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let budget = |reserved, scratch| DecodeBudget {
            codec_input: Some(CodecInputBudget { reserved, required }),
            scratch,
            ..DecodeBudget::default()
        };
        let decode = |reserved, scratch| {
            book.page_decode(request).unwrap().decode(
                &mut stills(),
                DecodeQuality::Preview,
                budget(reserved, scratch),
                Arc::clone(&cancelled),
            )
        };

        // The first reservation is too small for the codec's input credit.
        let refused = decode(1 << 20, 128 << 20).err().unwrap();
        assert!(
            matches!(refused, BookError::InputRequired(n) if n == 10 << 20),
            "{refused:?}"
        );
        // Another page is refused in between, as a single read slot allows.
        let other = book.order().request(1).unwrap();
        let refused = book
            .page_decode(other)
            .unwrap()
            .decode(
                &mut stills(),
                DecodeQuality::Preview,
                budget(1 << 20, 128 << 20),
                Arc::clone(&cancelled),
            )
            .err()
            .unwrap();
        assert!(
            matches!(refused, BookError::InputRequired(_)),
            "{refused:?}"
        );
        let fetched = link.bytes();
        // Then too small for its scratch; neither resubmission reads the source.
        let refused = decode(10 << 20, 0).err().unwrap();
        assert!(
            matches!(refused, BookError::ScratchRequired(_)),
            "{refused:?}"
        );
        assert!(decode(10 << 20, 128 << 20).is_ok());
        assert_eq!(
            link.bytes(),
            fetched,
            "{storage:?}: the member is held, not refetched"
        );
        // A decode that needed no refusal holds nothing: the next one reads again.
        assert!(decode(10 << 20, 128 << 20).is_ok());
        assert!(link.bytes() > fetched, "{storage:?}");
    }
}

#[test]
fn a_remote_book_seeks_a_distant_page_before_listing_the_directory() {
    use lt_core::locator::DecodeMember;
    use lt_format_host::book::{CodecInputBudget, DecodeBudget, DecodeQuality};
    use lt_source::{Link, LinkProfile};
    use std::sync::atomic::AtomicBool;

    fn required(_: &str, _: &[u8], _: u64, _: bool) -> u64 {
        10 << 20
    }

    let mut names: Vec<String> = (0..20_000).map(|n| format!("page-{n:07}.png")).collect();
    // A member that is not a page, in name order among the pages.
    names.insert(10_001, "page-0010000.txt".to_owned());
    let members = names
        .iter()
        .map(|name| (MemberSpec::stored(name.as_bytes()), PNG));
    let bytes = fixture(members);
    assert!(locate_directory(bytes.as_slice()).unwrap().size > 1 << 20);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.cbz");
    fs::write(&path, &bytes).unwrap();

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let mut book = Book::open_zip(&path, stills(), &shaped_options(&link)).unwrap();
    let opened = link.reads().len();
    let page = book.seek_page(b"page-0015000.png", 0).unwrap().unwrap();
    // One window of the directory: the end record's span already holds its tail.
    let sought = &link.reads()[opened..];
    assert_eq!(sought.len(), 1, "{sought:?}");
    assert!(book.count() < 20_000, "the listing is not finished");
    assert_eq!(page.name(), "page-0015000.png");
    assert!(page.serial());
    assert!(matches!(
        page.member(),
        Some(DecodeMember::Provider {
            provider,
            occurrence: PageSelector::Member { raw_name, duplicate: 0 },
        })
            if provider.starts_with("org.leafturn.zip@") && &**raw_name == b"page-0015000.png"
    ));

    // Refused for credit, then resubmitted: the member is fetched once.
    let cancelled = Arc::new(AtomicBool::new(false));
    let budget = |reserved| DecodeBudget {
        codec_input: Some(CodecInputBudget { reserved, required }),
        ..DecodeBudget::default()
    };
    let refused = page
        .decode(
            &mut stills(),
            DecodeQuality::Preview,
            budget(1 << 20),
            Arc::clone(&cancelled),
        )
        .err()
        .unwrap();
    assert!(
        matches!(refused, BookError::InputRequired(_)),
        "{refused:?}"
    );
    let fetched = link.bytes();
    let decoded = page
        .decode(
            &mut stills(),
            DecodeQuality::Preview,
            budget(10 << 20),
            Arc::clone(&cancelled),
        )
        .unwrap();
    assert_eq!(decoded.frame.shape.width, 41);
    assert_eq!(link.bytes(), fetched, "the member is held, not refetched");

    assert!(book.seek_page(b"page-0010000.txt", 0).unwrap().is_none());
    assert!(book.seek_page(b"page-0015000.png", 1).unwrap().is_none());
    assert!(book.seek_page(b"missing.png", 0).unwrap().is_none());

    // Once listed, the page comes from the index and is named by its slot.
    assert!(book.finish_listing().unwrap());
    let listed = book.seek_page(b"page-0015000.png", 0).unwrap().unwrap();
    assert_eq!(listed.member(), Some(&DecodeMember::ZipSlot(15_001)));
    assert_eq!(book.decode(15_000).unwrap().frame.shape.width, 41);
    assert!(book.seek_page(b"page-0010000.txt", 0).unwrap().is_none());
    assert!(book.seek_page(b"page-0015000.png", 1).unwrap().is_none());
}

#[test]
fn only_a_built_in_zip_seeks_a_page_by_name() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("page.png"), PNG).unwrap();
    let book = Book::open_folder(dir.path(), stills(), &FolderOptions::default()).unwrap();
    assert!(book.seek_page(b"page.png", 0).unwrap().is_none());
}

#[test]
fn seek_page_handles_local_large_zips_directories_shift_jis_and_revision_changes() {
    use lt_format_host::book::{DecodeBudget, DecodeQuality};

    let mut names: Vec<Vec<u8>> = (0..8_000_u32)
        .map(|n| format!("page-{n:06}.png").into_bytes())
        .collect();
    // A directory entry and an unflagged Shift-JIS filename containing a 0x5C
    // trail byte (`表` = 0x95 0x5C, not a path separator) placed after ASCII prefix.
    names.insert(5_000, b"page-004999/".to_vec());
    let sjis_name = b"page-005000_\x95\x5c.png".to_vec();
    names.insert(5_002, sjis_name.clone());
    let bytes = fixture(names.iter().map(|name| {
        let mut spec = MemberSpec::stored(name.as_slice());
        spec.utf8_flag = false;
        (spec, PNG)
    }));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local-large.cbz");
    fs::write(&path, &bytes).unwrap();

    let options = ZipOptions {
        names: NamePolicy::Auto {
            fallback: Encoding::for_label(b"shift_jis").unwrap(),
        },
        ..ZipOptions::default()
    };
    let book = Book::open_zip(&path, stills(), &options).unwrap();
    // Local RandomAccess large ZIP sought before finish_listing decodes whole.
    let page = book.seek_page(b"page-006000.png", 0).unwrap().unwrap();
    let decoded = page
        .decode(
            &mut stills(),
            DecodeQuality::Preview,
            DecodeBudget::default(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .unwrap();
    assert_eq!(decoded.frame.shape.width, 41);

    // Directory entries are skipped.
    assert!(book.seek_page(b"page-004999/", 0).unwrap().is_none());

    // Shift-JIS non-UTF-8 entry under Auto falls back to Shift-JIS instead of U+FFFD.
    let sjis_page = book.seek_page(&sjis_name, 0).unwrap().unwrap();
    assert_eq!(sjis_page.name(), "page-005000_表.png");

    // Archive modified on disk triggers BookError::Changed.
    let mut modified = bytes;
    modified.push(0);
    fs::write(&path, &modified).unwrap();
    assert!(matches!(
        book.seek_page(b"page-006000.png", 0),
        Err(BookError::Changed)
    ));
}

#[test]
fn aliased_local_header_offsets_do_not_reuse_held_refused_bytes() {
    use lt_format_host::book::{CodecInputBudget, DecodeBudget, DecodeQuality};
    use lt_source::{Link, LinkProfile};
    use std::sync::atomic::AtomicBool;

    fn required(_: &str, _: &[u8], _: u64, _: bool) -> u64 {
        10 << 20
    }

    // Build a small ZIP with two central-directory entries aliasing the exact
    // same local header offset: entry 0 is valid, entry 1 is marked encrypted.
    let single = fixture([(MemberSpec::stored(b"a.png"), PNG)]);
    let crc = lt_provider_zip::ZipIndex::open(&single, DEFAULT_INDEX_BUDGET)
        .unwrap()
        .get(0)
        .unwrap()
        .entry
        .crc32;
    let mut raw = Vec::new();
    let len = u32::try_from(PNG.len()).unwrap();
    let name_a = b"a.png";
    let name_b = b"b.png";
    // Local file header for a.png at offset 0.
    raw.extend_from_slice(b"PK\x03\x04");
    raw.extend_from_slice(&20_u16.to_le_bytes());
    raw.extend_from_slice(&0_u16.to_le_bytes());
    raw.extend_from_slice(&0_u16.to_le_bytes());
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&crc.to_le_bytes());
    raw.extend_from_slice(&len.to_le_bytes());
    raw.extend_from_slice(&len.to_le_bytes());
    raw.extend_from_slice(&u16::try_from(name_a.len()).unwrap().to_le_bytes());
    raw.extend_from_slice(&0_u16.to_le_bytes());
    raw.extend_from_slice(name_a);
    raw.extend_from_slice(PNG);

    let cd_offset = u32::try_from(raw.len()).unwrap();
    for (name, flags) in [(name_a.as_slice(), 0_u16), (name_b.as_slice(), 1_u16)] {
        raw.extend_from_slice(b"PK\x01\x02");
        raw.extend_from_slice(&45_u16.to_le_bytes());
        raw.extend_from_slice(&20_u16.to_le_bytes());
        raw.extend_from_slice(&flags.to_le_bytes());
        raw.extend_from_slice(&0_u16.to_le_bytes());
        raw.extend_from_slice(&0_u32.to_le_bytes());
        raw.extend_from_slice(&crc.to_le_bytes());
        raw.extend_from_slice(&len.to_le_bytes());
        raw.extend_from_slice(&len.to_le_bytes());
        raw.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        raw.extend_from_slice(&0_u16.to_le_bytes());
        raw.extend_from_slice(&0_u16.to_le_bytes());
        raw.extend_from_slice(&0_u16.to_le_bytes());
        raw.extend_from_slice(&0_u16.to_le_bytes());
        raw.extend_from_slice(&0_u32.to_le_bytes());
        raw.extend_from_slice(&0_u32.to_le_bytes()); // both alias offset 0
        raw.extend_from_slice(name);
    }
    let cd_size = u32::try_from(raw.len()).unwrap() - cd_offset;
    raw.extend_from_slice(b"PK\x05\x06");
    raw.extend_from_slice(&0_u16.to_le_bytes());
    raw.extend_from_slice(&0_u16.to_le_bytes());
    raw.extend_from_slice(&2_u16.to_le_bytes());
    raw.extend_from_slice(&2_u16.to_le_bytes());
    raw.extend_from_slice(&cd_size.to_le_bytes());
    raw.extend_from_slice(&cd_offset.to_le_bytes());
    raw.extend_from_slice(&0_u16.to_le_bytes());

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("aliased.cbz");
    fs::write(&path, &raw).unwrap();

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let mut book = Book::open_zip(&path, stills(), &shaped_options(&link)).unwrap();
    book.finish_listing().unwrap();
    let page_a = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let page_b = book.page_decode(book.order().request(1).unwrap()).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let small_budget = DecodeBudget {
        codec_input: Some(CodecInputBudget {
            reserved: 1 << 20,
            required,
        }),
        ..DecodeBudget::default()
    };
    let big_budget = DecodeBudget {
        codec_input: Some(CodecInputBudget {
            reserved: 10 << 20,
            required,
        }),
        ..DecodeBudget::default()
    };

    // Entry A is fetched and held on credit refusal.
    assert!(matches!(
        page_a.decode(
            &mut stills(),
            DecodeQuality::Preview,
            small_budget,
            Arc::clone(&cancelled)
        ),
        Err(BookError::InputRequired(_))
    ));
    // Entry B aliases offset 0 but is encrypted; it must NOT reuse A's held bytes.
    assert!(matches!(
        page_b.decode(
            &mut stills(),
            DecodeQuality::Preview,
            big_budget,
            Arc::clone(&cancelled)
        ),
        Err(BookError::Zip(ZipError::PasswordRequired)
            | BookError::Provider(ProviderError::PasswordRequired))
    ));
}

#[test]
fn listing_completion_root_locator_and_same_zip_member_identity() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use lt_source::{Link, LinkProfile};

    let dir = tempfile::tempdir().unwrap();
    let payload_a = PNG;
    let payload_b = WIDE;

    // 1. Large sorted ZIP (> 100 entries) with duplicate names.
    let path = dir.path().join("many.cbz");
    let mut zip = ZipBuilder::new(BufWriter::new(fs::File::create(&path).unwrap()));
    for i in 0..140 {
        let name = format!("page-{i:04}.png");
        zip.add(MemberSpec::stored(name.as_bytes()), payload_a)
            .unwrap();
    }
    zip.add(MemberSpec::stored(b"page-0140.png"), payload_a)
        .unwrap();
    zip.add(MemberSpec::stored(b"page-0140.png"), payload_b)
        .unwrap();
    zip.finish(b"", Zip64::Auto).unwrap().into_inner().unwrap();

    let mut book = Book::open_zip(&path, stills(), &ZipOptions::default()).unwrap();
    assert!(!book.is_listing_complete());
    let first_handle = book.order().request(0).unwrap().handle();
    assert_eq!(
        *book.root_locator(),
        book.locator(first_handle).unwrap().root
    );

    let sought_dup0 = book.seek_page(b"page-0140.png", 0).unwrap().unwrap();
    let sought_dup1 = book.seek_page(b"page-0140.png", 1).unwrap().unwrap();
    assert!(!sought_dup0.same_zip_member(&sought_dup1));

    assert!(book.finish_listing().unwrap());
    assert!(book.is_listing_complete());
    let settled_dup0 = book
        .page_decode(book.order().request(140).unwrap())
        .unwrap();
    let settled_dup1 = book
        .page_decode(book.order().request(141).unwrap())
        .unwrap();
    assert!(sought_dup0.same_zip_member(&settled_dup0));
    assert!(sought_dup1.same_zip_member(&settled_dup1));
    assert!(!sought_dup0.same_zip_member(&settled_dup1));

    // 2. A folder book reports complete on open and never matches a ZIP page.
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("001.png"), payload_a).unwrap();
    let folder_book = Book::open_folder(&folder, stills(), &Default::default()).unwrap();
    assert!(folder_book.is_listing_complete());
    let folder_page = folder_book
        .page_decode(folder_book.order().request(0).unwrap())
        .unwrap();
    assert!(!sought_dup0.same_zip_member(&folder_page));

    // 3. A ZIP that promotes to Contents::Nested on finish_listing returns false
    //    from same_zip_member against the pre-promotion sought page.
    let inner_path = dir.path().join("inner.cbz");
    let mut inner = ZipBuilder::new(BufWriter::new(fs::File::create(&inner_path).unwrap()));
    inner
        .add(MemberSpec::stored(b"nested.png"), payload_a)
        .unwrap();
    inner
        .finish(b"", Zip64::Auto)
        .unwrap()
        .into_inner()
        .unwrap();
    let inner_bytes = fs::read(&inner_path).unwrap();

    let outer_path = dir.path().join("outer.cbz");
    let mut outer = ZipBuilder::new(BufWriter::new(fs::File::create(&outer_path).unwrap()));
    for i in 0..120 {
        let name = format!("page-{i:04}.png");
        outer
            .add(MemberSpec::stored(name.as_bytes()), payload_a)
            .unwrap();
    }
    outer
        .add(MemberSpec::stored(b"zzz-inner.cbz"), &inner_bytes)
        .unwrap();
    outer
        .finish(b"", Zip64::Auto)
        .unwrap()
        .into_inner()
        .unwrap();

    let bytes = fs::read(&outer_path).unwrap();
    let index = lt_provider_zip::ZipIndex::open(bytes.as_slice(), DEFAULT_INDEX_BUDGET).unwrap();
    let nested_header = index.iter().last().unwrap().entry.header_offset;
    let probe = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let mut full = local_zip(&outer_path, &shaped_options(&probe));
    let opening_reads = probe.reads().len();
    let complete = Arc::new(AtomicBool::new(false));
    assert!(full.finish_listing_cancellable(&complete).unwrap());
    let nested_read = probe.reads()[opening_reads..]
        .iter()
        .find(|read| read.offset == nested_header)
        .copied()
        .expect("promotion reads the nested member");
    complete.store(true, Ordering::Release);
    assert_eq!(full.decode(120).unwrap().frame.shape.width, 41);

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let mut interrupted = local_zip(&outer_path, &shaped_options(&link));
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    link.trigger_at(nested_read.returned, move || {
        flag.store(true, Ordering::Release);
    });
    assert!(matches!(
        interrupted.finish_listing_cancellable(&cancelled),
        Err(BookError::Provider(ProviderError::Cancelled))
    ));
    assert_eq!(link.elapsed(), nested_read.returned);
    assert!(!interrupted.is_listing_complete());

    let mut outer_book = Book::open_zip(&outer_path, stills(), &ZipOptions::default()).unwrap();
    assert!(!outer_book.is_listing_complete());
    let sought_outer = outer_book.seek_page(b"page-0115.png", 0).unwrap().unwrap();
    assert!(outer_book.finish_listing().unwrap());
    let promoted_page = outer_book
        .page_decode(outer_book.order().request(115).unwrap())
        .unwrap();
    assert!(
        !sought_outer.same_zip_member(&promoted_page),
        "promoted nested page must not match pre-promotion ZIP member"
    );
}
