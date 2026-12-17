//! Open RAR through the same confined process and shared arena as the reader.
#![cfg(target_os = "linux")]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use lt_format_api::{ByteSource, FormatProvider, Limit, ProviderError};
use lt_format_host::{
    book::{Book, MEMBER_BYTES, ZipOptions},
    registry::{Executor, Registration, Registry},
    source::FileSource,
    worker::{WorkerProvider, WorkerSpec},
};
use lt_png::PngProvider;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbr")
}

fn rar_fixture(name: &str) -> FileSource {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    FileSource::open(&path).unwrap()
}

fn worker() -> WorkerProvider {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-archive-worker").into());
    spec.arena_bytes = u64::from(MEMBER_BYTES);
    spec.archive_checkpoints = true;
    WorkerProvider::start(spec).expect("confined archive worker starts")
}

#[test]
fn solid_rar5_cancels_a_cold_seek_between_predecessors() {
    const FOUR_MEMBERS: &[u8] =
        include_bytes!("fixtures/test_read_format_rar5_multiple_files_solid.rar");
    const RECORDS: std::ops::Range<usize> = 24..669;
    const REPEATS: usize = 16_384;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("many-solid-members.rar");
    let mut bytes = FOUR_MEMBERS[..RECORDS.start].to_vec();
    bytes.extend_from_slice(&FOUR_MEMBERS[RECORDS].repeat(REPEATS));
    bytes.extend_from_slice(&FOUR_MEMBERS[669..]);
    fs::write(&path, bytes).unwrap();

    let mut worker = worker();
    let pid = worker.pid();
    let mut session = worker
        .open(Box::new(FileSource::open(&path).unwrap()))
        .unwrap();
    let last = (REPEATS * 4 - 1) as u64;
    let cancelled = &AtomicBool::new(false);
    let (result, elapsed) = std::thread::scope(|scope| {
        let (started, received) = mpsc::sync_channel(1);
        let mut started = Some(started);
        let trigger = scope.spawn(move || {
            received.recv().ok()?;
            std::thread::sleep(Duration::from_millis(15));
            let now = Instant::now();
            cancelled.store(true, Ordering::Release);
            Some(now)
        });
        let mut checkpoints = 0;
        let result = session.read_member_with(last, 4096, &mut |_| {
            checkpoints += 1;
            // The host polls twice before dispatch. The worker's second poll
            // follows seek work and confirms its first poll was accepted.
            if checkpoints == 4
                && let Some(started) = started.take()
            {
                started.send(()).unwrap();
            }
            if cancelled.load(Ordering::Acquire) {
                return Err(ProviderError::Cancelled);
            }
            Ok(())
        });
        let finished = Instant::now();
        drop(started);
        let requested = trigger.join().unwrap().expect("the seek was active");
        (result, finished.checked_duration_since(requested).unwrap())
    });
    assert_eq!(result, Err(ProviderError::Cancelled));
    eprintln!("solid RAR5 cold seek acknowledged in {elapsed:?}");
    assert!(elapsed <= Duration::from_millis(50), "{elapsed:?}");
    assert_eq!(worker.stats().member_cancellations, 1);
    assert_eq!(
        crc32fast::hash(&session.read_member(last, 4096).unwrap()),
        0x10c4_3ed4
    );
    assert_eq!(worker.pid(), pid);
    assert_eq!(worker.stats().failures, 0);
}

#[test]
fn compressed_rar4_and_solid_rar5_preserve_order_and_member_bytes() {
    let mut worker = worker();
    let mut rar4 = worker
        .open(Box::new(rar_fixture(
            "test_read_format_rar_compress_normal.rar",
        )))
        .unwrap();
    let names: Vec<_> = rar4
        .list(0, 10)
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| (entry.token, String::from_utf8(entry.raw_name).unwrap()))
        .collect();
    assert_eq!(
        names
            .iter()
            .map(|(token, name)| (*token, name.as_str()))
            .collect::<Vec<_>>(),
        [
            (0, "LibarchiveAddingTest.html"),
            (2, "testdir/test.txt"),
            (3, "testdir/LibarchiveAddingTest.html"),
            (4, "testdir"),
            (5, "testemptydir"),
        ]
    );
    for (token, size, crc) in [
        (3, 20_111, 0x5e05_a663),
        (0, 20_111, 0x5e05_a663),
        (2, 20, 0xbec8_a242),
    ] {
        let bytes = rar4.read_member(token, size).unwrap();
        assert_eq!(bytes.len(), size as usize);
        assert_eq!(crc32fast::hash(&bytes), crc);
    }
    drop(rar4);

    let mut rar5 = worker
        .open(Box::new(rar_fixture(
            "test_read_format_rar5_multiple_files_solid.rar",
        )))
        .unwrap();
    let entries = rar5.list(0, 10).unwrap().entries;
    assert_eq!(entries.len(), 4);
    for (index, entry) in entries.iter().enumerate() {
        assert_eq!(entry.raw_name, format!("test{}.bin", index + 1).as_bytes());
    }
    let crcs = [0x7e13_b2c6, 0xf166_afcb, 0x9fb1_23d9, 0x10c4_3ed4];
    for index in [3, 0, 1, 2, 3] {
        let bytes = rar5.read_member(entries[index].token, 4096).unwrap();
        assert_eq!(bytes.len(), 4096);
        assert_eq!(crc32fast::hash(&bytes), crcs[index]);
    }
    assert_eq!(worker.stats().failures, 0);
}

fn archives() -> Registry {
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(worker()),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    registry
}

fn stills() -> Registry {
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    registry
}

