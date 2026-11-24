//! Source-derived cases for what a reopened book restores.
//!
//! Each case follows `docs/oracle/README.md` §8 and expects what NeeView 46.3
//! (commit 686a433) does according to its source: `Book.SetStartPage`,
//! `BookMemento.ToPropertiesString` and `BookSettingPolicyConfigExtensions.Mix`.
//! No Windows capture backs them yet. They are the cases the traces named
//! below will replay (issue #80), and where Leafturn keeps state that upstream
//! loses the test says so.

use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use lt_catalog::{
    journal::{Journal, JournalConfig, Reading},
    resume::{Found, NameMatches, OpenedPages, Resume, Start, resume},
    store::{Catalog, ReadingMemory},
};
use lt_core::{
    book_setting::{
        AutoRotate, BookSetting, BookSettingPolicy, PageMode, PageSelectMode, ReadOrder, SelectMode,
    },
    locator::{
        FileId, FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, Resolution,
        RootLocator,
    },
    spread::{FrameAnchor, FrameConfig, Half, PageFrame, PagePortion, TurnUnit},
};
use lt_settings::{
    native::{NativeSettings, SettingsFile},
    neeview::{props, report::Report},
};

const QUIET_FOREVER: JournalConfig = JournalConfig {
    quiet: Duration::from_secs(3600),
    ceiling: Duration::from_secs(7200),
    save_history: true,
};

/// A fixture book as its provider lists it: the entry names, in order.
struct Book {
    root: RootLocator,
    names: Vec<String>,
}

impl Book {
    /// `even-10` and its relatives: `001.png` upward.
    fn numbered(directory: &Path, file: &str, count: usize) -> Self {
        Self {
            root: RootLocator {
                path: directory.join(file),
                stamp: FileStamp {
                    id: Some(FileId { volume: 1, file: 9 }),
                    links: Some(1),
                    size: 4096,
                    modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10)),
                    changed: None,
                },
            },
            names: (1..=count).map(|page| format!("{page:03}.png")).collect(),
        }
    }

    fn locator(&self, index: usize) -> PageLocator {
        PageLocator {
            root: self.root.clone(),
            occurrence: OccurrenceLocator {
                selector: PageSelector::Member {
                    raw_name: Arc::from(self.names[index].as_bytes()),
                    duplicate: 0,
                },
                evidence: PageEvidence::Member {
                    size: Some(1000 + index as u64),
                    digest: None,
                },
            },
        }
    }

    fn reading(&self, index: usize, half: Option<Half>, setting: &BookSetting) -> Reading {
        Reading {
            page: self.locator(index),
            entry_name: self.names[index].clone(),
            half,
            setting: setting.clone(),
        }
    }

    fn count(&self) -> NonZeroUsize {
        self.names.len().try_into().unwrap()
    }
}

impl OpenedPages for Book {
    fn count(&self) -> usize {
        self.names.len()
    }

    fn resolve(&self, locator: &PageLocator) -> Resolution<usize> {
        let pages: Vec<_> = (0..self.names.len())
            .map(|index| (index, self.locator(index).occurrence))
            .collect();
        locator.resolve(
            &self.root,
            pages.iter().map(|(index, occurrence)| (*index, occurrence)),
        )
    }

    fn named(&self, entry_name: &str) -> NameMatches {
        match self.names.iter().position(|name| name == entry_name) {
            Some(first) => NameMatches::One(first),
            None => NameMatches::None,
        }
    }
}

/// Closing the reader and starting it again, as a user does.
struct Profile {
    directory: tempfile::TempDir,
}

impl Profile {
    fn new() -> Self {
        Self {
            directory: tempfile::tempdir().unwrap(),
        }
    }

    fn library(&self) -> PathBuf {
        self.directory.path().join("library.sqlite")
    }

    fn settings(&self) -> SettingsFile {
        SettingsFile::new(self.directory.path().join("settings.toml"))
    }

    /// Reports `readings`, closes the reader and starts it again.
    fn leave(&self, readings: impl IntoIterator<Item = Reading>) {
        let journal = Journal::start(Catalog::open(&self.library()).unwrap(), QUIET_FOREVER);
        for reading in readings {
            journal.handle().record(reading);
        }
        journal.close().unwrap();
    }

