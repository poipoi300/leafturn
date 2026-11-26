//! Per-book reading settings and the per-field policy that picks them on open.
//!
//! Behaviour translated from NeeView 46.3 (MIT, commit 686a433):
//! `NeeView/BookSetting/BookSettingPolicyConfigExtensions.cs` (`Mix`),
//! `NeeView/BookSetting/BookSettingSelectMode.cs`,
//! `NeeView/Config/BookSettingConfig.cs`, `NeeView/Config/BookSettingPolicyConfig.cs`
//! and the last-page reset in `NeeView/Book/Book.cs`.

/// How many pages one frame shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageMode {
    /// One page per frame.
    #[default]
    SinglePage,
    /// Two facing pages per frame.
    WidePage,
}

/// Which way the book opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadOrder {
    /// Pages advance towards the left.
    #[default]
    RightToLeft,
    /// Pages advance towards the right.
    LeftToRight,
}

impl ReadOrder {
    /// Maps a physical arrow direction to traversal without reordering the pages.
    #[must_use]
    pub fn turn_toward(self, right: bool) -> crate::reading::Turn {
        if right == (self == Self::LeftToRight) {
            crate::reading::Turn::Next
        } else {
            crate::reading::Turn::Previous
        }
    }
}

/// Page ordering inside a book. Variant order is upstream's enum order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageSortMode {
    /// Natural file-name order.
    #[default]
    FileName,
    /// Reverse natural file-name order.
    FileNameDescending,
    /// Extension, then name.
    FileType,
    /// Reverse of [`PageSortMode::FileType`].
    FileTypeDescending,
    /// Oldest modification time first.
    TimeStamp,
    /// Newest modification time first.
    TimeStampDescending,
    /// Smallest first.
    Size,
    /// Largest first.
    SizeDescending,
    /// Provider entry order.
    Entry,
    /// Reverse provider entry order.
    EntryDescending,
    /// Seeded shuffle.
    Random,
}

impl PageSortMode {
    /// The effective reading MVP order. Legacy modes still round-trip in
    /// settings and book memory.
    #[must_use]
    pub const fn reader_mode(self) -> Self {
        match self {
            Self::FileName => Self::FileName,
            _ => Self::Entry,
        }
    }

    /// Advances the reading MVP cycle between Entry and FileName.
    #[must_use]
    pub const fn toggle_reader_mode(self) -> Self {
        match self.reader_mode() {
            Self::FileName => Self::Entry,
            _ => Self::FileName,
        }
    }
}

/// Automatic quarter-turn applied to pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoRotate {
    /// No rotation.
    #[default]
    None,
    /// Rotate left when the page orientation differs from the view.
    Left,
    /// Rotate right when the page orientation differs from the view.
    Right,
    /// Always rotate left.
    ForcedLeft,
    /// Always rotate right.
    ForcedRight,
}

/// The settings a book carries while open and remembers afterwards.
#[derive(Clone, Debug, PartialEq)]
pub struct BookSetting {
    /// Entry name of the page to resume on. Empty means the first page.
    pub page: String,
    /// Pages per frame.
    pub page_mode: PageMode,
    /// Opening direction.
    pub read_order: ReadOrder,
    /// Split a wide page into two frames in single-page mode.
    pub divide_page: bool,
    /// Show the first page alone in two-page mode.
    pub single_first_page: bool,
    /// Show the last page alone in two-page mode.
    pub single_last_page: bool,
    /// Count a wide page as two pages in two-page mode.
    pub wide_page: bool,
    /// Include pages from subfolders.
    pub recursive_folder: bool,
    /// Page ordering.
    pub sort_mode: PageSortMode,
    /// Automatic rotation.
    pub auto_rotate: AutoRotate,
    /// Scale applied before stretch, 1.0 = unscaled.
    pub base_scale: f64,
    /// Identifier of the effect profile to apply.
    pub effect_profile_id: i32,
}

impl Default for BookSetting {
    /// Upstream `BookSettingConfig` field initialisers.
    fn default() -> Self {
        Self {
            page: String::new(),
            page_mode: PageMode::SinglePage,
            read_order: ReadOrder::RightToLeft,
            divide_page: false,
            single_first_page: false,
            single_last_page: false,
            wide_page: true,
            recursive_folder: false,
            sort_mode: PageSortMode::Entry,
            auto_rotate: AutoRotate::None,
            base_scale: 1.0,
            effect_profile_id: 0,
        }
    }
}

