//! Reading memory in the app: recalled when a book opens, written while it
//! is read and flushed when the process ends.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use lt_catalog::{
    journal::{BookmarkChange, Journal, JournalConfig, JournalHandle, Reading},
    resume::{self, NameMatches, OpenedPages, Resume},
    store::{Catalog, ReadingMemory, RecentBook, SavedOccurrence, StoreError},
};
use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy, PageSelectMode, PageSortMode},
    locator::{PageEvidence, PageLocator, PageSelector, Resolution},
    spread::Half,
};
use lt_format_host::book::PageDecode;
use lt_ui::reader::{Shown, StartPage};

use crate::OpenedBook;

/// The library database and the thread that writes it. Dropping the last
/// clone writes what is still waiting.
#[derive(Clone)]
pub(super) struct Library {
    journal: Arc<Journal>,
    path: PathBuf,
}

impl Library {
    /// Opens `path`. A library that cannot be opened is reported and left
    /// out: reading never waits on it.
    pub fn open(path: &Path, save_history: bool) -> Option<Self> {
        Self::open_with(
            path,
            JournalConfig {
                save_history,
                ..JournalConfig::default()
            },
        )
    }

    /// Opens `path` with the journal timed as `config` says.
    pub fn open_with(path: &Path, config: JournalConfig) -> Option<Self> {
        match Catalog::open(path) {
            Ok(catalog) => Some(Self {
                journal: Arc::new(Journal::start(catalog, config)),
                path: path.to_owned(),
            }),
            Err(error) => {
                eprintln!(
                    "Could not open the library {} — {error}. Reading position will not be saved.",
                    path.display()
                );
                None
            }
        }
    }

    /// What is remembered of the book at `path`.
    pub fn recall(&self, path: &Path) -> Option<ReadingMemory> {
        let path = path.canonicalize().ok()?;
        match self.journal.handle().recall(path) {
            Ok(memory) => memory,
            Err(error) => {
                eprintln!("Could not read the reading position — {error}");
                None
            }
        }
    }

    /// The per-book shift persisted for the root used by the book's locators.
    pub fn spread_shift(&self, root: &Path) -> Option<bool> {
        match self.journal.handle().spread_shift(root.to_owned()) {
            Ok(shifted) => shifted,
            Err(error) => {
                eprintln!("Could not read spread.shift — {error}");
                None
            }
        }
    }

    /// Whether the book rooted at `root` is bookmarked, for the command
    /// palette's checkmark. A library that cannot answer says no.
    pub fn is_bookmarked(&self, root: &Path) -> bool {
        match self.journal.handle().is_bookmarked(root.to_owned()) {
            Ok(bookmarked) => bookmarked,
            Err(error) => {
                eprintln!("Could not read the bookmark — {error}");
                false
            }
        }
    }

    /// Changes the bookmark of the book rooted at `root`, the path its page
    /// locators carry, and returns whether it is bookmarked afterwards. The
    /// bookmark shares the book's record with history, so the saved page
    /// survives both turning it on and off.
    pub fn bookmark(&self, root: &Path, change: BookmarkChange) -> Result<bool, String> {
        self.journal
            .handle()
            .bookmark(root.to_owned(), change)
            .map_err(|error| format!("Could not save the bookmark — {error}"))
    }

    /// The books in history, newest first. Readings still waiting are
    /// written first, so the book just read is listed in its place.
    pub fn recent(&self) -> Result<Vec<RecentBook>, String> {
        self.journal
            .handle()
            .recent_books()
            .map_err(|error| error.to_string())
    }

    /// Reports readings to the library.
    pub fn handle(&self) -> JournalHandle {
        self.journal.handle()
    }

    /// A separate connection for reading the library without queuing a scan
    /// ahead of the journal's interactive requests.
    pub fn read_only(&self) -> Result<Catalog, StoreError> {
        Catalog::open_read_only(&self.path)
    }

    /// Follows `History.IsSaveHistory` as the settings change.
    pub fn set_save_history(&self, save: bool) {
        self.journal.handle().set_save_history(save);
    }

