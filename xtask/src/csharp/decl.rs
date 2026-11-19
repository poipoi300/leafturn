//! Type and member declarations recovered from a token stream.

use std::ops::Range;

use super::ScanError;
use super::lexer::{Source, TokenKind};

const TYPE_KEYWORDS: [&str; 5] = ["class", "struct", "interface", "enum", "record"];
const MODIFIERS: [&str; 20] = [
    "public",
    "private",
    "protected",
    "internal",
    "static",
    "readonly",
    "const",
    "override",
    "virtual",
    "abstract",
    "sealed",
    "partial",
    "new",
    "async",
    "unsafe",
    "extern",
    "volatile",
    "required",
    "event",
    "file",
];

/// One attribute such as `[JsonIgnore(Condition = ...)]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    /// Attribute name as written, without the `Attribute` suffix or a target prefix.
    pub name: String,
    /// Tokens between the parentheses; empty when there are none.
    pub args: Range<usize>,
}

/// A `class`, `struct`, `interface`, `enum` or `record` declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeDecl {
    /// Declaring keyword.
    pub keyword: String,
    /// Simple type name.
    pub name: String,
    /// Attributes in front of the declaration.
    pub attrs: Vec<Attr>,
    /// Base types as written.
    pub bases: Vec<String>,
    /// Whether the declaration is one part of a `partial` type.
    pub partial: bool,
    /// Whether the declaration sits inside another type's body.
    pub nested: bool,
    /// Tokens between the braces.
    pub body: Range<usize>,
}

/// What a [`Member`] declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    /// Field or constant.
    Field,
    /// Property or indexer.
    Property,
    /// Method or operator.
    Method,
    /// Instance or static constructor.
    Constructor,
    /// Nested type.
    Type,
}

/// A member of a type body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// What the member declares.
    pub kind: MemberKind,
    /// Declared name.
    pub name: String,
    /// Declared type or return type as written; empty for constructors and nested types.
    pub ty: String,
    /// Leading modifiers.
    pub modifiers: Vec<String>,
    /// Attributes in front of the member.
    pub attrs: Vec<Attr>,
    /// Tokens between the parameter parentheses of a method or constructor.
    pub params: Option<Range<usize>>,
    /// `base` or `this` and the argument tokens of a constructor initialiser.
    pub chained: Option<(String, Range<usize>)>,
    /// Tokens of a method, constructor or property body, braces excluded.
    pub body: Option<Range<usize>>,
    /// Tokens of the getter body or expression.
    pub getter: Option<Range<usize>>,
    /// Whether a property has a `set` or `init` accessor without an access modifier.
    pub public_setter: bool,
    /// Tokens of the setter body or expression.
    pub setter: Option<Range<usize>>,
    /// Tokens of a field or property initialiser.
    pub init: Option<Range<usize>>,
}

impl Member {
    /// Whether the member carries this modifier.
    pub fn has(&self, modifier: &str) -> bool {
        self.modifiers.iter().any(|m| m == modifier)
    }

    /// First attribute with this name.
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|attr| attr.name == name)
    }
}

/// Every type declared in `source`, nested ones included, in source order.
pub fn types(source: &Source) -> Result<Vec<TypeDecl>, ScanError> {
    let end = source.tokens.len();
    let mut found = Vec::new();
    for index in 0..end {
        let keyword = source.text_of(index);
        if source.tokens[index].kind != TokenKind::Ident || !TYPE_KEYWORDS.contains(&keyword) {
            continue;
        }
        let preceded_by_record = index > 0 && source.is(index - 1, "record");
        if !source.is_ident(index + 1)
            || (keyword == "record" && TYPE_KEYWORDS.contains(&source.text_of(index + 1)))
        {
            continue;
        }
        let Some(stop) = source.find_at_depth_zero(index + 2..end, &["{", ";", "=", ")"]) else {
            continue;
        };
        if !source.is(stop, "{") {
            continue;
        }
        let first = if preceded_by_record { index - 1 } else { index };
        found.push(TypeDecl {
            keyword: keyword.to_owned(),
            name: source.text_of(index + 1).to_owned(),
            attrs: attrs_before(source, first)?,
            bases: bases(source, index + 2..stop),
            partial: (0..first)
                .rev()
                .take_while(|at| MODIFIERS.contains(&source.text_of(*at)))
                .any(|at| source.is(at, "partial")),
            nested: found
                .iter()
                .any(|outer: &TypeDecl| outer.body.contains(&index)),
            body: stop + 1..source.matching(stop, end)? - 1,
        });
    }
    Ok(found)
}

