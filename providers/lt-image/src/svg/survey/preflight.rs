//! The time roxmltree takes to parse a document, and the namespace lists
//! it copies, read from the text before it runs.
//!
//! roxmltree compares each attribute of an element with every one before
//! it, looks up the prefix of every element and prefixed attribute among
//! every namespace in scope, and gives each element that declares one its
//! own list of every namespace in scope, checking each against what it
//! declares. It parses the markup of an entity's replacement text again at
//! every reference to it. The preflight reads the document as roxmltree
//! tokenizes it: comments, character data and processing instructions hold
//! no markup, and a DOCTYPE's internal subset declares the entities, whose
//! work is counted once and charged at every reference.

use std::collections::HashMap;

use lt_format_api::{Limit, ProviderError};

use super::MAX_NANOS;

/// Nanoseconds roxmltree takes per pair of attributes on one element, each
/// compared with every one before it: 20,000 took 2.3 s in a debug build,
/// and 5.3 s with a namespace, 26 ns a pair.
const ATTRIBUTE_PAIR_NANOS: u64 = 32;
/// Nanoseconds roxmltree takes per namespace in scope it passes looking up
/// a prefix or checking a declaration: 80,000 elements under 20,000
/// namespaces took 24.8 s in a debug build, 15.5 ns each.
const NAMESPACE_NANOS: u64 = 16;
/// Bytes an element's own list of namespaces holds per namespace in scope,
/// with room for the list to grow.
const NAMESPACE_BYTES: u64 = 8;
/// The namespace every document has in scope: `xml`.
const XML_NAMESPACES: u64 = 1;
/// Nanoseconds roxmltree takes per entity declared to look a reference up,
/// comparing its name with each declaration's in turn.
const ENTITY_NANOS: u64 = 4;
/// How deep roxmltree resolves references within references.
const ENTITY_DEPTH: usize = 10;

/// What parsing some markup takes, as a function of the namespaces `s` in
/// scope where it lies: `work + lin s + quad s^2` namespaces passed, and
/// `bytes + copies s` of namespace lists, besides attribute pairs and
/// entity lookups.
#[derive(Clone, Copy, Debug, Default)]
struct Cost {
    pairs: u64,
    work: u64,
    lin: u64,
    quad: u64,
    bytes: u64,
    copies: u64,
    references: u64,
    /// How many references deep its own reach, one for a reference to an
    /// entity whose text holds none.
    levels: usize,
}

impl Cost {
    /// Adds `other`, lying where `scope` more namespaces are in scope.
    fn add_at(&mut self, other: Self, scope: u64) {
        self.pairs = self.pairs.saturating_add(other.pairs);
        self.work = self
            .work
            .saturating_add(other.work)
            .saturating_add(other.lin.saturating_mul(scope))
            .saturating_add(other.quad.saturating_mul(scope).saturating_mul(scope));
        self.lin = self
            .lin
            .saturating_add(other.lin)
            .saturating_add(other.quad.saturating_mul(2).saturating_mul(scope));
        self.quad = self.quad.saturating_add(other.quad);
        self.bytes = self.bytes.saturating_add(other.bytes).saturating_add(
            other
                .copies
                .saturating_mul(scope)
                .saturating_mul(NAMESPACE_BYTES),
        );
        self.copies = self.copies.saturating_add(other.copies);
        self.references = self.references.saturating_add(other.references);
        self.levels = self.levels.max(other.levels);
    }
}

fn corrupt(reason: &str) -> ProviderError {
    ProviderError::Corrupt(reason.into())
}

