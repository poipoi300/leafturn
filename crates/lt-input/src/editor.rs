//! The shortcut editor's model: every slot with its effective triggers,
//! mouse gestures and tap zones, every drag action with its drag key, the
//! tap-zone grid, a filter by command or by trigger, and conflict-aware
//! single-binding edits.
//!
//! Every change goes through [`ShortcutEditor`], which keeps the overrides
//! sparse against the preset and rebuilds the keymap, so what the editor
//! shows, what the reader runs and what `keymap.toml` holds agree. Binding an
//! input that another slot or drag action lists is refused unless the caller
//! resolves the conflict explicitly; nothing is ever moved silently.

use std::collections::BTreeSet;

use lt_command::{CommandId, CommandSpec, Preset, RetiredAlias};

use crate::{
    drag::{DragActionId, DragCategory, DragKey},
    gesture::{Gesture, GestureError, TapZone},
    keymap::{Assignment, Keymap, KeymapError, Overrides, Slot},
    keymap_file,
    tap_grid::TapZoneGrid,
    trigger::Trigger,
};

/// One row of the editor: a slot and what it is bound to.
#[derive(Clone, Debug, PartialEq)]
pub struct Shortcut {
    /// The slot.
    pub slot: Slot,
    /// The command's upstream name for this slot, when the command has more
    /// than one, such as `ViewScrollUp` for one direction of `view.pan`.
    pub upstream: Option<&'static str>,
    /// The triggers the slot lists, in binding order.
    pub triggers: Vec<Trigger>,
    /// The triggers the preset gives the slot.
    pub defaults: Vec<Trigger>,
    /// Whether the user changed the slot.
    pub modified: bool,
    /// Triggers the slot lists that another slot runs instead, with that
    /// slot.
    pub shadowed: Vec<(Trigger, Slot)>,
    /// Whether a new trigger can run the slot. A command whose parameter
    /// has no default, such as the page number of `page.jump`, cannot be
    /// bound until a binding can carry a parameter.
    pub bindable: bool,
    /// Whether the slot is listed as the user's although it lists what the
    /// preset gives it, which a look pack's keymap would otherwise take
    /// back. It is [`Self::modified`] too, so Reset applies.
    pub kept: bool,
}

impl Shortcut {
    /// The command's registry entry.
    pub fn spec(&self) -> &'static CommandSpec {
        self.slot.command.spec()
    }

    /// The command's title with the upstream name of the slot, if the
    /// command has several.
    pub fn title(&self) -> String {
        let title = self.spec().title;
        self.upstream
            .map_or_else(|| title.to_owned(), |name| format!("{title} ({name})"))
    }

    /// Whether every whitespace-separated term of `query`, ignoring case,
    /// occurs in the title, the command ID, an upstream or retired name, or
    /// a trigger's spelling.
    fn matches_text(&self, query: &str) -> bool {
        let mut haystack = slot_names(self.spec(), self.upstream);
        haystack.extend(self.triggers.iter().map(|t| t.to_string().to_lowercase()));
        all_terms_found(query, &haystack)
    }
}

/// One row of the drag-action editor: an action and the key that starts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragBinding {
    /// The drag action.
    pub action: DragActionId,
    /// The button and modifier chord bound to the action, or [`DragKey::NONE`].
    pub key: DragKey,
    /// NeeView's default key for the action.
    pub default: DragKey,
    /// Whether the user changed the action from its default.
    pub changed: bool,
    /// Other actions that list the same non-empty [`DragKey`], in table order.
    pub conflicts: Vec<DragActionId>,
}

impl DragBinding {
    /// The action's name in plain words.
    #[must_use]
    pub const fn title(&self) -> &'static str {
        drag_title(self.action)
    }

    /// The label of the action's NeeView category.
    #[must_use]
    pub const fn category(&self) -> &'static str {
        category_name(self.action.category())
    }

    /// Whether every whitespace-separated term of `query`, ignoring case,
    /// occurs in the action's name, title, category or the spelling of its
    /// current key.
    fn matches_text(&self, query: &str) -> bool {
        let haystack = [
            self.action.name().to_lowercase(),
            self.title().to_lowercase(),
            self.category().to_lowercase(),
            self.key.to_string().to_lowercase(),
        ];
        query
            .split_whitespace()
            .map(str::to_lowercase)
            .all(|term| haystack.iter().any(|text| text.contains(&term)))
    }
}

/// A drag action's name in plain words.
#[must_use]
pub const fn drag_title(action: DragActionId) -> &'static str {
    match action {
        DragActionId::Angle => "Rotate",
        DragActionId::AngleSlider => "Rotate by sideways movement",
        DragActionId::Scale => "Zoom",
        DragActionId::ScaleSlider => "Zoom by sideways movement",
        DragActionId::BaseScale => "Zoom the book's base scale",
        DragActionId::BaseScaleSlider => "Zoom the base scale by sideways movement",
        DragActionId::FlipHorizontal => "Flip left to right",
        DragActionId::FlipVertical => "Flip top to bottom",
        DragActionId::Move => "Move the page",
        DragActionId::MoveScale => "Move the page, faster the larger it is",
        DragActionId::MarqueeZoom => "Zoom to a region",
        DragActionId::WindowMove => "Move the window",
        DragActionId::Gesture => "Draw a mouse gesture",
    }
}

/// The label of a drag category, as the editor groups actions.
#[must_use]
pub const fn category_name(category: DragCategory) -> &'static str {
    match category {
        DragCategory::None => "Other",
        DragCategory::Scale => "Scale",
        DragCategory::Angle => "Angle",
        DragCategory::Flip => "Flip",
        DragCategory::Point => "Point",
    }
}

/// What binding a [`DragKey`] to a drag action would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragProposal {
    /// The action already has this key.
    Unchanged,
    /// Nothing else lists the key, or the key is [`DragKey::NONE`].
    Free,
    /// These other actions hold the key, in table order.
    Taken(Vec<DragActionId>),
}

/// One slot's mouse gestures in the shortcut editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureBinding {
    /// The slot.
    pub slot: Slot,
    /// The command's upstream name for this slot, when the command has several.
    pub upstream: Option<&'static str>,
    /// The gestures the slot lists, in binding order.
    pub gestures: Vec<Gesture>,
    /// The gestures the preset gives the slot.
    pub defaults: Vec<Gesture>,
    /// Whether the user changed the slot's gestures.
    pub modified: bool,
    /// Gestures the slot lists that another slot runs instead, with that slot.
    pub shadowed: Vec<(Gesture, Slot)>,
    /// Whether a gesture can run the slot without an explicit parameter.
    pub bindable: bool,
}

impl GestureBinding {
    /// The command's registry entry.
    #[must_use]
    pub fn spec(&self) -> &'static CommandSpec {
        self.slot.command.spec()
    }

    /// The command's title with the upstream name of the slot, if the command
    /// has several.
    #[must_use]
    pub fn title(&self) -> String {
        slot_title(self.spec(), self.upstream)
    }
}

/// One slot's tap zones in the shortcut editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TapBinding {
    /// The slot.
    pub slot: Slot,
    /// The command's upstream name for this slot, when the command has several.
    pub upstream: Option<&'static str>,
    /// The tap zones the slot lists, in binding order.
    pub zones: Vec<TapZone>,
    /// The tap zones the preset gives the slot.
    pub defaults: Vec<TapZone>,
    /// Whether the user changed the slot's tap zones.
    pub modified: bool,
    /// Tap zones the slot lists that another slot runs instead, with that slot.
    pub shadowed: Vec<(TapZone, Slot)>,
    /// Whether a tap zone can run the slot without an explicit parameter.
    pub bindable: bool,
}

impl TapBinding {
    /// The command's registry entry.
    #[must_use]
    pub fn spec(&self) -> &'static CommandSpec {
        self.slot.command.spec()
    }

    /// The command's title with the upstream name of the slot, if the command
    /// has several.
    #[must_use]
    pub fn title(&self) -> String {
        slot_title(self.spec(), self.upstream)
    }
}

impl GestureBinding {
    /// Whether every whitespace-separated term of `query`, ignoring case,
    /// occurs in the title, the command ID, an upstream or retired name, or a
    /// gesture's letters (`UD`) or `Gesture:` spelling.
    fn matches_text(&self, query: &str) -> bool {
        let mut haystack = slot_names(self.spec(), self.upstream);
        for gesture in &self.gestures {
            haystack.push(gesture.to_string().to_lowercase());
            haystack.push(format!("gesture:{gesture}").to_lowercase());
        }
        all_terms_found(query, &haystack)
    }
}

impl TapBinding {
    /// Whether every whitespace-separated term of `query`, ignoring case,
    /// occurs in the title, the command ID, an upstream or retired name, or
    /// the name of a bound tap zone.
    fn matches_text(&self, query: &str) -> bool {
        let mut haystack = slot_names(self.spec(), self.upstream);
        haystack.extend(self.zones.iter().map(|zone| zone.name().to_lowercase()));
        all_terms_found(query, &haystack)
    }
}

