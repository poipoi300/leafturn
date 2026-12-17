use std::{cell::RefCell, num::NonZeroUsize, rc::Rc};

use gpui_kit::{AnyWindowHandle, TestApp, TestAppWindow};
use lt_command::Invocation;
use lt_core::{
    book_setting::{BookSetting, ReadOrder},
    page_order::PageGeneration,
};

use super::*;
use crate::reader::{CommandHost, ReaderOptions, install_command_host, tests::listed};

const PAGES: usize = 9;

#[test]
fn marks_follow_their_pages_into_each_order_and_repeats_count_as_entries() {
    let generation = PageGeneration::fresh();
    let mut order = PageOrder::new(generation, (0..5).collect());
    let handle = |order: &PageOrder, index| order.request(index).unwrap().handle();
    let (one, three) = (handle(&order, 1), handle(&order, 3));
    let marks = PlaylistMarks::new([three, one, three]);
    assert_eq!(marks.handles(), [three, one, three]);
    let mapped = marks.slider_marks(&order);
    assert_eq!(mapped.pages(), [1, 3]);
    assert_eq!(mapped.track_positions(false), [0.25, 0.75]);
    // The same order is mapped once.
    assert!(Arc::ptr_eq(
        &marks.ordinals(&order),
        &marks.ordinals(&order)
    ));

    // Sorted the other way, the pages keep their marks at their new places.
    order.reorder(|a, b| b.cmp(a));
    assert_eq!(marks.slider_marks(&order).pages(), [1, 3]);
    assert_eq!(handle(&order, 1), three);
    order.reorder(|a, b| (a % 2, a).cmp(&(b % 2, b)));
    // 0, 2, 4, 1, 3
    assert_eq!(marks.slider_marks(&order).pages(), [3, 4]);

    // A handle of another book is not a page of this one.
    let other = PageOrder::new(PageGeneration::fresh(), (0..5).collect());
    let stranger = PlaylistMarks::new([handle(&other, 0)]);
    assert!(stranger.slider_marks(&order).pages().is_empty());
    assert!(
        PlaylistMarks::default()
            .slider_marks(&order)
            .pages()
            .is_empty()
    );
}

/// An application that marks the reader's pages at `pages`, in the order
/// the reader first listed them.
struct Marking {
    pages: Vec<usize>,
    marks: RefCell<Option<Arc<PlaylistMarks>>>,
}

impl CommandHost for Rc<Marking> {
    fn runs(&self, _: CommandId) -> bool {
        false
    }

    fn describe(&self, _: gpui_kit::WindowId, _: &mut ReaderState, _: &App) {}

    fn run(&self, _: Invocation, _: AnyWindowHandle, _: &mut App) {}

    fn playlist_marks(&self, _: gpui_kit::WindowId, _: &App) -> Option<Arc<PlaylistMarks>> {
        self.marks.borrow().clone()
    }
}

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

fn open(app: &mut TestApp, read_order: ReadOrder, pages: &[usize]) -> TestAppWindow<ReaderView> {
    let host = Rc::new(Marking {
        pages: pages.to_vec(),
        marks: RefCell::default(),
    });
    app.update(|cx| install_command_host(Rc::clone(&host), cx));
    let book = listed(u32::try_from(PAGES).unwrap());
    let options = ReaderOptions {
        book: BookSetting {
            read_order,
            ..BookSetting::default()
        },
        ..ReaderOptions::default()
    };
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Playlist".into(),
            options,
            move || Ok((NonZeroUsize::new(PAGES).unwrap(), book)),
            window,
            cx,
        )
    });
    settle(app, &mut window);
    window.read(|view, _| {
        let order = view.page_list.listing.as_ref().unwrap().order();
        let handles = host
            .pages
            .iter()
            .map(|&index| order.request(index).unwrap().handle());
        *host.marks.borrow_mut() = Some(Arc::new(PlaylistMarks::new(handles)));
    });
    window.draw();
    window
}

fn ticks(window: &mut TestAppWindow<ReaderView>) -> Vec<f32> {
    window.update(|view, window, cx| view.playlist_ticks(window, cx))
}

fn state(window: &mut TestAppWindow<ReaderView>) -> (bool, bool) {
    window.update(|view, window, cx| {
        let book = view.command_state(window, cx).book.unwrap();
        (book.has_playlist_marks, book.playlist_page)
    })
}

fn current(window: &mut TestAppWindow<ReaderView>) -> usize {
    window.read(|view, _| view.playlist_page_index().unwrap())
}

#[test]
fn the_slider_draws_the_marks_and_the_registry_hears_of_them() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReadOrder::LeftToRight, &[2, 6, 6]);
    assert_eq!(ticks(&mut window), [0.25, 0.75]);
    assert_eq!(state(&mut window), (true, false));

    let mut app = TestApp::new();
    let mut window = open(&mut app, ReadOrder::RightToLeft, &[2]);
    assert_eq!(
        ticks(&mut window),
        [0.75],
        "a right-to-left slider starts at the right end"
    );

    // Without marks the slider draws none and the moves have nothing to go to.
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReadOrder::LeftToRight, &[]);
    assert!(ticks(&mut window).is_empty());
    assert_eq!(state(&mut window), (false, false));
    assert!(
        !window.update(|view, window, cx| {
            view.move_to_playlist_mark(Direction::Forward, window, cx)
        })
    );
}

#[test]
fn the_in_book_moves_jump_to_the_nearest_mark_and_stop_at_the_last() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReadOrder::LeftToRight, &[2, 6]);
    let step = |app: &mut TestApp, window: &mut TestAppWindow<ReaderView>, direction| {
        let moved =
            window.update(|view, window, cx| view.move_to_playlist_mark(direction, window, cx));
        settle(app, window);
        moved
    };
    assert_eq!(current(&mut window), 0);
    assert!(step(&mut app, &mut window, Direction::Forward));
    assert_eq!(current(&mut window), 2);
    assert_eq!(state(&mut window), (true, true));
    let at_two = window.read(|view, _| view.playlist_page());
    assert_eq!(
        at_two,
        window.read(|view, _| view
            .page_list
            .listing
            .as_ref()
            .unwrap()
            .order()
            .request(2)
            .map(PageRequest::handle))
    );
    assert!(step(&mut app, &mut window, Direction::Forward));
    assert_eq!(current(&mut window), 6);
    assert!(
        !step(&mut app, &mut window, Direction::Forward),
        "the default parameter does not wrap"
    );
    assert_eq!(current(&mut window), 6);
    assert!(step(&mut app, &mut window, Direction::Backward));
    assert_eq!(current(&mut window), 2);
    assert!(!step(&mut app, &mut window, Direction::Backward));
    assert_eq!(current(&mut window), 2);
    // A right-to-left book moves by page number as well; only the slider
    // is mirrored.
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReadOrder::RightToLeft, &[2, 6]);
    assert!(step(&mut app, &mut window, Direction::Forward));
    assert_eq!(current(&mut window), 2);
}
