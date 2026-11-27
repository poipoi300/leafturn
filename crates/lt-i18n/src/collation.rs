//! Locale-aware natural ordering with ICU4X collation.
//!
//! This is the ordering for lists a person reads in their own language:
//! digit runs compare by value (`page 2` before `page 10`) and letters follow
//! the locale's collation (`ñ` after `n` in Spanish, kana in gojūon order in
//! Japanese, pinyin in Simplified Chinese). It is not NeeView's page order:
//! `lt_core::natural` reproduces upstream's comparer and is held to the
//! Windows oracle corpus in `fixtures/natural-sort/`.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::OnceLock;

use icu_collator::options::CollatorOptions;
use icu_collator::preferences::CollationNumericOrdering;
use icu_collator::{CollatorBorrowed, CollatorPreferences};
use icu_locale_core::LanguageIdentifier;
use lt_core::natural::split_entry_path;

use crate::language::Language;

/// Natural ordering in one locale.
#[derive(Debug)]
pub struct NaturalCollator {
    collator: CollatorBorrowed<'static>,
}

impl NaturalCollator {
    /// The collator of a BCP 47 tag or POSIX locale (`sv_SE`). A tag that does
    /// not parse, or a locale without tailoring, uses the root collation.
    #[must_use]
    pub fn new(locale: &str) -> Self {
        let tag = locale.split(['.', '@']).next().unwrap_or_default();
        let locale = LanguageIdentifier::try_from_str(&tag.replace('_', "-"))
            .unwrap_or(LanguageIdentifier::UNKNOWN);
        let mut preferences = CollatorPreferences::from(&locale);
        preferences.numeric_ordering = Some(CollationNumericOrdering::True);
        let collator = CollatorBorrowed::try_new(preferences, CollatorOptions::default())
            .expect("compiled collation data falls back to the root collation for any locale");
        Self { collator }
    }

    /// The collator of an interface language, built once per process.
    #[must_use]
    pub fn for_language(language: Language) -> &'static Self {
        static BUILT: [OnceLock<NaturalCollator>; 9] = [const { OnceLock::new() }; 9];
        BUILT[language.index()].get_or_init(|| Self::new(language.code()))
    }

    /// Orders two names: by the locale's collation at tertiary strength with
    /// numeric digit runs, then, for names it holds equal (canonically
    /// equivalent forms, ignorable characters), by code point. Only identical
    /// names are `Equal`, so a sort never depends on input order.
    #[must_use]
    pub fn compare(&self, a: &str, b: &str) -> Ordering {
        self.collator.compare(a, b).then_with(|| a.cmp(b))
    }

    /// Orders archive entry names as upstream's `OrderByFileName` structures
    /// them, with [`Self::compare`] deciding each pair of path tokens:
    /// directories first (so a root file precedes every file in a folder),
    /// then the whole path.
    ///
    /// Like `lt_core::natural::compare_entry_paths`, names whose tokens are
    /// all equal (`a/b`, `a\b`) are `Equal`; the caller breaks that tie with
    /// the entry ordinal.
    #[must_use]
    pub fn compare_entry_paths(&self, a: &str, b: &str) -> Ordering {
        let tokens_a = split_entry_path(a);
        let tokens_b = split_entry_path(b);
        self.compare_tokens(directory(&tokens_a), directory(&tokens_b))
            .then_with(|| self.compare_tokens(&tokens_a, &tokens_b))
    }

    fn compare_tokens(&self, xs: &[Cow<'_, str>], ys: &[Cow<'_, str>]) -> Ordering {
        xs.iter()
            .zip(ys)
            .find(|(x, y)| x != y)
            .map_or_else(|| xs.len().cmp(&ys.len()), |(x, y)| self.compare(x, y))
    }
}

fn directory<'a, 'b>(tokens: &'a [Cow<'b, str>]) -> &'a [Cow<'b, str>] {
    tokens
        .split_last()
        .map_or(tokens, |(_, directory)| directory)
}

#[cfg(test)]
mod tests;
