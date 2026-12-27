//! Resuming a book from the reading memory the journal wrote.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use lt_catalog::{
    journal::{BookmarkChange, Journal, JournalConfig, JournalError, JournalHandle, Reading},
    resume::{Found, NameMatches, OpenedPages, Resume, Start, resume},
    store::{Catalog, SavedOccurrence},
    thumbnails::{OsThumbnailLocations, ThumbnailCache, ThumbnailCacheError, ThumbnailId},
};
use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy, PageMode},
    locator::{
        FileId, FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, Resolution,
        RootLocator,
    },
};

/// Long enough that only a flush or a close can write.
const NEVER: JournalConfig = JournalConfig {
    quiet: Duration::from_secs(3600),
    ceiling: Duration::from_secs(7200),
    save_history: true,
};

fn root(directory: &Path, revision: u64) -> RootLocator {
    RootLocator {
        path: directory.join("book.cbz"),
        stamp: FileStamp {
            id: Some(FileId { volume: 1, file: 7 }),
            links: Some(1),
            size: 10_000 + revision,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 + revision)),
            changed: None,
        },
    }
}

/// One archive member: its raw name, size and digest seed.
type Member = (&'static str, u64, Option<u8>);

/// The pages of an archive in the order the reader shows them. `order` lists
/// archive indices; repeated names get their duplicate ordinal in archive
/// order, whatever order the reader shows them in.
struct Opened {
    root: RootLocator,
    shown: Vec<(String, OccurrenceLocator)>,
}

impl Opened {
    fn new(root: RootLocator, members: &[Member], order: &[usize]) -> Self {
        let archive: Vec<(String, OccurrenceLocator)> = members
            .iter()
            .enumerate()
            .map(|(index, &(name, size, digest))| {
                let duplicate = members[..index]
                    .iter()
                    .filter(|earlier| earlier.0 == name)
                    .count();
                let locator = OccurrenceLocator {
                    selector: PageSelector::Member {
                        raw_name: Arc::from(name.as_bytes()),
                        duplicate: u32::try_from(duplicate).unwrap(),
                    },
                    evidence: PageEvidence::Member {
                        size: Some(size),
                        digest: digest.map(|seed| [seed; 32]),
                    },
                };
                (name.to_owned(), locator)
            })
            .collect();
        Self {
            root,
            shown: order.iter().map(|&index| archive[index].clone()).collect(),
        }
    }

    fn locator(&self, ordinal: usize) -> PageLocator {
        PageLocator {
            root: self.root.clone(),
            occurrence: self.shown[ordinal].1.clone(),
        }
    }

    fn reading(&self, ordinal: usize, setting: BookSetting) -> Reading {
        Reading {
            page: self.locator(ordinal),
            entry_name: self.shown[ordinal].0.clone(),
            half: None,
            setting,
        }
    }
}

impl OpenedPages for Opened {
    fn count(&self) -> usize {
        self.shown.len()
    }

    fn resolve(&self, locator: &PageLocator) -> Resolution<usize> {
        locator.resolve(
            &self.root,
            self.shown
                .iter()
                .enumerate()
                .map(|(ordinal, (_, occurrence))| (ordinal, occurrence)),
        )
    }

    fn named(&self, entry_name: &str) -> NameMatches {
        let mut matches = self
            .shown
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| name == entry_name)
            .map(|(ordinal, _)| ordinal);
        match (matches.next(), matches.next()) {
            (None, _) => NameMatches::None,
            (Some(only), None) => NameMatches::One(only),
            (Some(first), Some(_)) => NameMatches::Several { first },
        }
    }
}

fn restart(database: &Path, config: JournalConfig) -> Journal {
    Journal::start(Catalog::open(database).unwrap(), config)
}

fn persisted(database: &Path, path: &Path) -> Option<lt_catalog::store::ReadingMemory> {
    let catalog = Catalog::open(database).unwrap();
    let id = catalog.find_native(path).unwrap()?;
    catalog.book(id).unwrap().unwrap().memory
}