    /// Writes everything waiting, reporting a failure.
    pub fn flush(&self) {
        if let Err(error) = self.journal.handle().flush() {
            eprintln!("Could not save the reading position — {error}");
        }
    }
}

/// What a window has told the journal of its book.
#[derive(Default)]
struct Reports {
    /// The latest reading, as it was reported.
    last: Option<Reading>,
    /// The base scale a drag settled on, which later readings carry.
    base_scale: Option<f64>,
}

/// How a window reports its book to the journal. The loader reports each
/// frame that settles, and the reader a base scale a drag settled on, from
/// another thread. Both go through here under one lock, so the journal hears
/// them in the order they happened, and a frame the loader settled before it
/// heard of the base scale cannot take the setting back.
#[derive(Clone)]
pub(super) struct BookJournal {
    journal: JournalHandle,
    reports: Arc<Mutex<Reports>>,
}

impl BookJournal {
    pub fn new(journal: JournalHandle) -> Self {
        Self {
            journal,
            reports: Arc::default(),
        }
    }

    /// Reports where reading stands, with the base scale the reader settled
    /// on, if it has.
    pub fn record(&self, mut reading: Reading) {
        let mut reports = self.lock();
        if let Some(base_scale) = reports.base_scale {
            reading.setting.base_scale = base_scale;
        }
        reports.last = Some(reading.clone());
        self.journal.record(reading);
    }

    /// The base scale a drag settled on. The book is remembered with it from
    /// here on, and the reading it last reported is reported again with it, so
    /// a book reopened before the loader hears of it recalls it too.
    pub fn set_base_scale(&self, base_scale: f64) {
        let mut reports = self.lock();
        reports.base_scale = Some(base_scale);
        if let Some(last) = reports.last.as_mut() {
            last.setting.base_scale = base_scale;
            self.journal.record(last.clone());
        }
    }

    #[cfg(test)]
    pub fn last_reading(&self) -> Option<Reading> {
        self.lock().last.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Reports> {
        self.reports
            .lock()
            .expect("the report lock is never held across a panic")
    }
}

/// An opened book as the resume decision sees it.
struct Pages<'a>(&'a OpenedBook);

impl OpenedPages for Pages<'_> {
    fn count(&self) -> usize {
        self.0.count()
    }

    fn resolve(&self, locator: &PageLocator) -> Resolution<usize> {
        let ordinal = |handle| self.0.order().ordinal(handle);
        match self.0.resolve(locator) {
            Resolution::Exact(handle) => {
                ordinal(handle).map_or(Resolution::Missing, Resolution::Exact)
            }
            Resolution::Recovered(handle) => {
                ordinal(handle).map_or(Resolution::Missing, Resolution::Recovered)
            }
            Resolution::Missing => Resolution::Missing,
            Resolution::Changed => Resolution::Changed,
            Resolution::Ambiguous => Resolution::Ambiguous,
        }
    }

    fn named(&self, entry_name: &str) -> NameMatches {
        let mut matches = (0..self.0.count())
            .filter(|&index| self.0.name(index).is_some_and(|name| name == entry_name));
        match (matches.next(), matches.next()) {
            (None, _) => NameMatches::None,
            (Some(only), None) => NameMatches::One(only),
            (Some(first), Some(_)) => NameMatches::Several { first },
        }
    }
}

/// A remembered built-in ZIP page found by bounded directory windows before
/// the full directory listing completes.
pub(super) struct PendingResume {
    pub page: Arc<PageDecode>,
    pub memory: ReadingMemory,
    pub policy: BookSettingPolicy,
    pub sort_mode: PageSortMode,
    pub half: Option<Half>,
}

/// How a book starts once reading memory has been consulted.
pub(super) enum StartOutcome {
    /// Listing settled (or fast-exited on page 0); the start page is in the
    /// book's live order when `Some`.
    Settled(Option<StartPage>),
    /// Built-in ZIP remembered page resolved provisionally without finishing
    /// the directory listing.
    Provisional(Box<PendingResume>),
}

