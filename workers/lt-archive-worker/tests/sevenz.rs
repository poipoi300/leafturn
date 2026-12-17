//! 7z books through the same confined worker and descriptor protocol as RAR.
#![cfg(target_os = "linux")]

use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use lt_format_api::{AccessClass, EntryKind, FormatProvider, Limit, ProbeResult, ProviderError};
use lt_format_host::{
    book::{Book, BookError, DecodeBudget, DecodeQuality, MEMBER_BYTES, ZipOptions},
    registry::{Executor, Registration, Registry},
    source::FileSource,
    worker::{WorkerProvider, WorkerSpec},
};
use lt_png::PngProvider;
use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn worker() -> WorkerProvider {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-archive-worker").into());
    spec.args.push("--7z".into());
    spec.arena_bytes = u64::from(MEMBER_BYTES);
    spec.archive_checkpoints = true;
    WorkerProvider::start(spec).expect("confined 7z worker starts")
}

#[test]
fn a_worker_without_member_checkpoints_keeps_ordinary_reads() {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-archive-worker").into());
    spec.args.push("--tar".into());
    spec.archive_checkpoints = true;
    let mut worker = WorkerProvider::start(spec).expect("legacy TAR capability response is valid");
    let path = fixture("pages.cbt");
    let mut session = worker
        .open(Box::new(FileSource::open(&path).unwrap()))
        .unwrap();
    let mut samples = Vec::new();
    let bytes = session
        .read_member_with(0, 8192, &mut |sample| {
            samples.push(sample);
            Ok(())
        })
        .unwrap();
    assert!(bytes.starts_with(b"\x89PNG"));
    assert!(!samples.is_empty() && samples.iter().all(|sample| sample.total == 0));
    assert_eq!(worker.stats().failures, 0);
}

