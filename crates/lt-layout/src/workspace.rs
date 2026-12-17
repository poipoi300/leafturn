//! Workspaces: one layout per window state, and the four built-in presets.
//!
//! A workspace remembers a [`StateLayout`] for each [`WindowState`], so the
//! docks, edges and bars of a fullscreen window can differ from those of a
//! normal one, and switching back restores each. A layout also says whether
//! its state is NeeView's auto-hide mode (`Window.IsAutoHideIn…`), which the
//! page slider and other "hide in auto-hide mode" chrome follow.
//!
//! The presets are where a workspace starts and what it falls back to when
//! its saved layout is unreadable. *NeeView Classic* follows NeeView 46.3's
//! default docks (`NeeView/SidePanels/CustomLayoutPanelManager.cs`) and
//! auto-hide defaults (`NeeView/Config/AutoHideConfig.cs`,
//! `NeeView/Config/WindowConfig.cs`, `NeeView/Config/PanelsConfig.cs`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::bars::{Bar, BarId, BarItem, Bars};
use crate::dock::{Axis, DockTree, Slot};
use crate::geometry::{Edge, Point, Rect, Size};
use crate::monitors::{MonitorId, WindowPlacement, WindowState};
use crate::panel::PanelKind;
use crate::reveal::RevealMode;
use crate::window::{
    Dock, DockSide, EdgeSetting, Layout, Reader, WindowContent, WindowId, WindowLayout,
};

/// The identity of the reader window a preset opens.
pub const MAIN_WINDOW: &str = "main";

/// The size of a new reader window, in logical pixels, before the monitor
/// clamps it: a window the application opens on its own, and the window of a
/// preset no saved layout has resized.
pub const DEFAULT_WINDOW_SIZE: Size = Size::new(900.0, 720.0);

/// NeeView's `Panels.LeftPanelWidth` and `RightPanelWidth`.
const NEEVIEW_PANEL_WIDTH: f32 = 300.0;

/// One window state's layout.
#[derive(Clone, Debug, PartialEq)]
pub struct StateLayout {
    /// Whether this window state is NeeView's auto-hide mode
    /// (`Window.IsAutoHideInNormal`, `IsAutoHideInMaximized`,
    /// `IsAutoHideInFullScreen`). Chrome that hides in auto-hide mode, such as
    /// the page slider under `Slider.IsHidePageSliderInAutoHideMode`, hides
    /// while the window is in a state whose layout sets it.
    pub auto_hide: bool,
    /// The windows.
    pub layout: Layout,
}

/// A built-in workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Preset {
    /// NeeView 46.3's arrangement: the bookshelf, folder tree, page list and
    /// history on the left, file info, navigator, bookmarks and playlists on
    /// the right, side bars of panel buttons, and every edge hiding itself
    /// in fullscreen.
    #[serde(rename = "neeview-classic")]
    NeeViewClassic,
    /// The page alone: every edge hides until the pointer reaches it, and the
    /// window is in auto-hide mode in every state.
    #[serde(rename = "reader")]
    Reader,
    /// Library first: the folder tree above the bookshelf, file info beside
    /// the page and recent books below it.
    #[serde(rename = "browser")]
    Browser,
    /// Curating: the bookshelf, bookmarks and playlists side by side, and the
    /// page list and history below the page.
    #[serde(rename = "organiser")]
    Organiser,
}

impl Preset {
    /// Every preset, in the order the workspace switcher lists them.
    pub const ALL: [Self; 4] = [
        Self::NeeViewClassic,
        Self::Reader,
        Self::Browser,
        Self::Organiser,
    ];

