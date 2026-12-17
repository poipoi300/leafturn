//! Native schema, book open policy and recovery contracts.

use std::{fs, path::Path};

use lt_core::book_setting::{
    AutoRotate, BookSetting, BookSettingPolicy, PageMode, PageSelectMode, PageSortMode, ReadOrder,
    SelectMode,
};
use lt_core::pan_zoom::{HorizontalOrigin, MovementConstraint, PageMoveType, VerticalOrigin};
use lt_core::reading::PageEndAction;
use lt_core::view_transform::{AutoRotatePolicy, TransformCenter, TransformPreferences};
use lt_settings::native::{
    DecodeError, HistorySettings, LoadError, LoadOutcome, NativeSettings, SaveError, SettingIssue,
    SettingsFile, UnreadableSettings,
};
use lt_theme::ThemeType;
use toml::{Table, Value};

const VERSION: &str = "schema_version = 1\n";
const BOOK_SOURCE: &str = "default_source = 'neeview-46.3-book-setting-config'";

#[test]
fn native_reader_settings_preserve_current_and_default_book_values() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    assert!(matches!(file.load().unwrap(), LoadOutcome::Defaults(_)));

    fs::write(&path, VERSION).unwrap();
    let loaded = file.load().unwrap();
    assert!(matches!(loaded, LoadOutcome::Primary(_)));
    let upstream_default = BookSetting {
        page: String::new(),
        page_mode: PageMode::SinglePage,
        read_order: ReadOrder::RightToLeft,
        divide_page: false,
        single_first_page: false,
        single_last_page: false,
        wide_page: true,
        recursive_folder: false,
        sort_mode: PageSortMode::Entry,
        auto_rotate: AutoRotate::None,
        base_scale: 1.0,
        effect_profile_id: 0,
    };
    assert_eq!(loaded.settings().current_book, upstream_default);
    assert_eq!(loaded.settings().default_book, upstream_default);
    assert_eq!(
        loaded.settings().book_policy,
        BookSettingPolicy {
            page: PageSelectMode::RestoreOrDefault,
            page_mode: SelectMode::RestoreOrDefault,
            read_order: SelectMode::RestoreOrDefault,
            divide_page: SelectMode::RestoreOrDefault,
            single_first_page: SelectMode::RestoreOrDefault,
            single_last_page: SelectMode::RestoreOrDefault,
            wide_page: SelectMode::RestoreOrDefault,
            recursive_folder: SelectMode::RestoreOrDefault,
            sort_mode: SelectMode::RestoreOrDefault,
            auto_rotate: SelectMode::RestoreOrContinue,
            base_scale: SelectMode::RestoreOrDefault,
            effect_profile_id: SelectMode::Continue,
        }
    );

    let expected = NativeSettings {
        language: lt_i18n::Language::English,
        localized_filename_sort: false,
        view_transforms: TransformPreferences::default(),
        page_end_action: PageEndAction::None,
        theme: ThemeType::Dark,
        background: lt_theme::BackgroundMode::Themed,
        canvas: lt_theme::CanvasColors::default(),
        loading_page_visible: true,
        loading_style: lt_core::notice::ShowMessageStyle::Normal,
        history: HistorySettings {
            is_save_history: false,
        },
        film_strip: lt_settings::native::FilmStripSettings::default(),
        slider: lt_settings::native::SliderSettings::default(),
        nested_archive: lt_settings::native::NestedArchiveSettings::default(),
        loupe: lt_settings::native::LoupeSettings::default(),
        mouse: lt_settings::native::MouseSettings::default(),
        effect_profiles: lt_core::effect::EffectProfiles::default(),
        look: lt_settings::native::LookSettings::default(),
        strip: lt_settings::native::StripSettings::default(),
        scroll_overlap_cue: true,
        slide_show: lt_settings::native::SlideShowSettings::default(),
        image_standard: lt_settings::native::ImageStandardSettings {
            is_animated_png_enabled: false,
            ..lt_settings::native::ImageStandardSettings::default()
        },
        image_svg: lt_settings::native::ImageSvgSettings::default(),
        pdf: lt_settings::native::PdfArchiveSettings::default(),
        current_book: BookSetting {
            read_order: ReadOrder::LeftToRight,
            wide_page: false,
            sort_mode: PageSortMode::FileName,
            auto_rotate: AutoRotate::ForcedLeft,
            effect_profile_id: 6,
            ..upstream_default.clone()
        },
        default_book: BookSetting {
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: true,
            single_first_page: true,
            single_last_page: true,
            wide_page: false,
            recursive_folder: true,
            sort_mode: PageSortMode::SizeDescending,
            auto_rotate: AutoRotate::ForcedRight,
            base_scale: 1.25,
            effect_profile_id: 3,
            ..upstream_default.clone()
        },
        book_policy: BookSettingPolicy {
            page_mode: SelectMode::Continue,
            read_order: SelectMode::Continue,
            wide_page: SelectMode::Continue,
            sort_mode: SelectMode::Continue,
            ..BookSettingPolicy::default()
        },
    };
    file.save(&expected).unwrap();

    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(document["schema_version"].as_integer(), Some(1));
    let current = document["BookSetting"].as_table().unwrap();
    let defaults = document["BookSettingDefault"].as_table().unwrap();
    let policy = document["BookSettingPolicy"].as_table().unwrap();
    for table in [current, defaults] {
        assert_eq!(
            table["default_source"].as_str(),
            Some("neeview-46.3-book-setting-config")
        );
    }
    assert_eq!(
        policy["default_source"].as_str(),
        Some("neeview-46.3-book-setting-policy-config")
    );
    let history = document["History"].as_table().unwrap();
    assert_eq!(
        history["default_source"].as_str(),
        Some("neeview-46.3-history-config")
    );
    assert_eq!(history["IsSaveHistory"].as_bool(), Some(false));
    assert_eq!(current["SortMode"].as_str(), Some("FileName"));
    assert_eq!(current["IsSupportedWidePage"].as_bool(), Some(false));
    assert!(!current.contains_key("PageMode"));
    assert!(!current.contains_key("BaseScale"));
    assert!(!policy.contains_key("AutoRotate"));
    assert!(!policy.contains_key("EffectProfileId"));
    assert_eq!(defaults["PageMode"].as_str(), Some("WidePage"));
    assert_eq!(policy["PageMode"].as_str(), Some("Continue"));

    let restarted = SettingsFile::new(path).load().unwrap();
    let settings = restarted.settings();
    assert_eq!(settings, &expected);
    assert_eq!(
        settings.settings_for_open(None, false),
        BookSetting {
            page_mode: PageMode::SinglePage,
            read_order: ReadOrder::LeftToRight,
            wide_page: false,
            sort_mode: PageSortMode::FileName,
            auto_rotate: AutoRotate::ForcedLeft,
            effect_profile_id: 6,
            ..expected.default_book
        }
    );
    let remembered = BookSetting {
        page: "p17.png".into(),
        auto_rotate: AutoRotate::Right,
        ..upstream_default
    };
    let opened = settings.settings_for_open(Some(&remembered), true);
    assert_eq!(opened.page, "p17.png");
    assert_eq!(opened.auto_rotate, AutoRotate::Right);
    assert!(!opened.recursive_folder);
    assert_eq!(opened.effect_profile_id, 6);
    assert_eq!(opened.sort_mode, PageSortMode::FileName);
    assert!(
        NativeSettings::default()
            .settings_for_open(None, true)
            .recursive_folder
    );
}