/// Where one setting comes from when a book opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    /// Always the configured default.
    Default,
    /// Whatever the previously open book used.
    Continue,
    /// The book's remembered value, else the default.
    RestoreOrDefault,
    /// The book's remembered value, else the previous book's.
    RestoreOrContinue,
    /// As [`SelectMode::RestoreOrDefault`]; for the page it also restarts a finished book.
    RestoreOrDefaultReset,
}

impl SelectMode {
    /// Every selection mode in NeeView 46.3's enum declaration order.
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::Continue,
        Self::RestoreOrDefault,
        Self::RestoreOrContinue,
        Self::RestoreOrDefaultReset,
    ];

    /// Resolves one setting value from `default`, `current` and an optional
    /// remembered `restore` value according to this mode.
    #[must_use]
    pub fn resolve<T: Clone>(self, default: &T, current: &T, restore: Option<&T>) -> T {
        match self {
            Self::Default => default,
            Self::Continue => current,
            Self::RestoreOrDefault | Self::RestoreOrDefaultReset => restore.unwrap_or(default),
            Self::RestoreOrContinue => restore.unwrap_or(current),
        }
        .clone()
    }

    /// Narrows a general selection mode to the page-position subset, matching
    /// upstream `BookSettingSelectorForPageExtensions.ToPageSelectMode`.
    #[must_use]
    pub const fn to_page_mode(self) -> PageSelectMode {
        match self {
            Self::RestoreOrDefaultReset => PageSelectMode::RestoreOrDefaultReset,
            Self::RestoreOrDefault | Self::RestoreOrContinue => PageSelectMode::RestoreOrDefault,
            Self::Default | Self::Continue => PageSelectMode::Default,
        }
    }
}

/// The page field accepts only the modes that make sense for a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageSelectMode {
    /// Always start at the first page.
    Default,
    /// Resume on the remembered page.
    RestoreOrDefault,
    /// Resume, but restart when the remembered page is the last frame.
    RestoreOrDefaultReset,
}

impl PageSelectMode {
    /// Every page selection mode in NeeView 46.3's enum declaration order.
    pub const ALL: [Self; 3] = [
        Self::Default,
        Self::RestoreOrDefault,
        Self::RestoreOrDefaultReset,
    ];
}

impl From<PageSelectMode> for SelectMode {
    fn from(mode: PageSelectMode) -> Self {
        match mode {
            PageSelectMode::Default => Self::Default,
            PageSelectMode::RestoreOrDefault => Self::RestoreOrDefault,
            PageSelectMode::RestoreOrDefaultReset => Self::RestoreOrDefaultReset,
        }
    }
}

/// Identifies one independently resolved field of [`BookSetting`], matching
/// upstream `BookSettingKey`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BookSettingKey {
    /// [`BookSetting::page`].
    Page,
    /// [`BookSetting::page_mode`].
    PageMode,
    /// [`BookSetting::read_order`].
    ReadOrder,
    /// [`BookSetting::divide_page`].
    DividePage,
    /// [`BookSetting::single_first_page`].
    SingleFirstPage,
    /// [`BookSetting::single_last_page`].
    SingleLastPage,
    /// [`BookSetting::wide_page`].
    WidePage,
    /// [`BookSetting::recursive_folder`].
    RecursiveFolder,
    /// [`BookSetting::sort_mode`].
    SortMode,
    /// [`BookSetting::auto_rotate`].
    AutoRotate,
    /// [`BookSetting::base_scale`].
    BaseScale,
    /// [`BookSetting::effect_profile_id`].
    EffectProfileId,
}

impl BookSettingKey {
    /// Every field governed by [`BookSettingPolicy`], in upstream order.
    pub const ALL: [Self; 12] = [
        Self::Page,
        Self::PageMode,
        Self::ReadOrder,
        Self::DividePage,
        Self::SingleFirstPage,
        Self::SingleLastPage,
        Self::WidePage,
        Self::RecursiveFolder,
        Self::SortMode,
        Self::AutoRotate,
        Self::BaseScale,
        Self::EffectProfileId,
    ];
}

