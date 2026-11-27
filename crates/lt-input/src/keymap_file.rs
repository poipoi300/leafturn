//! `keymap.toml`: the user's [`Overrides`] as a sparse document.
//!
//! The document names the preset its changes are from and lists only the
//! slots the user changed, each with every trigger it now answers to. A slot
//! that matches the preset is left out, so returning a command to its
//! defaults removes it from the file. An empty list unbinds the slot.
//!
//! ```toml
//! schema_version = 1
//!
//! [Command]
//! PresetInputScheme = "TypeA"
//! PresetPageReadOrder = "RightToLeft"
//!
//! [Shortcuts]
//! "view.rotate.right" = ["Shift+r", "R"]
//! "view.refit" = []
//!
//! [Shortcuts."view.pan"]
//! ViewScrollUp = ["w"]
//! ```
//!
//! A command with one upstream name takes a list. A command with several,
//! such as `view.pan`, takes a table keyed by the upstream names it has.
//! A trigger carries no parameter of its own: one the preset gives that slot
//! keeps the preset's, and any other runs with the upstream name's.

use std::collections::BTreeMap;

use lt_command::{CommandId, InputScheme, PageReadOrder, Preset};
use toml::{
    Table, Value,
    de::{DeTable, DeValue},
};

use crate::{
    keymap::{Assignment, Keymap, KeymapError, Overrides, Slot},
    trigger::{Trigger, TriggerError},
};

/// The version this module reads and writes.
pub const SCHEMA_VERSION: i64 = 1;

const VERSION_KEY: &str = "schema_version";
const COMMAND: &str = "Command";
const SCHEME: &str = "PresetInputScheme";
const ORDER: &str = "PresetPageReadOrder";
const SHORTCUTS: &str = "Shortcuts";

const SCHEMES: [(InputScheme, &str); 3] = [
    (InputScheme::TypeA, "TypeA"),
    (InputScheme::TypeB, "TypeB"),
    (InputScheme::TypeC, "TypeC"),
];
const ORDERS: [(PageReadOrder, &str); 2] = [
    (PageReadOrder::RightToLeft, "RightToLeft"),
    (PageReadOrder::LeftToRight, "LeftToRight"),
];

/// Why a document is not a keymap.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum DecodeError {
    /// The text is not TOML.
    #[error("not TOML: {0}")]
    Syntax(String),
    /// `schema_version` is missing or not one this build reads.
    #[error("schema_version must be {SCHEMA_VERSION}")]
    Version,
    /// A key this version does not define.
    #[error("unknown key {0}")]
    UnknownKey(String),
    /// A value of the wrong type or an unknown spelling.
    #[error("{path} must be {expected}")]
    Value {
        /// The key.
        path: String,
        /// What it accepts.
        expected: String,
    },
    /// A key under `Shortcuts` that names no registered command.
    #[error("Shortcuts.{0} names no command")]
    UnknownCommand(String),
    /// A trigger that does not parse.
    #[error("{path}: {source}")]
    Trigger {
        /// The key that lists it.
        path: String,
        /// Why it failed.
        source: TriggerError,
    },
    /// A slot that lists one trigger twice.
    #[error("{path} lists {trigger} twice")]
    Duplicate {
        /// The key that lists it.
        path: String,
        /// The trigger.
        trigger: Trigger,
    },
    /// The preset's keymap could not be built.
    #[error(transparent)]
    Keymap(#[from] KeymapError),
}

/// Why overrides cannot be written.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum EncodeError {
    /// An assignment supplies a parameter the document cannot express: only
    /// the preset's parameter for its trigger, or the upstream name's.
    #[error("{} cannot save the parameter bound to {trigger}", .slot.command)]
    Argument {
        /// The slot.
        slot: Slot,
        /// The trigger.
        trigger: Trigger,
    },
    /// A slot lists one trigger twice.
    #[error("{} lists {trigger} twice", .slot.command)]
    Duplicate {
        /// The slot.
        slot: Slot,
        /// The trigger.
        trigger: Trigger,
    },
    /// The overrides do not build a keymap.
    #[error(transparent)]
    Keymap(#[from] KeymapError),
}

