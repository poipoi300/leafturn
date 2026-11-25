use std::{
    borrow::Cow,
    collections::HashSet,
    sync::{Arc, Mutex},
};

use gpui_kit::{
    Bounds, Element as _, IntoElement, KeyDownEvent, Keystroke, Pixels, Point, TestApp,
    TestAppWindow, WindowBounds, WindowOptions, point, size,
};
use lt_core::{
    book_setting::{BookSetting, PageMode, PageSortMode, ReadOrder},
    locator::{DecodeMember, FileStamp, RootLocator},
    page_order::{PageGeneration, PageHandle, PageListing, PageOrder},
};
use lt_raster::{image::Bgra8Image, thumbnail::ThumbnailPolicy};
use lt_sched::still::{Bytes, Device, Work};
use lt_theme::BackgroundMode;

use super::*;
use crate::reader::{
    DecodeFailure, DecodeJob, DecodeKey, DecodeUrgency, DetailHint, Quality, ReaderOptions,
    ScheduledBook, ThumbnailJob, ThumbnailKey, ThumbnailSource,
    decode::DecodeCredit,
    tests::{ScheduledTestBook, indices},
    thumbnails::Want,
};

/// File names that repeat: every page in a chapter folder is `page.png`.
fn name(slot: usize) -> String {
    if slot.is_multiple_of(2) {
        "page.png".into()
    } else {
        format!("p{slot:03}.png")
    }
}

#[derive(Clone)]
struct NamedListing {
    generation: PageGeneration,
    order: PageOrder,
}

impl PageListing for NamedListing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        self.generation.slot(handle).map(|slot| name(slot).into())
    }
}

/// What the thumbnail source was asked for and what its jobs made.
#[derive(Default)]
struct Log {
    /// Every job built, by entry slot.
    asked: Vec<usize>,
    /// Every job whose work ran, by entry slot.
    made: Vec<usize>,
}

/// Page 6's first attempt reports that it needs more input credit, and page
/// 8 always does, so it fails once its retries are spent.
const NEEDS_CREDIT: usize = 5;
const ALWAYS_SHORT: usize = 7;

/// Thumbnails for the test book: each one's width names its entry slot, and
/// the listed slots fail.
struct TestThumbnails {
    generation: PageGeneration,
    failing: HashSet<usize>,
    log: Arc<Mutex<Log>>,
}

impl ThumbnailSource for TestThumbnails {
    fn job(
        &self,
        page: PageHandle,
        policy: ThumbnailPolicy,
        credit: Option<DecodeCredit>,
        _: lt_sched::still::Limits,
    ) -> Result<ThumbnailJob, String> {
        let slot = self
            .generation
            .slot(page)
            .ok_or("the page is from another listing")?;
        self.log.lock().unwrap().asked.push(slot);
        let log = Arc::clone(&self.log);
        let fails = self.failing.contains(&slot);
        let input = credit.map_or(1, |credit| credit.input);
        let short = slot == ALWAYS_SHORT || (slot == NEEDS_CREDIT && input < 64);
        let width = u32::try_from(slot % 200).unwrap() + 1;
        Ok(ThumbnailJob {
            guard: None,
            key: ThumbnailKey {
                page: DecodeKey {
                    source: RootLocator {
                        path: "filmstrip book".into(),
                        stamp: FileStamp {
                            id: None,
                            links: None,
                            size: 1,
                            modified: None,
                            changed: None,
                        },
                    },
                    member: Some(DecodeMember::ZipSlot(slot as u64)),
                    provider: "test@1".into(),
                    name: name(slot).into(),
                    quality: Quality::Preview,
                },
                generation: policy.generation(),
            },
            work: Work {
                data: Arc::new(move |_| {
                    log.lock().unwrap().made.push(slot);
                    if fails {
                        return Err(DecodeFailure::Page("damaged member".into()));
                    }
                    if short {
                        return Err(DecodeFailure::Credit {
                            bytes: DecodeCredit {
                                input: input * 64,
                                scratch: None,
                            },
                            error: "more input credit required".into(),
                        });
                    }
                    Ok(Bgra8Image::from_raw(
                        width,
                        2,
                        vec![0x80; width as usize * 2 * 4],
                    ))
                }),
                device: Device::Local(0),
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input,
                    scratch: 1,
                    output: policy.max_output_bytes(),
                },
            },
        })
    }
}

