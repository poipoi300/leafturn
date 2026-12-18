//! The reader window. Frame preparation runs on GPUI's background executor.

use std::{
    cell::RefCell, collections::VecDeque, num::NonZeroUsize, rc::Rc, sync::Arc, time::Duration,
};

use gpui_kit::{
    AppContext as _, Bounds, ClickEvent, Context, CursorStyle, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton,
    NavigationDirection, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, px, rgba,
};
use lt_command::{Argument, CommandId, InputSettings, Invocation, ToggleMode, TurnDirection};
use lt_core::{
    atlas_budget::AtlasLimits,
    book_setting::{BookSetting, PageMode, PageSortMode, ReadOrder},
    frame::View,
    geom::{Affine, Point, Rect},
    notice::ShowMessageStyle,
    page_order::{PageListing, PageRequest},
    reading::{PageEndAction, Turn},
    spread::{FrameAnchor, FrameConfig, PageFrame, PagePlacement, PagePortion, TurnUnit},
    stretch::{
        FittedPage, StretchCycle, StretchFrame, StretchMode, StretchPolicy, StretchSelection,
    },
    view_transform::TransformPreferences,
};
use lt_input::{InputRouter, Overrides};
use lt_raster::{compose::Filter, source::SpriteSource, viewport::Layer};
use lt_settings::native::LookSettings;
use lt_theme::LengthToken;

use crate::page::{AtlasState, PageElement, PageModel, PageSettings, PageTag, SharedAtlas};

mod accessibility;
pub mod animation;
mod binding_inspector;
mod canvas;
mod canvas_bg;
mod composition;
mod compositor;
pub(crate) mod decode;
mod dock;
mod drag_actions;
mod effects;
mod file_info;
mod filmstrip;
mod gesture_hud;
mod history;
mod input;
mod look;
mod loupe;
mod output;
mod overlap_cue;
pub(crate) mod page_list;
mod page_slider;
mod palette;
mod pinch;
mod placeholder;
mod playlist_marks;
pub mod plugins;
pub mod probe;
mod quick_open;
mod scheduled;
#[cfg(any(target_os = "linux", test))]
pub mod scripts;
pub mod settings;
mod slideshow;
mod strip;
pub(crate) mod theme;
mod thumbnails;
mod token_inspector;
mod touch;
mod transforms;
mod transition;
pub mod vector;
pub mod video;
mod viewport;
mod which_key;
mod window_commands;

/// A test platform that records each window's accessibility tree and options.
#[cfg(test)]
pub(crate) use accessibility::tree::AccessKitApp;

pub use decode::{
    ArchiveProgress, DecodeCredit, DecodeFailure, DecodeJob, DecodeKey, DecodeOutput,
    DecodeUrgency, DetailHint, MOUNT_BLOCKED_NOTICE, MountPolicy, NarrowedDetail, Quality,
    ScheduledBook, SettledListing, Shown, StartPage, ThumbnailJob, ThumbnailKey, ThumbnailWork,
};
pub use thumbnails::ThumbnailSource;

pub use binding_inspector::InspectorReport;
pub use drag_actions::DragSensitivity;
pub use file_info::PageFileInfo;
pub use gesture_hud::{GestureHud, GestureHudRow};
pub use history::{HistoryHost, RecentBook, Unreachable, install_history_host};
pub use lt_theme::{BackgroundMode, CanvasColors, ThemeType};
pub use palette::{CommandHost, PaletteRow, Unavailable, install_command_host};
pub use playlist_marks::PlaylistMarks;
pub use quick_open::{
    Category as QuickOpenCategory, Collection, QuickOpenCommit, QuickOpenHost, QuickOpenItem,
    QuickOpenLibrary, QuickOpenRow, QuickOpenSelection, install_quick_open_host,
};
pub use theme::{ThemeSource, ThemeTypeChanged};
pub use which_key::WhichKeyRow;

/// A decoded opening page and its lease on the shared scheduler's budget.
pub struct OpeningPreview {
    index: usize,
    pixels: decode::PagePixels,
}

impl OpeningPreview {
    /// The requested page's ordinal in the prepared book.
    pub const fn index(&self) -> usize {
        self.index
    }
}

/// A page prepared by the background loader.
#[derive(Clone)]
pub struct LoadedPage {
    /// Physical pixel width divided by height after orientation.
    pub pixel_aspect: f64,
    /// The archive member's display name.
    pub name: String,
    /// The oriented image pyramid behind the stock atlas element.
    pub sprites: Arc<dyn SpriteSource>,
    /// How to play the page, when its first bytes show it animates and
    /// these sprites are its final pyramid.
    pub animation: Option<Arc<dyn animation::PageAnimation>>,
    /// How to play the page, when it is a video's poster.
    pub video: Option<Arc<dyn video::PageVideo>>,
    /// How to re-render the page sharply when zoomed, if it is a vector image.
    pub vector: Option<Arc<dyn vector::PageVector>>,
}

/// Initial reader settings for one book.
#[derive(Clone, Debug)]
pub struct ReaderOptions {
    /// Page mode, reading direction and per-book spread settings.
    pub book: BookSetting,
    /// Book-wide sizing policy.
    pub frames: FrameConfig,
    /// The step for ordinary next and previous keys.
    pub turn_unit: TurnUnit,
    /// Initial page stretch settings.
    pub stretch: ReaderStretch,
    /// Rotation, flip and retention preferences.
    pub transforms: TransformPreferences,
    /// The canvas behind the pages.
    pub background: BackgroundMode,
    /// The colours of the Black and White canvases, and how strongly Auto
    /// follows the page.
    pub canvas: CanvasColors,
    /// Show the loading placeholder for a page that has nothing to draw yet,
    /// after a short grace period. `Performance.IsLoadingPageVisible`.
    pub show_loading: bool,
    /// How that placeholder looks. `Notice.NowLoadingShowMessageStyle`.
    pub loading_style: ShowMessageStyle,
    /// What a turn past either end of the book does.
    pub page_end_action: PageEndAction,
    /// Sprites every window may hold in its atlas, and the pace of new
    /// uploads. The first reader of the process sets them.
    pub atlas: AtlasLimits,
    /// What keys, clicks and the wheel do: the `Command` settings and the
    /// user's keymap changes.
    pub input: InputRouter,
    /// The filmstrip's thumbnail size.
    pub film_strip: lt_settings::native::FilmStripSettings,
    /// Whether the page slider shows and how it behaves.
    pub slider: lt_settings::native::SliderSettings,
    /// Magnifying glass (loupe) and hold-to-zoom long-press configuration.
    pub loupe: lt_core::loupe::LoupeConfig,
    /// The density, and the look pack with what of its behaviour the user
    /// opted in to.
    pub look: LookSettings,
    /// Continuous strip / panorama mode settings.
    pub strip: lt_settings::native::StripSettings,
    /// Whether N-type smart scroll displays a brief visual overlap band cue.
    pub scroll_overlap_cue: bool,
    /// Slideshow playback settings.
    pub slide_show: lt_settings::native::SlideShowSettings,
    /// Which animated image containers play.
    pub image_standard: lt_settings::native::ImageStandardSettings,
}

impl Default for ReaderOptions {
    fn default() -> Self {
        Self {
            book: BookSetting::default(),
            frames: FrameConfig::default(),
            turn_unit: TurnUnit::default(),
            stretch: ReaderStretch::default(),
            transforms: TransformPreferences::default(),
            background: BackgroundMode::Themed,
            canvas: CanvasColors::default(),
            show_loading: true,
            loading_style: ShowMessageStyle::default(),
            page_end_action: PageEndAction::default(),
            atlas: AtlasLimits::DEFAULT,
            input: InputRouter::new(InputSettings::default(), &Overrides::default())
                .expect("NeeView's default shortcuts are triggers"),
            film_strip: lt_settings::native::FilmStripSettings::default(),
            slider: lt_settings::native::SliderSettings::default(),
            loupe: lt_core::loupe::LoupeConfig::default(),
            look: LookSettings::default(),
            strip: lt_settings::native::StripSettings::default(),
            scroll_overlap_cue: true,
            slide_show: lt_settings::native::SlideShowSettings::default(),
            image_standard: lt_settings::native::ImageStandardSettings::default(),
        }
    }
}

/// View sizing preferences for the reader.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReaderStretch {
    /// Initial preset and independent scales allowed during layout.
    pub policy: StretchPolicy,
    /// Presets eligible for the reader's cycle shortcut.
    pub cycle: StretchCycle,
    /// Keep the view transform fitted across page turns and resizes.
    pub tracking: bool,
    /// Apply the book's base scale after stretching.
    pub base_scale_enabled: bool,
    /// Additional margin on every side, in logical pixels.
    pub margin: f64,
}

impl Default for ReaderStretch {
    fn default() -> Self {
        Self {
            policy: StretchPolicy::default(),
            cycle: StretchCycle::default(),
            tracking: false,
            base_scale_enabled: true,
            margin: 0.0,
        }
    }
}

/// What a refit depends on besides the user's request. Tracking refits
/// whenever any of these change, and not while the user zooms.
#[derive(Clone, Copy, PartialEq)]
struct FitKey {
    canvas: Rect,
    content: Rect,
    policy: StretchPolicy,
    automatic_angle: f64,
    revision: u64,
}

/// A zoom that fits the frame, and whether the frame returns to its origin.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    scale: f64,
    at_origin: bool,
}

struct ReaderSizing {
    preferences: ReaderStretch,
    selection: StretchSelection,
    refit_requested: bool,
    /// A stretch preset was chosen: the zoom starts again from 100%.
    zoom_reset: bool,
    last_fit: Option<(FitKey, StretchFrame)>,
}

impl ReaderSizing {
    fn new(options: &ReaderOptions) -> Self {
        let preferences = options.stretch;
        Self {
            preferences,
            selection: StretchSelection::new(preferences.policy.mode),
            refit_requested: false,
            zoom_reset: false,
            last_fit: None,
        }
    }

    fn base_scale(&self, book: &BookSetting) -> f64 {
        if self.preferences.base_scale_enabled {
            book.base_scale
        } else {
            1.0
        }
    }

    fn run(&mut self, command: Invocation) -> bool {
        let mode = match command.id() {
            CommandId::ActualSize => StretchMode::ActualSize,
            CommandId::FitToWindow => StretchMode::Fit,
            CommandId::FillWindow => StretchMode::Fill,
            CommandId::FitToArea => StretchMode::MatchArea,
            CommandId::FitToHeight => StretchMode::FitHeight,
            CommandId::FitToWidth => StretchMode::FitWidth,
            id @ (CommandId::CycleStretch | CommandId::CycleStretchReverse) => {
                let Some(Argument::StretchCycle(cycle)) = command.argument() else {
                    unreachable!("cycle invocations always have a configuration");
                };
                let current = self.selection.mode();
                let next = if id == CommandId::CycleStretch {
                    cycle.next(current)
                } else {
                    cycle.previous(current)
                };
                if current == next {
                    return true;
                }
                next
            }
            CommandId::RefitView => {
                self.refit_requested = true;
                return true;
            }
            _ => return false,
        };
        let toggle = matches!(command.argument(), Some(Argument::StretchToggle(true)));
        self.selection.select(mode, toggle);
        self.zoom_reset = true;
        self.refit_requested = false;
        true
    }

    /// The zoom that fits the frame again, when one is due: on request, or
    /// when tracking sees the frame, canvas, angle or mode change. A shared
    /// zoom is never tracked.
    fn fit(
        &mut self,
        frame: StretchFrame,
        angle: f64,
        zoom: f64,
        keep_scale: bool,
        revision: u64,
    ) -> Option<Fit> {
        // A rotation is not a tracking event: only the commands that ask for
        // a refit do that.
        let key = FitKey {
            canvas: frame.canvas(),
            content: frame.content_bounds(),
            policy: frame.policy(),
            automatic_angle: frame.automatic_angle(),
            revision,
        };
        let refit = frame.refit_scale_at(angle);
        let before = self.last_fit.replace((key, frame));
        let tracking = self.preferences.tracking && !keep_scale;
        let at_origin = |scale| Fit {
            scale,
            at_origin: true,
        };
        if std::mem::take(&mut self.refit_requested) {
            return Some(at_origin(refit));
        }
        let Some((previous, before_frame)) = before else {
            return tracking.then(|| at_origin(refit));
        };
        if previous == key || !tracking {
            return None;
        }
        // A resize alone keeps the zoom's ratio to the fitted size, as
        // upstream's stored stretch scale rate does, and releases the frame
        // from its origin.
        let resized = FitKey {
            canvas: previous.canvas,
            ..key
        } == previous;
        // The old frame is fitted at today's angle, so a rotation since then
        // does not skew the ratio.
        let before_refit = before_frame.refit_scale_at(angle);
        Some(if resized && before_refit > 0.0 {
            Fit {
                scale: refit * zoom / before_refit,
                at_origin: false,
            }
        } else {
            at_origin(refit)
        })
    }
}

enum Command {
    Turn(Turn, TurnUnit),
    Jump(usize, Option<PageRequest>),
    Book(BookEdit),
    ResetPageSettings(Box<BookSetting>),
    Sort(SortCommand),
    /// The book uses the effect profile with this id. The frame stays as it
    /// is, and the book hears of the change, so it remembers the profile
    /// with its page.
    Profile(i32),
    /// The book is shown at this base scale, which a drag settled on. Like
    /// the profile, the frame stays and the book hears of the change.
    BaseScale(f64),
    StripWindow {
        demand: strip::StripDemand,
        active: usize,
        occurrence: Option<PageRequest>,
    },
    StripPosition {
        active: usize,
        revision: u64,
    },
}

/// A change to how the open book is laid out. The frame starts again at its
/// first page, as NeeView's book settings do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BookEdit {
    /// Show this many pages, or the other page mode.
    PageMode(PageMode),
    /// Step through the page modes, in command order or in reverse.
    CyclePageMode { forward: bool, wrap: bool },
    /// Read in this direction, or the other one.
    ReadOrder(Option<ReadOrder>),
    /// Count a wide page as two.
    WidePage(ToggleMode),
    /// Divide a wide page into halves.
    DividePage(ToggleMode),
    /// Shift spread pairing by toggling single-first-page (`spread.shift`).
    SpreadShift(ToggleMode),
    /// Show the last page alone.
    SingleLastPage(ToggleMode),
}

impl BookEdit {
    /// The edit a registered book command asks for.
    fn from_invocation(command: Invocation) -> Option<Self> {
        Some(match (command.id(), command.argument()) {
            (
                id @ (CommandId::TogglePageMode | CommandId::CyclePageModeReverse),
                Some(Argument::PageModeLoop(wrap)),
            ) => Self::CyclePageMode {
                forward: id == CommandId::TogglePageMode,
                wrap,
            },
            (CommandId::SetSinglePage, _) => Self::PageMode(PageMode::SinglePage),
            (CommandId::SetFacingPages, _) => Self::PageMode(PageMode::WidePage),
            (CommandId::ToggleReadOrder, _) => Self::ReadOrder(None),
            (CommandId::SetReadOrder, Some(Argument::ReadOrder(order))) => {
                Self::ReadOrder(Some(order))
            }
            (CommandId::ToggleWidePages, Some(Argument::Toggle(mode))) => Self::WidePage(mode),
            (CommandId::ToggleDividePages, Some(Argument::Toggle(mode))) => Self::DividePage(mode),
            (CommandId::ToggleSpreadShift, Some(Argument::Toggle(mode))) => Self::SpreadShift(mode),
            (CommandId::ToggleSingleLastPage, Some(Argument::Toggle(mode))) => {
                Self::SingleLastPage(mode)
            }
            _ => return None,
        })
    }

