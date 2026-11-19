//! Windows, floating panels, and detaching and re-attaching a panel.
//!
//! A [`Layout`] holds reader windows (a dock area with a centre, up to three
//! side docks and a reveal setting per edge) and floating panel windows (one
//! panel and the place it came from). Detaching moves a panel from a reader
//! window into a floating one; attaching moves it back.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::dock::{DockTree, InvalidIdent, InvalidTree, PanelId, check_ident};
use crate::geometry::Edge;
use crate::monitors::{
    Monitor, PlacementPolicy, RestoreError, RestoredPlacement, WindowPlacement, restore,
};
use crate::reveal::{InvalidRevealConfig, RevealConfig, RevealMode};

/// Size given to a dock that is created to receive an attached panel.
pub const DEFAULT_DOCK_SIZE: f32 = 280.0;

/// The stable identity of a window.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WindowId(String);

impl WindowId {
    /// Wrap `text` after checking the identifier rules.
    pub fn new(text: impl Into<String>) -> Result<Self, InvalidIdent> {
        let text = text.into();
        check_ident(&text)?;
        Ok(Self(text))
    }

    /// The identifier text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for WindowId {
    type Error = InvalidIdent;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(text)
    }
}

impl From<WindowId> for String {
    fn from(id: WindowId) -> Self {
        id.0
    }
}

/// An area of a reader window that holds panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    /// The content area.
    Center,
    /// The left dock.
    Left,
    /// The right dock.
    Right,
    /// The bottom dock.
    Bottom,
}

/// A side dock: every [`Region`] except the centre.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockSide {
    /// The left dock.
    Left,
    /// The right dock.
    Right,
    /// The bottom dock.
    Bottom,
}

impl From<DockSide> for Region {
    fn from(side: DockSide) -> Self {
        match side {
            DockSide::Left => Region::Left,
            DockSide::Right => Region::Right,
            DockSide::Bottom => Region::Bottom,
        }
    }
}

impl Region {
    fn side(self) -> Option<DockSide> {
        match self {
            Region::Center => None,
            Region::Left => Some(DockSide::Left),
            Region::Right => Some(DockSide::Right),
            Region::Bottom => Some(DockSide::Bottom),
        }
    }
}

/// A side dock's panels and size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dock {
    /// The panels.
    pub tree: DockTree,
    /// The extent across the window, in logical pixels.
    pub size: f32,
    /// Whether the dock is expanded.
    pub open: bool,
}

/// How one window edge takes part in layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeSetting {
    /// Pinned, overlay or auto-hide.
    pub mode: RevealMode,
    /// Timing and hit-test parameters, used by auto-hide.
    pub reveal: RevealConfig,
}

/// A window that shows the content area and docks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reader {
    /// The content area.
    pub center: DockTree,
    /// The side docks that exist.
    #[serde(default)]
    pub docks: BTreeMap<DockSide, Dock>,
    /// How each edge reveals; an edge not listed is pinned.
    #[serde(default)]
    pub edges: BTreeMap<Edge, EdgeSetting>,
}

/// Where a floating panel returns to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Home {
    /// The reader window it was detached from.
    pub window: WindowId,
    /// The region of that window.
    pub region: Region,
}

/// A window hosting one panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingPanel {
    /// The hosted panel.
    pub panel: PanelId,
    /// Where it goes back to.
    pub home: Home,
}

/// What a window shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WindowContent {
    /// The content area with its docks.
    Reader(Reader),
    /// One detached panel.
    Panel(FloatingPanel),
}

/// A window of the layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowLayout {
    /// The window's identity.
    pub id: WindowId,
    /// Where it was last.
    pub placement: WindowPlacement,
    /// What it shows.
    pub content: WindowContent,
}

/// The windows of one workspace.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// All windows, reader and floating, in a stable order.
    pub windows: Vec<WindowLayout>,
}

