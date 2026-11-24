use std::sync::{Arc, Mutex};

use gpui_kit::{
    Bounds, Element as _, IntoElement as _, Keystroke, MouseButton, Point, TestApp, TestAppWindow,
    WindowBounds, WindowOptions, point, size,
};
use lt_command::{ReaderState, WindowState};
use lt_core::{
    book_setting::{BookSetting, PageMode, PageSortMode},
    locator::DecodeMember,
    page_order::{PageGeneration, PageListing, PageOrder},
    reading::Turn,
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
            .page_slider_track(scale, index, ink, view.appearance.surface(), colors, cx)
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
    let ltr = Scale::new(count, ReadOrder::LeftToRight);
    let rtl = Scale::new(count, ReadOrder::RightToLeft);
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
    let one = Scale::new(NonZeroUsize::MIN, ReadOrder::RightToLeft);
    assert_eq!(
        (one.position(0), one.index_at(0.0), one.index_at(1.0)),
        (1.0, 0, 0)
    );
    assert_eq!(
        Scale::new(NonZeroUsize::MIN, ReadOrder::LeftToRight).position(0),
        0.0
    );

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
        };
        view.apply(Ok(stale), window, cx);
        assert_eq!(indices(view), [5, 4]);
        assert_eq!(
            view.notice.as_ref().map(|notice| notice.text),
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
