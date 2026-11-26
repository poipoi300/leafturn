//! Windows, floating panels, and moving panels between them.
//!
//! A [`Layout`] holds reader windows (a dock area with a content area, up to
//! three side docks, a reveal setting per edge and the bars along the edges)
//! and floating panel windows (one panel and the place it came from).
//! Detaching moves a panel from a reader window into a floating one;
//! attaching moves it back. The page view itself can float too
//! ([`Layout::float_main_view`]), which leaves its reader window's content
//! area empty, as NeeView's floating main view does.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::bars::{BarError, BarId, BarItem, Bars};
use crate::dock::{DockTree, InvalidIdent, InvalidTree, PanelId, check_ident};
use crate::geometry::Edge;
use crate::monitors::{
    Monitor, PlacementPolicy, RestoreError, RestoredPlacement, WindowPlacement, restore,
};
use crate::panel::PanelKind;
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

impl DockSide {
    /// Every side, in layout order.
    pub const ALL: [Self; 3] = [Self::Left, Self::Right, Self::Bottom];

    /// The window edge the dock lies along, whose reveal setting it follows.
    pub const fn edge(self) -> Edge {
        match self {
            Self::Left => Edge::Left,
            Self::Right => Edge::Right,
            Self::Bottom => Edge::Bottom,
        }
    }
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
    /// The dock side of a region, or `None` for the centre.
    pub const fn side(self) -> Option<DockSide> {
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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct EdgeSetting {
    /// Pinned, overlay or auto-hide.
    pub mode: RevealMode,
    /// Timing and hit-test parameters, used by auto-hide.
    pub reveal: RevealConfig,
}

/// A window that shows the content area and docks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reader {
    /// The content area, or `None` while the page view floats in a window of
    /// its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub center: Option<DockTree>,
    /// The side docks that exist.
    #[serde(default)]
    pub docks: BTreeMap<DockSide, Dock>,
    /// How each edge reveals; an edge not listed is pinned.
    #[serde(default)]
    pub edges: BTreeMap<Edge, EdgeSetting>,
    /// The bars along the edges.
    #[serde(default, skip_serializing_if = "Bars::is_empty")]
    pub bars: Bars,
}

/// Where a floating panel returns to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Home {
    /// The reader window it was detached from.
    pub window: WindowId,
    /// The region of that window.
    pub region: Region,
}

/// A window hosting one panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloatingPanel {
    /// The hosted panel.
    pub panel: PanelId,
    /// Where it goes back to.
    pub home: Home,
}

/// What a window shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum WindowContent {
    /// The content area with its docks.
    Reader(Reader),
    /// One detached panel.
    Panel(FloatingPanel),
}

/// A window of the layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
    /// A window's bars repeat a bar or an item, or an edit named one that
    /// is not there.
    #[error("window {window:?} bars: {source}")]
    BadBars {
        /// The window.
        window: String,
        /// What is wrong.
        source: BarError,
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
    /// An edit that needs a reader window named a floating one.
    #[error("window {0:?} is not a reader window")]
    NotReader(String),
    /// The panel is the last one in the content area of its window.
    #[error("panel {0:?} is the last one in its window's content area")]
    LastCenterPanel(String),
    /// The page view already floats.
    #[error("the page view already floats in window {0:?}")]
    MainViewFloating(String),
}

/// Where an edit put a panel back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attached {
    /// The reader window that took the panel.
    pub window: WindowId,
    /// The region it joined.
    pub region: Region,
}

/// Where a panel sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Place {
    /// A region of a reader window.
    Region(Region),
    /// A floating window of its own.
    Floating,
}

/// A stop of the keyboard's `F6` cycle: the shown tab of one place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusTarget {
    /// The window holding the panel.
    pub window: WindowId,
    /// Where the panel sits in that window.
    pub place: Place,
    /// The panel that takes focus.
    pub panel: PanelId,
}

impl Reader {
    /// A reader showing `center` with no docks, bars or edge settings.
    pub fn new(center: DockTree) -> Self {
        Self {
            center: Some(center),
            docks: BTreeMap::new(),
            edges: BTreeMap::new(),
            bars: Bars::new(),
        }
    }

    /// The panels of a region, if it has any.
    pub fn tree(&self, region: Region) -> Option<&DockTree> {
        match region.side() {
            None => self.center.as_ref(),
            Some(side) => self.docks.get(&side).map(|dock| &dock.tree),
        }
    }