#[test]
fn failed_native_settings_load_preserves_the_original_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let previous = directory.path().join("settings.toml.previous");
    let file = SettingsFile::new(&path);
    let defaults = NativeSettings::default();
    let parse_failure = b"schema_version = 1\n[BookSetting\n";
    fs::write(&path, parse_failure).unwrap();
    assert!(matches!(
        file.load().unwrap_err(),
        LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Syntax(_),
            ..
        })
    ));
    assert!(matches!(
        file.save(&defaults),
        Err(SaveError::Unreadable(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), parse_failure);
    assert!(!previous.exists());

    let original = format!(
        "{VERSION}# Keep the complete readable primary\n[BookSetting]\n{BOOK_SOURCE}\nSortMode = 'Random'\n"
    );
    fs::write(&path, &original).unwrap();
    file.save(&defaults).unwrap();
    assert_eq!(fs::read_to_string(&previous).unwrap(), original);
    let corrupt = format!(
        "{VERSION}UnknownTopLevel = true\n[BookSetting]\n{BOOK_SOURCE}\nSortMode = 'Sideways'\nUnknownFlag = true\n[View]\nIsLimitMove = true\n"
    );
    fs::write(&path, &corrupt).unwrap();
    let LoadOutcome::Recovered {
        settings,
        primary_error:
            Some(UnreadableSettings::Decode {
                source: DecodeError::Validation(issues),
                ..
            }),
    } = file.load().unwrap()
    else {
        panic!("expected recovery with the primary validation errors");
    };
    assert_eq!(settings.current_book.sort_mode, PageSortMode::Random);
    assert!(issues.iter().any(|issue| matches!(
        issue,
        SettingIssue::UnknownKey(path) if path == "UnknownTopLevel"
    )));
    assert!(issues.iter().any(|issue| matches!(
        issue,
        SettingIssue::UnknownKey(path) if path == "BookSetting.UnknownFlag"
    )));
    assert!(issues.iter().any(|issue| matches!(
        issue,
        SettingIssue::RetiredKey(path) if path == "View.IsLimitMove"
    )));
    assert!(issues.iter().any(|issue| matches!(
        issue,
        SettingIssue::InvalidValue { table: "BookSetting", reason }
            if reason.contains("SortMode") && reason.contains("Sideways")
    )));
    assert!(matches!(
        file.save(&settings),
        Err(SaveError::Unreadable(_))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), corrupt);
    assert_eq!(fs::read_to_string(&previous).unwrap(), original);

    // Interrupt replacement by making the previous-copy destination a
    // directory. The staged primary must never become the active file.
    fs::write(&path, &original).unwrap();
    fs::remove_file(&previous).unwrap();
    fs::create_dir(&previous).unwrap();
    let new = NativeSettings {
        current_book: BookSetting {
            sort_mode: PageSortMode::EntryDescending,
            ..BookSetting::default()
        },
        ..defaults
    };
    assert!(matches!(file.save(&new), Err(SaveError::Write { .. })));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(previous.is_dir());

    fs::remove_dir(&previous).unwrap();
    file.save(&new).unwrap();
    assert_eq!(fs::read_to_string(&previous).unwrap(), original);
    assert_eq!(file.load().unwrap().settings(), &new);
}

#[test]
fn unsupported_versions_and_default_sources_leave_profiles_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);

    for text in ["schema_version = 2", "schema_version = '1'", ""] {
        fs::write(&path, text).unwrap();
        assert!(matches!(
            file.load().unwrap_err(),
            LoadError::Primary(UnreadableSettings::Decode {
                source: DecodeError::Version(_),
                ..
            })
        ));
        assert!(matches!(
            file.save(&NativeSettings::default()),
            Err(SaveError::Unreadable(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    let issues = validation(
        &file,
        &path,
        &format!(
            "{VERSION}BookSettingDefault = false\n[BookSetting]\ndefault_source = 'history-props'\nBaseScale = nan\n[BookSettingPolicy]\nPage = 'Continue'\n"
        ),
    );
    assert!(issues.iter().any(|issue| matches!(
        issue,
        SettingIssue::DefaultSource {
            table: "BookSetting",
            ..
        }
    )));
    assert!(issues.iter().any(|issue| matches!(
        issue,
        SettingIssue::DefaultSource {
            table: "BookSettingPolicy",
            ..
        }
    )));
    for key in ["BookSetting", "BookSettingDefault", "BookSettingPolicy"] {
        assert!(issues.iter().any(|issue| matches!(
            issue,
            SettingIssue::InvalidValue { table, .. } if *table == key
        )));
    }

    let mut invalid = NativeSettings::default();
    invalid.default_book.base_scale = 0.0;
    assert!(matches!(file.save(&invalid), Err(SaveError::Encode(_))));
}

#[test]
fn recovery_reports_each_unreadable_file_and_preserves_an_orphaned_copy() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let previous = directory.path().join("settings.toml.previous");
    let file = SettingsFile::new(&path);
    fs::write(&previous, VERSION).unwrap();
    assert!(matches!(
        file.load().unwrap(),
        LoadOutcome::Recovered {
            primary_error: None,
            ..
        }
    ));
    file.save(&NativeSettings::default()).unwrap();
    assert_eq!(fs::read_to_string(&previous).unwrap(), VERSION);

    fs::write(&path, [0xff]).unwrap();
    fs::remove_file(&previous).unwrap();
    fs::create_dir(&previous).unwrap();
    assert!(matches!(
        file.load().unwrap_err(),
        LoadError::Both { primary, previous }
            if matches!(*primary, UnreadableSettings::Encoding { .. })
            && matches!(*previous, UnreadableSettings::Read { .. })
    ));
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        file.load().unwrap_err(),
        LoadError::Previous(UnreadableSettings::Read { .. })
    ));
    assert!(matches!(
        file.save(&NativeSettings::default()),
        Err(SaveError::Unreadable(_))
    ));
    assert!(!path.exists());
    assert!(previous.is_dir());
}

fn validation(file: &SettingsFile, path: &Path, text: &str) -> Vec<SettingIssue> {
    fs::write(path, text).unwrap();
    let LoadError::Primary(UnreadableSettings::Decode {
        source: DecodeError::Validation(issues),
        ..
    }) = file.load().unwrap_err()
    else {
        panic!("expected schema validation errors");
    };
    issues
}

#[test]
fn native_view_transform_settings_round_trip_against_neeview_defaults() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();
    assert_eq!(
        file.load().unwrap().settings().view_transforms,
        TransformPreferences::default()
    );

    let settings = NativeSettings {
        view_transforms: TransformPreferences {
            rotate_center: TransformCenter::Cursor,
            flip_center: TransformCenter::Target,
            keep_angle: true,
            keep_angle_books: true,
            keep_flip: true,
            keep_flip_books: true,
            angle_frequency: 22.5,
            allow_file_content_auto_rotate: true,
            rotate_stretch_enabled: false,
            auto_rotate_policy: AutoRotatePolicy::ToPortrait,
            scale_center: TransformCenter::Auto,
            keep_scale: true,
            keep_scale_books: true,
            keep_page_transform: true,
            view_horizontal_origin: HorizontalOrigin::CenterOrBindingDirectionDependent,
            view_vertical_origin: VerticalOrigin::Bottom,
            view_origin_center_ratio: 1.5,
            movement: MovementConstraint::Snap,
            scroll_duration: 0.0,
            page_move_type: PageMoveType::Fade,
            page_move_duration: 0.4,
        },
        ..NativeSettings::default()
    };
    file.save(&settings).unwrap();
    assert_eq!(file.load().unwrap().settings(), &settings);
    let document = fs::read_to_string(&path).unwrap();
    for (key, value) in [
        ("RotateCenter", Value::from("Cursor")),
        ("FlipCenter", Value::from("Target")),
        ("AngleFrequency", Value::from(22.5)),
        ("AutoRotatePolicy", Value::from("ToPortrait")),
        ("IsRotateStretchEnabled", Value::from(false)),
        ("ScaleCenter", Value::from("Auto")),
        ("IsKeepScale", Value::from(true)),
        ("IsKeepScaleBooks", Value::from(true)),
        ("IsKeepPageTransform", Value::from(true)),
        (
            "ViewHorizontalOrigin",
            Value::from("CenterOrBindingDirectionDependent"),
        ),
        ("ViewVerticalOrigin", Value::from("Bottom")),
        ("ViewOriginCenterRatio", Value::from(1.5)),
        ("MovementConstraint", Value::from("Snap")),
        ("ScrollDuration", Value::from(0.0)),
        ("PageMoveType", Value::from("Fade")),
        ("PageMoveDuration", Value::from(0.4)),
    ] {
        let table: Table = document.parse().unwrap();
        assert_eq!(table["View"][key], value);
    }
}

