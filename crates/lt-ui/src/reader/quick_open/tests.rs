use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use crate::reader::TOOLBAR_HEIGHT;
use gpui_kit::{EntityInputHandler as _, MouseButton, TestApp, TestAppWindow, point};
use lt_core::{
    book_setting::PageSortMode,
    page_order::{PageGeneration, PageHandle, PageListing, PageOrder},
};

use super::{search::tests::QUERY_BUDGET, *};
use crate::reader::{
    HistoryHost, LoadedPage, PageLoader, ReaderOptions, install_history_host,
    tests::{indices, page},
    theme::chrome_contrast::{BUILT_INS, contrast, over, theme},
};

const PAGES: usize = 5;

/// Page labels by position: `img_00000.jpg` for the first page.
#[derive(Clone)]
struct Listing(PageOrder);

impl PageListing for Listing {
    fn order(&self) -> &PageOrder {
        &self.0
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        Some(format!("img_{:05}.jpg", handle.key() & 0xFFFF_FFFF).into())
    }
}

struct Listed(Listing);

impl PageLoader for Listed {
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
        Ok(page(index))
    }

    fn sort(&mut self, _: PageSortMode, index: usize) -> Option<usize> {
        Some(index)
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.0.clone()))
    }
}

/// What the application is asked to open.
#[derive(Clone, Default)]
struct Opened(Rc<RefCell<Vec<i64>>>);

/// The library's recent books: what it lists, or why it cannot, and whether
/// reopening a book is refused.
#[derive(Clone, Default)]
struct Shelf {
    books: Vec<RecentBook>,
    opened: Opened,
    broken: bool,
    refuse: Rc<Cell<bool>>,
}

impl HistoryHost for Shelf {
    fn recent(&self, _: &App) -> Result<Vec<RecentBook>, String> {
        if self.broken {
            return Err("the library is locked".into());
        }
        Ok(self.books.clone())
    }

    fn reopen(&self, book: &RecentBook, _: AnyWindowHandle, _: &mut App) -> Result<(), String> {
        if self.refuse.get() {
            return Err("it was moved".into());
        }
        self.opened.0.borrow_mut().push(book.key);
        Ok(())
    }
}

/// The application's bookmarks and playlists.
#[derive(Clone, Default)]
struct Desk {
    items: Vec<QuickOpenItem>,
    opened: Opened,
    broken: bool,
    refuse: Rc<Cell<bool>>,
    delay: std::time::Duration,
    snapshot_delay: std::time::Duration,
}

impl QuickOpenHost for Desk {
    fn snapshot(&self, cx: &App) -> Task<QuickOpenLibrary> {
        let snapshot = QuickOpenLibrary {
            recent: history::library(cx).map_or_else(|| Ok(Vec::new()), |host| host.recent(cx)),
            items: if self.broken {
                Err("no\u{7}library".into())
            } else {
                Ok(self.items.clone())
            },
        };
        if self.snapshot_delay.is_zero() {
            Task::ready(snapshot)
        } else {
            let ready = cx.background_executor().timer(self.snapshot_delay);
            cx.background_executor().spawn(async move {
                ready.await;
                snapshot
            })
        }
    }

