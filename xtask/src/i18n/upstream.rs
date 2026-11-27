//! NeeView's own text lookup, the reference a conversion is checked against.
//!
//! Follows `TextResourceFactory.Load` (English overlaid whole by the
//! language), `TextResourceSet.Add` (shared items that do not exist yet,
//! whole-value `@Key` aliases bound when added), `TextResourceWithInputGesture`
//! (`ModifierKeys.*` names) and `TextResourceReplacer` (`@Key` and `@#Key`
//! expanded five levels deep, unknown keys left as written).

use std::collections::HashMap;

use lt_i18n::menu_text;

use super::restext::{Item, Table};

/// Upstream's expansion depth limit.
const MAX_DEPTH: usize = 5;

/// WPF's `ModifierKeys` members and the display names NeeView gives them
/// when a language does not (`ModifierKeysExtensions._map`).
pub const MODIFIER_KEYS: [(&str, &str); 5] = [
    ("None", "None"),
    ("Alt", "Alt"),
    ("Control", "Ctrl"),
    ("Shift", "Shift"),
    ("Windows", "Windows"),
];

/// The prefix of modifier key display names.
pub const MODIFIER_PREFIX: &str = "ModifierKeys.";

/// The built-in display name of a `ModifierKeys.*` key.
#[must_use]
pub fn modifier_default(key: &str) -> Option<&'static str> {
    let name = key.strip_prefix(MODIFIER_PREFIX)?;
    MODIFIER_KEYS
        .iter()
        .find(|(member, _)| *member == name)
        .map(|(_, display)| *display)
}

/// One language's text table as NeeView builds it.
#[derive(Debug)]
pub struct Upstream {
    map: HashMap<String, Item>,
}

impl Upstream {
    /// Builds the table of a language from its files. `own` is `None` for
    /// English.
    #[must_use]
    pub fn new(english: &Table, own: Option<&Table>, shared: &Table) -> Self {
        let mut map: HashMap<String, Item> = english
            .iter()
            .map(|(key, item)| (key.to_owned(), item.clone()))
            .collect();
        for (key, item) in own.into_iter().flat_map(Table::iter) {
            map.insert(key.to_owned(), item.clone());
        }
        for (key, item) in shared.iter() {
            if map.contains_key(key) {
                continue;
            }
            let alias = item
                .text
                .strip_prefix('@')
                .filter(|source| !source.starts_with('['))
                .and_then(|source| map.get(source))
                .cloned();
            map.insert(key.to_owned(), alias.unwrap_or_else(|| item.clone()));
        }
        Self { map }
    }

    /// `TextResources.GetString(key)`: the expanded text, or `None` when the
    /// key is unknown.
    #[must_use]
    pub fn text(&self, key: &str) -> Option<String> {
        self.raw(key).map(|raw| self.expand(&raw, 0))
    }

    /// `TextResources.GetCaseString(key, pattern)`: the first case variant
    /// whose pattern matches `argument`, else the text, expanded.
    #[must_use]
    pub fn case_text(&self, key: &str, argument: &str) -> Option<String> {
        let item = self.map.get(key)?;
        let text = item
            .cases
            .iter()
            .find(|(pattern, _)| pattern == argument)
            .map_or(&item.text, |(_, text)| text);
        Some(self.expand(text, 0))
    }

    /// The case patterns of `key`'s item, in order.
    #[must_use]
    pub fn patterns(&self, key: &str) -> Vec<String> {
        self.map.get(key).map_or_else(Vec::new, |item| {
            item.cases
                .iter()
                .map(|(pattern, _)| pattern.clone())
                .collect()
        })
    }

    /// The unexpanded text of a key, as the replacer's resource returns it:
    /// a modifier key's display name first, then the table.
    fn raw(&self, key: &str) -> Option<String> {
        if let Some(default) = modifier_default(key) {
            return Some(
                self.map
                    .get(key)
                    .map_or_else(|| default.to_owned(), |item| item.text.clone()),
            );
        }
        self.map.get(key).map(|item| item.text.clone())
    }

