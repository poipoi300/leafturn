use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{TestApp, TestAppWindow};
use lt_catalog::{
    journal::{Journal, JournalConfig, JournalHandle, Reading},
    library::Timestamp,
    resume::{self, NameMatches, OpenedPages, Resume},
    store::{BookResolution, Catalog, ReadingMemory},
};
use lt_command::ReaderState;
use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy},
    locator::{
        FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, Resolution,
        RootLocator,
    },
};
use lt_theme::{BackgroundMode, ColorToken};

use super::*;
use crate::reader::{
    DecodeJob, DecodeUrgency, DetailHint, Quality, ReaderOptions, ScheduledBook, Shown, StartPage,
    tests::{ScheduledTestBook, indices},
};

/// Pages in every test book, named `001.png` on.
const PAGES: usize = 5;

fn entry(index: usize) -> String {
    format!("{:03}.png", index + 1)
}

fn root(path: &Path) -> RootLocator {
    RootLocator {
        path: path.to_path_buf(),
        stamp: FileStamp {
            id: None,
            links: None,
            size: 1,
            modified: None,
            changed: None,
        },
    }
}

fn occurrence(index: usize) -> OccurrenceLocator {
    OccurrenceLocator {
        selector: PageSelector::Member {
            raw_name: Arc::from(entry(index).as_bytes()),
            duplicate: 0,
        },
        evidence: PageEvidence::Member {
            size: Some(index as u64 + 1),
            digest: None,
        },
    }
}

/// A book that tells the library where reading stands, as the app's does.
struct ReportingBook {
    root: PathBuf,
    start: Option<StartPage>,
    journal: JournalHandle,
    pages: ScheduledTestBook,
}

impl ScheduledBook for ReportingBook {
    fn start(&self) -> Option<StartPage> {
        self.start
    }

    fn shown(&mut self, shown: Shown<'_>) {
        self.journal.record(Reading {
            page: PageLocator {
                root: root(&self.root),
                occurrence: occurrence(shown.index),
            },
            entry_name: entry(shown.index),
            half: shown.half,
            setting: shown.setting.clone(),
        });
    }

    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        detail: Option<DetailHint>,
        urgency: DecodeUrgency,
        limits: lt_sched::still::Limits,
    ) -> Result<DecodeJob, String> {
        self.pages.job(index, quality, detail, urgency, limits)
    }
}

/// The opened book as the resume decision sees it.
struct Opened<'a>(&'a Path);

impl OpenedPages for Opened<'_> {
    fn count(&self) -> usize {
        PAGES
    }

    fn resolve(&self, locator: &PageLocator) -> Resolution<usize> {
        locator.resolve(
            &root(self.0),
            (0..PAGES).map(|index| (index, occurrence(index))),
        )
    }

    fn named(&self, entry_name: &str) -> NameMatches {
        (0..PAGES)
            .find(|&index| entry(index) == entry_name)
            .map_or(NameMatches::None, NameMatches::One)
    }
}

/// A reader for the book at `path`, starting where the library remembers it,
/// as the application's book opening decides.
fn reader(
    path: &Path,
    journal: &JournalHandle,
    window: &mut Window,
    cx: &mut Context<ReaderView>,
) -> ReaderView {
    let memory = journal.recall(path.to_path_buf()).unwrap();
    let start = match resume::resume(
        memory.as_ref(),
        &BookSettingPolicy::default(),
        &BookSetting::default(),
        &Opened(path),
    ) {
        Resume::Open { index, half, .. } => Some(StartPage { index, half }),
        Resume::Start(_) => None,
    };
    let book = ReportingBook {
        root: path.to_path_buf(),
        start,
        journal: journal.clone(),
        pages: ScheduledTestBook::default(),
    };
    ReaderView::with_scheduled_loader(
        path.display().to_string(),
        ReaderOptions::default(),
        lt_sched::still::Limits {
            prefetch: 0,
            ..Default::default()
        },
        move || Ok((PAGES.try_into().unwrap(), book)),
        window,
        cx,
    )
}

/// The library as an application presents it.
struct Shelf(JournalHandle);

