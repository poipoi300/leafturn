//! PLAN §6.7 conformance for the PDF provider as a native worker: a pure
//! probe, bounded memory and budgets, kill and restart without losing host
//! state, page navigation, zoom and outline.
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, Limit, ProviderError, Region,
};
use lt_format_host::conformance::{decode, frame_hash, probe_is_pure};
use lt_format_host::document::{Document, DocumentOptions, PageTarget};
use lt_format_host::source::{FileSource, MemorySource};
use lt_format_host::worker::{WorkerProvider, WorkerSpec};
use lt_pdf::{BackendChoice, HayroBackend, PdfConfig, PdfProvider};
use pdf_fixtures::{hostile, sample};

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

const BACKOFF: Duration = Duration::from_millis(250);

fn worker(adjust: impl FnOnce(&mut WorkerSpec)) -> WorkerProvider {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_pdf-worker").into());
    spec.backoff = vec![BACKOFF; 3];
    adjust(&mut spec);
    WorkerProvider::start(spec).unwrap()
}

fn memory(bytes: Vec<u8>) -> Box<dyn ByteSource> {
    Box::new(MemorySource(bytes.into()))
}

fn file(bytes: &[u8]) -> (tempfile::NamedTempFile, Box<dyn ByteSource>) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file, bytes).unwrap();
    let source = Box::new(FileSource::open(file.path()).unwrap());
    (file, source)
}

fn builtin() -> PdfProvider {
    PdfProvider::with_backend(
        PdfConfig {
            backend: BackendChoice::Hayro,
            ..PdfConfig::default()
        },
        Box::new(HayroBackend),
    )
}

#[test]
fn the_probe_is_pure_and_the_worker_is_confined() {
    let mut remote = worker(|_| {});
    assert_eq!(
        probe_is_pure(&mut remote, &sample()[..64], Some("book.pdf"))
            .unwrap()
            .score,
        95
    );
    assert_eq!(
        probe_is_pure(&mut remote, b"\x89PNG\r\n\x1a\n", Some("book.pdf"))
            .unwrap()
            .score,
        0
    );
    let confinement = remote.stats().confinement;
    assert!(
        confinement.no_new_privs && confinement.seccomp && confinement.landlock_abi >= 1,
        "{confinement:?}"
    );
    assert_eq!(remote.info(), builtin().info());
}

#[test]
fn pages_and_regions_match_the_builtin_provider_from_a_descriptor_and_a_spool() {
    let mut remote = worker(|_| {});
    let mut local = builtin();
    let pdf = sample();
    let region = DecodeRequest {
        index: 0,
        target: DecodeTarget::Region(Region {
            x: 30,
            y: 40,
            width: 100,
            height: 90,
        }),
    };
    for request in [FULL, region] {
        let (_file, source) = file(&pdf);
        let from_fd = decode(&mut remote, source, request, u64::MAX).unwrap();
        let spooled = decode(&mut remote, memory(pdf.clone()), request, u64::MAX).unwrap();
        let direct = decode(&mut local, memory(pdf.clone()), request, u64::MAX).unwrap();
        assert_eq!(frame_hash(&from_fd), frame_hash(&direct), "{request:?}");
        assert_eq!(spooled, from_fd);
    }
}

#[test]
fn pages_navigate_zoom_and_list_an_outline_through_the_worker() {
    let mut remote = worker(|_| {});
    let (_file, source) = file(&sample());
    let mut document = Document::open(&mut remote, source, DocumentOptions::default()).unwrap();
    assert_eq!(document.page_count(), 3);
    for index in 0..3 {
        let geometry = document.geometry(index).unwrap();
        let page = document.render(index, PageTarget::Source).unwrap();
        assert_eq!(
            (page.shape.width, page.shape.height),
            (geometry.width, geometry.height)
        );
    }
    let sharp = document
        .render(
            0,
            PageTarget::View {
                edge: 4000,
                window: Region {
                    x: 280,
                    y: 3000,
                    width: 40,
                    height: 8,
                },
            },
        )
        .unwrap();
    assert_eq!((sharp.shape.width, sharp.shape.height), (40, 8));
    let outline = document.outline().unwrap();
    assert_eq!(outline.len(), 5);
    assert_eq!(outline[3].title, "Part two");
    assert_eq!(outline[3].page, Some(2));
}

