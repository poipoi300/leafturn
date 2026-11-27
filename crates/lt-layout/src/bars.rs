//! Bars: ordered lists of items along a window edge.
//!
//! A bar is NeeView's side bar generalised: a strip of buttons that each show
//! or hide a panel, plus the workspace switcher. Bars sit on any edge, the
//! outermost first, and the user drags a whole bar to another edge or one item
//! to another bar. Each item appears at most once in a window.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::dock::{InvalidIdent, PanelId, check_ident};
use crate::geometry::Edge;

/// How the workspace switcher is written.
const WORKSPACES: &str = "workspaces";
/// What a panel button's spelling starts with.
const PANEL_PREFIX: &str = "panel:";

/// A bar's stable identity, such as `side-left`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BarId(String);

impl BarId {
    /// Wrap `text` after checking the identifier rules panels use.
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

impl TryFrom<String> for BarId {
    type Error = InvalidIdent;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(text)
    }
}

impl From<BarId> for String {
    fn from(id: BarId) -> Self {
        id.0
    }
}

/// One thing on a bar.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum BarItem {
    /// The workspace switcher, written `workspaces`.
    Workspaces,
    /// A button that shows or hides a panel, written `panel:<panel id>`.
    Panel(PanelId),
}

/// A bar item's spelling is neither `workspaces` nor `panel:<panel id>`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("bar item {0:?} must be `workspaces` or `panel:<panel id>`")]
pub struct InvalidBarItem(pub String);

impl TryFrom<String> for BarItem {
    type Error = InvalidBarItem;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if text == WORKSPACES {
            return Ok(Self::Workspaces);
        }
        text.strip_prefix(PANEL_PREFIX)
            .and_then(|panel| PanelId::new(panel).ok())
            .map(Self::Panel)
            .ok_or(InvalidBarItem(text))
    }
}

impl From<BarItem> for String {
    fn from(item: BarItem) -> Self {
        match item {
            BarItem::Workspaces => WORKSPACES.to_owned(),
            BarItem::Panel(panel) => format!("{PANEL_PREFIX}{}", panel.as_str()),
        }
    }
}

impl std::fmt::Display for BarItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from(self.clone()))
    }
}

/// One bar and its items, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bar {
    /// The bar's identity.
    pub id: BarId,
    /// The items, from the start of the bar.
    #[serde(default)]
    pub items: Vec<BarItem>,
}

impl Bar {
    /// A bar named `id` holding `items`.
    pub fn new(id: BarId, items: impl IntoIterator<Item = BarItem>) -> Self {
        Self {
            id,
            items: items.into_iter().collect(),
        }
    }
}

/// The bars of one window, per edge, the outermost first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Bars(BTreeMap<Edge, Vec<Bar>>);

/// Why bars are invalid or an edit was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BarError {
    /// Two bars share an identity.
    #[error("bar {0:?} appears more than once")]
    DuplicateBar(String),
    /// An item is on two bars, or twice on one.
    #[error("bar item {0:?} appears more than once")]
    DuplicateItem(String),
    /// An edit named a bar that does not exist.
    #[error("no bar {0:?}")]
    UnknownBar(String),
    /// An edit named an item no bar holds.
    #[error("no bar holds item {0:?}")]
    UnknownItem(String),
}

impl Bars {
    /// No bars at all.
    pub fn new() -> Self {
        Self::default()
    }

    /// These bars with `bar` added inside the others on `edge`.
    #[must_use]
    pub fn with(mut self, edge: Edge, bar: Bar) -> Self {
        self.0.entry(edge).or_default().push(bar);
        self
    }

    /// Whether no edge has a bar.
    pub fn is_empty(&self) -> bool {
        self.0.values().all(Vec::is_empty)
    }

    /// The bars on `edge`, the outermost first.
    pub fn on(&self, edge: Edge) -> &[Bar] {
        self.0.get(&edge).map_or(&[], Vec::as_slice)
    }

    /// The edge `bar` sits on.
    pub fn edge_of(&self, bar: &BarId) -> Option<Edge> {
        self.0
            .iter()
            .find(|(_, bars)| bars.iter().any(|candidate| &candidate.id == bar))
            .map(|(edge, _)| *edge)
    }

    /// The bar named `id`.
    pub fn bar(&self, id: &BarId) -> Option<&Bar> {
        self.0.values().flatten().find(|bar| &bar.id == id)
    }

