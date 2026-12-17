//! The `Commands` and `DragActions` tables of `UserSetting.json`.
//!
//! NeeView stores each command as a difference from its default
//! (`CommandElement.CreateMemento(trim)` in `NeeView/Command/CommandElement.cs`),
//! where the defaults depend on the input-scheme and read-order presets
//! (`CommandTable.CreateDefaultMemento`). A name can be a built-in command, a
//! clone `Name:N` (`CommandNameSource`), or `Script_<file>` for a script whose
//! default bindings come from its header comments (`ScriptCommandSource`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::report::{DeclineCategory, Report, Why};
use super::schema::{JsonAccess, Kind, Parameter, ParameterProperty, Schema, ValueType};
use super::settings::{StagedSettings, check};
use super::source::USER_SETTING;

/// Prefix of script command names (`ScriptCommand.Prefix`).
pub const SCRIPT_PREFIX: &str = "Script_";
/// File names upstream runs on events rather than on demand.
pub const EVENT_SCRIPTS: [&str; 5] = [
    "OnStartup",
    "OnBookLoaded",
    "OnPageChanged",
    "OnPageEnd",
    "OnWindowStateChanged",
];
const SCRIPT_PARAMETER: &str = "Script";
/// The property of a script command's parameter that its header sets.
const ARGUMENT: &str = "Argument";

/// Everything bound to one command.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    /// Key and mouse-button shortcuts, comma-separated.
    pub shortcut: String,
    /// Touch areas, comma-separated.
    pub touch: String,
    /// Mouse gesture, a string of `U`, `D`, `L`, `R` and `C`.
    pub mouse_gesture: String,
    /// Whether running the command shows a message.
    pub show_message: bool,
    /// The command's parameter with every property present, tagged `$type`.
    pub parameter: Option<Value>,
}

/// What a command name refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A built-in command.
    BuiltIn,
    /// The `number`th clone of a built-in command.
    Clone {
        /// The cloned command.
        source: String,
        /// Clone number, from 1.
        number: u32,
    },
    /// A script in the profile's `Scripts` folder, or a clone of one.
    Script {
        /// File name without extension.
        script: String,
        /// Clone number; 0 for the script's own command.
        number: u32,
    },
}

/// A command whose binding the profile set.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedCommand {
    /// What the name refers to.
    pub origin: Origin,
    /// The full binding after applying the profile's difference.
    pub binding: Binding,
    /// The binding the command has while the profile says nothing about it:
    /// the preset's for a built-in command, the script header's for a script
    /// command. NeeView compares against it to tell a binding the user set
    /// from one that came with the command.
    pub default: Binding,
}

impl StagedCommand {
    /// Takes a script's new `header` binding as upstream's
    /// `ScriptCommand.UpdateDocument(false)` does when the script folder is
    /// read again: the three gestures follow the header while they are still
    /// the ones the previous header gave, never on a clone, and the
    /// parameter's `Argument` follows it under the same condition, on its
    /// own and whatever else the parameter holds. Returns whether anything
    /// changed.
    pub(crate) fn follow_header(&mut self, header: &Binding, clone: bool) -> bool {
        let before = self.clone();
        let gestures = |binding: &Binding| {
            (
                binding.shortcut.clone(),
                binding.touch.clone(),
                binding.mouse_gesture.clone(),
            )
        };
        if !clone && gestures(&self.binding) == gestures(&self.default) {
            for binding in [&mut self.binding, &mut self.default] {
                binding.shortcut.clone_from(&header.shortcut);
                binding.touch.clone_from(&header.touch);
                binding.mouse_gesture.clone_from(&header.mouse_gesture);
            }
        }
        let argument = |binding: &Binding| {
            binding
                .parameter
                .as_ref()
                .and_then(|parameter| parameter.get(ARGUMENT))
                .cloned()
        };
        if argument(&self.binding) == argument(&self.default)
            && let Some(written) = argument(header)
        {
            for binding in [&mut self.binding, &mut self.default] {
                if let Some(Value::Object(parameter)) = &mut binding.parameter {
                    parameter.insert(ARGUMENT.to_owned(), written.clone());
                }
            }
        }
        *self != before
    }
}

/// A script file found in the profile.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Script {
    /// File name without extension.
    pub name: String,
    /// Runs on an event instead of on demand.
    pub event: bool,
}

/// The profile's command bindings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StagedKeymap {
    /// Commands that differ from the preset defaults, every clone, and every
    /// script command. A script's own command is staged even when the
    /// profile says nothing about it: its bindings come from the script's
    /// header, and NeeView omits an unchanged command from the file.
    pub commands: BTreeMap<String, StagedCommand>,
    /// Drag actions the profile changed, as upstream wrote them.
    pub drag_actions: BTreeMap<String, Value>,
    /// Scripts in the profile. They stay disabled until the user reviews them.
    pub scripts: BTreeSet<Script>,
    /// Commands the profile names with a null memento. NeeView's restore
    /// leaves such a command as it is, so applying keeps what was staged
    /// before. The value is the command as NeeView creates it when it does
    /// not exist yet, which it does for a clone and a script's command.
    pub untouched_commands: BTreeMap<String, StagedCommand>,
    /// Drag actions the profile names with null, left as they are likewise.
    pub untouched_drag_actions: BTreeSet<String>,
}

/// Default bindings a script declares in its leading `//` comment block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScriptHeader {
    shortcut: String,
    mouse_gesture: String,
    touch: String,
    arguments: String,
}

