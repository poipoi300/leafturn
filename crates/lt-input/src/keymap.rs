//! The effective keymap: preset defaults under sparse user overrides.
//!
//! A keymap is a function of three things: the NeeView preset
//! ([`Preset`]), Leafturn's native shortcuts, and the user's [`Overrides`].
//! Overrides are sparse. They name only the command slots the user changed and
//! record the preset they are a difference from, so a later change of preset
//! never rewrites what the user chose, and a file that sets nothing leaves the
//! defaults alone. The shortcut editor persists exactly this value.
//!
//! A *slot* is one upstream name of a command: `ViewScrollUp` and
//! `ViewScrollDown` are two slots of `view.pan`, because NeeView stores their
//! shortcuts apart.
//!
//! Beside the triggers, a keymap holds Leafturn's key sequences (`Ctrl+K I`),
//! the drag-action keys, the mouse gestures, the tap zones and the tap-zone
//! grid. User [`Overrides`] can sparsely replace triggers, drag keys, gestures,
//! tap zones and the tap-zone grid; a trigger a user binds to a sequence's
//! first chord takes that chord, and the sequences under it, for itself.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lt_command::{Argument, CommandId, Invocation, Preset};

use crate::{
    chord::Chord,
    drag::{DragActionId, DragKey, DragKeymap},
    gesture::{Gesture, GestureError, Stroke, TapZone},
    inspect::{Continuation, Input, Next, Origin, Scope},
    sequence::{self, KeySequence, SequenceError},
    tap_grid::{TapRect, TapZoneGrid},
    trigger::{Trigger, TriggerError},
};

/// One upstream name of a command, which owns a list of triggers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot {
    /// The command.
    pub command: CommandId,
    /// Index into the command's upstream names. Native shortcuts belong to 0.
    pub variant: u8,
}

/// A trigger and the parameter it supplies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Assignment {
    /// What the binding listens for.
    pub trigger: Trigger,
    /// The parameter to run with. `None` is the slot's own: the upstream
    /// name's parameter, or the command's default.
    pub argument: Option<Argument>,
}

/// A trigger bound to an invocation, before reversal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Binding {
    /// The slot that owns the trigger.
    pub slot: Slot,
    /// What the trigger runs.
    pub invocation: Invocation,
}

/// Why a keymap could not be built.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum KeymapError {
    /// A default shortcut did not parse. Only a roster mistake can cause it.
    #[error("{command} has the default shortcut {text:?}, which is not a trigger: {source}")]
    DefaultShortcut {
        /// The command.
        command: CommandId,
        /// The shortcut text.
        text: String,
        /// Why it failed.
        source: TriggerError,
    },
    /// A default key sequence, mouse gesture or tap zone is not one, or
    /// clashes with another. Only a roster mistake can cause it.
    #[error("{command} has the default binding {text:?}, which cannot be used: {reason}")]
    DefaultBinding {
        /// The command.
        command: CommandId,
        /// The binding's spelling.
        text: String,
        /// Why it cannot be used.
        reason: String,
    },
    /// The changes cannot be written to `keymap.toml`.
    #[error("the changes cannot be saved: {0}")]
    Unsavable(String),
    /// The override names a slot the command does not have.
    #[error("{0} has no upstream name number {1}")]
    UnknownSlot(CommandId, u8),
    /// The argument does not fit the command.
    #[error("{command} cannot take that parameter: {reason:?}")]
    Argument {
        /// The command.
        command: CommandId,
        /// Why the argument was refused.
        reason: lt_command::ArgumentError,
    },
    /// A mouse gesture in the overrides cannot be drawn by the reader.
    #[error("{command} cannot bind Gesture:{gesture}: {source}")]
    Gesture {
        /// The command.
        command: CommandId,
        /// The gesture.
        gesture: Gesture,
        /// Why the gesture cannot be drawn.
        source: GestureError,
    },
    /// A slot lists one trigger twice.
    #[error("{} lists {trigger} twice", .slot.command)]
    DuplicateTrigger {
        /// The slot.
        slot: Slot,
        /// The repeated trigger.
        trigger: Trigger,
    },
    /// A slot lists one mouse gesture twice.
    #[error("{} lists gesture {gesture} twice", .slot.command)]
    DuplicateGesture {
        /// The slot.
        slot: Slot,
        /// The repeated gesture.
        gesture: Gesture,
    },
    /// A slot lists one tap zone twice.
    #[error("{} lists tap zone {zone} twice", .slot.command)]
    DuplicateTapZone {
        /// The slot.
        slot: Slot,
        /// The repeated tap zone.
        zone: TapZone,
    },
}

/// The user's changes to the preset keymap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    /// The preset the user's file is a difference from.
    pub base: Preset,
    slots: BTreeMap<Slot, Vec<Assignment>>,
    drag_actions: BTreeMap<DragActionId, DragKey>,
    gestures: BTreeMap<Slot, Vec<Gesture>>,
    taps: BTreeMap<Slot, Vec<TapZone>>,
    tap_grid: Option<TapZoneGrid>,
}

fn canonical_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn canonical_grid(grid: TapZoneGrid) -> TapZoneGrid {
    let mirrored = grid.is_mirrored();
    let center = grid.center().map(|rect| TapRect {
        left: canonical_zero(rect.left),
        top: canonical_zero(rect.top),
        right: canonical_zero(rect.right),
        bottom: canonical_zero(rect.bottom),
    });
    let normalized = TapZoneGrid::new(
        canonical_zero(grid.column()),
        canonical_zero(grid.row()),
        center,
        grid.mirrors_rtl(),
    )
    .expect("an existing TapZoneGrid has valid bounds");
    if mirrored {
        normalized.mirrored()
    } else {
        normalized
    }
}

impl Overrides {
    /// No changes, from `base`.
    #[must_use]
    pub fn new(base: Preset) -> Self {
        Self {
            base,
            slots: BTreeMap::new(),
            drag_actions: BTreeMap::new(),
            gestures: BTreeMap::new(),
            taps: BTreeMap::new(),
            tap_grid: None,
        }
    }

    /// Replaces everything the slot is bound to. An empty list unbinds it.
    pub fn set(&mut self, slot: Slot, assignments: Vec<Assignment>) {
        self.slots.insert(slot, assignments);
    }

    /// Unbinds the slot.
    pub fn unbind(&mut self, slot: Slot) {
        self.set(slot, Vec::new());
    }

    /// Forgets the change to the slot, so it follows the preset again.
    pub fn reset(&mut self, slot: Slot) -> Option<Vec<Assignment>> {
        self.slots.remove(&slot)
    }

    /// The slots the user changed, in a fixed order.
    pub fn iter(&self) -> impl Iterator<Item = (Slot, &[Assignment])> {
        self.slots
            .iter()
            .map(|(slot, assignments)| (*slot, assignments.as_slice()))
    }

    /// What the user bound the slot to, if they changed it.
    pub fn get(&self, slot: Slot) -> Option<&[Assignment]> {
        self.slots.get(&slot).map(Vec::as_slice)
    }

    /// Sets the drag key for `action`. A key without a mouse button is stored
    /// as [`DragKey::NONE`].
    pub fn set_drag(&mut self, action: DragActionId, key: DragKey) {
        let key = if key.is_valid() { key } else { DragKey::NONE };
        self.drag_actions.insert(action, key);
    }

    /// Unbinds `action` from starting any drag.
    pub fn unbind_drag(&mut self, action: DragActionId) {
        self.set_drag(action, DragKey::NONE);
    }

    /// Returns `action` to NeeView's default drag key.
    pub fn reset_drag(&mut self, action: DragActionId) -> Option<DragKey> {
        self.drag_actions.remove(&action)
    }

    /// The drag key the user set for `action`, if they changed it.
    #[must_use]
    pub fn get_drag(&self, action: DragActionId) -> Option<DragKey> {
        self.drag_actions.get(&action).copied()
    }

