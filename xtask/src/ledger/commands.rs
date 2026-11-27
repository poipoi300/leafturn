//! The upstream command table: registered commands, parameters, presets and aliases.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::csharp::decl::{self, MemberKind};
use crate::csharp::lexer::Source;
use crate::csharp::{ScanError, SourceTree};

use super::inventory::literal_constant;
use super::props::{self, Enums, JsonAccess, Kind, Property};

/// File that registers the built-in commands.
pub const COMMAND_TABLE: &str = "NeeView/Command/CommandTable.cs";
/// File that lists the polymorphic command parameter types.
pub const COMMAND_PARAMETERS: &str = "NeeView/Command/CommandParameters.cs";
/// File that migrates command names from older save data.
pub const SETTING_VALIDATOR: &str = "NeeView/SaveData/UserSettingValidator.cs";
/// File that names script commands and events.
pub const SCRIPT_COMMAND_SOURCE: &str = "NeeView/Script/ScriptCommandSource.cs";

/// One command class with the defaults its constructor sets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Command {
    /// Command name: the class name without `Command`, or the literal the constructor passes to `base`.
    pub name: String,
    /// Declaring file.
    pub source: String,
    /// `CommandGroup` member.
    pub group: String,
    /// Default shortcut keys, comma separated.
    pub shortcut: String,
    /// Default touch areas, comma separated.
    pub touch: String,
    /// Default mouse gesture as direction letters.
    pub mouse_gesture: String,
    /// Whether execution shows a message by default.
    pub show_message: bool,
    /// Command a reversed binding runs instead.
    pub pair_partner: Option<String>,
    /// Command whose parameter instance this command shares.
    pub share: Option<String>,
    /// Key into [`Commands::parameters`].
    pub parameter: Option<String>,
    /// Whether the class is `[Obsolete]`.
    pub obsolete: bool,
    /// Whether the constructor turns cloning off.
    pub cloneable: bool,
}

/// One polymorphic command parameter type.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    /// C# class name.
    pub class: String,
    /// Declaring file.
    pub source: String,
    /// JSON-visible properties, base classes first.
    pub properties: Vec<Property>,
}

/// A retired command name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alias {
    /// Retired name.
    pub from: String,
    /// Replacement, when upstream names one.
    pub to: Option<String>,
    /// Upstream major version that retired the name.
    pub since: i64,
    /// Upstream list the entry came from.
    pub list: String,
}

/// Everything extracted from the command table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Commands {
    /// Registered commands in table order.
    pub commands: Vec<Command>,
    /// The unbound slot, which is not registered in the table.
    pub none: Command,
    /// Parameter types by `$type` discriminator, in converter order.
    pub parameters: Vec<(String, Parameter)>,
    /// Shortcut overrides by `InputScheme` member, in source order.
    pub input_schemes: Vec<(String, Vec<(String, String)>)>,
    /// The two gesture names the left-to-right preset swaps inside paired shortcuts.
    pub swapped_gestures: (String, String),
    /// Retired names, deduplicated.
    pub aliases: Vec<Alias>,
    /// Script event file names in source order.
    pub script_events: Vec<String>,
    /// Prefix of script command names.
    pub script_prefix: String,
    /// Separator between a command name and its clone number.
    pub clone_separator: String,
}

struct Assignment<'a> {
    field: String,
    source: &'a Source,
    value: Range<usize>,
}

fn missing(construct: &str, scope: &str) -> ScanError {
    ScanError::Missing {
        construct: construct.to_owned(),
        scope: scope.to_owned(),
    }
}

