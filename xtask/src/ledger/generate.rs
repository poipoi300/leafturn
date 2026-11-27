//! Builds the ledger and the importer schema from a reference checkout and the seed.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::csharp::{ScanError, SourceTree};

use super::commands::{self, Command, Commands, Texts};
use super::config::{self, Node};
use super::inventory::{self, ApiMember};
use super::model;
use super::props::{Enums, JsonAccess, Kind, Property};
use super::seed::{Draft, Seed, SeedError};

/// Upstream repository the ledger describes.
pub const REPOSITORY: &str = "https://github.com/neelabo/NeeView";
/// Pinned upstream commit, as `scripts/fetch-neeview-ref.sh` checks it out.
pub const COMMIT: &str = "686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa";
/// Upstream release at that commit.
pub const VERSION: &str = "46.3";
/// Ledger path relative to the workspace root.
pub const LEDGER_PATH: &str = "ledger/neeview-46.3.toml";
/// Seed path relative to the workspace root.
pub const SEED_PATH: &str = "ledger/seed-46.3.toml";
/// Importer schema path relative to the workspace root.
pub const SCHEMA_PATH: &str = "crates/lt-settings/data/neeview-46.3-schema.json";

/// Failure to generate the ledger.
#[derive(Debug, thiserror::Error)]
pub enum GenerateError {
    /// The reference tree does not have the expected shape.
    #[error(transparent)]
    Scan(#[from] ScanError),
    /// The seed does not cover the extracted rows.
    #[error(transparent)]
    Seed(#[from] SeedError),
    /// A text resource the generator depends on is absent.
    #[error("text resource `{0}` not found in NeeView/Languages")]
    Text(String),
    /// The licence file carries no copyright line.
    #[error("no `Copyright` line in LICENSE.md")]
    Copyright,
    /// A seed row names a source that the reference tree does not contain.
    #[error("seed row `{id}` cites `{source_path}`, which is not a scanned upstream file")]
    ExtraSource {
        /// The seed row.
        id: String,
        /// The cited path.
        source_path: String,
    },
}

/// What the generator reads from a reference checkout.
#[derive(Debug)]
pub struct Reference {
    /// Scanned C# sources.
    pub tree: SourceTree,
    /// `NeeView/Languages/shared.restext`.
    pub shared: String,
    /// `NeeView/Languages/en.restext`.
    pub english: String,
    /// `LICENSE.md`.
    pub license: String,
}

impl Reference {
    /// Reads the checkout at `root`.
    pub fn load(root: &Path) -> Result<Self, ScanError> {
        let read = |relative: &str| {
            let path = root.join(relative);
            fs::read_to_string(&path).map_err(|source| ScanError::Io {
                path: path.display().to_string(),
                source,
            })
        };
        Ok(Self {
            tree: SourceTree::load(root, &["NeeView", "NeeView.Susie"])?,
            shared: read("NeeView/Languages/shared.restext")?,
            english: read("NeeView/Languages/en.restext")?,
            license: read("LICENSE.md")?,
        })
    }
}

/// The generated files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outputs {
    /// Contents of [`LEDGER_PATH`].
    pub ledger: String,
    /// Contents of [`SCHEMA_PATH`].
    pub schema: String,
}

struct Extraction {
    commands: Commands,
    config: Vec<Node>,
    enums: Enums,
    drag_actions: Vec<inventory::DragAction>,
    drag_parameters: Vec<(String, commands::Parameter)>,
}

/// Generates both outputs. Regenerating from the same inputs yields the same bytes.
pub fn generate(reference: &Reference, seed_text: &str) -> Result<Outputs, GenerateError> {
    let seed = Seed::parse(seed_text)?;
    let tree = &reference.tree;
    let mut enums = Enums::new();
    let commands = commands::extract(tree, &mut enums)?;
    let config = config::extract(tree, &mut enums)?;
    let drag_actions = inventory::drag_actions(tree)?;
    let drag_parameters = inventory::drag_parameters(tree, &mut enums)?;
    let extraction = Extraction {
        commands,
        config,
        enums,
        drag_actions,
        drag_parameters,
    };

    let texts = Texts::new(&reference.shared, &reference.english);
    let mut drafts = command_drafts(&extraction.commands, &texts)?;
    drafts.extend(extraction.config.iter().filter_map(config_draft));
    for rows in &seed.enum_rows {
        let (source, members) = inventory::enum_rows(tree, &rows.name)?;
        for member in members
            .iter()
            .filter(|member| !rows.skip.contains(&member.name))
        {
            let qualifier = if rows.qualified {
                format!("{}.", rows.name)
            } else {
                String::new()
            };
            let mut defaults = toml::Table::new();
            defaults.insert("enum".to_owned(), rows.name.clone().into());
            defaults.insert("value".to_owned(), member.value.into());
            drafts.push(Draft {
                id: format!("{}.{qualifier}{}", rows.namespace, member.name),
                source: source.clone(),
                expected: format!("`{}.{}` is accepted wherever upstream stores it and selects the 46.3 behaviour.", rows.name, member.name),
                defaults,
                group: None,
            });
        }
    }
    drafts.extend(inventory_drafts(tree, &extraction.drag_actions)?);
    for extra in &seed.extra_rows {
        if tree.file(&extra.source).is_err() {
            return Err(GenerateError::ExtraSource {
                id: extra.id.clone(),
                source_path: extra.source.clone(),
            });
        }
        drafts.push(Draft {
            id: extra.id.clone(),
            source: extra.source.clone(),
            expected: extra.expected.clone(),
            defaults: extra.defaults.clone(),
            group: None,
        });
    }

    let rows = seed.apply(drafts)?;
    let copyright = reference
        .license
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("Copyright"));
    let header = format!(
        "NeeView {VERSION} parity ledger. Generated by `cargo run -p xtask -- ledger generate`;\n\
         edit {SEED_PATH} or the generator, not this file. Row format: ledger/README.md.\n\
         \n\
         Names, paths and default values are extracted from {REPOSITORY}\n\
         at commit {COMMIT} (MIT License).\n\
         {}",
        copyright.ok_or(GenerateError::Copyright)?
    );
    Ok(Outputs {
        ledger: model::render(&header, &rows),
        schema: schema(&extraction),
    })
}