    fn prepare(
        &self,
        selection: QuickOpenSelection,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Task<Result<QuickOpenCommit, String>> {
        let commit: QuickOpenCommit = match selection {
            QuickOpenSelection::Recent(book) => {
                let host = history::library(cx).unwrap();
                Box::new(move |cx| host.reopen(&book, window, cx))
            }
            QuickOpenSelection::Item(item) => {
                if self.refuse.get() {
                    return Task::ready(Err("the bookmark is stale".into()));
                }
                let opened = self.opened.clone();
                Box::new(move |_| {
                    opened.0.borrow_mut().push(item.key);
                    Ok(())
                })
            }
        };
        if self.delay.is_zero() {
            Task::ready(Ok(commit))
        } else {
            let ready = cx.background_executor().timer(self.delay);
            cx.spawn(async move |_| {
                ready.await;
                Ok(commit)
            })
        }
    }
}

fn book(key: i64, name: &str, unreachable: Option<Unreachable>) -> RecentBook {
    RecentBook {
        key,
        name: name.into(),
        path: Some(PathBuf::from(format!("/books/{name}"))),
        page: None,
        unreachable,
    }
}

fn item(collection: Collection, key: i64, name: &str, detail: &str) -> QuickOpenItem {
    QuickOpenItem {
        collection,
        key,
        name: name.into(),
        detail: detail.into(),
        unreachable: None,
    }
}

fn shelf() -> Shelf {
    Shelf {
        books: vec![
            book(1, "Vinland Saga v01.cbz", None),
            book(2, "Berserk v03.cbz", Some(Unreachable::Missing)),
            book(3, "Yotsuba v02.cbz", None),
        ],
        ..Shelf::default()
    }
}

fn desk() -> Desk {
    Desk {
        items: vec![
            item(
                Collection::Bookmark,
                10,
                "Berserk - Chapter 1",
                "/reading/b1",
            ),
            item(Collection::Playlist, 11, "Favourite spreads", "Playlist 4"),
        ],
        ..Desk::default()
    }
}

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

/// A five-page book, with a page list when `listed`, in an active window.
fn open(app: &mut TestApp, listed: bool) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(move |window, cx| {
        if listed {
            let listing = Listing(PageOrder::new(PageGeneration::fresh(), (0..5).collect()));
            ReaderView::with_loader(
                "Quick open".into(),
                ReaderOptions::default(),
                move || Ok((PAGES.try_into().unwrap(), Listed(listing))),
                window,
                cx,
            )
        } else {
            ReaderView::with_options(
                "Quick open".into(),
                ReaderOptions::default(),
                || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        }
    });
    // Focus events reach a field only in the window the user is typing in.
    window.update(|_, window, _| window.activate_window());
    settle(app, &mut window);
    window
}

/// A listed reader with both hosts installed, quick-open open.
fn opened() -> (TestApp, TestAppWindow<ReaderView>, Shelf, Desk) {
    let mut app = TestApp::new();
    let (shelf, desk) = (shelf(), desk());
    app.update(|cx| {
        install_history_host(shelf.clone(), cx);
        install_quick_open_host(desk.clone(), cx);
    });
    let mut window = open(&mut app, true);
    window.simulate_keystroke("ctrl-g");
    window.draw();
    assert!(window.read(|view, _| view.quick_open_open()));
    (app, window, shelf, desk)
}

fn rows(window: &TestAppWindow<ReaderView>) -> (Vec<QuickOpenRow>, usize) {
    window.read(|view, _| view.quick_open_rows())
}

fn labels(window: &TestAppWindow<ReaderView>) -> Vec<String> {
    rows(window).0.into_iter().map(|row| row.label).collect()
}

fn categories(window: &TestAppWindow<ReaderView>) -> Vec<Category> {
    rows(window).0.into_iter().map(|row| row.category).collect()
}

fn field(window: &mut TestAppWindow<ReaderView>) -> String {
    window.read(|view, cx| view.quick_open.field().read(cx).value().to_string())
}

fn message(window: &TestAppWindow<ReaderView>) -> Option<String> {
    window.read(|view, _| view.quick_open_message())
}

fn is_open(window: &TestAppWindow<ReaderView>) -> bool {
    window.read(|view, _| view.quick_open_open())
}

fn page_focused(window: &mut TestAppWindow<ReaderView>) -> bool {
    window.update(|view, window, _| view.focus.is_focused(window))
}

fn retype(window: &mut TestAppWindow<ReaderView>, text: &str) {
    window.simulate_keystroke(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    window.simulate_input(text);
    window.draw();
}

#[test]
fn quick_open_lists_every_source_in_order_and_ranks_what_is_typed() {
    let (_app, mut window, _, _) = opened();
    let page_labels = ["img_00000.jpg", "img_00001.jpg", "img_00002.jpg"];
    let listed = labels(&window);
    assert_eq!(listed.len(), 3 + 2 + PAGES);
    assert_eq!(
        &listed[..5],
        [
            "Vinland Saga v01.cbz",
            "Berserk v03.cbz",
            "Yotsuba v02.cbz",
            "Berserk - Chapter 1",
            "Favourite spreads"
        ]
    );
    assert_eq!(&listed[5..8], page_labels);
    assert_eq!(
        categories(&window),
        [
            Category::History,
            Category::History,
            Category::History,
            Category::Bookmark,
            Category::Playlist,
            Category::Page,
            Category::Page,
            Category::Page,
            Category::Page,
            Category::Page
        ]
    );
    assert_eq!(rows(&window).1, 0);

    window.simulate_input("vin");
    window.draw();
    let (found, _) = rows(&window);
    assert_eq!(found[0].label, "Vinland Saga v01.cbz");
    assert_eq!(found[0].highlights, [0, 1, 2]);
    assert_eq!(found[0].detail, "/books/Vinland Saga v01.cbz");

    // A leading filter keeps one category, and a bare number names its page.
    retype(&mut window, "p: 3");
    assert_eq!(categories(&window)[0], Category::Page);
    assert_eq!(labels(&window)[0], "img_00002.jpg");
    retype(&mut window, "b:");
    assert_eq!(labels(&window), ["Berserk - Chapter 1"]);
    retype(&mut window, "zzzz");
    assert!(rows(&window).0.is_empty());
    assert_eq!(rows(&window).1, 0);
    // Keys with nothing listed move nothing.
    window.simulate_keystroke("down");
    window.simulate_keystroke("enter");
    assert!(is_open(&window));
    window.draw();
}

#[test]
fn the_keyboard_walks_the_list_and_stops_at_its_ends() {
    let (_app, mut window, _, _) = opened();
    let last = rows(&window).0.len() - 1;
    let cursor = |window: &mut TestAppWindow<ReaderView>, key: &str| {
        window.simulate_keystroke(key);
        window.draw();
        rows(window).1
    };
    assert_eq!(cursor(&mut window, "down"), 1);
    assert_eq!(cursor(&mut window, "up"), 0);
    assert_eq!(cursor(&mut window, "up"), 0);
    assert_eq!(cursor(&mut window, "pagedown"), VISIBLE_ROWS);
    assert_eq!(cursor(&mut window, "pagedown"), last);
    assert_eq!(cursor(&mut window, "down"), last);
    assert_eq!(cursor(&mut window, "pageup"), last - VISIBLE_ROWS);
    assert_eq!(cursor(&mut window, "end"), last);
    assert_eq!(cursor(&mut window, "home"), 0);
    // Tab stays inside, and typing starts from the top again.
    assert_eq!(cursor(&mut window, "tab"), 0);
    assert!(is_open(&window));
    window.simulate_keystroke("down");
    window.simulate_input("e");
    assert_eq!(rows(&window).1, 0);
}

#[test]
fn enter_jumps_to_a_page_and_opens_a_book_or_an_item_through_the_application() {
    let (mut app, mut window, shelf, desk) = opened();

    // A page: quick-open closes and the reader goes there.
    retype(&mut window, "p: 3");
    window.simulate_keystroke("enter");
    assert!(!is_open(&window));
    settle(&mut app, &mut window);
    assert_eq!(window.read(|view, _| indices(view)), [2]);
    assert!(page_focused(&mut window));

    // A recent book: the library reopens it once this update is over.
    window.simulate_keystroke("ctrl-g");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(*shelf.opened.0.borrow(), [1]);
    assert!(!is_open(&window));
    assert!(page_focused(&mut window));

    // A bookmark.
    window.simulate_keystroke("ctrl-g");
    window.simulate_input("b: ");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(*desk.opened.0.borrow(), [10]);
    assert!(!is_open(&window));

    // A click opens the row under the pointer, as Enter does.
    window.simulate_keystroke("ctrl-g");
    window
        .update(|view, window, cx| view.click_quick_open(RowKey(Category::History, 3), window, cx));
    settle(&mut app, &mut window);
    assert_eq!(*shelf.opened.0.borrow(), [1, 3]);
    window.simulate_keystroke("ctrl-g");
    window.update(|view, window, cx| {
        view.click_quick_open(RowKey(Category::History, 99), window, cx)
    });
    assert!(is_open(&window), "no such row");
    window.simulate_keystroke("ctrl-g");
    assert!(!is_open(&window), "the shortcut closes it");
}

#[test]
fn what_cannot_be_opened_stays_listed_and_says_why() {
    let (mut app, mut window, shelf, desk) = opened();

    // A book that is not where it was.
    retype(&mut window, "h: berserk");
    assert_eq!(rows(&window).0[0].unreachable, Some(Unreachable::Missing));
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(is_open(&window));
    let refusal = message(&window).unwrap();
    assert!(refusal.starts_with("Cannot open Berserk v03.cbz — it is not where it was"));
    assert!(shelf.opened.0.borrow().is_empty());
    // Moving the cursor clears it.
    window.simulate_keystroke("down");
    assert_eq!(message(&window), None);

    // The application refuses an item it listed.
    desk.refuse.set(true);
    retype(&mut window, "b:");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(is_open(&window));
    assert_eq!(
        message(&window).as_deref(),
        Some("Cannot open Berserk - Chapter 1 — the bookmark is stale")
    );
    // A new query clears it too.
    window.simulate_input("x");
    assert_eq!(message(&window), None);

    // And one it refuses to reopen.
    shelf.refuse.set(true);
    retype(&mut window, "h: vinland");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(is_open(&window));
    assert!(message(&window).unwrap().ends_with("it was moved"));
}

#[test]
fn a_source_that_cannot_be_listed_says_so_and_the_others_still_are() {
    let mut app = TestApp::new();
    app.update(|cx| {
        install_history_host(
            Shelf {
                broken: true,
                ..shelf()
            },
            cx,
        );
        install_quick_open_host(
            Desk {
                broken: true,
                ..desk()
            },
            cx,
        );
    });
    let mut window = open(&mut app, false);
    window.simulate_keystroke("ctrl-g");
    window.draw();
    let problems = message(&window).unwrap();
    assert!(problems.contains("Recent books could not be listed — the library is locked."));
    assert!(problems.contains("Bookmarks and playlists could not be listed — no\u{fffd}library."));
    // The pages of the open book are listed, named by position.
    assert_eq!(
        labels(&window),
        ["Page 1", "Page 2", "Page 3", "Page 4", "Page 5"]
    );
    assert_eq!(rows(&window).0[2].detail, "Page 3");
    window.simulate_keystroke("escape");
    assert!(!is_open(&window));

    // Without hosts only the pages are there, and nothing is wrong.
    let mut app = TestApp::new();
    let mut window = open(&mut app, false);
    window.simulate_keystroke("ctrl-g");
    assert_eq!(labels(&window).len(), PAGES);
    assert_eq!(message(&window), None);
}

#[test]
fn escape_the_shortcut_and_a_press_outside_give_the_keyboard_back() {
    let (_app, mut window, _, _) = opened();
    assert!(!page_focused(&mut window), "the field has the keyboard");
    window.simulate_keystroke("escape");
    assert!(!is_open(&window));
    assert!(page_focused(&mut window));
    assert!(rows(&window).0.is_empty(), "closed, it lists nothing");
    assert_eq!(message(&window), None);

    window.simulate_keystroke("ctrl-g");
    window.draw();
    window.simulate_click(
        point(gpui_kit::px(4.0), gpui_kit::px(400.0)),
        MouseButton::Left,
    );
    assert!(!is_open(&window));
    assert!(page_focused(&mut window));

    // A press inside the panel does not close it.
    window.simulate_keystroke("ctrl-g");
    window.draw();
    let size = window.update(|_, window, _| window.viewport_size());
    window.simulate_click(
        point(size.width / 2.0, gpui_kit::px(TOOLBAR_HEIGHT + 16.0 + 10.0)),
        MouseButton::Left,
    );
    assert!(is_open(&window));

    // A character bound to the shortcut still types, and a held shortcut
    // does not toggle it again.
    assert!(window.update(|view, window, cx| view.typing(window, cx)));
    window.simulate_keystroke("escape");
}

#[test]
fn the_palette_and_the_inspector_make_room_for_quick_open_and_back() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, true);
    window.simulate_keystroke("ctrl-shift-p");
    assert!(window.read(|view, _| view.palette_open()));
    window.update(|view, window, cx| {
        let command = CommandId::QuickOpen.spec().invocation(None).unwrap();
        view.dispatch_registered(command, window, cx);
    });
    assert!(is_open(&window));
    assert!(!window.read(|view, _| view.palette_open()));
    window.update(|view, window, cx| {
        let command = CommandId::BindingInspector.spec().invocation(None).unwrap();
        view.dispatch_registered(command, window, cx);
    });
    assert!(!is_open(&window));
    assert!(window.read(|view, _| view.inspector_open()));
    window.simulate_keystroke("escape");
    assert!(page_focused(&mut window));
    // Other commands are not quick-open's.
    assert!(!window.update(|view, window, cx| {
        let command = CommandId::NextPage.spec().invocation(None).unwrap();
        view.dispatch_quick_open(command, window, cx)
    }));
}