    fn expand(&self, text: &str, depth: usize) -> String {
        if depth >= MAX_DEPTH {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find('@') {
            out.push_str(&rest[..at]);
            let Some(name) = reference_name(&rest[at + 1..]) else {
                out.push('@');
                rest = &rest[at + 1..];
                continue;
            };
            let (key, plain) = name
                .strip_prefix('#')
                .map_or((name, false), |key| (key, true));
            match self.raw(key) {
                Some(raw) => {
                    let raw = if plain { menu_text(&raw) } else { raw };
                    out.push_str(&self.expand(&raw, depth + 1));
                }
                None => {
                    out.push('@');
                    out.push_str(name);
                }
            }
            rest = &rest[at + 1 + name.len()..];
        }
        out.push_str(rest);
        out
    }
}

/// The reference name after an `@`: `[a-zA-Z0-9_.\-#]+[a-zA-Z0-9]`, as long
/// as possible. `None` when no such run starts here.
#[must_use]
pub fn reference_name(after_at: &str) -> Option<&str> {
    let run = after_at
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '#')))
        .unwrap_or(after_at.len());
    // Backtrack to the last letter or digit; the name is at least two characters.
    let end = after_at[..run].rfind(|c: char| c.is_ascii_alphanumeric())? + 1;
    (end >= 2).then(|| &after_at[..end])
}

#[cfg(test)]
mod tests {
    use super::super::restext::parse;
    use super::*;

    #[test]
    fn reference_names_match_the_upstream_pattern() {
        assert_eq!(reference_name("Word.None."), Some("Word.None"));
        assert_eq!(reference_name("#Menu.Option and"), Some("#Menu.Option"));
        assert_eq!(reference_name("Word.A-B_c, rest"), Some("Word.A-B_c"));
        assert_eq!(reference_name("x"), None);
        assert_eq!(reference_name("x."), None);
        assert_eq!(reference_name("ab"), Some("ab"));
        assert_eq!(reference_name("#a"), Some("#a"));
        assert_eq!(reference_name("..."), None);
        assert_eq!(reference_name(" alone"), None);
    }

    #[test]
    fn modifier_keys_have_built_in_names() {
        assert_eq!(modifier_default("ModifierKeys.Control"), Some("Ctrl"));
        assert_eq!(modifier_default("ModifierKeys.Shift"), Some("Shift"));
        assert_eq!(modifier_default("ModifierKeys.Meta"), None);
        assert_eq!(modifier_default("Key.Enter"), None);
    }

    #[test]
    fn lookup_overlays_expands_and_aliases_as_upstream() {
        let english = parse(
            "Word.None=None\n\
             Page={0} pages\n\
             Page:1={0} page\n\
             Menu=_Settings...\n\
             Uses=See @Word.None, @#Menu, @Missing and @ModifierKeys.Control.\n\
             Deep=@Deep1\nDeep1=@Deep2\nDeep2=@Deep3\nDeep3=@Deep4\nDeep4=@Deep5\nDeep5=@Deep6\nDeep6=end\n\
             Mail=user@x\n",
        );
        let own = parse("Word.None=なし\nPage={0} ページ\nModifierKeys.Shift=Maiusc\n");
        let shared = parse(
            "Alias=@Page\n\
             Embedded=@[file]\n\
             Late=@Later\n\
             Later=@Word.None\n\
             Word.None=shared never wins\n\
             Mixed=<a>@Word.None</a>\n",
        );
        let english_only = Upstream::new(&english, None, &shared);
        assert_eq!(
            english_only.text("Uses").as_deref(),
            Some("See None, Settings, @Missing and Ctrl.")
        );
        assert_eq!(
            english_only.case_text("Alias", "1").as_deref(),
            Some("{0} page")
        );
        assert_eq!(
            english_only.case_text("Page", "2").as_deref(),
            Some("{0} pages")
        );
        // Upstream stops after five levels and leaves the sixth reference as written.
        assert_eq!(english_only.text("Deep").as_deref(), Some("@Deep6"));
        assert_eq!(english_only.text("Mail").as_deref(), Some("user@x"));
        assert_eq!(english_only.text("Embedded").as_deref(), Some("@[file]"));
        assert_eq!(english_only.text("Late").as_deref(), Some("None"));
        assert_eq!(english_only.text("Mixed").as_deref(), Some("<a>None</a>"));
        assert_eq!(english_only.text("Absent"), None);
        assert_eq!(english_only.case_text("Absent", "1"), None);
        assert_eq!(english_only.patterns("Alias"), ["1"]);
        assert!(english_only.patterns("Absent").is_empty());

        let japanese = Upstream::new(&english, Some(&own), &shared);
        assert_eq!(japanese.text("Word.None").as_deref(), Some("なし"));
        // The language's item replaces the English one whole, cases included.
        assert_eq!(
            japanese.case_text("Page", "1").as_deref(),
            Some("{0} ページ")
        );
        assert_eq!(
            japanese.case_text("Alias", "1").as_deref(),
            Some("{0} ページ")
        );
        assert_eq!(
            japanese.text("ModifierKeys.Shift").as_deref(),
            Some("Maiusc")
        );
        assert_eq!(japanese.text("ModifierKeys.Alt").as_deref(), Some("Alt"));
    }
}
