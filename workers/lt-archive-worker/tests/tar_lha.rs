//! TAR and LZH through the confined worker and the book reader.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};

use lt_format_api::{AccessClass, FormatProvider, Limit, ProbeResult, ProviderError};
use lt_format_host::{
    book::{Book, MEMBER_BYTES, ZipOptions},
    registry::{Executor, Registration, Registry},
    source::FileSource,
    worker::{WorkerProvider, WorkerSpec},
};
use lt_png::PngProvider;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};

const FIRST: &[u8] = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
const SECOND: &[u8] = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-64-adam7.png");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn worker(mode: &str) -> WorkerProvider {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-archive-worker").into());
    spec.args.push(mode.into());
    spec.arena_bytes = u64::from(MEMBER_BYTES);
    WorkerProvider::start(spec).expect("confined archive worker starts")
}

fn archive_registry(mode: &str) -> Registry {
    let mut archives = Registry::default();
    archives
        .register(Registration {
            provider: Box::new(worker(mode)),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    archives
}

fn still_registry() -> Registry {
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

#[test]
fn confined_tar_and_lha_list_in_order_and_read_with_output_bounds() {
    for (mode, name, id, extensions, last) in [
        ("--tar", "pages.cbt", "org.leafturn.tar", ["tar", "cbt"], 3),
        ("--lha", "pages.lzh", "org.leafturn.lha", ["lha", "lzh"], 1),
    ] {
        let path = fixture(name);
        let mut worker = worker(mode);
        assert_eq!(worker.info().id, id);
        assert_eq!(worker.info().extensions, extensions);
        let head = fs::read(&path).unwrap();
        assert_eq!(
            worker.probe(&head, Some(name)).unwrap().access,
            AccessClass::Forward
        );
        assert_eq!(
            worker.probe(b"ordinary text", Some(name)).unwrap(),
            ProbeResult::NOT_MINE
        );
        assert_eq!(
            worker.probe(FIRST, Some(name)).unwrap(),
            ProbeResult::NOT_MINE
        );

        let mut session = worker
            .open(Box::new(FileSource::open(&path).unwrap()))
            .unwrap();
        let first = session.list(0, 1).unwrap();
        assert_eq!(first.next, Some(1));
        assert_eq!(first.entries[0].raw_name, b"page 10.png");
        let second = session.list(1, 10).unwrap();
        assert_eq!(second.next, None);
        assert_eq!(second.entries.len(), 1);
        assert_eq!(second.entries[0].token, last);
        assert_eq!(second.entries[0].raw_name, b"chapter/page 2.png");
        assert_eq!(
            session.read_member(last, 1),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(session.read_member(last, MEMBER_BYTES).unwrap(), SECOND);
        assert_eq!(session.read_member(0, MEMBER_BYTES).unwrap(), FIRST);
    }
}

#[test]
fn worker_archives_open_as_books_and_decode_both_pages() {
    for (mode, name) in [("--tar", "pages.cbt"), ("--lha", "pages.lzh")] {
        let mut archives = archive_registry(mode);
        let mut book = Book::open(&fixture(name), &mut archives, still_registry()).unwrap();
        assert_eq!(book.count(), 2);
        for (index, name) in [
            (1, "chapter/page 2.png"),
            (0, "page 10.png"),
            (1, "chapter/page 2.png"),
        ] {
            assert_eq!(book.name(index).as_deref(), Some(name));
            assert!(!book.decode(index).unwrap().frame.pixels.is_empty());
        }
    }
}

#[test]
fn tar_and_lha_chapters_open_from_folders_and_both_zip_storage_methods() {
    let directory = tempfile::tempdir().unwrap();
    for (mode, name) in [("--tar", "pages.cbt"), ("--lha", "pages.lzh")] {
        let mut archives = archive_registry(mode);
        archives.register_zip(&ZipOptions::default()).unwrap();
        let folder = directory.path().join(mode);
        fs::create_dir(&folder).unwrap();
        fs::copy(fixture(name), folder.join(name)).unwrap();
        let mut book = Book::open(&folder, &mut archives, still_registry()).unwrap();
        assert_eq!(book.count(), 2);
        assert!(book.name(0).unwrap().starts_with(name));
        assert!(!book.decode(0).unwrap().frame.pixels.is_empty());
        drop(book);

        let bytes = fs::read(fixture(name)).unwrap();
        for storage in [Storage::Stored, Storage::Deflated] {
            let path = directory.path().join("book.cbz");
            let mut zip = ZipBuilder::new(fs::File::create(&path).unwrap());
            zip.add(
                MemberSpec {
                    storage,
                    ..MemberSpec::stored(name.as_bytes())
                },
                &bytes,
            )
            .unwrap();
            zip.finish(b"", Zip64::Auto).unwrap();

            let mut book = Book::open(&path, &mut archives, still_registry()).unwrap();
            assert_eq!(book.count(), 2);
            assert_eq!(
                book.spool_file_count(),
                usize::from(storage == Storage::Deflated)
            );
            assert!(book.name(0).unwrap().starts_with(name));
            assert!(!book.decode(1).unwrap().frame.pixels.is_empty());
            // The decoded forward-only chapter member is spooled alongside any
            // deflated inner archive so backward turns avoid restarting the stream.
            assert_eq!(
                book.spool_file_count(),
                usize::from(storage == Storage::Deflated) + 1
            );
            let locator = book
                .locator(book.order().request(1).unwrap().handle())
                .unwrap();
            drop(book);

            let reopened = Book::open(&path, &mut archives, still_registry()).unwrap();
            assert_eq!(
                reopened
                    .locator(reopened.order().request(1).unwrap().handle())
                    .unwrap(),
                locator
            );
        }
    }
}

#[test]
fn compressed_lha_members_decode_across_forward_and_backward_reads() {
    let mut worker = worker("--lha");
    let path = fixture("lh5-pages.lzh");
    let mut session = worker
        .open(Box::new(FileSource::open(&path).unwrap()))
        .unwrap();
    let entries = session.list(0, 10).unwrap().entries;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].raw_name, b"chapter/page 2.png");
    assert_eq!(entries[1].raw_name, b"page 10.png");
    for (index, expected) in [(0, SECOND), (1, FIRST), (0, SECOND)] {
        assert_eq!(
            session
                .read_member(entries[index].token, MEMBER_BYTES)
                .unwrap(),
            expected
        );
    }
}

#[test]
fn a_legacy_lha_method_either_decodes_or_reports_unsupported() {
    let mut worker = worker("--lha");
    let path = fixture("lh1-page.lzh");
    let mut session = worker
        .open(Box::new(FileSource::open(&path).unwrap()))
        .unwrap();
    let entries = session.list(0, 10).unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].raw_name, b"page.txt");
    match session.read_member(entries[0].token, MEMBER_BYTES) {
        Ok(bytes) => assert_eq!(bytes, b"Leafturn archive test page.\n".repeat(64)),
        Err(error) => assert_eq!(error, ProviderError::Unsupported),
    }
}

