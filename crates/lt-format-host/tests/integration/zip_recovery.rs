//! Damaged ZIP directories fail cleanly unless recovery is asked for, recovered
//! names stay inside the book and read in the ZIP name policy, and directories
//! past the index budget spill.

use std::io::Cursor;
use std::path::Path;

use lt_core::natural::compare_entry_paths;
use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};
use lt_format_host::book::{Book, BookError, MEMBER_BYTES, PageOrdering, ZipOptions};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_i18n::Language;
use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};
use lt_provider_zip::{Encoding, NamePolicy};

const PNG: &[u8] = include_bytes!("../../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");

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

/// A sound CBZ and the offset of its central directory.
fn sound() -> (Vec<u8>, usize) {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for name in [b"page 1.png".as_slice(), b"page 2.png", b"notes.txt"] {
        zip.add(MemberSpec::stored(name), PNG).unwrap();
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    let end = bytes.len() - 22;
    let directory = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap());
    (bytes, directory as usize)
}

/// Each kind of directory damage the recovery mode exists for.
fn damaged() -> Vec<(&'static str, Vec<u8>)> {
    let (bytes, directory) = sound();
    let end = bytes.len() - 22;
    let mut zeroed = bytes.clone();
    zeroed[directory..end].fill(0);
    let mut offset_lies = bytes.clone();
    offset_lies[end + 16..end + 20].copy_from_slice(&0_u32.to_le_bytes());
    let mut count_lies = bytes.clone();
    for field in [end + 8, end + 10] {
        count_lies[field..field + 2].copy_from_slice(&2_u16.to_le_bytes());
    }
    vec![
        ("missing directory", bytes[..directory].to_vec()),
        ("missing end record", bytes[..end].to_vec()),
        ("zeroed directory", zeroed),
        ("directory offset lies", offset_lies),
        ("entry count lies", count_lies),
        ("truncated member", bytes[..directory / 2].to_vec()),
    ]
}

#[test]
fn damaged_directories_fail_cleanly_without_recovery() {
    let dir = tempfile::tempdir().unwrap();
    for (label, bytes) in damaged() {
        let path = dir.path().join(format!("{label}.cbz"));
        std::fs::write(&path, bytes).unwrap();
        let error = Book::open_zip(&path, stills(), &ZipOptions::default())
            .err()
            .unwrap_or_else(|| panic!("{label} opened without recovery"));
        assert!(matches!(error, BookError::Zip(_)), "{label}: {error}");
    }
}

/// One entry as a recovery worker reports it.
#[derive(Clone, Copy)]
struct Reported {
    name: &'static [u8],
    kind: EntryKind,
    size: u64,
    /// Whether the worker read the name as UTF-8; otherwise it is the stored bytes.
    hinted: bool,
}

/// A page whose name the worker read as UTF-8.
fn utf8(name: &'static [u8]) -> Reported {
    Reported {
        name,
        kind: EntryKind::File,
        size: PNG.len() as u64,
        hinted: true,
    }
}

/// A page whose legacy name the worker kept as stored, without a hint.
fn stored(name: &'static [u8]) -> Reported {
    Reported {
        hinted: false,
        ..utf8(name)
    }
}

/// A recovery provider that reports whatever names a damaged archive held.
struct Recovered {
    info: ProviderInfo,
    claims: bool,
    entries: Vec<Reported>,
}

impl Recovered {
    fn new(claims: bool, entries: Vec<Reported>) -> Self {
        Self {
            info: ProviderInfo {
                id: "test.zip-recovery".into(),
                version: "1".into(),
                media: vec![MediaClass::Archive],
                extensions: vec!["cbz".into()],
            },
            claims,
            entries,
        }
    }
}

struct RecoveredSession(Vec<Reported>);

impl FormatProvider for Recovered {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(if self.claims {
            ProbeResult {
                score: 100,
                media: MediaClass::Archive,
                access: AccessClass::Forward,
            }
        } else {
            ProbeResult::NOT_MINE
        })
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Ok(Box::new(RecoveredSession(self.entries.clone())))
    }
}