/// A sortable book with a listing and thumbnails. FileName order reverses
/// the entry order, and a sort hands out a new thumbnail source.
struct StripBook {
    listing: NamedListing,
    pages: ScheduledTestBook,
    failing: HashSet<usize>,
    log: Arc<Mutex<Log>>,
}

impl ScheduledBook for StripBook {
    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.listing.clone()))
    }

    fn thumbnails(&self) -> Option<Arc<dyn ThumbnailSource>> {
        Some(Arc::new(TestThumbnails {
            generation: self.listing.generation,
            failing: self.failing.clone(),
            log: Arc::clone(&self.log),
        }))
    }

    fn sort(&mut self, mode: PageSortMode, anchor: usize) -> Option<usize> {
        let order = &mut self.listing.order;
        let selected = order.request(anchor)?.handle();
        order.reorder(|left, right| match mode {
            PageSortMode::FileName => right.cmp(left),
            _ => left.cmp(right),
        });
        order.ordinal(selected)
    }

    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        hint: Option<DetailHint>,
        urgency: DecodeUrgency,
        limits: lt_sched::still::Limits,
    ) -> Result<DecodeJob, String> {
        let request = self.listing.order.request(index).unwrap();
        let slot = self.listing.generation.slot(request.handle()).unwrap();
        self.pages.job(slot, quality, hint, urgency, limits)
    }
}

struct Opened {
    window: TestAppWindow<ReaderView>,
    log: Arc<Mutex<Log>>,
    generation: PageGeneration,
}

