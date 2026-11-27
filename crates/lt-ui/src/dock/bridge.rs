//! Kit's dock state on one side, the `lt-layout` model on the other.
//!
//! Kit owns the live docks and serialises them as [`DockAreaState`]; the host
//! owns the layout model. The bridge reads one into the other and builds a
//! Kit [`DockLayout`] from a model tree, so the model drives every restore and
//! move, and a test can check that the two never drift.

use std::collections::BTreeMap;

use gpui_kit::{
    App, Axis as KitAxis, Entity,
    component::dock::{
        DockAreaState, DockLayout, DockPlacement, PanelInfo, PanelState, panel_handle,
    },
    px,
};
use lt_layout::{
    Axis, DockSide, DockTree, PanelId, Slot,
    window::{Dock, Reader},
};

use super::panels::{DockPanel, PANEL_NAME};

/// Why Kit's state or a model tree cannot cross the bridge.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum BridgeError {
    /// A leaf is not one of Leafturn's panels.
    #[error("panel state {0:?} is not a Leafturn panel")]
    ForeignPanel(String),
    /// A panel's dump has no usable `id`.
    #[error("panel dump has no valid id: {0}")]
    BadPanelId(String),
    /// A panel appears outside a tab group.
    #[error("a panel is not inside a tab group")]
    LooseLeaf,
    /// A tab group holds something that is not a panel.
    #[error("a tab group child is not a panel")]
    NonPanelTab,
    /// A split's sizes do not match its children.
    #[error("a split has {children} children but {sizes} sizes")]
    SizeMismatch {
        /// Number of children.
        children: usize,
        /// Number of sizes.
        sizes: usize,
    },
    /// A dock claims the centre placement.
    #[error("a side dock is placed in the centre")]
    CentreDock,
    /// The model names a panel the pool does not have.
    #[error("no panel entity for {0:?}")]
    MissingPanel(String),
}

/// Reads Kit's state as the trees of a model [`Reader`]. The edges and bars
/// are not Kit's, so they come from `previous`, as does the open state of a
/// dock whose edge is not pinned: the reveal layer keeps that Kit dock closed.
pub fn reader_from_state(state: &DockAreaState, previous: &Reader) -> Result<Reader, BridgeError> {
    let mut docks = BTreeMap::new();
    for dock in [&state.left_dock, &state.right_dock, &state.bottom_dock]
        .into_iter()
        .flatten()
    {
        let side = match dock.placement() {
            DockPlacement::Left => DockSide::Left,
            DockPlacement::Right => DockSide::Right,
            DockPlacement::Bottom => DockSide::Bottom,
            DockPlacement::Center => return Err(BridgeError::CentreDock),
        };
        // An emptied dock is not part of the layout.
        let Some(tree) = tree_from_state(dock.panel())? else {
            continue;
        };
        let pinned = previous.edge(side.edge()).mode == lt_layout::RevealMode::Pinned;
        let open = match previous.docks.get(&side) {
            Some(before) if !pinned => before.open,
            _ => dock.open(),
        };
        docks.insert(
            side,
            Dock {
                tree,
                size: f32::from(dock.size()),
                open,
            },
        );
    }
    let mut reader = previous.clone();
    reader.center = tree_from_state(&state.center)?;
    reader.docks = docks;
    Ok(reader)
}

/// The tree a Kit pane describes, or `None` when it holds no panel.
fn tree_from_state(state: &PanelState) -> Result<Option<DockTree>, BridgeError> {
    match &state.info {
        PanelInfo::Tabs { active_index } => {
            if state.children.is_empty() {
                return Ok(None);
            }
            let panels = state
                .children
                .iter()
                .map(panel_id)
                .collect::<Result<Vec<_>, _>>()?;
            let active = (*active_index).min(panels.len() - 1);
            Ok(Some(DockTree::Tabs { panels, active }))
        }
        PanelInfo::Stack { sizes, .. } => {
            if sizes.len() != state.children.len() {
                return Err(BridgeError::SizeMismatch {
                    children: state.children.len(),
                    sizes: sizes.len(),
                });
            }
            let mut slots = Vec::new();
            for (child, weight) in state.children.iter().zip(weights(sizes)) {
                if let Some(node) = tree_from_state(child)? {
                    slots.push(Slot { weight, node });
                }
            }
            let axis = match state.info.axis() {
                Some(KitAxis::Vertical) => Axis::Vertical,
                _ => Axis::Horizontal,
            };
            Ok(match slots.len() {
                0 => None,
                1 => Some(slots.remove(0).node),
                _ => Some(DockTree::Split { axis, slots }),
            })
        }
        PanelInfo::Panel(_) => Err(BridgeError::LooseLeaf),
    }
}

