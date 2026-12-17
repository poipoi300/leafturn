//! Exercise the shipped reader entry points with synthetic books on GPUI's test platform.

use std::{
    fs,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext, WindowHandle};
use lt_command::CommandId;
use lt_core::{book_setting::ReadOrder, spread::Half};
use lt_settings::native::{NativeSettings, SettingsFile};
use lt_ui::reader::{ReaderView, StartPage, ThemeSource, ThemeType};

use super::ReaderLaunch;
use crate::adjacent::ActiveBooks;

struct ReaderSession {
    app: TestAppContext,
    reader: WindowHandle<ReaderView>,
}

impl ReaderSession {
    fn open(directory: &Path, book: &Path) -> Self {
        let args = crate::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                directory.join("settings.toml").as_os_str(),
                "--library".as_ref(),
                directory.join("library.sqlite").as_os_str(),
                book.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args_with(&args, None).unwrap();
        let request = crate::command_line_request(&args, directory);
        let (_sender, incoming) = async_channel::unbounded();
        let app = TestAppContext::single();
        let reader = app.update(|cx| {
            cx.set_reduce_motion(true);
            crate::start_reader(
                launch,
                &request,
                incoming,
                None,
                &Arc::new(AtomicBool::new(false)),
                cx,
            )
            .unwrap();
            let [window] = cx.windows().try_into().expect("one reader window");
            window.downcast().unwrap()
        });
        let mut session = Self { app, reader };
        session
            .app
            .update_window(reader.into(), |_, window, _| window.activate_window())
            .unwrap();
        session.draw();
        session
    }

