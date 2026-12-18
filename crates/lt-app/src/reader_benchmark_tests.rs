//! The reader benchmark's sampling, through the shipping reader on a JPEG
//! CBZ: what the probe counts for an input is what that input put on screen.

use crate::reader_window::ReaderWindow;

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::{AppContext as _, TestAppContext};
use lt_command::{CommandId, Invocation};
use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};
use lt_ui::reader::probe::{FrameLog, Input, InputKind, READABLE_EDGE, Sample, Sampler};

use crate::book_open::ReaderLaunch;

/// Portrait pages larger than the preview, so a page drawn at the window's
/// size needs its detail.
const PAGE: (u32, u32) = (1200, 1800);

/// Page `page` of a JPEG book: a portrait page with its own pattern.
pub(crate) fn jpeg_page(page: u8) -> Vec<u8> {
    let image = image::RgbImage::from_fn(PAGE.0, PAGE.1, |x, y| {
        #[allow(clippy::cast_possible_truncation)] // Wrapping patterns.
        let (x, y) = (x as u8, y as u8);
        image::Rgb([x.wrapping_add(page.wrapping_mul(40)), y, x ^ y])
    });
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
        .encode_image(&image)
        .unwrap();
    bytes
}

/// A CBZ of `pages` JPEG pages, each with its own pattern.
pub(crate) fn jpeg_book(directory: &Path, pages: u8) -> PathBuf {
    let path = directory.join("pages.cbz");
    let mut zip = ZipBuilder::new(std::io::BufWriter::new(
        std::fs::File::create(&path).unwrap(),
    ));
    for page in 0..pages {
        let name = format!("{:03}.jpg", page + 1);
        zip.add(MemberSpec::stored(name.as_bytes()), &jpeg_page(page))
            .unwrap();
    }
    zip.finish(b"", Zip64::Auto).unwrap().into_inner().unwrap();
    path
}

/// The probe's view of one window: its sampler and everything it was fed.
pub(crate) struct Bench {
    window: ReaderWindow,
    pub(crate) sampler: Sampler,
    log: FrameLog,
    frames: Vec<lt_ui::page::FrameReport>,
}

impl Bench {
    /// Opens `book` in a reader window with `launch`, sampling from its
    /// creation.
    pub(crate) fn open(app: &mut TestAppContext, book: PathBuf, launch: ReaderLaunch) -> Self {
        let window = app.update(|cx| crate::open_window(book, launch, cx).unwrap());
        let created = window
            .update(app, |reader, _, _| {
                reader.record_atlas();
                reader.created()
            })
            .unwrap();
        Self {
            window,
            sampler: Sampler::starting(Input {
                generation: 0,
                at: created,
                kind: InputKind::Open,
            }),
            log: FrameLog::default(),
            frames: Vec::new(),
        }
    }