#[test]
fn the_palette_finds_quick_open_and_runs_it() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, true);
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("quick open");
    window.draw();
    let (rows, _) = window.read(|view, _| {
        let (rows, cursor) = view.palette_rows();
        (rows.to_vec(), cursor)
    });
    assert_eq!(rows[0].id, CommandId::QuickOpen);
    assert!(rows[0].availability.is_ok());
    assert_eq!(rows[0].shortcuts(), "Ctrl+g, Ctrl+k o");
    window.simulate_keystroke("enter");
    assert!(is_open(&window));
    assert!(!window.read(|view, _| view.palette_open()));
}

/// What the window system's input method asks of the focused field.
fn ime(
    window: &mut TestAppWindow<ReaderView>,
    call: impl FnOnce(&mut InputState, &mut Window, &mut Context<InputState>),
) {
    window.update(|view, window, cx| {
        let field = view.quick_open.field().clone();
        field.update(cx, |field, cx| call(field, window, cx));
    });
    window.draw();
}

fn marked(window: &mut TestAppWindow<ReaderView>) -> Option<std::ops::Range<usize>> {
    window.update(|view, window, cx| {
        let field = view.quick_open.field().clone();
        field.update(cx, |field, cx| field.marked_text_range(window, cx))
    })
}

fn query(window: &TestAppWindow<ReaderView>) -> String {
    window.read(|view, _| view.quick_open.session.as_ref().unwrap().query.clone())
}

