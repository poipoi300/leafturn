//! Lifecycle tests for provisional remembered-page open and settlement in
//! `scheduled::run` and `ReaderView`.

use std::{
    borrow::Cow,
    num::NonZeroUsize,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui_kit::{TestApp, TestAppWindow};
use lt_command::CommandId;
use lt_core::{
    book_setting::{BookSetting, PageMode},
    locator::{DecodeMember, FileStamp, RootLocator},
    page_order::{PageGeneration, PageHandle, PageListing, PageOrder},
    spread::Half,
};
use lt_sched::still::{Bytes, Device, Limits, Work};

use super::{
    decode::{
        DecodeFailure, DecodeJob, DecodeKey, DecodeOutput, DecodeUrgency, DetailHint,
        MOUNT_BLOCKED_NOTICE, Quality, ScheduledBook, SettledListing, Shown, StartPage,
    },
    tests::{indices, picture},
    *,
};

const MIB: u64 = 1 << 20;

const HINT: DetailHint = DetailHint {
    input: 2 * MIB,
    oriented_size: (48, 64),
    frame_bytes: 8 * MIB,
    frame_limit: u64::MAX,
    peak_output: 12 * MIB,
    scratch: 8 * MIB,
    narrowed: None,
};

#[derive(Default)]
struct Gate {
    closed: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn shut() -> Arc<Self> {
        Arc::new(Self {
            closed: Mutex::new(true),
            changed: Condvar::new(),
        })
    }

    fn open(&self) {
        *self.closed.lock().unwrap() = false;
        self.changed.notify_all();
    }

    fn wait(&self, cancelled: &AtomicBool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut closed = self.closed.lock().unwrap();
        while *closed {
            if cancelled.load(Ordering::Acquire) {
                return false;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!("provisional test gate timed out");
            }
            let (guard, _) = self
                .changed
                .wait_timeout(closed, remaining.min(Duration::from_millis(10)))
                .unwrap();
            closed = guard;
        }
        true
    }
}

struct GateGuard(Arc<Gate>);

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.open();
    }
}

struct MockListing {
    order: PageOrder,
    names: Vec<String>,
}

impl MockListing {
    fn shared(count: usize) -> Arc<dyn PageListing> {
        let generation = PageGeneration::fresh();
        let slots: Vec<u32> = (0..count)
            .map(|i| u32::try_from(i).expect("mock count fits u32"))
            .collect();
        let names = (0..count).map(|i| format!("page-{i:04}.png")).collect();
        Arc::new(Self {
            order: PageOrder::new(generation, slots),
            names,
        })
    }
}

impl PageListing for MockListing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        self.order
            .ordinal(handle)
            .and_then(|ordinal| self.names.get(ordinal))
            .map(|name| Cow::Borrowed(name.as_str()))
    }
}

type ShownPages = Arc<Mutex<Vec<(usize, Option<Half>)>>>;

struct ProvisionalBook {
    provisional: bool,
    initial: Option<BookSetting>,
    start: Option<StartPage>,
    gate: Arc<Gate>,
    settlement: Result<Option<SettledListing>, String>,
    provisional_size: (u32, u32),
    with_detail: bool,
    provisional_blocked: bool,
    jobs: Arc<Mutex<Vec<(usize, Quality, DecodeUrgency)>>>,
    shown: ShownPages,
    settle_called: Arc<AtomicBool>,
    settle_cancelled: Arc<AtomicBool>,
    listing: Option<Arc<dyn PageListing>>,
}

impl ProvisionalBook {
    fn new(gate: Arc<Gate>, settlement: Result<Option<SettledListing>, String>) -> Self {
        Self {
            provisional: true,
            initial: None,
            start: Some(StartPage {
                index: 0,
                half: None,
            }),
            gate,
            settlement,
            provisional_size: (24, 32),
            with_detail: true,
            provisional_blocked: false,
            jobs: Arc::new(Mutex::new(Vec::new())),
            shown: Arc::new(Mutex::new(Vec::new())),
            settle_called: Arc::new(AtomicBool::new(false)),
            settle_cancelled: Arc::new(AtomicBool::new(false)),
            listing: None,
        }
    }
}

