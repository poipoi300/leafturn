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
//! Beside the triggers, a keymap holds Leafturn's key sequences (`Ctrl+K I`)
//! and the preset's mouse gestures and tap zones. Those are defaults only:
//! the user's overrides change triggers, and a trigger a user binds to a
//! sequence's first chord takes that chord, and the sequences under it,
//! for itself.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lt_command::{Argument, CommandId, Invocation, Preset};

use crate::{
    chord::Chord,
    gesture::{Gesture, Stroke, TapZone},
    inspect::{Continuation, Input, Next, Origin, Scope},
    sequence::{self, KeySequence, SequenceError},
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
    /// The default triggers Leafturn adds, rather than NeeView's preset.
    native: HashSet<(Slot, Trigger)>,
    /// The slots the user changed.
    overridden: BTreeSet<Slot>,
    /// Leafturn's key sequences. A prefix sorts before the sequences that
    /// extend it, so those under one prefix are neighbours.
    sequences: BTreeMap<KeySequence, Binding>,
    /// The preset's mouse gestures.
    gestures: BTreeMap<Gesture, Binding>,
    /// The preset's tap zones.
    taps: BTreeMap<TapZone, Binding>,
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
    /// overrides win over the defaults wherever both bind a trigger, and the
    /// loser is reported by [`Self::conflicts`]. Among defaults the lower
    /// command in the roster wins, which the tests show never happens.
    pub fn new(preset: Preset, overrides: &Overrides) -> Result<Self, KeymapError> {
        let mut defaults = BTreeMap::new();
        let mut native = HashSet::new();
        let mut sequences = Vec::new();
        let mut gestures = BTreeMap::new();
        let mut taps = BTreeMap::new();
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
                    .map_err(|reason| default_binding(spec.id, &gesture.trigger, reason))?;
                gestures
                    .entry(parsed)
                    .or_insert(slot.binding(gesture.argument)?);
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
                taps.entry(zone).or_insert(slot.binding(touch.argument)?);
            }
        }
        let sequences = sequence_table(sequences, &defaults)?;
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
            native,
            overridden: overrides.slots.keys().copied().collect(),
            sequences,
            gestures,
            taps,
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

    /// Whether the user changed `slot`.
    pub fn is_overridden(&self, slot: Slot) -> bool {
        self.overridden.contains(&slot)
    }

    /// Who made the binding of `input` in `slot`. A changed slot is the
    /// user's whole; Leafturn adds the key sequences and some triggers, and
    /// NeeView's preset the rest.
    pub fn origin(&self, slot: Slot, input: Input) -> Origin {
        match input {
            Input::Trigger(_) if self.is_overridden(slot) => Origin::User,
            Input::Trigger(trigger) if self.native.contains(&(slot, trigger)) => Origin::Leafturn,
            Input::Sequence(_) => Origin::Leafturn,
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
        let mut steps: BTreeMap<Stroke, GestureStep> = BTreeMap::new();
        for (gesture, binding) in &self.gestures {
            let strokes = gesture.strokes();
            if strokes.len() <= prefix.len() || !strokes.starts_with(prefix) {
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

/// Whether two binding lists hold the same assignments in any order.
fn same_set(left: &[Assignment], right: &[Assignment]) -> bool {
    left.len() == right.len()
        && left.iter().all(|assignment| right.contains(assignment))
        && right.iter().all(|assignment| left.contains(assignment))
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