#[test]
fn a_composition_in_the_field_is_never_swallowed_or_corrupted() {
    let (mut app, mut window, shelf, _) = opened();
    window.simulate_input("ne");
    assert_eq!(
        (query(&window), field(&mut window)),
        ("ne".into(), "ne".into())
    );
    let rows_for_ne = labels(&window);

    ime(&mut window, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
    });
    assert_eq!(field(&mut window), "neにほ");
    assert_eq!(marked(&mut window), Some(2..4));
    assert_eq!(query(&window), "ne", "a preedit is not a query");
    assert_eq!(labels(&window), rows_for_ne);
    assert_eq!(
        window.update(|view, window, cx| view.scene(window, cx).context),
        lt_input::Context::Composing
    );

    // The keys an engine reads reach nothing.
    for key in [
        "enter",
        "down",
        "up",
        "pagedown",
        "home",
        "end",
        "tab",
        "ctrl-g",
        "ctrl-k",
        "ctrl-shift-p",
        "backspace",
        "left",
        "secondary-a",
        "f6",
    ] {
        window.simulate_keystroke(key);
        window.draw();
        assert!(is_open(&window), "{key} closed it");
        assert_eq!(rows(&window).1, 0, "{key} moved the cursor");
        assert_eq!(message(&window), None, "{key} chose an entry");
    }
    assert_eq!(field(&mut window), "neにほ");
    assert_eq!(marked(&mut window), Some(2..4));
    assert!(shelf.opened.0.borrow().is_empty());

    // Escape cancels the preedit first, and then closes.
    window.simulate_keystroke("escape");
    window.draw();
    assert!(is_open(&window));
    assert_eq!(
        (field(&mut window), marked(&mut window)),
        ("ne".into(), None)
    );
    // The commit lands once and is the query.
    ime(&mut window, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "かな", None, window, cx);
    });
    ime(&mut window, |field, window, cx| {
        field.replace_text_in_range(None, "日本", window, cx);
    });
    assert_eq!(field(&mut window), "ne日本");
    assert_eq!(
        (marked(&mut window), query(&window)),
        (None, "ne日本".into())
    );
    assert_eq!(
        window.update(|view, window, cx| view.scene(window, cx).context),
        lt_input::Context::TextInput
    );

    // Losing the keyboard mid-composition drops the preedit and keeps the
    // query.
    ime(&mut window, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
    });
    window.update(|view, window, cx| view.focus.clone().focus(window, cx));
    settle(&mut app, &mut window);
    assert_eq!(marked(&mut window), None);
    assert_eq!(query(&window), "ne日本");
    assert!(is_open(&window));
}

