use std::sync::{Arc, Mutex};

use gpui_kit::{
    Bounds, Element as _, Keystroke, Modifiers, MouseButton, Point, ScrollDelta, ScrollEvent,
    TestApp, TestAppWindow, WindowBounds, WindowOptions, point, size,
};
use lt_command::{ReaderState, WindowState};
use lt_core::{
    book_setting::{BookSetting, PageMode, PageSortMode, ReadOrder},
    locator::DecodeMember,
    page_order::{PageGeneration, PageListing, PageOrder},
    reading::Turn,
    slider::SliderDirection,
    spread::{FrameAnchor, FrameConfig, PageFrame, PagePlacement, PagePortion},
};

use super::*;
use crate::reader::{
    DecodeJob, DecodeUrgency, DetailHint, LoadedFrame, LoadedPage, Quality, ReaderOptions,
    ScheduledBook,
    tests::{ScheduledTestBook, SortableTestListing, indices, picture},
};

const PAGES: usize = 9;

fn open(
    app: &mut TestApp,
    pages: usize,
    book: BookSetting,
    wide: bool,
) -> TestAppWindow<ReaderView> {
    open_with(app, pages, book, wide, SliderSettings::default())
}

fn open_with(
    app: &mut TestApp,
    pages: usize,
    book: BookSetting,
    wide: bool,
    slider: SliderSettings,
) -> TestAppWindow<ReaderView> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(900.0), px(400.0)),
        ))),
        ..WindowOptions::default()
    };
    let mut window = app.open_window_with_options(options, |window, cx| {
        ReaderView::with_options(
            "Slider".into(),
            ReaderOptions {
                book,
                slider,
                ..ReaderOptions::default()
            },
            move || {
                Ok((pages.try_into().unwrap(), move |index| {
                    Ok(if wide {
                        picture(index, 800, 400)
                    } else {
                        picture(index, 400, 560)
                    })
                }))
            },
            window,
            cx,
        )
    });
    window.draw();
    window
}

/// Physical points along the track: its left end, middle and right end.
fn track(window: &TestAppWindow<ReaderView>) -> [Point<Pixels>; 3] {
    let bounds =
        window.read(|view, _| view.page_slider.track.get().expect("the track is laid out"));
    let y = bounds.center().y;
    // A point beyond either end still lands on the end page.
    [
        point(bounds.left() - px(3.0), y),
        point(bounds.center().x, y),
        point(bounds.right() + px(3.0), y),
    ]
}

fn press(window: &mut TestAppWindow<ReaderView>, at: Point<Pixels>) {
    window.simulate_mouse_move(at);
    window.simulate_click(at, MouseButton::Left);
    window.draw();
}

fn drag(window: &mut TestAppWindow<ReaderView>, path: &[Point<Pixels>]) {
    let (first, rest) = path.split_first().unwrap();
    window.simulate_mouse_move(*first);
    window.simulate_mouse_down(*first, MouseButton::Left);
    for at in rest {
        window.simulate_event(gpui_kit::MouseMoveEvent {
            position: *at,
            modifiers: gpui_kit::Modifiers::default(),
            pressed_button: Some(MouseButton::Left),
        });
    }
    window.simulate_mouse_up(*path.last().unwrap(), MouseButton::Left);
    window.draw();
}

fn thumb(window: &TestAppWindow<ReaderView>) -> Option<usize> {
    window.read(|view, _| view.slider_position().map(|(_, index)| index))
}

/// What assistive technology reads from the slider.
#[derive(Debug, PartialEq)]
struct Accessible {
    role: Option<Role>,
    name: String,
    orientation: Option<Orientation>,
    range: (Option<f64>, Option<f64>),
    value: Option<f64>,
    text: Option<String>,
}

fn accessible(window: &mut TestAppWindow<ReaderView>) -> Accessible {
    window.update(|view, _, cx| {
        let (scale, index) = view.slider_position().unwrap();
        let colors = SliderColors::new(&view.appearance.theme);
        let ink = view.appearance.foreground();
        let element = view
            .page_slider_track(
                (scale, index),
                &[],
                (ink, view.appearance.surface()),
                colors,
                cx,
            )
            .into_element();
        let mut node = Default::default();
        element.write_a11y_info(&mut node);
        Accessible {
            role: element.a11y_role(),
            name: node.label().unwrap_or_default().to_owned(),
            orientation: node.orientation(),
            range: (node.min_numeric_value(), node.max_numeric_value()),
            value: node.numeric_value(),
            text: node.value().map(str::to_owned),
        }
    })
}

fn slider(number: usize, count: usize) -> Accessible {
    Accessible {
        role: Some(Role::Slider),
        name: "Page".into(),
        orientation: Some(Orientation::Horizontal),
        range: (Some(1.0), Some(count as f64)),
        value: Some(number as f64),
        text: Some(format!("Page {number} of {count}")),
    }
}

fn key(window: &mut TestAppWindow<ReaderView>, keys: &str) {
    window.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    window.simulate_keystrokes(keys);
    window.draw();
}

fn command_state(window: &TestAppWindow<ReaderView>) -> ReaderState {
    window.read(|view, _| ReaderState {
        window: Some(view.window_state()),
        ..ReaderState::default()
    })
}

fn toggle_invocation(mode: ToggleMode) -> Invocation {
    CommandId::TogglePageSlider
        .spec()
        .invocation(Some(Argument::Toggle(mode)))
        .unwrap()
}

