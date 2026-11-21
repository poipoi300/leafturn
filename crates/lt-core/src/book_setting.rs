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

impl From<PageSelectMode> for SelectMode {
    fn from(mode: PageSelectMode) -> Self {
        match mode {
            PageSelectMode::Default => Self::Default,
            PageSelectMode::RestoreOrDefault => Self::RestoreOrDefault,
            PageSelectMode::RestoreOrDefaultReset => Self::RestoreOrDefaultReset,
        }
    }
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

fn select<T: Clone>(mode: SelectMode, default: &T, current: &T, restore: Option<&T>) -> T {
    match mode {
        SelectMode::Default => default,
        SelectMode::Continue => current,
        SelectMode::RestoreOrDefault | SelectMode::RestoreOrDefaultReset => {
            restore.unwrap_or(default)
        }
        SelectMode::RestoreOrContinue => restore.unwrap_or(current),
    }
    .clone()
}

impl BookSettingPolicy {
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
            page: select(
                self.page.into(),
                &default.page,
                &current.page,
                restore.map(|r| &r.page),
            ),
            page_mode: select(
                self.page_mode,
                &default.page_mode,
                &current.page_mode,
                restore.map(|r| &r.page_mode),
            ),
            read_order: select(
                self.read_order,
                &default.read_order,
                &current.read_order,
                restore.map(|r| &r.read_order),
            ),
            divide_page: select(
                self.divide_page,
                &default.divide_page,
                &current.divide_page,
                restore.map(|r| &r.divide_page),
            ),
            single_first_page: select(
                self.single_first_page,
                &default.single_first_page,
                &current.single_first_page,
                restore.map(|r| &r.single_first_page),
            ),
            single_last_page: select(
                self.single_last_page,
                &default.single_last_page,
                &current.single_last_page,
                restore.map(|r| &r.single_last_page),
            ),
            wide_page: select(
                self.wide_page,
                &default.wide_page,
                &current.wide_page,
                restore.map(|r| &r.wide_page),
            ),
            recursive_folder: select(
                self.recursive_folder,
                &default.recursive_folder,
                &current.recursive_folder,
                restore.map(|r| &r.recursive_folder),
            ),
            sort_mode: select(
                self.sort_mode,
                &default.sort_mode,
                &current.sort_mode,
                restore.map(|r| &r.sort_mode),
            ),
            auto_rotate: select(
                self.auto_rotate,
                &default.auto_rotate,
                &current.auto_rotate,
                restore.map(|r| &r.auto_rotate),
            ),
            base_scale: select(
                self.base_scale,
                &default.base_scale,
                &current.base_scale,
                restore.map(|r| &r.base_scale),
            ),
            effect_profile_id: select(
                self.effect_profile_id,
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
}
