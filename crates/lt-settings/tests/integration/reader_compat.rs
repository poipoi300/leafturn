//! Phase 1 persistence contracts of the NeeView settings that cross the reading
//! MVP boundary (#36). Three entry points answer for each: the schema generated
//! from the 46.3 source, Leafturn's native `settings.toml`, and the importer's
//! dry run. The three contracts differ, and the ledger rows credit this file.

use std::collections::BTreeMap;

use lt_core::pan_zoom::MovementConstraint;
use lt_settings::native::{
    DecodeError, ImageStandardSettings, LoadError, LoadOutcome, NativeSettings, SaveError,
    SettingIssue, SettingsFile, UnreadableSettings,
};
use lt_settings::neeview::dry_run;
use lt_settings::neeview::paths::{PathMap, PathStyle};
use lt_settings::neeview::report::Why;
use lt_settings::neeview::schema::{ConfigProperty, JsonAccess, Kind, Schema};
use lt_settings::neeview::source::Profile;
use serde_json::{Value, json};
use toml::Table;

const VIEW_SOURCE: &str = "default_source = 'neeview-46.3-view-config'\n";
const PERFORMANCE_SOURCE: &str = "default_source = 'neeview-46.3-performance-config'\n";

fn upstream(path: &str) -> &'static ConfigProperty {
    Schema::neeview_46_3()
        .config
        .get(path)
        .unwrap_or_else(|| panic!("{path} is not in the 46.3 schema"))
}

/// What `settings.toml` says about a document that the loader refuses, in words.
fn refused(text: &str) -> Vec<String> {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    std::fs::write(&path, format!("schema_version = 1\n{text}")).unwrap();
    match SettingsFile::new(&path).load() {
        Err(LoadError::Primary(UnreadableSettings::Decode {
            source: DecodeError::Validation(issues),
            ..
        })) => issues.iter().map(ToString::to_string).collect(),
        other => panic!("expected validation issues, got {other:?}"),
    }
}

fn unknown(path: &str) -> String {
    SettingIssue::UnknownKey(path.to_owned()).to_string()
}

fn retired(path: &str) -> String {
    SettingIssue::RetiredKey(path.to_owned()).to_string()
}

/// The import's dry run of a `UserSetting.json` that holds `config`.
fn imported(config: &Value) -> lt_settings::neeview::ImportPlan {
    imported_from("NeeView/46.3.0", config)
}

/// The same, for a file written by an older NeeView, so its version steps run.
fn imported_from(format: &str, config: &Value) -> lt_settings::neeview::ImportPlan {
    let document = json!({ "Format": format, "Config": config });
    let files = BTreeMap::from([(
        "UserSetting.json".to_owned(),
        serde_json::to_vec(&document).unwrap(),
    )]);
    dry_run(
        &Profile::from_files(files),
        Schema::neeview_46_3(),
        &PathMap::new(PathStyle::Posix),
        None,
    )
    .unwrap()
}

fn reported(plan: &lt_settings::neeview::ImportPlan, path: &str) -> Option<Why> {
    let at = format!("Config.{path}");
    plan.report
        .unmapped
        .iter()
        .find(|unmapped| unmapped.at == at)
        .map(|unmapped| unmapped.why.clone())
}

/// The settings file that a save of `settings` leaves on disk.
fn saved(settings: &NativeSettings) -> Table {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    SettingsFile::new(&path).save(settings).unwrap();
    std::fs::read_to_string(path).unwrap().parse().unwrap()
}

