//! JSON-visible properties of upstream classes, with their types and defaults.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::Serialize;
use serde_json::Value;

use crate::csharp::decl::{self, Attr, EnumMember, Member, MemberKind};
use crate::csharp::lexer::{Source, TokenKind};
use crate::csharp::{ScanError, SourceTree, TypeRef};

/// How the importer should read a property value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `bool`.
    Bool,
    /// Any integer type.
    Int,
    /// `double`, `float` or `decimal`.
    Double,
    /// `string`.
    String,
    /// An enum indexed in [`Enums`].
    Enum,
    /// A nested class whose properties are listed separately.
    Object,
    /// A collection, framework or otherwise unexpanded type, carried as raw JSON.
    Opaque,
}

/// How `System.Text.Json` treats a property with upstream's options.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JsonAccess {
    /// Read and written.
    Rw,
    /// Read only: `JsonIgnoreCondition.WhenWriting`, a legacy key.
    Read,
    /// Neither read nor written.
    None,
}

/// `[Obsolete]` with its optional `[Alternative]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Obsolete {
    /// Replacement member, when upstream names one.
    pub alternative: Option<String>,
    /// Upstream major version that deprecated the member.
    pub since: Option<i64>,
}

/// One JSON-visible property.
#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    /// JSON name.
    pub name: String,
    /// C# type without a trailing `?`.
    pub ty: String,
    /// Value class.
    pub kind: Kind,
    /// Key into [`Enums`] when `kind` is [`Kind::Enum`].
    pub enum_name: Option<String>,
    /// Whether the C# type is nullable.
    pub nullable: bool,
    /// Default as JSON when the initialiser is a literal or an enum member.
    pub default: Option<Value>,
    /// Initialiser text, or the getter expression when no field backs the property.
    pub default_expr: Option<String>,
    /// Serialiser treatment.
    pub json: JsonAccess,
    /// Deprecation, if any.
    pub obsolete: Option<Obsolete>,
    /// Declaring file.
    pub source: String,
}

/// Enums referenced by extracted properties, by simple name.
pub type Enums = BTreeMap<String, Vec<EnumMember>>;

const COLLECTION_BASES: [&str; 8] = [
    "List<",
    "Dictionary<",
    "Collection<",
    "ICollection<",
    "IEnumerable<",
    "IList<",
    "IDictionary<",
    "IReadOnly",
];

/// The parts of the class, struct or record named `name`; empty when the tree
/// declares none. Top-level declarations shadow nested ones of the same name;
/// beyond that, two unrelated types sharing a simple name are an error.
pub fn class_parts<'a>(tree: &'a SourceTree, name: &str) -> Result<Vec<TypeRef<'a>>, ScanError> {
    let mut parts = tree.find(name);
    parts.retain(|part| !matches!(part.decl.keyword.as_str(), "enum" | "interface"));
    if parts.iter().any(|part| !part.decl.nested) {
        parts.retain(|part| !part.decl.nested);
    }
    if parts.len() > 1 && !parts.iter().all(|part| part.decl.partial) {
        let files: Vec<&str> = parts.iter().map(|part| part.source.path.as_str()).collect();
        return Err(ScanError::Missing {
            construct: format!("unambiguous type `{name}`"),
            scope: files.join(", "),
        });
    }
    Ok(parts)
}

