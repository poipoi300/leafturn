use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};
use lt_catalog::{
    library::Timestamp,
    store::{NewEntry, Writer},
};
use lt_core::locator::PageSelector;
use lt_platform::profile::{Environment, Profile, ProfileMode};
use lt_ui::reader::{QuickOpenCategory, QuickOpenRow};

use super::*;

fn copy_book(directory: &Path, name: &str) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
    let path = directory.join(name);
    std::fs::copy(fixture, &path).unwrap();
    path.canonicalize().unwrap()
}

struct Reader {
    app: TestAppContext,
    window: ReaderWindow,
}

impl Reader {
    fn open(library: &Path, book: &Path) -> Self {
        Self::open_in(library, book, None)
    }

    /// Opens `book` in the workspace of `profile`, if one is given.
    fn open_in(library: &Path, book: &Path, profile: Option<&Profile>) -> Self {
        let args = crate::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--library".as_ref(),
                library.as_os_str(),
                book.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args_with(&args, profile)
            .unwrap()
            .with_library();
        let app = TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            crate::open_window(book.to_owned(), launch, cx).unwrap()
        });
        let mut reader = Self { app, window };
        reader
            .app
            .update_window(window.into(), |_, window, _| window.activate_window())
            .unwrap();
        reader.wait(|reader| reader.title().contains("page 10.png"));
        reader
    }

    fn wait(&mut self, ready: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.app.run_until_parked();
            self.app
                .update_window(self.window.into(), |_, window, cx| {
                    window.draw(cx).clear(cx)
                })
                .unwrap();
            if ready(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "Timed out, title: {}",
                self.title()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn read<T>(&mut self, read: impl FnOnce(&ReaderView) -> T) -> T {
        self.app
            .update(|cx| self.window.update(cx, |view, _, _| read(view)).unwrap())
    }

    fn keys(&mut self, keys: &str) {
        self.app.simulate_keystrokes(self.window.into(), keys);
    }

    fn query(&mut self, query: &str) {
        self.app.simulate_input(self.window.into(), query);
    }

    fn title(&self) -> String {
        VisualTestContext::from_window(self.window.into(), &self.app)
            .window_title()
            .unwrap()
    }

    fn rows(&mut self) -> Vec<QuickOpenRow> {
        self.read(|view| view.quick_open_rows().0)
    }

    fn root(&mut self) -> gpui_kit::EntityId {
        self.app
            .update(|cx| self.window.root(cx))
            .unwrap()
            .entity_id()
    }
}

fn add_bookmarks(writer: &mut Writer<'_>, path: &Path) -> Result<(), StoreError> {
    let book = writer.native_book(path)?;
    let folder = writer.add_bookmark_folder(None, "Reading list", None)?;
    writer.add_bookmark(Some(folder), book, Some("A named bookmark"), Timestamp(1))?;
    let unresolved = writer.neeview_book(r"Z:\Unmapped\Legacy.cbz", None)?;
    writer.add_bookmark(None, unresolved, None, Timestamp(2))?;
    Ok(())
}

#[test]
fn the_quick_open_catalog_and_journal_see_the_same_bookmarks() {
    use lt_catalog::journal::BookmarkChange;

    let scratch = tempfile::tempdir().unwrap();
    let book = copy_book(scratch.path(), "Book.cbz");
    let library =
        crate::remember::Library::open(&scratch.path().join("library.sqlite"), true).unwrap();
    let catalog = library.read_only().unwrap();
    assert!(rows(&catalog).unwrap().is_empty());

    assert!(library.bookmark(&book, BookmarkChange::On).unwrap());
    assert!(library.is_bookmarked(&book));
    let list = rows(&catalog).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].path, Ok(book.clone()));
    assert!(!library.bookmark(&book, BookmarkChange::Off).unwrap());
    assert!(rows(&catalog).unwrap().is_empty());
}

