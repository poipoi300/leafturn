//! End-to-end transactional profile apply, rollback, idempotency, and source
//! immutability tests for the NeeView 46.3 importer.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lt_catalog::library::Timestamp;
use lt_catalog::store::{
    BookResolution, BookmarkNodeKind, Catalog, LocationState, SavedOccurrence,
};
use lt_command::{CommandId, InputScheme, PageReadOrder, Preset};
use lt_core::book_setting::{
    AutoRotate, BookSettingPolicy, PageMode, PageSelectMode, PageSortMode, ReadOrder, SelectMode,
};
use lt_core::locator::{
    FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector, RootLocator,
};
use lt_core::notice::ShowMessageStyle;
use lt_core::pan_zoom::{HorizontalOrigin, MovementConstraint, PageMoveType, VerticalOrigin};
use lt_core::reading::PageEndAction;
use lt_core::slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction};
use lt_core::spread::Half;
use lt_core::view_transform::{AutoRotatePolicy, TransformCenter};
use lt_input::{Keymap, Overrides, Slot};
use lt_layout::{LayoutStore, Preset as WorkspacePreset};
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use lt_settings::keymap::KeymapFile;
use lt_settings::native::{NativeSettings, SettingsFile};
use lt_settings::neeview::apply::{
    CommitStep, IMPORT_STATE_FILE, PersistedImportState, ProfileApplyError, ProfileTarget,
    apply_keymap_to_overrides, apply_settings_to_native, apply_to_profile,
    apply_to_profile_with_fault,
};
use lt_settings::neeview::paths::{PathMap, PathStyle};
use lt_settings::neeview::report::DeclineCategory;
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::Profile;
use lt_settings::neeview::{dry_run, settings::StagedSettings};
use lt_theme::{BackgroundMode, BrushType, ThemeType};
use sha2::{Digest, Sha256};