/// The lower-case names a slot answers to: its title, command ID, and the
/// upstream and retired names that belong to the slot.
fn slot_names(spec: &'static CommandSpec, upstream: Option<&'static str>) -> Vec<String> {
    // A slot of a command with several upstream names answers to its own name
    // and the retired names it succeeds, not its siblings'.
    let aliases: Vec<&str> = match upstream {
        Some(name) => std::iter::once(name)
            .chain(
                RetiredAlias::ALL
                    .iter()
                    .filter(|alias| alias.successor == Some(name))
                    .map(|alias| alias.name),
            )
            .collect(),
        None => spec.aliases().collect(),
    };
    [spec.title, spec.id.as_str()]
        .into_iter()
        .chain(aliases)
        .map(str::to_lowercase)
        .collect()
}

fn all_terms_found(query: &str, haystack: &[String]) -> bool {
    query
        .split_whitespace()
        .map(str::to_lowercase)
        .all(|term| haystack.iter().any(|text| text.contains(&term)))
}

fn slot_title(spec: &'static CommandSpec, upstream: Option<&str>) -> String {
    let title = spec.title;
    upstream.map_or_else(|| title.to_owned(), |name| format!("{title} ({name})"))
}

fn slot_meta(slot: Slot) -> (Option<&'static str>, bool) {
    let legacy = slot.command.spec().legacy;
    let upstream = (legacy.len() > 1)
        .then(|| legacy.get(usize::from(slot.variant)).map(|name| name.name))
        .flatten();
    let bindable = slot
        .command
        .spec()
        .invocation(
            legacy
                .get(usize::from(slot.variant))
                .and_then(|name| name.argument),
        )
        .is_ok();
    (upstream, bindable)
}

/// What binding a trigger, gesture or tap zone to a slot would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proposal {
    /// The slot already runs the input.
    Unchanged,
    /// Nothing else lists the input.
    Free,
    /// These other slots list the input, in roster order.
    Taken(Vec<Slot>),
}

/// How to bind an input that other slots or drag actions list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Refuse, and report the holders.
    Refuse,
    /// Remove the input from every holder, then bind it.
    Reassign,
}

/// Why a change was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum EditError {
    /// Other slots list the trigger and the caller did not reassign it.
    #[error("{trigger} is already bound to {}", names(.holders))]
    Taken {
        /// The trigger.
        trigger: Trigger,
        /// The slots that list it.
        holders: Vec<Slot>,
    },
    /// Other drag actions list the drag key and the caller did not reassign it.
    #[error("{key} is already bound to {}", drag_names(.holders))]
    DragTaken {
        /// The drag key.
        key: DragKey,
        /// The drag actions that hold it.
        holders: Vec<DragActionId>,
    },
    /// Other slots list the mouse gesture and the caller did not reassign it.
    #[error("Gesture:{gesture} is already bound to {}", names(.holders))]
    GestureTaken {
        /// The gesture.
        gesture: Gesture,
        /// The slots that list it.
        holders: Vec<Slot>,
    },
    /// Other slots list the tap zone and the caller did not reassign it.
    #[error("{zone} is already bound to {}", names(.holders))]
    TapTaken {
        /// The tap zone.
        zone: TapZone,
        /// The slots that list it.
        holders: Vec<Slot>,
    },
    /// The changed keymap could not be built.
    #[error(transparent)]
    Keymap(#[from] KeymapError),
}