fn open(app: &mut TestApp, pages: u32, order: ReadOrder, failing: &[usize]) -> Opened {
    let log = Arc::new(Mutex::new(Log::default()));
    let generation = PageGeneration::fresh();
    let book = StripBook {
        listing: NamedListing {
            generation,
            order: PageOrder::new(generation, (0..pages).collect()),
        },
        pages: ScheduledTestBook::default(),
        failing: failing.iter().copied().collect(),
        log: Arc::clone(&log),
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(900.0), px(600.0)),
        ))),
        ..WindowOptions::default()
    };
    let mut window = app.open_window_with_options(options, |window, cx| {
        ReaderView::with_scheduled_loader(
            "Filmstrip".into(),
            ReaderOptions {
                book: BookSetting {
                    read_order: order,
                    page_mode: PageMode::SinglePage,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            lt_sched::still::Limits::default(),
            move || Ok((usize::try_from(pages).unwrap().try_into().unwrap(), book)),
            window,
            cx,
        )
    });
    settle(&mut window);
    Opened {
        window,
        log,
        generation,
    }
}

fn toggle_invocation(id: CommandId, mode: ToggleMode) -> Invocation {
    id.spec()
        .invocation(Some(Argument::Toggle(mode)))
        .expect("filmstrip commands accept a toggle")
}

/// Draws, lets the requests the frame made be answered, and draws again.
fn settle(window: &mut TestAppWindow<ReaderView>) {
    window.draw();
    window.update(|_, _, _| {});
    window.draw();
}

fn show_strip(window: &mut TestAppWindow<ReaderView>) {
    window.update(|view, window, cx| {
        let command = toggle_invocation(CommandId::ToggleFilmstrip, ToggleMode::On);
        assert!(view.dispatch_registered(command, window, cx));
    });
    settle(window);
}

/// The ordinals of the cells the strip builds, left to right on screen.
fn built(view: &ReaderView) -> Vec<usize> {
    let layout = view
        .filmstrip_layout
        .as_ref()
        .expect("the strip is laid out");
    let mut cells: Vec<_> = layout
        .cells
        .iter()
        .map(|&(index, _, _)| (layout.strip.slot(index), index))
        .collect();
    cells.sort_unstable();
    cells.into_iter().map(|(_, index)| index).collect()
}

/// The ordinals whose cells meet the viewport.
fn on_screen(view: &ReaderView) -> Vec<usize> {
    let layout = view.filmstrip_layout.as_ref().unwrap();
    layout
        .cells
        .iter()
        .filter(|&&(_, _, distance)| distance == 0)
        .map(|&(index, _, _)| index)
        .collect()
}

/// Where a cell's left edge is in the viewport.
fn left(view: &ReaderView, index: usize) -> f32 {
    let layout = view.filmstrip_layout.as_ref().unwrap();
    layout.strip.slot(index) as f32 * layout.strip.pitch - layout.offset
}

fn handle(view: &ReaderView, index: usize) -> PageHandle {
    let listing = view.page_list.listing.as_ref().unwrap();
    listing.order().request(index).unwrap().handle()
}

fn entry_slot(generation: PageGeneration, view: &ReaderView) -> Vec<usize> {
    let mut slots: Vec<_> = view
        .thumbnails
        .entries
        .keys()
        .map(|page| generation.slot(*page).unwrap())
        .collect();
    slots.sort_unstable();
    slots
}

/// What assistive technology reads from a cell or the preview.
fn accessible(element: impl IntoElement) -> (Option<Role>, String) {
    let element = element.into_element();
    let mut node = Default::default();
    element.write_a11y_info(&mut node);
    (
        element.a11y_role(),
        node.label().unwrap_or_default().to_owned(),
    )
}

fn cell_label(window: &mut TestAppWindow<ReaderView>, index: usize) -> (Option<Role>, String) {
    window.update(|view, _, cx| {
        let listing = view.page_list.listing.clone().unwrap();
        let request = listing.order().request(index).unwrap();
        let colors = FilmstripColors::new(&view.appearance.theme);
        let cell = Cell {
            index,
            count: listing.order().len(),
            request,
            name: listing.label(request.handle()).unwrap().into_owned(),
            left: 0.0,
            selected: false,
            shown: false,
            cursor: false,
        };
        accessible(view.filmstrip_cell(cell, view.appearance.foreground(), colors, cx))
    })
}

fn key(window: &mut TestAppWindow<ReaderView>, name: &'static str) {
    window.update(|view, window, cx| {
        let event = KeyDownEvent {
            keystroke: Keystroke::parse(name).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        view.filmstrip_key(&event, window, cx);
    });
    settle(window);
}

/// A point inside the strip's viewport.
fn over_strip(window: &mut TestAppWindow<ReaderView>) -> Point<Pixels> {
    window.update(|view, window, _| {
        let height = f32::from(window.viewport_size().height);
        let bottom = view.page_slider.height() + view.filmstrip.cells.bar_height() / 2.0;
        point(px(200.0), px(height - bottom))
    })
}

#[test]
fn filmstrip_requests_visible_thumbnails_and_keeps_selection_in_reading_order() {
    // The strip's arithmetic in both directions.
    let count = NonZeroUsize::new(10).unwrap();
    let ltr = Strip::new(count, 100.0, false);
    let rtl = Strip::new(count, 100.0, true);
    assert_eq!((ltr.slot(0), ltr.slot(9), ltr.slot(99)), (0, 9, 9));
    assert_eq!((rtl.slot(0), rtl.slot(9)), (9, 0));
    assert_eq!(ltr.visible(0.0, 250.0), 0..3);
    assert_eq!(ltr.visible(150.0, 100.0), 1..3);
    assert_eq!(ltr.visible(950.0, 300.0), 9..10);
    assert_eq!(ltr.visible(0.0, 0.0), 0..0);
    assert_eq!(ltr.built(150.0, 100.0), 0..4);
    assert_eq!(ltr.built(950.0, 300.0), 8..10);
    assert_eq!(ltr.built(0.0, 0.0), 0..0, "no cell is built off screen");
    assert_eq!(ltr.clamp(-5.0, 300.0), 0.0);
    assert_eq!(ltr.clamp(5000.0, 300.0), 700.0);
    assert_eq!(ltr.clamp(f32::NAN, 300.0), 0.0);
    assert_eq!(ltr.clamp(10.0, 2000.0), 0.0);
    // A reveal moves only as far as the cell needs.
    assert_eq!(ltr.reveal(0.0, 300.0, 1), 0.0);
    assert_eq!(ltr.reveal(0.0, 300.0, 5), 298.0);
    assert_eq!(ltr.reveal(500.0, 300.0, 2), 200.0);
    assert_eq!(rtl.reveal(0.0, 300.0, 0), 698.0);
    // Right on screen is forward in a left-to-right book, back in the other.
    assert_eq!((ltr.step(4, 1), ltr.step(4, -1), ltr.step(9, 1)), (5, 3, 9));
    assert_eq!((rtl.step(4, 1), rtl.step(4, -1), rtl.step(0, 1)), (3, 5, 0));

    let mut app = TestApp::new();
    let Opened {
        mut window,
        log,
        generation,
    } = open(&mut app, 400, ReadOrder::LeftToRight, &[2]);
    // NeeView 46.3 hides the strip: no thumbnail is asked for.
    window.read(|view, _| {
        assert!(!view.filmstrip.visible);
        assert!(view.filmstrip_layout.is_none());
        assert_eq!(view.filmstrip.docked_height(), 0.0);
    });
    assert!(log.lock().unwrap().asked.is_empty());

    show_strip(&mut window);
    let first = window.read(|view, _| {
        assert!(view.window_state().filmstrip_visible);
        built(view)
    });
    // A handful of cells for a 400-page book: the viewport's and one beyond.
    assert!(first.len() < 12, "{first:?}");
    assert_eq!(first, (0..first.len()).collect::<Vec<_>>());
    {
        let log = log.lock().unwrap();
        let asked: HashSet<_> = log.asked.iter().copied().collect();
        assert_eq!(asked, first.iter().copied().collect());
        let made: HashSet<_> = log.made.iter().copied().collect();
        assert_eq!(made, asked);
    }
    window.read(|view, _| {
        // Left to right: the first page is at the left end, and each page
        // follows to its right.
        assert_eq!(left(view, 0), 0.0);
        assert!(left(view, 1) > left(view, 0));
        assert_eq!(view.filmstrip.selected, 0);
        for index in &first {
            let entry = view.thumbnails.get(handle(view, *index)).unwrap();
            // A damaged page, and one still short of credit after its retry.
            if *index == 2 || *index == ALWAYS_SHORT {
                assert!(matches!(entry, Thumbnail::Failed { .. }));
            } else {
                // Each occurrence has its own pixels, even where names repeat.
                let image = entry.image().expect("the thumbnail arrived");
                assert_eq!(image.size(0).width.0, i32::try_from(index + 1).unwrap());
            }
        }
        assert_eq!(entry_slot(generation, view), first.to_vec());
    });
    {
        // A page that asks for more credit is asked for once more with it.
        let log = log.lock().unwrap();
        let count = |list: &[usize], slot| list.iter().filter(|made| **made == slot).count();
        for (slot, attempts) in [(NEEDS_CREDIT, 2), (ALWAYS_SHORT, 3)] {
            assert_eq!(count(&log.asked, slot), attempts, "{slot}");
            assert_eq!(count(&log.made, slot), attempts, "{slot}");
        }
        assert_eq!(count(&log.asked, 1), 1);
    }
    // Cells are labelled with the name, the page and the count; the failed one
    // says so, and repeated names stay apart by page number.
    assert_eq!(
        cell_label(&mut window, 0),
        (
            Some(Role::ListBoxOption),
            "page.png, page 1 of 400".to_owned()
        )
    );
    assert_eq!(
        cell_label(&mut window, 2).1,
        "page.png, page 3 of 400, no thumbnail"
    );
    assert_eq!(cell_label(&mut window, 1).1, "p001.png, page 2 of 400");

    // Scrolling the strip builds and asks for the cells it reaches, and
    // drops the ones it left.
    let at = over_strip(&mut window);
    window.simulate_scroll(at, point(px(0.0), px(-2000.0)));
    settle(&mut window);
    let scrolled = window.read(|view, _| {
        let cells = built(view);
        assert!(cells[0] > 10, "{cells:?}");
        assert_eq!(entry_slot(generation, view), cells.to_vec());
        // The page on screen is not where the strip went.
        assert_eq!(indices(view), [0]);
        cells
    });
    assert!(
        scrolled
            .iter()
            .all(|index| log.lock().unwrap().made.contains(index))
    );

    // A far scroll, then a jump before any of its thumbnails is made: the
    // far requests are withdrawn and none of them reaches the strip.
    let far = window.update(|view, window, cx| {
        view.filmstrip.offset = 30_000.0;
        let wanted = view.thumbnail_demand(900.0, window);
        view.thumbnails.sync(&wanted, window, cx);
        let far = built(view);
        assert!(far[0] > 200, "{far:?}");
        view.scrub_to(150, window, cx);
        view.filmstrip.reveal = Some(150);
        let wanted = view.thumbnail_demand(900.0, window);
        view.thumbnails.sync(&wanted, window, cx);
        far
    });
    settle(&mut window);
    {
        let log = log.lock().unwrap();
        for slot in &far {
            assert!(log.asked.contains(slot));
            assert!(!log.made.contains(slot), "{slot} was made after it left");
        }
    }
    window.read(|view, _| {
        assert_eq!(indices(view), [150]);
        assert_eq!(view.filmstrip.selected, 150);
        // The page the reader settled on is in view.
        assert!(on_screen(view).contains(&150), "{:?}", on_screen(view));
        assert_eq!(entry_slot(generation, view), built(view));
        for index in built(view) {
            assert!(
                view.thumbnails
                    .get(handle(view, index))
                    .unwrap()
                    .image()
                    .is_some()
            );
        }
    });
    // A reply for a request the entry no longer holds is dropped.
    window.update(|view, _, cx| {
        let page = handle(view, 150);
        let stale = view.thumbnails.get(page).unwrap().key().unwrap().clone();
        let mut other = stale.clone();
        other.generation += 1;
        view.thumbnails.entries.insert(
            page,
            Thumbnail::Pending {
                key: stale.clone(),
                retries: 0,
                _reply: gpui_kit::Task::ready(()),
            },
        );
        view.thumbnails.arrive(
            Want { page, distance: 0 },
            &other,
            Some(Err(DecodeFailure::Page("late".into()))),
            cx,
        );
        assert!(matches!(
            view.thumbnails.get(page),
            Some(Thumbnail::Pending { .. })
        ));
        // A request that ends without a reply fails rather than waiting.
        view.thumbnails
            .arrive(Want { page, distance: 0 }, &stale, None, cx);
        assert!(matches!(
            view.thumbnails.get(page),
            Some(Thumbnail::Failed { .. })
        ));
        // And a reply for an occurrence the strip has left never comes back.
        view.thumbnails.entries.remove(&page);
        view.thumbnails.arrive(
            Want { page, distance: 0 },
            &stale,
            Some(Err(DecodeFailure::Page("late".into()))),
            cx,
        );
        assert!(view.thumbnails.get(page).is_none());
    });
    settle(&mut window);

    // A sort keeps the thumbnails of the occurrences still in view and keeps
    // the same occurrence selected at its new ordinal.
    let kept = window.read(|view, _| {
        let page = handle(view, 151);
        (
            page,
            Arc::clone(view.thumbnails.get(page).unwrap().image().unwrap()),
        )
    });
    window.update(|view, window, cx| {
        let sort = CommandId::SortPagesByName.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(sort, window, cx));
    });
    settle(&mut window);
    window.read(|view, _| {
        assert_eq!(view.filmstrip.selected, 400 - 1 - 150);
        assert_eq!(generation.slot(handle(view, 400 - 1 - 150)), Some(150));
        assert!(on_screen(view).contains(&(400 - 1 - 150)));
        let image = view.thumbnails.get(kept.0).unwrap().image().unwrap();
        assert!(Arc::ptr_eq(image, &kept.1));
    });

    // Another book's thumbnails replace every entry of this one, and a
    // window switching books releases them all.
    window.update(|view, window, _| {
        let other = Arc::new(TestThumbnails {
            generation: PageGeneration::fresh(),
            failing: HashSet::new(),
            log: Arc::default(),
        });
        assert!(!view.thumbnails.entries.is_empty());
        view.thumbnails.follow(Some(other), window);
        assert!(view.thumbnails.entries.is_empty());
    });
    settle(&mut window);
    window.update(|view, window, cx| {
        // The other book's source refuses this listing's pages.
        assert!(
            view.thumbnails
                .entries
                .values()
                .all(|entry| matches!(entry, Thumbnail::Failed { key: None }))
        );
        assert!(!view.thumbnails.entries.is_empty());
        view.release_book(window, cx);
        assert!(view.thumbnails.entries.is_empty());
    });

    // Right to left: the first page is at the right end, the strip opens
    // there, and Left steps forward through the book.
    let Opened {
        window: mut rtl,
        log: rtl_log,
        ..
    } = open(&mut app, 400, ReadOrder::RightToLeft, &[]);
    show_strip(&mut rtl);
    rtl.read(|view, _| {
        let cells = built(view);
        assert_eq!(cells.last(), Some(&0), "{cells:?}");
        assert!(left(view, 1) < left(view, 0));
        assert!(on_screen(view).contains(&0));
        let layout = view.filmstrip_layout.as_ref().unwrap();
        assert!(left(view, 0) + layout.strip.pitch - GAP <= layout.width);
    });
    assert!(rtl_log.lock().unwrap().asked.iter().all(|slot| *slot < 12));
    rtl.update(|view, window, cx| view.filmstrip.focus.focus(window, cx));
    key(&mut rtl, "left");
    rtl.read(|view, _| assert_eq!(view.filmstrip.cursor, 1));
    key(&mut rtl, "right");
    key(&mut rtl, "right");
    rtl.read(|view, _| assert_eq!(view.filmstrip.cursor, 0));
    key(&mut rtl, "end");
    rtl.read(|view, _| {
        assert_eq!(view.filmstrip.cursor, 399);
        // The book's last page is at the left end of a right-to-left strip.
        assert!(on_screen(view).contains(&399));
        assert_eq!(built(view)[0], 399);
        // The cursor moves; the page does not.
        assert_eq!(indices(view), [0]);
    });
    key(&mut rtl, "home");
    key(&mut rtl, "left");
    key(&mut rtl, "left");
    key(&mut rtl, "pagedown");
    // Page Down and Page Up move a viewport's worth of cells.
    rtl.read(|view, _| assert!(view.filmstrip.cursor > 3));
    key(&mut rtl, "pageup");
    rtl.read(|view, _| assert_eq!(view.filmstrip.cursor, 2));
    // Enter jumps through `page.jump`; the strip keeps the keyboard.
    key(&mut rtl, "enter");
    rtl.update(|view, window, _| {
        assert_eq!(indices(view), [2]);
        assert!(view.filmstrip.focus.is_focused(window));
        assert_eq!(view.filmstrip.selected, 2);
    });
    key(&mut rtl, "escape");
    rtl.update(|view, window, _| assert!(view.focus.is_focused(window)));

    // A click on a cell jumps there and leaves the keyboard on the page.
    let row = over_strip(&mut rtl);
    let cell = rtl.update(|view, window, cx| {
        view.filmstrip.focus.focus(window, cx);
        let pitch = view.filmstrip.cells.pitch();
        point(px(BAR_PAD + left(view, 5) + pitch / 2.0), row.y)
    });
    rtl.simulate_click(cell, gpui_kit::MouseButton::Left);
    settle(&mut rtl);
    rtl.update(|view, window, _| {
        assert_eq!(indices(view), [5]);
        assert!(view.focus.is_focused(window));
    });

    // Auto-hide waits for the strip, then docks it only while it is in use.
    rtl.simulate_mouse_move(point(px(450.0), px(200.0)));
    rtl.update(|view, window, cx| {
        view.focus.focus(window, cx);
        assert!(view.dispatch_registered(
            toggle_invocation(CommandId::ToggleHideFilmstrip, ToggleMode::On),
            window,
            cx
        ));
        assert!(view.window_state().filmstrip_hidden);
        assert_eq!(view.filmstrip.docked_height(), 0.0);
    });
    settle(&mut rtl);
    rtl.read(|view, _| assert!(view.filmstrip_layout.is_none()));
    // The pointer over the slider brings it up, and it goes when the pointer
    // leaves.
    let track = rtl.read(|view, _| view.page_slider.track.get().unwrap());
    rtl.simulate_mouse_move(track.center());
    settle(&mut rtl);
    rtl.read(|view, _| assert!(view.filmstrip_layout.is_some()));
    rtl.simulate_mouse_move(point(px(450.0), px(200.0)));
    settle(&mut rtl);
    rtl.read(|view, _| assert!(view.filmstrip_layout.is_none()));
    // So does the keyboard on the slider.
    rtl.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    settle(&mut rtl);
    rtl.read(|view, _| assert!(view.filmstrip_layout.is_some()));
    rtl.update(|view, window, cx| {
        view.focus.focus(window, cx);
        let off = toggle_invocation(CommandId::ToggleFilmstrip, ToggleMode::Off);
        assert!(view.dispatch_registered(off, window, cx));
        // Auto-hide is unavailable while the strip is off.
        let hide = toggle_invocation(CommandId::ToggleHideFilmstrip, ToggleMode::Toggle);
        assert!(!view.dispatch_registered(hide, window, cx));
        assert!(view.window_state().filmstrip_hidden);
    });
    settle(&mut rtl);
    rtl.read(|view, _| {
        assert!(view.filmstrip_layout.is_none());
        assert!(view.thumbnails.entries.is_empty());
    });
}

#[test]
fn slider_and_filmstrip_share_the_thumbnail_for_an_occurrence() {
    let mut app = TestApp::new();
    let Opened {
        mut window, log, ..
    } = open(&mut app, 40, ReadOrder::LeftToRight, &[]);
    let asked = |slot: usize| {
        log.lock()
            .unwrap()
            .asked
            .iter()
            .filter(|asked| **asked == slot)
            .count()
    };
    let position = |window: &TestAppWindow<ReaderView>| {
        window.read(|view, _| (indices(view), view.intent, view.completed_intent))
    };
    let start = position(&window);

    // The pointer over the middle of the track previews the middle page.
    let track = window.read(|view, _| view.page_slider.track.get().unwrap());
    window.simulate_mouse_move(track.center());
    settle(&mut window);
    let (preview, label) = window.update(|view, window, _| {
        let index = view
            .slider_preview(window)
            .expect("the pointer previews a page");
        let ink = view.appearance.foreground();
        let surface = view.appearance.surface();
        let popover = view
            .slider_preview_popover(ink, surface, 0.0, window)
            .expect("the preview is shown");
        (index, accessible(popover))
    });
    assert_eq!(preview, 20);
    assert_eq!(
        label,
        (Some(Role::Tooltip), "Page 21 of 40, page.png".to_owned())
    );
    // Previewing asks for the thumbnail and moves nothing.
    assert_eq!(asked(20), 1);
    assert_eq!(position(&window), start);
    let previewed = window.read(|view, _| {
        Arc::clone(
            view.thumbnails
                .get(handle(view, 20))
                .unwrap()
                .image()
                .expect("the preview's thumbnail arrived"),
        )
    });

    // The strip, scrolled to the same page while the pointer stays, draws
    // the same entry: no second job, the same pixels.
    show_strip(&mut window);
    window.update(|view, _, cx| {
        view.filmstrip.reveal = Some(20);
        cx.notify();
    });
    settle(&mut window);
    window.read(|view, _| {
        assert!(on_screen(view).contains(&20));
        let image = view
            .thumbnails
            .get(handle(view, 20))
            .unwrap()
            .image()
            .unwrap();
        assert!(Arc::ptr_eq(image, &previewed));
    });
    assert_eq!(asked(20), 1);
    assert_eq!(position(&window), start);

    // Off the track, the preview goes; with the keyboard on the track it
    // shows the page under the thumb, which the strip shows too.
    window.simulate_mouse_move(point(px(450.0), px(200.0)));
    settle(&mut window);
    let before = asked(0);
    window.update(|view, window, cx| {
        assert_eq!(view.slider_preview(window), None);
        view.page_slider.focus.focus(window, cx);
        view.filmstrip.reveal = Some(0);
    });
    settle(&mut window);
    let (index, label) = window.update(|view, window, _| {
        let ink = view.appearance.foreground();
        let surface = view.appearance.surface();
        (
            view.slider_preview(window),
            view.slider_preview_popover(ink, surface, 0.0, window)
                .map(accessible),
        )
    });
    assert_eq!(index, Some(0));
    assert_eq!(
        label,
        Some((Some(Role::Tooltip), "Page 1 of 40, page.png".to_owned()))
    );
    window.read(|view, _| {
        let entry = view.thumbnails.get(handle(view, 0)).unwrap();
        assert!(entry.image().is_some());
        assert!(on_screen(view).contains(&0));
    });
    // One request serves both controls.
    assert_eq!(asked(0), before + 1);
    assert_eq!(position(&window), start);

    // Moving the value with the keyboard is a jump, and the preview follows
    // the thumb to the page it asked for.
    let held = asked(1);
    window.simulate_keystroke("right");
    window.update(|view, window, _| assert_eq!(view.slider_preview(window), Some(1)));
    settle(&mut window);
    window.update(|view, window, _| {
        assert_eq!(indices(view), [1]);
        assert_eq!(view.slider_preview(window), Some(1));
        assert!(
            view.thumbnails
                .get(handle(view, 1))
                .unwrap()
                .image()
                .is_some()
        );
    });
    // The strip already held page 2's thumbnail: the preview asks nothing.
    assert_eq!(asked(1), held);
}

#[test]
fn filmstrip_colours_come_from_theme_tokens_and_meet_wcag() {
    use crate::reader::theme::chrome_contrast::{BUILT_INS, contrast, over, theme};

    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let colors = FilmstripColors::new(&theme);
        for (painted, token) in [
            (colors.mark, ColorToken::ListCurrentIndicator),
            (colors.current, ColorToken::ListCurrentBackground),
            (colors.focus, ColorToken::ListFocusBorder),
            (colors.hover, ColorToken::ListHoverBackground),
            (colors.pressed, ColorToken::ListPressedBackground),
        ] {
            assert_eq!(painted, paint(theme.color(token)), "{name} {token:?}");
        }
        let ink = theme.color(ColorToken::OsdForeground);
        for mode in [
            BackgroundMode::Themed,
            BackgroundMode::Black,
            BackgroundMode::White,
        ] {
            let surface = over(theme.osd_background(mode), 1.0, [0.0; 3]);
            let fill = |token| over(theme.color(token), 1.0, surface);
            // WCAG 1.4.11 for the shown-page mark and the focus outline, and
            // 1.4.3 for a placeholder's page number, on every cell fill.
            for (state, base) in [
                ("resting", surface),
                ("kept in view", fill(ColorToken::ListCurrentBackground)),
                ("hovered", fill(ColorToken::ListHoverBackground)),
                ("pressed", fill(ColorToken::ListPressedBackground)),
            ] {
                for (part, color, alpha, minimum) in [
                    (
                        "mark",
                        theme.color(ColorToken::ListCurrentIndicator),
                        1.0,
                        3.0,
                    ),
                    (
                        "focus outline",
                        theme.color(ColorToken::ListFocusBorder),
                        1.0,
                        3.0,
                    ),
                    ("page number", ink, alpha::MUTED_TEXT, 4.5),
                ] {
                    let ratio = contrast(over(color, alpha, base), base);
                    assert!(
                        ratio >= minimum,
                        "{name} {mode:?}: {part} on a {state} cell is {ratio:.2}:1"
                    );
                }
            }
        }
    }
}

