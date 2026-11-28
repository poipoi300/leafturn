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

/// What parsing some markup takes, as a function of the namespaces in
/// scope where it lies: `work` and `bytes` at none, plus `lookups` and
/// `copies` for each.
#[derive(Clone, Copy, Debug, Default)]
struct Cost {
    pairs: u64,
    work: u64,
    lookups: u64,
    bytes: u64,
    copies: u64,
}

impl Cost {
    /// Adds `other`, lying where `scope` more namespaces are in scope.
    fn add_at(&mut self, other: Self, scope: u64) {
        self.pairs = self.pairs.saturating_add(other.pairs);
        self.work = self
            .work
            .saturating_add(other.work)
            .saturating_add(other.lookups.saturating_mul(scope));
        self.lookups = self.lookups.saturating_add(other.lookups);
        self.bytes = self.bytes.saturating_add(other.bytes).saturating_add(
            other
                .copies
                .saturating_mul(scope)
                .saturating_mul(NAMESPACE_BYTES),
        );
        self.copies = self.copies.saturating_add(other.copies);
    }
}

/// Refuses a document whose parse would take too long, and answers the
/// bytes roxmltree's namespace lists would hold.
///
/// # Errors
///
/// [`Limit::Deadline`] once the comparisons and lookups would pass the
/// limit.
pub(super) fn preflight(text: &[u8]) -> Result<u64, ProviderError> {
    let mut entities = Entities::default();
    let cost = scan(text, &mut entities, true);
    let mut total = Cost::default();
    total.add_at(cost, XML_NAMESPACES);
    let nanos = total
        .pairs
        .saturating_mul(ATTRIBUTE_PAIR_NANOS)
        .saturating_add(total.work.saturating_mul(NAMESPACE_NANOS));
    if nanos > MAX_NANOS {
        return Err(ProviderError::LimitExceeded(Limit::Deadline));
    }
    Ok(total.bytes)
}

/// The general entities a DOCTYPE declares, by name, with what parsing
/// each one's replacement text costs once known.
#[derive(Default)]
struct Entities<'t> {
    values: HashMap<&'t [u8], &'t [u8]>,
    costs: HashMap<&'t [u8], Option<Cost>>,
}

impl<'t> Entities<'t> {
    /// What a reference to `name` costs; nothing for one it does not know
    /// or one that refers to itself, which roxmltree refuses.
    fn cost(&mut self, name: &'t [u8]) -> Cost {
        match self.costs.get(name) {
            Some(Some(cost)) => return *cost,
            Some(None) => return Cost::default(),
            None => {}
        }
        let Some(&value) = self.values.get(name) else {
            return Cost::default();
        };
        self.costs.insert(name, None);
        let cost = scan(value, self, false);
        self.costs.insert(name, Some(cost));
        cost
    }
}

/// What parsing `text` costs, as the document when `document`, or as an
/// entity's replacement text.
fn scan<'t>(text: &'t [u8], entities: &mut Entities<'t>, document: bool) -> Cost {
    let mut cost = Cost::default();
    // The namespaces each open element declared, and their sum.
    let mut declared = Vec::new();
    let mut scope = 0u64;
    let mut rest = text;
    while !rest.is_empty() {
        let Some(at) = rest.iter().position(|&byte| byte == b'<' || byte == b'&') else {
            break;
        };
        rest = &rest[at..];
        if rest[0] == b'&' {
            rest = &rest[1..];
            let end = rest
                .iter()
                .position(|&byte| byte == b';' || byte == b'<' || byte.is_ascii_whitespace())
                .unwrap_or(rest.len());
            if rest.get(end) == Some(&b';') && !rest.starts_with(b"#") {
                let referenced = entities.cost(&rest[..end]);
                cost.add_at(referenced, scope);
            }
            rest = &rest[end..];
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
            if document {
                doctype(after, &mut entities.values)
            } else {
                past(after, b">")
            }
        } else if let Some(after) = markup.strip_prefix(b"!") {
            past(after, b">")
        } else if let Some(after) = markup.strip_prefix(b"/") {
            scope = scope.saturating_sub(declared.pop().unwrap_or(0));
            past(after, b">")
        } else {
            let (tag, after) = start_tag(markup);
            cost.pairs = cost.pairs.saturating_add(
                tag.attributes
                    .saturating_mul(tag.attributes.saturating_sub(1))
                    / 2,
            );
            let within = scope.saturating_add(tag.declared);
            // The element's prefix and every prefixed attribute's.
            let lookups = 1 + tag.prefixed;
            cost.work = cost.work.saturating_add(lookups.saturating_mul(within));
            cost.lookups = cost.lookups.saturating_add(lookups);
            if tag.declared > 0 {
                // Each namespace in scope is checked against those declared
                // and copied into the element's own list.
                let checks = tag.declared + 1;
                cost.work = cost.work.saturating_add(checks.saturating_mul(scope));
                cost.lookups = cost.lookups.saturating_add(checks);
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
    cost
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

/// Reads a DOCTYPE after its keyword as roxmltree does, keeping the general
/// entities its internal subset declares, and answers the text after it.
fn doctype<'t>(text: &'t [u8], values: &mut HashMap<&'t [u8], &'t [u8]>) -> &'t [u8] {
    let rest = unquoted(text, b"[>");
    let mut rest = match rest.split_first() {
        Some((b'[', subset)) => subset,
        Some((_, after)) => return after,
        None => return rest,
    };
    loop {
        rest = rest.trim_ascii_start();
        rest = if let Some(after) = rest.strip_prefix(b"<!ENTITY") {
            entity(after, values)
        } else if let Some(after) = rest.strip_prefix(b"<!--") {
            past(after, b"-->")
        } else if let Some(after) = rest.strip_prefix(b"<?") {
            past(after, b"?>")
        } else if let Some(after) = rest.strip_prefix(b"]") {
            let after = after.trim_ascii_start();
            return after.strip_prefix(b">").unwrap_or(after);
        } else if rest.starts_with(b"<!") {
            unquoted(&rest[2..], b">").get(1..).unwrap_or_default()
        } else {
            // roxmltree refuses anything else; read on as markup.
            return rest;
        };
    }
}

/// Reads an entity declaration after its keyword, keeping a general one's
/// literal value, and answers the text after it.
fn entity<'t>(text: &'t [u8], values: &mut HashMap<&'t [u8], &'t [u8]>) -> &'t [u8] {
    let rest = text.trim_ascii_start();
    let parameter = rest.starts_with(b"%");
    let rest = if parameter {
        rest[1..].trim_ascii_start()
    } else {
        rest
    };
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
        if !parameter {
            values.entry(name).or_insert(&literal[..end]);
        }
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