#[test]
fn live_quick_open_searches_catalog_and_opens_the_selected_occurrence() {
    let scratch = tempfile::tempdir().unwrap();
    let library = scratch.path().join("library.sqlite");
    let a = copy_book(scratch.path(), "Current.cbz");
    let b = copy_book(scratch.path(), "Selected.cbz");
    let launch = ReaderLaunch::default();
    let loaded = launch.load(&b, None, None).unwrap();
    let locators = [0, 2].map(|index| {
        let request = loaded.book.order().request(index).unwrap();
        loaded.book.locator(request.handle()).unwrap()
    });
    assert!(matches!(
        locators[1].occurrence.selector,
        PageSelector::Member { duplicate: 1, .. }
    ));

    let mut catalog = Catalog::open(&library).unwrap();
    catalog
        .write(|writer| {
            add_bookmarks(writer, &b)?;
            let playlist = writer.create_playlist("Evening.nvpls")?;
            let location = writer.native_location(&b)?;
            let book = writer.native_book(&b)?;
            writer.set_history(book, Some(Timestamp(1)))?;
            let entry = NewEntry {
                location,
                name: Some("Twin".into()),
                unlinked: false,
            };
            let entries = writer.insert_entries(playlist, None, &[entry.clone(), entry])?;
            for (entry, locator) in entries.into_iter().zip(&locators) {
                writer.set_page_mark(entry, book, locator, Timestamp(2))?;
            }
            let playlist = writer.create_playlist("Morning.nvpls")?;
            let location = writer.native_location(&a)?;
            writer.insert_entries(
                playlist,
                None,
                &[NewEntry {
                    location,
                    name: None,
                    unlinked: true,
                }],
            )?;
            Ok(())
        })
        .unwrap();
    drop(catalog);

    let mut reader = Reader::open(&library, &a);
    reader.keys("ctrl-g");
    reader.wait(|reader| {
        reader
            .rows()
            .iter()
            .any(|row| row.category == QuickOpenCategory::Playlist)
    });
    let all = reader.rows();
    assert_eq!(
        all.iter()
            .filter(|row| row.category == QuickOpenCategory::Bookmark)
            .map(|row| (row.label.as_str(), row.unreachable))
            .collect::<Vec<_>>(),
        [
            ("A named bookmark", None),
            ("Legacy.cbz", Some(Unreachable::Unresolved)),
        ],
    );
    assert!(
        all.iter()
            .any(|row| row.category == QuickOpenCategory::History && row.label == "Selected.cbz")
    );
    assert!(
        all.iter()
            .any(|row| row.category == QuickOpenCategory::Page)
    );

    reader.query("b: named");
    assert_eq!(reader.rows()[0].label, "A named bookmark");
    let original = reader.root();
    reader.keys("enter");
    reader.wait(|reader| reader.title().contains("Selected.cbz"));
    assert_ne!(reader.root(), original);
    assert!(!reader.read(ReaderView::quick_open_open));

    reader.keys("ctrl-g");
    reader.query("l: Evening");
    reader.wait(|reader| reader.rows().len() == 2);
    assert!(reader.rows().iter().all(|row| row.label == "Twin"));
    let previous = reader.root();
    reader.keys("down enter");
    reader.wait(|reader| reader.root() != previous && reader.title().contains("3/3"));
    assert!(!reader.read(ReaderView::quick_open_open));

    reader.keys("ctrl-g");
    reader.query("2");
    reader.keys("enter");
    reader.wait(|reader| reader.title().ends_with("chapter/page 2.PNG"));
    assert!(!reader.read(ReaderView::quick_open_open));

    reader.keys("ctrl-g");
    reader.query("l: morning");
    reader.wait(|reader| {
        reader
            .rows()
            .first()
            .is_some_and(|row| row.label == "Current.cbz")
    });
    reader.keys("enter");
    reader.wait(|reader| reader.title().contains("Current.cbz"));

    reader.keys("ctrl-g");
    reader.query("h: selected");
    reader.wait(|reader| {
        reader
            .rows()
            .first()
            .is_some_and(|row| row.label == "Selected.cbz")
    });
    reader.keys("enter");
    reader.wait(|reader| {
        reader.title().contains("Selected.cbz") && reader.title().ends_with("chapter/page 2.PNG")
    });
}

#[test]
fn stale_bookmarks_and_an_invalid_recent_book_leave_quick_open_in_place() {
    let scratch = tempfile::tempdir().unwrap();
    let library = scratch.path().join("library.sqlite");
    let current = copy_book(scratch.path(), "Current.cbz");
    let missing = copy_book(scratch.path(), "Vanishing.cbz");
    let removed = copy_book(scratch.path(), "Removed bookmark.cbz");
    let corrupt = scratch.path().join("Broken.cbz");
    std::fs::write(&corrupt, b"not a zip").unwrap();
    let corrupt = corrupt.canonicalize().unwrap();
    let mut catalog = Catalog::open(&library).unwrap();
    let removed = catalog
        .write(|writer| {
            let book = writer.native_book(&missing)?;
            writer.set_bookmark(book, Some(Timestamp(1)))?;
            let book = writer.native_book(&corrupt)?;
            writer.set_history(book, Some(Timestamp(2)))?;
            let book = writer.native_book(&removed)?;
            writer.add_bookmark(None, book, None, Timestamp(3))
        })
        .unwrap();
    drop(catalog);

    let mut reader = Reader::open(&library, &current);
    reader.keys("ctrl-g");
    reader.wait(|reader| reader.rows().iter().any(|row| row.label == "Vanishing.cbz"));
    let original = reader.root();
    std::fs::remove_file(missing).unwrap();
    reader.query("b: vanish");
    reader.keys("enter");
    reader.wait(|reader| reader.read(ReaderView::quick_open_message).is_some());
    assert_eq!(reader.root(), original);

    reader.keys("escape ctrl-g");
    reader.query("b: removed");
    reader.wait(|reader| {
        reader
            .rows()
            .iter()
            .any(|row| row.label == "Removed bookmark.cbz")
    });
    Catalog::open(&library)
        .unwrap()
        .write(|writer| writer.remove_bookmark_node(removed))
        .unwrap();
    reader.keys("enter");
    reader.wait(|reader| reader.read(ReaderView::quick_open_message).is_some());
    assert!(
        reader
            .read(ReaderView::quick_open_message)
            .unwrap()
            .contains("was removed")
    );
    assert_eq!(reader.root(), original);

    reader.keys("escape ctrl-g");
    reader.query("h: broken");
    reader.wait(|reader| reader.rows().iter().any(|row| row.label == "Broken.cbz"));
    reader.keys("enter");
    reader.wait(|reader| reader.read(ReaderView::quick_open_message).is_some());
    assert_eq!(reader.root(), original);
    assert!(reader.read(ReaderView::quick_open_open));
    reader.keys("escape pagedown");
    reader.wait(|reader| reader.title().ends_with("chapter/page 2.PNG"));
}