    /// The drag actions the user changed, in table order.
    pub fn drag_overrides(&self) -> impl Iterator<Item = (DragActionId, DragKey)> + '_ {
        self.drag_actions
            .iter()
            .map(|(&action, &key)| (action, key))
    }

    /// The effective [`DragKeymap`] with these drag overrides applied.
    #[must_use]
    pub fn drag_keymap(&self) -> DragKeymap {
        DragKeymap::with_overrides(self.drag_overrides())
    }

    /// Replaces the mouse gestures bound to `slot`. An empty list unbinds it.
    pub fn set_gestures(&mut self, slot: Slot, gestures: Vec<Gesture>) {
        self.gestures.insert(slot, gestures);
    }

    /// Unbinds every mouse gesture from `slot`.
    pub fn unbind_gestures(&mut self, slot: Slot) {
        self.set_gestures(slot, Vec::new());
    }

    /// Returns `slot` to the preset's mouse gestures.
    pub fn reset_gestures(&mut self, slot: Slot) -> Option<Vec<Gesture>> {
        self.gestures.remove(&slot)
    }

    /// The mouse gestures the user bound `slot` to, if they changed it.
    #[must_use]
    pub fn get_gestures(&self, slot: Slot) -> Option<&[Gesture]> {
        self.gestures.get(&slot).map(Vec::as_slice)
    }

    /// The slots whose mouse gestures the user changed, in a fixed order.
    pub fn gesture_overrides(&self) -> impl Iterator<Item = (Slot, &[Gesture])> + '_ {
        self.gestures
            .iter()
            .map(|(slot, gestures)| (*slot, gestures.as_slice()))
    }

    /// Replaces the tap zones bound to `slot`. An empty list unbinds it.
    pub fn set_taps(&mut self, slot: Slot, zones: Vec<TapZone>) {
        self.taps.insert(slot, zones);
    }

    /// Unbinds every tap zone from `slot`.
    pub fn unbind_taps(&mut self, slot: Slot) {
        self.set_taps(slot, Vec::new());
    }

    /// Returns `slot` to the preset's tap zones.
    pub fn reset_taps(&mut self, slot: Slot) -> Option<Vec<TapZone>> {
        self.taps.remove(&slot)
    }

    /// The tap zones the user bound `slot` to, if they changed it.
    #[must_use]
    pub fn get_taps(&self, slot: Slot) -> Option<&[TapZone]> {
        self.taps.get(&slot).map(Vec::as_slice)
    }

    /// The slots whose tap zones the user changed, in a fixed order.
    pub fn tap_overrides(&self) -> impl Iterator<Item = (Slot, &[TapZone])> + '_ {
        self.taps
            .iter()
            .map(|(slot, zones)| (*slot, zones.as_slice()))
    }

    /// Sets a custom tap-zone grid, preserving its runtime orientation.
    pub fn set_tap_grid(&mut self, grid: TapZoneGrid) {
        self.tap_grid = Some(canonical_grid(grid));
    }

    /// Returns the tap-zone grid to [`TapZoneGrid::neeview`].
    pub fn reset_tap_grid(&mut self) -> Option<TapZoneGrid> {
        self.tap_grid.take()
    }

    /// The user's custom tap-zone grid, if set.
    #[must_use]
    pub const fn tap_grid(&self) -> Option<TapZoneGrid> {
        self.tap_grid
    }

    /// The effective tap-zone grid: the user's override or [`TapZoneGrid::neeview`].
    #[must_use]
    pub fn effective_tap_grid(&self) -> TapZoneGrid {
        self.tap_grid.unwrap_or_else(TapZoneGrid::neeview)
    }

    /// Whether the user changed nothing across shortcuts, drag actions,
    /// gestures, tap zones and the tap-zone grid.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
            && self.drag_actions.is_empty()
            && self.gestures.is_empty()
            && self.taps.is_empty()
            && self.tap_grid.is_none()
    }

    /// Moves the overrides onto another preset without changing which
    /// triggers they bind: the entries stay, and the base is the new preset. A
    /// caller that wants the old preset's defaults to survive a preset change
    /// would first [`Self::pruned`] against the new preset and then set what
    /// differs.
    ///
    /// A trigger's parameter is the one the new preset gives it in that slot,
    /// or the slot's own when the preset does not bind it. The old preset's
    /// parameter does not travel: `Space` on `page.next` never reverses under
    /// Modern, but a user's `Space` under Type A would, and a file can say
    /// only the second.
    ///
    /// # Panics
    ///
    /// Never, unless a preset's default shortcuts are not triggers, which the
    /// roster's tests rule out.
    #[must_use]
    pub fn rebased(mut self, base: Preset) -> Self {
        let defaults = Keymap::preset(base).expect("the preset's shortcuts are triggers");
        for (slot, assignments) in &mut self.slots {
            for assignment in assignments {
                *assignment = defaults.restored(*slot, assignment.trigger);
            }
        }
        self.base = base;
        self
    }

    /// The same overrides without entries whose bindings equal the defaults
    /// under `defaults`, so a file written from an editor holds only
    /// differences. The order of a slot's bindings does not matter.
    #[must_use]
    pub fn pruned(&self, defaults: &Keymap) -> Self {
        self.pruned_keeping(defaults, |_| false)
    }

    /// [`Self::pruned`], except that a shortcut slot `keep` names stays even
    /// when it equals the defaults. Such an entry is a choice the user made
    /// that something else, a look pack's keymap, would otherwise take back.
    #[must_use]
    pub fn pruned_keeping(&self, defaults: &Keymap, keep: impl Fn(Slot) -> bool) -> Self {
        Self {
            base: self.base,
            slots: self
                .slots
                .iter()
                .filter(|(slot, assignments)| {
                    keep(**slot)
                        || !defaults
                            .defaults
                            .get(slot)
                            .is_some_and(|default| same_set(default, assignments))
                })
                .map(|(slot, assignments)| (*slot, assignments.clone()))
                .collect(),
            drag_actions: self
                .drag_actions
                .iter()
                .filter(|(action, key)| **key != action.default_key())
                .map(|(&action, &key)| (action, key))
                .collect(),
            gestures: self
                .gestures
                .iter()
                .filter(|(slot, gestures)| {
                    !defaults
                        .default_gestures
                        .get(slot)
                        .is_some_and(|default| same_set(default, gestures))
                })
                .map(|(slot, gestures)| (*slot, gestures.clone()))
                .collect(),
            taps: self
                .taps
                .iter()
                .filter(|(slot, zones)| {
                    !defaults
                        .default_taps
                        .get(slot)
                        .is_some_and(|default| same_set(default, zones))
                })
                .map(|(slot, zones)| (*slot, zones.clone()))
                .collect(),
            tap_grid: self.tap_grid.filter(|grid| *grid != TapZoneGrid::neeview()),
        }
    }
}

/// A trigger that two slots both claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The trigger.
    pub trigger: Trigger,
    /// The slot that runs.
    pub kept: Slot,
    /// The slot that loses it.
    pub shadowed: Slot,
}

/// A mouse gesture that two slots both claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureConflict {
    /// The gesture.
    pub gesture: Gesture,
    /// The slot that runs.
    pub kept: Slot,
    /// The slot that loses it.
    pub shadowed: Slot,
}

/// A tap zone that two slots both claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TapConflict {
    /// The tap zone.
    pub zone: TapZone,
    /// The slot that runs.
    pub kept: Slot,
    /// The slot that loses it.
    pub shadowed: Slot,
}

/// The effective bindings under one preset and one set of overrides.
#[derive(Clone, Debug)]
pub struct Keymap {
    preset: Preset,
    index: HashMap<Trigger, Binding>,
    /// The preset's assignments per slot, before overrides.
    defaults: BTreeMap<Slot, Vec<Assignment>>,
    /// Every slot's assignments after overrides.
    effective: BTreeMap<Slot, Vec<Assignment>>,
    conflicts: Vec<Conflict>,
    /// The default triggers Leafturn adds, rather than NeeView's preset.
    native: HashSet<(Slot, Trigger)>,
    /// The shortcut slots the user changed.
    overridden: BTreeSet<Slot>,
    /// The shortcut slots explicitly listed in the input overrides, including
    /// entries whose triggers match the preset's defaults.
    explicit_slots: BTreeSet<Slot>,
    /// Leafturn's key sequences. A prefix sorts before the sequences that
    /// extend it, so those under one prefix are neighbours.
    sequences: BTreeMap<KeySequence, Binding>,
    default_gestures: BTreeMap<Slot, Vec<Gesture>>,
    effective_gestures: BTreeMap<Slot, Vec<Gesture>>,
    gestures: BTreeMap<Gesture, Binding>,
    gesture_conflicts: Vec<GestureConflict>,
    overridden_gestures: BTreeSet<Slot>,
    default_taps: BTreeMap<Slot, Vec<TapZone>>,
    effective_taps: BTreeMap<Slot, Vec<TapZone>>,
    taps: BTreeMap<TapZone, Binding>,
    tap_conflicts: Vec<TapConflict>,
    overridden_taps: BTreeSet<Slot>,
    drags: DragKeymap,
    tap_grid: TapZoneGrid,
}

