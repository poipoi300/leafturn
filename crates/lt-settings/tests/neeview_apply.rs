//! End-to-end transactional profile apply, rollback, idempotency, and source
//! immutability tests for the NeeView 46.3 importer.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lt_catalog::store::{BookResolution, Catalog};
use lt_command::{InputScheme, PageReadOrder, Preset};
use lt_core::book_setting::{
    AutoRotate, BookSettingPolicy, PageMode, PageSelectMode, PageSortMode, ReadOrder, SelectMode,
};
use lt_core::notice::ShowMessageStyle;
use lt_core::pan_zoom::{HorizontalOrigin, MovementConstraint, PageMoveType, VerticalOrigin};
use lt_core::reading::PageEndAction;
use lt_core::slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction};
use lt_core::view_transform::{AutoRotatePolicy, TransformCenter};
use lt_input::Overrides;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use lt_settings::keymap::KeymapFile;
use lt_settings::native::{NativeSettings, SettingsFile};
use lt_settings::neeview::apply::{
    CommitStep, IMPORT_STATE_FILE, PersistedImportState, ProfileApplyError, ProfileTarget,
    apply_settings_to_native, apply_to_profile, apply_to_profile_with_fault,
};
use lt_settings::neeview::paths::{PathMap, PathStyle};
use lt_settings::neeview::report::DeclineCategory;
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::Profile;
use lt_settings::neeview::{dry_run, settings::StagedSettings};
use lt_theme::{BackgroundMode, ThemeType};
use sha2::{Digest, Sha256};