/// Decodes a script file as upstream's `StreamReader` does: a UTF-8, UTF-16
/// or UTF-32 byte-order mark selects the encoding and is not part of the
/// text; without one the bytes are UTF-8. Invalid sequences, and a trailing
/// partial code unit, become U+FFFD.
pub(crate) fn decode_script(bytes: &[u8]) -> String {
    fn wide<const N: usize>(body: &[u8], decode: impl Fn(&[[u8; N]]) -> String) -> String {
        let (units, partial) = body.as_chunks::<N>();
        let mut text = decode(units);
        if !partial.is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
        text
    }
    let utf16 = |unit: fn([u8; 2]) -> u16| {
        move |units: &[[u8; 2]]| {
            char::decode_utf16(units.iter().map(|&pair| unit(pair)))
                .map(|decoded| decoded.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        }
    };
    let utf32 = |unit: fn([u8; 4]) -> u32| {
        move |units: &[[u8; 4]]| {
            units
                .iter()
                .map(|&quad| char::from_u32(unit(quad)).unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        }
    };
    // `FF FE 00 00` is UTF-32 before it is UTF-16 followed by U+0000, the
    // order `StreamReader.DetectEncoding` tests them in.
    match bytes {
        [0xEF, 0xBB, 0xBF, body @ ..] => String::from_utf8_lossy(body).into_owned(),
        [0xFF, 0xFE, 0x00, 0x00, body @ ..] => wide(body, utf32(u32::from_le_bytes)),
        [0x00, 0x00, 0xFE, 0xFF, body @ ..] => wide(body, utf32(u32::from_be_bytes)),
        [0xFF, 0xFE, body @ ..] => wide(body, utf16(u16::from_le_bytes)),
        [0xFE, 0xFF, body @ ..] => wide(body, utf16(u16::from_be_bytes)),
        body => String::from_utf8_lossy(body).into_owned(),
    }
}

/// Parses `// @shortcutkey Ctrl+1` style lines as `ScriptCommandSource.Create`
/// does: tags are case-insensitive, and reading stops at the first code line
/// after a comment.
pub(crate) fn parse_script_header(source: &str) -> ScriptHeader {
    let (mut shortcuts, mut gestures, mut touches, mut arguments) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut in_comment = false;
    for line in source.lines() {
        let Some(comment) = line.trim_start().strip_prefix("//") else {
            if in_comment && !line.trim().is_empty() {
                break;
            }
            continue;
        };
        in_comment = true;
        let Some(tagged) = comment
            .trim_start_matches('/')
            .trim_start()
            .strip_prefix('@')
        else {
            continue;
        };
        let tag_end = tagged
            .find(|character: char| !(character.is_alphanumeric() || character == '_'))
            .unwrap_or(tagged.len());
        let value = tagged[tag_end..].trim();
        if value.is_empty() {
            continue;
        }
        match tagged[..tag_end].to_lowercase().as_str() {
            "shortcutkey" => shortcuts.push(value),
            "mousegesture" => gestures.push(value),
            "touchgesture" => touches.push(value),
            "args" => arguments.push(value),
            _ => {}
        }
    }
    ScriptHeader {
        shortcut: shortcuts.join(","),
        mouse_gesture: gestures.concat(),
        touch: touches.join(","),
        arguments: arguments.join(" "),
    }
}

/// A parameter type's defaults as a `$type`-tagged object.
pub(crate) fn default_parameter(schema: &Schema, discriminator: &str) -> Option<Value> {
    let parameter = schema.parameters.get(discriminator)?;
    let mut object = Map::new();
    object.insert("$type".to_owned(), Value::from(discriminator));
    for property in &parameter.properties {
        object.insert(property.name.clone(), property.value.default.clone());
    }
    Some(Value::Object(object))
}

fn swap_wheel(shortcut: &str) -> String {
    shortcut
        .replace("WheelUp", "\u{0}")
        .replace("WheelDown", "WheelUp")
        .replace('\u{0}', "WheelDown")
}

/// The default binding of every built-in command under the given presets.
pub(crate) fn preset_defaults(
    schema: &Schema,
    input_scheme: &str,
    left_to_right: bool,
) -> BTreeMap<String, Binding> {
    let overrides = schema.input_schemes.get(input_scheme);
    let mut defaults: BTreeMap<String, Binding> = schema
        .commands
        .values()
        .map(|command| {
            let shortcut = overrides
                .and_then(|overrides| overrides.get(&command.name))
                .unwrap_or(&command.shortcut);
            let binding = Binding {
                shortcut: shortcut.clone(),
                touch: command.touch.clone(),
                mouse_gesture: command.mouse_gesture.clone(),
                show_message: command.show_message,
                // A command that shares another's parameter holds none itself.
                parameter: command
                    .parameter
                    .as_deref()
                    .filter(|_| command.share.is_none())
                    .and_then(|parameter| default_parameter(schema, parameter)),
            };
            (command.name.clone(), binding)
        })
        .collect();
    if !left_to_right {
        return defaults;
    }
    // Paired page-move commands trade shortcuts and gestures, and wheel
    // directions flip with them.
    for command in schema.commands.values() {
        let Some(partner) = command
            .pair_partner
            .as_ref()
            .filter(|partner| command.name < **partner)
        else {
            continue;
        };
        let (Some(first), Some(second)) = (
            defaults.get(&command.name).cloned(),
            defaults.get(partner).cloned(),
        ) else {
            continue;
        };
        if let Some(binding) = defaults.get_mut(&command.name) {
            binding.shortcut = swap_wheel(&second.shortcut);
            binding.mouse_gesture = second.mouse_gesture;
        }
        if let Some(binding) = defaults.get_mut(partner) {
            binding.shortcut = swap_wheel(&first.shortcut);
            binding.mouse_gesture = first.mouse_gesture;
        }
    }
    defaults
}

/// Splits `Name:N` into name and clone number, as `CommandNameSource.Parse`.
pub(crate) fn split_clone(name: &str) -> Option<(&str, u32)> {
    let mut tokens = name.split(':');
    match (tokens.next(), tokens.next(), tokens.next()) {
        (Some(base), Some(number), None) => Some((base, number.parse().ok()?)),
        _ => Some((name, 0)),
    }
}

struct Resolver<'a> {
    schema: &'a Schema,
    defaults: BTreeMap<String, Binding>,
    scripts: &'a BTreeMap<String, ScriptHeader>,
}

impl Resolver<'_> {
    /// The binding a name has before the profile's difference, the parameter
    /// type it takes, and whether that parameter is its own to set.
    fn base(&self, name: &str) -> Option<(Origin, Binding, Option<&str>, bool)> {
        let (base, number) = split_clone(name)?;
        let cleared = |binding: &Binding| Binding {
            shortcut: String::new(),
            touch: String::new(),
            mouse_gesture: String::new(),
            ..binding.clone()
        };
        if let Some(command) = self.schema.commands.get(base) {
            let default = self.defaults.get(base)?;
            let parameter = command.parameter.as_deref();
            return Some(match number {
                0 => (
                    Origin::BuiltIn,
                    default.clone(),
                    parameter,
                    command.share.is_none(),
                ),
                // A clone is a fresh instance: it never shares, so it starts
                // from the type's default parameter and may set its own.
                number => (
                    Origin::Clone {
                        source: base.to_owned(),
                        number,
                    },
                    Binding {
                        parameter: parameter
                            .and_then(|parameter| default_parameter(self.schema, parameter)),
                        ..cleared(default)
                    },
                    parameter,
                    true,
                ),
            });
        }
        let script = base.strip_prefix(SCRIPT_PREFIX)?;
        let header = self.scripts.get(script)?;
        let mut parameter = default_parameter(self.schema, SCRIPT_PARAMETER)?;
        if !header.arguments.is_empty() {
            parameter[ARGUMENT] = Value::from(header.arguments.as_str());
        }
        let binding = Binding {
            shortcut: header.shortcut.clone(),
            touch: header.touch.clone(),
            mouse_gesture: header.mouse_gesture.clone(),
            show_message: false,
            parameter: Some(parameter),
        };
        let binding = if number == 0 {
            binding
        } else {
            cleared(&binding)
        };
        Some((
            Origin::Script {
                script: script.to_owned(),
                number,
            },
            binding,
            Some(SCRIPT_PARAMETER),
            true,
        ))
    }

    /// Normalises both parameter spellings to `(discriminator, properties)`:
    /// `{"$type": "Reversible", …}` and the pre-46
    /// `{"Type": "ReversibleCommandParameter", "Value": {…}}`.
    fn apply_parameter(
        &self,
        binding: &mut Binding,
        expected: Option<&str>,
        own: bool,
        value: &Value,
        at: &str,
        report: &mut Report,
    ) {
        if !own {
            report.unmapped(USER_SETTING, at, value, Why::SharedParameter);
            return;
        }
        let parameter = CommandParameter::read(value, self.schema)
            .ok()
            .flatten()
            .filter(|parameter| Some(parameter.discriminator) == expected);
        let (Some(parameter), Some(Value::Object(resolved))) =
            (parameter, binding.parameter.as_mut())
        else {
            report.unmapped(USER_SETTING, at, value, Why::ParameterMismatch);
            return;
        };
        for (name, property_value) in parameter.members() {
            let property = match parameter.readable_property(name) {
                Ok(property) => property,
                Err(why) => {
                    report.unmapped(USER_SETTING, format!("{at}.{name}"), property_value, why);
                    continue;
                }
            };
            match check(property_value, &property.value, self.schema) {
                Ok(()) => {
                    resolved.insert(name.clone(), property_value.clone());
                }
                Err((why, fallback)) => {
                    report.unmapped(USER_SETTING, format!("{at}.{name}"), property_value, why);
                    if let Some(fallback) = fallback {
                        resolved.insert(name.clone(), fallback);
                    }
                }
            }
        }
    }
}

