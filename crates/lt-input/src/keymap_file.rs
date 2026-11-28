//! `keymap.toml`: the user's [`Overrides`] as a sparse document.
//!
//! The document names the preset its changes are from and lists only the
//! slots, drag actions and tap-zone geometry the user changed. Anything that
//! matches the preset or NeeView's defaults is left out, so returning a row to
//! its defaults removes it from the file. An empty list or string unbinds.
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
//!
//! [DragActions]
//! Move = "MiddleButton"
//!
//! [Gestures]
//! "page.next" = ["L", "RL"]
//!
//! [TapZones]
//! "page.first" = ["TouchCenter"]
//!
//! [TapGrid]
//! column_split = 0.35
//! row_split = 0.5
//! mirror_rtl = true
//!
//! [TapGrid.center]
//! left = 0.33
//! top = 0.0
//! right = 0.66
//! bottom = 0.75
//! ```
//!
//! `PresetInputScheme` is one of NeeView's `TypeA`, `TypeB` and `TypeC`, or
//! Leafturn's `Modern`, `Vim` and `Mpv`.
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
    drag::{DragActionId, DragKey, DragKeyError},
    gesture::{Gesture, GestureError, TapZone, TapZoneError},
    inspect::Input,
    keymap::{Assignment, Keymap, KeymapError, Overrides, Slot},
    tap_grid::{TapRect, TapZoneGrid, TapZoneGridError},
    trigger::{Trigger, TriggerError},
};

/// The version this module reads and writes.
pub const SCHEMA_VERSION: i64 = 1;

const VERSION_KEY: &str = "schema_version";
const COMMAND: &str = "Command";
const SCHEME: &str = "PresetInputScheme";
const ORDER: &str = "PresetPageReadOrder";
const SHORTCUTS: &str = "Shortcuts";
const DRAG_ACTIONS: &str = "DragActions";
const GESTURES: &str = "Gestures";
const TAP_ZONES: &str = "TapZones";
const TAP_GRID: &str = "TapGrid";
const COLUMN_SPLIT: &str = "column_split";
const ROW_SPLIT: &str = "row_split";
const MIRROR_RTL: &str = "mirror_rtl";
const MIRRORED: &str = "mirrored";
const CENTER: &str = "center";

const SCHEMES: [(InputScheme, &str); 6] = {
    let mut schemes = [(InputScheme::TypeA, ""); 6];
    let mut index = 0;
    while index < schemes.len() {
        let scheme = InputScheme::ALL[index];
        schemes[index] = (scheme, scheme.name());
        index += 1;
    }
    schemes
};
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
    /// A key under `Shortcuts`, `Gestures` or `TapZones` that names no
    /// registered command.
    #[error("{0} names no command")]
    UnknownCommand(String),
    /// A trigger that does not parse.
    #[error("{path}: {source}")]
    Trigger {
        /// The key that lists it.
        path: String,
        /// Why it failed.
        source: TriggerError,
    },
    /// A drag key that does not parse.
    #[error("{path}: {source}")]
    DragKey {
        /// The key that lists it.
        path: String,
        /// Why it failed.
        source: DragKeyError,
    },
    /// A mouse gesture that does not parse.
    #[error("{path}: {source}")]
    Gesture {
        /// The key that lists it.
        path: String,
        /// Why it failed.
        source: GestureError,
    },
    /// A tap zone that does not parse.
    #[error("{path}: {source}")]
    TapZone {
        /// The key that lists it.
        path: String,
        /// Why it failed.
        source: TapZoneError,
    },
    /// A slot that lists one trigger twice.
    #[error("{path} lists {trigger} twice")]
    Duplicate {
        /// The key that lists it.
        path: String,
        /// The trigger.
        trigger: Trigger,
    },
    /// A slot that lists one mouse gesture twice.
    #[error("{path} lists {gesture} twice")]
    DuplicateGesture {
        /// The key that lists it.
        path: String,
        /// The gesture.
        gesture: Gesture,
    },
    /// A slot that lists one tap zone twice.
    #[error("{path} lists {zone} twice")]
    DuplicateTapZone {
        /// The key that lists it.
        path: String,
        /// The tap zone.
        zone: TapZone,
    },
    /// The tap-zone grid failed validation.
    #[error("TapGrid: {0}")]
    TapGrid(#[from] TapZoneGridError),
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
    /// A slot lists one mouse gesture twice.
    #[error("{} lists gesture {gesture} twice", .slot.command)]
    DuplicateGesture {
        /// The slot.
        slot: Slot,
        /// The gesture.
        gesture: Gesture,
    },
    /// A slot lists one tap zone twice.
    #[error("{} lists tap zone {zone} twice", .slot.command)]
    DuplicateTapZone {
        /// The slot.
        slot: Slot,
        /// The tap zone.
        zone: TapZone,
    },
    /// The overrides do not build a keymap.
    #[error(transparent)]
    Keymap(#[from] KeymapError),
}

/// The 1-based line numbers where a `keymap.toml` document lists each user
/// override, grouped by section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeymapLocations {
    /// Lines of changed shortcut slots under `[Shortcuts]`.
    pub shortcuts: BTreeMap<Slot, usize>,
    /// Lines of changed drag actions under `[DragActions]`.
    pub drag_actions: BTreeMap<DragActionId, usize>,
    /// Lines of changed gesture slots under `[Gestures]`.
    pub gestures: BTreeMap<Slot, usize>,
    /// Lines of changed tap-zone slots under `[TapZones]`.
    pub tap_zones: BTreeMap<Slot, usize>,
    /// Line of `[TapGrid]`, if present.
    pub tap_grid: Option<usize>,
}

