//! The catalogue in each interface language, with explicit localizers.

use super::super::{Page, all};
use super::*;

fn setting<'a>(catalog: &'a [Setting], path: &str) -> &'a Setting {
    catalog.iter().find(|setting| setting.path == path).unwrap()
}

fn choice_label(setting: &Setting, value: &str) -> &'static str {
    let Control::Choice(choices) = setting.control else {
        panic!("{} is not a choice", setting.path);
    };
    choices
        .iter()
        .find(|choice| choice.value == value)
        .unwrap()
        .label
}

#[test]
fn upstream_keys_come_from_the_neeview_schema() {
    let catalog = catalog(Localizer::shared(Language::English));
    let key = |path: &str| setting(catalog, path).upstream_label_key();
    assert_eq!(
        key("View.RotateCenter").as_deref(),
        Some("ViewConfig.RotateCenter")
    );
    assert_eq!(
        key("BookSettingDefault.PageMode").as_deref(),
        Some("BookSettingConfig.PageMode")
    );
    assert_eq!(
        key("BookSettingPolicy.SortMode").as_deref(),
        Some("BookSettingPolicyConfig.SortMode")
    );
    // Leafturn's own settings have no NeeView path.
    assert_eq!(key("Background.AutoIntensity"), None);
    let page_mode = setting(catalog, "BookSettingDefault.PageMode");
    let choice = |value: &'static str| Choice { value, label: "" };
    assert_eq!(
        page_mode
            .upstream_choice_key(&choice("SinglePage"))
            .as_deref(),
        Some("PageMode.SinglePage")
    );
    assert_eq!(page_mode.upstream_choice_key(&choice("Nothing")), None);
    // Themed is Leafturn's canvas, not a member of NeeView's BackgroundType.
    let canvas = setting(catalog, "Background.BackgroundType");
    assert_eq!(canvas.upstream_choice_key(&choice("Themed")), None);
    assert_eq!(
        canvas.upstream_choice_key(&choice("Auto")).as_deref(),
        Some("BackgroundType.Auto")
    );
    let black = setting(catalog, "Background.BlackColor");
    assert_eq!(black.upstream_choice_key(&choice("#000000")), None);
}

#[test]
fn every_neeview_setting_has_a_neeview_label_in_english() {
    let english = Localizer::shared(Language::English);
    let mut labelled = 0;
    for setting in catalog(english) {
        let Some(key) = setting.upstream_label_key() else {
            assert!(setting.neeview.is_none(), "{}", setting.path);
            continue;
        };
        assert!(
            english.neeview(&key, &[]).is_some(),
            "{}: {key}",
            setting.path
        );
        labelled += 1;
    }
    assert!(labelled >= 50, "{labelled}");
}

#[test]
fn english_is_the_catalogue_itself() {
    assert!(std::ptr::eq(
        catalog(Localizer::shared(Language::English)),
        SETTINGS
    ));
}

#[test]
fn other_languages_show_neeview_labels_and_keep_everything_else() {
    let japanese = catalog(Localizer::shared(Language::Japanese));
    assert!(std::ptr::eq(
        japanese,
        catalog(Localizer::shared(Language::Japanese))
    ));
    assert_eq!(japanese.len(), SETTINGS.len());
    for (localized, source) in japanese.iter().zip(SETTINGS) {
        assert_eq!(localized.path, source.path);
        assert_eq!(localized.page, source.page);
        assert_eq!(localized.neeview, source.neeview);
        assert_eq!(localized.description, source.description);
        assert!(std::ptr::eq(localized.source(), source));
    }
    let rotate = setting(japanese, "View.RotateCenter");
    assert_eq!(rotate.label, "回転の中心");
    assert_eq!(setting(japanese, "Theme.ThemeType").label, "テーマの種類");
    // Leafturn's own settings stay in English until Leafturn translates them.
    assert_eq!(
        setting(japanese, "Background.AutoIntensity").label,
        "Page colour strength"
    );
    let page_mode = setting(japanese, "BookSettingDefault.PageMode");
    assert_eq!(choice_label(page_mode, "SinglePage"), "1 ページ表示");
    assert_eq!(choice_label(page_mode, "WidePage"), "2 ページ表示");
    // NeeView stores the theme as an opaque `ThemeSource`, not an enum, so
    // its choices have no member names to borrow.
    let theme = setting(japanese, "Theme.ThemeType");
    assert_eq!(choice_label(theme, "Dark"), "Dark");
    let order = setting(japanese, "BookSettingDefault.BookReadOrder");
    assert_eq!(choice_label(order, "RightToLeft"), "右開き");
    let canvas = setting(japanese, "Background.BackgroundType");
    assert_eq!(choice_label(canvas, "Themed"), "Match theme");
    let Control::Color(presets) = setting(japanese, "Background.BlackColor").control else {
        panic!("a colour");
    };
    assert_eq!(presets[0].label, "Black");
}

#[test]
fn an_untranslated_neeview_label_keeps_leafturns_english() {
    let traditional = catalog(Localizer::shared(Language::TraditionalChinese));
    let english = Localizer::shared(Language::English);
    let localizer = Localizer::shared(Language::TraditionalChinese);
    for (localized, source) in traditional.iter().zip(SETTINGS) {
        let translated = source
            .upstream_label_key()
            .is_some_and(|key| localizer.translates(&key) && reusable(&key));
        if translated {
            assert_eq!(
                Some(localized.label.to_owned()),
                localizer.neeview(&source.upstream_label_key().unwrap(), &[]),
                "{}",
                source.path
            );
        } else {
            assert_eq!(localized.label, source.label, "{}", source.path);
        }
    }
    assert!(!reusable("ThemeType.System"));
    assert!(reusable("ThemeType.Dark"));
    assert!(!reusable("No.Such.Key"));
    assert!(
        english
            .neeview("ThemeType.System", &[])
            .unwrap()
            .contains("Windows")
    );
}

#[test]
fn other_names_hold_english_and_neeview_names() {
    let japanese = Localizer::shared(Language::Japanese);
    let rotate = setting(catalog(japanese), "View.RotateCenter");
    let names = rotate.other_names(japanese);
    assert_eq!(
        names,
        [
            "Rotation centre",
            "View",
            "Page",
            "Pointer",
            "Automatic",
            "Center of rotation",
            "回転の中心"
        ]
    );
    let intensity = setting(SETTINGS, "Background.AutoIntensity");
    assert_eq!(intensity.other_names(japanese), ["Page colour strength"]);
}

#[test]
fn the_active_catalogue_is_english_by_default() {
    assert!(std::ptr::eq(all(), SETTINGS));
    assert_eq!(
        Page::View.settings().count(),
        SETTINGS.iter().filter(|s| s.page == Page::View).count()
    );
}
