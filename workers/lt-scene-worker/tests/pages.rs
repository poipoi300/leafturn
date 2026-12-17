//! Scene files as reader pages: the confined page worker behind the still
//! registry shows `.glb` and `.gltf` previews in folders, ZIP books and alone,
//! and a hostile or killed page costs only its own preview.
#![cfg(target_os = "linux")]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use lt_format_api::scene::{MAX_SCENE_EDGE, MAX_SCENE_SOURCE_BYTES};
use lt_format_api::{AlphaMode, FormatProvider as _, Frame, Limit, PixelFormat, ProviderError};
use lt_format_host::book::{
    Book, BookError, DecodeBudget, DecodeQuality, FolderOptions, ZipOptions,
};
use lt_format_host::registry::{Executor, OpenFailure, Registration, Registry};
use lt_format_host::scene::{PAGE_CALL_DEADLINE, SCENE_PROVIDER_ID, ScenePages, page_worker_spec};
use lt_format_host::worker::WorkerProvider;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use lt_scene_worker::{BACKGROUND, Camera, MAX_RASTER_WORK, PREVIEW_WORKING_SET, raster_work};

mod support;
use support::{
    cube_data_uri_gltf, cube_glb, cube_gltf, cyclic_glb, glb, huge_scale_glb, nan_glb,
    stacked_triangle_glb,
};

fn worker_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lt-scene-worker"))
}

/// Whether the kernel shows `pid` with no new privileges and a seccomp filter.
fn confined(pid: u32) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let has = |line: [&str; 2]| {
        status
            .lines()
            .any(|shown| shown.split_whitespace().eq(line))
    };
    has(["NoNewPrivs:", "1"]) && has(["Seccomp:", "2"])
}

/// A still registry whose only provider is the scene page worker.
fn shown_by(pages: &ScenePages) -> Registry {
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(pages.clone()),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    registry
}

/// The provider error behind a failed page, whether opening or drawing failed.
fn provider_error(error: BookError) -> ProviderError {
    match error {
        BookError::Provider(error) | BookError::Open(OpenFailure::Provider { error, .. }) => error,
        other => panic!("not a provider failure: {other:?}"),
    }
}

/// Asserts a 512² opaque preview with the cube drawn on the background.
fn assert_cube_preview(frame: &Frame, label: &str) {
    assert_eq!(
        (frame.shape.width, frame.shape.height),
        (MAX_SCENE_EDGE, MAX_SCENE_EDGE),
        "{label}"
    );
    assert_eq!(frame.shape.format, PixelFormat::Rgba8, "{label}");
    assert_eq!(frame.shape.alpha, AlphaMode::Opaque, "{label}");
    let pixels = frame.pixels.as_chunks::<4>().0;
    assert!(pixels.iter().all(|pixel| pixel[3] == 255), "{label}");
    let background = [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2], 255];
    let drawn = pixels.iter().filter(|pixel| **pixel != background).count();
    assert!(
        drawn > pixels.len() / 10 && drawn < pixels.len(),
        "{label}: {drawn} cube pixels"
    );
    // The framing shows the red front (+Z), blue right (+X) and magenta top
    // (+Y) faces, each shaded: its channels bright, the rest dark.
    for (name, bright) in [
        ("red", [true, false, false]),
        ("blue", [false, false, true]),
        ("magenta", [true, false, true]),
    ] {
        assert!(
            pixels
                .iter()
                .any(|pixel| { (0..3).all(|channel| (pixel[channel] > 60) == bright[channel]) }),
            "{label}: no {name} face"
        );
    }
}

fn zip(dir: &Path, members: &[(&str, &[u8], Storage)]) -> PathBuf {
    let path = dir.join("scenes.zip");
    let mut builder = ZipBuilder::new(File::create(&path).unwrap());
    for (name, bytes, storage) in members {
        let spec = MemberSpec {
            storage: *storage,
            ..MemberSpec::stored(name.as_bytes())
        };
        builder.add(spec, bytes).unwrap();
    }
    builder
        .finish(b"", Zip64::Auto)
        .unwrap()
        .sync_all()
        .unwrap();
    path
}