    /// Every item on every bar, edge by edge.
    pub fn items(&self) -> impl Iterator<Item = &BarItem> {
        self.0.values().flatten().flat_map(|bar| bar.items.iter())
    }

    /// Check that bar names and items are unique.
    pub fn validate(&self) -> Result<(), BarError> {
        let mut bars = BTreeSet::new();
        if let Some(bar) = self.0.values().flatten().find(|bar| !bars.insert(&bar.id)) {
            return Err(BarError::DuplicateBar(bar.id.as_str().to_owned()));
        }
        let mut items = BTreeSet::new();
        match self.items().find(|item| !items.insert(*item)) {
            Some(item) => Err(BarError::DuplicateItem(item.to_string())),
            None => Ok(()),
        }
    }

    /// Move `bar` to `edge`, at `index` from the outside (clamped). An edge
    /// left without bars is dropped, so equal arrangements compare equal.
    pub fn move_bar(&mut self, bar: &BarId, edge: Edge, index: usize) -> Result<(), BarError> {
        let from = self
            .edge_of(bar)
            .ok_or_else(|| BarError::UnknownBar(bar.as_str().to_owned()))?;
        let bars = self.0.get_mut(&from).expect("edge_of found the edge");
        let position = bars
            .iter()
            .position(|candidate| &candidate.id == bar)
            .expect("edge_of found the bar");
        let moved = bars.remove(position);
        if bars.is_empty() {
            self.0.remove(&from);
        }
        let target = self.0.entry(edge).or_default();
        target.insert(index.min(target.len()), moved);
        Ok(())
    }

