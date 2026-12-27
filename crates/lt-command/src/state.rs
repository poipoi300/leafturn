//! A reader snapshot used by the registry's pure availability and checked queries.

use lt_core::{
    book_setting::{BookSetting, PageMode, PageSortMode, ReadOrder},
    strip::StripOrientation,
};

use crate::{Argument, Background, Stretch, ToggleMode};

/// Which page turn the reader should attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnDirection {
    /// Forward in the book's reading order.
    Next,
    /// Backward in the book's reading order.
    Previous,
    /// Toward the left edge of the screen.
    Left,
    /// Toward the right edge of the screen.
    Right,
}

impl TurnDirection {
    /// Whether this turn moves forward in the given reading order.
    pub const fn is_forward(self, order: ReadOrder) -> bool {
        matches!(
            (self, order),
            (Self::Next, _)
                | (Self::Left, ReadOrder::RightToLeft)
                | (Self::Right, ReadOrder::LeftToRight)
        )
    }
}

/// Which of the neighboring books to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookDirection {
    /// Previous sibling.
    Previous,
    /// Next sibling.
    Next,
}

/// State that is meaningful only while a book is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BookState {
    /// Current settings from the reader model.
    pub settings: BookSetting,
    /// Number of page occurrences in the current order.
    pub page_count: usize,
    /// A forward turn can move the reader.
    pub can_turn_next: bool,
    /// A backward turn can move the reader.
    pub can_turn_previous: bool,
    /// An accessible previous sibling exists.
    pub has_previous_book: bool,
    /// An accessible next sibling exists.
    pub has_next_book: bool,
    /// Access to the parent directory was denied.
    pub folder_grant_denied: bool,
    /// A parent book exists.
    pub has_parent: bool,
    /// The reader can store a bookmark for this book. A library must be
    /// attached to keep it, as NeeView's `CanBookmark` needs a book path.
    pub can_bookmark: bool,
    /// The book is bookmarked.
    pub bookmarked: bool,
    /// The reader can keep the current page in the current playlist. A
    /// library must be attached to hold the playlist.
    pub can_playlist: bool,
    /// The current page is in the current playlist.
    pub playlist_page: bool,
    /// A page of the book is in the current playlist, for the in-book moves
    /// to reach.
    pub has_playlist_marks: bool,
    /// Active stretch mode.
    pub stretch: Stretch,
    /// The page is flipped horizontally.
    pub flipped_horizontal: bool,
    /// The page is flipped vertically.
    pub flipped_vertical: bool,
    /// Magnifying glass (loupe) mode is active on the current view.
    pub loupe_active: bool,
    /// Continuous strip / panorama reading mode is active.
    pub strip_mode: bool,
    /// Primary layout axis for continuous strip mode.
    pub strip_orientation: StripOrientation,
    /// Slideshow playback is currently running.
    pub slideshow_playing: bool,
}

/// State that is meaningful only while a reader window exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowState {
    /// The reader window is fullscreen.
    pub fullscreen: bool,
    /// The reader window is maximized.
    pub maximized: bool,
    /// The page list is shown.
    pub page_list_visible: bool,
    /// The page slider is shown.
    pub slider_visible: bool,
    /// The page slider is configured to hide (`Slider.IsHidePageSlider`).
    pub slider_hidden: bool,
    /// The recent-books view is shown.
    pub history_visible: bool,
    /// The file info panel is shown.
    pub file_info_visible: bool,
    /// The filmstrip is enabled in the layout.
    pub filmstrip_visible: bool,
    /// The filmstrip is configured to hide.
    pub filmstrip_hidden: bool,
    /// A canvas color selected by a background command.
    pub background: Option<Background>,
    /// The effects of the current profile show (`ImageEffect.IsEnabled`).
    pub effects_enabled: bool,
    /// The Effects panel is shown.
    pub effects_panel_visible: bool,
    /// Stretch may enlarge the frame.
    pub stretch_enlarge: bool,
    /// Stretch may reduce the frame.
    pub stretch_reduce: bool,
    /// The live token inspector is open.
    pub token_inspector: bool,
}

/// State needed to query command presentation, supplied by the reader.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReaderState {
    /// Current book, if present.
    pub book: Option<BookState>,
    /// The target reader window, if present.
    pub window: Option<WindowState>,
    /// Loading prevents changing the active book or page.
    pub loading: bool,
    /// The window has no book because its last open failed, though it still
    /// knows what it tried to open. NeeView's `ReLoad` retries that address.
    pub retryable: bool,
    /// The ids of the effect profiles, in list order.
    pub effect_profiles: Vec<i32>,
}