/// Why a layout is invalid or an edit was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum LayoutError {
    /// Two windows share an identity.
    #[error("window {0:?} appears more than once")]
    DuplicateWindow(String),
    /// A panel is shown in two places.
    #[error("panel {0:?} appears in more than one place")]
    DuplicatePanel(String),
    /// There is no reader window.
    #[error("the layout has no reader window")]
    NoReaderWindow,
    /// A dock tree is not canonical.
    #[error("window {window:?} region {region:?}: {source}")]
    BadTree {
        /// The window.
        window: String,
        /// The region.
        region: Region,
        /// What is wrong with the tree.
        source: InvalidTree,
    },
    /// A dock size is zero, negative or not finite.
    #[error("window {0:?} has a dock with an unusable size")]
    BadDockSize(String),
    /// A window's saved bounds are empty or not finite.
    #[error("window {0:?} has unusable bounds")]
    BadBounds(String),
    /// An edge setting holds an unusable parameter.
    #[error("window {window:?} edge {edge:?}: {source}")]
    BadReveal {
        /// The window.
        window: String,
        /// The edge.
        edge: Edge,
        /// The offending field.
        source: InvalidRevealConfig,
    },
    /// An edit named a panel that no reader window shows.
    #[error("no reader window shows panel {0:?}")]
    UnknownPanel(String),
    /// An edit named a window that does not exist.
    #[error("no window {0:?}")]
    UnknownWindow(String),
    /// Attach was asked for a window that is not a floating panel.
    #[error("window {0:?} is not a floating panel")]
    NotFloating(String),
    /// The panel is the last one in the content area of its window.
    #[error("panel {0:?} is the last one in its window's content area")]
    LastCenterPanel(String),
}

/// Where an edit put a panel back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attached {
    /// The reader window that took the panel.
    pub window: WindowId,
    /// The region it joined.
    pub region: Region,
}

impl Reader {
    fn tree(&self, region: Region) -> Option<&DockTree> {
        match region.side() {
            None => Some(&self.center),
            Some(side) => self.docks.get(&side).map(|dock| &dock.tree),
        }
    }

    fn regions(&self) -> impl Iterator<Item = Region> + '_ {
        std::iter::once(Region::Center).chain(self.docks.keys().map(|side| Region::from(*side)))
    }

    fn region_of(&self, panel: &PanelId) -> Option<Region> {
        self.regions()
            .find(|region| self.tree(*region).is_some_and(|tree| tree.contains(panel)))
    }

    fn insert(&mut self, region: Region, panel: PanelId) {
        let Some(side) = region.side() else {
            self.center.insert_into_first_tabs(panel);
            return;
        };
        match self.docks.get_mut(&side) {
            Some(dock) => {
                dock.tree.insert_into_first_tabs(panel);
                dock.open = true;
            }
            None => {
                let tree = DockTree::tabs([panel]);
                self.docks.insert(
                    side,
                    Dock {
                        tree,
                        size: DEFAULT_DOCK_SIZE,
                        open: true,
                    },
                );
            }
        }
    }
}

impl Layout {
    /// The window with `id`.
    pub fn window(&self, id: &WindowId) -> Option<&WindowLayout> {
        self.windows.iter().find(|window| &window.id == id)
    }

    /// Every panel in every window, in a stable order.
    pub fn panels(&self) -> Vec<&PanelId> {
        self.windows
            .iter()
            .flat_map(|window| match &window.content {
                WindowContent::Reader(reader) => {
                    let docks = reader.docks.values().flat_map(|dock| dock.tree.panels());
                    reader
                        .center
                        .panels()
                        .into_iter()
                        .chain(docks)
                        .collect::<Vec<_>>()
                }
                WindowContent::Panel(floating) => vec![&floating.panel],
            })
            .collect()
    }

    /// Check the invariants the rest of the program relies on.
    pub fn validate(&self) -> Result<(), LayoutError> {
        let mut windows = BTreeSet::new();
        let mut has_reader = false;
        for window in &self.windows {
            if !windows.insert(&window.id) {
                return Err(LayoutError::DuplicateWindow(window.id.as_str().to_owned()));
            }
            if !window.placement.bounds.is_valid() {
                return Err(LayoutError::BadBounds(window.id.as_str().to_owned()));
            }
            if let WindowContent::Reader(reader) = &window.content {
                has_reader = true;
                validate_reader(&window.id, reader)?;
            }
        }
        if !has_reader {
            return Err(LayoutError::NoReaderWindow);
        }
        let mut panels = BTreeSet::new();
        match self
            .panels()
            .into_iter()
            .find(|panel| !panels.insert(*panel))
        {
            Some(panel) => Err(LayoutError::DuplicatePanel(panel.as_str().to_owned())),
            None => Ok(()),
        }
    }