#[test]
fn page_slider_maps_endpoints_and_jumps_in_both_reading_directions() {
    // The scale: ordinals and physical track positions.
    let count = NonZeroUsize::new(PAGES).unwrap();
    let ltr = Scale::new(count, false);
    let rtl = Scale::new(count, true);
    assert_eq!([ltr.position(0), ltr.position(8)], [0.0, 1.0]);
    assert_eq!([rtl.position(0), rtl.position(8)], [1.0, 0.0]);
    assert_eq!(rtl.position(2), 0.75);
    for (fraction, left_to_right) in [(-1.0, 0), (0.0, 0), (0.49, 4), (0.5, 4), (1.0, 8), (9.0, 8)]
    {
        assert_eq!(ltr.index_at(fraction), left_to_right, "{fraction}");
        assert_eq!(rtl.index_at(fraction), 8 - left_to_right, "{fraction}");
    }
    assert_eq!(ltr.index_at(f32::NAN), 0);
    assert_eq!([ltr.rightward(), rtl.rightward()], [1, -1]);
    assert_eq!(
        [ltr.offset(0, -1), ltr.offset(8, 1), ltr.offset(3, 2)],
        [0, 8, 5]
    );
    assert_eq!(ltr.large_step(), 1);
    let one = Scale::new(NonZeroUsize::MIN, true);
    assert_eq!(
        (one.position(0), one.index_at(0.0), one.index_at(1.0)),
        (1.0, 0, 0)
    );
    assert_eq!(Scale::new(NonZeroUsize::MIN, false).position(0), 0.0);

    for order in [ReadOrder::LeftToRight, ReadOrder::RightToLeft] {
        let book = BookSetting {
            read_order: order,
            ..BookSetting::default()
        };
        let mut app = TestApp::new();
        let mut window = open(&mut app, PAGES, book.clone(), false);
        let [left, middle, right] = track(&window);
        let (start, end) = if order == ReadOrder::LeftToRight {
            (left, right)
        } else {
            (right, left)
        };
        assert_eq!(thumb(&window), Some(0));
        assert_eq!(accessible(&mut window), slider(1, PAGES), "{order:?}");

        // A press on either end lands on that end; the canvas's own click
        // binding, which turns a page, never sees it.
        press(&mut window, end);
        window.update(|view, window, _| {
            assert_eq!(indices(view), [8], "{order:?}");
            // As in NeeView, the keyboard stays with the page.
            assert!(view.focus.is_focused(window));
        });
        assert_eq!(accessible(&mut window), slider(PAGES, PAGES));
        press(&mut window, start);
        window.read(|view, _| assert_eq!(indices(view), [0]));
        press(&mut window, middle);
        window.read(|view, _| assert_eq!(indices(view), [4]));

        // A drag scrubs through the book and ends where it is let go.
        drag(&mut window, &[middle, start, end]);
        window.read(|view, _| {
            assert_eq!(indices(view), [8]);
            assert!(!view.page_slider.dragging);
        });
        // A move without the button ends a drag whose release was lost.
        window.simulate_mouse_down(start, MouseButton::Left);
        window.simulate_mouse_move(middle);
        window.simulate_mouse_move(end);
        window.read(|view, _| {
            assert_eq!(indices(view), [0]);
            assert!(!view.page_slider.dragging);
        });

        // Left and right follow the screen; Home and End name the book's ends.
        key(&mut window, "end");
        assert_eq!(thumb(&window), Some(8));
        press(&mut window, middle);
        key(&mut window, "right");
        let (rightward, leftward) = if order == ReadOrder::LeftToRight {
            (5, 3)
        } else {
            (3, 5)
        };
        window.read(|view, _| assert_eq!(indices(view), [rightward], "{order:?}"));
        key(&mut window, "left left");
        window.read(|view, _| assert_eq!(indices(view), [leftward], "{order:?}"));
        key(&mut window, "home right");
        let after_right = if order == ReadOrder::LeftToRight {
            1
        } else {
            0
        };
        window.read(|view, _| assert_eq!(indices(view), [after_right], "{order:?}"));
        key(&mut window, "end left");
        let after_left = if order == ReadOrder::LeftToRight {
            7
        } else {
            8
        };
        window.read(|view, _| assert_eq!(indices(view), [after_left], "{order:?}"));
        key(&mut window, "home up up down pageup");
        window.update(|view, window, _| {
            assert_eq!(indices(view), [2]);
            assert!(view.page_slider.focus.is_focused(window));
        });
        key(&mut window, "escape");
        window.update(|view, window, _| assert!(view.focus.is_focused(window)));
        assert_eq!(accessible(&mut window), slider(3, PAGES));

        // Facing pages: the thumb stands on the spread's first ordinal and a
        // step moves one page, as NeeView's slider value does.
        window.simulate_keystroke("s");
        press(&mut window, middle);
        let pair = |first: usize| {
            if order == ReadOrder::LeftToRight {
                vec![first, first + 1]
            } else {
                vec![first + 1, first]
            }
        };
        window.read(|view, _| assert_eq!(indices(view), pair(4)));
        assert_eq!(thumb(&window), Some(4));
        key(&mut window, "up");
        window.read(|view, _| assert_eq!(indices(view), pair(5)));
        key(&mut window, "end");
        window.read(|view, _| assert_eq!(indices(view), [8]));
        key(&mut window, "home");
        window.read(|view, _| assert_eq!(indices(view), pair(0)));

        // A divided page is entered through its first half in reading order.
        let mut window = open(
            &mut app,
            PAGES,
            BookSetting {
                divide_page: true,
                ..book.clone()
            },
            true,
        );
        press(&mut window, middle);
        window.read(|view, _| {
            let shown = view.visible_page(0).unwrap().placement;
            assert_eq!(shown.index, 4);
            let first_half = if order == ReadOrder::LeftToRight {
                PagePortion::Left
            } else {
                PagePortion::Right
            };
            assert_eq!(shown.portion, first_half, "{order:?}");
        });

        // A one-page book has nowhere to go, and asks for nothing.
        let mut window = open(&mut app, 1, book.clone(), false);
        let intent = window.read(|view, _| view.intent);
        let [left, middle, right] = track(&window);
        for at in [left, middle, right] {
            press(&mut window, at);
        }
        key(&mut window, "home end left right pageup pagedown");
        window.read(|view, _| {
            assert_eq!(indices(view), [0]);
            assert_eq!(view.intent, intent);
            let (scale, index) = view.slider_position().unwrap();
            assert_eq!(
                scale.position(index),
                if order == ReadOrder::LeftToRight {
                    0.0
                } else {
                    1.0
                }
            );
        });
        assert_eq!(accessible(&mut window), slider(1, 1));
    }

    // A book with no pages keeps the bar's place, without a track to use.
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Empty".into(),
            || {
                Err::<(NonZeroUsize, fn(usize) -> Result<LoadedPage, String>), _>(
                    "The book has no pages".into(),
                )
            },
            window,
            cx,
        )
    });
    window.draw();
    window.update(|view, window, cx| {
        assert_eq!(view.slider_position(), None);
        assert_eq!(view.status_message(), Some("The book has no pages"));
        assert!(view.page_slider.track.get().is_none());
        view.scrub_to(3, window, cx);
        view.scrub_by(1, window, cx);
        assert_eq!(view.intent, 0);
    });

    // `panel.page-slider.toggle` hides and shows it, and the registry reads
    // its state from the reader.
    let spec = CommandId::TogglePageSlider.spec();
    assert_eq!(spec.checked(&command_state(&window)), Some(true));
    assert_eq!(spec.enabled(&command_state(&window)), Ok(()));
    assert_eq!(
        spec.enabled(&ReaderState::default()),
        Err(lt_command::DisabledReason::NoWindow)
    );
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(toggle_invocation(ToggleMode::Toggle), window, cx));
    });
    assert_eq!(spec.checked(&command_state(&window)), Some(false));
    assert_eq!(
        command_state(&window).window,
        Some(WindowState {
            slider_visible: false,
            stretch_enlarge: true,
            stretch_reduce: true,
            ..WindowState::default()
        })
    );
    window.update(|view, window, cx| {
        assert!(view.dispatch_page_slider(toggle_invocation(ToggleMode::Off), window, cx));
        assert!(!view.page_slider.visible);
        assert!(view.dispatch_page_slider(toggle_invocation(ToggleMode::On), window, cx));
        assert!(view.page_slider.visible);
        let other = CommandId::TogglePageList
            .spec()
            .invocation(Some(Argument::Toggle(ToggleMode::On)))
            .unwrap();
        assert!(!view.dispatch_page_slider(other, window, cx));
    });

    // Hiding the focused slider gives the keyboard back to the page, and the
    // canvas takes the bar's height.
    let mut app = TestApp::new();
    let mut window = open(&mut app, PAGES, BookSetting::default(), false);
    let canvas = |window: &mut TestAppWindow<ReaderView>| {
        window.draw();
        window.read(|view, _| view.transforms.centres.unwrap().0)
    };
    let shown = canvas(&mut window);
    window.update(|view, window, cx| {
        view.page_slider.focus.focus(window, cx);
        assert!(view.dispatch_page_slider(toggle_invocation(ToggleMode::Off), window, cx));
        assert!(view.focus.is_focused(window));
    });
    let hidden = canvas(&mut window);
    let scale = window.update(|_, window, _| f64::from(window.scale_factor()));
    assert_eq!(hidden.height() - shown.height(), f64::from(HEIGHT) * scale);
}

