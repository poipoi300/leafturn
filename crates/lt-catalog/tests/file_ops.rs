//! Journaled file operations in temporary directories. The trash under test
//! always lives in a temporary data directory, never the user's.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

#[cfg(all(unix, not(target_vendor = "apple")))]
use jiff::tz::TimeZone;
use lt_catalog::{
    file_ops::{
        Desktop, FileError, FileOperation, FileOperationKind, FileOperationState, FileTarget,
        NoTrash, RevealArgument, RevealCommand, Trash, reveal_commands,
    },
    journal::{Journal, JournalConfig, JournalError, Reading},
    library::{FolderState, Timestamp},
    store::{
        BookResolution, Catalog, FolderConfigEntry, LocationState, NewEntry, QuickAccessNodeKind,
        SavedOccurrence, StoreError,
    },
};
use lt_core::{
    book_setting::BookSetting,
    locator::{FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, RootLocator},
};
use lt_source::FileSource;

#[cfg(all(unix, not(target_vendor = "apple")))]
use lt_catalog::file_ops::FreedesktopTrash;

struct Scene {
    directory: tempfile::TempDir,
    catalog: Catalog,
}

impl Scene {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
        fs::create_dir(directory.path().join("books")).unwrap();
        fs::create_dir(directory.path().join("shelf")).unwrap();
        Self { directory, catalog }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.directory.path().join(relative)
    }

    /// Writes a file and returns it as observed.
    fn file(&self, relative: &str, contents: &str) -> FileTarget {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        observed(&path)
    }

    fn run(
        &mut self,
        target: &FileTarget,
        operation: FileOperation,
    ) -> Result<lt_catalog::file_ops::FileOutcome, FileError> {
        self.catalog
            .run_file_operation(target, &operation, &NoTrash, Timestamp(42))
    }
}

fn observed(path: &Path) -> FileTarget {
    FileTarget::Observed {
        path: path.to_owned(),
        evidence: FileSource::path_stamp(path).unwrap(),
    }
}

fn stamp(path: &Path) -> FileStamp {
    FileSource::path_stamp(path).unwrap()
}

#[test]
fn guesses_and_places_that_are_not_files_are_refused_before_anything_starts() {
    let mut scene = Scene::new();
    let hinted = scene.path("books/hinted.zip");
    fs::write(&hinted, "zip").unwrap();
    let evidence = stamp(&hinted);
    let (guessed, unresolved, virtual_book, hint, nowhere, unverified, virtual_place) = scene
        .catalog
        .write(|writer| {
            Ok((
                writer.neeview_book(r"D:\Books\hinted.zip", Some(&hinted))?,
                writer.neeview_book(r"D:\Books\lost.zip", None)?,
                writer.neeview_book("bookmark:", None)?,
                writer.neeview_location(r"D:\Books\hinted.zip", Some(&hinted))?,
                writer.neeview_location(r"D:\Books\lost.zip", None)?,
                writer.native_location(&hinted)?,
                writer.neeview_location("quickaccess:", None)?,
            ))
        })
        .unwrap();
    let page = |selector, evidence| PageLocator {
        root: RootLocator {
            path: hinted.clone(),
            stamp: stamp(&hinted),
        },
        occurrence: OccurrenceLocator { selector, evidence },
    };
    let member = page(
        PageSelector::Member {
            raw_name: Arc::from(&b"001.jpg"[..]),
            duplicate: 0,
        },
        PageEvidence::Member {
            size: None,
            digest: None,
        },
    );
    let named_only = page(PageSelector::Loose, PageEvidence::File(evidence));

    let refusals = [
        (
            FileTarget::Book {
                book: guessed,
                evidence,
            },
            "guessed",
        ),
        (
            FileTarget::Book {
                book: unresolved,
                evidence,
            },
            "unresolved",
        ),
        (
            FileTarget::Book {
                book: virtual_book,
                evidence,
            },
            "virtual",
        ),
        (FileTarget::Location(hint), "guessed"),
        (FileTarget::Location(nowhere), "unresolved"),
        (FileTarget::Location(unverified), "unverified"),
        (FileTarget::Location(virtual_place), "virtual"),
        (
            FileTarget::Page(SavedOccurrence::LegacyFirstMatch(named_only)),
            "named only",
        ),
        (
            FileTarget::Page(SavedOccurrence::Exact(member)),
            "in archive",
        ),
        (
            FileTarget::Observed {
                path: PathBuf::from("books/hinted.zip"),
                evidence,
            },
            "relative",
        ),
    ];
    for (target, expected) in refusals {
        let refused = scene.run(&target, FileOperation::Delete).unwrap_err();
        let kind = match &refused {
            FileError::Guessed(path) if *path == hinted => "guessed",
            FileError::Unresolved => "unresolved",
            FileError::Virtual => "virtual",
            FileError::Unverified(path) if *path == hinted => "unverified",
            FileError::NamedOnly => "named only",
            FileError::InArchive => "in archive",
            FileError::Store(StoreError::RelativePath(_)) => "relative",
            other => panic!("unexpected refusal {other:?}"),
        };
        assert_eq!(kind, expected, "{target:?}");
    }
    assert!(hinted.exists(), "nothing was deleted");
    assert_eq!(scene.catalog.file_operations().unwrap(), []);
}

#[test]
fn an_object_that_changed_or_vanished_since_it_was_observed_is_refused() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "first");
    fs::write(scene.path("books/a.jpg"), "second, longer").unwrap();
    assert!(matches!(
        scene.run(&target, FileOperation::Delete),
        Err(FileError::Changed(path)) if path == scene.path("books/a.jpg")
    ));
    let gone = scene.file("books/b.jpg", "b");
    fs::remove_file(scene.path("books/b.jpg")).unwrap();
    assert!(matches!(
        scene.run(&gone, FileOperation::Delete),
        Err(FileError::Missing(_))
    ));
    assert_eq!(scene.catalog.file_operations().unwrap(), []);
    assert_eq!(
        fs::read_to_string(scene.path("books/a.jpg")).unwrap(),
        "second, longer"
    );
}

#[test]
fn a_copy_lands_under_its_own_name_keeps_its_time_and_never_replaces() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "pixels");
    let modified = fs::metadata(scene.path("books/a.jpg"))
        .unwrap()
        .modified()
        .unwrap();
    let into = scene.path("shelf");

    let outcome = scene
        .run(&target, FileOperation::Copy { into: into.clone() })
        .unwrap();
    let copy = into.join("a.jpg");
    assert_eq!(fs::read_to_string(&copy).unwrap(), "pixels");
    assert_eq!(fs::metadata(&copy).unwrap().modified().unwrap(), modified);
    assert_eq!(
        fs::read_to_string(scene.path("books/a.jpg")).unwrap(),
        "pixels"
    );
    assert_eq!(outcome.record.kind, FileOperationKind::Copy);
    assert_eq!(outcome.record.state, FileOperationState::Done);
    assert_eq!(outcome.record.source, scene.path("books/a.jpg"));
    assert_eq!(outcome.record.destination.as_deref(), Some(copy.as_path()));
    assert_eq!(outcome.record.started_at, Timestamp(42));
    assert!(outcome.record.finished_at.is_some());
    assert_eq!(outcome.relinked, []);

    assert!(matches!(
        scene.run(&target, FileOperation::Copy { into: into.clone() }),
        Err(FileError::Exists(path)) if path == copy
    ));
    assert_eq!(scene.catalog.file_operations().unwrap().len(), 1);
    let names: Vec<_> = fs::read_dir(&into)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["a.jpg"], "no staged copy is left behind");
}