    /// Move `panel` out of its reader window into a new floating window.
    ///
    /// An emptied dock is removed. The last panel in a window's content area
    /// cannot be detached, so a reader window always has something to show.
    pub fn detach_panel(
        &mut self,
        panel: &PanelId,
        window: WindowId,
        placement: WindowPlacement,
    ) -> Result<(), LayoutError> {
        if self.window(&window).is_some() {
            return Err(LayoutError::DuplicateWindow(window.as_str().to_owned()));
        }
        if !placement.bounds.is_valid() {
            return Err(LayoutError::BadBounds(window.as_str().to_owned()));
        }
        let unknown = || LayoutError::UnknownPanel(panel.as_str().to_owned());
        let (home, region) = self
            .windows
            .iter()
            .find_map(|candidate| match &candidate.content {
                WindowContent::Reader(reader) => reader
                    .region_of(panel)
                    .map(|region| (candidate.id.clone(), region)),
                WindowContent::Panel(_) => None,
            })
            .ok_or_else(unknown)?;
        let reader = self.reader_mut(&home).ok_or_else(unknown)?;
        match region.side() {
            None => {
                let outcome = reader.center.clone().without_panel(panel);
                reader.center = outcome
                    .tree
                    .ok_or_else(|| LayoutError::LastCenterPanel(panel.as_str().to_owned()))?;
            }
            Some(side) => {
                if let Some(dock) = reader.docks.get_mut(&side) {
                    match dock.tree.clone().without_panel(panel).tree {
                        Some(tree) => dock.tree = tree,
                        None => {
                            reader.docks.remove(&side);
                        }
                    }
                }
            }
        }
        self.windows.push(WindowLayout {
            id: window,
            placement,
            content: WindowContent::Panel(FloatingPanel {
                panel: panel.clone(),
                home: Home {
                    window: home,
                    region,
                },
            }),
        });
        Ok(())
    }

    /// Close the floating window `window` and put its panel back where it came
    /// from. When that reader window is gone, the first reader window takes it.
    pub fn attach_panel(&mut self, window: &WindowId) -> Result<Attached, LayoutError> {
        let index = self
            .windows
            .iter()
            .position(|candidate| &candidate.id == window)
            .ok_or_else(|| LayoutError::UnknownWindow(window.as_str().to_owned()))?;
        let WindowContent::Panel(floating) = &self.windows[index].content else {
            return Err(LayoutError::NotFloating(window.as_str().to_owned()));
        };
        let FloatingPanel { panel, home } = floating.clone();
        let target = if self.reader_mut(&home.window).is_some() {
            home.window
        } else {
            self.windows
                .iter()
                .find_map(|candidate| {
                    matches!(candidate.content, WindowContent::Reader(_))
                        .then(|| candidate.id.clone())
                })
                .ok_or(LayoutError::NoReaderWindow)?
        };
        self.windows.remove(index);
        if let Some(reader) = self.reader_mut(&target) {
            reader.insert(home.region, panel);
        }
        Ok(Attached {
            window: target,
            region: home.region,
        })
    }

    /// Choose a placement for every window on the monitors that exist now.
    pub fn restore_placements(
        &self,
        monitors: &[Monitor],
        policy: PlacementPolicy,
    ) -> Result<Vec<(WindowId, RestoredPlacement)>, RestoreError> {
        self.windows
            .iter()
            .map(|window| {
                restore(&window.placement, monitors, policy)
                    .map(|placed| (window.id.clone(), placed))
            })
            .collect()
    }

    fn reader_mut(&mut self, id: &WindowId) -> Option<&mut Reader> {
        self.windows
            .iter_mut()
            .find_map(|window| match &mut window.content {
                WindowContent::Reader(reader) if &window.id == id => Some(reader),
                _ => None,
            })
    }
}

