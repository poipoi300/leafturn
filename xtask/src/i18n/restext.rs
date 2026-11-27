//! Reads NeeView's `.restext` language files as `TextResourceFactory` does.

use std::collections::HashMap;

/// The text of one resource key: what `TextResourceItem` holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    /// The text without a pattern; empty when only patterned lines exist.
    pub text: String,
    /// `Key:Pattern=Text` lines in file order, the pattern stripped of the
    /// `^` and `$` upstream adds around it.
    pub cases: Vec<(String, String)>,
}

/// The items of one file, in the order their keys first appear.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    order: Vec<String>,
    items: HashMap<String, Item>,
}

impl Table {
    /// The items in file order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Item)> {
        self.order
            .iter()
            .map(|key| (key.as_str(), &self.items[key]))
    }

    /// The item of `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Item> {
        self.items.get(key)
    }

    /// How many keys the file defines.
    #[must_use]
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Whether the file defines nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Removes the items `keep` rejects, returning their keys in file order.
    pub fn retain(&mut self, mut keep: impl FnMut(&str, &Item) -> bool) -> Vec<String> {
        let mut removed = Vec::new();
        let items = &mut self.items;
        self.order.retain(|key| {
            let kept = keep(key, &items[key]);
            if !kept {
                items.remove(key);
                removed.push(key.clone());
            }
            kept
        });
        removed
    }

    /// Appends `item` under `key`, replacing an item the key already has.
    pub fn add_item(&mut self, key: &str, item: Item) {
        if self.items.insert(key.to_owned(), item).is_none() {
            self.order.push(key.to_owned());
        }
    }

    fn add(&mut self, key: &str, pattern: Option<String>, text: String) {
        let item = self.items.entry(key.to_owned()).or_insert_with(|| {
            self.order.push(key.to_owned());
            Item::default()
        });
        match pattern {
            Some(pattern) => item.cases.push((pattern, text)),
            None => item.text = text,
        }
    }
}

/// Parses a `.restext` file.
///
/// Each line is trimmed; blank lines, `;` or `#` comments and lines without
/// `=` are skipped. The key is the trimmed text before the first `=` and the
/// text the trimmed rest, then unescaped. An empty key or text is skipped, so
/// the English text stands. `Key:Pattern` adds a case variant; a later line
/// for the same key and pattern-less replaces the text.
#[must_use]
pub fn parse(source: &str) -> Table {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut table = Table::default();
    for line in source.split(['\n', '\r']) {
        let line = line.trim();
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        let Some((key, body)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let text = unescape(body.trim());
        if key.is_empty() || text.is_empty() {
            continue;
        }
        match key.split_once(':') {
            Some((key, pattern)) => {
                let pattern = pattern.trim_start_matches('^').trim_end_matches('$');
                table.add(key, Some(pattern.to_owned()), text);
            }
            None => table.add(key, None, text),
        }
    }
    table
}

/// NeeView's `StringExtensions.Unescape`: `\t`, `\n`, `\r`, `\\` and `\"`
/// are escapes, any other backslash stays, as does a trailing one.
#[must_use]
pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(escaped @ ('\\' | '"')) => out.push(escaped),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_parse_as_upstream_reads_them() {
        let table = parse(
            "\u{feff}Book.Page={0} pages\r\n\
             Book.Page:1={0} page\n\
             \n\
             ; comment\n\
             # comment\n\
             no separator\n\
               Spaced  =  value with = sign  \n\
             Empty=\n\
             =orphan text\n\
             Book.Page:^2$=two pages\n\
             Replaced=first\n\
             Replaced=second\n\
             OnlyCase:1=one\n",
        );
        let keys: Vec<_> = table.iter().map(|(key, _)| key).collect();
        assert_eq!(keys, ["Book.Page", "Spaced", "Replaced", "OnlyCase"]);
        assert_eq!(table.len(), 4);
        assert!(!table.is_empty());
        assert_eq!(
            table.get("Book.Page"),
            Some(&Item {
                text: "{0} pages".into(),
                cases: vec![
                    ("1".into(), "{0} page".into()),
                    ("2".into(), "two pages".into())
                ],
            })
        );
        assert_eq!(table.get("Spaced").unwrap().text, "value with = sign");
        assert_eq!(table.get("Replaced").unwrap().text, "second");
        assert_eq!(table.get("OnlyCase").unwrap().text, "");
        assert_eq!(table.get("Empty"), None);
        assert!(parse("").is_empty());
    }

    #[test]
    fn escapes_follow_string_extensions_unescape() {
        assert_eq!(unescape(r"a\nb\tc\rd"), "a\nb\tc\rd");
        assert_eq!(
            unescape(r#"\\ and \" stay single"#),
            "\\ and \" stay single"
        );
        assert_eq!(unescape(r"script:\foobar"), r"script:\foobar");
        assert_eq!(unescape("trailing\\"), "trailing\\");
        // Trimming comes before unescaping, so an escaped newline survives at the end.
        assert_eq!(parse("Key=text\\n  \n").get("Key").unwrap().text, "text\n");
    }

    #[test]
    fn retain_drops_items_and_reports_them_in_order() {
        let mut table = parse("A=@[file]\nB=keep\nC=@[other]\n");
        let removed = table.retain(|_, item| !item.text.starts_with("@["));
        assert_eq!(removed, ["A", "C"]);
        assert_eq!(table.iter().map(|(key, _)| key).collect::<Vec<_>>(), ["B"]);
        assert_eq!(table.get("A"), None);
        table.add_item("B", Item::default());
        table.add_item("D", Item::default());
        assert_eq!(
            table.iter().map(|(key, _)| key).collect::<Vec<_>>(),
            ["B", "D"]
        );
        assert_eq!(table.get("B"), Some(&Item::default()));
    }
}