impl ScheduledBook for ProvisionalBook {
    fn initial_settings(&mut self) -> Option<BookSetting> {
        self.initial.take()
    }

    fn start(&self) -> Option<StartPage> {
        self.start
    }

    fn is_provisional(&self) -> bool {
        self.provisional
    }

    fn shown(&mut self, shown: Shown<'_>) {
        if self.provisional {
            return;
        }
        self.shown.lock().unwrap().push((shown.index, shown.half));
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        if self.provisional {
            None
        } else {
            self.listing.clone()
        }
    }

    fn sort(&mut self, _: PageSortMode, anchor: usize) -> Option<usize> {
        Some(anchor)
    }

    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn settle_listing(
        &mut self,
        _: usize,
        _: &BookSetting,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Option<SettledListing>, String> {
        self.settle_called.store(true, Ordering::SeqCst);
        if !self.gate.wait(cancelled) {
            self.settle_cancelled.store(true, Ordering::SeqCst);
            return Err("listing cancelled".into());
        }
        let outcome = self.settlement.clone()?;
        if let Some(settled) = outcome {
            self.provisional = false;
            self.listing = Some(MockListing::shared(settled.count.get()));
        }
        Ok(outcome)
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
        let blocked = self.provisional && self.provisional_blocked;
        let size = if self.provisional || index == 750 {
            self.provisional_size
        } else {
            (24, 32)
        };
        let display_size = (f64::from(size.0), f64::from(size.1));
        let (w, h) = match quality {
            Quality::Preview => size,
            Quality::Detail => (48, 64),
            Quality::Scaled(_) => return Err("the fixture has no SVG pages".into()),
        };
        let member = if self.provisional {
            DecodeMember::Provider {
                provider: "zip@1".into(),
                occurrence: lt_core::locator::PageSelector::Member {
                    raw_name: Arc::from(&b"page-0750.png"[..]),
                    duplicate: 0,
                },
            }
        } else {
            DecodeMember::ZipSlot(index as u64)
        };
        let with_detail = self.with_detail;
        Ok(DecodeJob {
            key: DecodeKey {
                source: RootLocator {
                    path: "provisional.cbz".into(),
                    stamp: FileStamp {
                        id: None,
                        links: None,
                        size: 1,
                        modified: None,
                        changed: None,
                    },
                },
                member: Some(member),
                provider: "test@1".into(),
                name: if self.provisional {
                    "page-0750.png".into()
                } else {
                    format!("page-{index:04}.png").into()
                },
                quality,
            },
            guard: None,
            work: Work {
                device: Device::Local(1),
                data: Arc::new(move |_, _| {
                    if blocked {
                        return Err(DecodeFailure::Blocked);
                    }
                    Ok(DecodeOutput {
                        page: picture(index, w, h),
                        bytes: MIB,
                        display_size,
                        detail: (with_detail && quality == Quality::Preview).then_some(HINT),
                    })
                }),
                service: u32::from(quality == Quality::Detail),
                cpu: 1,
                bytes: Bytes {
                    input: MIB,
                    scratch: 4 * MIB,
                    output: 2 * MIB,
                },
            },
        })
    }
}

fn open_book(
    app: &mut TestApp,
    options: ReaderOptions,
    book: ProvisionalBook,
) -> TestAppWindow<ReaderView> {
    app.open_window(move |window, cx| {
        ReaderView::with_scheduled_loader(
            "Provisional".into(),
            options,
            Limits::default(),
            move || Ok((NonZeroUsize::MIN, book)),
            window,
            cx,
        )
    })
}

fn wait_until(app: &mut TestApp, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(
            Instant::now() < deadline,
            "reader did not reach expected state"
        );
        app.advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn same_page_settlement_reuses_preview_preserves_zoom_and_schedules_prefetch() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let mut book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 1000.try_into().unwrap(),
            index: 750,
            half: None,
            reset_half: false,
            same_page: true,
        })),
    );
    // Keep preview-only so detail refinement does not immediately replace the
    // retained preview PageModel before we verify its EntityId survived.
    book.with_detail = false;
    let jobs = Arc::clone(&book.jobs);
    let shown = Arc::clone(&book.shown);
    let mut app = TestApp::new();
    let mut window = open_book(&mut app, ReaderOptions::default(), book);

    // Provisional frame arrives while settle_listing is still blocked on gate.
    wait_until(&mut app, || {
        window.read(|view, _| view.frame.is_some() && !view.visible.is_empty())
    });
    let provisional_model_id = window.read(|view, _| {
        assert!(view.provisional);
        assert_eq!(view.progress, "…");
        assert!(view.slider_position().is_none());
        assert!(view.can_turn(Turn::Next, TurnUnit::Frame));
        assert!(shown.lock().unwrap().is_empty());
        view.visible[0].as_ref().unwrap().model.entity_id()
    });

    // LastPage is ignored while provisional so it cannot jump to index 0.
    let last_page = CommandId::LastPage.spec().invocation(None).unwrap();
    window.update(|view, window, cx| {
        assert!(!view.dispatch_registered(last_page, window, cx));
        // Rotate while provisional and verify same-page settlement preserves it.
        view.transforms
            .manual
            .rotate_quarter(90.0, lt_core::geom::Point::new(0.0, 0.0));
    });
    let angle_before = window.read(|view, _| view.transforms.manual.angle());
    assert!((angle_before - 90.0).abs() < 1e-6, "{angle_before}");
    let revision_before = window.read(|view, _| view.frame_revision);

    // Release settlement.
    gate.open();
    wait_until(&mut app, || {
        window.read(|view, _| !view.provisional && view.progress == "751/1000")
    });
    wait_until(&mut app, || {
        jobs.lock()
            .unwrap()
            .iter()
            .any(|&(idx, q, u)| idx == 751 && q == Quality::Preview && u == DecodeUrgency::Prefetch)
    });

    window.read(|view, _| {
        assert_eq!(indices(view), [750]);
        assert_eq!(view.frame_revision, revision_before);
        assert_eq!(
            view.visible[0].as_ref().unwrap().model.entity_id(),
            provisional_model_id
        );
        assert!((view.transforms.manual.angle() - angle_before).abs() < 1e-6);
        assert!(view.slider_position().is_some_and(|(_, idx)| idx == 750));
    });
    assert_eq!(*shown.lock().unwrap(), vec![(750, None)]);
    // Page 750 was never re-requested as a visible preview after settlement.
    let visible_previews_750 = jobs
        .lock()
        .unwrap()
        .iter()
        .filter(|&&(idx, q, u)| {
            idx == 750 && q == Quality::Preview && matches!(u, DecodeUrgency::Visible)
        })
        .count();
    assert_eq!(visible_previews_750, 0);
}

