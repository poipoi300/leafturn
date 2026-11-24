//! The settings window's catalogue: values, validation, search and sparse saves.

use std::fs;

use lt_core::{book_setting::PageMode, notice::ShowMessageStyle, view_transform::TransformCenter};
use lt_settings::native::{
    NativeSettings, SettingIssue, SettingsFile,
    catalog::{self, Control, Page, Range, SettingValue, Unit},
};
use lt_theme::{BackgroundMode, ThemeType};
use toml::{Table, Value};

fn text(value: &str) -> SettingValue {
    SettingValue::Text(value.into())
}

#[test]
fn every_catalogued_value_round_trips_through_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = SettingsFile::new(directory.path().join("settings.toml"));
    for setting in catalog::all() {
        let default = setting.default_value();
        let values = match setting.control {
            Control::Choice(choices) => {
                assert!(
                    choices.iter().any(|choice| default == text(choice.value)),
                    "{} default {default:?} is offered",
                    setting.path
                );
                choices.iter().map(|choice| text(choice.value)).collect()
            }
            Control::Toggle => vec![SettingValue::Bool(true), SettingValue::Bool(false)],
            Control::Number(range) => {
                let SettingValue::Number(number) = default else {
                    panic!("{} is a number", setting.path);
                };
                assert!(
                    (range.min..=range.max).contains(&number),
                    "{} default in range",
                    setting.path
                );
                vec![
                    SettingValue::Number(range.min),
                    SettingValue::Number(range.max),
                ]
            }
        };
        for value in values {
            let mut settings = NativeSettings::default();
            setting.set(&mut settings, &value).unwrap();
            assert_eq!(setting.value(&settings), value, "{}", setting.path);
            assert_eq!(setting.is_default(&settings), value == default);
            file.save(&settings).unwrap();
            let loaded = file.load().unwrap().settings().clone();
            assert_eq!(loaded, settings, "{} = {value:?}", setting.path);
            setting.reset(&mut settings);
            assert_eq!(settings, NativeSettings::default(), "{}", setting.path);
        }
    }
}

#[test]
fn invalid_values_are_refused_and_leave_the_settings_unchanged() {
    let mut settings = NativeSettings::default();
    let before = settings.clone();
    for (path, value, reason) in [
        ("Theme.ThemeType", text("HighContrast"), "unknown variant"),
        (
            "Background.BackgroundType",
            text("Check"),
            "unknown variant",
        ),
        (
            "BookSettingPolicy.Page",
            text("Continue"),
            "unknown variant",
        ),
        ("View.IsKeepAngle", text("yes"), "invalid type"),
        (
            "BookSettingDefault.BaseScale",
            SettingValue::Number(0.0),
            "BaseScale",
        ),
        (
            "View.ScrollDuration",
            SettingValue::Number(-1.0),
            "ScrollDuration",
        ),
    ] {
        let setting = catalog::find(path).unwrap();
        let issue = setting.set(&mut settings, &value).unwrap_err();
        assert!(
            matches!(&issue, SettingIssue::InvalidValue { reason: r, .. } if r.contains(reason)),
            "{path}: {issue}"
        );
        assert_eq!(settings, before);
    }
}

#[test]
fn edits_change_the_reader_model_and_save_sparsely() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut settings = NativeSettings::default();
    for (name, value) in [
        ("Theme.ThemeType", text("Light")),
        ("Background.BackgroundType", text("White")),
        ("BookSettingDefault.PageMode", text("WidePage")),
        ("View.RotateCenter", text("Cursor")),
    ] {
        catalog::find(name)
            .unwrap()
            .set(&mut settings, &value)
            .unwrap();
    }
    assert_eq!(settings.theme, ThemeType::Light);
    assert_eq!(settings.background, BackgroundMode::White);
    assert_eq!(settings.default_book.page_mode, PageMode::WidePage);
    assert_eq!(
        settings.view_transforms.rotate_center,
        TransformCenter::Cursor
    );
    // The current book values are separate from the template.
    assert_eq!(settings.current_book.page_mode, PageMode::SinglePage);

    // Back to the default: the theme key leaves the file.
    catalog::find("Theme.ThemeType")
        .unwrap()
        .set(&mut settings, &text("Dark"))
        .unwrap();
    file.save(&settings).unwrap();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    let keys = |table: &str| {
        document[table]
            .as_table()
            .unwrap()
            .keys()
            .filter(|key| *key != "default_source")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys("Theme"), Vec::<String>::new());
    assert_eq!(keys("Background"), ["BackgroundType"]);
    assert_eq!(keys("BookSettingDefault"), ["PageMode"]);
    assert_eq!(keys("BookSetting"), Vec::<String>::new());
    assert_eq!(keys("View"), ["RotateCenter"]);
    assert_eq!(file.load().unwrap().settings(), &settings);
}

