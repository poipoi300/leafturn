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
    /// The member this one's setter assigns its value to unchanged. Set only
    /// for such plain forwards: a setter that converts or ignores the value
    /// has none, whatever replacement upstream names.
    pub forwards_to: Option<String>,
    /// What a forwarding setter does with `null`.
    pub forwards_null: Option<NullForward>,
}

/// What a forwarding setter does when the value is `null`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NullForward {
    /// `X = value;`: the successor becomes null.
    Assign,
    /// `if (value is not null) X = value;`: the successor keeps its value.
    Keep,
    /// `X = value ?? new();`: the successor becomes a fresh default.
    Default,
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
            let mut property = property(tree, enums, part.source, &members, member)?;
            // Upstream retires a property for scripts and keeps a second,
            // JSON-only property under the same JSON name to read old files.
            // Only the script-facing one says what replaced it, so the JSON
            // one inherits that.
            let hidden_twin = found
                .iter()
                .find(|existing| {
                    existing.name == property.name && existing.json == JsonAccess::None
                })
                .and_then(|existing| existing.obsolete.clone());
            if let Some(twin) = hidden_twin {
                inherit_replacement(&mut property.obsolete, &twin);
            }
            found.retain(|existing: &Property| {
                existing.name != property.name || existing.json != JsonAccess::None
            });
            let clash = found
                .iter()
                .position(|existing| existing.name == property.name);
            match clash {
                Some(index) if property.json == JsonAccess::None => {
                    if let Some(twin) = &property.obsolete {
                        inherit_replacement(&mut found[index].obsolete, twin);
                    }
                }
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

/// Gives a retired JSON-only property the replacement its script-facing twin names.
fn inherit_replacement(own: &mut Option<Obsolete>, twin: &Obsolete) {
    if let Some(own) = own.as_mut().filter(|own| own.alternative.is_none()) {
        own.alternative.clone_from(&twin.alternative);
        own.since = own.since.or(twin.since);
    }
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
        (None, Some(field), _) => field
            .init
            .clone()
            .or_else(|| coalesced(source, getter.clone())),
        (None, None, true) => None,
        (None, None, false) => Some(getter_expression(source, getter)),
    };
    let init = init.map(|init| dereference(source, members, init));
    let members_of = enum_name.as_ref().and_then(|name| enums.get(name));
    let default = match &init {
        Some(init) => evaluate(tree, source, members, init.clone(), kind, members_of, 0)?,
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
        obsolete: obsolete(source, &member.attrs).map(|retired| {
            let forward = member
                .setter
                .clone()
                .and_then(|setter| forward_target(source, setter));
            Obsolete {
                forwards_to: forward.as_ref().map(|(target, _)| target.clone()),
                forwards_null: forward.map(|(_, on_null)| on_null),
                ..retired
            }
        }),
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

/// How many constant names [`evaluate`] follows before giving up on a cycle.
const CONSTANT_DEPTH: u8 = 4;

/// Evaluates an initialiser: a literal, a `+` chain of strings, or the name of
/// a constant, of this class or qualified as `Type.Member`, followed to that
/// member's own initialiser. `None` when it is none of those.
fn evaluate(
    tree: &SourceTree,
    source: &Source,
    members: &[Member],
    init: Range<usize>,
    kind: Kind,
    enum_members: Option<&Vec<EnumMember>>,
    depth: u8,
) -> Result<Option<Value>, ScanError> {
    if let Some(value) = literal(source, init.clone(), kind, enum_members) {
        return Ok(Some(value));
    }
    if depth == CONSTANT_DEPTH {
        return Ok(None);
    }
    let named = |members: &[Member], name: &str| {
        members
            .iter()
            .find(|member| member.name == name)
            .and_then(|member| member.init.clone())
    };
    if init.len() == 1 && source.is_ident(init.start) {
        return match named(members, source.text_of(init.start)) {
            Some(next) => evaluate(tree, source, members, next, kind, enum_members, depth + 1),
            None => Ok(None),
        };
    }
    let qualified = init.len() == 3
        && source.is_ident(init.start)
        && source.is(init.start + 1, ".")
        && source.is_ident(init.start + 2);
    if qualified {
        for part in class_parts(tree, source.text_of(init.start))? {
            let owner = part.members()?;
            if let Some(next) = named(&owner, source.text_of(init.start + 2)) {
                return evaluate(
                    tree,
                    part.source,
                    &owner,
                    next,
                    kind,
                    enum_members,
                    depth + 1,
                );
            }
        }
        return Ok(None);
    }
    let plain_chain = kind == Kind::String
        && init.clone().any(|index| source.is(index, "+"))
        && !init.clone().any(|index| source.is(index, "("));
    if !plain_chain {
        return Ok(None);
    }
    let mut joined = String::new();
    let mut start = init.start;
    for end in init
        .clone()
        .filter(|&index| source.is(index, "+"))
        .chain([init.end])
    {
        let operand = evaluate(
            tree,
            source,
            members,
            start..end,
            kind,
            enum_members,
            depth + 1,
        )?;
        let Some(Value::String(text)) = operand else {
            return Ok(None);
        };
        joined.push_str(&text);
        start = end + 1;
    }
    Ok(Some(Value::String(joined)))
}

/// The fallback of a getter written `field ?? fallback`: what the property
/// reads as while its backing field has no initialiser.
fn coalesced(source: &Source, getter: Range<usize>) -> Option<Range<usize>> {
    let expression = getter_expression(source, getter);
    let operator = expression.clone().find(|&index| source.is(index, "??"))?;
    Some(operator + 1..expression.end)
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
            forwards_to: None,
            forwards_null: None,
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
        forwards_to: None,
        forwards_null: None,
    })
}