fn wait_for_commits(handle: &JournalHandle, commits: u64) {
    let started = std::time::Instant::now();
    while handle.commits() < commits {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the journal never reached {commits} commits"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn reader_resume_resolves_the_saved_occurrence_after_restart_and_reorder() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("profile").join("library.sqlite");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    // Two members repeat the name 002.jpg. Archive order and the order the
    // reader shows differ, so ordinals and occurrences are different things.
    let members: [Member; 5] = [
        ("001.jpg", 100, Some(1)),
        ("002.jpg", 200, Some(2)),
        ("002.jpg", 250, Some(3)),
        ("003.jpg", 300, Some(4)),
        ("004.jpg", 400, Some(5)),
    ];
    let first_session = Opened::new(root(directory.path(), 0), &members, &[0, 1, 2, 3, 4]);
    let wide_off = BookSetting {
        page_mode: PageMode::WidePage,
        wide_page: false,
        ..BookSetting::default()
    };

    // Debounced: a burst of page turns writes nothing and keeps the latest.
    let journal = restart(&database, NEVER);
    let handle = journal.handle();
    for ordinal in [0, 1, 4, 2] {
        handle.record(first_session.reading(ordinal, wide_off.clone()));
    }
    let remembered = handle
        .recall(first_session.root.path.clone())
        .unwrap()
        .expect("a waiting report is recalled before it is written");
    assert_eq!(remembered.setting.page, "002.jpg");
    assert_eq!(
        remembered.occurrence,
        Some(SavedOccurrence::Exact(first_session.locator(2)))
    );
    assert_eq!(handle.commits(), 0);
    assert_eq!(persisted(&database, &first_session.root.path), None);

    // A flush makes the latest report durable in one commit.
    handle.flush().unwrap();
    assert_eq!(handle.commits(), 1);
    handle.flush().unwrap();
    assert_eq!(
        handle.commits(),
        1,
        "a flush with nothing waiting commits nothing"
    );
    let written = persisted(&database, &first_session.root.path).unwrap();
    assert_eq!(written.setting.page, "002.jpg");
    assert!(!written.setting.wide_page);
    assert_eq!(written.setting.page_mode, PageMode::WidePage);

    // Closing writes the report still waiting, without a flush.
    handle.record(first_session.reading(3, wide_off.clone()));
    journal.close().unwrap();
    let closed = persisted(&database, &first_session.root.path).unwrap();
    assert_eq!(closed.setting.page, "003.jpg");
    // The page the reader left on is the one whose history was just recorded.
    let catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.history().unwrap().len(), 1);
    drop(catalog);

    // The second 002.jpg again, then restart: the reader shows another
    // order, so the same occurrence has another ordinal.
    let journal = restart(&database, NEVER);
    let handle = journal.handle();
    handle.record(first_session.reading(2, wide_off.clone()));
    journal.close().unwrap();

    let policy = BookSettingPolicy::default();
    let journal = restart(&database, NEVER);
    let memory = journal
        .handle()
        .recall(first_session.root.path.clone())
        .unwrap()
        .unwrap();
    let reordered = Opened::new(
        first_session.root.clone(),
        &members,
        // archive indices as shown: 004, the second 002, 001, 003, the first 002
        &[4, 2, 0, 3, 1],
    );
    let opened = policy.mix(
        &BookSetting::default(),
        &wide_off,
        Some(&memory.setting),
        false,
    );
    assert!(!opened.wide_page, "the wide flag survives the restart");
    let landing = resume(Some(&memory), &policy, &opened, &reordered);
    assert_eq!(
        landing,
        Resume::Open {
            index: 1,
            half: None,
            found: Found::Exact
        }
    );
    assert_eq!(
        reordered.shown[landing.index()].1,
        first_session.shown[2].1,
        "the second 002.jpg, not the first and not ordinal 2"
    );

    // An archive rewritten with digests known recovers the member by evidence.
    let rewritten = Opened::new(
        root(directory.path(), 1),
        &[
            ("000.jpg", 90, Some(9)),
            ("001.jpg", 100, Some(1)),
            ("002.jpg", 200, Some(2)),
            ("002.jpg", 250, Some(3)),
            ("004.jpg", 400, Some(5)),
        ],
        &[0, 1, 2, 3, 4],
    );
    assert_eq!(
        resume(Some(&memory), &policy, &opened, &rewritten),
        Resume::Open {
            index: 3,
            half: None,
            found: Found::Recovered
        }
    );

    // The second 002.jpg is gone but its namesake remains: that is not the
    // remembered scan, so the book starts at the first page rather than land
    // on the sibling.
    let sibling_only = Opened::new(
        root(directory.path(), 2),
        &[
            ("001.jpg", 100, Some(1)),
            ("002.jpg", 200, Some(2)),
            ("004.jpg", 400, Some(5)),
        ],
        &[0, 1, 2],
    );
    assert_eq!(
        resume(Some(&memory), &policy, &opened, &sibling_only),
        Resume::Start(Start::Changed)
    );

    // A member with no namesake at all starts at the first page and says it
    // lost the page.
    let without = Opened::new(
        root(directory.path(), 2),
        &[("001.jpg", 100, Some(1)), ("004.jpg", 400, Some(5))],
        &[1, 0],
    );
    let missing = resume(Some(&memory), &policy, &opened, &without);
    assert_eq!(missing, Resume::Start(Start::Missing));
    assert_eq!((missing.index(), missing.half()), (0, None));
    assert!(Start::Missing.lost_position());

    // A different scan under the remembered name is not the remembered scan.
    let swapped = Opened::new(
        root(directory.path(), 3),
        &[
            ("001.jpg", 100, Some(1)),
            ("002.jpg", 777, Some(70)),
            ("004.jpg", 400, Some(5)),
        ],
        &[0, 1, 2],
    );
    assert_eq!(
        resume(Some(&memory), &policy, &opened, &swapped),
        Resume::Start(Start::Changed)
    );
    let replaced = Opened::new(
        root(directory.path(), 4),
        &[
            ("001.jpg", 100, Some(1)),
            ("002.jpg", 200, Some(2)),
            ("002.jpg", 777, Some(70)),
            ("004.jpg", 400, Some(5)),
        ],
        &[0, 1, 2, 3],
    );
    assert_eq!(
        resume(Some(&memory), &policy, &opened, &replaced),
        Resume::Start(Start::Changed)
    );

    // Two copies of the scan with no way to tell them apart are ambiguous.
    let twins = Opened::new(
        root(directory.path(), 5),
        &[
            ("001.jpg", 100, Some(1)),
            ("copy-a.jpg", 250, Some(3)),
            ("copy-b.jpg", 250, Some(3)),
        ],
        &[0, 1, 2],
    );
    let ambiguous = resume(Some(&memory), &policy, &opened, &twins);
    assert_eq!(ambiguous, Resume::Start(Start::Ambiguous));
    assert!(Start::Ambiguous.lost_position() && Start::Changed.lost_position());
    assert!(!Start::Nothing.lost_position() && !Start::LastPage.lost_position());

    // The thumbnail cache is a different database. Purging it forgets no page,
    // and it refuses the library file as its own.
    let cache_directory = directory.path().join("cache");
    let cache =
        ThumbnailCache::open(&cache_directory, 1 << 30, &OsThumbnailLocations::default()).unwrap();
    let thumbnail = ThumbnailId::of(&first_session.locator(2), 1, "lt.png@1");
    assert!(cache.put(&thumbnail, b"jpeg").unwrap());
    assert_eq!(cache.clear().unwrap(), 1);
    assert_eq!(cache.get(&thumbnail).unwrap(), None);
    assert!(!cache_directory.join("library.sqlite").exists());
    let handle = journal.handle();
    assert_eq!(
        handle
            .recall(first_session.root.path.clone())
            .unwrap()
            .unwrap()
            .setting
            .page,
        "002.jpg"
    );
    let impostor = directory.path().join("impostor");
    std::fs::create_dir_all(&impostor).unwrap();
    std::fs::copy(&database, impostor.join(lt_catalog::thumbnails::FILE_NAME)).unwrap();
    assert!(matches!(
        ThumbnailCache::open(&impostor, 1 << 30, &OsThumbnailLocations::default()),
        Err(ThumbnailCacheError::ForeignDatabase(_))
    ));
    journal.close().unwrap();

    // With History.IsSaveHistory off the journal writes nothing, but memory
    // already in the library still resumes the book.
    let before = persisted(&database, &first_session.root.path).unwrap();
    let before_history = Catalog::open(&database).unwrap().history().unwrap();
    let journal = restart(
        &database,
        JournalConfig {
            save_history: false,
            ..NEVER
        },
    );
    let handle = journal.handle();
    handle.record(first_session.reading(4, BookSetting::default()));
    handle.flush().unwrap();
    assert_eq!(handle.commits(), 0);
    let recalled = handle
        .recall(first_session.root.path.clone())
        .unwrap()
        .unwrap();
    assert_eq!(recalled, before);
    journal.close().unwrap();
    assert_eq!(persisted(&database, &first_session.root.path), Some(before));
    assert_eq!(
        Catalog::open(&database).unwrap().history().unwrap(),
        before_history
    );
}