/// A sortable scheduled book: FileName order reverses the entry order.
struct ScrubBook {
    listing: SortableTestListing,
    pages: ScheduledTestBook,
}

impl ScheduledBook for ScrubBook {
    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.listing.clone()))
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

const SCRUB_PAGES: u32 = 40;

type Requests = Arc<Mutex<Vec<(usize, Quality)>>>;

fn open_scheduled(app: &mut TestApp) -> (TestAppWindow<ReaderView>, Requests, PageGeneration) {
    let requests = Requests::default();
    let generation = PageGeneration::fresh();
    let mut pages = ScheduledTestBook::default();
    pages.requests = Arc::clone(&requests);
    let book = ScrubBook {
        listing: SortableTestListing {
            generation,
            order: PageOrder::new(generation, (0..SCRUB_PAGES).collect()),
        },
        pages,
    };
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Scrub".into(),
            ReaderOptions {
                book: BookSetting {
                    read_order: ReadOrder::LeftToRight,
                    page_mode: PageMode::SinglePage,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            lt_sched::still::Limits {
                prefetch: 0,
                ..Default::default()
            },
            move || {
                Ok((
                    usize::try_from(SCRUB_PAGES).unwrap().try_into().unwrap(),
                    book,
                ))
            },
            window,
            cx,
        )
    });
    window.draw();
    (window, requests, generation)
}

/// The entry slot the frame on screen decoded.
fn slot(view: &ReaderView) -> u64 {
    let lease = view.visible_page(0).unwrap().lease.as_ref().unwrap();
    match lease.key().member {
        Some(DecodeMember::ZipSlot(slot)) => slot,
        ref member => panic!("unexpected member {member:?}"),
    }
}

fn previews(requests: &Requests) -> Vec<usize> {
    let mut slots: Vec<usize> = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, quality)| *quality == Quality::Preview)
        .map(|(slot, _)| *slot)
        .collect();
    slots.dedup();
    slots
}

fn keystroke(name: &'static str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse(name).unwrap(),
        is_held: false,
        prefer_character_input: false,
    }
}

#[test]
fn rapid_page_scrubbing_publishes_only_the_committed_revision() {
    let mut app = TestApp::new();
    let (mut window, requests, _) = open_scheduled(&mut app);
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(!view.loading);
    });
    requests.lock().unwrap().clear();

    // A drag faster than the loader: three positions before it runs.
    window.update(|view, window, cx| {
        let stale = view.fallback.clone().unwrap();
        let before = view.intent;
        for index in [10, 20, 30] {
            view.scrub_to(index, window, cx);
        }
        assert_eq!(view.intent, before + 3);
        // The thumb shows where the drag is; the canvas keeps its frame.
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(30));
        assert_eq!(indices(view), [0]);
        assert!(view.loading);
        assert!(view.status.is_none());
        // A frame for an earlier position of the drag is never shown.
        for intent in [before + 1, before + 2] {
            let mut frame = stale.clone();
            frame.intent = Some(intent);
            view.apply(Ok(frame), window, cx);
            assert_eq!(indices(view), [0]);
            assert!(view.loading);
        }
        // Repeating the pending position queues nothing.
        view.scrub_to(30, window, cx);
        assert_eq!(view.intent, before + 3);
    });
    window.draw();
    window.read(|view, _| {
        assert_eq!(indices(view), [30]);
        assert_eq!(slot(view), 30);
        assert!(!view.loading);
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(30));
    });
    // The positions the drag passed over were never decoded.
    assert_eq!(previews(&requests), [30]);

    // A sort queued behind a scrub: the jump keeps the occurrence the user
    // chose, the sort then moves it to its new ordinal, and the frame for
    // the old order is dropped.
    requests.lock().unwrap().clear();
    window.update(|view, window, cx| {
        let stale = view.fallback.clone().unwrap();
        view.scrub_to(5, window, cx);
        let scrub = view.intent;
        let by_name = CommandId::SortPagesByName.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(by_name, window, cx));
        // The sort decides where the thumb goes; until then it shows the
        // published page.
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(30));
        let mut old_order = stale;
        old_order.intent = Some(scrub);
        view.apply(Ok(old_order), window, cx);
        assert_eq!(indices(view), [30]);
        assert_eq!(view.sort_mode, Some(PageSortMode::Entry));
    });
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.sort_mode, Some(PageSortMode::FileName));
        assert_eq!(indices(view), [34]);
        assert_eq!(slot(view), 5);
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(34));
        let order = view.page_list.listing.as_ref().unwrap().order();
        assert_eq!(order.len(), 40);
    });
    assert_eq!(previews(&requests), [5]);

    // A scrub queued behind a sort carries the occurrence from the order on
    // screen, so it lands on that page in the new order.
    requests.lock().unwrap().clear();
    window.update(|view, window, cx| {
        let by_entry = CommandId::SortPagesByEntry.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(by_entry, window, cx));
        // Ordinal 12 of the name order is entry slot 27.
        view.scrub_to(12, window, cx);
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(12));
    });
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.sort_mode, Some(PageSortMode::Entry));
        assert_eq!(indices(view), [27]);
        assert_eq!(slot(view), 27);
    });
    assert_eq!(previews(&requests), [27]);

    // Held arrow keys coalesce too: each step starts from the thumb, and
    // only the last position decodes.
    requests.lock().unwrap().clear();
    window.update(|view, window, cx| {
        view.page_slider.focus.focus(window, cx);
        for _ in 0..5 {
            view.page_slider_key(&keystroke("right"), window, cx);
        }
        view.page_slider_key(&keystroke("pagedown"), window, cx);
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(28));
        assert_eq!(indices(view), [27]);
    });
    window.draw();
    window.read(|view, _| assert_eq!(indices(view), [28]));
    assert_eq!(previews(&requests), [28]);

    // A later command that is not a scrub decides the page.
    window.update(|view, window, cx| {
        view.scrub_to(0, window, cx);
        let next = CommandId::NextPage.spec().invocation(None).unwrap();
        assert!(view.dispatch_registered(next, window, cx));
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(28));
    });
    window.draw();
    window.read(|view, _| assert_eq!(indices(view), [1]));

    // An error instead of a frame forgets the pending page.
    window.update(|view, window, cx| {
        view.scrub_to(20, window, cx);
        view.apply(Err("changed central directory".into()), window, cx);
        assert_eq!(view.page_slider.pending, None);
    });
}