/// The member a setter assigns its value to unchanged, and what it does
/// with `null`. Three shapes count: `X = value;`, the same under
/// `if (value is not null)` or `if (value != null)`, and `X = value ?? new();`,
/// each with an optional `this.`. `None` for a setter that converts, ignores
/// or does more than that.
fn forward_target(source: &Source, setter: Range<usize>) -> Option<(String, NullForward)> {
    let texts = |range: Range<usize>| range.map(|index| source.text_of(index)).collect::<Vec<_>>();
    let mut assignments = setter.clone().filter(|&index| source.is(index, "="));
    let (assign, None) = (assignments.next()?, assignments.next()) else {
        return None;
    };
    if assign == setter.start || !source.is_ident(assign - 1) || !source.is(assign + 1, "value") {
        return None;
    }
    let mut tail = texts(assign + 2..setter.end);
    if tail.last() == Some(&";") {
        tail.pop();
    }
    let fresh_for_null = match tail.as_slice() {
        [] => false,
        ["??", "new", "(", ")"] => true,
        _ => return None,
    };
    let qualified =
        assign >= setter.start + 3 && source.is(assign - 2, ".") && source.is(assign - 3, "this");
    let target_start = if qualified { assign - 3 } else { assign - 1 };
    let guarded = match texts(setter.start..target_start).as_slice() {
        [] => false,
        ["if", "(", "value", "is", "not", "null", ")"]
        | ["if", "(", "value", "!=", "null", ")"] => true,
        _ => return None,
    };
    let on_null = match (guarded, fresh_for_null) {
        (true, _) => NullForward::Keep,
        (false, true) => NullForward::Default,
        (false, false) => NullForward::Assign,
    };
    Some((source.text_of(assign - 1).to_owned(), on_null))
}