/// Realistic redacted NeeView 46.3 backup entries exercising every supported
/// table, all 5 `BookSettingPolicy` modes, all 3 schema-generated drag
/// parameters, Windows drive + UNC paths, search histories, and declined
/// Windows-only/Susie/WIC/cache/binary artifacts.
fn realistic_redacted_entries() -> Vec<(String, Vec<u8>)> {
    vec![
        (
            "UserSetting.json".to_owned(),
            br#"{
  "Format": "NeeView/46.3.0",
  "Config": {
    "Book": {
      "PageEndAction": "NextBook"
    },
    "BookSetting": {
      "PageMode": "WidePage",
      "BookReadOrder": "LeftToRight",
      "IsSupportedDividePage": true,
      "IsSupportedSingleFirstPage": true,
      "IsSupportedSingleLastPage": false,
      "IsSupportedWidePage": true,
      "IsRecursiveFolder": true,
      "SortMode": "Entry",
      "AutoRotate": "Left",
      "BaseScale": 1.25,
      "EffectProfileId": 3
    },
    "BookSettingDefault": {
      "PageMode": "SinglePage",
      "BookReadOrder": "RightToLeft",
      "IsSupportedSingleFirstPage": true,
      "SortMode": "FileName",
      "AutoRotate": "Right",
      "BaseScale": 1.0
    },
    "BookSettingPolicy": {
      "Page": "RestoreOrDefaultReset",
      "PageMode": "RestoreOrContinue",
      "BookReadOrder": "Continue",
      "IsSupportedDividePage": "Default",
      "IsSupportedSingleFirstPage": "RestoreOrDefault",
      "IsSupportedSingleLastPage": "RestoreOrDefaultReset",
      "SortMode": "Continue",
      "BaseScale": "RestoreOrContinue"
    },
    "View": {
      "RotateCenter": "Cursor",
      "FlipCenter": "Target",
      "ScaleCenter": "Auto",
      "IsKeepAngle": true,
      "IsKeepAngleBooks": true,
      "IsKeepFlip": true,
      "IsKeepFlipBooks": false,
      "AngleFrequency": 15.0,
      "AllowFileContentAutoRotate": false,
      "IsRotateStretchEnabled": true,
      "AutoRotatePolicy": "ToLandscape",
      "IsKeepScale": true,
      "IsKeepScaleBooks": true,
      "IsKeepPageTransform": true,
      "ViewHorizontalOrigin": "CenterOrRight",
      "ViewVerticalOrigin": "CenterOrTop",
      "ViewOriginCenterRatio": 0.65,
      "MovementConstraint": "Snap",
      "ScrollDuration": 0.35,
      "PageMoveType": "Fade",
      "PageMoveDuration": 0.2
    },
    "Theme": {
      "ThemeType": "Light"
    },
    "Background": {
      "BackgroundType": "Black"
    },
    "Performance": {
      "IsLoadingPageVisible": false
    },
    "Notice": {
      "NowLoadingShowMessageStyle": "Tiny"
    },
    "History": {
      "IsSaveHistory": true
    },
    "FilmStrip": {
      "ImageWidth": 128.0
    },
    "Slider": {
      "IsEnabled": true,
      "Thickness": 32.0,
      "SliderIndexLayout": "Left",
      "SliderDirection": "LeftToRight",
      "IsSyncPageMode": true,
      "MouseWheelAction": "CommandDependent",
      "IsSliderLinkedFilmStrip": false
    },
    "Command": {
      "PresetInputScheme": "TypeB",
      "PresetPageReadOrder": "LeftToRight"
    },
    "Susie": {
      "IsEnabled": true,
      "SusiePluginPath": "C:\\Users\\redacted\\Susie"
    },
    "Image": {
      "Standard": {
        "UseWicInformation": true
      }
    },
    "Archive": {
      "SevenZip": {
        "X64DllPath": "C:\\Program Files\\7-Zip\\7z.dll"
      }
    },
    "System": {
      "IsTaskTrayEnabled": true
    },
    "Fonts": {
      "IsClearTypeEnabled": false
    },
    "Window": {
      "IsRestoreAeroSnapPlacement": false
    },
    "Thumbnail": {
      "ThumbnailCacheFilePath": "C:\\Users\\redacted\\AppData\\Local\\NeeView\\Cache.db"
    }
  },
  "Commands": {
    "NextPage": {
      "ShortCutKey": "Right,Space"
    },
    "ToggleFullScreen": {
      "ShortCutKey": "F11,Alt+Enter"
    },
    "ViewRotateRight": {
      "ShortCutKey": "Shift+R"
    },
    "Script_QuickTag": {
      "ShortCutKey": "Ctrl+Alt+T"
    }
  },
  "DragActions": {
    "Move": { "MouseButton": "LeftButton", "Parameter": { "$type": "Move", "IsInertiaEnabled": true } },
    "Scale": { "MouseButton": "RightButton", "Parameter": { "$type": "Sensitive", "Sensitivity": 1.4 } },
    "MoveScale": { "MouseButton": "MiddleButton", "Parameter": { "$type": "MoveScale", "Sensitivity": 0.85, "IsInertiaEnabled": false } }
  },
  "ContextMenu": {
    "Children": [
      { "Label": "Next", "CommandName": "NextPage" }
    ]
  },
  "SusiePlugins": {
    "ifjpeg.spi": { "IsEnabled": true }
  }
}"#
            .to_vec(),
        ),
        (
            "History.json".to_owned(),
            br#"{
  "Format": "NeeView.History/46.3.0",
  "Items": [
    {
      "Path": "D:\\Manga\\Series A\\Vol 01.zip",
      "LastAccessTime": "2026-08-14T22:31:07.0000000+09:00",
      "Page": "012.jpg",
      "Props": "WidePage IsWide Sort=Entry"
    },
    {
      "Path": "\\\\NAS\\Comics\\Series B\\Vol 02.cbz",
      "LastAccessTime": "2026-08-13T08:02:55.0000000+09:00",
      "Page": "ch1\\004.jpg",
      "Props": "WidePage LeftToRight IsSingleFirst IsWide Sort=Random Seed=42"
    },
    {
      "Path": "E:\\Unmapped\\Vol 03.zip",
      "LastAccessTime": "2026-08-10T10:00:00.0000000+09:00",
      "Page": "001.jpg",
      "Props": "IsWide"
    }
  ],
  "BookshelfSearchHistory": ["series a", "vol"],
  "BookmarkSearchHistory": ["favorite"]
}"#
            .to_vec(),
        ),
        (
            "Bookmark.json".to_owned(),
            br#"{
  "Format": "NeeView.Bookmark/46.3.0",
  "Nodes": {
    "Name": "Root",
    "Children": [
      {
        "Name": "Reading",
        "EntryTime": "2026-08-01T12:00:00.0000000+09:00",
        "Children": [
          {
            "Path": "D:\\Manga\\Series A\\Vol 01.zip",
            "Name": "Vol 01",
            "EntryTime": "2026-08-14T22:31:07.0000000+09:00"
          },
          {
            "Path": "\\\\NAS\\Comics\\Series B\\Vol 02.cbz",
            "Name": "Vol 02",
            "EntryTime": "2026-08-13T08:02:55.0000000+09:00"
          }
        ]
      }
    ]
  }
}"#
            .to_vec(),
        ),
        (
            "Foldres.json".to_owned(),
            br#"{
  "Format": "NeeView.Folders/46.3.0",
  "Folders": [
    {
      "Place": "D:\\Manga\\Series A",
      "Parameter": { "FolderOrder": "TimeStamp", "IsFolderRecursive": true }
    }
  ]
}"#
            .to_vec(),
        ),
        (
            "QuicAccess.json".to_owned(),
            br#"{
  "Format": "NeeView.QuickAccess/46.3.0",
  "Items": [
    { "Path": "D:\\Manga\\Series A", "Name": "Series A" }
  ]
}"#
            .to_vec(),
        ),
        (
            r"Playlists\Favorites.nvpls".to_owned(),
            br#"{
  "Format": "NeeView.Playlist/2.0.1",
  "Items": [
    { "Path": "D:\\Manga\\Series A\\Vol 01.zip\\012.jpg", "Name": "Cover Spread" },
    { "Path": "\\\\NAS\\Comics\\Series B\\Vol 02.cbz\\ch1\\004.jpg", "Name": "Panel 4" }
  ]
}"#
            .to_vec(),
        ),
        (
            r"Themes\Midnight.json".to_owned(),
            br#"{ "Format": "NeeView.Theme/1.0.0" }"#.to_vec(),
        ),
        (
            r"Scripts\QuickTag.nvjs".to_owned(),
            b"// @shortcutkey Ctrl+Alt+T\n// @args fav\nnv.ShowMessage('ok');\n".to_vec(),
        ),
        ("Cache.db".to_owned(), b"SQLITE_THUMBNAIL_CACHE_DO_NOT_READ".to_vec()),
        (
            r"Plugins\ifjpeg.spi".to_owned(),
            b"MZ_SUSIE_PLUGIN_BINARY_DO_NOT_READ".to_vec(),
        ),
    ]
}