#[test]
fn a_closure_loader_decodes_only_the_last_scrub_of_a_burst() {
    let decodes = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&decodes);
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Burst".into(),
            move || {
                Ok((PAGES.try_into().unwrap(), move |index| {
                    log.lock().unwrap().push(index);
                    Ok(picture(index, 400, 560))
                }))
            },
            window,
            cx,
        )
    });
    window.draw();
    decodes.lock().unwrap().clear();
    window.update(|view, window, cx| {
        view.scrub_to(2, window, cx);
        // A page mode change restarts from the page the jumps before it
        // reached, so that page decodes. The jumps after it decode only
        // where they land.
        view.key_down(&keystroke("s"), window, cx);
        view.scrub_to(4, window, cx);
        view.scrub_to(6, window, cx);
    });
    window.read(|view, _| {
        assert_eq!(view.transforms.book.page_mode, PageMode::WidePage);
        assert_eq!(indices(view), [7, 6]);
        assert_eq!(view.completed_intent, view.intent);
    });
    assert_eq!(*decodes.lock().unwrap(), [2, 6, 7]);

    // A jump outside the book leaves the reader where the batch had taken it.
    decodes.lock().unwrap().clear();
    window.update(|view, window, cx| {
        view.scrub_to(4, window, cx);
        assert!(view.dispatch_jump(jump(99), window, cx));
    });
    window.read(|view, _| assert_eq!(indices(view), [5, 4]));
    assert_eq!(*decodes.lock().unwrap(), [4, 5]);

    // The slider can take the reader back to the page on screen while
    // another command is still taking it elsewhere.
    window.update(|view, window, cx| {
        let before = view.intent;
        assert!(view.dispatch_jump(jump(8), window, cx));
        view.scrub_to(4, window, cx);
        assert_eq!(view.intent, before + 2);
        assert_eq!(view.slider_position().map(|(_, index)| index), Some(4));
        // Once it goes there, asking again queues nothing.
        view.scrub_to(4, window, cx);
        assert_eq!(view.intent, before + 2);
    });
    window.read(|view, _| assert_eq!(indices(view), [5, 4]));

    // A frame that answers a command a later one replaces is not shown, but
    // the end of the book it reached is still reported.
    window.update(|view, window, cx| {
        view.scrub_to(2, window, cx);
        let count = PAGES.try_into().unwrap();
        let book = BookSetting::default();
        let stale = LoadedFrame {
            frame: PageFrame::resolve(
                FrameAnchor::at(8),
                count,
                &book,
                FrameConfig::default(),
                |_| Some((400, 560)),
            )
            .unwrap(),
            book,
            anchor: 8,
            count,
            pages: vec![(
                PagePlacement {
                    index: 8,
                    portion: PagePortion::Whole,
                },
                Ok(picture(8, 400, 560)),
            )],
            sort_mode: None,
            listing: None,
            thumbnails: None,
            intent: None,
            answers: Some(view.intent - 1),
            refinement: false,
            edge: Some(Turn::Next),
            restated: false,
            refined: false,
            epoch: 0,
            seeds: Vec::new(),
            detail_error: None,
            strip_window: None,
            strip_pages: Vec::new(),
            provisional: false,
            settled_same_page: false,
        };
        view.apply(Ok(stale), window, cx);
        assert_eq!(indices(view), [5, 4]);
        assert_eq!(
            view.notice.as_ref().map(|notice| notice.text.as_ref()),
            Some("Last page")
        );
    });
    window.read(|view, _| assert_eq!(indices(view), [3, 2]));
}

#[test]
fn page_slider_colours_come_from_theme_tokens_and_meet_wcag() {
    use crate::reader::theme::chrome_contrast::{BUILT_INS, contrast, over, theme};
    use lt_theme::BackgroundMode;

    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let colors = SliderColors::new(&theme);
        for (painted, token) in [
            (colors.mark, ColorToken::ListCurrentIndicator),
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
            // WCAG 1.4.11 for the thumb and focus outline, 1.4.3 for the
            // page number, on every fill the track can have.
            for (state, base) in [
                ("resting", surface),
                ("hovered", fill(ColorToken::ListHoverBackground)),
                ("pressed", fill(ColorToken::ListPressedBackground)),
            ] {
                for (part, color, minimum) in [
                    ("thumb", theme.color(ColorToken::ListCurrentIndicator), 3.0),
                    (
                        "focus outline",
                        theme.color(ColorToken::ListFocusBorder),
                        3.0,
                    ),
                ] {
                    let ratio = contrast(over(color, 1.0, base), base);
                    assert!(
                        ratio >= minimum,
                        "{name} {mode:?}: {part} on the {state} track is {ratio:.2}:1"
                    );
                }
            }
            let number = contrast(over(ink, alpha::MUTED_TEXT, surface), surface);
            assert!(
                number >= 4.5,
                "{name} {mode:?}: page number is {number:.2}:1"
            );
        }
    }
}

fn configured(edit: impl FnOnce(&mut SliderSettings)) -> SliderSettings {
    let mut slider = SliderSettings::default();
    edit(&mut slider);
    slider
}

/// The track's bounds, which sit inside the bar's padding and its label.
fn track_bounds(window: &TestAppWindow<ReaderView>) -> Bounds<Pixels> {
    window.read(|view, _| view.page_slider.track.get().expect("the track is laid out"))
}

#[test]
fn thickness_sizes_the_bar_and_the_default_draws_as_before() {
    // NeeView's default thickness is the bar the reader always drew.
    let default = Metrics::new(25.0);
    assert_eq!(
        (default.bar, default.track, default.thumb),
        (HEIGHT, TRACK_HEIGHT, THUMB)
    );
    let mut app = TestApp::new();
    let mut window = open(&mut app, PAGES, BookSetting::default(), false);
    let default_track = track_bounds(&window);
    window.read(|view, _| assert_eq!(view.page_slider.height(), 36.0));
    assert_eq!(f32::from(default_track.size.height), 22.0);

    // The range's ends and a step between them grow the bar, its pointer
    // target and its thumb together.
    for (thickness, bar, track, thumb) in [
        (15.0, 26.0, 16.0, 8.4),
        (40.0, 51.0, 41.0, 22.4),
        (50.0, 61.0, 51.0, 28.0),
    ] {
        let metrics = Metrics::new(thickness);
        assert_eq!(
            (metrics.bar, metrics.track, metrics.thumb),
            (bar, track, thumb)
        );
        let window = open_with(
            &mut app,
            PAGES,
            BookSetting::default(),
            false,
            configured(|slider| slider.thickness = thickness),
        );
        window.read(|view, _| assert_eq!(view.page_slider.height(), bar));
        assert_eq!(f32::from(track_bounds(&window).size.height), track - 4.0);
    }

    // A change applies to a window already open, and the page gives way to
    // the bar as it grows.
    let canvas = |window: &mut TestAppWindow<ReaderView>| {
        window.draw();
        window.read(|view, _| view.transforms.centres.unwrap().0.height())
    };
    let before = canvas(&mut window);
    window.update(|view, window, cx| {
        view.apply_slider_settings(configured(|slider| slider.thickness = 50.0), window, cx);
    });
    let scale = window.update(|_, window, _| f64::from(window.scale_factor()));
    assert_eq!(f32::from(track_bounds(&window).size.height), 47.0);
    assert!((before - canvas(&mut window) - 25.0 * scale).abs() < 1e-6);
}

#[test]
fn the_index_layout_places_or_removes_the_page_number() {
    let mut app = TestApp::new();
    let mut ends = |layout| {
        let window = open_with(
            &mut app,
            PAGES,
            BookSetting::default(),
            false,
            configured(|slider| slider.index_layout = layout),
        );
        let track = track_bounds(&window);
        (f32::from(track.left()), f32::from(track.right()))
    };
    // The bar pads each side by 12 px and the track's inner area stands
    // inside its own padding.
    let none = ends(SliderIndexLayout::None);
    let right = ends(SliderIndexLayout::Right);
    let left = ends(SliderIndexLayout::Left);
    assert_eq!(
        none.0, right.0,
        "the label at the right leaves the left end"
    );
    assert_eq!(none.1, left.1, "the label at the left leaves the right end");
    assert!(right.1 < none.1, "the label takes room from the right");
    assert!(left.0 > none.0, "the label takes room from the left");
    // The same label, on the other side.
    assert!(
        (none.0 - right.0).abs() < 1e-3 && ((none.1 - right.1) - (left.0 - none.0)).abs() < 1.0
    );

    // A change applies to a window already open.
    let mut window = open(&mut app, PAGES, BookSetting::default(), false);
    for layout in [
        SliderIndexLayout::Left,
        SliderIndexLayout::None,
        SliderIndexLayout::Right,
    ] {
        window.update(|view, window, cx| {
            view.apply_slider_settings(
                configured(|slider| slider.index_layout = layout),
                window,
                cx,
            );
        });
        window.draw();
        let track = track_bounds(&window);
        let expected = match layout {
            SliderIndexLayout::Left => left,
            SliderIndexLayout::None => none,
            SliderIndexLayout::Right => right,
        };
        assert_eq!(
            (f32::from(track.left()), f32::from(track.right())),
            expected,
            "{layout:?}"
        );
    }
}