fn bases(source: &Source, header: Range<usize>) -> Vec<String> {
    let mut start = header.start;
    if source.is(start, "<") {
        start = source.matching(start, header.end).unwrap_or(header.end);
    }
    if source.is(start, "(") {
        start = source.matching(start, header.end).unwrap_or(header.end);
    }
    if !source.is(start, ":") {
        return Vec::new();
    }
    let end = (start..header.end)
        .find(|index| source.is(*index, "where"))
        .unwrap_or(header.end);
    split_commas(source, start + 1..end)
        .into_iter()
        .map(|part| source.slice(part))
        .collect()
}

/// Splits a token range at commas outside brackets and generic argument lists.
pub fn split_commas(source: &Source, range: Range<usize>) -> Vec<Range<usize>> {
    split(source, range, true)
}

/// Splits at commas outside brackets. With `generics`, `<` and `>` nest too, which
/// suits type and argument lists but not expressions that shift or compare.
fn split(source: &Source, range: Range<usize>, generics: bool) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = range.start;
    for index in range.clone() {
        match source.text_of(index) {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            "<" if generics => depth += 1,
            ">" if generics => depth = depth.saturating_sub(1),
            "," if depth == 0 => {
                parts.push(start..index);
                start = index + 1;
            }
            _ => {}
        }
    }
    if start < range.end {
        parts.push(start..range.end);
    }
    parts
}

/// Attributes and modifiers that end right before token `first`.
fn attrs_before(source: &Source, first: usize) -> Result<Vec<Attr>, ScanError> {
    let mut index = first;
    while index > 0 && MODIFIERS.contains(&source.text_of(index - 1)) {
        index -= 1;
    }
    let mut groups = Vec::new();
    while index > 0 && source.is(index - 1, "]") {
        let mut depth = 0usize;
        let mut open = index - 1;
        loop {
            match source.text_of(open) {
                "]" => depth += 1,
                "[" => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                break;
            }
            open = open
                .checked_sub(1)
                .ok_or_else(|| source.error(index - 1, "unopened `]`"))?;
        }
        groups.push(open + 1..index - 1);
        index = open;
    }
    let mut attrs = Vec::new();
    for group in groups.into_iter().rev() {
        attrs.extend(attr_group(source, group)?);
    }
    Ok(attrs)
}

fn attr_group(source: &Source, group: Range<usize>) -> Result<Vec<Attr>, ScanError> {
    let mut attrs = Vec::new();
    for part in split_commas(source, group) {
        let mut index = part.start;
        if source.is(index + 1, ":") {
            index += 2;
        }
        let mut name = String::new();
        while index < part.end && (source.is_ident(index) || source.is(index, ".")) {
            name = source.text_of(index).to_owned();
            index += 1;
        }
        if name.is_empty() || name == "." {
            return Err(source.error(part.start, "attribute without a name"));
        }
        let args = if source.is(index, "(") {
            index + 1..source.matching(index, part.end)? - 1
        } else {
            index..index
        };
        attrs.push(Attr {
            name: name.strip_suffix("Attribute").unwrap_or(&name).to_owned(),
            args,
        });
    }
    Ok(attrs)
}

/// Members declared directly in a class, struct, interface or record body.
pub fn members(source: &Source, body: Range<usize>) -> Result<Vec<Member>, ScanError> {
    let mut found = Vec::new();
    let mut index = body.start;
    while index < body.end {
        if source.is(index, ";") {
            index += 1;
            continue;
        }
        let mut attrs = Vec::new();
        while source.is(index, "[") {
            let close = source.matching(index, body.end)?;
            attrs.extend(attr_group(source, index + 1..close - 1)?);
            index = close;
        }
        let (member, next) = member(source, index..body.end, attrs)?;
        found.push(member);
        index = next;
    }
    Ok(found)
}