fn write_backup_zip(path: &Path, entries: &[(String, Vec<u8>)]) {
    let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        let mut spec = MemberSpec::stored(name.as_bytes());
        spec.storage = Storage::Deflated;
        builder.add(spec, bytes).unwrap();
    }
    let bytes = builder.finish(&[], Zip64::Auto).unwrap().into_inner();
    fs::write(path, bytes).unwrap();
}

fn write_profile_dir(root: &Path, entries: &[(String, Vec<u8>)]) {
    for (name, bytes) in entries {
        let rel = name.replace('\\', "/");
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, bytes).unwrap();
    }
}

fn tree_snapshot(root: &Path) -> BTreeMap<PathBuf, ([u8; 32], SystemTime)> {
    let mut result = BTreeMap::new();
    fn visit(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, ([u8; 32], SystemTime)>) {
        if !dir.exists() {
            return;
        }
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                visit(base, &path, out);
            } else {
                let bytes = fs::read(&path).unwrap();
                let hash: [u8; 32] = Sha256::digest(&bytes).into();
                let mtime = fs::metadata(&path).unwrap().modified().unwrap();
                out.insert(
                    path.strip_prefix(base).unwrap().to_path_buf(),
                    (hash, mtime),
                );
            }
        }
    }
    visit(root, root, &mut result);
    result
}

fn mapped_rules() -> PathMap {
    let mut map = PathMap::new(PathStyle::Posix);
    map.add_rule(r"D:\Manga=/mnt/manga").unwrap();
    map.add_rule(r"\\NAS\Comics=/mnt/comics").unwrap();
    map
}

