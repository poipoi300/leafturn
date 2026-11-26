//! The settings window's catalogue: values, validation, search and sparse saves.

use std::fs;

use lt_core::{book_setting::PageMode, notice::ShowMessageStyle, view_transform::TransformCenter};
use lt_settings::native::{
    LoadOutcome, NativeSettings, SettingIssue, SettingsFile,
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
            Control::Color(presets) => {
                assert!(
                    presets.iter().any(|preset| default == text(preset.value)),
                    "{} default {default:?} is offered",
                    setting.path
                );
                let mut values: Vec<_> = presets.iter().map(|preset| text(preset.value)).collect();
                values.push(text("#12AB9F"));
                values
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
                // Coupled loupe bounds enforce MinimumScale <= DefaultScale <= MaximumScale
                // against NativeSettings::default() (1.0, 2.0, 10.0).
                match setting.path {
                    "Loupe.MinimumScale" => {
                        vec![SettingValue::Number(range.min), SettingValue::Number(2.0)]
                    }
                    "Loupe.DefaultScale" => {
                        vec![SettingValue::Number(1.0), SettingValue::Number(10.0)]
                    }
                    "Loupe.MaximumScale" => {
                        vec![SettingValue::Number(2.0), SettingValue::Number(range.max)]
                    }
                    _ => vec![
                        SettingValue::Number(range.min),
                        SettingValue::Number(range.max),
                    ],
                }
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
            "Background.AutoIntensity",
            SettingValue::Number(1.05),
            "AutoIntensity must be between 0 and 1",
        ),
        (
            "Background.AutoIntensity",
            SettingValue::Number(f64::NAN),
            "AutoIntensity must be between 0 and 1",
        ),
        ("Background.BlackColor", text("#12345"), "expected #RRGGBB"),
        ("Background.WhiteColor", text("white"), "expected #RRGGBB"),
        (
            "Background.WhiteColor",
            text("#FFFFFF80"),
            "expected #RRGGBB",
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
        (
            "Loupe.DefaultScale",
            SettingValue::Number(0.0),
            "DefaultScale",
        ),
        (
            "Loupe.DefaultScale",
            SettingValue::Number(1e200),
            "DefaultScale",
        ),
        (
            "Loupe.MinimumScale",
            SettingValue::Number(8.0),
            "DefaultScale",
        ),
        (
            "Loupe.MaximumScale",
            SettingValue::Number(1.5),
            "DefaultScale",
        ),
        ("Loupe.ScaleStep", SettingValue::Number(6.0), "ScaleStep"),
        ("Loupe.Speed", SettingValue::Number(-0.5), "Speed"),
        ("Loupe.Speed", SettingValue::Number(12.0), "Speed"),
        (
            "Mouse.LongButtonDownTime",
            SettingValue::Number(0.0),
            "LongButtonDownTime",
        ),
        (
            "Mouse.LongButtonDownTime",
            SettingValue::Number(3.0),
            "LongButtonDownTime",
        ),
        (
            "Mouse.LongButtonDownMode",
            text("Repeat"),
            "unknown variant",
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
    assert_eq!(
        paths("canvas"),
        [
            "Background.BackgroundType",
            "Background.AutoIntensity",
            "Background.BlackColor",
            "Background.WhiteColor",
        ]
    );
    // NeeView's Auto spelling and Leafturn's label find the canvas, and
    // Leafturn's own keys are found by their words and paths.
    assert_eq!(
        paths("auto background"),
        ["Background.BackgroundType", "Background.AutoIntensity"]
    );
    assert_eq!(paths("match page")[0], "Background.BackgroundType");
    assert_eq!(paths("black color"), ["Background.BlackColor"]);
    assert_eq!(paths("Background.WhiteColor"), ["Background.WhiteColor"]);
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
    let mag = Range {
        unit: Unit::Magnification,
        ..range
    };
    assert_eq!(mag.format(2.0), "×2.0");
    // Loupe.ScaleStep formats as a plain number (no `×`), while scales keep `×`.
    let Control::Number(step_range) = catalog::find("Loupe.ScaleStep").unwrap().control else {
        panic!("Loupe.ScaleStep is a number");
    };
    assert_eq!(step_range.unit, Unit::Ratio);
    assert_eq!(step_range.format(0.5), "0.50");
    let Control::Number(scale_range) = catalog::find("Loupe.DefaultScale").unwrap().control else {
        panic!("Loupe.DefaultScale is a number");
    };
    assert_eq!(scale_range.unit, Unit::Magnification);
    assert_eq!(scale_range.format(2.0), "×2.0");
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
        (BackgroundMode::Auto, Some("Auto")),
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
fn canvas_colours_and_auto_intensity_save_sparsely_under_leafturn_keys() {
    const VERSION: &str = "schema_version = 1\n";
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let defaults = NativeSettings::default().canvas;
    assert_eq!(defaults.black, [0, 0, 0, 255]);
    assert_eq!(defaults.white, [255; 4]);
    assert_eq!(defaults.auto_intensity, 1.0);
    let table = || {
        let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        document["Background"].as_table().unwrap().clone()
    };
    file.save(&NativeSettings::default()).unwrap();
    assert_eq!(table().len(), 1, "only the source: {:?}", table());

    let mut settings = NativeSettings::default();
    settings.canvas.black = [0x1c, 0x18, 0x14, 255];
    settings.canvas.auto_intensity = 0.35;
    file.save(&settings).unwrap();
    let written = table();
    assert_eq!(written["BlackColor"].as_str(), Some("#1C1814"));
    assert_eq!(written["AutoIntensity"].as_float(), Some(0.35));
    assert!(!written.contains_key("WhiteColor"));
    assert_eq!(file.load().unwrap().settings(), &settings);

    // Lower case loads, and the next save writes upper case.
    fs::write(
        &path,
        format!(
            "{VERSION}[Background]\ndefault_source = 'leafturn-1-background-config'\nWhiteColor = '#f4f1ea'\n"
        ),
    )
    .unwrap();
    let loaded = file.load().unwrap().settings().clone();
    assert_eq!(loaded.canvas.white, [0xf4, 0xf1, 0xea, 255]);
    file.save(&loaded).unwrap();
    assert_eq!(table()["WhiteColor"].as_str(), Some("#F4F1EA"));

    // A value outside the range fails the load, as any invalid value does.
    fs::write(
        &path,
        format!(
            "{VERSION}[Background]\ndefault_source = 'leafturn-1-background-config'\nAutoIntensity = 2.0\n"
        ),
    )
    .unwrap();
    let LoadOutcome::Recovered {
        primary_error: Some(error),
        ..
    } = file.load().unwrap()
    else {
        panic!("the saved copy stands in for an invalid primary");
    };
    assert!(error.to_string().contains("AutoIntensity"), "{error}");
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