#[test]
fn a_paused_reader_writes_without_a_flush_and_a_long_read_writes_at_the_ceiling() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let members: [Member; 3] = [("1.jpg", 1, None), ("2.jpg", 2, None), ("3.jpg", 3, None)];
    let book = Opened::new(root(directory.path(), 0), &members, &[0, 1, 2]);
    let journal = restart(
        &database,
        JournalConfig {
            quiet: Duration::from_millis(600),
            ceiling: Duration::from_millis(1800),
            save_history: true,
        },
    );
    let handle = journal.handle();
    handle.record(book.reading(1, BookSetting::default()));
    wait_for_commits(&handle, 1);
    assert_eq!(
        persisted(&database, &book.root.path).unwrap().setting.page,
        "2.jpg"
    );
    // A report every 10 ms never pauses for 600 ms: the ceiling writes it.
    let started = std::time::Instant::now();
    while handle.commits() < 2 {
        assert!(started.elapsed() < Duration::from_secs(20));
        handle.record(book.reading(2, BookSetting::default()));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        started.elapsed() >= Duration::from_millis(1200),
        "the ceiling, not a pause, wrote this"
    );
    journal.close().unwrap();
}

#[test]
fn a_book_remembered_by_name_resumes_by_name_and_says_when_it_guessed() {
    let directory = tempfile::tempdir().unwrap();
    let members: [Member; 4] = [
        ("a.jpg", 1, None),
        ("b.jpg", 2, None),
        ("b.jpg", 3, None),
        ("c.jpg", 4, None),
    ];
    let book = Opened::new(root(directory.path(), 0), &members, &[0, 1, 2, 3]);
    let policy = BookSettingPolicy::default();
    let opened = BookSetting::default();
    let named = |name: &str| lt_catalog::store::ReadingMemory {
        setting: BookSetting {
            page: name.into(),
            ..BookSetting::default()
        },
        shuffle: None,
        occurrence: None,
        half: None,
    };
    let by_name = |name: &str| resume(Some(&named(name)), &policy, &opened, &book);
    assert_eq!(
        by_name("c.jpg"),
        Resume::Open {
            index: 3,
            half: None,
            found: Found::ByName
        }
    );
    assert_eq!(
        by_name("b.jpg"),
        Resume::Open {
            index: 1,
            half: None,
            found: Found::FirstOfSeveral
        }
    );
    assert_eq!(by_name("gone.jpg"), Resume::Start(Start::Missing));
    assert_eq!(by_name(""), Resume::Start(Start::Nothing));
    assert_eq!(
        resume(None, &policy, &opened, &book),
        Resume::Start(Start::Nothing)
    );
    // An imported first match keeps its flag when it was resolved to a page.
    let mut imported = named("b.jpg");
    imported.occurrence = Some(SavedOccurrence::LegacyFirstMatch(book.locator(1)));
    assert_eq!(
        resume(Some(&imported), &policy, &opened, &book),
        Resume::Open {
            index: 1,
            half: None,
            found: Found::FirstOfSeveral
        }
    );
    // A page the book no longer has room for starts at the first page.
    let short = Opened::new(root(directory.path(), 0), &members[..1], &[0]);
    imported.occurrence = Some(SavedOccurrence::Exact(PageLocator {
        root: short.root.clone(),
        occurrence: book.shown[3].1.clone(),
    }));
    assert_eq!(
        resume(Some(&imported), &policy, &opened, &short),
        Resume::Start(Start::Missing)
    );
}

