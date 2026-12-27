//! Next-spread prefetch across sequential spread turns: the reading the #54
//! benchmark times, facing pages of a 1988×3056 JPEG book turned one spread
//! at a time. Each page reserves and keeps what the app's book does for that
//! book, so the shared decode budget fills as it would.

use std::{
    sync::{Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

use gpui_kit::{TestApp, TestAppWindow};
use lt_core::{
    locator::{DecodeMember, FileStamp, RootLocator},
    read_guard::ReadGuard,
};
use lt_sched::still::{Bytes, Device, Group, Limits, Work};

use super::{
    decode::{DecodeCredit, DecodeJob, DecodeKey, DecodeOutput, DetailHint},
    tests::{indices, picture},
    *,
};

const MIB: u64 = 1 << 20;

/// What a page's preview says of its full-resolution decode.
const HINT: DetailHint = DetailHint {
    input: 4 * MIB,
    oriented_size: (48, 64),
    frame_bytes: 24 * MIB,
    frame_limit: u64::MAX,
    peak_output: 32 * MIB,
    scratch: 24 * MIB,
    narrowed: None,
};

/// A read the test holds until it opens the gate, on a real thread of its
/// own as a guarded read is, so a turn can arrive while it is in flight.
#[derive(Debug, Default)]
struct Gate {
    state: Mutex<(bool, usize)>,
    changed: Condvar,
}

impl Gate {
    fn shut() -> Arc<Self> {
        let gate = Self::default();
        gate.state.lock().unwrap().0 = true;
        Arc::new(gate)
    }

    fn open(&self) {
        self.state.lock().unwrap().0 = false;
        self.changed.notify_all();
    }

    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.1 += 1;
        while state.0 {
            state = self.changed.wait(state).unwrap();
        }
    }

    /// Reads that reached the gate.
    fn starts(&self) -> usize {
        self.state.lock().unwrap().1
    }
}

impl ReadGuard for Gate {
    // Never reported stalled: the watchdog must not quarantine the mount
    // while the test holds a read.
    fn stalled_for(&self, _: Instant) -> Option<Duration> {
        None
    }

    fn abandon(&self) {}
}

type Decodes = Arc<Mutex<Vec<(usize, Quality)>>>;
type Jobs = Arc<Mutex<Vec<(usize, Quality, DecodeUrgency)>>>;

#[derive(Default)]
struct SpreadBook {
    decodes: Decodes,
    /// Every job the reader asked the book for.
    jobs: Jobs,
    /// A page raster whose read waits at the gate.
    gate: Option<(usize, Quality, Arc<Gate>)>,
    /// What finishing the listing moves the anchor to.
    listing: Option<(NonZeroUsize, usize)>,
}

impl ScheduledBook for SpreadBook {
    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(self.listing.take())
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        _: Option<DetailHint>,
        urgency: DecodeUrgency,
        _: Limits,
    ) -> Result<DecodeJob, String> {
        self.jobs.lock().unwrap().push((index, quality, urgency));
        // A 1024-square preview, and a pyramid of about 30.9 MiB that peaks
        // near 32 MiB while the full decode builds it.
        let (bytes, kept, size) = match quality {
            Quality::Preview => ((24 * MIB, 8 * MIB), 7 * MIB / 2, (24, 32)),
            Quality::Detail => ((26 * MIB, 32 * MIB), 31 * MIB, (48, 64)),
            Quality::Scaled(_) => return Err("the fixture has no SVG pages".into()),
        };
        let gate = self
            .gate
            .as_ref()
            .filter(|(page, raster, _)| *page == index && *raster == quality)
            .map(|(.., gate)| Arc::clone(gate));
        let decodes = Arc::clone(&self.decodes);
        Ok(DecodeJob {
            key: DecodeKey {
                source: RootLocator {
                    path: "benchmark book".into(),
                    stamp: FileStamp {
                        id: None,
                        links: None,
                        size: 1,
                        modified: None,
                        changed: None,
                    },
                },
                member: Some(DecodeMember::ZipSlot(index as u64)),
                provider: "test@1".into(),
                name: format!("page {index}").into(),
                quality,
            },
            guard: gate.clone().map(|gate| gate as Arc<dyn ReadGuard>),
            work: Work {
                device: if gate.is_some() {
                    Device::Serial(9)
                } else {
                    Device::Local(1)
                },
                data: Arc::new(move |_, _| {
                    if let Some(gate) = &gate {
                        gate.pass();
                    }
                    decodes.lock().unwrap().push((index, quality));
                    Ok(DecodeOutput {
                        page: picture(index, size.0, size.1),
                        bytes: kept,
                        display_size: (24.0, 32.0),
                        detail: (quality == Quality::Preview).then_some(HINT),
                    })
                }),
                service: u32::from(quality == Quality::Detail),
                cpu: 1,
                bytes: Bytes {
                    input: 4 * MIB,
                    scratch: bytes.0,
                    output: bytes.1,
                },
            },
        })
    }
}