/// Why a registered action cannot run in the current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisabledReason {
    /// No reader window exists.
    NoWindow,
    /// No book is open.
    NoBook,
    /// A book is loading.
    Loading,
    /// The book has no readable pages.
    NoPages,
    /// The requested direction has no further page.
    PageBoundary,
    /// The requested page is outside the current book.
    PageOutOfRange,
    /// A folder grant is needed to inspect the parent directory.
    FolderGrantDenied,
    /// There is no accessible adjacent book in the requested direction.
    NoAdjacentBook,
    /// There is no accessible parent to open.
    NoParent,
    /// The book cannot be bookmarked, because no library is attached to keep it.
    CannotBookmark,
    /// No library is attached to keep a playlist.
    NoLibrary,
    /// No page of the book is in the current playlist.
    NoPlaylistMarks,
    /// The window already has the requested fullscreen state.
    AlreadyInFullscreenState,
    /// The window's filmstrip is not enabled.
    NoFilmstrip,
    /// Magnifying glass (loupe) mode is not active.
    LoupeInactive,
    /// Continuous strips use their own zoom.
    LoupeInStrip,
    /// Slideshow playback is paused or stopped.
    SlideshowInactive,
    /// No effect profile has the requested id.
    NoEffectProfile,
    /// The window's page slider is not enabled.
    NoSlider,
    /// The command applies only in single-page mode.
    RequiresSinglePage,
    /// The command applies only in facing-page mode.
    RequiresFacingPages,
}

/// Requirement for a registered command to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// Available at the application level.
    Always,
    /// A reader window must exist.
    Window,
    /// A reader window must exist and must not be loading.
    ReadyWindow,
    /// The target window must be able to change fullscreen state.
    Fullscreen,
    /// The window's filmstrip must be enabled, as NeeView's
    /// `ToggleHideFilmStrip` asks before it runs.
    Filmstrip,
    /// The window's page slider must be enabled, as NeeView's
    /// `ToggleHidePageSlider` asks before it runs.
    Slider,
    /// A book must be open and ready.
    Book,
    /// A book must be open and in this page mode, as NeeView's
    /// `CanPageModeSubSetting` and `CanPageSizeSubSetting` ask for divide
    /// and wide-page settings.
    PageMode(PageMode),
    /// A book must be ready with pages.
    Pages,
    /// A book must be ready with pages and loupe mode active, as NeeView's
    /// `LoupeScaleUp` and `LoupeScaleDown` ask before they run.
    LoupeActive,
    /// A book with pages displayed outside continuous strip mode.
    Loupe,
    /// Slideshow playback can be paused, including while a turn is loading.
    SlideshowPause,
    /// Slideshow can start on a ready book or pause during a turn.
    SlideshowToggle,
    /// The requested page must be in the current order.
    Jump,
    /// A turn must be possible in this direction.
    Turn(TurnDirection),
    /// An accessible adjacent book is needed.
    Sibling(BookDirection),
    /// An accessible parent book is needed.
    Parent,
    /// A book that can be bookmarked is needed.
    Bookmark,
    /// A page that can join the current playlist is needed, as NeeView's
    /// `TogglePlaylistItem` asks `CanMark`.
    Playlist,
    /// A page of the book must be in the current playlist, as NeeView's
    /// in-book playlist moves ask when they do not count the first and last
    /// pages.
    PlaylistMark,
    /// The window must know a book to open again: one is open, or the last
    /// open failed and can be retried. NeeView's `CanReload` asks only for an
    /// address, and a load in progress ignores the request.
    Reload,
    /// A book must be open or opening, so closing it has something to stop.
    /// NeeView's `CanUnload` is true while the loader is busy.
    Close,
    /// A reader window, and an effect profile with the requested id, as
    /// NeeView's `SetEffectProfile` asks before it runs.
    EffectProfile,
}

