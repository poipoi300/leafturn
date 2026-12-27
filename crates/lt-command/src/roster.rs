//! The reviewed Phase 1 command manifest.
//!
//! Preset metadata follows NeeView 46.3's CommandTable and command constructors
//! (MIT, commit 686a433). See RFC 0001 for the grouping and native defaults.

use std::fmt;

use lt_core::{
    book_setting::{PageMode, PageSortMode, ReadOrder},
    stretch::StretchCycle,
    strip::StripOrientation,
};

use crate::{
    Argument, ArgumentKind, Availability, Background, BookDirection, Checked, CommandSpec,
    Direction, LegacyBinding, LineBreakStop, OsdPolicy, ParameterSchema, ScrollPage, ScrollPattern,
    Stretch, ToggleMode, TurnDirection,
};

macro_rules! roster {
    ($(
        $id:ident => $name:literal, $title:literal, $availability:expr, $legacy:expr
        $(, $field:ident: $value:expr)*;
    )+) => {
        /// Stable identity of one registered Leafturn command.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[non_exhaustive]
        pub enum CommandId {
            $(#[doc = $title] $id,)+
        }

        static COMMANDS: &[CommandSpec] = &[
            $(CommandSpec {
                id: CommandId::$id,
                title: $title,
                availability: $availability,
                legacy: $legacy,
                $($field: $value,)*
                ..DEFAULT_SPEC
            },)+
        ];

        impl CommandId {
            /// All Phase 1 actions, in manifest order.
            pub const fn all() -> &'static [CommandSpec] {
                COMMANDS
            }

            /// Parse a canonical, case-sensitive dotted ID.
            pub fn from_dotted(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$id),)+
                    _ => None,
                }
            }

            /// Canonical, case-sensitive dotted ID.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$id => $name,)+
                }
            }

            /// Metadata registered for this ID.
            pub const fn spec(self) -> &'static CommandSpec {
                &COMMANDS[self as usize]
            }
        }
    };
}

impl fmt::Display for CommandId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

const DEFAULT_SPEC: CommandSpec = CommandSpec {
    id: CommandId::OpenBook,
    title: "",
    availability: Availability::Always,
    legacy: &[],
    pair: None,
    parameters: ParameterSchema::None,
    checked_state: Checked::None,
    osd: OsdPolicy::Never,
    native_shortcut: None,
};

macro_rules! nv {
    ($name:literal $(, $field:ident: $value:expr)* $(,)?) => {
        LegacyBinding {
            name: $name,
            $($field: $value,)*
            ..EMPTY_BINDING
        }
    };
}

const EMPTY_BINDING: LegacyBinding = LegacyBinding {
    name: "",
    shortcut: "",
    touch: "",
    mouse_gesture: "",
    parameter_type: None,
    parameter_owner: None,
    show_message: false,
    type_b: None,
    type_c: None,
    reader_drop: "",
    argument: None,
};

const REVERSIBLE: ParameterSchema = ParameterSchema::Optional(Argument::Reversible(true));
const STRETCH_PRESET: ParameterSchema = ParameterSchema::Optional(Argument::StretchToggle(false));
const TOGGLE: ParameterSchema = ParameterSchema::Optional(Argument::Toggle(ToggleMode::Toggle));
const SCROLL_PAGE: ParameterSchema = ParameterSchema::Optional(Argument::ScrollPage(ScrollPage {
    reversible: true,
    pattern: ScrollPattern::NType,
    fraction: 1.0,
    end_margin: 10.0,
    stop_seconds: 0.0,
    stop_at: LineBreakStop::Line,
    pages_as_one: false,
}));
const ZOOM: ParameterSchema = ParameterSchema::Optional(Argument::Zoom {
    fraction: 0.2,
    snap_to_default: true,
});
const ROTATE: ParameterSchema = ParameterSchema::Optional(Argument::Rotate {
    degrees: 45,
    stretch: false,
});

const fn pan(direction: Direction) -> Option<Argument> {
    Some(Argument::Pan {
        direction,
        fraction: 0.25,
        allow_cross_scroll: true,
    })
}