#[test]
fn the_direction_setting_decides_which_end_is_the_first_page() {
    // A press on the left end of the track, which is the first page when
    // the slider runs left to right.
    let first_at_left = |order, direction| {
        let mut app = TestApp::new();
        let mut window = open_with(
            &mut app,
            PAGES,
            BookSetting {
                read_order: order,
                ..BookSetting::default()
            },
            false,
            configured(|slider| slider.direction = direction),
        );
        let [left, middle, _] = track(&window);
        // Away from the end, so the press has somewhere to go.
        press(&mut window, middle);
        press(&mut window, left);
        window.read(|view, _| indices(view) == [0])
    };
    use SliderDirection::{LeftToRight, RightToLeft, SyncBookReadDirection};
    for (order, direction, first_at_left_end) in [
        (ReadOrder::LeftToRight, LeftToRight, true),
        (ReadOrder::RightToLeft, LeftToRight, true),
        (ReadOrder::LeftToRight, RightToLeft, false),
        (ReadOrder::RightToLeft, RightToLeft, false),
        (ReadOrder::LeftToRight, SyncBookReadDirection, true),
        (ReadOrder::RightToLeft, SyncBookReadDirection, false),
    ] {
        assert_eq!(
            first_at_left(order, direction),
            first_at_left_end,
            "{order:?} {direction:?}"
        );
    }

    // The keys follow the screen, so they swap with the direction too.
    let mut app = TestApp::new();
    let mut window = open_with(
        &mut app,
        PAGES,
        BookSetting {
            read_order: ReadOrder::RightToLeft,
            ..BookSetting::default()
        },
        false,
        configured(|slider| slider.direction = LeftToRight),
    );
    window.read(|view, _| assert!(!view.slider_reversed()));
    let middle = track(&window)[1];
    press(&mut window, middle);
    key(&mut window, "right");
    window.read(|view, _| assert_eq!(indices(view), [5]));
    // A change applies to a window already open.
    window.update(|view, window, cx| {
        view.apply_slider_settings(
            configured(|slider| slider.direction = SyncBookReadDirection),
            window,
            cx,
        );
        assert!(view.slider_reversed());
    });
    key(&mut window, "right");
    window.read(|view, _| assert_eq!(indices(view), [4]));
}

#[test]
fn syncing_to_the_page_mode_moves_a_drag_in_whole_spreads() {
    // From the spread at pages 4 and 5, a drag over page `requested` lands
    // on `landed`, as `PageSlider.GetFixedIndex` computes it.
    let landed = |sync: bool, single_last_page: bool, requested: usize| {
        let mut app = TestApp::new();
        let mut window = open_with(
            &mut app,
            PAGES + 1,
            BookSetting {
                page_mode: PageMode::WidePage,
                single_last_page,
                ..BookSetting::default()
            },
            false,
            configured(|slider| slider.is_sync_page_mode = sync),
        );
        window.update(|view, window, cx| view.scrub_to(4, window, cx));
        window.draw();
        window.update(|view, window, cx| view.drag_to(requested, window, cx));
        window.draw();
        window.read(|view, _| view.slider_position().unwrap().1)
    };
    // Off, every page is reachable.
    assert_eq!(
        [3, 5, 6, 7, 8].map(|page| landed(false, false, page)),
        [3, 5, 6, 7, 8]
    );
    // On, a request under two pages away stays on the spread, and a longer
    // one takes the even part of the distance.
    assert_eq!(
        [0, 1, 2, 3, 5, 6, 7, 8].map(|page| landed(true, false, page)),
        [0, 2, 2, 4, 4, 6, 6, 8]
    );
    // An odd distance from the last page leaves it out, unless it stands
    // alone, when it is reached as asked.
    assert_eq!(landed(true, false, 9), 8);
    assert_eq!(landed(true, true, 9), 9);

    // A single page on screen takes no part in it.
    let mut app = TestApp::new();
    let mut window = open_with(
        &mut app,
        PAGES,
        BookSetting::default(),
        false,
        configured(|slider| slider.is_sync_page_mode = true),
    );
    window.update(|view, window, cx| view.drag_to(5, window, cx));
    window.read(|view, _| assert_eq!(view.slider_position().unwrap().1, 5));
}

fn wheel_over(window: &mut TestAppWindow<ReaderView>, at: Point<Pixels>, notches: f32) {
    let lines = lt_platform::wheel_scroll_lines().map_or(3.0, |lines| lines as f32);
    window.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Lines(point(0.0, notches * lines)),
        modifiers: Modifiers::default(),
        touch_phase: gpui_kit::TouchPhase::Moved,
        source: gpui_kit::ScrollSource::Pointer,
    });
    window.draw();
}

#[test]
fn the_wheel_over_the_bar_turns_pages_or_does_what_it_does_over_the_page() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, PAGES, BookSetting::default(), false);
    let at = track(&window)[1];
    press(&mut window, at);
    window.read(|view, _| assert_eq!(indices(view), [4]));

    // `MovePage`: a notch down is the next page and a notch up the previous.
    wheel_over(&mut window, at, -1.0);
    window.read(|view, _| assert_eq!(indices(view), [5]));
    wheel_over(&mut window, at, -2.0);
    window.read(|view, _| assert_eq!(indices(view), [7]));
    wheel_over(&mut window, at, 3.0);
    window.read(|view, _| assert_eq!(indices(view), [4]));
    // Half notches add up to a notch, as they do over the page.
    wheel_over(&mut window, at, 0.5);
    window.read(|view, _| assert_eq!(indices(view), [4]));
    wheel_over(&mut window, at, 0.5);
    window.read(|view, _| assert_eq!(indices(view), [3]));
    // The reading direction does not change what down means.
    let mut rtl = open(
        &mut app,
        PAGES,
        BookSetting {
            read_order: ReadOrder::RightToLeft,
            ..BookSetting::default()
        },
        false,
    );
    let at = track(&rtl)[1];
    wheel_over(&mut rtl, at, -1.0);
    rtl.read(|view, _| assert_eq!(indices(view), [1]));

    // `CommandDependent`: the bar does what the wheel does over the page,
    // whatever that is bound to.
    let mut window = open_with(
        &mut app,
        PAGES,
        BookSetting::default(),
        false,
        configured(|slider| {
            slider.mouse_wheel_action = SliderMouseWheelAction::CommandDependent;
        }),
    );
    let canvas = point(px(300.0), px(150.0));
    wheel_over(&mut window, canvas, -1.0);
    let over_the_page = window.read(|view, _| indices(view));
    assert_ne!(over_the_page, [0], "the wheel did something over the page");
    let mut other = open_with(
        &mut app,
        PAGES,
        BookSetting::default(),
        false,
        configured(|slider| {
            slider.mouse_wheel_action = SliderMouseWheelAction::CommandDependent;
        }),
    );
    let at_other = track(&other)[1];
    wheel_over(&mut other, at_other, -1.0);
    other.read(|view, _| assert_eq!(indices(view), over_the_page));

    // The page's wheel is whatever it is bound to, and the bar follows it.
    // With the wheel bound to the last page, the page-turning bar still
    // turns pages and the dependent bar goes to the end.
    let rebind = |window: &mut TestAppWindow<ReaderView>| {
        let slot = |command| lt_input::Slot {
            command,
            variant: 0,
        };
        let mut overrides = lt_input::Overrides::new(lt_command::Preset::default());
        overrides.set(slot(CommandId::NextScrollPage), Vec::new());
        overrides.set(
            slot(CommandId::LastPage),
            vec![lt_input::Assignment {
                trigger: "WheelDown".parse().unwrap(),
                argument: None,
            }],
        );
        window.update(|view, window, cx| view.use_shortcuts(&overrides, window, cx));
    };
    let mut window = open(&mut app, PAGES, BookSetting::default(), false);
    rebind(&mut window);
    let at = track(&window)[1];
    wheel_over(&mut window, at, -1.0);
    window.read(|view, _| assert_eq!(indices(view), [1], "MovePage ignores the binding"));
    // A change applies to a window already open.
    window.update(|view, window, cx| {
        view.apply_slider_settings(
            configured(|slider| {
                slider.mouse_wheel_action = SliderMouseWheelAction::CommandDependent;
            }),
            window,
            cx,
        );
    });
    wheel_over(&mut window, at, -1.0);
    window.read(|view, _| assert_eq!(indices(view), [8], "the bar runs the page's binding"));
}