#[test]
fn full_redacted_nvzip_and_dir_apply_cleanly_and_are_idempotent_and_source_immutable() {
    let workspace = tempfile::tempdir().unwrap();
    let entries = realistic_redacted_entries();

    let source_dir = workspace.path().join("source-dir");
    write_profile_dir(&source_dir, &entries);
    let source_zip = workspace.path().join("backup.nvzip");
    write_backup_zip(&source_zip, &entries);

    let dir_before = tree_snapshot(&source_dir);
    let zip_before_hash: [u8; 32] = Sha256::digest(fs::read(&source_zip).unwrap()).into();
    let zip_before_mtime = fs::metadata(&source_zip).unwrap().modified().unwrap();

    let from_dir = Profile::open(&source_dir).unwrap();
    let from_zip = Profile::open(&source_zip).unwrap();
    assert_eq!(from_dir, from_zip);
    assert_eq!(
        from_zip.skipped_artifacts(),
        &std::collections::BTreeSet::from(
            ["Cache.db".to_owned(), "Plugins/ifjpeg.spi".to_owned(),]
        )
    );

    let map = mapped_rules();
    let plan_zip = dry_run(&from_zip, Schema::neeview_46_3(), &map, None).unwrap();
    let plan_dir = dry_run(&from_dir, Schema::neeview_46_3(), &map, None).unwrap();
    assert_eq!(plan_zip, plan_dir);

    // Every recognized artifact is either staged or explicitly declined (zero unmapped).
    assert!(plan_zip.report.unmapped.is_empty());
    assert_eq!(plan_zip.report.unresolved_roots.get(r"E:\"), Some(&1));
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|d| d.category == DeclineCategory::Susie)
    );
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|d| d.category == DeclineCategory::Wic)
    );
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|d| d.category == DeclineCategory::WindowsOnly)
    );
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|d| d.category == DeclineCategory::CacheOrBinary)
    );
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|d| d.category == DeclineCategory::UnsupportedFeature)
    );

    // First transactional apply into separate XDG-like config and data dirs.
    let config_dir = workspace.path().join("profile-config");
    let data_dir = workspace.path().join("profile-data");
    let target = ProfileTarget::new(&config_dir, &data_dir);

    let first = apply_to_profile(&plan_zip, &target).unwrap();
    assert!(!first.is_noop());
    assert!(first.settings_written);
    assert!(first.keymap_written);
    assert!(first.catalog_written);
    assert!(first.import_state_written);
    assert_eq!(first.books_written, 3);
    assert_eq!(first.history_written, 3);
    assert_eq!(first.bookmarks_written, 2);
    assert_eq!(first.search_histories_added, 3);
    assert!(first.to_string().contains("Apply result: committed"));

    // Verify native settings.toml round-trips every mapped field and all 5 BookSettingPolicy modes.
    let loaded_settings = SettingsFile::new(target.settings_path()).load().unwrap();
    let settings = loaded_settings.settings();
    assert_eq!(settings.page_end_action, PageEndAction::NextBook);
    assert_eq!(settings.current_book.page_mode, PageMode::WidePage);
    assert_eq!(settings.current_book.read_order, ReadOrder::LeftToRight);
    assert!(settings.current_book.divide_page);
    assert_eq!(settings.current_book.sort_mode, PageSortMode::Entry);
    assert_eq!(settings.current_book.auto_rotate, AutoRotate::Left);
    assert_eq!(settings.current_book.base_scale, 1.25);
    assert_eq!(settings.current_book.effect_profile_id, 3);
    assert_eq!(settings.default_book.auto_rotate, AutoRotate::Right);
    assert_eq!(
        settings.book_policy,
        BookSettingPolicy {
            page: PageSelectMode::RestoreOrDefaultReset,
            page_mode: SelectMode::RestoreOrContinue,
            read_order: SelectMode::Continue,
            divide_page: SelectMode::Default,
            single_first_page: SelectMode::RestoreOrDefault,
            single_last_page: SelectMode::RestoreOrDefaultReset,
            sort_mode: SelectMode::Continue,
            base_scale: SelectMode::RestoreOrContinue,
            ..BookSettingPolicy::default()
        }
    );
    assert_eq!(
        settings.view_transforms.rotate_center,
        TransformCenter::Cursor
    );
    assert_eq!(
        settings.view_transforms.flip_center,
        TransformCenter::Target
    );
    assert_eq!(settings.view_transforms.scale_center, TransformCenter::Auto);
    assert_eq!(
        settings.view_transforms.auto_rotate_policy,
        AutoRotatePolicy::ToLandscape
    );
    assert_eq!(
        settings.view_transforms.view_horizontal_origin,
        HorizontalOrigin::CenterOrRight
    );
    assert_eq!(
        settings.view_transforms.view_vertical_origin,
        VerticalOrigin::CenterOrTop
    );
    assert_eq!(settings.view_transforms.movement, MovementConstraint::Snap);
    assert_eq!(settings.view_transforms.page_move_type, PageMoveType::Fade);
    assert_eq!(settings.theme, ThemeType::Light);
    assert_eq!(settings.background, BackgroundMode::Black);
    assert!(!settings.loading_page_visible);
    assert_eq!(settings.loading_style, ShowMessageStyle::Tiny);
    assert_eq!(settings.film_strip.image_width, 128.0);
    assert_eq!(settings.slider.thickness, 32.0);
    assert_eq!(settings.slider.index_layout, SliderIndexLayout::Left);
    assert_eq!(settings.slider.direction, SliderDirection::LeftToRight);
    assert_eq!(
        settings.slider.mouse_wheel_action,
        SliderMouseWheelAction::CommandDependent
    );

    // Verify native keymap.toml preset and mapped shortcuts.
    let loaded_keymap = KeymapFile::new(target.keymap_path()).load().unwrap();
    assert_eq!(
        loaded_keymap.overrides().base,
        Preset {
            scheme: InputScheme::TypeB,
            order: PageReadOrder::LeftToRight,
        }
    );
    assert!(first.keymap.slots_mapped >= 2);

    // Verify SQLite catalog contains drive-mapped, UNC-mapped, and unresolved books + bookmarks.
    let catalog = Catalog::open(&target.library_path()).unwrap();
    assert_eq!(catalog.history().unwrap().len(), 3);
    assert_eq!(catalog.bookmarks().unwrap().len(), 2);
    let manga_id = catalog
        .find_neeview(r"D:\Manga\Series A\Vol 01.zip")
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog.book(manga_id).unwrap().unwrap().resolution,
        BookResolution::Mapped {
            path: PathBuf::from("/mnt/manga/Series A/Vol 01.zip"),
            confirmed: false,
        }
    );
    let unc_id = catalog
        .find_neeview(r"\\NAS\Comics\Series B\Vol 02.cbz")
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog.book(unc_id).unwrap().unwrap().resolution,
        BookResolution::Mapped {
            path: PathBuf::from("/mnt/comics/Series B/Vol 02.cbz"),
            confirmed: false,
        }
    );
    let unresolved_id = catalog
        .find_neeview(r"E:\Unmapped\Vol 03.zip")
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog.book(unresolved_id).unwrap().unwrap().resolution,
        BookResolution::Unresolved
    );
    drop(catalog);

    // Verify import state persisted playlists, search histories, themes, scripts, and source fingerprint.
    let state: PersistedImportState =
        serde_json::from_slice(&fs::read(target.import_state_path()).unwrap()).unwrap();
    assert!(state.sources.contains(&plan_zip.fingerprint.0));
    assert_eq!(
        state.search_histories["BookshelfSearchHistory"],
        vec!["series a", "vol"]
    );
    assert_eq!(state.playlists["Favorites.nvpls"].len(), 2);
    assert_eq!(
        state.playlists["Favorites.nvpls"][1].mapped_path.as_deref(),
        Some("/mnt/comics/Series B/Vol 02.cbz/ch1/004.jpg")
    );
    assert!(state.themes.contains("Midnight.json"));
    assert!(state.scripts.contains("QuickTag"));

    // Snapshot target profile bytes + mtimes before second apply.
    let config_after_first = tree_snapshot(&config_dir);
    let data_after_first = tree_snapshot(&data_dir);

    // Second apply of same source + path map MUST be a strict idempotent no-op.
    let second = apply_to_profile(&plan_zip, &target).unwrap();
    assert!(second.is_noop());
    assert!(second.to_string().contains("Apply result: no-op"));
    assert_eq!(tree_snapshot(&config_dir), config_after_first);
    assert_eq!(tree_snapshot(&data_dir), data_after_first);

    // Re-applying with a newly mapped E:\ root resolves only the previously unresolved book.
    let mut expanded_map = mapped_rules();
    expanded_map.add_rule(r"E:\=/mnt/e").unwrap();
    let plan_expanded = dry_run(&from_zip, Schema::neeview_46_3(), &expanded_map, None).unwrap();
    let third = apply_to_profile(&plan_expanded, &target).unwrap();
    assert!(!third.is_noop());
    assert!(!third.settings_written);
    assert!(!third.keymap_written);
    assert!(third.catalog_written);
    let catalog = Catalog::open(&target.library_path()).unwrap();
    let resolved = catalog.book(unresolved_id).unwrap().unwrap();
    assert_eq!(
        resolved.resolution,
        BookResolution::Mapped {
            path: PathBuf::from("/mnt/e/Unmapped/Vol 03.zip"),
            confirmed: false,
        }
    );
    drop(catalog);
    // And a fourth run with the expanded map is once again a clean no-op.
    assert!(apply_to_profile(&plan_expanded, &target).unwrap().is_noop());

    // Source directory and backup .nvzip MUST be completely untouched.
    assert_eq!(tree_snapshot(&source_dir), dir_before);
    let zip_after_hash: [u8; 32] = Sha256::digest(fs::read(&source_zip).unwrap()).into();
    let zip_after_mtime = fs::metadata(&source_zip).unwrap().modified().unwrap();
    assert_eq!(zip_after_hash, zip_before_hash);
    assert_eq!(zip_after_mtime, zip_before_mtime);
}