#[test]
fn a_folder_copies_with_everything_in_it() {
    let mut scene = Scene::new();
    scene.file("books/series/vol1/001.jpg", "one");
    scene.file("books/series/vol2/001.jpg", "two");
    #[cfg(unix)]
    std::os::unix::fs::symlink("vol1/001.jpg", scene.path("books/series/cover.jpg")).unwrap();
    let target = observed(&scene.path("books/series"));

    scene
        .run(
            &target,
            FileOperation::Copy {
                into: scene.path("shelf"),
            },
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(scene.path("shelf/series/vol1/001.jpg")).unwrap(),
        "one"
    );
    assert_eq!(
        fs::read_to_string(scene.path("shelf/series/vol2/001.jpg")).unwrap(),
        "two"
    );
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(scene.path("shelf/series/cover.jpg")).unwrap(),
        Path::new("vol1/001.jpg")
    );
    assert!(matches!(
        scene.run(
            &target,
            FileOperation::Copy {
                into: scene.path("books/series/vol1")
            }
        ),
        Err(FileError::IntoItself(_))
    ));
}

#[test]
fn a_move_relinks_the_books_at_and_below_the_path() {
    let mut scene = Scene::new();
    scene.file("books/series/vol1.zip", "one");
    let series = scene.path("books/series");
    let volume = scene.path("books/series/vol1.zip");
    let sibling = scene.path("books/series-two");
    let (folder_book, volume_book, elsewhere) = scene
        .catalog
        .write(|writer| {
            let folder_book = writer.native_book(&series)?;
            let volume_book = writer.native_book(&volume)?;
            let elsewhere = writer.native_book(&sibling)?;
            writer.set_history(volume_book, Some(Timestamp(5)))?;
            writer.set_bookmark(volume_book, Some(Timestamp(6)))?;
            Ok((folder_book, volume_book, elsewhere))
        })
        .unwrap();

    let outcome = scene
        .run(
            &observed(&series),
            FileOperation::Move {
                into: scene.path("shelf"),
            },
        )
        .unwrap();
    assert!(!series.exists());
    assert_eq!(
        fs::read_to_string(scene.path("shelf/series/vol1.zip")).unwrap(),
        "one"
    );
    let mut relinked = outcome.relinked.clone();
    relinked.sort();
    assert_eq!(relinked, [folder_book, volume_book]);
    assert_eq!(
        scene
            .catalog
            .find_native(&scene.path("shelf/series/vol1.zip"))
            .unwrap(),
        Some(volume_book)
    );
    assert_eq!(
        scene
            .catalog
            .find_native(&scene.path("shelf/series"))
            .unwrap(),
        Some(folder_book)
    );
    assert_eq!(scene.catalog.find_native(&volume).unwrap(), None);
    assert_eq!(
        scene
            .catalog
            .find_native(&scene.path("books/series-two"))
            .unwrap(),
        Some(elsewhere),
        "a sibling sharing the name's prefix stays"
    );
    assert!(scene.catalog.is_bookmarked(volume_book).unwrap());
    assert_eq!(scene.catalog.history().unwrap()[0].book, volume_book);
    assert_eq!(outcome.record.kind, FileOperationKind::Move);
}

#[test]
fn a_rename_takes_one_file_name_and_never_replaces() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.zip", "a");
    scene.file("books/taken.zip", "taken");
    let path = scene.path("books/a.zip");
    let book = scene
        .catalog
        .write(|writer| writer.native_book(&path))
        .unwrap();

    for name in ["", ".", "..", "x/y", "y/"] {
        assert!(
            matches!(
                scene.run(&target, FileOperation::Rename { name: name.into() }),
                Err(FileError::InvalidName(_))
            ),
            "{name:?}"
        );
    }
    assert!(matches!(
        scene.run(
            &target,
            FileOperation::Rename {
                name: "taken.zip".into()
            }
        ),
        Err(FileError::Exists(_))
    ));
    let outcome = scene
        .run(
            &target,
            FileOperation::Rename {
                name: "b.zip".into(),
            },
        )
        .unwrap();
    assert_eq!(fs::read_to_string(scene.path("books/b.zip")).unwrap(), "a");
    assert_eq!(
        fs::read_to_string(scene.path("books/taken.zip")).unwrap(),
        "taken"
    );
    assert_eq!(outcome.relinked, [book]);
    assert_eq!(
        scene
            .catalog
            .find_native(&scene.path("books/b.zip"))
            .unwrap(),
        Some(book)
    );
    assert_eq!(outcome.record.kind, FileOperationKind::Rename);
}

#[test]
fn delete_removes_a_file_or_a_whole_folder_and_only_the_link_to_one() {
    let mut scene = Scene::new();
    let file = scene.file("books/a.jpg", "a");
    scene.file("books/series/vol1/001.jpg", "one");
    let folder = observed(&scene.path("books/series"));
    scene.run(&file, FileOperation::Delete).unwrap();
    scene.run(&folder, FileOperation::Delete).unwrap();
    assert!(!scene.path("books/a.jpg").exists());
    assert!(!scene.path("books/series").exists());

    #[cfg(unix)]
    {
        scene.file("books/kept/001.jpg", "kept");
        std::os::unix::fs::symlink("kept", scene.path("books/link")).unwrap();
        let link = observed(&scene.path("books/link"));
        scene.run(&link, FileOperation::Delete).unwrap();
        assert!(fs::symlink_metadata(scene.path("books/link")).is_err());
        assert_eq!(
            fs::read_to_string(scene.path("books/kept/001.jpg")).unwrap(),
            "kept",
            "deleting a link leaves what it points to"
        );
    }
    let kinds: Vec<_> = scene
        .catalog
        .file_operations()
        .unwrap()
        .into_iter()
        .map(|record| (record.kind, record.state, record.destination))
        .collect();
    assert!(
        kinds
            .iter()
            .all(|kind| *kind == (FileOperationKind::Delete, FileOperationState::Done, None))
    );
}

#[test]
fn a_platform_without_a_trash_fails_and_the_journal_says_why() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "a");
    let refused = scene.run(&target, FileOperation::Trash).unwrap_err();
    assert!(matches!(refused, FileError::NoTrash(_)));
    let journal = scene.catalog.file_operations().unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].kind, FileOperationKind::Trash);
    assert_eq!(journal[0].state, FileOperationState::Failed);
    assert_eq!(
        journal[0].detail.as_deref(),
        Some(refused.to_string().as_str())
    );
    assert!(scene.path("books/a.jpg").exists());
}