/// Refuses a document whose parse would take too long, and answers the
/// bytes roxmltree's namespace lists would hold.
///
/// # Errors
///
/// [`Limit::Deadline`] once the comparisons and lookups would pass the
/// limit, and [`ProviderError::Corrupt`] for an entity roxmltree would
/// refuse: one whose markup does not close what it opens, or one nested
/// past its limit.
pub(super) fn preflight(text: &[u8]) -> Result<u64, ProviderError> {
    let mut entities = Entities::default();
    let cost = scan(text, &mut entities, None)?;
    let mut total = Cost::default();
    total.add_at(cost, XML_NAMESPACES);
    let lookups = total
        .references
        .saturating_mul(entities.declared)
        .saturating_mul(ENTITY_NANOS);
    let nanos = total
        .pairs
        .saturating_mul(ATTRIBUTE_PAIR_NANOS)
        .saturating_add(total.work.saturating_mul(NAMESPACE_NANOS))
        .saturating_add(lookups);
    if nanos > MAX_NANOS {
        return Err(ProviderError::LimitExceeded(Limit::Deadline));
    }
    Ok(total.bytes)
}

/// The entities a DOCTYPE declares, by name, the first of a name standing,
/// parameter entities among them as roxmltree keeps them, with what
/// parsing each one's replacement text costs once known.
#[derive(Default)]
struct Entities<'t> {
    values: HashMap<&'t [u8], &'t [u8]>,
    /// Declarations, each of which a lookup passes.
    declared: u64,
    costs: HashMap<&'t [u8], Option<Cost>>,
}

impl<'t> Entities<'t> {
    /// What a reference to `name` costs, `depth` references deep; nothing
    /// for one it does not know, or one that refers to itself, which
    /// roxmltree refuses.
    fn cost(&mut self, name: &'t [u8], depth: usize) -> Result<Cost, ProviderError> {
        match self.costs.get(name) {
            // Its references nest as deep wherever it is named.
            Some(Some(cost)) if depth + 1 + cost.levels > ENTITY_DEPTH => {
                return Err(corrupt("entity references nest too deep"));
            }
            Some(Some(cost)) => return Ok(*cost),
            Some(None) => return Ok(Cost::default()),
            None => {}
        }
        let Some(&value) = self.values.get(name) else {
            return Ok(Cost::default());
        };
        if depth >= ENTITY_DEPTH {
            return Err(corrupt("entity references nest too deep"));
        }
        self.costs.insert(name, None);
        let cost = scan(value, self, Some(depth + 1))?;
        self.costs.insert(name, Some(cost));
        Ok(cost)
    }
}

/// The name of the general reference `text` starts with, after its `&`:
/// up to its `;`, and neither a character reference nor broken.
fn reference(text: &[u8]) -> Option<&[u8]> {
    let end = text.iter().position(|&byte| {
        byte == b';' || byte == b'<' || byte == b'&' || byte.is_ascii_whitespace()
    })?;
    let name = &text[..end];
    (text[end] == b';' && !name.is_empty() && !name.starts_with(b"#")).then_some(name)
}

/// The names of the general references in `text`.
fn references(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|&byte| byte == b'&')
        .skip(1)
        .filter_map(reference)
}