/// A string literal, an interpolated string whose holes are all `nameof(...)`,
/// or the last identifier of a `nameof(...)` argument.
fn name_argument(source: &Source, arg: Range<usize>) -> Option<String> {
    if arg.len() == 1 {
        return source
            .string_value(arg.start)
            .or_else(|| source.nameof_interpolation(arg.start));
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
        class Elsewhere { public const string Pattern = "{Page}"; public const string Loop = Elsewhere.Loop; }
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
            private string? _folder;
            public string Folder { get => _folder ?? ""; set => _folder = value; }
            private string _borrowed = Elsewhere.Pattern;
            public string Borrowed { get { return _borrowed; } set { _borrowed = value; } }
            private string _quoted = "\"" + DefaultFormat + "\"";
            public string Quoted { get { return _quoted; } set { _quoted = value; } }
            public string Looping { get; set; } = Elsewhere.Loop;
            public string Stranger { get; set; } = Nowhere.Value;
            public string Called { get; set; } = "a" + Path.Combine("b", "c");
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
            [Obsolete("Typo"), Alternative($"{nameof(Ratio)}", 39)] public double? Ratoi { get { return this.Ratio; } set { } }
            [Obsolete, Alternative("nv.Config.X", 42, Level.Warning, IsFullName = true)] public Mode Old { get => default; set { } }
            [Obsolete("no used"), Alternative(null, 46)] public bool Dead { get => false; set { } }
            [Obsolete] public int Bare { get; set; }
            [Obsolete] public Nested? Netsed { get { return Nested; } set { if (value is not null) this.Nested = value; } }
            [Obsolete] public Strings Strigns { get => Strings; set => Strings = value ?? new(); }
            [Obsolete] public string Pattern { get => ""; set { Format = string.IsNullOrEmpty(value) ? "" : $"^{value}$"; } }
            [Obsolete] public bool Twice { get => false; set { Flag = value; Ratio = 2; } }
            [Obsolete] public string? Guarded { get => null; set { if (value != null) Format = value; } }
            [Obsolete] public bool Logged { get => false; set { Log(value); Flag = value; } }
            [Obsolete] public string? Padded { get => null; set => Format = value ?? "none"; }
            [Obsolete("Typo"), Alternative(nameof(Flag), 41)] [JsonIgnore] public bool Falg { get { return Flag; } set { Flag = value; } }
            [Obsolete("Typo json interface")] [JsonPropertyName("Falg"), JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)] public bool Falg_Typo { get { return default; } set { Flag = value; } }
            [Obsolete("json interface")] [JsonPropertyName("Wdith"), JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)] public int Wdith_Legacy { get { return default; } set { } }
            [Obsolete("Typo"), Alternative(nameof(Width), 40)] [JsonIgnore] public int Wdith { get { return Width; } set { } }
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
                "Hex", "Whole", "Suffixed", "Empty", "Computed", "Folder", "Borrowed", "Quoted",
                "Looping", "Stranger", "Called", "Format", "Copied", "Width", "Size", "Items",
                "Nested", "Strings", "Custom", "Gone", "Legacy", "Kept", "Name", "Folders",
                "Ratoi", "Old", "Dead", "Bare", "Netsed", "Strigns", "Pattern", "Twice", "Guarded",
                "Logged", "Padded", "Falg", "Wdith"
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
    fn defaults_follow_constants_string_chains_and_coalescing_getters() {
        let (found, _) = extract();
        let default = |name: &str| {
            let property = found.iter().find(|p| p.name == name).unwrap();
            (property.default.clone(), property.default_expr.clone())
        };
        assert_eq!(
            default("Folder"),
            (Some(Value::from("")), Some("\"\"".to_owned()))
        );
        assert_eq!(
            default("Borrowed"),
            (
                Some(Value::from("{Page}")),
                Some("Elsewhere.Pattern".to_owned())
            )
        );
        assert_eq!(default("Quoted").0, Some(Value::from("\"{Name}\"")));
        assert_eq!(default("Looping").0, None, "a constant naming itself");
        assert_eq!(default("Stranger").0, None, "a type outside the tree");
        assert_eq!(default("Called").0, None, "a chain with a call in it");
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
                since: Some(39),
                forwards_to: None,
                forwards_null: None
            })
        );
        assert_eq!(
            get("Old").obsolete,
            Some(Obsolete {
                alternative: Some("nv.Config.X".to_owned()),
                since: Some(42),
                forwards_to: None,
                forwards_null: None
            })
        );
        assert_eq!(
            get("Dead").obsolete,
            Some(Obsolete {
                alternative: None,
                since: Some(46),
                forwards_to: None,
                forwards_null: None
            })
        );
        assert_eq!(
            get("Bare").obsolete,
            Some(Obsolete {
                alternative: None,
                since: None,
                forwards_to: None,
                forwards_null: None
            })
        );
        for (name, alternative, since, forwards_to) in [
            ("Falg", "Flag", 41, Some("Flag")),
            ("Wdith", "Width", 40, None),
        ] {
            assert_eq!(
                (get(name).json, get(name).obsolete.clone()),
                (
                    JsonAccess::Rw,
                    Some(Obsolete {
                        alternative: Some(alternative.to_owned()),
                        since: Some(since),
                        forwards_to: forwards_to.map(str::to_owned),
                        forwards_null: forwards_to.map(|_| NullForward::Assign)
                    })
                ),
                "the JSON twin inherits the replacement, whichever is declared first"
            );
        }
        let forwards = |name: &str| {
            let retired = get(name).obsolete.clone().unwrap();
            (retired.forwards_to, retired.forwards_null)
        };
        assert_eq!(
            forwards("Netsed"),
            (Some("Nested".to_owned()), Some(NullForward::Keep)),
            "a guarded assignment ignores null"
        );
        assert_eq!(
            forwards("Strigns"),
            (Some("Strings".to_owned()), Some(NullForward::Default)),
            "a fallback turns null into a fresh value"
        );
        assert_eq!(forwards("Guarded").1, Some(NullForward::Keep));
        for (name, why) in [
            ("Pattern", "the setter converts the value"),
            ("Twice", "the setter does more than forward"),
            ("Logged", "something else runs before the assignment"),
            ("Padded", "the fallback is not a fresh value"),
        ] {
            assert_eq!(forwards(name), (None, None), "{why}");
        }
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