#[test]
fn scenes_are_pages_in_folders_zip_books_and_alone() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("models");
    std::fs::create_dir(&folder).unwrap();
    let (external, bin) = cube_gltf();
    std::fs::write(folder.join("a-cube.glb"), cube_glb()).unwrap();
    std::fs::write(folder.join("b-embedded.gltf"), cube_data_uri_gltf()).unwrap();
    std::fs::write(folder.join("c-external.gltf"), &external).unwrap();
    std::fs::write(folder.join("cube.bin"), &bin).unwrap();
    std::fs::write(folder.join("notes.txt"), "not a page").unwrap();

    let pages = ScenePages::start(worker_path()).unwrap();
    let worker = pages.provider();
    let pid = worker.pid().unwrap();
    assert!(confined(pid), "the page worker runs confined");
    assert_eq!(pages.info().id, SCENE_PROVIDER_ID);

    let mut book = Book::open_folder(&folder, shown_by(&pages), &FolderOptions::default()).unwrap();
    assert_eq!(
        book.count(),
        3,
        "the scenes are pages; the buffer and the notes are not"
    );
    assert_cube_preview(&book.decode(0).unwrap().frame, "GLB");
    assert_cube_preview(&book.decode(1).unwrap().frame, "embedded glTF");
    // The still path grants nothing, so the worker never reads the sibling
    // buffer and the page fails closed without killing the worker.
    let refused = provider_error(book.decode(2).err().unwrap());
    assert_eq!(
        refused,
        ProviderError::Corrupt("buffer was not granted".into())
    );
    assert_eq!(worker.stats().failures, 0);

    // A loose scene opens as a book of its own.
    let mut alone = Book::open(
        &folder.join("a-cube.glb"),
        &mut Registry::default(),
        shown_by(&pages),
    )
    .unwrap();
    assert_eq!(alone.count(), 1);
    assert_cube_preview(&alone.decode(0).unwrap().frame, "loose GLB");

    let glb = cube_glb();
    let gltf = cube_data_uri_gltf();
    let archive = zip(
        dir.path(),
        &[
            ("a/cube.glb", &glb, Storage::Stored),
            ("readme.txt", b"hello", Storage::Stored),
            ("b/cube.gltf", &gltf, Storage::Deflated),
        ],
    );
    let mut archive = Book::open_zip(&archive, shown_by(&pages), &ZipOptions::default()).unwrap();
    assert_eq!(archive.count(), 2);
    for index in 0..2 {
        assert_cube_preview(
            &archive.decode(index).unwrap().frame,
            &format!("member {index}"),
        );
    }
    assert_eq!(worker.pid(), Some(pid), "one worker served every book");
    assert_eq!(worker.stats().failures, 0);
}

#[test]
fn a_preview_fits_the_readers_still_scratch_without_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cube.glb"), cube_glb()).unwrap();
    let pages = ScenePages::start(worker_path()).unwrap();
    let mut stills = shown_by(&pages);
    let book = Book::open_folder(dir.path(), shown_by(&pages), &FolderOptions::default()).unwrap();
    let request = book.order().request(0).unwrap();
    // The reader gives a visible preview 22 MiB of scratch, and a prefetch
    // less; a preview asks only for its colour and depth planes, and decodes
    // with exactly that much.
    const { assert!(PREVIEW_WORKING_SET == 2 << 20) };
    for quality in [DecodeQuality::Preview, DecodeQuality::Detail] {
        let budget = DecodeBudget {
            scratch: PREVIEW_WORKING_SET,
            frame: u64::from(MAX_SCENE_EDGE) * u64::from(MAX_SCENE_EDGE) * 4,
            ..DecodeBudget::default()
        };
        let page = book
            .page_decode(request)
            .unwrap()
            .decode(
                &mut stills,
                quality,
                budget,
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
        assert_cube_preview(&page.frame, &format!("{quality:?}"));
    }
}