/// What parsing `text` costs: the document when `depth` is none, else an
/// entity's replacement text that many references deep.
fn scan<'t>(
    text: &'t [u8],
    entities: &mut Entities<'t>,
    depth: Option<usize>,
) -> Result<Cost, ProviderError> {
    let mut cost = Cost::default();
    // The namespaces each open element declared, and their sum.
    let mut declared = Vec::new();
    let mut scope = 0u64;
    let mut balanced = true;
    let mut rest = text;
    while !rest.is_empty() {
        let Some(at) = rest.iter().position(|&byte| byte == b'<' || byte == b'&') else {
            break;
        };
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix(b"&") {
            rest = after;
            if let Some(name) = reference(after) {
                let referenced = entities.cost(name, depth.unwrap_or(0))?;
                cost.references = cost.references.saturating_add(1);
                cost.add_at(referenced, scope);
                cost.levels = cost.levels.max(referenced.levels + 1);
                rest = &after[name.len() + 1..];
            }
            continue;
        }
        let markup = &rest[1..];
        rest = if let Some(after) = markup.strip_prefix(b"!--") {
            past(after, b"-->")
        } else if let Some(after) = markup.strip_prefix(b"![CDATA[") {
            past(after, b"]]>")
        } else if let Some(after) = markup.strip_prefix(b"?") {
            past(after, b"?>")
        } else if let Some(after) = markup.strip_prefix(b"!DOCTYPE") {
            if depth.is_none() {
                doctype(after, entities)
            } else {
                past(after, b">")
            }
        } else if let Some(after) = markup.strip_prefix(b"!") {
            past(after, b">")
        } else if let Some(after) = markup.strip_prefix(b"/") {
            match declared.pop() {
                Some(own) => scope = scope.saturating_sub(own),
                None => balanced = false,
            }
            past(after, b">")
        } else {
            let (tag, after) = start_tag(markup);
            // Values name entities whose text roxmltree looks up too.
            for name in references(&markup[..markup.len() - after.len()]) {
                let referenced = entities.cost(name, depth.unwrap_or(0))?;
                cost.references = cost
                    .references
                    .saturating_add(1)
                    .saturating_add(referenced.references);
                cost.levels = cost.levels.max(referenced.levels + 1);
            }
            cost.pairs = cost.pairs.saturating_add(
                tag.attributes
                    .saturating_mul(tag.attributes.saturating_sub(1))
                    / 2,
            );
            let within = scope.saturating_add(tag.declared);
            // The element's prefix and every prefixed attribute's.
            let lookups = 1 + tag.prefixed;
            cost.work = cost.work.saturating_add(lookups.saturating_mul(within));
            cost.lin = cost.lin.saturating_add(lookups);
            if tag.declared > 0 {
                // Each of the parent's namespaces is copied into the
                // element's own list after a search of the list so far,
                // which starts at those declared and grows by each: for
                // `s` in scope, under `s (declared + 1) + s^2` passed.
                let checks = tag.declared + 1;
                cost.work = cost
                    .work
                    .saturating_add(checks.saturating_mul(scope))
                    .saturating_add(scope.saturating_mul(scope));
                cost.lin = cost
                    .lin
                    .saturating_add(checks)
                    .saturating_add(scope.saturating_mul(2));
                cost.quad = cost.quad.saturating_add(1);
                cost.bytes = cost
                    .bytes
                    .saturating_add(scope.saturating_mul(NAMESPACE_BYTES));
                cost.copies = cost.copies.saturating_add(1);
            }
            if tag.open {
                declared.push(tag.declared);
                scope = within;
            }
            after
        };
    }
    // An entity's markup must close what it opens, or roxmltree would
    // leave what it declares in scope for the document after it.
    if depth.is_some() && (!balanced || !declared.is_empty()) {
        return Err(corrupt("an entity's markup is not balanced"));
    }
    Ok(cost)
}

/// The text after the first `end` in `text`, or nothing.
fn past<'t>(text: &'t [u8], end: &[u8]) -> &'t [u8] {
    text.windows(end.len())
        .position(|window| window == end)
        .map_or(&[], |at| &text[at + end.len()..])
}

/// The text from the first of `ends` outside quoted literals, or nothing.
fn unquoted<'t>(text: &'t [u8], ends: &[u8]) -> &'t [u8] {
    let mut quote = None;
    let at = text.iter().position(|&byte| match quote {
        Some(open) => {
            if byte == open {
                quote = None;
            }
            false
        }
        None if byte == b'"' || byte == b'\'' => {
            quote = Some(byte);
            false
        }
        None => ends.contains(&byte),
    });
    at.map_or(&[], |at| &text[at..])
}

