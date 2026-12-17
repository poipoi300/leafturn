//! The NeeView 46.3 names, types and defaults the importer checks files
//! against. The data is generated from the upstream source by
//! `cargo run -p xtask -- ledger generate`; nothing here is written by hand.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

/// How a property's JSON value is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `true` or `false`.
    Bool,
    /// A whole number.
    Int,
    /// Any number.
    Double,
    /// A string.
    String,
    /// The name of a member of [`ValueType::enumeration`].
    Enum,
    /// A nested object whose members are properties with longer paths.
    Object,
    /// A collection or framework type, carried as raw JSON.
    Opaque,
}

/// Whether `System.Text.Json` reads and writes a property.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JsonAccess {
    /// Read and written.
    #[default]
    Rw,
    /// Read from old files, never written by 46.3.
    Read,
    /// Neither read nor written.
    None,
}

/// What a forwarding setter does when the file gives `null`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NullForward {
    /// The successor becomes null.
    Assign,
    /// The successor keeps its value.
    Keep,
    /// The successor becomes a fresh default.
    Default,
}

/// A property 46.3 keeps only for old files or scripts.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Obsolete {
    /// Upstream's `[Alternative]` text, when recorded: a sibling property
    /// name, an `nv.Config.` path, or prose.
    pub alternative: Option<String>,
    /// The major version that retired it, when upstream records one.
    pub since: Option<u32>,
    /// The sibling its setter assigns the value to unchanged. Absent when
    /// the setter converts or ignores the value.
    pub forwards_to: Option<String>,
    /// What that setter does with `null`.
    pub forwards_null: Option<NullForward>,
}

/// Type and default of a value.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ValueType {
    /// How to check a JSON value.
    pub kind: Kind,
    /// Key into [`Schema::enums`] for [`Kind::Enum`].
    #[serde(rename = "enum")]
    pub enumeration: Option<String>,
    /// Whether `null` is a value.
    pub nullable: bool,
    /// The default, when upstream's initialiser is a literal.
    pub default: Value,
}

/// One property of the `Config` tree.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ConfigProperty {
    /// Dotted JSON path below `Config`.
    pub path: String,
    /// Upstream's C# type: the config class of an object (`ViewConfig`),
    /// which names its properties' text keys.
    #[serde(rename = "type")]
    pub type_name: String,
    /// Type and default.
    #[serde(flatten)]
    pub value: ValueType,
    /// JSON visibility.
    pub json: JsonAccess,
    /// Set when the property is retired.
    pub obsolete: Option<Obsolete>,
}

/// One property of a command parameter.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ParameterProperty {
    /// JSON name.
    pub name: String,
    /// Type and default.
    #[serde(flatten)]
    pub value: ValueType,
    /// JSON visibility. Older generated schemas omitted this field.
    #[serde(default)]
    pub json: JsonAccess,
}

/// A command parameter type.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Parameter {
    /// Upstream class name, the discriminator of pre-46 files.
    pub class: String,
    /// Its properties.
    pub properties: Vec<ParameterProperty>,
}

/// A built-in command with its default bindings.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Command {
    /// Command name.
    pub name: String,
    /// Default key and mouse-button shortcuts, comma-separated.
    pub shortcut: String,
    /// Default touch areas, comma-separated.
    pub touch: String,
    /// Default mouse gesture.
    pub mouse_gesture: String,
    /// Whether running it shows a message by default.
    pub show_message: bool,
    /// The command that swaps bindings with it in left-to-right presets.
    pub pair_partner: Option<String>,
    /// The command whose parameter it uses instead of its own.
    pub share: Option<String>,
    /// Key into [`Schema::parameters`].
    pub parameter: Option<String>,
}

/// A retired command name.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CommandAlias {
    /// The old name.
    pub from: String,
    /// Its replacement, if any.
    pub to: Option<String>,
}

/// A drag action.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DragAction {
    /// Action name.
    pub name: String,
    /// Source parameter class, if the action accepts parameters.
    pub parameter: Option<String>,
}

/// An enumeration member.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct EnumMember {
    /// Member name, as written to JSON.
    pub name: String,
    /// Numeric value.
    pub value: i64,
}

#[derive(Deserialize)]
struct Raw {
    enums: BTreeMap<String, Vec<EnumMember>>,
    config: Vec<ConfigProperty>,
    commands: Vec<Command>,
    parameters: BTreeMap<String, Parameter>,
    input_schemes: BTreeMap<String, BTreeMap<String, String>>,
    command_aliases: Vec<CommandAlias>,
    drag_actions: Vec<DragAction>,
    drag_parameters: BTreeMap<String, Parameter>,
}