fn saved_locator(memory: &ReadingMemory) -> Option<&PageLocator> {
    match memory.occurrence.as_ref()? {
        SavedOccurrence::Exact(locator) | SavedOccurrence::LegacyFirstMatch(locator) => {
            Some(locator)
        }
    }
}

/// Resolves `memory` against a completed, sorted `book`, reporting a lost
/// position to stderr when the saved page can no longer be found.
pub(super) fn resolve_resume(
    book: &OpenedBook,
    memory: &ReadingMemory,
    policy: &BookSettingPolicy,
    setting: &BookSetting,
) -> Option<StartPage> {
    match resume::resume(Some(memory), policy, setting, &Pages(book)) {
        Resume::Open { index, half, .. } => Some(StartPage { index, half }),
        Resume::Start(start) => {
            if start.lost_position() {
                eprintln!("Could not return to the last page ({start:?}); opening the first page.");
            }
            None
        }
    }
}

/// Decides where `book` opens, in the order the reader will show it.
///
/// Fresh books in descending order need the complete listing to find the
/// first page. An unfinished built-in ZIP with a saved physical member
/// identity in the same archive revision can paint the resumed page before
/// [`lt_format_host::book::Book::finish_listing`] runs. Older records,
/// `RestoreOrDefaultReset`, changed files and unverified seeks resolve in the
/// completed listing.
pub(super) fn start(
    book: &mut OpenedBook,
    memory: Option<&ReadingMemory>,
    policy: &BookSettingPolicy,
    opened: &BookSetting,
) -> Result<StartOutcome, String> {
    let Some(memory) = memory.filter(|_| policy.page != PageSelectMode::Default) else {
        if opened.sort_mode == PageSortMode::FileNameDescending {
            settle(book, opened)?;
        }
        return Ok(StartOutcome::Settled(None));
    };
    if policy.page == PageSelectMode::RestoreOrDefault
        && let OpenedBook::Standard(standard) = &*book
        && !standard.is_listing_complete()
        && let Some(locator) = saved_locator(memory)
        && locator.root == *standard.root_locator()
        && let PageSelector::Member {
            raw_name,
            duplicate,
        } = &locator.occurrence.selector
        && matches!(locator.occurrence.evidence, PageEvidence::ZipMember { .. })
    {
        let sought = standard
            .seek_page(raw_name, *duplicate)
            .map_err(|error| format!("Could not list the book — {error}"))?;
        if let Some(page) =
            sought.filter(|page| page.zip_evidence() == Some(locator.occurrence.evidence))
        {
            return Ok(StartOutcome::Provisional(Box::new(PendingResume {
                page: Arc::new(page),
                memory: memory.clone(),
                policy: policy.clone(),
                sort_mode: opened.sort_mode.reader_mode(),
                half: memory.half,
            })));
        }
    }
    settle(book, opened)?;
    Ok(StartOutcome::Settled(resolve_resume(
        book, memory, policy, opened,
    )))
}

/// Completes the listing and sorts as the opened settings ask, so ordinals
/// count in the order the reader will show.
pub(super) fn settle(book: &mut OpenedBook, opened: &BookSetting) -> Result<(), String> {
    // Setting the target order before finishing the listing lets a large ZIP
    // build its full PageOrder in one pass.
    book.sort(crate::page_ordering(opened.sort_mode));
    book.finish_listing()
        .map_err(|error| format!("Could not list the book — {error}"))?;
    Ok(())
}

/// Where a folder opens when it was opened for one of its own pictures: on
/// that picture, in the order the reader will show. The picture is the file
/// `name` directly in the folder, matched by its exact name, so a picture of
/// the same name in a subfolder is not it. `None` when the folder does not
/// list it, which leaves the book on its first page.
pub(super) fn focus(
    book: &mut OpenedBook,
    name: &std::ffi::OsStr,
    opened: &BookSetting,
) -> Result<Option<StartPage>, String> {
    settle(book, opened)?;
    let entry = Path::new(name);
    Ok((0..book.count())
        .find(|&index| {
            book.order()
                .request(index)
                .and_then(|request| book.locator(request.handle()))
                .is_some_and(|locator| {
                    matches!(&locator.occurrence.selector, PageSelector::File(file) if file == entry)
                })
        })
        .map(|index| StartPage { index, half: None }))
}