    /// Runs the app, paints the window if `draw`, and feeds the sampler
    /// what the reader recorded.
    fn pump(&mut self, app: &mut TestAppContext, park: bool, draw: bool) {
        if park {
            app.run_until_parked();
        }
        if draw {
            app.update_window(self.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
        }
        let (report, log) = self
            .window
            .update(app, |reader, _, _| {
                (reader.take_atlas_report(), reader.take_frame_log())
            })
            .unwrap();
        self.sampler.feed(&log, &report.frames);
        self.log.inputs.extend(log.inputs);
        self.log.attached.extend(log.attached);
        self.log.superseded += log.superseded;
        self.frames.extend(report.frames);
    }

    /// Pumps, drawing, until `done` holds.
    pub(crate) fn until(&mut self, app: &mut TestAppContext, done: impl Fn(&Self) -> bool) {
        for _ in 0..20_000 {
            self.pump(app, true, true);
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!(
            "the reader did not settle: {:?}",
            (&self.sampler.samples, &self.log)
        );
    }

    /// Dispatches a registered command and returns the generation of the
    /// input it queued, which the sampler has then seen.
    pub(crate) fn dispatch(&mut self, app: &mut TestAppContext, id: CommandId) -> u64 {
        let command: Invocation = id.spec().invocation(None).unwrap();
        self.window
            .update(app, |reader, window, cx| {
                assert!(reader.dispatch_registered(command, window, cx), "{id:?}");
            })
            .unwrap();
        let queued = self.log.inputs.len();
        // Drain the input alone: nothing runs and nothing is drawn.
        self.pump(app, false, false);
        assert_eq!(self.log.inputs.len(), queued + 1, "{id:?} queued an input");
        self.log.inputs[queued].generation
    }
}

#[test]
fn reader_benchmark_counts_only_the_current_visible_generation() {
    let directory = tempfile::tempdir().unwrap();
    let book = jpeg_book(directory.path(), 6);
    let mut app = TestAppContext::single();
    let mut bench = Bench::open(&mut app, book, ReaderLaunch::default());

    // The open: one page, readable from its preview, then at full resolution
    // from its detail.
    bench.until(&mut app, |bench| !bench.sampler.samples.is_empty());
    let open = bench.sampler.samples[0];
    assert_eq!(
        (open.kind, open.generation, open.pages),
        (InputKind::Open, 0, 1)
    );
    assert!(
        open.full.is_some_and(|full| open.readable <= full),
        "{open:?}"
    );
    // The paints of the open, in order. Each page shows its seed, its
    // pyramid's top tile, before its finer tiles arrive: those paints are
    // magnified far below the preview and must not count. Readable is the
    // first paint drawn from at least the preview's 1024 px, and the detail
    // is drawn at its full height by the time the open is full.
    let edges: Vec<_> = bench
        .frames
        .iter()
        .filter(|frame| frame.tag.is_some_and(|tag| tag.generation == 0))
        .map(|frame| {
            (
                frame.at - open.input,
                frame.source_edge,
                frame.uncovered_detail,
            )
        })
        .collect();
    let readable = edges
        .iter()
        .find(|(_, edge, uncovered)| *edge >= READABLE_EDGE && *uncovered == 0)
        .map(|(at, ..)| *at);
    assert_eq!(readable, Some(open.readable), "{edges:?}");
    let seeds: Vec<_> = edges
        .iter()
        .filter(|(_, edge, _)| *edge < READABLE_EDGE)
        .collect();
    assert!(
        seeds.iter().all(|(at, ..)| *at < open.readable),
        "seed paints come first and are not readable: {edges:?}"
    );
    assert!(
        edges
            .iter()
            .any(|(at, edge, _)| *edge == PAGE.1 && Some(*at) <= open.full),
        "the detail by the full time: {edges:?}"
    );

    // Facing pages: both pages of the spread must be ready.
    bench.dispatch(&mut app, CommandId::SetFacingPages);
    bench.until(&mut app, |bench| bench.sampler.samples.len() >= 2);
    let spread = bench.sampler.samples[1];
    assert_eq!((spread.kind, spread.pages), (InputKind::Other, 2));

    // Two turns queued together: the loader loads only where they end, so
    // the first is replaced before any frame answers it.
    let replaced = bench.dispatch(&mut app, CommandId::NextPage);
    let shown = bench.dispatch(&mut app, CommandId::NextPage);
    assert_eq!(shown, replaced + 1);
    // Painted before anything else runs: the spread still on screen is the
    // older generation's, and its paints are stale.
    bench.pump(&mut app, false, true);
    let stale = bench.sampler.stale_paints;
    assert!(stale > 0, "{:?}", bench.sampler.samples);
    bench.until(&mut app, |bench| bench.sampler.samples.len() >= 3);
    assert_eq!(
        bench.sampler.samples.len(),
        3,
        "{:?}",
        bench.sampler.samples
    );
    let turn: Sample = bench.sampler.samples[2];
    assert_eq!(
        (turn.kind, turn.generation, turn.pages),
        (InputKind::Turn, shown, 2)
    );
    assert!(
        turn.full.is_some_and(|full| turn.readable <= full),
        "{turn:?}"
    );
    // Both pages of the spread were drawn from their detail, with nothing
    // missing, by the time the turn counted as full.
    let full_at = turn.input + turn.full.unwrap();
    for slot in [0, 1] {
        assert!(
            bench.frames.iter().any(|frame| {
                frame
                    .tag
                    .is_some_and(|tag| tag.generation == shown && tag.slot == slot)
                    && frame.source_edge == PAGE.1
                    && frame.missing_detail == 0
                    && frame.at <= full_at
            }),
            "page {slot} at full resolution by {:?}",
            turn.full
        );
    }
    assert!(
        bench
            .log
            .attached
            .iter()
            .all(|attachment| attachment.generation != replaced),
        "a replaced input is never attached"
    );
    assert_eq!(
        bench.sampler.abandoned, 1,
        "the replaced turn is not a sample"
    );
    // The reader never attaches a frame a later input replaced: any the
    // loader delivered was dropped and counted.
    assert_eq!(bench.sampler.stale_attached, 0);
    assert!(
        bench
            .log
            .attached
            .iter()
            .all(|attachment| !attachment.stale())
    );
    assert_eq!(bench.sampler.superseded, bench.log.superseded);
    assert_eq!(
        bench.sampler.attachments,
        bench.log.attached.len() as u64,
        "every attachment was seen"
    );

    // Had the spread's frame been delivered again after the turn, attached
    // and painted, it would still count for nothing: neither as an
    // attachment of the turn on screen nor as a ready sample.
    let created = bench
        .window
        .update(&mut app, |reader, _, _| reader.created())
        .unwrap();
    let mut replay = Sampler::starting(Input {
        generation: shown,
        at: created,
        kind: InputKind::Turn,
    });
    let late: Vec<_> = bench
        .log
        .attached
        .iter()
        .filter(|attachment| attachment.generation == spread.generation)
        .map(|attachment| lt_ui::reader::probe::Attachment {
            current: shown,
            ..*attachment
        })
        .collect();
    let late_paints: Vec<_> = bench
        .frames
        .iter()
        .filter(|frame| {
            frame
                .tag
                .is_some_and(|tag| tag.generation == spread.generation)
        })
        .copied()
        .collect();
    assert!(!late.is_empty() && !late_paints.is_empty());
    let replayed = replay.feed(
        &FrameLog {
            attached: late.clone(),
            superseded: 1,
            ..FrameLog::default()
        },
        &late_paints,
    );
    assert!(replayed.is_empty());
    assert_eq!(replay.stale_attached, late.len() as u64);
    assert_eq!(replay.superseded, 1);
    assert_eq!(replay.stale_paints, late_paints.len() as u64);
    app.update(|cx| cx.shutdown());
}