#[test]
fn search_finds_settings_by_leafturn_and_neeview_names() {
    let paths = |query: &str| {
        catalog::search(query)
            .into_iter()
            .map(|setting| setting.path)
            .collect::<Vec<_>>()
    };
    // NeeView config paths, whole or in part, in any case.
    assert_eq!(paths("Theme.ThemeType"), ["Theme.ThemeType"]);
    assert_eq!(
        paths("background.backgroundtype"),
        ["Background.BackgroundType"]
    );
    assert_eq!(paths("RotateCenter"), ["View.RotateCenter"]);
    // NeeView's key read as words, and Leafturn's names.
    assert_eq!(paths("rotate center"), ["View.RotateCenter"]);
    assert_eq!(paths("canvas"), ["Background.BackgroundType"]);
    assert_eq!(paths("rotation centre"), ["View.RotateCenter"]);
    // A choice's label finds its setting, on each page that offers it.
    assert_eq!(
        paths("facing"),
        [
            "BookSettingDefault.PageMode",
            "BookSettingDefault.IsSupportedWidePage",
            "BookSettingDefault.IsSupportedSingleFirstPage",
            "BookSettingDefault.IsSupportedSingleLastPage",
        ]
    );
    // An exact name comes first; every term must match; blank finds nothing.
    assert_eq!(paths("page mode")[0], "BookSettingDefault.PageMode");
    assert_eq!(
        paths("BookSettingPolicy.PageMode")[0],
        "BookSettingPolicy.PageMode"
    );
    assert!(paths("theme nonsense").is_empty());
    assert!(paths("  ").is_empty());
    assert!(catalog::search("Book").len() > 20);
    assert_eq!(
        catalog::find("Theme.ThemeType").unwrap().page,
        Page::Appearance
    );
    assert!(catalog::find("Theme.Missing").is_none());
}

#[test]
fn number_ranges_step_on_their_grid_and_format_their_unit() {
    let range = Range {
        min: 0.0,
        max: 1.0,
        step: 0.05,
        unit: Unit::Seconds,
    };
    assert_eq!(range.step(0.2, 1), 0.25);
    assert_eq!(range.step(0.2, -4), 0.0);
    assert_eq!(range.step(0.0, -1), 0.0);
    assert_eq!(range.step(0.98, 1), 1.0);
    // An off-grid value from the file first moves onto the grid.
    assert_eq!(range.step(0.123, 0), 0.1);
    let mut value = 0.0;
    for _ in 0..7 {
        value = range.step(value, 1);
    }
    assert_eq!(value, 0.35);
    assert_eq!(range.format(0.2), "0.20 s");
    let degrees = Range {
        unit: Unit::Degrees,
        ..range
    };
    assert_eq!(degrees.format(0.0), "Off");
    assert_eq!(degrees.format(45.0), "45°");
    let percent = Range {
        unit: Unit::Percent,
        ..range
    };
    assert_eq!(percent.format(1.25), "125%");
    let ratio = Range {
        unit: Unit::Ratio,
        ..range
    };
    assert_eq!(ratio.format(1.5), "1.50");
    // 0.29 × 100 is 28.999999999999996 in binary, still two places.
    let odd = Range {
        step: 0.29,
        ..range
    };
    assert_eq!(odd.step(0.0, 3), 0.87);
}