#[test]
fn the_confined_worker_cancels_with_packed_input_still_buffered() {
    let mut worker = worker();
    let pid = worker.pid().unwrap();
    let source = FileSource::open(&fixture("cursor-cancel.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    let mut started = None;
    let result = session.read_member_with(1, 2, &mut |progress| {
        if progress.packed == 0 {
            return Ok(());
        }
        assert_eq!((progress.packed, progress.total), (99, 99));
        started = Some(Instant::now());
        Err(ProviderError::Cancelled)
    });
    assert_eq!(result, Err(ProviderError::Cancelled));
    eprintln!(
        "confined buffered seek acknowledged in {:?}",
        started.unwrap().elapsed()
    );
    assert_eq!(worker.stats().member_cancellations, 1);
    assert_eq!(session.read_member(1, 2).unwrap(), b"BC");
    assert_eq!(worker.pid(), Some(pid));
    assert_eq!(worker.stats().failures, 0);
}

#[test]
fn a_checkpoint_refusal_returns_as_itself_and_is_not_a_cancellation() {
    let mut worker = worker();
    let pid = worker.pid().unwrap();
    let source = FileSource::open(&fixture("cursor-cancel.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    let refusal = ProviderError::LimitExceeded(Limit::ReadBytes);
    let result = session.read_member_with(1, 2, &mut |progress| {
        if progress.packed == 0 {
            return Ok(());
        }
        Err(refusal.clone())
    });
    assert_eq!(result, Err(refusal));
    assert_eq!(worker.stats().member_cancellations, 0);
    assert_eq!(session.read_member(1, 2).unwrap(), b"BC");
    assert_eq!(worker.pid(), Some(pid));
    assert_eq!(worker.stats().failures, 0);
}

#[test]
fn direct_and_nested_pages_cancel_the_confined_member_read() {
    assert_reader_cancellation(&fixture("solid.cb7"), None);
}

#[test]
#[ignore = "requires a generated CB7 with two images and a long solid predecessor"]
fn cancels_between_confined_checkpoints_in_direct_and_nested_pages() {
    let path = std::env::var_os("LEAFTURN_LONG_SOLID_CB7").expect("LEAFTURN_LONG_SOLID_CB7");
    assert_reader_cancellation(Path::new(&path), Some(Duration::from_millis(15)));
}

fn assert_reader_cancellation(path: &Path, delay: Option<Duration>) {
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

    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("nested.cbz");
    let mut zip = ZipBuilder::new(File::create(&nested).unwrap());
    zip.add(
        MemberSpec::stored(b"chapter.cb7"),
        &std::fs::read(path).unwrap(),
    )
    .unwrap();
    zip.finish(b"", Zip64::Auto).unwrap();

    let worker = worker();
    let pid = worker.pid().unwrap();
    let mut archives = Registry::default();
    archives
        .register(Registration {
            provider: Box::new(worker.clone()),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    archives.register_zip(&ZipOptions::default()).unwrap();

    for (test, path) in [path, nested.as_path()].into_iter().enumerate() {
        let book = Book::open(path, &mut archives, stills()).unwrap();
        let page = book.page_decode(book.order().request(1).unwrap()).unwrap();
        let spool_files = book.spool_file_count();
        let flag = Arc::new(AtomicBool::new(false));
        let mut sent = None;
        let (result, finished) = std::thread::scope(|scope| {
            let (start, received) = mpsc::sync_channel(1);
            let mut start = Some(start);
            let mut samples = 0;
            let canceller = delay.map(|delay| {
                let flag = Arc::clone(&flag);
                scope.spawn(move || {
                    received.recv().ok()?;
                    std::thread::sleep(delay);
                    let sent = Instant::now();
                    flag.store(true, Ordering::Release);
                    Some(sent)
                })
            });
            let result = page.decode_with_member_progress(
                &mut stills(),
                DecodeQuality::Preview,
                DecodeBudget::default(),
                Arc::clone(&flag),
                |progress| {
                    if progress.is_some_and(|sample| sample.packed != 0) {
                        if delay.is_some() {
                            samples += 1;
                            // The second sample proves the worker continued past the first.
                            if samples == 2
                                && let Some(start) = start.take()
                            {
                                start.send(()).unwrap();
                            }
                        } else {
                            sent = Some(Instant::now());
                            flag.store(true, Ordering::Release);
                        }
                    }
                },
            );
            let finished = Instant::now();
            drop(start);
            if let Some(canceller) = canceller {
                sent = canceller.join().unwrap();
            }
            (result, finished)
        });
        assert!(matches!(
            result,
            Err(BookError::Provider(ProviderError::Cancelled))
        ));
        let elapsed = finished.checked_duration_since(sent.unwrap()).unwrap();
        eprintln!(
            "{}: worker acknowledged reader cancel in {elapsed:?}",
            path.display()
        );
        assert!(elapsed <= Duration::from_millis(50), "{elapsed:?}");
        assert_eq!(
            worker.stats().member_cancellations,
            u32::try_from(test + 1).unwrap()
        );
        assert_eq!(book.spool_file_count(), spool_files);
        let frame = page
            .decode(
                &mut stills(),
                DecodeQuality::Preview,
                DecodeBudget::default(),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap()
            .frame;
        if delay.is_none() {
            assert_eq!((frame.shape.width, frame.shape.height), (41, 19));
        }
        assert_eq!(worker.pid(), Some(pid));
    }
    assert_eq!(worker.stats().failures, 0);
}

#[test]
fn lists_members_in_archive_order_across_pages() {
    let mut worker = worker();
    assert_eq!(worker.info().id, "org.leafturn.7z");
    assert_eq!(worker.info().extensions, ["7z", "cb7"]);
    assert_eq!(
        worker.probe(b"PK\x03\x04", Some("book.cb7")).unwrap(),
        ProbeResult::NOT_MINE
    );
    let head = include_bytes!("fixtures/pages.7z");
    let probe = worker.probe(head, None).unwrap();
    assert_eq!(probe.score, 100);
    assert_eq!(probe.access, AccessClass::SolidGroup);

    for (name, access) in [
        ("pages.7z", AccessClass::Random),
        ("solid.cb7", AccessClass::SolidGroup),
        ("stored.7z", AccessClass::Random),
    ] {
        let source = FileSource::open(&fixture(name)).unwrap();
        let mut session = worker.open(Box::new(source)).unwrap();
        assert!(session.list(0, 0).unwrap().entries.is_empty());
        let first = session.list(0, 2).unwrap();
        assert_eq!(first.next, Some(2));
        assert_eq!(first.entries[0].kind, EntryKind::Directory);
        assert_eq!(first.entries[1].size, Some(0));
        let second = session.list(2, 2).unwrap();
        assert_eq!(second.next, None);
        assert_eq!(session.list(2, 2).unwrap(), second);
        assert!(session.list(4, 2).unwrap().entries.is_empty());
        assert!(second.entries.iter().all(|entry| entry.access == access));
        assert!(
            second
                .entries
                .iter()
                .all(|entry| entry.encoding_hint.as_deref() == Some("utf-8"))
        );
        assert_eq!(
            first
                .entries
                .iter()
                .chain(&second.entries)
                .map(|entry| (entry.token, std::str::from_utf8(&entry.raw_name).unwrap()))
                .collect::<Vec<_>>(),
            [
                (0, "chapter"),
                (1, "notes.txt"),
                (2, "chapter/頁2.png"),
                (3, "page 10.png")
            ]
        );

        assert_eq!(session.read_member(1, 0), Ok(vec![]));
        assert!(matches!(
            session.read_member(0, MEMBER_BYTES),
            Err(ProviderError::OutputRejected(_))
        ));
        assert!(matches!(
            session.read_member(4, MEMBER_BYTES),
            Err(ProviderError::OutputRejected(_))
        ));
        assert_eq!(
            session.read_member(2, 1),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(
            session.read_member(2, MEMBER_BYTES + 1),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(session.describe(), Err(ProviderError::Unsupported));
    }
}

#[test]
fn opens_7z_and_cb7_books_and_decodes_pngs_in_both_directions() {
    let mut archives = Registry::default();
    archives
        .register(Registration {
            provider: Box::new(worker()),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    for name in [
        "pages.7z",
        "solid.cb7",
        "stored.7z",
        "ppmd.7z",
        "bzip2-solid.7z",
        "deflate.7z",
        "bcj-lzma2.7z",
        "delta-lzma2-solid.7z",
    ] {
        let mut stills = Registry::default();
        stills
            .register(Registration {
                provider: Box::new(PngProvider::default()),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        let mut book = Book::open(&fixture(name), &mut archives, stills).unwrap();
        assert_eq!(book.count(), 2);
        for (index, name, width, height) in [
            (0, "chapter/頁2.png", 64, 48),
            (1, "page 10.png", 41, 19),
            (0, "chapter/頁2.png", 64, 48),
            (1, "page 10.png", 41, 19),
        ] {
            assert_eq!(book.name(index).as_deref(), Some(name));
            let frame = book.decode(index).unwrap().frame;
            assert_eq!((frame.shape.width, frame.shape.height), (width, height));
            assert_eq!(&frame.pixels[..8], &[0, 0, 0, 255, 7, 13, 0, 254]);
        }
    }
}

#[test]
fn opens_and_reads_a_sparse_two_gib_archive() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(include_bytes!("fixtures/solid.cb7"))
        .unwrap();
    file.as_file().set_len(2 << 30).unwrap();

    let source = FileSource::open(file.path()).unwrap();
    let mut worker = worker();
    let mut session = worker.open(Box::new(source)).unwrap();
    assert_eq!(session.list(0, 10).unwrap().entries.len(), 4);
    assert_eq!(
        session.read_member(3, MEMBER_BYTES).unwrap(),
        include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png")
    );
}

#[test]
fn the_confined_worker_reuses_restarts_and_closes_solid_cursors() {
    let mut worker = worker();
    let confinement = worker.stats().confinement;
    assert!(confinement.no_new_privs && confinement.seccomp && confinement.landlock_abi >= 1);

    let path = fixture("lzma2-solid-blocks.7z");
    for tokens in [[0, 2, 3, 0], [2, 5, 0, 1]] {
        let source = FileSource::open(&path).unwrap();
        let mut session = worker.open(Box::new(source)).unwrap();
        for token in tokens {
            let expected = format!("Leafturn solid member {token}.\n").repeat(100);
            assert_eq!(
                session.read_member(token, MEMBER_BYTES).unwrap(),
                expected.as_bytes()
            );
        }
        // Both sessions close while a block is only partly consumed.
    }
    let stats = worker.stats();
    assert_eq!(stats.spawns, 1);
    assert_eq!(stats.failures, 0);
    assert_eq!(stats.deadline_kills, 0);
}

#[test]
#[ignore = "requires full Spike C archives in LEAFTURN_SOLID_FIXTURES"]
fn confined_worker_reads_full_solid_archives() {
    let root = std::env::var_os("LEAFTURN_SOLID_FIXTURES").expect("full fixture directory");
    let mut worker = worker();
    // File CRCs from `7z l -slt` on the deterministic Spike C members.
    for name in ["solid-1g.7z", "solid-1g-blocks.7z"] {
        let path = Path::new(&root).join(name);
        let mut session = worker
            .open(Box::new(FileSource::open(&path).unwrap()))
            .unwrap();
        let page = session.list(0, 512).unwrap();
        assert_eq!(page.next, None);
        assert_eq!(page.entries.len(), 411);
        let (directory, files) = page.entries.split_first().unwrap();
        assert_eq!(directory.kind, EntryKind::Directory);
        assert_eq!(directory.raw_name, b"p");
        for (index, entry) in files.iter().enumerate() {
            assert_eq!(entry.kind, EntryKind::File);
            assert_eq!(entry.raw_name, format!("p/{index:05}.jpg").as_bytes());
            assert_eq!(entry.access, AccessClass::SolidGroup);
        }
        for (index, expected_crc) in [
            (0, 0xf262_dd49),
            (24, 0xf5e8_df96),
            (25, 0xe73a_3df0),
            (380, 0x04dc_4f88),
            (388, 0x1fef_3cd9),
            (409, 0xff2a_d619),
        ] {
            let entry = &files[index];
            let bytes = session
                .read_member(entry.token, MEMBER_BYTES)
                .unwrap_or_else(|error| panic!("{name}, member {index}: {error}"));
            assert_eq!(bytes.len(), 2_621_440);
            assert_eq!(crc32fast::hash(&bytes), expected_crc);
        }
    }
    assert_eq!(worker.stats().deadline_kills, 0);
    assert_eq!(worker.stats().spawns, 1);
}

#[test]
fn reads_bcj2_with_lzma_streams_through_the_confined_worker() {
    let mut worker = worker();
    let source = FileSource::open(&fixture("bcj2-lzma.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    let page = session.list(0, 2).unwrap();
    let [entry] = page.entries.as_slice() else {
        panic!("expected one archive member");
    };
    assert_eq!(entry.raw_name, b"page.bin");
    let expected = b"\x90\xe8\0\0\0\0\x90\xe9\0\0\0\0".repeat(32);
    let size = u32::try_from(expected.len()).unwrap();
    assert_eq!(entry.size, Some(u64::from(size)));
    assert_eq!(
        session.read_member(entry.token, size - 1),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert_eq!(session.read_member(entry.token, size).unwrap(), expected);
}

#[test]
fn rejects_bcj2_dictionaries_that_exceed_the_combined_memory_limit() {
    let mut worker = worker();
    let source = FileSource::open(&fixture("bcj2-large-dictionaries.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    assert_eq!(
        session.read_member(0, MEMBER_BYTES),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn reads_ppmd_and_solid_bzip2_members_through_the_confined_worker() {
    let mut worker = worker();
    let confinement = worker.stats().confinement;
    assert!(confinement.no_new_privs && confinement.seccomp && confinement.landlock_abi >= 1);

    for (name, access) in [
        ("ppmd.7z", AccessClass::Random),
        ("bzip2-solid.7z", AccessClass::SolidGroup),
    ] {
        let source = FileSource::open(&fixture(name)).unwrap();
        let mut session = worker.open(Box::new(source)).unwrap();
        let page = session.list(2, 2).unwrap();
        assert!(page.entries.iter().all(|entry| entry.access == access));
        for (token, expected) in [
            (
                3,
                include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png")
                    .as_slice(),
            ),
            (
                2,
                include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-64-adam7.png")
                    .as_slice(),
            ),
        ] {
            let size = u32::try_from(expected.len()).unwrap();
            assert_eq!(
                session.read_member(token, size - 1),
                Err(ProviderError::LimitExceeded(Limit::OutputBytes))
            );
            assert_eq!(session.read_member(token, size).unwrap(), expected);
        }
    }
}

#[test]
fn alternate_sevenz_decoders_cancel_and_retry_in_the_confined_worker() {
    let mut worker = worker();
    let pid = worker.pid();
    for (number, (name, token)) in [
        ("ppmd.7z", 3),
        ("bzip2-solid.7z", 3),
        ("delta-lzma2-solid.7z", 3),
        ("bcj2-lzma.7z", 0),
    ]
    .into_iter()
    .enumerate()
    {
        let mut session = worker
            .open(Box::new(FileSource::open(&fixture(name)).unwrap()))
            .unwrap();
        let cancel = session.read_member_with(token, MEMBER_BYTES, &mut |progress| {
            if progress.packed == 0 {
                return Ok(());
            }
            assert!(progress.packed <= progress.total);
            Err(ProviderError::Cancelled)
        });
        assert_eq!(cancel, Err(ProviderError::Cancelled), "{name}");
        let retried = session.read_member(token, MEMBER_BYTES).unwrap();
        if token == 0 {
            let pattern = [0x90, 0xe8, 0, 0, 0, 0, 0x90, 0xe9, 0, 0, 0, 0];
            assert_eq!(retried, pattern.repeat(32), "{name}");
        } else {
            assert_eq!(
                retried,
                include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png"),
                "{name}"
            );
        }
        assert_eq!(worker.stats().member_cancellations as usize, number + 1);
        assert_eq!(worker.pid(), pid);
    }
    assert_eq!(worker.stats().failures, 0);
}

#[test]
fn rejects_ppmd_models_over_the_member_memory_limit() {
    let mut worker = worker();
    let source = FileSource::open(&fixture("ppmd-large-model.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    assert_eq!(
        session.read_member(2, MEMBER_BYTES),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn member_only_codecs_do_not_decode_encoded_headers() {
    let mut worker = worker();
    for name in ["ppmd-header.7z", "bzip2-header.7z"] {
        let source = FileSource::open(&fixture(name)).unwrap();
        assert_eq!(
            worker.open(Box::new(source)).err(),
            Some(ProviderError::Unsupported)
        );
    }
}

#[test]
fn encrypted_headers_and_members_return_password_required() {
    let mut worker = worker();
    let source = FileSource::open(&fixture("encrypted-header.7z")).unwrap();
    assert_eq!(
        worker.open(Box::new(source)).err(),
        Some(ProviderError::PasswordRequired)
    );
    let source = FileSource::open(&fixture("encrypted-data.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    assert_eq!(session.list(0, 10).unwrap().entries.len(), 4);
    assert_eq!(
        session.read_member(2, MEMBER_BYTES),
        Err(ProviderError::PasswordRequired)
    );
}

#[test]
fn reads_deflate_and_filter_chains_through_the_confined_worker() {
    let mut worker = worker();
    let confinement = worker.stats().confinement;
    assert!(confinement.no_new_privs && confinement.seccomp && confinement.landlock_abi >= 1);

    let first = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-64-adam7.png");
    let second = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
    for (name, access) in [
        ("deflate.7z", AccessClass::Random),
        ("bcj-lzma2.7z", AccessClass::Random),
        ("delta-lzma2-solid.7z", AccessClass::SolidGroup),
    ] {
        let source = FileSource::open(&fixture(name)).unwrap();
        let mut session = worker.open(Box::new(source)).unwrap();
        let page = session.list(2, 2).unwrap();
        assert!(page.entries.iter().all(|entry| entry.access == access));
        // The worker's UTF-8 locale keeps non-ASCII names intact end to end.
        assert_eq!(page.entries[0].raw_name, "chapter/頁2.png".as_bytes());
        // Solid archives read forward, backward and repeatedly.
        for (token, expected) in [
            (2, first.as_slice()),
            (3, second.as_slice()),
            (2, first.as_slice()),
            (3, second.as_slice()),
            (3, second.as_slice()),
            (2, first.as_slice()),
        ] {
            let size = u32::try_from(expected.len()).unwrap();
            assert_eq!(
                session.read_member(token, size - 1),
                Err(ProviderError::LimitExceeded(Limit::OutputBytes))
            );
            assert_eq!(session.read_member(token, size).unwrap(), expected);
        }
    }
    let stats = worker.stats();
    assert_eq!((stats.spawns, stats.failures), (1, 0));
}

#[test]
fn leaves_bcj2_with_an_lzma2_stream_unsupported() {
    // libarchive buffers every BCJ2 side stream in full, so only the native
    // decoder, which bounds each stream, reads BCJ2.
    let mut worker = worker();
    let source = FileSource::open(&fixture("bcj2-lzma2.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    assert_eq!(
        session.read_member(0, MEMBER_BYTES),
        Err(ProviderError::Unsupported)
    );
}

#[test]
fn rejects_filtered_lzma2_dictionaries_over_the_memory_limit() {
    let mut worker = worker();
    let source = FileSource::open(&fixture("bcj-lzma2-large-dictionary.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    for token in [2, 3] {
        assert_eq!(
            session.read_member(token, MEMBER_BYTES),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
    }
    // The worker survives the rejection and still serves other archives.
    let source = FileSource::open(&fixture("bcj-lzma2.7z")).unwrap();
    let mut session = worker.open(Box::new(source)).unwrap();
    assert!(session.read_member(3, MEMBER_BYTES).is_ok());
}