#[test]
fn a_linked_filmstrip_holds_the_page_until_the_pointer_is_let_go() {
    let open_linked = |app: &mut TestApp, linked: bool, strip: bool| {
        let mut window = open_with(
            app,
            PAGES,
            BookSetting {
                read_order: ReadOrder::LeftToRight,
                ..BookSetting::default()
            },
            false,
            configured(|slider| slider.is_linked_film_strip = linked),
        );
        if strip {
            window.update(|view, window, cx| {
                let on = CommandId::ToggleFilmstrip
                    .spec()
                    .invocation(Some(Argument::Toggle(ToggleMode::On)))
                    .unwrap();
                assert!(view.dispatch_filmstrip(on, window, cx));
            });
            window.draw();
        }
        window
    };
    let mid_drag = |window: &mut TestAppWindow<ReaderView>| {
        let [left, middle, _] = track(window);
        window.simulate_mouse_move(left);
        window.simulate_mouse_down(left, MouseButton::Left);
        window.simulate_event(gpui_kit::MouseMoveEvent {
            position: middle,
            modifiers: Modifiers::default(),
            pressed_button: Some(MouseButton::Left),
        });
        window.draw();
        middle
    };

    // Linked with the strip on screen: the thumb and the strip follow the
    // pointer and the page waits for the release.
    let mut app = TestApp::new();
    let mut window = open_linked(&mut app, true, true);
    window.update(|view, window, cx| {
        let play = CommandId::PlaySlideshow.spec().invocation(None).unwrap();
        assert!(view.dispatch_registered(play, window, cx));
        assert!(view.is_slideshow_playing());
    });
    let middle = mid_drag(&mut window);
    assert_eq!(thumb(&window), Some(4));
    window.read(|view, _| {
        assert_eq!(indices(view), [0], "the page has not moved");
        assert_eq!(view.filmstrip.selected, 4, "the strip has");
        assert_eq!(view.page_slider.held, Some(4));
        assert!(!view.is_slideshow_playing());
        assert!(!view.has_active_slideshow_timer());
    });
    window.simulate_mouse_up(middle, MouseButton::Left);
    window.draw();
    window.read(|view, _| {
        assert_eq!(indices(view), [4]);
        assert_eq!(view.page_slider.held, None);
    });
    assert_eq!(thumb(&window), Some(4));

    // A drag that returns to where it began changes nothing.
    let [left, middle, right] = track(&window);
    window.simulate_mouse_down(middle, MouseButton::Left);
    for at in [right, middle] {
        window.simulate_event(gpui_kit::MouseMoveEvent {
            position: at,
            modifiers: Modifiers::default(),
            pressed_button: Some(MouseButton::Left),
        });
    }
    let intent = window.read(|view, _| view.intent);
    window.simulate_mouse_up(middle, MouseButton::Left);
    window.read(|view, _| assert_eq!((indices(view), view.intent), (vec![4], intent)));

    // A release this window never sees ends the drag at its next move, and
    // the page still goes where the drag had reached.
    window.simulate_mouse_down(left, MouseButton::Left);
    window.simulate_event(gpui_kit::MouseMoveEvent {
        position: right,
        modifiers: Modifiers::default(),
        pressed_button: Some(MouseButton::Left),
    });
    window.read(|view, _| assert_eq!(indices(view), [4]));
    window.simulate_mouse_move(middle);
    window.draw();
    window.read(|view, _| {
        assert_eq!(indices(view), [8]);
        assert!(!view.page_slider.dragging);
    });

    // The keyboard always moves at once.
    key(&mut window, "home");
    window.read(|view, _| assert_eq!(indices(view), [0]));

    // Unlinking in the middle of a drag lets the page go at once, and the
    // release does not take it back to where the strip had held it.
    let mut window = open_linked(&mut app, true, true);
    let [left, middle, right] = track(&window);
    window.simulate_mouse_down(left, MouseButton::Left);
    let moved = |at| gpui_kit::MouseMoveEvent {
        position: at,
        modifiers: Modifiers::default(),
        pressed_button: Some(MouseButton::Left),
    };
    window.simulate_event(moved(middle));
    window.read(|view, _| assert_eq!(view.page_slider.held, Some(4)));
    window.update(|view, window, cx| {
        view.apply_slider_settings(
            configured(|slider| slider.is_linked_film_strip = false),
            window,
            cx,
        );
    });
    window.simulate_event(moved(right));
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.page_slider.held, None);
        assert_eq!(indices(view), [8]);
    });
    window.simulate_mouse_up(right, MouseButton::Left);
    window.draw();
    window.read(|view, _| assert_eq!(indices(view), [8]));
    assert_eq!(thumb(&window), Some(8));

    // Unlinked, or with no strip, every position asks for its page.
    for (linked, strip) in [(false, true), (true, false), (false, false)] {
        let mut window = open_linked(&mut app, linked, strip);
        let middle = mid_drag(&mut window);
        window.read(|view, _| {
            assert_eq!(indices(view), [4], "{linked} {strip}");
            assert_eq!(view.page_slider.held, None);
        });
        window.simulate_mouse_up(middle, MouseButton::Left);
    }
}

/// `AutoHideConfig`'s default hide delay.
const HIDE_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

fn hiding() -> SliderSettings {
    configured(|slider| slider.is_hide_page_slider = true)
}

/// Whether the bar is on screen, docked or up over the page.
fn shown(window: &mut TestAppWindow<ReaderView>) -> bool {
    window.update(|view, window, _| view.slider_shown(window))
}

fn overlaid(window: &mut TestAppWindow<ReaderView>) -> bool {
    window.update(|view, window, _| view.slider_overlaid(window))
}

/// The height of the area the page is fitted in, in device pixels.
fn canvas_height(window: &mut TestAppWindow<ReaderView>) -> f64 {
    window.draw();
    window.read(|view, _| view.transforms.centres.unwrap().0.height())
}

