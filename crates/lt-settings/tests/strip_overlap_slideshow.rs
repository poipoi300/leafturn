//! Sparse TOML persistence, strict validation and NeeView import mapping for
//! continuous strip, N-type overlap cue and slideshow settings.

use std::fs;

use lt_core::{
    reading::PageEndAction,
    slideshow::{DEFAULT_INTERVAL_SECS, MAX_INTERVAL_SECS, MIN_INTERVAL_SECS, SlideshowDirection},
    strip::StripOrientation,
};
use lt_settings::{
    native::{
        DecodeError, LoadError, NativeSettings, SaveError, SettingIssue, SettingsFile,
        SlideShowSettings, StripSettings, UnreadableSettings,
        catalog::{self, SettingValue},
    },
    neeview::{
        apply::{ProfileTarget, apply_to_profile},
        dry_run,
        paths::{PathMap, PathStyle},
        schema::Schema,
        source::Profile,
    },
};
use toml::Table;

const VERSION: &str = "schema_version = 1\n";

#[test]
fn strip_overlap_cue_and_slideshow_settings_round_trip_sparsely() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);

    // Older v1 files without the new tables or keys load with defaults.
    fs::write(&path, VERSION).unwrap();
    let loaded = file.load().unwrap();
    assert_eq!(loaded.settings().strip, StripSettings::default());
    assert!(loaded.settings().scroll_overlap_cue);
    assert_eq!(loaded.settings().slide_show, SlideShowSettings::default());

    // Saving defaults emits only `default_source` in `[SlideShow]`, `[Book]`, `[View]`.
    file.save(&NativeSettings::default()).unwrap();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    let ss_table = document["SlideShow"].as_table().unwrap();
    assert_eq!(
        ss_table["default_source"].as_str(),
        Some("neeview-46.3-slide-show-config")
    );
    assert_eq!(ss_table.len(), 1);
    assert_eq!(document["Book"].as_table().unwrap().len(), 1);
    assert_eq!(document["View"].as_table().unwrap().len(), 1);

    // Non-default values serialize sparsely and round-trip identically.
    let custom = NativeSettings {
        strip: StripSettings {
            is_panorama: true,
            orientation: StripOrientation::Vertical,
            gap: 16.0,
        },
        scroll_overlap_cue: false,
        slide_show: SlideShowSettings {
            interval_secs: 2.5,
            page_end_action: PageEndAction::None,
            direction: SlideshowDirection::Backward,
            pause_on_interaction: false,
        },
        ..NativeSettings::default()
    };
    file.save(&custom).unwrap();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(document["Book"]["IsPanorama"].as_bool(), Some(true));
    assert_eq!(document["Book"]["Orientation"].as_str(), Some("Vertical"));
    assert_eq!(document["Book"]["StripGap"].as_float(), Some(16.0));
    assert_eq!(
        document["View"]["ShowScrollOverlapCue"].as_bool(),
        Some(false)
    );
    assert_eq!(
        document["SlideShow"]["SlideShowInterval"].as_float(),
        Some(2.5)
    );
    assert_eq!(
        document["SlideShow"]["PageEndAction"].as_str(),
        Some("None")
    );
    assert_eq!(
        document["SlideShow"]["Direction"].as_str(),
        Some("Backward")
    );
    assert_eq!(
        document["SlideShow"]["PauseOnInteraction"].as_bool(),
        Some(false)
    );
    assert_eq!(file.load().unwrap().settings(), &custom);
    assert!(!custom.slide_show.to_config().loop_playback);
    assert!(SlideShowSettings::default().to_config().loop_playback);
}

