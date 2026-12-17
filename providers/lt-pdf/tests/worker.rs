//! The shipped `lt-pdf-worker` through the supervisor: confinement, the
//! lt:format conformance checks, restarts and hostile files. Linux only.
#![cfg(target_os = "linux")]

mod common;

use std::time::{Duration, Instant};

use common::{near, pdfium_library};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, Limit, ProviderError, Region,
};
use lt_format_host::conformance::{decode, frame_hash, probe_is_pure};
use lt_format_host::document::{Document, DocumentOptions, PageTarget};
use lt_format_host::source::{FileSource, MemorySource};
use lt_format_host::worker::{WorkerProvider, WorkerSpec};
use lt_pdf::{BackendChoice, PdfConfig, PdfProvider};
use pdf_fixtures::{hostile, sample};

const BACKOFF: Duration = Duration::from_millis(250);

fn spec(env: &[(&str, &str)]) -> WorkerSpec {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-pdf-worker").into());
    spec.backoff = vec![BACKOFF; 3];
    spec.env = env
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect();
    spec
}

fn worker(env: &[(&str, &str)]) -> WorkerProvider {
    WorkerProvider::start(spec(env)).unwrap()
}

/// The worker on hayro, and on PDFium too when a library is installed.
fn workers() -> Vec<(&'static str, WorkerProvider)> {
    let mut found = vec![("hayro", worker(&[("LT_PDF_BACKEND", "hayro")]))];
    if let Some(library) = pdfium_library() {
        let library = library.to_str().unwrap().to_owned();
        found.push((
            "pdfium",
            worker(&[
                ("LT_PDF_BACKEND", "pdfium"),
                ("LT_PDFIUM_LIBRARY", library.as_str()),
            ]),
        ));
    }
    found
}

fn in_process(backend: &str) -> PdfProvider {
    let backend = if backend == "pdfium" {
        BackendChoice::Pdfium {
            library: pdfium_library(),
        }
    } else {
        BackendChoice::Hayro
    };
    PdfProvider::new(PdfConfig {
        backend,
        ..PdfConfig::default()
    })
    .unwrap()
}

fn file(bytes: &[u8]) -> (tempfile::NamedTempFile, Box<dyn ByteSource>) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file, bytes).unwrap();
    let source = Box::new(FileSource::open(file.path()).unwrap());
    (file, source)
}

fn memory(bytes: Vec<u8>) -> Box<dyn ByteSource> {
    Box::new(MemorySource(bytes.into()))
}

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