#[cfg(all(unix, not(target_vendor = "apple")))]
#[test]
fn the_trash_records_where_each_object_came_from_and_when() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut scene = Scene::new();
    let data = scene.path("data");
    let trash = FreedesktopTrash::new(&data, rustix::process::getuid().as_raw(), TimeZone::UTC);
    // 2024-02-29T12:34:56Z in 100 ns ticks.
    let at = Timestamp(17_092_100_960_000_000);
    let mut trashed = Vec::new();
    for contents in ["first", "second"] {
        let target = scene.file("books/a b%.jpg", contents);
        let outcome = scene
            .catalog
            .run_file_operation(&target, &FileOperation::Trash, &trash, at)
            .unwrap();
        assert_eq!(outcome.record.state, FileOperationState::Done);
        trashed.push(outcome.record.destination.unwrap());
    }
    let files = data.join("Trash/files");
    assert_eq!(trashed, [files.join("a b%.jpg"), files.join("a b%.2.jpg")]);
    assert_eq!(fs::read_to_string(&trashed[0]).unwrap(), "first");
    assert_eq!(fs::read_to_string(&trashed[1]).unwrap(), "second");
    assert!(!scene.path("books/a b%.jpg").exists());
    for info in ["a b%.jpg.trashinfo", "a b%.2.jpg.trashinfo"] {
        let record = fs::read_to_string(data.join("Trash/info").join(info)).unwrap();
        assert!(record.starts_with("[Trash Info]\nPath=/"), "{record}");
        assert!(
            record.ends_with("/books/a%20b%25.jpg\nDeletionDate=2024-02-29T12:34:56\n"),
            "{record}"
        );
    }
    for directory in ["Trash", "Trash/files", "Trash/info"] {
        let mode = fs::metadata(data.join(directory))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "{directory}");
    }

    // A name taken in `files` without a record is skipped too.
    fs::create_dir(files.join("c.jpg")).unwrap();
    fs::write(files.join("c.jpg/kept"), "kept").unwrap();
    let target = scene.file("books/c.jpg", "c");
    let outcome = scene
        .catalog
        .run_file_operation(&target, &FileOperation::Trash, &trash, at)
        .unwrap();
    assert_eq!(outcome.record.destination, Some(files.join("c.2.jpg")));
    assert!(!data.join("Trash/info/c.jpg.trashinfo").exists());
    assert_eq!(
        fs::read_to_string(files.join("c.jpg/kept")).unwrap(),
        "kept"
    );
}

#[cfg(all(unix, not(target_vendor = "apple")))]
#[test]
fn a_name_too_long_for_its_trash_record_goes_to_the_trash_under_its_end() {
    let mut scene = Scene::new();
    let data = scene.path("data");
    let trash = FreedesktopTrash::new(&data, rustix::process::getuid().as_raw(), TimeZone::UTC);
    // 82 three-byte characters and an extension: 250 bytes, a legal name.
    let name = format!("{}.zip", "漫".repeat(82));
    let target = scene.file(&format!("books/{name}"), "x");
    let outcome = scene
        .catalog
        .run_file_operation(&target, &FileOperation::Trash, &trash, Timestamp(42))
        .unwrap();
    let kept = format!("{}.zip", "漫".repeat(80));
    assert_eq!(
        outcome.record.destination,
        Some(data.join("Trash/files").join(&kept))
    );
    let record =
        fs::read_to_string(data.join("Trash/info").join(format!("{kept}.trashinfo"))).unwrap();
    assert!(
        record.contains(&format!("/books/{}.zip\n", "%E6%BC%AB".repeat(82))),
        "the record keeps the whole name: {record}"
    );
}

#[cfg(unix)]
#[test]
fn recovery_removes_the_copies_crashed_and_failed_operations_left_and_carries_on_past_one_it_cannot()
 {
    use std::os::unix::fs::PermissionsExt as _;

    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "a");
    scene
        .run(
            &target,
            FileOperation::Copy {
                into: scene.path("shelf"),
            },
        )
        .unwrap();
    let raw = rusqlite::Connection::open(scene.path("library.sqlite")).unwrap();
    for (id, state, folder) in [
        (7, "failed", "shelf"),
        (8, "pending", "locked"),
        (9, "pending", "shelf"),
    ] {
        let destination = scene.path(&format!("{folder}/b.jpg"));
        raw.execute(
            "INSERT INTO file_operation
                 (id, kind, target, source, destination, evidence, state, started_at, finished_at,
                  left_copy)
             SELECT ?1, 'copy', target, source, ?2, evidence, ?3, 50,
                 CASE ?3 WHEN 'pending' THEN NULL ELSE 55 END, ?3 = 'failed'
             FROM file_operation WHERE id = 1",
            rusqlite::params![
                id,
                serde_json::to_string(destination.as_os_str()).unwrap(),
                state
            ],
        )
        .unwrap();
        // A staged copy that holds a folder its source made read-only.
        let staged = scene.path(&format!("{folder}/.leafturn-copy-{id}"));
        scene.file(
            &format!("{folder}/.leafturn-copy-{id}/read-only/partial.jpg"),
            "half",
        );
        fs::set_permissions(staged.join("read-only"), fs::Permissions::from_mode(0o555)).unwrap();
    }
    // Nothing can be removed from this folder.
    fs::set_permissions(scene.path("locked"), fs::Permissions::from_mode(0o555)).unwrap();
    let states = |catalog: &Catalog| -> Vec<_> {
        catalog
            .file_operations()
            .unwrap()
            .into_iter()
            .map(|record| (record.id.get(), record.state))
            .collect()
    };

    let stuck = scene.catalog.recover_file_operations(Timestamp(60));
    fs::set_permissions(scene.path("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(&stuck, Err(FileError::Io { path, .. }) if *path == scene.path("locked/.leafturn-copy-8")),
        "{stuck:?}"
    );
    assert!(
        !scene.path("shelf/.leafturn-copy-7").exists(),
        "the copy a failed operation could not remove goes"
    );
    assert!(!scene.path("shelf/.leafturn-copy-9").exists());
    assert_eq!(
        states(&scene.catalog),
        [
            (9, FileOperationState::Interrupted),
            (8, FileOperationState::Pending),
            (7, FileOperationState::Failed),
            (1, FileOperationState::Done),
        ]
    );

    // Once its copy is gone, the failed operation owns nothing there.
    scene.file("shelf/.leafturn-copy-7", "someone else's");
    let recovered = scene
        .catalog
        .recover_file_operations(Timestamp(70))
        .unwrap();
    assert_eq!(
        recovered
            .iter()
            .map(|record| record.id.get())
            .collect::<Vec<_>>(),
        [8]
    );
    assert!(!scene.path("locked/.leafturn-copy-8").exists());
    assert_eq!(
        fs::read_to_string(scene.path("shelf/.leafturn-copy-7")).unwrap(),
        "someone else's"
    );
}