/// The document for `overrides`, without the slots that match the preset.
///
/// # Errors
///
/// Refuses overrides that would not load back as they are.
pub fn encode(overrides: &Overrides) -> Result<String, EncodeError> {
    let defaults = Keymap::preset(overrides.base)?;
    Keymap::new(overrides.base, overrides)?;
    let mut shortcuts = Table::new();
    for (slot, assignments) in overrides.pruned(&defaults).iter() {
        let mut triggers = Vec::with_capacity(assignments.len());
        for (position, assignment) in assignments.iter().enumerate() {
            let trigger = assignment.trigger;
            if assignments[..position]
                .iter()
                .any(|earlier| earlier.trigger == trigger)
            {
                return Err(EncodeError::Duplicate { slot, trigger });
            }
            if *assignment != restored(&defaults, slot, trigger) {
                return Err(EncodeError::Argument { slot, trigger });
            }
            triggers.push(Value::String(trigger.to_string()));
        }
        let id = slot.command.as_str().to_owned();
        let triggers = Value::Array(triggers);
        match upstream_names(slot.command) {
            Some(names) => {
                let entry = shortcuts
                    .entry(id)
                    .or_insert_with(|| Value::Table(Table::new()));
                let Value::Table(entry) = entry else {
                    unreachable!("a command with several names is a table");
                };
                entry.insert(names[usize::from(slot.variant)].to_owned(), triggers);
            }
            None => {
                shortcuts.insert(id, triggers);
            }
        }
    }
    let mut document = Table::new();
    document.insert(VERSION_KEY.into(), Value::Integer(SCHEMA_VERSION));
    document.insert(
        COMMAND.into(),
        Value::Table(Table::from_iter([
            (
                SCHEME.into(),
                Value::String(spelling(&SCHEMES, overrides.base.scheme).into()),
            ),
            (
                ORDER.into(),
                Value::String(spelling(&ORDERS, overrides.base.order).into()),
            ),
        ])),
    );
    if !shortcuts.is_empty() {
        document.insert(SHORTCUTS.into(), Value::Table(shortcuts));
    }
    Ok(toml::to_string_pretty(&document).expect("a table of strings serialises"))
}

/// The overrides a document holds, pruned against its preset.
///
/// # Errors
///
/// Reports the first key that is unknown, misspelled or of the wrong type.
pub fn decode(text: &str) -> Result<Overrides, DecodeError> {
    let mut document: Table =
        toml::from_str(text).map_err(|error| DecodeError::Syntax(error.to_string()))?;
    if document.remove(VERSION_KEY).and_then(|v| v.as_integer()) != Some(SCHEMA_VERSION) {
        return Err(DecodeError::Version);
    }
    let base = match document.remove(COMMAND) {
        None => Preset::default(),
        Some(Value::Table(mut command)) => {
            let preset = Preset {
                scheme: choice(&mut command, SCHEME, &SCHEMES)?.unwrap_or_default(),
                order: choice(&mut command, ORDER, &ORDERS)?.unwrap_or_default(),
            };
            if let Some(key) = command.keys().next() {
                return Err(DecodeError::UnknownKey(format!("{COMMAND}.{key}")));
            }
            preset
        }
        Some(_) => return Err(expected(COMMAND, "a table")),
    };
    let shortcuts = match document.remove(SHORTCUTS) {
        None => Table::new(),
        Some(Value::Table(shortcuts)) => shortcuts,
        Some(_) => return Err(expected(SHORTCUTS, "a table")),
    };
    if let Some(key) = document.keys().next() {
        return Err(DecodeError::UnknownKey(key.clone()));
    }
    let defaults = Keymap::preset(base)?;
    let mut overrides = Overrides::new(base);
    for (id, value) in shortcuts {
        let command =
            CommandId::from_dotted(&id).ok_or_else(|| DecodeError::UnknownCommand(id.clone()))?;
        let path = format!("{SHORTCUTS}.\"{id}\"");
        match (upstream_names(command), value) {
            (None, Value::Array(triggers)) => {
                let slot = Slot {
                    command,
                    variant: 0,
                };
                overrides.set(slot, assignments(&defaults, slot, &path, triggers)?);
            }
            (Some(names), Value::Table(slots)) => {
                for (name, value) in slots {
                    let path = format!("{path}.{name}");
                    let variant = names
                        .iter()
                        .position(|candidate| *candidate == name)
                        .ok_or_else(|| DecodeError::UnknownKey(path.clone()))?;
                    let Value::Array(triggers) = value else {
                        return Err(expected(&path, "a list of triggers"));
                    };
                    let slot = Slot {
                        command,
                        variant: u8::try_from(variant).expect("a command has few upstream names"),
                    };
                    overrides.set(slot, assignments(&defaults, slot, &path, triggers)?);
                }
            }
            (None, _) => return Err(expected(&path, "a list of triggers")),
            (Some(names), _) => {
                return Err(expected(
                    &path,
                    &format!("a table keyed by {}", names.join(", ")),
                ));
            }
        }
    }
    Keymap::new(base, &overrides)?;
    Ok(overrides.pruned(&defaults))
}