#[test]
fn a_filter_chip_sets_and_clears_the_filter_and_keeps_the_words() {
    let (_app, mut window, _, _) = opened();
    window.simulate_input("saga");
    for (category, text, only) in [
        (Some(Category::History), "h: saga", Category::History),
        (Some(Category::Page), "p: saga", Category::Page),
    ] {
        window.update(|view, window, cx| view.filter_quick_open(category, window, cx));
        window.draw();
        assert_eq!(field(&mut window), text);
        assert!(categories(&window).iter().all(|c| *c == only));
    }
    window.update(|view, window, cx| view.filter_quick_open(Some(Category::Bookmark), window, cx));
    assert_eq!(field(&mut window), "b: saga", "a filter replaces the last");
    window.update(|view, window, cx| view.filter_quick_open(None, window, cx));
    window.draw();
    assert_eq!(field(&mut window), "saga");
    assert_eq!(labels(&window), ["Vinland Saga v01.cbz"]);
    // Nothing happens to a closed quick-open.
    window.simulate_keystroke("escape");
    window.update(|view, window, cx| view.filter_quick_open(None, window, cx));
    assert!(!is_open(&window));
}

#[test]
fn rows_speak_their_category_detail_and_why_they_cannot_open() {
    let row = QuickOpenRow {
        category: Category::History,
        label: "Berserk v03.cbz".into(),
        detail: "/books/Berserk v03.cbz".into(),
        highlights: vec![0],
        unreachable: Some(Unreachable::Missing),
    };
    assert_eq!(
        row.spoken(),
        "Berserk v03.cbz, Recent, /books/Berserk v03.cbz, Missing, cannot open"
    );
    let plain = QuickOpenRow {
        detail: String::new(),
        unreachable: None,
        ..row
    };
    assert_eq!(plain.spoken(), "Berserk v03.cbz, Recent");
}

