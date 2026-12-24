//! Exercise archive listing and still decode through the provider registry.

use std::{
    fs,
    path::{Path, PathBuf},
};

use lt_core::{
    book_setting::ReadOrder,
    locator::{PageSelector, Resolution},
    page_order::PageListing as _,
};

use lt_format_host::book::{
    Book, BookError, FolderOptions, FolderRecursion, MEMBER_BYTES, PageOrdering,
};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_i18n::Language;
use lt_png::PngProvider;
use lt_provider_zip::{NamePolicy, ZipProvider};

fn sample(extension: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/kill-test")
        .join(format!("sample.{extension}"))
}

fn stills() -> Registry {
    let mut stills = Registry::default();
    stills
        .register(Registration {
            provider: Box::new(PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    stills
}

fn archives() -> Registry {
    let mut archives = Registry::default();
    archives
        .register(Registration {
            provider: Box::new(ZipProvider::new(NamePolicy::Utf8)),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    archives
}

#[test]
fn cbz_follows_central_directory_order_and_decodes_each_duplicate() {
    let mut book = Book::open(&sample("cbz"), &mut archives(), stills()).unwrap();
    let pages = [
        ("page 10.png", [0xff, 0xed, 0xca, 0xff]),
        ("chapter/page 2.PNG", [0xd9, 0xe9, 0xef, 0xff]),
        ("page 10.png", [0xed, 0xdc, 0xcf, 0xff]),
    ];
    assert_eq!(book.count(), pages.len());
    for (index, (name, pixel)) in pages.into_iter().enumerate() {
        assert_eq!(book.name(index).as_deref(), Some(name));
        let decoded = book.decode(index).unwrap();
        assert_eq!(
            (decoded.frame.shape.width, decoded.frame.shape.height),
            (400, 560)
        );
        assert_eq!(decoded.frame.pixels[..4], pixel);
        assert_eq!(decoded.orientation, 0);
    }
    for (index, duplicate) in [(0, 0), (2, 1)] {
        let handle = book.order().request(index).unwrap().handle();
        let locator = book.locator(handle).unwrap();
        assert_eq!(
            locator.occurrence.selector,
            PageSelector::Member {
                raw_name: b"page 10.png".as_slice().into(),
                duplicate
            }
        );
        assert_eq!(book.resolve(&locator), Resolution::Exact(handle));
        let reopened = Book::open(&sample("cbz"), &mut archives(), stills()).unwrap();
        assert_eq!(
            reopened.resolve(&locator),
            Resolution::Exact(reopened.order().request(index).unwrap().handle())
        );
    }
    assert_eq!(book.name(3), None);
    assert!(matches!(book.decode(3), Err(BookError::Provider(_))));
}

#[test]
fn a_book_without_matching_still_formats_is_a_clear_error() {
    let result = Book::open(&sample("cbz"), &mut archives(), Registry::default());
    assert!(matches!(result, Err(BookError::Empty)));
}

const PNG: &[u8] = include_bytes!("../../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");

#[test]
fn folder_filename_collation_uses_the_chosen_language_and_keeps_the_page() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["阿 10.png", "阿 2.png", "中.png"] {
        fs::write(dir.path().join(name), PNG).unwrap();
    }
    let mut book = Book::open_folder(dir.path(), stills(), &FolderOptions::default()).unwrap();
    let names = |book: &Book| {
        (0..book.count())
            .map(|index| book.name(index).unwrap().into_owned())
            .collect::<Vec<_>>()
    };
    let entry = names(&book);
    book.sort(PageOrdering::FileName);
    assert_eq!(names(&book), ["中.png", "阿 2.png", "阿 10.png"]);
    assert!(book.select(0));
    let previous = book.order().request(0).unwrap();
    let mut book = book.with_filename_language(Language::SimplifiedChinese);
    assert_eq!(names(&book), ["阿 2.png", "阿 10.png", "中.png"]);
    assert_eq!(book.active(), Some(previous.handle()));
    assert_eq!(book.order().ordinal(previous.handle()), Some(2));
    assert!(!book.order().owns(previous));
    book.sort(PageOrdering::Entry);
    assert_eq!(names(&book), entry);
    let mut book = book.with_filename_language(Language::TraditionalChinese);
    book.sort(PageOrdering::FileName);
    assert_eq!(names(&book), ["中.png", "阿 2.png", "阿 10.png"]);
}

#[test]
fn folder_book_excludes_junk_and_keeps_occurrence_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("book");
    for directory in ["chapter 2", "chapter 10", "__macosx", ".DS_Store"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    for file in [
        "page 10.png",
        "page 2.png",
        "__macosx/junk.png",
        ".DS_Store/junk.png",
        "chapter 2/cover.png",
        "chapter 10/cover.png",
    ] {
        fs::write(root.join(file), PNG).unwrap();
    }
    fs::write(root.join("chapter 2/.DS_Store"), "junk").unwrap();
    let options = FolderOptions {
        recursion: FolderRecursion::On,
        ..FolderOptions::default()
    };
    let mut book = Book::open_folder(&root, stills(), &options).unwrap();
    let first = book.order().request(0).unwrap().handle();
    let listing = book.listing();
    assert_eq!(
        book.locator(first).unwrap().occurrence.selector,
        PageSelector::File("chapter 10/cover.png".into())
    );
    book.sort(PageOrdering::FileName);
    assert_eq!(listing.order().request(0).unwrap().handle(), first);
    assert_eq!(listing.label(first).as_deref(), Some("cover.png"));
    assert_eq!(
        (0..book.count())
            .map(|i| book.name(i).unwrap())
            .collect::<Vec<_>>(),
        ["page 2.png", "page 10.png", "cover.png", "cover.png"]
    );
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert!(book.active().is_none());
    assert!(!book.turn(true));
    assert!(!book.select(4));
    assert!(book.select(2));
    let old = book.order().request(2).unwrap();
    let duplicate = book.order().request(3).unwrap();
    let saved = book.locator(old.handle()).unwrap();
    assert_eq!(
        saved.occurrence.selector,
        PageSelector::File("chapter 2/cover.png".into())
    );
    assert_ne!(
        book.locator(duplicate.handle())
            .unwrap()
            .occurrence
            .selector,
        saved.occurrence.selector
    );

    book.sort(PageOrdering::FileNameDescending);
    book.set_direction(ReadOrder::RightToLeft);
    assert_eq!(book.active(), Some(old.handle()));
    assert!(!book.accepts_completion(old));
    assert!(matches!(book.decode_request(old), Err(BookError::Changed)));
    assert!(book.turn(false));
    assert_eq!(
        book.active(),
        Some(book.order().request(2).unwrap().handle())
    );
    assert!(book.turn(true));
    assert_eq!(book.active(), Some(old.handle()));
    let new_order = book.order().request(1).unwrap();
    assert!(book.accepts_completion(new_order));

    let too_small = FolderOptions {
        limits: lt_format_host::book::FolderLimits {
            entries: 0,
            ..options.limits
        },
        ..options.clone()
    };
    assert!(book.refresh_folder(&too_small).is_err());
    assert!(book.accepts_completion(new_order));

    let filtered = FolderOptions {
        exclusions: FolderOptions::compile_exclusions([
            "",
            "^chapter 2$",
            "^__MACOSX$",
            r"^\.DS_Store$",
            r"^PAGE 10\.PNG$",
        ])
        .unwrap(),
        ..options.clone()
    };
    assert!(FolderOptions::compile_exclusions(["["]).is_err());
    book.refresh_folder(&filtered).unwrap();
    assert_eq!(book.selection(), Some(Resolution::Missing));
    assert!(!book.accepts_completion(new_order));
    assert_eq!(book.count(), 2);
    assert!(book.active().is_none());

    book.refresh_folder(&options).unwrap();
    let restored = book.active().unwrap();
    assert_eq!(book.selection(), Some(Resolution::Exact(restored)));
    assert_ne!(restored, old.handle());
    assert!(book.locator(old.handle()).is_none());
    assert_eq!(book.locator(restored).unwrap(), saved);
    fs::write(root.join("page 3.png"), PNG).unwrap();
    book.refresh_folder(&options).unwrap();
    assert_eq!(
        book.active()
            .map(|page| book.locator(page).unwrap().occurrence),
        Some(saved.occurrence)
    );

    let mut image = Book::open(&root.join("page 2.png"), &mut archives(), stills()).unwrap();
    assert_eq!(image.count(), 1);
    let only_page = image.order().request(0).unwrap().handle();
    assert_eq!(
        image.locator(only_page).unwrap().occurrence.selector,
        PageSelector::Loose
    );
    assert!(image.decode(0).is_ok());
    assert!(image.refresh_folder(&options).is_err());

    let empty = tmp.path().join("empty.cbz");
    fs::create_dir(&empty).unwrap();
    let empty = Book::open(&empty, &mut archives(), stills()).unwrap();
    assert!(empty.order().is_empty());
    assert_eq!(empty.count(), 0);
}

#[test]
fn loose_files_use_the_same_input_limit_and_reject_changed_bytes() {
    use lt_format_api::{Limit, ProviderError};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("image.png");
    fs::write(&path, PNG).unwrap();
    let mut book = Book::open(&path, &mut archives(), stills()).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .set_len(u64::from(MEMBER_BYTES) + 1)
        .unwrap();
    assert!(matches!(book.decode(0), Err(BookError::Changed)));
    let mut oversized = Book::open(&path, &mut archives(), stills()).unwrap();
    assert!(matches!(
        oversized.decode(0),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::ReadBytes
        )))
    ));
}

#[test]
fn long_archive_names_fit_within_the_resident_name_budget() {
    use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("long-names.cbz");
    let mut zip = ZipBuilder::new(fs::File::create(&path).unwrap());
    let directory = "x".repeat(180);
    for index in 0..50_000 {
        let name = format!("{directory}/page {index}.png");
        zip.add(MemberSpec::stored(name.as_bytes()), b"").unwrap();
    }
    zip.finish(b"", Zip64::Auto).unwrap();

    let book = Book::open(&path, &mut archives(), stills()).unwrap();
    assert_eq!(book.count(), 50_000);
    assert_eq!(
        book.name(0).as_deref(),
        Some(format!("{directory}/page 0.png").as_str())
    );
    assert_eq!(
        book.name(49_999).as_deref(),
        Some(format!("{directory}/page 49999.png").as_str())
    );
}

#[test]
fn detached_decode_is_bounded_and_rejects_a_changed_source() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use lt_format_api::{Limit, ProviderError};
    use lt_format_host::book::{DecodeBudget, DecodeQuality, ZipOptions};

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sample.cbz");
    fs::copy(sample("cbz"), &path).unwrap();
    let book = Book::open_zip(&path, stills(), &ZipOptions::default()).unwrap();
    let source = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    assert!(source.member().is_some());
    assert!(matches!(
        source.decode(
            &mut stills(),
            DecodeQuality::Preview,
            DecodeBudget {
                frame: 1,
                ..DecodeBudget::default()
            },
            cancelled.clone()
        ),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
    let decoded = source
        .decode(
            &mut stills(),
            DecodeQuality::Preview,
            DecodeBudget::default(),
            cancelled.clone(),
        )
        .unwrap();
    assert_eq!(decoded.detail_size, (400, 560));
    cancelled.store(true, Ordering::Release);
    assert!(matches!(
        source.decode(
            &mut stills(),
            DecodeQuality::Preview,
            DecodeBudget::default(),
            cancelled.clone()
        ),
        Err(BookError::Provider(ProviderError::Cancelled))
    ));
    cancelled.store(false, Ordering::Release);
    fs::write(&path, b"new revision").unwrap();
    assert!(matches!(
        source.decode(
            &mut stills(),
            DecodeQuality::Preview,
            DecodeBudget::default(),
            cancelled
        ),
        Err(BookError::Changed)
    ));
}

/// Every page, read through the reader and through the book, as the reader
/// sees it: the name, the member, the root and the durable locator.
fn read_through(book: &Book) -> Vec<(String, String, String)> {
    let reader = book.page_reader();
    (0..book.count())
        .map(|index| {
            let handle = book.order().request(index).unwrap().handle();
            let page = reader.page_decode(handle).unwrap();
            let direct = book
                .page_decode(book.order().request(index).unwrap())
                .unwrap();
            assert_eq!(page.name(), direct.name());
            assert_eq!(page.member(), direct.member());
            assert_eq!(page.root(), direct.root());
            assert_eq!(reader.locator(handle), book.locator(handle));
            (
                page.name().to_owned(),
                format!("{:?}", page.member()),
                format!("{:?}", reader.locator(handle).unwrap().occurrence.selector),
            )
        })
        .collect()
}

#[test]
fn a_page_reader_reads_its_own_generation_in_any_order() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sample.cbz");
    fs::copy(sample("cbz"), &path).unwrap();
    let folder = tmp.path().join("folder");
    fs::create_dir_all(folder.join("chapter")).unwrap();
    for file in ["page 10.png", "chapter/page 10.png", "page 2.png"] {
        fs::write(folder.join(file), PNG).unwrap();
    }
    let options = FolderOptions {
        recursion: FolderRecursion::On,
        ..FolderOptions::default()
    };
    let books = [
        Book::open_zip(
            &path,
            stills(),
            &lt_format_host::book::ZipOptions::default(),
        )
        .unwrap(),
        Book::open(&sample("cbz"), &mut archives(), stills()).unwrap(),
        Book::open_folder(&folder, stills(), &options).unwrap(),
    ];
    let other = Book::open_folder(&folder, stills(), &options).unwrap();
    let foreign = other.order().request(0).unwrap().handle();
    for mut book in books {
        let reader = book.page_reader();
        let pages = read_through(&book);
        // Repeated names stay distinct occurrences.
        let selectors: std::collections::HashSet<_> = pages.iter().map(|page| &page.2).collect();
        assert_eq!(selectors.len(), pages.len());
        assert!(
            pages
                .iter()
                .any(|page| pages.iter().filter(|other| other.0 == page.0).count() > 1),
            "{pages:?}"
        );
        // A sort keeps the generation, so the earlier reader still reads
        // every handle the new order holds.
        book.sort(PageOrdering::FileName);
        for index in 0..book.count() {
            let handle = book.order().request(index).unwrap().handle();
            assert_eq!(
                reader.page_decode(handle).unwrap().name(),
                book.page_decode(book.order().request(index).unwrap())
                    .unwrap()
                    .name()
            );
        }
        assert!(matches!(
            reader.page_decode(foreign),
            Err(BookError::Changed)
        ));
        assert_eq!(reader.locator(foreign), None);
    }
}