fn member(
    source: &Source,
    range: Range<usize>,
    attrs: Vec<Attr>,
) -> Result<(Member, usize), ScanError> {
    let end = range.end;
    let mut header_end = range.start;
    let mut angle = 0usize;
    let mut name_at = None;
    while header_end < end {
        let text = source.text_of(header_end);
        if text == "(" && name_at.is_none() {
            // A tuple type in front of the member name.
            header_end = source.matching(header_end, end)?;
            continue;
        }
        match text {
            "operator" => {
                name_at = Some(header_end);
                header_end = (header_end..end)
                    .find(|index| source.is(*index, "("))
                    .unwrap_or(end);
                break;
            }
            "<" => angle += 1,
            ">" => angle = angle.saturating_sub(1),
            "[" => header_end = source.matching(header_end, end)? - 1,
            ";" | "{" | "=" | "=>" | "(" if angle == 0 => break,
            _ if angle == 0 && source.is_ident(header_end) && !MODIFIERS.contains(&text) => {
                name_at = Some(header_end);
            }
            _ => {}
        }
        header_end += 1;
    }
    if header_end >= end {
        return Err(source.error(range.start, "member declaration runs past its type"));
    }
    let header = range.start..header_end;
    let first = header
        .clone()
        .find(|index| !MODIFIERS.contains(&source.text_of(*index)))
        .unwrap_or(header_end);
    let modifiers = (header.start..first)
        .map(|index| source.text_of(index).to_owned())
        .collect();
    let name_at = name_at.ok_or_else(|| source.error(range.start, "member without a name"))?;
    let mut member = Member {
        kind: MemberKind::Field,
        name: source.text_of(name_at).to_owned(),
        ty: source.slice(first..name_at.max(first)),
        modifiers,
        attrs,
        params: None,
        chained: None,
        body: None,
        getter: None,
        public_setter: false,
        setter: None,
        init: None,
    };
    let expression_end = |from: usize| {
        source
            .find_at_depth_zero(from..end, &[";"])
            .ok_or_else(|| source.error(from, "missing `;`"))
    };

    if let Some(keyword) =
        (first..header_end).find(|index| TYPE_KEYWORDS.contains(&source.text_of(*index)))
    {
        let keyword = if source.is(keyword, "record")
            && TYPE_KEYWORDS.contains(&source.text_of(keyword + 1))
        {
            keyword + 1
        } else {
            keyword
        };
        member.kind = MemberKind::Type;
        member.name = source.text_of(keyword + 1).to_owned();
        member.ty = String::new();
        let stop = source
            .find_at_depth_zero(keyword + 2..end, &["{", ";"])
            .ok_or_else(|| source.error(keyword, "type without a body"))?;
        let next = if source.is(stop, "{") {
            source.matching(stop, end)?
        } else {
            stop + 1
        };
        return Ok((member, next));
    }
    match source.text_of(header_end) {
        "(" => {
            let close = source.matching(header_end, end)?;
            member.kind = if first == name_at {
                MemberKind::Constructor
            } else {
                MemberKind::Method
            };
            member.params = Some(header_end + 1..close - 1);
            let mut index = close;
            if source.is(index, ":") && source.is(index + 2, "(") {
                let args_end = source.matching(index + 2, end)?;
                member.chained = Some((
                    source.text_of(index + 1).to_owned(),
                    index + 3..args_end - 1,
                ));
                index = args_end;
            }
            let stop = source
                .find_at_depth_zero(index..end, &["{", "=>", ";"])
                .ok_or_else(|| source.error(index, "method without a body"))?;
            match source.text_of(stop) {
                "{" => {
                    let close = source.matching(stop, end)?;
                    member.body = Some(stop + 1..close - 1);
                    Ok((member, close))
                }
                "=>" => {
                    let close = expression_end(stop + 1)?;
                    member.body = Some(stop + 1..close);
                    Ok((member, close + 1))
                }
                _ => Ok((member, stop + 1)),
            }
        }
        "{" => {
            let close = source.matching(header_end, end)?;
            member.kind = MemberKind::Property;
            member.body = Some(header_end + 1..close - 1);
            accessors(source, &mut member)?;
            if source.is(close, "=") {
                let init_end = expression_end(close + 1)?;
                member.init = Some(close + 1..init_end);
                return Ok((member, init_end + 1));
            }
            Ok((member, close))
        }
        "=>" => {
            let close = expression_end(header_end + 1)?;
            member.kind = MemberKind::Property;
            member.getter = Some(header_end + 1..close);
            Ok((member, close + 1))
        }
        "=" => {
            let close = expression_end(header_end + 1)?;
            member.init = Some(header_end + 1..close);
            Ok((member, close + 1))
        }
        _ => Ok((member, header_end + 1)),
    }
}