/// Assignments `this.X = ...;` or `X = ...;` made by the constructor of `class`
/// that takes `arity` arguments, constructors it chains to first.
fn constructor_assignments<'a>(
    tree: &'a SourceTree,
    class: &str,
    arity: usize,
    out: &mut Vec<Assignment<'a>>,
) -> Result<(), ScanError> {
    let parts = props::class_parts(tree, class)?;
    if parts.is_empty() {
        return Ok(());
    }
    let base = props::base_class(tree, &parts)?;
    let mut constructor = None;
    for part in &parts {
        for member in part.members()? {
            let params = member
                .params
                .clone()
                .map_or(0, |params| decl::split_commas(part.source, params).len());
            if member.kind == MemberKind::Constructor && !member.has("static") && params == arity {
                constructor = Some((part.source, member));
            }
        }
    }
    let Some((source, constructor)) = constructor else {
        return match (arity, base) {
            (0, Some(base)) => constructor_assignments(tree, &base, 0, out),
            (0, None) => Ok(()),
            _ => Err(missing(
                &format!("constructor with {arity} parameters"),
                &format!("class `{class}`"),
            )),
        };
    };
    let chained = constructor
        .chained
        .clone()
        .map(|(target, args)| (target, decl::split_commas(source, args).len()));
    match (chained, base) {
        (Some((target, count)), _) if target == "this" => {
            constructor_assignments(tree, class, count, out)?
        }
        (Some((_, count)), Some(base)) => constructor_assignments(tree, &base, count, out)?,
        (None, Some(base)) => constructor_assignments(tree, &base, 0, out)?,
        _ => {}
    }
    let body = constructor.body.unwrap_or_default();
    let mut start = body.start;
    while start < body.end {
        let end = source
            .find_at_depth_zero(start..body.end, &[";"])
            .unwrap_or(body.end);
        let name_at = if source.is(start, "this") && source.is(start + 1, ".") {
            start + 2
        } else {
            start
        };
        if source.is_ident(name_at) && source.is(name_at + 1, "=") {
            out.push(Assignment {
                field: source.text_of(name_at).to_owned(),
                source,
                value: name_at + 2..end,
            });
        }
        start = end + 1;
    }
    Ok(())
}

fn first_string(source: &Source, range: Range<usize>) -> Option<String> {
    range.clone().find_map(|index| source.string_value(index))
}

/// The text of a gesture initialiser: `new T("...")`, or `T.Empty`.
fn gesture(assignment: &Assignment<'_>) -> Result<String, ScanError> {
    let Assignment {
        source,
        value,
        field,
    } = assignment;
    if let Some(text) = first_string(source, value.clone()) {
        return Ok(text);
    }
    if source.is(value.end - 1, "Empty") {
        return Ok(String::new());
    }
    Err(source.error(
        value.start,
        &format!("`{field}` is neither a string nor Empty"),
    ))
}

/// `new X(...)` class names inside the collection initialiser that follows `new List<element>()`.
fn listed_classes(
    source: &Source,
    body: Range<usize>,
    element: &str,
) -> Result<Vec<(String, Range<usize>)>, ScanError> {
    let open = body.clone().find(|index| {
        source.is(*index, "List")
            && source.is(index + 2, element)
            && source.is(index + 4, "(")
            && source.is(index + 6, "{")
    });
    let open = open
        .ok_or_else(|| source.error(body.start, &format!("no `new List<{element}>() {{`")))?
        + 6;
    let close = source.matching(open, body.end)?;
    let mut classes = Vec::new();
    for index in open..close {
        if source.is(index, "new") && source.is_ident(index + 1) && source.is(index + 2, "(") {
            let args_end = source.matching(index + 2, close)? - 1;
            classes.push((source.text_of(index + 1).to_owned(), index + 3..args_end));
        }
    }
    Ok(classes)
}

fn command(
    tree: &SourceTree,
    class: &str,
    known: &[(String, Parameter)],
) -> Result<Command, ScanError> {
    tree.require(class)?;
    let parts = props::class_parts(tree, class)?;
    let part = *parts
        .first()
        .ok_or_else(|| missing(&format!("class `{class}`"), "the reference tree"))?;
    let derived = class
        .strip_suffix("Command")
        .ok_or_else(|| missing("`Command` suffix", &format!("class `{class}`")))?;
    let constructors = part
        .members()?
        .into_iter()
        .filter(|member| member.kind == MemberKind::Constructor);
    let explicit = constructors
        .filter_map(|member| member.chained)
        .find_map(|(target, args)| {
            (target == "base" && args.len() == 1)
                .then(|| part.source.string_value(args.start))
                .flatten()
        });
    let mut assignments = Vec::new();
    constructor_assignments(tree, class, 0, &mut assignments)?;
    let mut command = Command {
        name: explicit.unwrap_or_else(|| derived.to_owned()),
        source: part.source.path.clone(),
        obsolete: part.decl.attrs.iter().any(|attr| attr.name == "Obsolete"),
        cloneable: true,
        ..Command::default()
    };
    for assignment in &assignments {
        let Assignment {
            source,
            value,
            field,
        } = assignment;
        let flag = || match source.slice(value.clone()).as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(source.error(
                value.start,
                &format!("`{field}` is `{other}`, not a boolean literal"),
            )),
        };
        match field.as_str() {
            "Group" => {
                let key = first_string(source, value.clone());
                let group = key
                    .as_deref()
                    .and_then(|key| key.strip_prefix("CommandGroup."));
                command.group = group
                    .ok_or_else(|| source.error(value.start, "Group is not a CommandGroup key"))?
                    .to_owned();
            }
            "ShortCutKey" => command.shortcut = gesture(assignment)?,
            "TouchGesture" => command.touch = gesture(assignment)?,
            "MouseGesture" => command.mouse_gesture = gesture(assignment)?,
            "IsShowMessage" => command.show_message = flag()?,
            "IsCloneable" => command.cloneable = flag()?,
            "PairPartner" => command.pair_partner = first_string(source, value.clone()),
            "ParameterSource" => {
                let class = value
                    .clone()
                    .find(|index| source.is(*index, "new") && source.is(index - 1, "("));
                let class = class.map(|index| source.text_of(index + 1));
                let class = class.ok_or_else(|| {
                    source.error(value.start, "ParameterSource without a parameter type")
                })?;
                let key = known
                    .iter()
                    .find(|(_, parameter)| parameter.class == class)
                    .map(|(key, _)| key.clone());
                let scope = format!("the known types of {COMMAND_PARAMETERS}");
                command.parameter =
                    Some(key.ok_or_else(|| missing(&format!("parameter type `{class}`"), &scope))?);
            }
            _ => {}
        }
    }
    if command.group.is_empty() {
        return Err(missing(
            "Group assignment",
            &format!("the constructors of `{class}`"),
        ));
    }
    Ok(command)
}