/// The whole schema, indexed for lookup.
#[derive(Clone, Debug)]
pub struct Schema {
    /// Enumerations by name, members in declaration order.
    pub enums: BTreeMap<String, Vec<EnumMember>>,
    /// `Config` properties by path.
    pub config: BTreeMap<String, ConfigProperty>,
    /// Built-in commands by name.
    pub commands: BTreeMap<String, Command>,
    /// Command parameter types by discriminator.
    pub parameters: BTreeMap<String, Parameter>,
    /// Shortcut overrides of the `TypeB` and `TypeC` input schemes, by command.
    pub input_schemes: BTreeMap<String, BTreeMap<String, String>>,
    /// Retired command names by old name.
    pub command_aliases: BTreeMap<String, Option<String>>,
    /// Parameter classes by drag action name.
    pub drag_actions: BTreeMap<String, Option<String>>,
    /// Drag-action parameter types by discriminator.
    pub drag_parameters: BTreeMap<String, Parameter>,
}

static NEEVIEW_46_3: LazyLock<Schema> = LazyLock::new(|| {
    Schema::from_json(include_str!("../../data/neeview-46.3-schema.json"))
        .expect("the embedded schema is generated and parsed by this crate's tests")
});

impl Schema {
    /// The schema generated from the NeeView 46.3 source.
    #[must_use]
    pub fn neeview_46_3() -> &'static Self {
        &NEEVIEW_46_3
    }

    /// Parses schema JSON.
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        let raw: Raw = serde_json::from_str(text)?;
        Ok(Self {
            enums: raw.enums,
            config: raw
                .config
                .into_iter()
                .map(|property| (property.path.clone(), property))
                .collect(),
            commands: raw
                .commands
                .into_iter()
                .map(|command| (command.name.clone(), command))
                .collect(),
            parameters: raw.parameters,
            input_schemes: raw.input_schemes,
            command_aliases: raw
                .command_aliases
                .into_iter()
                .map(|alias| (alias.from, alias.to))
                .collect(),
            drag_actions: raw
                .drag_actions
                .into_iter()
                .map(|action| (action.name, action.parameter))
                .collect(),
            drag_parameters: raw.drag_parameters,
        })
    }

    /// The first member of an enumeration: what upstream reads an unknown name as.
    #[must_use]
    pub fn enum_zero(&self, enumeration: &str) -> Option<&str> {
        self.enums
            .get(enumeration)?
            .iter()
            .min_by_key(|member| member.value)
            .map(|member| member.name.as_str())
    }

    /// Whether `name` is a member of `enumeration`.
    #[must_use]
    pub fn enum_has(&self, enumeration: &str, name: &str) -> bool {
        self.enums
            .get(enumeration)
            .is_some_and(|members| members.iter().any(|member| member.name == name))
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::Schema;

    /// A hand-sized schema in the generated file's shape.
    pub(crate) fn mini() -> Schema {
        Schema::from_json(include_str!("../../tests/fixtures/mini-schema.json")).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_properties_commands_and_aliases() {
        let schema = testing::mini();
        assert_eq!(schema.config["Book.WideRatio"].value.kind, Kind::Double);
        assert_eq!(
            schema.config["WindowTittle"]
                .obsolete
                .as_ref()
                .unwrap()
                .alternative
                .as_deref(),
            Some("WindowTitle")
        );
        assert_eq!(schema.config["Pagemark"].json, JsonAccess::None);
        assert_eq!(
            schema.commands["NextPage"].pair_partner.as_deref(),
            Some("PrevPage")
        );
        assert_eq!(
            schema.parameters["Reversible"].class,
            "ReversibleCommandParameter"
        );
        assert_eq!(schema.command_aliases["ToggleVisibleTitleBar"], None);
        assert_eq!(schema.input_schemes["TypeB"]["NextPage"], "Left,WheelDown");
        assert!(schema.drag_actions.contains_key("Move"));
        assert_eq!(
            schema.drag_parameters["MoveScale"].class,
            "MoveScaleDragActionParameter"
        );
        let generated = Schema::neeview_46_3();
        assert_eq!(generated.drag_parameters.len(), 3);
        assert_eq!(
            generated.drag_parameters["Move"].class,
            "MoveDragActionParameter"
        );
        assert_eq!(
            generated.drag_parameters["Sensitive"].class,
            "SensitiveDragActionParameter"
        );
    }

    #[test]
    fn enum_zero_is_the_member_with_the_lowest_value() {
        let schema = testing::mini();
        assert_eq!(schema.enum_zero("PageSortMode"), Some("FileName"));
        assert_eq!(schema.enum_zero("Missing"), None);
        assert!(schema.enum_has("PageMode", "WidePage"));
        assert!(!schema.enum_has("PageMode", "Triple"));
    }
}