/// A point at `y` across the middle of the window.
fn at_height(window: &mut TestAppWindow<ReaderView>, y: f32) -> Point<Pixels> {
    let width = window.update(|_, window, _| window.viewport_size().width);
    point(width / 2.0, px(y))
}

fn bottom(window: &mut TestAppWindow<ReaderView>) -> f32 {
    window.update(|_, window, _| f32::from(window.viewport_size().height))
}

#[test]
fn a_hiding_slider_lies_over_the_page_and_shows_at_the_bottom_edge() {
    let mut app = TestApp::new();
    let mut docked = open(&mut app, PAGES, BookSetting::default(), false);
    let docked_canvas = canvas_height(&mut docked);
    let mut window = open_with(&mut app, PAGES, BookSetting::default(), false, hiding());
    let scale = window.update(|_, window, _| f64::from(window.scale_factor()));
    let height = bottom(&mut window);

    // The page takes the bar's height back, and the bar waits at the edge.
    assert!(overlaid(&mut window));
    assert_eq!(
        canvas_height(&mut window) - docked_canvas,
        f64::from(HEIGHT) * scale
    );
    assert!(!shown(&mut window));
    window.read(|view, _| assert_eq!(view.page_slider.height(), HEIGHT));

    // In the bottom edge's hit margin it comes up at once, over the page.
    let edge = at_height(&mut window, height - 1.0);
    window.simulate_mouse_move(edge);
    window.draw();
    assert!(shown(&mut window));
    assert_eq!(
        canvas_height(&mut window) - docked_canvas,
        f64::from(HEIGHT) * scale
    );

    // Over the bar, above the margin, it stays.
    let over_bar = at_height(&mut window, height - HEIGHT + 1.0);
    window.simulate_mouse_move(over_bar);
    window.draw();
    app.advance_clock(HIDE_DELAY * 3);
    window.draw();
    assert!(shown(&mut window));
    window.read(|view, _| assert!(view.page_slider.hovered));

    // Away from both, it goes once the hide delay has passed.
    let page = at_height(&mut window, height / 2.0);
    window.simulate_mouse_move(page);
    window.draw();
    app.advance_clock(HIDE_DELAY / 2);
    assert!(shown(&mut window));
    app.advance_clock(HIDE_DELAY);
    assert!(!shown(&mut window));

    // A pointer that leaves the window from the edge lets it go too.
    window.simulate_mouse_move(edge);
    window.draw();
    assert!(shown(&mut window));
    window.simulate_event(gpui_kit::MouseExitEvent {
        position: edge,
        pressed_button: None,
        modifiers: Modifiers::default(),
    });
    window.draw();
    app.advance_clock(HIDE_DELAY * 2);
    assert!(!shown(&mut window));
    window.read(|view, _| assert_eq!(view.page_slider.overlay.pointer, None));
}

#[test]
fn the_keyboard_and_a_drag_hold_the_overlaid_slider_up() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, PAGES, BookSetting::default(), false, hiding());
    let height = bottom(&mut window);

    // The track takes the keyboard, as F6 gives it: the bar comes up and
    // stays while it has it, and its keys work.
    window.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    window.draw();
    assert!(shown(&mut window));
    app.advance_clock(HIDE_DELAY * 3);
    window.draw();
    assert!(shown(&mut window));
    window.simulate_keystrokes("end");
    window.draw();
    assert_eq!(thumb(&window), Some(PAGES - 1));
    window.simulate_keystrokes("escape");
    window.draw();
    window.update(|view, window, _| assert!(view.focus.is_focused(window)));
    assert!(shown(&mut window));
    app.advance_clock(HIDE_DELAY * 2);
    assert!(!shown(&mut window));

    // A drag holds it wherever the pointer goes, and lets it go with the
    // button.
    let edge = at_height(&mut window, height - 1.0);
    window.simulate_mouse_move(edge);
    window.draw();
    assert!(shown(&mut window));
    let [start, middle, _] = track(&window);
    let away = at_height(&mut window, height / 2.0);
    window.simulate_mouse_move(middle);
    window.simulate_mouse_down(middle, MouseButton::Left);
    window.draw();
    assert_eq!(thumb(&window), Some(PAGES / 2));
    window.simulate_event(gpui_kit::MouseMoveEvent {
        position: point(start.x, away.y),
        modifiers: Modifiers::default(),
        pressed_button: Some(MouseButton::Left),
    });
    window.draw();
    app.advance_clock(HIDE_DELAY * 3);
    window.draw();
    assert!(shown(&mut window));
    // The left end is the book's end in its default right-to-left order.
    let left_end = if window.read(|view, _| view.slider_reversed()) {
        PAGES - 1
    } else {
        0
    };
    assert_eq!(thumb(&window), Some(left_end));
    window.simulate_mouse_up(away, MouseButton::Left);
    window.draw();
    assert!(shown(&mut window));
    app.advance_clock(HIDE_DELAY * 2);
    assert!(!shown(&mut window));
}

#[test]
fn the_slider_toggle_shows_a_hiding_slider_once() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, PAGES, BookSetting::default(), false, hiding());
    let run = |window: &mut TestAppWindow<ReaderView>, mode| {
        window.update(|view, window, cx| {
            assert!(view.dispatch_registered(toggle_invocation(mode), window, cx));
        });
        window.draw();
    };

    // On shows it for the hide delay, then the edge's rules take over.
    run(&mut window, ToggleMode::On);
    assert!(shown(&mut window));
    app.advance_clock(HIDE_DELAY * 2);
    assert!(!shown(&mut window));
    // Toggle flips it, and Off takes it away at once. The slider stays
    // enabled throughout.
    run(&mut window, ToggleMode::Toggle);
    assert!(shown(&mut window));
    run(&mut window, ToggleMode::Toggle);
    assert!(!shown(&mut window));
    run(&mut window, ToggleMode::On);
    run(&mut window, ToggleMode::Off);
    assert!(!shown(&mut window));
    window.read(|view, _| assert!(view.page_slider.visible));

    // A disabled slider that would hide comes back enabled, shown once.
    window.update(|view, window, cx| {
        view.apply_slider_settings(
            configured(|slider| {
                slider.is_hide_page_slider = true;
                slider.is_enabled = false;
            }),
            window,
            cx,
        );
    });
    window.draw();
    assert!(!shown(&mut window));
    run(&mut window, ToggleMode::Toggle);
    window.read(|view, _| assert!(view.page_slider.visible));
    assert!(shown(&mut window));
}

#[test]
fn the_hide_toggle_moves_the_slider_over_the_page_and_back() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, PAGES, BookSetting::default(), false);
    let spec = CommandId::ToggleHidePageSlider.spec();
    let invocation = spec.invocation(None).unwrap();
    let docked = canvas_height(&mut window);
    assert_eq!(spec.checked(&command_state(&window)), Some(false));
    assert_eq!(spec.enabled(&command_state(&window)), Ok(()));

    window.update(|view, window, cx| assert!(view.dispatch_registered(invocation, window, cx)));
    assert_eq!(spec.checked(&command_state(&window)), Some(true));
    assert!(overlaid(&mut window));
    assert!(canvas_height(&mut window) > docked);
    assert!(!shown(&mut window));

    window.update(|view, window, cx| assert!(view.dispatch_page_slider(invocation, window, cx)));
    assert_eq!(spec.checked(&command_state(&window)), Some(false));
    assert_eq!(canvas_height(&mut window), docked);
    assert!(shown(&mut window));

    // Without the slider there is nothing to hide.
    window.update(|view, window, cx| {
        assert!(view.dispatch_page_slider(toggle_invocation(ToggleMode::Off), window, cx));
        assert!(!view.dispatch_page_slider(invocation, window, cx));
    });
    assert_eq!(
        spec.enabled(&command_state(&window)),
        Err(lt_command::DisabledReason::NoSlider)
    );
}

