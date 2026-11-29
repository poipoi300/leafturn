//! The embedded bundles, checked without the reference checkout.

use fluent_bundle::FluentArgs;

use super::*;

/// Messages each language's own bundle defines, as `xtask restext2ftl` wrote
/// them. English includes one built-in modifier key name.
const OWN_MESSAGES: [(Language, usize); 9] = [
    (Language::English, 2707),
    (Language::Spanish, 2558),
    (Language::Italian, 2220),
    (Language::Japanese, 2695),
    (Language::Korean, 2688),
    (Language::BrazilianPortuguese, 2706),
    (Language::Russian, 2517),
    (Language::SimplifiedChinese, 2706),
    (Language::TraditionalChinese, 2057),
];

#[test]
fn every_embedded_bundle_parses_with_its_upstream_message_count() {
    for (language, count) in OWN_MESSAGES {
        let localizer = Localizer::new(language);
        assert_eq!(localizer.own_message_count(), count, "{language:?}");
        assert_eq!(localizer.language(), language);
        assert_eq!(localizer.direction(), UiDirection::LeftToRight);
    }
    let shared = resource(None)
        .entries()
        .filter(|entry| matches!(entry, ast::Entry::Message(_)))
        .count();
    assert_eq!(shared, 585);
}

#[test]
fn every_message_of_every_language_formats_without_errors() {
    let mut args = FluentArgs::new();
    args.set("arg0", "x");
    args.set("arg1", "y");
    let ids: Vec<&str> = resource(Some(Language::English))
        .entries()
        .chain(resource(None).entries())
        .filter_map(|entry| match entry {
            ast::Entry::Message(message) => Some(message.id.name),
            _ => None,
        })
        .collect();
    for language in Language::ALL {
        let localizer = Localizer::shared(language);
        for id in &ids {
            let message = localizer
                .bundle
                .get_message(id)
                .expect("every English id resolves");
            let pattern = message.value().expect("converted messages have values");
            let mut errors = Vec::new();
            localizer
                .bundle
                .format_pattern(pattern, Some(&args), &mut errors);
            assert!(errors.is_empty(), "{language:?} {id}: {errors:?}");
        }
    }
}

#[test]
fn neeview_messages_take_positional_arguments_and_select_variants() {
    let english = Localizer::shared(Language::English);
    assert_eq!(
        english
            .neeview("BookAddressInfo.Page", &[FluentValue::from(1)])
            .as_deref(),
        Some("1 page")
    );
    assert_eq!(
        english
            .neeview("BookAddressInfo.Page", &[FluentValue::from(3)])
            .as_deref(),
        Some("3 pages")
    );
    let russian = Localizer::shared(Language::Russian);
    assert_eq!(
        russian
            .neeview("BookAddressInfo.Page", &[FluentValue::from(1)])
            .as_deref(),
        Some("1 страница")
    );
    let japanese = Localizer::shared(Language::Japanese);
    assert_eq!(
        japanese
            .neeview("BookAddressInfo.Page", &[FluentValue::from(1)])
            .as_deref(),
        Some("1 ページ")
    );
    // A missing argument is shown the way Fluent recovers.
    assert_eq!(
        english.neeview("BookAddressInfo.Page", &[]).as_deref(),
        Some("{$arg0} pages")
    );
    assert_eq!(english.neeview("No.Such.Key", &[]), None);
    assert_eq!(english.neeview("not a key", &[]), None);
}

#[test]
fn references_menu_text_and_shared_aliases_resolve_in_the_language() {
    let japanese = Localizer::shared(Language::Japanese);
    let console = japanese.neeview("_ScriptManual.S4.P1", &[]).unwrap();
    assert!(
        console.contains("「オプション > スクリプト コンソールを開く」"),
        "{console}"
    );
    // `AddressBar.Back.ToolTip` is the shared alias `@Word.Back`.
    assert_eq!(
        japanese.neeview("AddressBar.Back.ToolTip", &[]),
        japanese.neeview("Word.Back", &[])
    );
    assert_eq!(
        Localizer::shared(Language::English)
            .neeview("Playlist.MoveUpButtonTips", &[])
            .as_deref(),
        Some("Ctrl key to move to top")
    );
}

