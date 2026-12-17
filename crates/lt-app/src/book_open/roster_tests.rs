//! Runs each of the 50 Phase 1 roster commands from the shipped command
//! palette and observes what it did. The launch is the application's own,
//! with its settings, keymap, library file and command host, on GPUI's test
//! platform; only the library's journal waits an hour before it writes.
//! These tests are not platform evidence; they show that the roster's
//! commands reach a dispatcher that acts on them. `window.maximize` is the
//! exception: the test window cannot maximize, so it is only found and
//! offered.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};
use lt_catalog::journal::JournalConfig;
use lt_command::{Background, BookState, CommandId, Stretch, WindowState};
use lt_core::book_setting::{PageMode, PageSortMode, ReadOrder};
use lt_settings::native::{NativeSettings, SettingsFile};
use lt_ui::reader::ReaderView;

use super::ReaderLaunch;
use crate::{
    adjacent::{ActiveBooks, Status},
    reader_window::ReaderWindow,
    remember::Library,
};

/// The Phase 1 roster as RFC 0001 pinned it in 35fe909f ("Register Phase 1
/// reader commands"), in the order of its table.
const PHASE_ONE: [CommandId; 50] = {
    use CommandId::*;
    [
        OpenBook,
        ReloadBook,
        CloseBook,
        PreviousBook,
        NextBook,
        ParentBook,
        BookmarkToggle,
        PreviousPage,
        NextPage,
        PageLeft,
        PageRight,
        PreviousOnePage,
        NextOnePage,
        PreviousScrollPage,
        NextScrollPage,
        FirstPage,
        LastPage,
        JumpPage,
        TogglePageMode,
        SetSinglePage,
        SetFacingPages,
        ToggleReadOrder,
        SetReadOrder,
        ToggleWidePages,
        ToggleDividePages,
        TogglePageSort,
        SortPagesByEntry,
        SortPagesByName,
        CycleStretch,
        ActualSize,
        FitToWindow,
        RefitView,
        PanView,
        ZoomIn,
        ZoomOut,
        ResetView,
        RotateLeft,
        RotateRight,
        FlipHorizontal,
        FlipVertical,
        Fullscreen,
        MaximizeWindow,
        FocusReader,
        CloseApplication,
        TogglePageList,
        TogglePageSlider,
        ToggleHistory,
        ToggleFilmstrip,
        ToggleHideFilmstrip,
        SetBackground,
    ]
};

/// What [`pages_follow_the_reading_commands`] runs, in order.
const PAGES: [CommandId; 18] = {
    use CommandId::*;
    [
        NextPage,
        PreviousPage,
        PageLeft,
        PageRight,
        LastPage,
        JumpPage,
        FirstPage,
        NextScrollPage,
        PreviousScrollPage,
        TogglePageMode,
        NextOnePage,
        PreviousOnePage,
        SetSinglePage,
        ToggleDividePages,
        SetFacingPages,
        ToggleWidePages,
        ToggleReadOrder,
        SetReadOrder,
    ]
};

/// What [`the_view_panels_and_window_follow_their_commands`] runs, in order.
const VIEW: [CommandId; 21] = {
    use CommandId::*;
    [
        CycleStretch,
        ActualSize,
        FitToWindow,
        ZoomIn,
        ZoomOut,
        PanView,
        RefitView,
        RotateRight,
        RotateLeft,
        FlipHorizontal,
        FlipVertical,
        ResetView,
        SetBackground,
        TogglePageList,
        FocusReader,
        TogglePageSlider,
        ToggleFilmstrip,
        ToggleHideFilmstrip,
        ToggleHistory,
        MaximizeWindow,
        Fullscreen,
    ]
};

/// What [`page_order_follows_the_sort_commands`] runs, in order.
const SORT: [CommandId; 3] = [
    CommandId::SortPagesByName,
    CommandId::SortPagesByEntry,
    CommandId::TogglePageSort,
];