    fn recall(&self, book: &Book) -> Option<ReadingMemory> {
        let journal = Journal::start(Catalog::open(&self.library()).unwrap(), QUIET_FOREVER);
        let memory = journal.handle().recall(book.root.path.clone()).unwrap();
        journal.close().unwrap();
        memory
    }

    /// What the next book's settings mix with after a restart.
    fn restart_settings(&self) -> NativeSettings {
        self.settings().load().unwrap().settings().clone()
    }
}

fn wide_insert(directory: &Path) -> (Book, Vec<Option<(u32, u32)>>) {
    let book = Book::numbered(directory, "wide-insert-12.zip", 12);
    let mut dimensions = vec![Some((400, 600)); 12];
    dimensions[4] = Some((1600, 1200));
    (book, dimensions)
}

fn frame(
    dimensions: &[Option<(u32, u32)>],
    setting: &BookSetting,
    anchor: FrameAnchor,
) -> PageFrame {
    PageFrame::resolve(
        anchor,
        dimensions.len().try_into().unwrap(),
        setting,
        FrameConfig::default(),
        |index| dimensions[index],
    )
    .unwrap()
}

/// `divide-resume-right-half`: stop on the second half of a wide page, close,
/// restart and reopen. Upstream stores the page's entry name and nothing
/// else (`Book.CreateMemento`: `Page = CurrentPage.EntryName`) and starts at
/// `PagePosition(index, 0)`, the page's first part, so the half is lost.
/// Leafturn keeps the displayed half and returns to it.
#[test]
fn source_case_divide_resume_right_half() {
    let profile = Profile::new();
    let (book, dimensions) = wide_insert(profile.directory.path());
    let setting = BookSetting {
        divide_page: true,
        ..BookSetting::default()
    };
    assert_eq!(setting.read_order, ReadOrder::RightToLeft);
    assert_eq!(setting.page_mode, PageMode::SinglePage);

    // Walk to page 5 (index 4): right-to-left shows its right half first.
    let mut frame_at = frame(&dimensions, &setting, FrameAnchor::at(4));
    let side = |frame: PageFrame| frame.placements(setting.read_order).next().unwrap().portion;
    assert_eq!(side(frame_at), PagePortion::Right);
    let second = frame_at
        .step(lt_core::reading::Turn::Next, TurnUnit::Frame, book.count())
        .unwrap();
    frame_at = frame(&dimensions, &setting, second);
    assert_eq!((frame_at.first(), side(frame_at)), (4, PagePortion::Left));

    let (index, half) = frame_at.remembered(setting.read_order);
    profile.leave([book.reading(index, half, &setting)]);
    let memory = profile.recall(&book).unwrap();

    // The entry name is what upstream wrote to History.json `Page`.
    assert_eq!(memory.setting.page, "005.png");
    assert_eq!(memory.half, Some(Half::Left));
    let landing = resume(
        Some(&memory),
        &BookSettingPolicy::default(),
        &setting,
        &book,
    );
    assert_eq!(landing.index(), 4);
    let resumed = frame(
        &dimensions,
        &setting,
        FrameAnchor::resume(landing.index(), landing.half(), setting.read_order),
    );
    assert_eq!(side(resumed), PagePortion::Left, "Leafturn keeps the half");

    // What NeeView does with the same record: the page only, its first part.
    let upstream = ReadingMemory {
        half: None,
        occurrence: None,
        ..memory
    };
    let landing = resume(
        Some(&upstream),
        &BookSettingPolicy::default(),
        &setting,
        &book,
    );
    assert_eq!(
        landing,
        Resume::Open {
            index: 4,
            half: None,
            found: Found::ByName
        }
    );
    let resumed = frame(
        &dimensions,
        &setting,
        FrameAnchor::resume(landing.index(), landing.half(), setting.read_order),
    );
    assert_eq!(side(resumed), PagePortion::Right, "upstream loses the half");

    // A half is a property of the page showing. A book reopened with divide
    // off shows the whole page, whatever half was stored.
    let whole = frame(
        &dimensions,
        &BookSetting::default(),
        FrameAnchor::resume(4, Some(Half::Left), ReadOrder::RightToLeft),
    );
    assert_eq!(
        whole
            .placements(ReadOrder::RightToLeft)
            .next()
            .unwrap()
            .portion,
        PagePortion::Whole
    );
}