impl Session for RecoveredSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, _: u32) -> Result<ListPage, ProviderError> {
        if cursor != 0 {
            return Ok(ListPage::default());
        }
        let entries = self
            .0
            .iter()
            .enumerate()
            .map(|(token, reported)| Entry {
                token: token as u64,
                raw_name: reported.name.to_vec(),
                encoding_hint: reported.hinted.then(|| "utf-8".into()),
                kind: reported.kind,
                size: Some(reported.size),
                packed_size: None,
                access: AccessClass::Forward,
            })
            .collect();
        Ok(ListPage {
            entries,
            next: None,
        })
    }

    fn read_member(&mut self, _: u64, _: u32) -> Result<Vec<u8>, ProviderError> {
        Ok(PNG.to_vec())
    }
}

#[test]
fn recovered_names_that_leave_the_book_or_cannot_be_decoded_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.cbz");
    std::fs::write(&path, &damaged()[0].1).unwrap();
    let mut recovery = Recovered::new(
        true,
        vec![
            utf8(b"page 1.png"),
            utf8(b"../escape.png"),
            utf8(b"a/../../climb.png"),
            utf8(b"/absolute.png"),
            utf8(b"\\\\server\\share.png"),
            utf8(b"C:\\drive.png"),
            utf8(b"page.png:stream"),
            utf8(b"nul\0.png"),
            Reported {
                size: u64::from(MEMBER_BYTES) + 1,
                ..utf8(b"huge.png")
            },
            Reported {
                kind: EntryKind::Directory,
                size: 0,
                ..utf8(b"chapter/")
            },
            utf8(b"chapter/page 2.png"),
            utf8(b"chapter\\..\\page 3.png"),
            utf8(b"a/.. ./b.png"),
            utf8(b"a/... /b.png"),
            utf8(b"tab\t.png"),
            utf8("evil\u{202e}gnp.png".as_bytes()),
            utf8(b"chapter/.hidden page.png"),
        ],
    );
    let options = ZipOptions::default();
    let mut book = Book::recover_zip(&path, &mut recovery, stills(), &options).unwrap();
    let names: Vec<_> = (0..book.count())
        .map(|index| book.name(index).unwrap().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "page 1.png",
            "chapter/page 2.png",
            "chapter/.hidden page.png"
        ]
    );
    for index in 0..book.count() {
        assert_eq!(book.decode(index).unwrap().frame.shape.width, 41);
    }
    assert!(book.zip_metadata_bytes().is_none());

    let mut unsafe_only = Recovered::new(true, vec![utf8(b"../escape.png")]);
    assert!(matches!(
        Book::recover_zip(&path, &mut unsafe_only, stills(), &options),
        Err(BookError::Empty)
    ));
    let mut declines = Recovered::new(false, Vec::new());
    assert!(matches!(
        Book::recover_zip(&path, &mut declines, stills(), &options),
        Err(BookError::Provider(ProviderError::Unsupported))
    ));
    assert!(matches!(
        Book::recover_zip(
            &dir.path().join("missing.cbz"),
            &mut declines,
            stills(),
            &options
        ),
        Err(BookError::File(_))
    ));
}

#[test]
fn legacy_names_are_decoded_with_the_zip_name_policy_before_they_are_checked() {
    // In Shift_JIS 表 is 0x95 0x5C and 噂 is 0x89 0x5C: both end in the byte
    // of `\`, which a single-byte or lossy UTF-8 decoding turns into a path
    // separator (`噂.../001.png` would then hold a `...` component and be
    // dropped as climbing out).
    const COVER: &[u8] = b"\x95\x5c\x8e\x86.png"; // 表紙.png
    const RUMOUR: &[u8] = b"\x89\x5c.../001.png"; // 噂.../001.png
    const ESCAPE: &[u8] = b"..\\\x95\x5c.png"; // ..\表.png
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.cbz");
    std::fs::write(&path, &damaged()[0].1).unwrap();
    let shift_jis = Encoding::for_label(b"shift_jis").unwrap();
    for names in [
        NamePolicy::Auto {
            fallback: shift_jis,
        },
        NamePolicy::Legacy(shift_jis),
    ] {
        let mut recovery = Recovered::new(
            true,
            vec![
                utf8(b"page 1.png"),
                stored(COVER),
                stored(RUMOUR),
                stored(ESCAPE),
            ],
        );
        let options = ZipOptions {
            names,
            ..ZipOptions::default()
        };
        let mut book = Book::recover_zip(&path, &mut recovery, stills(), &options).unwrap();
        let labels = |book: &Book| -> Vec<String> {
            (0..book.count())
                .map(|index| book.name(index).unwrap().into_owned())
                .collect()
        };
        let mut expected = vec!["page 1.png", "表紙.png", "噂.../001.png"];
        assert_eq!(labels(&book), expected, "{names:?}");
        book.sort(PageOrdering::FileName);
        expected.sort_by(|a, b| compare_entry_paths(a, b));
        assert_eq!(labels(&book), expected, "{names:?}");
        for index in 0..book.count() {
            assert_eq!(book.decode(index).unwrap().frame.shape.width, 41);
        }
    }
}