/// A shortcut that uses the platform's command key on macOS, where NeeView's
/// Ctrl shortcut stays listed beside it. Elsewhere Ctrl is all there is.
macro_rules! macos_command {
    ($name:ident, $shortcut:literal) => {
        #[cfg(target_os = "macos")]
        const $name: Option<&str> = Some($shortcut);
        #[cfg(not(target_os = "macos"))]
        const $name: Option<&str> = None;
    };
}

macos_command!(OPEN_BOOK_MACOS, "Meta+O");
macos_command!(BOOKMARK_MACOS, "Meta+D");
macos_command!(SAVE_IMAGE_MACOS, "Meta+S");

/// Ctrl and Shift with a key, or Command and Shift on macOS.
const CLOSE_BOOK: &str = if cfg!(target_os = "macos") {
    "Meta+Shift+W"
} else {
    "Ctrl+Shift+W"
};

/// Zoom in on the equals key and on the plus key. The window system names a
/// shifted symbol by the symbol on one platform and by its base key with
/// Shift held on another, so each spelling is listed.
const ZOOM_IN: &str = "=,Plus,Shift+=";
/// Zoom out on the minus key and on the underscore key, spelled the same
/// ways.
const ZOOM_OUT: &str = "Minus,_,Shift+Minus";

use Availability::{
    Always, Book, Close, Filmstrip, Fullscreen, Jump, Loupe, LoupeActive, Pages, Parent,
    ReadyWindow, Reload, Sibling, Slider, SlideshowPause, SlideshowToggle, Turn, Window,
};