/// `history-wide-flag-roundtrip`: turn `IsSupportedWidePage` off, exit,
/// restart, reopen. 46.3's `ToPropertiesString` writes `IsWide` only when the
/// flag is on and `ParseWithProperties` starts from `true`, so the flag comes
/// back on. Leafturn stores the flag, so it comes back off.
#[test]
fn source_case_history_wide_flag_roundtrip() {
    let profile = Profile::new();
    let (book, _) = wide_insert(profile.directory.path());
    let off = BookSetting {
        page_mode: PageMode::WidePage,
        wide_page: false,
        ..BookSetting::default()
    };

    // The `Props` NeeView would write for this book: only what differs from
    // the zero value, `WidePage` (page mode) and no `IsWide`.
    let written_upstream = "WidePage";
    let loaded = props::from_props(
        "005.png",
        Some(written_upstream),
        "History.json",
        "Items[0]",
        &mut Report::default(),
    );
    assert!(loaded.setting.wide_page, "upstream loses the flag");
    assert_eq!(loaded.setting.page_mode, PageMode::WidePage);

    profile.leave([book.reading(4, None, &off)]);
    let memory = profile.recall(&book).unwrap();
    assert!(!memory.setting.wide_page);
    let settings = NativeSettings::default();
    let reopened = settings.settings_for_open(Some(&memory.setting), false);
    assert!(!reopened.wide_page);
    assert_eq!(reopened.page_mode, PageMode::WidePage);
    assert_eq!(reopened.page, "005.png");

    // Under Default the configured value wins, as for every other field.
    let mut by_default = NativeSettings::default();
    by_default.book_policy.wide_page = SelectMode::Default;
    assert!(
        by_default
            .settings_for_open(Some(&memory.setting), false)
            .wide_page
    );
}

/// `policy-page-mode-restore-or-default`: a field under `RestoreOrDefault`
/// gives a new book the configured default and a known book its own value.
#[test]
fn source_case_policy_page_mode_restore_or_default() {
    let profile = Profile::new();
    let even = Book::numbered(profile.directory.path(), "even-10.zip", 10);
    let odd = Book::numbered(profile.directory.path(), "odd-9.zip", 9);
    let mut settings = NativeSettings::default();
    settings.default_book.page_mode = PageMode::WidePage;
    assert_eq!(settings.book_policy.page_mode, SelectMode::RestoreOrDefault);

    // Book A is read in single page mode, which the user chose for it.
    let first = settings.settings_for_open(None, false);
    assert_eq!(first.page_mode, PageMode::WidePage);
    let single = BookSetting {
        page_mode: PageMode::SinglePage,
        ..first
    };
    settings.current_book = single.clone();
    profile.leave([even.reading(3, None, &single)]);
    profile.settings().save(&settings).unwrap();

    let settings = profile.restart_settings();
    assert_eq!(settings.current_book.page_mode, PageMode::SinglePage);
    // A new book gets the configured default, not the previous book's mode.
    assert_eq!(
        settings.settings_for_open(None, false).page_mode,
        PageMode::WidePage
    );
    assert!(profile.recall(&odd).is_none());
    // The known book gets its own.
    let memory = profile.recall(&even).unwrap();
    assert_eq!(
        settings
            .settings_for_open(Some(&memory.setting), false)
            .page_mode,
        PageMode::SinglePage
    );
}

fn reopen(
    profile: &Profile,
    book: &Book,
    policy: &BookSettingPolicy,
    opened: &BookSetting,
) -> Resume {
    resume(profile.recall(book).as_ref(), policy, opened, book)
}