#[test]
fn settling_to_ordinal_zero_still_reports_shown() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 500.try_into().unwrap(),
            index: 0,
            half: None,
            reset_half: false,
            same_page: true,
        })),
    );
    let shown = Arc::clone(&book.shown);
    let mut app = TestApp::new();
    let window = open_book(&mut app, ReaderOptions::default(), book);

    wait_until(&mut app, || window.read(|view, _| view.frame.is_some()));
    assert!(shown.lock().unwrap().is_empty());

    gate.open();
    wait_until(&mut app, || {
        window.read(|view, _| !view.provisional && view.progress == "1/500")
    });
    assert_eq!(*shown.lock().unwrap(), vec![(0, None)]);
}

#[test]
fn two_page_same_page_settlement_fetches_only_the_partner_page() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 1000.try_into().unwrap(),
            index: 750,
            half: None,
            reset_half: false,
            same_page: true,
        })),
    );
    let jobs = Arc::clone(&book.jobs);
    let mut app = TestApp::new();
    let window = open_book(
        &mut app,
        ReaderOptions {
            book: BookSetting {
                page_mode: PageMode::WidePage,
                ..BookSetting::default()
            },
            ..ReaderOptions::default()
        },
        book,
    );

    wait_until(&mut app, || {
        window.read(|view, _| view.frame.is_some() && view.provisional)
    });
    gate.open();
    wait_until(&mut app, || {
        window.read(|view, _| !view.provisional && indices(view) == [751, 750])
    });

    // Resumed page 750 was reused; only partner 751 was requested as visible preview.
    let visible_previews: Vec<usize> = jobs
        .lock()
        .unwrap()
        .iter()
        .filter(|&&(_, q, u)| q == Quality::Preview && matches!(u, DecodeUrgency::Visible))
        .map(|&(idx, ..)| idx)
        .collect();
    assert_eq!(visible_previews, vec![0, 751]);
}