/// Extracts the command table. Fails when an anchor construct is absent.
pub fn extract(tree: &SourceTree, enums: &mut Enums) -> Result<Commands, ScanError> {
    let mut result = Commands {
        parameters: parameters(tree, enums)?,
        ..Commands::default()
    };
    let table = tree.require_in(COMMAND_TABLE, "CommandTable")?;
    let source = table.source;
    let members = table.members()?;
    let method = |name: &str| {
        let found = members
            .iter()
            .find(|member| member.kind == MemberKind::Method && member.name == name);
        found
            .and_then(|member| member.body.clone())
            .ok_or_else(|| missing(&format!("method `{name}`"), COMMAND_TABLE))
    };

    let init = method("InitializeCommandTable")?;
    for (class, _) in listed_classes(source, init.clone(), "CommandElement")? {
        result
            .commands
            .push(command(tree, &class, &result.parameters)?);
    }
    for index in init.clone().filter(|index| source.is(*index, "SetShare")) {
        let pair = index
            .checked_sub(3)
            .and_then(|from| Some((source.string_value(from)?, source.string_value(index + 4)?)));
        let (from, to) =
            pair.ok_or_else(|| source.error(index, "SetShare without two literal command names"))?;
        let sharer = result
            .commands
            .iter_mut()
            .find(|command| command.name == from);
        sharer
            .ok_or_else(|| {
                missing(
                    &format!("command `{from}` named by SetShare"),
                    COMMAND_TABLE,
                )
            })?
            .share = Some(to);
    }
    for index in init
        .clone()
        .filter(|index| source.is(*index, "ObsoleteCommandItem") && source.is(index - 1, "new"))
    {
        let args = decl::split_commas(source, index + 2..source.matching(index + 1, init.end)? - 1);
        let list = (init.start..index)
            .rev()
            .find(|at| source.is(*at, "var"))
            .map(|at| source.text_of(at + 1));
        let fields = match args.as_slice() {
            [from, to, since] => source
                .string_value(from.start)
                .zip(source.slice(since.clone()).parse().ok())
                .map(|(from, since)| Alias {
                    from,
                    to: source.string_value(to.start),
                    since,
                    list: list.unwrap_or("").to_owned(),
                }),
            _ => None,
        };
        result.aliases.push(fields.ok_or_else(|| {
            source.error(
                index,
                "ObsoleteCommandItem needs (name, name or null, version)",
            )
        })?);
    }
    result.none = command(tree, "NoneCommand", &result.parameters)?;

    let presets = method("CreateDefaultMemento")?;
    let mut scheme = None;
    for index in presets.clone() {
        if source.is(index, "case") && source.is(index + 1, "InputScheme") {
            result
                .input_schemes
                .push((source.text_of(index + 3).to_owned(), Vec::new()));
            scheme = result.input_schemes.last_mut();
        } else if source.is(index, "break") || source.is(index, "if") {
            scheme = None;
        } else if let (Some((_, overrides)), true) = (&mut scheme, source.is(index, "ShortCutKey"))
        {
            let pair = index
                .checked_sub(3)
                .and_then(|at| Some((source.string_value(at)?, source.string_value(index + 2)?)));
            overrides.push(pair.ok_or_else(|| {
                source.error(
                    index,
                    "preset shortcut is not `memento[\"X\"].ShortCutKey = \"...\"`",
                )
            })?);
        }
    }
    let swap = presets
        .clone()
        .find(|index| source.is(*index, "ReplaceSwap"));
    let swap = swap.and_then(|index| {
        Some((
            source.string_value(index + 2)?,
            source.string_value(index + 4)?,
        ))
    });
    result.swapped_gestures = swap.ok_or_else(|| {
        missing(
            "ReplaceSwap(\"a\", \"b\", ...) in `CreateDefaultMemento`",
            COMMAND_TABLE,
        )
    })?;
    if result.input_schemes.is_empty() {
        return Err(missing(
            "`case InputScheme.X:` in `CreateDefaultMemento`",
            COMMAND_TABLE,
        ));
    }

    rename_maps(tree, &mut result.aliases)?;
    script_names(tree, &mut result)?;
    Ok(result)
}