fn wait_for_replacement(worker: &WorkerProvider) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while worker.restart_pending().unwrap() {
        assert!(Instant::now() < deadline, "PDF worker did not restart");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn workers_confine_themselves_and_name_their_backend() {
    for (name, worker) in workers() {
        let stats = worker.stats();
        assert!(
            stats.confinement.no_new_privs,
            "{name}: {:?}",
            stats.confinement
        );
        assert!(stats.confinement.seccomp, "{name}");
        assert!(stats.confinement.landlock_abi >= 1, "{name}");
        assert!(
            worker.info().version.ends_with(&format!("({name})")),
            "{name}: {}",
            worker.info().version
        );
        assert_eq!(worker.info().id, lt_pdf::PROVIDER_ID);
    }
}

#[test]
fn the_worker_probe_is_pure_and_looks_only_at_the_head() {
    for (name, mut worker) in workers() {
        assert_eq!(
            probe_is_pure(&mut worker, b"%PDF-1.7\n%junk", Some("a.pdf"))
                .unwrap()
                .score,
            95,
            "{name}"
        );
        assert_eq!(
            probe_is_pure(&mut worker, b"%PDF-1.7", Some("a.png"))
                .unwrap()
                .score,
            95,
            "{name}: the name hint does not matter"
        );
        assert_eq!(
            probe_is_pure(&mut worker, b"\x89PNG\r\n\x1a\n", Some("a.pdf"))
                .unwrap()
                .score,
            0,
            "{name}"
        );
        assert_eq!(
            worker.stats().spawns,
            1,
            "{name}: probing never restarts it"
        );
    }
}

#[test]
fn pages_cross_the_process_boundary_as_the_builtin_provider_renders_them() {
    for (name, mut remote) in workers() {
        let mut local = in_process(name);
        let bytes = sample();
        let (_file, source) = file(&bytes);
        let from_fd = decode(&mut remote, source, FULL, u64::MAX).unwrap();
        let spooled = decode(&mut remote, memory(bytes.clone()), FULL, u64::MAX).unwrap();
        let builtin = decode(&mut local, memory(bytes.clone()), FULL, u64::MAX).unwrap();
        assert_eq!(frame_hash(&from_fd), frame_hash(&builtin), "{name}");
        assert_eq!(spooled, from_fd, "{name}");
        let crop = DecodeRequest {
            index: 0,
            target: DecodeTarget::Region(Region {
                x: 20,
                y: 250,
                width: 150,
                height: 100,
            }),
        };
        assert_eq!(
            decode(&mut remote, memory(bytes.clone()), crop, u64::MAX).unwrap(),
            decode(&mut local, memory(bytes), crop, u64::MAX).unwrap(),
            "{name}: regions agree across executors"
        );
    }
}

#[test]
fn documents_navigate_zoom_and_list_their_outline_through_the_worker() {
    for (name, mut remote) in workers() {
        let (_file, source) = file(&sample());
        let mut document = Document::open(&mut remote, source, DocumentOptions::default()).unwrap();
        assert_eq!(document.page_count(), 3, "{name}");
        let sizes: Vec<(u32, u32)> = (0..3)
            .map(|index| {
                let geometry = document.geometry(index).unwrap();
                (geometry.width, geometry.height)
            })
            .collect();
        assert_eq!(sizes, [(300, 400), (800, 500), (300, 200)], "{name}");
        // Turning pages: each has its own size and colour.
        for index in 0..3_u32 {
            let frame = document.render(index, PageTarget::Source).unwrap();
            assert_eq!(
                (frame.shape.width, frame.shape.height),
                sizes[index as usize],
                "{name}"
            );
            let (x, y) = (frame.shape.width * 9 / 10, frame.shape.height * 9 / 10);
            let at = ((y * frame.shape.width + x) * 4) as usize;
            let pixel: [u8; 4] = frame.pixels[at..at + 4].try_into().unwrap();
            assert!(
                near(pixel, pdf_fixtures::page_colour(index as usize), 3),
                "{name} page {index}"
            );
        }
        // Zoom: a window of page 0 at a 4000-pixel edge is crisp at the box edge.
        let view = document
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
        assert_eq!((view.shape.width, view.shape.height), (40, 8), "{name}");
        assert!(near(
            view.pixels[5 * 4..5 * 4 + 4].try_into().unwrap(),
            pdf_fixtures::page_colour(0),
            3
        ));
        assert!(near(
            view.pixels[35 * 4..35 * 4 + 4].try_into().unwrap(),
            [255, 0, 0],
            3
        ));
        // The viewport-following size beats a fixed ceiling.
        let shown = document.render_for_display(1, Some((3000, 1800))).unwrap();
        assert_eq!(shown.shape.width, 3000, "{name}");
        // The outline arrives checked against the page count.
        let outline = document.outline().unwrap();
        assert_eq!(outline.len(), 5, "{name}");
        assert_eq!(
            (outline[1].title.as_str(), outline[1].depth, outline[1].page),
            ("Chapter 1 · 章", 1, Some(0))
        );
        assert_eq!(remote.stats().spawns, 1, "{name}");
    }
}

#[test]
fn a_frame_over_the_page_budget_is_refused_and_a_larger_one_than_the_arena_is_a_limit_error() {
    for (name, _) in workers() {
        let env: Vec<(&str, String)> = if name == "pdfium" {
            vec![
                ("LT_PDF_BACKEND", "pdfium".into()),
                (
                    "LT_PDFIUM_LIBRARY",
                    pdfium_library().unwrap().to_str().unwrap().into(),
                ),
            ]
        } else {
            vec![("LT_PDF_BACKEND", "hayro".into())]
        };
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let mut small_arena = spec(&env);
        small_arena.arena_bytes = 1 << 20;
        let mut remote = WorkerProvider::start(small_arena).unwrap();
        let (_file, source) = file(&sample());
        let mut document = Document::open(
            &mut remote,
            source,
            DocumentOptions {
                frame_bytes: 1 << 30,
                ..DocumentOptions::default()
            },
        )
        .unwrap();
        // 800x500 RGBA is 1.6 MB, over the 1 MiB arena.
        assert_eq!(
            document.render(1, PageTarget::Source).err(),
            Some(ProviderError::LimitExceeded(Limit::OutputBytes)),
            "{name}"
        );
        // The page budget: a frame over `frame_bytes` never reaches the worker.
        let (_file, source) = file(&sample());
        let mut budgeted = Document::open(
            &mut remote,
            source,
            DocumentOptions {
                frame_bytes: 4096,
                ..DocumentOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            budgeted.render(0, PageTarget::Source).err(),
            Some(ProviderError::LimitExceeded(Limit::OutputBytes)),
            "{name}"
        );
        // The worker survived both and still renders what fits.
        assert!(document.render(0, PageTarget::Fit(100)).is_ok(), "{name}");
        assert_eq!(remote.stats().spawns, 1, "{name}");
    }
}

#[test]
fn a_killed_worker_is_replaced_and_open_documents_keep_working() {
    for (name, mut remote) in workers() {
        let (_file, source) = file(&sample());
        let mut document = Document::open(&mut remote, source, DocumentOptions::default()).unwrap();
        let before = document.render(0, PageTarget::Fit(200)).unwrap();
        let pid = remote.pid().unwrap();
        std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap();
        std::thread::sleep(Duration::from_millis(30));
        // Inside the backoff the call fails typed; afterwards the session
        // reopens on a new worker and renders the same pixels.
        assert_eq!(
            document.render(0, PageTarget::Fit(200)).err(),
            Some(ProviderError::WorkerGone),
            "{name}"
        );
        wait_for_replacement(&remote);
        let after = document.render(0, PageTarget::Fit(200)).unwrap();
        assert_eq!(frame_hash(&after), frame_hash(&before), "{name}");
        assert_eq!(remote.stats().spawns, 2, "{name}");
        assert_eq!(document.outline().unwrap().len(), 5, "{name}");
    }
}

#[test]
fn hostile_files_never_take_down_the_host_and_the_worker_recovers() {
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("not a pdf", hostile::not_a_pdf()),
        ("truncated", hostile::truncated(400)),
        ("bad xref", hostile::bad_xref()),
        ("encrypted", hostile::encrypted()),
        ("huge box", hostile::huge_media_box()),
        ("zero box", hostile::zero_media_box()),
        ("nonsense box", hostile::nonsense_media_box()),
        ("page count lie", hostile::page_count_lie()),
        ("many pages", hostile::many_pages(2000)),
        ("deep tree", hostile::deep_page_tree(2000)),
        ("tree cycle", hostile::page_tree_cycle()),
        ("outline cycle", hostile::outline_cycle(5)),
        ("deep outline", hostile::outline_deep(500)),
        ("wide outline", hostile::outline_wide(3000)),
        ("recursive form", hostile::recursive_form()),
        ("scripted", hostile::scripted()),
    ];
    for (name, mut remote) in workers() {
        for (label, bytes) in &files {
            let outcome = Document::open(
                &mut remote,
                memory(bytes.clone()),
                DocumentOptions::default(),
            );
            if let Ok(mut document) = outcome {
                let _ = document.render(0, PageTarget::Fit(200));
                let _ = document.render(0, PageTarget::Fit(1_000_000));
                let _ = document.outline();
            }
            let stats = remote.stats();
            assert_eq!(
                stats.failures, 0,
                "{name}: {label} killed the worker: {}",
                stats.stderr_tail
            );
        }
        assert_eq!(remote.stats().spawns, 1, "{name}");
    }
}

#[test]
fn content_that_exhausts_or_aborts_a_backend_costs_the_worker_not_the_host() {
    // 16 000 x 16 000 RGB is 768 MB of zeros in 0.7 MB of file. hayro decodes
    // it into memory and PDFium streams it. A fax image asks hayro for a
    // terabyte row, which aborts the process, and a function nested 100 000
    // deep overflows hayro's stack. Under a 512 MiB address-space cap and a
    // 3 s decode deadline each ends in a typed error or a dead worker.
    let bombs = [
        hostile::inflate_bomb(16_000),
        hostile::ccitt_bomb(),
        hostile::deep_function(100_000),
    ];
    for bomb in &bombs {
        assert!(bomb.len() < 2 << 20, "{} bytes", bomb.len());
        host_survives(bomb);
    }
}

fn host_survives(bomb: &[u8]) {
    {
        for (name, _) in workers() {
            let env: Vec<(&str, String)> = if name == "pdfium" {
                vec![
                    ("LT_PDF_BACKEND", "pdfium".into()),
                    (
                        "LT_PDFIUM_LIBRARY",
                        pdfium_library().unwrap().to_str().unwrap().into(),
                    ),
                ]
            } else {
                vec![("LT_PDF_BACKEND", "hayro".into())]
            };
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let mut capped = spec(&env);
            capped.memory_bytes = Some(512 << 20);
            capped.arena_bytes = 32 << 20;
            capped.deadlines.decode = Duration::from_secs(3);
            let mut remote = WorkerProvider::start(capped).unwrap();
            let outcome = Document::open(
                &mut remote,
                memory(bomb.to_vec()),
                DocumentOptions::default(),
            );
            if let Ok(mut document) = outcome {
                let result = document.render(0, PageTarget::Fit(100));
                assert!(
                    result.is_ok()
                        || matches!(
                            result,
                            Err(ProviderError::WorkerGone
                                | ProviderError::Corrupt(_)
                                | ProviderError::LimitExceeded(_))
                        ),
                    "{name}: {result:?}"
                );
            }
            wait_for_replacement(&remote);
            // Whatever happened, the host is whole: the worker, or its
            // replacement, renders a good page.
            let (_file, source) = file(&sample());
            let mut document =
                Document::open(&mut remote, source, DocumentOptions::default()).unwrap();
            assert!(document.render(0, PageTarget::Source).is_ok(), "{name}");
        }
    }
}

#[test]
fn a_missing_pdfium_library_leaves_a_working_pure_rust_worker() {
    let mut remote = worker(&[
        ("LT_PDF_BACKEND", "auto"),
        ("LT_PDFIUM_LIBRARY", "/nonexistent/libpdfium.so"),
    ]);
    assert!(
        remote.info().version.ends_with("(hayro)"),
        "{}",
        remote.info().version
    );
    let (_file, source) = file(&sample());
    let document = Document::open(&mut remote, source, DocumentOptions::default()).unwrap();
    assert_eq!(document.page_count(), 3);
    assert!(remote.stats().confinement.seccomp);
}

#[test]
fn a_forced_pdfium_that_is_missing_stops_the_worker_instead_of_falling_back() {
    let started = WorkerProvider::start(spec(&[
        ("LT_PDF_BACKEND", "pdfium"),
        ("LT_PDFIUM_LIBRARY", "/nonexistent/libpdfium.so"),
    ]));
    assert!(started.is_err(), "the worker must not serve with hayro");
}

#[test]
fn the_pdfium_worker_loads_the_library_before_it_confines_itself() {
    let Some(library) = pdfium_library() else {
        eprintln!("skipped: no libpdfium (see scripts/fetch-pdfium.sh)");
        return;
    };
    let remote = worker(&[
        ("LT_PDF_BACKEND", "pdfium"),
        ("LT_PDFIUM_LIBRARY", library.to_str().unwrap()),
    ]);
    let confinement = remote.stats().confinement;
    assert!(
        confinement.seccomp && confinement.landlock_abi >= 1,
        "{confinement:?}"
    );
    assert!(remote.info().version.ends_with("(pdfium)"));
}