#[test]
fn archive_name_hints_respect_pax_binary_and_lha_explicit_charsets() {
    let utf8 = Some("utf-8");
    for (mode, name, expected) in [
        (
            "--tar",
            "encoded-names.cbt",
            [
                ("頁10.txt".as_bytes(), utf8),
                (b"\x93\xfa\x96{\x8c\xea2.txt".as_slice(), None),
                (b"end.txt".as_slice(), utf8),
            ],
        ),
        (
            "--lha",
            "encoded-names.lzh",
            [
                ("頁10.txt".as_bytes(), utf8),
                ("日本語2.txt".as_bytes(), utf8),
                ("表3.txt".as_bytes(), utf8),
            ],
        ),
    ] {
        let path = fixture(name);
        let mut worker = worker(mode);
        assert_eq!(
            worker
                .probe(&fs::read(&path).unwrap(), Some(name))
                .unwrap()
                .access,
            AccessClass::Forward
        );
        let mut session = worker
            .open(Box::new(FileSource::open(&path).unwrap()))
            .unwrap();
        let page = session.list(0, 10).unwrap();
        assert_eq!(page.next, None);
        assert_eq!(page.entries.len(), expected.len());
        for (entry, (name, hint)) in page.entries.iter().zip(expected) {
            assert_eq!(entry.raw_name, name);
            assert_eq!(entry.encoding_hint.as_deref(), hint);
            assert_eq!(
                session.read_member(entry.token, 28).unwrap(),
                b"Leafturn archive test page.\n"
            );
        }
    }
}
