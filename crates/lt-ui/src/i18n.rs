//! The interface language as views use it.
//!
//! Views read the active language from `lt_i18n` every time they render, so
//! [`set_ui_language`] relabels the toolbar, panels, palette and the
//! settings of every window on the next frame. Settings search matches names
//! in both languages. [`mirror_row`] lays a row out from the right for a
//! right-to-left interface; a book's reading order never enters into it.

use std::borrow::Cow;
use std::sync::OnceLock;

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
/// The page list's outline/bookmarks view.
pub const OUTLINE: Text = Text::new("Outline");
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
/// A video page's play button.
pub const PLAY: Text = Text::neeview("Play", "Word.Play");
/// A playing video page's pause button.
pub const PAUSE: Text = Text::new("Pause");
/// The play button while a video starts, which gives the start up.
pub const STOP: Text = Text::neeview("Stop", "Word.Stop");
/// A video page's mute switch.
pub const MUTE: Text = Text::neeview("Mute video", "MediaArchiveConfig.IsMuted");
/// A video page.
pub const VIDEO: Text = Text::neeview("Video", "Word.Video");

/// A command's names in one language, built once per language.
struct CommandNames {
    /// The title the palette shows.
    title: &'static str,
    /// NeeView's display name for the command it is one to one, when the
    /// language has one.
    upstream: Option<&'static str>,
    /// NeeView's display names for the commands that fix an argument
    /// (`CancelFullScreen` is "Full screen OFF"), by NeeView command name,
    /// where the language has them.
    fixed: Box<[(&'static str, &'static str)]>,
}

/// Every command's names in `language`, indexed by [`lt_command::CommandId`].
fn command_names(language: Language) -> &'static [CommandNames] {
    static BUILT: [OnceLock<Box<[CommandNames]>>; Language::ALL.len()] =
        [const { OnceLock::new() }; Language::ALL.len()];
    let slot = Language::ALL
        .iter()
        .position(|candidate| *candidate == language)
        .expect("every language is listed");
    BUILT[slot].get_or_init(|| {
        let localizer = Localizer::shared(language);
        // NeeView's text for a key, when this language has its own.
        let shown = |key: &str| -> Option<&'static str> {
            localizer
                .translates(key)
                .then(|| localizer.neeview(key, &[]))
                .flatten()
                .map(|text| &*Box::leak(text.into_boxed_str()))
        };
        let commands = lt_command::CommandId::all();
        let names: Box<[CommandNames]> = commands
            .iter()
            .map(|spec| {
                let upstream = spec.upstream_title_key().and_then(|key| shown(&key));
                let fixed = spec
                    .legacy
                    .iter()
                    .filter(|binding| binding.argument.is_some())
                    .filter_map(|binding| {
                        shown(&format!("{}Command", binding.name))
                            .map(|display| (binding.name, display))
                    })
                    .collect();
                CommandNames {
                    title: if language == Language::English {
                        spec.title
                    } else {
                        upstream.unwrap_or(spec.title)
                    },
                    upstream,
                    fixed,
                }
            })
            .collect();
        assert!(
            commands
                .iter()
                .enumerate()
                .all(|(index, spec)| spec.id as usize == index),
            "the roster lists commands in ID order"
        );
        names
    })
}

/// A command's title in the interface language.
#[must_use]
pub fn command_title(spec: &CommandSpec) -> &'static str {
    command_title_in(spec, lt_i18n::ui())
}

/// A command's title in `localizer`'s language: NeeView's name for the same
/// command where the language translates it, else Leafturn's English title.
#[must_use]
pub fn command_title_in(spec: &CommandSpec, localizer: &Localizer) -> &'static str {
    command_names(localizer.language())[spec.id as usize].title
}

/// NeeView's English display name for the command (`Exit application` for
/// `app.close`), so a NeeView user's habits find it in any language. `None`
/// for a command NeeView has no one-to-one counterpart for.
#[must_use]
pub fn neeview_title(spec: &CommandSpec) -> Option<&'static str> {
    command_names(Language::English)[spec.id as usize].upstream
}

/// NeeView's display names for the commands that fix one of `spec`'s
/// arguments, with the NeeView command each names: English first, then the
/// interface language's where it has its own.
pub fn neeview_fixed_names(
    spec: &CommandSpec,
) -> impl Iterator<Item = (&'static str, &'static str)> {
    let english = command_names(Language::English)[spec.id as usize]
        .fixed
        .iter();
    let language = lt_i18n::ui_language();
    let own = (language != Language::English)
        .then(|| command_names(language)[spec.id as usize].fixed.iter())
        .into_iter()
        .flatten();
    english.chain(own).copied()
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
                        Some(title.to_owned()),
                        localizer.neeview(&spec.upstream_title_key().unwrap(), &[]),
                        "{language:?} {}",
                        spec.id
                    );
                }
            }
        }
        assert_eq!(
            neeview_title(CommandId::from_dotted("app.close").unwrap().spec()),
            Some("Exit application")
        );
        let fullscreen = CommandId::from_dotted("window.fullscreen").unwrap().spec();
        assert!(
            neeview_fixed_names(fullscreen)
                .any(|name| name == ("CancelFullScreen", "Full screen OFF"))
        );
        assert_eq!(neeview_fixed_names(CommandId::NextPage.spec()).count(), 0);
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