fn names(slots: &[Slot]) -> String {
    slots
        .iter()
        .map(|slot| slot.command.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn drag_names(actions: &[DragActionId]) -> String {
    actions
        .iter()
        .copied()
        .map(DragActionId::name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The user's overrides and the keymap they make.
#[derive(Clone, Debug)]
pub struct ShortcutEditor {
    overrides: Overrides,
    keymap: Keymap,
}

impl ShortcutEditor {
    /// An editor over `overrides`, validated and pruned against their preset.
    pub fn new(overrides: &Overrides) -> Result<Self, KeymapError> {
        let keymap = Keymap::new(overrides.base, overrides)?;
        // A shortcut slot the file lists stays: it may be one a look pack
        // would take back.
        let overrides = overrides.pruned_keeping(&keymap, |_| true);
        Ok(Self { overrides, keymap })
    }

    /// The user's changes, sparse.
    pub const fn overrides(&self) -> &Overrides {
        &self.overrides
    }

    /// Whether the user has changed any shortcut, drag action, mouse gesture,
    /// tap zone or the tap-zone grid.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.overrides.is_empty()
    }

    /// Whether the user has changed any keyboard, mouse or wheel shortcut
    /// trigger under `[Shortcuts]`.
    #[must_use]
    pub fn has_shortcut_changes(&self) -> bool {
        self.overrides.iter().next().is_some()
    }

    /// The effective keymap.
    pub const fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// The row for `slot`.
    pub fn shortcut(&self, slot: Slot) -> Shortcut {
        let triggers: Vec<Trigger> = self
            .keymap
            .assignments(slot)
            .iter()
            .map(|assignment| assignment.trigger)
            .collect();
        let shadowed = triggers
            .iter()
            .filter_map(|trigger| {
                let runner = self.keymap.lookup(trigger)?.slot;
                (runner != slot).then_some((*trigger, runner))
            })
            .collect();
        let legacy = slot.command.spec().legacy;
        Shortcut {
            slot,
            upstream: (legacy.len() > 1)
                .then(|| legacy.get(usize::from(slot.variant)).map(|name| name.name))
                .flatten(),
            triggers,
            defaults: self
                .keymap
                .default_assignments(slot)
                .iter()
                .map(|assignment| assignment.trigger)
                .collect(),
            modified: self.overrides.get(slot).is_some(),
            kept: self.is_kept(slot),
            shadowed,
            bindable: slot
                .command
                .spec()
                .invocation(
                    legacy
                        .get(usize::from(slot.variant))
                        .and_then(|name| name.argument),
                )
                .is_ok(),
        }
    }

    /// Every slot of every command, in roster order.
    pub fn shortcuts(&self) -> Vec<Shortcut> {
        self.keymap
            .slots()
            .map(|slot| self.shortcut(slot))
            .collect()
    }

    /// The rows that answer `query`: those bound to it when it spells a
    /// trigger ("what does Shift+R do?"), then those whose title, ID,
    /// upstream names or trigger spellings hold every term. An empty query
    /// answers every row.
    pub fn find(&self, query: &str) -> Vec<Shortcut> {
        let query = query.trim();
        if query.is_empty() {
            return self.shortcuts();
        }
        let bound: Vec<Slot> = query
            .parse::<Trigger>()
            .map(|trigger| {
                // The slot that runs the trigger answers first.
                let runner = self.keymap.lookup(&trigger).map(|binding| binding.slot);
                runner
                    .into_iter()
                    .chain(
                        self.keymap
                            .holders(trigger)
                            .filter(|slot| Some(*slot) != runner),
                    )
                    .collect()
            })
            .unwrap_or_default();
        let by_text = self
            .keymap
            .slots()
            .filter(|slot| !bound.contains(slot))
            .map(|slot| self.shortcut(slot))
            .filter(|shortcut| shortcut.matches_text(query));
        bound
            .iter()
            .map(|slot| self.shortcut(*slot))
            .chain(by_text)
            .collect()
    }

    /// What binding `trigger` to `slot` would do.
    pub fn propose(&self, slot: Slot, trigger: Trigger) -> Proposal {
        let others: Vec<Slot> = self
            .keymap
            .holders(trigger)
            .filter(|holder| *holder != slot)
            .collect();
        if !others.is_empty() {
            Proposal::Taken(others)
        } else if self.lists(slot, trigger) {
            Proposal::Unchanged
        } else {
            Proposal::Free
        }
    }

    /// Adds `trigger` to what `slot` runs. A trigger the preset gives the
    /// slot comes back with the preset's parameter. Returns whether anything
    /// changed.
    ///
    /// # Errors
    ///
    /// Refuses a trigger other slots list unless `resolution` reassigns it,
    /// and leaves the editor unchanged.
    pub fn bind(
        &mut self,
        slot: Slot,
        trigger: Trigger,
        resolution: Resolution,
    ) -> Result<bool, EditError> {
        let holders = match self.propose(slot, trigger) {
            Proposal::Unchanged => return Ok(false),
            Proposal::Free => Vec::new(),
            Proposal::Taken(holders) if resolution == Resolution::Reassign => holders,
            Proposal::Taken(holders) => return Err(EditError::Taken { trigger, holders }),
        };
        let assignment = self
            .keymap
            .default_assignments(slot)
            .iter()
            .find(|assignment| assignment.trigger == trigger)
            .copied()
            .unwrap_or(Assignment {
                trigger,
                argument: None,
            });
        let mut changed = self.overrides.clone();
        for holder in holders {
            changed.set(holder, self.without(holder, trigger));
        }
        if !self.lists(slot, trigger) {
            let mut assignments = self.keymap.assignments(slot).to_vec();
            assignments.push(assignment);
            changed.set(slot, assignments);
        }
        Ok(self.replace(&changed)?)
    }

    /// Removes `trigger` from what `slot` runs. Returns whether it was there.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn unbind(&mut self, slot: Slot, trigger: Trigger) -> Result<bool, KeymapError> {
        if !self.lists(slot, trigger) {
            return Ok(false);
        }
        let mut changed = self.overrides.clone();
        changed.set(slot, self.without(slot, trigger));
        self.replace(&changed)
    }

    /// Returns `slot` to the preset's triggers. Returns whether it had
    /// changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset(&mut self, slot: Slot) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        changed.reset(slot);
        self.replace(&changed)
    }

    /// Returns every shortcut slot under `[Shortcuts]` to the preset, leaving
    /// drag actions, mouse gestures, tap zones and the tap-zone grid alone.
    /// Returns whether any shortcut slot had changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_all_shortcuts(&mut self) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        let slots: Vec<Slot> = changed.iter().map(|(slot, _)| slot).collect();
        for slot in slots {
            changed.reset(slot);
        }
        self.replace(&changed)
    }

    /// Returns every shortcut, drag action, mouse gesture, tap zone and the
    /// tap-zone grid to its defaults. Returns whether anything had changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_all(&mut self) -> Result<bool, KeymapError> {
        self.replace(&Overrides::new(self.overrides.base))
    }

    /// Moves the editor onto `preset`, keeping what the user changed.
    ///
    /// Slots the user never changed adopt the new preset's keys. A change
    /// stays, and wins over the new preset's keys wherever the two meet, unless
    /// it now equals what the new preset gives, which makes it redundant and
    /// drops it. [`Self::reset_all`] is how the user discards their changes.
    /// Returns whether the preset changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn set_preset(&mut self, preset: Preset) -> Result<bool, KeymapError> {
        self.set_preset_preserving(preset, None)
    }

    /// [`Self::set_preset`] for a user whose readers also follow a look pack's
    /// keymap, `pack`. A change that the new preset makes redundant stays when
    /// dropping it would change what the readers run for it: the pack lists
    /// the slot, or lists one of its triggers for another command, or the
    /// pack's reading order gives the preset other keys. It is kept as an
    /// entry of its own, which `keymap.toml` lists and Reset removes.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn set_preset_preserving(
        &mut self,
        preset: Preset,
        pack: Option<&Overrides>,
    ) -> Result<bool, KeymapError> {
        self.apply_preset(preset, pack, false)
    }

    /// [`Self::set_preset`] while an opted-in look pack's keymap is still
    /// loading. Every existing shortcut override stays rather than being
    /// pruned as redundant, so the pack cannot reclaim a personal binding
    /// once its load finishes.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn set_preset_with_pending_pack(&mut self, preset: Preset) -> Result<bool, KeymapError> {
        self.apply_preset(preset, None, true)
    }

    fn apply_preset(
        &mut self,
        preset: Preset,
        pack: Option<&Overrides>,
        keep_all_shortcuts: bool,
    ) -> Result<bool, KeymapError> {
        if self.overrides.base == preset {
            return Ok(false);
        }
        let defaults = Keymap::preset(preset)?;
        let rebased = self.overrides.clone().rebased(preset);
        let mut kept: BTreeSet<Slot> = self
            .overrides
            .iter()
            .filter(|(slot, _)| keep_all_shortcuts || self.is_kept(*slot))
            .map(|(slot, _)| slot)
            .collect();
        let mut overrides = rebased.pruned_keeping(&defaults, |slot| kept.contains(&slot));
        if let Some(pack) = pack {
            // What the readers would run with the redundant entries dropped,
            // against with them: any trigger of an entry that moves, or
            // slot that changes, is a choice the pack would take back.
            let readers = |user: &Overrides| {
                let layered = crate::layer::layered(pack, user);
                Keymap::new(layered.base, &layered)
            };
            let (with, without) = (readers(&rebased)?, readers(&overrides)?);
            for (slot, mine) in rebased.iter() {
                let moved = with.assignments(slot) != without.assignments(slot)
                    || mine.iter().any(|assignment| {
                        let runner = |keymap: &Keymap| {
                            keymap
                                .lookup(&assignment.trigger)
                                .map(|binding| binding.slot)
                        };
                        runner(&with) != runner(&without)
                    });
                if moved {
                    kept.insert(slot);
                }
            }
            overrides = rebased.pruned_keeping(&defaults, |slot| kept.contains(&slot));
        }
        let keymap = Keymap::new(preset, &overrides)?;
        // What the editor holds is what `keymap.toml` must be able to say.
        keymap_file::encode(&overrides)
            .map_err(|error| KeymapError::Unsavable(error.to_string()))?;
        self.keymap = keymap;
        self.overrides = overrides;
        Ok(true)
    }

    /// Whether the user's entry for `slot` equals the preset's and is kept: a
    /// choice a look pack's keymap could take back, as written in the file.
    fn is_kept(&self, slot: Slot) -> bool {
        self.overrides
            .get(slot)
            .is_some_and(|mine| self.keymap.is_default(slot, mine))
    }

    /// The preset the editor's changes are from.
    #[must_use]
    pub const fn preset(&self) -> Preset {
        self.overrides.base
    }

    /// Whether any drag action differs from NeeView's default key.
    #[must_use]
    pub fn has_drag_changes(&self) -> bool {
        self.overrides.drag_overrides().next().is_some()
    }

    /// Whether the user changed any slot's mouse gestures.
    #[must_use]
    pub fn has_gesture_changes(&self) -> bool {
        self.overrides.gesture_overrides().next().is_some()
    }

    /// Whether the user changed any slot's tap zones.
    #[must_use]
    pub fn has_tap_changes(&self) -> bool {
        self.overrides.tap_overrides().next().is_some()
    }

    /// The drag-action row for `action`.
    #[must_use]
    pub fn drag_action(&self, action: DragActionId) -> DragBinding {
        let drags = self.keymap.drag_keymap();
        let key = drags.key(action);
        let default = action.default_key();
        let conflicts = if key.is_valid() {
            DragActionId::ALL
                .into_iter()
                .filter(|other| *other != action && drags.key(*other) == key)
                .collect()
        } else {
            Vec::new()
        };
        DragBinding {
            action,
            key,
            default,
            changed: key != default,
            conflicts,
        }
    }

    /// Every drag action in [`DragActionId::ALL`] order.
    #[must_use]
    pub fn drag_actions(&self) -> Vec<DragBinding> {
        DragActionId::ALL
            .into_iter()
            .map(|action| self.drag_action(action))
            .collect()
    }

    /// The drag actions that answer `query`, in [`DragActionId::ALL`] order: those
    /// whose name, title, category or key spelling holds every term. An empty
    /// query answers every action.
    #[must_use]
    pub fn find_drag_actions(&self, query: &str) -> Vec<DragBinding> {
        self.drag_actions()
            .into_iter()
            .filter(|row| row.matches_text(query))
            .collect()
    }

    /// What binding `key` to `action` would do.
    #[must_use]
    pub fn propose_drag(&self, action: DragActionId, key: DragKey) -> DragProposal {
        let key = if key.is_valid() { key } else { DragKey::NONE };
        let drags = self.keymap.drag_keymap();
        if !key.is_valid() {
            return if drags.key(action) == DragKey::NONE {
                DragProposal::Unchanged
            } else {
                DragProposal::Free
            };
        }
        let others: Vec<DragActionId> = DragActionId::ALL
            .into_iter()
            .filter(|other| *other != action && drags.key(*other) == key)
            .collect();
        if !others.is_empty() {
            DragProposal::Taken(others)
        } else if drags.key(action) == key {
            DragProposal::Unchanged
        } else {
            DragProposal::Free
        }
    }

    /// Sets `action`'s drag key to `key`. Returns whether anything changed.
    ///
    /// # Errors
    ///
    /// Refuses a non-empty key held by other drag actions unless `resolution`
    /// reassigns it, leaving the editor unchanged.
    pub fn bind_drag(
        &mut self,
        action: DragActionId,
        key: DragKey,
        resolution: Resolution,
    ) -> Result<bool, EditError> {
        let key = if key.is_valid() { key } else { DragKey::NONE };
        let holders = match self.propose_drag(action, key) {
            DragProposal::Unchanged => return Ok(false),
            DragProposal::Free => Vec::new(),
            DragProposal::Taken(holders) if resolution == Resolution::Reassign => holders,
            DragProposal::Taken(holders) => return Err(EditError::DragTaken { key, holders }),
        };
        let mut changed = self.overrides.clone();
        for holder in holders {
            changed.unbind_drag(holder);
        }
        changed.set_drag(action, key);
        Ok(self.replace(&changed)?)
    }

    /// Unbinds `action` (`DragKey::NONE`). Returns whether it had a key.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn clear_drag(&mut self, action: DragActionId) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        changed.unbind_drag(action);
        self.replace(&changed)
    }

    /// Returns `action` to NeeView's default drag key. Returns whether it had
    /// changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_drag(&mut self, action: DragActionId) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        changed.reset_drag(action);
        self.replace(&changed)
    }

    /// Returns every drag action to NeeView's default key. Returns whether any
    /// had changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_all_drags(&mut self) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        for action in DragActionId::ALL {
            changed.reset_drag(action);
        }
        self.replace(&changed)
    }

    /// The mouse-gesture row for `slot`.
    #[must_use]
    pub fn gesture_binding(&self, slot: Slot) -> GestureBinding {
        let gestures = self.keymap.gestures_for(slot).to_vec();
        let shadowed = gestures
            .iter()
            .filter_map(|gesture| {
                let runner = self.keymap.gesture(gesture)?.slot;
                (runner != slot).then_some((*gesture, runner))
            })
            .collect();
        let (upstream, bindable) = slot_meta(slot);
        GestureBinding {
            slot,
            upstream,
            gestures,
            defaults: self.keymap.default_gestures(slot).to_vec(),
            modified: self.overrides.get_gestures(slot).is_some(),
            shadowed,
            bindable,
        }
    }

    /// Every slot's mouse gestures, in roster order.
    #[must_use]
    pub fn gesture_bindings(&self) -> Vec<GestureBinding> {
        self.keymap
            .slots()
            .map(|slot| self.gesture_binding(slot))
            .collect()
    }

    /// The mouse-gesture rows that answer `query`, in roster order: those whose
    /// title, command ID, upstream names or gesture letters hold every term.
    /// An empty query answers every row.
    #[must_use]
    pub fn find_gestures(&self, query: &str) -> Vec<GestureBinding> {
        self.gesture_bindings()
            .into_iter()
            .filter(|row| row.matches_text(query))
            .collect()
    }

    /// The mouse gestures `slot` currently lists.
    #[must_use]
    pub fn gestures_for(&self, slot: Slot) -> &[Gesture] {
        self.keymap.gestures_for(slot)
    }

    /// What binding `gesture` to `slot` would do.
    ///
    /// # Errors
    ///
    /// Refuses a gesture the reader cannot draw.
    pub fn propose_gesture(&self, slot: Slot, gesture: Gesture) -> Result<Proposal, GestureError> {
        gesture.bindable()?;
        let others: Vec<Slot> = self
            .keymap
            .gesture_holders(gesture)
            .filter(|holder| *holder != slot)
            .collect();
        if !others.is_empty() {
            Ok(Proposal::Taken(others))
        } else if self.keymap.gestures_for(slot).contains(&gesture) {
            Ok(Proposal::Unchanged)
        } else {
            Ok(Proposal::Free)
        }
    }

    /// Adds `gesture` to what `slot` runs. Returns whether anything changed.
    ///
    /// # Errors
    ///
    /// Refuses an undrawable gesture, or a gesture other slots list unless
    /// `resolution` reassigns it, and leaves the editor unchanged.
    pub fn bind_gesture(
        &mut self,
        slot: Slot,
        gesture: Gesture,
        resolution: Resolution,
    ) -> Result<bool, EditError> {
        let proposal = self.propose_gesture(slot, gesture).map_err(|source| {
            EditError::Keymap(KeymapError::Gesture {
                command: slot.command,
                gesture,
                source,
            })
        })?;
        let holders = match proposal {
            Proposal::Unchanged => return Ok(false),
            Proposal::Free => Vec::new(),
            Proposal::Taken(holders) if resolution == Resolution::Reassign => holders,
            Proposal::Taken(holders) => return Err(EditError::GestureTaken { gesture, holders }),
        };
        let mut changed = self.overrides.clone();
        for holder in holders {
            changed.set_gestures(holder, self.without_gesture(holder, gesture));
        }
        if !self.keymap.gestures_for(slot).contains(&gesture) {
            let mut gestures = self.keymap.gestures_for(slot).to_vec();
            gestures.push(gesture);
            changed.set_gestures(slot, gestures);
        }
        Ok(self.replace(&changed)?)
    }

    /// Removes `gesture` from what `slot` runs. Returns whether it was there.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn unbind_gesture(&mut self, slot: Slot, gesture: Gesture) -> Result<bool, KeymapError> {
        if !self.keymap.gestures_for(slot).contains(&gesture) {
            return Ok(false);
        }
        let mut changed = self.overrides.clone();
        changed.set_gestures(slot, self.without_gesture(slot, gesture));
        self.replace(&changed)
    }

    /// Returns `slot` to the preset's mouse gestures. Returns whether it had
    /// changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_gestures(&mut self, slot: Slot) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        changed.reset_gestures(slot);
        self.replace(&changed)
    }

    /// Returns every slot's mouse gestures to the preset. Returns whether any
    /// had changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_all_gestures(&mut self) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        let slots: Vec<Slot> = changed.gesture_overrides().map(|(slot, _)| slot).collect();
        for slot in slots {
            changed.reset_gestures(slot);
        }
        self.replace(&changed)
    }

    /// The tap-zone row for `slot`.
    #[must_use]
    pub fn tap_binding(&self, slot: Slot) -> TapBinding {
        let zones = self.keymap.taps_for(slot).to_vec();
        let shadowed = zones
            .iter()
            .filter_map(|zone| {
                let runner = self.keymap.tap(*zone)?.slot;
                (runner != slot).then_some((*zone, runner))
            })
            .collect();
        let (upstream, bindable) = slot_meta(slot);
        TapBinding {
            slot,
            upstream,
            zones,
            defaults: self.keymap.default_taps(slot).to_vec(),
            modified: self.overrides.get_taps(slot).is_some(),
            shadowed,
            bindable,
        }
    }

    /// Every slot's tap zones, in roster order.
    #[must_use]
    pub fn tap_bindings(&self) -> Vec<TapBinding> {
        self.keymap
            .slots()
            .map(|slot| self.tap_binding(slot))
            .collect()
    }

    /// The tap-zone rows that answer `query`, in roster order: those whose title,
    /// command ID, upstream names or bound zone names hold every term. An empty
    /// query answers every row.
    #[must_use]
    pub fn find_taps(&self, query: &str) -> Vec<TapBinding> {
        self.tap_bindings()
            .into_iter()
            .filter(|row| row.matches_text(query))
            .collect()
    }

    /// The tap zones `slot` currently lists.
    #[must_use]
    pub fn taps_for(&self, slot: Slot) -> &[TapZone] {
        self.keymap.taps_for(slot)
    }

    /// What binding `zone` to `slot` would do.
    #[must_use]
    pub fn propose_tap(&self, slot: Slot, zone: TapZone) -> Proposal {
        let others: Vec<Slot> = self
            .keymap
            .tap_holders(zone)
            .filter(|holder| *holder != slot)
            .collect();
        if !others.is_empty() {
            Proposal::Taken(others)
        } else if self.keymap.taps_for(slot).contains(&zone) {
            Proposal::Unchanged
        } else {
            Proposal::Free
        }
    }

    /// Adds `zone` to what `slot` runs. Returns whether anything changed.
    ///
    /// # Errors
    ///
    /// Refuses a tap zone other slots list unless `resolution` reassigns it,
    /// and leaves the editor unchanged.
    pub fn bind_tap(
        &mut self,
        slot: Slot,
        zone: TapZone,
        resolution: Resolution,
    ) -> Result<bool, EditError> {
        let holders = match self.propose_tap(slot, zone) {
            Proposal::Unchanged => return Ok(false),
            Proposal::Free => Vec::new(),
            Proposal::Taken(holders) if resolution == Resolution::Reassign => holders,
            Proposal::Taken(holders) => return Err(EditError::TapTaken { zone, holders }),
        };
        let mut changed = self.overrides.clone();
        for holder in holders {
            changed.set_taps(holder, self.without_tap(holder, zone));
        }
        if !self.keymap.taps_for(slot).contains(&zone) {
            let mut zones = self.keymap.taps_for(slot).to_vec();
            zones.push(zone);
            changed.set_taps(slot, zones);
        }
        Ok(self.replace(&changed)?)
    }

    /// Removes `zone` from what `slot` runs. Returns whether it was there.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn unbind_tap(&mut self, slot: Slot, zone: TapZone) -> Result<bool, KeymapError> {
        if !self.keymap.taps_for(slot).contains(&zone) {
            return Ok(false);
        }
        let mut changed = self.overrides.clone();
        changed.set_taps(slot, self.without_tap(slot, zone));
        self.replace(&changed)
    }

    /// Returns `slot` to the preset's tap zones. Returns whether it had changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_taps(&mut self, slot: Slot) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        changed.reset_taps(slot);
        self.replace(&changed)
    }

    /// Returns every slot's tap zones to the preset. Returns whether any had
    /// changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_all_taps(&mut self) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        let slots: Vec<Slot> = changed.tap_overrides().map(|(slot, _)| slot).collect();
        for slot in slots {
            changed.reset_taps(slot);
        }
        self.replace(&changed)
    }

    /// The effective tap-zone grid.
    #[must_use]
    pub const fn tap_grid(&self) -> &TapZoneGrid {
        self.keymap.tap_grid()
    }

    /// Replaces the tap-zone grid. Returns whether it changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn set_tap_grid(&mut self, grid: TapZoneGrid) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        changed.set_tap_grid(grid);
        self.replace(&changed)
    }

    /// Returns the tap-zone grid to [`TapZoneGrid::neeview`]. Returns whether
    /// it had changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_tap_grid(&mut self) -> Result<bool, KeymapError> {
        let mut changed = self.overrides.clone();
        changed.reset_tap_grid();
        self.replace(&changed)
    }

    fn without_gesture(&self, slot: Slot, removed: Gesture) -> Vec<Gesture> {
        self.keymap
            .gestures_for(slot)
            .iter()
            .filter(|gesture| **gesture != removed)
            .copied()
            .collect()
    }

    fn without_tap(&self, slot: Slot, removed: TapZone) -> Vec<TapZone> {
        self.keymap
            .taps_for(slot)
            .iter()
            .filter(|zone| **zone != removed)
            .copied()
            .collect()
    }

    fn lists(&self, slot: Slot, trigger: Trigger) -> bool {
        self.keymap
            .assignments(slot)
            .iter()
            .any(|assignment| assignment.trigger == trigger)
    }

    fn without(&self, slot: Slot, trigger: Trigger) -> Vec<Assignment> {
        self.keymap
            .assignments(slot)
            .iter()
            .filter(|assignment| assignment.trigger != trigger)
            .copied()
            .collect()
    }

    /// Takes `changed`, pruned, if its keymap builds.
    fn replace(&mut self, changed: &Overrides) -> Result<bool, KeymapError> {
        let changed = changed.pruned_keeping(&self.keymap, |slot| self.is_kept(slot));
        if changed == self.overrides {
            return Ok(false);
        }
        self.keymap = Keymap::new(changed.base, &changed)?;
        self.overrides = changed;
        Ok(true)
    }
}

