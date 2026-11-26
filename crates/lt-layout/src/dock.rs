//! The split and tab tree that hosts panels.
//!
//! The tree is canonical: a tab group is never empty and a split has at least
//! two slots, so two trees that show the same arrangement compare equal.
//! [`DockTree::validate`] rejects anything else and [`DockTree::without_panel`]
//! keeps the form when a panel leaves.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Longest identifier accepted for panels and windows.
const MAX_IDENT: usize = 64;

/// A text identifier was empty, too long, or used a disallowed character.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("identifier {0:?} must be 1 to 64 characters of a-z, 0-9, '.', '_' or '-'")]
pub struct InvalidIdent(pub String);

/// Check the shared identifier rules of [`PanelId`] and the window id.
pub(crate) fn check_ident(text: &str) -> Result<(), InvalidIdent> {
    let ok = !text.is_empty()
        && text.len() <= MAX_IDENT
        && text.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(InvalidIdent(text.to_owned()))
    }
}

/// The stable identity of a panel, such as `bookshelf` or `page-list`. It
/// names the panel in persisted layouts, so it must never change.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PanelId(String);

impl PanelId {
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

impl TryFrom<String> for PanelId {
    type Error = InvalidIdent;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(text)
    }
}

impl From<PanelId> for String {
    fn from(id: PanelId) -> Self {
        id.0
    }
}

/// The direction a split lays its slots out in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Slots sit side by side.
    Horizontal,
    /// Slots are stacked.
    Vertical,
}

/// One child of a split, with its share of the split's extent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    /// The relative size; only the ratio between siblings matters.
    pub weight: f32,
    /// What fills the slot.
    pub node: DockTree,
}

/// A node of the dock tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum DockTree {
    /// Children laid out along an axis.
    Split {
        /// The layout direction.
        axis: Axis,
        /// The children, in order.
        slots: Vec<Slot>,
    },
    /// Panels sharing one tab strip.
    Tabs {
        /// The panels, in tab order.
        panels: Vec<PanelId>,
        /// The index of the shown panel.
        active: usize,
    },
}

/// Why a tree is not canonical.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidTree {
    /// A tab group holds no panel.
    #[error("a tab group is empty")]
    EmptyTabs,
    /// A tab group's active index points past its panels.
    #[error("active tab {active} is out of range for {len} panels")]
    ActiveOutOfRange {
        /// The stored index.
        active: usize,
        /// The number of panels in the group.
        len: usize,
    },
    /// A split has fewer than two slots.
    #[error("a split has {0} slot(s); it needs at least two")]
    ThinSplit(usize),
    /// A slot weight is zero, negative or not finite.
    #[error("a slot weight must be finite and positive")]
    BadWeight,
    /// A panel appears twice.
    #[error("panel {0:?} appears more than once")]
    DuplicatePanel(String),
}

/// The result of taking a panel out of a tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Removal {
    /// The tree that remains, or `None` when the panel was the last one.
    pub tree: Option<DockTree>,
    /// Whether the panel was in the tree.
    pub removed: bool,
}

impl DockTree {
    /// A tab group showing its first panel.
    pub fn tabs(panels: impl IntoIterator<Item = PanelId>) -> Self {
        Self::Tabs {
            panels: panels.into_iter().collect(),
            active: 0,
        }
    }

    /// A split of equally weighted children.
    pub fn split(axis: Axis, children: impl IntoIterator<Item = DockTree>) -> Self {
        let slots = children
            .into_iter()
            .map(|node| Slot { weight: 1.0, node })
            .collect();
        Self::Split { axis, slots }
    }

    /// The panels in document order.
    pub fn panels(&self) -> Vec<&PanelId> {
        match self {
            Self::Tabs { panels, .. } => panels.iter().collect(),
            Self::Split { slots, .. } => slots.iter().flat_map(|slot| slot.node.panels()).collect(),
        }
    }

    /// Whether `panel` is in the tree.
    pub fn contains(&self, panel: &PanelId) -> bool {
        self.panels().contains(&panel)
    }