impl KeymapLocations {
    /// The line where `slot`'s override in `input`'s section is written.
    #[must_use]
    pub fn line_for(&self, slot: Slot, input: Input) -> Option<usize> {
        match input {
            Input::Trigger(_) => self.shortcuts.get(&slot).copied(),
            Input::Gesture(_) => self.gestures.get(&slot).copied(),
            Input::Tap(_) => self.tap_zones.get(&slot).copied(),
            Input::Sequence(_) => None,
        }
    }
}

/// The document for `overrides`, without entries that match the defaults.
///
/// # Errors
///
/// Refuses overrides that would not load back as they are.
pub fn encode(overrides: &Overrides) -> Result<String, EncodeError> {
    let defaults = Keymap::preset(overrides.base)?;
    Keymap::new(overrides.base, overrides).map_err(|error| match error {
        KeymapError::DuplicateTrigger { slot, trigger } => EncodeError::Duplicate { slot, trigger },
        KeymapError::DuplicateGesture { slot, gesture } => {
            EncodeError::DuplicateGesture { slot, gesture }
        }
        KeymapError::DuplicateTapZone { slot, zone } => {
            EncodeError::DuplicateTapZone { slot, zone }
        }
        other => EncodeError::Keymap(other),
    })?;
    let pruned = overrides.pruned(&defaults);

    let mut shortcuts = Table::new();
    for (slot, assignments) in pruned.iter() {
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
        insert_slot_array(&mut shortcuts, slot, triggers);
    }

    let mut drag_actions = Table::new();
    for (action, key) in pruned.drag_overrides() {
        drag_actions.insert(action.name().to_owned(), Value::String(key.to_string()));
    }

    let mut gestures = Table::new();
    for (slot, list) in pruned.gesture_overrides() {
        let mut values = Vec::with_capacity(list.len());
        for (position, &gesture) in list.iter().enumerate() {
            if list[..position].contains(&gesture) {
                return Err(EncodeError::DuplicateGesture { slot, gesture });
            }
            values.push(Value::String(gesture.to_string()));
        }
        insert_slot_array(&mut gestures, slot, values);
    }

    let mut tap_zones = Table::new();
    for (slot, list) in pruned.tap_overrides() {
        let mut values = Vec::with_capacity(list.len());
        for (position, &zone) in list.iter().enumerate() {
            if list[..position].contains(&zone) {
                return Err(EncodeError::DuplicateTapZone { slot, zone });
            }
            values.push(Value::String(zone.to_string()));
        }
        insert_slot_array(&mut tap_zones, slot, values);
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
    if !drag_actions.is_empty() {
        document.insert(DRAG_ACTIONS.into(), Value::Table(drag_actions));
    }
    if !gestures.is_empty() {
        document.insert(GESTURES.into(), Value::Table(gestures));
    }
    if !tap_zones.is_empty() {
        document.insert(TAP_ZONES.into(), Value::Table(tap_zones));
    }
    if let Some(grid) = pruned.tap_grid()
        && grid != TapZoneGrid::neeview()
    {
        let mut tap_grid = Table::new();
        tap_grid.insert(
            COLUMN_SPLIT.into(),
            Value::Float(canonical_zero(grid.column())),
        );
        tap_grid.insert(ROW_SPLIT.into(), Value::Float(canonical_zero(grid.row())));
        tap_grid.insert(MIRROR_RTL.into(), Value::Boolean(grid.mirrors_rtl()));
        if grid.is_mirrored() {
            tap_grid.insert(MIRRORED.into(), Value::Boolean(true));
        }
        let center = match grid.center() {
            None => Value::Boolean(false),
            Some(rect) => Value::Table(Table::from_iter([
                ("left".into(), Value::Float(canonical_zero(rect.left))),
                ("top".into(), Value::Float(canonical_zero(rect.top))),
                ("right".into(), Value::Float(canonical_zero(rect.right))),
                ("bottom".into(), Value::Float(canonical_zero(rect.bottom))),
            ])),
        };
        tap_grid.insert(CENTER.into(), center);
        document.insert(TAP_GRID.into(), Value::Table(tap_grid));
    }
    Ok(toml::to_string_pretty(&document).expect("a table of strings and finite floats serialises"))
}

fn canonical_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn insert_slot_array(section: &mut Table, slot: Slot, values: Vec<Value>) {
    let id = slot.command.as_str().to_owned();
    let array = Value::Array(values);
    match upstream_names(slot.command) {
        Some(names) => {
            let entry = section
                .entry(id)
                .or_insert_with(|| Value::Table(Table::new()));
            let Value::Table(entry) = entry else {
                unreachable!("a command with several names is a table");
            };
            entry.insert(names[usize::from(slot.variant)].to_owned(), array);
        }
        None => {
            section.insert(id, array);
        }
    }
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
    let shortcuts = optional_table(&mut document, SHORTCUTS)?;
    let drag_actions = optional_table(&mut document, DRAG_ACTIONS)?;
    let gestures = optional_table(&mut document, GESTURES)?;
    let tap_zones = optional_table(&mut document, TAP_ZONES)?;
    let tap_grid = optional_table(&mut document, TAP_GRID)?;
    if let Some(key) = document.keys().next() {
        return Err(DecodeError::UnknownKey(key.clone()));
    }

    let defaults = Keymap::preset(base)?;
    let mut overrides = Overrides::new(base);
    if let Some(shortcuts) = shortcuts {
        decode_slot_table(
            SHORTCUTS,
            shortcuts,
            "a list of triggers",
            |slot, path, values| {
                overrides.set(slot, assignments(&defaults, slot, path, values)?);
                Ok(())
            },
        )?;
    }
    if let Some(drag_actions) = drag_actions {
        for (name, value) in drag_actions {
            let path = format!("{DRAG_ACTIONS}.{name}");
            let action = name
                .parse::<DragActionId>()
                .map_err(|_| DecodeError::UnknownKey(path.clone()))?;
            let Value::String(text) = value else {
                return Err(expected(&path, "a drag key string"));
            };
            let key = DragKey::parse_insensitive(&text)
                .map_err(|source| DecodeError::DragKey { path, source })?;
            overrides.set_drag(action, key);
        }
    }
    if let Some(gestures) = gestures {
        decode_slot_table(
            GESTURES,
            gestures,
            "a list of mouse gestures",
            |slot, path, values| {
                overrides.set_gestures(slot, decode_gestures(path, values)?);
                Ok(())
            },
        )?;
    }
    if let Some(tap_zones) = tap_zones {
        decode_slot_table(
            TAP_ZONES,
            tap_zones,
            "a list of tap zones",
            |slot, path, values| {
                overrides.set_taps(slot, decode_tap_zones(path, values)?);
                Ok(())
            },
        )?;
    }
    if let Some(tap_grid) = tap_grid {
        overrides.set_tap_grid(decode_tap_grid(tap_grid)?);
    }

    Keymap::new(base, &overrides)?;
    Ok(overrides.pruned(&defaults))
}

fn optional_table(document: &mut Table, key: &str) -> Result<Option<Table>, DecodeError> {
    match document.remove(key) {
        None => Ok(None),
        Some(Value::Table(table)) => Ok(Some(table)),
        Some(_) => Err(expected(key, "a table")),
    }
}

fn decode_slot_table(
    section: &str,
    entries: Table,
    list_what: &str,
    mut apply: impl FnMut(Slot, &str, Vec<Value>) -> Result<(), DecodeError>,
) -> Result<(), DecodeError> {
    for (id, value) in entries {
        let command =
            CommandId::from_dotted(&id).ok_or_else(|| DecodeError::UnknownCommand(id.clone()))?;
        let path = format!("{section}.\"{id}\"");
        match (upstream_names(command), value) {
            (None, Value::Array(items)) => {
                let slot = Slot {
                    command,
                    variant: 0,
                };
                apply(slot, &path, items)?;
            }
            (Some(names), Value::Table(slots)) => {
                for (name, value) in slots {
                    let path = format!("{path}.{name}");
                    let variant = names
                        .iter()
                        .position(|candidate| *candidate == name)
                        .ok_or_else(|| DecodeError::UnknownKey(path.clone()))?;
                    let Value::Array(items) = value else {
                        return Err(expected(&path, list_what));
                    };
                    let slot = Slot {
                        command,
                        variant: u8::try_from(variant).expect("a command has few upstream names"),
                    };
                    apply(slot, &path, items)?;
                }
            }
            (None, _) => return Err(expected(&path, list_what)),
            (Some(names), _) => {
                return Err(expected(
                    &path,
                    &format!("a table keyed by {}", names.join(", ")),
                ));
            }
        }
    }
    Ok(())
}

fn decode_gestures(path: &str, values: Vec<Value>) -> Result<Vec<Gesture>, DecodeError> {
    let mut parsed = Vec::with_capacity(values.len());
    for value in values {
        let Value::String(text) = value else {
            return Err(expected(path, "a list of mouse gestures"));
        };
        let gesture = text
            .parse::<Gesture>()
            .and_then(Gesture::bindable)
            .map_err(|source| DecodeError::Gesture {
                path: path.to_owned(),
                source,
            })?;
        if parsed.contains(&gesture) {
            return Err(DecodeError::DuplicateGesture {
                path: path.to_owned(),
                gesture,
            });
        }
        parsed.push(gesture);
    }
    Ok(parsed)
}

fn decode_tap_zones(path: &str, values: Vec<Value>) -> Result<Vec<TapZone>, DecodeError> {
    let mut parsed = Vec::with_capacity(values.len());
    for value in values {
        let Value::String(text) = value else {
            return Err(expected(path, "a list of tap zones"));
        };
        let zone = text
            .parse::<TapZone>()
            .map_err(|source| DecodeError::TapZone {
                path: path.to_owned(),
                source,
            })?;
        if parsed.contains(&zone) {
            return Err(DecodeError::DuplicateTapZone {
                path: path.to_owned(),
                zone,
            });
        }
        parsed.push(zone);
    }
    Ok(parsed)
}

fn decode_tap_grid(mut table: Table) -> Result<TapZoneGrid, DecodeError> {
    let default_grid = TapZoneGrid::neeview();
    let column = optional_float(&mut table, COLUMN_SPLIT, TAP_GRID)?
        .unwrap_or_else(|| default_grid.column());
    let row =
        optional_float(&mut table, ROW_SPLIT, TAP_GRID)?.unwrap_or_else(|| default_grid.row());
    let mirror_rtl = optional_bool(&mut table, MIRROR_RTL, TAP_GRID)?.unwrap_or(true);
    let mirrored = optional_bool(&mut table, MIRRORED, TAP_GRID)?.unwrap_or(false);
    let center_path = format!("{TAP_GRID}.{CENTER}");
    let center = match table.remove(CENTER) {
        None => default_grid.center(),
        Some(Value::Boolean(false)) => None,
        Some(Value::Table(mut rect)) => {
            let left = required_float(&mut rect, "left", &center_path)?;
            let top = required_float(&mut rect, "top", &center_path)?;
            let right = required_float(&mut rect, "right", &center_path)?;
            let bottom = required_float(&mut rect, "bottom", &center_path)?;
            if let Some(key) = rect.keys().next() {
                return Err(DecodeError::UnknownKey(format!("{center_path}.{key}")));
            }
            Some(TapRect {
                left,
                top,
                right,
                bottom,
            })
        }
        Some(_) => {
            return Err(expected(
                &center_path,
                "false or a { left, top, right, bottom } table",
            ));
        }
    };
    if let Some(key) = table.keys().next() {
        return Err(DecodeError::UnknownKey(format!("{TAP_GRID}.{key}")));
    }
    let grid = TapZoneGrid::new(column, row, center, mirror_rtl)?;
    Ok(if mirrored { grid.mirrored() } else { grid })
}

fn optional_float(table: &mut Table, key: &str, parent: &str) -> Result<Option<f64>, DecodeError> {
    let Some(value) = table.remove(key) else {
        return Ok(None);
    };
    let path = format!("{parent}.{key}");
    value
        .as_float()
        .filter(|number| number.is_finite())
        .map(Some)
        .ok_or_else(|| expected(&path, "a finite floating-point number"))
}

fn required_float(table: &mut Table, key: &str, parent: &str) -> Result<f64, DecodeError> {
    let path = format!("{parent}.{key}");
    optional_float(table, key, parent)?
        .ok_or_else(|| expected(&path, "a finite floating-point number"))
}

fn optional_bool(table: &mut Table, key: &str, parent: &str) -> Result<Option<bool>, DecodeError> {
    let Some(value) = table.remove(key) else {
        return Ok(None);
    };
    let path = format!("{parent}.{key}");
    value
        .as_bool()
        .map(Some)
        .ok_or_else(|| expected(&path, "a boolean"))
}

/// The line, counted from one, where a document lists each shortcut slot it
/// changes, so the binding inspector can say where a user's binding is written.
/// Text that is not TOML locates nothing, and keys that name no command or
/// upstream name are skipped: [`decode`] is what reports those.
#[must_use]
pub fn locate(text: &str) -> BTreeMap<Slot, usize> {
    locate_all(text).shortcuts
}

/// The 1-based line numbers for every section of `keymap.toml`: `[Shortcuts]`,
/// `[DragActions]`, `[Gestures]`, `[TapZones]` and `[TapGrid]`.
#[must_use]
pub fn locate_all(text: &str) -> KeymapLocations {
    let mut locations = KeymapLocations::default();
    let Ok(document) = DeTable::parse(text) else {
        return locations;
    };
    let line = |offset: usize| text[..offset].matches('\n').count() + 1;
    for (key, value) in document.get_ref() {
        match (key.get_ref().as_ref(), value.get_ref()) {
            (SHORTCUTS, DeValue::Table(table)) => {
                locations.shortcuts = locate_slots(table, &line);
            }
            (GESTURES, DeValue::Table(table)) => {
                locations.gestures = locate_slots(table, &line);
            }
            (TAP_ZONES, DeValue::Table(table)) => {
                locations.tap_zones = locate_slots(table, &line);
            }
            (DRAG_ACTIONS, DeValue::Table(table)) => {
                for (name, entry) in table {
                    if matches!(entry.get_ref(), DeValue::String(_))
                        && let Ok(action) = name.get_ref().parse::<DragActionId>()
                    {
                        locations
                            .drag_actions
                            .insert(action, line(name.span().start));
                    }
                }
            }
            (TAP_GRID, DeValue::Table(_)) => {
                locations.tap_grid = Some(line(key.span().start));
            }
            _ => {}
        }
    }
    locations
}

fn locate_slots(table: &DeTable<'_>, line: &impl Fn(usize) -> usize) -> BTreeMap<Slot, usize> {
    let mut lines = BTreeMap::new();
    for (id, entry) in table {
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
                for (name, value) in slots {
                    if matches!(value.get_ref(), DeValue::Array(_))
                        && let Some(variant) =
                            names.iter().position(|known| *known == name.get_ref())
                    {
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
                expected(
                    "Command.PresetInputScheme",
                    "one of TypeA, TypeB, TypeC, Modern, Vim, Mpv",
                ),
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

        let mut dup_gesture = Overrides::new(preset);
        let g: Gesture = "UD".parse().unwrap();
        dup_gesture.set_gestures(slot, vec![g, g]);
        assert_eq!(
            encode(&dup_gesture).unwrap_err(),
            EncodeError::DuplicateGesture { slot, gesture: g }
        );

        let mut dup_tap = Overrides::new(preset);
        dup_tap.set_taps(slot, vec![TapZone::Center, TapZone::Center]);
        assert_eq!(
            encode(&dup_tap).unwrap_err(),
            EncodeError::DuplicateTapZone {
                slot,
                zone: TapZone::Center,
            }
        );
    }

    #[test]
    fn drag_actions_gestures_tap_zones_and_tap_grid_round_trip_and_prune() {
        let text = r#"schema_version = 1

[Command]
PresetInputScheme = "TypeA"
PresetPageReadOrder = "RightToLeft"

[DragActions]
Move = "middlebutton"
Angle = ""
ScaleSlider = "Ctrl+LeftButton"
MarqueeZoom = "shift+leftbutton"

[Gestures]
"page.next" = ["l", "rl"]
"book.reload" = ["UD"]

[Gestures."view.pan"]
ViewScrollUp = ["u"]

[TapZones]
"page.first" = ["touchcenter"]
"page.next" = ["TouchL2", "TouchL1"]

[TapGrid]
column_split = 0.35
mirror_rtl = true
center = { left = 0.25, top = 0.1, right = 0.75, bottom = 0.85 }
"#;
        let decoded = decode(text).unwrap();
        // Default bindings were pruned on decode.
        assert_eq!(decoded.get_drag(DragActionId::ScaleSlider), None);
        assert_eq!(
            decoded.get_drag(DragActionId::Move),
            Some("MiddleButton".parse().unwrap())
        );
        assert_eq!(decoded.get_drag(DragActionId::Angle), Some(DragKey::NONE));
        assert_eq!(
            decoded.get_gestures(Slot {
                command: CommandId::ReloadBook,
                variant: 0,
            }),
            None
        );
        assert_eq!(
            decoded.get_taps(Slot {
                command: CommandId::NextPage,
                variant: 0,
            }),
            None
        );
        let grid = decoded.tap_grid().expect("custom grid kept");
        assert_eq!(
            (grid.column(), grid.row(), grid.mirrors_rtl()),
            (0.35, 0.5, true)
        );
        assert_eq!(
            grid.center(),
            Some(TapRect {
                left: 0.25,
                top: 0.1,
                right: 0.75,
                bottom: 0.85,
            })
        );

        let saved = encode(&decoded).unwrap();
        assert!(!saved.contains("ScaleSlider"), "{saved}");
        assert!(!saved.contains("book.reload"), "{saved}");
        assert_eq!(decode(&saved).unwrap(), decoded);

        // `center = false` round-trips cleanly.
        let no_center = "schema_version = 1\n[TapGrid]\ncenter = false\n";
        let decoded_no_center = decode(no_center).unwrap();
        assert_eq!(decoded_no_center.tap_grid().unwrap().center(), None);
        assert!(decoded_no_center.tap_grid().unwrap().mirrors_rtl());
        let saved_no_center = encode(&decoded_no_center).unwrap();
        assert!(
            saved_no_center.contains("center = false"),
            "{saved_no_center}"
        );
        assert_eq!(decode(&saved_no_center).unwrap(), decoded_no_center);

        // A `[TapGrid]` matching `TapZoneGrid::neeview()` is pruned away.
        let neeview_grid = r#"schema_version = 1
[TapGrid]
column_split = 0.5
row_split = 0.5
mirror_rtl = false
[TapGrid.center]
left = 0.33
top = 0.0
right = 0.66
bottom = 0.75
"#;
        let pruned_grid = decode(neeview_grid).unwrap();
        assert!(pruned_grid.is_empty());
        let saved_pruned = encode(&pruned_grid).unwrap();
        assert!(!saved_pruned.contains(TAP_GRID), "{saved_pruned}");
        assert_eq!(decode(&saved_pruned).unwrap(), pruned_grid);

        // `locate_all` finds lines across every section independently.
        let locations = locate_all(&saved);
        let pan_up = Slot {
            command: CommandId::PanView,
            variant: 0,
        };
        let next = Slot {
            command: CommandId::NextPage,
            variant: 0,
        };
        let first = Slot {
            command: CommandId::FirstPage,
            variant: 0,
        };
        let gesture_line = locations
            .line_for(next, "Gesture:L".parse().unwrap())
            .unwrap();
        assert!(
            saved
                .lines()
                .nth(gesture_line - 1)
                .unwrap()
                .contains("page.next")
        );
        let pan_line = locations
            .line_for(pan_up, "Gesture:U".parse().unwrap())
            .unwrap();
        assert!(
            saved
                .lines()
                .nth(pan_line - 1)
                .unwrap()
                .contains("ViewScrollUp")
        );
        let tap_line = locations
            .line_for(first, "TouchCenter".parse().unwrap())
            .unwrap();
        assert!(
            saved
                .lines()
                .nth(tap_line - 1)
                .unwrap()
                .contains("page.first")
        );
        let drag_line = locations.drag_actions[&DragActionId::Move];
        assert!(saved.lines().nth(drag_line - 1).unwrap().contains("Move"));
        assert!(locations.tap_grid.is_some());
    }

    #[test]
    fn new_sections_reject_malformed_unknown_duplicate_and_out_of_range_values() {
        for (text, error) in [
            (
                "schema_version = 1\nDragActions = 1",
                expected(DRAG_ACTIONS, "a table"),
            ),
            (
                "schema_version = 1\nGestures = 1",
                expected(GESTURES, "a table"),
            ),
            (
                "schema_version = 1\nTapZones = 1",
                expected(TAP_ZONES, "a table"),
            ),
            (
                "schema_version = 1\nTapGrid = 1",
                expected(TAP_GRID, "a table"),
            ),
            (
                "schema_version = 1\n[DragActions]\nmove = \"LeftButton\"",
                DecodeError::UnknownKey("DragActions.move".into()),
            ),
            (
                "schema_version = 1\n[DragActions]\nMove = 1",
                expected("DragActions.Move", "a drag key string"),
            ),
            (
                "schema_version = 1\n[Gestures]\n\"page.nope\" = []",
                DecodeError::UnknownCommand("page.nope".into()),
            ),
            (
                "schema_version = 1\n[Gestures]\n\"page.next\" = \"L\"",
                expected("Gestures.\"page.next\"", "a list of mouse gestures"),
            ),
            (
                "schema_version = 1\n[Gestures]\n\"page.next\" = [1]",
                expected("Gestures.\"page.next\"", "a list of mouse gestures"),
            ),
            (
                "schema_version = 1\n[Gestures]\n\"page.next\" = [\"ud\", \"UD\"]",
                DecodeError::DuplicateGesture {
                    path: "Gestures.\"page.next\"".into(),
                    gesture: "UD".parse().unwrap(),
                },
            ),
            (
                "schema_version = 1\n[TapZones]\n\"page.nope\" = []",
                DecodeError::UnknownCommand("page.nope".into()),
            ),
            (
                "schema_version = 1\n[TapZones]\n\"page.next\" = [\"touchl1\", \"TouchL1\"]",
                DecodeError::DuplicateTapZone {
                    path: "TapZones.\"page.next\"".into(),
                    zone: TapZone::L1,
                },
            ),
            (
                "schema_version = 1\n[TapGrid]\nextra = 1.0",
                DecodeError::UnknownKey("TapGrid.extra".into()),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncolumn_split = nan",
                expected("TapGrid.column_split", "a finite floating-point number"),
            ),
            (
                "schema_version = 1\n[TapGrid]\nrow_split = inf",
                expected("TapGrid.row_split", "a finite floating-point number"),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncolumn_split = 1",
                expected("TapGrid.column_split", "a finite floating-point number"),
            ),
            (
                "schema_version = 1\n[TapGrid]\nmirror_rtl = 1",
                expected("TapGrid.mirror_rtl", "a boolean"),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncenter = true",
                expected(
                    "TapGrid.center",
                    "false or a { left, top, right, bottom } table",
                ),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncenter = { left = 0.2, top = 0.2, right = 0.8 }",
                expected("TapGrid.center.bottom", "a finite floating-point number"),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncenter = { left = 0.2, top = 0.2, right = 0.8, bottom = 0.8, extra = 0.1 }",
                DecodeError::UnknownKey("TapGrid.center.extra".into()),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncolumn_split = 0.0",
                DecodeError::TapGrid(TapZoneGridError::Split {
                    name: "column",
                    value: 0.0,
                }),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncenter = { left = -0.1, top = 0.0, right = 0.5, bottom = 0.5 }",
                DecodeError::TapGrid(TapZoneGridError::Edge {
                    name: "left",
                    value: -0.1,
                }),
            ),
            (
                "schema_version = 1\n[TapGrid]\ncenter = { left = 0.6, top = 0.0, right = 0.4, bottom = 0.5 }",
                DecodeError::TapGrid(TapZoneGridError::Empty),
            ),
        ] {
            assert_eq!(decode(text).unwrap_err(), error, "{text}");
            assert!(!error.to_string().is_empty());
        }
        assert!(matches!(
            decode("schema_version = 1\n[DragActions]\nMove = \"Hyper+LeftButton\"").unwrap_err(),
            DecodeError::DragKey { .. }
        ));
        assert!(matches!(
            decode("schema_version = 1\n[Gestures]\n\"page.next\" = [\"UX\"]").unwrap_err(),
            DecodeError::Gesture { .. }
        ));
        for undrawable in ["UU", "C", "UCD", "RLCU"] {
            let doc = format!("schema_version = 1\n[Gestures]\n\"page.next\" = [\"{undrawable}\"]");
            assert!(
                matches!(decode(&doc).unwrap_err(), DecodeError::Gesture { .. }),
                "{undrawable}"
            );
            let mut bad = Overrides::new(Preset::default());
            bad.set_gestures(
                Slot {
                    command: CommandId::NextPage,
                    variant: 0,
                },
                vec![undrawable.parse().unwrap()],
            );
            assert!(
                matches!(
                    encode(&bad).unwrap_err(),
                    EncodeError::Keymap(KeymapError::Gesture { .. })
                ),
                "{undrawable}"
            );
        }
        let valid_gestures =
            "schema_version = 1\n[Gestures]\n\"page.first\" = [\"UD\", \"UL\", \"UC\", \"RLC\"]\n";
        let decoded_valid = decode(valid_gestures).unwrap();
        assert_eq!(
            decode(&encode(&decoded_valid).unwrap()).unwrap(),
            decoded_valid
        );
        assert!(matches!(
            decode("schema_version = 1\n[TapZones]\n\"page.next\" = [\"TouchL9\"]").unwrap_err(),
            DecodeError::TapZone { .. }
        ));
    }

    #[test]
    fn sparse_priority_and_mirrored_tap_grids_survive_encode_and_decode() {
        let preset = Preset::default();
        let reload = Slot {
            command: CommandId::ReloadBook,
            variant: 0,
        };
        let first = Slot {
            command: CommandId::FirstPage,
            variant: 0,
        };
        assert!(reload < first);
        let ud: Gesture = "UD".parse().unwrap();
        let mut overrides = Overrides::new(preset);
        overrides.set_gestures(reload, vec![ud]);
        overrides.set_gestures(first, vec![ud]);

        let before = Keymap::new(preset, &overrides).unwrap();
        let round_tripped = decode(&encode(&overrides).unwrap()).unwrap();
        let after = Keymap::new(preset, &round_tripped).unwrap();
        assert_eq!(before.gesture(&ud).unwrap().slot, first);
        assert_eq!(after.gesture(&ud).unwrap().slot, first);
        assert_eq!(before.gesture_conflicts(), after.gesture_conflicts());

        // An explicitly mirrored runtime TapZoneGrid persists `mirrored = true`
        // alongside its original validated coordinates so encode/decode is
        // lossless even at extreme f64 precision boundaries (e.g. 1e-20).
        let mirrored_grid = TapZoneGrid::new(0.3, 0.5, None, false).unwrap().mirrored();
        let mut with_mirrored = Overrides::new(preset);
        with_mirrored.set_tap_grid(mirrored_grid);
        let encoded = encode(&with_mirrored).unwrap();
        assert!(encoded.contains("mirrored = true"), "{encoded}");
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded, with_mirrored);
        assert_eq!(decode(&encode(&decoded).unwrap()).unwrap(), decoded);
        let loaded_grid = decoded.effective_tap_grid();
        assert!(loaded_grid.is_mirrored());
        assert_eq!(loaded_grid.at(0.6, 0.2), mirrored_grid.at(0.6, 0.2));
        assert_eq!(loaded_grid.at(0.8, 0.2), mirrored_grid.at(0.8, 0.2));

        let extreme = TapZoneGrid::new(
            1e-20,
            0.5,
            Some(TapRect {
                left: 1e-20,
                top: 0.0,
                right: 2e-20,
                bottom: 0.5,
            }),
            false,
        )
        .unwrap()
        .mirrored();
        let mut with_extreme = Overrides::new(preset);
        with_extreme.set_tap_grid(extreme);
        let encoded_extreme = encode(&with_extreme).unwrap();
        let decoded_extreme = decode(&encoded_extreme).unwrap();
        assert_eq!(decoded_extreme, with_extreme);
        assert_eq!(decoded_extreme.tap_grid(), Some(extreme));
    }
}