    /// Move `item` onto the bar `to`, at `index` from the start (clamped).
    pub fn move_item(&mut self, item: &BarItem, to: &BarId, index: usize) -> Result<(), BarError> {
        if self.bar(to).is_none() {
            return Err(BarError::UnknownBar(to.as_str().to_owned()));
        }
        let holder = self
            .0
            .values_mut()
            .flatten()
            .find(|bar| bar.items.contains(item))
            .ok_or_else(|| BarError::UnknownItem(item.to_string()))?;
        holder.items.retain(|candidate| candidate != item);
        let target = self
            .0
            .values_mut()
            .flatten()
            .find(|bar| &bar.id == to)
            .expect("the target bar was checked above");
        target
            .items
            .insert(index.min(target.items.len()), item.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar_id(text: &str) -> BarId {
        BarId::new(text).unwrap()
    }

    fn panel(text: &str) -> BarItem {
        BarItem::Panel(PanelId::new(text).unwrap())
    }

    fn sample() -> Bars {
        Bars::new()
            .with(
                Edge::Left,
                Bar::new(bar_id("side-left"), [panel("bookshelf"), panel("history")]),
            )
            .with(Edge::Top, Bar::new(bar_id("menu"), [BarItem::Workspaces]))
            .with(Edge::Top, Bar::new(bar_id("tools"), []))
    }

    #[test]
    fn items_are_written_as_workspaces_or_a_prefixed_panel_id() {
        assert_eq!(String::from(BarItem::Workspaces), "workspaces");
        assert_eq!(panel("page-list").to_string(), "panel:page-list");
        for text in ["workspaces", "panel:page-list"] {
            let item = BarItem::try_from(text.to_owned()).unwrap();
            assert_eq!(String::from(item), text);
        }
        for bad in ["", "panel:", "panel:Bad Id", "bookshelf", "Workspaces"] {
            let error = BarItem::try_from(bad.to_owned()).unwrap_err();
            assert_eq!(error.0, bad);
            assert!(error.to_string().contains("panel:"));
        }
    }

    #[test]
    fn bar_ids_follow_the_identifier_rules() {
        assert_eq!(bar_id("side-left").as_str(), "side-left");
        assert!(BarId::new("Side Left").is_err());
        assert_eq!(String::from(bar_id("menu")), "menu");
    }

    #[test]
    fn bars_are_found_by_edge_and_name() {
        let bars = sample();
        assert!(!bars.is_empty() && Bars::new().is_empty());
        assert_eq!(bars.on(Edge::Top).len(), 2);
        assert!(bars.on(Edge::Bottom).is_empty());
        assert_eq!(bars.edge_of(&bar_id("menu")), Some(Edge::Top));
        assert_eq!(bars.edge_of(&bar_id("nope")), None);
        assert_eq!(bars.bar(&bar_id("side-left")).unwrap().items.len(), 2);
        assert_eq!(bars.items().count(), 3);
        assert_eq!(bars.validate(), Ok(()));
    }

    #[test]
    fn a_bar_moves_to_another_edge_and_an_emptied_edge_disappears() {
        let mut bars = sample();
        bars.move_bar(&bar_id("side-left"), Edge::Right, 0).unwrap();
        assert_eq!(bars.edge_of(&bar_id("side-left")), Some(Edge::Right));
        assert!(bars.on(Edge::Left).is_empty());
        let mut expected = sample();
        expected.0.remove(&Edge::Left);
        expected.0.insert(
            Edge::Right,
            vec![Bar::new(
                bar_id("side-left"),
                [panel("bookshelf"), panel("history")],
            )],
        );
        assert_eq!(bars, expected);
    }

    #[test]
    fn a_bar_moves_within_its_edge_and_a_large_index_puts_it_innermost() {
        let mut bars = sample();
        bars.move_bar(&bar_id("menu"), Edge::Top, 99).unwrap();
        let names: Vec<_> = bars
            .on(Edge::Top)
            .iter()
            .map(|bar| bar.id.as_str())
            .collect();
        assert_eq!(names, ["tools", "menu"]);
        assert_eq!(
            bars.move_bar(&bar_id("nope"), Edge::Top, 0),
            Err(BarError::UnknownBar("nope".into()))
        );
    }

    #[test]
    fn an_item_moves_between_bars_and_within_one() {
        let mut bars = sample();
        bars.move_item(&panel("history"), &bar_id("tools"), 0)
            .unwrap();
        assert_eq!(
            bars.bar(&bar_id("tools")).unwrap().items,
            [panel("history")]
        );
        assert_eq!(
            bars.bar(&bar_id("side-left")).unwrap().items,
            [panel("bookshelf")]
        );
        bars.move_item(&panel("bookshelf"), &bar_id("tools"), 5)
            .unwrap();
        assert_eq!(
            bars.bar(&bar_id("tools")).unwrap().items,
            [panel("history"), panel("bookshelf")]
        );
        bars.move_item(&panel("bookshelf"), &bar_id("tools"), 0)
            .unwrap();
        assert_eq!(
            bars.bar(&bar_id("tools")).unwrap().items,
            [panel("bookshelf"), panel("history")]
        );
        assert_eq!(bars.validate(), Ok(()));
    }

    #[test]
    fn moving_an_unknown_item_or_onto_an_unknown_bar_is_refused() {
        let mut bars = sample();
        assert_eq!(
            bars.move_item(&panel("history"), &bar_id("nope"), 0),
            Err(BarError::UnknownBar("nope".into()))
        );
        assert_eq!(
            bars.move_item(&panel("navigator"), &bar_id("menu"), 0),
            Err(BarError::UnknownItem("panel:navigator".into()))
        );
        assert_eq!(bars, sample());
    }

    #[test]
    fn validation_names_a_repeated_bar_or_item() {
        let twice = sample().with(Edge::Bottom, Bar::new(bar_id("menu"), []));
        assert_eq!(twice.validate(), Err(BarError::DuplicateBar("menu".into())));
        let item = sample().with(
            Edge::Bottom,
            Bar::new(bar_id("more"), [BarItem::Workspaces]),
        );
        let error = item.validate().unwrap_err();
        assert_eq!(error, BarError::DuplicateItem("workspaces".into()));
        assert!(error.to_string().contains("workspaces"));
    }

    #[test]
    fn bars_round_trip_through_toml_keyed_by_edge() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Holder {
            bars: Bars,
        }
        let holder = Holder { bars: sample() };
        let text = toml::to_string(&holder).unwrap();
        assert!(text.contains("[[bars.left]]"), "{text}");
        assert!(text.contains("\"panel:bookshelf\""), "{text}");
        assert_eq!(toml::from_str::<Holder>(&text).unwrap(), holder);
        let bad = "[[bars.left]]\nid = \"x\"\nitems = [\"panel:Bad\"]\n";
        assert!(toml::from_str::<Holder>(bad).is_err());
    }
}
