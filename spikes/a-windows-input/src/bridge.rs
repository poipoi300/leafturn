//! Kit's dock state on one side, the `lt-layout` model on the other.
//!
//! Kit owns the live dock and serialises it as [`DockAreaState`]; Leafturn
//! owns the layout model. The bridge reads one into the other and builds a
//! Kit [`DockLayout`] from a model tree, so the model can drive a restore and
//! a detach, and a test can check the two never drift.

use std::collections::BTreeMap;

use gpui_kit::component::dock::{
    DockAreaState, DockLayout, DockPlacement, PanelInfo, PanelState, panel_handle,
};
use gpui_kit::{App, Axis as KitAxis, Entity, px};
use lt_layout::dock::Slot;
use lt_layout::window::{Dock, Reader};
use lt_layout::{Axis, DockSide, DockTree, PanelId};

use crate::panels::{PANEL_NAME, ProbePanel};

/// Why Kit's state or a model tree cannot cross the bridge.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum BridgeError {
    /// A leaf is not one of the probe's panels.
    #[error("panel state {0:?} is not a probe panel")]
    ForeignPanel(String),
    /// A probe panel's dump has no usable `id`.
    #[error("probe panel dump has no valid id: {0}")]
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

/// Read Kit's state as a model [`Reader`] (without edge settings).
pub fn reader_from_state(state: &DockAreaState) -> Result<Reader, BridgeError> {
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
        let tree = tree_from_state(dock.panel())?;
        docks.insert(
            side,
            Dock {
                tree,
                size: f32::from(dock.size()),
                open: dock.open(),
            },
        );
    }
    let mut reader = Reader::new(tree_from_state(&state.center)?);
    reader.docks = docks;
    Ok(reader)
}

