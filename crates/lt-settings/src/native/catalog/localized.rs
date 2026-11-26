//! The catalogue in the interface language, and the names search knows.
//!
//! A setting with a NeeView config path shows NeeView's label for that path
//! (`View.RotateCenter` is `ViewConfig.RotateCenter`), and a choice that is a
//! member of the property's enum shows NeeView's name for the member
//! (`PageMode.SinglePage`), wherever the language translates them. English
//! keeps Leafturn's wording, and descriptions stay Leafturn's own: NeeView's
//! remarks describe NeeView's behaviour, not Leafturn's.

use std::borrow::Cow;
use std::sync::OnceLock;

use lt_i18n::{Language, Localizer};

use super::{Choice, Control, SETTINGS, Setting};
use crate::neeview::schema::Schema;

/// The catalogue for `localizer`'s language, built once per language. English
/// is the catalogue itself.
pub(super) fn catalog(localizer: &Localizer) -> &'static [Setting] {
    static BUILT: [OnceLock<Box<[Setting]>>; Language::ALL.len()] =
        [const { OnceLock::new() }; Language::ALL.len()];
    let language = localizer.language();
    if language == Language::English {
        return SETTINGS;
    }
    let slot = Language::ALL
        .iter()
        .position(|candidate| *candidate == language)
        .expect("every language is listed");
    BUILT[slot].get_or_init(|| {
        let localizer = Localizer::shared(language);
        SETTINGS
            .iter()
            .map(|setting| localize(setting, localizer))
            .collect()
    })
}

/// A string that lives as long as the per-language catalogue it belongs to.
fn intern(text: Cow<'static, str>) -> &'static str {
    match text {
        Cow::Borrowed(text) => text,
        // Built once per language inside `catalog`'s `OnceLock`.
        Cow::Owned(text) => Box::leak(text.into_boxed_str()),
    }
}

fn localize(setting: &'static Setting, localizer: &Localizer) -> Setting {
    let label = translate(localizer, setting.label, setting.upstream_label_key());
    let control = match setting.control {
        Control::Choice(choices) => {
            let localized: Vec<Choice> = choices
                .iter()
                .map(|choice| Choice {
                    label: translate(localizer, choice.label, setting.upstream_choice_key(choice)),
                    ..*choice
                })
                .collect();
            Control::Choice(Box::leak(localized.into_boxed_slice()))
        }
        other => other,
    };
    Setting {
        label,
        control,
        ..*setting
    }
}

fn translate(localizer: &Localizer, english: &'static str, key: Option<String>) -> &'static str {
    intern(localizer.translate(english, key.filter(|key| reusable(key)).as_deref()))
}

/// Whether NeeView's text at `key` can stand for a Leafturn string. Text that
/// names Windows (`ThemeType.System` is "Follow Windows settings") is wrong
/// on Linux and macOS.
fn reusable(key: &str) -> bool {
    Localizer::shared(Language::English)
        .neeview(key, &[])
        .is_some_and(|english| !english.contains("Windows"))
}

impl Setting {
    /// NeeView's text key for this setting's label: its config class and
    /// property, `ViewConfig.RotateCenter` for `View.RotateCenter`.
    #[must_use]
    pub fn upstream_label_key(&self) -> Option<String> {
        let (table, key) = self.neeview?.split_once('.')?;
        let class = &Schema::neeview_46_3().config.get(table)?.type_name;
        Some(format!("{class}.{key}"))
    }

    /// NeeView's text key for a choice that is a member of the property's
    /// enum, `PageMode.SinglePage`.
    #[must_use]
    pub fn upstream_choice_key(&self, choice: &Choice) -> Option<String> {
        let schema = Schema::neeview_46_3();
        let enumeration = schema
            .config
            .get(self.neeview?)?
            .value
            .enumeration
            .as_ref()?;
        schema
            .enum_has(enumeration, choice.value)
            .then(|| format!("{enumeration}.{}", choice.value))
    }

    /// The setting as Leafturn names it in English.
    pub(super) fn source(&self) -> &'static Self {
        SETTINGS
            .iter()
            .find(|source| source.path == self.path)
            .expect("localized settings come from the catalogue")
    }

    /// Names search matches besides the setting's own: Leafturn's English
    /// label and choices, and NeeView's label in English and in the
    /// interface language.
    pub(super) fn other_names(&self, localizer: &Localizer) -> Vec<Cow<'static, str>> {
        let source = self.source();
        let mut names = vec![Cow::Borrowed(source.label)];
        if let Control::Choice(choices) = source.control {
            names.extend(choices.iter().map(|choice| Cow::Borrowed(choice.label)));
        }
        if let Some(key) = self.upstream_label_key() {
            for language in [Localizer::shared(Language::English), localizer] {
                names.extend(language.neeview(&key, &[]).map(Cow::Owned));
            }
        }
        names
    }
}

#[cfg(test)]
mod tests;