#[test]
fn native_view_rejects_invalid_snap_on_load_and_save() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut settings = NativeSettings::default();
    settings.view_transforms.angle_frequency = f64::INFINITY;
    assert!(matches!(file.save(&settings), Err(SaveError::Encode(_))));
    for break_it in [
        |view: &mut TransformPreferences| view.view_origin_center_ratio = 0.0,
        |view: &mut TransformPreferences| view.scroll_duration = -0.1,
        |view: &mut TransformPreferences| view.page_move_duration = f64::NAN,
    ] {
        let mut settings = NativeSettings::default();
        break_it(&mut settings.view_transforms);
        assert!(matches!(file.save(&settings), Err(SaveError::Encode(_))));
    }
    fs::write(&path, format!("{VERSION}\n[View]\ndefault_source = 'neeview-46.3-view-config'\nAngleFrequency = -1.0\n")).unwrap();
    assert!(
        matches!(file.load(), Err(LoadError::Primary(UnreadableSettings::Decode {
        source: DecodeError::Validation(issues),
        ..
    })) if matches!(&issues[..], [SettingIssue::InvalidValue { table: "View", .. }]))
    );
}

#[test]
fn native_theme_type_keeps_the_neeview_default_and_spellings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();
    assert_eq!(file.load().unwrap().settings().theme, ThemeType::Dark);

    for (theme, spelling) in [
        (ThemeType::System, Some("System")),
        (ThemeType::Light, Some("Light")),
        (ThemeType::Dark, None),
    ] {
        let settings = NativeSettings {
            theme,
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        let table = document["Theme"].as_table().unwrap();
        assert_eq!(
            table["default_source"].as_str(),
            Some("neeview-46.3-theme-config")
        );
        assert_eq!(table.get("ThemeType").and_then(Value::as_str), spelling);
        assert_eq!(file.load().unwrap().settings(), &settings);
    }

    // Without a previous copy, a rejected value fails the load.
    fs::remove_file(directory.path().join("settings.toml.previous")).unwrap();
    // A Windows path makes `LoadError` larger than the lint allows.
    #[cfg_attr(windows, expect(clippy::result_large_err))]
    let theme = |body: &str| {
        fs::write(
            &path,
            format!("{VERSION}[Theme]\ndefault_source = 'neeview-46.3-theme-config'\n{body}"),
        )
        .unwrap();
        file.load()
    };
    for (body, issue) in [
        (
            "ThemeType = 'HighContrast'\n",
            "unknown variant `HighContrast`",
        ),
        (
            "ThemeType = 'Custom.mine.json'\n",
            "unknown variant `Custom.mine.json`",
        ),
        ("ThemeType = 'dark'\n", "unknown variant `dark`"),
    ] {
        let Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) = theme(body)
        else {
            panic!("{body} loaded");
        };
        assert!(
            matches!(&issues[..], [SettingIssue::InvalidValue { table: "Theme", reason }] if reason.contains(issue)),
            "{issues:?}"
        );
    }
    let Err(LoadError::Primary(UnreadableSettings::Decode {
        source: DecodeError::Validation(issues),
        ..
    })) = theme("PanelColor = 'Light'\nCustomThemeFolder = 'themes'\n")
    else {
        panic!("retired and unsupported theme keys loaded");
    };
    let issues = issues.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        issues,
        [
            "unknown setting Theme.CustomThemeFolder",
            "retired setting Theme.PanelColor"
        ]
    );
}

