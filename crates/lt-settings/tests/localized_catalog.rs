//! Switching the interface language relabels settings without replacing the
//! catalogue, and keeps every name searchable. The language is process-wide:
//! this relies on nextest running each test in its own process.

use lt_i18n::{Language, set_ui_language};
use lt_settings::native::catalog::{self, Page};
use lt_settings::native::{NativeSettings, SettingsFile};

fn paths(query: &str) -> Vec<&'static str> {
    catalog::search(query)
        .into_iter()
        .map(|setting| setting.path)
        .collect()
}

#[test]
fn all_bundled_languages_are_offered_with_english_as_the_profile_default() {
    use lt_settings::native::catalog::{Control, SettingValue};

    let setting = catalog::find("System.Language").expect("language is a reader setting");
    let Control::Choice(choices) = setting.control else {
        panic!("language is a choice");
    };
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.value)
            .collect::<Vec<_>>(),
        Language::ALL.map(Language::code),
    );
    assert_eq!(
        setting.value(&NativeSettings::default()),
        SettingValue::Text("en".into()),
    );
}

#[test]
fn language_settings_keep_the_existing_profile_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let file = SettingsFile::new(path.clone());
    std::fs::write(&path, "schema_version = 1\n").unwrap();
    assert_eq!(file.load().unwrap().settings().language, Language::English);
    assert!(!file.load().unwrap().settings().localized_filename_sort);

    file.save(&NativeSettings::default()).unwrap();
    let raw: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    let system = raw["System"].as_table().unwrap();
    assert_eq!(system.len(), 1);
    assert_eq!(
        system["default_source"].as_str(),
        Some("leafturn-1-system-config")
    );
}

#[test]
fn search_finds_settings_by_any_name_in_any_language() {
    let catalogue = catalog::all();
    let rotate = catalog::find("View.RotateCenter").unwrap();
    assert_eq!(rotate.localized_label(), "Rotation centre");
    // NeeView's English label finds the setting in the English interface too.
    assert_eq!(paths("center of rotation"), ["View.RotateCenter"]);

    set_ui_language(Language::Japanese);
    assert_eq!(
        catalog::find("System.Language").unwrap().localized_label(),
        "言語"
    );
    assert_eq!(paths("言語")[0], "System.Language");
    // The catalogue and its settings are the same objects in every language.
    assert!(std::ptr::eq(catalog::all(), catalogue));
    assert!(std::ptr::eq(
        catalog::find("View.RotateCenter").unwrap(),
        rotate
    ));
    assert!(std::ptr::eq(catalog::search("回転の中心")[0], rotate));
    assert_eq!(rotate.label, "Rotation centre");
    assert_eq!(rotate.localized_label(), "回転の中心");
    assert_eq!(
        Page::View.settings().next().unwrap().localized_label(),
        "回転の中心"
    );
    // The localized label, NeeView's labels and paths, and Leafturn's
    // English name all find it.
    assert!(paths("回転").contains(&"View.RotateCenter"));
    for query in [
        "回転の中心",
        "View.RotateCenter",
        "rotate center",
        "Center of rotation",
        "rotation centre",
    ] {
        assert_eq!(paths(query)[0], "View.RotateCenter", "{query}");
    }
    assert_eq!(paths("rotation centre").len(), 1);
    // A choice's English and Japanese labels both find its setting.
    assert!(paths("facing").contains(&"BookSettingDefault.PageMode"));
    assert!(paths("1 ページ表示").contains(&"BookSettingDefault.PageMode"));
    for page in ["Slider", "スライダー"] {
        assert!(paths(page).contains(&"Slider.SliderIndexLayout"));
    }
    // Leafturn's English label is an exact name and ranks first.
    assert_eq!(paths("Page mode")[0], "BookSettingDefault.PageMode");
    assert!(paths("nonsense query").is_empty());

    set_ui_language(Language::English);
    assert!(std::ptr::eq(catalog::all(), catalogue));
    assert_eq!(rotate.localized_label(), "Rotation centre");
}

#[test]
fn neeview_labels_are_exact_names_in_any_case_and_language() {
    // NeeView's English label names its setting exactly, so it ranks first
    // ahead of a setting it only partly matches.
    let auto_rotate = catalog::find("View.AutoRotatePolicy").unwrap();
    assert!(auto_rotate.named_by("Auto rotate policy"));
    assert_eq!(paths("Auto rotate policy")[0], "View.AutoRotatePolicy");

    set_ui_language(Language::Russian);
    let rotate = catalog::find("View.RotateCenter").unwrap();
    // Case is ignored beyond ASCII, for NeeView's label in the language.
    for name in ["Центр вращения", "центр вращения", "ЦЕНТР ВРАЩЕНИЯ"]
    {
        assert!(rotate.named_by(name), "{name}");
    }
    assert!(rotate.named_by("center of rotation"));
    assert!(!rotate.named_by("центр"));
    assert_eq!(paths("центр вращения")[0], "View.RotateCenter");
    assert_eq!(paths("политика автоповорота")[0], "View.AutoRotatePolicy");
    set_ui_language(Language::English);
}