/// A split's slot sizes as weights: Kit reports the pixels it measured, the
/// model keeps proportions, so the smallest slot weighs 1. A slot Kit has not
/// measured weighs 1 too.
fn weights(sizes: &[gpui_kit::Pixels]) -> Vec<f32> {
    let sizes: Vec<f32> = sizes
        .iter()
        .map(|size| f32::from(*size))
        .map(|size| {
            if size > 0.0 && size.is_finite() {
                size
            } else {
                0.0
            }
        })
        .collect();
    let unit = sizes
        .iter()
        .copied()
        .filter(|size| *size > 0.0)
        .fold(f32::INFINITY, f32::min);
    sizes
        .into_iter()
        .map(|size| {
            if size > 0.0 {
                // Measured pixels divide unevenly; three decimals keep the
                // proportions a person set and drop the rounding noise.
                ((size / unit) * 1000.0).round() / 1000.0
            } else {
                1.0
            }
        })
        .collect()
}

fn panel_id(state: &PanelState) -> Result<PanelId, BridgeError> {
    if state.panel_name != PANEL_NAME {
        return Err(BridgeError::ForeignPanel(state.panel_name.clone()));
    }
    let PanelInfo::Panel(value) = &state.info else {
        return Err(BridgeError::NonPanelTab);
    };
    let text = value
        .get("id")
        .and_then(|id| id.as_str())
        .ok_or_else(|| BridgeError::BadPanelId(value.to_string()))?;
    PanelId::new(text).map_err(|error| BridgeError::BadPanelId(error.to_string()))
}

/// Builds a Kit layout from a model tree, taking panel entities from `pool`.
pub fn layout_from_tree(
    tree: &DockTree,
    pool: &BTreeMap<PanelId, Entity<DockPanel>>,
    cx: &App,
) -> Result<DockLayout, BridgeError> {
    match tree {
        DockTree::Tabs { panels, active } => {
            let mut layout = DockLayout::tabs();
            for id in panels {
                let panel = pool
                    .get(id)
                    .ok_or_else(|| BridgeError::MissingPanel(id.as_str().to_owned()))?;
                layout = layout.panel_view(panel_handle(panel.clone()), cx);
            }
            Ok(layout.active_index(*active))
        }
        DockTree::Split { axis, slots } => {
            let mut layout = match axis {
                Axis::Horizontal => DockLayout::h_split(),
                Axis::Vertical => DockLayout::v_split(),
            };
            for slot in slots {
                layout = layout.child(
                    layout_from_tree(&slot.node, pool, cx)?,
                    Some(px(slot.weight)),
                );
            }
            Ok(layout)
        }
    }
}