#[test]
fn matched_letters_become_byte_ranges_of_the_label() {
    assert_eq!(highlight_ranges("Saga", &[0, 1, 3]), [0..2, 3..4]);
    assert_eq!(
        highlight_ranges("Saga", &[]),
        Vec::<std::ops::Range<usize>>::new()
    );
    // Positions count characters, and the ranges count bytes.
    assert_eq!(highlight_ranges("日本go", &[1, 2]), vec![3..7]);
    assert_eq!(highlight_ranges("日本go", &[0, 1, 2, 3]), vec![0..8]);
}

#[test]
fn the_overlay_is_drawn_with_its_rows_and_filters() {
    let (_app, mut window, _, _) = opened();
    window.simulate_input("e");
    window.draw();
    assert!(window.update(|view, window, cx| view.quick_open_overlay(window, cx).is_some()));
    window.simulate_keystroke("escape");
    window.draw();
    assert!(window.update(|view, window, cx| view.quick_open_overlay(window, cx).is_none()));
}

#[test]
fn quick_open_colours_come_from_theme_tokens_and_pass_wcag() {
    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let ink = theme.color(ColorToken::OsdForeground);
        let surface = over(theme.osd_background(BackgroundMode::Themed), 1.0, [0.0; 3]);
        let selected = over(theme.color(ColorToken::ListCurrentBackground), 1.0, surface);
        for (fill, base) in [("surface", surface), ("selected row", selected)] {
            for (pair, fraction, minimum) in [
                ("label and highlighted letters", 1.0, 4.5),
                ("detail, badge and chip", alpha::MUTED_TEXT, 4.5),
                ("field outline and selected chip", alpha::HOVER_BORDER, 3.0),
            ] {
                let ratio = contrast(over(ink, fraction, base), base);
                assert!(
                    ratio >= minimum,
                    "{name} {pair} on {fill} is {ratio:.2}:1, needs {minimum}:1"
                );
            }
        }
    }
}

#[test]
fn navigation_and_escape_discard_unfinished_selections() {
    let mut app = TestApp::new();
    let desk = Desk {
        delay: std::time::Duration::from_secs(1),
        ..desk()
    };
    app.update(|cx| install_quick_open_host(desk.clone(), cx));
    let mut window = open(&mut app, true);
    window.simulate_keystroke("ctrl-g");
    assert_eq!(rows(&window).0[0].category, Category::Bookmark);
    assert_eq!(rows(&window).0[1].category, Category::Playlist);
    window.simulate_keystrokes("enter down");
    app.advance_clock(desk.delay);
    settle(&mut app, &mut window);
    assert!(desk.opened.0.borrow().is_empty());
    assert_eq!(rows(&window).1, 1);
    assert!(is_open(&window));

    window.simulate_keystroke("escape");
    window.simulate_keystroke("ctrl-g");
    window.simulate_input("Berserk");
    window.simulate_keystroke("enter");
    assert!(window.read(|view, _| view.quick_open.session.as_ref().unwrap().opening.is_some()));

    window.simulate_keystrokes("escape ctrl-g");
    window.simulate_input("Favourite");
    app.advance_clock(desk.delay);
    settle(&mut app, &mut window);
    assert!(desk.opened.0.borrow().is_empty());
    assert_eq!(query(&window), "Favourite");
    assert!(is_open(&window));

    window.simulate_keystroke("enter");
    app.advance_clock(desk.delay);
    settle(&mut app, &mut window);
    assert_eq!(*desk.opened.0.borrow(), [11]);
    assert!(!is_open(&window));
}