/// The two wire forms in `JsonCommandParameterConverter.Read` and `ReadLegacy`.
pub(super) struct CommandParameter<'v, 's> {
    pub(super) discriminator: &'s str,
    definition: &'s Parameter,
    body: &'v Map<String, Value>,
    legacy: bool,
}

impl<'v, 's> CommandParameter<'v, 's> {
    pub(super) fn read(value: &'v Value, schema: &'s Schema) -> Result<Option<Self>, &'static str> {
        let tagged = "an object that starts with `$type` or `Type`";
        let object = value.as_object().ok_or(tagged)?;
        let mut members = object.iter();
        match members.next() {
            Some((tag, name)) if tag == "$type" => {
                let (discriminator, definition) = name
                    .as_str()
                    .and_then(|name| schema.parameters.get_key_value(name))
                    .ok_or("a known `$type` for the command parameter")?;
                Ok(Some(Self {
                    discriminator,
                    definition,
                    body: object,
                    legacy: false,
                }))
            }
            Some((tag, name @ (Value::String(_) | Value::Null))) if tag == "Type" => {
                let expected = "only a `Value` object after `Type`";
                let (Some((member, Value::Object(body))), None) = (members.next(), members.next())
                else {
                    return Err(expected);
                };
                if member != "Value" {
                    return Err(expected);
                }
                let class = match name.as_str() {
                    // Misspelt by NeeView 41.
                    Some("MovePlaylsitItemInBookCommandParameter") => {
                        Some("MovePlaylistItemInBookCommandParameter")
                    }
                    class => class,
                };
                // Unknown legacy classes, including null, skip their body.
                Ok(schema
                    .parameters
                    .iter()
                    .find(|(_, parameter)| Some(parameter.class.as_str()) == class)
                    .map(|(discriminator, definition)| Self {
                        discriminator,
                        definition,
                        body,
                        legacy: true,
                    }))
            }
            _ => Err(tagged),
        }
    }

    pub(super) fn members(&self) -> impl Iterator<Item = (&'v String, &'v Value)> {
        self.body.iter().skip(usize::from(!self.legacy))
    }

    pub(super) fn readable_property(&self, name: &str) -> Result<&'s ParameterProperty, Why> {
        let property = self
            .definition
            .properties
            .iter()
            .find(|p| p.name == name)
            .ok_or(Why::UnknownKey)?;
        // DiffJsonConverter.ReadInner skips WhenWriting members. The legacy
        // reader uses JsonSerializer.Deserialize, which still reads them.
        match property.json {
            JsonAccess::Rw => Ok(property),
            JsonAccess::Read if self.legacy => Ok(property),
            _ => Err(Why::IgnoredByUpstream),
        }
    }

    fn member_path(&self, at: &str, name: &str) -> String {
        let wrapper = if self.legacy { ".Value" } else { "" };
        format!("{at}{wrapper}.{name}")
    }

    fn validate_types(&self, at: &str, schema: &Schema, report: &mut Report) -> bool {
        let mut valid = true;
        for (name, value) in self.members() {
            let Ok(property) = self.readable_property(name) else {
                continue;
            };
            if let Some(why) = wire_type_fault(value, &property.value, schema) {
                report.unmapped(USER_SETTING, self.member_path(at, name), value, why);
                valid = false;
            }
        }
        valid
    }
}

/// The command parameter and export destination integer properties are C# `int`.
pub(super) fn wire_type_fault(value: &Value, ty: &ValueType, schema: &Schema) -> Option<Why> {
    match check(value, ty, schema) {
        Err((why @ Why::WrongType { .. }, _)) => Some(why),
        Ok(())
            if ty.kind == Kind::Int
                && !value.is_null()
                && !value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()) =>
        {
            Some(Why::WrongType {
                expected: "a signed 32-bit integer",
            })
        }
        _ => None,
    }
}

fn is_memento_field(field: &str) -> bool {
    matches!(
        field,
        "ShortCutKey" | "TouchGesture" | "MouseGesture" | "IsShowMessage" | "Parameter"
    )
}