    fn tree_mut(&mut self, region: Region) -> Option<&mut DockTree> {
        match region.side() {
            None => self.center.as_mut(),
            Some(side) => self.docks.get_mut(&side).map(|dock| &mut dock.tree),
        }
    }

    /// Every region that holds panels, the centre first.
    pub fn regions(&self) -> impl Iterator<Item = Region> + '_ {
        self.center
            .iter()
            .map(|_| Region::Center)
            .chain(self.docks.keys().map(|side| Region::from(*side)))
    }

    /// The region holding `panel`.
    pub fn region_of(&self, panel: &PanelId) -> Option<Region> {
        self.regions()
            .find(|region| self.tree(*region).is_some_and(|tree| tree.contains(panel)))
    }

    /// Every panel, the centre first.
    pub fn panels(&self) -> Vec<&PanelId> {
        let docks = self.docks.values().flat_map(|dock| dock.tree.panels());
        self.center
            .iter()
            .flat_map(DockTree::panels)
            .chain(docks)
            .collect()
    }

    /// How `edge` reveals: its setting, or pinned when it has none.
    pub fn edge(&self, edge: Edge) -> EdgeSetting {
        self.edges.get(&edge).copied().unwrap_or_default()
    }

    /// Put `panel` into `region`, creating the dock (or the content area)
    /// when there is none. A shown panel becomes its group's tab and opens a
    /// closed dock; a hidden one leaves both alone.
    fn insert(&mut self, region: Region, panel: PanelId, show: bool) {
        let Some(side) = region.side() else {
            match &mut self.center {
                Some(center) => center.add_to_first_tabs(panel, show),
                None => self.center = Some(DockTree::tabs([panel])),
            }
            return;
        };
        match self.docks.get_mut(&side) {
            Some(dock) => {
                dock.tree.add_to_first_tabs(panel, show);
                dock.open |= show;
            }
            None => {
                self.docks.insert(
                    side,
                    Dock {
                        tree: DockTree::tabs([panel]),
                        size: DEFAULT_DOCK_SIZE,
                        open: show,
                    },
                );
            }
        }
    }

    /// Take `panel` out of `region`; an emptied dock disappears, and an
    /// emptied content area only when `allow_empty_center` is set.
    fn take(
        &mut self,
        panel: &PanelId,
        region: Region,
        allow_empty_center: bool,
    ) -> Result<(), LayoutError> {
        match region.side() {
            None => {
                let Some(center) = self.center.take() else {
                    return Ok(());
                };
                let outcome = center.clone().without_panel(panel);
                if outcome.tree.is_none() && !allow_empty_center {
                    self.center = Some(center);
                    return Err(LayoutError::LastCenterPanel(panel.as_str().to_owned()));
                }
                self.center = outcome.tree;
            }
            Some(side) => {
                if let Some(dock) = self.docks.get_mut(&side) {
                    match dock.tree.clone().without_panel(panel).tree {
                        Some(tree) => dock.tree = tree,
                        None => {
                            self.docks.remove(&side);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl Layout {
    /// The window with `id`.
    pub fn window(&self, id: &WindowId) -> Option<&WindowLayout> {
        self.windows.iter().find(|window| &window.id == id)
    }

    /// The reader window with `id`.
    pub fn reader(&self, id: &WindowId) -> Option<&Reader> {
        self.window(id).and_then(|window| match &window.content {
            WindowContent::Reader(reader) => Some(reader),
            WindowContent::Panel(_) => None,
        })
    }

    /// The reader window with `id`, for editing.
    pub fn reader_mut(&mut self, id: &WindowId) -> Option<&mut Reader> {
        self.windows
            .iter_mut()
            .find_map(|window| match &mut window.content {
                WindowContent::Reader(reader) if &window.id == id => Some(reader),
                _ => None,
            })
    }

    /// The first reader window, which takes panels that have no home left.
    pub fn first_reader(&self) -> Option<&WindowId> {
        self.windows
            .iter()
            .find(|window| matches!(window.content, WindowContent::Reader(_)))
            .map(|window| &window.id)
    }

    /// Every panel in every window, in a stable order.
    pub fn panels(&self) -> Vec<&PanelId> {
        self.windows
            .iter()
            .flat_map(|window| match &window.content {
                WindowContent::Reader(reader) => reader.panels(),
                WindowContent::Panel(floating) => vec![&floating.panel],
            })
            .collect()
    }

    /// The window and place holding `panel`.
    pub fn locate(&self, panel: &PanelId) -> Option<(&WindowId, Place)> {
        self.windows
            .iter()
            .find_map(|window| match &window.content {
                WindowContent::Reader(reader) => reader
                    .region_of(panel)
                    .map(|region| (&window.id, Place::Region(region))),
                WindowContent::Panel(floating) => {
                    (&floating.panel == panel).then_some((&window.id, Place::Floating))
                }
            })
    }

    /// Whether `panel` is on screen: floating, the shown tab of a content
    /// area, or the shown tab of an open dock.
    pub fn is_shown(&self, panel: &PanelId) -> bool {
        let Some((window, place)) = self.locate(panel) else {
            return false;
        };
        let Place::Region(region) = place else {
            return true;
        };
        let reader = self.reader(window).expect("located in a reader");
        let open = region
            .side()
            .is_none_or(|side| reader.docks.get(&side).is_some_and(|dock| dock.open));
        open && reader.tree(region).is_some_and(|tree| tree.is_shown(panel))
    }

    /// The floating window that hosts the page view, if it floats.
    pub fn main_view_window(&self) -> Option<&WindowId> {
        let viewer = PanelKind::Viewer.id();
        self.windows
            .iter()
            .find_map(|window| match &window.content {
                WindowContent::Panel(floating) if floating.panel == viewer => Some(&window.id),
                _ => None,
            })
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
    /// cannot be detached, so a reader window always has something to show;
    /// the page view floats with [`Self::float_main_view`] instead.
    pub fn detach_panel(
        &mut self,
        panel: &PanelId,
        window: WindowId,
        placement: WindowPlacement,
    ) -> Result<(), LayoutError> {
        self.detach(panel, window, placement, false)
    }

    /// Move the page view into a new floating window, leaving its reader
    /// window's content area empty until it comes back.
    pub fn float_main_view(
        &mut self,
        window: WindowId,
        placement: WindowPlacement,
    ) -> Result<(), LayoutError> {
        if let Some(floating) = self.main_view_window() {
            return Err(LayoutError::MainViewFloating(floating.as_str().to_owned()));
        }
        self.detach(&PanelKind::Viewer.id(), window, placement, true)
    }

    fn detach(
        &mut self,
        panel: &PanelId,
        window: WindowId,
        placement: WindowPlacement,
        allow_empty_center: bool,
    ) -> Result<(), LayoutError> {
        if self.window(&window).is_some() {
            return Err(LayoutError::DuplicateWindow(window.as_str().to_owned()));
        }
        if !placement.bounds.is_valid() {
            return Err(LayoutError::BadBounds(window.as_str().to_owned()));
        }
        let (home, region) = match self.locate(panel) {
            Some((home, Place::Region(region))) => (home.clone(), region),
            _ => return Err(LayoutError::UnknownPanel(panel.as_str().to_owned())),
        };
        self.reader_mut(&home).expect("located in a reader").take(
            panel,
            region,
            allow_empty_center,
        )?;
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
        self.attach(window, true)
    }

    fn attach(&mut self, window: &WindowId, show: bool) -> Result<Attached, LayoutError> {
        let index = self
            .windows
            .iter()
            .position(|candidate| &candidate.id == window)
            .ok_or_else(|| LayoutError::UnknownWindow(window.as_str().to_owned()))?;
        let WindowContent::Panel(floating) = &self.windows[index].content else {
            return Err(LayoutError::NotFloating(window.as_str().to_owned()));
        };
        let FloatingPanel { panel, home } = floating.clone();
        let target = if self.reader(&home.window).is_some() {
            home.window
        } else {
            self.first_reader()
                .cloned()
                .ok_or(LayoutError::NoReaderWindow)?
        };
        self.windows.remove(index);
        self.reader_mut(&target)
            .expect("the target is a reader")
            .insert(home.region, panel, show);
        Ok(Attached {
            window: target,
            region: home.region,
        })
    }

    /// Move `panel` into `region` of the reader window `window` and show it,
    /// closing the floating window it was in. Moving the last panel out of a
    /// content area is refused.
    pub fn dock_panel(
        &mut self,
        panel: &PanelId,
        window: &WindowId,
        region: Region,
    ) -> Result<(), LayoutError> {
        if self.reader(window).is_none() {
            return Err(match self.window(window) {
                Some(_) => LayoutError::NotReader(window.as_str().to_owned()),
                None => LayoutError::UnknownWindow(window.as_str().to_owned()),
            });
        }
        match self.locate(panel) {
            Some((from, Place::Region(current))) => {
                if from == window && current == region {
                    let reader = self.reader_mut(window).expect("checked above");
                    reader
                        .tree_mut(region)
                        .expect("holds the panel")
                        .activate(panel);
                    if let Some(dock) = region.side().and_then(|side| reader.docks.get_mut(&side)) {
                        dock.open = true;
                    }
                    return Ok(());
                }
                let from = from.clone();
                self.reader_mut(&from)
                    .expect("located in a reader")
                    .take(panel, current, false)?;
            }
            Some((floating, Place::Floating)) => {
                let floating = floating.clone();
                self.windows.retain(|candidate| candidate.id != floating);
            }
            None => return Err(LayoutError::UnknownPanel(panel.as_str().to_owned())),
        }
        self.reader_mut(window)
            .expect("checked above")
            .insert(region, panel.clone(), true);
        Ok(())
    }

    /// Show `panel`: it becomes the shown tab of its group and a closed dock
    /// opens. A panel no window holds joins `home` of the first reader
    /// window. Returns the window and place that show it.
    pub fn show_panel(
        &mut self,
        panel: &PanelId,
        home: Region,
    ) -> Result<(WindowId, Place), LayoutError> {
        let (window, place) = match self.locate(panel) {
            Some((window, place)) => (window.clone(), place),
            None => {
                let window = self
                    .first_reader()
                    .cloned()
                    .ok_or(LayoutError::NoReaderWindow)?;
                self.reader_mut(&window)
                    .expect("first_reader is a reader")
                    .insert(home, panel.clone(), true);
                return Ok((window, Place::Region(home)));
            }
        };
        if let Place::Region(region) = place {
            let reader = self.reader_mut(&window).expect("located in a reader");
            reader
                .tree_mut(region)
                .expect("holds the panel")
                .activate(panel);
            if let Some(dock) = region.side().and_then(|side| reader.docks.get_mut(&side)) {
                dock.open = true;
            }
        }
        Ok((window, place))
    }

    /// Hide `panel`: a dock that shows it closes, and a floating panel goes
    /// back to its home without being shown. A panel in a content area or
    /// already out of sight stays. Returns whether anything changed.
    pub fn hide_panel(&mut self, panel: &PanelId) -> Result<bool, LayoutError> {
        if !self.is_shown(panel) {
            return Ok(false);
        }
        let (window, place) = self.locate(panel).expect("a shown panel is located");
        let window = window.clone();
        match place {
            Place::Floating => {
                self.attach(&window, false)?;
                Ok(true)
            }
            Place::Region(Region::Center) => Ok(false),
            Place::Region(region) => {
                let side = region.side().expect("not the centre");
                let reader = self.reader_mut(&window).expect("located in a reader");
                reader.docks.get_mut(&side).expect("a shown dock").open = false;
                Ok(true)
            }
        }
    }

    /// Hide `panel` when it is shown and show it otherwise, as NeeView's
    /// `ToggleVisible…` commands do. Returns whether it is shown afterwards.
    pub fn toggle_panel(&mut self, panel: &PanelId, home: Region) -> Result<bool, LayoutError> {
        if self.is_shown(panel) && self.hide_panel(panel)? {
            return Ok(false);
        }
        self.show_panel(panel, home)?;
        Ok(true)
    }

    /// Make `panel` the shown tab of its group, leaving docks as they are.
    pub fn activate_panel(&mut self, panel: &PanelId) -> Result<(), LayoutError> {
        self.edit_tree_of(panel, |tree| tree.activate(panel))
    }

    /// Move `panel` to `index` within its tab group.
    pub fn move_tab(&mut self, panel: &PanelId, index: usize) -> Result<(), LayoutError> {
        self.edit_tree_of(panel, |tree| tree.move_tab(panel, index))
    }

    fn edit_tree_of(
        &mut self,
        panel: &PanelId,
        edit: impl FnOnce(&mut DockTree) -> bool,
    ) -> Result<(), LayoutError> {
        let unknown = || LayoutError::UnknownPanel(panel.as_str().to_owned());
        let Some((window, Place::Region(region))) = self.locate(panel) else {
            return Err(unknown());
        };
        let window = window.clone();
        let tree = self
            .reader_mut(&window)
            .and_then(|reader| reader.tree_mut(region))
            .ok_or_else(unknown)?;
        edit(tree);
        Ok(())
    }

    /// Pin, overlay or auto-hide `edge` of the reader window `window`,
    /// keeping its timing parameters.
    pub fn set_edge_mode(
        &mut self,
        window: &WindowId,
        edge: Edge,
        mode: RevealMode,
    ) -> Result<(), LayoutError> {
        let reader = self.reader_for_edit(window)?;
        let mut setting = reader.edge(edge);
        setting.mode = mode;
        if setting == EdgeSetting::default() {
            reader.edges.remove(&edge);
        } else {
            reader.edges.insert(edge, setting);
        }
        Ok(())
    }

    /// Move a bar of `window` to `edge`, at `index` from the outside.
    pub fn move_bar(
        &mut self,
        window: &WindowId,
        bar: &BarId,
        edge: Edge,
        index: usize,
    ) -> Result<(), LayoutError> {
        let name = window.as_str().to_owned();
        self.reader_for_edit(window)?
            .bars
            .move_bar(bar, edge, index)
            .map_err(|source| LayoutError::BadBars {
                window: name,
                source,
            })
    }

    /// Move a bar item of `window` onto the bar `to`, at `index`.
    pub fn move_bar_item(
        &mut self,
        window: &WindowId,
        item: &BarItem,
        to: &BarId,
        index: usize,
    ) -> Result<(), LayoutError> {
        let name = window.as_str().to_owned();
        self.reader_for_edit(window)?
            .bars
            .move_item(item, to, index)
            .map_err(|source| LayoutError::BadBars {
                window: name,
                source,
            })
    }

    fn reader_for_edit(&mut self, window: &WindowId) -> Result<&mut Reader, LayoutError> {
        match self.window(window) {
            None => Err(LayoutError::UnknownWindow(window.as_str().to_owned())),
            Some(found) if !matches!(found.content, WindowContent::Reader(_)) => {
                Err(LayoutError::NotReader(window.as_str().to_owned()))
            }
            Some(_) => Ok(self.reader_mut(window).expect("checked above")),
        }
    }

    /// The stops of the `F6` cycle, in order: per reader window, the shown tab
    /// of every tab group of the content area and of each dock that can take
    /// focus (an open one, or one on an auto-hide edge, which reveals as focus
    /// enters), then each floating window's panel.
    pub fn focus_order(&self) -> Vec<FocusTarget> {
        let mut order = Vec::new();
        for window in &self.windows {
            let WindowContent::Reader(reader) = &window.content else {
                continue;
            };
            let mut stop = |place: Place, tree: &DockTree| {
                order.extend(tree.active_panels().into_iter().map(|panel| FocusTarget {
                    window: window.id.clone(),
                    place,
                    panel: panel.clone(),
                }));
            };
            if let Some(center) = &reader.center {
                stop(Place::Region(Region::Center), center);
            }
            for (side, dock) in &reader.docks {
                let auto_hide = reader.edge(side.edge()).mode == RevealMode::AutoHide;
                if dock.open || auto_hide {
                    stop(Place::Region(Region::from(*side)), &dock.tree);
                }
            }
        }
        order.extend(
            self.windows
                .iter()
                .filter_map(|window| match &window.content {
                    WindowContent::Panel(floating) => Some(FocusTarget {
                        window: window.id.clone(),
                        place: Place::Floating,
                        panel: floating.panel.clone(),
                    }),
                    WindowContent::Reader(_) => None,
                }),
        );
        order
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
}

fn validate_reader(window: &WindowId, reader: &Reader) -> Result<(), LayoutError> {
    let name = || window.as_str().to_owned();
    let bad_tree = |region, source| LayoutError::BadTree {
        window: name(),
        region,
        source,
    };
    if let Some(center) = &reader.center {
        center
            .validate()
            .map_err(|source| bad_tree(Region::Center, source))?;
    }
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
    reader
        .bars
        .validate()
        .map_err(|source| LayoutError::BadBars {
            window: name(),
            source,
        })
}

#[cfg(test)]
mod tests;