/// The path the library keys `book` by: the root its page locators carry.
pub(super) fn root(book: &OpenedBook) -> Option<PathBuf> {
    let handle = book.order().request(0)?.handle();
    Some(book.locator(handle)?.root.path)
}

/// The reading a settled frame stands for, if its page has an identity.
pub(super) fn reading(book: &OpenedBook, shown: &Shown<'_>) -> Option<Reading> {
    let handle = book.order().request(shown.index)?.handle();
    let entry_name = book.label(handle)?.into_owned();
    let mut setting = shown.setting.clone();
    setting.page.clone_from(&entry_name);
    Some(Reading {
        page: book.locator(handle)?,
        entry_name,
        half: shown.half,
        setting,
    })
}

#[cfg(test)]
mod tests {
    use lt_catalog::store::SavedOccurrence;
    use lt_core::book_setting::PageSelectMode;
    use lt_settings::native::{NativeSettings, SettingsFile};

    use super::*;
    use crate::{OpenOptions, open, stills};

    fn book() -> OpenedBook {
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kill-test/sample.cbz");
        OpenedBook::Standard(Box::new(
            open(
                &sample,
                &OpenOptions::default(),
                stills(lt_format_host::still::StillPolicy::default()),
            )
            .unwrap(),
        ))
    }

    fn remembering(book: &OpenedBook, ordinal: usize) -> ReadingMemory {
        let handle = book.order().request(ordinal).unwrap().handle();
        let locator = book.locator(handle).unwrap();
        ReadingMemory {
            setting: BookSetting::default(),
            shuffle: None,
            occurrence: Some(SavedOccurrence::Exact(locator)),
            half: None,
        }
    }

    fn settled(outcome: StartOutcome) -> Option<StartPage> {
        match outcome {
            StartOutcome::Settled(start) => start,
            StartOutcome::Provisional(_) => panic!("expected settled start outcome"),
        }
    }