#[test]
fn native_background_type_defaults_to_the_theme_and_keeps_neeview_spellings() {
    const VERSION: &str = "schema_version = 1\n";
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();
    assert_eq!(
        file.load().unwrap().settings().background,
        BackgroundMode::Themed
    );
    for (background, spelling) in [
        (BackgroundMode::Black, Some("Black")),
        (BackgroundMode::White, Some("White")),
        (BackgroundMode::Themed, None),
    ] {
        let settings = NativeSettings {
            background,
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        let table = document["Background"].as_table().unwrap();
        assert_eq!(
            table["default_source"].as_str(),
            Some("leafturn-1-background-config")
        );
        assert_eq!(
            table.get("BackgroundType").and_then(Value::as_str),
            spelling
        );
        assert_eq!(file.load().unwrap().settings(), &settings);
    }
    // An explicit Themed reads back as the default.
    fs::write(
        &path,
        format!(
            "{VERSION}[Background]\ndefault_source = 'leafturn-1-background-config'\nBackgroundType = 'Themed'\n"
        ),
    )
    .unwrap();
    assert_eq!(
        file.load().unwrap().settings().background,
        BackgroundMode::Themed
    );
}

#[test]
fn native_loading_placeholder_defaults_to_neeview_and_saves_sparsely() {
    const VERSION: &str = "schema_version = 1\n";
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    // A file from before the tables existed reads as upstream's defaults.
    fs::write(&path, VERSION).unwrap();
    let loaded = file.load().unwrap();
    assert!(loaded.settings().loading_page_visible);
    assert_eq!(loaded.settings().loading_style, ShowMessageStyle::Normal);
    assert!(NativeSettings::default().loading_page_visible);

    let table_of = |table: &str| {
        let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        document[table].as_table().unwrap().clone()
    };
    for visible in [true, false] {
        let settings = NativeSettings {
            loading_page_visible: visible,
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let table = table_of("Performance");
        assert_eq!(
            table["default_source"].as_str(),
            Some("neeview-46.3-performance-config")
        );
        // Only the value that differs from upstream's `true` is written.
        assert_eq!(
            table.get("IsLoadingPageVisible").and_then(Value::as_bool),
            (!visible).then_some(false)
        );
        assert_eq!(file.load().unwrap().settings(), &settings);
    }
    for (style, spelling) in [
        (ShowMessageStyle::None, Some("None")),
        (ShowMessageStyle::Normal, None),
        (ShowMessageStyle::NormalIconOnly, Some("NormalIconOnly")),
        (ShowMessageStyle::Tiny, Some("Tiny")),
        (ShowMessageStyle::TinyIconOnly, Some("TinyIconOnly")),
    ] {
        let settings = NativeSettings {
            loading_style: style,
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let table = table_of("Notice");
        assert_eq!(
            table["default_source"].as_str(),
            Some("neeview-46.3-notice-config")
        );
        assert_eq!(
            table
                .get("NowLoadingShowMessageStyle")
                .and_then(Value::as_str),
            spelling
        );
        assert_eq!(file.load().unwrap().settings(), &settings);
    }
    // The window's catalogue reaches both, by either name.
    let mut settings = NativeSettings::default();
    let toggle = catalog::find("Performance.IsLoadingPageVisible").unwrap();
    assert_eq!(toggle.value(&settings), SettingValue::Bool(true));
    toggle
        .set(&mut settings, &SettingValue::Bool(false))
        .unwrap();
    assert!(!settings.loading_page_visible);
    toggle.reset(&mut settings);
    assert!(settings.loading_page_visible);
    let style = catalog::find("Notice.NowLoadingShowMessageStyle").unwrap();
    style.set(&mut settings, &text("TinyIconOnly")).unwrap();
    assert_eq!(settings.loading_style, ShowMessageStyle::TinyIconOnly);
    assert!(
        style
            .set(&mut settings, &text("Huge"))
            .is_err_and(|issue| matches!(
                issue,
                SettingIssue::InvalidValue {
                    table: "Notice",
                    ..
                }
            ))
    );
    assert_eq!(settings.loading_style, ShowMessageStyle::TinyIconOnly);
}