/// A stroke that can follow the strokes of a gesture in progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GestureStep {
    /// The stroke.
    pub stroke: Stroke,
    /// What the gesture that ends with it runs, if one is bound.
    pub binding: Option<Binding>,
    /// How many longer bound gestures go on from it.
    pub longer: usize,
}

impl Keymap {
    /// The preset's keymap with nothing overridden.
    pub fn preset(preset: Preset) -> Result<Self, KeymapError> {
        Self::new(preset, &Overrides::new(preset))
    }

    /// The keymap for `preset` with the user's `overrides` applied. The
    /// overrides win over the defaults wherever both bind an input, and the
    /// loser is reported by [`Self::conflicts`], [`Self::gesture_conflicts`]
    /// or [`Self::tap_conflicts`]. Among defaults the lower command in the
    /// roster wins, which the tests show never happens.
    pub fn new(preset: Preset, overrides: &Overrides) -> Result<Self, KeymapError> {
        let mut defaults = BTreeMap::new();
        let mut default_gestures = BTreeMap::new();
        let mut default_taps = BTreeMap::new();
        let mut native = HashSet::new();
        let mut sequences = Vec::new();
        for spec in CommandId::all() {
            for variant in 0..spec.legacy.len().max(1) {
                let slot = Slot {
                    command: spec.id,
                    variant: u8::try_from(variant).expect("a command has few upstream names"),
                };
                defaults.insert(slot, Vec::new());
                default_gestures.insert(slot, Vec::new());
                default_taps.insert(slot, Vec::new());
            }
            for shortcut in spec.preset_shortcuts(preset) {
                let slot = Slot {
                    command: spec.id,
                    variant: shortcut.variant,
                };
                // A shortcut that supplies the upstream name's own parameter
                // is stored as `None`, the spelling an editor uses for it.
                let argument = shortcut
                    .argument
                    .filter(|argument| slot.argument(None) != Some(*argument));
                if sequence::split(&shortcut.trigger).len() > 1 {
                    let sequence = shortcut
                        .trigger
                        .parse::<KeySequence>()
                        .and_then(KeySequence::bindable)
                        .map_err(|reason| default_binding(spec.id, &shortcut.trigger, reason))?;
                    sequences.push((sequence, slot.binding(argument)?));
                    continue;
                }
                let trigger = shortcut.trigger.parse::<Trigger>().map_err(|source| {
                    KeymapError::DefaultShortcut {
                        command: spec.id,
                        text: shortcut.trigger.clone(),
                        source,
                    }
                })?;
                if shortcut.native {
                    native.insert((slot, trigger));
                }
                defaults
                    .entry(slot)
                    .or_default()
                    .push(Assignment { trigger, argument });
            }
            for gesture in spec.preset_gestures(preset) {
                let slot = Slot {
                    command: spec.id,
                    variant: gesture.variant,
                };
                let parsed = gesture
                    .trigger
                    .parse::<Gesture>()
                    .and_then(Gesture::bindable)
                    .map_err(|reason| default_binding(spec.id, &gesture.trigger, reason))?;
                slot.binding(gesture.argument)?;
                default_gestures.entry(slot).or_default().push(parsed);
            }
            for touch in spec.preset_touches() {
                let slot = Slot {
                    command: spec.id,
                    variant: touch.variant,
                };
                let zone = touch
                    .trigger
                    .parse::<TapZone>()
                    .map_err(|reason| default_binding(spec.id, &touch.trigger, reason))?;
                slot.binding(touch.argument)?;
                default_taps.entry(slot).or_default().push(zone);
            }
        }
        let sequences = sequence_table(sequences, &defaults)?;
        let mut effective = defaults.clone();
        let mut overridden = BTreeSet::new();
        for (slot, assignments) in &overrides.slots {
            if !effective.contains_key(slot) {
                return Err(KeymapError::UnknownSlot(slot.command, slot.variant));
            }
            for assignment in assignments {
                slot.command
                    .spec()
                    .invocation(slot.argument(assignment.argument))
                    .map_err(|reason| KeymapError::Argument {
                        command: slot.command,
                        reason,
                    })?;
            }
        }
        let mut effective_gestures = default_gestures.clone();
        let mut overridden_gestures = BTreeSet::new();
        for (slot, list) in &overrides.gestures {
            if !effective_gestures.contains_key(slot) {
                return Err(KeymapError::UnknownSlot(slot.command, slot.variant));
            }
            for &gesture in list {
                gesture.bindable().map_err(|source| KeymapError::Gesture {
                    command: slot.command,
                    gesture,
                    source,
                })?;
            }
            if !list.is_empty() {
                slot.binding(None)?;
            }
        }
        let mut effective_taps = default_taps.clone();
        let mut overridden_taps = BTreeSet::new();
        for (slot, list) in &overrides.taps {
            if !effective_taps.contains_key(slot) {
                return Err(KeymapError::UnknownSlot(slot.command, slot.variant));
            }
            if !list.is_empty() {
                slot.binding(None)?;
            }
        }
        for (slot, assignments) in &overrides.slots {
            for (position, assignment) in assignments.iter().enumerate() {
                if assignments[..position]
                    .iter()
                    .any(|earlier| earlier.trigger == assignment.trigger)
                {
                    return Err(KeymapError::DuplicateTrigger {
                        slot: *slot,
                        trigger: assignment.trigger,
                    });
                }
            }
            if !same_set(&defaults[slot], assignments) {
                overridden.insert(*slot);
                effective.insert(*slot, assignments.clone());
            }
        }
        for (slot, list) in &overrides.gestures {
            for (position, &gesture) in list.iter().enumerate() {
                if list[..position].contains(&gesture) {
                    return Err(KeymapError::DuplicateGesture {
                        slot: *slot,
                        gesture,
                    });
                }
            }
            if !same_set(&default_gestures[slot], list) {
                overridden_gestures.insert(*slot);
                effective_gestures.insert(*slot, list.clone());
            }
        }
        for (slot, list) in &overrides.taps {
            for (position, &zone) in list.iter().enumerate() {
                if list[..position].contains(&zone) {
                    return Err(KeymapError::DuplicateTapZone { slot: *slot, zone });
                }
            }
            if !same_set(&default_taps[slot], list) {
                overridden_taps.insert(*slot);
                effective_taps.insert(*slot, list.clone());
            }
        }

        let mut index = HashMap::new();
        let mut conflicts = Vec::new();
        // A slot an override lists claims its triggers first, even when it
        // lists the preset's own keys: a file that says so means it, and a
        // preset change must not move the slot behind the others that
        // say so too. Origin still calls such keys the preset's.
        let changed = |slot: &Slot| overrides.slots.contains_key(slot);
        // The user's slots claim their triggers first.
        let order = effective
            .keys()
            .filter(|slot| changed(slot))
            .chain(effective.keys().filter(|slot| !changed(slot)));
        for slot in order {
            for assignment in &effective[slot] {
                let invocation = slot
                    .command
                    .spec()
                    .invocation(slot.argument(assignment.argument))
                    .expect("defaults and checked overrides take their parameters");
                let binding = Binding {
                    slot: *slot,
                    invocation,
                };
                match index.entry(assignment.trigger) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(binding);
                    }
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        if entry.get().slot != *slot {
                            conflicts.push(Conflict {
                                trigger: assignment.trigger,
                                kept: entry.get().slot,
                                shadowed: *slot,
                            });
                        }
                    }
                }
            }
        }

        let mut gestures = BTreeMap::new();
        let mut gesture_conflicts = Vec::new();
        let gesture_changed = |slot: &Slot| overridden_gestures.contains(slot);
        let gesture_order = effective_gestures
            .keys()
            .filter(|slot| gesture_changed(slot))
            .chain(
                effective_gestures
                    .keys()
                    .filter(|slot| !gesture_changed(slot)),
            );
        for slot in gesture_order {
            for &gesture in &effective_gestures[slot] {
                let binding = slot
                    .binding(None)
                    .expect("defaults and checked gesture overrides take their parameters");
                match gestures.entry(gesture) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(binding);
                    }
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        if entry.get().slot != *slot {
                            gesture_conflicts.push(GestureConflict {
                                gesture,
                                kept: entry.get().slot,
                                shadowed: *slot,
                            });
                        }
                    }
                }
            }
        }

        let mut taps = BTreeMap::new();
        let mut tap_conflicts = Vec::new();
        let tap_changed = |slot: &Slot| overridden_taps.contains(slot);
        let tap_order = effective_taps
            .keys()
            .filter(|slot| tap_changed(slot))
            .chain(effective_taps.keys().filter(|slot| !tap_changed(slot)));
        for slot in tap_order {
            for &zone in &effective_taps[slot] {
                let binding = slot
                    .binding(None)
                    .expect("defaults and checked tap overrides take their parameters");
                match taps.entry(zone) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(binding);
                    }
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        if entry.get().slot != *slot {
                            tap_conflicts.push(TapConflict {
                                zone,
                                kept: entry.get().slot,
                                shadowed: *slot,
                            });
                        }
                    }
                }
            }
        }

        Ok(Self {
            preset,
            index,
            defaults,
            effective,
            conflicts,
            native,
            overridden,
            explicit_slots: overrides.slots.keys().copied().collect(),
            sequences,
            default_gestures,
            effective_gestures,
            gestures,
            gesture_conflicts,
            overridden_gestures,
            default_taps,
            effective_taps,
            taps,
            tap_conflicts,
            overridden_taps,
            drags: overrides.drag_keymap(),
            tap_grid: overrides.effective_tap_grid(),
        })
    }

    /// The preset the keymap started from.
    pub const fn base(&self) -> Preset {
        self.preset
    }

    /// What `trigger` runs.
    pub fn lookup(&self, trigger: &Trigger) -> Option<&Binding> {
        self.index.get(trigger)
    }

    /// The triggers a slot answers to now.
    pub fn assignments(&self, slot: Slot) -> &[Assignment] {
        self.effective.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// The triggers a slot answers to before the user's changes.
    pub fn default_assignments(&self, slot: Slot) -> &[Assignment] {
        self.defaults.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// Whether `slot` was explicitly listed in the overrides that built this
    /// keymap, even if its triggers match the preset's defaults.
    #[must_use]
    pub fn is_explicit_shortcut(&self, slot: Slot) -> bool {
        self.explicit_slots.contains(&slot)
    }

    /// Whether `assignments` are what the preset gives `slot`, in any order.
    pub(crate) fn is_default(&self, slot: Slot, assignments: &[Assignment]) -> bool {
        self.defaults
            .get(&slot)
            .is_some_and(|default| same_set(default, assignments))
    }

    /// The assignment `trigger` stands for in `slot` in a document or an
    /// editor: the preset's own, parameter included, or the slot's.
    pub(crate) fn restored(&self, slot: Slot, trigger: Trigger) -> Assignment {
        self.default_assignments(slot)
            .iter()
            .find(|assignment| assignment.trigger == trigger)
            .copied()
            .unwrap_or(Assignment {
                trigger,
                argument: None,
            })
    }

    /// Triggers claimed twice, in a fixed order.
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// Every slot, in roster order.
    pub fn slots(&self) -> impl Iterator<Item = Slot> + '_ {
        self.effective.keys().copied()
    }

    /// Every slot that lists `trigger`, in roster order. More than one means
    /// a conflict, and [`Self::lookup`] says which runs.
    pub fn holders(&self, trigger: Trigger) -> impl Iterator<Item = Slot> + '_ {
        self.effective
            .iter()
            .filter(move |(_, assignments)| {
                assignments
                    .iter()
                    .any(|assignment| assignment.trigger == trigger)
            })
            .map(|(slot, _)| *slot)
    }

    /// Whether the user changed `slot`'s triggers.
    pub fn is_overridden(&self, slot: Slot) -> bool {
        self.overridden.contains(&slot)
    }

    /// Whether the user changed `slot`'s mouse gestures.
    pub fn is_gesture_overridden(&self, slot: Slot) -> bool {
        self.overridden_gestures.contains(&slot)
    }

    /// Whether the user changed `slot`'s tap zones.
    pub fn is_tap_overridden(&self, slot: Slot) -> bool {
        self.overridden_taps.contains(&slot)
    }

    /// The mouse gestures `slot` lists after overrides.
    pub fn gestures_for(&self, slot: Slot) -> &[Gesture] {
        self.effective_gestures
            .get(&slot)
            .map_or(&[], Vec::as_slice)
    }

    /// The mouse gestures `slot` has in the preset before overrides.
    pub fn default_gestures(&self, slot: Slot) -> &[Gesture] {
        self.default_gestures.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// Mouse gestures claimed twice, in a fixed order.
    pub fn gesture_conflicts(&self) -> &[GestureConflict] {
        &self.gesture_conflicts
    }

    /// Every slot that lists `gesture`, in roster order.
    pub fn gesture_holders(&self, gesture: Gesture) -> impl Iterator<Item = Slot> + '_ {
        self.effective_gestures
            .iter()
            .filter(move |(_, gestures)| gestures.contains(&gesture))
            .map(|(slot, _)| *slot)
    }

    /// The tap zones `slot` lists after overrides.
    pub fn taps_for(&self, slot: Slot) -> &[TapZone] {
        self.effective_taps.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// The tap zones `slot` has in the preset before overrides.
    pub fn default_taps(&self, slot: Slot) -> &[TapZone] {
        self.default_taps.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// Tap zones claimed twice, in a fixed order.
    pub fn tap_conflicts(&self) -> &[TapConflict] {
        &self.tap_conflicts
    }

    /// Every slot that lists `zone`, in roster order.
    pub fn tap_holders(&self, zone: TapZone) -> impl Iterator<Item = Slot> + '_ {
        self.effective_taps
            .iter()
            .filter(move |(_, zones)| zones.contains(&zone))
            .map(|(slot, _)| *slot)
    }

    /// The effective drag-action keymap.
    #[must_use]
    pub const fn drag_keymap(&self) -> &DragKeymap {
        &self.drags
    }

    pub(crate) fn set_drag_keymap(&mut self, drags: DragKeymap) {
        self.drags = drags;
    }

    /// The effective tap-zone grid.
    #[must_use]
    pub const fn tap_grid(&self) -> &TapZoneGrid {
        &self.tap_grid
    }

    pub(crate) const fn set_tap_grid(&mut self, grid: TapZoneGrid) {
        self.tap_grid = grid;
    }

    /// Who made the binding of `input` in `slot`. A changed slot in that
    /// input's domain is the user's whole; Leafturn adds the key sequences
    /// and some triggers, and NeeView's preset the rest.
    pub fn origin(&self, slot: Slot, input: Input) -> Origin {
        match input {
            Input::Trigger(_) if self.is_overridden(slot) => Origin::User,
            Input::Trigger(trigger) if self.native.contains(&(slot, trigger)) => Origin::Leafturn,
            Input::Sequence(_) => Origin::Leafturn,
            Input::Gesture(_) if self.is_gesture_overridden(slot) => Origin::User,
            Input::Tap(_) if self.is_tap_overridden(slot) => Origin::User,
            Input::Trigger(_) | Input::Gesture(_) | Input::Tap(_) => Origin::Preset(self.preset),
        }
    }

    /// What the complete key sequence `sequence` runs.
    pub fn sequence(&self, sequence: &KeySequence) -> Option<&Binding> {
        self.sequences.get(sequence)
    }

    /// Every key sequence and what it runs, in display order.
    pub fn sequences(&self) -> impl Iterator<Item = (&KeySequence, &Binding)> {
        self.sequences.iter()
    }

    /// Whether `prefix` starts at least one longer bound sequence. It does
    /// not look at triggers: a trigger on the first chord runs first.
    pub fn is_prefix(&self, prefix: &[Chord]) -> bool {
        KeySequence::new(prefix).is_ok_and(|start| {
            self.sequences
                .range(start..)
                .next()
                .is_some_and(|(sequence, _)| {
                    sequence.chords().len() > prefix.len() && sequence.starts_with(prefix)
                })
        })
    }

    /// The chords that can follow `prefix`, in display order: unmodified
    /// keys first, then by modifier and key. A chord that more sequences go
    /// on from is listed once, with how many sequences lie beyond it.
    pub fn continuations(&self, prefix: &[Chord]) -> Vec<Continuation> {
        let Ok(start) = KeySequence::new(prefix) else {
            return Vec::new();
        };
        let mut next: Vec<Continuation> = Vec::new();
        for (sequence, binding) in self.sequences.range(start..) {
            if !sequence.starts_with(prefix) {
                break;
            }
            let Some(&chord) = sequence.chords().get(prefix.len()) else {
                continue;
            };
            let leaf = sequence.chords().len() == prefix.len() + 1;
            match next.last_mut() {
                Some(Continuation {
                    chord: last,
                    next: Next::Prefix { commands },
                    ..
                }) if *last == chord => *commands += 1,
                _ => next.push(Continuation {
                    chord,
                    next: if leaf {
                        Next::Runs(*binding)
                    } else {
                        Next::Prefix { commands: 1 }
                    },
                    scope: Scope::Viewer,
                }),
            }
        }
        next
    }

    /// The keymap with `sequence` bound to `command`'s first slot as well,
    /// for tests of what the roster does not use yet, such as sequences of
    /// three chords.
    #[cfg(test)]
    pub(crate) fn with_sequence(mut self, sequence: &str, command: CommandId) -> Self {
        let slot = Slot {
            command,
            variant: 0,
        };
        let sequence = sequence.parse().expect("a test spells its sequence");
        self.sequences
            .insert(sequence, slot.binding(None).expect("a test's command"));
        self
    }

    /// Binds a gesture the default presets do not use.
    #[cfg(test)]
    pub(crate) fn with_gesture(mut self, gesture: &str, command: CommandId) -> Self {
        let slot = Slot {
            command,
            variant: 0,
        };
        self.gestures.insert(
            gesture.parse().expect("a test spells its gesture"),
            slot.binding(None).expect("a test's command"),
        );
        self
    }

    /// Binds a tap zone the default presets leave alone.
    #[cfg(test)]
    pub(crate) fn with_tap(mut self, zone: TapZone, command: CommandId) -> Self {
        let slot = Slot {
            command,
            variant: 0,
        };
        self.taps
            .insert(zone, slot.binding(None).expect("a test's command"));
        self
    }

    /// What the mouse gesture runs.
    pub fn gesture(&self, gesture: &Gesture) -> Option<&Binding> {
        self.gestures.get(gesture)
    }

    /// What a touch in `zone` runs.
    pub fn tap(&self, zone: TapZone) -> Option<&Binding> {
        self.taps.get(&zone)
    }

    /// The strokes that can follow `prefix`, in [`Stroke`] order: each with
    /// what the gesture ending there runs, if one is bound, and how many
    /// longer gestures go on from it. An empty `prefix` lists the first
    /// strokes.
    pub fn gesture_steps(&self, prefix: &[Stroke]) -> Vec<GestureStep> {
        self.gesture_steps_filtered(prefix, true)
    }

    pub(crate) fn gesture_steps_filtered(
        &self,
        prefix: &[Stroke],
        allow_click: bool,
    ) -> Vec<GestureStep> {
        let mut steps: BTreeMap<Stroke, GestureStep> = BTreeMap::new();
        for (gesture, binding) in &self.gestures {
            let strokes = gesture.strokes();
            if strokes.len() <= prefix.len()
                || !strokes.starts_with(prefix)
                || (!allow_click && strokes.contains(&Stroke::Click))
            {
                continue;
            }
            let stroke = strokes[prefix.len()];
            let step = steps.entry(stroke).or_insert(GestureStep {
                stroke,
                binding: None,
                longer: 0,
            });
            if strokes.len() == prefix.len() + 1 {
                step.binding = Some(*binding);
            } else {
                step.longer += 1;
            }
        }
        steps.into_values().collect()
    }
}

