//! Messages in one interface language.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use fluent_bundle::{FluentResource, FluentValue};
use fluent_syntax::ast;

use crate::bundle::{self, Bundle, Layers};
use crate::collation::NaturalCollator;
use crate::id::{message_id, positional};
use crate::language::{Language, UiDirection};

/// The converted NeeView bundles, in [`Language::ALL`] order.
const SOURCES: [&str; 9] = [
    include_str!("../locales/en/neeview.ftl"),
    include_str!("../locales/es/neeview.ftl"),
    include_str!("../locales/it-IT/neeview.ftl"),
    include_str!("../locales/ja/neeview.ftl"),
    include_str!("../locales/ko/neeview.ftl"),
    include_str!("../locales/pt-BR/neeview.ftl"),
    include_str!("../locales/ru/neeview.ftl"),
    include_str!("../locales/zh-Hans/neeview.ftl"),
    include_str!("../locales/zh-Hant/neeview.ftl"),
];

/// NeeView's language-neutral aliases, added to every bundle.
const SHARED_SOURCE: &str = include_str!("../locales/neeview-shared.ftl");

/// How deep a chain of aliases is followed when deciding whether a language
/// translates a message. Upstream expands five levels.
const MAX_ALIAS_DEPTH: usize = 8;

/// The parsed resource of a language, or of the shared aliases for `None`.
fn resource(language: Option<Language>) -> &'static FluentResource {
    static PARSED: [OnceLock<FluentResource>; 10] = [const { OnceLock::new() }; 10];
    let (slot, source) = match language {
        Some(language) => (language.index(), SOURCES[language.index()]),
        None => (SOURCES.len(), SHARED_SOURCE),
    };
    PARSED[slot].get_or_init(|| {
        FluentResource::try_new(source.to_owned()).unwrap_or_else(|(_, errors)| {
            panic!("embedded NeeView bundle {language:?} does not parse: {errors:?}")
        })
    })
}

/// The messages each shared alias shows, by identifier.
fn shared_references() -> &'static BTreeMap<&'static str, Vec<&'static str>> {
    static REFERENCES: OnceLock<BTreeMap<&'static str, Vec<&'static str>>> = OnceLock::new();
    REFERENCES.get_or_init(|| {
        resource(None)
            .entries()
            .filter_map(|entry| match entry {
                ast::Entry::Message(message) => {
                    let mut references = Vec::new();
                    if let Some(pattern) = &message.value {
                        pattern_references(pattern, &mut references);
                    }
                    Some((message.id.name, references))
                }
                _ => None,
            })
            .collect()
    })
}

/// Collects the messages a pattern references, however nested.
pub(crate) fn pattern_references<'s>(pattern: &ast::Pattern<&'s str>, out: &mut Vec<&'s str>) {
    for element in &pattern.elements {
        if let ast::PatternElement::Placeable { expression } = element {
            expression_references(expression, out);
        }
    }
}

fn expression_references<'s>(expression: &ast::Expression<&'s str>, out: &mut Vec<&'s str>) {
    match expression {
        ast::Expression::Inline(inline) => inline_references(inline, out),
        ast::Expression::Select { selector, variants } => {
            inline_references(selector, out);
            for variant in variants {
                pattern_references(&variant.value, out);
            }
        }
    }
}

fn inline_references<'s>(inline: &ast::InlineExpression<&'s str>, out: &mut Vec<&'s str>) {
    match inline {
        ast::InlineExpression::MessageReference { id, .. } => out.push(id.name),
        ast::InlineExpression::FunctionReference { arguments, .. } => {
            for argument in &arguments.positional {
                inline_references(argument, out);
            }
            for argument in &arguments.named {
                inline_references(&argument.value, out);
            }
        }
        ast::InlineExpression::Placeable { expression } => expression_references(expression, out),
        _ => {}
    }
}

/// The interface text of one language: NeeView's messages, converted, and
/// Leafturn's own strings translated where NeeView says the same thing.
pub struct Localizer {
    language: Language,
    bundle: Bundle<&'static FluentResource>,
    /// Identifiers the language's own bundle defines. Empty for English,
    /// which defines everything.
    own: HashSet<&'static str>,
}

impl std::fmt::Debug for Localizer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Localizer")
            .field("language", &self.language)
            .field("own", &self.own.len())
            .finish_non_exhaustive()
    }
}