/// `UserSettingTools.Load` deserialises the entire command dictionary before
/// migration can rename entries and before restore looks up command names.
/// Rejected entries mark the whole file mistyped. Remove them from the
/// remaining diagnostic pass so their faults are reported only once.
pub(crate) fn validate_command_mementos(
    document: &mut Map<String, Value>,
    schema: &Schema,
    report: &mut Report,
) {
    let Some(commands) = document.get_mut("Commands").and_then(Value::as_object_mut) else {
        return;
    };
    commands.retain(|name, value| {
        let Some(memento) = value.as_object() else {
            if value.is_null() {
                return true;
            }
            report.unmapped(
                USER_SETTING,
                format!("Commands.{name}"),
                value,
                Why::WrongType {
                    expected: "an object",
                },
            );
            return false;
        };
        let mut valid = true;
        for (field, value) in memento.iter().filter(|(_, value)| !value.is_null()) {
            let expected = match field.as_str() {
                "ShortCutKey" | "TouchGesture" | "MouseGesture" if !value.is_string() => "a string",
                "IsShowMessage" if !value.is_boolean() => "a boolean",
                "Parameter" => {
                    let at = format!("Commands.{name}.Parameter");
                    valid &= match CommandParameter::read(value, schema) {
                        Ok(Some(parameter)) => parameter.validate_types(&at, schema, report),
                        Ok(None) => true,
                        Err(expected) => {
                            report.unmapped(USER_SETTING, at, value, Why::WrongType { expected });
                            false
                        }
                    };
                    continue;
                }
                _ => continue,
            };
            report.unmapped(
                USER_SETTING,
                format!("Commands.{name}.{field}"),
                value,
                Why::WrongType { expected },
            );
            valid = false;
        }
        if !valid {
            for (field, value) in memento.iter().filter(|(field, _)| !is_memento_field(field)) {
                report.unmapped(
                    USER_SETTING,
                    format!("Commands.{name}.{field}"),
                    value,
                    Why::UnknownKey,
                );
            }
            if let Some(value) = memento.get("Parameter")
                && let Ok(Some(parameter)) = CommandParameter::read(value, schema)
            {
                let at = format!("Commands.{name}.Parameter");
                for (field, value) in parameter.members() {
                    if let Err(why) = parameter.readable_property(field) {
                        report.unmapped(
                            USER_SETTING,
                            parameter.member_path(&at, field),
                            value,
                            why,
                        );
                    }
                }
            }
        }
        valid
    });
}

/// A top-level table of the document. Absent or null is empty; anything but
/// an object is reported, since NeeView would refuse the file.
fn section<'v>(
    document: &'v Map<String, Value>,
    name: &str,
    report: &mut Report,
) -> Option<&'v Map<String, Value>> {
    match document.get(name) {
        None | Some(Value::Null) => None,
        Some(Value::Object(table)) => Some(table),
        Some(other) => {
            let expected = "an object";
            report.unmapped(USER_SETTING, name, other, Why::WrongType { expected });
            None
        }
    }
}

/// The first member of a drag-action memento that NeeView's deserialiser
/// rejects, as a path below the action, the value and what was expected.
/// `DragActionMemento` has a `MouseButton` read with `GetString` and a
/// `Parameter` read by `JsonDragActionParameterConverter`: an object whose
/// first member is `$type` with a known name from the generated schema, or
/// the older `Type` with a class name or null, then a `Value` object, then
/// nothing. Null means "not set" for the memento and for either member;
/// other members of the memento are skipped.
fn drag_action_fault<'v>(
    action: &'v Value,
    schema: &Schema,
) -> Option<(String, &'v Value, &'static str)> {
    let memento = match action {
        Value::Null => return None,
        Value::Object(memento) => memento,
        other => return Some((String::new(), other, "an object")),
    };
    if let Some(button) = memento.get("MouseButton")
        && !(button.is_string() || button.is_null())
    {
        return Some((".MouseButton".to_owned(), button, "a string"));
    }
    let parameter = match memento.get("Parameter") {
        None | Some(Value::Null) => return None,
        Some(parameter) => parameter,
    };
    let tagged = "an object that starts with `$type` or `Type`";
    let at = ".Parameter".to_owned();
    let Some(members) = parameter.as_object() else {
        return Some((at, parameter, tagged));
    };
    let mut members = members.iter();
    let (properties, known) = match members.next() {
        Some((tag, Value::String(name))) if tag == "$type" => {
            let Some(class) = schema.drag_parameters.get(name) else {
                return Some((at, parameter, "a known drag-action parameter type"));
            };
            (members, Some(class))
        }
        Some((tag, name @ (Value::String(_) | Value::Null))) if tag == "Type" => {
            let value = "only a `Value` object after `Type`";
            let (Some((member, Value::Object(properties))), None) =
                (members.next(), members.next())
            else {
                return Some((at, parameter, value));
            };
            if member != "Value" {
                return Some((at, parameter, value));
            }
            // An unknown legacy class, null among them, is skipped upstream,
            // value and all.
            let class = name.as_str().and_then(|class_name| {
                schema
                    .drag_parameters
                    .values()
                    .find(|parameter| parameter.class == class_name)
            });
            (properties.iter(), class)
        }
        _ => return Some((at, parameter, tagged)),
    };
    let known = known?;
    properties.into_iter().find_map(|(name, value)| {
        let property = known
            .properties
            .iter()
            .find(|property| property.name == *name)?;
        let (fits, expected) = match property.value.kind {
            Kind::Bool => (value.is_boolean(), "a boolean"),
            Kind::Int => (value.is_i64() || value.is_u64(), "an integer"),
            Kind::Double => (value.is_number(), "a number"),
            Kind::String => (value.is_string() || value.is_null(), "a string"),
            Kind::Object => (value.is_object() || value.is_null(), "an object"),
            Kind::Enum => (
                value.is_string() || value.is_null(),
                "an enumeration member name",
            ),
            Kind::Opaque => (true, "any value"),
        };
        (!fits).then(|| (format!("{at}.{name}"), value, expected))
    })
}

fn drag_parameter_class<'s>(parameter: &Value, schema: &'s Schema) -> Option<&'s str> {
    let (tag, name) = parameter.as_object()?.iter().next()?;
    let name = name.as_str()?;
    let parameter = match tag.as_str() {
        "$type" => schema.drag_parameters.get(name),
        "Type" => schema
            .drag_parameters
            .values()
            .find(|parameter| parameter.class == name),
        _ => None,
    }?;
    Some(&parameter.class)
}

