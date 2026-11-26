//! Switching the interface language relabels the catalogue and keeps every
//! name searchable. One test per binary, since the language is process-wide.

use lt_i18n::{Language, set_ui_language};
use lt_settings::native::catalog::{self, Page};

fn paths(query: &str) -> Vec<&'static str> {
    catalog::search(query)
        .into_iter()
        .map(|setting| setting.path)
        .collect()
}

#[test]
fn search_finds_settings_by_any_name_in_any_language() {
    assert_eq!(
        catalog::find("View.RotateCenter").unwrap().label,
        "Rotation centre"
    );
    // NeeView's English label finds the setting in the English interface too.
    assert_eq!(paths("center of rotation"), ["View.RotateCenter"]);

    set_ui_language(Language::Japanese);
    let rotate = catalog::find("View.RotateCenter").unwrap();
    assert_eq!(rotate.label, "回転の中心");
    assert!(std::ptr::eq(
        catalog::all().first().unwrap(),
        catalog::find("Theme.ThemeType").unwrap()
    ));
    assert_eq!(Page::View.settings().next().unwrap().label, "回転の中心");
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
    // A choice's English label still finds its setting.
    assert!(paths("facing").contains(&"BookSettingDefault.PageMode"));
    // Leafturn's English label is an exact name and ranks first.
    assert_eq!(paths("Page mode")[0], "BookSettingDefault.PageMode");
    assert!(paths("nonsense query").is_empty());

    set_ui_language(Language::English);
    assert_eq!(
        catalog::find("View.RotateCenter").unwrap().label,
        "Rotation centre"
    );
}
