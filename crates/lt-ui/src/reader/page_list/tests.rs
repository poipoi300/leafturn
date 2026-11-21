use std::{borrow::Cow, fs, sync::Mutex};

use gpui_kit::{
    Bounds, MouseButton, TestApp, TestAppWindow, WindowBounds, WindowOptions, point, size,
};
use lt_core::{
    book_setting::PageSortMode,
    page_order::{PageGeneration, PageHandle, PageOrder},
};

use super::*;
use crate::reader::{
    LoadedPage, PageLoader, ReaderOptions, ThemeSource,
    tests::{indices, page},
};

#[derive(Clone)]
struct Listing {
    count: u32,
    generation: PageGeneration,
    order: PageOrder,
    labels: Arc<Mutex<Vec<usize>>>,
}

impl Listing {
    fn name(&self, slot: usize) -> String {
        if slot == 1 || slot == self.order.len() - 1 {
            "duplicate.png".into()
        } else {
            format!("page {:06}.png", self.order.len() - slot)
        }
    }
}

impl PageListing for Listing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        let slot = self.generation.slot(handle)?;
        self.labels.lock().unwrap().push(slot);
        Some(self.name(slot).into())
    }
}

struct Loader {
    listing: Listing,
    decodes: Arc<Mutex<Vec<usize>>>,
}

impl PageLoader for Loader {
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
        let handle = self.listing.order.request(index).unwrap().handle();
        let slot = self.listing.generation.slot(handle).unwrap();
        self.decodes.lock().unwrap().push(slot);
        let mut result = page(slot);
        result.name = self.listing.name(slot);
        Ok(result)
    }

    fn sort(&mut self, mode: PageSortMode, index: usize) -> Option<usize> {
        let listing = &self.listing;
        let handle = listing.order.request(index)?.handle();
        let mut order = PageOrder::new(listing.generation, (0..listing.count).collect());
        if mode == PageSortMode::FileName {
            order.reorder(|a, b| {
                listing
                    .name(*a as usize)
                    .cmp(&listing.name(*b as usize))
                    .then(a.cmp(b))
            });
        }
        self.listing.order = order;
        self.listing.order.ordinal(handle)
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.listing.clone()))
    }
}

fn open(
    app: &mut TestApp,
    count: u32,
    width: f32,
) -> (TestAppWindow<ReaderView>, Listing, Arc<Mutex<Vec<usize>>>) {
    let generation = PageGeneration::fresh();
    let listing = Listing {
        count,
        generation,
        order: PageOrder::new(generation, (0..count).collect()),
        labels: Arc::default(),
    };
    let decodes = Arc::new(Mutex::new(Vec::new()));
    let loader = Loader {
        listing: listing.clone(),
        decodes: decodes.clone(),
    };
    let window = app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(width), px(288.0)),
            ))),
            ..WindowOptions::default()
        },
        |window, cx| {
            ReaderView::with_loader(
                "Page list fixture".into(),
                ReaderOptions::default(),
                move || Ok((usize::try_from(count).unwrap().try_into().unwrap(), loader)),
                window,
                cx,
            )
        },
    );
    (window, listing, decodes)
}

fn jump(view: &mut ReaderView, number: usize, window: &mut Window, cx: &mut Context<ReaderView>) {
    let command = CommandId::JumpPage
        .spec()
        .invocation(Some(Argument::PageNumber(number)))
        .unwrap();
    assert!(view.dispatch_jump(command, window, cx));
}

fn selected(window: &TestAppWindow<ReaderView>, index: usize, handle: PageHandle) {
    window.read(|view, _| {
        assert_eq!(view.page_list.selected, index);
        assert_eq!(view.page_list.cursor, index);
        let order = view.page_list.listing.as_ref().unwrap().order();
        assert_eq!(order.request(index).unwrap().handle(), handle);
        assert_eq!(indices(view), [index]);
    });
}

#[test]
fn page_list_selects_the_requested_occurrence_and_follows_reader_turns() {
    let mut app = TestApp::new();
    let (mut window, listing, decodes) = open(&mut app, 100, 900.0);
    let handle = |slot| listing.generation.handle(slot);
    assert_eq!(listing.name(1), listing.name(99));

    window.simulate_keystroke("p");
    window.update(|view, window, _| {
        assert!(view.page_list.open);
        assert!(view.page_list.focus.is_focused(window));
    });
    window.simulate_keystrokes("down enter");
    selected(&window, 1, handle(1));
    window.update(|view, window, _| assert!(view.focus.is_focused(window)));

    window.simulate_keystrokes("f6 end");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.page_list.selected, 1);
        assert_eq!(view.page_list.cursor, 99);
        assert_eq!(view.page_list.scroll.is_scrolled_to_end(), Some(true));
    });
    window.simulate_keystroke("enter");
    selected(&window, 99, handle(99));
    assert_eq!(*decodes.lock().unwrap(), [0, 1, 99]);

    window.simulate_keystroke("2");
    window.draw();
    selected(&window, 1, handle(99));
    window.read(|view, _| {
        assert!(view.page_list.scroll.0.borrow().base_handle.offset().y > px(-ROW_HEIGHT * 2.0));
    });
    window.simulate_keystroke("left");
    selected(&window, 0, handle(1));
    window.draw();
    window.read(|view, _| {
        assert_eq!(
            view.page_list.scroll.0.borrow().base_handle.offset().y,
            px(0.0)
        )
    });

    window.update(|view, window, cx| jump(view, 99, window, cx));
    window.simulate_keystroke("right");
    selected(&window, 99, handle(0));
    window.draw();
    window.read(|view, _| assert_eq!(view.page_list.scroll.is_scrolled_to_end(), Some(true)));
    window.simulate_keystrokes("f6 home up enter");
    selected(&window, 0, handle(1));
    window.simulate_keystrokes("f6 escape");
    window.update(|view, window, _| {
        assert!(!view.page_list.open);
        assert!(view.focus.is_focused(window));
    });
}

