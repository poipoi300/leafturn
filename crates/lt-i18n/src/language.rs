//! The user-interface languages and the direction their layout runs.

use unic_langid::{CharacterDirection, LanguageIdentifier};

/// A language Leafturn's interface can be shown in: the nine NeeView 46.3
/// ships in `NeeView/Languages/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Language {
    /// English, `en`: the source language and every other language's
    /// fallback.
    English,
    /// Spanish, `es`.
    Spanish,
    /// Italian, `it-IT`.
    Italian,
    /// Japanese, `ja`.
    Japanese,
    /// Korean, `ko`.
    Korean,
    /// Brazilian Portuguese, `pt-BR`.
    BrazilianPortuguese,
    /// Russian, `ru`.
    Russian,
    /// Simplified Chinese, `zh-Hans`.
    SimplifiedChinese,
    /// Traditional Chinese, `zh-Hant`.
    TraditionalChinese,
}

impl Language {
    /// Every language, in the order of their codes.
    pub const ALL: [Self; 9] = [
        Self::English,
        Self::Spanish,
        Self::Italian,
        Self::Japanese,
        Self::Korean,
        Self::BrazilianPortuguese,
        Self::Russian,
        Self::SimplifiedChinese,
        Self::TraditionalChinese,
    ];

    /// The culture name, as NeeView writes `System.Language` and names its
    /// `.restext` file.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Spanish => "es",
            Self::Italian => "it-IT",
            Self::Japanese => "ja",
            Self::Korean => "ko",
            Self::BrazilianPortuguese => "pt-BR",
            Self::Russian => "ru",
            Self::SimplifiedChinese => "zh-Hans",
            Self::TraditionalChinese => "zh-Hant",
        }
    }

    /// The language's name in English.
    #[must_use]
    pub const fn english_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Spanish => "Spanish",
            Self::Italian => "Italian",
            Self::Japanese => "Japanese",
            Self::Korean => "Korean",
            Self::BrazilianPortuguese => "Brazilian Portuguese",
            Self::Russian => "Russian",
            Self::SimplifiedChinese => "Simplified Chinese",
            Self::TraditionalChinese => "Traditional Chinese",
        }
    }

    /// The language whose code is `code`, ignoring ASCII case.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.code().eq_ignore_ascii_case(code))
    }

    /// The language to show for a requested locale.
    ///
    /// Takes a BCP 47 tag (`ja-JP`, `zh-TW`) or a POSIX locale (`pt_BR.UTF-8`).
    /// An exact code wins. Otherwise both sides are expanded with likely
    /// subtags and the language and script must agree, a matching region
    /// preferred, so `zh-TW` and `zh-HK` are Traditional Chinese, `zh` and
    /// `zh-SG` Simplified, `pt-PT` Brazilian Portuguese and `it-CH` Italian.
    /// Anything else is English, NeeView's default.
    #[must_use]
    pub fn negotiate(requested: &str) -> Self {
        let requested = requested.trim();
        if let Some(exact) = Self::from_code(requested) {
            return exact;
        }
        // A POSIX locale's `.charset` and `@modifier` say nothing about language.
        let tag = requested
            .split(['.', '@'])
            .next()
            .unwrap_or_default()
            .replace('_', "-");
        let Ok(mut wanted) = tag.parse::<LanguageIdentifier>() else {
            return Self::English;
        };
        // An unknown language gains no script and matches nothing below.
        wanted.maximize();
        let mut same_script = None;
        for language in Self::ALL {
            let mut candidate = language.identifier();
            candidate.maximize();
            if candidate.language == wanted.language && candidate.script == wanted.script {
                if candidate.region == wanted.region {
                    return language;
                }
                same_script.get_or_insert(language);
            }
        }
        same_script.unwrap_or(Self::English)
    }

    /// The language as a Fluent locale.
    #[must_use]
    pub fn identifier(self) -> LanguageIdentifier {
        self.code()
            .parse()
            .expect("every language code is a valid tag")
    }

    /// The direction this language's interface runs.
    #[must_use]
    pub fn direction(self) -> UiDirection {
        UiDirection::of(&self.identifier())
    }

    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