#[test]
fn divided_wide_page_survives_settlement_and_subsequent_turn_does_not_deadlock() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let mut book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 1000.try_into().unwrap(),
            index: 750,
            half: Some(Half::Right),
            reset_half: false,
            same_page: true,
        })),
    );
    book.start = Some(StartPage {
        index: 0,
        half: Some(Half::Right),
    });
    book.provisional_size = (64, 32);
    let shown = Arc::clone(&book.shown);
    let mut app = TestApp::new();
    let mut window = open_book(
        &mut app,
        ReaderOptions {
            book: BookSetting {
                divide_page: true,
                read_order: lt_core::book_setting::ReadOrder::RightToLeft,
                ..BookSetting::default()
            },
            ..ReaderOptions::default()
        },
        book,
    );

    wait_until(&mut app, || window.read(|view, _| view.provisional));
    gate.open();
    wait_until(&mut app, || {
        window.read(|view, _| !view.provisional && view.progress == "751/1000")
    });
    assert_eq!(*shown.lock().unwrap(), vec![(750, Some(Half::Right))]);

    // Turning next advances cleanly without deadlocking can_navigate.
    window.simulate_keystroke("pagedown");
    wait_until(&mut app, || {
        window.read(|view, _| {
            view.visible
                .iter()
                .flatten()
                .any(|p| p.placement.index == 750 && p.placement.portion == PagePortion::Left)
        })
    });
}

#[test]
fn continuous_strip_mode_settles_on_resumed_page_not_zero() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let mut book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 1000.try_into().unwrap(),
            index: 750,
            half: None,
            reset_half: false,
            same_page: true,
        })),
    );
    book.start = Some(StartPage {
        index: 0,
        half: Some(Half::Left),
    });
    book.provisional_size = (64, 32);
    let mut app = TestApp::new();
    let mut window = open_book(
        &mut app,
        ReaderOptions {
            book: BookSetting {
                divide_page: true,
                ..BookSetting::default()
            },
            strip: lt_settings::native::StripSettings {
                is_panorama: true,
                ..lt_settings::native::StripSettings::default()
            },
            ..ReaderOptions::default()
        },
        book,
    );

    wait_until(&mut app, || {
        window.read(|view, _| view.provisional && view.frame_drawable)
    });
    window.read(|view, cx| {
        let page = view.visible[0].as_ref().unwrap();
        assert!((view.page_geometry(page, true, cx).source.width() - 64.0).abs() < 0.001);
    });
    window.update(|view, _, _| view.record_atlas());
    window.draw();
    assert!(window.update(|view, _, _| {
        view.take_atlas_report()
            .frames
            .iter()
            .any(|frame| frame.draws > 0)
    }));
    gate.open();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !window.read(|view, _| {
        !view.provisional && view.strip_active_page() == 750 && view.strip_resident_count() > 0
    }) {
        if Instant::now() >= deadline {
            window.read(|view, _| {
                panic!(
                    "strip did not settle: provisional={} active={} resident={} status={:?} strip_enabled={} frame={:?}",
                    view.provisional,
                    view.strip_active_page(),
                    view.strip_resident_count(),
                    view.status_message(),
                    view.strip.enabled,
                    view.frame,
                );
            });
        }
        app.advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn strip_toggle_keeps_the_preview_and_queues_a_turn_until_settlement() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 1000.try_into().unwrap(),
            index: 750,
            half: None,
            reset_half: false,
            same_page: true,
        })),
    );
    let mut app = TestApp::new();
    let mut window = open_book(&mut app, ReaderOptions::default(), book);
    wait_until(&mut app, || {
        window.read(|view, _| view.provisional && view.frame_drawable)
    });

    let toggle = CommandId::ToggleStripMode.spec().invocation(None).unwrap();
    let next = CommandId::NextPage.spec().invocation(None).unwrap();
    window.update(|view, window, cx| {
        assert!(view.dispatch_strip(toggle, window, cx));
        assert!(view.visible.iter().any(Option::is_some));
        assert!(view.dispatch_turn(next, window, cx));
        assert!(view.notice.is_none());
    });
    gate.open();
    wait_until(&mut app, || {
        window.read(|view, _| {
            !view.provisional && view.strip_active_page() == 751 && view.strip_resident_count() > 0
        })
    });
}