#[test]
fn recovery_marks_crashed_operations_interrupted_and_removes_their_staged_copies() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "a");
    scene
        .run(
            &target,
            FileOperation::Copy {
                into: scene.path("shelf"),
            },
        )
        .unwrap();
    let raw = rusqlite::Connection::open(scene.path("library.sqlite")).unwrap();
    raw.execute(
        "INSERT INTO file_operation (id, kind, target, source, destination, evidence, state, started_at)
         SELECT 9, 'copy', target, source, ?1, evidence, 'pending', 50 FROM file_operation",
        [serde_json::to_string(scene.path("shelf/b.jpg").as_os_str()).unwrap()],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO file_operation (id, kind, target, source, evidence, state, started_at)
         SELECT 10, 'delete', target, source, evidence, 'pending', 51 FROM file_operation WHERE id = 9",
        [],
    )
    .unwrap();
    scene.file("shelf/.leafturn-copy-9/partial.jpg", "half");

    let recovered = scene
        .catalog
        .recover_file_operations(Timestamp(60))
        .unwrap();
    let ids: Vec<_> = recovered
        .iter()
        .map(|record| (record.id.get(), record.state, record.finished_at))
        .collect();
    assert_eq!(
        ids,
        [
            (10, FileOperationState::Interrupted, Some(Timestamp(60))),
            (9, FileOperationState::Interrupted, Some(Timestamp(60))),
        ]
    );
    assert!(!scene.path("shelf/.leafturn-copy-9").exists());
    assert!(scene.path("shelf/a.jpg").exists(), "a finished copy stays");
    assert_eq!(
        scene
            .catalog
            .recover_file_operations(Timestamp(70))
            .unwrap(),
        []
    );
    let states: Vec<_> = scene
        .catalog
        .file_operations()
        .unwrap()
        .into_iter()
        .map(|record| record.state)
        .collect();
    assert_eq!(
        states,
        [
            FileOperationState::Interrupted,
            FileOperationState::Interrupted,
            FileOperationState::Done
        ]
    );
}

#[test]
fn the_reading_journal_writes_waiting_memory_before_a_book_moves() {
    let scene = Scene::new();
    let book = scene.path("books/a.cbz");
    fs::write(&book, "zip").unwrap();
    let Scene { directory, catalog } = scene;
    let journal = Journal::start(
        catalog,
        JournalConfig {
            quiet: Duration::from_secs(3600),
            ceiling: Duration::from_secs(7200),
            save_history: true,
        },
    );
    let handle = journal.handle();
    let root = RootLocator {
        path: book.clone(),
        stamp: stamp(&book),
    };
    handle.record(Reading {
        page: PageLocator {
            root,
            occurrence: OccurrenceLocator {
                selector: PageSelector::Member {
                    raw_name: Arc::from(&b"002.jpg"[..]),
                    duplicate: 0,
                },
                evidence: PageEvidence::Member {
                    size: Some(9),
                    digest: None,
                },
            },
        },
        entry_name: "002.jpg".into(),
        half: None,
        setting: BookSetting::default(),
    });
    let trash: Arc<dyn Trash + Send + Sync> = Arc::new(NoTrash);
    let outcome = handle
        .file_operation(
            observed(&book),
            FileOperation::Rename {
                name: "b.cbz".into(),
            },
            trash,
        )
        .unwrap();
    assert_eq!(outcome.relinked.len(), 1);
    let moved = directory.path().join("books/b.cbz");
    let memory = handle
        .recall(moved)
        .unwrap()
        .expect("the memory followed the book");
    assert_eq!(memory.setting.page, "002.jpg");
    assert_eq!(handle.recall(book).unwrap(), None);
    journal.close().unwrap();
}

#[test]
fn a_read_only_file_copies_with_its_time_and_stays_read_only() {
    let mut scene = Scene::new();
    scene.file("books/locked.jpg", "pixels");
    let path = scene.path("books/locked.jpg");
    let set_read_only = |path: &Path, read_only: bool| {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(read_only);
        fs::set_permissions(path, permissions).unwrap();
    };
    set_read_only(&path, true);
    let modified = fs::metadata(&path).unwrap().modified().unwrap();

    scene
        .run(
            &observed(&path),
            FileOperation::Copy {
                into: scene.path("shelf"),
            },
        )
        .unwrap();
    let copy = scene.path("shelf/locked.jpg");
    assert_eq!(fs::read_to_string(&copy).unwrap(), "pixels");
    let metadata = fs::metadata(&copy).unwrap();
    assert!(metadata.permissions().readonly());
    assert_eq!(metadata.modified().unwrap(), modified);
    for path in [&path, &copy] {
        set_read_only(path, false);
    }
}

#[test]
fn a_page_of_a_folder_book_never_names_a_file_outside_it() {
    let mut scene = Scene::new();
    scene.file("books/series/001.jpg", "one");
    scene.file("books/outside.jpg", "out");
    let root = scene.path("books/series");
    let page = |relative: &str, file: &Path| {
        FileTarget::Page(SavedOccurrence::Exact(PageLocator {
            root: RootLocator {
                path: root.clone(),
                stamp: stamp(&root),
            },
            occurrence: OccurrenceLocator {
                selector: PageSelector::File(relative.into()),
                evidence: PageEvidence::File(stamp(file)),
            },
        }))
    };

    let outside = scene.path("books/outside.jpg");
    for relative in ["../outside.jpg", "/elsewhere.jpg", ""] {
        assert!(
            matches!(
                scene.run(&page(relative, &outside), FileOperation::Delete),
                Err(FileError::Store(StoreError::PageName(_)))
            ),
            "{relative:?}"
        );
    }
    assert!(outside.exists());
    scene
        .run(
            &page("001.jpg", &scene.path("books/series/001.jpg")),
            FileOperation::Delete,
        )
        .unwrap();
    assert!(!scene.path("books/series/001.jpg").exists());
}

#[test]
fn a_confirmed_book_or_a_verified_location_is_an_exact_target() {
    let mut scene = Scene::new();
    scene.file("books/a.zip", "a");
    scene.file("books/b.jpg", "b");
    let (book_path, place_path) = (scene.path("books/a.zip"), scene.path("books/b.jpg"));
    let (book, location) = scene
        .catalog
        .write(|writer| {
            let book = writer.native_book(&book_path)?;
            let location = writer.neeview_location(r"D:\Books\b.jpg", None)?;
            writer.verify_location(location, &place_path, &stamp(&place_path), Timestamp(1))?;
            Ok((book, location))
        })
        .unwrap();

    let evidence = stamp(&book_path);
    scene
        .run(&FileTarget::Book { book, evidence }, FileOperation::Delete)
        .unwrap();
    scene
        .run(&FileTarget::Location(location), FileOperation::Delete)
        .unwrap();
    assert!(!book_path.exists() && !place_path.exists());
    let sources: Vec<_> = scene
        .catalog
        .file_operations()
        .unwrap()
        .into_iter()
        .map(|record| record.source)
        .collect();
    assert_eq!(sources, [place_path, book_path]);
}

#[cfg(unix)]
#[test]
fn a_link_that_leads_out_of_its_folder_cannot_be_checked_and_is_refused() {
    let mut scene = Scene::new();
    scene.file("shelf/a.jpg", "a");
    let link = scene.path("books/link.jpg");
    std::os::unix::fs::symlink(scene.path("shelf/a.jpg"), &link).unwrap();
    let target = FileTarget::Observed {
        path: link.clone(),
        evidence: stamp(&scene.path("shelf/a.jpg")),
    };
    assert!(matches!(
        scene.run(&target, FileOperation::Delete),
        Err(FileError::Io { path, .. }) if path == link
    ));
    assert!(fs::symlink_metadata(&link).is_ok());
    assert_eq!(scene.catalog.file_operations().unwrap(), []);
}