#[test]
fn a_record_from_before_halves_were_kept_reads_as_no_half() {
    let memory: lt_catalog::store::ReadingMemory = serde_json::from_str(
        r#"{"setting":{"page":"005.png","page_mode":"SinglePage","read_order":"RightToLeft",
        "divide_page":true,"single_first_page":false,"single_last_page":false,"wide_page":true,
        "recursive_folder":false,"sort_mode":"Entry","auto_rotate":"None","base_scale":1.0,
        "effect_profile_id":0},"shuffle":null,"occurrence":null}"#,
    )
    .unwrap();
    assert_eq!(memory.half, None);
    assert_eq!(memory.setting.page, "005.png");
}

#[test]
fn a_failing_write_is_reported_kept_and_not_retried_in_a_loop() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    // A relative root cannot name a native book, so every write is refused.
    let mut book = Opened::new(root(directory.path(), 0), &[("1.jpg", 1, None)], &[0]);
    book.root.path = PathBuf::from("relative.cbz");
    let journal = restart(
        &database,
        JournalConfig {
            quiet: Duration::from_millis(20),
            ceiling: Duration::from_millis(40),
            save_history: true,
        },
    );
    let handle = journal.handle();
    handle.record(book.reading(0, BookSetting::default()));
    let started = std::time::Instant::now();
    while handle.last_failure().is_none() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(handle.commits(), 0);
    // The report is still waiting, and the thread still answers.
    assert!(handle.flush().is_err());
    assert!(handle.last_failure().unwrap().contains("absolute"));
    // A retry waits out a pause (20 ms): in half a second a loop would have
    // failed thousands of times, backing off a few dozen at most.
    let (before, started) = (handle.failed_writes(), std::time::Instant::now());
    std::thread::sleep(Duration::from_millis(500));
    let (retries, elapsed) = (handle.failed_writes() - before, started.elapsed());
    // Paced retries come about every 20 ms; a loop would manage thousands.
    assert!(
        u128::from(retries) <= elapsed.as_millis() / 10 + 10,
        "{retries} retries in {elapsed:?} are not paced"
    );
    // Drop the journal: the final write fails too, and handles then see it stop.
    drop(journal);
    assert!(matches!(handle.flush(), Err(JournalError::Stopped)));
    assert!(matches!(
        handle.recall(PathBuf::from("/nowhere")),
        Err(JournalError::Stopped)
    ));
}