/// `policy-page-reset-last`: under `RestoreOrDefaultReset` a book left on its
/// last page reopens at the first page. In two-page mode `Book.SetStartPage`
/// also resets the last-but-one page, because it counts two pages in the last
/// frame without checking for wide ones.
#[test]
fn source_case_policy_page_reset_last() {
    let profile = Profile::new();
    let book = Book::numbered(profile.directory.path(), "even-10.zip", 10);
    let policy = BookSettingPolicy {
        page: PageSelectMode::RestoreOrDefaultReset,
        ..BookSettingPolicy::default()
    };
    let single = BookSetting::default();
    let facing = BookSetting {
        page_mode: PageMode::WidePage,
        ..BookSetting::default()
    };
    let facing_last_alone = BookSetting {
        single_last_page: true,
        ..facing.clone()
    };
    let landing = |index: usize, setting: &BookSetting| {
        profile.leave([book.reading(index, None, setting)]);
        reopen(&profile, &book, &policy, setting)
    };
    let at = |index| Resume::Open {
        index,
        half: None,
        found: Found::Exact,
    };

    assert_eq!(landing(9, &single), Resume::Start(Start::LastPage));
    assert_eq!(landing(8, &single), at(8));
    assert_eq!(landing(9, &facing), Resume::Start(Start::LastPage));
    assert_eq!(landing(8, &facing), Resume::Start(Start::LastPage));
    assert_eq!(landing(7, &facing), at(7));
    assert_eq!(
        landing(9, &facing_last_alone),
        Resume::Start(Start::LastPage)
    );
    assert_eq!(landing(8, &facing_last_alone), at(8));
    // A book left on its first page is not "finished".
    assert_eq!(landing(0, &single), at(0));
    assert!(!Start::LastPage.lost_position());
    // RestoreOrDefault never resets.
    profile.leave([book.reading(9, None, &single)]);
    assert_eq!(
        reopen(&profile, &book, &BookSettingPolicy::default(), &single),
        at(9)
    );
}

/// `policy-page-default`: with `Page = Default` a book always starts at the
/// first page, though everything else is still restored.
#[test]
fn source_case_policy_page_default() {
    let profile = Profile::new();
    let book = Book::numbered(profile.directory.path(), "even-10.zip", 10);
    let policy = BookSettingPolicy {
        page: PageSelectMode::Default,
        ..BookSettingPolicy::default()
    };
    let setting = BookSetting {
        page_mode: PageMode::WidePage,
        wide_page: false,
        ..BookSetting::default()
    };
    profile.leave([book.reading(6, None, &setting)]);
    let memory = profile.recall(&book).unwrap();
    assert_eq!(memory.setting.page, "007.png");
    let opened = policy.mix(
        &BookSetting::default(),
        &BookSetting::default(),
        Some(&memory.setting),
        false,
    );
    assert_eq!(
        resume(Some(&memory), &policy, &opened, &book),
        Resume::Start(Start::Policy)
    );
    assert_eq!(opened.page_mode, PageMode::WidePage);
    assert!(!opened.wide_page);
    assert!(!Start::Policy.lost_position());
}

/// `policy-autorotate-restore-or-continue`: with the default policy a new
/// book continues the previous book's rotation, which `UserSetting.json`
/// carries across a restart, and a known book restores its own.
#[test]
fn source_case_policy_autorotate_restore_or_continue() {
    let profile = Profile::new();
    let even = Book::numbered(profile.directory.path(), "even-10.zip", 10);
    let odd = Book::numbered(profile.directory.path(), "odd-9.zip", 9);
    let mut settings = NativeSettings::default();
    assert_eq!(
        settings.book_policy.auto_rotate,
        SelectMode::RestoreOrContinue
    );

    // Book A: set rotation Left, leave, restart.
    let in_a = BookSetting {
        auto_rotate: AutoRotate::Left,
        ..settings.settings_for_open(None, false)
    };
    settings.current_book = in_a.clone();
    profile.leave([even.reading(2, None, &in_a)]);
    profile.settings().save(&settings).unwrap();

    // Book B is new: it continues A's rotation, found in the saved settings.
    let mut settings = profile.restart_settings();
    assert_eq!(settings.current_book.auto_rotate, AutoRotate::Left);
    let in_b = settings.settings_for_open(None, false);
    assert_eq!(in_b.auto_rotate, AutoRotate::Left);
    assert!(profile.recall(&odd).is_none());
    // The user changes it in B.
    let in_b = BookSetting {
        auto_rotate: AutoRotate::Right,
        ..in_b
    };
    settings.current_book = in_b.clone();
    profile.leave([odd.reading(5, None, &in_b)]);
    profile.settings().save(&settings).unwrap();

    // A reopens with its own rotation, not B's.
    let settings = profile.restart_settings();
    assert_eq!(settings.current_book.auto_rotate, AutoRotate::Right);
    let memory = profile.recall(&even).unwrap();
    assert_eq!(
        settings
            .settings_for_open(Some(&memory.setting), false)
            .auto_rotate,
        AutoRotate::Left
    );
    // A third, unknown book continues from what B left.
    let third = Book::numbered(profile.directory.path(), "third.zip", 4);
    assert!(profile.recall(&third).is_none());
    assert_eq!(
        settings.settings_for_open(None, false).auto_rotate,
        AutoRotate::Right
    );
}