    /// The identifier in file names and the workspace file.
    pub const fn id(self) -> &'static str {
        match self {
            Self::NeeViewClassic => "neeview-classic",
            Self::Reader => "reader",
            Self::Browser => "browser",
            Self::Organiser => "organiser",
        }
    }

    /// The preset an identifier names.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.id() == id)
    }

    /// The name the workspace switcher shows.
    pub const fn title(self) -> &'static str {
        match self {
            Self::NeeViewClassic => "NeeView Classic",
            Self::Reader => "Reader",
            Self::Browser => "Browser",
            Self::Organiser => "Organiser",
        }
    }

    /// Whether `state` is auto-hide mode in this preset: NeeView's defaults,
    /// except that *Reader* hides its chrome in every state.
    pub const fn auto_hide(self, state: WindowState) -> bool {
        match self {
            Self::Reader => true,
            _ => state.default_auto_hide(),
        }
    }

    /// The preset's reader window for `state`.
    pub fn reader(self, state: WindowState) -> Reader {
        use PanelKind::{
            BookmarkList, Bookshelf, FileInfo, FolderTree, History, Navigator, PageList, Playlists,
            Viewer,
        };
        let mut reader = Reader::new(tabs(&[Viewer]));
        let menu = Bar::new(bar_id("menu"), [BarItem::Workspaces]);
        let hide_all = state == WindowState::Fullscreen;
        match self {
            Self::NeeViewClassic => {
                let left = [Bookshelf, FolderTree, PageList, History];
                let right = [FileInfo, Navigator, BookmarkList, Playlists];
                reader.docks = BTreeMap::from([
                    (DockSide::Left, dock(tabs(&left), NEEVIEW_PANEL_WIDTH, true)),
                    (
                        DockSide::Right,
                        dock(tabs(&right), NEEVIEW_PANEL_WIDTH, false),
                    ),
                ]);
                reader.bars = Bars::new()
                    .with(Edge::Top, menu)
                    .with(Edge::Left, launchers("side-left", &left))
                    .with(Edge::Right, launchers("side-right", &right));
            }
            Self::Reader => {
                reader.docks = BTreeMap::from([(
                    DockSide::Right,
                    dock(tabs(&[PageList, Navigator]), 280.0, false),
                )]);
                reader.bars = Bars::new().with(Edge::Top, menu).with(
                    Edge::Right,
                    launchers("side-right", &[PageList, Navigator, History]),
                );
            }
            Self::Browser => {
                let left = DockTree::Split {
                    axis: Axis::Vertical,
                    slots: vec![
                        Slot {
                            weight: 1.0,
                            node: tabs(&[FolderTree]),
                        },
                        Slot {
                            weight: 2.0,
                            node: tabs(&[Bookshelf]),
                        },
                    ],
                };
                reader.docks = BTreeMap::from([
                    (DockSide::Left, dock(left, 360.0, true)),
                    (
                        DockSide::Right,
                        dock(tabs(&[FileInfo, Navigator]), 280.0, true),
                    ),
                    (DockSide::Bottom, dock(tabs(&[History]), 180.0, true)),
                ]);
                reader.bars = Bars::new()
                    .with(Edge::Top, menu)
                    .with(
                        Edge::Left,
                        launchers("side-left", &[FolderTree, Bookshelf, History]),
                    )
                    .with(Edge::Right, launchers("side-right", &[FileInfo, Navigator]));
            }
            Self::Organiser => {
                let right =
                    DockTree::split(Axis::Vertical, [tabs(&[BookmarkList]), tabs(&[Playlists])]);
                reader.docks = BTreeMap::from([
                    (
                        DockSide::Left,
                        dock(tabs(&[Bookshelf, FolderTree]), 320.0, true),
                    ),
                    (DockSide::Right, dock(right, 320.0, true)),
                    (
                        DockSide::Bottom,
                        dock(tabs(&[PageList, History]), 200.0, true),
                    ),
                ]);
                reader.bars = Bars::new()
                    .with(Edge::Top, menu)
                    .with(Edge::Left, launchers("side-left", &[Bookshelf, FolderTree]))
                    .with(
                        Edge::Right,
                        launchers("side-right", &[BookmarkList, Playlists, FileInfo]),
                    );
            }
        }
        if hide_all || self == Self::Reader {
            reader.edges = [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right]
                .into_iter()
                .map(|edge| {
                    (
                        edge,
                        EdgeSetting {
                            mode: RevealMode::AutoHide,
                            ..EdgeSetting::default()
                        },
                    )
                })
                .collect();
        }
        reader
    }

    /// The preset's layout for `state`: one reader window on `monitor`.
    pub fn layout(self, state: WindowState, monitor: MonitorId) -> StateLayout {
        StateLayout {
            auto_hide: self.auto_hide(state),
            layout: Layout {
                windows: vec![WindowLayout {
                    id: WindowId::new(MAIN_WINDOW).expect("a valid identifier"),
                    placement: WindowPlacement {
                        monitor,
                        bounds: Rect::new(Point::new(0.0, 0.0), DEFAULT_WINDOW_SIZE),
                        state,
                    },
                    content: WindowContent::Reader(self.reader(state)),
                }],
            },
        }
    }
}

fn tabs(kinds: &[PanelKind]) -> DockTree {
    DockTree::tabs(kinds.iter().map(|kind| kind.id()))
}

fn dock(tree: DockTree, size: f32, open: bool) -> Dock {
    Dock { tree, size, open }
}

fn bar_id(text: &str) -> BarId {
    BarId::new(text).expect("built-in bar ids follow the identifier rules")
}