/// The default key sequences as a table. The router could not tell when a
/// sequence that another one starts with is complete, and a default trigger
/// on a first chord would keep its sequences from ever starting.
fn sequence_table(
    mut sequences: Vec<(KeySequence, Binding)>,
    defaults: &BTreeMap<Slot, Vec<Assignment>>,
) -> Result<BTreeMap<KeySequence, Binding>, KeymapError> {
    sequences.sort_by_key(|(sequence, _)| *sequence);
    for pair in sequences.windows(2) {
        let [(shorter, _), (longer, binding)] = pair else {
            unreachable!("windows of two");
        };
        if longer.starts_with(shorter.chords()) {
            let reason = SequenceError::Ambiguous(shorter.to_string());
            return Err(default_binding(
                binding.slot.command,
                &longer.to_string(),
                reason,
            ));
        }
    }
    let triggers: HashSet<Trigger> = defaults
        .values()
        .flatten()
        .map(|assignment| assignment.trigger)
        .collect();
    if let Some((sequence, binding)) = sequences
        .iter()
        .find(|(sequence, _)| triggers.contains(&Trigger::Key(sequence.first())))
    {
        let reason = "its first chord is a default trigger";
        return Err(default_binding(
            binding.slot.command,
            &sequence.to_string(),
            reason,
        ));
    }
    Ok(sequences.into_iter().collect())
}