/// One [`SelectMode`] per [`BookSetting`] field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookSettingPolicy {
    /// Policy for [`BookSetting::page`].
    pub page: PageSelectMode,
    /// Policy for [`BookSetting::page_mode`].
    pub page_mode: SelectMode,
    /// Policy for [`BookSetting::read_order`].
    pub read_order: SelectMode,
    /// Policy for [`BookSetting::divide_page`].
    pub divide_page: SelectMode,
    /// Policy for [`BookSetting::single_first_page`].
    pub single_first_page: SelectMode,
    /// Policy for [`BookSetting::single_last_page`].
    pub single_last_page: SelectMode,
    /// Policy for [`BookSetting::wide_page`].
    pub wide_page: SelectMode,
    /// Policy for [`BookSetting::recursive_folder`].
    pub recursive_folder: SelectMode,
    /// Policy for [`BookSetting::sort_mode`].
    pub sort_mode: SelectMode,
    /// Policy for [`BookSetting::auto_rotate`].
    pub auto_rotate: SelectMode,
    /// Policy for [`BookSetting::base_scale`].
    pub base_scale: SelectMode,
    /// Policy for [`BookSetting::effect_profile_id`].
    pub effect_profile_id: SelectMode,
}

impl Default for BookSettingPolicy {
    /// Upstream `BookSettingPolicyConfig` field initialisers.
    fn default() -> Self {
        Self {
            page: PageSelectMode::RestoreOrDefault,
            page_mode: SelectMode::RestoreOrDefault,
            read_order: SelectMode::RestoreOrDefault,
            divide_page: SelectMode::RestoreOrDefault,
            single_first_page: SelectMode::RestoreOrDefault,
            single_last_page: SelectMode::RestoreOrDefault,
            wide_page: SelectMode::RestoreOrDefault,
            recursive_folder: SelectMode::RestoreOrDefault,
            sort_mode: SelectMode::RestoreOrDefault,
            auto_rotate: SelectMode::RestoreOrContinue,
            base_scale: SelectMode::RestoreOrDefault,
            effect_profile_id: SelectMode::Continue,
        }
    }
}

impl BookSettingPolicy {
    /// Returns the selection mode governing `key`.
    #[must_use]
    pub fn mode_for(&self, key: BookSettingKey) -> SelectMode {
        match key {
            BookSettingKey::Page => self.page.into(),
            BookSettingKey::PageMode => self.page_mode,
            BookSettingKey::ReadOrder => self.read_order,
            BookSettingKey::DividePage => self.divide_page,
            BookSettingKey::SingleFirstPage => self.single_first_page,
            BookSettingKey::SingleLastPage => self.single_last_page,
            BookSettingKey::WidePage => self.wide_page,
            BookSettingKey::RecursiveFolder => self.recursive_folder,
            BookSettingKey::SortMode => self.sort_mode,
            BookSettingKey::AutoRotate => self.auto_rotate,
            BookSettingKey::BaseScale => self.base_scale,
            BookSettingKey::EffectProfileId => self.effect_profile_id,
        }
    }

    /// Sets the selection mode governing `key`. For [`BookSettingKey::Page`],
    /// `mode` is narrowed via [`SelectMode::to_page_mode`].
    pub fn set_mode(&mut self, key: BookSettingKey, mode: SelectMode) {
        match key {
            BookSettingKey::Page => self.page = mode.to_page_mode(),
            BookSettingKey::PageMode => self.page_mode = mode,
            BookSettingKey::ReadOrder => self.read_order = mode,
            BookSettingKey::DividePage => self.divide_page = mode,
            BookSettingKey::SingleFirstPage => self.single_first_page = mode,
            BookSettingKey::SingleLastPage => self.single_last_page = mode,
            BookSettingKey::WidePage => self.wide_page = mode,
            BookSettingKey::RecursiveFolder => self.recursive_folder = mode,
            BookSettingKey::SortMode => self.sort_mode = mode,
            BookSettingKey::AutoRotate => self.auto_rotate = mode,
            BookSettingKey::BaseScale => self.base_scale = mode,
            BookSettingKey::EffectProfileId => self.effect_profile_id = mode,
        }
    }