#[test]
fn queued_turn_while_provisional_advances_after_settlement_without_false_edge() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 1000.try_into().unwrap(),
            index: 750,
            half: None,
            reset_half: false,
            same_page: true,
        })),
    );
    let mut app = TestApp::new();
    let mut window = open_book(&mut app, ReaderOptions::default(), book);

    wait_until(&mut app, || window.read(|view, _| view.provisional));
    window.simulate_keystroke("pagedown");
    window.read(|view, _| {
        assert!(
            view.notice.is_none(),
            "provisional turn must not toast end-of-book"
        );
    });

    gate.open();
    wait_until(&mut app, || {
        window.read(|view, _| !view.provisional && indices(view) == [751])
    });
}

#[test]
fn blocked_provisional_preview_preserves_mount_notice_and_skips_settle() {
    let gate = Gate::shut();
    gate.open();
    let mut book = ProvisionalBook::new(
        Arc::clone(&gate),
        Err("raw error that must not overwrite mount notice".into()),
    );
    book.provisional_blocked = true;
    let settle_called = Arc::clone(&book.settle_called);
    let mut app = TestApp::new();
    let window = open_book(&mut app, ReaderOptions::default(), book);

    wait_until(&mut app, || {
        window.read(|view, _| {
            view.status_message()
                .is_some_and(|msg| msg.contains(MOUNT_BLOCKED_NOTICE))
        })
    });
    assert!(!settle_called.load(Ordering::SeqCst));
}

#[test]
fn settlement_error_surfaces_message_cleanly() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let book = ProvisionalBook::new(Arc::clone(&gate), Err("listing failed".into()));
    let mut app = TestApp::new();
    let window = open_book(&mut app, ReaderOptions::default(), book);

    wait_until(&mut app, || window.read(|view, _| view.provisional));
    gate.open();
    wait_until(&mut app, || {
        window.read(|view, _| view.status_message() == Some("listing failed"))
    });
}

#[test]
fn closing_window_while_settle_listing_is_blocked_exits_cleanly() {
    let gate = Gate::shut();
    let _release = GateGuard(Arc::clone(&gate));
    let book = ProvisionalBook::new(
        Arc::clone(&gate),
        Ok(Some(SettledListing {
            count: 1000.try_into().unwrap(),
            index: 750,
            half: None,
            reset_half: false,
            same_page: true,
        })),
    );
    let shown = Arc::clone(&book.shown);
    let settle_called = Arc::clone(&book.settle_called);
    let settle_cancelled = Arc::clone(&book.settle_cancelled);
    let mut app = TestApp::new();
    let mut window = open_book(&mut app, ReaderOptions::default(), book);

    wait_until(&mut app, || {
        window.read(|view, _| view.provisional) && settle_called.load(Ordering::SeqCst)
    });
    window.update(|_, window, _| window.remove_window());
    wait_until(&mut app, || settle_cancelled.load(Ordering::SeqCst));
    assert!(
        shown.lock().unwrap().is_empty(),
        "closing before settlement must not report provisional index 0"
    );
}
