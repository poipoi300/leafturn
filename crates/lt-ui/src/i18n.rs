//! The interface language as views use it.
//!
//! Views read the active language from `lt_i18n` every time they render, so
//! [`set_ui_language`] relabels the toolbar, panels, palette and settings of
//! every window on the next frame. [`mirror_row`] lays a row out from the
//! right for a right-to-left interface; a book's reading order never enters
//! into it.

use std::borrow::Cow;

use gpui_kit::{App, SharedString, Styled};
use lt_command::CommandSpec;
use lt_i18n::{Language, Localizer, UiDirection};

/// A Leafturn string, and the NeeView message that says the same thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text {
    /// Leafturn's English wording.
    pub english: &'static str,
    /// The NeeView resource key whose translation can stand for it.
    pub upstream: Option<&'static str>,
}

impl Text {
    /// A string NeeView has no counterpart for. It stays English until
    /// Leafturn translates it.
    #[must_use]
    pub const fn new(english: &'static str) -> Self {
        Self {
            english,
            upstream: None,
        }
    }

    /// A string whose meaning NeeView's message `key` carries in every language.
    #[must_use]
    pub const fn neeview(english: &'static str, key: &'static str) -> Self {
        Self {
            english,
            upstream: Some(key),
        }
    }

    /// The string in the interface language.
    #[must_use]
    pub fn get(self) -> Cow<'static, str> {
        lt_i18n::ui().translate(self.english, self.upstream)
    }

    /// [`Self::get`] for an element.
    #[must_use]
    pub fn shared(self) -> SharedString {
        match self.get() {
            Cow::Borrowed(text) => SharedString::new_static(text),
            Cow::Owned(text) => text.into(),
        }
    }
}

/// The settings window and the toolbar button that opens it.
pub const SETTINGS: Text = Text::neeview("Settings", "Word.Settings");
/// The page list panel and its toolbar button.
pub const PAGE_LIST: Text = Text::neeview("Page list", "Word.PageList");
/// The page list's toolbar button.
pub const PAGES: Text = Text::neeview("Pages", "Word.PageList");
/// The recent books panel, NeeView's history panel.
pub const RECENT_BOOKS: Text = Text::neeview("Recent books", "Word.History");
/// The filmstrip.
pub const FILMSTRIP: Text = Text::neeview("Filmstrip", "Word.Filmstrip");
/// The page slider's thumb.
pub const PAGE: Text = Text::neeview("Page", "Word.Page");
/// The light theme choice.
pub const LIGHT_THEME: Text = Text::neeview("Light theme", "ThemeType.Light");
/// The dark theme choice.
pub const DARK_THEME: Text = Text::neeview("Dark theme", "ThemeType.Dark");

/// A command's title in the interface language.
#[must_use]
pub fn command_title(spec: &CommandSpec) -> Cow<'static, str> {
    command_title_in(spec, lt_i18n::ui())
}

/// A command's title in `localizer`'s language: NeeView's name for the same
/// command where the language translates it, else Leafturn's English title.
#[must_use]
pub fn command_title_in(spec: &CommandSpec, localizer: &Localizer) -> Cow<'static, str> {
    localizer.translate(spec.title, spec.upstream_title_key().as_deref())
}

/// NeeView's English display name for the command (`Exit application` for
/// `app.close`), so a NeeView user's habits find it in any language. `None`
/// for a command NeeView has no one-to-one counterpart for.
#[must_use]
pub fn neeview_title(spec: &CommandSpec) -> Option<String> {
    Localizer::shared(Language::English).neeview(&spec.upstream_title_key()?, &[])
}

/// The interface language.
#[must_use]
pub fn ui_language() -> Language {
    lt_i18n::ui_language()
}

/// Makes `language` the interface language and redraws every window.
/// Returns whether it changed.
pub fn set_ui_language(language: Language, cx: &mut App) -> bool {
    let changed = lt_i18n::set_ui_language(language);
    if changed {
        cx.refresh_windows();
    }
    changed
}

/// The direction the interface lays out in.
#[must_use]
pub fn ui_direction() -> UiDirection {
    lt_i18n::ui_direction()
}