impl Availability {
    pub(crate) fn enabled(
        self,
        state: &ReaderState,
        argument: Option<Argument>,
    ) -> Result<(), DisabledReason> {
        use DisabledReason as Reason;

        match self {
            Self::Always => return Ok(()),
            Self::Window => return state.window.as_ref().map(|_| ()).ok_or(Reason::NoWindow),
            Self::ReadyWindow => {
                state.window.ok_or(Reason::NoWindow)?;
                return if state.loading {
                    Err(Reason::Loading)
                } else {
                    Ok(())
                };
            }
            Self::Filmstrip => {
                let window = state.window.ok_or(Reason::NoWindow)?;
                return window
                    .filmstrip_visible
                    .then_some(())
                    .ok_or(Reason::NoFilmstrip);
            }
            Self::EffectProfile => {
                state.window.ok_or(Reason::NoWindow)?;
                let known = matches!(argument, Some(Argument::EffectProfile(id))
                    if state.effect_profiles.contains(&id));
                return known.then_some(()).ok_or(Reason::NoEffectProfile);
            }
            Self::Slider => {
                let window = state.window.ok_or(Reason::NoWindow)?;
                return window.slider_visible.then_some(()).ok_or(Reason::NoSlider);
            }
            Self::Fullscreen => {
                let window = state.window.ok_or(Reason::NoWindow)?;
                return match argument {
                    Some(Argument::Toggle(ToggleMode::On)) if window.fullscreen => {
                        Err(Reason::AlreadyInFullscreenState)
                    }
                    Some(Argument::Toggle(ToggleMode::Off)) if !window.fullscreen => {
                        Err(Reason::AlreadyInFullscreenState)
                    }
                    _ => Ok(()),
                };
            }
            _ => {}
        }

        match self {
            Self::Close => {
                return (state.loading || state.book.is_some())
                    .then_some(())
                    .ok_or(Reason::NoBook);
            }
            Self::Reload if !state.loading => {
                return (state.book.is_some() || state.retryable)
                    .then_some(())
                    .ok_or(Reason::NoBook);
            }
            _ => {}
        }
        if matches!(self, Self::SlideshowPause | Self::SlideshowToggle) {
            let book = state.book.as_ref().ok_or(Reason::NoBook)?;
            if book.page_count == 0 {
                return Err(Reason::NoPages);
            }
            if self == Self::SlideshowPause {
                return book
                    .slideshow_playing
                    .then_some(())
                    .ok_or(Reason::SlideshowInactive);
            }
            if book.slideshow_playing && argument != Some(Argument::Toggle(ToggleMode::On)) {
                return Ok(());
            }
        }
        if state.loading {
            return Err(Reason::Loading);
        }
        let book = state.book.as_ref().ok_or(Reason::NoBook)?;
        match self {
            Self::Sibling(_) | Self::Parent if book.folder_grant_denied => {
                return Err(Reason::FolderGrantDenied);
            }
            Self::Book => return Ok(()),
            Self::PageMode(required) => {
                if book.settings.page_mode == required {
                    return Ok(());
                }
                return Err(match required {
                    PageMode::SinglePage => Reason::RequiresSinglePage,
                    PageMode::WidePage => Reason::RequiresFacingPages,
                });
            }
            Self::Sibling(direction) => {
                let exists = match direction {
                    BookDirection::Previous => book.has_previous_book,
                    BookDirection::Next => book.has_next_book,
                };
                return exists.then_some(()).ok_or(Reason::NoAdjacentBook);
            }
            Self::Parent => return book.has_parent.then_some(()).ok_or(Reason::NoParent),
            Self::Bookmark => {
                return book
                    .can_bookmark
                    .then_some(())
                    .ok_or(Reason::CannotBookmark);
            }
            _ => {}
        }

        if book.page_count == 0 {
            return Err(Reason::NoPages);
        }
        match self {
            Self::Turn(direction) => {
                let can_turn = if direction.is_forward(book.settings.read_order) {
                    book.can_turn_next
                } else {
                    book.can_turn_previous
                };
                can_turn.then_some(()).ok_or(Reason::PageBoundary)
            }
            Self::Jump if matches!(argument, Some(Argument::PageNumber(number)) if number == 0 || number > book.page_count) => {
                Err(Reason::PageOutOfRange)
            }
            Self::Loupe | Self::LoupeActive if book.strip_mode => Err(Reason::LoupeInStrip),
            Self::LoupeActive => book.loupe_active.then_some(()).ok_or(Reason::LoupeInactive),
            Self::Playlist => book.can_playlist.then_some(()).ok_or(Reason::NoLibrary),
            Self::PlaylistMark => book
                .has_playlist_marks
                .then_some(())
                .ok_or(Reason::NoPlaylistMarks),
            _ => Ok(()),
        }
    }
}