#[test]
fn a_missing_translation_falls_back_to_neeview_english() {
    let italian = Localizer::shared(Language::Italian);
    let english = Localizer::shared(Language::English);
    assert!(!italian.translates("AppOption.Language"));
    assert_eq!(
        italian.neeview("AppOption.Language", &[]),
        english.neeview("AppOption.Language", &[])
    );
    assert!(italian.translates("Word.None"));
    assert_eq!(
        italian.neeview("Word.None", &[]).as_deref(),
        Some("Nessuno")
    );
}

#[test]
fn translation_status_follows_aliases_to_what_they_show() {
    let japanese = Localizer::shared(Language::Japanese);
    assert!(japanese.translates("Word.PageList"));
    assert!(japanese.translates("AddressBar.Back.ToolTip"));
    // Shared literals are language-neutral.
    assert!(japanese.translates("Const.Name"));
    assert!(!japanese.translates("No.Such.Key"));
    assert!(!japanese.translates("bad key"));
    let english = Localizer::shared(Language::English);
    assert!(english.translates("AppOption.Language"));
    assert!(english.translates("AddressBar.Back.ToolTip"));
    assert!(!english.translates("No.Such.Key"));
    let italian = Localizer::shared(Language::Italian);
    // The regex remarks go through the shared Homepage-DotNetRegex message.
    assert!(italian.translates("SearchOp.Alias.Match.Re.Remarks"));
    assert!(!italian.translates("BookConfig.FolderSortOrder"));

    let references = shared_references();
    let mut translated = italian.own.clone();
    // Resolve one layer at a time from Italian messages and shared literals.
    for _ in 0..MAX_ALIAS_DEPTH {
        let resolved: Vec<_> = references
            .iter()
            .filter(|(_, shown)| shown.iter().all(|id| translated.contains(id)))
            .map(|(&alias, _)| alias)
            .collect();
        translated.extend(resolved);
    }
    for alias in references.keys() {
        assert_eq!(
            italian.translates_id(alias, 0),
            translated.contains(alias),
            "{alias}"
        );
    }
}

#[test]
fn leafturn_strings_use_upstream_translations_only_where_the_language_has_one() {
    let english = Localizer::shared(Language::English);
    assert_eq!(
        english.translate("Page list", Some("Word.PageList")),
        "Page list"
    );
    let japanese = Localizer::shared(Language::Japanese);
    assert_eq!(
        japanese.translate("Page list", Some("Word.PageList")),
        "ページリスト"
    );
    assert_eq!(japanese.translate("Recent books", None), "Recent books");
    assert_eq!(
        japanese.translate("Toolbar", Some("No.Such.Key")),
        "Toolbar"
    );
    let traditional = Localizer::shared(Language::TraditionalChinese);
    assert_eq!(
        traditional.translate("Page list", Some("Word.PageList")),
        "頁面列表"
    );
    let italian = Localizer::shared(Language::Italian);
    // NeeView's English wording never replaces Leafturn's.
    assert_eq!(
        italian.translate("Language", Some("AppOption.Language")),
        "Language"
    );
}

#[test]
fn localizers_are_built_once_and_describe_themselves() {
    assert!(std::ptr::eq(
        Localizer::shared(Language::Korean),
        Localizer::shared(Language::Korean)
    ));
    let debug = format!("{:?}", Localizer::shared(Language::Korean));
    assert!(
        debug.starts_with("Localizer { language: Korean, own: 2688"),
        "{debug}"
    );
    assert!(std::ptr::eq(
        Localizer::shared(Language::Spanish).collator(),
        NaturalCollator::for_language(Language::Spanish)
    ));
}

#[test]
fn references_are_found_inside_selections_and_function_calls() {
    let resource = FluentResource::try_new(
        "a = { $arg0 ->\n    [1] { B }\n   *[other] { MENU_TEXT(C) } { NUMBER($n, style: \"decimal\") }\n}\nb = { { D } }\n"
            .to_owned(),
    )
    .unwrap();
    let mut found = Vec::new();
    for entry in resource.entries() {
        if let ast::Entry::Message(message) = entry {
            pattern_references(message.value.as_ref().unwrap(), &mut found);
        }
    }
    assert_eq!(found, ["B", "C", "D"]);
}
