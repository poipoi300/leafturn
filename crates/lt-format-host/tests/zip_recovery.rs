//! Damaged ZIP directories fail cleanly unless recovery is asked for, recovered
//! names stay inside the book, and directories past the index budget spill.

use std::io::Cursor;
use std::path::Path;

use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};
use lt_format_host::book::{Book, BookError, MEMBER_BYTES, PageOrdering, ZipOptions};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};

const PNG: &[u8] = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");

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

/// A recovery provider that reports whatever names a damaged archive held.
struct Recovered {
    info: ProviderInfo,
    claims: bool,
    entries: Vec<(&'static [u8], EntryKind, u64)>,
}

impl Recovered {
    fn new(claims: bool, entries: Vec<(&'static [u8], EntryKind, u64)>) -> Self {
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

struct RecoveredSession(Vec<(&'static [u8], EntryKind, u64)>);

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
            .map(|(token, &(name, kind, size))| Entry {
                token: token as u64,
                raw_name: name.to_vec(),
                encoding_hint: Some("utf-8".into()),
                kind,
                size: Some(size),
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
    let size = PNG.len() as u64;
    let mut recovery = Recovered::new(
        true,
        vec![
            (b"page 1.png", EntryKind::File, size),
            (b"../escape.png", EntryKind::File, size),
            (b"a/../../climb.png", EntryKind::File, size),
            (b"/absolute.png", EntryKind::File, size),
            (b"\\\\server\\share.png", EntryKind::File, size),
            (b"C:\\drive.png", EntryKind::File, size),
            (b"page.png:stream", EntryKind::File, size),
            (b"nul\0.png", EntryKind::File, size),
            (b"huge.png", EntryKind::File, u64::from(MEMBER_BYTES) + 1),
            (b"chapter/", EntryKind::Directory, 0),
            (b"chapter/page 2.png", EntryKind::File, size),
            (b"chapter\\..\\page 3.png", EntryKind::File, size),
            (b"a/.. ./b.png", EntryKind::File, size),
            (b"a/... /b.png", EntryKind::File, size),
            (b"tab\t.png", EntryKind::File, size),
            ("evil\u{202e}gnp.png".as_bytes(), EntryKind::File, size),
            (b"chapter/.hidden page.png", EntryKind::File, size),
        ],
    );
    let mut book = Book::recover_zip(&path, &mut recovery, stills()).unwrap();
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

    let mut unsafe_only = Recovered::new(true, vec![(b"../escape.png", EntryKind::File, size)]);
    assert!(matches!(
        Book::recover_zip(&path, &mut unsafe_only, stills()),
        Err(BookError::Empty)
    ));
    let mut declines = Recovered::new(false, Vec::new());
    assert!(matches!(
        Book::recover_zip(&path, &mut declines, stills()),
        Err(BookError::Provider(ProviderError::Unsupported))
    ));
    assert!(matches!(
        Book::recover_zip(&dir.path().join("missing.cbz"), &mut declines, stills()),
        Err(BookError::File(_))
    ));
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
