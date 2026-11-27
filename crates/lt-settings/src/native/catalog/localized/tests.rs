//! Setting names in each interface language, with explicit localizers.

use super::super::{Page, all};
use super::*;

fn setting<'a>(catalog: &'a [Setting], path: &str) -> &'a Setting {
    catalog.iter().find(|setting| setting.path == path).unwrap()
}

fn choice<'a>(setting: &'a Setting, value: &str) -> &'a Choice {
    let Control::Choice(choices) = setting.control else {
        panic!("{} is not a choice", setting.path);
    };
    choices.iter().find(|choice| choice.value == value).unwrap()
}

#[test]
fn upstream_keys_come_from_the_neeview_schema() {
    let catalog = SETTINGS;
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
    for setting in SETTINGS {
        let Some(key) = setting.upstream_label_key() else {
            assert!(
                setting.neeview.is_none()
                    || setting.neeview == Some("Background.CustomBackground.Color"),
                "{}",
                setting.path
            );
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
fn english_names_are_leafturns_own() {
    let english = Localizer::shared(Language::English);
    for source in SETTINGS {
        assert!(std::ptr::eq(source.label_in(english), source.label));
        if let Control::Choice(choices) = source.control {
            for choice in choices {
                assert_eq!(source.choice_label_in(choice, english), choice.label);
            }
        }
    }
}

#[test]
fn other_languages_show_neeview_labels_and_keep_everything_else() {
    let japanese = Localizer::shared(Language::Japanese);
    let label = |path: &str| setting(SETTINGS, path).label_in(japanese);
    let choice_label = |path: &str, value: &str| {
        let setting = setting(SETTINGS, path);
        setting.choice_label_in(choice(setting, value), japanese)
    };
    assert_eq!(label("View.RotateCenter"), "回転の中心");
    // The names are built once per language.
    assert!(std::ptr::eq(
        label("View.RotateCenter"),
        label("View.RotateCenter")
    ));
    assert_eq!(label("Theme.ThemeType"), "テーマの種類");
    // Leafturn's own settings stay in English until Leafturn translates them.
    assert_eq!(label("Background.AutoIntensity"), "Page colour strength");
    assert_eq!(
        choice_label("BookSettingDefault.PageMode", "SinglePage"),
        "1 ページ表示"
    );
    assert_eq!(
        choice_label("BookSettingDefault.PageMode", "WidePage"),
        "2 ページ表示"
    );
    // NeeView stores the theme as an opaque `ThemeSource`, not an enum, so
    // its choices have no member names to borrow.
    assert_eq!(choice_label("Theme.ThemeType", "Dark"), "Dark");
    assert_eq!(
        choice_label("BookSettingDefault.BookReadOrder", "RightToLeft"),
        "右開き"
    );
    assert_eq!(
        choice_label("Background.BackgroundType", "Themed"),
        "Match theme"
    );
    // Colour presets, and choices the setting does not list, keep their labels.
    let black = setting(SETTINGS, "Background.BlackColor");
    let Control::Color(presets) = black.control else {
        panic!("a colour");
    };
    assert_eq!(black.choice_label_in(&presets[0], japanese), "Black");
    let stranger = Choice {
        value: "Nothing",
        label: "Nothing at all",
    };
    let page_mode = setting(SETTINGS, "BookSettingDefault.PageMode");
    assert_eq!(
        page_mode.choice_label_in(&stranger, japanese),
        "Nothing at all"
    );
    // A setting outside the catalogue keeps its own label.
    let outsider = Setting {
        path: "Nowhere.Else",
        label: "Outsider",
        ..*page_mode
    };
    assert_eq!(outsider.label_in(japanese), "Outsider");
    assert_eq!(
        outsider.choice_label_in(&stranger, japanese),
        "Nothing at all"
    );
}

#[test]
fn an_untranslated_neeview_label_keeps_leafturns_english() {
    let english = Localizer::shared(Language::English);
    let localizer = Localizer::shared(Language::TraditionalChinese);
    for source in SETTINGS {
        let translated = source
            .upstream_label_key()
            .is_some_and(|key| localizer.translates(&key) && reusable(&key));
        if translated {
            assert_eq!(
                Some(source.label_in(localizer).to_owned()),
                localizer.neeview(&source.upstream_label_key().unwrap(), &[]),
                "{}",
                source.path
            );
        } else {
            assert_eq!(source.label_in(localizer), source.label, "{}", source.path);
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
    let rotate = setting(SETTINGS, "View.RotateCenter");
    let names = rotate.other_names(japanese);
    assert_eq!(
        names,
        [
            "回転の中心",
            "表示の中心",
            "画像の中心",
            "マウス ポインター位置",
            "自動",
            "Center of rotation",
            "回転の中心"
        ]
    );
    let intensity = setting(SETTINGS, "Background.AutoIntensity");
    assert_eq!(intensity.other_names(japanese), ["Page colour strength"]);
    let page_mode = setting(SETTINGS, "BookSettingDefault.PageMode");
    let names = page_mode.other_names(japanese);
    assert!(names.contains(&Cow::Borrowed("1 ページ表示")), "{names:?}");
}

#[test]
fn the_catalogue_and_page_names_are_the_english_tables() {
    assert!(std::ptr::eq(all(), SETTINGS));
    for page in Page::ALL {
        assert_eq!(page.localized_title(), page.title());
        assert_eq!(page.localized_summary(), page.summary());
    }
    let rotate = setting(SETTINGS, "View.RotateCenter");
    assert_eq!(rotate.localized_label(), "Rotation centre");
    assert_eq!(rotate.localized_description(), rotate.description);
    let page_mode = setting(SETTINGS, "BookSettingDefault.PageMode");
    let single = choice(page_mode, "SinglePage");
    assert_eq!(page_mode.localized_choice_label(single), single.label);
    assert_eq!(
        Page::View.settings().count(),
        SETTINGS.iter().filter(|s| s.page == Page::View).count()
    );
}