fn accessors(source: &Source, member: &mut Member) -> Result<(), ScanError> {
    let body = member.body.clone().unwrap_or_default();
    let mut index = body.start;
    let mut restricted = false;
    while index < body.end {
        let text = source.text_of(index);
        if source.is(index, "[") {
            index = source.matching(index, body.end)?;
            continue;
        }
        if ["private", "protected", "internal"].contains(&text) {
            restricted = true;
            index += 1;
            continue;
        }
        let accessor = text.to_owned();
        let after = index + 1;
        let (range, next) = if source.is(after, "{") {
            let close = source.matching(after, body.end)?;
            (after + 1..close - 1, close)
        } else if source.is(after, "=>") {
            let close = source
                .find_at_depth_zero(after + 1..body.end, &[";"])
                .ok_or_else(|| source.error(after, "missing `;`"))?;
            (after + 1..close, close + 1)
        } else if source.is(after, ";") {
            (after..after, after + 1)
        } else {
            return Err(source.error(
                index,
                &format!("unexpected `{accessor}` in property `{}`", member.name),
            ));
        };
        match accessor.as_str() {
            "get" => member.getter = Some(range),
            "set" | "init" => {
                member.public_setter = !restricted;
                member.setter = Some(range);
            }
            "add" | "remove" => {}
            _ => return Err(source.error(index, &format!("unknown accessor `{accessor}`"))),
        }
        restricted = false;
        index = next;
    }
    Ok(())
}

/// One `enum` member with its numeric value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumMember {
    /// Member name.
    pub name: String,
    /// Underlying value, explicit or counted from the previous member.
    pub value: i64,
    /// Attributes in front of the member.
    pub attrs: Vec<Attr>,
}

/// Members of an `enum` body in declaration order.
pub fn enum_members(source: &Source, body: Range<usize>) -> Result<Vec<EnumMember>, ScanError> {
    let mut found: Vec<EnumMember> = Vec::new();
    for part in split(source, body, false) {
        let mut index = part.start;
        let mut attrs = Vec::new();
        while source.is(index, "[") {
            let close = source.matching(index, part.end)?;
            attrs.extend(attr_group(source, index + 1..close - 1)?);
            index = close;
        }
        if !source.is_ident(index) {
            return Err(source.error(index, "enum member without a name"));
        }
        let name = source.text_of(index).to_owned();
        let value = if source.is(index + 1, "=") {
            let expr = source.slice(index + 2..part.end);
            enum_value(&expr, &found)
                .ok_or_else(|| source.error(index, &format!("unsupported enum value `{expr}`")))?
        } else {
            found.last().map_or(0, |previous| previous.value + 1)
        };
        found.push(EnumMember { name, value, attrs });
    }
    Ok(found)
}