fn tree_from_state(state: &PanelState) -> Result<DockTree, BridgeError> {
    match &state.info {
        PanelInfo::Tabs { active_index } => {
            let panels = state
                .children
                .iter()
                .map(panel_id)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(DockTree::Tabs {
                panels,
                active: *active_index,
            })
        }
        PanelInfo::Stack { sizes, .. } => {
            if sizes.len() != state.children.len() {
                return Err(BridgeError::SizeMismatch {
                    children: state.children.len(),
                    sizes: sizes.len(),
                });
            }
            let mut slots = state
                .children
                .iter()
                .zip(sizes)
                .map(|(child, size)| {
                    let weight = f32::from(*size);
                    Ok(Slot {
                        weight: if weight > 0.0 { weight } else { 1.0 },
                        node: tree_from_state(child)?,
                    })
                })
                .collect::<Result<Vec<_>, BridgeError>>()?;
            let axis = match state.info.axis() {
                Some(KitAxis::Vertical) => Axis::Vertical,
                _ => Axis::Horizontal,
            };
            if slots.len() == 1 {
                return Ok(slots.remove(0).node);
            }
            Ok(DockTree::Split { axis, slots })
        }
        PanelInfo::Panel(_) => Err(BridgeError::LooseLeaf),
    }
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

/// Build a Kit layout from a model tree, taking panel entities from `pool`.
pub fn layout_from_tree(
    tree: &DockTree,
    pool: &BTreeMap<PanelId, Entity<ProbePanel>>,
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
pub fn placement(side: DockSide) -> DockPlacement {
    match side {
        DockSide::Left => DockPlacement::Left,
        DockSide::Right => DockPlacement::Right,
        DockSide::Bottom => DockPlacement::Bottom,
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::Pixels;
    use gpui_kit::component::dock::DockState;
    use serde_json::json;

    use super::*;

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
        state.info = PanelInfo::stack(sizes.iter().map(|s| px(*s)).collect(), axis);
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
                DockPlacement::Center => {}
            }
        }
        state
    }

    fn id(text: &str) -> PanelId {
        PanelId::new(text).unwrap()
    }

    #[test]
    fn a_single_tab_group_under_a_one_slot_stack_collapses_to_the_tabs() {
        let center = stack(vec![tabs(&["viewer"], 0)], &[800.0], KitAxis::Horizontal);
        let reader = reader_from_state(&area(center, vec![])).unwrap();
        assert_eq!(
            reader.center,
            Some(DockTree::Tabs {
                panels: vec![id("viewer")],
                active: 0
            })
        );
    }

    #[test]
    fn docks_carry_their_side_size_and_open_flag() {
        let left = DockState::new(
            tabs(&["bookshelf", "page-list"], 1),
            DockPlacement::Left,
            px(240.0),
            true,
        );
        let bottom = DockState::new(tabs(&["info"], 0), DockPlacement::Bottom, px(120.0), false);
        let reader = reader_from_state(&area(tabs(&["viewer"], 0), vec![left, bottom])).unwrap();
        let left = &reader.docks[&DockSide::Left];
        assert_eq!((left.size, left.open), (240.0, true));
        assert_eq!(
            left.tree,
            DockTree::Tabs {
                panels: vec![id("bookshelf"), id("page-list")],
                active: 1
            }
        );
        assert!(!reader.docks[&DockSide::Bottom].open);
        assert!(!reader.docks.contains_key(&DockSide::Right));
    }

    #[test]
    fn a_split_keeps_its_axis_and_pixel_sizes_as_weights() {
        let center = stack(
            vec![tabs(&["viewer"], 0), tabs(&["compare"], 0)],
            &[300.0, 0.0],
            KitAxis::Vertical,
        );
        let reader = reader_from_state(&area(center, vec![])).unwrap();
        let Some(DockTree::Split { axis, slots }) = reader.center else {
            panic!("expected a split")
        };
        assert_eq!(axis, Axis::Vertical);
        assert_eq!(
            slots.iter().map(|s| s.weight).collect::<Vec<_>>(),
            [300.0, 1.0]
        );
    }

    #[test]
    fn a_dock_in_the_centre_is_refused() {
        let dock = DockState::new(tabs(&["info"], 0), DockPlacement::Center, px(10.0), true);
        let mut state = area(tabs(&["viewer"], 0), vec![]);
        state.left_dock = Some(dock);
        assert_eq!(reader_from_state(&state), Err(BridgeError::CentreDock));
    }

    #[test]
    fn malformed_state_is_reported_precisely() {
        let loose = area(leaf("viewer"), vec![]);
        assert_eq!(reader_from_state(&loose), Err(BridgeError::LooseLeaf));

        let mismatch = stack(
            vec![tabs(&["a"], 0), tabs(&["b"], 0)],
            &[1.0],
            KitAxis::Horizontal,
        );
        assert_eq!(
            reader_from_state(&area(mismatch, vec![])),
            Err(BridgeError::SizeMismatch {
                children: 2,
                sizes: 1
            })
        );

        let mut foreign = tabs(&["a"], 0);
        foreign.children[0].panel_name = "other".into();
        assert_eq!(
            reader_from_state(&area(foreign, vec![])),
            Err(BridgeError::ForeignPanel("other".into()))
        );

        let mut no_id = tabs(&["a"], 0);
        no_id.children[0].info = PanelInfo::panel(json!({}));
        assert!(matches!(
            reader_from_state(&area(no_id, vec![])),
            Err(BridgeError::BadPanelId(_))
        ));

        let mut bad_id = tabs(&["a"], 0);
        bad_id.children[0].info = PanelInfo::panel(json!({ "id": "Bad Id" }));
        assert!(matches!(
            reader_from_state(&area(bad_id, vec![])),
            Err(BridgeError::BadPanelId(_))
        ));

        let mut nested = tabs(&["a"], 0);
        nested.children[0].info = PanelInfo::tabs(0);
        assert_eq!(
            reader_from_state(&area(nested, vec![])),
            Err(BridgeError::NonPanelTab)
        );
    }

    #[test]
    fn model_sides_map_to_kit_placements() {
        assert_eq!(placement(DockSide::Left), DockPlacement::Left);
        assert_eq!(placement(DockSide::Right), DockPlacement::Right);
        assert_eq!(placement(DockSide::Bottom), DockPlacement::Bottom);
    }

    #[test]
    fn pixels_convert_to_f32_without_loss_for_whole_sizes() {
        assert_eq!(f32::from(Pixels::from(240.0)), 240.0);
    }
}