#[test]
fn native_page_end_action_keeps_the_neeview_default_and_spellings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();
    assert_eq!(
        file.load().unwrap().settings().page_end_action,
        PageEndAction::None
    );

    for (action, spelling) in [
        (PageEndAction::None, None),
        (PageEndAction::NextBook, Some("NextBook")),
        (PageEndAction::Loop, Some("Loop")),
        (PageEndAction::SeamlessLoop, Some("SeamlessLoop")),
        (PageEndAction::Dialog, Some("Dialog")),
    ] {
        let settings = NativeSettings {
            page_end_action: action,
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        let table = document["Book"].as_table().unwrap();
        assert_eq!(
            table["default_source"].as_str(),
            Some("neeview-46.3-book-config")
        );
        // Only a value that differs from NeeView's default is written.
        assert_eq!(table.get("PageEndAction").and_then(Value::as_str), spelling);
        assert_eq!(file.load().unwrap().settings(), &settings);
    }

    fs::remove_file(directory.path().join("settings.toml.previous")).unwrap();
    fs::write(
        &path,
        format!(
            "{VERSION}[Book]\ndefault_source = 'neeview-46.3-book-config'\nPageEndAction = 'loop'\n"
        ),
    )
    .unwrap();
    let Err(LoadError::Primary(UnreadableSettings::Decode {
        source: DecodeError::Validation(issues),
        ..
    })) = file.load()
    else {
        panic!("a misspelled action loaded");
    };
    assert!(
        matches!(&issues[..], [SettingIssue::InvalidValue { table: "Book", reason }] if reason.contains("unknown variant `loop`")),
        "{issues:?}"
    );
    // Upstream's other Book keys are not native yet.
    fs::write(
        &path,
        format!("{VERSION}[Book]\ndefault_source = 'neeview-46.3-book-config'\nWideRatio = 1.5\n"),
    )
    .unwrap();
    assert!(matches!(
        file.load(),
        Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) if matches!(&issues[..], [SettingIssue::UnknownKey(key)] if key == "Book.WideRatio")
    ));
}

#[test]
fn native_film_strip_size_is_sparse_and_reads_the_retired_thumbnail_size() {
    use lt_settings::native::FilmStripSettings;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();
    // NeeView 46.3's `FilmStripConfig.ImageWidth` default.
    assert_eq!(
        file.load().unwrap().settings().film_strip,
        FilmStripSettings { image_width: 96.0 }
    );

    for (width, written) in [(96.0, None), (128.0, Some(128.0)), (32.0, Some(32.0))] {
        let settings = NativeSettings {
            film_strip: FilmStripSettings { image_width: width },
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        let table = document["FilmStrip"].as_table().unwrap();
        assert_eq!(
            table["default_source"].as_str(),
            Some("neeview-46.3-film-strip-config")
        );
        assert_eq!(table.get("ImageWidth").and_then(Value::as_float), written);
        assert!(!table.contains_key("ThumbnailSize"));
        assert_eq!(file.load().unwrap().settings(), &settings);
    }

    // A Windows path makes `LoadError` larger than the lint allows.
    #[cfg_attr(windows, expect(clippy::result_large_err))]
    let load = |table: &str| {
        fs::write(
            &path,
            format!(
                "{VERSION}[FilmStrip]\ndefault_source = 'neeview-46.3-film-strip-config'\n{table}"
            ),
        )
        .unwrap();
        file.load()
            .map(|loaded| loaded.settings().film_strip.image_width)
    };
    // The key NeeView 39 retired still loads, as upstream's whole number of
    // `ImageWidth`, and an integer loads like a float.
    assert_eq!(load("ThumbnailSize = 200.7\n").unwrap(), 200.0);
    assert_eq!(load("ThumbnailSize = 64\n").unwrap(), 64.0);
    assert_eq!(load("ImageWidth = 120\n").unwrap(), 120.0);
    // The current key wins over its retired alternative.
    assert_eq!(
        load("ThumbnailSize = 200.0\nImageWidth = 80.0\n").unwrap(),
        80.0
    );
    // Saving writes only the current key.
    let loaded = file.load().unwrap();
    file.save(loaded.settings()).unwrap();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(
        document["FilmStrip"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["ImageWidth", "default_source"]
    );

    // Without the previous copy, a file that fails to load reports why.
    fs::remove_file(directory.path().join("settings.toml.previous")).unwrap();
    for table in [
        "ImageWidth = 31.0\n",
        "ImageWidth = 600.0\n",
        "ImageWidth = nan\n",
        "ThumbnailSize = 16.0\n",
    ] {
        let Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) = load(table)
        else {
            panic!("{table:?} loaded");
        };
        assert!(
            matches!(&issues[..], [SettingIssue::InvalidValue { table: "FilmStrip", reason }] if reason.contains("between 32 and 512")),
            "{table:?}: {issues:?}"
        );
    }
    let invalid = NativeSettings {
        film_strip: FilmStripSettings { image_width: 0.0 },
        ..NativeSettings::default()
    };
    assert!(file.save(&invalid).is_err());
    // Upstream's other FilmStrip keys are not native yet.
    assert!(matches!(
        load("IsVisibleNumber = true\n"),
        Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) if matches!(&issues[..], [SettingIssue::UnknownKey(key)] if key == "FilmStrip.IsVisibleNumber")
    ));
}