#[test]
fn slideshow_interval_and_strip_gap_reject_invalid_values() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);

    for bad_interval in [
        0.0,
        -5.0,
        0.25,
        3600.5,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let mut settings = NativeSettings::default();
        settings.slide_show.interval_secs = bad_interval;
        assert!(
            matches!(file.save(&settings), Err(SaveError::Encode(_))),
            "interval {bad_interval} must fail save"
        );
        let setting = catalog::find("SlideShow.SlideShowInterval").unwrap();
        let mut target = NativeSettings::default();
        assert!(
            matches!(
                setting.set(&mut target, &SettingValue::Number(bad_interval)),
                Err(SettingIssue::InvalidValue {
                    table: "SlideShow",
                    ..
                })
            ),
            "interval {bad_interval} must fail catalog::set"
        );
    }

    for bad_toml in [
        "SlideShowInterval = 0.0\n",
        "SlideShowInterval = -1.0\n",
        "SlideShowInterval = 0.49\n",
        "SlideShowInterval = 3601.0\n",
        "SlideShowInterval = nan\n",
        "SlideShowInterval = inf\n",
    ] {
        fs::write(
            &path,
            format!(
                "{VERSION}[SlideShow]\ndefault_source = 'neeview-46.3-slide-show-config'\n{bad_toml}"
            ),
        )
        .unwrap();
        let err = file.load().unwrap_err();
        assert!(
            matches!(
                err,
                LoadError::Primary(UnreadableSettings::Decode {
                    source: DecodeError::Validation(ref issues),
                    ..
                }) if matches!(
                    &issues[..],
                    [SettingIssue::InvalidValue {
                        table: "SlideShow",
                        ..
                    }]
                )
            ),
            "{bad_toml:?}: {err:?}"
        );
    }

    for bad_gap in [-1.0, 300.0, f64::NAN, f64::INFINITY] {
        let mut settings = NativeSettings::default();
        settings.strip.gap = bad_gap;
        assert!(matches!(file.save(&settings), Err(SaveError::Encode(_))));
    }

    // Clear the invalid primary written above before saving valid bounds.
    fs::remove_file(&path).unwrap();

    // Valid bounds succeed.
    for ok_interval in [MIN_INTERVAL_SECS, DEFAULT_INTERVAL_SECS, MAX_INTERVAL_SECS] {
        let mut settings = NativeSettings::default();
        settings.slide_show.interval_secs = ok_interval;
        file.save(&settings).unwrap();
        assert_eq!(
            file.load().unwrap().settings().slide_show.interval_secs,
            ok_interval
        );
    }
}

#[test]
fn neeview_user_setting_import_maps_strip_and_slideshow_sections() {
    let directory = tempfile::tempdir().unwrap();
    let user_setting = r#"{
        "Format": "NeeView/46.3",
        "Config": {
            "Book": {
                "IsPanorama": true,
                "Orientation": "Vertical",
                "FrameSpace": 12.0
            },
            "SlideShow": {
                "SlideShowInterval": 8.5,
                "PageEndAction": "None",
                "TimerResetGesture": "None"
            }
        }
    }"#;
    fs::write(directory.path().join("UserSetting.json"), user_setting).unwrap();
    let profile = Profile::open(directory.path()).unwrap();
    let staged = dry_run(
        &profile,
        Schema::neeview_46_3(),
        &PathMap::new(PathStyle::Posix),
        None,
    )
    .unwrap();
    assert_eq!(
        staged.settings.strip(),
        StripSettings {
            is_panorama: true,
            orientation: StripOrientation::Vertical,
            gap: 12.0,
        }
    );
    assert_eq!(
        staged.settings.slide_show(),
        SlideShowSettings {
            interval_secs: 8.5,
            page_end_action: PageEndAction::None,
            direction: SlideshowDirection::Forward,
            pause_on_interaction: false,
        }
    );

    let target_directory = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(target_directory.path());
    let file = SettingsFile::new(target.settings_path());
    let mut existing = NativeSettings::default();
    existing.slide_show.direction = SlideshowDirection::Backward;
    existing.scroll_overlap_cue = false;
    file.save(&existing).unwrap();
    assert!(apply_to_profile(&staged, &target).unwrap().settings_written);
    let imported = file.load().unwrap();
    assert_eq!(imported.settings().strip, staged.settings.strip());
    assert_eq!(
        imported.settings().slide_show,
        SlideShowSettings {
            direction: SlideshowDirection::Backward,
            ..staged.settings.slide_show()
        }
    );
    assert!(!imported.settings().scroll_overlap_cue);
    assert!(
        staged.report.declined.is_empty(),
        "{:?}",
        staged.report.declined
    );
    assert!(apply_to_profile(&staged, &target).unwrap().is_noop());

    // Negative FrameSpace (-1.0 upstream sentinel) maps to 0.0, out-of-range
    // interval clamps into [0.5, 3600.0], MouseMove maps to pause_on_interaction=true.
    let dir2 = tempfile::tempdir().unwrap();
    fs::write(
        dir2.path().join("UserSetting.json"),
        r#"{
            "Format": "NeeView/46.3",
            "Config": {
                "Book": { "FrameSpace": -1.0 },
                "SlideShow": {
                    "SlideShowInterval": 0.1,
                    "TimerResetGesture": "MouseMove"
                }
            }
        }"#,
    )
    .unwrap();
    let profile2 = Profile::open(dir2.path()).unwrap();
    let staged2 = dry_run(
        &profile2,
        Schema::neeview_46_3(),
        &PathMap::new(PathStyle::Posix),
        None,
    )
    .unwrap();
    assert_eq!(staged2.settings.strip().gap, 0.0);
    assert_eq!(
        staged2.settings.slide_show().interval_secs,
        MIN_INTERVAL_SECS
    );
    assert!(staged2.settings.slide_show().pause_on_interaction);
}