impl Localizer {
    /// Builds the localizer of `language` from the embedded bundles.
    ///
    /// Isolation marks (U+2068, U+2069) wrap interpolated values only in a
    /// right-to-left language, where a left-to-right file name would otherwise
    /// reorder the sentence around it.
    #[must_use]
    pub fn new(language: Language) -> Self {
        let own = (language != Language::English).then(|| resource(Some(language)));
        let mut bundle = bundle::assemble(
            language.identifier(),
            Layers {
                english: resource(Some(Language::English)),
                own,
                shared: resource(None),
            },
        )
        .expect("the embedded bundles assemble without conflicts; this crate's tests check them");
        bundle.set_use_isolating(language.direction().is_rtl());
        let own = own
            .into_iter()
            .flat_map(FluentResource::entries)
            .filter_map(|entry| match entry {
                ast::Entry::Message(message) => Some(message.id.name),
                _ => None,
            })
            .collect();
        Self {
            language,
            bundle,
            own,
        }
    }

    /// The localizer of `language`, built once per process.
    #[must_use]
    pub fn shared(language: Language) -> &'static Self {
        static BUILT: [OnceLock<Localizer>; 9] = [const { OnceLock::new() }; 9];
        BUILT[language.index()].get_or_init(|| Self::new(language))
    }

    /// The language.
    #[must_use]
    pub const fn language(&self) -> Language {
        self.language
    }

    /// The direction the language lays out in.
    #[must_use]
    pub fn direction(&self) -> UiDirection {
        self.language.direction()
    }

    /// The NeeView message at resource key `key` (`BookConfig.ContentsSpace`),
    /// with `args` as its `{0}`, `{1}`, … placeholders.
    ///
    /// A message the language leaves out is NeeView's English one, as
    /// upstream falls back. Pass the number `1` to select a `Key:1` variant.
    /// A missing argument shows as `{$argN}`, Fluent's recovery. `None` when
    /// NeeView has no such message.
    #[must_use]
    pub fn neeview(&self, key: &str, args: &[FluentValue<'_>]) -> Option<String> {
        let id = message_id(key)?;
        let pattern = self.bundle.get_message(&id)?.value()?;
        let args = (!args.is_empty()).then(|| positional(args));
        let mut errors = Vec::new();
        Some(
            self.bundle
                .format_pattern(pattern, args.as_ref(), &mut errors)
                .into_owned(),
        )
    }

    /// Whether the language translates the NeeView message at `key` itself,
    /// rather than showing NeeView's English text. A shared alias counts when
    /// every message it shows does.
    #[must_use]
    pub fn translates(&self, key: &str) -> bool {
        message_id(key).is_some_and(|id| self.translates_id(&id, 0))
    }

    fn translates_id(&self, id: &str, depth: usize) -> bool {
        if self.language == Language::English {
            return self.bundle.has_message(id);
        }
        if self.own.contains(id) {
            return true;
        }
        depth < MAX_ALIAS_DEPTH
            && shared_references()
                .get(id)
                .is_some_and(|shown| shown.iter().all(|id| self.translates_id(id, depth + 1)))
    }

    /// Leafturn's `english` string in this language.
    ///
    /// `upstream` names a NeeView message that says the same thing. When the
    /// language translates it, that translation is shown; otherwise, and
    /// always in English, the string is `english` unchanged.
    #[must_use]
    pub fn translate<'a>(&self, english: &'a str, upstream: Option<&str>) -> Cow<'a, str> {
        if self.language == Language::English {
            return Cow::Borrowed(english);
        }
        upstream
            .filter(|key| self.translates(key))
            .and_then(|key| self.neeview(key, &[]))
            .map_or(Cow::Borrowed(english), Cow::Owned)
    }

    /// Locale-aware natural ordering for this language.
    #[must_use]
    pub fn collator(&self) -> &'static NaturalCollator {
        NaturalCollator::for_language(self.language)
    }

    /// How many messages the language's own bundle defines.
    #[must_use]
    pub fn own_message_count(&self) -> usize {
        if self.language == Language::English {
            resource(Some(Language::English))
                .entries()
                .filter(|entry| matches!(entry, ast::Entry::Message(_)))
                .count()
        } else {
            self.own.len()
        }
    }
}

#[cfg(test)]
mod tests;