#[test]
fn history_can_be_turned_off_and_on_while_the_journal_runs() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let book = Opened::new(
        root(directory.path(), 0),
        &[("1.jpg", 1, None), ("2.jpg", 2, None)],
        &[0, 1],
    );
    let journal = restart(&database, NEVER);
    let handle = journal.handle();
    handle.record(book.reading(0, BookSetting::default()));
    // Off drops what waits and ignores what follows.
    handle.set_save_history(false);
    handle.record(book.reading(1, BookSetting::default()));
    handle.flush().unwrap();
    assert_eq!(handle.commits(), 0);
    assert_eq!(handle.recall(book.root.path.clone()).unwrap(), None);
    handle.set_save_history(true);
    handle.record(book.reading(1, BookSetting::default()));
    handle.flush().unwrap();
    assert_eq!(handle.commits(), 1);

    // Off and on again before anything is written loses the waiting report.
    handle.record(book.reading(0, BookSetting::default()));
    handle.set_save_history(false);
    handle.set_save_history(true);
    handle.flush().unwrap();
    assert_eq!(handle.commits(), 1);
    // A recall while off sees the library, not a dropped report.
    handle.record(book.reading(0, BookSetting::default()));
    handle.set_save_history(false);
    let recalled = handle.recall(book.root.path.clone()).unwrap().unwrap();
    assert_eq!(recalled.setting.page, "2.jpg");
    journal.close().unwrap();
    assert_eq!(
        persisted(&database, &book.root.path).unwrap().setting.page,
        "2.jpg"
    );
}

#[test]
fn the_journal_bookmarks_the_book_it_remembers_and_keeps_its_page() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let book = Opened::new(
        root(directory.path(), 0),
        &[("1.jpg", 1, None), ("2.jpg", 2, None)],
        &[0, 1],
    );
    let path = book.root.path.clone();
    let journal = restart(&database, NEVER);
    let handle = journal.handle();

    // Clearing a book nobody has seen creates nothing.
    assert!(!handle.bookmark(path.clone(), BookmarkChange::Off).unwrap());
    assert!(!handle.is_bookmarked(path.clone()).unwrap());
    assert_eq!(Catalog::open(&database).unwrap().bookmarks().unwrap(), []);

    // A report still waiting joins the book the bookmark made.
    assert!(
        handle
            .bookmark(path.clone(), BookmarkChange::Toggle)
            .unwrap()
    );
    handle.record(book.reading(1, BookSetting::default()));
    handle.flush().unwrap();
    assert!(handle.bookmark(path.clone(), BookmarkChange::On).unwrap());
    assert!(handle.is_bookmarked(path.clone()).unwrap());
    journal.close().unwrap();
    let catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.bookmarks().unwrap().len(), 1);
    assert_eq!(catalog.history().unwrap().len(), 1);
    drop(catalog);
    assert_eq!(persisted(&database, &path).unwrap().setting.page, "2.jpg");

    // The next run still sees it, toggles it off and keeps the page.
    let journal = restart(&database, NEVER);
    let handle = journal.handle();
    assert!(handle.is_bookmarked(path.clone()).unwrap());
    assert!(
        !handle
            .bookmark(path.clone(), BookmarkChange::Toggle)
            .unwrap()
    );
    assert!(!handle.bookmark(path.clone(), BookmarkChange::Off).unwrap());
    journal.close().unwrap();
    let catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.bookmarks().unwrap(), []);
    assert_eq!(catalog.history().unwrap().len(), 1);
    drop(catalog);
    assert_eq!(persisted(&database, &path).unwrap().setting.page, "2.jpg");

    // Bookmarks do not depend on saving history.
    let journal = restart(
        &database,
        JournalConfig {
            save_history: false,
            ..NEVER
        },
    );
    let handle = journal.handle();
    assert!(handle.bookmark(path.clone(), BookmarkChange::On).unwrap());
    journal.close().unwrap();
    assert_eq!(
        Catalog::open(&database).unwrap().bookmarks().unwrap().len(),
        1
    );
}