/// Reads `Commands` and `DragActions`.
pub(crate) fn read_keymap(
    document: &Map<String, Value>,
    settings: &StagedSettings,
    scripts: &BTreeMap<String, ScriptHeader>,
    schema: &Schema,
    report: &mut Report,
) -> StagedKeymap {
    let preset = |path: &str| settings.values.get(path).and_then(Value::as_str);
    let resolver = Resolver {
        schema,
        defaults: preset_defaults(
            schema,
            preset("Command.PresetInputScheme").unwrap_or("TypeA"),
            preset("Command.PresetPageReadOrder") == Some("LeftToRight"),
        ),
        scripts,
    };

    let mut keymap = StagedKeymap {
        scripts: scripts
            .keys()
            .map(|name| Script {
                name: name.clone(),
                event: EVENT_SCRIPTS.contains(&name.as_str()),
            })
            .collect(),
        ..StagedKeymap::default()
    };
    for name in scripts.keys() {
        let command = format!("{SCRIPT_PREFIX}{name}");
        if let Some((origin, default, _, _)) = resolver.base(&command) {
            let binding = default.clone();
            keymap.commands.insert(
                command,
                StagedCommand {
                    origin,
                    binding,
                    default,
                },
            );
        }
    }
    for (name, memento) in section(document, "Commands", report).into_iter().flatten() {
        let at = format!("Commands.{name}");
        let Some((origin, default, parameter_type, own_parameter)) = resolver.base(name) else {
            report.unmapped(USER_SETTING, at, memento, Why::UnknownCommand);
            continue;
        };
        // `CommandElement.Restore` returns on a null memento, leaving the
        // command as it is, and reads a null member as its default.
        let memento = match memento {
            Value::Object(memento) => memento,
            Value::Null => {
                keymap.commands.remove(name);
                let binding = default.clone();
                keymap.untouched_commands.insert(
                    name.clone(),
                    StagedCommand {
                        origin,
                        binding,
                        default,
                    },
                );
                continue;
            }
            other => {
                let expected = "an object";
                report.unmapped(USER_SETTING, at, other, Why::WrongType { expected });
                continue;
            }
        };
        let mut binding = default.clone();
        for (field, value) in memento {
            if is_memento_field(field) && value.is_null() {
                continue;
            }
            let at = format!("{at}.{field}");
            let gesture = |target: &mut String, report: &mut Report| match value.as_str() {
                Some(text) => *target = text.to_owned(),
                None => report.unmapped(
                    USER_SETTING,
                    &at,
                    value,
                    Why::WrongType {
                        expected: "a string",
                    },
                ),
            };
            match field.as_str() {
                "ShortCutKey" => gesture(&mut binding.shortcut, report),
                "TouchGesture" => gesture(&mut binding.touch, report),
                "MouseGesture" => gesture(&mut binding.mouse_gesture, report),
                "IsShowMessage" => match value.as_bool() {
                    Some(show) => binding.show_message = show,
                    None => report.unmapped(
                        USER_SETTING,
                        &at,
                        value,
                        Why::WrongType {
                            expected: "a boolean",
                        },
                    ),
                },
                "Parameter" => resolver.apply_parameter(
                    &mut binding,
                    parameter_type,
                    own_parameter,
                    value,
                    &at,
                    report,
                ),
                _ => report.unmapped(USER_SETTING, &at, value, Why::UnknownKey),
            }
        }
        if origin != Origin::BuiltIn || binding != default {
            keymap.commands.insert(
                name.clone(),
                StagedCommand {
                    origin,
                    binding,
                    default,
                },
            );
        }
    }
    report.count("command bindings staged", keymap.commands.len());
    report.count("scripts found", keymap.scripts.len());
    report_gesture_conflicts(&resolver.defaults, &keymap, report);

    for (name, action) in section(document, "DragActions", report)
        .into_iter()
        .flatten()
    {
        let at = format!("DragActions.{name}");
        // NeeView deserialises every entry before it looks any name up, so
        // a fault under an unknown name counts as much as under a known one.
        if let Some((member, value, expected)) = drag_action_fault(action, schema) {
            let at = format!("{at}{member}");
            report.unmapped(USER_SETTING, at, value, Why::WrongType { expected });
            continue;
        }
        let Some(expected) = schema.drag_actions.get(name) else {
            report.unmapped(USER_SETTING, at, action, Why::UnknownKey);
            continue;
        };
        let Some(memento) = action.as_object() else {
            keymap.untouched_drag_actions.insert(name.clone());
            continue;
        };
        let mut staged = memento.clone();
        if let Some(parameter) = memento.get("Parameter")
            && let Some(class) = drag_parameter_class(parameter, schema)
            && expected.as_deref() != Some(class)
        {
            report.unmapped(
                USER_SETTING,
                format!("{at}.Parameter"),
                parameter,
                Why::ParameterMismatch,
            );
            staged.remove("Parameter");
        }
        keymap
            .drag_actions
            .insert(name.clone(), Value::Object(staged));
    }
    report.count("drag actions changed", keymap.drag_actions.len());
    for (name, category, reason) in [
        (
            "ContextMenu",
            DeclineCategory::UnsupportedFeature,
            "custom NeeView context menu layout is not imported",
        ),
        (
            "SusiePlugins",
            DeclineCategory::Susie,
            "Susie plugins are Windows-only native binaries and are not imported",
        ),
    ] {
        if section(document, name, report).is_some() {
            report.decline(USER_SETTING, name, category, reason);
        }
    }
    keymap
}