fn default_binding(command: CommandId, text: &str, reason: impl ToString) -> KeymapError {
    KeymapError::DefaultBinding {
        command,
        text: text.to_owned(),
        reason: reason.to_string(),
    }
}

/// Whether two binding lists hold the same items in any order.
fn same_set<T: PartialEq>(left: &[T], right: &[T]) -> bool {
    left.len() == right.len()
        && left.iter().all(|item| right.contains(item))
        && right.iter().all(|item| left.contains(item))
}

impl Slot {
    /// The binding of a default that supplies `own` to this slot.
    fn binding(self, own: Option<Argument>) -> Result<Binding, KeymapError> {
        let invocation = self
            .command
            .spec()
            .invocation(self.argument(own))
            .map_err(|reason| KeymapError::Argument {
                command: self.command,
                reason,
            })?;
        Ok(Binding {
            slot: self,
            invocation,
        })
    }

    /// The parameter an assignment of this slot runs with: its own, or the
    /// upstream name's.
    fn argument(self, own: Option<Argument>) -> Option<Argument> {
        own.or_else(|| {
            self.command
                .spec()
                .legacy
                .get(usize::from(self.variant))
                .and_then(|binding| binding.argument)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspect::Origin;
    use lt_command::{InputScheme, PageReadOrder};

    fn trigger(text: &str) -> Trigger {
        text.parse().unwrap()
    }

    fn runs(keymap: &Keymap, text: &str) -> Option<CommandId> {
        keymap.lookup(&trigger(text)).map(|b| b.invocation.id())
    }

    fn slot(command: CommandId) -> Slot {
        Slot {
            command,
            variant: 0,
        }
    }

    fn chord(text: &str) -> Chord {
        text.parse().unwrap()
    }

    fn continued(keymap: &Keymap, prefix: &str) -> Vec<(String, Option<CommandId>, usize)> {
        let prefix: KeySequence = prefix.parse().unwrap();
        keymap
            .continuations(prefix.chords())
            .into_iter()
            .map(|continuation| {
                assert_eq!(continuation.scope, Scope::Viewer);
                match continuation.next {
                    Next::Runs(binding) => (
                        continuation.chord.to_string(),
                        Some(binding.invocation.id()),
                        0,
                    ),
                    Next::Prefix { commands } => (continuation.chord.to_string(), None, commands),
                }
            })
            .collect()
    }

    #[test]
    fn the_ctrl_k_family_waits_after_its_prefix_in_display_order() {
        for preset in Preset::ALL {
            let keymap = Keymap::preset(preset).unwrap();
            assert!(keymap.is_prefix(&[chord("Ctrl+K")]), "{preset:?}");
            assert_eq!(keymap.lookup(&trigger("Ctrl+K")), None, "{preset:?}");
            assert_eq!(
                continued(&keymap, "Ctrl+K"),
                [
                    ("i".to_owned(), Some(CommandId::BindingInspector), 0),
                    ("o".to_owned(), Some(CommandId::QuickOpen), 0),
                    ("p".to_owned(), Some(CommandId::CommandPalette), 0),
                    ("s".to_owned(), Some(CommandId::OpenSettings), 0),
                ],
                "{preset:?}"
            );
        }
        let keymap = Keymap::preset(Preset::default()).unwrap();
        let inspector: KeySequence = "Ctrl+K I".parse().unwrap();
        assert_eq!(
            keymap.sequence(&inspector).map(|b| b.slot),
            Some(slot(CommandId::BindingInspector))
        );
        assert_eq!(keymap.sequences().count(), 4);
        // A complete sequence starts nothing longer, and neither do unbound
        // chords or more chords than a sequence holds.
        assert!(!keymap.is_prefix(inspector.chords()));
        assert!(!keymap.is_prefix(&[chord("Ctrl+J")]));
        assert!(!keymap.is_prefix(&[]));
        assert!(!keymap.is_prefix(&[chord("a"); 5]));
        assert!(keymap.continuations(&[]).is_empty());
        assert!(keymap.continuations(inspector.chords()).is_empty());
        assert_eq!(runs(&keymap, "Ctrl+G"), Some(CommandId::QuickOpen));
    }

    #[test]
    fn a_chord_more_sequences_go_on_from_is_listed_once_with_their_count() {
        let keymap = Keymap::preset(Preset::default())
            .unwrap()
            .with_sequence("Ctrl+K G F", CommandId::FirstPage)
            .with_sequence("Ctrl+K G L", CommandId::LastPage)
            .with_sequence("Ctrl+K Ctrl+Z", CommandId::ZoomIn);
        assert_eq!(
            continued(&keymap, "Ctrl+K"),
            [
                ("g".to_owned(), None, 2),
                ("i".to_owned(), Some(CommandId::BindingInspector), 0),
                ("o".to_owned(), Some(CommandId::QuickOpen), 0),
                ("p".to_owned(), Some(CommandId::CommandPalette), 0),
                ("s".to_owned(), Some(CommandId::OpenSettings), 0),
                ("Ctrl+z".to_owned(), Some(CommandId::ZoomIn), 0),
            ]
        );
        assert_eq!(
            continued(&keymap, "Ctrl+K G"),
            [
                ("f".to_owned(), Some(CommandId::FirstPage), 0),
                ("l".to_owned(), Some(CommandId::LastPage), 0),
            ]
        );
        assert!(keymap.is_prefix(&[chord("Ctrl+K"), chord("g")]));
    }

    #[test]
    fn bindings_say_who_made_them() {
        let preset = Preset::default();
        let mut overrides = Overrides::new(preset);
        overrides.set(
            slot(CommandId::FirstPage),
            vec![Assignment {
                trigger: trigger("Home"),
                argument: None,
            }],
        );
        let keymap = Keymap::new(preset, &overrides).unwrap();
        let origin =
            |command, text: &str| keymap.origin(slot(command), text.parse::<Input>().unwrap());
        assert_eq!(
            origin(CommandId::NextPage, "LeftClick"),
            Origin::Preset(preset)
        );
        assert_eq!(origin(CommandId::NextPage, "PageDown"), Origin::Leafturn);
        assert_eq!(origin(CommandId::FitToWindow, "F"), Origin::Leafturn);
        // A changed slot is the user's whole, a default trigger included.
        assert_eq!(origin(CommandId::FirstPage, "Home"), Origin::User);
        assert!(keymap.is_overridden(slot(CommandId::FirstPage)));
        assert!(!keymap.is_overridden(slot(CommandId::LastPage)));
        assert_eq!(
            origin(CommandId::BindingInspector, "Ctrl+K I"),
            Origin::Leafturn
        );
        assert_eq!(
            origin(CommandId::ReloadBook, "Gesture:UD"),
            Origin::Preset(preset)
        );
        assert_eq!(
            origin(CommandId::NextPage, "TouchL1"),
            Origin::Preset(preset)
        );
    }

    #[test]
    fn gestures_and_tap_zones_follow_the_preset() {
        let gesture = |keymap: &Keymap, text: &str| {
            keymap
                .gesture(&text.parse().unwrap())
                .map(|binding| binding.invocation.id())
        };
        let tap = |keymap: &Keymap, zone| keymap.tap(zone).map(|binding| binding.invocation.id());
        let rtl = Keymap::preset(Preset::default()).unwrap();
        assert_eq!(gesture(&rtl, "UD"), Some(CommandId::ReloadBook));
        assert_eq!(gesture(&rtl, "L"), Some(CommandId::NextPage));
        assert_eq!(gesture(&rtl, "DU"), None);
        assert_eq!(tap(&rtl, TapZone::L1), Some(CommandId::NextPage));
        assert_eq!(tap(&rtl, TapZone::R2), Some(CommandId::PreviousPage));
        assert_eq!(tap(&rtl, TapZone::Center), None);
        let ltr = Keymap::preset(Preset {
            scheme: InputScheme::TypeA,
            order: PageReadOrder::LeftToRight,
        })
        .unwrap();
        assert_eq!(gesture(&ltr, "L"), Some(CommandId::PreviousPage));
        assert_eq!(gesture(&ltr, "UD"), Some(CommandId::ReloadBook));
        assert_eq!(
            tap(&ltr, TapZone::L1),
            Some(CommandId::NextPage),
            "touch stays"
        );
        // A gesture's parameter is its upstream name's.
        let fullscreen = rtl.gesture(&"U".parse().unwrap()).unwrap();
        assert_eq!(
            fullscreen.invocation.argument(),
            Some(Argument::Toggle(lt_command::ToggleMode::Toggle))
        );
    }

    #[test]
    fn default_sequences_that_clash_are_a_roster_mistake() {
        let binding = |command| slot(command).binding(None).unwrap();
        let sequence = |text: &str| text.parse::<KeySequence>().unwrap();
        let defaults = Keymap::preset(Preset::default()).unwrap().defaults;
        let table = |entries: &[(&str, CommandId)]| {
            sequence_table(
                entries
                    .iter()
                    .map(|(text, command)| (sequence(text), binding(*command)))
                    .collect(),
                &defaults,
            )
        };
        assert_eq!(
            table(&[
                ("Ctrl+K I", CommandId::ZoomIn),
                ("Ctrl+K O", CommandId::ZoomOut)
            ])
            .unwrap()
            .len(),
            2
        );
        for (entries, text, reason) in [
            (
                [
                    ("Ctrl+K I", CommandId::ZoomIn),
                    ("Ctrl+K I", CommandId::ZoomOut),
                ],
                "Ctrl+k i",
                SequenceError::Ambiguous("Ctrl+k i".into()).to_string(),
            ),
            (
                [
                    ("Ctrl+K I J", CommandId::ZoomIn),
                    ("Ctrl+K I", CommandId::ZoomOut),
                ],
                "Ctrl+k i j",
                SequenceError::Ambiguous("Ctrl+k i".into()).to_string(),
            ),
            (
                [("F I", CommandId::ZoomIn), ("Ctrl+K I", CommandId::ZoomOut)],
                "f i",
                "its first chord is a default trigger".to_owned(),
            ),
        ] {
            let error = table(&entries).unwrap_err();
            assert!(
                matches!(&error, KeymapError::DefaultBinding { text: t, reason: r, .. }
                    if t == text && *r == reason),
                "{error:?}"
            );
            assert!(!error.to_string().is_empty());
        }
        // A default whose command needs a value it does not supply.
        assert!(matches!(
            slot(CommandId::JumpPage).binding(None),
            Err(KeymapError::Argument {
                command: CommandId::JumpPage,
                ..
            })
        ));
    }

    #[test]
    fn the_readers_fixed_keys_are_free_in_every_preset() {
        // The reader runs these after the keymap declines them: a quarter
        // turn, and the sampling switch on N and, where N is taken, Shift+S.
        for preset in Preset::ALL {
            let keymap = Keymap::preset(preset).unwrap();
            for key in ["Shift+[", "Shift+]", "{", "}", "Shift+S"] {
                assert_eq!(runs(&keymap, key), None, "{preset:?}: {key}");
            }
            let n = runs(&keymap, "N");
            assert_eq!(
                n.is_some(),
                preset.scheme == InputScheme::Vim,
                "{preset:?}: only Vim gives N away"
            );
        }
    }

    #[test]
    fn every_preset_parses_and_binds_no_trigger_twice() {
        for preset in Preset::ALL {
            let keymap = Keymap::preset(preset).unwrap();
            assert!(keymap.conflicts().is_empty(), "{preset:?}");
            assert!(keymap.gesture_conflicts().is_empty(), "{preset:?}");
            assert!(keymap.tap_conflicts().is_empty(), "{preset:?}");
        }
    }

    #[test]
    fn the_default_preset_clicks_forward_on_the_left_button() {
        let keymap = Keymap::preset(Preset::default()).unwrap();
        assert_eq!(runs(&keymap, "LeftClick"), Some(CommandId::NextPage));
        assert_eq!(runs(&keymap, "RightClick"), Some(CommandId::PreviousPage));
        assert_eq!(runs(&keymap, "Left"), Some(CommandId::PageLeft));
        assert_eq!(runs(&keymap, "Right"), Some(CommandId::PageRight));
        assert_eq!(runs(&keymap, "WheelDown"), Some(CommandId::NextScrollPage));
        assert_eq!(
            runs(&keymap, "WheelUp"),
            Some(CommandId::PreviousScrollPage)
        );
        assert_eq!(runs(&keymap, "Ctrl+Right"), Some(CommandId::FirstPage));
        assert_eq!(runs(&keymap, "Home"), Some(CommandId::FirstPage));
        assert_eq!(runs(&keymap, "End"), Some(CommandId::LastPage));
        assert_eq!(
            runs(&keymap, "RightButton+WheelUp"),
            Some(CommandId::ZoomIn)
        );
        assert_eq!(
            runs(&keymap, "RightButton+WheelDown"),
            Some(CommandId::ZoomOut)
        );
    }

    #[test]
    fn the_read_order_preset_swaps_pairs_and_leaves_native_keys_alone() {
        let ltr = Preset {
            scheme: InputScheme::TypeA,
            order: PageReadOrder::LeftToRight,
        };
        let keymap = Keymap::preset(ltr).unwrap();
        assert_eq!(runs(&keymap, "RightClick"), Some(CommandId::NextPage));
        assert_eq!(runs(&keymap, "LeftClick"), Some(CommandId::PreviousPage));
        assert_eq!(runs(&keymap, "Ctrl+Left"), Some(CommandId::FirstPage));
        assert_eq!(runs(&keymap, "Ctrl+Right"), Some(CommandId::LastPage));
        // Home and End name an end of the book, not a side of the screen.
        assert_eq!(runs(&keymap, "Home"), Some(CommandId::FirstPage));
        assert_eq!(runs(&keymap, "End"), Some(CommandId::LastPage));
        assert_eq!(runs(&keymap, "Left"), Some(CommandId::PageLeft));
        assert_eq!(runs(&keymap, "Right"), Some(CommandId::PageRight));
        // A swap exchanges the wheel directions inside the swapped shortcuts,
        // which for the scroll pair leaves each wheel direction where it was.
        assert_eq!(runs(&keymap, "WheelDown"), Some(CommandId::NextScrollPage));
    }

    #[test]
    fn overrides_replace_a_slot_and_win_over_the_default_that_held_the_trigger() {
        let preset = Preset::default();
        let mut overrides = Overrides::new(preset);
        overrides.set(
            slot(CommandId::BookmarkToggle),
            vec![
                Assignment {
                    trigger: trigger("LeftClick"),
                    argument: None,
                },
                Assignment {
                    trigger: trigger("B"),
                    argument: None,
                },
            ],
        );
        overrides.unbind(slot(CommandId::PreviousPage));
        let keymap = Keymap::new(preset, &overrides).unwrap();
        assert_eq!(runs(&keymap, "LeftClick"), Some(CommandId::BookmarkToggle));
        assert_eq!(runs(&keymap, "b"), Some(CommandId::BookmarkToggle));
        assert_eq!(runs(&keymap, "RightClick"), None);
        assert_eq!(
            keymap.conflicts(),
            [Conflict {
                trigger: trigger("LeftClick"),
                kept: slot(CommandId::BookmarkToggle),
                shadowed: slot(CommandId::NextPage),
            }]
        );
        assert!(keymap.assignments(slot(CommandId::PreviousPage)).is_empty());
        assert!(
            keymap
                .default_assignments(slot(CommandId::PreviousPage))
                .iter()
                .any(|assignment| assignment.trigger == trigger("RightClick"))
        );
    }

    #[test]
    fn pan_directions_are_separate_slots() {
        let preset = Preset::default();
        let mut overrides = Overrides::new(preset);
        let up = Slot {
            command: CommandId::PanView,
            variant: 0,
        };
        overrides.set(
            up,
            vec![Assignment {
                trigger: trigger("W"),
                argument: None,
            }],
        );
        let keymap = Keymap::new(preset, &overrides).unwrap();
        let binding = keymap.lookup(&trigger("w")).unwrap();
        assert_eq!(binding.slot, up);
        assert!(matches!(
            binding.invocation.argument(),
            Some(Argument::Pan {
                direction: lt_command::Direction::Up,
                ..
            })
        ));
        // Only the up slot changed.
        let type_c = Preset {
            scheme: InputScheme::TypeC,
            order: PageReadOrder::RightToLeft,
        };
        let keymap = Keymap::new(type_c, &Overrides::new(type_c)).unwrap();
        assert!(matches!(
            keymap
                .lookup(&trigger("WheelDown"))
                .unwrap()
                .invocation
                .argument(),
            Some(Argument::Pan {
                direction: lt_command::Direction::Down,
                ..
            })
        ));
    }

    #[test]
    fn overrides_are_checked_and_pruned_against_the_defaults() {
        let preset = Preset::default();
        let defaults = Keymap::preset(preset).unwrap();
        let mut overrides = Overrides::new(preset);
        overrides.set(
            slot(CommandId::NextPage),
            defaults
                .default_assignments(slot(CommandId::NextPage))
                .to_vec(),
        );
        overrides.unbind(slot(CommandId::LastPage));
        assert!(!overrides.is_empty());
        let pruned = overrides.pruned(&defaults);
        assert_eq!(
            pruned.iter().map(|(slot, _)| slot).collect::<Vec<_>>(),
            [slot(CommandId::LastPage)]
        );
        assert_eq!(
            pruned
                .rebased(Preset {
                    order: PageReadOrder::LeftToRight,
                    ..preset
                })
                .base
                .order,
            PageReadOrder::LeftToRight
        );
        let mut overrides = Overrides::new(preset);
        overrides.set(
            Slot {
                command: CommandId::PageLeft,
                variant: 3,
            },
            Vec::new(),
        );
        assert_eq!(
            Keymap::new(preset, &overrides).unwrap_err(),
            KeymapError::UnknownSlot(CommandId::PageLeft, 3)
        );
        let mut overrides = Overrides::new(preset);
        overrides.set(
            slot(CommandId::PageLeft),
            vec![Assignment {
                trigger: trigger("A"),
                argument: Some(Argument::Reversible(true)),
            }],
        );
        assert!(matches!(
            Keymap::new(preset, &overrides).unwrap_err(),
            KeymapError::Argument {
                command: CommandId::PageLeft,
                ..
            }
        ));
        assert_eq!(overrides.reset(slot(CommandId::PageLeft)).unwrap().len(), 1);
        assert!(overrides.reset(slot(CommandId::PageLeft)).is_none());
        for error in [
            KeymapError::UnknownSlot(CommandId::PageLeft, 1),
            KeymapError::DefaultShortcut {
                command: CommandId::PageLeft,
                text: "x".into(),
                source: TriggerError::Duplicate("x".into()),
            },
        ] {
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn gesture_tap_drag_and_grid_overrides_layer_prune_and_report_origins() {
        let preset = Preset::default();
        let defaults = Keymap::preset(preset).unwrap();
        let mut overrides = Overrides::new(preset);

        // User gesture on RotateRight steals UD from ReloadBook; ReloadBook stays
        // listed in effective_gestures as shadowed.
        let ud: Gesture = "UD".parse().unwrap();
        let du: Gesture = "DU".parse().unwrap();
        overrides.set_gestures(slot(CommandId::RotateRight), vec![ud, du]);
        overrides.unbind_gestures(slot(CommandId::Fullscreen));

        // User tap on FirstPage steals TouchL1 from NextPage and adds TouchCenter.
        overrides.set_taps(
            slot(CommandId::FirstPage),
            vec![TapZone::L1, TapZone::Center],
        );

        // Drag overrides normalize invalid keys to NONE and prune default keys.
        overrides.set_drag(DragActionId::Move, "MiddleButton".parse().unwrap());
        overrides.set_drag(
            DragActionId::ScaleSlider,
            DragActionId::ScaleSlider.default_key(),
        );
        overrides.set_drag(
            DragActionId::Angle,
            DragKey::of(crate::Modifiers::default(), crate::Buttons::NONE),
        );

        // Tap-zone grid preserves its runtime mirrored state and normalizes -0.0.
        let custom_grid = TapZoneGrid::new(
            0.35,
            0.5,
            Some(TapRect {
                left: -0.0,
                top: -0.0,
                right: 0.7,
                bottom: 0.8,
            }),
            true,
        )
        .unwrap()
        .mirrored();
        overrides.set_tap_grid(custom_grid);
        assert!(overrides.tap_grid().unwrap().is_mirrored());
        assert_eq!(
            overrides
                .tap_grid()
                .unwrap()
                .center()
                .unwrap()
                .left
                .to_bits(),
            0.0f64.to_bits()
        );

        let keymap = Keymap::new(preset, &overrides).unwrap();
        assert_eq!(
            keymap.gesture(&ud).unwrap().slot,
            slot(CommandId::RotateRight)
        );
        assert_eq!(
            keymap.gesture(&du).unwrap().slot,
            slot(CommandId::RotateRight)
        );
        assert_eq!(keymap.gesture(&"U".parse().unwrap()), None);
        assert_eq!(
            keymap.gesture_conflicts(),
            [GestureConflict {
                gesture: ud,
                kept: slot(CommandId::RotateRight),
                shadowed: slot(CommandId::ReloadBook),
            }]
        );
        assert_eq!(
            keymap.tap(TapZone::L1).unwrap().slot,
            slot(CommandId::FirstPage)
        );
        assert_eq!(
            keymap.tap(TapZone::Center).unwrap().slot,
            slot(CommandId::FirstPage)
        );
        assert_eq!(
            keymap.tap_conflicts(),
            [TapConflict {
                zone: TapZone::L1,
                kept: slot(CommandId::FirstPage),
                shadowed: slot(CommandId::NextPage),
            }]
        );
        assert_eq!(
            keymap.origin(slot(CommandId::RotateRight), "Gesture:UD".parse().unwrap()),
            Origin::User
        );
        assert_eq!(
            keymap.origin(slot(CommandId::RotateRight), "]".parse().unwrap()),
            Origin::Leafturn,
            "gesture override does not mark shortcut triggers as User"
        );
        assert_eq!(
            keymap.origin(slot(CommandId::FirstPage), "TouchL1".parse().unwrap()),
            Origin::User
        );
        assert_eq!(
            keymap.origin(slot(CommandId::FirstPage), "Ctrl+Right".parse().unwrap()),
            Origin::Preset(preset),
            "tap override does not mark shortcut triggers as User"
        );
        assert_eq!(
            keymap.drag_keymap().key(DragActionId::Move),
            "MiddleButton".parse().unwrap()
        );
        assert_eq!(keymap.drag_keymap().key(DragActionId::Angle), DragKey::NONE);

        let pruned = overrides.pruned(&defaults);
        assert_eq!(pruned.get_drag(DragActionId::ScaleSlider), None);
        assert_eq!(pruned.get_drag(DragActionId::Angle), Some(DragKey::NONE));

        // Setting defaults prunes back to empty.
        let mut back_to_default = Overrides::new(preset);
        back_to_default.set_gestures(
            slot(CommandId::ReloadBook),
            defaults
                .default_gestures(slot(CommandId::ReloadBook))
                .to_vec(),
        );
        back_to_default.set_taps(slot(CommandId::NextPage), vec![TapZone::L2, TapZone::L1]);
        back_to_default.set_drag(DragActionId::Move, DragActionId::Move.default_key());
        back_to_default.set_tap_grid(TapZoneGrid::neeview());
        assert!(!back_to_default.is_empty());
        assert!(back_to_default.pruned(&defaults).is_empty());

        // Unknown slots and parameterless commands fail for gestures and taps too.
        let mut bad = Overrides::new(preset);
        bad.set_gestures(
            Slot {
                command: CommandId::NextPage,
                variant: 9,
            },
            Vec::new(),
        );
        assert_eq!(
            Keymap::new(preset, &bad).unwrap_err(),
            KeymapError::UnknownSlot(CommandId::NextPage, 9)
        );
        let mut bad_arg = Overrides::new(preset);
        bad_arg.set_taps(slot(CommandId::JumpPage), vec![TapZone::Center]);
        assert!(matches!(
            Keymap::new(preset, &bad_arg).unwrap_err(),
            KeymapError::Argument {
                command: CommandId::JumpPage,
                ..
            }
        ));

        // Undrawable gestures and per-slot duplicates fail Keymap::new.
        for bad_gesture in ["UU", "C", "UCD"] {
            let mut undrawable = Overrides::new(preset);
            let parsed: Gesture = bad_gesture.parse().unwrap();
            undrawable.set_gestures(slot(CommandId::FirstPage), vec![parsed]);
            assert!(matches!(
                Keymap::new(preset, &undrawable).unwrap_err(),
                KeymapError::Gesture {
                    command: CommandId::FirstPage,
                    gesture,
                    ..
                } if gesture == parsed
            ));
        }
        let mut dup_trigger = Overrides::new(preset);
        let home = Assignment {
            trigger: trigger("Home"),
            argument: None,
        };
        dup_trigger.set(slot(CommandId::FirstPage), vec![home, home]);
        assert_eq!(
            Keymap::new(preset, &dup_trigger).unwrap_err(),
            KeymapError::DuplicateTrigger {
                slot: slot(CommandId::FirstPage),
                trigger: home.trigger,
            }
        );
        let mut dup_gesture = Overrides::new(preset);
        dup_gesture.set_gestures(slot(CommandId::FirstPage), vec![ud, ud]);
        assert_eq!(
            Keymap::new(preset, &dup_gesture).unwrap_err(),
            KeymapError::DuplicateGesture {
                slot: slot(CommandId::FirstPage),
                gesture: ud,
            }
        );
        let mut dup_tap = Overrides::new(preset);
        dup_tap.set_taps(
            slot(CommandId::FirstPage),
            vec![TapZone::Center, TapZone::Center],
        );
        assert_eq!(
            Keymap::new(preset, &dup_tap).unwrap_err(),
            KeymapError::DuplicateTapZone {
                slot: slot(CommandId::FirstPage),
                zone: TapZone::Center,
            }
        );
    }

    #[test]
    fn preset_matching_gestures_and_taps_never_steal_priority_and_no_entry_takes_user_origin() {
        let preset = Preset::default();
        let defaults = Keymap::preset(preset).unwrap();
        let mut overrides = Overrides::new(preset);

        // ReloadBook comes before RotateRight in the roster; if a preset-matching
        // entry on ReloadBook counted as overridden, ReloadBook would win UD over
        // RotateRight before pruning and lose after pruning.
        assert!(CommandId::ReloadBook < CommandId::RotateRight);
        let ud: Gesture = "UD".parse().unwrap();
        overrides.set_gestures(slot(CommandId::ReloadBook), vec![ud]);
        overrides.set_gestures(slot(CommandId::RotateRight), vec![ud]);

        // NextPage comes before RotateRight in the roster; NextPage's preset taps
        // are [L1, L2], listed here in reverse order (same set).
        assert!(CommandId::NextPage < CommandId::RotateRight);
        overrides.set_taps(slot(CommandId::NextPage), vec![TapZone::L2, TapZone::L1]);
        overrides.set_taps(slot(CommandId::RotateRight), vec![TapZone::L1]);

        // NextPage comes before RotateRight in the roster; NextPage's preset
        // triggers listed identically are still listed, so NextPage keeps
        // LeftClick. They are the preset's, though, for origin.
        overrides.set(
            slot(CommandId::NextPage),
            defaults
                .default_assignments(slot(CommandId::NextPage))
                .to_vec(),
        );
        overrides.set(
            slot(CommandId::RotateRight),
            vec![Assignment {
                trigger: trigger("LeftClick"),
                argument: None,
            }],
        );

        let keymap = Keymap::new(preset, &overrides).unwrap();
        assert_eq!(
            keymap.gesture(&ud).unwrap().slot,
            slot(CommandId::RotateRight)
        );
        assert!(!keymap.is_gesture_overridden(slot(CommandId::ReloadBook)));
        assert_eq!(
            keymap.origin(slot(CommandId::ReloadBook), "Gesture:UD".parse().unwrap()),
            Origin::Preset(preset)
        );
        assert_eq!(
            keymap.tap(TapZone::L1).unwrap().slot,
            slot(CommandId::RotateRight)
        );
        assert!(!keymap.is_tap_overridden(slot(CommandId::NextPage)));
        assert_eq!(
            keymap.origin(slot(CommandId::NextPage), "TouchL1".parse().unwrap()),
            Origin::Preset(preset)
        );
        assert_eq!(runs(&keymap, "LeftClick"), Some(CommandId::NextPage));
        assert!(!keymap.is_overridden(slot(CommandId::NextPage)));
        assert_eq!(
            keymap.origin(slot(CommandId::NextPage), "LeftClick".parse().unwrap()),
            Origin::Preset(preset)
        );
    }
}
