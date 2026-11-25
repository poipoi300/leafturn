//! The shortcut editor's model: every slot with its effective triggers, a
//! filter by command or by trigger, and changes one trigger at a time.
//!
//! Every change goes through [`ShortcutEditor`], which keeps the overrides
//! sparse against the preset and rebuilds the keymap, so what the editor
//! shows, what the reader runs and what `keymap.toml` holds agree. Binding a
//! trigger that another slot lists is refused unless the caller resolves the
//! conflict explicitly; nothing is ever moved silently.

use lt_command::{CommandId, CommandSpec, RetiredAlias};

use crate::{
    keymap::{Assignment, Keymap, KeymapError, Overrides, Slot},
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
        let spec = self.spec();
        // A slot of a command with several upstream names answers to its
        // own name and the retired names it succeeds, not its siblings'.
        let aliases: Vec<&str> = match self.upstream {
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
        let haystack: Vec<String> = [spec.title, spec.id.as_str()]
            .into_iter()
            .chain(aliases)
            .map(str::to_lowercase)
            .chain(self.triggers.iter().map(|t| t.to_string().to_lowercase()))
            .collect();
        query
            .split_whitespace()
            .map(str::to_lowercase)
            .all(|term| haystack.iter().any(|text| text.contains(&term)))
    }
}

/// What binding a trigger to a slot would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proposal {
    /// The slot already runs the trigger.
    Unchanged,
    /// Nothing else lists the trigger.
    Free,
    /// These other slots list the trigger, in roster order.
    Taken(Vec<Slot>),
}

/// How to bind a trigger that other slots list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Refuse, and report the slots that hold it.
    Refuse,
    /// Remove the trigger from every slot that holds it, then bind it.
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

/// The user's overrides and the keymap they make.
#[derive(Clone, Debug)]
pub struct ShortcutEditor {
    overrides: Overrides,
    keymap: Keymap,
}

impl ShortcutEditor {
    /// An editor over `overrides`, pruned against their preset.
    pub fn new(overrides: &Overrides) -> Result<Self, KeymapError> {
        let defaults = Keymap::preset(overrides.base)?;
        let overrides = overrides.pruned(&defaults);
        let keymap = Keymap::new(overrides.base, &overrides)?;
        Ok(Self { overrides, keymap })
    }

    /// The user's changes, sparse.
    pub const fn overrides(&self) -> &Overrides {
        &self.overrides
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
    /// trigger ("what does Shift+Q do?"), then those whose title, ID,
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

    /// Returns every slot to the preset. Returns whether any had changed.
    ///
    /// # Errors
    ///
    /// Returns the keymap's error and leaves the editor unchanged.
    pub fn reset_all(&mut self) -> Result<bool, KeymapError> {
        self.replace(&Overrides::new(self.overrides.base))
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
        let changed = changed.pruned(&self.keymap);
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
    use lt_command::Preset;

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
}