#[test]
fn native_slider_settings_are_sparse_and_keep_neeview_defaults_and_spellings() {
    use lt_core::slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction};
    use lt_settings::native::SliderSettings;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();
    // NeeView 46.3's `SliderConfig` initialisers.
    let defaults = SliderSettings {
        is_enabled: true,
        thickness: 25.0,
        index_layout: SliderIndexLayout::Right,
        direction: SliderDirection::SyncBookReadDirection,
        is_sync_page_mode: false,
        mouse_wheel_action: SliderMouseWheelAction::MovePage,
        is_linked_film_strip: true,
        is_hide_page_slider: false,
        is_hide_page_slider_in_auto_hide_mode: true,
        opacity: 1.0,
    };
    assert_eq!(file.load().unwrap().settings().slider, defaults);
    assert_eq!(SliderSettings::default(), defaults);

    // The defaults leave the file with nothing but the table's source.
    file.save(&NativeSettings::default()).unwrap();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(
        document["Slider"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["default_source"]
    );
    assert_eq!(
        document["Slider"]["default_source"].as_str(),
        Some("neeview-46.3-slider-config")
    );

    // Each key is written alone, under its NeeView spelling, when it differs.
    let changed = |edit: fn(&mut SliderSettings)| {
        let mut slider = defaults;
        edit(&mut slider);
        slider
    };
    let cases: [(SliderSettings, &str, Value); 10] = [
        (
            changed(|s| s.is_enabled = false),
            "IsEnabled",
            Value::Boolean(false),
        ),
        (
            changed(|s| s.thickness = 40.0),
            "Thickness",
            Value::Float(40.0),
        ),
        (
            changed(|s| s.index_layout = SliderIndexLayout::None),
            "SliderIndexLayout",
            Value::String("None".into()),
        ),
        (
            changed(|s| s.direction = SliderDirection::RightToLeft),
            "SliderDirection",
            Value::String("RightToLeft".into()),
        ),
        (
            changed(|s| s.is_sync_page_mode = true),
            "IsSyncPageMode",
            Value::Boolean(true),
        ),
        (
            changed(|s| s.mouse_wheel_action = SliderMouseWheelAction::CommandDependent),
            "MouseWheelAction",
            Value::String("CommandDependent".into()),
        ),
        (
            changed(|s| s.is_linked_film_strip = false),
            "IsSliderLinkedFilmStrip",
            Value::Boolean(false),
        ),
        (
            changed(|s| s.is_hide_page_slider = true),
            "IsHidePageSlider",
            Value::Boolean(true),
        ),
        (
            changed(|s| s.is_hide_page_slider_in_auto_hide_mode = false),
            "IsHidePageSliderInAutoHideMode",
            Value::Boolean(false),
        ),
        (changed(|s| s.opacity = 0.5), "Opacity", Value::Float(0.5)),
    ];
    for (slider, key, written) in cases {
        let settings = NativeSettings {
            slider,
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        let mut keys: Vec<_> = document["Slider"]
            .as_table()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        let mut expected = vec!["default_source".to_owned(), key.to_owned()];
        expected.sort();
        assert_eq!(keys, expected, "{key}");
        assert_eq!(document["Slider"][key], written, "{key}");
        assert_eq!(file.load().unwrap().settings(), &settings, "{key}");
    }
    // Every other spelling round trips too.
    for (layout, direction, wheel) in [
        ("Left", "LeftToRight", "MovePage"),
        ("Right", "SyncBookReadDirection", "CommandDependent"),
    ] {
        fs::write(
            &path,
            format!(
                "{VERSION}[Slider]\ndefault_source = 'neeview-46.3-slider-config'\n\
                 SliderIndexLayout = '{layout}'\nSliderDirection = '{direction}'\n\
                 MouseWheelAction = '{wheel}'\n"
            ),
        )
        .unwrap();
        let loaded = file.load().unwrap();
        file.save(loaded.settings()).unwrap();
        assert_eq!(file.load().unwrap().settings(), loaded.settings());
    }

    // An integer thickness loads like a float, at both ends of the range.
    // A Windows path makes `LoadError` larger than the lint allows.
    #[cfg_attr(windows, expect(clippy::result_large_err))]
    let load = |table: &str| {
        fs::write(
            &path,
            format!("{VERSION}[Slider]\ndefault_source = 'neeview-46.3-slider-config'\n{table}"),
        )
        .unwrap();
        file.load().map(|loaded| loaded.settings().slider)
    };
    assert_eq!(load("Thickness = 15\n").unwrap().thickness, 15.0);
    assert_eq!(load("Thickness = 50.0\n").unwrap().thickness, 50.0);
    // So does an integer opacity, at both ends of its range.
    assert_eq!(load("Opacity = 0\n").unwrap().opacity, 0.0);
    assert_eq!(load("Opacity = 1\n").unwrap().opacity, 1.0);

    // Without the previous copy, a file that fails to load reports why.
    fs::remove_file(directory.path().join("settings.toml.previous")).unwrap();
    for table in [
        "Thickness = 14.9\n",
        "Thickness = 50.5\n",
        "Thickness = nan\n",
    ] {
        let Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) = load(table)
        else {
            panic!("{table:?} loaded");
        };
        assert!(
            matches!(&issues[..], [SettingIssue::InvalidValue { table: "Slider", reason }] if reason.contains("between 15 and 50")),
            "{table:?}: {issues:?}"
        );
    }
    for table in ["Opacity = -0.1\n", "Opacity = 1.01\n", "Opacity = nan\n"] {
        let Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) = load(table)
        else {
            panic!("{table:?} loaded");
        };
        assert!(
            matches!(&issues[..], [SettingIssue::InvalidValue { table: "Slider", reason }] if reason.contains("between 0 and 1")),
            "{table:?}: {issues:?}"
        );
    }
    for table in [
        "SliderIndexLayout = 'Top'\n",
        "SliderDirection = 'righttoleft'\n",
        "MouseWheelAction = 'Zoom'\n",
        "IsEnabled = 1\n",
    ] {
        assert!(
            matches!(
                load(table),
                Err(LoadError::Primary(UnreadableSettings::Decode {
                    source: DecodeError::Validation(_),
                    ..
                }))
            ),
            "{table:?}"
        );
    }
    let invalid = NativeSettings {
        slider: SliderSettings {
            thickness: 10.0,
            ..defaults
        },
        ..NativeSettings::default()
    };
    assert!(file.save(&invalid).is_err());
    let translucent = NativeSettings {
        slider: SliderSettings {
            opacity: 1.5,
            ..defaults
        },
        ..NativeSettings::default()
    };
    assert!(file.save(&translucent).is_err());

    // The key without a native behaviour is unknown, and the retired alias is
    // reported as retired.
    assert!(matches!(
        load("IsVisiblePlaylistMark = true\n"),
        Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) if matches!(&issues[..], [SettingIssue::UnknownKey(path)] if path == "Slider.IsVisiblePlaylistMark")
    ));
    assert!(matches!(
        load("IsHidePageSliderInFullscreen = true\n"),
        Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) if matches!(&issues[..], [SettingIssue::RetiredKey(path)] if path == "Slider.IsHidePageSliderInFullscreen")
    ));
}