    #[test]
    fn a_remembered_page_is_found_in_the_order_the_reader_will_show() {
        // Entry order is `page 10.png`, `chapter/page 2.PNG`, a second
        // `page 10.png`; FileName order puts the chapter page last.
        let mut opened = book();
        let memory = remembering(&opened, 2);
        let by_name = BookSetting {
            sort_mode: PageSortMode::FileName,
            ..BookSetting::default()
        };
        let policy = BookSettingPolicy::default();
        assert_eq!(
            settled(start(&mut opened, Some(&memory), &policy, &by_name).unwrap()),
            Some(StartPage {
                index: 1,
                half: None
            })
        );
        // Entry ordinal 0 is a resumed page too, not a fresh open.
        let mut opened = book();
        let mut first = remembering(&opened, 0);
        assert_eq!(
            settled(start(&mut opened, Some(&first), &policy, &by_name).unwrap()),
            Some(StartPage {
                index: 0,
                half: None
            })
        );
        // The same page in Entry order keeps its entry ordinal.
        let mut opened = book();
        assert_eq!(
            settled(start(&mut opened, Some(&memory), &policy, &BookSetting::default()).unwrap())
                .map(|page| page.index),
            Some(2)
        );

        first.setting.sort_mode = PageSortMode::FileNameDescending;
        let directory = tempfile::tempdir().unwrap();
        let library_path = directory.path().join("library.sqlite");
        let path = root(&opened).unwrap();
        Catalog::open(&library_path)
            .unwrap()
            .write(|writer| {
                let id = writer.native_book(&path)?;
                writer.set_memory(id, &first, None)
            })
            .unwrap();
        let library = Library::open(&library_path, true).unwrap();
        let remembered = library.recall(&path).unwrap();
        let settings = NativeSettings::default();
        let restored = settings.settings_for_open(Some(&remembered.setting), false);
        assert_eq!(restored.sort_mode, PageSortMode::FileNameDescending);
        let page = settled(
            start(
                &mut opened,
                Some(&remembered),
                &settings.book_policy,
                &restored,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(page.index, 1);
        assert_eq!(opened.name(0).as_deref(), Some("chapter/page 2.PNG"));
        let handle = opened.order().request(page.index).unwrap().handle();
        assert_eq!(
            opened.locator(handle).map(SavedOccurrence::Exact),
            first.occurrence
        );
    }

    #[test]
    fn the_last_page_policy_judges_the_book_in_the_shown_order() {
        let reset = BookSettingPolicy {
            page: PageSelectMode::RestoreOrDefaultReset,
            ..BookSettingPolicy::default()
        };
        let by_name = BookSetting {
            sort_mode: PageSortMode::FileName,
            ..BookSetting::default()
        };
        // Entry ordinal 2 is second in FileName order, so it is not the end.
        let mut opened = book();
        let memory = remembering(&opened, 2);
        assert!(settled(start(&mut opened, Some(&memory), &reset, &by_name).unwrap()).is_some());
        // The last entry in Entry order is the end of the book.
        let mut opened = book();
        assert_eq!(
            settled(start(&mut opened, Some(&memory), &reset, &BookSetting::default()).unwrap()),
            None
        );
        // Without memory, or with Page = Default, nothing is resumed.
        let defaults = BookSettingPolicy {
            page: PageSelectMode::Default,
            ..BookSettingPolicy::default()
        };
        let mut opened = book();
        assert_eq!(
            settled(start(&mut opened, None, &reset, &by_name).unwrap()),
            None
        );
        assert_eq!(
            settled(start(&mut opened, Some(&memory), &defaults, &by_name).unwrap()),
            None
        );
    }

    /// 150 pages, past the 100 rows a preview lists.
    fn long_book(directory: &std::path::Path) -> std::path::PathBuf {
        use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};

        let path = directory.join("long.cbz");
        let mut zip = ZipBuilder::new(std::io::BufWriter::new(
            std::fs::File::create(&path).unwrap(),
        ));
        let png = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
        for page in 1..=150 {
            let name = format!("{page:03}.png");
            zip.add(MemberSpec::stored(name.as_bytes()), png).unwrap();
        }
        zip.finish(b"", Zip64::Auto).unwrap().into_inner().unwrap();
        path
    }

    fn open_long(path: &std::path::Path) -> OpenedBook {
        OpenedBook::Standard(Box::new(
            open(
                path,
                &OpenOptions::default(),
                stills(lt_format_host::still::StillPolicy::default()),
            )
            .unwrap(),
        ))
    }

    #[test]
    fn fresh_descending_open_finds_the_first_page_beyond_the_zip_preview() {
        let directory = tempfile::tempdir().unwrap();
        let path = long_book(directory.path());
        let mut book = open_long(&path);
        assert!(book.count() < 150);
        let descending = BookSetting {
            sort_mode: PageSortMode::FileNameDescending,
            ..BookSetting::default()
        };
        assert_eq!(
            settled(start(&mut book, None, &BookSettingPolicy::default(), &descending).unwrap()),
            None
        );
        assert_eq!(book.count(), 150);
        assert_eq!(book.name(0).as_deref(), Some("150.png"));

        let settings_path = directory.path().join("settings.toml");
        SettingsFile::new(&settings_path)
            .save(&NativeSettings {
                default_book: descending,
                ..NativeSettings::default()
            })
            .unwrap();
        let args = crate::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings_path.as_os_str(),
            ])
            .unwrap();
        let launch = crate::ReaderLaunch::from_args(&args).unwrap();
        let app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            crate::open_window(path, launch, cx).unwrap()
        });
        app.run_until_parked();
        let title = gpui_kit::VisualTestContext::from_window(window.into(), &app)
            .window_title()
            .unwrap();
        assert!(title.ends_with(" — 1/150 — 150.png"), "{title}");
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn a_page_past_the_preview_listing_is_found_and_judged_against_the_whole_book() {
        let directory = tempfile::tempdir().unwrap();
        let path = long_book(directory.path());
        let remembered = |ordinal| {
            let mut whole = open_long(&path);
            whole.finish_listing().unwrap();
            assert_eq!(whole.count(), 150);
            remembering(&whole, ordinal)
        };
        let opened = BookSetting::default();
        let restore = BookSettingPolicy::default();
        let reset = BookSettingPolicy {
            page: PageSelectMode::RestoreOrDefaultReset,
            ..BookSettingPolicy::default()
        };

        let mut book = open_long(&path);
        assert_eq!(book.count(), 100, "the preview lists only the first rows");
        let deep = remembered(120);
        let pending = match start(&mut book, Some(&deep), &restore, &opened).unwrap() {
            StartOutcome::Provisional(pending) => pending,
            StartOutcome::Settled(_) => panic!("unfinished ZIP should resume provisionally"),
        };
        assert_eq!(
            book.count(),
            100,
            "provisional resume must not finish listing"
        );
        assert_eq!(pending.page.name(), "121.png");
        settle(&mut book, &opened).unwrap();
        assert_eq!(book.count(), 150);
        let resolved = resolve_resume(&book, &pending.memory, &pending.policy, &opened);
        assert_eq!(resolved.map(|page| page.index), Some(120));

        let mut old_record = deep.clone();
        let Some(SavedOccurrence::Exact(locator)) = old_record.occurrence.as_mut() else {
            panic!("expected a saved ZIP member");
        };
        let PageEvidence::ZipMember { size, .. } = locator.occurrence.evidence else {
            panic!("expected physical member evidence");
        };
        locator.occurrence.evidence = PageEvidence::Member {
            size: Some(size),
            digest: None,
        };
        let mut book = open_long(&path);
        let found = settled(start(&mut book, Some(&old_record), &restore, &opened).unwrap());
        assert_eq!(found.map(|page| page.index), Some(120));
        assert!(book.is_listing_complete());

        // A page inside the preview still checks the archive revision, which
        // an archive that changed since cannot give.
        let changed = directory.path().join("changed.cbz");
        std::fs::copy(&path, &changed).unwrap();
        let mut book = open_long(&changed);
        assert_eq!(book.count(), 100);
        let middle = remembering(&book, 99);
        std::fs::write(&changed, b"not a zip").unwrap();
        let error = match start(&mut book, Some(&middle), &restore, &opened) {
            Err(error) => error,
            Ok(_) => panic!("changed archive must fail to open"),
        };
        assert!(error.contains("Could not list the book"), "{error}");

        // Page 100 is the end of the preview but not of the book.
        let middle = remembered(99);
        let mut book = open_long(&path);
        let found = match start(&mut book, Some(&middle), &reset, &opened).unwrap() {
            StartOutcome::Settled(found) => found,
            StartOutcome::Provisional(_) => {
                panic!("RestoreOrDefaultReset settles before opening")
            }
        };
        assert_eq!(found.map(|page| page.index), Some(99));
        // The real last page restarts the book.
        let mut book = open_long(&path);
        let last = remembered(149);
        let found = match start(&mut book, Some(&last), &reset, &opened).unwrap() {
            StartOutcome::Settled(found) => found,
            StartOutcome::Provisional(_) => {
                panic!("RestoreOrDefaultReset settles before opening")
            }
        };
        assert_eq!(found, None);

        // A book that changed under the preview reports it, not a lost page.
        let mut book = open_long(&path);
        std::fs::write(&path, b"not a zip").unwrap();
        let error = match start(&mut book, Some(&deep), &restore, &opened) {
            Err(error) => error,
            Ok(_) => panic!("changed archive must fail to open"),
        };
        assert!(error.contains("Could not list the book"), "{error}");
    }
}