impl HistoryHost for Shelf {
    fn recent(&self, _: &App) -> Result<Vec<RecentBook>, String> {
        let books = self.0.recent_books().map_err(|error| error.to_string())?;
        Ok(books
            .into_iter()
            .map(|recent| {
                let (path, unreachable) = match recent.book.resolution {
                    BookResolution::Mapped {
                        path,
                        confirmed: true,
                    } => {
                        let missing = !path.exists();
                        (Some(path), missing.then_some(Unreachable::Missing))
                    }
                    BookResolution::Mapped { .. } | BookResolution::Unresolved => {
                        (None, Some(Unreachable::Unresolved))
                    }
                    BookResolution::Virtual => (None, Some(Unreachable::Virtual)),
                };
                let name = match (&path, &recent.origin) {
                    (Some(path), _) => path.file_name().unwrap().to_string_lossy().into_owned(),
                    (None, Some(origin)) => origin.spelling.clone(),
                    (None, None) => format!("Book {}", recent.entry.book.get()),
                };
                RecentBook {
                    key: recent.entry.book.get(),
                    name,
                    path,
                    page: recent
                        .book
                        .memory
                        .map(|memory| memory.setting.page)
                        .filter(|page| !page.is_empty()),
                    unreachable,
                }
            })
            .collect())
    }

    fn reopen(
        &self,
        book: &RecentBook,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Result<(), String> {
        let path = book
            .path
            .clone()
            .ok_or("it has no place on this computer")?;
        if !path.exists() {
            return Err("it is not where it was".into());
        }
        let journal = self.0.clone();
        window
            .downcast::<ReaderView>()
            .unwrap()
            .update(cx, |_, window, cx| {
                window.replace_root(cx, |window, cx| reader(&path, &journal, window, cx));
            })
            .map_err(|error| error.to_string())
    }
}

/// A reader state with a window and nothing else.
fn windowed() -> ReaderState {
    ReaderState {
        window: Some(lt_command::WindowState::default()),
        ..ReaderState::default()
    }
}

fn names(view: &ReaderView) -> Vec<String> {
    view.history_rows()
        .unwrap()
        .0
        .iter()
        .map(|book| book.name.clone())
        .collect()
}

fn cursor(window: &TestAppWindow<ReaderView>) -> usize {
    window.read(|view, _| view.history_rows().unwrap().1)
}

#[test]
fn history_lists_recent_books_and_reopens_the_saved_occurrence() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let [a, b, c] = ["A.cbz", "B.cbz", "C.cbz"].map(|name| {
        let path = directory.path().join(name);
        std::fs::write(&path, b"").unwrap();
        path
    });
    let lost = directory.path().join("Lost.cbz");
    // Two books read long ago at the same instant: one whose file has gone,
    // and one imported from NeeView that has no place here yet.
    let mut catalog = Catalog::open(&database).unwrap();
    let (lost_id, gone_id) = catalog
        .write(|writer| {
            let lost_id = writer.native_book(&lost)?;
            let gone_id = writer.neeview_book(r"D:\Comics\Gone.cbz", None)?;
            for id in [lost_id, gone_id] {
                let memory = ReadingMemory {
                    setting: BookSetting {
                        page: "004.png".into(),
                        ..BookSetting::default()
                    },
                    shuffle: None,
                    occurrence: None,
                    half: None,
                };
                writer.set_memory(id, &memory, Some(Timestamp(1)))?;
                writer.set_history(id, Some(Timestamp(1)))?;
            }
            Ok((lost_id, gone_id))
        })
        .unwrap();
    // Only listing or closing writes, so nothing depends on timing.
    let journal = Journal::start(
        catalog,
        JournalConfig {
            quiet: Duration::from_secs(3600),
            ceiling: Duration::from_secs(7200),
            save_history: true,
        },
    );
    let handle = journal.handle();

    let mut app = TestApp::new();
    app.update(|cx| install_history_host(Shelf(handle.clone()), cx));
    let mut window = app.open_window(|window, cx| reader(&a, &handle, window, cx));
    // Read A to its third page, then open B and C as the app replaces books.
    window.simulate_keystrokes("pagedown pagedown");
    window.read(|view, _| assert_eq!(indices(view), [2]));
    for (book, keys) in [(&b, "pagedown"), (&c, "")] {
        let journal = handle.clone();
        window.update(|_, window, cx| {
            window.replace_root(cx, |window, cx| reader(book, &journal, window, cx));
        });
        window.simulate_keystrokes(keys);
    }
    window.read(|view, cx| {
        assert_eq!(indices(view), [0]);
        assert!(view.history_rows().is_none());
        assert!(!view.window_state().history_visible);
        assert_eq!(
            view.availability(CommandId::ToggleHistory.spec(), None, &windowed(), cx),
            Ok(())
        );
    });