#[test]
fn the_slider_hides_in_auto_hide_mode_which_follows_fullscreen() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, PAGES, BookSetting::default(), false);
    assert!(!overlaid(&mut window));
    window.update(|_, window, _| window.toggle_fullscreen());
    app.run_until_parked();
    window.draw();
    assert!(overlaid(&mut window));
    assert!(!shown(&mut window));

    // A host's word wins over fullscreen, until it gives it up.
    window.update(|view, _, cx| view.set_auto_hide_mode(Some(false), cx));
    assert!(!overlaid(&mut window));
    window.draw();
    assert!(shown(&mut window));
    window.update(|view, _, cx| view.set_auto_hide_mode(Some(false), cx));
    window.update(|view, _, cx| view.set_auto_hide_mode(None, cx));
    assert!(overlaid(&mut window));
    window.update(|_, window, _| window.toggle_fullscreen());
    app.run_until_parked();
    assert!(!overlaid(&mut window));
    window.update(|view, _, cx| view.set_auto_hide_mode(Some(true), cx));
    assert!(overlaid(&mut window));

    // With the setting off, auto-hide mode leaves the slider docked; with
    // `IsHidePageSlider` it lies over the page at `Slider.Opacity`.
    window.update(|view, window, cx| {
        view.apply_slider_settings(
            configured(|slider| slider.is_hide_page_slider_in_auto_hide_mode = false),
            window,
            cx,
        );
        assert!(!view.slider_overlaid(window));
        view.apply_slider_settings(
            configured(|slider| {
                slider.is_hide_page_slider = true;
                slider.opacity = 0.4;
            }),
            window,
            cx,
        );
        assert_eq!(
            view.slider_placement(window),
            ChromePlacement::Overlay { opacity: 0.4 }
        );
    });
}

#[test]
fn the_filmstrip_lies_over_the_page_with_an_overlaid_slider() {
    let mut app = TestApp::new();
    let (mut window, _, _) = open_scheduled(&mut app);
    let strip = CommandId::ToggleFilmstrip
        .spec()
        .invocation(Some(Argument::Toggle(ToggleMode::On)))
        .unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(strip, window, cx)));
    let docked = canvas_height(&mut window);
    window.update(|view, window, cx| {
        assert!(view.filmstrip_shown(window));
        view.apply_slider_settings(hiding(), window, cx);
    });
    // The page takes back the bar's and the strip's heights, and the strip
    // waits with the bar.
    let strip_height = window.read(|view, _| view.filmstrip.docked_height());
    let scale = window.update(|_, window, _| f64::from(window.scale_factor()));
    assert!(
        (canvas_height(&mut window) - docked - f64::from(HEIGHT + strip_height) * scale).abs()
            < 1e-6
    );
    window.update(|view, window, _| assert!(!view.filmstrip_shown(window)));

    // The edge brings both up, the strip above the bar.
    let height = bottom(&mut window);
    let edge = at_height(&mut window, height - 1.0);
    window.simulate_mouse_move(edge);
    window.draw();
    window.update(|view, window, _| {
        assert!(view.slider_shown(window));
        assert!(view.filmstrip_shown(window));
        assert_eq!(view.slider_drawn_height(window), HEIGHT);
        assert_eq!(view.slider_docked_height(window), 0.0);
    });

    // Over the strip, the bar stays up.
    let over_strip = at_height(&mut window, height - HEIGHT - strip_height / 2.0);
    window.simulate_mouse_move(over_strip);
    window.draw();
    window.read(|view, _| assert!(view.filmstrip.hovered));
    app.advance_clock(HIDE_DELAY * 3);
    window.draw();
    assert!(shown(&mut window));

    // The strip's keyboard holds the bar up too.
    window.update(|view, window, cx| view.filmstrip.focus.focus(window, cx));
    let page = at_height(&mut window, height / 3.0);
    window.simulate_mouse_move(page);
    window.draw();
    app.advance_clock(HIDE_DELAY * 3);
    window.draw();
    assert!(shown(&mut window));
    window.update(|view, window, cx| view.focus.focus(window, cx));
    window.draw();
    app.advance_clock(HIDE_DELAY * 2);
    window.update(|view, window, _| {
        assert!(!view.slider_shown(window));
        assert!(!view.filmstrip_shown(window));
    });
}

#[test]
fn the_overlaid_bar_keeps_clicks_and_the_wheel_from_the_page_under_it() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, PAGES, BookSetting::default(), false, hiding());
    let height = bottom(&mut window);
    window.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    window.draw();
    assert!(shown(&mut window));
    // A click on the bar beside its track leaves the keyboard on the track:
    // the page under the bar never sees it.
    let width = window.update(|_, window, _| f32::from(window.viewport_size().width));
    let beside = point(px(width - 4.0), px(height - HEIGHT / 2.0));
    press(&mut window, beside);
    window.update(|view, window, _| {
        assert!(view.page_slider.focus.is_focused(window));
        assert!(!view.focus.is_focused(window));
    });
    // A notch down over the bar turns one page.
    wheel_over(&mut window, beside, -1.0);
    window.read(|view, _| assert_eq!(indices(view), [1]));
}

#[test]
fn a_key_press_keeps_the_overlaid_slider_up() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, PAGES, BookSetting::default(), false, hiding());
    let height = bottom(&mut window);
    let edge = at_height(&mut window, height - 1.0);
    window.simulate_mouse_move(edge);
    window.draw();
    assert!(shown(&mut window));
    let page = at_height(&mut window, height / 2.0);
    window.simulate_mouse_move(page);
    window.draw();
    // Typing just before the hide delay runs out starts it again.
    app.advance_clock(HIDE_DELAY * 4 / 5);
    window.simulate_keystroke("x");
    app.advance_clock(HIDE_DELAY / 2);
    assert!(shown(&mut window));
    app.advance_clock(HIDE_DELAY);
    assert!(!shown(&mut window));
}

#[test]
fn a_bar_that_hides_forgets_the_pointer_that_was_over_it() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, PAGES, BookSetting::default(), false, hiding());
    let height = bottom(&mut window);
    let edge = at_height(&mut window, height - 1.0);
    window.simulate_mouse_move(edge);
    window.draw();
    let over_bar = at_height(&mut window, height - HEIGHT + 1.0);
    window.simulate_mouse_move(over_bar);
    window.draw();
    window.read(|view, _| assert!(view.page_slider.hovered));
    // The pointer leaves the window straight from the bar, and the bar goes.
    window.simulate_event(gpui_kit::MouseExitEvent {
        position: over_bar,
        pressed_button: None,
        modifiers: Modifiers::default(),
    });
    // Hovers the bar never got to clear, as when it goes from under a
    // pointer that does not move.
    window.update(|view, _, _| {
        view.page_slider.hovered = true;
        view.filmstrip.hovered = true;
    });
    app.advance_clock(HIDE_DELAY * 2);
    window.draw();
    assert!(!shown(&mut window));
    window.read(|view, _| assert!(!view.page_slider.hovered && !view.filmstrip.hovered));
    // Back over the page, nothing brings it up.
    let page = at_height(&mut window, height / 2.0);
    window.simulate_mouse_move(page);
    window.draw();
    app.advance_clock(HIDE_DELAY);
    assert!(!shown(&mut window));
}