    /// Check the tree is canonical and holds each panel once.
    pub fn validate(&self) -> Result<(), InvalidTree> {
        self.validate_shape()?;
        let mut seen = BTreeSet::new();
        match self.panels().into_iter().find(|panel| !seen.insert(*panel)) {
            Some(panel) => Err(InvalidTree::DuplicatePanel(panel.as_str().to_owned())),
            None => Ok(()),
        }
    }

    fn validate_shape(&self) -> Result<(), InvalidTree> {
        match self {
            Self::Tabs { panels, .. } if panels.is_empty() => Err(InvalidTree::EmptyTabs),
            Self::Tabs { panels, active } if *active >= panels.len() => {
                Err(InvalidTree::ActiveOutOfRange {
                    active: *active,
                    len: panels.len(),
                })
            }
            Self::Tabs { .. } => Ok(()),
            Self::Split { slots, .. } if slots.len() < 2 => {
                Err(InvalidTree::ThinSplit(slots.len()))
            }
            Self::Split { slots, .. } => {
                if slots
                    .iter()
                    .any(|slot| !(slot.weight.is_finite() && slot.weight > 0.0))
                {
                    return Err(InvalidTree::BadWeight);
                }
                slots.iter().try_for_each(|slot| slot.node.validate_shape())
            }
        }
    }

    /// Take `panel` out and re-canonicalise: an emptied tab group disappears,
    /// a split left with one slot becomes that slot, and the active tab moves
    /// to the nearest survivor.
    pub fn without_panel(self, panel: &PanelId) -> Removal {
        match self {
            Self::Tabs { mut panels, active } => {
                let Some(index) = panels.iter().position(|candidate| candidate == panel) else {
                    return Removal {
                        tree: Some(Self::Tabs { panels, active }),
                        removed: false,
                    };
                };
                panels.remove(index);
                if panels.is_empty() {
                    return Removal {
                        tree: None,
                        removed: true,
                    };
                }
                let active = match active.cmp(&index) {
                    std::cmp::Ordering::Greater => active - 1,
                    _ => active.min(panels.len() - 1),
                };
                Removal {
                    tree: Some(Self::Tabs { panels, active }),
                    removed: true,
                }
            }
            Self::Split { axis, slots } => {
                let mut removed = false;
                let mut kept = Vec::with_capacity(slots.len());
                for slot in slots {
                    let outcome = slot.node.without_panel(panel);
                    removed |= outcome.removed;
                    if let Some(node) = outcome.tree {
                        kept.push(Slot {
                            weight: slot.weight,
                            node,
                        });
                    }
                }
                let tree = match kept.len() {
                    0 => None,
                    1 => kept.pop().map(|slot| slot.node),
                    _ => Some(Self::Split { axis, slots: kept }),
                };
                Removal { tree, removed }
            }
        }
    }

    /// Add `panel` to the first tab group in document order and show it.
    pub fn insert_into_first_tabs(&mut self, panel: PanelId) {
        self.add_to_first_tabs(panel, true);
    }

    /// Add `panel` at the end of the first tab group in document order,
    /// showing it only when `show` is set.
    pub fn add_to_first_tabs(&mut self, panel: PanelId, show: bool) {
        match self {
            Self::Tabs { panels, active } => {
                panels.push(panel);
                if show {
                    *active = panels.len() - 1;
                }
            }
            Self::Split { slots, .. } => {
                if let Some(slot) = slots.first_mut() {
                    slot.node.add_to_first_tabs(panel, show);
                }
            }
        }
    }

    /// The shown panel of the first tab group in document order: where
    /// keyboard focus lands when it enters this tree.
    pub fn active_panel(&self) -> Option<&PanelId> {
        match self {
            Self::Tabs { panels, active } => panels.get(*active),
            Self::Split { slots, .. } => slots.first().and_then(|slot| slot.node.active_panel()),
        }
    }