    /// Settings for a book being opened.
    ///
    /// `default` is the configured template, `current` the settings of the
    /// book open until now and `restore` what history or a bookmark remembers
    /// for this book. `default_recursive` forces subfolder loading for a book
    /// with no memory, as upstream does for folders that contain only folders.
    #[must_use]
    pub fn mix(
        &self,
        default: &BookSetting,
        current: &BookSetting,
        restore: Option<&BookSetting>,
        default_recursive: bool,
    ) -> BookSetting {
        let mut setting = BookSetting {
            page: SelectMode::from(self.page).resolve(
                &default.page,
                &current.page,
                restore.map(|r| &r.page),
            ),
            page_mode: self.page_mode.resolve(
                &default.page_mode,
                &current.page_mode,
                restore.map(|r| &r.page_mode),
            ),
            read_order: self.read_order.resolve(
                &default.read_order,
                &current.read_order,
                restore.map(|r| &r.read_order),
            ),
            divide_page: self.divide_page.resolve(
                &default.divide_page,
                &current.divide_page,
                restore.map(|r| &r.divide_page),
            ),
            single_first_page: self.single_first_page.resolve(
                &default.single_first_page,
                &current.single_first_page,
                restore.map(|r| &r.single_first_page),
            ),
            single_last_page: self.single_last_page.resolve(
                &default.single_last_page,
                &current.single_last_page,
                restore.map(|r| &r.single_last_page),
            ),
            wide_page: self.wide_page.resolve(
                &default.wide_page,
                &current.wide_page,
                restore.map(|r| &r.wide_page),
            ),
            recursive_folder: self.recursive_folder.resolve(
                &default.recursive_folder,
                &current.recursive_folder,
                restore.map(|r| &r.recursive_folder),
            ),
            sort_mode: self.sort_mode.resolve(
                &default.sort_mode,
                &current.sort_mode,
                restore.map(|r| &r.sort_mode),
            ),
            auto_rotate: self.auto_rotate.resolve(
                &default.auto_rotate,
                &current.auto_rotate,
                restore.map(|r| &r.auto_rotate),
            ),
            base_scale: self.base_scale.resolve(
                &default.base_scale,
                &current.base_scale,
                restore.map(|r| &r.base_scale),
            ),
            effect_profile_id: self.effect_profile_id.resolve(
                &default.effect_profile_id,
                &current.effect_profile_id,
                restore.map(|r| &r.effect_profile_id),
            ),
        };
        if default_recursive && restore.is_none() {
            setting.recursive_folder = true;
        }
        setting
    }

    /// Resolves settings for opening a book, allowing resume-style opens (such
    /// as reopening the last session or reloading) to bypass per-field policy
    /// when a remembered setting exists.
    #[must_use]
    pub fn resolve_open(
        &self,
        default: &BookSetting,
        current: &BookSetting,
        restore: Option<&BookSetting>,
        default_recursive: bool,
        bypass_policy: bool,
    ) -> BookSetting {
        if bypass_policy && let Some(remembered) = restore {
            return remembered.clone();
        }
        self.mix(default, current, restore, default_recursive)
    }