#[test]
fn commit_failure_at_any_step_rolls_back_fresh_and_existing_profiles_completely() {
    let entries = realistic_redacted_entries();
    let source = Profile::from_files(entries);
    let plan = dry_run(&source, Schema::neeview_46_3(), &mapped_rules(), None).unwrap();

    for failing_step in [
        CommitStep::Settings,
        CommitStep::Keymap,
        CommitStep::Catalog,
        CommitStep::ImportState,
    ] {
        // 1) Fresh empty profile: rollback removes every newly created file.
        let fresh_dir = tempfile::tempdir().unwrap();
        let fresh_target = ProfileTarget::single(fresh_dir.path());
        let err = apply_to_profile_with_fault(&plan, &fresh_target, |step| {
            if step == failing_step {
                Err(io::Error::other(format!("injected fault at {step}")))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(
            matches!(
                err,
                ProfileApplyError::CommitFailed {
                    step,
                    rolled_back: true,
                    ..
                } if step == failing_step
            ),
            "unexpected error for {failing_step}: {err}"
        );
        assert!(!fresh_target.settings_path().exists(), "{failing_step}");
        assert!(!fresh_target.keymap_path().exists(), "{failing_step}");
        assert!(!fresh_target.library_path().exists(), "{failing_step}");
        assert!(!fresh_target.import_state_path().exists(), "{failing_step}");

        // 2) Pre-existing profile: rollback restores every file byte-for-byte.
        let existing_dir = tempfile::tempdir().unwrap();
        let existing_target = ProfileTarget::single(existing_dir.path());
        let mut prior_settings = NativeSettings {
            theme: ThemeType::Dark,
            ..NativeSettings::default()
        };
        prior_settings.film_strip.image_width = 72.0;
        SettingsFile::new(existing_target.settings_path())
            .save(&prior_settings)
            .unwrap();
        KeymapFile::new(existing_target.keymap_path())
            .save(&Overrides::new(Preset::default()))
            .unwrap();
        {
            let mut cat = Catalog::open(&existing_target.library_path()).unwrap();
            cat.write(|w| {
                w.neeview_book(r"C:\Existing\KeepMe.zip", None)?;
                Ok(())
            })
            .unwrap();
        }
        fs::write(
            existing_target.import_state_path(),
            serde_json::to_string_pretty(&PersistedImportState::default()).unwrap(),
        )
        .unwrap();

        let prior_bytes: BTreeMap<PathBuf, Vec<u8>> = [
            existing_target.settings_path(),
            existing_target.keymap_path(),
            existing_target.library_path(),
            existing_target.import_state_path(),
        ]
        .into_iter()
        .map(|p| (p.clone(), fs::read(&p).unwrap()))
        .collect();

        let err = apply_to_profile_with_fault(&plan, &existing_target, |step| {
            if step == failing_step {
                Err(io::Error::other(format!("injected fault at {step}")))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(matches!(
            err,
            ProfileApplyError::CommitFailed {
                step,
                rolled_back: true,
                ..
            } if step == failing_step
        ));

        for (path, expected_bytes) in &prior_bytes {
            assert_eq!(
                &fs::read(path).unwrap(),
                expected_bytes,
                "{} was not restored after rollback at {failing_step}",
                path.display()
            );
        }
    }
}

#[test]
fn corrupt_existing_profile_files_are_refused_without_touching_anything() {
    let entries = realistic_redacted_entries();
    let plan = dry_run(
        &Profile::from_files(entries),
        Schema::neeview_46_3(),
        &mapped_rules(),
        None,
    )
    .unwrap();

    // Corrupt settings.toml
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    fs::write(target.settings_path(), "schema_version = 999").unwrap();
    assert!(matches!(
        apply_to_profile(&plan, &target).unwrap_err(),
        ProfileApplyError::SettingsLoad(_)
    ));
    assert!(!target.library_path().exists());

    // Corrupt keymap.toml
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    fs::write(target.keymap_path(), "schema_version = 999").unwrap();
    assert!(matches!(
        apply_to_profile(&plan, &target).unwrap_err(),
        ProfileApplyError::KeymapLoad(_)
    ));
    assert!(!target.settings_path().exists());

    // Corrupt neeview-import-state.json
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    fs::write(target.import_state_path(), "{not json").unwrap();
    assert!(matches!(
        apply_to_profile(&plan, &target).unwrap_err(),
        ProfileApplyError::ImportStateLoad(_)
    ));
    assert!(!target.settings_path().exists());

    // Unsupported import state schema_version
    fs::write(
        target.import_state_path(),
        r#"{ "schema_version": 99, "sources": [], "search_histories": {}, "themes": [], "scripts": [], "playlists": {}, "bookmark_folders": {}, "quick_access": {}, "folder_states": {} }"#,
    )
    .unwrap();
    assert!(matches!(
        apply_to_profile(&plan, &target).unwrap_err(),
        ProfileApplyError::ImportStateLoad(_)
    ));
    assert_eq!(IMPORT_STATE_FILE, "neeview-import-state.json");
}

#[test]
fn unsupported_custom_theme_and_checkered_background_are_explicitly_declined() {
    let mut staged = StagedSettings::default();
    staged
        .values
        .insert("Theme.ThemeType".into(), serde_json::json!("Custom.Paper"));
    staged.values.insert(
        "Background.BackgroundType".into(),
        serde_json::json!("CheckDark"),
    );
    let (native, declined) = apply_settings_to_native(&staged, true, &NativeSettings::default());
    assert_eq!(native.theme, ThemeType::Dark);
    assert_eq!(native.background, BackgroundMode::Themed);
    assert_eq!(declined.len(), 2);
    assert_eq!(declined[0].category, DeclineCategory::UnsupportedFeature);
    assert_eq!(declined[1].category, DeclineCategory::UnsupportedFeature);

    // When `whole` is false, existing settings stay completely untouched.
    let existing = NativeSettings {
        theme: ThemeType::Light,
        ..NativeSettings::default()
    };
    let (unchanged, declined) = apply_settings_to_native(&staged, false, &existing);
    assert_eq!(unchanged, existing);
    assert!(declined.is_empty());
}