/// The direction the interface is laid out in.
///
/// This follows the interface language and nothing else: a book's reading
/// order turns its pages, but never mirrors the toolbar, panels or palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UiDirection {
    /// Leading edge on the left.
    #[default]
    LeftToRight,
    /// Leading edge on the right: Arabic, Hebrew, Persian, Urdu and other
    /// right-to-left scripts.
    RightToLeft,
}

impl UiDirection {
    /// The direction of a locale's script. A top-to-bottom script lays out
    /// horizontal chrome left to right.
    #[must_use]
    pub fn of(locale: &LanguageIdentifier) -> Self {
        match locale.character_direction() {
            CharacterDirection::RTL => Self::RightToLeft,
            CharacterDirection::LTR | CharacterDirection::TTB => Self::LeftToRight,
        }
    }

    /// The direction of a BCP 47 tag, left to right when it does not parse.
    #[must_use]
    pub fn of_tag(tag: &str) -> Self {
        tag.parse()
            .map_or(Self::LeftToRight, |locale: LanguageIdentifier| {
                Self::of(&locale)
            })
    }

    /// Whether the layout is mirrored.
    #[must_use]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::RightToLeft)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_in_order() {
        let codes: Vec<_> = Language::ALL
            .iter()
            .map(|language| language.code())
            .collect();
        assert_eq!(
            codes,
            [
                "en", "es", "it-IT", "ja", "ko", "pt-BR", "ru", "zh-Hans", "zh-Hant"
            ]
        );
        for (index, language) in Language::ALL.into_iter().enumerate() {
            assert_eq!(language.index(), index);
            assert_eq!(Language::from_code(language.code()), Some(language));
            assert_eq!(language.identifier().to_string(), language.code());
        }
        assert_eq!(
            Language::from_code("ZH-hant"),
            Some(Language::TraditionalChinese)
        );
        assert_eq!(Language::Italian.english_name(), "Italian");
        let names: std::collections::HashSet<_> = Language::ALL
            .iter()
            .map(|language| language.english_name())
            .collect();
        assert_eq!(names.len(), Language::ALL.len());
        assert_eq!(Language::from_code("fr"), None);
    }

    #[test]
    fn requested_locales_negotiate_by_language_and_script() {
        for (requested, expected) in [
            ("ja", Language::Japanese),
            ("ja-JP", Language::Japanese),
            ("ja_JP.UTF-8", Language::Japanese),
            ("en-US", Language::English),
            ("en_GB.utf8@euro", Language::English),
            ("es-MX", Language::Spanish),
            ("it", Language::Italian),
            ("it-CH", Language::Italian),
            ("pt", Language::BrazilianPortuguese),
            ("pt-PT", Language::BrazilianPortuguese),
            ("ko-KR", Language::Korean),
            ("ru-RU", Language::Russian),
            ("zh", Language::SimplifiedChinese),
            ("zh-CN", Language::SimplifiedChinese),
            ("zh-SG", Language::SimplifiedChinese),
            ("zh-TW", Language::TraditionalChinese),
            ("zh-HK", Language::TraditionalChinese),
            ("zh-Hant-HK", Language::TraditionalChinese),
            (" zh-hans ", Language::SimplifiedChinese),
            ("fr-FR", Language::English),
            ("sr", Language::English),
            ("C", Language::English),
            ("POSIX", Language::English),
            ("", Language::English),
            ("not a locale", Language::English),
        ] {
            assert_eq!(Language::negotiate(requested), expected, "{requested}");
        }
    }

    #[test]
    fn right_to_left_scripts_mirror_the_interface() {
        for language in Language::ALL {
            assert_eq!(
                language.direction(),
                UiDirection::LeftToRight,
                "{language:?}"
            );
        }
        for tag in ["ar", "he", "fa-IR", "ur", "yi", "az-Arab", "pa-Arab"] {
            assert_eq!(UiDirection::of_tag(tag), UiDirection::RightToLeft, "{tag}");
            assert!(UiDirection::of_tag(tag).is_rtl());
        }
        for tag in ["en", "ja", "az-Latn", "mn-Mong", "", "@@"] {
            assert_eq!(UiDirection::of_tag(tag), UiDirection::LeftToRight, "{tag}");
        }
        assert!(!UiDirection::default().is_rtl());
    }
}