#[test]
fn a_destination_that_is_relative_missing_or_not_a_folder_is_refused() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "a");
    scene.file("shelf/file.txt", "not a folder");
    let copy = |into: PathBuf| FileOperation::Copy { into };
    assert!(matches!(
        scene.run(&target, copy(PathBuf::from("shelf"))),
        Err(FileError::Store(StoreError::RelativePath(_)))
    ));
    for into in [scene.path("missing"), scene.path("shelf/file.txt")] {
        assert!(
            matches!(
                scene.run(&target, copy(into.clone())),
                Err(FileError::Io { .. })
            ),
            "{into:?}"
        );
    }
    assert_eq!(scene.catalog.file_operations().unwrap(), []);
}

#[cfg(unix)]
#[test]
fn a_copy_that_fails_part_way_leaves_no_partial_copy_and_is_journaled() {
    let mut scene = Scene::new();
    scene.file("books/series/001.jpg", "one");
    let _listener =
        std::os::unix::net::UnixListener::bind(scene.path("books/series/socket")).unwrap();
    let target = observed(&scene.path("books/series"));

    let refused = scene
        .run(
            &target,
            FileOperation::Copy {
                into: scene.path("shelf"),
            },
        )
        .unwrap_err();
    assert!(matches!(refused, FileError::Io { .. }));
    assert_eq!(fs::read_dir(scene.path("shelf")).unwrap().count(), 0);
    let journal = scene.catalog.file_operations().unwrap();
    assert_eq!(journal[0].state, FileOperationState::Failed);
    assert_eq!(
        journal[0].detail.as_deref(),
        Some(refused.to_string().as_str())
    );
}

/// Journals a pending operation as a crash would leave it.
fn pending(scene: &Scene, id: i64, kind: &str, source: &Path, destination: &Path) {
    let raw = rusqlite::Connection::open(scene.path("library.sqlite")).unwrap();
    let json = |path: &Path| serde_json::to_string(path.as_os_str()).unwrap();
    raw.execute(
        "INSERT INTO file_operation
             (id, kind, target, source, destination, evidence, state, started_at)
         VALUES (?1, ?2, '{}', ?3, ?4, '{}', 'pending', 50)",
        rusqlite::params![id, kind, json(source), json(destination)],
    )
    .unwrap();
}

const RECOVERED_DONE: &str = "it ended before the program stopped, and was recorded on recovery";

