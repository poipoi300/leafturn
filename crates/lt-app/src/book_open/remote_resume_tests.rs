//! End-to-end production reader tests for cold remembered distant ZIP resume
//! over a shaped remote link (`LinkProfile::SHARE_40MS_20MIB`), verifying that
//! the remembered page renders in `ReaderView` before `Book::finish_listing()`
//! reads the central directory.

use std::{
    fs::File,
    io::{self, BufWriter, Cursor},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui_kit::{AppContext, TestAppContext, VisualTestContext, WindowHandle};
use image::{ImageBuffer, ImageFormat, Luma};
use lt_catalog::{
    library::Timestamp,
    store::{Catalog, ReadingMemory, SavedOccurrence},
};
use lt_core::{
    book_setting::{BookSetting, PageMode, PageSelectMode, PageSortMode},
    locator::{OccurrenceLocator, PageEvidence, PageLocator, PageSelector},
};
use lt_format_host::{source::Medium, still::StillPolicy};
use lt_provider_zip::{
    REMOTE_READ,
    builder::{MemberSpec, Zip64, ZipBuilder},
    locate_directory,
};
use lt_source::{ByteSource, FileSource, Link, LinkProfile, MountBlocked, SeekClass, ShapedSource};
use lt_ui::reader::{MOUNT_BLOCKED_NOTICE, MountPolicy, ReaderView};

use super::ReaderLaunch;

const FIRST_WINDOW_BYTES: u64 = 65_536;

/// Gate holding the first non-cached directory continuation read issued by
/// `Book::finish_listing()`, so tests can causally prove the provisional
/// preview arrived in `ReaderView` before `finish_listing` progressed.
struct FinishGate {
    cd_offset: u64,
    cd_end: u64,
    hold_continuation: AtomicBool,
    blocked: Mutex<bool>,
    changed: Condvar,
    continuation_hits: AtomicUsize,
    dir_reads: AtomicUsize,
    member_reads: AtomicUsize,
    fail_continuation_blocked: AtomicBool,
}

impl FinishGate {
    fn new(cd_offset: u64, cd_end: u64, hold: bool) -> Arc<Self> {
        Arc::new(Self {
            cd_offset,
            cd_end,
            hold_continuation: AtomicBool::new(hold),
            blocked: Mutex::new(hold),
            changed: Condvar::new(),
            continuation_hits: AtomicUsize::new(0),
            dir_reads: AtomicUsize::new(0),
            member_reads: AtomicUsize::new(0),
            fail_continuation_blocked: AtomicBool::new(false),
        })
    }

    fn release(&self) {
        self.hold_continuation.store(false, Ordering::SeqCst);
        *self.blocked.lock().unwrap() = false;
        self.changed.notify_all();
    }

    fn fail_with_mount_blocked(&self) {
        self.fail_continuation_blocked.store(true, Ordering::SeqCst);
        self.release();
    }

    fn wait_if_continuation(&self, offset: u64) -> io::Result<()> {
        if offset == self.cd_offset.saturating_add(FIRST_WINDOW_BYTES)
            && offset < self.cd_end
            && self.hold_continuation.load(Ordering::SeqCst)
        {
            self.continuation_hits.fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut blocked = self.blocked.lock().unwrap();
            while *blocked {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "finish_listing test gate timed out",
                    ));
                }
                let (guard, _) = self.changed.wait_timeout(blocked, remaining).unwrap();
                blocked = guard;
            }
        }
        if offset == self.cd_offset.saturating_add(FIRST_WINDOW_BYTES)
            && offset < self.cd_end
            && self.fail_continuation_blocked.load(Ordering::SeqCst)
        {
            return Err(io::Error::new(io::ErrorKind::TimedOut, MountBlocked));
        }
        Ok(())
    }
}

struct FinishGateGuard(Arc<FinishGate>);