#[test]
fn a_library_snapshot_keeps_the_page_selected_with_the_keyboard() {
    let mut app = TestApp::new();
    let desk = Desk {
        snapshot_delay: std::time::Duration::from_secs(1),
        ..desk()
    };
    app.update(|cx| install_quick_open_host(desk.clone(), cx));
    let mut window = open(&mut app, true);
    window.simulate_keystroke("ctrl-g");
    window.simulate_input("p:");
    window.simulate_keystroke("down");
    assert_eq!(rows(&window).1, 1);
    app.advance_clock(desk.snapshot_delay);
    settle(&mut app, &mut window);
    assert_eq!(rows(&window).1, 1);
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(!is_open(&window));
    assert_eq!(window.read(|view, _| indices(view)), [1]);
}

#[test]
fn a_click_uses_the_rendered_page_identity_when_the_library_arrives() {
    let mut app = TestApp::new();
    let desk = Desk {
        snapshot_delay: std::time::Duration::from_secs(1),
        ..desk()
    };
    app.update(|cx| install_quick_open_host(desk.clone(), cx));
    let mut window = open(&mut app, true);
    window.simulate_keystroke("ctrl-g");
    let key = window.read(|view, _| {
        let session = view.quick_open.session.as_ref().unwrap();
        session.targets[session.hits[1].index].key()
    });
    app.advance_clock(desk.snapshot_delay);
    settle(&mut app, &mut window);
    assert_eq!(rows(&window).0[1].category, Category::Playlist);
    window.update(|view, window, cx| view.click_quick_open(key, window, cx));
    settle(&mut app, &mut window);
    assert!(desk.opened.0.borrow().is_empty());
    assert!(!is_open(&window));
    assert_eq!(window.read(|view, _| indices(view)), [1]);
}

/// PLAN §8.4: a query over a library of thousands of entries answers inside
/// the budget. `.config/nextest.toml` runs this test alone so parallel tests
/// do not skew it.
#[test]
fn a_keystroke_over_thousands_of_entries_answers_inside_the_budget() {
    let books = (0..4000)
        .map(|key| {
            book(
                key,
                &format!("Series {} v{:02} (2019) [Digital].cbz", key % 40, key / 40),
                None,
            )
        })
        .collect();
    let items = (0..2000)
        .flat_map(|key| {
            [
                item(
                    Collection::Bookmark,
                    key,
                    &format!("Bookmark {key} - Chapter {}", key % 90),
                    "/reading/library",
                ),
                item(
                    Collection::Playlist,
                    10_000 + key,
                    &format!("Favourite spreads {key}"),
                    &format!("Playlist {}", key % 40),
                ),
            ]
        })
        .collect();
    let mut app = TestApp::new();
    app.update(|cx| {
        install_history_host(
            Shelf {
                books,
                ..Shelf::default()
            },
            cx,
        );
        install_quick_open_host(
            Desk {
                items,
                ..Desk::default()
            },
            cx,
        );
    });
    let mut window = open(&mut app, true);
    let started = Instant::now();
    window.simulate_keystroke("ctrl-g");
    let opening = started.elapsed();
    assert_eq!(rows(&window).0.len(), 4000 + 4000 + PAGES);

    let mut slowest = std::time::Duration::ZERO;
    for text in [
        "s",
        "se",
        "ser",
        "seri",
        "series 7",
        "series 7 v1",
        "p: 3",
        "zzz",
    ] {
        let old_len = query(&window).len();
        let started = Instant::now();
        window.update(|view, window, cx| {
            view.quick_open.field().update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..old_len), text, window, cx);
            });
        });
        let took = started.elapsed();
        assert_eq!(query(&window), text);
        slowest = slowest.max(took);
        assert!(took <= QUERY_BUDGET, "{text:?} took {took:?}");
    }
    eprintln!("quick-open over 8005 entries: opened in {opening:?}, slowest query {slowest:?}");
    assert!(opening <= 20 * QUERY_BUDGET, "opening took {opening:?}");
}
