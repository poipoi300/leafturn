//! A look pack's keymap with the user's changes on top.
//!
//! Readers build their keymap on one preset and layer the pack's entries, then
//! the user's, over its keys. The shortcut editor uses the same rule to see
//! what a preset change would hand to the pack.

use lt_command::{InputScheme, Preset};

use crate::keymap::Overrides;

/// The preset a pack's keymap and the user's changes are layered on. The pack's
/// keymap is the base, so its preset sets the reading order. It sets the scheme
/// too, unless the user moved off Type A, the scheme a file without a choice
/// has: that is a scheme chosen on purpose, and it gives its keys wherever the
/// pack's keymap names nothing, as the preset the reader's keymap is built from.
pub(crate) fn effective_preset(pack: &Overrides, user: &Overrides) -> Preset {
    let scheme = if user.base.scheme == InputScheme::default() {
        pack.base.scheme
    } else {
        user.base.scheme
    };
    Preset {
        scheme,
        order: pack.base.order,
    }
}

/// A pack's keymap with the user's own changes on top, over the preset that
/// [`effective_preset`] names. Precedence runs from the user's changes to the
/// pack's, then to the preset's own keys. Any trigger, drag key, mouse
/// gesture or tap zone the user bound leaves every pack entry that held it,
/// so the user's binding wins regardless of roster or table order.
pub fn layered(pack: &Overrides, user: &Overrides) -> Overrides {
    let preset = effective_preset(pack, user);
    // Each entry's parameter is the one the preset gives that trigger.
    let pack = &pack.clone().rebased(preset);
    let user = &user.clone().rebased(preset);
    let taken_triggers: Vec<_> = user
        .iter()
        .flat_map(|(_, assignments)| assignments.iter().map(|assignment| assignment.trigger))
        .collect();
    let taken_gestures: Vec<_> = user
        .gesture_overrides()
        .flat_map(|(_, gestures)| gestures.iter().copied())
        .collect();
    let taken_taps: Vec<_> = user
        .tap_overrides()
        .flat_map(|(_, zones)| zones.iter().copied())
        .collect();
    let taken_drags: Vec<_> = user
        .drag_overrides()
        .filter_map(|(_, key)| key.is_valid().then_some(key))
        .collect();

    let mut layered = Overrides::new(preset);
    for (slot, assignments) in pack.iter() {
        let kept = assignments
            .iter()
            .filter(|assignment| !taken_triggers.contains(&assignment.trigger))
            .copied()
            .collect();
        layered.set(slot, kept);
    }
    for (slot, assignments) in user.iter() {
        layered.set(slot, assignments.to_vec());
    }

    for (action, key) in pack.drag_overrides() {
        if key.is_valid() && taken_drags.contains(&key) {
            layered.unbind_drag(action);
        } else {
            layered.set_drag(action, key);
        }
    }
    for (action, key) in user.drag_overrides() {
        layered.set_drag(action, key);
    }

    for (slot, gestures) in pack.gesture_overrides() {
        let kept = gestures
            .iter()
            .filter(|gesture| !taken_gestures.contains(gesture))
            .copied()
            .collect();
        layered.set_gestures(slot, kept);
    }
    for (slot, gestures) in user.gesture_overrides() {
        layered.set_gestures(slot, gestures.to_vec());
    }

    for (slot, zones) in pack.tap_overrides() {
        let kept = zones
            .iter()
            .filter(|zone| !taken_taps.contains(zone))
            .copied()
            .collect();
        layered.set_taps(slot, kept);
    }
    for (slot, zones) in user.tap_overrides() {
        layered.set_taps(slot, zones.to_vec());
    }

    if let Some(grid) = user.tap_grid().or_else(|| pack.tap_grid()) {
        layered.set_tap_grid(grid);
    }
    layered
}