    // H lists the library newest first, the two old books by record ID.
    window.simulate_keystroke("h");
    window.update(|view, window, _| {
        assert!(view.history.focus.is_focused(window));
        assert!(view.window_state().history_visible);
        assert_eq!(
            names(view),
            ["C.cbz", "B.cbz", "A.cbz", "Lost.cbz", r"D:\Comics\Gone.cbz"]
        );
        let (books, cursor) = view.history_rows().unwrap();
        assert_eq!(cursor, 0);
        let keys: Vec<_> = books[3..].iter().map(|book| book.key).collect();
        assert_eq!(keys, [lost_id.get(), gone_id.get()]);
        let pages: Vec<_> = books.iter().map(|book| book.page.as_deref()).collect();
        assert_eq!(
            pages,
            [
                Some("001.png"),
                Some("002.png"),
                Some("003.png"),
                Some("004.png"),
                Some("004.png")
            ]
        );
        assert_eq!(books[3].unreachable, Some(Unreachable::Missing));
        assert_eq!(books[4].unreachable, Some(Unreachable::Unresolved));
        assert_eq!(books[2].spoken(), "A.cbz, saved at 003.png");
        assert_eq!(
            books[4].spoken(),
            r"D:\Comics\Gone.cbz, saved at 004.png, Not linked, cannot open"
        );
    });

    // The panel's keys move its cursor and never turn the page behind it.
    for (keys, expected) in [
        ("down", 1),
        ("end", 4),
        ("down", 4),
        ("home", 0),
        ("up", 0),
        ("pagedown", 4),
        ("pageup", 0),
        ("right left", 0),
    ] {
        window.simulate_keystrokes(keys);
        assert_eq!(cursor(&window), expected, "after {keys}");
    }
    window.read(|view, _| assert_eq!(indices(view), [0]));

    // A book that cannot be reached says why and stays listed.
    for (keys, row, says) in [
        ("end enter", 4, "has no place on this computer"),
        ("up space", 3, "drive may be disconnected"),
    ] {
        window.simulate_keystrokes(keys);
        window.read(|view, _| {
            let message = view.history_message().unwrap();
            assert!(message.contains(says), "{message}");
            assert_eq!(view.history_rows().unwrap().0.len(), 5);
            assert_eq!(view.history_rows().unwrap().1, row);
            assert_eq!(indices(view), [0]);
        });
    }

    // Escape closes the panel and gives the keyboard back to the page.
    window.simulate_keystroke("escape");
    window.update(|view, window, _| {
        assert!(!view.history.open);
        assert!(view.focus.is_focused(window));
    });
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [1]));

    // Enter reopens A where it was left: the memory history shares with
    // every other way of opening the book.
    window.simulate_keystrokes("h down down enter");
    window.update(|view, window, _| {
        assert_eq!(view.title, a.display().to_string());
        assert_eq!(indices(view), [2]);
        assert!(!view.history.open);
        assert!(view.focus.is_focused(window));
    });
    window.simulate_keystroke("h");
    window.read(|view, _| {
        assert_eq!(
            &names(view)[..3],
            ["A.cbz", "C.cbz", "B.cbz"],
            "a reopened book is read again"
        );
        assert_eq!(
            view.history_rows().unwrap().0[1].page.as_deref(),
            Some("002.png")
        );
    });

    // A book that vanished after it was listed is refused by the host and
    // keeps its row; the reader stays on A.
    std::fs::remove_file(&b).unwrap();
    window.simulate_keystrokes("down down enter");
    window.read(|view, _| {
        assert_eq!(view.title, a.display().to_string());
        let message = view.history_message().unwrap();
        assert!(
            message.contains("B.cbz — it is not where it was"),
            "{message}"
        );
        assert_eq!(view.history_rows().unwrap().1, 2);
    });
    std::fs::write(&b, b"").unwrap();

    // With History.IsSaveHistory off, reading B neither moves it nor
    // changes its page, and the saved list still opens books.
    handle.set_save_history(false);
    window.simulate_keystroke("enter");
    window.read(|view, _| {
        assert_eq!(view.title, b.display().to_string());
        assert_eq!(indices(view), [1]);
    });
    window.simulate_keystrokes("pagedown pagedown h");
    window.read(|view, _| {
        assert_eq!(&names(view)[..3], ["A.cbz", "C.cbz", "B.cbz"]);
        assert_eq!(
            view.history_rows().unwrap().0[2].page.as_deref(),
            Some("002.png")
        );
    });
    window.simulate_keystroke("h");
    window.read(|view, _| assert!(!view.history.open, "H also closes the panel"));

    // A click on a row reopens its book as Enter does.
    window.simulate_keystroke("h");
    window.draw();
    let first_row = window.read(|view, _| {
        let bounds = view.history.scroll.0.borrow().base_handle.bounds();
        gpui_kit::point(bounds.center().x, bounds.top() + px(ROW_HEIGHT * 0.5))
    });
    window.simulate_click(first_row, gpui_kit::MouseButton::Left);
    window.read(|view, _| {
        assert_eq!(view.title, a.display().to_string());
        assert_eq!(indices(view), [2]);
    });
    drop(window);
    journal.close().unwrap();
}