/// What [`the_application_runs_the_book_commands`] runs, in order.
const BOOKS: [CommandId; 8] = {
    use CommandId::*;
    [
        BookmarkToggle,
        ReloadBook,
        NextBook,
        PreviousBook,
        ParentBook,
        CloseBook,
        OpenBook,
        CloseApplication,
    ]
};

/// How a command that asks for its argument is answered in the palette.
#[derive(Clone, Copy)]
enum Answer {
    /// The command runs without asking.
    None,
    /// The NeeView name typed already chose the value: Enter accepts it.
    Accept,
    /// This text replaces what the field offers.
    Type(&'static str),
}

struct Session {
    app: TestAppContext,
    reader: ReaderWindow,
    library: Library,
    /// The commands run so far, in order.
    ran: Vec<CommandId>,
}

impl Session {
    /// Launches the application on `book` with its settings and library in
    /// `profile`. The library writes only when told to, so a write after
    /// `app.close` is that command's.
    fn open(profile: &Path, book: &Path) -> Self {
        let args = crate::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                profile.join("settings.toml").as_os_str(),
                "--library".as_ref(),
                profile.join("library.sqlite").as_os_str(),
                book.as_os_str(),
            ])
            .unwrap();
        let mut launch = ReaderLaunch::from_args_with(&args, None).unwrap();
        let hour = Duration::from_secs(3600);
        launch.library = Library::open_with(
            &profile.join("library.sqlite"),
            JournalConfig {
                quiet: hour,
                ceiling: hour,
                save_history: true,
            },
        );
        let library = launch.library().unwrap();
        let app = TestAppContext::single();
        let reader = app.update(|cx| {
            cx.set_reduce_motion(true);
            launch.bind_open(cx);
            crate::open_window(book.to_path_buf(), launch, cx).unwrap()
        });
        let mut session = Self {
            app,
            reader,
            library,
            ran: Vec::new(),
        };
        session
            .app
            .update_window(reader.into(), |_, window, _| window.activate_window())
            .unwrap();
        session.settle();
        session
    }

    fn draw(&mut self) {
        self.app.run_until_parked();
        self.app
            .update_window(self.reader.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
    }

    /// Waits until `done` holds, naming `what` if it never does.
    fn wait(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.draw();
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{what}; reader message: {:?}",
                self.read(|view| view.status_message().map(str::to_owned))
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits for the reader to answer every command it was given.
    /// A book that has opened counts once it has shown its first frame.
    fn settle(&mut self) {
        self.wait("the reader settles", |session| match session.status() {
            Some(Status::Loading) => false,
            Some(Status::Open(_)) => {
                session.read(ReaderView::settled)
                    && session.book_state().is_some()
                    && session.position().is_some()
            }
            _ => session.read(ReaderView::settled),
        });
    }

    fn keys(&mut self, keys: &str) {
        for key in keys.split_whitespace() {
            self.app.simulate_keystrokes(self.reader.into(), key);
            self.draw();
        }
    }

    fn read<T>(&self, observe: impl FnOnce(&ReaderView) -> T) -> T {
        self.app.update(|cx| observe(self.reader.read(cx).unwrap()))
    }

    fn status(&self) -> Option<Status> {
        self.app
            .update(|cx| ActiveBooks::status(self.reader.window_id(), cx))
    }

    /// The open book, once the reader has shown a frame of it.
    fn book_state(&self) -> Option<BookState> {
        self.app.update(|cx| {
            self.reader
                .update(cx, |view, window, cx| view.command_state(window, cx).book)
                .unwrap()
        })
    }

    fn book(&self) -> BookState {
        self.book_state().expect("a book is open")
    }

    fn window(&self) -> WindowState {
        self.app.update(|cx| {
            self.reader
                .update(cx, |view, window, cx| view.command_state(window, cx).window)
                .unwrap()
                .expect("the reader has a window")
        })
    }

    /// Whether the page has the keyboard.
    fn page_focused(&self) -> bool {
        self.app.update(|cx| {
            self.reader
                .update(cx, |view, window, _| view.page_focus().is_focused(window))
                .unwrap()
        })
    }

    fn title(&self) -> String {
        VisualTestContext::from_window(self.reader.into(), &self.app)
            .window_title()
            .unwrap_or_default()
    }

    /// The page the reader settled on, and the order it counts in.
    fn position(&self) -> Option<(usize, PageSortMode)> {
        self.app
            .update(|cx| ActiveBooks::position(self.reader.window_id(), cx))
            .map(|position| (position.start.index, position.sort_mode))
    }

    fn page(&self) -> (usize, PageSortMode) {
        self.position().expect("the reader reports its position")
    }

    /// Waits until the reader shows page `index` of the current order.
    fn wait_for_page(&mut self, id: CommandId, index: usize) {
        self.wait(&format!("{id} shows page {index}"), |session| {
            session.read(ReaderView::settled)
                && session.position().is_some_and(|(at, _)| at == index)
        });
    }

    /// Finds `query` in the palette and checks that its first row is `id`
    /// and can run, leaving the palette open on it.
    fn find(&mut self, query: &str, id: CommandId) {
        self.keys("ctrl-shift-p");
        self.app.simulate_input(self.reader.into(), query);
        self.draw();
        let row = self
            .read(|view| view.palette_rows().0.first().cloned())
            .unwrap_or_else(|| panic!("{id}: the palette finds nothing for {query:?}"));
        assert_eq!(row.id, id, "the palette's first row for {query:?}");
        assert_eq!(row.availability, Ok(()), "{id} found as {query:?}");
    }

    /// Finds `query` in the palette as [`Self::find`] does and runs it,
    /// answering its prompt as `answer` says.
    fn run(&mut self, query: &str, id: CommandId, answer: Answer) {
        self.find(query, id);
        self.keys("enter");
        match answer {
            Answer::None => {}
            Answer::Accept | Answer::Type(_) => {
                let asks = self.read(|view| view.palette_prompt().map(|(asks, ..)| asks));
                assert_eq!(asks, Some(id), "{id} asks for its argument");
                if let Answer::Type(text) = answer {
                    self.keys(if cfg!(target_os = "macos") {
                        "cmd-a"
                    } else {
                        "ctrl-a"
                    });
                    self.app.simulate_input(self.reader.into(), text);
                }
                self.keys("enter");
            }
        }
        assert!(
            !self.read(ReaderView::palette_open),
            "{id}: the palette closes once it runs"
        );
        self.ran.push(id);
        self.settle();
    }

    fn shutdown(self) {
        self.app.update(|cx| cx.shutdown());
    }
}

/// Writes a plain picture of `width` by `height`.
fn picture(path: &Path, width: u32, height: u32) {
    image::RgbaImage::from_pixel(width, height, image::Rgba([90, 120, 150, 255]))
        .save(path)
        .unwrap();
}

/// A folder book of five portrait pages.
fn folder_book(root: &Path, name: &str) -> PathBuf {
    let book = root.join(name);
    fs::create_dir(&book).unwrap();
    for page in 1..=5 {
        picture(&book.join(format!("{page}.png")), 120, 180);
    }
    book
}

/// The kill-test CBZ, whose members are `page 10.png`, `chapter/page 2.PNG`
/// and a second `page 10.png`, at `path`.
fn sample_cbz(path: &Path) {
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz"),
        path,
    )
    .unwrap();
}