/// `count` page members named `page/NNNNN.png` in an order unrelated to their
/// names; one real page sits at the end.
fn many_pages(path: &Path, count: usize) {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for ordinal in 0..count {
        let name = format!("page/{:05}.png", (ordinal * 7919) % count);
        let data = if ordinal == count - 1 { PNG } else { b"x" };
        zip.add(MemberSpec::stored(name.as_bytes()), data).unwrap();
    }
    std::fs::write(path, zip.finish(b"", Zip64::Auto).unwrap().into_inner()).unwrap();
}

#[test]
fn a_directory_past_the_index_budget_spills_and_still_sorts_and_reads() {
    const COUNT: usize = 40_000;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("many.cbz");
    many_pages(&path, COUNT);
    let label = |ordinal: usize| format!("page/{:05}.png", (ordinal * 7919) % COUNT);
    // Resident, the index would need 28 bytes a row plus 14 of name: both
    // budgets spill it. At 1 MiB re-sorting a published order leaves too
    // little room for a second spilled sort, so it falls back to comparing
    // slots in place; at 1.5 MiB the re-sort is spilled too.
    for budget in [1 << 20, 3 << 19] {
        let options = ZipOptions {
            index_budget: budget,
            ..ZipOptions::default()
        };
        let mut book = Book::open_zip(&path, stills(), &options).unwrap();
        book.sort(PageOrdering::FileName);
        assert!(book.finish_listing().unwrap());
        assert_eq!(book.count(), COUNT);
        let metadata = book.zip_metadata_bytes().unwrap();
        assert!(metadata <= budget, "{metadata} > {budget}");
        assert!(COUNT * (28 + 14) > budget);
        // Order slots are four bytes each; a resident index would add 28 a row.
        assert!(
            metadata < COUNT * (4 + 28),
            "{metadata}: the index did not spill"
        );
        for rank in [0, 1, COUNT / 2, COUNT - 1] {
            assert_eq!(book.name(rank).unwrap(), format!("page/{rank:05}.png"));
        }
        let real = (COUNT - 1) * 7919 % COUNT;
        assert_eq!(book.decode(real).unwrap().frame.shape.width, 41);

        book.sort(PageOrdering::FileNameDescending);
        for rank in [0, COUNT / 3, COUNT - 1] {
            assert_eq!(
                book.name(rank).unwrap(),
                format!("page/{:05}.png", COUNT - 1 - rank)
            );
        }
        book.sort(PageOrdering::Entry);
        for ordinal in [0, 7, COUNT - 1] {
            assert_eq!(book.name(ordinal).unwrap(), label(ordinal));
        }
        assert!(book.zip_metadata_bytes().unwrap() <= budget);
    }
}

#[test]
fn localized_filename_order_agrees_between_resident_and_spilled_zip_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("localized.cbz");
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for name in ["中.png", "阿 10.png", "阿 2.png", "阿 2.png"] {
        let entry = MemberSpec {
            utf8_flag: true,
            ..MemberSpec::stored(name.as_bytes())
        };
        zip.add(entry, PNG).unwrap();
    }
    for index in 0..32_000 {
        let name = format!("metadata/{index:05}.txt");
        zip.add(MemberSpec::stored(name.as_bytes()), b"x").unwrap();
    }
    std::fs::write(&path, zip.finish(b"", Zip64::Auto).unwrap().into_inner()).unwrap();

    for index_budget in [1 << 20, 4 << 20] {
        let options = ZipOptions {
            index_budget,
            ..Default::default()
        };
        let mut book = Book::open_zip(&path, stills(), &options)
            .unwrap()
            .with_filename_language(Language::SimplifiedChinese);
        book.sort(PageOrdering::FileName);
        assert!(book.select(0));
        let first_duplicate = book.active().unwrap();
        book.finish_listing().unwrap();
        let names = |book: &Book| {
            (0..book.count())
                .map(|index| book.name(index).unwrap().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&book),
            ["阿 2.png", "阿 2.png", "阿 10.png", "中.png"]
        );
        assert_eq!(book.active(), Some(first_duplicate));
        book.sort(PageOrdering::FileNameDescending);
        assert_eq!(
            names(&book),
            ["中.png", "阿 10.png", "阿 2.png", "阿 2.png"]
        );
        assert_eq!(book.order().ordinal(first_duplicate), Some(2));
        book.sort(PageOrdering::Entry);
        assert_eq!(
            names(&book),
            ["中.png", "阿 10.png", "阿 2.png", "阿 2.png"]
        );
    }
}