#[test]
fn nested_archive_settings_enforce_opt_in_and_save_sparsely() {
    use lt_core::archive_budget::NestedArchiveLimits;
    use lt_settings::native::NestedArchiveSettings;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();
    let loaded = file.load().unwrap();
    assert_eq!(
        loaded.settings().nested_archive,
        NestedArchiveSettings::default()
    );
    assert_eq!(
        loaded.settings().nested_archive.effective_limits(),
        NestedArchiveLimits::DEFAULT
    );

    // Tighter limits apply without opting in, whereas raised limits are clamped until opted in.
    let raised_without_opt_in = NestedArchiveSettings {
        allow_raised_limits: false,
        limits: NestedArchiveLimits {
            max_depth: 12,
            max_entries: 500,
            ..NestedArchiveLimits::DEFAULT
        },
    };
    assert_eq!(
        raised_without_opt_in.effective_limits(),
        NestedArchiveLimits {
            max_depth: NestedArchiveLimits::DEFAULT.max_depth,
            max_entries: 500,
            ..NestedArchiveLimits::DEFAULT
        }
    );

    let opted_in = NativeSettings {
        nested_archive: NestedArchiveSettings {
            allow_raised_limits: true,
            limits: NestedArchiveLimits {
                max_depth: 12,
                max_entries: 250_000,
                max_spool_bytes: 512 << 20,
                ..NestedArchiveLimits::DEFAULT
            },
        },
        ..NativeSettings::default()
    };
    assert_eq!(opted_in.nested_archive.effective_limits().max_depth, 12);
    file.save(&opted_in).unwrap();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    let table = document["NestedArchive"].as_table().unwrap();
    assert_eq!(
        table["default_source"].as_str(),
        Some("leafturn-1-nested-archive-config")
    );
    assert_eq!(table["AllowRaisedLimits"].as_bool(), Some(true));
    assert_eq!(table["MaxDepth"].as_integer(), Some(12));
    assert_eq!(table["MaxEntries"].as_integer(), Some(250_000));
    assert!(!table.contains_key("MaxReadBytes"));
    assert_eq!(file.load().unwrap().settings(), &opted_in);

    // Invalid values are rejected on load and save.
    fs::remove_file(directory.path().join("settings.toml.previous")).unwrap();
    fs::write(
        &path,
        format!(
            "{VERSION}[NestedArchive]\ndefault_source = 'leafturn-1-nested-archive-config'\nMaxDepth = 0\n"
        ),
    )
    .unwrap();
    assert!(matches!(
        file.load(),
        Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) if matches!(&issues[..], [SettingIssue::InvalidValue { table: "NestedArchive", .. }])
    ));
    let invalid = NativeSettings {
        nested_archive: NestedArchiveSettings {
            allow_raised_limits: true,
            limits: NestedArchiveLimits {
                max_depth: 99,
                ..NestedArchiveLimits::DEFAULT
            },
        },
        ..NativeSettings::default()
    };
    assert!(file.save(&invalid).is_err());
}

#[test]
fn native_loupe_and_mouse_settings_are_sparse_and_validate_bounds() {
    use lt_core::loupe::{LongButtonDownMode, LoupeConfig};
    use lt_settings::native::{LoupeSettings, MouseSettings};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    fs::write(&path, VERSION).unwrap();

    // Missing tables read as NeeView 46.3 defaults.
    let loaded = file.load().unwrap();
    assert_eq!(loaded.settings().loupe, LoupeSettings::default());
    assert_eq!(loaded.settings().mouse, MouseSettings::default());
    assert_eq!(loaded.settings().loupe_config(), LoupeConfig::default());

    // Saving defaults writes only default_source in [Loupe] and [Mouse].
    file.save(&NativeSettings::default()).unwrap();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(
        document["Loupe"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["default_source"]
    );
    assert_eq!(
        document["Loupe"]["default_source"].as_str(),
        Some("neeview-46.3-loupe-config")
    );
    assert_eq!(
        document["Mouse"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["default_source"]
    );
    assert_eq!(
        document["Mouse"]["default_source"].as_str(),
        Some("neeview-46.3-mouse-config")
    );

    // Every changed key writes sparsely and round-trips cleanly.
    let custom = NativeSettings {
        loupe: LoupeSettings {
            is_loupe_center: true,
            minimum_scale: 1.5,
            maximum_scale: 12.0,
            default_scale: 3.0,
            scale_step: 0.5,
            is_reset_by_restart: true,
            is_reset_by_page_changed: false,
            is_wheel_scaling_enabled: false,
            speed: 2.0,
            is_escape_key_enabled: false,
            is_visible_loupe_info: false,
            is_base_on_original: true,
        },
        mouse: MouseSettings {
            long_button_down_mode: LongButtonDownMode::None,
            long_button_down_time: 0.4,
        },
        ..NativeSettings::default()
    };
    file.save(&custom).unwrap();
    let round_tripped = file.load().unwrap().settings().clone();
    assert_eq!(round_tripped, custom);
    let config = round_tripped.loupe_config();
    assert_eq!(config.default_scale, 3.0);
    assert_eq!(config.long_button_down_mode, LongButtonDownMode::None);
    assert_eq!(config.long_button_down_time_ms, 400.0);

    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    let loupe_table = document["Loupe"].as_table().unwrap();
    assert_eq!(loupe_table["DefaultScale"].as_float(), Some(3.0));
    assert_eq!(loupe_table["IsBaseOnOriginal"].as_bool(), Some(true));
    let mouse_table = document["Mouse"].as_table().unwrap();
    assert_eq!(mouse_table["LongButtonDownMode"].as_str(), Some("None"));
    assert_eq!(mouse_table["LongButtonDownTime"].as_float(), Some(0.4));

    // Invalid bounds are rejected on load and save.
    fs::remove_file(directory.path().join("settings.toml.previous")).unwrap();
    for (section, source, body, needle) in [
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "DefaultScale = 0.0\n",
            "DefaultScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "DefaultScale = 1e200\nMaximumScale = 1e200\n",
            "MaximumScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "MinimumScale = -1.0\n",
            "MinimumScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "MinimumScale = 0.5\n",
            "MinimumScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "MinimumScale = 8.0\nMaximumScale = 2.0\n",
            "MinimumScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "MinimumScale = 4.0\nDefaultScale = 2.0\nMaximumScale = 8.0\n",
            "DefaultScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "DefaultScale = 12.0\n",
            "DefaultScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "MaximumScale = 25.0\n",
            "MaximumScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "MaximumScale = nan\n",
            "MaximumScale",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "ScaleStep = inf\n",
            "ScaleStep",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "ScaleStep = 0.05\n",
            "ScaleStep",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "ScaleStep = 6.0\n",
            "ScaleStep",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "Speed = -0.1\n",
            "Speed",
        ),
        (
            "Loupe",
            "neeview-46.3-loupe-config",
            "Speed = 10.5\n",
            "Speed",
        ),
        (
            "Mouse",
            "neeview-46.3-mouse-config",
            "LongButtonDownTime = 0.0\n",
            "LongButtonDownTime",
        ),
        (
            "Mouse",
            "neeview-46.3-mouse-config",
            "LongButtonDownTime = 0.05\n",
            "LongButtonDownTime",
        ),
        (
            "Mouse",
            "neeview-46.3-mouse-config",
            "LongButtonDownTime = 2.5\n",
            "LongButtonDownTime",
        ),
        (
            "Mouse",
            "neeview-46.3-mouse-config",
            "LongButtonDownTime = nan\n",
            "LongButtonDownTime",
        ),
        (
            "Mouse",
            "neeview-46.3-mouse-config",
            "LongButtonDownMode = 'AutoScroll'\n",
            "AutoScroll",
        ),
    ] {
        fs::write(
            &path,
            format!("{VERSION}[{section}]\ndefault_source = '{source}'\n{body}"),
        )
        .unwrap();
        let Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) = file.load()
        else {
            panic!("{section} {body:?} loaded");
        };
        assert!(
            matches!(&issues[..], [SettingIssue::InvalidValue { table, reason }] if *table == section && reason.contains(needle)),
            "{section} {body:?}: {issues:?}"
        );
    }
}