fn parameters(tree: &SourceTree, enums: &mut Enums) -> Result<Vec<(String, Parameter)>, ScanError> {
    extract_polymorphic_parameters(
        tree,
        enums,
        COMMAND_PARAMETERS,
        "JsonCommandParameterConverter",
    )
}

/// Extracts polymorphic parameter types listed in a `PolymorphicDiffJsonConverter`
/// (`_knownTypes` + `_typeNamePostfix`), verifying every value-typed rw property
/// has a resolvable literal default.
pub(crate) fn extract_polymorphic_parameters(
    tree: &SourceTree,
    enums: &mut Enums,
    path: &str,
    converter_class: &str,
) -> Result<Vec<(String, Parameter)>, ScanError> {
    let converter = tree.require_in(path, converter_class)?;
    let source = converter.source;
    let members = converter.members()?;
    let field = |name: &str| {
        members
            .iter()
            .find(|member| member.name == name)
            .and_then(|member| member.init.clone())
    };
    let known = field("_knownTypes").ok_or_else(|| missing("field `_knownTypes`", path))?;
    let postfix = field("_typeNamePostfix").and_then(|init| source.string_value(init.start));
    let postfix = postfix.ok_or_else(|| missing("string constant `_typeNamePostfix`", path))?;
    let mut found = Vec::new();
    for index in known.filter(|index| source.is(*index, "typeof")) {
        let class = source.text_of(index + 2).to_owned();
        let key = class.strip_suffix(&postfix).unwrap_or(&class).to_owned();
        let declared = tree.require(&class)?;
        let properties = props::properties(tree, enums, &class)?;
        // The importer rebuilds a sparse parameter from these defaults, so a
        // value-typed property without one would be imported as null.
        let unresolved = properties.iter().find(|property| {
            property.default.is_none()
                && !property.nullable
                && property.json != JsonAccess::None
                && !matches!(property.kind, Kind::Object | Kind::Opaque)
        });
        if let Some(property) = unresolved {
            return Err(missing(
                &format!("a resolvable default for `{class}.{}`", property.name),
                &declared[0].source.path,
            ));
        }
        let parameter = Parameter {
            source: declared[0].source.path.clone(),
            properties,
            class,
        };
        found.push((key, parameter));
    }
    if found.is_empty() {
        return Err(missing("typeof(...) entries in `_knownTypes`", path));
    }
    Ok(found)
}