/// A CBZ of `leading` non-image members, then `pages` page members, every
/// name 14 bytes long; the first page is a real image.
fn leading_then_pages(path: &Path, leading: usize, pages: usize) {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for n in 0..leading {
        let name = format!("meta/{n:05}.txt");
        zip.add(MemberSpec::stored(name.as_bytes()), b"x").unwrap();
    }
    for n in 0..pages {
        let name = format!("page/{n:05}.png");
        let data = if n == 0 { PNG } else { b"x" };
        zip.add(MemberSpec::stored(name.as_bytes()), data).unwrap();
    }
    std::fs::write(path, zip.finish(b"", Zip64::Auto).unwrap().into_inner()).unwrap();
}

/// What a resident index costs for one row: 28 bytes of columns and its name.
const ROW: usize = 28 + 14;

#[test]
fn rows_before_the_first_page_past_the_preview_share_are_read_whole() {
    const BUDGET: usize = 1 << 20;
    let options = ZipOptions {
        index_budget: BUDGET,
        ..ZipOptions::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("leading.cbz");
    for (label, leading, pages) in [
        // The rows before the first page would not fit the budget at all.
        ("past the budget", 30_000, 100),
        // They would fit, but leave less than the smallest page cache for
        // the listing that must spill the pages after them.
        ("short of a cache", 20_000, 10_000),
    ] {
        assert!(leading * ROW > BUDGET / 4);
        if leading * ROW < BUDGET {
            assert!(BUDGET - leading * ROW < 256 << 10);
        }
        leading_then_pages(&path, leading, pages);
        let mut book = Book::open_zip(&path, stills(), &options)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(book.count(), pages, "{label}");
        assert!(!book.finish_listing().unwrap(), "{label} is already whole");
        assert_eq!(book.name(0).unwrap(), "page/00000.png");
        assert_eq!(
            book.name(pages - 1).unwrap(),
            format!("page/{:05}.png", pages - 1)
        );
        assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
        let metadata = book.zip_metadata_bytes().unwrap();
        assert!(metadata <= BUDGET, "{label}: {metadata}");
        book.sort(PageOrdering::FileNameDescending);
        assert_eq!(book.name(0).unwrap(), format!("page/{:05}.png", pages - 1));
    }
    // Past the budget without a single page, the archive is empty, not too large.
    leading_then_pages(&path, 30_000, 0);
    assert!(matches!(
        Book::open_zip(&path, stills(), &options),
        Err(BookError::Empty)
    ));
}

#[test]
fn an_index_that_fits_but_leaves_no_room_for_its_order_spills() {
    const BUDGET: usize = 1 << 20;
    const COUNT: usize = 27_000;
    // Nine-byte names: resident, the index takes 37 bytes a row, under the
    // budget, but not with a four-byte order slot for each page beside it.
    const { assert!(COUNT * 37 < BUDGET && COUNT * (37 + 4) > BUDGET) };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tight.cbz");
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for n in 0..COUNT {
        let data = if n == 0 { PNG } else { b"x" };
        zip.add(MemberSpec::stored(format!("{n:05}.png").as_bytes()), data)
            .unwrap();
    }
    std::fs::write(&path, zip.finish(b"", Zip64::Auto).unwrap().into_inner()).unwrap();
    let options = ZipOptions {
        index_budget: BUDGET,
        ..ZipOptions::default()
    };
    let mut book = Book::open_zip(&path, stills(), &options).unwrap();
    assert!(book.finish_listing().unwrap());
    assert_eq!(book.count(), COUNT);
    let metadata = book.zip_metadata_bytes().unwrap();
    assert!(metadata <= BUDGET, "{metadata}");
    // A resident index alone would hold 37 bytes a row.
    assert!(metadata < COUNT * 37, "{metadata}: the index did not spill");
    assert_eq!(
        book.name(COUNT - 1).unwrap(),
        format!("{:05}.png", COUNT - 1)
    );
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
}