/// Forces the interface direction, or with `None` lets it follow the
/// language, and redraws every window. Returns whether it changed.
pub fn set_ui_direction(direction: Option<UiDirection>, cx: &mut App) -> bool {
    let changed = lt_i18n::set_ui_direction(direction);
    if changed {
        cx.refresh_windows();
    }
    changed
}

/// A row laid out from the interface's leading edge: as written left to
/// right, reversed for a right-to-left interface.
pub fn mirror_row<E: Styled>(row: E) -> E {
    if ui_direction().is_rtl() {
        row.flex_row_reverse()
    } else {
        row
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestApp, div};
    use lt_command::CommandId;

    use super::*;

    #[test]
    fn titles_follow_the_language_and_neeview_names_stay_english() {
        let english = Localizer::shared(Language::English);
        for spec in CommandId::all() {
            assert_eq!(command_title_in(spec, english), spec.title, "{}", spec.id);
        }
        let japanese = Localizer::shared(Language::Japanese);
        assert_eq!(
            command_title_in(CommandId::NextPage.spec(), japanese),
            "次のページに進む"
        );
        assert_eq!(
            command_title_in(CommandId::CommandPalette.spec(), japanese),
            "Command palette"
        );
        for language in Language::ALL {
            let localizer = Localizer::shared(language);
            for spec in CommandId::all() {
                let title = command_title_in(spec, localizer);
                let translated = spec
                    .upstream_title_key()
                    .is_some_and(|key| localizer.translates(&key));
                if language == Language::English || !translated {
                    assert_eq!(title, spec.title, "{language:?} {}", spec.id);
                } else {
                    assert_eq!(
                        Some(title.into_owned()),
                        localizer.neeview(&spec.upstream_title_key().unwrap(), &[]),
                        "{language:?} {}",
                        spec.id
                    );
                }
            }
        }
        assert_eq!(
            neeview_title(CommandId::from_dotted("app.close").unwrap().spec()).as_deref(),
            Some("Exit application")
        );
        assert_eq!(neeview_title(CommandId::CommandPalette.spec()), None);
    }

    // The language is process-wide: this relies on nextest running each test
    // in its own process, so no other test sees the switch.
    #[test]
    fn switching_language_relabels_strings_and_mirrors_rows() {
        assert_eq!(ui_language(), Language::English);
        assert_eq!(Text::neeview("Settings", "Word.Settings"), SETTINGS);
        assert_eq!(SETTINGS.get(), "Settings");
        assert_eq!(
            Text::new("Toolbar").shared(),
            SharedString::new_static("Toolbar")
        );
        assert_eq!(command_title(CommandId::NextPage.spec()), "Next page");
        let mut app = TestApp::new();
        app.update(|cx| {
            assert!(set_ui_language(Language::Japanese, cx));
            assert!(!set_ui_language(Language::Japanese, cx));
        });
        assert_eq!(ui_language(), Language::Japanese);
        assert_eq!(SETTINGS.get(), "設定");
        assert_eq!(PAGE_LIST.shared(), SharedString::from("ページリスト"));
        assert_eq!(RECENT_BOOKS.get(), "履歴");
        assert_eq!(Text::new("Toolbar").get(), "Toolbar");
        assert_eq!(
            command_title(CommandId::NextPage.spec()),
            "次のページに進む"
        );
        // Japanese is left to right, whatever a manga's reading order.
        assert_eq!(ui_direction(), UiDirection::LeftToRight);
        assert_eq!(mirror_row(div()).style().flex_direction, None);
        app.update(|cx| {
            assert!(set_ui_direction(Some(UiDirection::RightToLeft), cx));
            assert!(!set_ui_direction(Some(UiDirection::RightToLeft), cx));
        });
        assert!(mirror_row(div()).style().flex_direction.is_some());
        app.update(|cx| {
            assert!(set_ui_direction(None, cx));
            assert!(set_ui_language(Language::English, cx));
        });
        assert_eq!(SETTINGS.get(), "Settings");
    }
}