impl Drop for FinishGateGuard {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl FinishGate {
    fn record_read(&self, offset: u64) {
        if offset < self.cd_offset {
            self.member_reads.fetch_add(1, Ordering::SeqCst);
        } else if offset < self.cd_end {
            self.dir_reads.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn dir_reads(&self) -> usize {
        self.dir_reads.load(Ordering::SeqCst)
    }

    fn member_reads(&self) -> usize {
        self.member_reads.load(Ordering::SeqCst)
    }

    fn continuation_hits(&self) -> usize {
        self.continuation_hits.load(Ordering::SeqCst)
    }
}

struct GatedShapedSource {
    inner: ShapedSource<FileSource>,
    gate: Arc<FinishGate>,
}

impl ByteSource for GatedShapedSource {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.gate.wait_if_continuation(offset)?;
        self.gate.record_read(offset);
        self.inner.read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        SeekClass::Sequential
    }
}

/// Generates a deterministic 1024×1024 PNG (compressed via noise or pattern)
/// matching Spike C's preview scale.
fn png_payload(width: u32, height: u32, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_add(0x9e37_79b9);
    let image = ImageBuffer::from_fn(width, height, |x, y| {
        if width >= 512 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            Luma([state.to_le_bytes()[0]])
        } else {
            Luma([(x ^ y ^ seed).to_le_bytes()[0]])
        }
    });
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Builds a ZIP with one page per row. The targets carry real PNG payloads.
fn build_remote_zip(
    path: &Path,
    entries: usize,
    targets: &[(usize, &[u8])],
    duplicate_at: Option<(usize, &[u8])>,
    name_at: impl Fn(usize) -> String,
) -> (u64, u64) {
    let mut zip = ZipBuilder::new(BufWriter::new(File::create(path).unwrap()));
    for i in 0..entries {
        let name = name_at(i);
        let payload = targets
            .iter()
            .find_map(|&(idx, bytes)| (idx == i).then_some(bytes))
            .unwrap_or(&[]);
        zip.add(MemberSpec::stored(name.as_bytes()), payload)
            .unwrap();
        if let Some((dup_idx, dup_bytes)) = duplicate_at
            && dup_idx == i
        {
            zip.add(MemberSpec::stored(name.as_bytes()), dup_bytes)
                .unwrap();
        }
    }
    zip.finish(b"", Zip64::Auto).unwrap().into_inner().unwrap();
    let file = FileSource::open(path).unwrap();
    let loc = locate_directory(&file).unwrap();
    (loc.offset, loc.offset + loc.size)
}

fn entry_name(index: usize) -> String {
    format!("{:07}.png", index + 1)
}

fn seed_library(
    db_path: &Path,
    archive: &Path,
    raw_name: &[u8],
    duplicate: u32,
    encoded_size: u64,
    legacy_first_match: bool,
    setting: BookSetting,
) -> PathBuf {
    let book = super::super::open(
        archive,
        &super::super::OpenOptions::default(),
        super::super::stills(StillPolicy::default()),
    )
    .unwrap();
    let root_locator = book.root_locator().clone();
    let root_path = root_locator.path.clone();
    let page = book.seek_page(raw_name, duplicate).unwrap().unwrap();
    assert_eq!(page.encoded_bytes(), encoded_size);
    let locator = PageLocator {
        root: root_locator,
        occurrence: OccurrenceLocator {
            selector: PageSelector::Member {
                raw_name: Arc::from(raw_name),
                duplicate,
            },
            evidence: page.zip_evidence().unwrap(),
        },
    };
    let occurrence = if legacy_first_match {
        SavedOccurrence::LegacyFirstMatch(locator)
    } else {
        SavedOccurrence::Exact(locator)
    };
    let memory = ReadingMemory {
        setting: BookSetting {
            page: String::from_utf8_lossy(raw_name).into_owned(),
            ..setting
        },
        shuffle: None,
        occurrence: Some(occurrence),
        half: None,
    };
    store_memory(db_path, &root_path, &memory);
    root_path
}

fn store_memory(db_path: &Path, root: &Path, memory: &ReadingMemory) {
    let mut catalog = Catalog::open(db_path).unwrap();
    catalog
        .write(|transaction| {
            let id = transaction.native_book(root)?;
            transaction.set_memory(id, memory, Some(Timestamp(1_700_000_000)))
        })
        .unwrap();
}

fn recall(db_path: &Path, root: &Path) -> ReadingMemory {
    let catalog = Catalog::open(db_path).unwrap();
    let id = catalog.find_native(root).unwrap().unwrap();
    catalog.book(id).unwrap().unwrap().memory.unwrap()
}

fn shaped_launch(
    archive: &Path,
    library: &Path,
    link: &Arc<Link>,
    gate: &Arc<FinishGate>,
) -> ReaderLaunch {
    let args = super::super::arguments()
        .try_get_matches_from([
            "lt-app".as_ref(),
            "--library".as_ref(),
            library.as_os_str(),
            archive.as_os_str(),
        ])
        .unwrap();
    let mut launch = ReaderLaunch::from_args(&args).unwrap();
    let archive_name = archive.file_name().unwrap().to_os_string();
    let link = Arc::clone(link);
    let gate = Arc::clone(gate);
    launch.book.zip.medium = Some(
        Medium::new(move |path| {
            let inner = FileSource::open(path)?;
            if path.file_name().is_some_and(|name| name == archive_name) {
                Ok(Arc::new(GatedShapedSource {
                    inner: ShapedSource::new(inner, Arc::clone(&link)),
                    gate: Arc::clone(&gate),
                }) as Arc<dyn ByteSource>)
            } else {
                Ok(Arc::new(inner))
            }
        })
        .with_remote_read(REMOTE_READ),
    );
    launch.book.decode.prefetch = 0;
    launch
}

fn start_service(app: &mut TestAppContext, launch: &ReaderLaunch) {
    app.update(|cx| {
        launch.bind_open(cx);
        ReaderView::start_decode_service(cx, launch.book.decode, MountPolicy::default());
    });
}

#[track_caller]
fn pump_until(
    app: &mut TestAppContext,
    window: WindowHandle<ReaderView>,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.executor().advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        if done(app) {
            return;
        }
        if Instant::now() >= deadline {
            let status = status(app, window);
            let title = title(app, window);
            panic!("reader did not settle: status={status:?} title={title:?}");
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn status(app: &mut TestAppContext, window: WindowHandle<ReaderView>) -> Option<String> {
    app.update(|cx| {
        window
            .update(cx, |view, _, _| view.status_message().map(str::to_owned))
            .unwrap()
    })
}

fn title(app: &mut TestAppContext, window: WindowHandle<ReaderView>) -> String {
    VisualTestContext::from_window(window.into(), app)
        .window_title()
        .unwrap()
}

struct ResumeSample {
    virtual_ms: f64,
    wall_ms: f64,
    total_ms: f64,
    reads: usize,
    dir_reads: usize,
    member_reads: usize,
    bytes: u64,
}

/// Times one cold first-page open or distant resume through the production
/// `open_window` -> `ReaderLaunch` -> `ReaderBook` -> `scheduled::run` ->
/// `DecodeService` -> `ReaderView` stack with `finish_listing` gated until the
/// first provisional preview has painted, then returns the pre-listing metrics.
fn measure_cold_preview(
    archive: &Path,
    library_path: &Path,
    cd_offset: u64,
    cd_end: u64,
    expected_name: &str,
    expected_settled_prefix: Option<&str>,
    provisional: bool,
) -> (ResumeSample, usize) {
    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let gate = FinishGate::new(cd_offset, cd_end, true);
    let _release = FinishGateGuard(Arc::clone(&gate));
    let launch = shaped_launch(archive, library_path, &link, &gate);
    let mut app = TestAppContext::single();
    start_service(&mut app, &launch);

    let open_started = Instant::now();
    let window = app
        .update(|cx| super::super::open_window(archive.to_path_buf(), launch.clone(), cx))
        .unwrap();
    window
        .update(&mut app, |reader, _, _| {
            reader.record_atlas();
        })
        .unwrap();

    let mut attached_at = None;
    pump_until(&mut app, window, |app| {
        let current = title(app, window);
        let expected = status(app, window).is_none()
            && current.ends_with(expected_name)
            && (!provisional || current.contains(" — … — "));
        window
            .update(app, |reader, _, _| {
                if let Some(frame) = reader
                    .take_frame_log()
                    .attached
                    .into_iter()
                    .rfind(|frame| frame.pages > 0 && !frame.refinement)
                {
                    attached_at = expected.then_some(frame.at);
                }
                let report = reader.take_atlas_report();
                expected
                    && attached_at.is_some_and(|at| {
                        report
                            .frames
                            .iter()
                            .any(|frame| frame.at >= at && frame.draws > 0)
                    })
            })
            .unwrap()
    });

    let wall_ms = open_started.elapsed().as_secs_f64() * 1_000.0;
    let virtual_ms = link.elapsed().as_secs_f64() * 1_000.0;
    let sample = ResumeSample {
        virtual_ms,
        wall_ms,
        total_ms: virtual_ms + wall_ms,
        reads: link.reads().len(),
        dir_reads: gate.dir_reads(),
        member_reads: gate.member_reads(),
        bytes: link.bytes(),
    };
    let member_reads_before = gate.member_reads();
    pump_until(&mut app, window, |_| gate.continuation_hits() > 0);

    if let Some(settled_prefix) = expected_settled_prefix {
        gate.release();
        pump_until(&mut app, window, |app| {
            let current = title(app, window);
            status(app, window).is_none()
                && current.contains(settled_prefix)
                && current.contains(expected_name)
        });
    } else {
        // Stop the untimed listing at the gate so it cannot compete with the
        // next cold sample.
        gate.fail_with_mount_blocked();
    }
    let member_reads_after = gate.member_reads();
    drop(launch);
    drop(app);
    (sample, member_reads_after - member_reads_before)
}

#[test]
fn remembered_distant_zip_page_renders_before_finish_listing_over_shaped_share() {
    const ENTRIES: usize = 6_000;
    const TARGET: usize = 4_500;
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("remote.cbz");
    let db = dir.path().join("library.sqlite");
    let png = png_payload(1024, 1024, 42);
    let (cd_offset, cd_end) =
        build_remote_zip(&archive, ENTRIES, &[(TARGET, &png)], None, entry_name);

    let target_name = format!("{:07}.png", TARGET + 1);
    let root = seed_library(
        &db,
        &archive,
        target_name.as_bytes(),
        0,
        u64::try_from(png.len()).unwrap(),
        false,
        BookSetting::default(),
    );

    let (sample, extra_member_reads) = measure_cold_preview(
        &archive,
        &db,
        cd_offset,
        cd_end,
        &target_name,
        Some(" — 4501/6000 — "),
        true,
    );

    assert!(
        sample.dir_reads <= 3,
        "at most the end record, directory head and one lookup window, got {} reads",
        sample.dir_reads
    );
    assert!(
        sample.reads <= 7,
        "cold distant resume should take <= 7 reads before finish_listing, got {}",
        sample.reads
    );
    assert_eq!(
        extra_member_reads, 0,
        "same-page settlement must not re-read the resumed ZIP member"
    );

    // Persisted library memory retains the real settled page (never index 0).
    let recalled = recall(&db, &root);
    assert_eq!(recalled.setting.page, target_name);
}

#[test]
fn duplicate_occurrence_and_legacy_first_match_resume_provisionally() {
    const ENTRIES: usize = 6_000;
    const DUP_AT: usize = 4_200;
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("dups.cbz");
    let png_first = png_payload(64, 64, 1);
    let png_second = png_payload(96, 64, 2);
    let (cd_offset, cd_end) = build_remote_zip(
        &archive,
        ENTRIES,
        &[(DUP_AT, &png_first)],
        Some((DUP_AT, &png_second)),
        entry_name,
    );
    let dup_name = format!("{:07}.png", DUP_AT + 1);

    // 1. SavedOccurrence::Exact for duplicate = 1 (ordinal 4201 of 6001).
    let db_exact = dir.path().join("exact.sqlite");
    seed_library(
        &db_exact,
        &archive,
        dup_name.as_bytes(),
        1,
        u64::try_from(png_second.len()).unwrap(),
        false,
        BookSetting::default(),
    );
    let (sample, extra) = measure_cold_preview(
        &archive,
        &db_exact,
        cd_offset,
        cd_end,
        &dup_name,
        Some(" — 4202/6001 — "),
        true,
    );
    assert!(sample.reads <= 7, "reads={}", sample.reads);
    assert_eq!(extra, 0);

    // 2. SavedOccurrence::LegacyFirstMatch for duplicate = 0 (ordinal 4200 of 6001).
    let db_legacy = dir.path().join("legacy.sqlite");
    seed_library(
        &db_legacy,
        &archive,
        dup_name.as_bytes(),
        0,
        u64::try_from(png_first.len()).unwrap(),
        true,
        BookSetting::default(),
    );
    let (sample, extra) = measure_cold_preview(
        &archive,
        &db_legacy,
        cd_offset,
        cd_end,
        &dup_name,
        Some(" — 4201/6001 — "),
        true,
    );
    assert!(sample.reads <= 7, "reads={}", sample.reads);
    assert_eq!(extra, 0);
}

#[test]
fn an_unsampled_duplicate_cannot_replace_the_saved_physical_page() {
    use image::{
        ExtendedColorType, ImageEncoder,
        codecs::png::{CompressionType, FilterType, PngEncoder},
    };

    const ENTRIES: usize = 6_000;
    const FIRST: usize = 2_000;
    const SECOND: usize = 5_900;
    let sample = |level| {
        let mut bytes = Vec::new();
        PngEncoder::new_with_quality(
            &mut bytes,
            CompressionType::Uncompressed,
            FilterType::NoFilter,
        )
        .write_image(&[level; 64], 8, 8, ExtendedColorType::L8)
        .unwrap();
        bytes
    };
    let first = sample(0);
    let second = sample(255);
    assert_ne!(first, second);
    assert_eq!(first.len(), second.len());

    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("split-duplicates.cbz");
    let db = dir.path().join("library.sqlite");
    let name = entry_name(SECOND);
    let (cd_offset, cd_end) = build_remote_zip(
        &archive,
        ENTRIES,
        &[(FIRST, &first), (SECOND, &second)],
        None,
        |index| {
            if index == FIRST {
                name.clone()
            } else {
                entry_name(index)
            }
        },
    );
    let mut book = super::super::open(
        &archive,
        &super::super::OpenOptions::default(),
        super::super::stills(StillPolicy::default()),
    )
    .unwrap();
    book.finish_listing().unwrap();
    let saved = book
        .locator(book.order().request(FIRST).unwrap().handle())
        .unwrap();
    assert!(matches!(
        saved.occurrence.evidence,
        PageEvidence::ZipMember { .. }
    ));
    let root = saved.root.path.clone();
    store_memory(
        &db,
        &root,
        &ReadingMemory {
            setting: BookSetting {
                page: name.clone(),
                ..BookSetting::default()
            },
            shuffle: None,
            occurrence: Some(SavedOccurrence::Exact(saved)),
            half: None,
        },
    );

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let gate = FinishGate::new(cd_offset, cd_end, false);
    let launch = shaped_launch(&archive, &db, &link, &gate);
    let loaded = launch.load(&archive, None, None).unwrap();
    assert!(
        loaded.pending.is_none(),
        "a different duplicate must never be previewed"
    );
    assert_eq!(loaded.start.unwrap().index, FIRST);
}

#[test]
fn two_page_spread_reuses_resumed_member_and_pairs_partner_on_settlement() {
    const ENTRIES: usize = 6_000;
    const TARGET: usize = 4_500;
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("spread.cbz");
    let db = dir.path().join("library.sqlite");
    let png_target = png_payload(64, 96, 10);
    let png_partner = png_payload(64, 96, 20);
    let (cd_offset, cd_end) = build_remote_zip(
        &archive,
        ENTRIES,
        &[(TARGET, &png_target), (TARGET + 1, &png_partner)],
        None,
        entry_name,
    );
    let target_name = format!("{:07}.png", TARGET + 1);
    seed_library(
        &db,
        &archive,
        target_name.as_bytes(),
        0,
        u64::try_from(png_target.len()).unwrap(),
        false,
        BookSetting {
            page_mode: PageMode::WidePage,
            ..BookSetting::default()
        },
    );

    let (sample, extra_member_reads) = measure_cold_preview(
        &archive,
        &db,
        cd_offset,
        cd_end,
        &target_name,
        Some(" — 4501–4502/6000 — "),
        true,
    );
    assert!(sample.reads <= 7, "reads={}", sample.reads);
    // Only the partner page is read after settlement (not the resumed page).
    assert!(
        extra_member_reads <= 2,
        "expected only partner reads after settlement, got {extra_member_reads}"
    );
}

#[test]
fn fallbacks_and_settlement_errors_preserve_correctness_and_memory() {
    const ENTRIES: usize = 6_000;
    const TARGET: usize = 4_500;
    let dir = tempfile::tempdir().unwrap();
    let png_first = png_payload(64, 64, 1);
    let png_target = png_payload(64, 64, 2);

    // 1. Unsorted directory falls back cleanly and settles on the right page.
    let unsorted = dir.path().join("unsorted.cbz");
    let db_unsorted = dir.path().join("unsorted.sqlite");
    let (cd_offset, cd_end) = build_remote_zip(
        &unsorted,
        ENTRIES,
        &[(0, &png_first), (TARGET, &png_target)],
        None,
        |index| match index {
            2 => "zzz.png".into(),
            3 => "0000001-out-of-order.png".into(),
            _ => entry_name(index),
        },
    );
    let target_name = format!("{:07}.png", TARGET + 1);
    seed_library(
        &db_unsorted,
        &unsorted,
        target_name.as_bytes(),
        0,
        u64::try_from(png_target.len()).unwrap(),
        false,
        BookSetting::default(),
    );
    {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let gate = FinishGate::new(cd_offset, cd_end, false);
        let launch = shaped_launch(&unsorted, &db_unsorted, &link, &gate);
        let mut app = TestAppContext::single();
        start_service(&mut app, &launch);
        let window = app
            .update(|cx| super::super::open_window(unsorted, launch, cx))
            .unwrap();
        pump_until(&mut app, window, |app| {
            status(app, window).is_none()
                && title(app, window).contains(" — 4501/6000 — 0004501.png")
        });
    }

    // 2. Settlement mount-blocked error preserves MOUNT_BLOCKED_NOTICE and
    //    never overwrites remembered distant page with prefix page 0.
    let remote = dir.path().join("blocked.cbz");
    let db_blocked = dir.path().join("blocked.sqlite");
    let (cd_offset, cd_end) = build_remote_zip(
        &remote,
        ENTRIES,
        &[(0, &png_first), (TARGET, &png_target)],
        None,
        entry_name,
    );
    let root = seed_library(
        &db_blocked,
        &remote,
        target_name.as_bytes(),
        0,
        u64::try_from(png_target.len()).unwrap(),
        false,
        BookSetting::default(),
    );
    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let gate = FinishGate::new(cd_offset, cd_end, true);
    let _release = FinishGateGuard(Arc::clone(&gate));
    let launch = shaped_launch(&remote, &db_blocked, &link, &gate);
    let mut app = TestAppContext::single();
    start_service(&mut app, &launch);
    let window = app
        .update(|cx| super::super::open_window(remote.clone(), launch.clone(), cx))
        .unwrap();
    pump_until(&mut app, window, |app| {
        title(app, window).contains(" — … — ") && title(app, window).contains(&target_name)
    });
    gate.fail_with_mount_blocked();
    pump_until(&mut app, window, |app| {
        status(app, window).is_some_and(|msg| msg.contains(MOUNT_BLOCKED_NOTICE))
    });
    drop(launch);
    drop(app);
    let recalled = recall(&db_blocked, &root);
    assert_eq!(
        recalled.setting.page, target_name,
        "failed settlement must not overwrite reading memory with page 0"
    );

    // 3. Cold first-page open (no reading memory) still opens on page 1 before
    //    finish_listing reads the second directory window.
    let db_empty = dir.path().join("empty.sqlite");
    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let gate = FinishGate::new(cd_offset, cd_end, true);
    let _release = FinishGateGuard(Arc::clone(&gate));
    let launch = shaped_launch(&remote, &db_empty, &link, &gate);
    let mut app = TestAppContext::single();
    start_service(&mut app, &launch);
    let window = app
        .update(|cx| super::super::open_window(remote.clone(), launch.clone(), cx))
        .unwrap();
    pump_until(&mut app, window, |app| {
        status(app, window).is_none() && title(app, window).contains(" — 0000001.png")
    });
    let reads = link.reads().len();
    assert!(reads <= 6, "cold first-page open regressed: {reads} reads");
    pump_until(&mut app, window, |_| gate.continuation_hits() > 0);
    gate.release();
    pump_until(&mut app, window, |app| {
        title(app, window).contains(" — 1/6000 — 0000001.png")
    });
    assert!(gate.continuation_hits() >= 1);
}

#[test]
fn file_name_sort_on_remembered_distant_zip_builds_order_once_and_preserves_page() {
    const ENTRIES: usize = 6_000;
    const TARGET: usize = 4_500;
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("sorted.cbz");
    let png = png_payload(64, 64, 7);
    let (cd_offset, cd_end) =
        build_remote_zip(&archive, ENTRIES, &[(TARGET, &png)], None, |index| {
            if index == ENTRIES - 1 {
                "2.png".into()
            } else {
                entry_name(index)
            }
        });
    let target_name = format!("{:07}.png", TARGET + 1);
    for (sort_mode, settled_ordinal) in [
        (PageSortMode::FileName, " — 4502/6000 — "),
        (PageSortMode::FileNameDescending, " — 1499/6000 — "),
    ] {
        let db = dir.path().join(format!("{sort_mode:?}.sqlite"));
        seed_library(
            &db,
            &archive,
            target_name.as_bytes(),
            0,
            u64::try_from(png.len()).unwrap(),
            false,
            BookSetting {
                sort_mode,
                ..BookSetting::default()
            },
        );
        let (sample, extra) = measure_cold_preview(
            &archive,
            &db,
            cd_offset,
            cd_end,
            &target_name,
            Some(settled_ordinal),
            true,
        );
        assert!(sample.reads <= 7, "{sort_mode:?} reads={}", sample.reads);
        assert_eq!(extra, 0, "{sort_mode:?}");
    }
}

#[test]
fn restore_or_default_reset_settles_synchronously_without_flashing_last_page() {
    const ENTRIES: usize = 6_000;
    const LAST: usize = ENTRIES - 1;
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("reset.cbz");
    let db = dir.path().join("reset.sqlite");
    let png_first = png_payload(64, 64, 3);
    let png_last = png_payload(64, 64, 4);
    let (cd_offset, cd_end) = build_remote_zip(
        &archive,
        ENTRIES,
        &[(0, &png_first), (LAST, &png_last)],
        None,
        entry_name,
    );
    let last_name = format!("{:07}.png", LAST + 1);
    seed_library(
        &db,
        &archive,
        last_name.as_bytes(),
        0,
        u64::try_from(png_last.len()).unwrap(),
        false,
        BookSetting::default(),
    );
    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let gate = FinishGate::new(cd_offset, cd_end, false);
    let mut launch = shaped_launch(&archive, &db, &link, &gate);
    launch.settings.book_policy.page = PageSelectMode::RestoreOrDefaultReset;
    let mut app = TestAppContext::single();
    start_service(&mut app, &launch);
    let window = app
        .update(|cx| super::super::open_window(archive.clone(), launch.clone(), cx))
        .unwrap();
    pump_until(&mut app, window, |app| {
        status(app, window).is_none() && title(app, window).contains(" — 1/6000 — 0000001.png")
    });
}

/// Shared release-timing helper for 1,000,000-entry cold remembered distant
/// ZIP resume through the production reader stack.
fn run_reader_timings(entries: usize, samples: usize) -> (f64, f64) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("million-reader.cbz");
    let png_first = png_payload(1024, 1024, 1);
    let step = entries / (samples + 1);
    let target_indices: Vec<usize> = (1..=samples).map(|k| k * step).collect();
    let target_pngs: Vec<(usize, Vec<u8>)> = target_indices
        .iter()
        .enumerate()
        .map(|(i, &idx)| (idx, png_payload(1024, 1024, u32::try_from(i + 2).unwrap())))
        .collect();
    let mut target_refs: Vec<(usize, &[u8])> = Vec::with_capacity(samples + 1);
    target_refs.push((0, &png_first));
    for (idx, bytes) in &target_pngs {
        target_refs.push((*idx, bytes.as_slice()));
    }
    let (cd_offset, cd_end) = build_remote_zip(&archive, entries, &target_refs, None, entry_name);

    let mut totals = Vec::with_capacity(samples);
    let mut first_totals = Vec::with_capacity(samples);
    let mut virtuals = Vec::with_capacity(samples);
    let mut walls = Vec::with_capacity(samples);
    let mut max_reads = 0;
    let mut max_bytes = 0_u64;

    for (i, (idx, bytes)) in target_pngs.iter().enumerate() {
        let db = dir.path().join(format!("lib-{i}.sqlite"));
        let name = format!("{:07}.png", idx + 1);
        seed_library(
            &db,
            &archive,
            name.as_bytes(),
            0,
            u64::try_from(bytes.len()).unwrap(),
            false,
            BookSetting::default(),
        );
        let (sample, _) = measure_cold_preview(&archive, &db, cd_offset, cd_end, &name, None, true);
        eprintln!(
            "sample {:>2}: target={name} total={:.1}ms (virtual={:.1}ms wall={:.1}ms) reads={} dir={} member={} bytes={}",
            i + 1,
            sample.total_ms,
            sample.virtual_ms,
            sample.wall_ms,
            sample.reads,
            sample.dir_reads,
            sample.member_reads,
            sample.bytes
        );
        totals.push(sample.total_ms);
        virtuals.push(sample.virtual_ms);
        walls.push(sample.wall_ms);
        max_reads = max_reads.max(sample.reads);
        max_bytes = max_bytes.max(sample.bytes);

        let db_first = dir.path().join(format!("lib-first-{i}.sqlite"));
        let (first, _) = measure_cold_preview(
            &archive,
            &db_first,
            cd_offset,
            cd_end,
            "0000001.png",
            None,
            false,
        );
        eprintln!(
            "first-page {:>2}: total={:.1}ms (virtual={:.1}ms wall={:.1}ms) reads={} dir={} member={} bytes={}",
            i + 1,
            first.total_ms,
            first.virtual_ms,
            first.wall_ms,
            first.reads,
            first.dir_reads,
            first.member_reads,
            first.bytes
        );
        first_totals.push(first.total_ms);
    }

    let pct = |values: &mut [f64], num: usize, den: usize| -> f64 {
        values.sort_by(f64::total_cmp);
        let idx = ((values.len() * num).div_ceil(den)).saturating_sub(1);
        values[idx.min(values.len() - 1)]
    };
    let p50 = pct(&mut totals, 50, 100);
    let p95 = pct(&mut totals, 95, 100);
    let vp95 = pct(&mut virtuals, 95, 100);
    let wp95 = pct(&mut walls, 95, 100);
    let first_p50 = pct(&mut first_totals, 50, 100);
    let first_p95 = pct(&mut first_totals, 95, 100);
    eprintln!(
        "SUMMARY entries={entries} samples={samples} distant_p50={p50:.1}ms distant_p95={p95:.1}ms (virtual_p95={vp95:.1}ms wall_p95={wp95:.1}ms) max_reads={max_reads} max_bytes={max_bytes} | first_p50={first_p50:.1}ms first_p95={first_p95:.1}ms"
    );
    (p95, first_p95)
}

#[test]
fn closing_window_before_finish_listing_preserves_reading_memory() {
    const ENTRIES: usize = 6_000;
    const TARGET: usize = 4_500;
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("close-early.cbz");
    let db = dir.path().join("close-early.sqlite");
    let png = png_payload(64, 64, 9);
    let (cd_offset, cd_end) =
        build_remote_zip(&archive, ENTRIES, &[(TARGET, &png)], None, entry_name);
    let target_name = format!("{:07}.png", TARGET + 1);
    let root = seed_library(
        &db,
        &archive,
        target_name.as_bytes(),
        0,
        u64::try_from(png.len()).unwrap(),
        false,
        BookSetting::default(),
    );

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let gate = FinishGate::new(cd_offset, cd_end, true);
    let _release = FinishGateGuard(Arc::clone(&gate));
    let launch = shaped_launch(&archive, &db, &link, &gate);
    let mut app = TestAppContext::single();
    start_service(&mut app, &launch);
    let window = app
        .update(|cx| super::super::open_window(archive.clone(), launch.clone(), cx))
        .unwrap();
    pump_until(&mut app, window, |app| {
        status(app, window).is_none()
            && title(app, window).contains(" — … — ")
            && title(app, window).contains(&target_name)
    });
    // Drop the window and app while finish_listing is still held on the gate.
    drop(launch);
    drop(app);
    gate.release();

    let recalled = recall(&db, &root);
    assert_eq!(
        recalled.setting.page, target_name,
        "early close before settlement must preserve saved page"
    );
}

#[test]
fn reader_resume_timing_harness_runs_cleanly_at_ci_scale() {
    let (p95, first_page) = run_reader_timings(6_000, 2);
    assert!(p95.is_finite() && first_page.is_finite());
}

#[test]
#[ignore = "run with --release --ignored --nocapture"]
fn million_entry_remote_reader_resume_timings() {
    let (p95, first_page) = run_reader_timings(1_000_000, 12);
    assert!(
        p95 < 1_500.0,
        "cold distant reader p95 {p95:.1}ms >= 1500ms"
    );
    assert!(
        first_page < 1_500.0,
        "cold first-page reader {first_page:.1}ms >= 1500ms"
    );
}