#[test]
fn confined_cbr_preserves_entry_order_across_forward_and_backward_turns() {
    let mut archives = archives();
    let stills = stills();
    let mut book = Book::open(&fixture(), &mut archives, stills).unwrap();
    assert_eq!(book.count(), 3);
    for (index, name, pixel) in [
        (0, "page 10.png", [0xff, 0xed, 0xca, 0xff]),
        (1, "chapter/page 2.PNG", [0xd9, 0xe9, 0xef, 0xff]),
        (2, "page 10.png", [0xed, 0xdc, 0xcf, 0xff]),
        (0, "page 10.png", [0xff, 0xed, 0xca, 0xff]),
        (2, "page 10.png", [0xed, 0xdc, 0xcf, 0xff]),
    ] {
        assert_eq!(book.name(index).as_deref(), Some(name));
        assert_eq!(book.decode(index).unwrap().frame.pixels[..4], pixel);
    }
}

#[test]
fn rar_chapters_inside_zip_use_the_worker_and_reopen_the_same_occurrence() {
    let tmp = tempfile::tempdir().unwrap();
    let rar = fs::read(fixture()).unwrap();
    let mut archives = archives();
    archives.register_zip(&ZipOptions::default()).unwrap();

    for storage in [Storage::Stored, Storage::Deflated] {
        let path = tmp.path().join("book.cbz");
        let mut zip = ZipBuilder::new(fs::File::create(&path).unwrap());
        zip.add(
            MemberSpec {
                storage,
                ..MemberSpec::stored(b"chapter.cbr")
            },
            &rar,
        )
        .unwrap();
        zip.finish(b"", Zip64::Auto).unwrap();

        let mut book = Book::open(&path, &mut archives, stills()).unwrap();
        assert_eq!(book.count(), 3);
        assert_eq!(
            book.spool_file_count(),
            usize::from(storage == Storage::Deflated)
        );
        assert_eq!(
            book.name(1).as_deref(),
            Some("chapter.cbr/chapter/page 2.PNG")
        );
        let handle = book.order().request(2).unwrap().handle();
        let locator = book.locator(handle).unwrap();
        assert_eq!(
            book.decode(2).unwrap().frame.pixels[..4],
            [0xed, 0xdc, 0xcf, 0xff]
        );
        assert_eq!(
            book.decode(0).unwrap().frame.pixels[..4],
            [0xff, 0xed, 0xca, 0xff]
        );
        // The two decoded forward-only RAR members are spooled alongside any
        // deflated inner archive so backward turns avoid restarting the stream.
        assert_eq!(
            book.spool_file_count(),
            usize::from(storage == Storage::Deflated) + 2
        );
        drop(book);

        let book = Book::open(&path, &mut archives, stills()).unwrap();
        let reopened = book
            .locator(book.order().request(2).unwrap().handle())
            .unwrap();
        assert_eq!(reopened, locator);
    }
}

#[test]
fn worker_reads_only_the_requested_member_and_applies_both_output_caps() {
    let mut worker = worker();
    assert_eq!(
        worker.probe(b"not rar", Some("sample.cbr")).unwrap().score,
        0
    );
    let source = FileSource::open(&fixture()).unwrap();
    assert!(source.descriptor().is_some());
    let mut session = worker.open(Box::new(source)).unwrap();
    assert!(session.list(0, 0).unwrap().entries.is_empty());
    let first = session.list(0, 1).unwrap();
    assert_eq!(first.entries[0].token, 0);
    assert_eq!(first.next, Some(1));
    let rest = session.list(1, 10).unwrap();
    assert_eq!(
        rest.entries
            .iter()
            .map(|entry| entry.token)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(rest.next, None);
    assert_eq!(
        session.read_member(1, MEMBER_BYTES).unwrap(),
        b"Leafturn generated fixture\n"
    );
    assert_eq!(
        session.read_member(0, 1),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert_eq!(
        session.read_member(0, MEMBER_BYTES + 1),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert!(matches!(
        session.read_member(4, MEMBER_BYTES),
        Err(ProviderError::OutputRejected(_))
    ));
    assert!(
        session
            .read_member(0, MEMBER_BYTES)
            .unwrap()
            .starts_with(b"\x89PNG")
    );
    assert_eq!(session.describe(), Err(ProviderError::Unsupported));
}

#[test]
fn confined_rar4_with_encrypted_headers_requires_a_password() {
    let mut worker = worker();
    let source = rar_fixture("rar4-encrypted-headers.rar");
    let mut head = [0; 8];
    source.read_at(0, &mut head).unwrap();
    assert_eq!(worker.probe(&head, Some("book.cbr")).unwrap().score, 100);
    assert_eq!(
        worker.open(Box::new(source)).err(),
        Some(ProviderError::PasswordRequired)
    );
}

#[test]
fn confined_rar4_lists_encrypted_members_and_reads_clear_neighbors() {
    let source = rar_fixture("rar4-encrypted-members.rar");
    let mut session = worker().open(Box::new(source)).unwrap();
    let page = session.list(0, 10).unwrap();
    assert_eq!(
        page.entries
            .iter()
            .map(|entry| (entry.token, entry.raw_name.as_slice()))
            .collect::<Vec<_>>(),
        [
            (0, b"a.txt".as_slice()),
            (1, b"b.txt".as_slice()),
            (2, b"c.txt".as_slice()),
            (3, b"d.txt".as_slice()),
        ]
    );
    assert_eq!(page.next, None);
    assert_eq!(
        session.read_member(1, MEMBER_BYTES),
        Err(ProviderError::PasswordRequired)
    );
    assert_eq!(
        session.read_member(2, MEMBER_BYTES).unwrap(),
        b"This is from c.txt"
    );
    assert_eq!(
        session.read_member(3, MEMBER_BYTES),
        Err(ProviderError::PasswordRequired)
    );
    assert_eq!(
        session.read_member(0, MEMBER_BYTES).unwrap(),
        b"This is from a.txt"
    );
}