    /// Whether `book`'s current page mode allows this edit, reading the mode
    /// requirement declared on the command in `lt-command`.
    fn allowed(self, book: &BookSetting) -> bool {
        let id = match self {
            Self::CyclePageMode { .. } => CommandId::TogglePageMode,
            Self::PageMode(PageMode::SinglePage) => CommandId::SetSinglePage,
            Self::PageMode(PageMode::WidePage) => CommandId::SetFacingPages,
            Self::ReadOrder(None) => CommandId::ToggleReadOrder,
            Self::ReadOrder(Some(_)) => CommandId::SetReadOrder,
            Self::WidePage(_) => CommandId::ToggleWidePages,
            Self::DividePage(_) => CommandId::ToggleDividePages,
            Self::SpreadShift(_) => CommandId::ToggleSpreadShift,
            Self::SingleLastPage(_) => CommandId::ToggleSingleLastPage,
        };
        match id.spec().availability {
            lt_command::Availability::PageMode(required) => book.page_mode == required,
            _ => true,
        }
    }

    /// Applies the edit and says whether it changed anything.
    fn apply(self, book: &mut BookSetting) -> bool {
        if !self.allowed(book) {
            return false;
        }
        fn set<T: Copy + PartialEq>(current: &mut T, next: T) -> bool {
            std::mem::replace(current, next) != next
        }

        match self {
            Self::PageMode(mode) => set(&mut book.page_mode, mode),
            Self::CyclePageMode { forward, wrap } => {
                let mode = book.page_mode.step(forward, wrap);
                set(&mut book.page_mode, mode)
            }
            Self::ReadOrder(order) => {
                let order = order.unwrap_or(match book.read_order {
                    ReadOrder::RightToLeft => ReadOrder::LeftToRight,
                    ReadOrder::LeftToRight => ReadOrder::RightToLeft,
                });
                set(&mut book.read_order, order)
            }
            Self::WidePage(mode) => {
                let next = mode.apply(book.wide_page);
                set(&mut book.wide_page, next)
            }
            Self::DividePage(mode) => {
                let next = mode.apply(book.divide_page);
                set(&mut book.divide_page, next)
            }
            Self::SpreadShift(mode) => {
                let next = mode.apply(book.single_first_page);
                set(&mut book.single_first_page, next)
            }
            Self::SingleLastPage(mode) => {
                let next = mode.apply(book.single_last_page);
                set(&mut book.single_last_page, next)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SortCommand {
    Toggle,
    Set(PageSortMode),
}

impl SortCommand {
    fn mode(self, current: PageSortMode) -> PageSortMode {
        match self {
            Self::Toggle => current.toggle_reader_mode(),
            Self::Set(mode) => mode,
        }
    }
}

struct Navigation {
    intent: u64,
    command: Command,
    retired_animations: Vec<async_channel::Receiver<()>>,
}

impl Navigation {
    fn new(intent: u64, command: Command) -> Self {
        Self {
            intent,
            command,
            retired_animations: Vec::new(),
        }
    }
}

fn jump_anchor(
    count: NonZeroUsize,
    listing: Option<&dyn PageListing>,
    index: usize,
    occurrence: Option<PageRequest>,
) -> Option<FrameAnchor> {
    let index = if let Some(occurrence) = occurrence {
        let order = listing?.order();
        if order.owns(occurrence) {
            index
        } else {
            order.ordinal(occurrence.handle())?
        }
    } else {
        index
    };
    (index < count.get()).then(|| FrameAnchor::at(index))
}

type PageResult = Result<LoadedPage, String>;

/// Background page access for a reader, optionally with a provisional first listing.
pub trait PageLoader: Send + 'static {
    /// Loads a page at its ordinal in the current listing.
    ///
    /// # Errors
    ///
    /// Returns the error to display for this page.
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String>;

    /// Shares the current metadata and order when the loader supports page lists.
    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        None
    }

    /// Changes traversal order and returns the anchor's new ordinal.
    /// Returns None for a loader without page sorting.
    fn sort(&mut self, _mode: PageSortMode, _anchor: usize) -> Option<usize> {
        None
    }

    /// Publishes the complete listing after the initial frame. Returns the
    /// final count and where the provisional first page now appears.
    ///
    /// # Errors
    ///
    /// Returns a book-level error when the listing fails.
    fn finish_listing(&mut self) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }
}

impl<F: FnMut(usize) -> PageResult + Send + 'static> PageLoader for F {
    fn decode(&mut self, index: usize) -> PageResult {
        self(index)
    }
}

// NeeView's PageContent.DefaultSize is the initial fallback for a page
// whose decoder supplies no dimensions.
const FAILED_PAGE_SIZE: (u32, u32) = (480, 640);
/// The toolbar's height at the default density, as the tests lay it out.
#[cfg(test)]
const TOOLBAR_HEIGHT: f32 = lt_theme::Density::Comfortable.metrics().toolbar;
/// How long a notice stays up, as NeeView's `InfoMessage` shows one by default.
const NOTICE_TIME: Duration = Duration::from_secs(1);
/// The gap between a notice and the bottom of the view, in logical pixels.
const NOTICE_MARGIN: f32 = 40.0;

/// A short message over the page that clears itself.
struct Notice {
    text: SharedString,
    serial: u64,
}

#[derive(Clone)]
struct LoadedFrame {
    frame: PageFrame,
    book: BookSetting,
    anchor: usize,
    count: NonZeroUsize,
    pages: Vec<(PagePlacement, PageResult)>,
    sort_mode: Option<PageSortMode>,
    listing: Option<Arc<dyn PageListing>>,
    /// Thumbnails for that listing's occurrences, from a book that makes them.
    thumbnails: Option<Arc<dyn ThumbnailSource>>,
    intent: Option<u64>,
    /// The intent a loader without intents says it has answered.
    answers: Option<u64>,
    refinement: bool,
    /// The direction of a turn the loader could not make, which the reader
    /// answers as it answers one it refuses itself.
    edge: Option<Turn>,
    /// The loader publishes the frame it is already on again, as the answer to
    /// a command that changed nothing, and whether its pixels hold detail.
    restated: bool,
    refined: bool,
    /// The loader's count of frames begun, so equal values are one frame
    /// whatever its ordinals have since come to mean. Zero from a loader that
    /// does not count.
    epoch: u64,
    seeds: Vec<PageSeed>,
    detail_error: Option<String>,
    /// Present when this update carries virtualised pages for continuous strip mode.
    strip_window: Option<std::ops::Range<usize>>,
    /// Decoded pages for `strip_window`, indexed by book ordinal.
    strip_pages: Vec<(usize, PageResult)>,
    /// Whether this frame shows a provisional page outside the completed listing.
    provisional: bool,
    /// Whether this frame settled a provisional page onto the same physical page.
    settled_same_page: bool,
}

enum LoaderUpdate {
    /// The book opened under another title than the reader was made with.
    Title(String),
    Frame(Box<LoadedFrame>),
    Error(String),
    StripPositionRecorded(u64),
    ArchiveProgress(u64, Option<lt_format_api::MemberProgress>),
}

impl LoaderUpdate {
    fn frame(frame: LoadedFrame) -> Self {
        Self::Frame(Box::new(frame))
    }
}

#[derive(Clone)]
struct PageSeed {
    index: usize,
    tile: decode::SeedTile,
    lease: decode::PagePixels,
    tile_service: decode::DecodeService,
    detail_size: Option<(u32, u32)>,
    display_size: (f64, f64),
}

struct FrameLoader<F> {
    count: NonZeroUsize,
    options: ReaderOptions,
    decode: F,
    cache: VecDeque<(usize, PageResult)>,
    sortable: bool,
    listing: Option<Arc<dyn PageListing>>,
}

impl<F: PageLoader> FrameLoader<F> {
    fn load(&mut self, anchor: FrameAnchor) -> LoadedFrame {
        let Self {
            count,
            options,
            decode,
            cache,
            sortable,
            listing,
        } = self;
        let mut decode = |index| decode.decode(index);
        let frame =
            PageFrame::resolve_display(anchor, *count, &options.book, options.frames, |index| {
                let dimensions = match cached_page(cache, &mut decode, index) {
                    Ok(page) => {
                        let pyramid = page.sprites.pyramid();
                        let (width, height) = page
                            .sprites
                            .layout_size()
                            .unwrap_or((pyramid.width(), pyramid.height()));
                        (f64::from(width) * page.pixel_aspect, f64::from(height))
                    }
                    Err(_) => (f64::from(FAILED_PAGE_SIZE.0), f64::from(FAILED_PAGE_SIZE.1)),
                };
                Some(dimensions)
            })
            .expect("reader anchors stay in the book");
        let pages = frame
            .placements(options.book.read_order)
            .map(|placement| {
                (
                    placement,
                    cached_page(cache, &mut decode, placement.index).clone(),
                )
            })
            .collect();
        cache.retain(|(_, page)| page.is_ok());
        LoadedFrame {
            frame,
            book: options.book.clone(),
            anchor: anchor.index(),
            count: *count,
            pages,
            sort_mode: sortable.then_some(options.book.sort_mode),
            listing: listing.clone(),
            thumbnails: None,
            intent: None,
            answers: None,
            refinement: false,
            edge: None,
            restated: false,
            refined: false,
            epoch: 0,
            seeds: Vec::new(),
            detail_error: None,
            strip_window: None,
            strip_pages: Vec::new(),
            provisional: false,
            settled_same_page: false,
        }
    }

    fn load_strip(
        &mut self,
        range: std::ops::Range<usize>,
        anchor: FrameAnchor,
        last: &LoadedFrame,
    ) -> LoadedFrame {
        let len = self.count.get();
        let start = range.start.min(len);
        let end = range
            .end
            .min(len)
            .min(start.saturating_add(strip::MAX_RESIDENT_STRIP_PAGES));
        let strip_pages = (start..end)
            .map(|index| (index, self.decode.decode(index)))
            .collect();
        LoadedFrame {
            frame: last.frame,
            book: self.options.book.clone(),
            anchor: anchor.index(),
            count: self.count,
            pages: Vec::new(),
            sort_mode: self.sortable.then_some(self.options.book.sort_mode),
            listing: self.listing.clone(),
            thumbnails: None,
            intent: None,
            answers: None,
            refinement: false,
            edge: None,
            restated: false,
            refined: false,
            epoch: 0,
            seeds: Vec::new(),
            detail_error: None,
            strip_window: Some(start..end),
            strip_pages,
            provisional: false,
            settled_same_page: false,
        }
    }

    fn command(
        &mut self,
        frame: PageFrame,
        anchor: FrameAnchor,
        in_strip: bool,
        command: &Command,
    ) -> Option<FrameAnchor> {
        match *command {
            Command::Turn(turn, unit) => frame.step(turn, unit, self.count),
            Command::Jump(index, occurrence) => {
                jump_anchor(self.count, self.listing.as_deref(), index, occurrence)
            }
            Command::Book(edit) => edit
                .apply(&mut self.options.book)
                .then(|| if in_strip { anchor } else { frame.restart() }),
            Command::ResetPageSettings(ref defaults) => {
                let anchor = if in_strip { anchor } else { frame.restart() };
                let sorted = self.sort(defaults.sort_mode.reader_mode(), anchor);
                let mode = self.options.book.sort_mode;
                self.options.book.clone_from(defaults);
                self.options.book.sort_mode = mode;
                Some(sorted.unwrap_or(anchor))
            }
            Command::Profile(id) => {
                self.options.book.effect_profile_id = id;
                None
            }
            Command::BaseScale(base_scale) => {
                self.options.book.base_scale = base_scale;
                None
            }
            Command::Sort(command) => self.sort(command.mode(self.options.book.sort_mode), anchor),
            Command::StripWindow { .. } | Command::StripPosition { .. } => None,
        }
    }

    fn sort(&mut self, mode: PageSortMode, anchor: FrameAnchor) -> Option<FrameAnchor> {
        if !self.sortable || mode == self.options.book.sort_mode {
            return None;
        }
        let index = self.decode.sort(mode, anchor.index())?;
        self.options.book.sort_mode = mode;
        self.cache.clear();
        self.listing = self.decode.listing();
        Some(anchor.with_index(index))
    }
}

fn cached_page<'a>(
    cache: &'a mut VecDeque<(usize, PageResult)>,
    decode: &mut impl FnMut(usize) -> PageResult,
    index: usize,
) -> &'a PageResult {
    let slot = cache.iter().position(|(key, _)| *key == index);
    let entry = if let Some(slot) = slot {
        cache.remove(slot).expect("slot is in cache")
    } else {
        // Composition consults at most the anchor and one neighbor. Keep
        // their results so a split half or the next frame can reuse the source.
        if cache.len() == 2 {
            cache.pop_front();
        }
        (index, decode(index))
    };
    cache.push_back(entry);
    &cache.back().expect("the requested page was inserted").1
}

struct VisiblePage {
    placement: PagePlacement,
    name: String,
    model: gpui_kit::Entity<PageModel>,
    atlas: Rc<RefCell<AtlasState>>,
    lease: Option<decode::PagePixels>,
    detail_size: Option<(u32, u32)>,
    display_size: Option<(f64, f64)>,
    /// Where the last paint drew the page, if it drew it from the atlas. A
    /// page the worker compositor drew (rotated, flipped, or sampled with the
    /// nearest-neighbour filter) or that was off screen has none, and a page
    /// move has nothing of it to keep.
    drawn: Option<transition::Drawn>,
    /// Playback source when the page animates.
    animation_source: Option<Arc<dyn animation::PageAnimation>>,
    /// Running animation actor, if playing (or resting on its last frame).
    animation: Option<animation::Animation>,
    /// Vector re-render source, when the page is an SVG.
    vector_source: Option<Arc<dyn vector::PageVector>>,
    /// Longest edge of the vector raster currently installed on `model`.
    vector_edge: u32,
    /// Debounced vector render for the current target, kept on failure
    /// until the target changes so a redraw cannot retry it.
    vector_render: Option<vector::VectorRender>,
    /// Playback source when the page is a video's poster.
    video_source: Option<Arc<dyn video::PageVideo>>,
    /// The video's playback once the viewer pressed play.
    #[cfg(target_os = "linux")]
    video: Option<video::playback::VideoPlayback>,
}

#[derive(Clone, Copy)]
struct PageGeometry {
    /// Crop in oriented level-0 pixels, for tile selection and the camera.
    source: Rect,
    /// Pixel aspect used for the active layout.
    aspect: f64,
    sample_scale: (f64, f64),
}

impl PageGeometry {
    fn display(self) -> Rect {
        Rect::from_size(
            self.source.width() * self.aspect * self.sample_scale.0,
            self.source.height() * self.sample_scale.1,
        )
    }

    fn view(self, fitted: FittedPage, canvas: Rect, pixel_exact: bool) -> View {
        let mut view = self.placed(fitted, pixel_exact);
        view.viewport = view.viewport.intersect(&canvas.round_edges());
        view
    }

    /// The page's view with its viewport not yet clipped to the canvas.
    fn placed(self, fitted: FittedPage, pixel_exact: bool) -> View {
        let mut destination = fitted.destination;
        if pixel_exact {
            // Round the origin once with a translation-invariant tie break,
            // so two whole-pixel pages sharing an edge still touch.
            let x = (destination.min.x + 0.5).floor();
            let y = (destination.min.y + 0.5).floor();
            destination = Rect::new(x, y, x + self.source.width(), y + self.source.height());
        }
        View {
            source_to_device: Affine::translate(-self.source.min.x, -self.source.min.y)
                .then(Affine::scale(
                    fitted.scale * self.aspect * self.sample_scale.0,
                    fitted.scale * self.sample_scale.1,
                ))
                .then(Affine::translate(destination.min.x, destination.min.y)),
            viewport: destination.round_edges(),
        }
    }
}