#[test]
fn a_row_activation_queued_behind_sort_still_jumps_to_its_occurrence() {
    let mut app = TestApp::new();
    let (mut window, listing, _) = open(&mut app, 100, 900.0);
    window.simulate_keystroke("p");
    window.update(|view, window, cx| {
        let old = view
            .page_list
            .listing
            .as_ref()
            .unwrap()
            .order()
            .request(99)
            .unwrap();
        let sort = CommandId::SortPagesByName.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(sort, window, cx));
        view.activate_page(99, old, window, cx);
    });
    selected(&window, 1, listing.generation.handle(99));
}

#[test]
fn a_row_press_is_not_transferred_to_its_replacement_after_a_sort() {
    let mut app = TestApp::new();
    let (mut window, listing, _) = open(&mut app, 100, 900.0);
    window.simulate_keystrokes("p down enter");
    selected(&window, 1, listing.generation.handle(1));
    window.draw();
    let second_row = window.read(|view, _| {
        let bounds = view.page_list.scroll.0.borrow().base_handle.bounds();
        point(bounds.center().x, bounds.top() + px(ROW_HEIGHT * 1.5))
    });
    window.simulate_mouse_move(second_row);
    window.simulate_mouse_down(second_row, MouseButton::Left);
    window.update(|view, window, cx| {
        let sort = CommandId::SortPagesByName.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(sort, window, cx));
    });
    window.draw();
    window.simulate_mouse_up(second_row, MouseButton::Left);
    selected(&window, 0, listing.generation.handle(1));
    window.simulate_click(second_row, MouseButton::Left);
    selected(&window, 1, listing.generation.handle(99));
}

#[test]
fn a_large_page_list_only_requests_viewport_rows_and_leaves_decoding_idle() {
    let mut app = TestApp::new();
    let (mut window, listing, decodes) = open(&mut app, 100_000, 900.0);
    window.simulate_keystroke("p");
    window.draw();
    let panel_pointer = point(px(725.0), px(140.0));
    for expected_area in [0..200, 900..1100, 1900..2100] {
        if expected_area.start > 0 {
            window.simulate_scroll(panel_pointer, point(px(0.0), px(-32_000.0)));
        }
        listing.labels.lock().unwrap().clear();
        window.draw();
        let labels = listing.labels.lock().unwrap();
        // UniformList measures row zero before laying out the visible range.
        assert!(
            labels.iter().any(|slot| expected_area.contains(slot)),
            "{labels:?}"
        );
        assert!(
            labels
                .iter()
                .all(|slot| *slot == 0 || expected_area.contains(slot)),
            "{labels:?}"
        );
        assert!(labels.len() <= 10, "{} metadata requests", labels.len());
    }
    assert_eq!(*decodes.lock().unwrap(), [0]);

    window.simulate_keystrokes("end down pageup pagedown");
    window.draw();
    window.read(|view, _| assert_eq!(view.page_list.cursor, 99_999));
    window.simulate_keystroke("space");
    assert_eq!(*decodes.lock().unwrap(), [0, 99_999]);
    window.simulate_keystrokes("f6 home");
    window.draw();
    window.simulate_click(panel_pointer, MouseButton::Left);
    assert!(decodes.lock().unwrap().last().is_some_and(|&slot| slot < 5));
}

#[test]
fn the_pages_button_fits_across_the_compact_toolbar_breakpoint() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("reader.json");
    fs::write(&file, include_bytes!("../../../data/reader-themes.json")).unwrap();
    for width in [570.0, 680.0, 799.0, 800.0] {
        let mut app = TestApp::new();
        let (mut window, _, _) = open(&mut app, 3, width);
        window.update(|view, window, cx| {
            view.select_theme(ThemeSource::File(file.clone()), window, cx);
            view.select_theme(ThemeSource::Safe, window, cx);
        });
        window.simulate_keystroke("2");
        window.draw();
        let pages = point(px(width - 26.0), px(24.0));
        window.simulate_mouse_move(pages);
        window.simulate_click(pages, MouseButton::Left);
        window.read(|view, _| assert!(view.page_list.open, "Pages at {width}px"));
    }
}