/// The slot of a command with one upstream name, or the first of several.
pub const fn first_slot(command: CommandId) -> Slot {
    Slot {
        command,
        variant: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_command::{InputScheme, PageReadOrder};

    fn trigger(text: &str) -> Trigger {
        text.parse().unwrap()
    }

    fn editor() -> ShortcutEditor {
        ShortcutEditor::new(&Overrides::new(Preset::default())).unwrap()
    }

    #[test]
    fn binding_a_held_trigger_needs_an_explicit_reassignment() {
        let mut editor = editor();
        let rotate = first_slot(CommandId::RotateRight);
        let refit = first_slot(CommandId::RefitView);
        assert_eq!(
            editor.propose(rotate, trigger("R")),
            Proposal::Taken(vec![refit])
        );
        let error = editor
            .bind(rotate, trigger("R"), Resolution::Refuse)
            .unwrap_err();
        assert_eq!(
            error,
            EditError::Taken {
                trigger: trigger("R"),
                holders: vec![refit],
            }
        );
        assert!(error.to_string().contains("view.refit"), "{error}");
        assert!(editor.overrides().is_empty());

        assert!(
            editor
                .bind(rotate, trigger("R"), Resolution::Reassign)
                .unwrap()
        );
        assert_eq!(editor.shortcut(refit).triggers, []);
        assert!(editor.shortcut(refit).modified);
        assert_eq!(editor.propose(rotate, trigger("R")), Proposal::Unchanged);
        assert!(
            !editor
                .bind(rotate, trigger("R"), Resolution::Refuse)
                .unwrap()
        );
        assert!(editor.reset_all().unwrap());
        assert!(!editor.reset_all().unwrap());
    }

    #[test]
    fn a_default_that_comes_back_leaves_no_override() {
        let mut editor = editor();
        let first = first_slot(CommandId::FirstPage);
        // Home is Leafturn's and never reverses; Ctrl+Right is upstream's.
        assert!(editor.unbind(first, trigger("Home")).unwrap());
        assert!(!editor.unbind(first, trigger("Home")).unwrap());
        assert_eq!(editor.shortcut(first).triggers, [trigger("Ctrl+Right")]);
        assert!(
            editor
                .bind(first, trigger("Home"), Resolution::Refuse)
                .unwrap()
        );
        assert!(editor.overrides().is_empty(), "{:?}", editor.overrides());
        assert!(!editor.reset(first).unwrap());
    }

    #[test]
    fn rows_name_the_slot_and_report_a_shadowed_default() {
        let mut overrides = Overrides::new(Preset::default());
        let pan_up = Slot {
            command: CommandId::PanView,
            variant: 0,
        };
        overrides.set(
            pan_up,
            vec![Assignment {
                trigger: trigger("R"),
                argument: None,
            }],
        );
        let editor = ShortcutEditor::new(&overrides).unwrap();
        let row = editor.shortcut(pan_up);
        assert_eq!(row.upstream, Some("ViewScrollUp"));
        assert!(row.title().ends_with("(ViewScrollUp)"), "{}", row.title());
        let refit = editor.shortcut(first_slot(CommandId::RefitView));
        assert_eq!(refit.upstream, None);
        assert_eq!(refit.title(), CommandId::RefitView.spec().title);
        assert_eq!(refit.shadowed, [(trigger("R"), pan_up)]);
        assert!(!refit.modified);
        // Both rows answer the key, the one that runs it first.
        let found: Vec<Slot> = editor.find("r").iter().map(|row| row.slot).collect();
        assert_eq!(found[..2], [pan_up, first_slot(CommandId::RefitView)]);
        assert_eq!(editor.find("  ").len(), editor.shortcuts().len());
        assert!(refit.bindable);
        // An upstream name finds its own slot, not the command's others.
        let down = Slot {
            command: CommandId::PanView,
            variant: 1,
        };
        assert_eq!(editor.shortcut(down).upstream, Some("ViewScrollDown"));
        let found: Vec<Slot> = editor
            .find("viewscrolldown")
            .iter()
            .map(|row| row.slot)
            .collect();
        assert_eq!(found, [down]);
    }

    #[test]
    fn a_command_that_needs_a_parameter_cannot_take_a_new_trigger() {
        let mut editor = editor();
        let jump = first_slot(CommandId::JumpPage);
        assert!(!editor.shortcut(jump).bindable);
        assert!(matches!(
            editor.bind(jump, trigger("J"), Resolution::Refuse),
            Err(EditError::Keymap(KeymapError::Argument { .. }))
        ));
        assert!(editor.overrides().is_empty());
    }

    #[test]
    fn drag_actions_detect_conflicts_reassign_and_reset_sparsely() {
        let mut editor = editor();
        assert_eq!(editor.drag_actions().len(), DragActionId::ALL.len());
        assert!(
            editor
                .drag_actions()
                .iter()
                .all(|row| !row.changed && row.conflicts.is_empty())
        );

        let shift_left: DragKey = "Shift+LeftButton".parse().unwrap();
        assert_eq!(
            editor.propose_drag(DragActionId::MarqueeZoom, shift_left),
            DragProposal::Taken(vec![DragActionId::Angle])
        );
        let error = editor
            .bind_drag(DragActionId::MarqueeZoom, shift_left, Resolution::Refuse)
            .unwrap_err();
        assert_eq!(
            error,
            EditError::DragTaken {
                key: shift_left,
                holders: vec![DragActionId::Angle],
            }
        );
        assert!(error.to_string().contains("Angle"));
        assert!(editor.overrides().is_empty());

        assert!(
            editor
                .bind_drag(DragActionId::MarqueeZoom, shift_left, Resolution::Reassign)
                .unwrap()
        );
        assert_eq!(editor.drag_action(DragActionId::Angle).key, DragKey::NONE);
        assert!(editor.drag_action(DragActionId::Angle).changed);
        assert_eq!(
            editor.drag_action(DragActionId::MarqueeZoom).key,
            shift_left
        );
        assert!(editor.drag_action(DragActionId::MarqueeZoom).changed);
        assert_eq!(
            editor.propose_drag(DragActionId::MarqueeZoom, shift_left),
            DragProposal::Unchanged
        );
        assert!(
            !editor
                .bind_drag(DragActionId::MarqueeZoom, shift_left, Resolution::Refuse)
                .unwrap()
        );

        assert!(editor.clear_drag(DragActionId::MarqueeZoom).unwrap());
        assert!(!editor.clear_drag(DragActionId::MarqueeZoom).unwrap());
        assert_eq!(
            editor.overrides().get_drag(DragActionId::MarqueeZoom),
            None,
            "clearing an action whose default is NONE prunes it"
        );
        assert!(editor.reset_drag(DragActionId::Angle).unwrap());
        assert!(!editor.reset_drag(DragActionId::Angle).unwrap());
        assert!(editor.overrides().is_empty());

        let middle: DragKey = "MiddleButton".parse().unwrap();
        assert_eq!(
            editor.propose_drag(DragActionId::Scale, middle),
            DragProposal::Free
        );
        assert!(
            editor
                .bind_drag(DragActionId::Scale, middle, Resolution::Refuse)
                .unwrap()
        );
        assert!(editor.reset_all_drags().unwrap());
        assert!(!editor.reset_all_drags().unwrap());
        assert!(editor.overrides().is_empty());
    }

    #[test]
    fn gestures_tap_zones_and_tap_grid_edit_sparsely_and_reset_all_clears_every_domain() {
        let mut editor = editor();
        let rotate = first_slot(CommandId::RotateRight);
        let reload = first_slot(CommandId::ReloadBook);
        let first = first_slot(CommandId::FirstPage);
        let next = first_slot(CommandId::NextPage);
        let jump = first_slot(CommandId::JumpPage);

        let ud: Gesture = "UD".parse().unwrap();
        let du: Gesture = "DU".parse().unwrap();
        assert_eq!(
            editor.propose_gesture(rotate, ud),
            Ok(Proposal::Taken(vec![reload]))
        );
        assert_eq!(
            editor.bind_gesture(rotate, ud, Resolution::Refuse),
            Err(EditError::GestureTaken {
                gesture: ud,
                holders: vec![reload],
            })
        );
        assert!(
            editor
                .bind_gesture(rotate, ud, Resolution::Reassign)
                .unwrap()
        );
        assert!(editor.gesture_binding(reload).gestures.is_empty());
        assert!(editor.gesture_binding(reload).modified);
        assert_eq!(editor.gestures_for(rotate), [ud]);
        assert!(!editor.bind_gesture(rotate, ud, Resolution::Refuse).unwrap());
        assert!(editor.bind_gesture(rotate, du, Resolution::Refuse).unwrap());
        assert!(editor.unbind_gesture(rotate, du).unwrap());
        assert!(!editor.unbind_gesture(rotate, du).unwrap());
        assert!(matches!(
            editor.bind_gesture(jump, du, Resolution::Refuse),
            Err(EditError::Keymap(KeymapError::Argument { .. }))
        ));
        assert!(editor.reset_gestures(rotate).unwrap());
        assert!(editor.reset_all_gestures().unwrap());
        assert!(!editor.reset_all_gestures().unwrap());

        // Tap zones: conflict detection, reassignment, removal and reset.
        assert_eq!(
            editor.propose_tap(first, TapZone::L1),
            Proposal::Taken(vec![next])
        );
        assert_eq!(
            editor.bind_tap(first, TapZone::L1, Resolution::Refuse),
            Err(EditError::TapTaken {
                zone: TapZone::L1,
                holders: vec![next],
            })
        );
        assert!(
            editor
                .bind_tap(first, TapZone::L1, Resolution::Reassign)
                .unwrap()
        );
        assert_eq!(editor.taps_for(next), [TapZone::L2]);
        assert_eq!(editor.taps_for(first), [TapZone::L1]);
        assert_eq!(editor.propose_tap(first, TapZone::Center), Proposal::Free);
        assert!(
            editor
                .bind_tap(first, TapZone::Center, Resolution::Refuse)
                .unwrap()
        );
        assert!(editor.unbind_tap(first, TapZone::Center).unwrap());
        assert!(!editor.unbind_tap(first, TapZone::Center).unwrap());
        assert!(matches!(
            editor.bind_tap(jump, TapZone::Center, Resolution::Refuse),
            Err(EditError::Keymap(KeymapError::Argument { .. }))
        ));

        // Tap grid: changing, no-op repeat, and reset_all across all 5 domains.
        let grid = TapZoneGrid::new(0.3, 0.5, None, true).unwrap();
        assert_eq!(editor.tap_grid(), &TapZoneGrid::neeview());
        assert!(editor.set_tap_grid(grid).unwrap());
        assert!(!editor.set_tap_grid(grid).unwrap());
        assert_eq!(editor.tap_grid(), &grid);
        assert!(editor.reset_tap_grid().unwrap());
        assert!(!editor.reset_tap_grid().unwrap());
        assert_eq!(editor.tap_grid(), &TapZoneGrid::neeview());

        // Populate every domain and verify `reset_all` clears all of them.
        editor
            .bind(rotate, trigger("Shift+Q"), Resolution::Refuse)
            .unwrap();
        editor
            .bind_drag(
                DragActionId::Scale,
                "MiddleButton".parse().unwrap(),
                Resolution::Refuse,
            )
            .unwrap();
        editor.bind_gesture(rotate, du, Resolution::Refuse).unwrap();
        editor.set_tap_grid(grid).unwrap();
        assert!(!editor.overrides().is_empty());
        assert!(editor.has_changes());
        assert!(editor.has_shortcut_changes());
        assert!(editor.reset_all().unwrap());
        assert!(editor.overrides().is_empty());
        assert!(!editor.has_changes());
        assert!(!editor.has_shortcut_changes());
        assert_eq!(editor.tap_grid(), &TapZoneGrid::neeview());
        assert_eq!(editor.drag_action(DragActionId::Scale).key, DragKey::NONE);
        assert!(editor.gestures_for(rotate).is_empty());
        assert!(editor.taps_for(first).is_empty());
    }

    fn preset(scheme: InputScheme, order: PageReadOrder) -> Preset {
        Preset { scheme, order }
    }

    #[test]
    fn switching_preset_swaps_untouched_keys_and_keeps_the_users_changes() {
        let mut editor = editor();
        let next = first_slot(CommandId::NextPage);
        let rotate = first_slot(CommandId::RotateRight);
        let vim = preset(InputScheme::Vim, PageReadOrder::LeftToRight);
        let pan_down = Slot {
            command: CommandId::PanView,
            variant: 1,
        };
        assert_eq!(editor.preset(), Preset::default());
        assert!(!editor.set_preset(Preset::default()).unwrap());

        editor
            .bind(rotate, trigger("Shift+Q"), Resolution::Refuse)
            .unwrap();
        assert!(editor.set_preset(vim).unwrap());
        assert_eq!(editor.preset(), vim);
        assert_eq!(editor.overrides().base, vim);
        // The user's key stays; the preset's keys follow the new preset.
        assert!(
            editor
                .shortcut(rotate)
                .triggers
                .contains(&trigger("Shift+Q"))
        );
        assert!(editor.shortcut(rotate).modified);
        assert_eq!(
            editor.keymap().lookup(&trigger("J")).unwrap().slot,
            pan_down
        );
        assert!(!editor.shortcut(next).modified);
        assert_eq!(
            editor.shortcut(next).triggers,
            editor.shortcut(next).defaults
        );
        assert!(editor.shortcut(next).triggers.contains(&trigger("Space")));
        assert!(!editor.set_preset(vim).unwrap());
        // Going back brings the old defaults back and keeps the change.
        assert!(editor.set_preset(Preset::default()).unwrap());
        assert!(
            editor
                .shortcut(rotate)
                .triggers
                .contains(&trigger("Shift+Q"))
        );
        assert!(editor.keymap().lookup(&trigger("J")).is_none());
        assert_eq!(
            editor.keymap().lookup(&trigger("LeftClick")).unwrap().slot,
            next
        );
    }

    #[test]
    fn a_change_that_the_new_preset_already_makes_is_dropped() {
        let mut editor = editor();
        let zoom = first_slot(CommandId::ZoomIn);
        editor
            .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
            .unwrap();
        assert!(editor.has_shortcut_changes());
        let modern = preset(InputScheme::Modern, PageReadOrder::RightToLeft);
        // Modern adds Ctrl+WheelUp to zooming in, beside every key Type A
        // gives it. The user's list is Type A's with it, which is now the
        // default.
        assert!(editor.set_preset(modern).unwrap());
        assert!(!editor.has_shortcut_changes(), "{:?}", editor.overrides());
        assert!(!editor.shortcut(zoom).modified);
    }

    #[test]
    fn a_change_wins_over_the_new_presets_key_and_reports_it_shadowed() {
        let mut editor = editor();
        let rotate = first_slot(CommandId::RotateRight);
        editor
            .bind(rotate, trigger("Space"), Resolution::Refuse)
            .unwrap();
        let modern = preset(InputScheme::Modern, PageReadOrder::RightToLeft);
        assert!(editor.set_preset(modern).unwrap());
        let next = first_slot(CommandId::NextPage);
        assert_eq!(
            editor.keymap().lookup(&trigger("Space")).unwrap().slot,
            rotate
        );
        assert_eq!(editor.shortcut(next).shadowed, [(trigger("Space"), rotate)]);
    }

    #[test]
    fn every_preset_switch_leaves_a_keymap_without_conflicts() {
        let mut editor = editor();
        for to in Preset::ALL.into_iter().chain(Preset::ALL.into_iter().rev()) {
            editor.set_preset(to).unwrap();
            assert_eq!(editor.preset(), to);
            assert!(editor.overrides().is_empty(), "{to:?}");
            assert!(editor.keymap().conflicts().is_empty(), "{to:?}");
            let fresh = Keymap::preset(to).unwrap();
            for slot in fresh.slots() {
                assert_eq!(
                    editor.keymap().assignments(slot),
                    fresh.assignments(slot),
                    "{to:?} {slot:?}"
                );
            }
        }
    }

    #[test]
    fn switching_preset_keeps_gestures_taps_drags_and_the_grid() {
        let mut editor = editor();
        let first = first_slot(CommandId::FirstPage);
        let rotate = first_slot(CommandId::RotateRight);
        let grid = TapZoneGrid::new(0.35, 0.5, None, true).unwrap();
        editor
            .bind_gesture(rotate, "UC".parse().unwrap(), Resolution::Refuse)
            .unwrap();
        editor
            .bind_tap(first, TapZone::Center, Resolution::Refuse)
            .unwrap();
        editor
            .bind_drag(
                DragActionId::Scale,
                "MiddleButton".parse().unwrap(),
                Resolution::Refuse,
            )
            .unwrap();
        editor.set_tap_grid(grid).unwrap();
        let mpv = preset(InputScheme::Mpv, PageReadOrder::LeftToRight);
        assert!(editor.set_preset(mpv).unwrap());
        assert!(editor.has_gesture_changes() && editor.has_tap_changes());
        assert!(editor.has_drag_changes());
        assert_eq!(editor.overrides().tap_grid(), Some(grid));
        assert!(!editor.has_shortcut_changes());
    }

    /// What the editor holds must be what `keymap.toml` can say, and say back.
    fn assert_saves(editor: &ShortcutEditor, label: &str) {
        let text = keymap_file::encode(editor.overrides())
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let loaded = keymap_file::decode(&text).unwrap();
        assert_eq!(&loaded, editor.overrides(), "{label}: {text}");
        let reloaded = ShortcutEditor::new(&loaded).unwrap();
        for slot in editor.keymap().slots() {
            assert_eq!(
                reloaded.keymap().assignments(slot),
                editor.keymap().assignments(slot),
                "{label}: {slot:?}"
            );
        }
    }

    #[test]
    fn a_preset_switch_never_leaves_changes_the_file_cannot_hold() {
        let next = first_slot(CommandId::NextPage);
        let modern = preset(InputScheme::Modern, PageReadOrder::RightToLeft);
        let type_a = Preset::default();

        // Modern's Space never reverses. Type A has no Space, and a file
        // can only say that Space on this slot reverses.
        let mut editor = ShortcutEditor::new(&Overrides::new(modern)).unwrap();
        editor
            .bind(next, trigger("Shift+K"), Resolution::Refuse)
            .unwrap();
        assert!(editor.set_preset(type_a).unwrap());
        assert_saves(&editor, "Modern to Type A");
        let space = editor
            .keymap()
            .assignments(next)
            .iter()
            .find(|assignment| assignment.trigger == trigger("Space"))
            .copied()
            .unwrap();
        assert_eq!(space.argument, None);

        // And the other way: the user's Space under Type A reverses, which
        // is not what Modern's Space does.
        let mut editor = ShortcutEditor::new(&Overrides::new(type_a)).unwrap();
        editor
            .bind(next, trigger("Space"), Resolution::Refuse)
            .unwrap();
        editor
            .bind(next, trigger("Shift+K"), Resolution::Refuse)
            .unwrap();
        assert!(editor.set_preset(modern).unwrap());
        assert_saves(&editor, "Type A to Modern");
        assert!(editor.shortcut(next).modified);
        let space = editor
            .keymap()
            .assignments(next)
            .iter()
            .find(|assignment| assignment.trigger == trigger("Space"))
            .copied()
            .unwrap();
        assert_eq!(
            space.argument,
            Some(lt_command::Argument::Reversible(false))
        );

        // Every pair of presets, with a change on a reversible slot.
        for from in Preset::ALL {
            for to in Preset::ALL {
                let mut editor = ShortcutEditor::new(&Overrides::new(from)).unwrap();
                editor
                    .bind(next, trigger("Ctrl+Shift+K"), Resolution::Refuse)
                    .unwrap();
                editor.set_preset(to).unwrap();
                assert_saves(&editor, &format!("{from:?} to {to:?}"));
            }
        }
    }

    /// A pack that gives `ZoomIn` a key of its own.
    fn zoom_pack() -> Overrides {
        let mut pack = Overrides::new(Preset::default());
        pack.set(
            first_slot(CommandId::ZoomIn),
            vec![Assignment {
                trigger: trigger("F9"),
                argument: None,
            }],
        );
        pack
    }

    #[test]
    fn a_change_a_pack_shadows_stays_through_a_switch_the_file_and_edits() {
        let zoom = first_slot(CommandId::ZoomIn);
        let rotate = first_slot(CommandId::RotateRight);
        let modern = preset(InputScheme::Modern, PageReadOrder::RightToLeft);
        let mut editor = editor();
        editor
            .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
            .unwrap();
        assert!(
            editor
                .set_preset_preserving(modern, Some(&zoom_pack()))
                .unwrap()
        );
        // The slot now equals Modern's, and stays as the user's entry.
        assert!(editor.shortcut(zoom).modified);
        assert!(editor.has_shortcut_changes());
        assert_saves(&editor, "kept");
        let text = keymap_file::encode(editor.overrides()).unwrap();
        assert!(text.contains("view.zoom.in"), "{text}");
        // A file with the entry loads with it.
        let mut reloaded = ShortcutEditor::new(&keymap_file::decode(&text).unwrap()).unwrap();
        assert!(reloaded.shortcut(zoom).modified);
        // Other edits leave it.
        reloaded
            .bind(rotate, trigger("Shift+Q"), Resolution::Refuse)
            .unwrap();
        assert!(reloaded.shortcut(zoom).modified);
        assert!(reloaded.reset(rotate).unwrap());
        assert!(reloaded.shortcut(zoom).modified);
        // Reset removes it, and the pack takes the slot back.
        assert!(reloaded.reset(zoom).unwrap());
        assert!(!reloaded.has_shortcut_changes());
        assert!(
            !keymap_file::encode(reloaded.overrides())
                .unwrap()
                .contains("view.zoom.in")
        );
        // So does Reset all.
        assert!(editor.reset_all().unwrap());
        assert!(!editor.has_shortcut_changes());
    }

    #[test]
    fn a_change_a_pack_would_take_through_another_slot_stays() {
        let zoom = first_slot(CommandId::ZoomIn);
        let flip = first_slot(CommandId::FlipHorizontal);
        let modern = preset(InputScheme::Modern, PageReadOrder::RightToLeft);
        // The pack gives Ctrl+WheelUp to another command, not to zooming in.
        let mut pack = Overrides::new(Preset::default());
        pack.set(
            flip,
            vec![Assignment {
                trigger: trigger("Ctrl+WheelUp"),
                argument: None,
            }],
        );
        let mut editor = editor();
        editor
            .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
            .unwrap();
        editor.set_preset_preserving(modern, Some(&pack)).unwrap();
        assert!(editor.shortcut(zoom).modified, "{:?}", editor.overrides());
        assert_saves(&editor, "through another slot");
    }

    #[test]
    fn a_change_the_packs_reading_order_would_move_stays() {
        let next = first_slot(CommandId::NextPage);
        let right_to_left = preset(InputScheme::TypeA, PageReadOrder::RightToLeft);
        let pack = Overrides::new(preset(InputScheme::TypeA, PageReadOrder::LeftToRight));
        // The user lists Type A's right-to-left keys for the next page, under
        // Modern, where they are a change.
        let mut user = Overrides::new(preset(InputScheme::Modern, PageReadOrder::RightToLeft));
        user.set(
            next,
            Keymap::preset(right_to_left)
                .unwrap()
                .default_assignments(next)
                .to_vec(),
        );
        for (pack, kept) in [(Some(&pack), true), (None, false)] {
            let mut editor = ShortcutEditor::new(&user).unwrap();
            assert!(editor.shortcut(next).modified);
            editor.set_preset_preserving(right_to_left, pack).unwrap();
            assert_eq!(editor.shortcut(next).modified, kept);
        }
    }

    #[test]
    fn without_a_shadowing_pack_a_redundant_change_still_goes() {
        let zoom = first_slot(CommandId::ZoomIn);
        let modern = preset(InputScheme::Modern, PageReadOrder::RightToLeft);
        let silent = Overrides::new(Preset::default());
        for pack in [None, Some(&silent)] {
            let mut editor = editor();
            editor
                .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
                .unwrap();
            editor.set_preset_preserving(modern, pack).unwrap();
            assert!(!editor.has_shortcut_changes());
        }
        // A pack that sets the slot to the same keys shadows nothing.
        let mut same = Overrides::new(Preset::default());
        let mut editor = editor();
        editor
            .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
            .unwrap();
        same.set(zoom, editor.keymap().assignments(zoom).to_vec());
        editor.set_preset_preserving(modern, Some(&same)).unwrap();
        assert!(!editor.has_shortcut_changes());
    }

    #[test]
    fn rebasing_gives_each_trigger_the_new_presets_parameter() {
        let next = first_slot(CommandId::NextPage);
        let mut overrides = Overrides::new(Preset::default());
        overrides.set(
            next,
            vec![Assignment {
                trigger: trigger("Space"),
                argument: Some(lt_command::Argument::Reversible(false)),
            }],
        );
        let moved = overrides.rebased(preset(InputScheme::TypeB, PageReadOrder::LeftToRight));
        assert_eq!(moved.get(next).unwrap()[0].argument, None);
    }

    #[test]
    fn reset_all_shortcuts_preserves_drags_gestures_taps_and_tap_grid() {
        let mut editor = editor();
        let rotate = first_slot(CommandId::RotateRight);
        let first = first_slot(CommandId::FirstPage);
        let middle: DragKey = "MiddleButton".parse().unwrap();
        let ul: Gesture = "UL".parse().unwrap();
        let uc: Gesture = "UC".parse().unwrap();
        let rlc: Gesture = "RLC".parse().unwrap();
        let grid = TapZoneGrid::new(0.35, 0.5, None, true).unwrap();

        editor
            .bind_drag(DragActionId::Scale, middle, Resolution::Refuse)
            .unwrap();
        editor.bind_gesture(rotate, uc, Resolution::Refuse).unwrap();
        editor
            .bind_gesture(rotate, rlc, Resolution::Refuse)
            .unwrap();
        assert!(
            editor
                .bind_gesture(rotate, ul, Resolution::Reassign)
                .unwrap()
        );
        editor
            .bind_tap(first, TapZone::Center, Resolution::Refuse)
            .unwrap();
        editor.set_tap_grid(grid).unwrap();

        assert!(editor.has_changes());
        assert!(!editor.has_shortcut_changes());
        assert!(!editor.reset_all_shortcuts().unwrap());

        editor
            .bind(rotate, trigger("Shift+Q"), Resolution::Refuse)
            .unwrap();
        assert!(editor.has_shortcut_changes());
        assert!(editor.reset_all_shortcuts().unwrap());
        assert!(!editor.has_shortcut_changes());
        assert!(editor.has_changes());
        assert!(!editor.shortcut(rotate).modified);
        assert_eq!(editor.drag_action(DragActionId::Scale).key, middle);
        assert_eq!(editor.gestures_for(rotate), [uc, rlc, ul]);
        assert_eq!(editor.taps_for(first), [TapZone::Center]);
        assert_eq!(editor.tap_grid(), &grid);
    }

    #[test]
    fn change_flags_and_per_domain_resets_touch_only_their_own_section() {
        let mut editor = editor();
        let rotate = first_slot(CommandId::RotateRight);
        let first = first_slot(CommandId::FirstPage);
        assert!(!editor.has_drag_changes());
        assert!(!editor.has_gesture_changes());
        assert!(!editor.has_tap_changes());

        editor
            .bind_drag(
                DragActionId::Scale,
                "MiddleButton".parse().unwrap(),
                Resolution::Refuse,
            )
            .unwrap();
        assert!(editor.has_drag_changes());
        assert!(!editor.has_gesture_changes());
        assert!(!editor.has_tap_changes());
        assert!(!editor.has_shortcut_changes());

        editor
            .bind_gesture(rotate, "DU".parse().unwrap(), Resolution::Refuse)
            .unwrap();
        editor
            .bind_tap(first, TapZone::Center, Resolution::Refuse)
            .unwrap();
        assert!(editor.has_gesture_changes() && editor.has_tap_changes());

        assert!(editor.reset_all_gestures().unwrap());
        assert!(!editor.has_gesture_changes());
        assert!(editor.has_drag_changes() && editor.has_tap_changes());
        assert!(editor.reset_all_taps().unwrap());
        assert!(!editor.has_tap_changes());
        assert!(editor.has_drag_changes());
        assert!(editor.reset_all_drags().unwrap());
        assert!(!editor.has_changes());
    }

    #[test]
    fn find_drag_actions_matches_names_titles_categories_and_keys() {
        let mut editor = editor();
        let names = |rows: Vec<DragBinding>| -> Vec<DragActionId> {
            rows.iter().map(|row| row.action).collect()
        };
        assert_eq!(names(editor.find_drag_actions("  ")), DragActionId::ALL);
        // The action's name, in any case.
        assert_eq!(
            names(editor.find_drag_actions("scale")),
            [
                DragActionId::Scale,
                DragActionId::ScaleSlider,
                DragActionId::BaseScale,
                DragActionId::BaseScaleSlider,
                DragActionId::MoveScale,
                DragActionId::MarqueeZoom,
            ]
        );
        // Its plain-words title, and every term of the query.
        assert_eq!(
            names(editor.find_drag_actions("zoom region")),
            [DragActionId::MarqueeZoom]
        );
        // A category holds its actions, by the label the editor shows.
        assert_eq!(
            names(editor.find_drag_actions("flip")),
            [DragActionId::FlipHorizontal, DragActionId::FlipVertical]
        );
        assert_eq!(drag_title(DragActionId::Gesture), "Draw a mouse gesture");
        // A key's spelling finds the actions that hold it now.
        assert_eq!(
            names(editor.find_drag_actions("Ctrl+LeftButton")),
            [DragActionId::ScaleSlider]
        );
        assert_eq!(
            names(editor.find_drag_actions("leftbutton+rightbutton")),
            [DragActionId::WindowMove]
        );
        editor
            .bind_drag(
                DragActionId::Scale,
                "Ctrl+LeftButton".parse().unwrap(),
                Resolution::Reassign,
            )
            .unwrap();
        assert_eq!(
            names(editor.find_drag_actions("Ctrl+LeftButton")),
            [DragActionId::Scale]
        );
        assert!(editor.find_drag_actions("no such action").is_empty());
        let row = editor.drag_action(DragActionId::Scale);
        assert_eq!((row.title(), row.category()), ("Zoom", "Scale"));
    }

    #[test]
    fn find_gestures_and_find_taps_match_commands_and_their_inputs() {
        let mut editor = editor();
        let rotate = first_slot(CommandId::RotateRight);
        let reload = first_slot(CommandId::ReloadBook);
        let slots =
            |rows: Vec<GestureBinding>| -> Vec<Slot> { rows.iter().map(|row| row.slot).collect() };
        assert_eq!(editor.find_gestures("").len(), editor.shortcuts().len());
        // Command ID, title and upstream names.
        assert_eq!(slots(editor.find_gestures("view.rotate.right")), [rotate]);
        assert!(slots(editor.find_gestures("rotate right")).contains(&rotate));
        // A gesture's letters or its Gesture: spelling find its holder.
        assert!(slots(editor.find_gestures("UD")).contains(&reload));
        assert!(slots(editor.find_gestures("Gesture:UD")).contains(&reload));
        assert!(!slots(editor.find_gestures("Gesture:UD")).contains(&rotate));

        let first = first_slot(CommandId::FirstPage);
        let next = first_slot(CommandId::NextPage);
        let taps: Vec<Slot> = editor
            .find_taps("TouchL1")
            .iter()
            .map(|row| row.slot)
            .collect();
        assert_eq!(taps, [next]);
        assert!(editor.find_taps("center").is_empty());
        editor
            .bind_tap(first, TapZone::Center, Resolution::Refuse)
            .unwrap();
        let taps: Vec<Slot> = editor
            .find_taps("center")
            .iter()
            .map(|row| row.slot)
            .collect();
        assert_eq!(taps, [first]);
        assert_eq!(editor.find_taps("").len(), editor.shortcuts().len());
        let by_id: Vec<Slot> = editor
            .find_taps("page.first")
            .iter()
            .map(|row| row.slot)
            .collect();
        assert_eq!(by_id, [first]);
    }

    #[test]
    fn editor_rejects_undrawable_gestures_and_per_slot_duplicate_overrides() {
        let mut editor = editor();
        let rotate = first_slot(CommandId::RotateRight);
        for bad in ["UU", "C", "UCD"] {
            let parsed: Gesture = bad.parse().unwrap();
            assert!(editor.propose_gesture(rotate, parsed).is_err(), "{bad}");
            assert!(
                matches!(
                    editor.bind_gesture(rotate, parsed, Resolution::Reassign),
                    Err(EditError::Keymap(KeymapError::Gesture { .. }))
                ),
                "{bad}"
            );
        }
        assert!(editor.overrides().is_empty());

        let preset = Preset::default();
        let slot = first_slot(CommandId::FirstPage);
        let mut dup_trigger = Overrides::new(preset);
        let q = Assignment {
            trigger: trigger("Shift+Q"),
            argument: None,
        };
        dup_trigger.set(slot, vec![q, q]);
        assert_eq!(
            ShortcutEditor::new(&dup_trigger).unwrap_err(),
            KeymapError::DuplicateTrigger {
                slot,
                trigger: q.trigger,
            }
        );

        let mut dup_gesture = Overrides::new(preset);
        let ud: Gesture = "UD".parse().unwrap();
        dup_gesture.set_gestures(slot, vec![ud, ud]);
        assert_eq!(
            ShortcutEditor::new(&dup_gesture).unwrap_err(),
            KeymapError::DuplicateGesture { slot, gesture: ud }
        );

        let mut dup_tap = Overrides::new(preset);
        dup_tap.set_taps(slot, vec![TapZone::Center, TapZone::Center]);
        assert_eq!(
            ShortcutEditor::new(&dup_tap).unwrap_err(),
            KeymapError::DuplicateTapZone {
                slot,
                zone: TapZone::Center,
            }
        );
    }

    #[test]
    fn pending_pack_switch_keeps_existing_shortcut_overrides() {
        let mut editor = ShortcutEditor::new(&Overrides::default()).unwrap();
        let zoom = first_slot(CommandId::ZoomIn);
        editor
            .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
            .unwrap();
        let modern = Preset {
            scheme: InputScheme::Modern,
            order: PageReadOrder::RightToLeft,
        };
        assert!(editor.set_preset_with_pending_pack(modern).unwrap());
        assert!(!editor.set_preset_with_pending_pack(modern).unwrap());
        assert!(editor.overrides().get(zoom).is_some());
        assert!(editor.shortcut(zoom).kept);
    }
}