/// The line, counted from one, where a document lists each slot it changes,
/// so the binding inspector can say where a user's binding is written. Text
/// that is not TOML locates nothing, and keys that name no command or
/// upstream name are skipped: [`decode`] is what reports those.
pub fn locate(text: &str) -> BTreeMap<Slot, usize> {
    let mut lines = BTreeMap::new();
    let Ok(document) = DeTable::parse(text) else {
        return lines;
    };
    let line = |offset: usize| text[..offset].matches('\n').count() + 1;
    let shortcuts = document
        .get_ref()
        .iter()
        .find(|(key, _)| key.get_ref() == SHORTCUTS)
        .map(|(_, value)| value.get_ref());
    let Some(DeValue::Table(shortcuts)) = shortcuts else {
        return lines;
    };
    for (id, entry) in shortcuts.iter() {
        let Some(command) = CommandId::from_dotted(id.get_ref()) else {
            continue;
        };
        match (upstream_names(command), entry.get_ref()) {
            (None, DeValue::Array(_)) => {
                let slot = Slot {
                    command,
                    variant: 0,
                };
                lines.insert(slot, line(id.span().start));
            }
            (Some(names), DeValue::Table(slots)) => {
                for (name, _) in slots.iter() {
                    if let Some(variant) = names.iter().position(|known| *known == name.get_ref()) {
                        let slot = Slot {
                            command,
                            variant: u8::try_from(variant)
                                .expect("a command has few upstream names"),
                        };
                        lines.insert(slot, line(name.span().start));
                    }
                }
            }
            _ => {}
        }
    }
    lines
}

/// The assignment a document's trigger stands for in `slot`.
fn restored(defaults: &Keymap, slot: Slot, trigger: Trigger) -> Assignment {
    defaults
        .default_assignments(slot)
        .iter()
        .find(|assignment| assignment.trigger == trigger)
        .copied()
        .unwrap_or(Assignment {
            trigger,
            argument: None,
        })
}

fn assignments(
    defaults: &Keymap,
    slot: Slot,
    path: &str,
    triggers: Vec<Value>,
) -> Result<Vec<Assignment>, DecodeError> {
    let mut assignments: Vec<Assignment> = Vec::with_capacity(triggers.len());
    for value in triggers {
        let Value::String(text) = value else {
            return Err(expected(path, "a list of triggers"));
        };
        let trigger = text
            .parse::<Trigger>()
            .map_err(|source| DecodeError::Trigger {
                path: path.to_owned(),
                source,
            })?;
        if assignments
            .iter()
            .any(|assignment| assignment.trigger == trigger)
        {
            return Err(DecodeError::Duplicate {
                path: path.to_owned(),
                trigger,
            });
        }
        assignments.push(restored(defaults, slot, trigger));
    }
    Ok(assignments)
}