#[test]
fn page_and_arena_budgets_are_limit_errors_the_worker_survives() {
    let mut remote = worker(|spec| spec.arena_bytes = 1 << 20);
    let (_file, source) = file(&sample());
    let mut document = Document::open(&mut remote, source, DocumentOptions::default()).unwrap();
    // 800 x 500 RGBA is 1.6 MB: over the 1 MiB arena.
    assert_eq!(
        document.render(1, PageTarget::Source).err(),
        Some(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    let (_file, source) = file(&sample());
    let mut tight = Document::open(
        &mut remote,
        source,
        DocumentOptions {
            frame_bytes: 4096,
            ..DocumentOptions::default()
        },
    )
    .unwrap();
    assert_eq!(
        tight.render(0, PageTarget::Source).err(),
        Some(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert!(document.render(0, PageTarget::Fit(64)).is_ok());
    assert_eq!(remote.stats().spawns, 1);
}

#[test]
fn a_killed_worker_is_replaced_and_the_open_document_keeps_working() {
    let mut remote = worker(|_| {});
    let (_file, source) = file(&sample());
    let mut document = Document::open(&mut remote, source, DocumentOptions::default()).unwrap();
    let before = document.render(2, PageTarget::Fit(300)).unwrap();
    let pid = remote.pid().unwrap();
    std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    std::thread::sleep(Duration::from_millis(30));
    let failed_call = Instant::now();
    assert_eq!(
        document.render(2, PageTarget::Fit(300)).err(),
        Some(ProviderError::WorkerGone)
    );
    while remote.restart_pending().unwrap() {
        assert!(failed_call.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(failed_call.elapsed() >= BACKOFF);
    assert_eq!(
        frame_hash(&document.render(2, PageTarget::Fit(300)).unwrap()),
        frame_hash(&before)
    );
    assert_eq!(remote.stats().spawns, 2);
}

#[test]
fn hostile_documents_leave_the_worker_alive() {
    let mut remote = worker(|_| {});
    for bytes in [
        hostile::not_a_pdf(),
        hostile::truncated(300),
        hostile::encrypted(),
        hostile::huge_media_box(),
        hostile::page_tree_cycle(),
        hostile::outline_cycle(3),
        hostile::recursive_form(),
        hostile::scripted(),
    ] {
        if let Ok(mut document) =
            Document::open(&mut remote, memory(bytes), DocumentOptions::default())
        {
            let _ = document.render(0, PageTarget::Fit(100));
            let _ = document.outline();
        }
    }
    assert_eq!(remote.stats().failures, 0, "{}", remote.stats().stderr_tail);
}

#[test]
fn a_pdf_file_opens_as_a_book_through_the_registered_worker() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("book.pdf");
    std::fs::write(&path, sample()).unwrap();
    let mut documents = lt_format_host::registry::Registry::default();
    lt_format_host::document::register_pdf_worker(
        &mut documents,
        env!("CARGO_BIN_EXE_pdf-worker").into(),
        None,
    )
    .unwrap();
    let mut book = lt_format_host::document::DocumentBook::open(
        &path,
        &mut documents,
        DocumentOptions::default(),
    )
    .unwrap();
    assert_eq!(book.provider(), lt_pdf::PROVIDER_ID);
    assert_eq!(book.order().len(), 3);
    assert_eq!(book.bookmarks().len(), 5);
    let part_two = &book.bookmarks()[3];
    assert_eq!(part_two.title, "Part two");
    assert_eq!(
        part_two.page.and_then(|page| book.page_index(page)),
        Some(2)
    );
    let frame = book
        .document()
        .render_for_display(1, Some((2000, 1250)))
        .unwrap();
    assert_eq!((frame.shape.width, frame.shape.height), (2000, 1250));
    let missing = lt_format_host::document::register_pdf_worker(
        &mut documents,
        directory.path().join("no-such-worker"),
        None,
    );
    assert!(missing.unwrap_err().contains("no-such-worker"));
}