/// Reports every key, touch area or mouse gesture that two commands claim,
/// when the profile set at least one of the two.
fn report_gesture_conflicts(
    defaults: &BTreeMap<String, Binding>,
    keymap: &StagedKeymap,
    report: &mut Report,
) {
    let mut claims: BTreeMap<(&'static str, &str), Vec<&str>> = BTreeMap::new();
    let effective = defaults
        .iter()
        .filter(|(name, _)| !keymap.commands.contains_key(*name))
        .chain(
            keymap
                .commands
                .iter()
                .map(|(name, staged)| (name, &staged.binding)),
        );
    for (name, binding) in effective {
        let tokens = binding
            .shortcut
            .split(',')
            .map(|token| ("shortcut", token))
            .chain(binding.touch.split(',').map(|token| ("touch", token)))
            .chain(std::iter::once((
                "mouse gesture",
                binding.mouse_gesture.as_str(),
            )));
        for (kind, token) in tokens.filter(|(_, token)| !token.is_empty()) {
            claims.entry((kind, token)).or_default().push(name);
        }
    }
    for ((kind, token), commands) in claims {
        if commands.len() > 1
            && commands
                .iter()
                .any(|name| keymap.commands.contains_key(*name))
        {
            report.conflict(
                USER_SETTING,
                format!("{kind} {token}"),
                format!("bound to {}", commands.join(", ")),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neeview::schema::testing::mini;
    use serde_json::json;

    fn read(
        document: Value,
        settings: &[(&str, &str)],
        scripts: &[(&str, &str)],
    ) -> (StagedKeymap, Report) {
        let mut report = Report::default();
        let settings = StagedSettings {
            values: settings
                .iter()
                .map(|&(path, value)| (path.to_owned(), Value::from(value)))
                .collect(),
        };
        let scripts = scripts
            .iter()
            .map(|&(name, source)| (name.to_owned(), parse_script_header(source)))
            .collect();
        let keymap = read_keymap(
            document.as_object().unwrap(),
            &settings,
            &scripts,
            &mini(),
            &mut report,
        );
        (keymap, report)
    }

    #[test]
    fn script_headers_supply_default_bindings() {
        let header = parse_script_header(
            "let ignored = 1\n\n// @name Volume up\n/// @ShortCutKey Ctrl+Up\n// @shortcutkey Ctrl+Shift+Up\n// @mousegesture U\n// @mousegesture R\n// @touchgesture TouchCenter\n// @args 10\n// @args fast\n// @description ignored\n// @args\n// plain comment\n\nnv.ShowMessage('x')\n// @shortcutkey F1\n",
        );
        assert_eq!(
            header,
            ScriptHeader {
                shortcut: "Ctrl+Up,Ctrl+Shift+Up".into(),
                mouse_gesture: "UR".into(),
                touch: "TouchCenter".into(),
                arguments: "10 fast".into(),
            }
        );
        assert_eq!(
            parse_script_header("nv.ShowMessage('no header')"),
            ScriptHeader::default()
        );
    }

    #[test]
    fn a_byte_order_mark_selects_the_encoding_and_does_not_hide_the_first_line() {
        let text = "// @shortcutkey F1\n// \u{1F600}\n";
        let utf16 = |unit: fn(u16) -> [u8; 2], mark: &[u8]| {
            let mut bytes = mark.to_vec();
            bytes.extend(text.encode_utf16().flat_map(unit));
            bytes
        };
        let utf32 = |unit: fn(u32) -> [u8; 4], mark: &[u8]| {
            let mut bytes = mark.to_vec();
            bytes.extend(
                text.chars()
                    .flat_map(|character| unit(u32::from(character))),
            );
            bytes
        };
        let mut with_mark = vec![0xEF, 0xBB, 0xBF];
        with_mark.extend(text.bytes());
        for bytes in [
            text.as_bytes().to_vec(),
            with_mark,
            utf16(u16::to_le_bytes, &[0xFF, 0xFE]),
            utf16(u16::to_be_bytes, &[0xFE, 0xFF]),
            utf32(u32::to_le_bytes, &[0xFF, 0xFE, 0x00, 0x00]),
            utf32(u32::to_be_bytes, &[0x00, 0x00, 0xFE, 0xFF]),
        ] {
            let decoded = decode_script(&bytes);
            assert_eq!(decoded, text, "{bytes:02X?}");
            assert_eq!(parse_script_header(&decoded).shortcut, "F1");
        }
    }

    #[test]
    fn undecodable_script_bytes_become_replacement_characters() {
        assert_eq!(decode_script(b"caf\xE9"), "caf\u{FFFD}");
        // A lone surrogate, then a code unit cut short.
        assert_eq!(
            decode_script(&[0xFF, 0xFE, 0x00, 0xD8, b'a', 0x00, b'b']),
            "\u{FFFD}a\u{FFFD}"
        );
        assert_eq!(decode_script(&[0xFE, 0xFF, 0x00, b'a', 0x00]), "a\u{FFFD}");
        // A surrogate and a value past U+10FFFF are not scalar values.
        assert_eq!(
            decode_script(&[
                0x00, 0x00, 0xFE, 0xFF, 0x00, 0x00, 0xD8, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00,
                0x00, b'a', 0x00,
            ]),
            "\u{FFFD}\u{FFFD}a\u{FFFD}"
        );
        assert_eq!(
            decode_script(&[0xFF, 0xFE, 0x00, 0x00, b'a', 0x00, 0x00, 0x00, b'b', 0x00]),
            "a\u{FFFD}"
        );
    }

    #[test]
    fn a_drag_action_is_checked_as_its_deserialiser_reads_it() {
        let schema = mini();
        for accepted in [
            json!(null),
            json!({}),
            json!({ "MouseButton": "MiddleButton", "Unknown": 7 }),
            json!({ "MouseButton": null, "Parameter": null }),
            json!({ "Parameter": { "$type": "Sensitive", "Sensitivity": 1.5, "Unknown": "x" } }),
            json!({ "Parameter": { "$type": "MoveScale", "Sensitivity": 1, "IsInertiaEnabled": false } }),
            json!({ "Parameter": { "Type": "MoveDragActionParameter", "Value": { "IsInertiaEnabled": true } } }),
            // An unknown class in the old form is skipped, value and all.
            json!({ "Parameter": { "Type": "GoneDragActionParameter", "Value": { "IsInertiaEnabled": 7 } } }),
            json!({ "Parameter": { "Type": null, "Value": { "IsInertiaEnabled": 7 } } }),
        ] {
            assert_eq!(drag_action_fault(&accepted, &schema), None, "{accepted}");
        }
        let tagged = "an object that starts with `$type` or `Type`";
        let value = "only a `Value` object after `Type`";
        for (refused, at, expected) in [
            (json!(7), "", "an object"),
            (json!({ "MouseButton": 7 }), ".MouseButton", "a string"),
            (json!({ "Parameter": 7 }), ".Parameter", tagged),
            (json!({ "Parameter": {} }), ".Parameter", tagged),
            (
                json!({ "Parameter": { "Sensitivity": 1, "$type": "Sensitive" } }),
                ".Parameter",
                tagged,
            ),
            (json!({ "Parameter": { "$type": 5 } }), ".Parameter", tagged),
            (
                json!({ "Parameter": { "$type": "Teleport" } }),
                ".Parameter",
                "a known drag-action parameter type",
            ),
            (
                json!({ "Parameter": { "$type": "Move", "IsInertiaEnabled": 7 } }),
                ".Parameter.IsInertiaEnabled",
                "a boolean",
            ),
            (
                json!({ "Parameter": { "$type": "MoveScale", "IsInertiaEnabled": true, "Sensitivity": "high" } }),
                ".Parameter.Sensitivity",
                "a number",
            ),
            (
                json!({ "Parameter": { "Type": "MoveDragActionParameter" } }),
                ".Parameter",
                value,
            ),
            (
                json!({ "Parameter": { "Type": "MoveDragActionParameter", "Value": 7 } }),
                ".Parameter",
                value,
            ),
            (
                json!({ "Parameter": { "Type": "MoveDragActionParameter", "Body": {} } }),
                ".Parameter",
                value,
            ),
            (
                json!({ "Parameter": { "Type": "MoveDragActionParameter", "Value": {}, "Extra": 1 } }),
                ".Parameter",
                value,
            ),
            (
                json!({ "Parameter": { "Type": 5, "Value": {} } }),
                ".Parameter",
                tagged,
            ),
            (
                json!({ "Parameter": { "$type": null } }),
                ".Parameter",
                tagged,
            ),
            (
                json!({ "Parameter": { "Type": "SensitiveDragActionParameter", "Value": { "Sensitivity": false } } }),
                ".Parameter.Sensitivity",
                "a number",
            ),
        ] {
            let fault =
                drag_action_fault(&refused, &schema).map(|(at, _, expected)| (at, expected));
            assert_eq!(fault, Some((at.to_owned(), expected)), "{refused}");
        }
    }

    #[test]
    fn input_scheme_and_read_order_presets_change_the_defaults() {
        let schema = mini();
        let standard = preset_defaults(&schema, "TypeA", false);
        assert_eq!(standard["NextPage"].shortcut, "Left,LeftClick");
        assert_eq!(
            standard["PrevPage"].parameter,
            Some(json!({"$type": "Reversible", "IsReverse": true}))
        );
        assert_eq!(
            standard["NextPage"].parameter, None,
            "shares PrevPage's parameter"
        );
        assert_eq!(standard["OpenContextMenu"].parameter, None);

        let wheel = preset_defaults(&schema, "TypeB", false);
        assert_eq!(wheel["NextPage"].shortcut, "Left,WheelDown");
        assert_eq!(wheel["NextScrollPage"].shortcut, "");
        assert_eq!(wheel["OpenContextMenu"].shortcut, "RightClick");

        let mirrored = preset_defaults(&schema, "TypeB", true);
        assert_eq!(mirrored["NextPage"].shortcut, "Right,WheelDown");
        assert_eq!(mirrored["PrevPage"].shortcut, "Left,WheelUp");
        assert_eq!(mirrored["NextPage"].mouse_gesture, "R");
        assert_eq!(mirrored["PrevPage"].mouse_gesture, "L");
        assert_eq!(mirrored["NextPage"].touch, "TouchL1,TouchL2");
    }

    #[test]
    fn a_difference_is_applied_over_the_preset_default() {
        let (keymap, report) = read(
            json!({ "Commands": {
                "NextPage": { "ShortCutKey": "Space" },
                "PrevPage": { "ShortCutKey": "Right,WheelUp" },
                "ToggleFullScreen": { "MouseGesture": "UD", "TouchGesture": "TouchCenter", "IsShowMessage": true,
                                      "Parameter": { "$type": "Toggle", "ToggleMode": "On" } }
            }}),
            &[("Command.PresetInputScheme", "TypeB")],
            &[],
        );
        assert_eq!(keymap.commands["NextPage"].binding.shortcut, "Space");
        assert_eq!(keymap.commands["NextPage"].binding.touch, "TouchL1,TouchL2");
        assert!(
            !keymap.commands.contains_key("PrevPage"),
            "equal to the TypeB default"
        );
        let fullscreen = &keymap.commands["ToggleFullScreen"];
        assert_eq!(fullscreen.origin, Origin::BuiltIn);
        assert_eq!(
            fullscreen.binding,
            Binding {
                shortcut: "F11".into(),
                touch: "TouchCenter".into(),
                mouse_gesture: "UD".into(),
                show_message: true,
                parameter: Some(json!({"$type": "Toggle", "ToggleMode": "On"})),
            }
        );
        assert!(report.unmapped.is_empty());
        assert_eq!(report.counts["command bindings staged"], 2);
    }

    #[test]
    fn clones_start_without_gestures_and_keep_their_own_parameter() {
        let (keymap, report) = read(
            json!({ "Commands": {
                "CopyToFolderAs:1": { "ShortCutKey": "Ctrl+1", "Parameter": { "$type": "CopyToFolderAs", "Index": 1 } },
                "CopyToFolderAs:2": {},
                "ToggleFullScreen:3": {},
                "NextPage:1": { "Parameter": { "$type": "Reversible", "IsReverse": false } }
            }}),
            &[],
            &[],
        );
        let first = &keymap.commands["CopyToFolderAs:1"];
        assert_eq!(
            first.origin,
            Origin::Clone {
                source: "CopyToFolderAs".into(),
                number: 1
            }
        );
        assert_eq!(first.binding.shortcut, "Ctrl+1");
        assert!(first.binding.show_message);
        assert_eq!(
            first.binding.parameter,
            Some(json!({"$type": "CopyToFolderAs", "MultiPagePolicy": "Once", "Index": 1}))
        );
        assert_eq!(keymap.commands["CopyToFolderAs:2"].binding.shortcut, "");
        assert_eq!(
            keymap.commands["NextPage:1"].binding.parameter,
            Some(json!({"$type": "Reversible", "IsReverse": false})),
            "a clone of a sharing command has a parameter of its own"
        );
        assert_eq!(
            keymap.commands["ToggleFullScreen:3"].binding.mouse_gesture,
            ""
        );
        assert!(report.unmapped.is_empty() && report.conflicts.is_empty());
    }

    #[test]
    fn script_commands_resolve_against_the_script_file() {
        let (keymap, report) = read(
            json!({ "Commands": {
                "Script_Volume": { "MouseGesture": "D" },
                "Script_Volume:1": { "Parameter": { "$type": "Script", "Argument": "-10" } },
                "Script_OnBookLoaded": { "IsShowMessage": true },
                "Script_Gone": { "ShortCutKey": "F9" }
            }}),
            &[],
            &[
                ("Volume", "// @shortcutkey Ctrl+Up\n// @args 10"),
                ("OnBookLoaded", "nv.ShowMessage('x')"),
            ],
        );
        let own = &keymap.commands["Script_Volume"];
        assert_eq!(
            own.origin,
            Origin::Script {
                script: "Volume".into(),
                number: 0
            }
        );
        assert_eq!(
            (
                own.binding.shortcut.as_str(),
                own.binding.mouse_gesture.as_str()
            ),
            ("Ctrl+Up", "D")
        );
        assert_eq!(
            own.binding.parameter,
            Some(json!({"$type": "Script", "Argument": "10", "IsChecked": false}))
        );
        let clone = &keymap.commands["Script_Volume:1"];
        assert_eq!(clone.binding.shortcut, "");
        assert_eq!(
            clone.binding.parameter,
            Some(json!({"$type": "Script", "Argument": "-10", "IsChecked": false}))
        );
        assert!(keymap.commands["Script_OnBookLoaded"].binding.show_message);
        assert_eq!(
            Vec::from_iter(keymap.scripts.iter().cloned()),
            [
                Script {
                    name: "OnBookLoaded".into(),
                    event: true
                },
                Script {
                    name: "Volume".into(),
                    event: false
                }
            ]
        );
        assert_eq!(report.unmapped.len(), 1);
        assert_eq!(
            (report.unmapped[0].at.as_str(), &report.unmapped[0].why),
            ("Commands.Script_Gone", &Why::UnknownCommand)
        );
    }

    #[test]
    fn unusable_entries_are_reported_and_leave_defaults_alone() {
        let (keymap, report) = read(
            json!({ "Commands": {
                "Imaginary": { "ShortCutKey": "F1" },
                "NextPage:x": {},
                "A:1:2": {},
                "CutFile": 4,
                "NextPage": { "Parameter": { "$type": "Reversible", "IsReverse": false } },
                "PrevPage": { "Parameter": { "$type": "Toggle" }, "ShortCutKey": 5, "IsShowMessage": "yes", "Colour": "red" },
                "ToggleFullScreen": { "Parameter": { "$type": "Toggle", "ToggleMode": "Sideways", "Speed": 2 } },
                "ToggleAutoScroll": { "Parameter": { "Type": "ToggleCommandParameter", "Value": { "ToggleMode": 1 } } },
                "CopyFile": { "Parameter": "none" }
            }}),
            &[],
            &[],
        );
        let found: Vec<_> = report
            .unmapped
            .iter()
            .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
            .collect();
        assert_eq!(
            found,
            [
                ("Commands.Imaginary", Why::UnknownCommand),
                ("Commands.NextPage:x", Why::UnknownCommand),
                ("Commands.A:1:2", Why::UnknownCommand),
                (
                    "Commands.CutFile",
                    Why::WrongType {
                        expected: "an object"
                    }
                ),
                ("Commands.NextPage.Parameter", Why::SharedParameter),
                ("Commands.PrevPage.Parameter", Why::ParameterMismatch),
                (
                    "Commands.PrevPage.ShortCutKey",
                    Why::WrongType {
                        expected: "a string"
                    }
                ),
                (
                    "Commands.PrevPage.IsShowMessage",
                    Why::WrongType {
                        expected: "a boolean"
                    }
                ),
                ("Commands.PrevPage.Colour", Why::UnknownKey),
                (
                    "Commands.ToggleFullScreen.Parameter.ToggleMode",
                    Why::UnknownEnumValue {
                        fallback: "Toggle".into()
                    }
                ),
                ("Commands.ToggleFullScreen.Parameter.Speed", Why::UnknownKey),
                (
                    "Commands.ToggleAutoScroll.Parameter.ToggleMode",
                    Why::WrongType {
                        expected: "an enumeration member name"
                    }
                ),
                ("Commands.CopyFile.Parameter", Why::ParameterMismatch),
            ]
        );
        assert!(keymap.commands.is_empty());
    }

    #[test]
    fn legacy_type_value_parameters_are_read() {
        let (keymap, report) = read(
            json!({ "Commands": {
                "PrevPage": { "Parameter": { "Type": "ReversibleCommandParameter", "Value": { "IsReverse": false } } },
                "CopyFile": { "Parameter": { "Type": "NoSuchCommandParameter", "Value": {} } }
            }}),
            &[],
            &[],
        );
        assert_eq!(
            keymap.commands["PrevPage"].binding.parameter,
            Some(json!({"$type": "Reversible", "IsReverse": false}))
        );
        assert_eq!(report.unmapped.len(), 1);
        assert_eq!(report.unmapped[0].why, Why::ParameterMismatch);
    }

    #[test]
    fn a_gesture_claimed_twice_is_a_conflict_only_when_the_profile_caused_it() {
        let (_, report) = read(
            json!({ "Commands": {
                "ToggleFullDesktop": { "ShortCutKey": "F11,Shift+F11", "MouseGesture": "U", "TouchGesture": "TouchL1" }
            }}),
            &[],
            &[],
        );
        let conflicts: Vec<_> = report
            .conflicts
            .iter()
            .map(|conflict| (conflict.at.as_str(), conflict.detail.as_str()))
            .collect();
        assert_eq!(
            conflicts,
            [
                (
                    "mouse gesture U",
                    "bound to ToggleFullScreen, ToggleFullDesktop"
                ),
                (
                    "shortcut F11",
                    "bound to ToggleFullScreen, ToggleFullDesktop"
                ),
                ("touch TouchL1", "bound to NextPage, ToggleFullDesktop"),
            ]
        );
    }

    #[test]
    fn tables_of_the_wrong_type_are_reported() {
        let (keymap, report) = read(json!({ "Commands": [1], "DragActions": "x" }), &[], &[]);
        assert!(keymap.commands.is_empty() && keymap.drag_actions.is_empty());
        let found: Vec<_> = report
            .unmapped
            .iter()
            .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
            .collect();
        let expected = "an object";
        assert_eq!(
            found,
            [
                ("Commands", Why::WrongType { expected }),
                ("DragActions", Why::WrongType { expected }),
            ]
        );
    }

    #[test]
    fn a_parameter_for_another_drag_action_keeps_the_mouse_binding() {
        let (keymap, report) = read(
            json!({
                "DragActions": {
                    "Move": { "MouseButton": "MiddleButton", "Parameter": { "$type": "Sensitive", "Sensitivity": 1.5 } }
                }
            }),
            &[],
            &[],
        );
        assert_eq!(
            keymap.drag_actions["Move"],
            json!({ "MouseButton": "MiddleButton" })
        );
        assert_eq!(report.unmapped[0].why, Why::ParameterMismatch);
        assert_eq!(report.unmapped[0].at, "DragActions.Move.Parameter");
    }

    #[test]
    fn drag_actions_and_declined_tables_are_accounted_for() {
        let (keymap, report) = read(
            json!({
                "DragActions": { "Move": { "MouseButton": "MiddleButton" }, "Teleport": {} },
                "ContextMenu": { "Children": [] },
                "SusiePlugins": { "ifjpeg.spi": { "IsEnabled": true } }
            }),
            &[],
            &[],
        );
        assert_eq!(
            keymap.drag_actions["Move"],
            json!({ "MouseButton": "MiddleButton" })
        );
        let found: Vec<_> = report
            .unmapped
            .iter()
            .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
            .collect();
        assert_eq!(found, [("DragActions.Teleport", Why::UnknownKey)]);
        let declined: Vec<_> = report
            .declined
            .iter()
            .map(|item| (item.at.as_str(), item.category))
            .collect();
        assert_eq!(
            declined,
            [
                ("ContextMenu", DeclineCategory::UnsupportedFeature),
                ("SusiePlugins", DeclineCategory::Susie),
            ]
        );
    }
}