/// A command's upstream names, when it has more than one and so more than
/// one slot.
fn upstream_names(command: CommandId) -> Option<Vec<&'static str>> {
    let legacy = command.spec().legacy;
    (legacy.len() > 1).then(|| legacy.iter().map(|binding| binding.name).collect())
}

fn choice<T: Copy + PartialEq>(
    table: &mut Table,
    key: &str,
    choices: &[(T, &'static str)],
) -> Result<Option<T>, DecodeError> {
    let Some(value) = table.remove(key) else {
        return Ok(None);
    };
    choices
        .iter()
        .find(|(_, name)| value.as_str() == Some(*name))
        .map(|(choice, _)| Some(*choice))
        .ok_or_else(|| {
            let names: Vec<&str> = choices.iter().map(|(_, name)| *name).collect();
            expected(
                &format!("{COMMAND}.{key}"),
                &format!("one of {}", names.join(", ")),
            )
        })
}

fn spelling<T: Copy + PartialEq>(choices: &[(T, &'static str)], value: T) -> &'static str {
    choices
        .iter()
        .find(|(choice, _)| *choice == value)
        .map(|(_, name)| *name)
        .expect("every value has a spelling")
}

fn expected(path: &str, what: &str) -> DecodeError {
    DecodeError::Value {
        path: path.to_owned(),
        expected: what.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use lt_command::Argument;

    use super::*;

    fn trigger(text: &str) -> Trigger {
        text.parse().unwrap()
    }

    #[test]
    fn located_slots_are_the_lines_that_list_them() {
        let text = "schema_version = 1

[Command]
PresetInputScheme = \"TypeA\"

[Shortcuts]
\"view.rotate.right\" = [\"Shift+r\"]
\"view.refit\" = []
\"page.nope\" = []
\"view.zoom.in\" = { x = 1 }

[Shortcuts.\"view.pan\"]
ViewScrollUp = [\"w\"]
ViewScrollSideways = []
";
        let slot = |command, variant| Slot { command, variant };
        assert_eq!(
            locate(text).into_iter().collect::<Vec<_>>(),
            [
                (slot(CommandId::RefitView, 0), 8),
                (slot(CommandId::PanView, 0), 13),
                (slot(CommandId::RotateRight, 0), 7),
            ]
        );
        for nothing in ["= nope", "schema_version = 1", "Shortcuts = 1"] {
            assert!(locate(nothing).is_empty(), "{nothing}");
        }
        // The writer's document locates every slot it wrote.
        let mut overrides = Overrides::new(Preset::default());
        overrides.unbind(slot(CommandId::RefitView, 0));
        overrides.set(
            slot(CommandId::PanView, 2),
            vec![Assignment {
                trigger: trigger("A"),
                argument: None,
            }],
        );
        overrides.set(
            slot(CommandId::FirstPage, 0),
            vec![Assignment {
                trigger: trigger("Ctrl+Home"),
                argument: None,
            }],
        );
        let written = encode(&overrides).unwrap();
        let lines = locate(&written);
        for (slot, _) in overrides.iter() {
            let line = lines[&slot];
            let listed = written.lines().nth(line - 1).unwrap();
            assert!(
                listed.contains(slot.command.as_str()) || listed.starts_with("ViewScrollLeft"),
                "{slot:?} is at line {line}: {listed:?}"
            );
        }
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn an_unchanged_keymap_writes_only_its_preset() {
        let preset = Preset {
            scheme: InputScheme::TypeC,
            order: PageReadOrder::LeftToRight,
        };
        let text = encode(&Overrides::new(preset)).unwrap();
        assert!(!text.contains(SHORTCUTS), "{text}");
        assert!(text.contains("PresetInputScheme = \"TypeC\""), "{text}");
        assert_eq!(decode(&text).unwrap(), Overrides::new(preset));
        assert_eq!(
            decode("schema_version = 1").unwrap(),
            Overrides::new(Preset::default())
        );
    }

    #[test]
    fn documents_are_checked_key_by_key() {
        for (text, error) in [
            ("schema_version = 2", DecodeError::Version),
            ("x = 1", DecodeError::Version),
            (
                "schema_version = 1\nextra = 1",
                DecodeError::UnknownKey("extra".into()),
            ),
            (
                "schema_version = 1\nCommand = 1",
                expected(COMMAND, "a table"),
            ),
            (
                "schema_version = 1\nShortcuts = 1",
                expected(SHORTCUTS, "a table"),
            ),
            (
                "schema_version = 1\n[Command]\nOther = 1",
                DecodeError::UnknownKey("Command.Other".into()),
            ),
            (
                "schema_version = 1\n[Command]\nPresetInputScheme = \"TypeD\"",
                expected("Command.PresetInputScheme", "one of TypeA, TypeB, TypeC"),
            ),
            (
                "schema_version = 1\n[Shortcuts]\n\"page.nope\" = []",
                DecodeError::UnknownCommand("page.nope".into()),
            ),
            (
                "schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = \"R\"",
                expected("Shortcuts.\"view.zoom.in\"", "a list of triggers"),
            ),
            (
                "schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = [1]",
                expected("Shortcuts.\"view.zoom.in\"", "a list of triggers"),
            ),
            (
                "schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = [\"R\", \"r\"]",
                DecodeError::Duplicate {
                    path: "Shortcuts.\"view.zoom.in\"".into(),
                    trigger: trigger("R"),
                },
            ),
            (
                "schema_version = 1\n[Shortcuts.\"view.pan\"]\nViewScrollSideways = []",
                DecodeError::UnknownKey("Shortcuts.\"view.pan\".ViewScrollSideways".into()),
            ),
            (
                "schema_version = 1\n[Shortcuts.\"view.pan\"]\nViewScrollUp = \"W\"",
                expected("Shortcuts.\"view.pan\".ViewScrollUp", "a list of triggers"),
            ),
        ] {
            assert_eq!(decode(text).unwrap_err(), error, "{text}");
            assert!(!error.to_string().is_empty());
        }
        assert!(matches!(
            decode("schema_version = 1\n[Shortcuts]\n\"view.pan\" = []").unwrap_err(),
            DecodeError::Value { expected, .. } if expected.starts_with("a table keyed by ViewScrollUp")
        ));
        assert!(matches!(
            decode("schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = [\"Hyper+WheelUp\"]")
                .unwrap_err(),
            DecodeError::Trigger { .. }
        ));
        assert!(matches!(
            decode("= nope").unwrap_err(),
            DecodeError::Syntax(_)
        ));
    }

    #[test]
    fn overrides_that_would_not_load_back_are_refused() {
        let preset = Preset::default();
        let slot = Slot {
            command: CommandId::FirstPage,
            variant: 0,
        };
        let mut overrides = Overrides::new(preset);
        overrides.set(
            slot,
            vec![Assignment {
                trigger: trigger("Ctrl+Home"),
                argument: Some(Argument::Reversible(false)),
            }],
        );
        let error = encode(&overrides).unwrap_err();
        assert_eq!(
            error,
            EncodeError::Argument {
                slot,
                trigger: trigger("Ctrl+Home"),
            }
        );
        let twice = Assignment {
            trigger: trigger("Ctrl+Home"),
            argument: None,
        };
        overrides.set(slot, vec![twice, twice]);
        let error = encode(&overrides).unwrap_err();
        assert!(matches!(error, EncodeError::Duplicate { .. }));
        assert!(!error.to_string().is_empty());
        overrides.set(
            Slot {
                command: CommandId::FirstPage,
                variant: 4,
            },
            Vec::new(),
        );
        assert!(matches!(
            encode(&overrides).unwrap_err(),
            EncodeError::Keymap(KeymapError::UnknownSlot(..))
        ));
    }
}
