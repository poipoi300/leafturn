//! Command titles in each interface language, from NeeView's command names.

use lt_command::CommandId;
use lt_i18n::{Language, Localizer};

#[test]
fn upstream_is_the_one_neeview_command_that_fixes_no_argument() {
    let upstream = |dotted: &str| CommandId::from_dotted(dotted).unwrap().spec().upstream();
    assert_eq!(upstream("page.next"), Some("NextPage"));
    assert_eq!(upstream("book.reload"), Some("ReLoad"));
    // SetFullScreen and CancelFullScreen fix the toggle's argument.
    assert_eq!(upstream("window.fullscreen"), Some("ToggleFullScreen"));
    // Four NeeView commands share `view.pan`; two fix `reading.order.set`.
    assert_eq!(upstream("view.pan"), None);
    assert_eq!(upstream("reading.order.set"), None);
    assert_eq!(upstream("view.background.set"), None);
    // Leafturn's own commands have no NeeView name.
    assert_eq!(upstream("app.palette"), None);
    assert_eq!(upstream("page.left"), None);
    assert_eq!(
        CommandId::NextPage.spec().upstream_title_key().as_deref(),
        Some("NextPageCommand")
    );
    assert_eq!(CommandId::CommandPalette.spec().upstream_title_key(), None);
    for spec in CommandId::all() {
        if let Some(name) = spec.upstream() {
            let binding = spec
                .legacy
                .iter()
                .find(|binding| binding.name == name)
                .unwrap();
            assert_eq!(binding.argument, None, "{}", spec.id);
        }
    }
}

#[test]
fn every_upstream_command_has_a_neeview_name() {
    let english = Localizer::shared(Language::English);
    for spec in CommandId::all() {
        if let Some(key) = spec.upstream_title_key() {
            let name = english.neeview(&key, &[]);
            assert!(
                name.is_some_and(|name| !name.is_empty()),
                "{}: {key}",
                spec.id
            );
        }
    }
}

#[test]
fn titles_follow_the_interface_language() {
    let english = Localizer::shared(Language::English);
    for spec in CommandId::all() {
        assert_eq!(spec.localized_title(english), spec.title, "{}", spec.id);
    }
    let japanese = Localizer::shared(Language::Japanese);
    assert_eq!(
        CommandId::NextPage.spec().localized_title(japanese),
        "次のページに進む"
    );
    assert_eq!(
        CommandId::CommandPalette.spec().localized_title(japanese),
        "Command palette"
    );
    for language in Language::ALL {
        let localizer = Localizer::shared(language);
        for spec in CommandId::all() {
            let title = spec.localized_title(localizer);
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
}