/// Realistic redacted NeeView 46.3 backup entries exercising every supported
/// table, all 5 `BookSettingPolicy` modes, all 3 schema-generated drag
/// parameters, Windows drive + UNC paths, search histories, and declined
/// Windows-only/Susie/WIC/cache/binary artifacts.
fn realistic_redacted_entries() -> Vec<(String, Vec<u8>)> {
    vec![
        (
            "UserSetting.json".to_owned(),
            br##"{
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
      "BackgroundType": "Custom",
      "CustomBackground": {
        "Type": "ImageUniform",
        "Color": "#FF183048",
        "ImageFileName": "D:\\Manga\\Backdrops\\paper.png"
      }
    },
    "EffectProfiles": {
      "IdCounter": 3,
      "Profiles": [
        {},
        {
          "Id": 3,
          "Name": "Evening",
          "ImageTrim": { "IsEnabled": true },
          "ImageEffect": {
            "IsEnabled": true,
            "Layers": [
              { "Effect": { "$type": "Swirl", "Center": "0.25,0.5", "TwistAmount": 10.0 } }
            ]
          }
        }
      ]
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
    "ScaleSlider": { "MouseButton": "RightButton", "Parameter": { "$type": "Sensitive", "Sensitivity": 1.4 } },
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
}"##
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

fn native_mount(name: &str, relative: &str) -> PathBuf {
    let mounts = if cfg!(windows) {
        r"X:\Leafturn-fixture"
    } else {
        "/mnt"
    };
    relative
        .split('/')
        .filter(|segment| !segment.is_empty())
        .fold(PathBuf::from(mounts).join(name), |path, segment| {
            path.join(segment)
        })
}

fn mapped_rules() -> PathMap {
    let mut map = PathMap::new(PathStyle::native());
    map.add(r"D:\Manga", native_mount("manga", "").to_str().unwrap())
        .unwrap();
    map.add(
        r"\\NAS\Comics",
        native_mount("comics", "").to_str().unwrap(),
    )
    .unwrap();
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

    let layouts = LayoutStore::new(config_dir.join("layouts"));
    assert!(target.needs_first_run_import());
    assert_eq!(layouts.active().value, WorkspacePreset::Reader);

    let first = apply_to_profile(&plan_zip, &target).unwrap();
    assert!(!first.is_noop());
    assert!(first.settings_written);
    assert!(first.keymap_written);
    assert!(first.workspace_written);
    assert_eq!(layouts.active().value, WorkspacePreset::NeeViewClassic);
    assert!(layouts.active().origin.is_saved());
    assert!(!target.needs_first_run_import());
    assert!(first.catalog_written);
    assert!(first.import_state_written);
    assert_eq!(first.books_written, 3);
    assert_eq!(first.history_written, 3);
    assert_eq!(first.bookmarks_written, 2);
    assert_eq!(first.search_histories_added, 3);
    let summary = first.to_string();
    assert!(summary.contains("Apply result: committed"));
    assert!(summary.contains("layouts/workspace.toml written: true"));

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
    assert_eq!(settings.background, BackgroundMode::Custom);
    assert_eq!(settings.canvas.custom.brush, BrushType::ImageUniform);
    assert_eq!(settings.canvas.custom.color, [0x18, 0x30, 0x48, 0xff]);
    assert_eq!(
        settings.canvas.custom.image,
        Some(native_mount("manga", "Backdrops/paper.png"))
    );
    let evening = settings.effect_profiles.get(3).unwrap();
    assert_eq!(evening.name, "Evening");
    assert!(evening.effects.enabled);
    assert_eq!(
        evening.effects.layers[0].kind(),
        Some(lt_core::effect::EffectType::Swirl)
    );
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|item| item.at.ends_with(".ImageTrim"))
    );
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
            path: native_mount("manga", "Series A/Vol 01.zip"),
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
            path: native_mount("comics", "Series B/Vol 02.cbz"),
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
    let favorites = catalog.find_playlist("Favorites.nvpls").unwrap().unwrap();
    let entries = catalog.playlist_entries(favorites).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[1].place.state,
        LocationState::MappedHint(native_mount("comics", "Series B/Vol 02.cbz/ch1/004.jpg"))
    );
    assert!(
        catalog
            .bookmark_children(None)
            .unwrap()
            .iter()
            .any(|node| { matches!(node.kind, BookmarkNodeKind::Folder { .. }) })
    );
    assert!(!catalog.quick_access_children(None).unwrap().is_empty());
    assert!(!catalog.folder_configs().unwrap().is_empty());
    drop(catalog);

    // Only import metadata and search histories live outside the catalog.
    let state: PersistedImportState =
        serde_json::from_slice(&fs::read(target.import_state_path()).unwrap()).unwrap();
    assert!(state.sources.contains(&plan_zip.fingerprint.0));
    assert_eq!(
        state.search_histories["BookshelfSearchHistory"],
        vec!["series a", "vol"]
    );
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|item| item.file == "Themes/Midnight.json")
    );
    assert!(
        plan_zip
            .report
            .declined
            .iter()
            .any(|item| item.file == "Scripts/QuickTag.nvjs")
    );

    // Snapshot target profile bytes + mtimes before second apply.
    let config_after_first = tree_snapshot(&config_dir);
    let data_after_first = tree_snapshot(&data_dir);

    // Second apply of same source + path map MUST be a strict idempotent no-op.
    let second = apply_to_profile(&plan_zip, &target).unwrap();
    assert!(second.is_noop());
    assert!(!second.workspace_written);
    assert!(second.to_string().contains("Apply result: no-op"));
    assert_eq!(tree_snapshot(&config_dir), config_after_first);
    assert_eq!(tree_snapshot(&data_dir), data_after_first);

    // Simulate newer reader activity while holding the live catalog connection.
    let mut catalog = Catalog::open(&target.library_path()).unwrap();
    let mut newer = catalog.book(manga_id).unwrap().unwrap().memory.unwrap();
    newer.setting.page = "chapter/099.jpg".into();
    newer.half = Some(Half::Right);
    newer.occurrence = Some(SavedOccurrence::Exact(PageLocator {
        root: RootLocator {
            path: native_mount("manga", "Series A/Vol 01.zip"),
            stamp: FileStamp {
                id: None,
                links: None,
                size: 512,
                modified: None,
                changed: None,
            },
        },
        occurrence: OccurrenceLocator {
            selector: PageSelector::Member {
                raw_name: b"chapter/099.jpg"[..].into(),
                duplicate: 0,
            },
            evidence: PageEvidence::Member {
                size: Some(128),
                digest: None,
            },
        },
    }));
    let observed = Timestamp(30_000_000_000_000_000);
    catalog
        .write(|writer| {
            writer.set_memory(manga_id, &newer, Some(observed))?;
            writer.set_history(manga_id, Some(observed))
        })
        .unwrap();

    // Re-applying with a newly mapped E:\ root resolves only the previously unresolved book.
    let mut expanded_map = mapped_rules();
    expanded_map
        .add(r"E:\", native_mount("e", "").to_str().unwrap())
        .unwrap();
    let plan_expanded = dry_run(&from_zip, Schema::neeview_46_3(), &expanded_map, None).unwrap();
    let third = apply_to_profile(&plan_expanded, &target).unwrap();
    assert!(!third.is_noop());
    assert!(!third.settings_written);
    assert!(!third.keymap_written);
    assert_eq!(third.keymap, Default::default());
    assert!(third.catalog_written);
    let current = catalog.book(manga_id).unwrap().unwrap();
    assert_eq!(current.memory, Some(newer));
    assert_eq!(current.remembered_at, Some(observed));
    assert_eq!(
        catalog
            .history()
            .unwrap()
            .iter()
            .find(|entry| entry.book == manga_id)
            .unwrap()
            .last_access,
        observed
    );
    let resolved = catalog.book(unresolved_id).unwrap().unwrap();
    assert_eq!(
        resolved.resolution,
        BookResolution::Mapped {
            path: native_mount("e", "Unmapped/Vol 03.zip"),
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
fn importing_preserves_a_selected_workspace_and_a_repeat_leaves_it_unset() {
    let source = Profile::from_files(realistic_redacted_entries());
    let plan = dry_run(&source, Schema::neeview_46_3(), &mapped_rules(), None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    let layouts = LayoutStore::new(target.layouts_dir());
    layouts.set_active(WorkspacePreset::Browser).unwrap();
    let saved = tree_snapshot(layouts.dir());

    let first = apply_to_profile(&plan, &target).unwrap();
    assert!(!first.is_noop());
    assert!(!first.workspace_written);
    assert_eq!(layouts.active().value, WorkspacePreset::Browser);
    assert_eq!(tree_snapshot(layouts.dir()), saved);

    fs::remove_file(target.workspace_path()).unwrap();
    let second = apply_to_profile(&plan, &target).unwrap();
    assert!(second.is_noop());
    assert!(!second.workspace_written);
    assert!(!target.workspace_path().exists());
    assert_eq!(layouts.active().value, WorkspacePreset::Reader);
}

#[test]
fn importing_preserves_a_workspace_created_after_staging() {
    let source = Profile::from_files(realistic_redacted_entries());
    let plan = dry_run(&source, Schema::neeview_46_3(), &mapped_rules(), None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    let layouts = LayoutStore::new(target.layouts_dir());

    let report = apply_to_profile_with_fault(&plan, &target, |step| {
        if step == CommitStep::Workspace {
            layouts.set_active(WorkspacePreset::Browser).unwrap();
        }
        Ok(())
    })
    .unwrap();

    assert!(!report.workspace_written);
    assert_eq!(layouts.active().value, WorkspacePreset::Browser);
    assert!(report.import_state_written);
}

#[test]
fn commit_failure_at_any_step_rolls_back_fresh_and_existing_profiles_completely() {
    let entries = realistic_redacted_entries();
    let source = Profile::from_files(entries);
    let plan = dry_run(&source, Schema::neeview_46_3(), &mapped_rules(), None).unwrap();

    for failing_step in [
        CommitStep::Settings,
        CommitStep::Keymap,
        CommitStep::Workspace,
        CommitStep::ImportState,
        CommitStep::Catalog,
    ] {
        // 1) Fresh empty profile: rollback removes every newly created file.
        let fresh_dir = tempfile::tempdir().unwrap();
        let fresh_target = ProfileTarget::single(fresh_dir.path());
        let err = apply_to_profile_with_fault(&plan, &fresh_target, |step| {
            if matches!(step, CommitStep::ImportState | CommitStep::Catalog) {
                assert_eq!(
                    LayoutStore::new(fresh_target.layouts_dir()).active().value,
                    WorkspacePreset::NeeViewClassic,
                );
            }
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
        assert!(!fresh_target.workspace_path().exists(), "{failing_step}");
        assert!(!fresh_target.library_path().exists(), "{failing_step}");
        assert!(!fresh_target.import_state_path().exists(), "{failing_step}");

        // 2) Pre-existing profile: rollback restores every file byte-for-byte.
        let existing_dir = tempfile::tempdir().unwrap();
        let existing_target = ProfileTarget::single(existing_dir.path());
        let mut prior_settings = NativeSettings {
            theme: ThemeType::Dark,
            ..NativeSettings::default()
        };
        SettingsFile::new(existing_target.settings_path())
            .save(&NativeSettings::default())
            .unwrap();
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
            existing_target.config_dir.join("settings.toml.previous"),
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

        assert!(!existing_target.workspace_path().exists(), "{failing_step}");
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
fn gesture_only_and_null_command_mementos_preserve_native_key_bindings() {
    let profile = Profile::from_files([(
        "UserSetting.json".into(),
        br#"{
        "Format": "NeeView/46.3.0",
        "Commands": {
            "NextPage": { "MouseGesture": "UD" },
            "PrevPage": null
        }
    }"#
        .to_vec(),
    )]);
    let preset = Preset::default();
    let defaults = Keymap::preset(preset).unwrap();
    let next = Slot {
        command: CommandId::NextPage,
        variant: 0,
    };
    let prev = Slot {
        command: CommandId::PreviousPage,
        variant: 0,
    };
    let mut base = Overrides::new(preset);
    base.unbind(prev);
    let plan = dry_run(&profile, Schema::neeview_46_3(), &mapped_rules(), None).unwrap();
    let (overrides, summary) =
        apply_keymap_to_overrides(&plan.keymap, &plan.settings, plan.whole.commands, &base);
    let imported = Keymap::new(preset, &overrides).unwrap();
    assert_eq!(summary.slots_mapped, 0);
    assert_eq!(imported.assignments(next), defaults.assignments(next));
    assert!(imported.assignments(prev).is_empty());
}

#[test]
fn import_preserves_native_preferences_and_maps_supported_settings() {
    let mut staged = StagedSettings::default();
    staged
        .values
        .insert("Theme.ThemeType".into(), serde_json::json!("Custom.Paper"));
    staged.values.insert(
        "Background.BackgroundType".into(),
        serde_json::json!("CheckDark"),
    );
    staged
        .values
        .insert("Loupe.DefaultScale".into(), serde_json::json!(3.5));
    let mut existing = NativeSettings {
        theme: ThemeType::Light,
        ..NativeSettings::default()
    };
    existing.nested_archive.limits.max_depth = 1;
    let (native, declined) = apply_settings_to_native(&staged, true, &existing);
    assert_eq!(native.theme, ThemeType::Dark);
    assert_eq!(native.background, BackgroundMode::CheckDark);
    assert_eq!(native.loupe.default_scale, 3.5);
    assert_eq!(native.nested_archive, existing.nested_archive);
    assert_eq!(declined.len(), 1);
    assert_eq!(declined[0].category, DeclineCategory::UnsupportedFeature);

    // Importing custom values retains the native canvas's other preferences.
    existing.canvas.black = [1, 2, 3, 255];
    existing.canvas.white = [240, 250, 251, 255];
    existing.canvas.auto_intensity = 0.5;
    staged.values.insert(
        "Background.BackgroundType".into(),
        serde_json::json!("Custom"),
    );
    staged.values.insert(
        "Background.CustomBackground.Color".into(),
        serde_json::json!("#FF0A0B0C"),
    );
    staged.values.insert(
        "EffectProfiles".into(),
        serde_json::json!({
            "Profiles": vec![serde_json::json!({}); lt_core::effect::MAX_PROFILES + 1]
        }),
    );
    let (visual, declined) = apply_settings_to_native(&staged, true, &existing);
    assert_eq!(visual.background, BackgroundMode::Custom);
    assert_eq!(visual.canvas.black, existing.canvas.black);
    assert_eq!(visual.canvas.white, existing.canvas.white);
    assert_eq!(visual.canvas.auto_intensity, existing.canvas.auto_intensity);
    assert_eq!(visual.canvas.custom.color, [10, 11, 12, 255]);
    assert_eq!(visual.effect_profiles, existing.effect_profiles);
    assert!(
        declined
            .iter()
            .any(|item| item.at == "Config.EffectProfiles")
    );

    // When `whole` is false, existing settings stay completely untouched.
    let (unchanged, declined) = apply_settings_to_native(&staged, false, &existing);
    assert_eq!(unchanged, existing);
    assert!(declined.is_empty());
}

#[test]
fn visual_import_keeps_gradient_points_tint_alpha_layer_order_and_enabled_state() {
    use lt_core::effect::{Argb, ColorizePoint, ParamValue};

    let mut staged = StagedSettings::default();
    staged.values.insert(
        "EffectProfiles".into(),
        serde_json::json!({
            "IdCounter": 7,
            "Profiles": [
                {},
                {
                    "Id": 7,
                    "Name": "Warm gradient",
                    "ResizeFilter": "Lanczos",
                    "ImageEffect": {
                        "IsEnabled": true,
                        "PreviewSize": 200,
                        "Layers": [
                            {"Effect": {"$type": "Colorize", "Points": ["#FF091826, 2.5", "#FFABCDEF, 0.5"]}},
                            {"IsEnabled": false, "Effect": {"$type": "Monochrome", "Color": "#80F0D0B0"}},
                            {"Effect": null}
                        ]
                    }
                }
            ]
        }),
    );
    let (native, declined) = apply_settings_to_native(&staged, true, &NativeSettings::default());
    let profiles = &native.effect_profiles;
    assert_eq!(profiles.id_counter, 7);
    assert_eq!(profiles.get(0).unwrap().effects.layers.len(), 1);
    let imported = profiles.get(7).unwrap();
    assert_eq!(imported.name, "Warm gradient");
    assert!(imported.effects.enabled);
    let [gradient, tint, empty] = imported.effects.layers.as_slice() else {
        panic!("expected two effects and one empty layer");
    };
    assert!(gradient.enabled);
    assert_eq!(
        gradient.effect.as_ref().unwrap().get("Points"),
        Some(ParamValue::Points(vec![
            ColorizePoint::new(Argb::new(255, 9, 24, 38), 2.5),
            ColorizePoint::new(Argb::new(255, 171, 205, 239), 0.5),
        ]))
    );
    assert!(!tint.enabled);
    assert_eq!(
        tint.effect.as_ref().unwrap().get("Color"),
        Some(ParamValue::Color(Argb::new(128, 240, 208, 176)))
    );
    assert!(empty.enabled && empty.effect.is_none());
    let mut declined_paths: Vec<_> = declined.iter().map(|item| item.at.as_str()).collect();
    declined_paths.sort_unstable();
    assert_eq!(
        declined_paths,
        [
            "Config.EffectProfiles.Profiles[1].ImageEffect.PreviewSize",
            "Config.EffectProfiles.Profiles[1].ResizeFilter",
        ]
    );
}

#[test]
fn visual_import_identifies_invalid_effect_fields_and_preserves_existing_profiles() {
    use lt_core::effect::MAX_POINTS;
    use serde_json::json;

    let mut existing = NativeSettings::default();
    existing.effect_profiles.duplicate(0).unwrap();
    for (profiles, reason) in [
        (json!({"IdCounter": 1.5}), "IdCounter must be an integer"),
        (json!({"Profiles": false}), "Profiles must be an array"),
        (json!({"Profiles": [{"Name": 7}]}), ".Name must be a string"),
        (
            json!({"Profiles": [{"ImageEffect": true}]}),
            ".ImageEffect must be an object",
        ),
        (
            json!({"Profiles": [{"ImageEffect": {"IsEnabled": 1}}]}),
            "IsEnabled must be a boolean",
        ),
        (
            json!({"Profiles": [{"ImageEffect": {"Layers": [{"Effect": true}]}}]}),
            "layer Effect must be an object",
        ),
        (
            json!({"Profiles": [{"ImageEffect": {"Layers": [{"Mask": true}]}}]}),
            "unsupported effect layer field Mask",
        ),
        (
            json!({"Profiles": [{"ImageEffect": {"Layers": [{"Effect": {"$type": "Blur", "Color": "#FFFFFFFF"}}]}}]}),
            "Blur has no native parameter Color",
        ),
        (
            json!({"Profiles": [{"ImageEffect": {"Layers": [{"Effect": {"$type": "Colorize", "Points": vec!["#FFFFFFFF, 1"; MAX_POINTS + 1]}}]}}]}),
            "invalid value for Colorize.Points",
        ),
    ] {
        let mut staged = StagedSettings::default();
        staged.values.insert("EffectProfiles".into(), profiles);
        let (native, declined) = apply_settings_to_native(&staged, true, &existing);
        assert_eq!(native.effect_profiles, existing.effect_profiles, "{reason}");
        let [entry] = declined.as_slice() else {
            panic!("expected one declined effect collection: {declined:?}");
        };
        assert_eq!(entry.at, "Config.EffectProfiles");
        assert_eq!(entry.category, DeclineCategory::UnsupportedFeature);
        assert!(entry.reason.contains(reason), "{}", entry.reason);
    }
}

#[test]
fn repeat_resolves_only_the_pending_custom_background_image() {
    let profile = Profile::from_files([(
        "UserSetting.json".into(),
        br#"{
        "Format":"NeeView/46.3.0","Config":{
            "Theme":{"ThemeType":"Light"},
            "Background":{"BackgroundType":"Custom","CustomBackground":{
                "Type":"ImageUniform","ImageFileName":"D:\\paper.png"
            }}
        }}"#
        .to_vec(),
    )]);
    let schema = Schema::neeview_46_3();
    let mut map = PathMap::new(PathStyle::native());
    let unresolved = dry_run(&profile, schema, &map, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    let file = SettingsFile::new(target.settings_path());
    assert!(
        apply_to_profile(&unresolved, &target)
            .unwrap()
            .settings_written
    );
    assert!(apply_to_profile(&unresolved, &target).unwrap().is_noop());
    let mut edited = file.load().unwrap().settings().clone();
    assert!(edited.canvas.custom.image.is_none());
    edited.theme = ThemeType::Dark;
    edited.canvas.custom.color = [4, 3, 2, 255];
    file.save(&edited).unwrap();

    map.add(r"D:\", dir.path().to_str().unwrap()).unwrap();
    let mapped = dry_run(&profile, schema, &map, None).unwrap();
    assert_eq!(mapped.fingerprint, unresolved.fingerprint);
    let applied = apply_to_profile(&mapped, &target).unwrap();
    assert!(applied.settings_written);
    assert!(!applied.keymap_written);
    edited.canvas.custom.image = Some(dir.path().join("paper.png"));
    assert_eq!(file.load().unwrap().settings(), &edited);
    assert!(apply_to_profile(&mapped, &target).unwrap().is_noop());

    edited.canvas.custom.image = None;
    file.save(&edited).unwrap();
    assert!(apply_to_profile(&mapped, &target).unwrap().is_noop());
    assert_eq!(file.load().unwrap().settings(), &edited);

    let other = ProfileTarget::single(dir.path().join("other"));
    let other_file = SettingsFile::new(other.settings_path());
    assert!(
        apply_to_profile(&unresolved, &other)
            .unwrap()
            .settings_written
    );
    edited.canvas.custom.image = Some(dir.path().join("local.png"));
    other_file.save(&edited).unwrap();
    assert!(!apply_to_profile(&mapped, &other).unwrap().settings_written);
    assert_eq!(other_file.load().unwrap().settings(), &edited);
}

#[test]
fn a_whole_settings_import_defaults_omitted_effect_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    let file = SettingsFile::new(target.settings_path());
    let mut existing = NativeSettings::default();
    existing.effect_profiles.duplicate(0).unwrap();
    file.save(&existing).unwrap();

    let library_only = Profile::from_files([]);
    let map = PathMap::new(PathStyle::native());
    let schema = Schema::neeview_46_3();
    let plan = dry_run(&library_only, schema, &map, None).unwrap();
    assert!(!apply_to_profile(&plan, &target).unwrap().settings_written);
    assert_eq!(file.load().unwrap().settings(), &existing);

    let whole = Profile::from_files([(
        "UserSetting.json".into(),
        br#"{"Format":"NeeView/46.3.0"}"#.to_vec(),
    )]);
    let plan = dry_run(&whole, schema, &map, None).unwrap();
    assert!(apply_to_profile(&plan, &target).unwrap().settings_written);
    assert_eq!(file.load().unwrap().settings(), &NativeSettings::default());
}

#[test]
fn a_whole_settings_import_saves_its_animation_switches() {
    use lt_settings::native::ImageStandardSettings;

    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    let file = SettingsFile::new(target.settings_path());
    // The profile had GIF and WebP playback switched off before the import.
    let existing = NativeSettings {
        image_standard: ImageStandardSettings {
            is_animated_gif_enabled: false,
            is_animated_png_enabled: true,
            is_animated_webp_enabled: false,
        },
        ..NativeSettings::default()
    };
    file.save(&existing).unwrap();

    let profile = Profile::from_files([(
        "UserSetting.json".into(),
        br#"{
        "Format":"NeeView/46.3.0",
        "Config":{"Image":{"Standard":{"IsAnimatedPngEnabled":false}}}
    }"#
        .to_vec(),
    )]);
    let plan = dry_run(
        &profile,
        Schema::neeview_46_3(),
        &PathMap::new(PathStyle::native()),
        None,
    )
    .unwrap();
    assert!(
        !plan
            .report
            .declined
            .iter()
            .any(|item| item.at.starts_with("Config.Image.Standard.IsAnimated")),
        "{:?}",
        plan.report.declined
    );
    assert!(apply_to_profile(&plan, &target).unwrap().settings_written);
    // NeeView's switches replace the profile's: the missing two default on.
    assert_eq!(
        file.load().unwrap().settings().image_standard,
        ImageStandardSettings {
            is_animated_png_enabled: false,
            ..ImageStandardSettings::default()
        }
    );
}

#[test]
fn apply_does_not_repeat_preview_conversion_declines() {
    let profile = Profile::from_files([(
        "UserSetting.json".into(),
        br##"{
        "Format":"NeeView/46.3.0",
        "Config":{"Background":{"CustomBackground":{"Color":"#80FFFFFF"}}},
        "Commands":{"NextPage":{"ShortCutKey":"NotAKey"}}
    }"##
        .to_vec(),
    )]);
    let plan = dry_run(
        &profile,
        Schema::neeview_46_3(),
        &PathMap::new(PathStyle::native()),
        None,
    )
    .unwrap();
    for at in [
        "Config.Background.CustomBackground.Color",
        "Commands.NextPage.ShortCutKey",
    ] {
        assert!(
            plan.report.declined.iter().any(|item| item.at == at),
            "{at}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path());
    let applied = apply_to_profile(&plan, &target).unwrap();
    assert_eq!(
        (applied.declined.len(), applied.declined_not_listed),
        (0, 0)
    );
}