    /// Index of the page to open on, given where the remembered page sits.
    ///
    /// `remembered` is the index of the remembered entry in the opened order,
    /// or `None` when the entry no longer exists. [`PageSelectMode::Default`]
    /// always starts at the first page. Under
    /// [`PageSelectMode::RestoreOrDefaultReset`] a book remembered on its last
    /// frame restarts from the first page. Upstream does not test for wide
    /// pages here, so in two-page mode the last frame is taken to hold two
    /// pages unless the last page is shown alone.
    #[must_use]
    pub fn start_index(
        &self,
        remembered: Option<usize>,
        page_count: usize,
        opened: &BookSetting,
    ) -> usize {
        let Some(index) = remembered else { return 0 };
        match self.page {
            PageSelectMode::Default => 0,
            PageSelectMode::RestoreOrDefault => index,
            PageSelectMode::RestoreOrDefaultReset => {
                let last_frame_pages = match opened.page_mode {
                    PageMode::WidePage if !opened.single_last_page => 2,
                    PageMode::SinglePage | PageMode::WidePage => 1,
                };
                if index + last_frame_pages >= page_count {
                    0
                } else {
                    index
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remembered() -> BookSetting {
        BookSetting {
            page: "010.jpg".into(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: true,
            single_first_page: true,
            single_last_page: true,
            wide_page: false,
            recursive_folder: true,
            sort_mode: PageSortMode::TimeStamp,
            auto_rotate: AutoRotate::Left,
            base_scale: 1.5,
            effect_profile_id: 3,
        }
    }

    fn previous() -> BookSetting {
        BookSetting {
            page: "previous.jpg".into(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: true,
            single_first_page: false,
            single_last_page: true,
            wide_page: true,
            recursive_folder: false,
            sort_mode: PageSortMode::Size,
            auto_rotate: AutoRotate::ForcedRight,
            base_scale: 0.5,
            effect_profile_id: 7,
        }
    }

    #[test]
    fn upstream_default_policy_restores_everything_but_the_effect_profile() {
        let mixed = BookSettingPolicy::default().mix(
            &BookSetting::default(),
            &previous(),
            Some(&remembered()),
            false,
        );
        let expected = BookSetting {
            effect_profile_id: 7,
            ..remembered()
        };
        assert_eq!(mixed, expected);
    }

    #[test]
    fn unremembered_book_continues_rotation_and_effect_but_defaults_the_rest() {
        let mixed =
            BookSettingPolicy::default().mix(&BookSetting::default(), &previous(), None, false);
        let expected = BookSetting {
            auto_rotate: AutoRotate::ForcedRight,
            effect_profile_id: 7,
            ..BookSetting::default()
        };
        assert_eq!(mixed, expected);
    }

    #[test]
    fn each_field_follows_its_own_mode() {
        let policy = BookSettingPolicy {
            page: PageSelectMode::Default,
            page_mode: SelectMode::Continue,
            read_order: SelectMode::Default,
            divide_page: SelectMode::RestoreOrContinue,
            single_first_page: SelectMode::RestoreOrDefaultReset,
            single_last_page: SelectMode::Default,
            wide_page: SelectMode::Continue,
            recursive_folder: SelectMode::RestoreOrDefault,
            sort_mode: SelectMode::Continue,
            auto_rotate: SelectMode::Default,
            base_scale: SelectMode::Continue,
            effect_profile_id: SelectMode::RestoreOrDefault,
        };
        let mixed = policy.mix(
            &BookSetting::default(),
            &previous(),
            Some(&remembered()),
            false,
        );
        let expected = BookSetting {
            page: String::new(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::RightToLeft,
            divide_page: true,
            single_first_page: true,
            single_last_page: false,
            wide_page: true,
            recursive_folder: true,
            sort_mode: PageSortMode::Size,
            auto_rotate: AutoRotate::None,
            base_scale: 0.5,
            effect_profile_id: 3,
        };
        assert_eq!(mixed, expected);
    }

    #[test]
    fn default_recursion_applies_only_without_memory() {
        let policy = BookSettingPolicy::default();
        let fresh = policy.mix(&BookSetting::default(), &BookSetting::default(), None, true);
        assert!(fresh.recursive_folder);
        let flat = BookSetting {
            recursive_folder: false,
            ..remembered()
        };
        let restored = policy.mix(
            &BookSetting::default(),
            &BookSetting::default(),
            Some(&flat),
            true,
        );
        assert!(!restored.recursive_folder);
    }

    #[test]
    fn page_policy_resumes_unless_reset_finds_the_last_frame() {
        let single = BookSetting::default();
        let facing = BookSetting {
            page_mode: PageMode::WidePage,
            ..BookSetting::default()
        };
        let facing_single_last = BookSetting {
            single_last_page: true,
            ..facing.clone()
        };
        let resume = BookSettingPolicy::default();
        let reset = BookSettingPolicy {
            page: PageSelectMode::RestoreOrDefaultReset,
            ..resume.clone()
        };

        let first_page = BookSettingPolicy {
            page: PageSelectMode::Default,
            ..resume.clone()
        };

        assert_eq!(first_page.start_index(Some(4), 10, &single), 0);
        assert_eq!(resume.start_index(Some(9), 10, &single), 9);
        assert_eq!(resume.start_index(None, 10, &single), 0);
        assert_eq!(reset.start_index(Some(8), 10, &single), 8);
        assert_eq!(reset.start_index(Some(9), 10, &single), 0);
        assert_eq!(reset.start_index(Some(7), 10, &facing), 7);
        assert_eq!(reset.start_index(Some(8), 10, &facing), 0);
        assert_eq!(reset.start_index(Some(8), 10, &facing_single_last), 8);
        assert_eq!(reset.start_index(Some(9), 10, &facing_single_last), 0);
    }

    #[test]
    fn all_five_select_modes_cover_every_default_current_restore_combination() {
        let def = "default";
        let cur = "current";
        let res = "restore";

        let expected: [(SelectMode, Option<&str>, &str); 10] = [
            (SelectMode::Default, None, def),
            (SelectMode::Default, Some(res), def),
            (SelectMode::Continue, None, cur),
            (SelectMode::Continue, Some(res), cur),
            (SelectMode::RestoreOrDefault, None, def),
            (SelectMode::RestoreOrDefault, Some(res), res),
            (SelectMode::RestoreOrContinue, None, cur),
            (SelectMode::RestoreOrContinue, Some(res), res),
            (SelectMode::RestoreOrDefaultReset, None, def),
            (SelectMode::RestoreOrDefaultReset, Some(res), res),
        ];
        assert_eq!(SelectMode::ALL.len(), 5);
        assert_eq!(PageSelectMode::ALL.len(), 3);
        for (mode, restore, want) in expected {
            assert_eq!(mode.resolve(&def, &cur, restore.as_ref()), want);
        }
        assert_eq!(SelectMode::Default.to_page_mode(), PageSelectMode::Default);
        assert_eq!(SelectMode::Continue.to_page_mode(), PageSelectMode::Default);
        assert_eq!(
            SelectMode::RestoreOrDefault.to_page_mode(),
            PageSelectMode::RestoreOrDefault
        );
        assert_eq!(
            SelectMode::RestoreOrContinue.to_page_mode(),
            PageSelectMode::RestoreOrDefault
        );
        assert_eq!(
            SelectMode::RestoreOrDefaultReset.to_page_mode(),
            PageSelectMode::RestoreOrDefaultReset
        );
    }

    #[test]
    fn every_field_resolves_independently_for_all_five_modes_with_and_without_restore() {
        let default = BookSetting {
            page: "default.jpg".into(),
            page_mode: PageMode::SinglePage,
            read_order: ReadOrder::RightToLeft,
            divide_page: false,
            single_first_page: false,
            single_last_page: false,
            wide_page: true,
            recursive_folder: false,
            sort_mode: PageSortMode::Entry,
            auto_rotate: AutoRotate::None,
            base_scale: 1.0,
            effect_profile_id: 1,
        };
        let current = BookSetting {
            page: "current.jpg".into(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: true,
            single_first_page: true,
            single_last_page: true,
            wide_page: false,
            recursive_folder: true,
            sort_mode: PageSortMode::Size,
            auto_rotate: AutoRotate::ForcedRight,
            base_scale: 2.0,
            effect_profile_id: 2,
        };
        let restore = BookSetting {
            page: "restore.jpg".into(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: true,
            single_first_page: true,
            single_last_page: false,
            wide_page: false,
            recursive_folder: true,
            sort_mode: PageSortMode::TimeStamp,
            auto_rotate: AutoRotate::Left,
            base_scale: 1.5,
            effect_profile_id: 3,
        };

        for mode in SelectMode::ALL {
            let mut policy = BookSettingPolicy::default();
            for key in BookSettingKey::ALL {
                policy.set_mode(key, mode);
                let expected_mode = if key == BookSettingKey::Page {
                    mode.to_page_mode().into()
                } else {
                    mode
                };
                assert_eq!(policy.mode_for(key), expected_mode);
            }

            let with_restore = policy.mix(&default, &current, Some(&restore), false);
            let without_restore = policy.mix(&default, &current, None, false);

            let want_with = match mode {
                SelectMode::Default => default.clone(),
                SelectMode::Continue => BookSetting {
                    // Page narrows Continue -> Default.
                    page: default.page.clone(),
                    ..current.clone()
                },
                SelectMode::RestoreOrDefault
                | SelectMode::RestoreOrContinue
                | SelectMode::RestoreOrDefaultReset => restore.clone(),
            };
            let want_without = match mode {
                SelectMode::Default
                | SelectMode::RestoreOrDefault
                | SelectMode::RestoreOrDefaultReset => default.clone(),
                SelectMode::Continue | SelectMode::RestoreOrContinue => BookSetting {
                    page: default.page.clone(),
                    ..current.clone()
                },
            };
            assert_eq!(with_restore, want_with, "mode={mode:?} with restore");
            assert_eq!(
                without_restore, want_without,
                "mode={mode:?} without restore"
            );
        }
    }

    #[test]
    fn mixed_per_field_policies_hold_across_multi_book_transitions_and_reopen() {
        let default = BookSetting {
            page: String::new(),
            page_mode: PageMode::SinglePage,
            read_order: ReadOrder::RightToLeft,
            divide_page: false,
            single_first_page: false,
            single_last_page: false,
            wide_page: true,
            recursive_folder: false,
            sort_mode: PageSortMode::Entry,
            auto_rotate: AutoRotate::None,
            base_scale: 1.0,
            effect_profile_id: 0,
        };
        let policy = BookSettingPolicy {
            page: PageSelectMode::RestoreOrDefaultReset,
            page_mode: SelectMode::Continue,
            read_order: SelectMode::RestoreOrContinue,
            divide_page: SelectMode::Default,
            single_first_page: SelectMode::RestoreOrDefault,
            single_last_page: SelectMode::RestoreOrDefaultReset,
            wide_page: SelectMode::Continue,
            recursive_folder: SelectMode::RestoreOrDefault,
            sort_mode: SelectMode::RestoreOrContinue,
            auto_rotate: SelectMode::Default,
            base_scale: SelectMode::Continue,
            effect_profile_id: SelectMode::RestoreOrDefault,
        };

        // Start in Book A and adjust reading settings mid-session.
        let mut book_a = policy.mix(&default, &default, None, false);
        book_a.page = "010.jpg".into();
        book_a.page_mode = PageMode::WidePage;
        book_a.read_order = ReadOrder::LeftToRight;
        book_a.divide_page = true;
        book_a.single_first_page = true;
        book_a.single_last_page = true;
        book_a.wide_page = false;
        book_a.sort_mode = PageSortMode::FileName;
        book_a.auto_rotate = AutoRotate::Left;
        book_a.base_scale = 1.25;
        book_a.effect_profile_id = 4;

        // Transition Book A -> unremembered Book B (with folder-of-folders recursion hint).
        let mut book_b = policy.mix(&default, &book_a, None, true);
        assert_eq!(book_b.page, "");
        assert_eq!(book_b.page_mode, PageMode::WidePage); // Continue from A
        assert_eq!(book_b.read_order, ReadOrder::LeftToRight); // RestoreOrContinue -> A
        assert!(!book_b.divide_page); // Default
        assert!(!book_b.single_first_page); // RestoreOrDefault -> default
        assert!(!book_b.single_last_page); // RestoreOrDefaultReset -> default
        assert!(!book_b.wide_page); // Continue from A
        assert!(book_b.recursive_folder); // default_recursive on unremembered book
        assert_eq!(book_b.sort_mode, PageSortMode::FileName); // RestoreOrContinue -> A
        assert_eq!(book_b.auto_rotate, AutoRotate::None); // Default
        assert_eq!(book_b.base_scale, 1.25); // Continue from A
        assert_eq!(book_b.effect_profile_id, 0); // RestoreOrDefault -> default

        // User changes page_mode & base_scale in Book B, then reopens Book A.
        book_b.page_mode = PageMode::SinglePage;
        book_b.base_scale = 0.8;
        let reopened_a = policy.mix(&default, &book_b, Some(&book_a), true);
        assert_eq!(reopened_a.page, "010.jpg"); // Restored from A
        assert_eq!(reopened_a.page_mode, PageMode::SinglePage); // Continue from B
        assert_eq!(reopened_a.read_order, ReadOrder::LeftToRight); // Restored from A
        assert!(!reopened_a.divide_page); // Default (ignores A's true)
        assert!(reopened_a.single_first_page); // Restored from A
        assert!(reopened_a.single_last_page); // Restored from A
        assert!(!reopened_a.wide_page); // Continue from B
        assert!(!reopened_a.recursive_folder); // Restored from A (ignores default_recursive)
        assert_eq!(reopened_a.sort_mode, PageSortMode::FileName); // Restored from A
        assert_eq!(reopened_a.auto_rotate, AutoRotate::None); // Default
        assert_eq!(reopened_a.base_scale, 0.8); // Continue from B
        assert_eq!(reopened_a.effect_profile_id, 4); // Restored from A

        // Book A remembered on its last page restarts to page 0 under RestoreOrDefaultReset.
        assert_eq!(policy.start_index(Some(9), 10, &reopened_a), 0);
        // Resume-style open bypasses per-field policy and keeps A's remembered state whole.
        let resumed_a = policy.resolve_open(&default, &book_b, Some(&book_a), false, true);
        assert_eq!(resumed_a, book_a);
        // Without memory, bypass falls back to normal mix.
        assert_eq!(
            policy.resolve_open(&default, &book_b, None, false, true),
            policy.mix(&default, &book_b, None, false)
        );
    }
}