fn table(entries: impl IntoIterator<Item = (&'static str, toml::Value)>) -> toml::Table {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn toml_value(value: &Value) -> Option<toml::Value> {
    match value {
        Value::Null => None,
        Value::Bool(flag) => Some((*flag).into()),
        Value::Number(number) => number
            .as_i64()
            .map(toml::Value::Integer)
            .or(number.as_f64().map(toml::Value::Float)),
        Value::String(text) => Some(text.clone().into()),
        Value::Array(items) => Some(toml::Value::Array(
            items.iter().filter_map(toml_value).collect(),
        )),
        Value::Object(map) => Some(toml::Value::Table(
            map.iter()
                .filter_map(|(k, v)| Some((k.clone(), toml_value(v)?)))
                .collect(),
        )),
    }
}

fn command_drafts(commands: &Commands, texts: &Texts<'_>) -> Result<Vec<Draft>, GenerateError> {
    let text = |key: String| texts.get(&key).ok_or(GenerateError::Text(key));
    let mut drafts = Vec::new();
    let registered = commands
        .commands
        .iter()
        .map(|command| (command, format!("cmd.{}", command.name)));
    for (command, id) in registered.chain([(&commands.none, "cmd.None".to_owned())]) {
        let class = if command.name.is_empty() {
            "NoneCommand".to_owned()
        } else {
            format!("{}Command", command.name)
        };
        let title = text(class.clone())?;
        let remarks = texts
            .get(&format!("{class}.Remarks"))
            .map_or(String::new(), |remarks| format!(": {remarks}"));
        drafts.push(Draft {
            id,
            source: command.source.clone(),
            expected: format!("{title}{remarks}"),
            defaults: command_defaults(command, commands),
            group: Some(command.group.clone()),
        });
    }

    let separator = &commands.clone_separator;
    drafts.push(Draft {
        id: format!("cmd.{{Name}}{separator}{{N}}"),
        source: "NeeView/Command/CommandNameSource.cs".to_owned(),
        expected: format!(
            "A clone of a cloneable command is saved as `Name{separator}N` with its own parameter and bindings, starts with no bindings and is restored from the `Commands` map of UserSetting.json."
        ),
        defaults: table([("separator", separator.clone().into())]),
        group: None,
    });
    let prefix = &commands.script_prefix;
    drafts.push(Draft {
        id: format!("cmd.{prefix}{{FileName}}"),
        source: "NeeView/Command/Commands/ScriptCommand.cs".to_owned(),
        expected: format!(
            "Each script file in the scripts folder is the command `{prefix}` + its file name without extension, with default bindings and arguments read from its leading doc comments."
        ),
        defaults: table([("prefix", prefix.clone().into())]),
        group: None,
    });
    for event in &commands.script_events {
        let remarks = text(format!("Script{event}Command.Remarks"))?;
        drafts.push(Draft {
            id: format!("cmd.{prefix}{event}"),
            source: commands::SCRIPT_COMMAND_SOURCE.to_owned(),
            expected: format!("The script file named `{event}` is an event handler, not a cloneable command: {remarks}"),
            defaults: table([("event", event.clone().into())]),
            group: None,
        });
    }

    for alias in &commands.aliases {
        let target = alias.to.as_deref();
        let registered = target.is_some_and(|target| {
            commands
                .commands
                .iter()
                .any(|command| command.name == target)
        });
        let mut defaults = table([
            ("since", alias.since.into()),
            ("list", alias.list.clone().into()),
        ]);
        let expected = match (target, registered) {
            (Some(target), true) => format!(
                "Saved bindings and menus that name `{}` load as `{target}`.",
                alias.from
            ),
            (Some(target), false) => {
                format!(
                    "Upstream renames `{}` to `{target}`, which {VERSION} no longer registers, so the entry is dropped on load.",
                    alias.from
                )
            }
            (None, _) => format!(
                "`{}` was removed without a replacement; saved entries are dropped on load.",
                alias.from
            ),
        };
        if let Some(target) = target {
            defaults.insert("to".to_owned(), target.into());
            defaults.insert("target_registered".to_owned(), registered.into());
        }
        let renamed = alias.list.starts_with("RenameMap");
        drafts.push(Draft {
            id: format!("cmdalias.{}", alias.from),
            source: if renamed {
                commands::SETTING_VALIDATOR
            } else {
                commands::COMMAND_TABLE
            }
            .to_owned(),
            expected,
            defaults,
            group: None,
        });
    }

    for (scheme, overrides) in &commands.input_schemes {
        let shortcuts: toml::Table = overrides
            .iter()
            .map(|(command, keys)| (command.clone(), keys.clone().into()))
            .collect();
        drafts.push(Draft {
            id: format!("cmdpreset.InputScheme.{scheme}"),
            source: commands::COMMAND_TABLE.to_owned(),
            expected: format!(
                "Resetting bindings with input scheme `{scheme}` gives the default bindings with these shortcut replacements; a saved command diff is relative to the preset stored in `Command.PresetInputScheme`."
            ),
            defaults: table([("shortcuts", shortcuts.into())]),
            group: None,
        });
    }
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for command in &commands.commands {
        if let Some(partner) = command.pair_partner.as_deref()
            && !pairs.iter().any(|(first, _)| *first == partner)
        {
            pairs.push((&command.name, partner));
        }
    }
    let (first, second) = &commands.swapped_gestures;
    drafts.push(Draft {
        id: "cmdpreset.PageReadOrder.LeftToRight".to_owned(),
        source: commands::COMMAND_TABLE.to_owned(),
        expected: format!(
            "With `Command.PresetPageReadOrder` other than RightToLeft, each command pair swaps its default shortcuts and mouse gestures, and `{first}` and `{second}` trade places inside the swapped shortcuts."
        ),
        defaults: table([
            ("pairs", toml::Value::Array(pairs.iter().map(|(a, b)| toml::Value::Array(vec![(*a).into(), (*b).into()])).collect())),
            ("swapped_gestures", toml::Value::Array(vec![first.clone().into(), second.clone().into()])),
        ]),
        group: None,
    });
    Ok(drafts)
}

fn command_defaults(command: &Command, commands: &Commands) -> toml::Table {
    let mut defaults = table([
        ("name", command.name.clone().into()),
        ("group", command.group.clone().into()),
        ("shortcut", command.shortcut.clone().into()),
        ("touch", command.touch.clone().into()),
        ("mouse_gesture", command.mouse_gesture.clone().into()),
        ("show_message", command.show_message.into()),
    ]);
    let optional = [
        ("pair_partner", &command.pair_partner),
        ("share", &command.share),
        ("parameter", &command.parameter),
    ];
    for (key, value) in optional {
        if let Some(value) = value {
            defaults.insert(key.to_owned(), value.clone().into());
        }
    }
    let parameter = commands
        .parameters
        .iter()
        .find(|(key, _)| Some(key) == command.parameter.as_ref());
    if let Some((_, parameter)) = parameter {
        let resolved = parameter
            .properties
            .iter()
            .filter(|property| property.json == JsonAccess::Rw && property.obsolete.is_none());
        let values: toml::Table = resolved
            .filter_map(|property| {
                Some((
                    property.name.clone(),
                    toml_value(property.default.as_ref()?)?,
                ))
            })
            .collect();
        defaults.insert("parameter_defaults".to_owned(), values.into());
    }
    for (scheme, overrides) in &commands.input_schemes {
        if let Some((_, keys)) = overrides.iter().find(|(name, _)| *name == command.name) {
            defaults.insert(format!("shortcut_{scheme}"), keys.clone().into());
        }
    }
    if command.obsolete {
        defaults.insert("obsolete".to_owned(), true.into());
    }
    if !command.cloneable {
        defaults.insert("cloneable".to_owned(), false.into());
    }
    defaults
}

fn obsolete_defaults(defaults: &mut toml::Table, obsolete: Option<&super::props::Obsolete>) {
    let Some(obsolete) = obsolete else {
        return;
    };
    defaults.insert("obsolete".to_owned(), true.into());
    if let Some(alternative) = &obsolete.alternative {
        defaults.insert("alternative".to_owned(), alternative.clone().into());
    }
    if let Some(since) = obsolete.since {
        defaults.insert("since".to_owned(), since.into());
    }
}

/// A row for every setting that is not a plain, current section object.
fn config_draft(node: &Node) -> Option<Draft> {
    let property = &node.property;
    if property.kind == Kind::Object
        && property.json == JsonAccess::Rw
        && property.obsolete.is_none()
    {
        return None;
    }
    let mut defaults = table([("type", property.ty.clone().into())]);
    let default = property.default.as_ref().and_then(toml_value);
    let shown = match (&default, &property.default_expr) {
        (Some(value), _) => format!(
            "; upstream default `{}`",
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
        ),
        (None, Some(expr)) => format!("; upstream default `{expr}`"),
        (None, None) => String::new(),
    };
    match (default, &property.default_expr) {
        (Some(value), _) => defaults.insert("default".to_owned(), value),
        (None, Some(expr)) => defaults.insert("default_expr".to_owned(), expr.clone().into()),
        (None, None) => None,
    };
    if property.nullable {
        defaults.insert("nullable".to_owned(), true.into());
    }
    obsolete_defaults(&mut defaults, property.obsolete.as_ref());
    let path = &node.path;
    let expected = match (property.json, &property.obsolete) {
        (JsonAccess::None, _) => format!(
            "`Config.{path}` is not serialised: UserSetting.json neither carries nor restores it."
        ),
        (JsonAccess::Read, _) => {
            defaults.insert("json".to_owned(), "read".into());
            format!(
                "`Config.{path}` is a legacy key: read from older UserSetting.json files and never written{shown}."
            )
        }
        (JsonAccess::Rw, Some(obsolete)) => {
            let target = obsolete
                .alternative
                .as_deref()
                .map_or("nothing".to_owned(), |target| format!("`{target}`"));
            format!(
                "`Config.{path}` is an obsolete key that import still accepts and maps to {target}."
            )
        }
        (JsonAccess::Rw, None) => {
            format!(
                "`Config.{path}` ({}) {}{shown}.",
                property.ty,
                super::seed::UPSTREAM_ROUND_TRIP
            )
        }
    };
    if property.json == JsonAccess::None {
        defaults.insert("json".to_owned(), "none".into());
    }
    Some(Draft {
        id: format!("cfg.{path}"),
        source: property.source.clone(),
        expected,
        defaults,
        group: None,
    })
}

fn api_draft(namespace: &str, class: &str, member: &ApiMember, expected: String) -> Draft {
    let mut defaults = table([
        ("kind", member.kind.into()),
        ("type", member.ty.clone().into()),
    ]);
    if !member.signatures.is_empty() {
        defaults.insert(
            "signatures".to_owned(),
            toml::Value::Array(member.signatures.iter().cloned().map(Into::into).collect()),
        );
    }
    if member.kind == "property" {
        defaults.insert("writable".to_owned(), member.writable.into());
    }
    obsolete_defaults(&mut defaults, member.obsolete.as_ref());
    Draft {
        id: format!("{namespace}.{class}.{}", member.name),
        source: member.source.clone(),
        expected,
        defaults,
        group: None,
    }
}

fn inventory_drafts(
    tree: &SourceTree,
    drag_actions: &[inventory::DragAction],
) -> Result<Vec<Draft>, ScanError> {
    let mut drafts = Vec::new();
    for panel in inventory::panels(tree)? {
        drafts.push(Draft {
            id: format!("panel.{}", panel.class),
            expected: format!("`{}` can be shown, hidden, docked on either side and floated, and keeps its place in the saved layout under that key.", panel.class),
            source: panel.source,
            defaults: toml::Table::new(),
            group: None,
        });
    }
    for action in drag_actions {
        let mut defaults = table([
            ("default_key", action.default_key.clone().into()),
            ("bindable", action.in_table.into()),
        ]);
        for (key, value) in [
            ("parameter", &action.parameter),
            ("category", &action.category),
        ] {
            if let Some(value) = value {
                defaults.insert(key.to_owned(), value.clone().into());
            }
        }
        let expected = if action.in_table {
            format!(
                "Drag action `{}` is bindable to a mouse-button chord and restored from the `DragActions` map of UserSetting.json.",
                action.name
            )
        } else {
            format!(
                "Drag action `{}` is driven by its own mode and is not a key of the `DragActions` map.",
                action.name
            )
        };
        drafts.push(Draft {
            id: format!("drag.{}", action.name),
            source: action.source.clone(),
            expected,
            defaults,
            group: None,
        });
    }
    for member in inventory::script_api(tree)? {
        let class = if member.class == "CommandHost" {
            "nv"
        } else {
            member
                .class
                .strip_suffix("Accessor")
                .unwrap_or(&member.class)
        };
        let access = match (member.kind, member.writable) {
            ("method", _) => "call",
            (_, true) => "read and assign",
            (_, false) => "read",
        };
        let on = if class == "nv" {
            "the `nv` host object".to_owned()
        } else {
            format!("`{}` objects", member.class)
        };
        let expected = format!(
            "Scripts can {access} `{}` on {on} with the upstream type and semantics.",
            member.name
        );
        drafts.push(api_draft("api", class, &member, expected));
    }
    for member in inventory::susie_contract(tree)? {
        let expected = format!(
            "The Susie host process answers `{}` for 32-bit era .spi plugins.",
            member.name
        );
        drafts.push(api_draft("susie", "IRemoteSusiePlugin", &member, expected));
    }
    for file in inventory::save_files(tree)? {
        let mut defaults = table([("read_by_46_3", file.read.into())]);
        if let Some(format) = &file.format {
            defaults.insert("format".to_owned(), format.clone().into());
        }
        let expected = if file.read {
            format!(
                "Import reads `{}` from a profile directory or backup ZIP without modifying the source.",
                file.name
            )
        } else {
            format!(
                "`{}` is still named by {VERSION} but no longer has a reader; import takes its format from older releases.",
                file.name
            )
        };
        drafts.push(Draft {
            id: format!("file.{}", file.name),
            source: file.source,
            expected,
            defaults,
            group: None,
        });
    }
    let (options, scheme) = inventory::cli(tree)?;
    for option in options {
        let mut defaults = table([("type", option.ty.clone().into())]);
        if let Some(short) = &option.short {
            defaults.insert("short".to_owned(), short.clone().into());
        }
        for (key, value) in &option.settings {
            defaults.insert(key.clone(), value.clone().into());
        }
        let (id, expected) = if option.long.is_empty() {
            (
                "cli.paths".to_owned(),
                "Positional arguments are paths to open, resolved against the working directory."
                    .to_owned(),
            )
        } else {
            (
                format!("cli.{}", option.long),
                format!(
                    "`--{}` is accepted on the command line with the upstream meaning.",
                    option.long
                ),
            )
        };
        drafts.push(Draft {
            id,
            source: inventory::APP_OPTION.to_owned(),
            expected,
            defaults,
            group: None,
        });
    }
    drafts.push(Draft {
        id: "cli.protocol".to_owned(),
        source: inventory::APP_OPTION.to_owned(),
        expected: format!("A first argument that starts with `{scheme}` is a protocol launch; the prefix is stripped before parsing."),
        defaults: table([("scheme", scheme.into())]),
        group: None,
    });
    Ok(drafts)
}

/// A JSON object with its entries in the given order, pretty-printed at `indent` levels.
fn object(entries: &[(String, String)], indent: usize) -> String {
    if entries.is_empty() {
        return "{}".to_owned();
    }
    let pad = "  ".repeat(indent + 1);
    let lines: Vec<String> = entries
        .iter()
        .map(|(key, value)| format!("{pad}{}: {value}", Value::from(key.as_str())))
        .collect();
    format!("{{\n{}\n{}}}", lines.join(",\n"), "  ".repeat(indent))
}

fn array(items: &[String], indent: usize) -> String {
    if items.is_empty() {
        return "[]".to_owned();
    }
    let pad = "  ".repeat(indent + 1);
    let lines: Vec<String> = items.iter().map(|item| format!("{pad}{item}")).collect();
    format!("[\n{}\n{}]", lines.join(",\n"), "  ".repeat(indent))
}

/// One line of JSON for a record: `{ "key": value, ... }` in the given key order.
fn record(entries: &[(&str, Value)]) -> String {
    let fields: Vec<String> = entries
        .iter()
        .map(|(key, value)| format!("{}: {value}", Value::from(*key)))
        .collect();
    format!("{{ {} }}", fields.join(", "))
}

fn property_record(first: (&str, &str), property: &Property) -> String {
    record(&[
        (first.0, first.1.into()),
        ("type", property.ty.clone().into()),
        ("kind", json!(property.kind)),
        ("enum", property.enum_name.clone().into()),
        ("nullable", property.nullable.into()),
        ("default", property.default.clone().unwrap_or(Value::Null)),
        ("default_expr", property.default_expr.clone().into()),
        ("json", json!(property.json)),
        ("obsolete", json!(property.obsolete)),
    ])
}

fn parameter_entries(parameters: &[(String, commands::Parameter)]) -> Vec<(String, String)> {
    let pair = |key: &str, value: String| (key.to_owned(), value);
    parameters
        .iter()
        .map(|(key, parameter)| {
            let properties: Vec<String> = parameter
                .properties
                .iter()
                .map(|p| property_record(("name", &p.name), p))
                .collect();
            let body = [
                pair("class", Value::from(parameter.class.as_str()).to_string()),
                pair("properties", array(&properties, 3)),
            ];
            pair(key, object(&body, 2))
        })
        .collect()
}

fn schema(extraction: &Extraction) -> String {
    let Extraction {
        commands,
        config,
        enums,
        drag_actions,
        drag_parameters,
    } = extraction;
    let pair = |key: &str, value: String| (key.to_owned(), value);
    let source = record(&[
        ("repository", REPOSITORY.into()),
        ("commit", COMMIT.into()),
        ("version", VERSION.into()),
    ]);
    let enum_entries: Vec<_> = enums
        .iter()
        .map(|(name, members)| {
            let members: Vec<String> = members
                .iter()
                .map(|m| record(&[("name", m.name.clone().into()), ("value", m.value.into())]))
                .collect();
            pair(name, array(&members, 2))
        })
        .collect();
    let config_entries: Vec<String> = config
        .iter()
        .map(|node| property_record(("path", &node.path), &node.property))
        .collect();
    let command_entries: Vec<String> = commands
        .commands
        .iter()
        .map(|command| {
            record(&[
                ("name", command.name.clone().into()),
                ("group", command.group.clone().into()),
                ("shortcut", command.shortcut.clone().into()),
                ("touch", command.touch.clone().into()),
                ("mouse_gesture", command.mouse_gesture.clone().into()),
                ("show_message", command.show_message.into()),
                ("pair_partner", command.pair_partner.clone().into()),
                ("share", command.share.clone().into()),
                ("parameter", command.parameter.clone().into()),
                ("obsolete", command.obsolete.into()),
            ])
        })
        .collect();
    let command_parameter_entries = parameter_entries(&commands.parameters);
    let scheme_entries: Vec<_> = commands
        .input_schemes
        .iter()
        .map(|(scheme, overrides)| {
            let overrides: Vec<_> = overrides
                .iter()
                .map(|(name, keys)| pair(name, Value::from(keys.as_str()).to_string()))
                .collect();
            pair(scheme, object(&overrides, 2))
        })
        .collect();
    let alias_entries: Vec<String> = commands
        .aliases
        .iter()
        .map(|alias| {
            record(&[
                ("from", alias.from.clone().into()),
                ("to", alias.to.clone().into()),
                ("since", alias.since.into()),
            ])
        })
        .collect();
    let drag_entries: Vec<String> = drag_actions
        .iter()
        .filter(|action| action.in_table)
        .map(|action| {
            record(&[
                ("name", action.name.clone().into()),
                ("default_key", action.default_key.clone().into()),
                ("parameter", action.parameter.clone().into()),
            ])
        })
        .collect();
    let drag_parameter_entries = parameter_entries(drag_parameters);
    let document = [
        pair("source", source),
        pair("enums", object(&enum_entries, 1)),
        pair("config", array(&config_entries, 1)),
        pair("commands", array(&command_entries, 1)),
        pair("parameters", object(&command_parameter_entries, 1)),
        pair("input_schemes", object(&scheme_entries, 1)),
        pair("command_aliases", array(&alias_entries, 1)),
        pair("drag_actions", array(&drag_entries, 1)),
        pair("drag_parameters", object(&drag_parameter_entries, 1)),
    ];
    object(&document, 0) + "\n"
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ledger::model::Ledger;

    pub(crate) const ENGLISH: &str = "GoCommand=Go\nGoCommand.Remarks=Moves forward.\nBackCommand=Back\nLeapCommand=Leap\nHopCommand=Hop\nWord.None=None\nScriptOnStartupCommand.Remarks=Runs at launch.\nScriptOnPageEndCommand.Remarks=Runs at the last page.\n";

    pub(crate) const SEED: &str = r#"
        [pending]
        P0 = "phase-1"
        P1 = "phase-2"

        [[enum_rows]]
        namespace = "mode"
        enum = "PageMode"
        qualified = true

        [[enum_rows]]
        namespace = "scheme"
        enum = "InputScheme"
        skip = ["TypeC"]

        [[extra_rows]]
        id = "panel.FilmStrip"
        source = "NeeView/Config/Config.cs"
        expected = "A strip of neighbouring pages."
        [extra_rows.defaults]
        side_panel = false

        [[rules]]
        prefix = ""
        tier = "P2"
        owner = "lt-settings"

        [[rules]]
        group = "Move"
        tier = "P0"
        owner = "lt-core"
    "#;

    pub(crate) fn reference_files() -> Vec<(&'static str, &'static str)> {
        let mut files = commands::tests::files();
        files.extend(
            inventory::tests::files()
                .into_iter()
                .filter(|(path, _)| *path != commands::SCRIPT_COMMAND_SOURCE),
        );
        files.push((config::CONFIG, config::tests::CONFIG_TEXT));
        files
    }

    pub(crate) fn reference() -> Reference {
        Reference {
            tree: SourceTree::from_texts(reference_files()),
            shared: "NoneCommand=@Word.None\n".to_owned(),
            english: ENGLISH.to_owned(),
            license: "MIT License\n\nCopyright (c) 2016-2026 Someone (nee)\n".to_owned(),
        }
    }

    #[test]
    fn generation_is_deterministic_and_covers_every_namespace() {
        let outputs = generate(&reference(), SEED).unwrap();
        assert_eq!(outputs, generate(&reference(), SEED).unwrap());
        assert!(
            outputs.ledger.starts_with("# NeeView 46.3 parity ledger."),
            "{}",
            outputs.ledger
        );
        assert!(
            outputs
                .ledger
                .contains("# Copyright (c) 2016-2026 Someone (nee)\n")
        );
        let ledger: Ledger = toml::from_str(&outputs.ledger).unwrap();
        let ids: Vec<&str> = ledger.rows.iter().map(|row| row.id.as_str()).collect();
        for id in [
            "cmd.Go",
            "cmd.None",
            "cmd.{Name}:{N}",
            "cmd.Script_{FileName}",
            "cmd.Script_OnStartup",
            "cmdalias.Walk",
            "cmdalias.Crawl",
            "cmdalias.GoCommand",
            "cmdpreset.InputScheme.TypeB",
            "cmdpreset.PageReadOrder.LeftToRight",
            "cfg.Book.WideRatio",
            "cfg.Effect",
            "cfg.Effect.IsEnabled",
            "cfg.Pagemark",
            "cfg.Control",
            "cfg.Tittle",
            "mode.PageMode.WidePage",
            "scheme.TypeA",
            "panel.HistoryPanel",
            "panel.FilmStrip",
            "drag.Move",
            "drag.Loupe",
            "api.nv.ShowDialog",
            "api.Book.Path",
            "susie.IRemoteSusiePlugin.Initialize",
            "file.Foldres.json",
            "file.Playlists/*.nvpls",
            "cli.help",
            "cli.paths",
            "cli.protocol",
        ] {
            assert!(ids.contains(&id), "{id} missing from {ids:?}");
        }
        assert!(
            !ids.contains(&"cfg.Book")
                && !ids.contains(&"scheme.TypeC")
                && !ids.contains(&"cfg.Control.IsSelected")
        );
    }

    #[test]
    fn command_rows_carry_bindings_parameters_presets_and_resource_text() {
        let outputs = generate(&reference(), SEED).unwrap();
        let ledger: Ledger = toml::from_str(&outputs.ledger).unwrap();
        let row = |id: &str| ledger.rows.iter().find(|row| row.id == id).unwrap();
        let go = row("cmd.Go");
        assert_eq!(
            (go.expected.as_str(), go.tier.as_str(), go.owner.as_str()),
            ("Go: Moves forward.", "P0", "lt-core")
        );
        assert_eq!(go.status.pending.as_deref(), Some("phase-1"));
        let expected: toml::Table = toml::from_str(
            "name = \"Go\"\ngroup = \"Move\"\nshortcut = \"Left,LeftClick\"\ntouch = \"TouchL1\"\nmouse_gesture = \"L\"\nshow_message = false\n\
             pair_partner = \"Back\"\nparameter = \"Step\"\nshortcut_TypeB = \"Left,WheelDown\"\nparameter_defaults = { IsReverse = true, Size = 10 }",
        )
        .unwrap();
        assert_eq!(go.defaults, expected);
        let back = row("cmd.Back");
        assert_eq!(
            (
                back.expected.as_str(),
                back.defaults["obsolete"].as_bool(),
                back.defaults["cloneable"].as_bool()
            ),
            ("Back", Some(true), Some(false))
        );
        assert_eq!(row("cmd.Leap").defaults["share"].as_str(), Some("Go"));
        assert_eq!(row("cmd.None").defaults["name"].as_str(), Some(""));
        assert_eq!(
            row("cmd.Script_OnPageEnd").expected,
            "The script file named `OnPageEnd` is an event handler, not a cloneable command: Runs at the last page."
        );
        assert_eq!(
            row("cmdalias.Walk").defaults["target_registered"].as_bool(),
            Some(true)
        );
        assert!(
            row("cmdalias.Crawl")
                .expected
                .contains("removed without a replacement")
        );
        assert_eq!(
            row("cmdalias.GoCommand").source,
            commands::SETTING_VALIDATOR
        );
        let preset = row("cmdpreset.PageReadOrder.LeftToRight");
        let pairs: Vec<Vec<&str>> = preset.defaults["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                pair.as_array()
                    .unwrap()
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .collect()
            })
            .collect();
        assert_eq!(pairs, [["Go", "Back"]]);
        assert_eq!(
            row("cmdpreset.InputScheme.TypeB").defaults["shortcuts"]["Back"].as_str(),
            Some("")
        );
    }

    #[test]
    fn setting_rows_state_serialisation_and_defaults() {
        let outputs = generate(&reference(), SEED).unwrap();
        let ledger: Ledger = toml::from_str(&outputs.ledger).unwrap();
        let row = |id: &str| ledger.rows.iter().find(|row| row.id == id).unwrap();
        let ratio = row("cfg.Book.WideRatio");
        assert_eq!(ratio.defaults["default"].as_float(), Some(1.0));
        assert!(
            ratio
                .expected
                .ends_with("`nv.Config`; upstream default `1.0`."),
            "{}",
            ratio.expected
        );
        assert_eq!(
            row("cfg.Book.PageMode").defaults["default"].as_str(),
            Some("WidePage")
        );
        assert_eq!(
            row("cfg.Book.Tree.Child").defaults["nullable"].as_bool(),
            Some(true)
        );
        assert_eq!(
            row("cfg.Effect").defaults["default_expr"].as_str(),
            Some("new EffectConfig()")
        );
        assert!(row("cfg.Effect.IsEnabled").expected.contains("legacy key"));
        assert_eq!(
            row("cfg.Effect.Cache").defaults["json"].as_str(),
            Some("none")
        );
        let pagemark = row("cfg.Pagemark");
        assert_eq!(
            (
                pagemark.defaults["alternative"].as_str(),
                pagemark.defaults["since"].as_integer()
            ),
            (Some("Book"), Some(39))
        );
        assert!(row("cfg.Tittle").expected.contains("maps to `Title`"));
        assert_eq!(
            row("mode.PageMode.WidePage").defaults["value"].as_integer(),
            Some(1)
        );
        assert_eq!(
            row("panel.FilmStrip").defaults["side_panel"].as_bool(),
            Some(false)
        );
        assert_eq!(
            row("drag.Loupe").defaults["bindable"].as_bool(),
            Some(false)
        );
        assert_eq!(
            row("api.nv.ShowDialog").defaults["signatures"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        assert_eq!(
            row("api.Book.Scale").defaults["writable"].as_bool(),
            Some(true)
        );
        assert_eq!(
            row("api.nv.Pagemark").defaults["alternative"].as_str(),
            Some("Book")
        );
        assert_eq!(
            row("file.Pagemark.json").defaults["read_by_46_3"].as_bool(),
            Some(false)
        );
        assert_eq!(
            row("file.Playlists/Default.nvpls").defaults["format"].as_str(),
            Some("NeeView.Playlist/2.0.1")
        );
        assert_eq!(row("cli.help").defaults["short"].as_str(), Some("h"));
        assert_eq!(
            row("cli.protocol").defaults["scheme"].as_str(),
            Some("neeview-open:")
        );
    }

    #[test]
    fn schema_follows_the_importer_contract() {
        let outputs = generate(&reference(), SEED).unwrap();
        assert!(
            outputs.schema.ends_with("}\n")
                && outputs
                    .schema
                    .starts_with("{\n  \"source\": { \"repository\": ")
        );
        let schema: Value = serde_json::from_str(&outputs.schema).unwrap();
        assert_eq!(
            schema["source"],
            json!({ "repository": REPOSITORY, "commit": COMMIT, "version": VERSION })
        );
        assert_eq!(
            schema["enums"]["PageMode"],
            json!([{ "name": "SinglePage", "value": 0 }, { "name": "WidePage", "value": 1 }])
        );
        assert_eq!(
            schema["config"][1],
            json!({ "path": "Book.WideRatio", "type": "double", "kind": "double", "enum": null, "nullable": false,
                    "default": 1.0, "default_expr": "1.0", "json": "rw", "obsolete": null })
        );
        assert_eq!(schema["config"][3]["enum"], "PageMode");
        assert_eq!(
            schema["config"][14]["obsolete"],
            json!({ "alternative": "Title", "since": 39, "forwards_to": "Title", "forwards_null": "keep" })
        );
        assert_eq!(
            schema["commands"][0],
            json!({ "name": "Go", "group": "Move", "shortcut": "Left,LeftClick", "touch": "TouchL1", "mouse_gesture": "L",
                    "show_message": false, "pair_partner": "Back", "share": null, "parameter": "Step", "obsolete": false })
        );
        assert_eq!(schema["commands"].as_array().map(Vec::len), Some(4));
        assert_eq!(
            schema["parameters"]["Step"]["class"],
            "StepCommandParameter"
        );
        assert_eq!(
            schema["parameters"]["Step"]["properties"][1]["name"],
            "Size"
        );
        assert_eq!(
            schema["input_schemes"],
            json!({ "TypeA": {}, "TypeB": { "Go": "Left,WheelDown", "Back": "" } })
        );
        assert_eq!(
            schema["command_aliases"][1],
            json!({ "from": "Crawl", "to": null, "since": 39 })
        );
        assert_eq!(
            schema["drag_actions"],
            json!([
                { "name": "Move", "default_key": "LeftButton", "parameter": "MoveDragActionParameter" },
                { "name": "Gesture", "default_key": "RightButton", "parameter": null },
                { "name": "Other", "default_key": "", "parameter": null }
            ])
        );
        assert_eq!(
            schema["drag_parameters"]["MoveScale"]["class"],
            "MoveScaleDragActionParameter"
        );
        assert_eq!(
            schema["drag_parameters"]["Move"]["class"],
            "MoveDragActionParameter"
        );
        assert_eq!(
            schema["drag_parameters"]["Sensitive"]["class"],
            "SensitiveDragActionParameter"
        );
        let move_scale_props: Vec<&str> = schema["drag_parameters"]["MoveScale"]["properties"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(move_scale_props, ["Sensitivity", "IsInertiaEnabled"]);
        let keys: Vec<&String> = schema.as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 9);
        let order = [
            "\"source\"",
            "\"enums\"",
            "\"config\"",
            "\"commands\"",
            "\"parameters\"",
            "\"input_schemes\"",
            "\"command_aliases\"",
            "\"drag_actions\"",
            "\"drag_parameters\"",
        ];
        let positions: Vec<usize> = order
            .iter()
            .map(|key| outputs.schema.find(&format!("\n  {key}: ")).unwrap())
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn missing_resources_sources_and_seed_coverage_fail_generation() {
        let mut broken = reference();
        broken.english = ENGLISH.replace("HopCommand=Hop\n", "");
        assert_eq!(
            generate(&broken, SEED).unwrap_err().to_string(),
            "text resource `HopCommand` not found in NeeView/Languages"
        );
        broken.english = ENGLISH.replace("ScriptOnStartupCommand.Remarks", "Other");
        assert!(
            generate(&broken, SEED)
                .unwrap_err()
                .to_string()
                .contains("ScriptOnStartupCommand.Remarks")
        );
        let mut unlicensed = reference();
        unlicensed.license = "MIT License".to_owned();
        assert_eq!(
            generate(&unlicensed, SEED).unwrap_err().to_string(),
            "no `Copyright` line in LICENSE.md"
        );
        let bad_source = SEED.replace("NeeView/Config/Config.cs", "NeeView/Absent.cs");
        assert_eq!(
            generate(&reference(), &bad_source).unwrap_err().to_string(),
            "seed row `panel.FilmStrip` cites `NeeView/Absent.cs`, which is not a scanned upstream file"
        );
        let uncovered = SEED.replace("prefix = \"\"", "prefix = \"cmd.\"");
        assert!(
            generate(&reference(), &uncovered)
                .unwrap_err()
                .to_string()
                .contains("has no seed rule that sets `tier`")
        );
        let unknown_enum = SEED.replace("enum = \"PageMode\"", "enum = \"Absent\"");
        assert!(
            generate(&reference(), &unknown_enum)
                .unwrap_err()
                .to_string()
                .contains("type `Absent`")
        );
        assert!(
            generate(&reference(), "rules = 3")
                .unwrap_err()
                .to_string()
                .starts_with("seed: ")
        );
    }

    #[test]
    fn reference_loads_sources_resources_and_licence_from_a_checkout() {
        let root = std::env::temp_dir().join(format!("xtask-reference-{}", std::process::id()));
        fs::create_dir_all(root.join("NeeView/Languages")).unwrap();
        fs::create_dir_all(root.join("NeeView.Susie")).unwrap();
        fs::write(root.join("NeeView/A.cs"), "class A { }").unwrap();
        assert!(matches!(Reference::load(&root), Err(ScanError::Io { .. })));
        fs::write(root.join("NeeView/Languages/en.restext"), "A=b\n").unwrap();
        fs::write(root.join("NeeView/Languages/shared.restext"), "S=@A\n").unwrap();
        fs::write(root.join("LICENSE.md"), "Copyright x\n").unwrap();
        let loaded = Reference::load(&root).unwrap();
        assert_eq!(
            (
                loaded.english.as_str(),
                loaded.license.as_str(),
                loaded.tree.find("A").len()
            ),
            ("A=b\n", "Copyright x\n", 1)
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