#[test]
fn recovery_never_takes_a_crashed_copy_as_done_and_keeps_what_took_its_destination() {
    let mut scene = Scene::new();
    scene.file("books/a.jpg", "a");
    let source = scene.path("books/a.jpg");
    // Copy 1 may have taken its place before the crash, or the user may have
    // put this file there since: nothing tells the two apart.
    pending(&scene, 1, "copy", &source, &scene.path("shelf/a.jpg"));
    fs::copy(&source, scene.path("shelf/a.jpg")).unwrap();
    // Copy 2 crashed while staging, and the user put a file of their own at
    // its destination since.
    pending(&scene, 2, "copy", &source, &scene.path("shelf/b.jpg"));
    scene.file("shelf/.leafturn-copy-2/part.jpg", "part");
    scene.file("shelf/b.jpg", "the user's");
    // Copy 3 crashed the same way, and a dangling link took its destination.
    #[cfg(unix)]
    {
        pending(&scene, 3, "copy", &source, &scene.path("shelf/c.jpg"));
        scene.file("shelf/.leafturn-copy-3/part.jpg", "part");
        std::os::unix::fs::symlink("nowhere", scene.path("shelf/c.jpg")).unwrap();
    }
    let ids: &[i64] = if cfg!(unix) { &[3, 2, 1] } else { &[2, 1] };

    let recovered = scene
        .catalog
        .recover_file_operations(Timestamp(70))
        .unwrap();
    let settled: Vec<_> = recovered
        .iter()
        .map(|record| (record.id.get(), record.state, record.detail.as_deref()))
        .collect();
    let interrupted: Vec<_> = ids
        .iter()
        .map(|&id| {
            (
                id,
                FileOperationState::Interrupted,
                Some("interrupted before it was recorded as finished"),
            )
        })
        .collect();
    assert_eq!(settled, interrupted);
    let mut shelf: Vec<_> = fs::read_dir(scene.path("shelf"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    shelf.sort();
    let kept = ["a.jpg", "b.jpg", "c.jpg"];
    assert_eq!(shelf, kept[..ids.len()]);
    assert_eq!(fs::read_to_string(scene.path("shelf/a.jpg")).unwrap(), "a");
    assert_eq!(
        fs::read_to_string(scene.path("shelf/b.jpg")).unwrap(),
        "the user's"
    );
    assert!(
        scene
            .catalog
            .recover_file_operations(Timestamp(71))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn recovery_does_not_take_a_move_whose_copy_is_still_staged_as_done() {
    let mut scene = Scene::new();
    scene.file("books/a.cbz", "a");
    let (source, destination) = (scene.path("books/a.cbz"), scene.path("shelf/a.cbz"));
    let book = scene
        .catalog
        .write(|writer| writer.native_book(&source))
        .unwrap();
    pending(&scene, 1, "move", &source, &destination);
    // The move crashed while copying to another volume; since then its source
    // was removed and something else took its destination.
    scene.file("shelf/.leafturn-copy-1/part.cbz", "part");
    fs::remove_file(&source).unwrap();
    scene.file("shelf/a.cbz", "someone else's");

    let recovered = scene
        .catalog
        .recover_file_operations(Timestamp(60))
        .unwrap();
    let settled: Vec<_> = recovered
        .iter()
        .map(|record| (record.id.get(), record.state))
        .collect();
    assert_eq!(settled, [(1, FileOperationState::Interrupted)]);
    assert!(!scene.path("shelf/.leafturn-copy-1").exists());
    assert_eq!(fs::read_to_string(&destination).unwrap(), "someone else's");
    match scene.catalog.book(book).unwrap().unwrap().resolution {
        BookResolution::Mapped { path, .. } => assert_eq!(path, source),
        other => panic!("{other:?}"),
    }
}

#[test]
fn recovery_settles_a_move_that_landed_as_done_and_relinks_what_it_carried() {
    let mut scene = Scene::new();
    scene.file("books/a.cbz", "a");
    scene.file("books/b.cbz", "b");
    let (moved, arrived) = (scene.path("books/a.cbz"), scene.path("shelf/a.cbz"));
    let (stayed, never_arrived) = (scene.path("books/b.cbz"), scene.path("shelf/b.cbz"));
    let (book, other, place) = scene
        .catalog
        .write(|writer| {
            Ok((
                writer.native_book(&moved)?,
                writer.native_book(&stayed)?,
                writer.native_location(&moved)?,
            ))
        })
        .unwrap();
    pending(&scene, 1, "move", &moved, &arrived);
    pending(&scene, 2, "move", &stayed, &never_arrived);
    // The first rename landed before the crash; the second never began.
    fs::rename(&moved, &arrived).unwrap();

    let recovered = scene
        .catalog
        .recover_file_operations(Timestamp(60))
        .unwrap();
    let settled: Vec<_> = recovered
        .iter()
        .map(|record| (record.id.get(), record.state, record.finished_at))
        .collect();
    assert_eq!(
        settled,
        [
            (2, FileOperationState::Interrupted, Some(Timestamp(60))),
            (1, FileOperationState::Done, Some(Timestamp(60))),
        ]
    );
    assert_eq!(recovered[1].detail.as_deref(), Some(RECOVERED_DONE));
    let path_of = |book| match scene.catalog.book(book).unwrap().unwrap().resolution {
        BookResolution::Mapped { path, .. } => path,
        other => panic!("{other:?}"),
    };
    assert_eq!(path_of(book), arrived);
    assert_eq!(path_of(other), stayed);
    assert_eq!(
        scene.catalog.find_native_location(&arrived).unwrap(),
        Some(place)
    );
}

#[test]
fn recovery_leaves_the_staging_name_alone_for_a_rename_which_never_stages() {
    let mut scene = Scene::new();
    scene.file("books/a.jpg", "a");
    pending(
        &scene,
        1,
        "rename",
        &scene.path("books/a.jpg"),
        &scene.path("books/b.jpg"),
    );
    scene.file("books/.leafturn-copy-1/not-ours.jpg", "someone else's");

    let recovered = scene
        .catalog
        .recover_file_operations(Timestamp(60))
        .unwrap();
    assert_eq!(recovered[0].state, FileOperationState::Interrupted);
    assert_eq!(
        fs::read_to_string(scene.path("books/.leafturn-copy-1/not-ours.jpg")).unwrap(),
        "someone else's"
    );
}

#[test]
fn journal_rows_of_unknown_kinds_or_states_are_reported_as_corrupt() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "a");
    scene.run(&target, FileOperation::Delete).unwrap();
    let raw = rusqlite::Connection::open(scene.path("library.sqlite")).unwrap();
    raw.execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    for (corruption, repair) in [
        (
            "UPDATE file_operation SET kind = 'shred'",
            "UPDATE file_operation SET kind = 'delete'",
        ),
        (
            "UPDATE file_operation SET state = 'lost'",
            "UPDATE file_operation SET state = 'done'",
        ),
    ] {
        raw.execute_batch(corruption).unwrap();
        assert!(
            matches!(
                scene.catalog.file_operations(),
                Err(StoreError::Corrupt {
                    table: "file_operation",
                    ..
                })
            ),
            "{corruption}"
        );
        raw.execute_batch(repair).unwrap();
    }
    assert_eq!(scene.catalog.file_operations().unwrap().len(), 1);
}

fn plain(text: &str) -> RevealArgument {
    RevealArgument::Plain(text.into())
}

#[test]
fn a_freedesktop_reveal_asks_the_file_manager_and_then_opens_the_folder() {
    let commands = reveal_commands(Path::new("/books/a b,c%.zip"), Desktop::FreeDesktop);
    assert_eq!(
        commands,
        [
            RevealCommand {
                program: "dbus-send".into(),
                arguments: vec![
                    plain("--session"),
                    plain("--print-reply"),
                    plain("--dest=org.freedesktop.FileManager1"),
                    plain("--type=method_call"),
                    plain("/org/freedesktop/FileManager1"),
                    plain("org.freedesktop.FileManager1.ShowItems"),
                    plain("array:string:file:///books/a%20b%2Cc%25.zip"),
                    plain("string:"),
                ],
            },
            RevealCommand {
                program: "xdg-open".into(),
                arguments: vec![plain("/books")],
            },
        ],
        "a comma would split dbus-send's array, so it is escaped too"
    );
}

#[test]
fn finder_and_explorer_select_the_file_themselves() {
    assert_eq!(
        reveal_commands(Path::new("/books/a.zip"), Desktop::MacOs),
        [RevealCommand {
            program: "open".into(),
            arguments: vec![plain("-R"), plain("/books/a.zip")],
        }]
    );
    assert_eq!(
        reveal_commands(Path::new(r"C:\Books\a b.zip"), Desktop::Windows),
        [RevealCommand {
            program: "explorer.exe".into(),
            arguments: vec![RevealArgument::Verbatim(
                r#"/select,"C:\Books\a b.zip""#.into()
            )],
        }]
    );
}

#[test]
fn explorer_does_not_let_a_path_escape_its_quotes() {
    let verbatim = |path: &str| {
        let commands = reveal_commands(Path::new(path), Desktop::Windows);
        match commands.as_slice() {
            [] => None,
            [command] => match &command.arguments[..] {
                [RevealArgument::Verbatim(text)] => Some(text.clone()),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        verbatim(r"C:\Books\").as_deref(),
        Some(OsStr::new(r#"/select,"C:\Books""#))
    );
    assert_eq!(
        verbatim("C:\\").as_deref(),
        Some(OsStr::new(r#"/select,"C:\.""#))
    );
    assert_eq!(
        verbatim("C:\\\\").as_deref(),
        Some(OsStr::new(r#"/select,"C:\.""#))
    );
    for path in [
        "C:\\Books\\a\".zip",
        "C:\\Books\\a\nb.zip",
        "C:\\Books\\a\rb.zip",
        "C:\\Books\\a\0b.zip",
    ] {
        assert_eq!(verbatim(path), None, "{path:?}");
    }
}

#[test]
fn a_reveal_command_becomes_a_process_that_is_not_started() {
    let command = reveal_commands(Path::new("/books/a.zip"), Desktop::MacOs)[0].to_command();
    assert_eq!(command.get_program(), "open");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["-R", "/books/a.zip"]
    );
    #[cfg(not(windows))]
    {
        let explorer =
            reveal_commands(Path::new(r"C:\Books\a.zip"), Desktop::Windows)[0].to_command();
        assert_eq!(
            explorer.get_args().collect::<Vec<_>>(),
            [r#"/select,"C:\Books\a.zip""#],
            "outside Windows verbatim text is an ordinary argument"
        );
    }
    let expected = if cfg!(windows) {
        Desktop::Windows
    } else if cfg!(target_vendor = "apple") {
        Desktop::MacOs
    } else {
        Desktop::FreeDesktop
    };
    assert_eq!(Desktop::current(), expected);
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_flushed_once_the_object_landed_is_noted_on_a_done_operation() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut scene = Scene::new();
    let copied = scene.file("books/a.jpg", "a");
    scene.file("books/series/vol1.zip", "one");
    let series = scene.path("books/series");
    let volume = scene.path("books/series/vol1.zip");
    let shelf = scene.path("shelf");
    let book = scene
        .catalog
        .write(|writer| writer.native_book(&volume))
        .unwrap();

    // Names can be made in the shelf, but it cannot be opened to flush them.
    fs::set_permissions(&shelf, fs::Permissions::from_mode(0o300)).unwrap();
    let copy = scene.run(
        &copied,
        FileOperation::Copy {
            into: shelf.clone(),
        },
    );
    // A rename leaves and enters one folder, which is flushed once.
    let renamed = scene.run(
        &observed(&shelf.join("a.jpg")),
        FileOperation::Rename {
            name: "c.jpg".into(),
        },
    );
    let moved = scene.run(
        &observed(&series),
        FileOperation::Move {
            into: shelf.clone(),
        },
    );
    fs::set_permissions(&shelf, fs::Permissions::from_mode(0o755)).unwrap();

    let (copy, renamed, moved) = (copy.unwrap(), renamed.unwrap(), moved.unwrap());
    for outcome in [&copy, &renamed, &moved] {
        assert_eq!(outcome.record.state, FileOperationState::Done);
        let detail = outcome.record.detail.as_deref().unwrap();
        assert!(
            detail.starts_with(&format!("{} was not flushed to disk: ", shelf.display())),
            "{detail}"
        );
        assert_eq!(detail.matches("was not flushed").count(), 1, "{detail}");
    }
    assert_eq!(fs::read_to_string(shelf.join("c.jpg")).unwrap(), "a");
    assert_eq!(
        fs::read_to_string(shelf.join("series/vol1.zip")).unwrap(),
        "one"
    );
    assert_eq!(moved.relinked, [book]);
    assert_eq!(
        scene
            .catalog
            .find_native(&shelf.join("series/vol1.zip"))
            .unwrap(),
        Some(book)
    );
}

#[test]
fn a_copy_whose_staging_name_is_taken_fails_and_leaves_what_is_there() {
    let mut scene = Scene::new();
    let target = scene.file("books/a.jpg", "a");
    // The first operation the journal records is number 1.
    scene.file("shelf/.leafturn-copy-1/precious.txt", "keep");

    let error = scene
        .run(
            &target,
            FileOperation::Copy {
                into: scene.path("shelf"),
            },
        )
        .unwrap_err();
    assert!(
        matches!(&error, FileError::Exists(path) if *path == scene.path("shelf/.leafturn-copy-1")),
        "{error:?}"
    );
    assert!(!scene.path("shelf/a.jpg").exists());
    assert_eq!(
        scene.catalog.file_operations().unwrap()[0].state,
        FileOperationState::Failed
    );
    assert_eq!(
        scene
            .catalog
            .recover_file_operations(Timestamp(60))
            .unwrap(),
        []
    );
    assert_eq!(
        fs::read_to_string(scene.path("shelf/.leafturn-copy-1/precious.txt")).unwrap(),
        "keep"
    );
}

#[cfg(unix)]
#[test]
fn a_link_moves_into_the_folder_it_points_to() {
    let mut scene = Scene::new();
    fs::create_dir(scene.path("shelf/sub")).unwrap();
    let link = scene.path("shelf/link");
    std::os::unix::fs::symlink("sub", &link).unwrap();

    let outcome = scene
        .run(
            &observed(&link),
            FileOperation::Move {
                into: scene.path("shelf/sub"),
            },
        )
        .unwrap();
    assert_eq!(
        outcome.record.destination,
        Some(scene.path("shelf/sub/link"))
    );
    assert_eq!(
        fs::read_link(scene.path("shelf/sub/link")).unwrap(),
        Path::new("sub")
    );
    assert!(fs::symlink_metadata(&link).is_err());
}

#[test]
fn a_move_carries_the_places_at_and_below_the_path_and_merges_one_kept_there() {
    let mut scene = Scene::new();
    scene.file("books/series/vol1.zip", "one");
    let series = scene.path("books/series");
    let volume = scene.path("books/series/vol1.zip");
    let sibling = scene.path("books/series-two");
    let arrival = scene.path("shelf/series");
    let evidence = stamp(&volume);
    let folder_state = |order: &str| FolderState {
        order: Some(order.into()),
        recursive: None,
        seed: 0,
        thumbnails: BTreeMap::new(),
    };
    let (folder, file, imported, kept, elsewhere, playlist) = scene
        .catalog
        .write(|writer| {
            let folder = writer.native_location(&series)?;
            let file = writer.native_location(&volume)?;
            let imported = writer.neeview_location(r"D:\Books\series\vol1.zip", None)?;
            writer.verify_location(imported, &volume, &evidence, Timestamp(7))?;
            let kept = writer.native_location(&arrival)?;
            let elsewhere = writer.native_location(&sibling)?;
            writer.add_quick_access(None, folder, None, None)?;
            writer.add_quick_access(None, kept, Some("Shelf"), None)?;
            writer.set_folder_config(folder, Some(&folder_state("FileName")))?;
            writer.set_folder_config(kept, Some(&folder_state("TimeStamp")))?;
            let playlist = writer.create_playlist("Reading.nvpls")?;
            let entry = |location| NewEntry {
                location,
                name: None,
                unlinked: false,
            };
            writer.insert_entries(playlist, None, &[entry(file), entry(kept)])?;
            Ok((folder, file, imported, kept, elsewhere, playlist))
        })
        .unwrap();

    scene
        .run(
            &observed(&series),
            FileOperation::Move {
                into: scene.path("shelf"),
            },
        )
        .unwrap();

    let native = |location| {
        scene
            .catalog
            .location(location)
            .unwrap()
            .unwrap()
            .native_path()
            .map(Path::to_owned)
    };
    assert_eq!(native(folder), Some(arrival.clone()));
    assert_eq!(native(file), Some(arrival.join("vol1.zip")));
    assert_eq!(
        native(elsewhere),
        Some(sibling),
        "a sibling sharing the name's prefix stays"
    );
    assert!(matches!(
        scene.catalog.location(imported).unwrap().unwrap().state,
        LocationState::Native { path, .. } if path == arrival.join("vol1.zip")
    ));
    assert_eq!(
        scene.catalog.location(kept).unwrap(),
        None,
        "the place kept for the arrival merged into the one that moved"
    );
    assert_eq!(
        scene.catalog.find_native_location(&arrival).unwrap(),
        Some(folder)
    );
    let quick_access: Vec<_> = scene
        .catalog
        .quick_access_children(None)
        .unwrap()
        .into_iter()
        .map(|node| {
            let QuickAccessNodeKind::Entry { location, name, .. } = node.kind else {
                panic!("{node:?}");
            };
            (location, name)
        })
        .collect();
    assert_eq!(
        quick_access,
        [(folder, None), (folder, Some("Shelf".to_owned()))]
    );
    assert_eq!(
        scene.catalog.folder_configs().unwrap(),
        [FolderConfigEntry {
            location: folder,
            config: folder_state("FileName"),
        }],
        "the moved place keeps its own settings"
    );
    let entries: Vec<_> = scene
        .catalog
        .playlist_entries(playlist)
        .unwrap()
        .into_iter()
        .map(|entry| entry.place.id)
        .collect();
    assert_eq!(entries, [file, folder]);
}

/// A trash that says when it starts, and moves the object to `bin` only
/// once it is let go.
struct GatedTrash {
    started: Mutex<mpsc::Sender<()>>,
    go: Mutex<mpsc::Receiver<()>>,
    bin: PathBuf,
}

impl GatedTrash {
    /// The trash, the signal that it started, and the gate to let it go.
    fn new(bin: PathBuf) -> (Arc<Self>, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started, has_started) = mpsc::channel();
        let (let_go, go) = mpsc::channel();
        let trash = Self {
            started: Mutex::new(started),
            go: Mutex::new(go),
            bin,
        };
        (Arc::new(trash), has_started, let_go)
    }
}

impl Trash for GatedTrash {
    fn trash(&self, path: &Path, _deleted_at: Timestamp) -> Result<PathBuf, FileError> {
        self.started.lock().unwrap().send(()).unwrap();
        self.go.lock().unwrap().recv().unwrap();
        let trashed = self.bin.join(path.file_name().unwrap());
        fs::rename(path, &trashed).unwrap();
        Ok(trashed)
    }
}

/// A trash that breaks.
struct PanickingTrash;

impl Trash for PanickingTrash {
    fn trash(&self, _path: &Path, _deleted_at: Timestamp) -> Result<PathBuf, FileError> {
        panic!("the trash broke");
    }
}

fn reading(book: &Path, entry: &str) -> Reading {
    Reading {
        page: PageLocator {
            root: RootLocator {
                path: book.to_owned(),
                stamp: FileStamp {
                    id: None,
                    links: None,
                    size: 3,
                    modified: None,
                    changed: None,
                },
            },
            occurrence: OccurrenceLocator {
                selector: PageSelector::Member {
                    raw_name: Arc::from(entry.as_bytes()),
                    duplicate: 0,
                },
                evidence: PageEvidence::Member {
                    size: None,
                    digest: None,
                },
            },
        },
        entry_name: entry.into(),
        half: None,
        setting: BookSetting::default(),
    }
}

fn idle_journal(catalog: Catalog) -> Journal {
    Journal::start(
        catalog,
        JournalConfig {
            quiet: Duration::from_secs(3600),
            ceiling: Duration::from_secs(7200),
            save_history: true,
        },
    )
}

#[test]
fn reports_are_written_while_a_file_operation_works_and_closing_waits_for_it() {
    let scene = Scene::new();
    let doomed = scene.path("books/doomed.jpg");
    fs::write(&doomed, "x").unwrap();
    let read = scene.path("books/a.cbz");
    let Scene { directory, catalog } = scene;
    let journal = idle_journal(catalog);
    let handle = journal.handle();
    let (trash, started, let_go) = GatedTrash::new(directory.path().join("shelf"));
    let operation = thread::spawn({
        let handle = journal.handle();
        let doomed = doomed.clone();
        move || handle.file_operation(observed(&doomed), FileOperation::Trash, trash)
    });
    started.recv().unwrap();

    handle.record(reading(&read, "002.jpg"));
    handle.flush().unwrap();
    let commits = handle.commits();
    assert!(commits >= 1);
    let closing = thread::spawn(move || journal.close());
    thread::sleep(Duration::from_millis(200));
    assert!(!closing.is_finished(), "closing waits for the operation");
    assert!(!operation.is_finished());

    let_go.send(()).unwrap();
    let outcome = operation.join().unwrap().unwrap();
    closing.join().unwrap().unwrap();
    assert_eq!(outcome.record.state, FileOperationState::Done);
    assert!(!doomed.exists());
    assert!(directory.path().join("shelf/doomed.jpg").exists());
    let catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    let book = catalog.find_native(&read).unwrap().unwrap();
    assert_eq!(
        catalog
            .book(book)
            .unwrap()
            .unwrap()
            .memory
            .unwrap()
            .setting
            .page,
        "002.jpg"
    );
}

#[test]
fn a_file_operation_that_panics_is_reported_and_left_pending_for_recovery() {
    let scene = Scene::new();
    let doomed = scene.path("books/doomed.jpg");
    fs::write(&doomed, "x").unwrap();
    let Scene { directory, catalog } = scene;
    let journal = idle_journal(catalog);
    let handle = journal.handle();

    let error = handle
        .file_operation(
            observed(&doomed),
            FileOperation::Trash,
            Arc::new(PanickingTrash),
        )
        .unwrap_err();
    assert!(matches!(error, JournalError::Interrupted), "{error:?}");
    handle.flush().unwrap();
    journal.close().unwrap();

    assert!(doomed.exists());
    let mut catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    assert_eq!(
        catalog.file_operations().unwrap()[0].state,
        FileOperationState::Pending
    );
    let recovered = catalog.recover_file_operations(Timestamp(60)).unwrap();
    assert_eq!(recovered[0].state, FileOperationState::Interrupted);
}

#[test]
fn a_finished_operation_is_settled_when_the_reports_waiting_cannot_be_written() {
    let scene = Scene::new();
    let doomed = scene.path("books/doomed.jpg");
    fs::write(&doomed, "x").unwrap();
    let Scene { directory, catalog } = scene;
    let journal = idle_journal(catalog);
    let handle = journal.handle();
    let (trash, started, let_go) = GatedTrash::new(directory.path().join("shelf"));
    let operation = thread::spawn({
        let handle = journal.handle();
        let doomed = doomed.clone();
        move || handle.file_operation(observed(&doomed), FileOperation::Trash, trash)
    });
    started.recv().unwrap();

    // A report the catalog refuses: its book has no absolute path.
    handle.record(reading(Path::new("relative.cbz"), "001.jpg"));
    let_go.send(()).unwrap();
    let outcome = operation.join().unwrap().unwrap();
    assert_eq!(outcome.record.state, FileOperationState::Done);
    assert_eq!(handle.failed_writes(), 1);
    assert!(handle.last_failure().is_some());
    assert!(
        journal.close().is_err(),
        "the report still cannot be written"
    );

    let catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    assert_eq!(
        catalog.file_operations().unwrap()[0].state,
        FileOperationState::Done
    );
}

#[test]
fn file_operations_through_the_journal_run_one_at_a_time_in_the_order_asked() {
    let scene = Scene::new();
    let first = scene.path("books/first.jpg");
    let second = scene.path("books/second.jpg");
    let stale = scene.path("books/stale.jpg");
    for path in [&first, &second, &stale] {
        fs::write(path, "x").unwrap();
    }
    let changed = observed(&stale);
    fs::write(&stale, "changed since").unwrap();
    let Scene { directory, catalog } = scene;
    let journal = idle_journal(catalog);
    let handle = journal.handle();
    let (trash, started, let_go) = GatedTrash::new(directory.path().join("shelf"));
    let trashing = thread::spawn({
        let handle = journal.handle();
        let first = first.clone();
        move || handle.file_operation(observed(&first), FileOperation::Trash, trash)
    });
    started.recv().unwrap();
    let renaming = thread::spawn({
        let handle = journal.handle();
        move || {
            handle.file_operation(
                observed(&second),
                FileOperation::Rename {
                    name: "renamed.jpg".into(),
                },
                Arc::new(NoTrash),
            )
        }
    });
    thread::sleep(Duration::from_millis(100));
    assert!(!renaming.is_finished(), "the rename waits for the trash");

    let_go.send(()).unwrap();
    let trashed = trashing.join().unwrap().unwrap().record;
    let renamed = renaming.join().unwrap().unwrap().record;
    assert_eq!((trashed.id.get(), renamed.id.get()), (1, 2));
    assert!(renamed.started_at >= trashed.finished_at.unwrap());
    assert!(directory.path().join("books/renamed.jpg").exists());
    let refused = handle
        .file_operation(changed, FileOperation::Delete, Arc::new(NoTrash))
        .unwrap_err();
    assert!(
        matches!(refused, JournalError::File(FileError::Changed(_))),
        "{refused:?}"
    );
    assert!(stale.exists());
    journal.close().unwrap();
}