impl VisiblePage {
    fn geometry(
        &self,
        config: FrameConfig,
        native_pixels: bool,
        cx: &gpui_kit::App,
    ) -> PageGeometry {
        self.geometry_for_portion(self.placement.portion, config, native_pixels, cx)
    }

    fn geometry_for_portion(
        &self,
        portion: PagePortion,
        config: FrameConfig,
        native_pixels: bool,
        cx: &gpui_kit::App,
    ) -> PageGeometry {
        let model = self.model.read(cx);
        let source_sprites = model.source();
        let pyramid = source_sprites.pyramid();
        let sample = (pyramid.width(), pyramid.height());
        let detail = self
            .detail_size
            .or_else(|| source_sprites.layout_size())
            .unwrap_or(sample);
        let sample_scale = (
            f64::from(detail.0) / f64::from(sample.0),
            f64::from(detail.1) / f64::from(sample.1),
        );
        let mut source = portion.source_rect(detail.0, detail.1, config);
        let aspect = if native_pixels {
            source = source.round_edges();
            if source.width() == 0.0 {
                // A divided crop smaller than half a source pixel still
                // contains its outermost column.
                match portion {
                    PagePortion::Left => source.max.x += 1.0,
                    PagePortion::Right => source.min.x -= 1.0,
                    PagePortion::Whole => unreachable!("a whole page has pixels"),
                }
            }
            1.0
        } else if let Some((width, height)) = self.display_size {
            width * f64::from(detail.1) / (height * f64::from(detail.0))
        } else {
            model.settings().pixel_aspect
        };
        let source = Rect::new(
            source.min.x / sample_scale.0,
            source.min.y / sample_scale.1,
            source.max.x / sample_scale.0,
            source.max.y / sample_scale.1,
        );
        PageGeometry {
            source,
            aspect,
            sample_scale,
        }
    }
}

/// A focusable single-book reading window.
pub struct ReaderView {
    title: String,
    appearance: theme::Appearance,
    focus: FocusHandle,
    sort_focus: FocusHandle,
    page_list: page_list::PageList,
    /// The recent-books panel, closed until `panel.history.toggle` opens it.
    history: history::HistoryPanel,
    /// The book's effect profile, and the Effects panel, closed until
    /// `panel.effects.toggle` opens it.
    effects: effects::Effects,
    /// The file info and colour diagnostics panel.
    file_info: file_info::FileInfoPanel,
    page_slider: page_slider::PageSlider,
    filmstrip: filmstrip::Filmstrip,
    /// The filmstrip's cells for the frame being drawn.
    filmstrip_layout: Option<filmstrip::Layout>,
    /// Thumbnails the filmstrip and the slider's preview share.
    thumbnails: thumbnails::Thumbnails,
    sort_mode: Option<PageSortMode>,
    commands: async_channel::Sender<Navigation>,
    intent: u64,
    completed_intent: u64,
    /// Strip positions within an unchanged demand are answered without a frame.
    strip_position_revision: u64,
    pending_strip_position: Option<u64>,
    loading: bool,
    provisional: bool,
    show_loading: bool,
    loading_style: ShowMessageStyle,
    /// Packed input consumed by the current foreground solid seek.
    archive_progress: Option<u8>,
    /// Whether the loading placeholder is on screen.
    placeholder_shown: bool,
    /// Counts the placeholder's appearances, so each fades in on its own.
    placeholder_serial: u64,
    /// Shows the placeholder when its grace period is up. Dropping it cancels
    /// the wait, so it exists only while a page has nothing to show.
    grace: Option<Task<()>>,
    page_end_action: PageEndAction,
    #[cfg(any(target_os = "linux", test))]
    scripts: scripts::ScriptCoordinator,
    notice: Option<Notice>,
    notice_serial: u64,
    /// Clears the notice when its time is up. Dropping it cancels the clear.
    notice_timer: Option<Task<()>>,
    scheduled: bool,
    /// Reopens the mounts the book reads from, when the user retries.
    mount_retry: Option<decode::MountRetry>,
    fallback: Option<LoadedFrame>,
    detailed: bool,
    frames: FrameConfig,
    turn_unit: TurnUnit,
    sizing: ReaderSizing,
    transforms: transforms::Transforms,
    /// The still frame as last laid out, for a save request.
    output: Option<output::Frame>,
    visible: Vec<Option<VisiblePage>>,
    /// The frame a page move is moving out, until the move ends. With
    /// `visible`, the second of PLAN §5.4's two scene snapshots.
    outgoing: Option<transition::Outgoing>,
    /// The cross-fade the visible frame is still part of.
    fade: Option<transition::Fade>,
    status: Option<String>,
    /// Which unsigned plugins run in this program (RFC 176), shown for as
    /// long as they do.
    plugin_banner: Option<gpui_kit::SharedString>,
    progress: String,
    viewport_name: Option<String>,
    /// The polite announcements of completed page changes.
    announcer: accessibility::Announcer,
    /// The keyboard came to the page from elsewhere and has not read with it
    /// since, so the page shows its focus ring.
    page_ring: bool,
    /// `F6` past the last open region, or `Shift+F6` past the first, leaves
    /// the reader for the panels around it instead of wrapping.
    hands_off_f6: bool,
    dock_hosted: bool,
    frame_revision: u64,
    /// The frame the loader last published, even when its pixels failed to
    /// load or were replaced by a fallback, and the book's page count.
    frame: Option<(PageFrame, NonZeroUsize)>,
    /// Whether any page of that frame loaded. A failed frame keeps the
    /// previous frame's pixels on screen as a fallback, which are not its.
    frame_drawable: bool,
    /// The process-wide atlas budget this reader's pages draw from.
    atlas_budget: SharedAtlas,
    /// When this reader was created, for the first-preview clock.
    created: std::time::Instant,
    /// Whether new page atlases record per-frame reports for a probe.
    recording: bool,
    /// Reports of pages that left the screen since the last drain.
    retired: crate::page::AtlasReport,
    /// Inputs and frame attachments since the last drain, while recording.
    log: probe::FrameLog,
    /// Applies setting, shortcut and effect edits from the shared settings
    /// model.
    settings: Option<[gpui_kit::Subscription; 3]>,
    settings_focus: FocusHandle,
    /// The video transport bar's play button, seek bar and mute button.
    #[cfg(target_os = "linux")]
    video_focus: [FocusHandle; 3],
    /// What keys, clicks and the wheel mean.
    input: InputRouter,
    /// The device-pixel fraction remaining from this pointer drag.
    drag_pan_remainder: Point,
    /// The drag action that moves, zooms, rotates or flips the page.
    drag_actions: drag_actions::DragActions,
    /// The trackpad pinch that is zooming the page.
    pinch: pinch::PinchState,
    /// Text fields in this window. While one has focus, no viewer binding runs.
    text_inputs: Vec<FocusHandle>,
    /// The command palette, closed until `app.palette` opens it.
    palette: palette::Palette,
    /// Quick-open, closed until `app.quick-open` opens it.
    quick_open: quick_open::QuickOpen,
    /// The binding inspector, closed until `app.binding-inspector` opens it.
    binding_inspector: binding_inspector::Inspector,
    /// What can follow the chords of a key sequence pressed so far.
    which_key: which_key::WhichKey,
    /// What the gesture being drawn would do, once it has a stroke.
    gesture_hud: Option<lt_input::GestureHudState>,
    /// The Escape that cancelled a gesture may still repeat, and until it comes
    /// up or another key goes down its repeats belong to nobody.
    escape_spent: bool,
    /// Whether GPUI is dispatching the mouse pair it synthesizes for a tap.
    touch_press: bool,
    /// Hold-to-zoom deadline for the contact captured on the page.
    touch_hold_timer: Option<Task<()>>,
    /// How the platform window maximizes.
    chrome: Box<dyn window_commands::Chrome>,
    /// What had the keyboard before `window.focus.reader` took it.
    focus_return: window_commands::FocusReturn,
    /// `window.maximize` was run from fullscreen and waits for it to end.
    maximize_after_fullscreen: bool,
    /// Magnifying glass (loupe) mode controller and hold-to-zoom timer.
    loupe: loupe::LoupeController,
    /// The live token inspector, closed until `app.token-inspector` opens it.
    inspector: token_inspector::TokenInspector,
    /// The `Look` settings and the look pack they name.
    look: look::LookState,
    /// Continuous strip / panorama reading controller.
    strip: strip::StripController,
    /// Visual overlap cue shown briefly after N-type smart-scroll steps.
    overlap_cue: overlap_cue::OverlapCueState,
    /// Slideshow playback state machine and timer controller.
    slideshow: slideshow::SlideshowController,
    /// Whether a user `spread.shift` toggle is awaiting emission on apply.
    spread_shift_dirty: bool,
    /// Which animated image containers may play.
    image_standard: lt_settings::native::ImageStandardSettings,
    /// Maximum playback allocation shared by eligible pages in this frame.
    animation_allowance: u64,
}

impl ReaderView {
    fn page_geometry(
        &self,
        page: &VisiblePage,
        native_pixels: bool,
        cx: &gpui_kit::App,
    ) -> PageGeometry {
        if self.strip.enabled {
            page.geometry_for_portion(PagePortion::Whole, self.frames, native_pixels, cx)
        } else {
            page.geometry(self.frames, native_pixels, cx)
        }
    }