#[test]
fn nested_book_reading_position_persists_and_resumes_across_reopen() {
    use lt_core::locator::ContainerStep;

    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let book_root = root(directory.path(), 0);
    let occurrences = vec![
        (
            "ch1.zip/01.png".to_owned(),
            OccurrenceLocator {
                selector: PageSelector::Nested {
                    containers: Arc::from([ContainerStep::Member {
                        raw_name: Arc::from(b"ch1.zip".as_slice()),
                        duplicate: 0,
                    }]),
                    raw_name: Arc::from(b"01.png".as_slice()),
                    duplicate: 0,
                },
                evidence: PageEvidence::NestedMember {
                    archive: None,
                    size: Some(120),
                    digest: Some([0x11; 32]),
                },
            },
        ),
        (
            "ch2.zip/01.png".to_owned(),
            OccurrenceLocator {
                selector: PageSelector::Nested {
                    containers: Arc::from([ContainerStep::Member {
                        raw_name: Arc::from(b"ch2.zip".as_slice()),
                        duplicate: 0,
                    }]),
                    raw_name: Arc::from(b"01.png".as_slice()),
                    duplicate: 0,
                },
                evidence: PageEvidence::NestedMember {
                    archive: None,
                    size: Some(240),
                    digest: Some([0x22; 32]),
                },
            },
        ),
    ];

    struct NestedOpened {
        root: RootLocator,
        pages: Vec<(String, OccurrenceLocator)>,
    }

    impl OpenedPages for NestedOpened {
        fn count(&self) -> usize {
            self.pages.len()
        }

        fn resolve(&self, locator: &PageLocator) -> Resolution<usize> {
            locator.resolve(
                &self.root,
                self.pages
                    .iter()
                    .enumerate()
                    .map(|(index, (_, occ))| (index, occ)),
            )
        }

        fn named(&self, entry_name: &str) -> NameMatches {
            let mut found = self
                .pages
                .iter()
                .enumerate()
                .filter(|(_, (name, _))| name == entry_name)
                .map(|(index, _)| index);
            match (found.next(), found.next()) {
                (None, _) => NameMatches::None,
                (Some(only), None) => NameMatches::One(only),
                (Some(first), Some(_)) => NameMatches::Several { first },
            }
        }
    }

    let opened = NestedOpened {
        root: book_root.clone(),
        pages: occurrences.clone(),
    };
    let page_locator = PageLocator {
        root: book_root.clone(),
        occurrence: occurrences[1].1.clone(),
    };

    let journal = restart(&database, NEVER);
    let handle = journal.handle();
    handle.record(Reading {
        page: page_locator,
        entry_name: "ch2.zip/01.png".into(),
        half: None,
        setting: BookSetting::default(),
    });
    handle.flush().unwrap();
    journal.close().unwrap();

    let memory = persisted(&database, &book_root.path);
    let policy = BookSettingPolicy::default();
    let setting = BookSetting::default();
    assert_eq!(
        resume(memory.as_ref(), &policy, &setting, &opened),
        Resume::Open {
            index: 1,
            half: None,
            found: Found::Exact,
        }
    );

    // Reopen with reversed display order: locator still lands on ch2.zip/01.png at index 0.
    let reordered = NestedOpened {
        root: book_root,
        pages: vec![occurrences[1].clone(), occurrences[0].clone()],
    };
    assert_eq!(
        resume(memory.as_ref(), &policy, &setting, &reordered),
        Resume::Open {
            index: 0,
            half: None,
            found: Found::Exact,
        }
    );
}
