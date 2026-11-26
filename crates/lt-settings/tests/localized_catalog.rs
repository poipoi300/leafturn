//! Switching the interface language relabels settings without replacing the
//! catalogue, and keeps every name searchable. The language is process-wide:
//! this relies on nextest running each test in its own process.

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
    let catalogue = catalog::all();
    let rotate = catalog::find("View.RotateCenter").unwrap();
    assert_eq!(rotate.localized_label(), "Rotation centre");
    // NeeView's English label finds the setting in the English interface too.
    assert_eq!(paths("center of rotation"), ["View.RotateCenter"]);

    set_ui_language(Language::Japanese);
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
    // Leafturn's English label is an exact name and ranks first.
    assert_eq!(paths("Page mode")[0], "BookSettingDefault.PageMode");
    assert!(paths("nonsense query").is_empty());

    set_ui_language(Language::English);
    assert!(std::ptr::eq(catalog::all(), catalogue));
    assert_eq!(rotate.localized_label(), "Rotation centre");
}