    /// Opens a book with the default reading settings.
    pub fn new<F>(
        title: String,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: FnMut(usize) -> Result<LoadedPage, String> + Send + 'static,
    {
        Self::with_options(title, ReaderOptions::default(), open, window, cx)
    }

    /// Opens a book and installs its loader. Both callbacks run off the
    /// foreground thread, and at most one page is decoded at a time.
    pub fn with_options<F>(
        title: String,
        options: ReaderOptions,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: FnMut(usize) -> Result<LoadedPage, String> + Send + 'static,
    {
        Self::with_loader(title, options, open, window, cx)
    }

    /// Opens a reader with a loader that can publish a completed listing.
    pub fn with_loader<F>(
        title: String,
        options: ReaderOptions,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: PageLoader,
    {
        Self::with_runner(
            title,
            options.clone(),
            window,
            cx,
            move |input, completed| async move {
                let (count, mut decode) = match open() {
                    Ok(opened) => opened,
                    Err(error) => {
                        let _ = completed.send(LoaderUpdate::Error(error)).await;
                        return;
                    }
                };
                let mut options = options;
                options.book.sort_mode = options.book.sort_mode.reader_mode();
                let sortable = decode.sort(options.book.sort_mode, 0).is_some();
                let listing = decode.listing();
                let mut loader = FrameLoader {
                    count,
                    decode,
                    options,
                    cache: VecDeque::new(),
                    sortable,
                    listing,
                };
                let mut anchor = FrameAnchor::at(0);
                let preview = loader.load(anchor);
                let mut frame = preview.frame;
                let mut last = preview.clone();
                if completed.send(LoaderUpdate::frame(preview)).await.is_err() {
                    return;
                }
                match loader.decode.finish_listing() {
                    Ok(Some((count, index))) => {
                        loader.count = count;
                        loader.cache.clear();
                        loader.listing = loader.decode.listing();
                        anchor = FrameAnchor::at(index);
                        let loaded = loader.load(anchor);
                        frame = loaded.frame;
                        last = loaded.clone();
                        if completed.send(LoaderUpdate::frame(loaded)).await.is_err() {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        loader.cache.clear();
                        if completed.send(LoaderUpdate::Error(error)).await.is_err() {
                            return;
                        }
                    }
                }
                let mut in_strip = false;
                loop {
                    let Ok(command) = input.recv().await else {
                        return;
                    };
                    let mut batch = vec![command];
                    while let Ok(command) = input.try_recv() {
                        batch.push(command);
                    }
                    // The reader shows only where the batch ends, so a frame
                    // is loaded only when a turn or a layout change needs
                    // the one before it, and at the end. A burst of jumps
                    // decodes only where it lands.
                    let mut moved = false;
                    let mut edge = None;
                    let mut answers = None;
                    let mut strip_window = None;
                    let mut strip_position = None;
                    for Navigation {
                        intent, command, ..
                    } in batch
                    {
                        if let Command::StripPosition { active, revision } = command {
                            if in_strip {
                                anchor = FrameAnchor::at(active.min(loader.count.get() - 1));
                            }
                            strip_position = Some(revision);
                            continue;
                        }
                        if let Command::Profile(_) | Command::BaseScale(_) = command {
                            // A setting the reader already shows: no frame
                            // answers it.
                            loader.command(frame, anchor, in_strip, &command);
                            continue;
                        }
                        answers = Some(intent);
                        if let Command::StripWindow {
                            demand,
                            active,
                            occurrence,
                        } = command
                        {
                            if let Some(order) = loader.listing.as_deref().map(PageListing::order)
                                && let Some(request) = occurrence
                                && !order.owns(request)
                            {
                                anchor = FrameAnchor::at(
                                    order.ordinal(request.handle()).unwrap_or(anchor.index()),
                                );
                                strip_window = None;
                                in_strip = false;
                                moved = true;
                            } else {
                                strip_window = Some(demand.range());
                                in_strip = true;
                                anchor = FrameAnchor::at(active.min(loader.count.get() - 1));
                            }
                            continue;
                        }
                        strip_window = None;
                        let was_strip = std::mem::take(&mut in_strip);
                        // Every step uses the result of the previous command. This
                        // matters when a shift or a direction change regroups a spread.
                        if moved
                            && matches!(
                                command,
                                Command::Turn(..)
                                    | Command::Book(_)
                                    | Command::ResetPageSettings(_)
                            )
                        {
                            last = loader.load(anchor);
                            frame = last.frame;
                            moved = false;
                        }
                        match (loader.command(frame, anchor, was_strip, &command), &command) {
                            (Some(next), _) => {
                                anchor = next;
                                moved = true;
                                edge = None;
                            }
                            (None, Command::Turn(turn, _)) => edge = Some(*turn),
                            (None, _) => moved |= was_strip,
                        }
                    }
                    if let Some(revision) = strip_position
                        && completed
                            .send(LoaderUpdate::StripPositionRecorded(revision))
                            .await
                            .is_err()
                    {
                        return;
                    }
                    let Some(answers) = answers else {
                        continue;
                    };
                    // Nothing moved since the last frame: that frame answers,
                    // with the pages it already decoded.
                    let mut loaded = if let Some(range) = strip_window {
                        loader.load_strip(range, anchor, &last)
                    } else if moved {
                        loader.load(anchor)
                    } else {
                        last.clone()
                    };
                    loaded.edge = edge;
                    loaded.answers = Some(answers);
                    if loaded.strip_window.is_none() {
                        frame = loaded.frame;
                        last = loaded.clone();
                    }
                    if completed.send(LoaderUpdate::frame(loaded)).await.is_err() {
                        return;
                    }
                }
            },
        )
    }

    /// Opens a book using the process-wide still-image coordinator.
    pub fn with_scheduled_loader<F: ScheduledBook>(
        title: String,
        options: ReaderOptions,
        limits: lt_sched::still::Limits,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_scheduled_preview_loader(
            title,
            options,
            limits,
            move || open().map(|(count, book)| (count, book, None)),
            window,
            cx,
        )
    }

    /// Opens a scheduled book, reusing its checked preview when supplied.
    pub fn with_scheduled_preview_loader<F: ScheduledBook>(
        title: String,
        options: ReaderOptions,
        limits: lt_sched::still::Limits,
        open: impl FnOnce() -> Result<(NonZeroUsize, F, Option<OpeningPreview>), String>
        + Send
        + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let client = decode::DecodeService::shared(cx, limits).client();
        let retry = client.retry();
        let mut view = Self::with_runner(
            title,
            options.clone(),
            window,
            cx,
            move |commands, completed| async move {
                match open() {
                    Ok((count, book, preview)) => {
                        if let Some(title) = book.title()
                            && completed.send(LoaderUpdate::Title(title)).await.is_err()
                        {
                            return;
                        }
                        scheduled::run(count, options, book, preview, client, commands, completed)
                            .await
                    }
                    Err(error) => {
                        let _ = completed.send(LoaderUpdate::Error(error)).await;
                    }
                }
            },
        );
        view.scheduled = true;
        view.mount_retry = Some(retry);
        view.animation_allowance = limits.scratch;
        view
    }

    /// Checks the opening page with the usual preview scheduler before a
    /// window gives up its current book. The caller supplies the book's
    /// initial settings again when mounting the checked book.
    pub fn check_opening_preview<F: ScheduledBook>(
        count: NonZeroUsize,
        options: ReaderOptions,
        mut book: F,
        limits: lt_sched::still::Limits,
        cx: &mut gpui_kit::App,
    ) -> Task<Result<(F, OpeningPreview), String>> {
        let client = decode::DecodeService::shared(cx, limits).client();
        cx.background_spawn(async move {
            let preview =
                scheduled::check_opening_preview(count, options, &mut book, &client).await?;
            Ok((book, preview))
        })
    }

    /// Starts the shared still-image decode service under `limits` and
    /// `policy`, unless a window already has. Windows that open later share it.
    pub fn start_decode_service(
        cx: &mut gpui_kit::App,
        limits: lt_sched::still::Limits,
        policy: MountPolicy,
    ) {
        decode::DecodeService::start(cx, limits, policy);
    }

    /// Retries the mounts this reader's book reads from: one that stopped
    /// answering and was quarantined takes work again, so a book opened anew
    /// reads through it. A mount that is still stuck keeps refusing its demand.
    pub fn retry_blocked_mounts(&self) {
        if let Some(retry) = &self.mount_retry {
            retry.request();
        }
    }

    fn with_runner<F: std::future::Future<Output = ()> + Send + 'static>(
        title: String,
        options: ReaderOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(async_channel::Receiver<Navigation>, async_channel::Sender<LoaderUpdate>) -> F,
    ) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        focus.focus(window, cx);
        // A pointer that puts the keyboard on the page draws no ring.
        cx.on_focus(&focus, window, |view: &mut Self, window, cx| {
            view.page_ring = window.last_input_was_keyboard();
            cx.notify();
        })
        .detach();
        window.set_window_title(&title);
        let frames = options.frames;
        let turn_unit = options.turn_unit;
        let sizing = ReaderSizing::new(&options);
        let transforms = transforms::Transforms::new(&options);
        let (commands, input) = async_channel::unbounded();
        let (completed, updates) = async_channel::bounded(1);
        cx.background_spawn(run(input, completed)).detach();
        cx.observe_window_appearance(window, |view: &mut Self, window, cx| {
            view.appearance.follow_os(window.appearance(), cx);
        })
        .detach();
        // A button released while another window had focus never reaches this
        // one, so losing focus forgets every button.
        cx.observe_window_activation(window, |view: &mut Self, window, cx| {
            if !window.is_window_active() {
                // Kit delivers Blur on redraw, which may come after reactivation.
                if view.palette_open() {
                    composition::cancel(view.palette.field(), window, cx);
                }
                view.input.reset();
                view.pinch.reset();
                view.flush_drag_events(window, cx);
                view.drag_pan_remainder = Point::default();
                view.loupe.cancel_hold();
                if view.loupe.is_hold() {
                    view.exit_loupe(window, cx);
                }
                view.forget_inspector_input();
                view.sync_which_key(window, cx);
                view.escape_spent = false;
                view.touch_press = false;
                view.touch_hold_timer = None;
                view.sync_gesture_hud(window, cx);
                view.end_drag(window, cx);
            }
        })
        .detach();
        let mut appearance = theme::Appearance::new(window, cx);
        appearance.background = options.background;
        appearance.colors = options.canvas;
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(update) = updates.recv().await {
                if view
                    .update_in(cx, |view, window, cx| match update {
                        LoaderUpdate::Title(title) => view.retitle(title, window, cx),
                        LoaderUpdate::Frame(frame) => view.apply(Ok(*frame), window, cx),
                        LoaderUpdate::Error(error) => view.apply(Err(error), window, cx),
                        LoaderUpdate::ArchiveProgress(intent, Some(sample)) => {
                            view.report_archive_progress(intent, sample, cx);
                        }
                        LoaderUpdate::ArchiveProgress(intent, None) => {
                            view.finish_archive_progress(intent, cx);
                        }
                        LoaderUpdate::StripPositionRecorded(revision) => {
                            if view.pending_strip_position == Some(revision) {
                                view.pending_strip_position = None;
                                if view.settled() && !view.page_slider.dragging() {
                                    view.announcer.settle();
                                    cx.notify();
                                }
                            }
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = view.update_in(cx, |view, window, cx| {
                // A stopped loader cannot record positions still in its queue.
                view.commands.close();
                #[cfg(any(target_os = "linux", test))]
                view.detach_scripts();
                view.pending_strip_position = None;
                view.stop_slideshow_for_close();
                view.restate_palette(window, cx);
                cx.notify();
            });
        })
        .detach();
        let mut view = Self {
            title,
            appearance,
            focus,
            sort_focus: cx.focus_handle().tab_stop(true),
            page_list: page_list::PageList::new(cx),
            history: history::HistoryPanel::new(cx),
            effects: effects::Effects::new(options.book.effect_profile_id, cx),
            file_info: file_info::FileInfoPanel::new(cx),
            page_slider: page_slider::PageSlider::new(options.slider, cx),
            filmstrip: filmstrip::Filmstrip::new(options.film_strip.image_width, cx),
            filmstrip_layout: None,
            thumbnails: thumbnails::Thumbnails::new(),
            commands,
            sort_mode: None,
            intent: 0,
            completed_intent: 0,
            strip_position_revision: 0,
            pending_strip_position: None,
            loading: false,
            provisional: false,
            show_loading: options.show_loading,
            loading_style: options.loading_style,
            archive_progress: None,
            placeholder_shown: false,
            placeholder_serial: 0,
            grace: None,
            page_end_action: options.page_end_action,
            #[cfg(any(target_os = "linux", test))]
            scripts: scripts::ScriptCoordinator::default(),
            notice: None,
            notice_serial: 0,
            notice_timer: None,
            scheduled: false,
            mount_retry: None,
            fallback: None,
            detailed: false,
            frames,
            turn_unit,
            sizing,
            transforms,
            output: None,
            visible: Vec::new(),
            outgoing: None,
            fade: None,
            status: None,
            plugin_banner: None,
            progress: String::new(),
            viewport_name: None,
            announcer: accessibility::Announcer::default(),
            page_ring: false,
            hands_off_f6: false,
            dock_hosted: false,
            frame_revision: 0,
            frame: None,
            frame_drawable: true,
            atlas_budget: SharedAtlas::shared(cx, options.atlas),
            created: std::time::Instant::now(),
            recording: false,
            retired: crate::page::AtlasReport::default(),
            log: probe::FrameLog::default(),
            settings: None,
            settings_focus: cx.focus_handle().tab_stop(true),
            #[cfg(target_os = "linux")]
            video_focus: [
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ],
            input: options.input.clone(),
            drag_pan_remainder: Point::default(),
            drag_actions: drag_actions::DragActions::default(),
            pinch: pinch::PinchState::default(),
            text_inputs: Vec::new(),
            palette: palette::Palette::new(),
            quick_open: quick_open::QuickOpen::new(),
            binding_inspector: binding_inspector::Inspector::new(),
            which_key: which_key::WhichKey::default(),
            gesture_hud: None,
            escape_spent: false,
            touch_press: false,
            touch_hold_timer: None,
            chrome: Box::new(window_commands::NativeChrome),
            focus_return: None,
            maximize_after_fullscreen: false,
            loupe: loupe::LoupeController::new(options.loupe),
            inspector: token_inspector::TokenInspector::new(cx),
            look: look::LookState::default(),
            strip: strip::StripController::new(options.strip),
            overlap_cue: overlap_cue::OverlapCueState::new(options.scroll_overlap_cue),
            slideshow: slideshow::SlideshowController::new(options.slide_show),
            spread_shift_dirty: false,
            image_standard: options.image_standard,
            animation_allowance: lt_sched::still::Limits::default().scratch,
        };
        // A look pack's keymap goes beneath the user's own changes.
        let saved = settings::SettingsModel::global(cx);
        view.look.user_shortcuts = look::startup_overrides(
            options.input.keymap(),
            saved.as_ref().map(|model| model.read(cx).shortcuts()),
        );
        view.set_look(&options.look, window, cx);
        if let Some(model) = settings::SettingsModel::global(cx) {
            view.follow_settings(&model, window, cx);
        }
        // Until the first frame the reader has nothing to draw.
        view.sync_placeholder(cx);
        view
    }

    /// Applies every later edit of `model` to this reader.
    fn follow_settings(
        &mut self,
        model: &gpui_kit::Entity<settings::SettingsModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keymap = cx.subscribe_in(
            model,
            window,
            |view, model, settings::KeymapEdited, window, cx| {
                view.look.user_shortcuts = model.read(cx).shortcuts().overrides().clone();
                view.apply_shortcuts(window, cx);
                // A sequence waiting under the old keymap is forgotten.
                view.sync_which_key(window, cx);
                // The palette and the inspector state the shortcuts as they are now.
                view.restate_palette(window, cx);
                view.restate_inspector(cx);
                cx.notify();
            },
        );
        let edits = cx.subscribe_in(
            model,
            window,
            |view, model, settings::SettingEdited(setting), window, cx| {
                let settings = model.read(cx).settings();
                // Book defaults and opening policies apply when a book opens.
                match setting.table() {
                    "Theme" => {
                        let theme = settings.theme;
                        view.appearance.apply_theme_type(theme, window, cx);
                    }
                    "Background" => {
                        view.appearance.background = settings.background;
                        view.appearance.colors = settings.canvas.clone();
                        view.follow_canvas_page(cx);
                        cx.notify();
                    }
                    "Look" => {
                        let look = settings.look.clone();
                        view.set_look(&look, window, cx);
                    }
                    "View" => {
                        let preferences = settings.view_transforms;
                        let show_overlap_cue = settings.scroll_overlap_cue;
                        view.set_transform_preferences(preferences, cx);
                        view.set_overlap_cue_enabled(show_overlap_cue, cx);
                    }
                    "Book" => {
                        let strip = settings.strip;
                        view.apply_strip_settings(setting.path, strip, window, cx);
                    }
                    "SlideShow" => {
                        let slide_show = settings.slide_show;
                        view.apply_slideshow_settings(slide_show, window, cx);
                    }
                    "Performance" | "Notice" => {
                        view.set_placeholder(
                            settings.loading_page_visible,
                            settings.loading_style,
                            cx,
                        );
                    }
                    "FilmStrip" => {
                        view.filmstrip
                            .set_image_width(settings.film_strip.image_width);
                        cx.notify();
                    }
                    "Slider" => view.apply_slider_settings(settings.slider, window, cx),
                    "Loupe" | "Mouse" => view.set_loupe_config(settings.loupe_config(), window, cx),
                    "Image.Standard" => {
                        view.image_standard = settings.image_standard;
                        view.stop_disallowed_animations(window, cx);
                        cx.notify();
                    }
                    _ => {}
                }
            },
        );
        let effects = cx.subscribe_in(
            model,
            window,
            |view, model, settings::EffectsEdited, _, cx| {
                let profiles = model.read(cx).settings().effect_profiles.clone();
                view.follow_effects(profiles);
                cx.notify();
            },
        );
        // The book's profile is resolved against the profiles as they are.
        let profiles = model.read(cx).settings().effect_profiles.clone();
        self.follow_effects(profiles);
        self.settings = Some([edits, keymap, effects]);
    }

    /// Rebuilds the keymap from the user's shortcut changes, keeping the
    /// other input settings and the buttons held. The changes name the
    /// preset they are from, which becomes the reader's.
    fn use_shortcuts(
        &mut self,
        overrides: &Overrides,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = InputSettings {
            preset: overrides.base,
            ..*self.input.settings()
        };
        self.input
            .reconfigure(settings, overrides)
            .expect("the settings model holds shortcuts that build a keymap");
        self.flush_drag_events(window, cx);
        self.sync_gesture_hud(window, cx);
    }

    /// Opens the settings window, or brings it forward, for `app.settings`.
    pub fn dispatch_settings(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command.id() != CommandId::OpenSettings {
            return false;
        }
        if self.settings.is_none() {
            // A host without settings still gets a window for this session.
            let model = settings::SettingsModel::global(cx).unwrap_or_else(|| {
                settings::SettingsModel::install(
                    lt_settings::native::NativeSettings::default(),
                    None,
                    cx,
                )
            });
            self.follow_settings(&model, window, cx);
        }
        let reader = cx.entity();
        // The window reads this reader's theme, so it opens after this update.
        cx.defer(move |cx| {
            if let Err(error) = settings::SettingsWindow::open(&reader, cx) {
                eprintln!("Could not open the settings window — {error}");
            }
        });
        true
    }

    /// Starts recording a report for every painted frame of every visible
    /// page, for measurement probes; drain it with [`Self::take_atlas_report`].
    pub fn record_atlas(&mut self) {
        self.recording = true;
        self.record_strip_atlas();
        for page in self.visible.iter().flatten() {
            page.atlas.borrow_mut().record();
        }
    }

    /// When this reader was created: the clock of its first frame.
    #[must_use]
    pub const fn created(&self) -> std::time::Instant {
        self.created
    }

    /// Takes the inputs, attachments and superseded frames recorded since
    /// the last call. Nothing is recorded before [`Self::record_atlas`].
    pub fn take_frame_log(&mut self) -> probe::FrameLog {
        std::mem::take(&mut self.log)
    }

    /// Takes what the visible, leaving and departed pages recorded since the
    /// last call.
    pub fn take_atlas_report(&mut self) -> crate::page::AtlasReport {
        let mut report = std::mem::take(&mut self.retired);
        let leaving = self.outgoing.iter().flat_map(|outgoing| &outgoing.pages);
        for page in self.visible.iter().flatten().chain(leaving) {
            report.merge(page.atlas.borrow_mut().take_report());
        }
        self.drain_strip_atlas(&mut report);
        report
    }

    /// The window's panels, for the registry's checked and availability
    /// queries.
    #[must_use]
    pub fn window_state(&self) -> lt_command::WindowState {
        lt_command::WindowState {
            page_list_visible: self.page_list.open,
            history_visible: self.history.open,
            file_info_visible: self.file_info.open,
            slider_visible: self.page_slider.visible,
            slider_hidden: self.page_slider.config.is_hide_page_slider,
            filmstrip_visible: self.filmstrip.visible,
            filmstrip_hidden: self.filmstrip.auto_hide,
            effects_enabled: self.effects.enabled(),
            effects_panel_visible: self.effects.open,
            stretch_enlarge: self.sizing.preferences.policy.allow_up,
            stretch_reduce: self.sizing.preferences.policy.allow_down,
            token_inspector: self.inspector.is_open(),
            ..lt_command::WindowState::default()
        }
    }

    /// What the reader tells its user instead of a page: why the book did not
    /// open, or what is wrong with a page it shows.
    #[must_use]
    pub fn status_message(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Keeps `text` on screen above the pages, as RFC 176 asks while an
    /// unsigned plugin runs; `None` takes it away.
    pub fn set_plugin_banner(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        self.plugin_banner = text.map(Into::into);
        cx.notify();
    }

    /// The plugin banner on screen, if any.
    #[must_use]
    pub fn plugin_banner(&self) -> Option<&str> {
        self.plugin_banner.as_deref()
    }

    /// Select a built-in theme or watch and validate a theme file.
    pub fn select_theme(
        &mut self,
        source: ThemeSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance.set_source(source, window, cx);
    }

    /// The theme a replacement reader needs to look the same.
    #[must_use]
    pub fn theme_source(&self) -> ThemeSource {
        self.appearance.source()
    }

    /// The watched theme file the toggle offers, whichever theme is active.
    #[must_use]
    pub fn theme_file(&self) -> Option<&std::path::Path> {
        self.appearance.file()
    }

    /// Offers a theme file in the toggle without leaving the current theme.
    pub fn attach_theme_file(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.appearance.attach_file(path, cx);
    }

    /// Dispatch a registered command that selects the canvas.
    pub fn dispatch_background(&mut self, command: Invocation, cx: &mut Context<Self>) -> bool {
        let handled = self.appearance.run_background_command(command);
        if handled {
            self.follow_canvas_page(cx);
            let background = self.appearance.background;
            settings::remember(
                "Background.BackgroundType",
                |settings| settings.background = background,
                cx,
            );
            cx.notify();
        }
        handled
    }

    /// Dispatch a registered command that controls the reader's page sizing.
    pub fn dispatch_stretch(&mut self, command: Invocation, cx: &mut Context<Self>) -> bool {
        if let (
            id @ (CommandId::ToggleStretchEnlarge | CommandId::ToggleStretchReduce),
            Some(Argument::Toggle(toggle)),
        ) = (command.id(), command.argument())
        {
            if self.loading {
                return false;
            }
            let policy = &mut self.sizing.preferences.policy;
            let allowed = if id == CommandId::ToggleStretchEnlarge {
                &mut policy.allow_up
            } else {
                &mut policy.allow_down
            };
            let next = toggle.apply(*allowed);
            if next != *allowed {
                *allowed = next;
                self.sizing.refit_requested = false;
                self.transforms.manual.set_scale(1.0);
                self.transforms.glide.cancel();
                self.transforms.pan_zoom.reanchor();
            }
            cx.notify();
            return true;
        }
        if (self.visible.is_empty() && (!self.strip.enabled || self.frame.is_none()))
            || !self.sizing.run(command)
        {
            return false;
        }
        if std::mem::take(&mut self.sizing.zoom_reset) {
            self.transforms.manual.set_scale(1.0);
            self.transforms.glide.cancel();
            self.transforms.pan_zoom.reanchor();
        }
        cx.notify();
        true
    }

    /// Queues a one-based jump in the reader's ordered book.
    pub fn dispatch_jump(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.queue_jump(command, None, window, cx)
    }

    fn queue_jump(
        &mut self,
        command: Invocation,
        occurrence: Option<PageRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (CommandId::JumpPage, Some(Argument::PageNumber(number))) =
            (command.id(), command.argument())
        else {
            return false;
        };
        self.pause_slideshow_on_interaction(window, cx);
        number.checked_sub(1).is_some_and(|index| {
            if self.strip.enabled && !self.strip.navigation_pending && !self.provisional {
                let Some((_, count)) = self.frame else {
                    return false;
                };
                let Some(anchor) =
                    jump_anchor(count, self.page_list.listing.as_deref(), index, occurrence)
                else {
                    return false;
                };
                self.strip_jump_to(anchor.index(), window, cx);
                true
            } else {
                self.queue_navigation(Command::Jump(index, occurrence), window, cx)
            }
        })
    }

    /// Queues a page order command for the active book.
    pub fn dispatch_sort(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(current) = self.sort_mode else {
            return false;
        };
        let command = match command.id() {
            CommandId::TogglePageSort => SortCommand::Toggle,
            CommandId::SortPagesByEntry => SortCommand::Set(PageSortMode::Entry),
            CommandId::SortPagesByName => SortCommand::Set(PageSortMode::FileName),
            CommandId::SortPagesByNameDescending => {
                SortCommand::Set(PageSortMode::FileNameDescending)
            }
            _ => return false,
        };
        // A listing error can clear the loading indicator while a sort is still pending.
        if self.scheduled
            && self.completed_intent == self.intent
            && command.mode(current) == current
        {
            return true;
        }
        self.pause_slideshow_on_interaction(window, cx);
        self.queue_navigation(Command::Sort(command), window, cx)
    }

    /// Queues a registered change of page mode, reading order, wide pages
    /// or divided pages for the open book. A change to what the book already
    /// shows is done without moving.
    pub fn dispatch_book(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command.id() == CommandId::ResetPageSettings {
            return self.reset_page_settings(window, cx);
        }
        let Some(edit) = BookEdit::from_invocation(command) else {
            return false;
        };
        if self.frame.is_none() {
            return false;
        }
        if self.completed_intent == self.intent {
            if !edit.allowed(&self.transforms.book) {
                return false;
            }
            if !edit.apply(&mut self.transforms.book.clone()) {
                return true;
            }
        }
        if !self.queue_navigation(Command::Book(edit), window, cx) {
            return false;
        }
        self.spread_shift_dirty |= matches!(edit, BookEdit::SpreadShift(_));
        true
    }

    fn reset_page_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.frame.is_none() || self.loading {
            return false;
        }
        let mut defaults = settings::SettingsModel::global(cx)
            .map(|model| model.read(cx).settings().default_book.clone())
            .unwrap_or_default();
        let profiles = self.effect_profile_ids();
        if !profiles.contains(&defaults.effect_profile_id) {
            defaults.effect_profile_id = profiles.first().copied().unwrap_or_default();
        }
        let base_scale = defaults.base_scale;
        let effect_profile = defaults.effect_profile_id;
        let shifts_spread = self.transforms.book.single_first_page != defaults.single_first_page;
        if !self.queue_navigation(Command::ResetPageSettings(Box::new(defaults)), window, cx) {
            return false;
        }
        self.spread_shift_dirty |= shifts_spread;
        self.transforms.book.base_scale = base_scale;
        self.transforms
            .rebase(self.sizing.base_scale(&self.transforms.book));
        cx.emit(BaseScaleChanged(base_scale));
        self.select_effect_profile(effect_profile, cx);
        true
    }

    fn sort_button(
        &self,
        ink: Hsla,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let mode = self.sort_mode?;
        let (label, accessible_label) = match mode {
            PageSortMode::FileName => ("Filename", "Filename order. Switch to Entry."),
            PageSortMode::FileNameDescending => {
                ("Filename ↓", "Descending filename order. Switch to Entry.")
            }
            _ => ("Entry", "Entry order. Switch to Filename."),
        };
        Some(
            div()
                .id("page-sort")
                .track_focus(&self.sort_focus)
                .role(Role::Button)
                .aria_label(accessible_label)
                .cursor(CursorStyle::PointingHand)
                .flex_shrink_0()
                .px(theme::button_padding(compact))
                .h(px(self.appearance.metrics().text_button))
                .min_w(px(self.appearance.metrics().min_target))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_2()
                .border_color(ink.opacity(theme::alpha::RULE))
                .hover(move |style| style.border_color(ink.opacity(theme::alpha::HOVER_BORDER)))
                .focus_visible(move |style| style.border_color(ink))
                .on_click(cx.listener(|reader, _: &ClickEvent, window, cx| {
                    reader.dispatch_sort(sort_invocation(CommandId::TogglePageSort), window, cx);
                }))
                .child(label),
        )
    }

    /// Names the book that opened. It arrives before the book's first frame,
    /// which adds the progress and the page.
    fn retitle(&mut self, title: String, window: &mut Window, cx: &mut Context<Self>) {
        window.set_window_title(&title);
        self.title = title;
        cx.notify();
    }

    fn apply(
        &mut self,
        update: Result<LoadedFrame, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(any(target_os = "linux", test))]
        let script_frame = self.before_script_frame(&update);
        self.apply_update(update, window, cx);
        self.resume_slideshow_after_turn(window, cx);
        // Pixels, or an error, may have ended the wait.
        self.sync_placeholder(cx);
        // An open palette states its commands for the frame that arrived.
        self.restate_palette(window, cx);
        #[cfg(any(target_os = "linux", test))]
        self.after_script_frame(script_frame, window, cx);
    }

    fn apply_update(
        &mut self,
        update: Result<LoadedFrame, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut loaded = match update {
            Ok(loaded) => loaded,
            Err(error) => {
                self.stop_slideshow_for_close();
                self.strip.navigation_pending = false;
                self.loading = false;
                self.clear_archive_progress();
                self.transforms.awaiting_turn = false;
                self.page_slider.abandon();
                self.status = Some(error);
                cx.notify();
                return;
            }
        };
        if let Some(answered) = loaded.answers {
            self.completed_intent = self.completed_intent.max(answered);
            // A loader without intents answers every command in turn. A
            // frame for one a later command replaces is never shown: the
            // later one gets a frame of its own.
            if loaded.intent.is_none() && answered < self.intent {
                if let Some(turn) = loaded.edge {
                    self.end_of_book(turn, cx);
                }
                self.log.superseded += u64::from(self.recording);
                return;
            }
        }
        if let Some(intent) = loaded.intent {
            if intent != self.intent {
                self.log.superseded += u64::from(self.recording);
                return;
            }
            if !loaded.refinement {
                self.completed_intent = intent;
            }
        }
        if !loaded.refinement {
            // A strip can publish another page while its visible seek runs.
            if loaded.strip_window.is_none() {
                self.clear_archive_progress();
            }
            self.transforms.awaiting_turn = false;
            self.strip.navigation_pending = false;
        }
        // The notice is shown once, and not again when the frame is a fallback.
        if let Some(turn) = loaded.edge.take() {
            self.end_of_book(turn, cx);
        }
        let opening = self.frame.is_none();
        self.frame = Some((loaded.frame, loaded.count));
        self.loading = false;
        if !loaded.refinement {
            self.provisional = loaded.provisional;
            self.sort_mode = loaded.sort_mode;
            // The loader's settings are the ones the book opened with, and
            // what it recalled. Once it is open the base scale is the
            // reader's own, which a drag changes.
            let base_scale = self.transforms.book.base_scale;
            self.transforms.book.clone_from(&loaded.book);
            if !opening {
                self.transforms.book.base_scale = base_scale;
            }
            if opening {
                self.follow_opened_effect_profile(loaded.book.effect_profile_id);
            }
            // After opening, the reader decides the profile.
            self.transforms.book.effect_profile_id = self.effects.profile_id();
            if std::mem::take(&mut self.spread_shift_dirty) {
                cx.emit(SpreadShiftChanged(loaded.book.single_first_page));
            }
        }
        // A gesture held across a change of reading order shows the command
        // it would now run.
        self.sync_gesture_hud(window, cx);
        if !loaded.refinement {
            let reordered = match (&self.page_list.listing, &loaded.listing) {
                (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
                (old, new) => old.is_some() != new.is_some(),
            };
            self.page_list.follow(loaded.listing.clone(), loaded.anchor);
            self.follow_pending_layout();
            if !self.strip.enabled || reordered {
                self.filmstrip.follow(
                    if self.strip.enabled {
                        loaded.anchor
                    } else {
                        loaded.frame.first()
                    },
                    reordered,
                );
            }
            self.thumbnails.follow(loaded.thumbnails.clone(), window);
            if self.strip.enabled
                && !loaded.provisional
                && (opening || reordered || loaded.strip_window.is_none())
            {
                if reordered {
                    self.release_strip_pages(window, cx);
                }
                self.strip
                    .follow_spread(loaded.anchor, opening || reordered);
                if !opening && !reordered && loaded.anchor != self.strip_active_page() {
                    self.strip_jump_to(loaded.anchor, window, cx);
                }
            }
        }
        if self.strip.enabled && !loaded.provisional {
            if loaded.strip_window.is_some() {
                self.apply_strip_pages(&loaded, window, cx);
            } else if !loaded.refinement {
                self.sync_strip_window(window, cx);
            }
            if self.strip_resident_count() > 0 {
                for page in std::mem::take(&mut self.visible).into_iter().flatten() {
                    self.release_page(page, window, cx);
                }
            }
            self.frame_drawable =
                self.strip_resident_count() > 0 || self.visible.iter().any(Option::is_some);
            self.status = self.strip.active_error();
            cx.notify();
            return;
        }
        if loaded.strip_window.is_some() {
            return;
        }
        self.frame_drawable = loaded.pages.iter().any(|(_, page)| page.is_ok());
        if loaded.intent.is_some()
            && self.visible.iter().any(Option::is_some)
            && loaded.pages.iter().all(|(_, result)| result.is_err())
        {
            // The previous pixels stay up, but the reader is on the failed
            // pages, and says so.
            let failed: Vec<_> = loaded
                .pages
                .iter()
                .map(|(placement, _)| (*placement, None))
                .collect();
            self.name_frame(loaded.count, loaded.listing.as_deref(), &failed);
            self.status = loaded.pages.into_iter().find_map(|(placement, result)| {
                result
                    .err()
                    .map(|error| format!("Page {} — {error}", placement.index + 1))
            });
            cx.notify();
            return;
        }
        if loaded.intent.is_some() {
            if !loaded.restated {
                self.detailed = loaded.refinement;
                if !loaded.refinement {
                    self.fallback = Some(loaded.clone());
                }
            } else if loaded.refined {
                // Detail pixels are not a fallback. The one kept is this
                // frame's preview, if the reader ever had it.
                let kept = self
                    .fallback
                    .as_ref()
                    .is_some_and(|fallback| fallback.epoch == loaded.epoch);
                self.detailed = kept;
                if !kept {
                    self.fallback = None;
                }
            } else {
                self.detailed = false;
                self.fallback = Some(loaded.clone());
            }
        }
        let generation = loaded.intent.or(loaded.answers).unwrap_or(0);
        if self.recording {
            self.log.attached.push(probe::Attachment {
                at: std::time::Instant::now(),
                generation,
                current: self.intent,
                pages: loaded.pages.iter().filter(|(_, page)| page.is_ok()).count(),
                refinement: loaded.refinement,
            });
        }
        let first = loaded.frame.first();
        let last = loaded.frame.last();
        let range = if first == last {
            (first + 1).to_string()
        } else {
            format!("{}–{}", first + 1, last + 1)
        };
        self.progress = if loaded.provisional {
            "…".to_owned()
        } else {
            format!("{range}/{}", loaded.count)
        };
        let mut title = format!("{} — {}", self.title, self.progress);
        let changed = self.transforms.apply_frame(&loaded, window);
        if changed {
            self.pinch.cancel();
            self.input.cancel_drag();
            self.flush_drag_events(window, cx);
            self.drag_pan_remainder = Point::default();
            self.clear_overlap_cue();
        }
        let mut previous = std::mem::take(&mut self.visible);
        let first_frame = previous.is_empty() && self.frame_revision == 0;
        // Only a different frame animates and refits: the same one published
        // again, such as by a turn at the book's end, changes nothing.
        let mut moving = None;
        if !previous.is_empty() && !loaded.refinement && changed {
            self.frame_revision += 1;
            self.loupe.on_page_changed();
            self.start_page_slide(window, cx);
            moving = self.begin_page_move(window, cx);
        }
        self.status = loaded.detail_error;
        let mut names = Vec::with_capacity(loaded.pages.len());
        let id = window.window_handle().window_id().as_u64();
        let defaults = PageSettings::default();
        let settings =
            if loaded.pages.len() == 2 && loaded.pages.iter().all(|(_, page)| page.is_ok()) {
                PageSettings {
                    cpu_bytes: defaults.cpu_bytes / 2,
                    max_in_flight: defaults.max_in_flight / 2,
                    ..defaults
                }
            } else {
                defaults
            };
        for (slot, (placement, result)) in loaded.pages.into_iter().enumerate() {
            let page = match result {
                Ok(page) => page,
                Err(error) => {
                    self.status = Some(format!("Page {} — {error}", placement.index + 1));
                    self.visible.push(None);
                    names.push((placement, None));
                    continue;
                }
            };
            names.push((placement, Some(page.name.clone())));
            if placement.index == first {
                title.push_str(" — ");
                title.push_str(&page.name.replace(char::is_control, "�"));
            }
            let settings = PageSettings {
                pixel_aspect: page.pixel_aspect,
                ..settings
            };
            let seed = loaded
                .seeds
                .iter()
                .find(|seed| seed.index == placement.index);
            let retained = previous.iter().position(|p| {
                p.as_ref().is_some_and(|p| {
                    let model = p.model.read(cx);
                    // A page the move keeps leaves as it was drawn, so the
                    // frame it arrives in gets a page of its own.
                    !(moving.is_some() && p.drawn.is_some())
                        && (p.placement.index == placement.index || loaded.settled_same_page)
                        && model.settings() == settings
                        && (Arc::ptr_eq(model.source(), &page.sprites)
                            || seed.zip(p.lease.as_ref()).is_some_and(|(seed, lease)| {
                                seed.lease.ptr_eq(lease)
                                    || (loaded.refinement
                                        && p.vector_source.is_some()
                                        && page.vector.is_some()
                                        && lease.key().same_page(seed.lease.key())
                                        && model
                                            .source()
                                            .pyramid()
                                            .width()
                                            .max(model.source().pyramid().height())
                                            > page
                                                .sprites
                                                .pyramid()
                                                .width()
                                                .max(page.sprites.pyramid().height()))
                            }))
                })
            });
            let visible = if let Some(retained) = retained {
                let mut page_state = previous
                    .swap_remove(retained)
                    .expect("retained slot has a model");
                page_state.placement = placement;
                if page_state.animation_source.is_none() {
                    page_state.animation_source = page.animation;
                }
                if page_state.vector_source.is_none() {
                    page_state.vector_source = page.vector;
                }
                if page_state.video_source.is_none() {
                    page_state.video_source = page.video;
                }
                page_state
            } else {
                // A page redrawn from its preview keeps the place it was drawn
                // at, with the preview's pixels scaled to the old ones'.
                let prior = loaded
                    .refinement
                    .then(|| {
                        previous.iter().flatten().find(|old| {
                            old.placement.index == placement.index
                                && old.placement.portion == placement.portion
                        })
                    })
                    .flatten();
                let drawn = prior.and_then(|old| {
                    let old_size = old.model.read(cx).source().pyramid();
                    let new_size = page.sprites.pyramid();
                    old.drawn.map(|drawn| transition::Drawn {
                        view: View {
                            source_to_device: Affine::scale(
                                f64::from(old_size.width()) / f64::from(new_size.width()),
                                f64::from(old_size.height()) / f64::from(new_size.height()),
                            )
                            .then(drawn.view.source_to_device),
                            ..drawn.view
                        },
                        // Scaled preview pixels are not on the device grid.
                        pixel_exact: false,
                        ..drawn
                    })
                });
                let vector_edge = {
                    let pyramid = page.sprites.pyramid();
                    pyramid.width().max(pyramid.height())
                };
                let vector_intrinsic = page.vector.as_ref().map(|v| v.intrinsic_size());
                let model = cx.new(|_| {
                    let mut model = PageModel::new(page.sprites, settings);
                    if let Some(seed) = seed {
                        let tiles = seed.tile_service.tiles(seed.lease.key().clone());
                        model.install_tiles(seed.tile.0, Arc::clone(&seed.tile.1), tiles);
                    }
                    model
                });
                cx.observe(&model, |_, _, cx| cx.notify()).detach();
                let mut state = AtlasState::new(id, settings).budgeted(&self.atlas_budget);
                if self.scheduled
                    && let Some(old) = prior
                {
                    old.atlas.borrow_mut().transfer_frozen_frame(&mut state);
                }
                if first_frame {
                    state = state.opened_at(self.created);
                }
                if self.recording {
                    state.record();
                }
                let atlas = Rc::new(RefCell::new(state));
                VisiblePage {
                    placement,
                    name: page.name.clone(),
                    model,
                    atlas,
                    lease: seed.map(|seed| seed.lease.clone()),
                    detail_size: seed.and_then(|seed| seed.detail_size).or(vector_intrinsic),
                    display_size: seed.map(|seed| seed.display_size),
                    drawn,
                    animation_source: page.animation,
                    animation: None,
                    vector_source: page.vector,
                    vector_edge,
                    vector_render: None,
                    video_source: page.video,
                    #[cfg(target_os = "linux")]
                    video: None,
                }
            };
            let native_edge = visible
                .detail_size
                .or_else(|| visible.model.read(cx).source().layout_size())
                .map_or_else(
                    || {
                        let pyramid = visible.model.read(cx).source().pyramid();
                        pyramid.width().max(pyramid.height())
                    },
                    |(width, height)| width.max(height),
                );
            visible.atlas.borrow_mut().tag(PageTag {
                generation,
                slot,
                native_edge,
            });
            visible.model.update(cx, |model, _| model.resume_tiles());
            self.visible.push(Some(visible));
        }
        // A page move keeps the pages it leaves, as they were drawn, until it
        // ends. Any other page goes at once, and so does one that was never
        // drawn: it has nothing to show.
        let mut leaving = Vec::new();
        for mut page in previous.into_iter().flatten() {
            page.animation = None;
            page.vector_render = None;
            if moving.is_some() && page.drawn.is_some() {
                page.model.update(cx, |model, _| {
                    model.release_window(id);
                    model.hold_tiles();
                });
                leaving.push(page);
            } else {
                self.release_page(page, window, cx);
            }
        }
        if let (Some((kind, time, carried)), false) = (moving, leaving.is_empty()) {
            self.start_outgoing(leaving, kind, time, carried, window, cx);
        }
        self.name_frame(loaded.count, loaded.listing.as_deref(), &names);
        window.set_window_title(&title);
        self.follow_canvas_page(cx);
        cx.notify();
    }

    /// Names the viewport for the frame the loader published, `pages` with
    /// the names of those that loaded, and announces it if it is a change.
    fn name_frame(
        &mut self,
        count: NonZeroUsize,
        listing: Option<&dyn PageListing>,
        pages: &[(PagePlacement, Option<String>)],
    ) {
        let shown: Vec<_> = pages
            .iter()
            .map(|(placement, name)| accessibility::Shown {
                index: placement.index,
                portion: placement.portion,
                name: name.as_deref(),
                page: listing
                    .and_then(|listing| listing.order().request(placement.index))
                    .map(PageRequest::handle),
            })
            .collect();
        self.viewport_name = accessibility::describe(count, &shown);
        let description = self
            .viewport_name
            .as_deref()
            .unwrap_or(accessibility::NO_PAGE);
        let scrubbing = self.page_slider.dragging();
        self.announcer.show(count, &shown, description, scrubbing);
    }

    /// Gives back what `page` holds: its tile work, atlas images and share of
    /// the budget.
    fn release_page(&mut self, mut page: VisiblePage, window: &mut Window, cx: &mut Context<Self>) {
        page.animation = None;
        page.vector_render = None;
        let id = window.window_handle().window_id().as_u64();
        page.model.update(cx, |model, _| {
            model.release_window(id);
            model.pause_tiles();
        });
        let mut atlas = page.atlas.borrow_mut();
        self.retired.merge(atlas.take_report());
        atlas.release(window);
    }

    /// Stops any running animation whose container is now disabled or blocked
    /// by reduced motion, clearing its atlas frames so frame 0 shows again.
    fn stop_disallowed_animations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = animation::animation_settings(&self.image_standard);
        let reduced = cx.reduce_motion();
        // A video page's frames belong to its player.
        for page in self
            .visible
            .iter_mut()
            .flatten()
            .filter(|page| page.video_source.is_none())
        {
            let allowed = page.animation_source.as_ref().is_some_and(|source| {
                lt_format_host::animation::Playback::initial(settings, source.container(), reduced)
                    == lt_format_host::animation::Playback::Playing
            });
            if !allowed {
                page.animation = None;
                let mut atlas = page.atlas.borrow_mut();
                if atlas.drawn_frame().is_some() {
                    // The still will be on screen after the redraw.
                    self.output = None;
                }
                atlas.clear_frames(window);
            }
        }
    }

    /// Starts or stops per-page animation playback to match visibility,
    /// rendering mode, settings and OS reduced motion.
    fn sync_animations(&mut self, composited: bool, window: &mut Window, cx: &mut Context<Self>) {
        let settings = animation::animation_settings(&self.image_standard);
        let reduced = self
            .visible
            .iter()
            .flatten()
            .any(|page| page.animation_source.is_some())
            && animation::system_reduced_motion(cx);
        let settled = !self.strip.enabled && !composited && !self.page_moving();
        let service = self
            .scheduled
            .then(|| cx.global::<decode::DecodeService>().clone());
        let can_play = |page: &VisiblePage, app: &gpui_kit::App| {
            let pyramid = page.model.read(app).source().pyramid();
            let fits_edge = pyramid.width().max(pyramid.height()) <= animation::MAX_EDGE;
            settled
                && fits_edge
                && page.drawn.is_some()
                && page.animation_source.as_ref().is_some_and(|source| {
                    lt_format_host::animation::Playback::initial(
                        settings,
                        source.container(),
                        reduced,
                    ) == lt_format_host::animation::Playback::Playing
                })
        };
        let playing = self
            .visible
            .iter()
            .flatten()
            .filter(|page| can_play(page, cx))
            .count();
        let allowance = self.animation_allowance / playing.max(1) as u64;
        for slot in 0..self.visible.len() {
            let Some(page) = self.visible[slot].as_ref() else {
                continue;
            };
            // A video page's frames belong to its player.
            if page.video_source.is_some() {
                continue;
            }
            if can_play(page, cx) {
                if !self.loading
                    && page.animation.is_none()
                    && let Some(source) = page.animation_source.clone()
                {
                    let atlas = Rc::clone(&page.atlas);
                    // A command may return the same page after stopping its
                    // actor. Its old frame belongs to the old playback lease.
                    atlas.borrow_mut().clear_frames(window);
                    let running = animation::Animation::start(
                        source,
                        allowance,
                        service.clone(),
                        atlas,
                        window,
                        cx,
                    );
                    if let Some(page) = self.visible[slot].as_mut() {
                        page.animation = Some(running);
                    }
                }
            } else if let Some(page) = self.visible[slot].as_mut() {
                page.animation = None;
                page.atlas.borrow_mut().clear_frames(window);
            }
        }
    }

    /// Schedules debounced sharp re-renders for visible vector pages zoomed
    /// beyond their current raster edge.
    fn sync_vectors(
        &mut self,
        drawn_edges: &[Option<f64>; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settled = !self.loading && !self.strip.enabled && !self.page_moving();
        let service = self
            .scheduled
            .then(|| cx.global::<decode::DecodeService>().clone());
        for (page, drawn_edge) in self.visible.iter_mut().zip(drawn_edges) {
            let Some(page) = page else {
                continue;
            };
            let target = drawn_edge
                .filter(|_| settled)
                .zip(page.vector_source.as_ref())
                .and_then(|(drawn_edge, source)| {
                    let edge =
                        vector::desired_edge(source.raster_size(), page.vector_edge, drawn_edge)?;
                    Some((edge, source))
                });
            let Some((target, source)) = target else {
                page.vector_render = None;
                continue;
            };
            if page
                .vector_render
                .as_ref()
                .is_some_and(|render| render.edge == target)
            {
                continue;
            }
            page.vector_render = Some(vector::VectorRender::start(
                page.placement.index,
                target,
                Arc::clone(source),
                service.clone(),
                window,
                cx,
            ));
        }
    }

    /// Installs a freshly rendered vector pyramid while keeping its intrinsic
    /// layout size. A retained page may have changed spread slots meanwhile.
    fn install_vector_sprites(
        &mut self,
        page_index: usize,
        edge: u32,
        rendered: vector::RenderedVector,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.visible.iter_mut().flatten().find(|page| {
            page.placement.index == page_index
                && page
                    .vector_render
                    .as_ref()
                    .is_some_and(|render| render.edge == edge)
        }) else {
            return;
        };
        let settings = page.model.read(cx).settings();
        let id = window.window_handle().window_id().as_u64();
        let rendered_edge = {
            let pyramid = rendered.sprites.pyramid();
            pyramid.width().max(pyramid.height())
        };
        page.model.update(cx, |model, _| {
            model.release_window(id);
            model.pause_tiles();
        });
        page.atlas.borrow_mut().release(window);
        page.model = cx.new(|_| {
            let mut model = PageModel::new(rendered.sprites, settings);
            let (top, image) = rendered.top;
            if let Some(tiles) = rendered.tiles {
                model.install_tiles(top, image, tiles);
            } else {
                model.seed_sprite(top, image);
            }
            model
        });
        cx.observe(&page.model, |_, _, cx| cx.notify()).detach();
        page.vector_edge = rendered_edge.max(edge);
        page.vector_render = None;
        cx.notify();
    }

    fn visible_page(&self, slot: usize) -> Option<&VisiblePage> {
        self.visible.get(slot).and_then(Option::as_ref)
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        // Reading with the keyboard puts the page's focus ring away; moving
        // between regions keeps it.
        if self.page_ring
            && self.focus.is_focused(window)
            && !matches!(key, "tab" | "f6" | "escape")
        {
            self.page_ring = false;
            cx.notify();
        }
        if key == "t"
            && modifiers.control
            && modifiers.alt
            && modifiers.shift
            && !modifiers.platform
        {
            if !event.is_held {
                self.select_theme(ThemeSource::Safe, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        // The keymap decides first: page turns, scrolling and zoom, stretch,
        // sort order, the page list and settings, in any preset.
        if self.keymap_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        // Command+Comma is the platform's settings shortcut on macOS. Elsewhere
        // Ctrl+Comma is in the keymap, where a user can rebind it.
        if key == ","
            && modifiers.secondary(cx)
            && !modifiers.control
            && modifiers.number_of_modifiers() == 1
        {
            if !event.is_held {
                self.dispatch_settings(settings_invocation(), window, cx);
            }
            cx.stop_propagation();
            return;
        }
        // A text field owns the rest, except that Tab still moves on.
        let typing = self.typing(window, cx);
        if typing && key != "tab" {
            return;
        }
        if !typing
            && key == "escape"
            && !modifiers.modified()
            && (self.escape_loupe(event.is_held, window, cx)
                || self.escape_fullscreen(event.is_held, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        if !typing && !event.is_held && self.transform_key(key, modifiers.shift, window, cx) {
            self.pause_slideshow_on_interaction(window, cx);
            cx.stop_propagation();
            return;
        }
        if key == "f6" {
            let direction = if modifiers.shift {
                lt_input::Direction::Backward
            } else {
                lt_input::Direction::Forward
            };
            // Past either end, a hosted reader lets the key go on to its host.
            if !event.is_held && !self.cycle_region(direction, window, cx) {
                return;
            }
            cx.stop_propagation();
            return;
        }
        match key {
            "tab" => {
                if modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            }
            "t" if !event.is_held && !modifiers.shift => self.appearance.toggle(window, cx),
            _ => {
                self.step_key(key, event, window, cx);
                return;
            }
        }
        cx.stop_propagation();
    }

    /// Escape in the toolbar gives the keyboard back to the page, as it does
    /// in the panels.
    fn toolbar_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            self.focus.focus(window, cx);
            cx.notify();
            cx.stop_propagation();
        }
    }

    /// The keys the keymap does not bind: Shift with a turning key steps one
    /// page. Leafturn's schemes bind Shift with an arrow in the keymap, where
    /// a user can unbind it and the reading-order setting decides its
    /// direction, so for them only Shift with Page Up and Page Down is left
    /// here.
    fn step_key(
        &mut self,
        key: &str,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let command = match key {
            "left" | "right"
                if modifiers.shift && self.input.settings().preset.scheme.is_neeview() =>
            {
                let direction = if key == "left" {
                    TurnDirection::Left
                } else {
                    TurnDirection::Right
                };
                let forward = direction.is_forward(self.transforms.book.read_order);
                Command::Turn(
                    if forward { Turn::Next } else { Turn::Previous },
                    TurnUnit::Page,
                )
            }
            "pageup" if modifiers.shift => Command::Turn(Turn::Previous, TurnUnit::Page),
            "pagedown" if modifiers.shift => Command::Turn(Turn::Next, TurnUnit::Page),
            _ => return,
        };
        self.pause_slideshow_on_interaction(window, cx);
        if self.strip.enabled
            && !self.provisional
            && let Command::Turn(turn, _) = command
        {
            self.strip_step(turn, window, cx);
        } else {
            self.queue_navigation(command, window, cx);
        }
        cx.stop_propagation();
    }

    fn queue_navigation(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A turn past either end moves nowhere. The frame stays up untouched,
        // with its pixels and atlas, and nothing is queued or marked loading.
        // While commands are in flight the published frame is not where they
        // end, so then the loader decides.
        if let Command::Turn(turn, unit) = command
            && self.completed_intent == self.intent
            && !self.can_turn(turn, unit)
        {
            self.end_of_book(turn, cx);
            #[cfg(any(target_os = "linux", test))]
            self.script_boundary(turn, window, cx);
            return false;
        }
        let strip_window = matches!(command, Command::StripWindow { .. });
        let turn = match command {
            Command::Turn(turn, _) => turn,
            _ => Turn::Next,
        };
        let kind = match command {
            Command::Turn(..) => probe::InputKind::Turn,
            Command::Jump(..) => probe::InputKind::Jump,
            _ => probe::InputKind::Other,
        };
        let intent = self.intent + 1;
        let mut navigation = Navigation::new(intent, command);
        let scheduled_page = self.scheduled && !self.strip.enabled;
        let keeps = scheduled_page
            && !self
                .transforms
                .preferences
                .page_move(self.transition(cx).is_zero())
                .1
                .is_zero();
        if scheduled_page {
            for page in self.visible.iter_mut().flatten() {
                page.vector_render = None;
                if let Some(animation) = page.animation.take() {
                    navigation.retired_animations.push(animation.stop());
                    if keeps {
                        page.atlas.borrow_mut().freeze_frame(window);
                    }
                }
                #[cfg(target_os = "linux")]
                if let Some(video) = page.video.take() {
                    navigation.retired_animations.extend(video.retire());
                    if keeps {
                        page.atlas.borrow_mut().freeze_frame(window);
                    }
                }
            }
        }
        if !self.strip.enabled
            && self.detailed
            && let Some(mut fallback) = self.fallback.clone()
        {
            fallback.intent = Some(self.intent);
            fallback.refinement = true;
            self.apply(Ok(fallback), window, cx);
            self.detailed = false;
        }
        self.transforms.turn = turn;
        if scheduled_page {
            for page in self.visible.iter_mut().flatten() {
                if keeps {
                    page.model.update(cx, |model, _| model.hold_tiles());
                } else {
                    page.model.update(cx, |model, _| model.pause_tiles());
                    page.atlas.borrow_mut().release(window);
                }
            }
        }
        if self.commands.try_send(navigation).is_err() {
            return false;
        }
        self.intent = intent;
        self.clear_archive_progress();
        if self.strip.enabled && !strip_window {
            self.strip.navigation_pending = true;
        }
        if self.recording {
            self.log.inputs.push(probe::Input {
                generation: self.intent,
                at: std::time::Instant::now(),
                kind,
            });
        }
        if self.scheduled && !strip_window {
            self.loading = true;
            self.restart_grace(cx);
            cx.notify();
        }
        true
    }

    /// Acts on a turn that has no page to go to, as `BookConfig.PageEndAction`
    /// says.
    fn end_of_book(&mut self, turn: Turn, cx: &mut Context<Self>) {
        match self.page_end_action {
            // NeeView's `PageEndAction_None` tells the reader which end this
            // is. The other actions are stored, and act like None until the
            // bookshelf, loop and dialog work gives them a behaviour.
            PageEndAction::None
            | PageEndAction::NextBook
            | PageEndAction::Loop
            | PageEndAction::SeamlessLoop
            | PageEndAction::Dialog => self.post_notice(
                match turn {
                    Turn::Previous => "First page",
                    Turn::Next => "Last page",
                },
                cx,
            ),
        }
    }

    /// Shows `text` for [`NOTICE_TIME`], or from now if one is already up.
    fn post_notice(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice_serial += 1;
        let serial = self.notice_serial;
        self.notice = Some(Notice {
            text: text.into(),
            serial,
        });
        let timer = cx.background_executor().timer(NOTICE_TIME);
        self.notice_timer = Some(cx.spawn(async move |reader, cx| {
            timer.await;
            let _ = reader.update(cx, |reader, cx| {
                if reader.notice.as_ref().is_some_and(|n| n.serial == serial) {
                    reader.notice = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Gives the surrounding dock the ends of the F6 ring and fits to the
    /// viewer panel's bounds inside the window.
    pub fn set_dock_hosted(&mut self) {
        self.dock_hosted = true;
        self.set_hands_off_f6(true);
    }

    fn reader_bounds(&self, window: &Window) -> Bounds<Pixels> {
        if self.dock_hosted
            && let Some(bounds) = self.page_slider.overlay.bounds.get()
        {
            return bounds;
        }
        Bounds::new(gpui_kit::Point::default(), window.viewport_size())
    }

    fn reader_dock(&self, width: f32) -> dock::Dock {
        dock::Dock::new(
            width,
            if self.page_list.open {
                page_list::WIDTH
            } else {
                0.0
            },
            self.history.width(),
            self.effects.width(),
            self.file_info.width(),
        )
    }

    /// Viewport available to pages in window-relative device pixels,
    /// excluding the toolbar, docked panels, slider and filmstrip.
    pub(super) fn viewport_rect(&self, window: &Window) -> Rect {
        let bounds = self.reader_bounds(window);
        let width = f32::from(bounds.size.width);
        let (_, canvas_width) = clamped_panel_inset(width, self.reader_dock(width).taken, 0.0);
        let toolbar_height = self.appearance.metrics().toolbar;
        let chrome_bottom = self.slider_docked_height(window)
            + if self.slider_overlaid(window) {
                0.0
            } else {
                self.filmstrip.docked_height()
            };
        let scale = f64::from(window.scale_factor());
        Rect::new(
            0.0,
            f64::from(toolbar_height) * scale,
            f64::from(canvas_width) * scale,
            f64::from((f32::from(bounds.size.height) - chrome_bottom).max(toolbar_height)) * scale,
        )
        .translate(
            f64::from(f32::from(bounds.origin.x)) * scale,
            f64::from(f32::from(bounds.origin.y)) * scale,
        )
    }

    fn transition(&self, cx: &Context<Self>) -> std::time::Duration {
        self.appearance.theme.transition(cx.reduce_motion())
    }
}

/// Reports toolbar and `T` theme choices for the host to persist.
impl gpui_kit::EventEmitter<ThemeTypeChanged> for ReaderView {}

/// Files or folders dropped on the reader, in the order the system listed
/// them. The host decides which window opens them and whether they are
/// books; the reader only reports the drop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathsDropped(pub Vec<std::path::PathBuf>);

/// Clamps the combined right-dock inset against `viewport_width` so multiple
/// open docks on a narrow window never yield a negative canvas width.
pub(super) fn clamped_panel_inset(
    viewport_width: f32,
    prior_docks_width: f32,
    extra_dock_width: f32,
) -> (f32, f32) {
    let available = viewport_width.max(0.0);
    let panel_width = (prior_docks_width + extra_dock_width).clamp(0.0, available);
    let canvas_width = (available - panel_width).max(0.0);
    (panel_width, canvas_width)
}

impl gpui_kit::EventEmitter<PathsDropped> for ReaderView {}

/// Reports a per-book `spread.shift` (`single_first_page`) toggle so the host
/// can persist it in the library database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpreadShiftChanged(pub bool);

impl gpui_kit::EventEmitter<SpreadShiftChanged> for ReaderView {}

/// Reports the base scale a drag settled on, once it is final: the button came
/// up, or a command or another action took the drag and kept its work. A drag
/// that Escape, a lost focus or a second button put back reports nothing.
/// The host records it before anything else can reopen the book, since the
/// reader's own loader hears of it only in its turn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BaseScaleChanged(pub f64);

impl gpui_kit::EventEmitter<BaseScaleChanged> for ReaderView {}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.finish_maximize(window);
        // A text field that gained focus, or loupe mode, under a gesture ends
        // it, even if focus is back on the page before the button comes up.
        self.refresh_gesture_hud(window, cx);
        // Whether the overlaid slider is up decides what is drawn below.
        self.sync_slider_overlay(window, cx);
        // An open palette ranks its rows by the interface language's names.
        self.relabel_palette(cx);
        // Reduced motion, or a move set to take no time, ends a move at once.
        let reduced = self.transition(cx).is_zero();
        if self.transforms.preferences.page_move(reduced).1.is_zero() {
            self.fade = None;
            self.transforms.slide.cancel();
            self.clear_outgoing(window, cx);
        }
        // The Auto canvas changes once a page has settled, never mid-move.
        if !self.page_moving() {
            self.appearance.auto.settle();
        }
        // The history, Effects and file info panels dock beside the page list,
        // and the canvas gives way to all open right-side panels without going
        // negative on narrow viewports. A window too narrow for them keeps
        // each on screen, over its neighbours.
        let size = self.reader_bounds(window).size;
        let viewport_width = f32::from(size.width);
        let dock = self.reader_dock(viewport_width);
        let (panel_width, canvas_width) = clamped_panel_inset(viewport_width, dock.taken, 0.0);
        let file_info_pages = if self.file_info.open {
            self.file_info(cx)
        } else {
            Vec::new()
        };
        // The slider's preview and the filmstrip ask for thumbnails before
        // anything is drawn, and only for what they draw.
        let wanted = self.thumbnail_demand(canvas_width, window);
        self.thumbnails.sync(&wanted, window, cx);
        self.inspector.start_frame();
        // The checkerboard or the custom image goes over the canvas colour.
        let (canvas_layer, canvas_note) = canvas_bg::layer(
            self.appearance.background,
            &self.appearance.colors,
            &mut self.appearance.tiles,
            window,
            cx,
        );
        self.appearance.canvas_note = canvas_note;
        let appearance = &self.appearance;
        let theme = &appearance.theme;
        let ink = appearance.foreground();
        let toolbar_height = appearance.metrics().toolbar;
        let slider_placement = self.slider_placement(window);
        let slider_height = self.slider_drawn_height(window);
        // An overlaid slider takes the filmstrip over the page with it.
        let chrome_bottom = self.slider_docked_height(window)
            + if self.slider_overlaid(window) {
                0.0
            } else {
                self.filmstrip.docked_height()
            };
        let mut root = div()
            .id("reader")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgba(u32::from_be_bytes(appearance.canvas())))
            .text_color(ink)
            .capture_key_down(cx.listener(|reader, event: &KeyDownEvent, window, cx| {
                reader.slider_edge_key_down(cx);
                // Escape ends a gesture, and the key sequence waiting beside
                // it, before the sequence would take it.
                reader.gesture_key(event, window, cx);
                reader.sequence_key(event, window, cx);
            }))
            .capture_key_up(cx.listener(|reader, event: &KeyUpEvent, _, _| {
                reader.gesture_key_up(event);
            }))
            .on_key_down(cx.listener(Self::key_down))
            .child(self.slider_pointer_tracker(cx))
            .child(self.reader_pointer_tracker(cx))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::slider_released))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::slider_released))
            .on_drop(cx.listener(|_, dropped: &gpui_kit::ExternalPaths, _, cx| {
                cx.emit(PathsDropped(dropped.paths().to_vec()));
            }));
        if let Some(family) = appearance.font_family() {
            root = root.font_family(family);
        }
        if self.inspector.is_open() {
            root = root.child(self.inspector_pointer_tracker(cx));
        }
        let mut viewport_element = div()
            .id("reader-viewport")
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_scroll(cx.listener(Self::scroll_wheel))
            .on_pinch(cx.listener(Self::viewport_pinched))
            .child(self.touch_target(cx))
            .on_mouse_move(cx.listener(Self::viewport_pointer_moved))
            .role(Role::Image)
            .aria_label(
                self.viewport_name
                    .clone()
                    .unwrap_or_else(|| accessibility::NO_PAGE.into()),
            )
            .children(self.inspector.probe(token_inspector::Region::Canvas));
        for button in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back),
            MouseButton::Navigate(NavigationDirection::Forward),
        ] {
            viewport_element = viewport_element
                .on_mouse_down(button, cx.listener(Self::button_pressed))
                .on_mouse_up(button, cx.listener(Self::button_released))
                .on_mouse_up_out(button, cx.listener(Self::button_released_away));
        }
        let scale = f64::from(window.scale_factor());
        let viewport = self.viewport_rect(window);
        let mode = self.sizing.selection.mode();
        let native_pixels = mode == StretchMode::ActualSize;
        let base_scale = self.sizing.base_scale(&self.transforms.book);
        let pixel_exact = native_pixels && base_scale == 1.0;
        let [left, right] = [0, 1].map(|slot| {
            self.visible_page(slot)
                .map(|page| self.page_geometry(page, native_pixels, cx))
        });
        let (width, height) = FAILED_PAGE_SIZE;
        let failed = Rect::from_size(f64::from(width), f64::from(height));
        let effects = self.effects.chain();
        self.output = None;
        let mut drawn = [false; 2];
        // Document pages the compositor samples from tiles their worker
        // renders, which keep their tile jobs running.
        let mut composited_from_tiles = [false; 2];
        let policy = StretchPolicy {
            mode,
            ..self.sizing.preferences.policy
        };
        let margin =
            (theme.length(LengthToken::ViewerGutter) + self.sizing.preferences.margin) * scale;
        self.transforms.centres = None;
        for page in self.visible.iter_mut().flatten() {
            page.drawn = None;
        }
        let mut shown = [None; 2];
        // Keep the provisional preview in the viewport until the strip has
        // decoded its first pages in the completed order.
        let render_strip = self.strip.enabled && self.visible.iter().all(Option::is_none);
        let mut composited_render = render_strip;
        let mut vector_drawn_edges = [None; 2];
        let mut viewport_element = if render_strip {
            self.transforms.compositor.clear(window);
            let strip_layer = self.render_strip(viewport, scale, window, cx);
            viewport_element.child(strip_layer)
        } else {
            let moved_out = self.outgoing_layer(window);
            let mut viewport_element = if let Some(layer) = moved_out {
                viewport_element.child(layer)
            } else {
                viewport_element
            };
            if (left.is_some() || right.is_some())
                && let Some(frame) = policy.measure(
                    left.map_or(failed, PageGeometry::display),
                    (self.visible.len() == 2)
                        .then_some(right.map_or(failed, PageGeometry::display)),
                    viewport,
                    margin,
                    scale,
                )
            {
                let canvas = frame.canvas();
                let centre = canvas.center();
                self.transforms.centres = Some((viewport, centre));
                let automatic = self.transforms.preferences.automatic_angle(
                    self.transforms.book.auto_rotate,
                    frame.content_bounds(),
                    viewport,
                    self.frames.wide_ratio,
                    false, // The reader loads decoded bitmap pages.
                );
                let frame = frame.with_auto_rotation(automatic);
                let preferences = self.transforms.preferences;
                if let Some(fit) = self.sizing.fit(
                    frame,
                    self.transforms.manual.angle(),
                    self.transforms.manual.scale(),
                    preferences.keep_scale,
                    self.frame_revision,
                ) {
                    self.transforms.manual.set_scale(fit.scale);
                    self.transforms.glide.cancel();
                    if fit.at_origin {
                        self.transforms.pan_zoom.reanchor();
                    } else {
                        self.transforms.pan_zoom.detach();
                    }
                }
                let (left_fit, right_fit) = frame.place(base_scale, self.transforms.manual.scale());
                if self.transition(cx).is_zero() {
                    // Reduced motion ends whatever is still gliding.
                    self.transforms.glide.cancel();
                    self.transforms.slide.cancel();
                }
                let map = self.transforms.place(
                    centre,
                    automatic,
                    canvas,
                    base_scale,
                    [Some(left_fit), right_fit],
                );
                let main_page = match self.transforms.book.read_order {
                    ReadOrder::RightToLeft => right
                        .zip(right_fit)
                        .or_else(|| left.map(|geometry| (geometry, left_fit))),
                    ReadOrder::LeftToRight => left
                        .map(|geometry| (geometry, left_fit))
                        .or_else(|| right.zip(right_fit)),
                };
                let base_display_scale = main_page.map_or(left_fit.scale, |(geometry, fitted)| {
                    Affine::scale(fitted.scale * geometry.aspect, fitted.scale).mean_scale()
                });
                self.loupe.record_layout(canvas);
                let loupe = self.loupe.transform(canvas, base_display_scale);
                // Without a rotation or flip a pan only moves the destinations,
                // and a zoom leaves no page at its native size.
                // Effects run over the composite of the whole view.
                let composited = !map.has_identity_linear_part()
                    || self.transforms.filter == Filter::Nearest
                    || !effects.is_empty();
                composited_render = composited;
                let pixel_exact =
                    pixel_exact && self.transforms.manual.scale() == 1.0 && loupe.is_none();
                let mut content = div().absolute().inset_0();
                let mut layers = Vec::new();
                let mut output_page = None;
                let mut original_size = self.transforms.manual;
                original_size.recenter();
                let output_map = original_size.map(Point::new(0.0, 0.0), automatic);
                let mut layer_models = Vec::new();
                for (slot, geometry, fitted) in [(0, left, Some(left_fit)), (1, right, right_fit)] {
                    if let (Some(page), Some(geometry), Some(mut fitted)) =
                        (self.visible_page(slot), geometry, fitted)
                    {
                        let pixel_exact = pixel_exact
                            && page.detail_size.is_none()
                            && page.model.read(cx).source().layout_size().is_none();
                        if !composited {
                            fitted.destination = fitted.destination.translate(map.e, map.f);
                            if let Some(loupe) = loupe {
                                fitted = loupe.apply_to_fitted(fitted);
                            }
                        }
                        let view = geometry.view(fitted, canvas, pixel_exact && !composited);
                        if page.vector_source.is_some() {
                            let bounds = page.model.read(cx).source().pyramid().bounds();
                            let device_bounds = if composited {
                                let mut s2d = view.source_to_device.then(map);
                                if let Some(loupe) = loupe {
                                    s2d = s2d.then(loupe.map);
                                }
                                s2d.map_rect_bounds(&bounds)
                            } else {
                                view.source_to_device.map_rect_bounds(&bounds)
                            };
                            vector_drawn_edges[slot] =
                                Some(device_bounds.width().max(device_bounds.height()));
                        }
                        let mut source_to_device = view.source_to_device;
                        if composited {
                            source_to_device = source_to_device.then(map);
                            if let Some(loupe) = loupe {
                                source_to_device = source_to_device.then(loupe.map);
                            }
                            // At actual size a cardinal transform can still align
                            // every centre to the device grid. Snap after rotation.
                            if pixel_exact && (map.a == 0.0 || map.b == 0.0) {
                                source_to_device.e = (source_to_device.e + 0.5).floor();
                                source_to_device.f = (source_to_device.f + 0.5).floor();
                            }
                        } else if !view.viewport.is_empty() {
                            drawn[slot] = true;
                            shown[slot] = Some(transition::Drawn {
                                view: geometry.placed(fitted, pixel_exact && !composited),
                                pixel_exact,
                                canvas: canvas.round_edges(),
                            });
                            content = content.child(PageElement::positioned(
                                page.model.clone(),
                                page.atlas.clone(),
                                view,
                                pixel_exact,
                            ));
                        }
                        let layer = Layer {
                            source: page.model.read(cx).source().clone(),
                            crop: geometry.source,
                            source_to_device,
                        };
                        if output_page
                            .as_ref()
                            .is_none_or(|first: &output::Page| first.index > page.placement.index)
                        {
                            output_page = Some(output::Page::capture(
                                page,
                                page.geometry(self.frames, true, cx),
                                &layer,
                                output_map,
                            ));
                        }
                        layers.push(layer);
                        layer_models.push((slot, page.model.clone()));
                    }
                }
                let effects = (!effects.is_empty()).then(|| compositor::Effects {
                    chain: effects,
                    device: window.scale_factor(),
                });
                let mut scene =
                    compositor::Scene::new(layers, canvas, self.transforms.filter, effects.clone());
                if let Some(scene) = scene.as_mut().filter(|_| composited) {
                    // Document pages composite from tiles rendered at the
                    // size they are shown, asked for once the view rests.
                    let at_rest = self.transforms.compositor.at_rest(scene);
                    let window_id = window.window_handle().window_id().as_u64();
                    let (extent, filter) = (scene.extent(), scene.filter());
                    for (index, (slot, model)) in layer_models.iter().enumerate() {
                        let layer = scene.layers()[index].clone();
                        composited_from_tiles[*slot] =
                            lt_raster::viewport::renders_at_any_size(layer.source.as_ref());
                        let source = model.update(cx, |model, cx| {
                            model.composite_source(window_id, &layer, extent, filter, at_rest, cx)
                        });
                        scene.refine(index, source);
                    }
                    self.transforms
                        .compositor
                        .request(scene.clone(), window, cx);
                    content = content.children(self.transforms.compositor.image(canvas));
                } else {
                    self.transforms.compositor.clear(window);
                }
                let view = scene.filter(compositor::Scene::can_export_view);
                self.output = output_page.map(|page| output::Frame {
                    page,
                    view,
                    effects,
                    filter: self.transforms.filter,
                    revision: self.frame_revision,
                });
                if self.transforms.is_gliding() {
                    window.request_animation_frame();
                }
                viewport_element = if let Some(opacity) = self.fade_opacity() {
                    window.request_animation_frame();
                    viewport_element.child(content.opacity(opacity))
                } else {
                    viewport_element.child(content)
                };
            } else {
                self.transforms.compositor.clear(window);
            }
            if let Some(cue) = self.overlap_cue_element(viewport, scale, window, cx) {
                viewport_element = viewport_element.child(cue);
            }
            viewport_element
        };
        for (page, shown) in self.visible.iter_mut().zip(shown) {
            if let Some(page) = page {
                page.drawn = shown;
            }
        }
        self.sync_animations(composited_render, window, cx);
        #[cfg(target_os = "linux")]
        self.sync_videos(composited_render, window, cx);
        self.sync_vectors(&vector_drawn_edges, window, cx);
        let appearance = &self.appearance;
        // The page's focus ring: ink outside, the chrome surface inside, so
        // one of them stands out from any canvas or page beneath.
        if self.page_ring && self.focus.is_focused(window) && window.last_input_was_keyboard() {
            viewport_element = viewport_element.child(
                div()
                    .absolute()
                    .top(px(toolbar_height))
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .border_2()
                    .border_color(ink)
                    .child(
                        div()
                            .size_full()
                            .border_2()
                            .border_color(appearance.surface()),
                    ),
            );
        }
        if self.scheduled {
            for ((page, drawn), from_tiles) in
                self.visible.iter().zip(drawn).zip(composited_from_tiles)
            {
                let Some(page) = page else { continue };
                if drawn || from_tiles {
                    if !self.loading {
                        page.model.update(cx, |model, _| model.resume_tiles());
                    }
                } else {
                    page.model.update(cx, |model, _| model.pause_tiles());
                }
                if !drawn {
                    page.atlas.borrow_mut().release(window);
                }
            }
        }
        let mut reader = div()
            .absolute()
            .inset_0()
            .right(px(panel_width))
            .bottom(px(chrome_bottom))
            .child(viewport_element);
        if let Some(error) = &appearance.diagnostic {
            reader = reader.child(theme_diagnostic(error, ink, appearance.surface()));
        }
        if let Some(placeholder) = self.placeholder_element(cx) {
            reader = reader.child(placeholder);
        } else if let Some(status) = self.status.as_deref() {
            reader = reader.child(
                div()
                    .absolute()
                    .top(px(toolbar_height))
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .flex()
                    .justify_center()
                    .items_center()
                    .child(
                        div()
                            .bg(appearance.surface())
                            .p_3()
                            .child(status.to_owned()),
                    ),
            );
        }
        if let Some(banner) = &self.plugin_banner {
            reader = reader.child(plugin_banner(
                banner.clone(),
                ink,
                appearance.surface(),
                toolbar_height,
            ));
        }
        if let Some(notice) = &self.notice {
            reader = reader.child(notice_toast(notice.text.clone(), ink, appearance.surface()));
        }
        if let Some(badge) = self.loupe_indicator(ink, appearance.surface(), toolbar_height) {
            reader = reader.child(badge);
        }
        #[cfg(target_os = "linux")]
        if let Some(transport) = self.video_transport(ink, appearance.surface(), cx) {
            reader = reader.child(transport);
        }
        let compact = theme::compact(size.width);
        let metrics = appearance.metrics();
        let probe = |region| self.inspector.probe(region);
        root.children(canvas_layer.map(canvas_bg::Layer::element))
            .child(reader)
            .child(
                appearance
                    .toolbar(
                        &self.title,
                        &self.progress,
                        size.width,
                        self.inspector.probes(),
                        cx,
                    )
                    // A right press here must never start a page gesture.
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Right, cx.listener(Self::button_released_away))
                    .on_key_down(cx.listener(Self::toolbar_key))
                    .children(self.sort_button(ink, compact, cx))
                    .children(self.page_list.button(ink, compact, metrics, cx))
                    .child(self.settings_button(cx))
                    .children(probe(token_inspector::Region::Toolbar)),
            )
            .children(
                self.page_slider_bar(
                    ink,
                    appearance.surface(),
                    page_slider::SliderColors::new(&appearance.theme),
                    (slider_placement, panel_width),
                    window,
                    cx,
                )
                .map(|bar| bar.children(probe(token_inspector::Region::PageSlider))),
            )
            .children(
                self.filmstrip_bar(
                    ink,
                    appearance.surface(),
                    filmstrip::FilmstripColors::new(&appearance.theme),
                    (panel_width, slider_height),
                    window,
                    cx,
                )
                .map(|bar| bar.children(probe(token_inspector::Region::Filmstrip))),
            )
            .children(self.slider_preview_popover(ink, appearance.surface(), panel_width, window))
            .children(
                self.page_list
                    .render(
                        ink,
                        appearance.surface(),
                        page_list::RowColors::new(&appearance.theme),
                        metrics,
                        window,
                        cx,
                    )
                    .map(|list| list.children(probe(token_inspector::Region::PageList))),
            )
            .children(
                self.history
                    .render(
                        ink,
                        appearance.surface(),
                        page_list::RowColors::new(&appearance.theme),
                        (dock.history_right, metrics),
                        window,
                        cx,
                    )
                    .map(|list| list.children(probe(token_inspector::Region::History))),
            )
            .children(self.effects_panel(
                effects::Paint {
                    ink,
                    surface: appearance.surface(),
                    rows: page_list::RowColors::new(&appearance.theme),
                },
                dock.effects_right,
                window,
                cx,
            ))
            .children(self.file_info.render(
                &file_info_pages,
                ink,
                appearance.surface(),
                dock.file_info_right,
                toolbar_height,
                cx,
            ))
            .children(self.token_inspector_panel(window, cx))
            .children(self.palette_overlay(window, cx))
            .children(self.quick_open_overlay(window, cx))
            .children(self.inspector_overlay(window, cx))
            .children(self.which_key_overlay(chrome_bottom))
            .children(self.gesture_hud_overlay(toolbar_height))
            .children(self.marquee_overlay(window))
            .child(accessibility::LiveRegion::new(self.announcer.spoken()))
    }
}

fn settings_invocation() -> Invocation {
    CommandId::OpenSettings
        .spec()
        .invocation(None)
        .expect("settings takes no argument")
}

fn sort_invocation(id: CommandId) -> Invocation {
    id.spec()
        .invocation(None)
        .expect("page sort takes no argument")
}

/// The notice's pill: the OSD colours every theme checks for contrast, low in
/// the view and beneath the pointer's reach, so the page stays visible.
fn notice_toast(text: SharedString, ink: Hsla, surface: Hsla) -> impl IntoElement {
    div()
        .id("reader-notice")
        .role(Role::Status)
        .aria_label(text.clone())
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(NOTICE_MARGIN))
        .flex()
        .justify_center()
        .child(
            div()
                .rounded_lg()
                .bg(surface)
                .text_color(ink)
                .px_5()
                .py_2()
                .text_size(px(18.0))
                .child(text),
        )
}

fn theme_diagnostic(error: &str, ink: Hsla, surface: Hsla) -> impl IntoElement {
    let message = gpui_kit::SharedString::from(format!("{error} · Kept the last valid theme"));
    div()
        .id("theme-diagnostic")
        .role(Role::Alert)
        .aria_label(message.clone())
        .absolute()
        .bottom_4()
        .left_4()
        .right_4()
        .rounded_md()
        .bg(surface)
        .border_1()
        .border_color(ink.opacity(theme::alpha::DIAGNOSTIC_BORDER))
        .px_4()
        .py_3()
        .text_size(px(14.0))
        .child(message)
}

/// The strip naming the unsigned plugins that run, under the toolbar.
fn plugin_banner(
    message: gpui_kit::SharedString,
    ink: Hsla,
    surface: Hsla,
    toolbar_height: f32,
) -> impl IntoElement {
    div()
        .id("plugin-banner")
        .role(Role::Status)
        .aria_label(message.clone())
        .absolute()
        .top(px(toolbar_height))
        .left_0()
        .right_0()
        .bg(surface)
        .border_b_1()
        .border_color(ink.opacity(theme::alpha::DIAGNOSTIC_BORDER))
        .px_4()
        .py_1()
        .text_size(px(13.0))
        .child(message)
}

#[cfg(test)]
mod composite_tiles_tests;
#[cfg(test)]
mod drag_action_tests;
#[cfg(test)]
mod i18n_tests;
#[cfg(test)]
mod input_tests;
#[cfg(test)]
mod pinch_tests;
#[cfg(test)]
mod prefetch_tests;
#[cfg(test)]
mod provisional_tests;
#[cfg(test)]
mod strip_slideshow_tests;
#[cfg(test)]
pub(crate) mod tests;