#[test]
fn settings_text_is_the_file_without_the_file_system() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let settings = NativeSettings {
        history: HistorySettings {
            is_save_history: false,
        },
        ..NativeSettings::default()
    };
    SettingsFile::new(&path).save(&settings).unwrap();
    let text = settings.to_toml().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    assert_eq!(NativeSettings::from_toml(&text).unwrap(), settings);

    assert!(matches!(
        NativeSettings::from_toml("schema_version = 2\n"),
        Err(DecodeError::Version(_))
    ));
    assert!(matches!(
        NativeSettings::from_toml("schema_version ="),
        Err(DecodeError::Syntax(_))
    ));
    assert!(matches!(
        NativeSettings::from_toml(&format!("{VERSION}[Unknown]\n")),
        Err(DecodeError::Validation(_))
    ));
}

#[test]
fn native_animation_switches_are_sparse_and_nest_under_image() {
    use lt_settings::native::ImageStandardSettings;

    const SOURCE: &str = "default_source = 'neeview-46.3-image-standard-config'\n";
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let load = |text: &str| {
        fs::write(&path, format!("{VERSION}{text}")).unwrap();
        file.load().map(|loaded| loaded.settings().image_standard)
    };
    // NeeView 46.3's `ImageStandardConfig` plays every container.
    let defaults = ImageStandardSettings {
        is_animated_gif_enabled: true,
        is_animated_png_enabled: true,
        is_animated_webp_enabled: true,
    };
    assert_eq!(ImageStandardSettings::default(), defaults);
    assert_eq!(load("").unwrap(), defaults);
    assert_eq!(
        load(&format!("[Image.Standard]\n{SOURCE}")).unwrap(),
        defaults
    );
    // An empty parent table is the parent of a known table, not a key.
    assert_eq!(load("[Image]\n").unwrap(), defaults);

    // The defaults leave the table with nothing but its source.
    file.save(&NativeSettings::default()).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let document: Table = text.parse().unwrap();
    assert_eq!(
        document["Image"]["Standard"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["default_source"]
    );
    assert_eq!(
        document["Image"]["Svg"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["default_source"]
    );
    assert_eq!(document["Image"].as_table().unwrap().len(), 2);

    // Each switch is written alone, under its NeeView spelling, when it is off.
    let off = |edit: fn(&mut ImageStandardSettings)| {
        let mut flags = defaults;
        edit(&mut flags);
        flags
    };
    let cases: [(ImageStandardSettings, &str); 3] = [
        (
            off(|flags| flags.is_animated_gif_enabled = false),
            "IsAnimatedGifEnabled",
        ),
        (
            off(|flags| flags.is_animated_png_enabled = false),
            "IsAnimatedPngEnabled",
        ),
        (
            off(|flags| flags.is_animated_webp_enabled = false),
            "IsAnimatedWebpEnabled",
        ),
    ];
    for (image_standard, key) in cases {
        let settings = NativeSettings {
            image_standard,
            ..NativeSettings::default()
        };
        file.save(&settings).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\n[Image.Standard]\n"), "{text}");
        let document: Table = text.parse().unwrap();
        let mut keys: Vec<_> = document["Image"]["Standard"]
            .as_table()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        let mut expected = vec!["default_source".to_owned(), key.to_owned()];
        expected.sort();
        assert_eq!(keys, expected, "{key}");
        assert_eq!(
            document["Image"]["Standard"][key],
            Value::Boolean(false),
            "{key}"
        );
        assert_eq!(file.load().unwrap().settings(), &settings, "{key}");
    }

    // Without the previous copy, a file that fails to load reports why.
    fs::remove_file(directory.path().join("settings.toml.previous")).unwrap();
    let issues = |text: &str| match load(text) {
        Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) => issues,
        other => panic!("{text:?} gave {other:?}"),
    };
    let unknown = |text: &str, expected: &str| {
        let issues = issues(text);
        assert!(
            matches!(&issues[..], [SettingIssue::UnknownKey(key)] if key == expected),
            "{text:?}: {issues:?}"
        );
    };
    unknown(
        &format!("[Image.Standard]\n{SOURCE}IsAspectRatioEnabled = true\n"),
        "Image.Standard.IsAspectRatioEnabled",
    );
    unknown(
        "[Image.Svg]\ndefault_source = 'neeview-46.3-image-svg-config'\nSupportFileTypes = '.svg'\n",
        "Image.Svg.SupportFileTypes",
    );
    unknown(
        &format!("[Image]\nIsMediaRepeat = false\n[Image.Standard]\n{SOURCE}"),
        "Image.IsMediaRepeat",
    );
    for text in [
        format!("[Image.Standard]\n{SOURCE}IsAnimatedGifEnabled = 1\n"),
        "Image = 3\n".to_owned(),
        "[Image]\nStandard = 'on'\n".to_owned(),
    ] {
        let issues = issues(&text);
        assert!(
            matches!(
                &issues[..],
                [SettingIssue::InvalidValue {
                    table: "Image.Standard",
                    ..
                }]
            ),
            "{text:?}: {issues:?}"
        );
    }
    let issues = issues("[Image.Standard]\nIsAnimatedGifEnabled = false\n");
    assert!(
        matches!(
            &issues[..],
            [SettingIssue::DefaultSource {
                table: "Image.Standard",
                expected: "neeview-46.3-image-standard-config"
            }]
        ),
        "{issues:?}"
    );
}

#[test]
fn native_pdf_archive_settings_are_sparse_validated_and_match_extensions() {
    use lt_settings::native::{
        DEFAULT_PDF_RENDER_SIZE, MIN_PDF_RENDER_SIZE, PdfArchiveSettings, catalog,
    };

    let defaults = NativeSettings::default();
    assert!(defaults.pdf.is_enabled);
    assert_eq!(defaults.pdf.support_file_types, [".pdf"]);
    assert_eq!(defaults.pdf.render_size, DEFAULT_PDF_RENDER_SIZE);
    assert!(defaults.pdf.matches(std::path::Path::new("book.PDF")));
    assert!(defaults.pdf.matches(std::path::Path::new(".hidden.pdf")));
    assert!(!defaults.pdf.matches(std::path::Path::new(".pdf")));
    assert!(!defaults.pdf.matches(std::path::Path::new("book.cbz")));
    assert!(!defaults.pdf.matches(std::path::Path::new("noext")));
    assert!(!defaults.pdf.matches(std::path::Path::new("file.")));
    assert!(!PdfArchiveSettings::is_canonical_extension(".\u{01C5}"));

    // Sparse default output emits `[Archive]` with only `default_source`.
    let default_doc: Table = defaults.to_toml().unwrap().parse().unwrap();
    let archive = default_doc["Archive"].as_table().unwrap();
    assert_eq!(
        archive["default_source"].as_str(),
        Some("neeview-46.3-archive-config")
    );
    assert!(!archive.contains_key("Pdf"));

    // Custom values round-trip and emit only changed leaves.
    let custom = NativeSettings {
        pdf: PdfArchiveSettings {
            is_enabled: false,
            support_file_types: vec![".pdf".into(), ".xpdf".into(), ".p\"df".into()],
            render_size: (2560, 1440),
        },
        ..NativeSettings::default()
    };
    assert!(!custom.pdf.matches(std::path::Path::new("book.pdf")));
    let encoded = custom.to_toml().unwrap();
    assert_eq!(NativeSettings::from_toml(&encoded).unwrap(), custom);
    let custom_doc: Table = encoded.parse().unwrap();
    let pdf = custom_doc["Archive"]["Pdf"].as_table().unwrap();
    assert_eq!(pdf["IsEnabled"].as_bool(), Some(false));
    assert_eq!(
        pdf["RenderSize"].as_array().unwrap().len(),
        2,
        "RenderSize encodes as [width, height]"
    );

    // Enabled custom extensions match case-insensitively; empty list matches nothing.
    let mut enabled_custom = custom.pdf.clone();
    enabled_custom.is_enabled = true;
    assert!(enabled_custom.matches(std::path::Path::new("scan.XPDF")));
    enabled_custom.support_file_types.clear();
    assert!(!enabled_custom.matches(std::path::Path::new("book.pdf")));
    let mut empty_list = NativeSettings::default();
    empty_list.pdf.support_file_types.clear();
    assert_eq!(
        NativeSettings::from_toml(&empty_list.to_toml().unwrap()).unwrap(),
        empty_list
    );

    // Catalogue toggle updates `Archive.Pdf.IsEnabled`.
    let mut edited = NativeSettings::default();
    let setting = catalog::find("Archive.Pdf.IsEnabled").expect("PDF toggle is catalogued");
    setting
        .set(&mut edited, &catalog::SettingValue::Bool(false))
        .unwrap();
    assert!(!edited.pdf.is_enabled);
    assert_eq!(setting.value(&edited), catalog::SettingValue::Bool(false));

    // Strict validation rejects RenderSize < 256, non-canonical extensions, and duplicates.
    let archive_head = format!(
        "{VERSION}[Archive]\ndefault_source = \"neeview-46.3-archive-config\"\n[Archive.Pdf]\n"
    );
    for (body, needle) in [
        ("RenderSize = [128, 1080]\n", "256"),
        ("RenderSize = [1920, 255]\n", "256"),
        ("SupportFileTypes = [\"pdf\"]\n", "lowercase extension"),
        ("SupportFileTypes = [\".PDF\"]\n", "lowercase extension"),
        ("SupportFileTypes = [\".\"]\n", "lowercase extension"),
        ("SupportFileTypes = [\".a.b\"]\n", "lowercase extension"),
        ("SupportFileTypes = [\".pdf\", \".pdf\"]\n", "duplicate"),
    ] {
        let Err(DecodeError::Validation(issues)) =
            NativeSettings::from_toml(&format!("{archive_head}{body}"))
        else {
            panic!("expected validation error for {body:?}");
        };
        assert!(
            matches!(&issues[..], [SettingIssue::InvalidValue { table: "Archive", reason }] if reason.contains(needle)),
            "{body:?}: {issues:?}"
        );
    }

    // Unknown keys inside `[Archive.Pdf]` are rejected cleanly.
    assert!(NativeSettings::from_toml(&format!("{archive_head}Unknown = true\n")).is_err());

    // Encode also rejects invalid in-memory values.
    let mut invalid = NativeSettings::default();
    invalid.pdf.render_size = (MIN_PDF_RENDER_SIZE - 1, 1080);
    assert!(invalid.to_toml().is_err());
}
