//! Setting names in the interface language, and the names search knows.
//!
//! The catalogue itself stays one English table whatever the language, so a
//! `&'static Setting` keeps its identity across a language switch. Views ask
//! a setting for its name in a language instead: a setting with a NeeView
//! config path shows NeeView's label for that path (`View.RotateCenter` is
//! `ViewConfig.RotateCenter`), and a choice that is a member of the
//! property's enum shows NeeView's name for the member (`PageMode.SinglePage`),
//! wherever the language translates them. English keeps Leafturn's wording,
//! and descriptions stay Leafturn's own because NeeView's remarks describe
//! its own behaviour. Page titles use translations where the title matches.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use lt_i18n::{Language, Localizer};

use super::{Choice, Control, Page, SETTINGS, Setting};
use crate::neeview::schema::Schema;

/// One setting's names in one language.
struct Names {
    label: &'static str,
    /// Choice values and their labels, in the setting's order.
    choices: Box<[(&'static str, &'static str)]>,
}

/// The names of every catalogued setting in `localizer`'s language, by
/// `settings.toml` path, built once per language.
fn names(localizer: &Localizer) -> &'static HashMap<&'static str, Names> {
    static BUILT: [OnceLock<HashMap<&'static str, Names>>; Language::ALL.len()] =
        [const { OnceLock::new() }; Language::ALL.len()];
    let language = localizer.language();
    let slot = Language::ALL
        .iter()
        .position(|candidate| *candidate == language)
        .expect("every language is listed");
    BUILT[slot].get_or_init(|| {
        let localizer = Localizer::shared(language);
        SETTINGS
            .iter()
            .map(|setting| (setting.path, setting.names_in(localizer)))
            .collect()
    })
}

/// A string that lives as long as the per-language names it belongs to.
fn intern(text: Cow<'static, str>) -> &'static str {
    match text {
        Cow::Borrowed(text) => text,
        // Built once per language inside `names`' `OnceLock`.
        Cow::Owned(text) => Box::leak(text.into_boxed_str()),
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

impl Page {
    /// The page's navigation title in the interface language.
    #[must_use]
    pub fn localized_title(self) -> Cow<'static, str> {
        let key = match self {
            Self::Slider => Some("SettingPage.Slider"),
            Self::Loupe => Some("Word.Loupe"),
            _ => None,
        };
        lt_i18n::ui().translate(self.title(), key)
    }

    /// The sentence under the page title in the interface language. Leafturn
    /// has not translated it yet, so this is [`Self::summary`].
    #[must_use]
    pub fn localized_summary(self) -> &'static str {
        self.summary()
    }
}

impl Setting {
    fn names_in(&'static self, localizer: &Localizer) -> Names {
        let choices = match self.control {
            Control::Choice(choices) => choices
                .iter()
                .map(|choice| {
                    let key = self.upstream_choice_key(choice);
                    (choice.value, translate(localizer, choice.label, key))
                })
                .collect(),
            _ => Box::default(),
        };
        Names {
            label: translate(localizer, self.label, self.upstream_label_key()),
            choices,
        }
    }

    /// The setting's name in `localizer`'s language. A setting outside the
    /// catalogue keeps its own label.
    #[must_use]
    pub fn label_in(&self, localizer: &Localizer) -> &'static str {
        names(localizer)
            .get(self.path)
            .map_or(self.label, |names| names.label)
    }

    /// The setting's name in the interface language ([`lt_i18n::ui`]).
    #[must_use]
    pub fn localized_label(&self) -> &'static str {
        self.label_in(lt_i18n::ui())
    }

    /// The setting's description in the interface language. Leafturn has not
    /// translated its descriptions yet, so this is the English one.
    #[must_use]
    pub fn localized_description(&self) -> &'static str {
        self.description
    }

    /// `choice`'s name in `localizer`'s language. A choice the setting does
    /// not list, and a colour preset, keeps its own label.
    #[must_use]
    pub fn choice_label_in(&self, choice: &Choice, localizer: &Localizer) -> &'static str {
        names(localizer)
            .get(self.path)
            .and_then(|names| {
                names
                    .choices
                    .iter()
                    .find(|(value, _)| *value == choice.value)
            })
            .map_or(choice.label, |(_, label)| label)
    }

    /// `choice`'s name in the interface language ([`lt_i18n::ui`]).
    #[must_use]
    pub fn localized_choice_label(&self, choice: &Choice) -> &'static str {
        self.choice_label_in(choice, lt_i18n::ui())
    }

    /// NeeView's text key for this setting's label: its owning config class and
    /// property, `ViewConfig.RotateCenter` for `View.RotateCenter` or
    /// `BrushSource.Type` for `Background.CustomBackground.Type`.
    #[must_use]
    pub fn upstream_label_key(&self) -> Option<String> {
        let path = self.neeview?;
        // NeeView embeds `BrushSource.Color` inside `CustomBackgroundControl`
        // without a dedicated `BrushSource.Color` resource key.
        if path == "Background.CustomBackground.Color" {
            return None;
        }
        let (owner, key) = path.rsplit_once('.')?;
        let class = &Schema::neeview_46_3().config.get(owner)?.type_name;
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

    /// Names search matches besides the English ones: the label and choices
    /// in `localizer`'s language, and NeeView's label in English and in that
    /// language.
    pub(super) fn other_names(&self, localizer: &Localizer) -> Vec<Cow<'static, str>> {
        let mut names = vec![Cow::Borrowed(self.label_in(localizer))];
        if let Control::Choice(choices) = self.control {
            names.extend(
                choices
                    .iter()
                    .map(|choice| Cow::Borrowed(self.choice_label_in(choice, localizer))),
            );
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
