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
use lt_sched::still::{Bytes, Device, Limits, Work};

use super::{
    decode::{DecodeJob, DecodeKey, DecodeOutput, DetailHint},
    tests::{indices, picture},
    *,
};

const MIB: u64 = 1 << 20;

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

#[derive(Default)]
struct SpreadBook {
    decodes: Decodes,
    /// A page whose detail read waits at the gate.
    gate: Option<(usize, Arc<Gate>)>,
}

impl ScheduledBook for SpreadBook {
    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        _: Option<DetailHint>,
        _: DecodeUrgency,
        _: Limits,
    ) -> Result<DecodeJob, String> {
        // A 1024-square preview, and a pyramid of about 30.9 MiB that peaks
        // near 32 MiB while the full decode builds it.
        let (bytes, kept, size) = match quality {
            Quality::Preview => ((24 * MIB, 8 * MIB), 7 * MIB / 2, (24, 32)),
            Quality::Detail => ((26 * MIB, 32 * MIB), 31 * MIB, (48, 64)),
        };
        let gate = self
            .gate
            .as_ref()
            .filter(|(page, _)| *page == index && quality == Quality::Detail)
            .map(|(_, gate)| Arc::clone(gate));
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
                data: Arc::new(move |_| {
                    if let Some(gate) = &gate {
                        gate.pass();
                    }
                    decodes.lock().unwrap().push((index, quality));
                    Ok(DecodeOutput {
                        page: picture(index, size.0, size.1),
                        bytes: kept,
                        display_size: (24.0, 32.0),
                        detail: (quality == Quality::Preview).then_some(DetailHint {
                            input: 4 * MIB,
                            oriented_size: (48, 64),
                            frame_bytes: 24 * MIB,
                            peak_output: 32 * MIB,
                            scratch: 24 * MIB,
                        }),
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
            Limits::default(),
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
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        SPREADS * 2,
        SpreadBook {
            decodes: Arc::clone(&decodes),
            gate: None,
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
}

#[test]
fn a_turn_promotes_the_next_spreads_running_detail_instead_of_restarting_it() {
    let gate = Gate::shut();
    let decodes = Decodes::default();
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        6,
        SpreadBook {
            decodes: Arc::clone(&decodes),
            gate: Some((2, Arc::clone(&gate))),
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
}