/// Saves settings that start books in entry order, right to left, one page
/// at a time, with nothing remembered.
fn settings(profile: &Path) {
    let mut settings = NativeSettings::default();
    settings.default_book.sort_mode = PageSortMode::Entry;
    settings.default_book.read_order = ReadOrder::RightToLeft;
    settings.default_book.page_mode = PageMode::SinglePage;
    SettingsFile::new(profile.join("settings.toml"))
        .save(&settings)
        .unwrap();
}

#[test]
fn the_tests_run_the_phase_one_roster_once_each() {
    let mut ran: Vec<_> = [&PAGES[..], &VIEW, &SORT, &BOOKS].concat();
    let mut roster = PHASE_ONE.to_vec();
    ran.sort();
    roster.sort();
    assert_eq!(ran, roster);
    roster.dedup();
    assert_eq!(roster.len(), 50, "the roster names each command once");
}

#[test]
fn pages_follow_the_reading_commands() {
    let directory = tempfile::tempdir().unwrap();
    settings(directory.path());
    let book = folder_book(directory.path(), "Chapter");
    let mut session = Session::open(directory.path(), &book);
    use CommandId::*;
    session.wait_for_page(NextPage, 0);

    for (query, id, to) in [
        ("NextPage", NextPage, 1),
        ("PrevPage", PreviousPage, 0),
        // Right to left, the next page is on the left.
        ("page.left", PageLeft, 1),
        ("page.right", PageRight, 0),
        ("LastPage", LastPage, 4),
    ] {
        session.run(query, id, Answer::None);
        session.wait_for_page(id, to);
    }
    session.run("JumpPage", JumpPage, Answer::Type("3"));
    session.wait_for_page(JumpPage, 2);
    session.run("FirstPage", FirstPage, Answer::None);
    session.wait_for_page(FirstPage, 0);

    // Zoomed in, the first page is taller than the window: the scroll
    // commands move the view down the page and back up it without turning.
    // Viewing lower on the page moves the page up, to a smaller offset.
    let height = |session: &Session| session.read(ReaderView::view_transform).offset().y;
    session.keys("= = =");
    let centred = height(&session);
    session.run("NextScrollPage", NextScrollPage, Answer::None);
    let scrolled = height(&session);
    assert!(scrolled < centred, "{NextScrollPage}: {scrolled}");
    assert_eq!(session.page().0, 0, "{NextScrollPage} stays on the page");
    session.run("PrevScrollPage", PreviousScrollPage, Answer::None);
    assert!(height(&session) > scrolled, "{PreviousScrollPage}");
    assert_eq!(
        session.page().0,
        0,
        "{PreviousScrollPage} stays on the page"
    );
    session.keys("shift-r");

    let mode = |session: &Session| session.read(|view| view.book_setting().page_mode);
    assert_eq!(mode(&session), PageMode::SinglePage);
    session.run("TogglePageMode", TogglePageMode, Answer::None);
    assert_eq!(mode(&session), PageMode::WidePage, "{TogglePageMode}");
    assert!(session.title().contains("1–2/5"), "{}", session.title());
    // Two pages at a time, a step moves by one page where a turn moves by
    // two. From 1–2 the step shows 2–3, where a turn would show 3–4; from
    // 4–5 the step back shows 3–4, where a turn back would show 2–3.
    session.run("NextOnePage", NextOnePage, Answer::None);
    session.wait_for_page(NextOnePage, 1);
    session.keys("pagedown");
    session.wait_for_page(PreviousOnePage, 3);
    session.run("PrevOnePage", PreviousOnePage, Answer::None);
    session.wait_for_page(PreviousOnePage, 2);
    session.keys("home");
    session.wait_for_page(SetSinglePage, 0);

    session.run("SetPageModeOne", SetSinglePage, Answer::None);
    assert_eq!(mode(&session), PageMode::SinglePage, "{SetSinglePage}");
    assert!(session.title().contains(" 1/5 "), "{}", session.title());

    let divide = |session: &Session| session.read(|view| view.book_setting().divide_page);
    assert!(!divide(&session));
    session.run(
        "ToggleIsSupportedDividePage",
        ToggleDividePages,
        Answer::None,
    );
    assert!(divide(&session), "{ToggleDividePages}");

    session.run("SetPageModeTwo", SetFacingPages, Answer::None);
    assert_eq!(mode(&session), PageMode::WidePage, "{SetFacingPages}");
    assert!(session.title().contains("1–2/5"), "{}", session.title());
    let wide = |session: &Session| session.read(|view| view.book_setting().wide_page);
    let before = wide(&session);
    session.run("ToggleIsSupportedWidePage", ToggleWidePages, Answer::None);
    assert_eq!(wide(&session), !before, "{ToggleWidePages}");

    let order = |session: &Session| session.read(|view| view.book_setting().read_order);
    assert_eq!(order(&session), ReadOrder::RightToLeft);
    session.run("ToggleBookReadOrder", ToggleReadOrder, Answer::None);
    assert_eq!(order(&session), ReadOrder::LeftToRight, "{ToggleReadOrder}");
    session.run("SetBookReadOrderRight", SetReadOrder, Answer::Accept);
    assert_eq!(order(&session), ReadOrder::RightToLeft, "{SetReadOrder}");

    assert_eq!(session.ran, PAGES);
    session.shutdown();
}