/// Fact used by a checkable command to show its current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    /// No checkmark applies.
    None,
    /// Current spread mode.
    PageMode(PageMode),
    /// Direction matches the argument supplied to the action.
    ReadOrder,
    /// Whether wide pages count as two.
    WidePage,
    /// Whether wide pages are divided.
    DividePage,
    /// Current page sort order.
    PageSort(PageSortMode),
    /// Current stretch preset.
    Stretch(Stretch),
    /// Stretch may enlarge the frame.
    StretchEnlarge,
    /// Stretch may reduce the frame.
    StretchReduce,
    /// Horizontal flip is active.
    FlipHorizontal,
    /// Vertical flip is active.
    FlipVertical,
    /// Current book is bookmarked.
    Bookmark,
    /// The current page is in the current playlist.
    PlaylistPage,
    /// Fullscreen, or the fullscreen state requested by a fixed binding.
    Fullscreen,
    /// Window is maximized.
    Maximized,
    /// Page list is visible.
    PageList,
    /// Slider is visible.
    Slider,
    /// Recent-books view is visible.
    History,
    /// File info panel is visible.
    FileInfo,
    /// Filmstrip is enabled.
    Filmstrip,
    /// Filmstrip is configured to hide.
    HideFilmstrip,
    /// Page slider is configured to hide.
    HidePageSlider,
    /// Canvas color matches the argument supplied to the action.
    Background,
    /// Magnifying glass (loupe) mode is active.
    Loupe,
    /// The current profile's effects show.
    Effects,
    /// The Effects panel is visible.
    EffectsPanel,
    /// The token inspector is open.
    TokenInspector,
    /// Continuous strip / panorama reading mode is active.
    StripMode,
    /// Strip orientation matches the argument supplied to the action.
    StripOrientation,
    /// Spread alignment is shifted (single first page).
    SpreadShift,
    /// The last page is shown alone in a facing spread.
    SingleLastPage,
    /// Slideshow playback is currently active.
    Slideshow,
}

impl Checked {
    pub(crate) fn checked(self, state: &ReaderState, argument: Option<Argument>) -> Option<bool> {
        let book = state.book.as_ref();
        let window = state.window;
        Some(match self {
            Self::None => return None,
            Self::PageMode(mode) => book?.settings.page_mode == mode,
            Self::ReadOrder => {
                let Some(Argument::ReadOrder(order)) = argument else {
                    return None;
                };
                book?.settings.read_order == order
            }
            Self::WidePage => book?.settings.wide_page,
            Self::DividePage => book?.settings.divide_page,
            Self::PageSort(sort) => book?.settings.sort_mode == sort,
            Self::Stretch(stretch) => book?.stretch == stretch,
            Self::StretchEnlarge => window?.stretch_enlarge,
            Self::StretchReduce => window?.stretch_reduce,
            Self::FlipHorizontal => book?.flipped_horizontal,
            Self::FlipVertical => book?.flipped_vertical,
            Self::Bookmark => book?.bookmarked,
            Self::PlaylistPage => book?.playlist_page,
            Self::Fullscreen => match argument {
                Some(Argument::Toggle(ToggleMode::Off)) => !window?.fullscreen,
                _ => window?.fullscreen,
            },
            Self::Maximized => window?.maximized,
            Self::PageList => window?.page_list_visible,
            Self::Slider => window?.slider_visible,
            Self::History => window?.history_visible,
            Self::FileInfo => window?.file_info_visible,
            Self::Filmstrip => window?.filmstrip_visible,
            Self::HideFilmstrip => window?.filmstrip_hidden,
            Self::HidePageSlider => window?.slider_hidden,
            Self::Background => {
                let Some(Argument::Background(color)) = argument else {
                    return None;
                };
                window?.background == Some(color)
            }
            Self::Loupe => book?.loupe_active,
            Self::Effects => window?.effects_enabled,
            Self::EffectsPanel => window?.effects_panel_visible,
            Self::TokenInspector => window?.token_inspector,
            Self::StripMode => book?.strip_mode,
            Self::StripOrientation => {
                let Some(Argument::StripOrientation(orientation)) = argument else {
                    return None;
                };
                book?.strip_orientation == orientation
            }
            Self::SpreadShift => book?.settings.single_first_page,
            Self::SingleLastPage => book?.settings.single_last_page,
            Self::Slideshow => book?.slideshow_playing,
        })
    }
}