#[test]
fn history_needs_a_library_and_reports_one_that_cannot_list() {
    struct Broken;

    impl HistoryHost for Broken {
        fn recent(&self, _: &App) -> Result<Vec<RecentBook>, String> {
            Err("the library is locked".into())
        }

        fn reopen(&self, _: &RecentBook, _: AnyWindowHandle, _: &mut App) -> Result<(), String> {
            unreachable!("nothing is listed to reopen")
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::start(
        Catalog::open(&directory.path().join("db")).unwrap(),
        JournalConfig::default(),
    );
    let path = directory.path().join("book.cbz");
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| reader(&path, &journal.handle(), window, cx));
    // No library: the command does not run and the palette says why.
    window.update(|view, window, cx| {
        assert!(!view.dispatch_registered(toggle(ToggleMode::On), window, cx));
        assert_eq!(
            view.availability(CommandId::ToggleHistory.spec(), None, &windowed(), cx),
            Err(super::super::Unavailable::NotHere)
        );
    });
    window.simulate_keystroke("h");
    window.read(|view, _| assert!(!view.history.open));

    window.update(|_, _, cx| install_history_host(Broken, cx));
    window.simulate_keystrokes("h enter down");
    window.update(|view, window, cx| {
        assert!(view.history.open);
        assert_eq!(view.history_message(), Some("the library is locked"));
        assert!(view.history_rows().is_none());
        // Already open: On changes nothing, Off closes it.
        assert!(view.dispatch_registered(toggle(ToggleMode::On), window, cx));
        assert!(view.history.open);
        assert!(view.dispatch_registered(toggle(ToggleMode::Off), window, cx));
        assert!(!view.history.open);
        assert!(view.focus.is_focused(window));
    });
}

#[test]
fn a_book_that_cannot_open_says_why_in_its_badge_and_its_name() {
    let book = |unreachable, page: Option<&str>| RecentBook {
        key: 1,
        name: "Tab\there.cbz".into(),
        path: None,
        page: page.map(str::to_owned),
        unreachable,
    };
    for (unreachable, badge, reason) in [
        (Unreachable::Missing, "Missing", "drive may be disconnected"),
        (
            Unreachable::Unresolved,
            "Not linked",
            "no place on this computer",
        ),
        (Unreachable::Virtual, "Virtual", "NeeView virtual place"),
    ] {
        assert_eq!(unreachable.badge(), badge);
        assert!(unreachable.reason().contains(reason));
        assert_eq!(
            book(Some(unreachable), None).spoken(),
            format!("Tab\u{fffd}here.cbz, no saved page, {badge}, cannot open")
        );
    }
    assert_eq!(
        book(None, Some("a\u{7}.png")).spoken(),
        "Tab\u{fffd}here.cbz, saved at a\u{fffd}.png"
    );
}

/// A library that lists fixed rows and counts reopens, each of which opens
/// the same book.
struct Fixed {
    books: Vec<RecentBook>,
    journal: JournalHandle,
    reopened: Rc<std::cell::Cell<usize>>,
}

impl HistoryHost for Fixed {
    fn recent(&self, _: &App) -> Result<Vec<RecentBook>, String> {
        Ok(self.books.clone())
    }

    fn reopen(
        &self,
        book: &RecentBook,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Result<(), String> {
        self.reopened.set(self.reopened.get() + 1);
        let path = book.path.clone().unwrap();
        let journal = self.journal.clone();
        window
            .downcast::<ReaderView>()
            .unwrap()
            .update(cx, |_, window, cx| {
                window.replace_root(cx, |window, cx| reader(&path, &journal, window, cx));
            })
            .map_err(|error| error.to_string())
    }
}

fn fixed_rows(directory: &Path) -> Vec<RecentBook> {
    (1..=4)
        .map(|key| RecentBook {
            key,
            name: format!("Book {key}.cbz"),
            path: Some(directory.join(format!("Book {key}.cbz"))),
            page: Some("002.png".into()),
            unreachable: (key == 4).then_some(Unreachable::Missing),
        })
        .collect()
}

/// A reader over an empty library with `Fixed` installed as its host.
fn fixed_reader(
    app: &mut TestApp,
    directory: &Path,
) -> (
    TestAppWindow<ReaderView>,
    Journal,
    Rc<std::cell::Cell<usize>>,
) {
    let journal = Journal::start(
        Catalog::open(&directory.join("library.sqlite")).unwrap(),
        JournalConfig::default(),
    );
    let reopened = Rc::new(std::cell::Cell::new(0));
    let host = Fixed {
        books: fixed_rows(directory),
        journal: journal.handle(),
        reopened: Rc::clone(&reopened),
    };
    app.update(|cx| install_history_host(host, cx));
    let handle = journal.handle();
    let path = directory.join("Open.cbz");
    let window = app.open_window(|window, cx| reader(&path, &handle, window, cx));
    (window, journal, reopened)
}

#[test]
fn a_row_activated_twice_reopens_its_book_once() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = TestApp::new();
    let (mut window, journal, reopened) = fixed_reader(&mut app, directory.path());
    window.simulate_keystroke("h");
    window.update(|view, window, cx| {
        view.reopen_from_history(1, window, cx);
        view.reopen_from_history(1, window, cx);
    });
    window.read(|view, _| {
        assert_eq!(Path::new(&view.title), directory.path().join("Book 2.cbz"));
        assert!(!view.history.open);
    });
    assert_eq!(reopened.get(), 1);
    drop(window);
    journal.close().unwrap();
}

#[test]
fn history_rows_paint_from_list_tokens_and_meet_wcag() {
    use gpui_kit::{Bounds, MouseButton, Quad, ScaledPixels, point};

    use crate::reader::theme::{
        chrome_contrast::{BUILT_INS, contrast, over, theme},
        paint,
    };

    // Each token differs from the ink here, so ink painted in place of a token fails.
    let custom = lt_theme::ThemeSet::load(
        br##"{"themes":[{"mode":"dark","colors":{"background":"#121417","foreground":"#E6E9EC"},
        "leafturn":{"osd.background":"#1D2023","list.current.background":"#7FB0FF33",
        "list.current.indicator":"#7FB0FF","list.focus.border":"#D0A860",
        "list.hover.background":"#60D0A022","list.pressed.background":"#D060A044"}}]}"##,
    )
    .expect("custom row colours pass the lint")
    .variants()[0]
        .clone();
    let mut cases = vec![("Custom", custom)];
    cases.extend(BUILT_INS.map(|(name, choice)| (name, theme(choice))));
    for (name, theme) in cases {
        let colors = RowColors::new(&theme);
        let directory = tempfile::tempdir().unwrap();
        let mut app = TestApp::new();
        let (mut window, journal, _) = fixed_reader(&mut app, directory.path());
        let muted = window.update(|view, _, cx| {
            view.appearance.theme = theme.clone();
            cx.notify();
            view.appearance.foreground().opacity(alpha::MUTED_TEXT)
        });
        assert_eq!(
            muted,
            paint(theme.color(ColorToken::OsdForeground)).opacity(alpha::MUTED_TEXT)
        );
        window.simulate_keystrokes("h down");
        window.draw();
        let (list_top, center, scale) = window.update(|view, window, _| {
            let bounds = view.history.scroll.0.borrow().base_handle.bounds();
            (bounds.top(), bounds.center().x, window.scale_factor())
        });
        let row_top = |index: usize| list_top + px(ROW_HEIGHT * index as f32);
        let row_center = |index: usize| point(center, row_top(index) + px(ROW_HEIGHT / 2.0));
        let row_bounds = |index: usize| {
            Bounds::new(
                point(px(0.0), row_top(index)),
                gpui_kit::size(px(10_000.0), px(ROW_HEIGHT)),
            )
            .scale(scale)
        };
        // A row's quads: GPUI may paint its fill and its outline as
        // separate pieces, and its bar and badge lie inside it.
        let painted = |window: &mut TestAppWindow<ReaderView>, index: usize| -> Vec<Quad> {
            window.draw();
            let bounds: Bounds<ScaledPixels> = row_bounds(index);
            window
                .update(|_, window, _| window.painted_quads())
                .into_iter()
                .filter(|quad| bounds.contains(&quad.bounds.origin))
                .collect()
        };
        let whole = |quad: &&Quad| {
            (quad.bounds.size.height - px(ROW_HEIGHT).scale(scale))
                .0
                .abs()
                < 0.5
        };
        let fills = |quads: &[Quad]| -> Vec<Hsla> {
            quads
                .iter()
                .filter(whole)
                .filter_map(|quad| quad.background.as_solid())
                .filter(|fill| fill.a > 0.0)
                .collect()
        };
        let outlines = |quads: &[Quad]| -> Vec<Hsla> {
            quads
                .iter()
                .filter(whole)
                .filter(|quad| quad.border_color.a > 0.0)
                .map(|quad| quad.border_color)
                .collect()
        };

        // The selected row, under the keyboard cursor of the focused list.
        window.simulate_mouse_move(row_center(2));
        let selected = painted(&mut window, 1);
        assert_eq!(fills(&selected), [colors.current], "{name}");
        let outline = outlines(&selected);
        assert!(
            !outline.is_empty() && outline.iter().all(|color| *color == colors.focus),
            "{name}: {outline:?}"
        );
        let bar = selected
            .iter()
            .find(|quad| quad.background.as_solid() == Some(colors.indicator))
            .expect("the selected row paints its bar");
        assert_eq!(bar.bounds.size.width, px(3.0).scale(scale), "{name}");

        let hovered = painted(&mut window, 2);
        assert_eq!(fills(&hovered), [colors.hover], "{name}");
        assert!(
            outlines(&hovered).is_empty(),
            "{name}: only focus outlines a row"
        );

        // The missing book's badge is outlined in the muted ink.
        let missing = painted(&mut window, 3);
        assert!(
            missing.iter().any(|quad| quad.border_color == muted),
            "{name}: the badge is outlined in the muted ink"
        );
        window.simulate_mouse_move(row_center(3));
        window.simulate_mouse_down(row_center(3), MouseButton::Left);
        assert_eq!(fills(&painted(&mut window, 3)), [colors.pressed], "{name}");
        // Release away from the rows, so nothing is reopened.
        window.simulate_mouse_up(point(px(20.0), px(150.0)), MouseButton::Left);
        drop(window);
        journal.close().unwrap();

        // WCAG 1.4.3 for the names, saved pages and badge labels, and 1.4.11
        // for the badge outline and the row marks, on every row fill.
        let ink = theme.color(ColorToken::OsdForeground);
        for mode in [
            BackgroundMode::Themed,
            BackgroundMode::Black,
            BackgroundMode::White,
        ] {
            let surface = over(theme.osd_background(mode), 1.0, [0.0; 3]);
            let fill = |token| over(theme.color(token), 1.0, surface);
            for (background, base) in [
                ("panel", surface),
                ("selected fill", fill(ColorToken::ListCurrentBackground)),
                ("hover fill", fill(ColorToken::ListHoverBackground)),
                ("pressed fill", fill(ColorToken::ListPressedBackground)),
            ] {
                for (pair, color, opacity, minimum) in [
                    ("book name", ink, 1.0, 4.5),
                    ("saved page and badge", ink, alpha::MUTED_TEXT, 4.5),
                    ("badge outline", ink, alpha::MUTED_TEXT, 3.0),
                    (
                        "focus outline",
                        theme.color(ColorToken::ListFocusBorder),
                        1.0,
                        3.0,
                    ),
                    (
                        "selection bar",
                        theme.color(ColorToken::ListCurrentIndicator),
                        1.0,
                        3.0,
                    ),
                ] {
                    let ratio = contrast(over(color, opacity, base), base);
                    assert!(
                        ratio >= minimum,
                        "{name} {mode:?}: {pair} on {background} is {ratio:.2}:1, needs {minimum}:1"
                    );
                }
            }
        }
    }
}