#[test]
fn a_bookmark_with_an_invalid_first_image_leaves_the_original_reader_open() {
    let scratch = tempfile::tempdir().unwrap();
    let library = scratch.path().join("library.sqlite");
    let current = copy_book(scratch.path(), "Current.cbz");
    let corrupt = scratch.path().join("Invalid PNG book");
    std::fs::create_dir(&corrupt).unwrap();
    std::fs::write(corrupt.join("01.png"), b"invalid PNG bytes").unwrap();
    let mut catalog = Catalog::open(&library).unwrap();
    catalog
        .write(|writer| {
            let book = writer.native_book(&corrupt.canonicalize()?)?;
            writer.set_bookmark(book, Some(Timestamp(1)))
        })
        .unwrap();
    drop(catalog);

    let mut reader = Reader::open(&library, &current);
    reader.keys("ctrl-g");
    reader.query("b: Invalid");
    reader.wait(|reader| {
        reader
            .rows()
            .first()
            .is_some_and(|row| row.label == "Invalid PNG book")
    });
    let original = reader.root();
    reader.keys("enter");
    reader.wait(|reader| {
        reader.read(ReaderView::quick_open_message).is_some() || reader.root() != original
    });
    assert_eq!(reader.root(), original);
    assert!(reader.read(ReaderView::quick_open_open));
    assert!(reader.title().contains("Current.cbz"));
}

#[test]
fn replacing_a_reader_reuses_the_preview_checked_before_the_file_went_away() {
    let scratch = tempfile::tempdir().unwrap();
    let library = scratch.path().join("library.sqlite");
    let current = copy_book(scratch.path(), "Current.cbz");
    let next = copy_book(scratch.path(), "Checked.cbz");
    let mut reader = Reader::open(&library, &current);
    let opening = Rc::new(RefCell::new(None));
    reader.app.update(|cx| {
        let target = QuickOpenSelection::Recent(lt_ui::reader::RecentBook {
            key: 0,
            name: "Checked.cbz".into(),
            path: Some(next.clone()),
            page: None,
            unreachable: None,
        });
        let prepared =
            LibraryItems(ReaderLaunch::default()).prepare(target, reader.window.into(), cx);
        let opening = opening.clone();
        cx.spawn(async move |_| {
            let prepared = prepared.await;
            *opening.borrow_mut() = Some(prepared);
        })
        .detach();
    });
    reader.wait(|_| opening.borrow().is_some());
    let commit = opening.borrow_mut().take().unwrap().unwrap();
    std::fs::remove_file(next).unwrap();

    reader.app.update(commit).unwrap();
    reader.wait(|reader| {
        reader.title().contains("Checked.cbz") && reader.title().ends_with("page 10.png")
    });
}

#[test]
fn quick_open_replaces_the_reader_inside_the_profile_workspace() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::resolve(
        ProfileMode::Portable,
        &Environment {
            executable_directory: Some(scratch.path().to_owned()),
            ..Environment::from_process()
        },
    )
    .unwrap();
    let library = scratch.path().join("library.sqlite");
    let current = copy_book(scratch.path(), "Current.cbz");
    let next = copy_book(scratch.path(), "Selected.cbz");
    let mut catalog = Catalog::open(&library).unwrap();
    catalog
        .write(|writer| add_bookmarks(writer, &next))
        .unwrap();
    drop(catalog);

    let mut reader = Reader::open_in(&library, &current, Some(&profile));
    let host = reader
        .app
        .update(|cx| reader.window.dock_host(cx).cloned())
        .expect("the profile reader is docked");
    reader.keys("ctrl-g");
    reader.query("b: named");
    reader.wait(|reader| {
        reader
            .rows()
            .first()
            .is_some_and(|row| row.label == "A named bookmark")
    });
    let original = reader.root();
    reader.keys("enter");
    reader.wait(|reader| reader.title().contains("Selected.cbz"));
    assert_ne!(reader.root(), original);
    assert!(!reader.read(ReaderView::quick_open_open));
    assert_eq!(
        reader.app.update(|cx| reader.window.dock_host(cx).cloned()),
        Some(host)
    );
}