    fn draw(&mut self) {
        self.app.run_until_parked();
        self.app
            .update_window(self.reader.into(), |_, window, cx| {
                window.draw(cx).clear(cx)
            })
            .unwrap();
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

    fn palette(&mut self, query: &str, command: CommandId) {
        self.keys("ctrl-shift-p");
        self.app.simulate_input(self.reader.into(), query);
        self.draw();
        self.read(|reader| {
            let rows = reader.palette_rows().0;
            let row = rows.first().expect("the palette found the command");
            assert_eq!(row.id, command, "palette query {query:?}");
            assert_eq!(row.availability, Ok(()), "palette query {query:?}");
        });
        self.keys("enter");
    }

    fn page(&mut self, title: &str, index: usize, half: Option<Half>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut visual = VisualTestContext::from_window(self.reader.into(), &self.app);
        loop {
            self.draw();
            let actual = visual.window_title();
            let start = self.app.update(|cx| {
                ActiveBooks::position(self.reader.window_id(), cx).map(|position| position.start)
            });
            if actual.as_deref() == Some(title)
                && start == Some(StartPage { index, half })
                && self.read(|view| view.settled() && view.status_message().is_none())
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected {title:?} at {index}/{half:?}, got {actual:?} at {start:?}, reader message: {:?}",
                self.read(|view| view.status_message().map(str::to_owned))
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn shutdown(self) {
        self.app.update(|cx| cx.shutdown());
    }
}

#[test]
fn reading_mvp_replays_p0_workflows_through_supported_entry_points() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let folder = root.join("Chapter");
    fs::create_dir(&folder).unwrap();
    for (name, width, height, ink) in [
        ("01-cover.png", 120, 180, [40, 80, 120, 255]),
        ("02-portrait.png", 120, 180, [80, 120, 40, 255]),
        ("03-spread.png", 280, 160, [120, 40, 80, 255]),
        ("04-end.png", 120, 180, [160, 120, 80, 255]),
    ] {
        image::RgbaImage::from_pixel(width, height, image::Rgba(ink))
            .save(folder.join(name))
            .unwrap();
    }
    let archive = root.join("Next Chapter.cbz");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz"),
        &archive,
    )
    .unwrap();
    let file = SettingsFile::new(root.join("settings.toml"));
    let mut settings = NativeSettings {
        theme: ThemeType::Light,
        ..NativeSettings::default()
    };
    settings.default_book.read_order = ReadOrder::LeftToRight;
    file.save(&settings).unwrap();

    const COVER: &str = "Leafturn — Chapter — 1/4 — 01-cover.png";
    const PORTRAIT: &str = "Leafturn — Chapter — 2/4 — 02-portrait.png";
    const SPREAD: &str = "Leafturn — Chapter — 3/4 — 03-spread.png";
    const END: &str = "Leafturn — Chapter — 4/4 — 04-end.png";
    let mut reader = ReaderSession::open(root, &folder);
    reader.page(COVER, 0, None);
    assert_eq!(reader.read(ReaderView::theme_source), ThemeSource::Light);
    assert_eq!(
        reader.read(|view| view.book_setting().read_order),
        ReadOrder::LeftToRight
    );
    reader.keys("t");
    assert_eq!(reader.read(ReaderView::theme_source), ThemeSource::Dark);

    reader.keys("s");
    reader.page("Leafturn — Chapter — 1–2/4 — 01-cover.png", 0, None);
    reader.keys("pagedown");
    reader.page(SPREAD, 2, None);
    reader.keys("pageup");
    reader.page("Leafturn — Chapter — 1–2/4 — 01-cover.png", 0, None);
    reader.keys("s");
    reader.page(COVER, 0, None);

    // From the canvas, F6 focuses the slider. Up changes its value by one.
    reader.keys("f6 up");
    reader.page(PORTRAIT, 1, None);
    reader.keys("escape p end");
    assert!(reader.read(|view| view.window_state().page_list_visible));
    reader.page(PORTRAIT, 1, None);
    reader.keys("enter");
    reader.page(END, 3, None);
    reader.keys("p");

    reader.palette("ToggleVisibleFilmStrip", CommandId::ToggleFilmstrip);
    assert!(reader.read(|view| view.window_state().filmstrip_visible));
    reader.keys("f6 f6 home");
    reader.page(END, 3, None);
    reader.keys("enter");
    reader.page(COVER, 0, None);
    reader.keys("escape");

    reader.palette("ToggleBookReadOrder", CommandId::ToggleReadOrder);
    assert_eq!(
        reader.read(|view| view.book_setting().read_order),
        ReadOrder::RightToLeft
    );
    reader.palette("ToggleIsSupportedDividePage", CommandId::ToggleDividePages);
    reader.keys("pagedown");
    reader.page(PORTRAIT, 1, None);
    reader.keys("pagedown");
    reader.page(SPREAD, 2, Some(Half::Right));
    reader.keys("pagedown");
    reader.page(SPREAD, 2, Some(Half::Left));

    reader.keys("ctrl-o");
    assert!(reader.app.did_prompt_for_paths());
    reader.app.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories);
        Some(vec![archive])
    });
    reader.page("Leafturn — Next Chapter.cbz — 1/3 — page 10.png", 0, None);
    reader.keys("pagedown");
    reader.page(
        "Leafturn — Next Chapter.cbz — 2/3 — chapter/page 2.PNG",
        1,
        None,
    );

    reader.keys("h");
    let saved = reader.read(|view| {
        let (rows, _) = view.history_rows().expect("history opens");
        let (index, book) = rows
            .iter()
            .enumerate()
            .find(|(_, book)| book.name == "Chapter")
            .unwrap();
        assert_eq!(book.page.as_deref(), Some("03-spread.png"));
        index
    });
    reader.keys("home");
    for _ in 0..saved {
        reader.keys("down");
    }
    reader.keys("enter");
    reader.page(SPREAD, 2, Some(Half::Left));
    reader.shutdown();

    let mut restarted = ReaderSession::open(root, &folder);
    restarted.page(SPREAD, 2, Some(Half::Left));
    assert_eq!(restarted.read(ReaderView::theme_source), ThemeSource::Dark);
    restarted.keys("pagedown");
    restarted.page(END, 3, None);
    restarted.shutdown();
}