/// Reads a DOCTYPE after its keyword as roxmltree does, keeping the
/// entities its internal subset declares, and answers the text after it.
fn doctype<'t>(text: &'t [u8], entities: &mut Entities<'t>) -> &'t [u8] {
    let rest = unquoted(text, b"[>");
    let mut rest = match rest.split_first() {
        Some((b'[', subset)) => subset,
        Some((_, after)) => return after,
        None => return rest,
    };
    loop {
        rest = rest.trim_ascii_start();
        rest = if let Some(after) = rest.strip_prefix(b"<!ENTITY") {
            entities.declared += 1;
            entity(after, &mut entities.values)
        } else if let Some(after) = rest.strip_prefix(b"<!--") {
            past(after, b"-->")
        } else if let Some(after) = rest.strip_prefix(b"<?") {
            past(after, b"?>")
        } else if let Some(after) = rest.strip_prefix(b"]") {
            let after = after.trim_ascii_start();
            return after.strip_prefix(b">").unwrap_or(after);
        } else if let Some(after) = rest.strip_prefix(b"<!") {
            // roxmltree skips any other declaration to its first `>`,
            // quoted or not.
            past(after, b">")
        } else {
            // roxmltree refuses anything else; read on as markup.
            return rest;
        };
    }
}

/// Reads an entity declaration after its keyword, keeping its literal
/// value, and answers the text after it.
fn entity<'t>(text: &'t [u8], values: &mut HashMap<&'t [u8], &'t [u8]>) -> &'t [u8] {
    let rest = text.trim_ascii_start();
    let rest = rest
        .strip_prefix(b"%")
        .map_or(rest, <[u8]>::trim_ascii_start);
    let name_end = rest
        .iter()
        .position(|byte| byte.is_ascii_whitespace() || matches!(byte, b'"' | b'\'' | b'>'))
        .unwrap_or(rest.len());
    let (name, after) = rest.split_at(name_end);
    let after = after.trim_ascii_start();
    if let Some((&quote, literal)) = after.split_first()
        && (quote == b'"' || quote == b'\'')
        && let Some(end) = literal.iter().position(|&byte| byte == quote)
    {
        // roxmltree keeps parameter entities with the general ones, and a
        // general reference finds whichever of the name came first.
        values.entry(name).or_insert(&literal[..end]);
        return unquoted(&literal[end + 1..], b">")
            .get(1..)
            .unwrap_or_default();
    }
    unquoted(after, b">").get(1..).unwrap_or_default()
}

/// What a start tag declares.
struct Tag {
    attributes: u64,
    /// Namespaces it declares, and attributes with a prefix.
    declared: u64,
    prefixed: u64,
    /// Whether it has content to close, rather than ending with `/>`.
    open: bool,
}

/// Reads a start tag after its `<`, and answers the text after it.
fn start_tag(text: &[u8]) -> (Tag, &[u8]) {
    let mut tag = Tag {
        attributes: 0,
        declared: 0,
        prefixed: 0,
        open: true,
    };
    let name_end = text
        .iter()
        .position(|byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'))
        .unwrap_or(text.len());
    let mut rest = &text[name_end..];
    loop {
        rest = rest.trim_ascii_start();
        match rest.first() {
            None => return (tag, rest),
            Some(b'>') => return (tag, &rest[1..]),
            Some(b'/') => {
                tag.open = false;
                return (tag, past(rest, b">"));
            }
            Some(_) => {}
        }
        let name_end = rest
            .iter()
            .position(|byte| byte.is_ascii_whitespace() || matches!(byte, b'=' | b'/' | b'>'))
            .unwrap_or(rest.len())
            .max(1);
        let name = &rest[..name_end];
        let after = rest[name_end..].trim_ascii_start();
        let Some(value) = after.strip_prefix(b"=") else {
            // roxmltree refuses an attribute without a value.
            rest = &rest[name_end..];
            continue;
        };
        tag.attributes += 1;
        if name == b"xmlns" || name.starts_with(b"xmlns:") {
            tag.declared += 1;
        } else if name.contains(&b':') {
            tag.prefixed += 1;
        }
        let value = value.trim_ascii_start();
        rest = match value.split_first() {
            Some((&quote, literal)) if quote == b'"' || quote == b'\'' => literal
                .iter()
                .position(|&byte| byte == quote)
                .map_or(&[], |end| &literal[end + 1..]),
            _ => value,
        };
    }
}

#[cfg(test)]
mod tests;