/// Adds `RenameMap_<major>_...` entries that the obsolete lists do not already carry.
fn rename_maps(tree: &SourceTree, aliases: &mut Vec<Alias>) -> Result<(), ScanError> {
    let validator = tree.require_in(SETTING_VALIDATOR, "CommandNameValidator")?;
    let source = validator.source;
    let mut maps = 0;
    for member in validator.members()? {
        let Some(version) = member.name.strip_prefix("RenameMap_") else {
            continue;
        };
        let since: Option<i64> = version
            .split('_')
            .next()
            .and_then(|major| major.parse().ok());
        let since = since.ok_or_else(|| missing("major version in the map name", &member.name))?;
        let init = member
            .init
            .ok_or_else(|| missing("initialiser", &member.name))?;
        maps += 1;
        for index in init.filter(|index| {
            source.is(*index, "[") && source.is(index + 2, "]") && source.is(index + 3, "=")
        }) {
            let pair = source
                .string_value(index + 1)
                .zip(source.string_value(index + 4));
            let (from, to) = pair
                .ok_or_else(|| source.error(index, "rename entry is not `[\"old\"] = \"new\"`"))?;
            match aliases.iter().find(|alias| alias.from == from) {
                Some(existing) if existing.to.as_deref() == Some(&to) => {}
                Some(existing) => {
                    let construct = format!(
                        "one replacement for `{from}` (`{:?}` and `{to}`)",
                        existing.to
                    );
                    return Err(missing(&construct, SETTING_VALIDATOR));
                }
                None => aliases.push(Alias {
                    from,
                    to: Some(to),
                    since,
                    list: member.name.clone(),
                }),
            }
        }
    }
    if maps == 0 {
        return Err(missing("`RenameMap_*` properties", SETTING_VALIDATOR));
    }
    Ok(())
}

fn script_names(tree: &SourceTree, result: &mut Commands) -> Result<(), ScanError> {
    let script_source = tree.require_in(SCRIPT_COMMAND_SOURCE, "ScriptCommandSource")?;
    for member in script_source.members()? {
        let event = member.name.starts_with("On")
            && member.name.ends_with("Filename")
            && member.has("const");
        if let (true, Some(init)) = (event, member.init) {
            let name = script_source.source.string_value(init.start);
            result.script_events.push(name.ok_or_else(|| {
                missing(
                    &format!("string constant `{}`", member.name),
                    SCRIPT_COMMAND_SOURCE,
                )
            })?);
        }
    }
    if result.script_events.is_empty() {
        return Err(missing("`On*Filename` constants", SCRIPT_COMMAND_SOURCE));
    }
    result.script_prefix = literal_constant(
        tree,
        "NeeView/Command/Commands/ScriptCommand.cs",
        "ScriptCommand",
        "Prefix",
    )?;
    result.clone_separator = literal_constant(
        tree,
        "NeeView/Command/CommandNameSource.cs",
        "CommandNameSource",
        "Separator",
    )?;
    Ok(())
}

/// Upstream text resources: the shared file overlaid by one language.
#[derive(Debug)]
pub struct Texts<'a> {
    values: BTreeMap<&'a str, &'a str>,
}

impl<'a> Texts<'a> {
    /// Reads `Key=Value` lines; `language` entries replace `shared` ones.
    pub fn new(shared: &'a str, language: &'a str) -> Self {
        let lines = shared.lines().chain(language.lines());
        Self {
            values: lines
                .filter_map(|line| line.trim_end_matches('\r').split_once('='))
                .collect(),
        }
    }

    /// The text for `key` with `@Other.Key` references expanded.
    pub fn get(&self, key: &str) -> Option<String> {
        self.values.get(key).map(|value| self.expand(value, 0))
    }

