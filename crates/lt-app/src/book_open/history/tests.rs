use crate::reader_window::ReaderWindow;

use std::path::{Path, PathBuf};

use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};
use lt_catalog::{library::Timestamp, store::Catalog};
use lt_ui::reader::ReaderView;

use super::*;

/// Reads `sample.cbz` as A, B and C in one window, then reopens A from the
/// history panel. The sample's members are `page 10.png`,
/// `chapter/page 2.PNG` and a second `page 10.png`.
#[test]
fn the_history_panel_reopens_a_recent_book_at_its_saved_page() {
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("library.sqlite");
    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
    let [a, b, c] = ["A.cbz", "B.cbz", "C.cbz"].map(|name| {
        let path = directory.path().join(name);
        std::fs::copy(&sample, &path).unwrap();
        path.canonicalize().unwrap()
    });
    // Books imported from NeeView that cannot open here: one with no place
    // yet, one whose mapping no resolver has confirmed, and a virtual place.
    let mut catalog = Catalog::open(&library).unwrap();
    let hinted = directory.path().join("Hint.cbz");
    let gone = catalog
        .write(|writer| {
            let gone = writer.neeview_book(r"D:\Old\Gone.cbz", None)?;
            let hint = writer.neeview_book(r"E:\Hint.cbz", Some(&hinted))?;
            let place = writer.neeview_book("bookmark:/To read/", None)?;
            for (id, at) in [(gone, 1), (hint, 1), (place, 0)] {
                writer.set_history(id, Some(Timestamp(at)))?;
            }
            Ok(gone)
        })
        .unwrap();
    drop(catalog);

    let args = super::super::super::arguments()
        .try_get_matches_from([
            "lt-app".as_ref(),
            "--library".as_ref(),
            library.as_os_str(),
            a.as_os_str(),
        ])
        .unwrap();
    let launch = ReaderLaunch::from_args(&args).unwrap();
    let mut app = TestAppContext::single();
    let window = app.update(|cx| {
        launch.bind_open(cx);
        super::super::super::open_window(a.clone(), launch.clone(), cx).unwrap()
    });
    let settle = |app: &mut TestAppContext| {
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
    };
    let keys = |app: &mut TestAppContext, keys: &str| {
        for key in keys.split_whitespace() {
            app.simulate_keystrokes(window.into(), key);
            settle(app);
        }
    };
    let title = |app: &TestAppContext| {
        VisualTestContext::from_window(window.into(), app)
            .window_title()
            .unwrap()
    };
    // The title names the book, then the page position and the page.
    let shows = |app: &TestAppContext, book: &str, page: &str| {
        let title = title(app);
        assert!(
            title.starts_with(&format!("Leafturn — {book} — ")) && title.ends_with(page),
            "{title}"
        );
    };
    settle(&mut app);
    keys(&mut app, "pagedown");
    shows(&app, "A.cbz", "chapter/page 2.PNG");
    for book in [&b, &c] {
        app.update(|cx| launch.clone().replace(book.clone(), window, cx))
            .unwrap();
        settle(&mut app);
    }
    shows(&app, "C.cbz", "page 10.png");

    keys(&mut app, "h");
    let rows = |app: &mut TestAppContext| {
        read(app, window, |view| {
            let (books, cursor) = view.history_rows().unwrap();
            (books.to_vec(), cursor)
        })
    };
    let (books, cursor) = rows(&mut app);
    assert_eq!(cursor, 0);
    let listed: Vec<_> = books
        .iter()
        .map(|book| (book.name.as_str(), book.page.as_deref(), book.unreachable))
        .collect();
    assert_eq!(
        listed,
        [
            ("C.cbz", Some("page 10.png"), None),
            ("B.cbz", Some("page 10.png"), None),
            ("A.cbz", Some("chapter/page 2.PNG"), None),
            ("Gone.cbz", None, Some(Unreachable::Unresolved)),
            ("Hint.cbz", None, Some(Unreachable::Unresolved)),
            ("To read", None, Some(Unreachable::Virtual)),
        ]
    );
    assert_eq!(books[3].key, gone.get());
    let paths: Vec<_> = books.iter().map(|book| book.path.clone()).collect();
    assert_eq!(
        paths,
        [
            Some(c.clone()),
            Some(b.clone()),
            Some(a.clone()),
            None,
            None,
            None
        ]
    );

    // A book with no place here says why and keeps its row.
    for (pressed, says) in [
        (
            "end enter",
            "Cannot open To read — it is a NeeView virtual place.",
        ),
        (
            "up enter",
            "Cannot open Hint.cbz — it has no place on this computer yet.",
        ),
    ] {
        keys(&mut app, pressed);
        read(&mut app, window, |view| {
            assert_eq!(view.history_message(), Some(says));
        });
    }
    shows(&app, "C.cbz", "page 10.png");

    // Enter reopens A at the page it was left on, through the same opening
    // as any book, and the panel closes with the old reader.
    keys(&mut app, "home down down enter");
    shows(&app, "A.cbz", "chapter/page 2.PNG");
    read(&mut app, window, |view| {
        assert!(view.history_rows().is_none())
    });

    // A book whose file has gone is listed as missing and refused.
    std::fs::remove_file(&b).unwrap();
    keys(&mut app, "h");
    let (books, _) = rows(&mut app);
    let names: Vec<_> = books.iter().map(|book| book.name.as_str()).collect();
    assert_eq!(
        names,
        ["A.cbz", "C.cbz", "B.cbz", "Gone.cbz", "Hint.cbz", "To read"]
    );
    assert_eq!(books[2].unreachable, Some(Unreachable::Missing));
    keys(&mut app, "down down enter");
    read(&mut app, window, |view| {
        let message = view.history_message().unwrap();
        assert!(message.contains("B.cbz"), "{message}");
        assert_eq!(view.history_rows().unwrap().0.len(), 6);
    });
    shows(&app, "A.cbz", "chapter/page 2.PNG");

    // A file that vanished after it was listed is refused by the reopen.
    keys(&mut app, "escape");
    std::fs::remove_file(&c).unwrap();
    app.update(|cx| {
        let book = RecentBook {
            key: 0,
            name: "C.cbz".into(),
            path: Some(c.clone()),
            page: None,
            unreachable: None,
        };
        let error = RecentBooks(launch.clone())
            .reopen(&book, window.into(), cx)
            .unwrap_err();
        assert!(error.contains("C.cbz"), "{error}");
    });
    app.update(|cx| cx.shutdown());
}

fn read<R>(
    app: &mut TestAppContext,
    window: ReaderWindow,
    check: impl FnOnce(&ReaderView) -> R,
) -> R {
    app.update(|cx| window.update(cx, |view, _, _| check(view)).unwrap())
}

#[test]
fn a_legacy_location_is_named_by_its_last_component() {
    for (spelling, name) in [
        (r"D:\Comics\Gone.cbz", "Gone.cbz"),
        (r"\\server\share\Folder\", "Folder"),
        ("bookmark:/To read/", "To read"),
        ("/", "/"),
        ("Plain", "Plain"),
    ] {
        assert_eq!(legacy_name(spelling), name, "{spelling}");
    }
    assert_eq!(file_name(&PathBuf::from("/books/A.cbz")), "A.cbz");
    assert_eq!(file_name(Path::new("/")), "/");
}