roster! {
    OpenBook => "book.open", "Open book", Window, &[nv!("LoadAs", shortcut: "Ctrl+O")],
        native_shortcut: OPEN_BOOK_MACOS;
    ExportImageAs => "file.export-image-as", "Save image as", Pages, &[
        nv!("ExportImageAs", shortcut: "Ctrl+S", parameter_type: Some("ExportImageAs")),
    ],
        native_shortcut: SAVE_IMAGE_MACOS;
    ExportViewAs => "file.export-view-as", "Save view as", Pages, &[];
    ReloadBook => "book.reload", "Reload book", Reload, &[nv!("ReLoad", mouse_gesture: "UD")],
        native_shortcut: Some("F5");
    CloseBook => "book.close", "Close book", Close, &[nv!("Unload")],
        native_shortcut: Some(CLOSE_BOOK);
    PreviousBook => "book.previous", "Previous book", Sibling(BookDirection::Previous), &[
        nv!("PrevBook", shortcut: "Up", mouse_gesture: "LU", reader_drop: "Up"),
    ],
        native_shortcut: Some("Alt+PageUp");
    NextBook => "book.next", "Next book", Sibling(BookDirection::Next), &[
        nv!("NextBook", shortcut: "Down", mouse_gesture: "LD", reader_drop: "Down"),
    ],
        native_shortcut: Some("Alt+PageDown");
    ParentBook => "book.parent", "Open parent folder", Parent, &[nv!("MoveToParentBook", shortcut: "Alt+Up")];
    BookmarkToggle => "bookmark.toggle", "Toggle bookmark", Availability::Bookmark, &[
        nv!("ToggleBookmark", shortcut: "Ctrl+D", show_message: true, parameter_type: Some("ToggleBookmark")),
    ],
        native_shortcut: BOOKMARK_MACOS,
        parameters: TOGGLE,
        checked_state: Checked::Bookmark,
        osd: OsdPolicy::Always;
    PlaylistPageToggle => "playlist.page.toggle", "Toggle page in playlist", Availability::Playlist, &[
        nv!("TogglePlaylistItem", shortcut: "Ctrl+M", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::PlaylistPage,
        osd: OsdPolicy::Always;
    PreviousPlaylistMark => "playlist.mark.previous", "Previous playlist page in book", Availability::PlaylistMark, &[
        nv!("PrevPlaylistItemInBook", parameter_type: Some("MovePlaylistItemInBook")),
    ];
    NextPlaylistMark => "playlist.mark.next", "Next playlist page in book", Availability::PlaylistMark, &[
        nv!("NextPlaylistItemInBook", parameter_type: Some("MovePlaylistItemInBook"), parameter_owner: Some("PrevPlaylistItemInBook")),
    ];
    PreviousPage => "page.previous", "Previous page", Turn(TurnDirection::Previous), &[
        nv!("PrevPage", shortcut: "Right,RightClick", mouse_gesture: "R", touch: "TouchR1,TouchR2", parameter_type: Some("Reversible"), type_b: Some("Right,WheelUp"), type_c: Some("Right,RightClick"), reader_drop: "Left,Right"),
    ],
        parameters: REVERSIBLE,
        pair: Some(CommandId::NextPage),
        native_shortcut: Some("PageUp");
    NextPage => "page.next", "Next page", Turn(TurnDirection::Next), &[
        nv!("NextPage", shortcut: "Left,LeftClick", mouse_gesture: "L", touch: "TouchL1,TouchL2", parameter_type: Some("Reversible"), parameter_owner: Some("PrevPage"), type_b: Some("Left,WheelDown"), type_c: Some("Left,LeftClick"), reader_drop: "Left,Right"),
    ],
        parameters: REVERSIBLE,
        pair: Some(CommandId::PreviousPage),
        native_shortcut: Some("PageDown");
    PageLeft => "page.left", "Turn left", Turn(TurnDirection::Left), &[],
        native_shortcut: Some("Left");
    PageRight => "page.right", "Turn right", Turn(TurnDirection::Right), &[],
        native_shortcut: Some("Right");
    PreviousOnePage => "page.step.previous", "Step back one page", Turn(TurnDirection::Previous), &[
        nv!("PrevOnePage", mouse_gesture: "LR", parameter_type: Some("Reversible")),
    ],
        parameters: REVERSIBLE,
        pair: Some(CommandId::NextOnePage);
    NextOnePage => "page.step.next", "Step forward one page", Turn(TurnDirection::Next), &[
        nv!("NextOnePage", mouse_gesture: "RL", parameter_type: Some("Reversible"), parameter_owner: Some("PrevOnePage")),
    ],
        parameters: REVERSIBLE,
        pair: Some(CommandId::PreviousOnePage);
    PreviousScrollPage => "page.scroll.previous", "Scroll towards previous page", Pages, &[
        nv!("PrevScrollPage", shortcut: "WheelUp", parameter_type: Some("ScrollPage"), type_b: Some(""), type_c: Some("")),
    ],
        parameters: SCROLL_PAGE,
        pair: Some(CommandId::NextScrollPage);
    NextScrollPage => "page.scroll.next", "Scroll towards next page", Pages, &[
        nv!("NextScrollPage", shortcut: "WheelDown", parameter_type: Some("ScrollPage"), parameter_owner: Some("PrevScrollPage"), type_b: Some(""), type_c: Some("")),
    ],
        parameters: SCROLL_PAGE,
        pair: Some(CommandId::PreviousScrollPage);
    FirstPage => "page.first", "First page", Pages, &[
        nv!("FirstPage", shortcut: "Ctrl+Right", mouse_gesture: "UR", parameter_type: Some("Reversible")),
    ],
        parameters: REVERSIBLE,
        pair: Some(CommandId::LastPage),
        native_shortcut: Some("Home");
    LastPage => "page.last", "Last page", Pages, &[
        nv!("LastPage", shortcut: "Ctrl+Left", mouse_gesture: "UL", parameter_type: Some("Reversible"), parameter_owner: Some("FirstPage")),
    ],
        parameters: REVERSIBLE,
        pair: Some(CommandId::FirstPage),
        native_shortcut: Some("End");
    JumpPage => "page.jump", "Jump to page", Jump, &[nv!("JumpPage")],
        parameters: ParameterSchema::Required(ArgumentKind::PageNumber);
    TogglePageMode => "page.mode.toggle", "Toggle page mode", Book, &[
        nv!("TogglePageMode", show_message: true, parameter_type: Some("TogglePageMode")),
    ],
        parameters: ParameterSchema::Optional(Argument::PageModeLoop(true)),
        native_shortcut: Some("S"),
        osd: OsdPolicy::WhenChromeHidden;
    CyclePageModeReverse => "page.mode.toggle-reverse", "Cycle page mode backward", Book, &[
        nv!("TogglePageModeReverse", show_message: true, parameter_type: Some("TogglePageMode"), parameter_owner: Some("TogglePageMode")),
    ],
        parameters: ParameterSchema::Optional(Argument::PageModeLoop(true)),
        osd: OsdPolicy::WhenChromeHidden;
    ResetPageSettings => "page.settings.reset", "Restore default page settings", Book, &[
        nv!("SetDefaultPageSetting", show_message: true),
    ],
        osd: OsdPolicy::WhenChromeHidden;
    SetSinglePage => "page.mode.single", "Single page", Book, &[
        nv!("SetPageModeOne", shortcut: "Ctrl+1", mouse_gesture: "RU", show_message: true),
    ],
        checked_state: Checked::PageMode(PageMode::SinglePage),
        osd: OsdPolicy::WhenChromeHidden;
    SetFacingPages => "page.mode.facing", "Facing pages", Book, &[
        nv!("SetPageModeTwo", shortcut: "Ctrl+2", mouse_gesture: "RD", show_message: true),
    ],
        checked_state: Checked::PageMode(PageMode::WidePage),
        osd: OsdPolicy::WhenChromeHidden;
    ToggleReadOrder => "reading.order.toggle", "Reverse reading order", Book, &[nv!("ToggleBookReadOrder", show_message: true)],
        osd: OsdPolicy::WhenChromeHidden;
    SetReadOrder => "reading.order.set", "Set reading order", Book, &[
        nv!("SetBookReadOrderLeft", show_message: true, argument: Some(Argument::ReadOrder(ReadOrder::LeftToRight))),
        nv!("SetBookReadOrderRight", show_message: true, argument: Some(Argument::ReadOrder(ReadOrder::RightToLeft))),
    ],
        parameters: ParameterSchema::Required(ArgumentKind::ReadOrder),
        checked_state: Checked::ReadOrder,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleWidePages => "page.wide.toggle", "Toggle wide pages", Availability::PageMode(PageMode::WidePage), &[
        nv!("ToggleIsSupportedWidePage", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::WidePage,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleDividePages => "page.divide.toggle", "Toggle divided pages", Availability::PageMode(PageMode::SinglePage), &[
        nv!("ToggleIsSupportedDividePage", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::DividePage,
        osd: OsdPolicy::WhenChromeHidden;
    TogglePageSort => "page.sort.toggle", "Toggle page sort order", Book, &[nv!("ToggleSortMode", show_message: true)],
        native_shortcut: Some("O"),
        osd: OsdPolicy::WhenChromeHidden;
    SortPagesByEntry => "page.sort.entry", "Sort pages by entry", Book, &[nv!("SetSortModeEntry", show_message: true)],
        checked_state: Checked::PageSort(PageSortMode::Entry),
        native_shortcut: Some("1"),
        osd: OsdPolicy::WhenChromeHidden;
    SortPagesByName => "page.sort.filename", "Sort pages by filename", Book, &[nv!("SetSortModeFileName", show_message: true)],
        checked_state: Checked::PageSort(PageSortMode::FileName),
        native_shortcut: Some("2"),
        osd: OsdPolicy::WhenChromeHidden;
    SortPagesByNameDescending => "page.sort.filename-descending", "Sort pages by filename descending", Book, &[
        nv!("SetSortModeFileNameDescending", show_message: true),
    ],
        checked_state: Checked::PageSort(PageSortMode::FileNameDescending),
        osd: OsdPolicy::WhenChromeHidden;
    CycleStretch => "view.stretch.toggle", "Cycle stretch mode", Pages, &[
        nv!("ToggleStretchMode", shortcut: "LeftButton+WheelDown", show_message: true, parameter_type: Some("ToggleStretchMode")),
    ],
        parameters: ParameterSchema::Optional(Argument::StretchCycle(StretchCycle::ALL)),
        native_shortcut: Some("Z"),
        osd: OsdPolicy::WhenChromeHidden;
    CycleStretchReverse => "view.stretch.toggle-reverse", "Cycle stretch mode backward", Pages, &[
        nv!("ToggleStretchModeReverse", shortcut: "LeftButton+WheelUp", show_message: true, parameter_type: Some("ToggleStretchMode"), parameter_owner: Some("ToggleStretchMode")),
    ],
        parameters: ParameterSchema::Optional(Argument::StretchCycle(StretchCycle::ALL)),
        osd: OsdPolicy::WhenChromeHidden;
    ToggleStretchEnlarge => "view.stretch.enlarge-toggle", "Allow stretch to enlarge", ReadyWindow, &[
        nv!("ToggleStretchAllowScaleUp", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::StretchEnlarge,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleStretchReduce => "view.stretch.reduce-toggle", "Allow stretch to reduce", ReadyWindow, &[
        nv!("ToggleStretchAllowScaleDown", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::StretchReduce,
        osd: OsdPolicy::WhenChromeHidden;
    ActualSize => "view.stretch.actual", "Actual size", Pages, &[nv!("SetStretchModeNone", show_message: true)],
        checked_state: Checked::Stretch(Stretch::ActualSize),
        native_shortcut: Some("0"),
        osd: OsdPolicy::WhenChromeHidden;
    FitToWindow => "view.stretch.fit", "Fit to window", Pages, &[
        nv!("SetStretchModeUniform", show_message: true, parameter_type: Some("StretchMode")),
    ],
        parameters: STRETCH_PRESET,
        checked_state: Checked::Stretch(Stretch::Fit),
        native_shortcut: Some("F"),
        osd: OsdPolicy::WhenChromeHidden;
    FillWindow => "view.stretch.fill", "Fill window", Pages, &[
        nv!("SetStretchModeUniformToFill", show_message: true, parameter_type: Some("StretchMode"), parameter_owner: Some("SetStretchModeUniform")),
    ],
        parameters: STRETCH_PRESET,
        checked_state: Checked::Stretch(Stretch::Fill),
        osd: OsdPolicy::WhenChromeHidden;
    FitToArea => "view.stretch.area", "Match window area", Pages, &[
        nv!("SetStretchModeUniformToSize", show_message: true, parameter_type: Some("StretchMode"), parameter_owner: Some("SetStretchModeUniform")),
    ],
        parameters: STRETCH_PRESET,
        checked_state: Checked::Stretch(Stretch::MatchArea),
        osd: OsdPolicy::WhenChromeHidden;
    FitToHeight => "view.stretch.height", "Fit height", Pages, &[
        nv!("SetStretchModeUniformToVertical", show_message: true, parameter_type: Some("StretchMode"), parameter_owner: Some("SetStretchModeUniform")),
    ],
        parameters: STRETCH_PRESET,
        checked_state: Checked::Stretch(Stretch::FitHeight),
        osd: OsdPolicy::WhenChromeHidden;
    FitToWidth => "view.stretch.width", "Fit width", Pages, &[
        nv!("SetStretchModeUniformToHorizontal", show_message: true, parameter_type: Some("StretchMode"), parameter_owner: Some("SetStretchModeUniform")),
    ],
        parameters: STRETCH_PRESET,
        checked_state: Checked::Stretch(Stretch::FitWidth),
        osd: OsdPolicy::WhenChromeHidden;
    RefitView => "view.refit", "Reapply stretch mode", Pages, &[nv!("ViewScaleStretch")],
        native_shortcut: Some("R");
    PanView => "view.pan", "Pan page", Pages, &[
        nv!("ViewScrollUp", parameter_type: Some("ViewScroll"), type_c: Some("WheelUp"), argument: pan(Direction::Up)),
        nv!("ViewScrollDown", parameter_type: Some("ViewScroll"), parameter_owner: Some("ViewScrollUp"), type_c: Some("WheelDown"), argument: pan(Direction::Down)),
        nv!("ViewScrollLeft", parameter_type: Some("ViewScroll"), parameter_owner: Some("ViewScrollUp"), argument: pan(Direction::Left)),
        nv!("ViewScrollRight", parameter_type: Some("ViewScroll"), parameter_owner: Some("ViewScrollUp"), argument: pan(Direction::Right)),
    ],
        parameters: ParameterSchema::Required(ArgumentKind::Pan);
    ZoomIn => "view.zoom.in", "Zoom in", Pages, &[
        nv!("ViewScaleUp", shortcut: "RightButton+WheelUp", parameter_type: Some("ViewScale")),
    ],
        native_shortcut: Some(ZOOM_IN),
        parameters: ZOOM;
    ZoomOut => "view.zoom.out", "Zoom out", Pages, &[
        nv!("ViewScaleDown", shortcut: "RightButton+WheelDown", parameter_type: Some("ViewScale"), parameter_owner: Some("ViewScaleUp")),
    ],
        native_shortcut: Some(ZOOM_OUT),
        parameters: ZOOM;
    BaseScaleUp => "view.base-scale.up", "Increase base scale", Pages, &[
        nv!("ViewBaseScaleUp", parameter_type: Some("ViewScale")),
    ],
        parameters: ZOOM;
    BaseScaleDown => "view.base-scale.down", "Decrease base scale", Pages, &[
        nv!("ViewBaseScaleDown", parameter_type: Some("ViewScale"), parameter_owner: Some("ViewBaseScaleUp")),
    ],
        parameters: ZOOM;
    ResetView => "view.reset", "Reset view", Pages, &[nv!("ViewReset")],
        native_shortcut: Some("Shift+R");
    RotateLeft => "view.rotate.left", "Rotate left", Pages, &[
        nv!("ViewRotateLeft", parameter_type: Some("ViewRotate")),
    ],
        native_shortcut: Some("["),
        parameters: ROTATE;
    RotateRight => "view.rotate.right", "Rotate right", Pages, &[
        nv!("ViewRotateRight", parameter_type: Some("ViewRotate"), parameter_owner: Some("ViewRotateLeft")),
    ],
        native_shortcut: Some("]"),
        parameters: ROTATE;
    FlipHorizontal => "view.flip.horizontal", "Flip horizontally", Pages, &[
        nv!("ToggleViewFlipHorizontal", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::FlipHorizontal;
    FlipVertical => "view.flip.vertical", "Flip vertically", Pages, &[
        nv!("ToggleViewFlipVertical", parameter_type: Some("Toggle")),
    ],
        native_shortcut: Some("V"),
        parameters: TOGGLE,
        checked_state: Checked::FlipVertical;
    Fullscreen => "window.fullscreen", "Fullscreen", Fullscreen, &[
        nv!("ToggleFullScreen", shortcut: "F11", mouse_gesture: "U", parameter_type: Some("Toggle")),
        nv!("SetFullScreen", argument: Some(Argument::Toggle(ToggleMode::On))),
        nv!("CancelFullScreen", argument: Some(Argument::Toggle(ToggleMode::Off))),
    ],
        parameters: TOGGLE,
        checked_state: Checked::Fullscreen;
    MaximizeWindow => "window.maximize", "Toggle maximized window", Window, &[nv!("ToggleWindowMaximize")],
        checked_state: Checked::Maximized;
    FocusReader => "window.focus.reader", "Focus page", Window, &[
        nv!("FocusMainView", parameter_type: Some("FocusMainView")),
    ],
        parameters: ParameterSchema::Optional(Argument::Focus { close_panels: false, toggle: true });
    CloseApplication => "app.close", "Close application", Always, &[nv!("CloseApplication")];
    OpenSettings => "app.settings", "Open settings", Always, &[nv!("OpenOptionsWindow")],
        native_shortcut: Some("Ctrl+OemComma,Ctrl+K S");
    CommandPalette => "app.palette", "Command palette", Window, &[],
        native_shortcut: Some("Ctrl+Shift+P,Ctrl+K P");
    TogglePageList => "panel.page-list.toggle", "Toggle page list", Window, &[
        nv!("ToggleVisiblePageList", shortcut: "P", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::PageList;
    TogglePageSlider => "panel.page-slider.toggle", "Toggle page slider", Window, &[
        nv!("ToggleVisiblePageSlider", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::Slider;
    ToggleHidePageSlider => "panel.page-slider.hide-toggle", "Toggle page slider auto-hide", Slider, &[
        nv!("ToggleHidePageSlider"),
    ],
        checked_state: Checked::HidePageSlider;
    ToggleHistory => "panel.history.toggle", "Toggle recent books", Window, &[
        nv!("ToggleVisibleHistoryList", shortcut: "H", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::History;
    ToggleFileInfo => "panel.file-info.toggle", "Toggle file info", Window, &[
        nv!("ToggleVisibleFileInfo", shortcut: "I", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::FileInfo;
    ToggleFilmstrip => "panel.filmstrip.toggle", "Toggle filmstrip", Window, &[
        nv!("ToggleVisibleFilmStrip", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::Filmstrip;
    ToggleHideFilmstrip => "panel.filmstrip.hide-toggle", "Toggle filmstrip auto-hide", Filmstrip, &[
        nv!("ToggleHideFilmStrip", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::HideFilmstrip;
    SetBackground => "view.background.set", "Set canvas background", Window, &[
        nv!("SetBackgroundBlack", show_message: true, argument: Some(Argument::Background(Background::Black))),
        nv!("SetBackgroundWhite", show_message: true, argument: Some(Argument::Background(Background::White))),
        nv!("SetBackgroundAuto", show_message: true, argument: Some(Argument::Background(Background::Auto))),
        nv!("SetBackgroundCheck", show_message: true, argument: Some(Argument::Background(Background::Check))),
        nv!("SetBackgroundCheckDark", show_message: true, argument: Some(Argument::Background(Background::CheckDark))),
        nv!("SetBackgroundCustom", show_message: true, argument: Some(Argument::Background(Background::Custom))),
    ],
        parameters: ParameterSchema::Required(ArgumentKind::Background),
        checked_state: Checked::Background,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleBackground => "view.background.toggle", "Next canvas background", Window, &[
        nv!("ToggleBackground", show_message: true),
    ],
        osd: OsdPolicy::WhenChromeHidden;
    TokenInspector => "app.token-inspector", "Toggle token inspector", Window, &[],
        checked_state: Checked::TokenInspector;
    ToggleEffects => "effect.toggle", "Toggle effects", Window, &[
        nv!("ToggleEffect", shortcut: "Ctrl+E", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::Effects,
        osd: OsdPolicy::Always;
    NextEffectProfile => "effect.profile.next", "Next effect profile", Window, &[
        nv!("NextEffectProfile", show_message: true),
    ],
        osd: OsdPolicy::Always;
    PreviousEffectProfile => "effect.profile.previous", "Previous effect profile", Window, &[
        nv!("PrevEffectProfile", show_message: true),
    ],
        osd: OsdPolicy::Always;
    SetEffectProfile => "effect.profile.set", "Set effect profile", Availability::EffectProfile, &[
        nv!("SetEffectProfile", show_message: true, parameter_type: Some("SetEffectProfile")),
    ],
        parameters: ParameterSchema::Optional(Argument::EffectProfile(0)),
        osd: OsdPolicy::Always;
    ToggleEffectsPanel => "panel.effects.toggle", "Toggle effects panel", Window, &[
        nv!("ToggleVisibleEffectInfo", shortcut: "E", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::EffectsPanel;
    QuickOpen => "app.quick-open", "Quick open", Window, &[],
        native_shortcut: Some("Ctrl+G,Ctrl+K O");
    BindingInspector => "app.binding-inspector", "Binding inspector", Window, &[],
        native_shortcut: Some("Ctrl+K I");
    ToggleLoupe => "view.loupe.toggle", "Toggle loupe", Loupe, &[
        nv!("ToggleIsLoupe", parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::Loupe;
    LoupeOn => "view.loupe.on", "Enable loupe", Loupe, &[nv!("LoupeOn")],
        checked_state: Checked::Loupe;
    LoupeOff => "view.loupe.off", "Disable loupe", Loupe, &[nv!("LoupeOff")];
    LoupeScaleUp => "view.loupe.zoom.in", "Loupe zoom in", LoupeActive, &[nv!("LoupeScaleUp")];
    LoupeScaleDown => "view.loupe.zoom.out", "Loupe zoom out", LoupeActive, &[nv!("LoupeScaleDown")];
    SceneOrbitLeft => "scene.orbit.left", "Orbit left", Pages, &[];
    SceneOrbitRight => "scene.orbit.right", "Orbit right", Pages, &[];
    SceneOrbitUp => "scene.orbit.up", "Orbit up", Pages, &[];
    SceneOrbitDown => "scene.orbit.down", "Orbit down", Pages, &[];
    ScenePanLeft => "scene.pan.left", "Pan scene left", Pages, &[];
    ScenePanRight => "scene.pan.right", "Pan scene right", Pages, &[];
    ScenePanUp => "scene.pan.up", "Pan scene up", Pages, &[];
    ScenePanDown => "scene.pan.down", "Pan scene down", Pages, &[];
    SceneZoomIn => "scene.zoom.in", "Zoom scene in", Pages, &[];
    SceneZoomOut => "scene.zoom.out", "Zoom scene out", Pages, &[];
    SceneCameraReset => "scene.camera.reset", "Reset scene camera", Pages, &[];
    ToggleStripMode => "view.strip.toggle", "Continuous strip mode", Book, &[
        nv!("ToggleIsPanorama", show_message: true),
    ],
        checked_state: Checked::StripMode,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleStripOrientation => "view.strip.orientation.toggle", "Toggle strip orientation", Book, &[
        nv!("TogglePageOrientation", show_message: true),
    ],
        osd: OsdPolicy::WhenChromeHidden;
    SetStripOrientation => "view.strip.orientation.set", "Set strip orientation", Book, &[
        nv!("SetPageOrientationHorizontal", show_message: true, argument: Some(Argument::StripOrientation(StripOrientation::Horizontal))),
        nv!("SetPageOrientationVertical", show_message: true, argument: Some(Argument::StripOrientation(StripOrientation::Vertical))),
    ],
        parameters: ParameterSchema::Required(ArgumentKind::StripOrientation),
        checked_state: Checked::StripOrientation,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleSpreadShift => "spread.shift", "Shift spread alignment", Book, &[
        nv!("ToggleIsSupportedSingleFirstPage", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::SpreadShift,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleSingleLastPage => "spread.single-last.toggle", "Show last page alone", Availability::PageMode(PageMode::WidePage), &[
        nv!("ToggleIsSupportedSingleLastPage", show_message: true, parameter_type: Some("Toggle")),
    ],
        parameters: TOGGLE,
        checked_state: Checked::SingleLastPage,
        osd: OsdPolicy::WhenChromeHidden;
    ToggleSlideshow => "slideshow.toggle", "Toggle slideshow", SlideshowToggle, &[
        nv!("ToggleSlideShow", shortcut: "F5", show_message: true, parameter_type: Some("Toggle"), reader_drop: "F5"),
    ],
        parameters: TOGGLE,
        checked_state: Checked::Slideshow,
        osd: OsdPolicy::Always;
    PlaySlideshow => "slideshow.play", "Play slideshow", Pages, &[],
        checked_state: Checked::Slideshow,
        osd: OsdPolicy::Always;
    PauseSlideshow => "slideshow.pause", "Pause slideshow", SlideshowPause, &[],
        osd: OsdPolicy::Always;
}