    fn expand(&self, value: &str, depth: usize) -> String {
        let mut out = String::new();
        let mut rest = value;
        while let Some(at) = rest.find('@') {
            out.push_str(&rest[..at]);
            let reference = &rest[at + 1..];
            let name = reference.strip_prefix('#').unwrap_or(reference);
            let len = name
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
                .unwrap_or(name.len());
            let key = name[..len].trim_end_matches('.');
            match self
                .values
                .get(key)
                .filter(|_| depth < 8 && !key.is_empty())
            {
                Some(target) => {
                    out.push_str(&self.expand(target, depth + 1));
                    rest = &name[key.len()..];
                }
                None => {
                    out.push('@');
                    rest = reference;
                }
            }
        }
        out + rest
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const TABLE: &str = r#"
        public enum InputScheme { TypeA, TypeB, TypeC };
        public partial class CommandTable {
            private void InitializeCommandTable() {
                var list = new List<CommandElement>() {
                    new GoCommand(),
                    new BackCommand(),
                    new LeapCommand(),
                    new HopCommand(),
                };
                _elements = list.ToDictionary(e => e.Name);
                _elements["Leap"].SetShare(_elements["Go"]);
                var alternativeCommands = new List<ObsoleteCommandItem>() {
                    new ObsoleteCommandItem("Walk", "Go", 46),
                };
                var obsoleteCommands = new List<ObsoleteCommandItem>() {
                    new ObsoleteCommandItem("Crawl", null, 39),
                };
            }
            private CommandCollection CreateDefaultMemento(InputScheme inputScheme, PageReadOrder pageReadOrder) {
                var memento = _baseCollection.Clone();
                switch (inputScheme) {
                    case InputScheme.TypeA:
                        break;
                    case InputScheme.TypeB:
                        memento["Go"].ShortCutKey = "Left,WheelDown";
                        memento["Back"].ShortCutKey = "";
                        break;
                }
                if (pageReadOrder != PageReadOrder.RightToLeft) {
                    memento[pair.Key].ShortCutKey = ReplaceSwapWheelGesture(memento[pair.Value].ShortCutKey);
                }
                return memento;
                static string? ReplaceSwapWheelGesture(string? s) { return s?.ReplaceSwap("WheelUp", "WheelDown", "****"); }
            }
        }
    "#;

    pub(crate) const COMMANDS: &str = r#"
        public class GoCommand : CommandElement {
            public GoCommand() {
                this.Group = TextResources.GetString("CommandGroup.Move");
                this.ShortCutKey = new ShortcutKey("Left,LeftClick");
                this.TouchGesture = new TouchGesture("TouchL1");
                this.MouseGesture = new MouseSequence("L");
                this.IsShowMessage = false;
                this.PairPartner = "Back";
                this.ParameterSource = new CommandParameterSource(new StepCommandParameter());
            }
        }
        [Obsolete]
        public class BackCommand : CommandElement {
            public BackCommand() {
                this.Group = TextResources.GetString("CommandGroup.Move");
                this.ShortCutKey = ShortcutKey.Empty;
                this.IsShowMessage = true;
                this.IsCloneable = false;
                this.PairPartner = "Go";
            }
        }
        public class LeapCommand : HopCommand { public LeapCommand() : base(+1) { } }
        public class HopCommand : CommandElement {
            public HopCommand() : this(-1) { }
            protected HopCommand(int offset) {
                _offset = offset;
                this.Group = TextResources.GetString("CommandGroup.Jump");
                this.ParameterSource = new CommandParameterSource(new ReversibleCommandParameter()) { Obsolete = true };
            }
        }
        public class NoneCommand : CommandElement {
            public NoneCommand() : base("") { this.Group = TextResources.GetString("CommandGroup.None"); }
        }
    "#;

    pub(crate) const PARAMETERS: &str = r#"
        public partial class ReversibleCommandParameter : CommandParameter {
            private bool _isReverse = true;
            public bool IsReverse { get => _isReverse; set => SetProperty(ref _isReverse, value); }
        }
        public partial class StepCommandParameter : ReversibleCommandParameter {
            private int _size = 10;
            public int Size { get { return _size; } set { _size = value; } }
        }
        public sealed class JsonCommandParameterConverter {
            private const string _typeNamePostfix = "CommandParameter";
            private readonly static JsonDerivedTypeData[] _knownTypes = [
                new(typeof(ReversibleCommandParameter)),
                new(typeof(StepCommandParameter)),
            ];
        }
    "#;

    pub(crate) const VALIDATOR: &str = r#"
        public static class CommandNameValidator {
            public static Dictionary<string, string> RenameMap_38_0_0 { get; } = new Dictionary<string, string>() {
                ["GoCommand"] = "Go",
            };
            public static Dictionary<string, string> RenameMap_46_0_0 { get; } = new Dictionary<string, string>() {
                ["Walk"] = "Go",
            };
        }
    "#;

    pub(crate) const SCRIPT_SOURCE: &str = r#"
        public partial class ScriptCommandSource {
            public const string Extension = ".nvjs";
            public const string OnStartupFilename = "OnStartup";
            public const string OnPageEndFilename = "OnPageEnd";
        }
    "#;

    pub(crate) const NAME_SOURCE: &str =
        "public sealed class CommandNameSource { public static readonly char Separator = ':'; }";

    pub(crate) fn files() -> Vec<(&'static str, &'static str)> {
        vec![
            (COMMAND_TABLE, TABLE),
            ("NeeView/Command/Commands/Commands.cs", COMMANDS),
            (COMMAND_PARAMETERS, PARAMETERS),
            (SETTING_VALIDATOR, VALIDATOR),
            (SCRIPT_COMMAND_SOURCE, SCRIPT_SOURCE),
            (
                "NeeView/Command/Commands/ScriptCommand.cs",
                "public class ScriptCommand { public const string Prefix = \"Script_\"; }",
            ),
            ("NeeView/Command/CommandNameSource.cs", NAME_SOURCE),
        ]
    }

    fn extracted() -> Commands {
        extract(&SourceTree::from_texts(files()), &mut Enums::new()).unwrap()
    }

    #[test]
    fn commands_keep_table_order_and_constructor_defaults() {
        let found = extracted();
        let names: Vec<_> = found.commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Go", "Back", "Leap", "Hop"]);
        let go = &found.commands[0];
        assert_eq!(
            (go.group.as_str(), go.shortcut.as_str(), go.touch.as_str()),
            ("Move", "Left,LeftClick", "TouchL1")
        );
        assert_eq!(
            (
                go.mouse_gesture.as_str(),
                go.show_message,
                go.pair_partner.as_deref()
            ),
            ("L", false, Some("Back"))
        );
        assert_eq!(
            (go.parameter.as_deref(), go.obsolete, go.cloneable),
            (Some("Step"), false, true)
        );
        assert_eq!(go.source, "NeeView/Command/Commands/Commands.cs");
        let back = &found.commands[1];
        assert_eq!(
            (
                back.shortcut.as_str(),
                back.show_message,
                back.obsolete,
                back.cloneable
            ),
            ("", true, true, false)
        );
    }

    #[test]
    fn chained_constructors_supply_inherited_defaults_and_shares_are_attached() {
        let found = extracted();
        let leap = &found.commands[2];
        assert_eq!(
            (
                leap.group.as_str(),
                leap.parameter.as_deref(),
                leap.share.as_deref()
            ),
            ("Jump", Some("Reversible"), Some("Go"))
        );
        assert_eq!(found.commands[3].group, "Jump");
        assert_eq!(
            (found.none.name.as_str(), found.none.group.as_str()),
            ("", "None")
        );
    }

    #[test]
    fn parameters_presets_aliases_and_script_names_are_extracted() {
        let found = extracted();
        let keys: Vec<_> = found
            .parameters
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(keys, ["Reversible", "Step"]);
        let step: Vec<_> = found.parameters[1]
            .1
            .properties
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(step, ["IsReverse", "Size"]);
        let overrides = vec![
            ("Go".to_owned(), "Left,WheelDown".to_owned()),
            ("Back".to_owned(), String::new()),
        ];
        assert_eq!(
            found.input_schemes,
            [
                ("TypeA".to_owned(), Vec::new()),
                ("TypeB".to_owned(), overrides)
            ]
        );
        assert_eq!(
            found.swapped_gestures,
            ("WheelUp".to_owned(), "WheelDown".to_owned())
        );
        let aliases: Vec<_> = found
            .aliases
            .iter()
            .map(|a| (a.from.as_str(), a.to.as_deref(), a.since, a.list.as_str()))
            .collect();
        assert_eq!(
            aliases,
            [
                ("Walk", Some("Go"), 46, "alternativeCommands"),
                ("Crawl", None, 39, "obsoleteCommands"),
                ("GoCommand", Some("Go"), 38, "RenameMap_38_0_0")
            ]
        );
        assert_eq!(found.script_events, ["OnStartup", "OnPageEnd"]);
        assert_eq!(
            (found.script_prefix.as_str(), found.clone_separator.as_str()),
            ("Script_", ":")
        );
    }

    fn error_with(path: &str, from: &str, to: &str) -> String {
        let patched: Vec<(&str, String)> = files()
            .into_iter()
            .map(|(name, text)| {
                (
                    name,
                    if name == path {
                        text.replace(from, to)
                    } else {
                        text.to_owned()
                    },
                )
            })
            .collect();
        assert!(
            patched.iter().zip(files()).any(|(new, old)| new.1 != old.1),
            "{from}"
        );
        let tree =
            SourceTree::from_texts(patched.iter().map(|(name, text)| (*name, text.as_str())));
        extract(&tree, &mut Enums::new()).unwrap_err().to_string()
    }

    #[test]
    fn missing_anchors_are_named_in_the_error() {
        let commands = "NeeView/Command/Commands/Commands.cs";
        for (path, from, to, expected) in [
            (
                COMMAND_TABLE,
                "InitializeCommandTable",
                "Init",
                "method `InitializeCommandTable`",
            ),
            (
                COMMAND_TABLE,
                "new List<CommandElement>()",
                "new Bag()",
                "no `new List<CommandElement>() {`",
            ),
            (
                COMMAND_TABLE,
                "_elements[\"Go\"])",
                "other)",
                "SetShare without two literal command names",
            ),
            (
                COMMAND_TABLE,
                "_elements[\"Leap\"].SetShare",
                "_elements[\"Fly\"].SetShare",
                "command `Fly` named by SetShare",
            ),
            (
                COMMAND_TABLE,
                "(\"Crawl\", null, 39)",
                "(\"Crawl\")",
                "ObsoleteCommandItem needs",
            ),
            (
                COMMAND_TABLE,
                "case InputScheme",
                "case Scheme",
                "`case InputScheme.X:`",
            ),
            (COMMAND_TABLE, "ReplaceSwap(", "Swap(", "ReplaceSwap"),
            (
                COMMAND_TABLE,
                "memento[\"Go\"].ShortCutKey = \"Left,WheelDown\"",
                "x.ShortCutKey = y",
                "preset shortcut",
            ),
            (
                COMMAND_TABLE,
                "new HopCommand(),",
                "new AbsentCommand(),",
                "type `AbsentCommand`",
            ),
            (
                commands,
                "CommandGroup.Move",
                "Other.Move",
                "Group is not a CommandGroup key",
            ),
            (
                commands,
                "this.Group = TextResources.GetString(\"CommandGroup.Jump\");",
                "",
                "Group assignment",
            ),
            (
                commands,
                "new ShortcutKey(\"Left,LeftClick\")",
                "Keys.Compute()",
                "neither a string nor Empty",
            ),
            (
                commands,
                "this.IsShowMessage = false;",
                "this.IsShowMessage = flag;",
                "not a boolean literal",
            ),
            (
                commands,
                "new CommandParameterSource(new StepCommandParameter())",
                "source",
                "ParameterSource without a parameter type",
            ),
            (
                commands,
                "new StepCommandParameter()",
                "new OtherCommandParameter()",
                "parameter type `OtherCommandParameter`",
            ),
            (
                commands,
                ": base(+1)",
                ": base(1, 2)",
                "constructor with 2 parameters",
            ),
            (
                COMMAND_PARAMETERS,
                "_knownTypes",
                "_types",
                "field `_knownTypes`",
            ),
            (
                COMMAND_PARAMETERS,
                "_typeNamePostfix = \"CommandParameter\"",
                "_typeNamePostfix = Suffix",
                "_typeNamePostfix",
            ),
            (
                COMMAND_PARAMETERS,
                "typeof",
                "kindof",
                "typeof(...) entries",
            ),
            (
                COMMAND_PARAMETERS,
                "private int _size = 10;",
                "private int _size = Sizes.Default();",
                "a resolvable default for `StepCommandParameter.Size`",
            ),
            (
                SETTING_VALIDATOR,
                "RenameMap_38_0_0",
                "RenameMap_x",
                "major version",
            ),
            (
                SETTING_VALIDATOR,
                "[\"Walk\"] = \"Go\"",
                "[\"Walk\"] = \"Back\"",
                "one replacement for `Walk`",
            ),
            (
                SETTING_VALIDATOR,
                "[\"GoCommand\"] = \"Go\"",
                "[Key] = \"Go\"",
                "rename entry",
            ),
            (
                SETTING_VALIDATOR,
                "RenameMap_",
                "Map_",
                "`RenameMap_*` properties",
            ),
            (
                SCRIPT_COMMAND_SOURCE,
                "Filename",
                "File",
                "`On*Filename` constants",
            ),
            (
                SCRIPT_COMMAND_SOURCE,
                "\"OnStartup\"",
                "Name",
                "string constant `OnStartupFilename`",
            ),
            (
                "NeeView/Command/CommandNameSource.cs",
                "':'",
                "Colon",
                "literal constant `CommandNameSource.Separator`",
            ),
        ] {
            let message = error_with(path, from, to);
            assert!(message.contains(expected), "{from} -> {to}: {message}");
        }
    }

    #[test]
    fn texts_overlay_the_shared_file_and_expand_references() {
        let texts = Texts::new(
            "A=@Word.A\r\nB=shared\nLoop=@Loop\n",
            "Word.A=one\nB=x = y\nC=Press @#Word.A. Or @Missing, @ alone.\n\nnot a pair\n",
        );
        assert_eq!(texts.get("A").as_deref(), Some("one"));
        assert_eq!(texts.get("B").as_deref(), Some("x = y"));
        assert_eq!(
            texts.get("C").as_deref(),
            Some("Press one. Or @Missing, @ alone.")
        );
        assert_eq!(texts.get("Loop").as_deref(), Some("@Loop"));
        assert_eq!(texts.get("D"), None);
    }
}