#[test]
fn reader_defaults_and_legacy_fields_keep_distinct_persistence_contracts() {
    // Contract 1, read and written upstream but absent from Phase 1: the
    // schema gives the default, native settings reports the key as unknown,
    // and the import stages the value without applying it.
    let write = upstream("Archive.Zip.IsFileWriteAccessEnabled");
    assert_eq!(
        (write.value.kind, &write.value.default, write.json),
        (Kind::Bool, &json!(false), JsonAccess::Rw)
    );
    assert!(write.obsolete.is_none());
    assert_eq!(
        refused(
            "[Archive]\ndefault_source = \"neeview-46.3-archive-config\"\n[Archive.Zip]\nIsFileWriteAccessEnabled = true\n"
        ),
        [unknown("Archive.Zip.IsFileWriteAccessEnabled")]
    );
    let path = "Archive.Zip.IsFileWriteAccessEnabled";
    let plan = imported(&json!({ "Archive": { "Zip": { "IsFileWriteAccessEnabled": true } } }));
    assert!(plan.settings.values.contains_key(path));
    assert_eq!(reported(&plan, path), None);
    // The saved file never carries it, whatever else it holds.
    let mut changed = NativeSettings::default();
    changed.view_transforms.keep_scale = true;
    for settings in [NativeSettings::default(), changed] {
        let file = saved(&settings);
        let archive = file.get("Archive").and_then(toml::Value::as_table);
        assert!(
            archive.is_none_or(|table| !table.contains_key("Zip")),
            "Archive.Zip must never be written"
        );
    }

    // Contract 2, read from old files and never written, with a setter that
    // discards the value: the schema says so, native settings reports the key
    // as retired, and the import reports it as legacy. The successor is live.
    for path in ["View.IsLimitMove", "View.IsMoveLockStart"] {
        let legacy = upstream(path);
        assert_eq!(
            (legacy.json, legacy.value.kind),
            (JsonAccess::Read, Kind::Bool)
        );
        let obsolete = legacy.obsolete.as_ref().expect(path);
        assert_eq!(obsolete.alternative.as_deref(), Some("MovementConstraint"));
        assert_eq!(obsolete.since, Some(46));
        assert_eq!(obsolete.forwards_to, None, "{path} must not forward");
    }
    assert_eq!(
        refused(&format!(
            "[View]\n{VIEW_SOURCE}IsLimitMove = true\nIsMoveLockStart = false\n"
        )),
        [retired("View.IsLimitMove"), retired("View.IsMoveLockStart")]
    );
    let plan = imported(&json!({ "View": { "IsLimitMove": false, "IsMoveLockStart": true } }));
    for path in ["View.IsLimitMove", "View.IsMoveLockStart"] {
        assert_eq!(
            reported(&plan, path),
            Some(Why::LegacyNotMigrated),
            "{path}"
        );
    }
    assert!(plan.settings.values.is_empty());
    let older = imported_from(
        "NeeView/45.0.0",
        &json!({ "View": { "IsLimitMove": false, "IsMoveLockStart": true } }),
    );
    for path in ["View.IsLimitMove", "View.IsMoveLockStart"] {
        assert_eq!(
            reported(&older, path),
            Some(Why::LegacyNotMigrated),
            "{path}"
        );
    }
    // Version steps stage other defaults of an old file, but nothing for these keys.
    assert!(
        older
            .settings
            .values
            .keys()
            .all(|key| !key.starts_with("View.")),
        "{:?}",
        older.settings.values
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    std::fs::write(
        &path,
        format!("schema_version = 1\n[View]\n{VIEW_SOURCE}MovementConstraint = 'Snap'\n"),
    )
    .unwrap();
    let LoadOutcome::Primary(live) = SettingsFile::new(&path).load().unwrap() else {
        panic!("the successor key must load");
    };
    assert_eq!(live.view_transforms.movement, MovementConstraint::Snap);
    assert_eq!(
        NativeSettings::default().view_transforms.movement,
        MovementConstraint::LockUntilResized
    );
    // The refused file stays as it is, and a save of the live settings omits both keys.
    let refusing = format!("schema_version = 1\n[View]\n{VIEW_SOURCE}IsLimitMove = true\n");
    std::fs::write(&path, &refusing).unwrap();
    assert!(matches!(
        SettingsFile::new(&path).save(&live),
        Err(SaveError::Unreadable(_))
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), refusing);
    let mut snapped = NativeSettings::default();
    snapped.view_transforms.movement = MovementConstraint::Snap;
    let view = saved(&snapped)
        .get("View")
        .and_then(|view| view.as_table())
        .cloned()
        .unwrap();
    assert!(!view.contains_key("IsLimitMove") && !view.contains_key("IsMoveLockStart"));
    assert_eq!(view["MovementConstraint"].as_str(), Some("Snap"));

    // Contract 3, never serialised and reachable only from scripts: the schema
    // says neither read nor written, native settings reports the key as
    // retired, and the import reports it as ignored by upstream.
    let script_only = [
        (
            "Performance.IsPreExtractToMemory",
            "Performance",
            PERFORMANCE_SOURCE,
            None,
        ),
        (
            "View.AutoRotate",
            "View",
            VIEW_SOURCE,
            Some("nv.Config.BookSetting.AutoRotate"),
        ),
        (
            "View.BaseScale",
            "View",
            VIEW_SOURCE,
            Some("nv.Config.BookSetting.BaseScale"),
        ),
    ];
    for (path, table, source, alternative) in script_only {
        let property = upstream(path);
        assert_eq!(property.json, JsonAccess::None, "{path}");
        let obsolete = property.obsolete.as_ref().expect(path);
        assert_eq!(obsolete.alternative.as_deref(), alternative, "{path}");
        let key = path.rsplit('.').next().unwrap();
        assert_eq!(
            refused(&format!("[{table}]\n{source}{key} = 1\n")),
            [retired(path)],
            "{path}"
        );
        let (parent, name) = path.split_once('.').unwrap();
        let plan = imported(&json!({ parent: { name: 1 } }));
        assert_eq!(
            reported(&plan, path),
            Some(Why::IgnoredByUpstream),
            "{path}"
        );
        assert!(!plan.settings.values.contains_key(path), "{path}");
    }
}

#[test]
fn animation_switches_are_native_and_import_as_neeview_wrote_them() {
    // Read and written upstream and on by default. Since #163 they are native
    // settings too: `settings.toml` loads and saves them under their NeeView
    // paths, and the import reads them as typed settings.
    let animation = [
        "Image.Standard.IsAnimatedGifEnabled",
        "Image.Standard.IsAnimatedPngEnabled",
        "Image.Standard.IsAnimatedWebpEnabled",
    ];
    for path in animation {
        let flag = upstream(path);
        assert_eq!(
            (flag.value.kind, &flag.value.default, flag.json),
            (Kind::Bool, &json!(true), JsonAccess::Rw),
            "{path}"
        );
        assert!(flag.obsolete.is_none(), "{path}");
    }
    let on = ImageStandardSettings::default();
    assert_eq!(NativeSettings::default().image_standard, on);
    let off = ImageStandardSettings {
        is_animated_gif_enabled: false,
        is_animated_png_enabled: false,
        is_animated_webp_enabled: false,
    };

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    std::fs::write(
        &path,
        "schema_version = 1\n[Image.Standard]\n\
         default_source = 'neeview-46.3-image-standard-config'\n\
         IsAnimatedGifEnabled = false\nIsAnimatedPngEnabled = false\nIsAnimatedWebpEnabled = false\n",
    )
    .unwrap();
    let LoadOutcome::Primary(loaded) = SettingsFile::new(&path).load().unwrap() else {
        panic!("the switches must load");
    };
    assert_eq!(loaded.image_standard, off);
    let standard = saved(&loaded)["Image"]["Standard"].clone();
    for path in animation {
        let key = path.rsplit('.').next().unwrap();
        assert_eq!(standard[key].as_bool(), Some(false), "{path}");
    }
    // Switched on, as by default, the file names none of them.
    let standard = saved(&NativeSettings::default())["Image"]["Standard"].clone();
    assert_eq!(
        standard.as_table().unwrap().keys().collect::<Vec<_>>(),
        ["default_source"]
    );

    let plan = imported(&json!({ "Image": { "Standard": {
        "IsAnimatedGifEnabled": false,
        "IsAnimatedPngEnabled": false,
        "IsAnimatedWebpEnabled": false
    } } }));
    assert_eq!(plan.settings.image_standard(), off);
    for path in animation {
        assert!(plan.settings.values.contains_key(path), "{path}");
        assert_eq!(reported(&plan, path), None, "{path}");
    }
    let plan = imported(&json!({ "Image": { "Standard": { "IsAnimatedPngEnabled": false } } }));
    assert_eq!(
        plan.settings.image_standard(),
        ImageStandardSettings {
            is_animated_png_enabled: false,
            ..on
        }
    );
    assert_eq!(imported(&json!({})).settings.image_standard(), on);
}

#[test]
fn image_svg_is_enabled_round_trips_and_imports_from_neeview() {
    use lt_settings::native::ImageSvgSettings;

    let schema = Schema::neeview_46_3();
    let flag = &schema.config["Image.Svg.IsEnabled"];
    assert_eq!(flag.value.default, serde_json::Value::Bool(true));
    assert!(flag.obsolete.is_none());

    let on = ImageSvgSettings::default();
    assert!(on.is_enabled);
    assert_eq!(NativeSettings::default().image_svg, on);
    let off = ImageSvgSettings { is_enabled: false };

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    std::fs::write(
        &path,
        "schema_version = 1\n[Image.Svg]\n\
         default_source = 'neeview-46.3-image-svg-config'\n\
         IsEnabled = false\n",
    )
    .unwrap();
    let LoadOutcome::Primary(loaded) = SettingsFile::new(&path).load().unwrap() else {
        panic!("Image.Svg.IsEnabled must load");
    };
    assert_eq!(loaded.image_svg, off);
    let svg = saved(&loaded)["Image"]["Svg"].clone();
    assert_eq!(svg["IsEnabled"].as_bool(), Some(false));
    let svg_default = saved(&NativeSettings::default())["Image"]["Svg"].clone();
    assert_eq!(
        svg_default.as_table().unwrap().keys().collect::<Vec<_>>(),
        ["default_source"]
    );

    let plan = imported(&json!({ "Image": { "Svg": { "IsEnabled": false } } }));
    assert_eq!(plan.settings.image_svg(), off);
    assert!(plan.settings.values.contains_key("Image.Svg.IsEnabled"));
    assert_eq!(reported(&plan, "Image.Svg.IsEnabled"), None);
    assert_eq!(imported(&json!({})).settings.image_svg(), on);
}