#[test]
fn the_view_panels_and_window_follow_their_commands() {
    let directory = tempfile::tempdir().unwrap();
    settings(directory.path());
    let book = folder_book(directory.path(), "Chapter");
    let mut session = Session::open(directory.path(), &book);
    use CommandId::*;
    session.wait_for_page(CycleStretch, 0);

    let stretch = |session: &Session| session.book().stretch;
    let before = stretch(&session);
    session.run("ToggleStretchMode", CycleStretch, Answer::None);
    assert_ne!(stretch(&session), before, "{CycleStretch}");
    session.run("SetStretchModeNone", ActualSize, Answer::None);
    assert_eq!(stretch(&session), Stretch::ActualSize, "{ActualSize}");
    session.run("SetStretchModeUniform", FitToWindow, Answer::None);
    assert_eq!(stretch(&session), Stretch::Fit, "{FitToWindow}");

    let view = |session: &Session| session.read(ReaderView::view_transform);
    let fitted = view(&session);
    session.run("ViewScaleUp", ZoomIn, Answer::None);
    let zoomed = view(&session);
    assert!(zoomed.scale() > fitted.scale(), "{ZoomIn}: {zoomed:?}");
    session.run("ViewScaleDown", ZoomOut, Answer::None);
    assert!(view(&session).scale() < zoomed.scale(), "{ZoomOut}");
    // Zoomed in, the page is taller than the window and can move.
    session.keys("= = =");
    let tall = view(&session);
    session.run("ViewScrollDown", PanView, Answer::Accept);
    assert_ne!(view(&session).offset(), tall.offset(), "{PanView}");
    assert_ne!(view(&session).scale(), fitted.scale());
    session.run("ViewScaleStretch", RefitView, Answer::None);
    assert_eq!(view(&session).scale(), fitted.scale(), "{RefitView}");

    let angle = view(&session).angle();
    session.run("ViewRotateRight", RotateRight, Answer::None);
    assert_ne!(view(&session).angle(), angle, "{RotateRight}");
    session.run("ViewRotateLeft", RotateLeft, Answer::None);
    assert_eq!(view(&session).angle(), angle, "{RotateLeft}");
    assert!(!session.book().flipped_horizontal);
    session.run("ToggleViewFlipHorizontal", FlipHorizontal, Answer::None);
    assert!(session.book().flipped_horizontal, "{FlipHorizontal}");
    assert!(!session.book().flipped_vertical);
    session.run("ToggleViewFlipVertical", FlipVertical, Answer::None);
    assert!(session.book().flipped_vertical, "{FlipVertical}");
    session.keys("] =");
    assert_ne!(view(&session).angle(), angle);
    assert_ne!(view(&session).scale(), fitted.scale());
    session.run("ViewReset", ResetView, Answer::None);
    assert_eq!(view(&session).angle(), angle, "{ResetView}");
    assert_eq!(view(&session).scale(), fitted.scale(), "{ResetView}");

    assert_ne!(session.window().background, Some(Background::Black));
    session.run("SetBackgroundBlack", SetBackground, Answer::Accept);
    assert_eq!(
        session.window().background,
        Some(Background::Black),
        "{SetBackground}"
    );

    assert!(!session.window().page_list_visible);
    session.run("ToggleVisiblePageList", TogglePageList, Answer::None);
    assert!(session.window().page_list_visible, "{TogglePageList}");
    // The list has the keyboard: End selects its last row and turns nothing.
    assert!(!session.page_focused());
    session.keys("end");
    session.settle();
    assert_eq!(session.page().0, 0);
    session.run("FocusMainView", FocusReader, Answer::None);
    assert!(session.page_focused(), "{FocusReader}");
    // The page has it now, and End is the last page.
    session.keys("end");
    session.wait_for_page(FocusReader, 4);

    let slider = session.window().slider_visible;
    session.run("ToggleVisiblePageSlider", TogglePageSlider, Answer::None);
    assert_eq!(
        session.window().slider_visible,
        !slider,
        "{TogglePageSlider}"
    );
    assert!(!session.window().filmstrip_visible);
    session.run("ToggleVisibleFilmStrip", ToggleFilmstrip, Answer::None);
    assert!(session.window().filmstrip_visible, "{ToggleFilmstrip}");
    let hidden = session.window().filmstrip_hidden;
    session.run("ToggleHideFilmStrip", ToggleHideFilmstrip, Answer::None);
    assert_eq!(
        session.window().filmstrip_hidden,
        !hidden,
        "{ToggleHideFilmstrip}"
    );
    assert!(!session.window().history_visible);
    session.run("ToggleVisibleHistoryList", ToggleHistory, Answer::None);
    assert!(session.window().history_visible, "{ToggleHistory}");
    // GPUI's test window cannot maximize: its `zoom` is unimplemented and it
    // never reports itself maximized. Here the command is only found, offered
    // and owned by the reader; `window_commands` tests run it on a stand-in.
    session.find("ToggleWindowMaximize", MaximizeWindow);
    assert!(ReaderView::runs(MaximizeWindow));
    session.keys("escape");
    session.ran.push(MaximizeWindow);
    assert!(!session.window().fullscreen);
    session.run("ToggleFullScreen", Fullscreen, Answer::None);
    assert!(session.window().fullscreen, "{Fullscreen}");

    assert_eq!(session.ran, VIEW);
    session.shutdown();
}