#[test]
fn the_strip_follows_the_slider_direction_rather_than_the_read_order() {
    use lt_core::slider::SliderDirection;
    use lt_settings::native::SliderSettings;

    let mut app = TestApp::new();
    let Opened {
        window: mut rtl, ..
    } = open(&mut app, 400, ReadOrder::RightToLeft, &[]);
    show_strip(&mut rtl);
    // A right-to-left book starts at the right end, as its slider does.
    rtl.read(|view, _| assert_eq!(built(view).last(), Some(&0)));
    // A slider that runs left to right takes the strip with it, though the
    // book is still read from the right.
    let direction = |direction| SliderSettings {
        direction,
        ..SliderSettings::default()
    };
    rtl.update(|view, window, cx| {
        view.apply_slider_settings(direction(SliderDirection::LeftToRight), window, cx);
    });
    settle(&mut rtl);
    rtl.read(|view, _| {
        assert_eq!(view.transforms.book.read_order, ReadOrder::RightToLeft);
        assert_eq!(built(view)[0], 0);
        assert!(left(view, 0) < left(view, 1));
    });
    rtl.update(|view, window, cx| view.filmstrip.focus.focus(window, cx));
    key(&mut rtl, "right");
    rtl.read(|view, _| assert_eq!(view.filmstrip.cursor, 1));

    // And a left-to-right book whose slider runs the other way is mirrored.
    let Opened {
        window: mut ltr, ..
    } = open(&mut app, 400, ReadOrder::LeftToRight, &[]);
    show_strip(&mut ltr);
    ltr.read(|view, _| assert_eq!(built(view)[0], 0));
    ltr.update(|view, window, cx| {
        view.apply_slider_settings(direction(SliderDirection::RightToLeft), window, cx);
    });
    settle(&mut ltr);
    ltr.read(|view, _| {
        assert_eq!(built(view).last(), Some(&0));
        assert!(left(view, 1) < left(view, 0));
    });
}