/// The first base of `parts` that is a class declared in the tree.
pub fn base_class(tree: &SourceTree, parts: &[TypeRef<'_>]) -> Result<Option<String>, ScanError> {
    for base in parts.iter().flat_map(|part| part.decl.bases.iter()) {
        let name = base.split('<').next().unwrap_or(base).trim();
        if !class_parts(tree, name)?.is_empty() {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}

/// Classifies a C# type. Classes count as [`Kind::Object`] when they are plain property bags.
pub fn classify(
    tree: &SourceTree,
    enums: &mut Enums,
    ty: &str,
) -> Result<(Kind, Option<String>), ScanError> {
    let kind = match ty {
        "bool" => Kind::Bool,
        "int" | "long" | "short" | "byte" | "uint" | "ulong" | "ushort" | "sbyte" => Kind::Int,
        "double" | "float" | "decimal" => Kind::Double,
        "string" => Kind::String,
        _ => Kind::Opaque,
    };
    if kind != Kind::Opaque || ty.contains(['<', '[', '(']) {
        return Ok((kind, None));
    }
    let simple = ty.rsplit('.').next().unwrap_or(ty);
    let declared = tree.find(simple);
    let enum_parts: Vec<_> = declared
        .iter()
        .filter(|part| part.decl.keyword == "enum")
        .collect();
    if let [part] = enum_parts.as_slice() {
        if !enums.contains_key(simple) {
            enums.insert(
                simple.to_owned(),
                decl::enum_members(part.source, part.decl.body.clone())?,
            );
        }
        return Ok((Kind::Enum, Some(simple.to_owned())));
    }
    if enum_parts.len() > 1 {
        let files: Vec<&str> = enum_parts
            .iter()
            .map(|part| part.source.path.as_str())
            .collect();
        return Err(ScanError::Missing {
            construct: format!("unambiguous enum `{simple}`"),
            scope: files.join(", "),
        });
    }
    Ok((
        if is_property_bag(tree, simple)? {
            Kind::Object
        } else {
            Kind::Opaque
        },
        None,
    ))
}

fn is_property_bag(tree: &SourceTree, name: &str) -> Result<bool, ScanError> {
    let mut current = Some(name.to_owned());
    let mut seen = Vec::new();
    while let Some(class) = current {
        let parts = class_parts(tree, &class)?;
        if parts.is_empty() || seen.contains(&class) {
            return Ok(false);
        }
        let custom = parts.iter().any(|part| {
            let converted = part
                .decl
                .attrs
                .iter()
                .any(|attr| attr.name == "JsonConverter");
            let collection = part
                .decl
                .bases
                .iter()
                .any(|base| COLLECTION_BASES.iter().any(|c| base.contains(c)));
            converted || collection || part.decl.keyword != "class"
        });
        if custom {
            return Ok(false);
        }
        current = base_class(tree, &parts)?;
        seen.push(class);
    }
    Ok(true)
}

/// JSON-visible properties of `class`, base classes first.
///
/// A property is visible when it is public, non-static and has a getter and a
/// public setter, which is what upstream's serialiser options select.
pub fn properties(
    tree: &SourceTree,
    enums: &mut Enums,
    class: &str,
) -> Result<Vec<Property>, ScanError> {
    let parts = class_parts(tree, class)?;
    if parts.is_empty() {
        return Err(ScanError::Missing {
            construct: format!("class `{class}`"),
            scope: "the reference tree".to_owned(),
        });
    }
    let mut found = match base_class(tree, &parts)? {
        Some(base) if base != class => properties(tree, enums, &base)?,
        _ => Vec::new(),
    };
    for part in &parts {
        let members = part.members()?;
        for member in &members {
            let visible = member.kind == MemberKind::Property
                && member.has("public")
                && !member.has("static")
                && member.name != "this"
                && member.getter.is_some()
                && member.public_setter;
            if !visible {
                continue;
            }
            let property = property(tree, enums, part.source, &members, member)?;
            found.retain(|existing: &Property| {
                existing.name != property.name || existing.json != JsonAccess::None
            });
            let clash = found
                .iter()
                .position(|existing| existing.name == property.name);
            match clash {
                Some(_) if property.json == JsonAccess::None => {}
                Some(index) if member.has("override") || member.has("new") => {
                    found[index] = property
                }
                Some(_) => {
                    let construct = format!("a single property for JSON name `{}`", property.name);
                    return Err(ScanError::Missing {
                        construct,
                        scope: format!("class `{class}`"),
                    });
                }
                None => found.push(property),
            }
        }
    }
    Ok(found)
}

fn property(
    tree: &SourceTree,
    enums: &mut Enums,
    source: &Source,
    members: &[Member],
    member: &Member,
) -> Result<Property, ScanError> {
    let nullable = member.ty.ends_with('?');
    let ty = member.ty.trim_end_matches('?').to_owned();
    let (kind, enum_name) = classify(tree, enums, &ty)?;
    let getter = member.getter.clone().unwrap_or_default();
    let backing = getter.clone().find_map(|index| {
        let name = source.text_of(index);
        members.iter().find(|field| {
            field.kind == MemberKind::Field
                && field.name == name
                && name.starts_with('_')
                && field.ty.trim_end_matches('?') == ty
        })
    });
    let init = match (&member.init, backing, getter.is_empty()) {
        (Some(init), _, _) => Some(init.clone()),
        (None, Some(field), _) => field.init.clone(),
        (None, None, true) => None,
        (None, None, false) => Some(getter_expression(source, getter)),
    };
    let init = init.map(|init| dereference(source, members, init));
    let members_of = enum_name.as_ref().and_then(|name| enums.get(name));
    let default = match &init {
        Some(init) => literal(source, init.clone(), kind, members_of),
        None => zero(kind, members_of),
    };
    let json_name = match member.attr("JsonPropertyName") {
        Some(attr) => name_argument(source, attr.args.clone()).ok_or_else(|| {
            source.error(attr.args.start, "unsupported JsonPropertyName argument")
        })?,
        None => member.name.clone(),
    };
    Ok(Property {
        name: json_name,
        ty,
        kind,
        enum_name,
        nullable,
        default,
        default_expr: init.map(|init| source.slice(init)),
        json: json_access(source, member.attr("JsonIgnore")),
        obsolete: obsolete(source, &member.attrs),
        source: source.path.clone(),
    })
}

/// Follows an initialiser that only names another member of the class, optionally
/// cast or cloned, to that member's own initialiser.
fn dereference(source: &Source, members: &[Member], mut init: Range<usize>) -> Range<usize> {
    for _ in 0..4 {
        let (mut start, mut end) = (init.start, init.end);
        if source.is(start, "(") {
            start = source
                .matching(start, end)
                .map_or(start, |close| close.min(end - 1));
        }
        let cloned = end >= start + 4
            && [".", "Clone", "(", ")"]
                .iter()
                .enumerate()
                .all(|(at, text)| source.is(end - 4 + at, text));
        if cloned {
            end -= 4;
        }
        let target = members.iter().find(|other| {
            end == start + 1
                && other.name == source.text_of(start)
                && matches!(other.kind, MemberKind::Field | MemberKind::Property)
        });
        match target.and_then(|other| {
            other
                .init
                .clone()
                .or(other.getter.clone().filter(|getter| !getter.is_empty()))
        }) {
            Some(next) => init = next,
            None => break,
        }
    }
    init
}

fn getter_expression(source: &Source, getter: Range<usize>) -> Range<usize> {
    let start = if source.is(getter.start, "return") {
        getter.start + 1
    } else {
        getter.start
    };
    let end = if getter.end > start && source.is(getter.end - 1, ";") {
        getter.end - 1
    } else {
        getter.end
    };
    start..end
}

fn json_access(source: &Source, ignore: Option<&Attr>) -> JsonAccess {
    let Some(attr) = ignore else {
        return JsonAccess::Rw;
    };
    let condition = attr
        .args
        .clone()
        .next_back()
        .map(|index| source.text_of(index));
    match condition {
        None | Some("Always") => JsonAccess::None,
        Some("WhenWriting") => JsonAccess::Read,
        Some(_) => JsonAccess::Rw,
    }
}

/// `[Obsolete]` and `[Alternative(target, version, ...)]` of a member.
pub fn obsolete(source: &Source, attrs: &[Attr]) -> Option<Obsolete> {
    attrs.iter().find(|attr| attr.name == "Obsolete")?;
    let Some(alternative) = attrs.iter().find(|attr| attr.name == "Alternative") else {
        return Some(Obsolete {
            alternative: None,
            since: None,
        });
    };
    let args = decl::split_commas(source, alternative.args.clone());
    let target = args
        .first()
        .and_then(|arg| name_argument(source, arg.clone()));
    let since = args
        .get(1)
        .and_then(|arg| source.slice(arg.clone()).parse().ok());
    Some(Obsolete {
        alternative: target,
        since,
    })
}

/// A string literal or the last identifier of a `nameof(...)` argument.
fn name_argument(source: &Source, arg: Range<usize>) -> Option<String> {
    if arg.len() == 1 {
        return source.string_value(arg.start);
    }
    if !source.is(arg.start, "nameof") {
        return None;
    }
    arg.rev()
        .find(|index| source.is_ident(*index))
        .map(|index| source.text_of(index).to_owned())
}

/// The zero value C# gives a member of this kind without an initialiser.
fn zero(kind: Kind, members: Option<&Vec<EnumMember>>) -> Option<Value> {
    match kind {
        Kind::Bool => Some(Value::Bool(false)),
        Kind::Int => Some(Value::from(0)),
        Kind::Double => Some(Value::from(0.0)),
        Kind::Enum => {
            let members = members?;
            let zero = members
                .iter()
                .find(|member| member.value == 0)
                .or(members.first())?;
            Some(Value::String(zero.name.clone()))
        }
        Kind::String | Kind::Object | Kind::Opaque => None,
    }
}

/// Evaluates an initialiser that is a literal, `default`, or a member of the property's enum.
pub fn literal(
    source: &Source,
    init: Range<usize>,
    kind: Kind,
    members: Option<&Vec<EnumMember>>,
) -> Option<Value> {
    let negative = source.is(init.start, "-");
    let first = if negative { init.start + 1 } else { init.start };
    let last = init.end.checked_sub(1)?;
    let token = source.tokens.get(last)?;
    let text = source.text_of(last);
    if kind == Kind::Enum && token.kind == TokenKind::Ident {
        let dotted =
            (init.start..last).all(|index| source.is_ident(index) || source.is(index, "."));
        if text == "default" && init.len() == 1 {
            return zero(kind, members);
        }
        return (dotted && members?.iter().any(|member| member.name == text))
            .then(|| Value::String(text.to_owned()));
    }
    if first != last {
        let empty = init.len() == 3 && source.slice(init) == "string.Empty";
        return (empty && kind == Kind::String).then(|| Value::String(String::new()));
    }
    match (token.kind, kind) {
        (TokenKind::Ident, _) if text == "default" && !negative => zero(kind, members),
        (TokenKind::Ident, _) if text == "null" && !negative => Some(Value::Null),
        (TokenKind::Ident, Kind::Bool) if !negative => text.parse().ok().map(Value::Bool),
        (TokenKind::Str, Kind::String) if !negative => source.string_value(last).map(Value::String),
        (TokenKind::Number, Kind::Int) => {
            let digits = text.replace('_', "");
            let digits = digits.trim_end_matches(['L', 'l', 'U', 'u']);
            let value = match digits.strip_prefix("0x") {
                Some(hex) => i64::from_str_radix(hex, 16).ok()?,
                None => digits.parse().ok()?,
            };
            Some(Value::from(if negative { -value } else { value }))
        }
        (TokenKind::Number, Kind::Double) => {
            let digits = text.replace('_', "");
            let value: f64 = digits
                .trim_end_matches(['d', 'D', 'f', 'F', 'm', 'M'])
                .parse()
                .ok()?;
            Some(Value::from(if negative { -value } else { value }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLASSES: &str = r#"
        enum Mode { Off, On }
        [Flags] enum Bits { None = 0, A = 1 }
        class Base : ObservableObject { public int Shared { get; set; } = 7; public virtual string Tag { get; set; } = "base"; }
        class Leaf : Base, IThing {
            public static string Label { get; set; } = "x";
            [DefaultEquality] private double _ratio = 1.5;
            private Mode _mode = Mode.On;
            private bool _flag;
            private string? _sound;
            public double Ratio { get { return _ratio; } set { _ratio = value; } }
            public Mode Mode { get => _mode; set => _mode = value; }
            public Bits Bits { get; set; }
            public Mode Fallback { get; set; } = default;
            public bool Flag { get { return _flag; } set { _flag = value; } }
            public string? Sound { get { return _sound; } set { _sound = value; } }
            public override string Tag { get; set; } = "leaf";
            public int Negative { get; set; } = -1_0;
            public long Hex { get; set; } = 0x1F;
            public double Whole { get; set; } = 2;
            public float Suffixed { get; set; } = 0.5f;
            public string Empty { get; set; } = string.Empty;
            public string Computed { get; set; } = Path.Combine("a", "b");
            public const string DefaultFormat = "{Name}";
            public static Strings DefaultStrings { get; } = new Strings(".zip");
            private static string Alias => DefaultFormat;
            private string _format = Alias;
            private Size _extent = new(256, 256);
            public string Format { get { return _format; } set { _format = value; } }
            public Strings Copied { get; set; } = (Strings)DefaultStrings.Clone();
            public int Width { get { return (int)_extent.Width; } set { } }
            public Size Size { get; set; } = new(4096, 4096);
            public List<string> Items { get; set; } = new();
            public Nested Nested { get; set; } = new Nested();
            public Strings Strings { get; set; } = new();
            public Custom Custom { get; set; } = new();
            public int ReadOnly { get; private set; }
            public int NoSetter => 3;
            private int Hidden { get; set; }
            [JsonIgnore] public string? Gone { get { return null; } set { } }
            [JsonIgnore(Condition = JsonIgnoreCondition.WhenWriting)] public int Legacy { get; set; }
            [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] public string? Kept { get; set; }
            [JsonIgnore] public string Name { get { return _sound ?? ""; } set { } }
            [JsonPropertyName(nameof(Name))] public string? NameRaw { get; set; }
            [JsonPropertyName("Folders")] public int FoldersLegacy { get; set; }
            [Obsolete("Typo"), Alternative(nameof(Ratio), 39)] public double? Ratoi { get { return this.Ratio; } set { } }
            [Obsolete, Alternative("nv.Config.X", 42, Level.Warning, IsFullName = true)] public Mode Old { get => default; set { } }
            [Obsolete("no used"), Alternative(null, 46)] public bool Dead { get => false; set { } }
            [Obsolete] public int Bare { get; set; }
        }
        class Nested { public int Depth { get; set; } = 2; }
        class Strings : List<string> { }
        [JsonConverter(typeof(X))] class Custom { public int A { get; set; } }
    "#;

    fn extract() -> (Vec<Property>, Enums) {
        let tree = SourceTree::from_texts([("NeeView/Leaf.cs", CLASSES)]);
        let mut enums = Enums::new();
        let found = properties(&tree, &mut enums, "Leaf").unwrap();
        (found, enums)
    }

    #[test]
    fn visible_properties_keep_declaration_order_with_base_first() {
        let (found, enums) = extract();
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Shared", "Tag", "Ratio", "Mode", "Bits", "Fallback", "Flag", "Sound", "Negative",
                "Hex", "Whole", "Suffixed", "Empty", "Computed", "Format", "Copied", "Width",
                "Size", "Items", "Nested", "Strings", "Custom", "Gone", "Legacy", "Kept", "Name",
                "Folders", "Ratoi", "Old", "Dead", "Bare"
            ]
        );
        assert_eq!(enums.keys().collect::<Vec<_>>(), ["Bits", "Mode"]);
    }

    #[test]
    fn defaults_come_from_initialisers_backing_fields_and_zero_values() {
        let (found, _) = extract();
        let get = |name: &str| found.iter().find(|p| p.name == name).unwrap();
        let default = |name: &str| get(name).default.clone();
        assert_eq!(default("Shared"), Some(Value::from(7)));
        assert_eq!(default("Tag"), Some(Value::from("leaf")));
        assert_eq!(
            (default("Ratio"), get("Ratio").default_expr.as_deref()),
            (Some(Value::from(1.5)), Some("1.5"))
        );
        assert_eq!(
            (default("Mode"), get("Mode").enum_name.as_deref()),
            (Some(Value::from("On")), Some("Mode"))
        );
        assert_eq!(default("Bits"), Some(Value::from("None")));
        assert_eq!(default("Fallback"), Some(Value::from("Off")));
        assert_eq!(
            (default("Flag"), get("Flag").default_expr.clone()),
            (Some(Value::Bool(false)), None)
        );
        assert_eq!(
            (
                default("Sound"),
                get("Sound").nullable,
                get("Sound").ty.as_str()
            ),
            (None, true, "string")
        );
        assert_eq!(default("Negative"), Some(Value::from(-10)));
        assert_eq!(default("Hex"), Some(Value::from(31)));
        assert_eq!(default("Whole"), Some(Value::from(2.0)));
        assert_eq!(default("Suffixed"), Some(Value::from(0.5)));
        assert_eq!(default("Empty"), Some(Value::from("")));
        assert_eq!(
            (default("Computed"), get("Computed").default_expr.as_deref()),
            (None, Some("Path.Combine(\"a\", \"b\")"))
        );
        assert_eq!(
            (default("Gone"), get("Gone").default_expr.as_deref()),
            (Some(Value::Null), Some("null"))
        );
        assert_eq!(get("Ratoi").default_expr.as_deref(), Some("this.Ratio"));
        assert_eq!(
            (default("Format"), get("Format").default_expr.as_deref()),
            (Some(Value::from("{Name}")), Some("\"{Name}\""))
        );
        assert_eq!(
            (default("Copied"), get("Copied").default_expr.as_deref()),
            (None, Some("new Strings(\".zip\")"))
        );
        assert_eq!(
            (default("Width"), get("Width").default_expr.as_deref()),
            (None, Some("(int)_extent.Width"))
        );
        assert_eq!(default("Old"), Some(Value::from("Off")));
        assert_eq!(default("Dead"), Some(Value::Bool(false)));
    }

    #[test]
    fn kinds_separate_bags_from_collections_and_custom_serialisers() {
        let (found, _) = extract();
        let kind = |name: &str| found.iter().find(|p| p.name == name).unwrap().kind;
        assert_eq!(kind("Size"), Kind::Opaque);
        assert_eq!(kind("Items"), Kind::Opaque);
        assert_eq!(kind("Nested"), Kind::Object);
        assert_eq!(kind("Strings"), Kind::Opaque);
        assert_eq!(kind("Custom"), Kind::Opaque);
        assert_eq!(kind("Whole"), Kind::Double);
        assert_eq!(kind("Hex"), Kind::Int);
    }

    #[test]
    fn json_access_and_obsolete_attributes_are_recorded() {
        let (found, _) = extract();
        let get = |name: &str| found.iter().find(|p| p.name == name).unwrap();
        assert_eq!(get("Gone").json, JsonAccess::None);
        assert_eq!(get("Legacy").json, JsonAccess::Read);
        assert_eq!(get("Kept").json, JsonAccess::Rw);
        assert_eq!(
            (get("Name").json, get("Name").nullable),
            (JsonAccess::Rw, true)
        );
        assert_eq!(
            get("Ratoi").obsolete,
            Some(Obsolete {
                alternative: Some("Ratio".to_owned()),
                since: Some(39)
            })
        );
        assert_eq!(
            get("Old").obsolete,
            Some(Obsolete {
                alternative: Some("nv.Config.X".to_owned()),
                since: Some(42)
            })
        );
        assert_eq!(
            get("Dead").obsolete,
            Some(Obsolete {
                alternative: None,
                since: Some(46)
            })
        );
        assert_eq!(
            get("Bare").obsolete,
            Some(Obsolete {
                alternative: None,
                since: None
            })
        );
        assert_eq!(get("Shared").obsolete, None);
        assert_eq!(get("Shared").source, "NeeView/Leaf.cs");
    }

    #[test]
    fn ambiguous_names_and_missing_classes_are_errors() {
        let tree = SourceTree::from_texts([
            (
                "a.cs",
                "enum Twice { A } class One { public Twice T { get; set; } }",
            ),
            (
                "b.cs",
                "enum Twice { B } class Two { public int X { get; set; } [JsonPropertyName(\"X\")] public int Y { get; set; } }",
            ),
            (
                "c.cs",
                "class Three { [JsonPropertyName(1 + 2)] public int Z { get; set; } }",
            ),
        ]);
        let mut enums = Enums::new();
        let ambiguous = properties(&tree, &mut enums, "One")
            .unwrap_err()
            .to_string();
        assert!(
            ambiguous.contains("unambiguous enum `Twice`") && ambiguous.contains("a.cs, b.cs"),
            "{ambiguous}"
        );
        assert!(
            properties(&tree, &mut enums, "Two")
                .unwrap_err()
                .to_string()
                .contains("JSON name `X`")
        );
        assert!(
            properties(&tree, &mut enums, "Three")
                .unwrap_err()
                .to_string()
                .contains("JsonPropertyName")
        );
        assert!(
            properties(&tree, &mut enums, "Absent")
                .unwrap_err()
                .to_string()
                .contains("class `Absent`")
        );
    }
}