#[test]
fn page_order_follows_the_sort_commands() {
    let directory = tempfile::tempdir().unwrap();
    settings(directory.path());
    // A folder lists its pages in byte order, `1`, `10`, `2`, where the
    // filename order is `1`, `2`, `10`.
    let book = directory.path().join("Numbers");
    fs::create_dir(&book).unwrap();
    for page in [1, 2, 10] {
        picture(&book.join(format!("{page}.png")), 120, 180);
    }
    let mut session = Session::open(directory.path(), &book);
    use CommandId::*;
    session.wait_for_page(SortPagesByName, 0);
    session.keys("pagedown");
    session.wait_for_page(SortPagesByName, 1);
    assert_eq!(session.page(), (1, PageSortMode::Entry));
    // A new order keeps `10.png` on screen, at its place in that order.
    for (query, id, mode, index) in [
        (
            "SetSortModeFileName",
            SortPagesByName,
            PageSortMode::FileName,
            2,
        ),
        ("SetSortModeEntry", SortPagesByEntry, PageSortMode::Entry, 1),
        ("ToggleSortMode", TogglePageSort, PageSortMode::FileName, 2),
    ] {
        session.run(query, id, Answer::None);
        session.wait(&format!("{id} orders by {mode:?}"), |session| {
            session.page() == (index, mode)
        });
        assert!(session.title().ends_with(" — 10.png"), "{id}");
    }

    assert_eq!(session.ran, SORT);
    session.shutdown();
}