fn open(app: &mut TestApp, pages: usize, book: SpreadBook) -> TestAppWindow<ReaderView> {
    open_with_limits(app, pages, book, Limits::default())
}

fn open_with_limits(
    app: &mut TestApp,
    pages: usize,
    book: SpreadBook,
    limits: Limits,
) -> TestAppWindow<ReaderView> {
    app.open_window(move |window, cx| {
        ReaderView::with_scheduled_loader(
            "Facing".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            limits,
            move || Ok((pages.try_into().unwrap(), book)),
            window,
            cx,
        )
    })
}

/// Runs the reader and its decode service until `done`.
fn settle(app: &mut TestApp, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "the reader did not settle");
        app.advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
}

fn count(decodes: &Decodes, entry: (usize, Quality)) -> usize {
    decodes
        .lock()
        .unwrap()
        .iter()
        .filter(|&&decode| decode == entry)
        .count()
}

/// How often the reader asked for page detail with `urgency`.
fn asked(jobs: &Jobs, index: usize, urgency: DecodeUrgency) -> usize {
    jobs.lock()
        .unwrap()
        .iter()
        .filter(|&&job| job == (index, Quality::Detail, urgency))
        .count()
}

/// Whether page `index` is on screen with its detail pixels.
fn sharp(window: &mut TestAppWindow<ReaderView>, index: usize) -> bool {
    window.read(|view, cx| {
        view.visible.iter().flatten().any(|page| {
            page.placement.index == index
                && page.model.read(cx).source().pyramid().level(0).width == 48
        })
    })
}

#[test]
fn sequential_spread_turns_decode_each_detail_once_under_the_default_budget() {
    const SPREADS: usize = 12;
    let decodes = Decodes::default();
    let jobs = Jobs::default();
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        SPREADS * 2,
        SpreadBook {
            decodes: Arc::clone(&decodes),
            jobs: Arc::clone(&jobs),
            ..SpreadBook::default()
        },
    );
    window.read(|view, _| assert_eq!(indices(view), [1, 0]));
    for spread in 1..SPREADS {
        window.simulate_keystroke("pagedown");
        let (left, right) = (spread * 2, spread * 2 + 1);
        window.read(|view, _| assert_eq!(indices(view), [right, left]));
        for page in [left, right] {
            assert!(sharp(&mut window, page), "page {page} has no detail");
        }
    }
    // Every turn found the detail its forecast decoded, so none was decoded
    // again after the budget filled and wrapped around three times.
    for page in 0..SPREADS * 2 {
        assert_eq!(
            count(&decodes, (page, Quality::Detail)),
            1,
            "page {page} detail"
        );
    }
    // Past the first spread, each turn's detail came with it: refinement
    // took the pixels the turn carried instead of asking for them again.
    for page in 2..SPREADS * 2 {
        assert_eq!(asked(&jobs, page, DecodeUrgency::Visible), 0, "page {page}");
    }
}

#[test]
fn a_turn_promotes_the_next_spreads_running_detail_instead_of_restarting_it() {
    let gate = Gate::shut();
    let decodes = Decodes::default();
    let jobs = Jobs::default();
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        6,
        SpreadBook {
            decodes: Arc::clone(&decodes),
            jobs: Arc::clone(&jobs),
            gate: Some((2, Quality::Detail, Arc::clone(&gate))),
            ..SpreadBook::default()
        },
    );
    // The forecast decodes the next spread, and page 2's detail is mid-read
    // when the reader turns onto it.
    settle(&mut app, || gate.starts() == 1);
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [3, 2]));
    assert!(sharp(&mut window, 3));
    gate.open();
    settle(&mut app, || sharp(&mut window, 2));
    assert_eq!(gate.starts(), 1, "the turn restarted the detail decode");
    assert_eq!(count(&decodes, (2, Quality::Detail)), 1);
    // Refinement awaited the carried decode rather than asking again.
    for page in [2, 3] {
        assert_eq!(asked(&jobs, page, DecodeUrgency::Visible), 0, "page {page}");
    }
}

#[test]
fn turning_back_carries_only_the_detail_the_reader_prefetched() {
    let jobs = Jobs::default();
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        8,
        SpreadBook {
            jobs: Arc::clone(&jobs),
            ..SpreadBook::default()
        },
    );
    window.simulate_keystrokes("pagedown pagedown");
    window.read(|view, _| assert_eq!(indices(view), [5, 4]));
    // The spread behind was forecast for its previews only. Turning back
    // onto it carries no detail; refinement asks for the detail it shows.
    jobs.lock().unwrap().clear();
    window.simulate_keystroke("pageup");
    window.read(|view, _| assert_eq!(indices(view), [3, 2]));
    for page in [2, 3] {
        assert!(sharp(&mut window, page), "page {page} has no detail");
        assert_eq!(
            asked(&jobs, page, DecodeUrgency::Prefetch),
            0,
            "page {page}"
        );
        assert_eq!(asked(&jobs, page, DecodeUrgency::Visible), 1, "page {page}");
    }
    // Reading on backwards, the spread ahead is the next one again, and a
    // turn onto it carries the detail its forecast asked for.
    settle(&mut app, || {
        [0, 1]
            .iter()
            .all(|&page| asked(&jobs, page, DecodeUrgency::Prefetch) == 1)
    });
    jobs.lock().unwrap().clear();
    window.simulate_keystroke("pageup");
    window.read(|view, _| assert_eq!(indices(view), [1, 0]));
    for page in [0, 1] {
        assert!(sharp(&mut window, page), "page {page} has no detail");
        assert_eq!(
            asked(&jobs, page, DecodeUrgency::Prefetch),
            1,
            "page {page}"
        );
        assert_eq!(asked(&jobs, page, DecodeUrgency::Visible), 0, "page {page}");
    }
}