fn validate_reader(window: &WindowId, reader: &Reader) -> Result<(), LayoutError> {
    let name = || window.as_str().to_owned();
    let bad_tree = |region, source| LayoutError::BadTree {
        window: name(),
        region,
        source,
    };
    reader
        .center
        .validate()
        .map_err(|source| bad_tree(Region::Center, source))?;
    for (side, dock) in &reader.docks {
        dock.tree
            .validate()
            .map_err(|source| bad_tree(Region::from(*side), source))?;
        if !(dock.size.is_finite() && dock.size > 0.0) {
            return Err(LayoutError::BadDockSize(name()));
        }
    }
    for (edge, setting) in &reader.edges {
        setting
            .reveal
            .validate()
            .map_err(|source| LayoutError::BadReveal {
                window: name(),
                edge: *edge,
                source,
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::Axis;
    use crate::geometry::{Point, Rect, Size};
    use crate::monitors::{Fallback, MonitorId, WindowState};

    fn panel(text: &str) -> PanelId {
        PanelId::new(text).unwrap()
    }

    fn window_id(text: &str) -> WindowId {
        WindowId::new(text).unwrap()
    }

    fn placement(monitor: &str) -> WindowPlacement {
        WindowPlacement {
            monitor: MonitorId::new(monitor).unwrap(),
            bounds: Rect::new(Point::new(100.0, 100.0), Size::new(800.0, 600.0)),
            state: WindowState::Normal,
        }
    }

    fn reader(center: DockTree, docks: &[(DockSide, DockTree)]) -> Reader {
        Reader {
            center,
            docks: docks
                .iter()
                .map(|(side, tree)| {
                    (
                        *side,
                        Dock {
                            tree: tree.clone(),
                            size: 240.0,
                            open: true,
                        },
                    )
                })
                .collect(),
            edges: BTreeMap::new(),
        }
    }

    fn main_window(reader: Reader) -> WindowLayout {
        WindowLayout {
            id: window_id("main"),
            placement: placement("DP-1"),
            content: WindowContent::Reader(reader),
        }
    }

    fn classic() -> Layout {
        let center = DockTree::tabs([panel("viewer")]);
        let left = DockTree::tabs([panel("bookshelf"), panel("page-list")]);
        let bottom = DockTree::tabs([panel("info")]);
        Layout {
            windows: vec![main_window(reader(
                center,
                &[(DockSide::Left, left), (DockSide::Bottom, bottom)],
            ))],
        }
    }

    fn main_reader(layout: &Layout) -> &Reader {
        match &layout.window(&window_id("main")).unwrap().content {
            WindowContent::Reader(reader) => reader,
            WindowContent::Panel(_) => panic!("main is a reader"),
        }
    }

    #[test]
    fn a_classic_layout_is_valid_and_lists_panels_in_a_stable_order() {
        let layout = classic();
        assert_eq!(layout.validate(), Ok(()));
        let names: Vec<_> = layout.panels().iter().map(|p| p.as_str()).collect();
        assert_eq!(names, ["viewer", "bookshelf", "page-list", "info"]);
    }

    #[test]
    fn detaching_a_tab_opens_a_floating_window_that_remembers_its_home() {
        let mut layout = classic();
        layout
            .detach_panel(&panel("page-list"), window_id("float-1"), placement("DP-1"))
            .unwrap();
        assert_eq!(layout.validate(), Ok(()));
        let floating = layout.window(&window_id("float-1")).unwrap();
        assert_eq!(
            floating.content,
            WindowContent::Panel(FloatingPanel {
                panel: panel("page-list"),
                home: Home {
                    window: window_id("main"),
                    region: Region::Left
                },
            })
        );
        let left = &main_reader(&layout).docks[&DockSide::Left].tree;
        assert_eq!(left, &DockTree::tabs([panel("bookshelf")]));
    }

    #[test]
    fn detaching_the_only_panel_of_a_dock_removes_the_dock() {
        let mut layout = classic();
        layout
            .detach_panel(&panel("info"), window_id("float-1"), placement("DP-1"))
            .unwrap();
        assert!(!main_reader(&layout).docks.contains_key(&DockSide::Bottom));
        assert_eq!(layout.validate(), Ok(()));
    }

    #[test]
    fn the_last_content_panel_cannot_be_detached() {
        let mut layout = classic();
        let error = layout
            .detach_panel(&panel("viewer"), window_id("float-1"), placement("DP-1"))
            .unwrap_err();
        assert_eq!(error, LayoutError::LastCenterPanel("viewer".into()));
        assert_eq!(layout, classic());
    }

    #[test]
    fn one_of_several_content_panels_can_be_detached() {
        let mut layout = classic();
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            reader.center = DockTree::split(
                Axis::Horizontal,
                [
                    DockTree::tabs([panel("viewer")]),
                    DockTree::tabs([panel("compare")]),
                ],
            );
        }
        layout
            .detach_panel(&panel("compare"), window_id("float-1"), placement("DP-1"))
            .unwrap();
        assert_eq!(
            main_reader(&layout).center,
            DockTree::tabs([panel("viewer")])
        );
    }

    #[test]
    fn detach_refuses_an_unknown_panel_and_a_taken_window_id() {
        let mut layout = classic();
        let unknown = layout.detach_panel(&panel("nope"), window_id("f"), placement("DP-1"));
        assert_eq!(unknown, Err(LayoutError::UnknownPanel("nope".into())));
        let taken = layout.detach_panel(&panel("info"), window_id("main"), placement("DP-1"));
        assert_eq!(taken, Err(LayoutError::DuplicateWindow("main".into())));
        assert_eq!(layout, classic());
    }

    #[test]
    fn detach_refuses_unusable_bounds_without_touching_the_layout() {
        let mut layout = classic();
        let mut placement = placement("DP-1");
        placement.bounds.size.height = f32::INFINITY;
        let result = layout.detach_panel(&panel("info"), window_id("f"), placement);
        assert_eq!(result, Err(LayoutError::BadBounds("f".into())));
        assert_eq!(layout, classic());
    }

    #[test]
    fn a_panel_already_floating_cannot_be_detached_again() {
        let mut layout = classic();
        layout
            .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
            .unwrap();
        let again = layout.detach_panel(&panel("info"), window_id("f2"), placement("DP-1"));
        assert_eq!(again, Err(LayoutError::UnknownPanel("info".into())));
    }

    #[test]
    fn attaching_returns_the_panel_to_its_dock_and_closes_the_window() {
        let mut layout = classic();
        layout
            .detach_panel(&panel("page-list"), window_id("f1"), placement("DP-1"))
            .unwrap();
        let attached = layout.attach_panel(&window_id("f1")).unwrap();
        assert_eq!(
            attached,
            Attached {
                window: window_id("main"),
                region: Region::Left
            }
        );
        assert!(layout.window(&window_id("f1")).is_none());
        assert_eq!(layout.validate(), Ok(()));
        let left = &main_reader(&layout).docks[&DockSide::Left].tree;
        assert_eq!(
            left,
            &DockTree::Tabs {
                panels: vec![panel("bookshelf"), panel("page-list")],
                active: 1
            }
        );
    }

    #[test]
    fn attaching_recreates_a_dock_that_was_removed_and_opens_a_closed_one() {
        let mut layout = classic();
        layout
            .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
            .unwrap();
        layout.attach_panel(&window_id("f1")).unwrap();
        let bottom = &main_reader(&layout).docks[&DockSide::Bottom];
        assert_eq!((bottom.size, bottom.open), (DEFAULT_DOCK_SIZE, true));

        layout
            .detach_panel(&panel("page-list"), window_id("f2"), placement("DP-1"))
            .unwrap();
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            reader.docks.get_mut(&DockSide::Left).unwrap().open = false;
        }
        layout.attach_panel(&window_id("f2")).unwrap();
        assert!(main_reader(&layout).docks[&DockSide::Left].open);
    }

    #[test]
    fn a_centre_panel_returns_to_the_content_area() {
        let mut layout = classic();
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            reader.center = DockTree::split(
                Axis::Horizontal,
                [
                    DockTree::tabs([panel("viewer")]),
                    DockTree::tabs([panel("compare")]),
                ],
            );
        }
        layout
            .detach_panel(&panel("compare"), window_id("f1"), placement("DP-1"))
            .unwrap();
        layout.attach_panel(&window_id("f1")).unwrap();
        assert!(main_reader(&layout).center.contains(&panel("compare")));
    }

    #[test]
    fn attaching_falls_back_to_the_first_reader_when_the_home_window_is_gone() {
        let mut layout = classic();
        layout.windows.push(WindowLayout {
            id: window_id("f1"),
            placement: placement("DP-1"),
            content: WindowContent::Panel(FloatingPanel {
                panel: panel("log"),
                home: Home {
                    window: window_id("closed"),
                    region: Region::Right,
                },
            }),
        });
        let attached = layout.attach_panel(&window_id("f1")).unwrap();
        assert_eq!(
            attached,
            Attached {
                window: window_id("main"),
                region: Region::Right
            }
        );
        assert!(main_reader(&layout).docks.contains_key(&DockSide::Right));
    }

    #[test]
    fn attach_refuses_unknown_and_non_floating_windows() {
        let mut layout = classic();
        assert_eq!(
            layout.attach_panel(&window_id("zz")),
            Err(LayoutError::UnknownWindow("zz".into()))
        );
        assert_eq!(
            layout.attach_panel(&window_id("main")),
            Err(LayoutError::NotFloating("main".into()))
        );
    }

    #[test]
    fn attaching_without_any_reader_window_is_an_error() {
        let mut layout = Layout {
            windows: vec![WindowLayout {
                id: window_id("f1"),
                placement: placement("DP-1"),
                content: WindowContent::Panel(FloatingPanel {
                    panel: panel("log"),
                    home: Home {
                        window: window_id("gone"),
                        region: Region::Left,
                    },
                }),
            }],
        };
        assert_eq!(
            layout.attach_panel(&window_id("f1")),
            Err(LayoutError::NoReaderWindow)
        );
    }

    #[test]
    fn detach_then_attach_is_the_identity_for_a_single_tab_dock_panel() {
        let before = classic();
        let mut layout = before.clone();
        layout
            .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
            .unwrap();
        layout.attach_panel(&window_id("f1")).unwrap();
        let mut expected = before;
        if let WindowContent::Reader(reader) = &mut expected.windows[0].content {
            reader.docks.get_mut(&DockSide::Bottom).unwrap().size = DEFAULT_DOCK_SIZE;
        }
        assert_eq!(layout, expected);
    }

    #[test]
    fn validation_rejects_each_broken_invariant() {
        let mut layout = classic();
        layout.windows.push(layout.windows[0].clone());
        assert_eq!(
            layout.validate(),
            Err(LayoutError::DuplicateWindow("main".into()))
        );

        let mut layout = classic();
        let mut copy = layout.windows[0].clone();
        copy.id = window_id("second");
        layout.windows.push(copy);
        assert_eq!(
            layout.validate(),
            Err(LayoutError::DuplicatePanel("viewer".into()))
        );

        let layout = Layout { windows: vec![] };
        assert_eq!(layout.validate(), Err(LayoutError::NoReaderWindow));

        let mut layout = classic();
        layout.windows[0].placement.bounds.size.width = 0.0;
        assert_eq!(
            layout.validate(),
            Err(LayoutError::BadBounds("main".into()))
        );

        let mut layout = classic();
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            reader.docks.get_mut(&DockSide::Left).unwrap().size = f32::NAN;
        }
        assert_eq!(
            layout.validate(),
            Err(LayoutError::BadDockSize("main".into()))
        );

        let mut layout = classic();
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            reader.center = DockTree::tabs([]);
        }
        let error = layout.validate().unwrap_err();
        assert!(matches!(
            error,
            LayoutError::BadTree {
                region: Region::Center,
                ..
            }
        ));
        assert!(error.to_string().contains("empty"));

        let mut layout = classic();
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            let reveal = RevealConfig {
                hide_delay_secs: -1.0,
                ..RevealConfig::default()
            };
            reader.edges.insert(
                Edge::Left,
                EdgeSetting {
                    mode: RevealMode::AutoHide,
                    reveal,
                },
            );
        }
        let error = layout.validate().unwrap_err();
        assert!(matches!(
            error,
            LayoutError::BadReveal {
                edge: Edge::Left,
                ..
            }
        ));
    }

    #[test]
    fn a_broken_dock_tree_is_reported_with_its_window_and_region() {
        let mut layout = classic();
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            reader.docks.get_mut(&DockSide::Bottom).unwrap().tree = DockTree::tabs([]);
        }
        match layout.validate().unwrap_err() {
            LayoutError::BadTree {
                window,
                region,
                source,
            } => {
                assert_eq!((window.as_str(), region), ("main", Region::Bottom));
                assert_eq!(source, InvalidTree::EmptyTabs);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn placements_fall_back_per_window_when_a_monitor_disappears() {
        let mut layout = classic();
        layout
            .detach_panel(&panel("info"), window_id("f1"), placement("DP-2"))
            .unwrap();
        let monitors = [Monitor {
            id: MonitorId::new("DP-1").unwrap(),
            bounds: Rect::new(Point::new(0.0, 0.0), Size::new(1920.0, 1080.0)),
            scale: 1.0,
            primary: true,
        }];
        let placed = layout
            .restore_placements(&monitors, PlacementPolicy::Absolute)
            .unwrap();
        assert_eq!(placed[0].1.fallback, None);
        assert_eq!(placed[1].0, window_id("f1"));
        assert_eq!(
            placed[1].1.fallback,
            Some(Fallback::MonitorMissing(MonitorId::new("DP-2").unwrap()))
        );
        assert_eq!(
            layout.restore_placements(&[], PlacementPolicy::Absolute),
            Err(RestoreError::NoMonitors)
        );
    }

    #[test]
    fn window_ids_follow_the_identifier_rules() {
        assert!(WindowId::new("float-1").is_ok());
        assert!(WindowId::new("Float 1").is_err());
        assert_eq!(String::from(window_id("a")), "a");
    }

    #[test]
    fn dock_sides_map_onto_regions() {
        assert_eq!(Region::from(DockSide::Left), Region::Left);
        assert_eq!(Region::from(DockSide::Right), Region::Right);
        assert_eq!(Region::from(DockSide::Bottom), Region::Bottom);
    }
}