fn launchers(id: &str, kinds: &[PanelKind]) -> Bar {
    Bar::new(
        bar_id(id),
        kinds.iter().map(|kind| BarItem::Panel(kind.id())),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::window::{Place, Region};

    fn monitor() -> MonitorId {
        MonitorId::new("HEADLESS-1").unwrap()
    }

    #[test]
    fn every_preset_is_valid_in_every_state_and_shows_the_page_in_the_centre() {
        for preset in Preset::ALL {
            for state in WindowState::ALL {
                let StateLayout { auto_hide, layout } = preset.layout(state, monitor());
                assert_eq!(layout.validate(), Ok(()), "{preset:?} {state:?}");
                assert_eq!(auto_hide, preset.auto_hide(state));
                let main = layout.window(&WindowId::new(MAIN_WINDOW).unwrap()).unwrap();
                assert_eq!(main.placement.state, state);
                assert_eq!(
                    layout.locate(&PanelKind::Viewer.id()),
                    Some((&main.id, Place::Region(Region::Center)))
                );
                let reader = layout.reader(&main.id).unwrap();
                assert!(reader.bars.items().any(|item| *item == BarItem::Workspaces));
                // Every panel button names a built-in panel.
                for item in reader.bars.items() {
                    if let BarItem::Panel(panel) = item {
                        assert!(PanelKind::of(panel).is_some(), "{panel:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn neeview_classic_follows_neeviews_default_docks_and_fullscreen_auto_hide() {
        let normal = Preset::NeeViewClassic.reader(WindowState::Normal);
        let names = |side| {
            normal.docks[&side]
                .tree
                .panels()
                .iter()
                .map(|panel| panel.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(DockSide::Left),
            ["bookshelf", "folder-tree", "page-list", "history"]
        );
        assert_eq!(
            names(DockSide::Right),
            ["file-info", "navigator", "bookmark-list", "playlists"]
        );
        assert_eq!(normal.docks[&DockSide::Left].size, 300.0);
        assert!(normal.edges.is_empty(), "every edge is pinned in a window");
        let fullscreen = Preset::NeeViewClassic.reader(WindowState::Fullscreen);
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            assert_eq!(fullscreen.edge(edge).mode, RevealMode::AutoHide, "{edge:?}");
        }
        assert!(!Preset::NeeViewClassic.auto_hide(WindowState::Maximized));
        assert!(Preset::NeeViewClassic.auto_hide(WindowState::Fullscreen));
    }

    #[test]
    fn reader_hides_every_edge_in_every_state() {
        for state in WindowState::ALL {
            let reader = Preset::Reader.reader(state);
            assert_eq!(reader.edge(Edge::Bottom).mode, RevealMode::AutoHide);
            assert!(Preset::Reader.auto_hide(state));
            assert!(reader.docks.values().all(|dock| !dock.open));
        }
    }

    #[test]
    fn browser_and_organiser_pin_their_docks_until_fullscreen() {
        for preset in [Preset::Browser, Preset::Organiser] {
            let normal = preset.reader(WindowState::Normal);
            assert_eq!(normal.docks.len(), 3, "{preset:?}");
            assert!(normal.docks.values().all(|dock| dock.open));
            assert!(normal.edges.is_empty());
            let fullscreen = preset.reader(WindowState::Fullscreen);
            assert_eq!(fullscreen.edge(Edge::Left).mode, RevealMode::AutoHide);
        }
        let browser = Preset::Browser.reader(WindowState::Normal);
        assert!(matches!(
            browser.docks[&DockSide::Left].tree,
            DockTree::Split {
                axis: Axis::Vertical,
                ..
            }
        ));
    }

    #[test]
    fn the_presets_together_dock_every_side_panel() {
        let docked: BTreeSet<PanelKind> = Preset::ALL
            .into_iter()
            .flat_map(|preset| {
                preset
                    .reader(WindowState::Normal)
                    .panels()
                    .into_iter()
                    .filter_map(PanelKind::of)
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(docked, PanelKind::ALL.into_iter().collect());
    }

    #[test]
    fn preset_ids_and_titles_are_unique_and_round_trip() {
        let mut ids = BTreeSet::new();
        for preset in Preset::ALL {
            assert!(ids.insert(preset.id()));
            assert_eq!(Preset::from_id(preset.id()), Some(preset));
            assert!(!preset.title().is_empty());
            let value = toml::Value::try_from(preset).unwrap();
            assert_eq!(value.as_str(), Some(preset.id()));
        }
        assert_eq!(Preset::from_id("NeeView Classic"), None);
        assert_eq!(Preset::NeeViewClassic.title(), "NeeView Classic");
    }
}