#[test]
fn a_listing_that_moves_ordinals_forgets_the_detail_it_prefetched() {
    let gate = Gate::shut();
    let decodes = Decodes::default();
    let jobs = Jobs::default();
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        6,
        SpreadBook {
            decodes: Arc::clone(&decodes),
            jobs: Arc::clone(&jobs),
            gate: Some((0, Quality::Preview, Arc::clone(&gate))),
            listing: Some((6.try_into().unwrap(), 2)),
        },
    );
    // The first frame waits on its preview while the forecast decodes the
    // next spread's detail.
    settle(&mut app, || {
        [2, 3]
            .iter()
            .all(|&page| count(&decodes, (page, Quality::Detail)) == 1)
    });
    // The finished listing puts the anchor on what were those pages. Under
    // the new order they are other pages, so nothing is carried onto them.
    gate.open();
    settle(&mut app, || sharp(&mut window, 2) && sharp(&mut window, 3));
    window.read(|view, _| assert_eq!(indices(view), [3, 2]));
    for page in [2, 3] {
        assert_eq!(
            asked(&jobs, page, DecodeUrgency::Prefetch),
            1,
            "page {page}"
        );
        assert_eq!(asked(&jobs, page, DecodeUrgency::Visible), 1, "page {page}");
    }
}

#[test]
fn a_carried_detail_waits_for_every_preview_of_its_frame() {
    let book = SpreadBook::default();
    let previews: Vec<DecodeKey> = [2, 3]
        .iter()
        .map(|&page| {
            book.job(
                page,
                Quality::Preview,
                None,
                DecodeUrgency::Visible,
                Limits::default(),
            )
            .unwrap()
            .key
        })
        .collect();
    let fetch =
        scheduled::carried_detail(&book, Limits::default(), 2, HINT, &previews, Duration::ZERO)
            .unwrap();
    assert_eq!(fetch.job.key.quality, Quality::Detail);
    assert_eq!(fetch.demand.group, Group::VisibleRefinement);
    assert_eq!(fetch.demand.distance, 0);
    assert_eq!(fetch.demand.after, previews);
}

#[test]
fn a_prefetch_retry_keeps_the_distance_it_was_forecast_from() {
    let fetch = scheduled::prefetch_retry(
        &SpreadBook::default(),
        Limits::default(),
        scheduled::Predicted {
            index: 4,
            distance: 3,
        },
        DecodeCredit {
            input: 8 * MIB,
            scratch: None,
        },
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(fetch.demand.group, Group::Imminent);
    assert_eq!(fetch.demand.distance, 3);
}

#[test]
fn carried_detail_arriving_before_refinement_is_held_and_shown() {
    let gate = Gate::shut();
    let decodes = Decodes::default();
    let jobs = Jobs::default();
    let mut app = TestApp::new();
    let mut window = open_with_limits(
        &mut app,
        6,
        SpreadBook {
            decodes: Arc::clone(&decodes),
            jobs: Arc::clone(&jobs),
            gate: Some((4, Quality::Preview, Arc::clone(&gate))),
            ..SpreadBook::default()
        },
        Limits {
            prefetch: 160 * MIB,
            ..Limits::default()
        },
    );
    // Spread 0 prefetches spread 1 ([2, 3]) including detail.
    settle(&mut app, || count(&decodes, (3, Quality::Detail)) == 1);
    // Jumping onto [3, 4] hits page 3's resident detail immediately while
    // page 4's preview blocks at the gate, so accept() holds page 3's lease
    // until refine() runs after page 4 completes.
    window.update(|view, window, cx| {
        assert!(view.queue_navigation(Command::Jump(3, None), window, cx));
    });
    settle(&mut app, || {
        gate.starts() == 1 && asked(&jobs, 3, DecodeUrgency::Prefetch) == 2
    });
    thread::sleep(Duration::from_millis(20));
    window.read(|view, _| assert_eq!(indices(view), [1, 0]));
    gate.open();
    settle(&mut app, || sharp(&mut window, 3) && sharp(&mut window, 4));
    window.read(|view, _| assert_eq!(indices(view), [4, 3]));
    assert_eq!(count(&decodes, (3, Quality::Detail)), 1);
    assert_eq!(asked(&jobs, 3, DecodeUrgency::Visible), 0);
}