#[test]
fn hostile_scene_pages_fail_alone_and_quickly() {
    let dir = tempfile::tempdir().unwrap();
    // A scene just inside the draw budget, and one triangle past it.
    let one = lt_scene_worker::parse(&stacked_triangle_glb(1), |_| unreachable!()).unwrap();
    let layer = raster_work(&one, &Camera::framed(), MAX_SCENE_EDGE, MAX_SCENE_EDGE);
    let fits = usize::try_from(MAX_RASTER_WORK / layer).unwrap();
    let mut oversized = b"glTF".to_vec();
    oversized.resize(MAX_SCENE_SOURCE_BYTES + 1, b' ');
    let hostile: [(&str, Vec<u8>, ProviderError); 7] = [
        (
            "a-truncated.glb",
            b"glTF\x02\x00".to_vec(),
            ProviderError::Truncated,
        ),
        (
            "b-corrupt-json.glb",
            glb("{not json", &[]),
            ProviderError::Corrupt(String::new()),
        ),
        (
            "c-nan.glb",
            nan_glb(),
            ProviderError::Corrupt(String::new()),
        ),
        (
            "d-huge-scale.glb",
            huge_scale_glb(),
            ProviderError::Corrupt(String::new()),
        ),
        (
            "e-cyclic.glb",
            cyclic_glb(),
            ProviderError::Corrupt(String::new()),
        ),
        (
            "f-overdraw.glb",
            stacked_triangle_glb(fits + 1),
            ProviderError::LimitExceeded(Limit::Deadline),
        ),
        (
            "g-oversized.glb",
            oversized,
            ProviderError::LimitExceeded(Limit::ReadBytes),
        ),
    ];
    for (name, bytes, _) in &hostile {
        std::fs::write(dir.path().join(name), bytes).unwrap();
    }
    std::fs::write(dir.path().join("h-heavy.glb"), stacked_triangle_glb(fits)).unwrap();
    std::fs::write(dir.path().join("i-cube.glb"), cube_glb()).unwrap();

    let pages = ScenePages::start(worker_path()).unwrap();
    let pid = pages.provider().pid().unwrap();
    let mut book =
        Book::open_folder(dir.path(), shown_by(&pages), &FolderOptions::default()).unwrap();
    assert_eq!(book.count(), hostile.len() + 2);
    for (index, (name, _, expected)) in hostile.iter().enumerate() {
        let started = Instant::now();
        let error = provider_error(book.decode(index).err().unwrap());
        assert!(
            started.elapsed() < PAGE_CALL_DEADLINE / 2,
            "{name} took {:?}",
            started.elapsed()
        );
        match expected {
            ProviderError::Corrupt(_) => {
                assert!(
                    matches!(error, ProviderError::Corrupt(_)),
                    "{name}: {error:?}"
                );
            }
            expected => assert_eq!(&error, expected, "{name}"),
        }
    }
    // The heaviest scene the worker draws finishes well inside the deadline.
    let started = Instant::now();
    let heavy = book.decode(hostile.len()).unwrap();
    assert!(
        started.elapsed() < PAGE_CALL_DEADLINE / 2,
        "the heaviest draw took {:?}",
        started.elapsed()
    );
    assert_eq!(heavy.frame.shape.width, MAX_SCENE_EDGE);
    assert_cube_preview(&book.decode(hostile.len() + 1).unwrap().frame, "after");
    let stats = pages.provider().stats();
    assert_eq!((stats.failures, stats.deadline_kills), (0, 0));
    assert_eq!(pages.provider().pid(), Some(pid));
}

/// Waits until a replacement worker has said hello.
fn wait_for_restart(worker: &WorkerProvider) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while worker.restart_pending().unwrap() {
        assert!(Instant::now() < deadline, "the worker did not restart");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn kill(pid: u32) {
    // SAFETY: this test owns the worker process and SIGKILL sends it no data.
    assert_eq!(unsafe { libc::kill(pid.cast_signed(), libc::SIGKILL) }, 0);
}

#[test]
fn a_killed_page_worker_restarts_then_scene_pages_fail_until_the_reader_restarts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cube.glb"), cube_glb()).unwrap();
    let mut spec = page_worker_spec(worker_path());
    spec.backoff = vec![Duration::ZERO];
    let pages = ScenePages::new(WorkerProvider::start(spec).unwrap()).unwrap();
    let worker = pages.provider();
    let mut book =
        Book::open_folder(dir.path(), shown_by(&pages), &FolderOptions::default()).unwrap();

    let first = worker.pid().unwrap();
    kill(first);
    // The dead worker costs this page its preview, never the reader.
    assert!(book.decode(0).is_err());
    wait_for_restart(worker);
    let second = worker.pid().unwrap();
    assert_ne!(second, first);
    assert!(confined(second), "the replacement runs confined");
    assert_cube_preview(&book.decode(0).unwrap().frame, "after a restart");

    // One more failure than the backoff allows turns the worker off.
    kill(second);
    assert!(book.decode(0).is_err());
    assert_eq!(worker.restart_pending(), Err(ProviderError::WorkerGone));
    assert!(worker.stats().disabled);
    assert!(book.decode(0).is_err());
    // The disabled worker is still never asked about other pages.
    let mut probe = pages.clone();
    assert_eq!(
        probe.probe(b"\x89PNG\r\n\x1a\n", Some("page.png")),
        Ok(lt_format_api::ProbeResult::NOT_MINE)
    );
}