/// The Kit placement of a model dock side.
pub const fn placement(side: DockSide) -> DockPlacement {
    match side {
        DockSide::Left => DockPlacement::Left,
        DockSide::Right => DockPlacement::Right,
        DockSide::Bottom => DockPlacement::Bottom,
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::dock::DockState;
    use lt_layout::{Edge, RevealMode, window::EdgeSetting};
    use serde_json::json;

    use super::*;

    fn id(text: &str) -> PanelId {
        PanelId::new(text).unwrap()
    }

    fn leaf(id: &str) -> PanelState {
        let mut state = PanelState::new(PANEL_NAME);
        state.info = PanelInfo::panel(json!({ "id": id }));
        state
    }

    fn tabs(ids: &[&str], active: usize) -> PanelState {
        let mut state = PanelState::new("Tabs");
        state.info = PanelInfo::tabs(active);
        state.children = ids.iter().map(|id| leaf(id)).collect();
        state
    }

    fn stack(children: Vec<PanelState>, sizes: &[f32], axis: KitAxis) -> PanelState {
        let mut state = PanelState::new("Stack");
        state.info = PanelInfo::stack(sizes.iter().map(|size| px(*size)).collect(), axis);
        state.children = children;
        state
    }

    fn area(center: PanelState, docks: Vec<DockState>) -> DockAreaState {
        let mut state = DockAreaState {
            center,
            ..DockAreaState::default()
        };
        for dock in docks {
            match dock.placement() {
                DockPlacement::Left => state.left_dock = Some(dock),
                DockPlacement::Right => state.right_dock = Some(dock),
                DockPlacement::Bottom => state.bottom_dock = Some(dock),
                DockPlacement::Center => unreachable!("tests build side docks"),
            }
        }
        state
    }

    fn previous() -> Reader {
        Reader::new(DockTree::tabs([id("viewer")]))
    }

    #[test]
    fn kit_state_reads_into_the_model_with_splits_and_open_docks() {
        let left = stack(
            vec![
                tabs(&["bookshelf", "history"], 1),
                tabs(&["folder-tree"], 0),
            ],
            &[506.666_7, 253.333_3],
            KitAxis::Vertical,
        );
        let state = area(
            tabs(&["viewer"], 0),
            vec![
                DockState::new(left, DockPlacement::Left, px(300.0), true),
                DockState::new(
                    tabs(&["file-info"], 0),
                    DockPlacement::Right,
                    px(250.0),
                    false,
                ),
                DockState::new(tabs(&[], 0), DockPlacement::Bottom, px(100.0), true),
            ],
        );
        let reader = reader_from_state(&state, &previous()).unwrap();
        assert_eq!(reader.center, Some(DockTree::tabs([id("viewer")])));
        let left = &reader.docks[&DockSide::Left];
        assert_eq!((left.size, left.open), (300.0, true));
        assert_eq!(
            left.tree,
            DockTree::Split {
                axis: Axis::Vertical,
                slots: vec![
                    Slot {
                        weight: 2.0,
                        node: DockTree::Tabs {
                            panels: vec![id("bookshelf"), id("history")],
                            active: 1,
                        },
                    },
                    Slot {
                        weight: 1.0,
                        node: DockTree::tabs([id("folder-tree")]),
                    },
                ],
            }
        );
        // A slot Kit has not measured weighs as the smallest.
        assert_eq!(weights(&[px(0.0), px(30.0), px(f32::NAN)]), [1.0, 1.0, 1.0]);
        assert!(!reader.docks[&DockSide::Right].open);
        // An emptied dock leaves the layout.
        assert!(!reader.docks.contains_key(&DockSide::Bottom));
    }

    #[test]
    fn an_empty_centre_and_a_collapsed_split_read_back_simply() {
        let center = stack(vec![tabs(&[], 0)], &[1.0], KitAxis::Horizontal);
        let one = stack(vec![tabs(&["history"], 4)], &[1.0], KitAxis::Horizontal);
        let state = area(
            center,
            vec![DockState::new(one, DockPlacement::Left, px(200.0), true)],
        );
        let reader = reader_from_state(&state, &previous()).unwrap();
        assert_eq!(reader.center, None);
        assert_eq!(
            reader.docks[&DockSide::Left].tree,
            DockTree::tabs([id("history")])
        );
    }

    #[test]
    fn a_dock_on_a_revealed_edge_keeps_its_model_open_state() {
        let mut before = previous();
        before.edges.insert(
            Edge::Right,
            EdgeSetting {
                mode: RevealMode::AutoHide,
                ..EdgeSetting::default()
            },
        );
        before.docks.insert(
            DockSide::Right,
            Dock {
                tree: DockTree::tabs([id("navigator")]),
                size: 280.0,
                open: true,
            },
        );
        // The reveal layer keeps the Kit dock closed.
        let state = area(
            tabs(&["viewer"], 0),
            vec![DockState::new(
                tabs(&["navigator"], 0),
                DockPlacement::Right,
                px(280.0),
                false,
            )],
        );
        let reader = reader_from_state(&state, &before).unwrap();
        assert!(reader.docks[&DockSide::Right].open);
        assert_eq!(reader.edges, before.edges);
    }

    #[test]
    fn foreign_or_malformed_states_are_refused() {
        let mut foreign = tabs(&["viewer"], 0);
        foreign.children[0].panel_name = "other".into();
        let refused = |center: PanelState| reader_from_state(&area(center, vec![]), &previous());
        assert_eq!(
            refused(foreign),
            Err(BridgeError::ForeignPanel("other".into()))
        );
        let mut no_id = tabs(&["viewer"], 0);
        no_id.children[0].info = PanelInfo::panel(json!({}));
        assert!(matches!(refused(no_id), Err(BridgeError::BadPanelId(_))));
        let mut bad_id = tabs(&["viewer"], 0);
        bad_id.children[0].info = PanelInfo::panel(json!({ "id": "Bad Id" }));
        assert!(matches!(refused(bad_id), Err(BridgeError::BadPanelId(_))));
        let mut nested = tabs(&["viewer"], 0);
        nested.children[0].info = PanelInfo::tabs(0);
        assert_eq!(refused(nested), Err(BridgeError::NonPanelTab));
        assert_eq!(refused(leaf("viewer")), Err(BridgeError::LooseLeaf));
        let uneven = stack(vec![tabs(&["viewer"], 0)], &[1.0, 2.0], KitAxis::Horizontal);
        assert_eq!(
            refused(uneven),
            Err(BridgeError::SizeMismatch {
                children: 1,
                sizes: 2
            })
        );
        let mut centre_dock = area(tabs(&["viewer"], 0), vec![]);
        centre_dock.left_dock = Some(DockState::new(
            tabs(&["history"], 0),
            DockPlacement::Center,
            px(10.0),
            true,
        ));
        assert_eq!(
            reader_from_state(&centre_dock, &previous()),
            Err(BridgeError::CentreDock)
        );
        assert_eq!(placement(DockSide::Bottom), DockPlacement::Bottom);
    }
}