    /// The shown panel of every tab group, in document order: what is on
    /// screen while the tree is.
    pub fn active_panels(&self) -> Vec<&PanelId> {
        match self {
            Self::Tabs { panels, active } => panels.get(*active).into_iter().collect(),
            Self::Split { slots, .. } => slots
                .iter()
                .flat_map(|slot| slot.node.active_panels())
                .collect(),
        }
    }

    /// Whether `panel` is the shown tab of its group.
    pub fn is_shown(&self, panel: &PanelId) -> bool {
        match self {
            Self::Tabs { panels, active } => panels.get(*active) == Some(panel),
            Self::Split { slots, .. } => slots.iter().any(|slot| slot.node.is_shown(panel)),
        }
    }

    /// Show `panel` in its tab group. Returns whether the tree holds it.
    pub fn activate(&mut self, panel: &PanelId) -> bool {
        match self {
            Self::Tabs { panels, active } => {
                match panels.iter().position(|candidate| candidate == panel) {
                    Some(index) => {
                        *active = index;
                        true
                    }
                    None => false,
                }
            }
            Self::Split { slots, .. } => slots.iter_mut().any(|slot| slot.node.activate(panel)),
        }
    }

    /// Move `panel` to `index` within its tab group (clamped to the group),
    /// keeping the shown panel shown. Returns whether the tree holds it.
    pub fn move_tab(&mut self, panel: &PanelId, index: usize) -> bool {
        match self {
            Self::Tabs { panels, active } => {
                let Some(from) = panels.iter().position(|candidate| candidate == panel) else {
                    return false;
                };
                let shown = panels.get(*active).cloned();
                let moved = panels.remove(from);
                panels.insert(index.min(panels.len()), moved);
                if let Some(shown) = shown {
                    *active = panels
                        .iter()
                        .position(|candidate| *candidate == shown)
                        .unwrap_or(0);
                }
                true
            }
            Self::Split { slots, .. } => slots
                .iter_mut()
                .any(|slot| slot.node.move_tab(panel, index)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn id(text: &str) -> PanelId {
        PanelId::new(text).unwrap()
    }

    fn tabs(names: &[&str]) -> DockTree {
        DockTree::tabs(names.iter().map(|name| id(name)))
    }

    #[test]
    fn identifiers_accept_lowercase_digits_and_separators() {
        for good in ["bookshelf", "page-list", "a.b_c-9", &"x".repeat(64)] {
            assert!(PanelId::new(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn identifiers_reject_empty_long_uppercase_and_spaced_text() {
        for bad in ["", "Bookshelf", "has space", "ünï", &"x".repeat(65)] {
            let error = PanelId::new(bad).unwrap_err();
            assert_eq!(error.0, bad);
            assert!(error.to_string().contains("identifier"));
        }
    }

    #[test]
    fn panels_come_out_in_document_order() {
        let tree = DockTree::split(Axis::Horizontal, [tabs(&["a", "b"]), tabs(&["c"])]);
        let names: Vec<_> = tree.panels().iter().map(|panel| panel.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
        assert!(tree.contains(&id("c")));
        assert!(!tree.contains(&id("z")));
    }

    #[test]
    fn canonical_trees_validate() {
        let tree = DockTree::split(Axis::Vertical, [tabs(&["a"]), tabs(&["b", "c"])]);
        assert_eq!(tree.validate(), Ok(()));
    }

    #[test]
    fn validation_names_each_way_a_tree_can_be_malformed() {
        assert_eq!(DockTree::tabs([]).validate(), Err(InvalidTree::EmptyTabs));
        let past = DockTree::Tabs {
            panels: vec![id("a")],
            active: 1,
        };
        assert_eq!(
            past.validate(),
            Err(InvalidTree::ActiveOutOfRange { active: 1, len: 1 })
        );
        let thin = DockTree::split(Axis::Horizontal, [tabs(&["a"])]);
        assert_eq!(thin.validate(), Err(InvalidTree::ThinSplit(1)));
        let mut weighted = DockTree::split(Axis::Horizontal, [tabs(&["a"]), tabs(&["b"])]);
        if let DockTree::Split { slots, .. } = &mut weighted {
            slots[1].weight = f32::NAN;
        }
        assert_eq!(weighted.validate(), Err(InvalidTree::BadWeight));
        let twice = DockTree::split(Axis::Horizontal, [tabs(&["a"]), tabs(&["a"])]);
        assert_eq!(
            twice.validate(),
            Err(InvalidTree::DuplicatePanel("a".into()))
        );
        assert!(InvalidTree::ThinSplit(1).to_string().contains("two"));
    }

    #[test]
    fn removing_a_tab_before_the_active_one_keeps_the_same_panel_active() {
        let tree = DockTree::Tabs {
            panels: vec![id("a"), id("b"), id("c")],
            active: 2,
        };
        let out = tree.without_panel(&id("a"));
        assert!(out.removed);
        assert_eq!(
            out.tree,
            Some(DockTree::Tabs {
                panels: vec![id("b"), id("c")],
                active: 1
            })
        );
    }

    #[test]
    fn removing_the_active_last_tab_activates_its_neighbour() {
        let tree = DockTree::Tabs {
            panels: vec![id("a"), id("b")],
            active: 1,
        };
        let out = tree.without_panel(&id("b"));
        assert_eq!(
            out.tree,
            Some(DockTree::Tabs {
                panels: vec![id("a")],
                active: 0
            })
        );
    }

    #[test]
    fn removing_the_active_middle_tab_activates_the_next_one() {
        let tree = DockTree::Tabs {
            panels: vec![id("a"), id("b"), id("c")],
            active: 1,
        };
        let out = tree.without_panel(&id("b"));
        assert_eq!(
            out.tree,
            Some(DockTree::Tabs {
                panels: vec![id("a"), id("c")],
                active: 1
            })
        );
    }

    #[test]
    fn removing_the_only_panel_leaves_no_tree() {
        let out = tabs(&["a"]).without_panel(&id("a"));
        assert_eq!(
            out,
            Removal {
                tree: None,
                removed: true
            }
        );
    }

    #[test]
    fn removing_an_absent_panel_changes_nothing() {
        let tree = tabs(&["a", "b"]);
        let out = tree.clone().without_panel(&id("z"));
        assert_eq!(
            out,
            Removal {
                tree: Some(tree),
                removed: false
            }
        );
    }

    #[test]
    fn a_split_left_with_one_slot_collapses_into_it() {
        let tree = DockTree::split(Axis::Horizontal, [tabs(&["a"]), tabs(&["b", "c"])]);
        let out = tree.without_panel(&id("a"));
        assert_eq!(out.tree, Some(tabs(&["b", "c"])));
    }

    #[test]
    fn collapse_cascades_through_nested_splits_and_keeps_weights() {
        let inner = DockTree::split(Axis::Vertical, [tabs(&["a"]), tabs(&["b"])]);
        let mut tree = DockTree::split(Axis::Horizontal, [inner, tabs(&["c"])]);
        if let DockTree::Split { slots, .. } = &mut tree {
            slots[0].weight = 3.0;
        }
        let out = tree.without_panel(&id("a"));
        let mut expected = DockTree::split(Axis::Horizontal, [tabs(&["b"]), tabs(&["c"])]);
        if let DockTree::Split { slots, .. } = &mut expected {
            slots[0].weight = 3.0;
        }
        assert_eq!(out.tree, Some(expected));
        assert_eq!(out.tree.unwrap().validate(), Ok(()));
    }

    #[test]
    fn a_split_whose_children_all_vanish_leaves_no_tree() {
        let tree = DockTree::split(Axis::Horizontal, [tabs(&["a"]), tabs(&["a2"])]);
        let first = tree.without_panel(&id("a")).tree.unwrap();
        assert_eq!(first.without_panel(&id("a2")).tree, None);
    }

    #[test]
    fn inserting_goes_into_the_first_tab_group_and_activates_it() {
        let mut tree = DockTree::split(Axis::Horizontal, [tabs(&["a"]), tabs(&["b"])]);
        tree.insert_into_first_tabs(id("n"));
        let names: Vec<_> = tree.panels().iter().map(|panel| panel.as_str()).collect();
        assert_eq!(names, ["a", "n", "b"]);
        if let DockTree::Split { slots, .. } = &tree {
            assert!(matches!(&slots[0].node, DockTree::Tabs { active: 1, .. }));
        }
    }

    #[test]
    fn adding_without_showing_keeps_the_shown_tab() {
        let mut tree = DockTree::split(Axis::Horizontal, [tabs(&["a", "b"]), tabs(&["c"])]);
        tree.add_to_first_tabs(id("n"), false);
        assert_eq!(tree.active_panel(), Some(&id("a")));
        assert!(tree.contains(&id("n")) && !tree.is_shown(&id("n")));
    }

    #[test]
    fn the_active_panel_is_the_shown_tab_of_the_first_group() {
        let tree = DockTree::split(
            Axis::Vertical,
            [
                DockTree::Tabs {
                    panels: vec![id("a"), id("b")],
                    active: 1,
                },
                tabs(&["c"]),
            ],
        );
        assert_eq!(tree.active_panel(), Some(&id("b")));
        assert_eq!(tree.active_panels(), [&id("b"), &id("c")]);
        assert!(tree.is_shown(&id("b")) && tree.is_shown(&id("c")));
        assert!(!tree.is_shown(&id("a")) && !tree.is_shown(&id("z")));
        let past = DockTree::Tabs {
            panels: vec![id("a")],
            active: 3,
        };
        assert_eq!(past.active_panel(), None);
        assert!(past.active_panels().is_empty());
    }

    #[test]
    fn activating_shows_a_tab_wherever_it_is() {
        let mut tree = DockTree::split(Axis::Horizontal, [tabs(&["a", "b"]), tabs(&["c", "d"])]);
        assert!(tree.activate(&id("d")));
        assert!(tree.is_shown(&id("d")) && tree.is_shown(&id("a")));
        assert!(tree.activate(&id("b")));
        assert_eq!(tree.active_panel(), Some(&id("b")));
        assert!(!tree.activate(&id("z")));
    }

    #[test]
    fn moving_a_tab_reorders_its_group_and_keeps_the_shown_tab() {
        let mut tree = DockTree::Tabs {
            panels: vec![id("a"), id("b"), id("c")],
            active: 1,
        };
        assert!(tree.move_tab(&id("a"), 2));
        assert_eq!(
            tree,
            DockTree::Tabs {
                panels: vec![id("b"), id("c"), id("a")],
                active: 0
            }
        );
        assert!(tree.move_tab(&id("c"), 0));
        assert_eq!(tree.active_panel(), Some(&id("b")));
        assert_eq!(tree.panels(), [&id("c"), &id("b"), &id("a")]);
        assert!(!tree.move_tab(&id("z"), 0));
        let mut split = DockTree::split(Axis::Horizontal, [tabs(&["a"]), tabs(&["b", "c"])]);
        assert!(split.move_tab(&id("c"), 0));
        assert_eq!(split.panels(), [&id("a"), &id("c"), &id("b")]);
        assert!(split.is_shown(&id("b")));
        assert!(!split.move_tab(&id("z"), 0));
    }

    #[test]
    fn a_dock_tree_round_trips_through_toml() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Holder {
            tree: DockTree,
        }
        let tree = DockTree::split(
            Axis::Vertical,
            [
                tabs(&["a", "b"]),
                DockTree::split(Axis::Horizontal, [tabs(&["c"]), tabs(&["d"])]),
            ],
        );
        let holder = Holder { tree };
        let text = toml::to_string(&holder).unwrap();
        assert_eq!(toml::from_str::<Holder>(&text).unwrap(), holder);
    }

    #[test]
    fn a_stored_identifier_that_breaks_the_rules_fails_to_load() {
        let text = "kind = \"tabs\"\npanels = [\"Bad Name\"]\nactive = 0\n";
        assert!(toml::from_str::<DockTree>(text).is_err());
    }
}
