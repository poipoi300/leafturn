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

use std::collections::{BTreeMap, HashMap};

use lt_command::{Argument, CommandId, Invocation, Preset};

use crate::trigger::{Trigger, TriggerError};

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
}

/// The user's changes to the preset keymap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    /// The preset the user's file is a difference from.
    pub base: Preset,
    slots: BTreeMap<Slot, Vec<Assignment>>,
}

impl Overrides {
    /// No changes, from `base`.
    #[must_use]
    pub fn new(base: Preset) -> Self {
        Self {
            base,
            slots: BTreeMap::new(),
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

    /// Whether the user changed nothing.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// What the user bound the slot to, if they changed it.
    pub fn get(&self, slot: Slot) -> Option<&[Assignment]> {
        self.slots.get(&slot).map(Vec::as_slice)
    }

    /// Moves the overrides onto another preset without changing what they
    /// bind: the entries stay, and the base is the new preset. A caller that
    /// wants the old preset's defaults to survive a preset change would first
    /// [`Self::pruned`] against the new preset and then set what differs.
    #[must_use]
    pub fn rebased(mut self, base: Preset) -> Self {
        self.base = base;
        self
    }

    /// The same overrides without the slots whose bindings equal the defaults
    /// under `defaults`, so a file written from an editor holds only
    /// differences. The order of a slot's bindings does not matter.
    #[must_use]
    pub fn pruned(&self, defaults: &Keymap) -> Self {
        Self {
            base: self.base,
            slots: self
                .slots
                .iter()
                .filter(|(slot, assignments)| {
                    !defaults
                        .defaults
                        .get(slot)
                        .is_some_and(|default| same_set(default, assignments))
                })
                .map(|(slot, assignments)| (*slot, assignments.clone()))
                .collect(),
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
}

impl Keymap {
    /// The preset's keymap with nothing overridden.
    pub fn preset(preset: Preset) -> Result<Self, KeymapError> {
        Self::new(preset, &Overrides::new(preset))
    }

    /// The keymap for `preset` with the user's `overrides` applied. The
    /// overrides win over the defaults wherever both bind a trigger, and the
    /// loser is reported by [`Self::conflicts`]. Among defaults the lower
    /// command in the roster wins, which the tests show never happens.
    pub fn new(preset: Preset, overrides: &Overrides) -> Result<Self, KeymapError> {
        let mut defaults = BTreeMap::new();
        for spec in CommandId::all() {
            for variant in 0..spec.legacy.len().max(1) {
                defaults.insert(
                    Slot {
                        command: spec.id,
                        variant: u8::try_from(variant).expect("a command has few upstream names"),
                    },
                    Vec::new(),
                );
            }
            for shortcut in spec.preset_shortcuts(preset) {
                let trigger = shortcut.trigger.parse::<Trigger>().map_err(|source| {
                    KeymapError::DefaultShortcut {
                        command: spec.id,
                        text: shortcut.trigger.clone(),
                        source,
                    }
                })?;
                let slot = Slot {
                    command: spec.id,
                    variant: shortcut.variant,
                };
                // A shortcut that supplies the upstream name's own parameter
                // is stored as `None`, the spelling an editor uses for it.
                let argument = shortcut
                    .argument
                    .filter(|argument| slot.argument(None) != Some(*argument));
                defaults
                    .entry(slot)
                    .or_default()
                    .push(Assignment { trigger, argument });
            }
        }
        let mut effective = defaults.clone();
        for (slot, assignments) in &overrides.slots {
            let Some(entry) = effective.get_mut(slot) else {
                return Err(KeymapError::UnknownSlot(slot.command, slot.variant));
            };
            for assignment in assignments {
                slot.command
                    .spec()
                    .invocation(slot.argument(assignment.argument))
                    .map_err(|reason| KeymapError::Argument {
                        command: slot.command,
                        reason,
                    })?;
            }
            *entry = assignments.clone();
        }
        let mut index = HashMap::new();
        let mut conflicts = Vec::new();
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
                        conflicts.push(Conflict {
                            trigger: assignment.trigger,
                            kept: entry.get().slot,
                            shadowed: *slot,
                        });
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
}

/// Whether two binding lists hold the same assignments in any order.
fn same_set(left: &[Assignment], right: &[Assignment]) -> bool {
    left.len() == right.len()
        && left.iter().all(|assignment| right.contains(assignment))
        && right.iter().all(|assignment| left.contains(assignment))
}

impl Slot {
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

    #[test]
    fn every_preset_parses_and_binds_no_trigger_twice() {
        for preset in Preset::ALL {
            let keymap = Keymap::preset(preset).unwrap();
            assert!(keymap.conflicts().is_empty(), "{preset:?}");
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
}