fn enum_value(expr: &str, earlier: &[EnumMember]) -> Option<i64> {
    let compact: String = expr
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect();
    if let Some((base, shift)) = compact.split_once("<<") {
        return Some(
            enum_value(base, earlier)? << u32::try_from(enum_value(shift, earlier)?).ok()?,
        );
    }
    if compact.contains('|') {
        return compact
            .split('|')
            .map(|part| enum_value(part, earlier))
            .try_fold(0, |acc, value| Some(acc | value?));
    }
    if let Some(hex) = compact.strip_prefix("0x") {
        return i64::from_str_radix(hex, 16).ok();
    }
    if let Some(member) = earlier.iter().find(|member| member.name == compact) {
        return Some(member.value);
    }
    compact.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Source {
        Source::parse("t.cs", text).unwrap()
    }

    #[test]
    fn types_report_keyword_attributes_bases_and_nested_declarations() {
        let source = parse(
            "namespace N { [Obsolete, Memento(1)] [Flag] public sealed partial class A<T>(int x) : B<int, string>, IC where T : class { enum E { X } }\n\
             public record class R(int V) { } public record P; interface I { } }",
        );
        let found = types(&source).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|t| (t.keyword.as_str(), t.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("class", "A"),
                ("enum", "E"),
                ("class", "R"),
                ("interface", "I")
            ]
        );
        let attrs: Vec<_> = found[0].attrs.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(attrs, ["Obsolete", "Memento", "Flag"]);
        assert_eq!(source.slice(found[0].attrs[1].args.clone()), "1");
        assert_eq!(found[0].bases, ["B<int, string>", "IC"]);
        assert!(found[2].bases.is_empty());
        assert_eq!(
            found.iter().map(|t| t.partial).collect::<Vec<_>>(),
            [true, false, false, false]
        );
        assert_eq!(
            found.iter().map(|t| t.nested).collect::<Vec<_>>(),
            [false, true, false, false]
        );
    }

    #[test]
    fn members_classify_fields_properties_methods_and_constructors() {
        let source = parse(
            "class A : B {\n\
             [DefaultEquality] private double _x = 1.5;\n\
             private readonly Dictionary<string, List<int>> _map = new() { [\"a\"] = new() };\n\
             public const string Name = \"n\";\n\
             public event EventHandler? Changed;\n\
             [JsonIgnore(Condition = JsonIgnoreCondition.WhenWriting)] public double X { get { return _x; } set { _x = value; } }\n\
             public int Auto { get; private set; } = 3;\n\
             public bool Flag => false;\n\
             public string? Lazy { get => _lazy; init => _lazy = value; }\n\
             public A() : this(1) { X = 2; }\n\
             protected A(int v) : base(v) => _x = v;\n\
             public override bool Can(object? a, Ctx e) { return true; }\n\
             public abstract void M();\n\
             public int this[string key] { get { return 0; } }\n\
             public static bool operator ==(A a, A b) => true;\n\
             public (int, string) Tuple() => (1, \"a\");\n\
             private class Inner { int y; }\n\
             public record class Rec(int V);\n\
             ; }",
        );
        let body = types(&source).unwrap()[0].body.clone();
        let found = members(&source, body).unwrap();
        let kinds: Vec<_> = found.iter().map(|m| (m.kind, m.name.as_str())).collect();
        use MemberKind::{Constructor, Field, Method, Property, Type};
        assert_eq!(
            kinds,
            [
                (Field, "_x"),
                (Field, "_map"),
                (Field, "Name"),
                (Field, "Changed"),
                (Property, "X"),
                (Property, "Auto"),
                (Property, "Flag"),
                (Property, "Lazy"),
                (Constructor, "A"),
                (Constructor, "A"),
                (Method, "Can"),
                (Method, "M"),
                (Property, "this"),
                (Method, "operator"),
                (Method, "Tuple"),
                (Type, "Inner"),
                (Type, "Rec"),
            ]
        );
        assert_eq!(source.slice(found[0].init.clone().unwrap()), "1.5");
        assert_eq!(found[1].ty, "Dictionary<string, List<int>>");
        assert!(found[2].has("const") && found[3].has("event"));
        let x = &found[4];
        assert_eq!((x.ty.as_str(), x.public_setter), ("double", true));
        assert_eq!(source.slice(x.getter.clone().unwrap()), "return _x;");
        assert_eq!(
            source.slice(x.attr("JsonIgnore").unwrap().args.clone()),
            "Condition = JsonIgnoreCondition.WhenWriting"
        );
        assert!(x.attr("Other").is_none());
        assert!(!found[5].public_setter);
        assert_eq!(source.slice(found[5].init.clone().unwrap()), "3");
        assert_eq!(source.slice(found[6].getter.clone().unwrap()), "false");
        assert!(found[7].public_setter);
        let (target, args) = found[8].chained.clone().unwrap();
        assert_eq!(
            (target.as_str(), source.slice(args).as_str()),
            ("this", "1")
        );
        assert_eq!(source.slice(found[8].body.clone().unwrap()), "X = 2;");
        assert_eq!(found[9].chained.as_ref().unwrap().0, "base");
        assert_eq!(
            source.slice(found[10].params.clone().unwrap()),
            "object? a, Ctx e"
        );
        assert!(found[11].body.is_none());
    }

    #[test]
    fn malformed_members_are_errors() {
        for text in [
            "class A { int x }",
            "class A { int P { fetch; } }",
            "class A { int P { get 1 } }",
            "class A { void M() }",
            "class A { = 3; }",
            "class A { int P { get => 1 } }",
            "class A { int x = 1 }",
        ] {
            let source = parse(text);
            let body = types(&source).unwrap()[0].body.clone();
            assert!(members(&source, body).is_err(), "{text}");
        }
    }

    #[test]
    fn enum_members_count_from_explicit_values() {
        let source = parse(
            "[Flags] enum E { [AliasName] None = 0, A = 1 << 0, B = 1 << 1, Both = A | B, Hex = 0x10, Next, }",
        );
        let decl = &types(&source).unwrap()[0];
        assert_eq!(decl.attrs[0].name, "Flags");
        let found = enum_members(&source, decl.body.clone()).unwrap();
        let values: Vec<_> = found.iter().map(|m| (m.name.as_str(), m.value)).collect();
        assert_eq!(
            values,
            [
                ("None", 0),
                ("A", 1),
                ("B", 2),
                ("Both", 3),
                ("Hex", 16),
                ("Next", 17)
            ]
        );
        assert_eq!(found[0].attrs[0].name, "AliasName");
        for text in ["enum E { A = Foo.Bar }", "enum E { 1 }"] {
            let source = parse(text);
            let body = types(&source).unwrap()[0].body.clone();
            assert!(enum_members(&source, body).is_err(), "{text}");
        }
    }
}