#[test]
fn the_application_runs_the_book_commands() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path();
    settings(profile);
    // Folders come before archives: `B1`, `B2`, then `A.cbz`.
    let shelf = profile.join("Shelf");
    fs::create_dir(&shelf).unwrap();
    picture(&shelf.join("cover.png"), 120, 180);
    sample_cbz(&shelf.join("A.cbz"));
    for name in ["B1", "B2"] {
        fs::create_dir(shelf.join(name)).unwrap();
        picture(&shelf.join(name).join("1.png"), 120, 180);
        picture(&shelf.join(name).join("2.png"), 120, 180);
    }
    let book = shelf.join("B2");
    let mut session = Session::open(profile, &book);
    use CommandId::*;
    let titled = |session: &mut Session, id: CommandId, book: &'static str| {
        session.wait(&format!("{id} opens {book}"), |session| {
            session
                .status()
                .is_some_and(|status| matches!(status, Status::Open(_)))
                && session
                    .title()
                    .starts_with(&format!("Leafturn — {book} — "))
        });
    };
    titled(&mut session, BookmarkToggle, "B2");

    assert!(!session.book().bookmarked);
    session.run("ToggleBookmark", BookmarkToggle, Answer::None);
    assert!(session.book().bookmarked, "{BookmarkToggle}");
    assert!(
        session.library.is_bookmarked(&book.canonicalize().unwrap()),
        "{BookmarkToggle}"
    );

    // A page added on disk appears once the book is read again.
    assert_eq!(session.book().page_count, 2);
    picture(&book.join("3.png"), 120, 180);
    session.run("ReLoad", ReloadBook, Answer::None);
    session.wait(&format!("{ReloadBook} lists the new page"), |session| {
        session
            .book_state()
            .is_some_and(|book| book.page_count == 3)
    });

    session.run("NextBook", NextBook, Answer::None);
    titled(&mut session, NextBook, "A.cbz");
    session.run("PrevBook", PreviousBook, Answer::None);
    titled(&mut session, PreviousBook, "B2");
    session.run("MoveToParentBook", ParentBook, Answer::None);
    titled(&mut session, ParentBook, "Shelf");

    session.run("Unload", CloseBook, Answer::None);
    assert_eq!(session.status(), Some(Status::Empty), "{CloseBook}");

    session.run("LoadAs", OpenBook, Answer::None);
    assert!(session.app.did_prompt_for_paths(), "{OpenBook}");
    let archive = shelf.join("A.cbz");
    session
        .app
        .simulate_path_prompt_response(|_| Some(vec![archive.clone()]));
    titled(&mut session, OpenBook, "A.cbz");

    // Nothing is written until the close writes it.
    session.keys("pagedown");
    session.wait_for_page(CloseApplication, 1);
    let saved = Library::open(&profile.join("library.sqlite"), true)
        .unwrap()
        .recall(&archive)
        .map(|memory| memory.setting.page);
    assert_ne!(saved.as_deref(), Some("chapter/page 2.PNG"));
    let journal = session.library.handle();
    let commits = journal.commits();
    session.run("CloseApplication", CloseApplication, Answer::None);
    session.wait(
        &format!("{CloseApplication} writes the reading"),
        |session| {
            session
                .app
                .executor()
                .advance_clock(Duration::from_millis(20));
            journal.commits() > commits
        },
    );
    let memory = Library::open(&profile.join("library.sqlite"), true)
        .unwrap()
        .recall(&archive)
        .expect("the close remembers the book");
    assert_eq!(memory.setting.page, "chapter/page 2.PNG");

    assert_eq!(session.ran, BOOKS);
    session.shutdown();
}
