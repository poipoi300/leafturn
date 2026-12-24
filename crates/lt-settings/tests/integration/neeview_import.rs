//! End-to-end import of the hand-derived NeeView profiles in `fixtures/`.
//! `fixtures/README.md` says how each file was derived.

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use lt_catalog::library::{Located, LocatorKey, RecordKind, Resolution, Timestamp, TreeLeafId};
use lt_core::book_setting::{
    AutoRotate, BookSetting, PageMode, PageSelectMode, PageSortMode, ReadOrder, SelectMode,
};
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use lt_settings::neeview::commands::{Origin, Script};
use lt_settings::neeview::paths::{Entry, PathMap, PathStyle, Probe};
use lt_settings::neeview::report::{DeclineCategory, Why};
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::Profile;
use lt_settings::neeview::{ImportError, ImportPlan, StagedProfile, Whole, dry_run};
use serde_json::json;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn schema() -> &'static Schema {
    Schema::neeview_46_3()
}

fn mini_schema() -> Schema {
    Schema::from_json(include_str!("../fixtures/mini-schema.json")).unwrap()
}

fn no_map() -> PathMap {
    PathMap::new(PathStyle::Posix)
}

fn key(path: &str) -> LocatorKey {
    LocatorKey(path.to_owned())
}

/// The files of a fixture directory, named as `Exporter.cs` names backup entries.
fn backup_entries(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if entry.file_type().unwrap().is_file() {
            entries.push((name, fs::read(entry.path()).unwrap()));
            continue;
        }
        for file in fs::read_dir(entry.path()).unwrap() {
            let file = file.unwrap();
            entries.push((
                format!("{name}\\{}", file.file_name().into_string().unwrap()),
                fs::read(file.path()).unwrap(),
            ));
        }
    }
    entries.sort();
    entries
}

fn backup_zip(entries: &[(String, Vec<u8>)]) -> Cursor<Vec<u8>> {
    let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        let mut spec = MemberSpec::stored(name.as_bytes());
        spec.storage = Storage::Deflated;
        builder.add(spec, bytes).unwrap();
    }
    let mut cursor = builder.finish(&[], Zip64::Auto).unwrap();
    cursor.set_position(0);
    cursor
}

fn profile_with(overrides: &[(&str, &str)]) -> Profile {
    let mut entries: BTreeMap<String, Vec<u8>> = backup_entries(&fixture("neeview-46.3"))
        .into_iter()
        .collect();
    for &(name, text) in overrides {
        entries.insert(name.to_owned(), text.as_bytes().to_vec());
    }
    Profile::from_files(entries)
}

fn current_plan(map: &PathMap) -> ImportPlan {
    dry_run(
        &Profile::open(&fixture("neeview-46.3")).unwrap(),
        schema(),
        map,
        None,
    )
    .unwrap()
}

#[test]
fn legacy_script_guidance_matches_for_directory_and_backup() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::create_dir(source.join("Scripts")).unwrap();
    let script =
        "// @shortcutkey Ctrl+1\r\nnv.ShowMessage('PRIVATE_BODY')\r\nSystem.IO.File.Exists(path)";
    let mut utf16 = vec![0xff, 0xfe];
    utf16.extend(script.encode_utf16().flat_map(u16::to_le_bytes));
    utf16.push(0xff);
    let mut utf32 = vec![0, 0, 0xfe, 0xff];
    utf32.extend(
        "nv.Command.NextPage.Execute()\rnv.Book.ViewPages[0].Path"
            .chars()
            .flat_map(|ch| u32::from(ch).to_be_bytes()),
    );
    fs::write(source.join("Scripts/OnBookLoaded.nvjs"), &utf16).unwrap();
    fs::write(source.join("Scripts/Startup.nvjs"), &utf32).unwrap();
    fs::write(
        source.join("Scripts/Volume.nvjs"),
        b"\xef\xbb\xbf// \xff\nnv /* PRIVATE_COMMENT */ .Args[lookup('PRIVATE_INDEX')]",
    )
    .unwrap();
    fs::write(
        source.join("UserSetting.json"),
        r#"{ "Format": "NeeView/46.3.0", "Config": { "Theme": { "ThemeType": "Light" } } }"#,
    )
    .unwrap();
    let before = backup_entries(&source);
    let backup = temp.path().join("backup.nvzip");
    let archive = backup_zip(&before).into_inner();
    fs::write(&backup, &archive).unwrap();

    let plan = |path| dry_run(&Profile::open(path).unwrap(), schema(), &no_map(), None).unwrap();
    let directory_plan = plan(source.as_path());
    assert_eq!(directory_plan, plan(backup.as_path()));
    assert_eq!(directory_plan.keymap.scripts.len(), 3);
    assert!(directory_plan.keymap.commands.contains_key("Script_Volume"));
    assert_eq!(directory_plan.settings.values["Theme.ThemeType"], "Light");
    for name in ["OnBookLoaded", "Startup", "Volume"] {
        assert!(directory_plan.report.declined.iter().any(|row| {
            row.file == format!("Scripts/{name}.nvjs")
                && row.category == DeclineCategory::UnsupportedFeature
        }));
    }
    let guidance = serde_json::to_value(&directory_plan.report).unwrap();
    let scripts = guidance["legacy_scripts"]
        .as_array()
        .expect("script guidance");
    assert_eq!(scripts.len(), 3);
    assert_eq!(scripts[0]["path"], "Scripts/OnBookLoaded.nvjs");
    assert_eq!(
        scripts[0]["trigger"],
        json!({"kind": "event", "name": "OnBookLoaded"})
    );
    assert_eq!(scripts[0]["grants"], json!(["message"]));
    assert_eq!(scripts[0]["findings"][0]["line"], 2);
    assert_eq!(scripts[0]["findings"][0]["member"], "nv.ShowMessage");
    assert_eq!(scripts[0]["findings"][0]["replacement"], "nv.ShowMessage");
    assert_eq!(scripts[0]["findings"][0]["grant"], "message");
    assert_eq!(scripts[0]["findings"][1]["line"], 3);
    assert!(scripts[0]["findings"][1]["replacement"].is_null());
    assert!(
        scripts[0]["findings"][1]["note"]
            .as_str()
            .unwrap()
            .contains("file-exists")
    );
    assert_eq!(
        scripts[1]["trigger"],
        json!({"kind": "command", "name": "Script_Startup"})
    );
    assert_eq!(
        scripts[1]["findings"][0]["replacement"],
        "nv.Command.NextPage:Execute()"
    );
    assert_eq!(scripts[1]["findings"][1]["line"], 2);
    assert_eq!(scripts[2]["findings"][0]["member"], "nv.Args[…]");
    assert_eq!(scripts[2]["findings"][0]["replacement"], "nv.Args[… + 1]");
    assert!(!guidance.to_string().contains("PRIVATE_"));
    assert!(!directory_plan.report.to_string().contains("PRIVATE_"));
    assert_eq!(backup_entries(&source), before);
    assert_eq!(fs::read(&backup).unwrap(), archive);
}

#[test]
fn legacy_script_guidance_names_the_setting_neeview_retired_each_one_for() {
    let script = "nv.Config.View.BaseScale += 0.1\n\
        nv.Config.ImageCustomSize.IsUniformed = false\n\
        var name = nv.Config.Panels.FontName.split(',')\n\
        nv.Config.Panels.IsHidePanel = true\n\
        nv.Config.System.IsSyncUserSetting = true\n\
        nv.Config.View.IsBaseScaleEnabled = true\n\
        nv.Config.WindowTittle.WindowTitleFormat1 = '$Book'\n\
        nv.Config.WindowTittle.UnknownProp = 'x'\n\
        nv.Config.WindowTittle = 'x'\n\
        var wt = nv.Config.WindowTittle\n\
        nv.Config.ImageEffect.HsvEffect.Hue = 90\n\
        nv.Config.Control.IsVisible = true\n\
        nv.Config.Pagemark = 'x'\n\
        nv.Config.Pagemark.PanelListItemStyle = 'Normal'\n\
        nv.Config.StartUp.LastBookPath = 'x'\n\
        nv.Config.Theme.PanelColor = 'Light'\n\
        nv.Config.Book.Excludes = 'a;b'\n\
        nv.Config.Foo.Bar = 1\n";
    let files = BTreeMap::from([(
        "Scripts/Retired.nvjs".to_owned(),
        script.as_bytes().to_vec(),
    )]);
    let plan = dry_run(&Profile::from_files(files), schema(), &no_map(), None).unwrap();
    let json = serde_json::to_value(&plan.report).unwrap();
    let script = &json["legacy_scripts"][0];
    let findings: Vec<_> = script["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            (
                finding["line"].as_u64().unwrap(),
                finding["replacement"].as_str(),
                finding["grant"].as_str(),
                finding["note"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        findings,
        [
            (
                1,
                Some("nv.Config.BookSetting.BaseScale"),
                Some("config"),
                Some("obsolete since NeeView 40; NeeView names this replacement"),
            ),
            (
                2,
                Some("nv.Config.ImageCustomSize.AspectRatio"),
                Some("config"),
                Some(
                    "obsolete since NeeView 39; NeeView names this replacement, \
                     which takes another kind of value"
                ),
            ),
            (
                3,
                Some("nv.Config.Fonts.FontName"),
                None,
                Some("obsolete since NeeView 39; NeeView names this replacement"),
            ),
            (
                4,
                None,
                None,
                Some(
                    "obsolete since NeeView 44; NeeView suggests \
                     IsHideLeftPanel, IsHideRightPanel"
                ),
            ),
            (
                5,
                None,
                None,
                Some("obsolete since NeeView 46 with no replacement"),
            ),
            (
                6,
                Some("nv.Config.View.IsBaseScaleEnabled"),
                Some("config"),
                None,
            ),
            (
                7,
                Some("nv.Config.WindowTitle.WindowTitleFormat1"),
                Some("config"),
                Some("obsolete since NeeView 39; NeeView names this replacement"),
            ),
            (
                8,
                None,
                None,
                Some("obsolete since NeeView 39; NeeView suggests nv.Config.WindowTitle"),
            ),
            (
                9,
                None,
                None,
                Some("obsolete since NeeView 39; NeeView suggests nv.Config.WindowTitle"),
            ),
            (
                10,
                Some("nv.Config.WindowTitle"),
                None,
                Some("obsolete since NeeView 39; NeeView names this replacement"),
            ),
            (
                11,
                None,
                None,
                Some("obsolete since NeeView 46; NeeView suggests nv.ImageEffect"),
            ),
            (
                12,
                None,
                None,
                Some("obsolete since NeeView 46 with no replacement"),
            ),
            (
                13,
                None,
                None,
                Some("obsolete since NeeView 39; NeeView suggests nv.Config.Playlist"),
            ),
            (
                14,
                None,
                None,
                Some("obsolete since NeeView 39; NeeView suggests nv.Config.Playlist"),
            ),
            (15, None, None, Some("obsolete with no replacement")),
            (
                16,
                Some("nv.Config.Theme.ThemeType"),
                Some("config"),
                Some("obsolete since NeeView 39; NeeView names this replacement"),
            ),
            (
                17,
                Some("nv.Config.Book.ExcludeRegexes"),
                Some("config"),
                Some("obsolete since NeeView 45; NeeView names this replacement"),
            ),
            (18, Some("nv.Config.Foo.Bar"), Some("config"), None),
        ]
    );
    assert_eq!(script["portable"], false);
    assert_eq!(script["grants"], json!(["config"]));
    let text = plan.report.to_string();
    assert!(text.contains(
        "line 1: nv.Config.View.BaseScale -> nv.Config.BookSetting.BaseScale [config] \
         (obsolete since NeeView 40; NeeView names this replacement)"
    ));
    assert!(text.contains(
        "line 5: nv.Config.System.IsSyncUserSetting -> no replacement \
         (obsolete since NeeView 46 with no replacement)"
    ));

    // A script whose only writes are retired settings with no replacement needs
    // no grants at all.
    let dropped = BTreeMap::from([(
        "Scripts/Dropped.nvjs".to_owned(),
        b"nv.Config.System.IsSyncUserSetting = true\n".to_vec(),
    )]);
    let dropped_plan = dry_run(&Profile::from_files(dropped), schema(), &no_map(), None).unwrap();
    let dropped_json = serde_json::to_value(&dropped_plan.report).unwrap();
    let dropped_script = &dropped_json["legacy_scripts"][0];
    assert_eq!(dropped_script["grants"], json!([]));
    assert_eq!(dropped_script["findings"][0]["grant"], json!(null));
    assert_eq!(dropped_script["portable"], false);
}

#[test]
fn invalid_legacy_script_stems_need_a_rename_in_the_import_report() {
    let files = BTreeMap::from([
        ("Scripts/Volume:2.nvjs".to_owned(), Vec::new()),
        ("Scripts/Volume:0.nvjs".to_owned(), Vec::new()),
        ("Scripts/...nvjs".to_owned(), Vec::new()),
        ("Scripts/Volume control.nvjs".to_owned(), Vec::new()),
    ]);
    let plan = dry_run(&Profile::from_files(files), schema(), &no_map(), None).unwrap();
    let json = serde_json::to_value(&plan.report).unwrap();
    let scripts = json["legacy_scripts"].as_array().unwrap();
    let [empty, valid, zero, clone] = scripts.as_slice() else {
        panic!("expected four scripts");
    };
    for invalid in [empty, zero, clone] {
        assert_eq!(invalid["trigger"], json!({"kind": "invalid_name"}));
        assert_eq!(invalid["portable"], false);
        assert!(invalid["guide"].as_str().unwrap().contains("Rename"));
    }
    assert_eq!(
        valid["trigger"],
        json!({"kind": "command", "name": "Script_Volume control"})
    );
    assert_eq!(valid["portable"], true);
    let text = plan.report.to_string();
    assert!(text.contains("Scripts/Volume:2.nvjs: rename needed"));
    assert!(!text.contains("run by the Script_Volume:2 command"));
}

#[test]
fn legacy_script_guidance_discloses_limits_and_escapes_display_text() {
    let mut files = BTreeMap::new();
    let repeated = "nv.Book.Path;\n".repeat(200);
    files.insert(
        "Scripts/00\x1b\n\u{202e}.nvjs".to_owned(),
        format!(
            "// @shortcutkey Ctrl+1\nnv.{};\n{repeated}nv.ShowToast('x')\nnv.MoveFile(a,b)",
            "é".repeat(300)
        )
        .into_bytes(),
    );
    let at_limit = format!(
        "nv.Book.Path{}",
        " ".repeat((1 << 20) - "nv.Book.Path".len())
    );
    files.insert("Scripts/01.nvjs".to_owned(), at_limit.as_bytes().to_vec());
    files.insert(
        "Scripts/02.nvjs".to_owned(),
        format!("{at_limit} ").into_bytes(),
    );
    files.insert("Scripts/03.nvjs".to_owned(), vec![0xff; (1 << 20) / 2]);
    for index in 4..100 {
        files.insert(format!("Scripts/{index:02}.nvjs"), Vec::new());
    }
    let plan = dry_run(&Profile::from_files(files), schema(), &no_map(), None).unwrap();
    let serialized = serde_json::to_value(&plan.report).unwrap();
    let scripts = serialized["legacy_scripts"].as_array().unwrap();
    let count = serialized["legacy_scripts_not_listed"].as_u64().unwrap();
    assert_eq!(scripts.len(), 32);
    assert_eq!(count, 68);
    assert_eq!(plan.keymap.scripts.len(), 100);
    let conflict = plan
        .report
        .conflicts
        .iter()
        .find(|row| row.at == "shortcut Ctrl+1")
        .unwrap();
    assert!(conflict.detail.contains(r"Script_00\u{1b}\n\u{202e}"));
    let first = &scripts[0];
    assert_eq!(first["path"], r"Scripts/00\u{1b}\n\u{202e}.nvjs");
    assert_eq!(first["trigger"], json!({"kind": "invalid_name"}));
    assert!(
        first["findings"][0]["member"]
            .as_str()
            .unwrap()
            .ends_with('…')
    );
    let findings = first["findings"].as_array().unwrap();
    let omitted = first["findings_not_listed"].as_u64().unwrap();
    assert_eq!(findings.len(), 128);
    assert_eq!(omitted, 75);
    assert_eq!(first["grants"], json!(["message"]));
    assert_eq!(first["portable"], false);
    assert_eq!(scripts[1]["findings"][0]["member"], "nv.Book.Path");
    assert!(scripts[1]["analysis_omitted"].is_null());
    assert!(scripts[2]["findings"].as_array().unwrap().is_empty());
    assert!(
        scripts[2]["analysis_omitted"]
            .as_str()
            .unwrap()
            .contains("too large")
    );
    assert!(scripts[2]["portable"].is_null());
    assert!(
        scripts[3]["analysis_omitted"]
            .as_str()
            .unwrap()
            .contains("1572864 bytes")
    );
    let text = plan.report.to_string();
    for unsafe_character in ['\x1b', '\u{202e}'] {
        assert!(!text.contains(unsafe_character));
    }
    assert!(text.contains("75 findings not listed"));
    assert!(text.contains("68 scripts not listed"));
    assert!(text.contains("Analysis omitted"));
}

// Name kept to match the ledger reference; search histories are now staged too.
#[test]
fn current_profile_stages_every_file_with_nothing_lost_but_the_search_history() {
    let plan = current_plan(&no_map());
    let report = &plan.report;

    let files: Vec<_> = report
        .files
        .iter()
        .map(|file| (file.name.as_str(), file.format.as_str()))
        .collect();
    assert_eq!(
        files,
        [
            ("UserSetting.json", "NeeView/46.3.0"),
            ("History.json", "NeeView.History/46.3.0"),
            ("Foldres.json", "NeeView.Folders/46.3.0"),
            ("Bookmark.json", "NeeView.Bookmark/46.3.0"),
            ("QuicAccess.json", "NeeView.QuickAccess/46.3.0"),
            ("Playlists/Default.nvpls", "NeeView.Playlist/2.0.1"),
        ]
    );
    assert!(report.files.iter().all(|file| !file.hand_edited));

    let counts: Vec<_> = report
        .counts
        .iter()
        .map(|(kind, amount)| (*kind, *amount))
        .collect();
    assert_eq!(
        counts,
        [
            ("bookmark folders", 2),
            ("bookmarks", 4),
            ("command bindings staged", 8),
            ("drag actions changed", 1),
            ("folder states", 3),
            ("history entries", 4),
            ("locations", 14),
            ("playlist entries", 4),
            ("playlists", 1),
            ("quick access entries", 3),
            ("quick access folders", 1),
            ("scripts found", 2),
            ("search history entries", 1),
            ("settings changed from default", 16),
            ("themes", 1),
        ]
    );
    assert!(report.unmapped.is_empty());
    assert!(
        report
            .declined
            .iter()
            .any(|item| item.file == "Themes/Paper.json")
    );
    assert!(
        report
            .declined
            .iter()
            .any(|item| item.file.starts_with("Scripts/"))
    );
    assert_eq!(
        plan.search_histories.get("BookshelfSearchHistory"),
        Some(&vec!["vol".to_owned()])
    );
    assert_eq!(report.conflicts, []);
    assert_eq!(plan.themes.iter().collect::<Vec<_>>(), ["Paper.json"]);
}

#[test]
fn unmapped_drives_and_shares_are_listed_once_per_root() {
    let plan = current_plan(&no_map());
    let roots: Vec<_> = plan
        .report
        .unresolved_roots
        .iter()
        .map(|(root, amount)| (root.as_str(), *amount))
        .collect();
    assert_eq!(
        roots,
        [(r"D:\", 8), (r"E:\", 1), (r"F:\", 2), (r"\\nas\comics", 2)]
    );
    assert!(plan.report.unresolvable.is_empty());
    assert_eq!(
        plan.records.locations[&key("bookmark:Manga")].resolution,
        Resolution::Virtual
    );
    assert!(
        plan.report
            .to_string()
            .contains(r"D:\ (locations: 8); add a mapping `D:\=<native path>`")
    );
}

struct Disk(&'static [(&'static str, Entry)]);

impl Probe for Disk {
    fn find(&self, native: &str) -> Option<Entry> {
        self.0
            .iter()
            .find(|(path, _)| *path == native)
            .map(|&(_, entry)| entry)
    }
}

#[test]
fn mapping_rules_resolve_locations_and_a_probe_finds_what_is_missing() {
    let mut map = PathMap::new(PathStyle::Posix);
    map.add_rule(r"D:\=/mnt/d").unwrap();
    map.add_rule(r"D:\Manga=/srv/manga").unwrap();
    map.add_rule(r"\\NAS\Comics=/net/comics").unwrap();
    let disk = Disk(&[
        ("/srv/manga", Entry::Directory),
        ("/srv/manga/Vol 02.zip", Entry::File),
        ("/mnt/d/Scans", Entry::Directory),
        ("/net/comics", Entry::Directory),
        ("/net/comics/シリーズ/第01巻.zip", Entry::File),
    ]);
    let plan = dry_run(
        &Profile::open(&fixture("neeview-46.3")).unwrap(),
        schema(),
        &map,
        Some(&disk),
    )
    .unwrap();

    let locations = &plan.records.locations;
    assert_eq!(
        locations[&key(r"D:\Manga\Vol 02.zip\012.jpg")].resolution,
        Resolution::Mapped("/srv/manga/Vol 02.zip/012.jpg".into())
    );
    assert_eq!(
        locations[&key(r"\\nas\comics\シリーズ\第01巻.zip")],
        Located {
            original: r"\\NAS\Comics\シリーズ\第01巻.zip".into(),
            resolution: Resolution::Mapped("/net/comics/シリーズ/第01巻.zip".into()),
        },
        "the spelling in the file is kept beside the normalised key"
    );
    assert_eq!(
        locations[&key(r"D:\Scans?search=cover")].resolution,
        Resolution::Mapped("/mnt/d/Scans".into())
    );
    assert_eq!(
        locations[&key(r"E:\Downloads\loose.zip")].resolution,
        Resolution::Unresolved
    );

    let roots: Vec<_> = plan
        .report
        .unresolved_roots
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(roots, [r"E:\", r"F:\"]);
    assert_eq!(
        plan.report.missing,
        [
            r"D:\Manga\Vol 01.zip -> /srv/manga/Vol 01.zip",
            r"D:\Scans\Art Book -> /mnt/d/Scans/Art Book"
        ]
    );
}

#[test]
fn history_records_carry_per_book_settings_and_instants() {
    let plan = current_plan(&no_map());
    let series = &plan.records.books[&key(r"\\nas\comics\シリーズ\第01巻.zip")];
    assert_eq!(
        series.setting,
        BookSetting {
            page: r"ch1\004.jpg".into(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: false,
            single_first_page: true,
            single_last_page: false,
            wide_page: true,
            recursive_folder: false,
            sort_mode: PageSortMode::Random,
            auto_rotate: AutoRotate::Left,
            base_scale: 1.25,
            effect_profile_id: 2,
        }
    );
    assert_eq!(series.sort_seed, 1_836_214);
    // 2026-08-13T08:02:55.001+09:00
    assert_eq!(series.last_access, Some(Timestamp(17_865_757_750_010_000)));

    let loose = &plan.records.books[&key(r"E:\Downloads\loose.zip")];
    assert_eq!(
        (loose.setting.sort_mode, loose.setting.wide_page),
        (PageSortMode::FileName, true)
    );
    let bookmarked_only = &plan.records.books[&key(r"D:\Manga\Vol 01.zip")];
    assert_eq!(
        (
            bookmarked_only.setting.page.as_str(),
            bookmarked_only.last_access
        ),
        ("030.jpg", None)
    );
}

#[test]
fn trees_keep_position_names_and_repeated_targets() {
    let plan = current_plan(&no_map());
    let records = &plan.records;

    let manga = &records.bookmark_folders[&vec!["Manga".to_owned()]];
    assert_eq!(
        (manga.position, manga.color.as_deref()),
        (0, Some("#FFFF8800"))
    );
    assert!(
        records
            .bookmark_folders
            .contains_key(&vec!["Manga".to_owned(), "Later".to_owned()])
    );
    let leaf = |folder: &[&str], target: &str| TreeLeafId {
        folder: folder.iter().map(|&name| name.to_owned()).collect(),
        target: key(target),
        occurrence: 0,
    };
    assert_eq!(
        records.bookmarks[&leaf(&["Manga"], r"D:\Manga\Vol 01.zip")]
            .name
            .as_deref(),
        Some("First volume")
    );
    assert!(
        records
            .bookmarks
            .contains_key(&leaf(&["Manga", "Later"], r"D:\Manga\Vol 02.zip"))
    );
    assert!(records.bookmarks[&leaf(&[], r"F:\Removed\gone.cbz")].unlinked);

    assert_eq!(
        records.quick_access[&leaf(&["Pinned"], r"\\nas\comics")]
            .name
            .as_deref(),
        Some("NAS")
    );
    assert_eq!(
        records.quick_access[&leaf(&["Pinned"], r"D:\Scans?search=cover")]
            .search
            .as_deref(),
        Some("cover")
    );

    let scans = &records.folders[&key(r"D:\Scans")];
    assert_eq!(
        (scans.recursive, scans.thumbnails["Art Book"].as_str()),
        (Some(true), r"plates\cover.png")
    );
    let shelf = &records.folders[&key("bookmark:Manga")];
    assert_eq!(
        (shelf.order.as_deref(), shelf.seed),
        (Some("Random"), 48_213_377)
    );

    let playlist = &records.playlists["Default.nvpls"];
    let entries: Vec<_> = playlist
        .iter()
        .map(|item| (item.target.0.as_str(), item.name.as_deref(), item.unlinked))
        .collect();
    assert_eq!(
        entries,
        [
            (r"D:\Manga\Vol 02.zip\012.jpg", None, false),
            (
                r"D:\Manga\Vol 02.zip\013.jpg",
                Some("favourite spread"),
                false
            ),
            (r"D:\Manga\Vol 02.zip\012.jpg", None, false),
            (r"F:\Removed\gone.cbz\001.png", None, true),
        ]
    );
}

#[test]
fn settings_and_policy_are_typed_from_the_profile() {
    let plan = current_plan(&no_map());
    let values = &plan.settings.values;
    assert_eq!(values["Performance.CacheMemorySize"], json!(400));
    assert_eq!(values["Book.PageEndAction"], json!("NextBook"));
    assert_eq!(values["Script.IsScriptFolderEnabled"], json!(true));

    let policy = plan.settings.book_setting_policy();
    assert_eq!(policy.page, PageSelectMode::RestoreOrDefaultReset);
    assert_eq!(policy.read_order, SelectMode::Continue);
    assert_eq!(policy.base_scale, SelectMode::RestoreOrContinue);
    assert_eq!(policy.auto_rotate, SelectMode::RestoreOrContinue);

    // The profile's own policy decides what a remembered book opens with.
    let default = plan.settings.book_setting("BookSettingDefault");
    let current = plan.settings.book_setting("BookSetting");
    let remembered = &plan.records.books[&key(r"\\nas\comics\シリーズ\第01巻.zip")].setting;
    let opened = policy.mix(&default, &current, Some(remembered), false);
    assert_eq!(
        opened.read_order,
        ReadOrder::RightToLeft,
        "read order continues from the open book"
    );
    assert_eq!(opened.auto_rotate, AutoRotate::Left, "rotation is restored");
    assert_eq!(opened.effect_profile_id, 0, "the effect profile continues");
    let fresh = policy.mix(&default, &current, None, false);
    assert_eq!(
        (fresh.page_mode, fresh.single_first_page),
        (PageMode::WidePage, true)
    );
}

#[test]
fn bindings_resolve_against_the_profiles_presets_clones_and_scripts() {
    let plan = current_plan(&no_map());
    let commands = &plan.keymap.commands;

    let next = &commands["NextPage"].binding;
    assert_eq!(next.shortcut, "Right,WheelDown,Space");
    assert_eq!(
        (next.touch.as_str(), next.mouse_gesture.as_str()),
        ("TouchL1,TouchL2", "R")
    );
    assert_eq!(commands["JumpPage"].binding.shortcut, "Ctrl+G");

    let clone = &commands["CopyToFolderAs:2"];
    assert_eq!(
        clone.origin,
        Origin::Clone {
            source: "CopyToFolderAs".into(),
            number: 2
        }
    );
    assert_eq!(clone.binding.parameter.as_ref().unwrap()["Index"], json!(2));

    let script = &commands["Script_Volume"];
    assert_eq!(
        script.origin,
        Origin::Script {
            script: "Volume".into(),
            number: 0
        }
    );
    assert_eq!(
        (
            script.binding.shortcut.as_str(),
            script.binding.mouse_gesture.as_str()
        ),
        ("Ctrl+Up", "DU")
    );
    assert_eq!(
        script.binding.parameter.as_ref().unwrap()["Argument"],
        json!("10")
    );
    assert_eq!(
        commands["Script_Volume:1"]
            .binding
            .parameter
            .as_ref()
            .unwrap()["Argument"],
        json!("-10")
    );
    assert!(commands["Script_OnBookLoaded"].binding.show_message);

    assert_eq!(
        Vec::from_iter(plan.keymap.scripts.iter().cloned()),
        [
            Script {
                name: "OnBookLoaded".into(),
                event: true
            },
            Script {
                name: "Volume".into(),
                event: false
            }
        ]
    );
    assert_eq!(
        plan.keymap.drag_actions["Gesture"],
        json!({ "MouseButton": "MiddleButton" })
    );
}

#[test]
fn a_backup_zip_stages_the_same_plan_as_the_directory() {
    let entries = backup_entries(&fixture("neeview-46.3"));
    assert!(
        entries
            .iter()
            .any(|(name, _)| name == r"Playlists\Default.nvpls")
    );
    let from_backup = dry_run(
        &Profile::from_zip(backup_zip(&entries)).unwrap(),
        schema(),
        &no_map(),
        None,
    )
    .unwrap();
    assert_eq!(from_backup, current_plan(&no_map()));
}

#[test]
fn applying_the_same_import_twice_duplicates_nothing() {
    let plan = current_plan(&no_map());
    let mut profile = StagedProfile::default();

    let first = plan.apply(&mut profile);
    assert!(!first.is_noop());
    assert_eq!(first.library.tallies[&RecordKind::Book].inserted, 6);
    assert_eq!(first.library.tallies[&RecordKind::PlaylistItem].inserted, 4);
    assert_eq!(first.settings_changed, 16);
    let after_first = profile.clone();

    let second = plan.apply(&mut profile);
    assert!(second.is_noop());
    assert!(second.library.source_seen);
    assert!(second.library.conflicts.is_empty());
    assert_eq!(profile, after_first);

    // The same data arriving as a backup ZIP is the same source.
    let entries = backup_entries(&fixture("neeview-46.3"));
    let from_backup = dry_run(
        &Profile::from_zip(backup_zip(&entries)).unwrap(),
        schema(),
        &no_map(),
        None,
    )
    .unwrap();
    let third = from_backup.apply(&mut profile);
    assert!(third.is_noop() && third.library.source_seen);
    assert_eq!(profile, after_first);
}

/// A dry run of in-memory files against the small schema.
fn import(files: &[(&str, &str)]) -> ImportPlan {
    let profile = Profile::from_files(
        files
            .iter()
            .map(|&(name, text)| (name.to_owned(), text.as_bytes().to_vec())),
    );
    dry_run(&profile, &mini_schema(), &no_map(), None).unwrap()
}

#[test]
fn search_history_keeps_valid_unique_words_and_reports_the_exact_mistyped_entries() {
    let plan = import(&[(
        "History.json",
        r#"{
            "Format": "NeeView.History/46.3.0",
            "BookshelfSearchHistory": ["volume 2", "", "volume 1", "volume 2", 42],
            "BookmarkSearchHistory": [""],
            "PageListSearchHistory": "cover"
        }"#,
    )]);
    assert_eq!(
        plan.search_histories,
        BTreeMap::from([(
            "BookshelfSearchHistory".to_owned(),
            vec!["volume 2".to_owned(), "volume 1".to_owned()],
        )])
    );
    assert_eq!(plan.report.counts.get("search history entries"), Some(&2));
    let [word, list] = plan.report.unmapped.as_slice() else {
        panic!("expected two mistyped entries: {:?}", plan.report.unmapped);
    };
    assert_eq!(word.file, "History.json");
    assert_eq!(word.at, "BookshelfSearchHistory[4]");
    assert!(matches!(
        word.why,
        Why::WrongType {
            expected: "a string"
        }
    ));
    assert_eq!(list.file, "History.json");
    assert_eq!(list.at, "PageListSearchHistory");
    assert!(matches!(list.why, Why::WrongType { expected: "a list" }));
}

fn shortcuts(profile: &StagedProfile) -> Vec<(&str, &str)> {
    profile
        .keymap
        .commands
        .iter()
        .map(|(name, command)| (name.as_str(), command.binding.shortcut.as_str()))
        .collect()
}

#[test]
fn a_later_settings_file_replaces_what_an_earlier_one_staged() {
    let earlier = import(&[
        (
            "UserSetting.json",
            r#"{ "Format": "NeeView/46.3.0",
                "Config": { "System": { "DestinationFolderCollection": [{ "Name": "Sorted" }] },
                            "History": { "LimitSize": 100 } },
                "Commands": { "NextPage": { "ShortCutKey": "A" },
                              "Script_Volume": { "ShortCutKey": "F9" },
                              "Script_Mute": { "ShortCutKey": "F10" } },
                "DragActions": { "Move": { "MouseButton": "MiddleButton" } } }"#,
        ),
        ("Scripts\\Volume.nvjs", "// @shortcutkey F1"),
        ("Scripts\\Mute.nvjs", "// @shortcutkey F2"),
        ("Themes\\Dark.json", "{}"),
    ]);
    // The retired spelling written as null empties the list, as its setter does.
    let later = import(&[
        (
            "UserSetting.json",
            r#"{ "Format": "NeeView/46.3.0",
                "Config": { "System": { "DestinationFodlerCollection": null },
                            "History": { "LimitSize": 100 } },
                "DragActions": {} }"#,
        ),
        ("Scripts\\Mute.nvjs", "// @shortcutkey F2"),
    ]);
    let all = Whole {
        settings: true,
        commands: true,
        drag_actions: true,
    };
    assert_eq!((earlier.whole, later.whole), (all, all));

    let mut profile = StagedProfile::default();
    let first = earlier.apply(&mut profile);
    assert_eq!((first.settings_changed, first.bindings_changed), (2, 7));
    assert_eq!(
        profile.settings.keys().collect::<Vec<_>>(),
        ["History.LimitSize", "System.DestinationFolderCollection"]
    );

    let second = later.apply(&mut profile);
    assert_eq!(
        profile.settings.keys().collect::<Vec<_>>(),
        ["History.LimitSize"],
        "a list the source emptied does not survive from the earlier import"
    );
    assert_eq!(second.settings_changed, 1);
    // `NextPage` and the drag action return to their defaults and `Mute`
    // to its header. `Volume` is not in this source, so it is left alone.
    assert_eq!(second.bindings_changed, 3);
    assert_eq!(
        shortcuts(&profile),
        [("Script_Mute", "F2"), ("Script_Volume", "F9")]
    );
    assert!(profile.keymap.drag_actions.is_empty());
    assert_eq!(
        profile.keymap.scripts.len(),
        2,
        "script files are only added"
    );
    assert_eq!(profile.themes.len(), 1, "theme files are only added");
    assert!(later.apply(&mut profile).is_noop());

    // A source without the settings file says nothing about settings.
    let library_only = import(&[(
        "History.json",
        r#"{ "Format": "NeeView.History/46.3.0", "Items": [] }"#,
    )]);
    assert_eq!(library_only.whole, Whole::default());
    let settled = profile.clone();
    let third = library_only.apply(&mut profile);
    assert_eq!((third.settings_changed, third.bindings_changed), (0, 0));
    assert_eq!(
        (&profile.settings, &profile.keymap),
        (&settled.settings, &settled.keymap)
    );
}

#[test]
fn a_settings_file_replaces_only_the_tables_neeview_restores_from_it() {
    let earlier = import(&[(
        "UserSetting.json",
        r#"{ "Format": "NeeView/46.3.0",
            "Config": { "History": { "LimitSize": 100 } },
            "Commands": { "NextPage": { "ShortCutKey": "A" } },
            "DragActions": { "Move": { "MouseButton": "MiddleButton" } } }"#,
    )]);
    let mut profile = StagedProfile::default();
    earlier.apply(&mut profile);
    let staged = profile.clone();

    // Without `Config` NeeView restores from a default one, and it restores
    // every command; without `DragActions` it leaves those alone.
    for bare in [
        r#"{ "Format": "NeeView/46.3.0" }"#,
        r#"{ "Format": "NeeView/46.3.0", "Config": null, "DragActions": null }"#,
    ] {
        let mut profile = profile.clone();
        let plan = import(&[("UserSetting.json", bare)]);
        assert_eq!(
            plan.whole,
            Whole {
                settings: true,
                commands: true,
                drag_actions: false
            },
            "{bare}"
        );
        let report = plan.apply(&mut profile);
        assert_eq!((report.settings_changed, report.bindings_changed), (1, 1));
        assert!(profile.settings.is_empty() && profile.keymap.commands.is_empty());
        assert_eq!(profile.keymap.drag_actions, staged.keymap.drag_actions);
    }
}

#[test]
fn a_settings_file_neeview_cannot_load_stages_and_resets_nothing() {
    let earlier = import(&[
        (
            "UserSetting.json",
            r#"{ "Format": "NeeView/46.3.0",
                "Config": { "History": { "LimitSize": 100 } },
                "Commands": { "NextPage": { "ShortCutKey": "A" },
                              "Script_Volume": { "ShortCutKey": "F9" } },
                "DragActions": { "Move": { "MouseButton": "MiddleButton" } } }"#,
        ),
        ("Scripts\\Volume.nvjs", "// @shortcutkey F1"),
    ]);
    let mut staged = StagedProfile::default();
    earlier.apply(&mut staged);

    for faulty in [
        r#"{ "Format": "NeeView/46.3.0", "Config": 7 }"#,
        r#"{ "Format": "NeeView/46.3.0", "Commands": [] }"#,
        r#"{ "Format": "NeeView/46.3.0", "Commands": { "Gone": { "IsShowMessage": "yes" } } }"#,
        r#"{ "Format": "NeeView/46.3.0", "Config": {}, "DragActions": { "Move": 7 } }"#,
        r#"{ "Format": "NeeView/46.3.0", "Config": {}, "DragActions": { "Move": { "Parameter": 7 } } }"#,
        // NeeView reads every entry before it looks a name up.
        r#"{ "Format": "NeeView/46.3.0", "Config": {}, "DragActions": { "NoSuchAction": { "Parameter": 7 } } }"#,
        r#"{ "Format": "NeeView/46.3.0", "Config": {},
            "DragActions": { "Move": { "Parameter": { "Type": "MoveDragActionParameter", "Value": {}, "Extra": 1 } } } }"#,
        // Values beside the wrong one are not staged either: the file is
        // one NeeView reads whole or not at all.
        r#"{ "Format": "NeeView/46.3.0",
            "Config": { "History": { "LimitSize": "many" }, "Performance": { "CacheMemorySize": 128 } },
            "Commands": { "PrevPage": { "ShortCutKey": "B" },
                          "Script_Volume": { "ShortCutKey": 5, "IsShowMessage": true } } }"#,
    ] {
        let later = import(&[
            ("UserSetting.json", faulty),
            ("Scripts\\Volume.nvjs", "// @shortcutkey F1"),
        ]);
        assert_eq!(later.whole, Whole::default(), "{faulty}");
        assert!(later.settings.values.is_empty(), "{faulty}");
        assert_eq!(
            later.keymap.commands.keys().collect::<Vec<_>>(),
            ["Script_Volume"],
            "only the script header is staged: {faulty}"
        );
        assert!(
            later
                .report
                .unmapped
                .iter()
                .any(|unmapped| matches!(unmapped.why, Why::WrongType { .. })),
            "{faulty}"
        );
        assert_eq!(
            later.report.notes,
            [
                "UserSetting.json holds a value of the wrong type, and NeeView loads nothing from a file it cannot deserialise; nothing from it is staged"
            ]
        );
        let mut profile = staged.clone();
        assert!(later.apply(&mut profile).is_noop(), "{faulty}");
        assert_eq!(
            (&profile.settings, &profile.keymap),
            (&staged.settings, &staged.keymap),
            "{faulty}"
        );
    }
}

#[test]
fn command_memento_faults_reject_the_settings_file_before_restore() {
    // Synthetic inputs derived from CommandElementMemento and
    // JsonCommandParameterConverter at the pinned NeeView 46.3 revision.
    for (memento, suffix) in [
        ("7", ""),
        (r#"{"ShortCutKey": false}"#, ".ShortCutKey"),
        (r#"{"TouchGesture": []}"#, ".TouchGesture"),
        (r#"{"MouseGesture": 1}"#, ".MouseGesture"),
        (r#"{"IsShowMessage": "yes"}"#, ".IsShowMessage"),
        (r#"{"Parameter": 7}"#, ".Parameter"),
        (r#"{"Parameter": {}}"#, ".Parameter"),
        (r#"{"Parameter": {"$type": null}}"#, ".Parameter"),
        (r#"{"Parameter": {"$type": "Foreign"}}"#, ".Parameter"),
        (
            r#"{"Parameter": {"IsReverse": true, "$type": "Reversible"}}"#,
            ".Parameter",
        ),
        (
            r#"{"Parameter": {"$type": "Reversible", "IsReverse": null}}"#,
            ".Parameter.IsReverse",
        ),
        (
            r#"{"Parameter": {"$type": "MoveSizePage", "Size": 2147483648}}"#,
            ".Parameter.Size",
        ),
        (r#"{"Parameter": {"Type": 7, "Value": {}}}"#, ".Parameter"),
        (
            r#"{"Parameter": {"Type": "Foreign", "Value": []}}"#,
            ".Parameter",
        ),
        (
            r#"{"Parameter": {"Type": null, "Value": {}, "Extra": 1}}"#,
            ".Parameter",
        ),
        (
            r#"{"Parameter": {"Type": "ExportImageAsCommandParameter", "Value": {"QualityLevel": "bad"}}}"#,
            ".Parameter.Value.QualityLevel",
        ),
        (
            r#"{"Parameter": {"Type": "MovePlaylsitItemInBookCommandParameter", "Value": {"IsLoop": 7}}}"#,
            ".Parameter.Value.IsLoop",
        ),
    ] {
        let document = format!(
            r#"{{ "Format": "NeeView/46.3.0", "Config": {{ "History": {{ "LimitSize": 100 }} }},
                "Commands": {{ "NextPage": {{ "ShortCutKey": "A" }}, "Foreign": {memento} }} }}"#
        );
        let profile = Profile::from_files([
            ("UserSetting.json".to_owned(), document.into_bytes()),
            (
                "History.json".to_owned(),
                br#"{ "Format": "NeeView.History/46.3.0", "Items": [{ "Path": "D:\\Book.zip" }] }"#
                    .to_vec(),
            ),
        ]);
        let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
        assert_eq!(plan.whole, Whole::default(), "{memento}");
        assert!(plan.settings.values.is_empty(), "{memento}");
        assert!(plan.keymap.commands.is_empty(), "{memento}");
        assert_eq!(plan.report.counts["history entries"], 1);
        assert_eq!(plan.report.unmapped.len(), 1, "{memento}");
        let fault = &plan.report.unmapped[0];
        assert_eq!(fault.at, format!("Commands.Foreign{suffix}"));
        assert!(matches!(fault.why, Why::WrongType { .. }), "{fault:?}");
    }
}

#[test]
fn a_command_rename_cannot_hide_a_malformed_legacy_memento() {
    let document = r#"{ "Format": "NeeView/45.3.0", "Config": { "History": { "LimitSize": 100 } },
        "Commands": { "AutoScrollOn": { "ShortCutKey": 17 }, "ToggleAutoScroll": { "ShortCutKey": "A" } } }"#;
    let profile =
        Profile::from_files([("UserSetting.json".to_owned(), document.as_bytes().to_vec())]);
    let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
    assert_eq!(plan.whole, Whole::default());
    assert!(plan.settings.values.is_empty());
    assert!(plan.keymap.commands.is_empty());
    assert_eq!(plan.report.unmapped.len(), 1);
    assert_eq!(
        plan.report.unmapped[0].at,
        "Commands.AutoScrollOn.ShortCutKey"
    );
    assert!(matches!(plan.report.unmapped[0].why, Why::WrongType { .. }));
}

#[test]
fn export_migration_uses_the_values_the_converter_reads() {
    for (parameter, quality, folder) in [
        (
            r#"{"$type": "ExportImageAs", "QualityLevel": "ignored", "Extra": 7}"#,
            0,
            "",
        ),
        (r#"{"$type": "ExportImageAs", "QualityLevel": 95}"#, 0, ""),
        (
            r#"{"Type": "ExportImageAsCommandParameter", "Value": {"QualityLevel": 90, "ExportFolder": "D:\\out"}}"#,
            90,
            r"D:\out",
        ),
    ] {
        let document = format!(
            r#"{{ "Format": "NeeView/45.3.0", "Commands": {{
                "NextPage": {{ "ShortCutKey": "A" }}, "ExportImageAs": {{ "Parameter": {parameter} }}
            }} }}"#
        );
        let profile = Profile::from_files([("UserSetting.json".to_owned(), document.into_bytes())]);
        let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
        assert!(plan.whole.settings && plan.whole.commands, "{parameter}");
        assert_eq!(plan.keymap.commands["NextPage"].binding.shortcut, "A");
        assert_eq!(
            plan.settings.values["Book.ExportImageParameter.QualityLevel"],
            quality
        );
        assert_eq!(
            plan.settings.values["Book.ExportImageParameter.ExportFolder"],
            folder,
        );
    }
}

#[test]
fn migration_treats_unknown_legacy_parameters_as_unset() {
    for class in [r#""Foreign""#, "null"] {
        let document = format!(
            r#"{{ "Format": "NeeView/40.4.0", "Commands": {{
            "TogglePageMode": {{ "ShortCutKey": "T", "Parameter": {{ "Type": {class}, "Value": {{}} }} }}
        }} }}"#
        );
        let plan = import(&[("UserSetting.json", &document)]);
        assert!(plan.whole.commands);
        let parameter = plan.keymap.commands["TogglePageMode"]
            .binding
            .parameter
            .as_ref()
            .unwrap();
        assert_eq!(parameter["IsLoop"], false, "{class}");
    }
}

#[test]
fn export_migration_cannot_hide_a_malformed_destination() {
    for quality in [r#""bad""#, "2147483648"] {
        let document = format!(
            r#"{{ "Format": "NeeView/45.3.0",
            "Config": {{ "Book": {{ "ExportImageParameter": {{ "QualityLevel": {quality} }} }} }},
            "Commands": {{ "ExportImageAs": {{ "Parameter": {{ "$type": "ExportImageAs" }} }} }} }}"#
        );
        let profile = Profile::from_files([("UserSetting.json".to_owned(), document.into_bytes())]);
        let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
        assert_eq!(plan.whole, Whole::default(), "{quality}");
        assert!(plan.report.unmapped.iter().any(|item| {
            item.at == "Config.Book.ExportImageParameter.QualityLevel"
                && matches!(item.why, Why::WrongType { .. })
        }));
    }
}

#[test]
fn an_invalid_parameter_keeps_diagnostics_for_unknown_members() {
    let plan = import(&[(
        "UserSetting.json",
        r#"{ "Format": "NeeView/46.3.0", "Commands": {
            "PrevPage": { "Parameter": { "$type": "Reversible", "IsReverse": 7, "Extra": 7 } }
        } }"#,
    )]);
    assert_eq!(plan.whole, Whole::default());
    let unmapped: Vec<_> = plan
        .report
        .unmapped
        .iter()
        .map(|item| (item.at.as_str(), &item.why))
        .collect();
    assert_eq!(
        unmapped,
        [
            (
                "Commands.PrevPage.Parameter.IsReverse",
                &Why::WrongType {
                    expected: "a boolean"
                }
            ),
            ("Commands.PrevPage.Parameter.Extra", &Why::UnknownKey),
        ]
    );
}

#[test]
fn a_command_memento_fault_keeps_independent_settings_diagnostics() {
    let plan = import(&[(
        "UserSetting.json",
        r#"{ "Format": "NeeView/46.3.0", "Config": 7,
            "Commands": { "NextPage": { "ShortCutKey": false, "Extra": 7 }, "Unknown": {} } }"#,
    )]);
    assert_eq!(plan.whole, Whole::default());
    assert_eq!(plan.report.unmapped.len(), 4);
    let unmapped: BTreeMap<_, _> = plan
        .report
        .unmapped
        .iter()
        .map(|item| (item.at.as_str(), &item.why))
        .collect();
    assert_eq!(unmapped.len(), 4);
    assert_eq!(
        unmapped["Config"],
        &Why::WrongType {
            expected: "an object"
        }
    );
    assert_eq!(
        unmapped["Commands.NextPage.ShortCutKey"],
        &Why::WrongType {
            expected: "a string"
        }
    );
    assert_eq!(unmapped["Commands.Unknown"], &Why::UnknownCommand);
    assert_eq!(unmapped["Commands.NextPage.Extra"], &Why::UnknownKey);
}

#[test]
fn valid_unknown_command_mementos_leave_the_rest_of_the_file_importable() {
    let document = r#"{ "Format": "NeeView/46.3.0", "Config": { "History": { "LimitSize": 100 } },
        "Commands": {
            "NextPage": { "ShortCutKey": "A" },
            "Foreign": { "IsShowMessage": null, "Parameter": null, "Extra": 7 },
            "ForeignNull": null,
            "ForeignClass": { "Parameter": { "Type": "Foreign", "Value": { "IsLoop": 7 } } },
            "ForeignNullClass": { "Parameter": { "Type": null, "Value": {} } },
            "ForeignModern": { "Parameter": { "$type": "ExportImageAs", "QualityLevel": "ignored" } },
            "ForeignEnum": { "Parameter": { "$type": "Toggle", "ToggleMode": null } },
            "ForeignInt": { "Parameter": { "$type": "MoveSizePage", "Size": 2147483647 } },
            "ForeignTypo": { "Parameter": { "Type": "MovePlaylsitItemInBookCommandParameter", "Value": { "IsLoop": true } } },
            "ExportImageAs": { "Parameter": { "$type": "ExportImageAs", "QualityLevel": "ignored" } }
        } }"#;
    let profile =
        Profile::from_files([("UserSetting.json".to_owned(), document.as_bytes().to_vec())]);
    let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
    assert!(plan.whole.settings && plan.whole.commands);
    assert_eq!(plan.settings.values["History.LimitSize"], 100);
    assert_eq!(plan.keymap.commands.len(), 1);
    assert_eq!(plan.keymap.commands["NextPage"].binding.shortcut, "A");
    let unmapped: Vec<_> = plan
        .report
        .unmapped
        .iter()
        .map(|item| (item.at.as_str(), &item.why))
        .collect();
    assert_eq!(
        unmapped,
        [
            ("Commands.Foreign", &Why::UnknownCommand),
            ("Commands.ForeignNull", &Why::UnknownCommand),
            ("Commands.ForeignClass", &Why::UnknownCommand),
            ("Commands.ForeignNullClass", &Why::UnknownCommand),
            ("Commands.ForeignModern", &Why::UnknownCommand),
            ("Commands.ForeignEnum", &Why::UnknownCommand),
            ("Commands.ForeignInt", &Why::UnknownCommand),
            ("Commands.ForeignTypo", &Why::UnknownCommand),
            (
                "Commands.ExportImageAs.Parameter.QualityLevel",
                &Why::IgnoredByUpstream
            ),
        ]
    );
}

#[test]
fn nulls_neeview_reads_as_unset_do_not_make_it_refuse_the_file() {
    let earlier = import(&[(
        "UserSetting.json",
        r#"{ "Format": "NeeView/46.3.0",
            "Config": { "History": { "LimitSize": 100 } },
            "Commands": { "NextPage": { "ShortCutKey": "A" } } }"#,
    )]);
    let mut profile = StagedProfile::default();
    earlier.apply(&mut profile);

    // A null memento, null members of one and a null drag action are all
    // "not set"; a null for a string setting is taken by .NET as well.
    let later = import(&[(
        "UserSetting.json",
        r#"{ "Format": "NeeView/46.3.0",
            "Config": { "History": { "LimitSize": 111 }, "System": { "Language": null } },
            "Commands": { "NextPage": { "ShortCutKey": null, "TouchGesture": null, "MouseGesture": null,
                                        "IsShowMessage": null, "Parameter": null },
                          "PrevPage": null,
                          "NextPage:1": null },
            "DragActions": { "Move": null } }"#,
    )]);
    assert_eq!(
        later.whole,
        Whole {
            settings: true,
            commands: true,
            drag_actions: true
        }
    );
    assert!(later.report.notes.is_empty(), "{:?}", later.report.notes);
    assert_eq!(
        later
            .report
            .unmapped
            .iter()
            .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
            .collect::<Vec<_>>(),
        [("Config.System.Language", Why::NullReference)]
    );
    let text = later.report.to_string();
    assert!(
        text.contains("Config.System.Language = null: null where NeeView declares none"),
        "{text}"
    );
    later.apply(&mut profile);
    assert_eq!(profile.settings["History.LimitSize"], json!(111));
    assert_eq!(
        shortcuts(&profile),
        [("NextPage:1", "")],
        "the null bindings are the defaults; the clone still exists"
    );

    // Null for a value type is another matter: .NET cannot read it.
    let refused = import(&[(
        "UserSetting.json",
        r#"{ "Format": "NeeView/46.3.0", "Config": { "History": { "LimitSize": null } } }"#,
    )]);
    assert_eq!(refused.whole, Whole::default());
}

#[test]
fn a_null_enumeration_reads_as_its_zero_member() {
    let profile = Profile::from_files([(
        "UserSetting.json".to_owned(),
        br#"{ "Format": "NeeView/46.3.0",
            "Config": { "Book": { "Orientation": null }, "History": { "LimitSize": 111 } } }"#
            .to_vec(),
    )]);
    let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
    assert!(plan.whole.settings, "{:?}", plan.report.notes);
    assert_eq!(plan.settings.values["History.LimitSize"], json!(111));
    assert_eq!(
        plan.settings.values["Book.Orientation"],
        json!("Horizontal")
    );
    assert_eq!(
        plan.report
            .unmapped
            .iter()
            .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
            .collect::<Vec<_>>(),
        [(
            "Config.Book.Orientation",
            Why::UnknownEnumValue {
                fallback: "Horizontal".to_owned()
            }
        )]
    );
}

#[test]
fn a_null_memento_leaves_an_earlier_binding_alone() {
    let earlier = import(&[
        (
            "UserSetting.json",
            r#"{ "Format": "NeeView/46.3.0",
                "Commands": { "NextPage": { "ShortCutKey": "A" },
                              "NextPage:1": { "ShortCutKey": "F7" },
                              "Script_Volume": { "ShortCutKey": "F9" } },
                "DragActions": { "Move": { "MouseButton": "MiddleButton" } } }"#,
        ),
        ("Scripts\\Volume.nvjs", "// @shortcutkey F1"),
    ]);
    let mut profile = StagedProfile::default();
    earlier.apply(&mut profile);
    let staged = profile.clone();

    let nulls = import(&[
        (
            "UserSetting.json",
            r#"{ "Format": "NeeView/46.3.0",
                "Commands": { "NextPage": null, "NextPage:1": null, "Script_Volume": null,
                              "PrevPage": null, "PrevPage:1": null, "Script_Mute": null },
                "DragActions": { "Move": null } }"#,
        ),
        ("Scripts\\Volume.nvjs", "// @shortcutkey F1"),
        ("Scripts\\Mute.nvjs", "// @shortcutkey F2"),
    ]);
    assert!(nulls.whole.commands && nulls.whole.drag_actions);
    let report = nulls.apply(&mut profile);
    assert_eq!(
        shortcuts(&profile),
        [
            ("NextPage", "A"),
            ("NextPage:1", "F7"),
            ("PrevPage:1", ""),
            ("Script_Mute", "F2"),
            ("Script_Volume", "F9")
        ],
        "what was bound stays bound; a clone and a script command that were not there are created"
    );
    assert_eq!(profile.keymap.drag_actions, staged.keymap.drag_actions);
    // Two commands were created and one script file is new.
    assert_eq!(report.bindings_changed, 3);
    assert!(nulls.apply(&mut profile).is_noop());

    // Leaving the entries out is what resets them.
    let omitted = import(&[
        (
            "UserSetting.json",
            r#"{ "Format": "NeeView/46.3.0", "Commands": {}, "DragActions": {} }"#,
        ),
        ("Scripts\\Volume.nvjs", "// @shortcutkey F1"),
        ("Scripts\\Mute.nvjs", "// @shortcutkey F2"),
    ]);
    omitted.apply(&mut profile);
    assert_eq!(
        shortcuts(&profile),
        [("Script_Mute", "F2"), ("Script_Volume", "F1")]
    );
    assert!(profile.keymap.drag_actions.is_empty());
}

#[test]
fn a_script_folder_read_again_keeps_the_bindings_the_user_set() {
    let earlier = import(&[
        (
            "UserSetting.json",
            r#"{ "Format": "NeeView/46.3.0",
                "Commands": { "Script_Volume": { "ShortCutKey": "F9" },
                              "Script_Volume:1": { "ShortCutKey": "F7" },
                              "Script_Tagged": { "Parameter": { "$type": "Script", "Argument": "mine" } },
                              "Script_Checked": { "Parameter": { "$type": "Script", "IsChecked": true } } } }"#,
        ),
        ("Scripts\\Volume.nvjs", "// @shortcutkey F1\n// @args up"),
        ("Scripts\\Mute.nvjs", "// @shortcutkey F2"),
        (
            "Scripts\\Tagged.nvjs",
            "// @shortcutkey F3\n// @args theirs",
        ),
        ("Scripts\\Checked.nvjs", "// @args up"),
    ]);
    let mut profile = StagedProfile::default();
    earlier.apply(&mut profile);
    assert_eq!(
        shortcuts(&profile),
        [
            ("Script_Checked", ""),
            ("Script_Mute", "F2"),
            ("Script_Tagged", "F3"),
            ("Script_Volume", "F9"),
            ("Script_Volume:1", "F7")
        ]
    );

    // The same scripts with new headers, and one more, without settings.
    let scripts_only = import(&[
        ("Scripts\\Volume.nvjs", "// @shortcutkey F5\n// @args down"),
        ("Scripts\\Mute.nvjs", "// @shortcutkey F6"),
        ("Scripts\\Tagged.nvjs", "// @shortcutkey F8\n// @args other"),
        ("Scripts\\Checked.nvjs", "// @args down"),
        ("Scripts\\Extra.nvjs", "// @shortcutkey F4"),
    ]);
    assert_eq!(scripts_only.whole, Whole::default());
    let report = scripts_only.apply(&mut profile);
    assert_eq!(
        shortcuts(&profile),
        [
            ("Script_Checked", ""),
            ("Script_Extra", "F4"),
            ("Script_Mute", "F6"),
            ("Script_Tagged", "F8"),
            ("Script_Volume", "F9"),
            ("Script_Volume:1", "F7")
        ],
        "a shortcut the user set outlives a new header; an untouched one follows it"
    );
    let parameter = |command: &str, property: &str| {
        profile.keymap.commands[command]
            .binding
            .parameter
            .as_ref()
            .unwrap()[property]
            .clone()
    };
    assert_eq!(
        [
            "Script_Volume",
            "Script_Volume:1",
            "Script_Tagged",
            "Script_Checked"
        ]
        .map(|command| parameter(command, "Argument")),
        [json!("down"), json!("down"), json!("mine"), json!("down")],
        "the argument follows the header on its own terms, on a clone too"
    );
    assert_eq!(
        parameter("Script_Checked", "IsChecked"),
        json!(true),
        "and whatever else the user set in the parameter stays"
    );
    // Five commands changed, one was added, and one script file is new.
    assert_eq!((report.settings_changed, report.bindings_changed), (0, 7));
    assert!(scripts_only.apply(&mut profile).is_noop());
}

#[test]
fn a_later_backup_updates_what_moved_and_a_new_mapping_resolves_in_place() {
    let mut profile = StagedProfile::default();
    current_plan(&no_map()).apply(&mut profile);

    let history = fs::read_to_string(fixture("neeview-46.3").join("History.json")).unwrap();
    let read_on = history
        .replace(
            "2026-08-14T22:31:07.4120000+09:00",
            "2026-08-20T07:00:00.0000000+09:00",
        )
        .replace("\"Page\": \"012.jpg\"", "\"Page\": \"040.jpg\"");
    let bookmark = fs::read_to_string(fixture("neeview-46.3").join("Bookmark.json"))
        .unwrap()
        .replace("\"Page\": \"012.jpg\"", "\"Page\": \"040.jpg\"");
    let mut map = no_map();
    map.add_rule(r"E:\=/mnt/e").unwrap();
    let later = dry_run(
        &profile_with(&[("History.json", &read_on), ("Bookmark.json", &bookmark)]),
        schema(),
        &map,
        None,
    )
    .unwrap();

    let report = later.apply(&mut profile);
    assert!(!report.library.source_seen);
    let books = report.library.tallies[&RecordKind::Book];
    assert_eq!(
        (
            books.inserted,
            books.updated,
            books.unchanged,
            books.conflicts
        ),
        (0, 1, 5, 0)
    );
    assert_eq!(report.library.tallies[&RecordKind::Location].updated, 1);
    assert_eq!(report.library.tallies[&RecordKind::Bookmark].unchanged, 4);
    assert_eq!(
        profile.library.records.books[&key(r"D:\Manga\Vol 02.zip")]
            .setting
            .page,
        "040.jpg"
    );
    assert_eq!(
        profile.library.records.locations[&key(r"E:\Downloads\loose.zip")].resolution,
        Resolution::Mapped("/mnt/e/Downloads/loose.zip".into())
    );
    assert_eq!(profile.library.sources.len(), 2);
}

#[test]
fn legacy_profile_is_brought_up_to_46_3() {
    let plan = dry_run(
        &Profile::open(&fixture("neeview-legacy")).unwrap(),
        schema(),
        &no_map(),
        None,
    )
    .unwrap();
    let values = &plan.settings.values;
    assert_eq!(values["System.Language"], json!("ja"));
    assert_eq!(values["BookSetting.SortMode"], json!("Entry"));
    assert_eq!(
        values["Command.IsReversePageMoveHorizontalWheel"],
        json!(true)
    );
    assert_eq!(
        values["WindowTitle.WindowTitleFormat1"],
        json!("{Book} ({Page}{Part: (#)} / {PageMax})")
    );
    for section in ["Bookshelf", "Bookmark", "PageList", "History"] {
        assert_eq!(
            values[&format!("{section}.IsVisibleItemsCount")],
            json!(true)
        );
    }

    let unmapped: Vec<_> = plan
        .report
        .unmapped
        .iter()
        .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
        .collect();
    assert_eq!(
        unmapped,
        [
            ("Config.Pagemark", Why::IgnoredByUpstream),
            ("Config.Mystery", Why::UnknownKey),
            ("Commands.ToggleVisibleTitleBar", Why::UnknownCommand),
        ]
    );
    assert_eq!(
        plan.search_histories.get("SearchHistory"),
        Some(&vec!["vol".to_owned()])
    );

    let commands = &plan.keymap.commands;
    assert_eq!(
        commands["ToggleVisiblePlaylist"].binding.shortcut,
        "Ctrl+Alt+M"
    );
    assert!(
        !commands.contains_key("ToggleMainViewFloating"),
        "F12 is the 46.3 default"
    );
    assert_eq!(
        commands["PrevPage"].binding.parameter.as_ref().unwrap()["IsReverse"],
        json!(false)
    );
}

#[test]
fn legacy_library_files_are_converted_through_their_retired_members() {
    let plan = dry_run(
        &Profile::open(&fixture("neeview-legacy")).unwrap(),
        schema(),
        &no_map(),
        None,
    )
    .unwrap();
    let records = &plan.records;

    let first = &records.books[&key(r"D:\Manga\Vol 01.zip")];
    assert_eq!(
        (first.setting.page.as_str(), first.setting.page_mode),
        ("030.jpg", PageMode::WidePage)
    );
    assert!(!first.setting.wide_page, "an explicit legacy value is kept");
    assert!(
        plan.report
            .notes
            .iter()
            .any(|note| note.contains("legacy book records with wide-page support off: 1"))
    );

    let list_book = &records.books[&key(r"D:\Lists\reading.nvpls")];
    assert!(
        !list_book.setting.recursive_folder,
        "playlist books lose recursion before 42.0.6"
    );
    let unsettled = &records.books[&key(r"D:\Manga\Unsettled.zip")];
    assert_eq!(
        unsettled.setting,
        BookSetting::default(),
        "no stored settings: the configured default"
    );
    let bookmarked = &records.books[&key(r"D:\Manga\Vol 03.zip")];
    assert_eq!(
        (bookmarked.setting.page.as_str(), bookmarked.last_access),
        ("002.jpg", None)
    );

    assert_eq!(
        records.folders[&key(r"D:\Manga")].order.as_deref(),
        Some("TimeStamp")
    );
    assert_eq!(records.quick_access.len(), 1);
    let folder = &records.bookmark_folders[&vec!["Manga".to_owned()]];
    assert_eq!(
        folder.entry_time,
        records
            .bookmarks
            .values()
            .filter_map(|bookmark| bookmark.entry_time)
            .max()
    );

    let marks: Vec<_> = records.playlists["Pagemark.nvpls"]
        .iter()
        .map(|item| (item.target.0.as_str(), item.name.as_deref()))
        .collect();
    assert_eq!(
        marks,
        [
            (r"D:\Manga\Vol 01.zip\005.jpg", Some("the reveal")),
            (r"D:\Manga\Vol 01.zip\ch2\001.jpg", None)
        ]
    );
    assert_eq!(records.playlists["Old.nvpls"].len(), 2);
    assert!(
        plan.report
            .notes
            .iter()
            .any(|note| note.contains("written before 44.0"))
    );

    let mut profile = StagedProfile::default();
    plan.apply(&mut profile);
    assert!(plan.apply(&mut profile).is_noop());
}

#[test]
fn files_that_disagree_are_reported_and_resolved_as_neeview_would() {
    let history = json!({ "Format": "NeeView.History/46.3.0", "Items": [
        { "Path": "D:\\a.zip", "LastAccessTime": "2026-01-01T00:00:00+09:00", "Page": "001.jpg", "Props": "IsWide" },
        { "Path": "d:\\a.zip\\", "LastAccessTime": "2026-02-01T00:00:00+09:00", "Page": "005.jpg", "Props": "IsWide" },
        { "LastAccessTime": "2026-02-01T00:00:00+09:00" },
        { "Path": "D:\\b.zip", "LastAccessTime": "2026-02-01T00:00:00", "Page": "", "Props": "IsWide Sort=Sideways" }
    ]});
    let bookmark = json!({ "Format": "NeeView.Bookmark/46.3.0", "Nodes": { "Children": [
        { "Path": "D:\\a.zip", "Page": "009.jpg", "Props": "IsWide" },
        { "Name": "Twice", "Children": [] },
        { "Name": "Twice", "Children": [{ "Name": "no path" }] }
    ]}});
    let folders = json!({ "Format": "NeeView.Folders/46.3.0", "Folders": [
        { "Place": "D:\\x" }, { "Place": "d:\\x\\" }, { "Place": " " }
    ]});
    let quick = json!({ "Format": "NeeView.QuickAccess/46.3.0", "Items": [
        { "Name": "Twice", "Children": [] }, { "Name": "Twice", "Children": [{ "Name": "no path" }] }, { "Path": "relative\\place" }
    ]});
    let playlist = json!({ "Format": "NeeView.Playlist/3.0.0", "Items": [{ "Path": "D:\\a.zip\\001.jpg" }, { "Path": "" }] });
    let pagemark = json!({ "Format": "NeeView.Pagemark/38.0.0", "Nodes": { "Children": [{ "Path": "", "EntryName": "x" }] } });
    let profile = Profile::from_files([
        ("History.json".to_owned(), history.to_string().into_bytes()),
        (
            "Bookmark.json".to_owned(),
            bookmark.to_string().into_bytes(),
        ),
        ("Foldres.json".to_owned(), folders.to_string().into_bytes()),
        ("QuicAccess.json".to_owned(), quick.to_string().into_bytes()),
        (
            "Playlists\\Pagemark.nvpls".to_owned(),
            playlist.to_string().into_bytes(),
        ),
        (
            "Pagemark.json".to_owned(),
            pagemark.to_string().into_bytes(),
        ),
    ]);
    let plan = dry_run(&profile, &mini_schema(), &no_map(), None).unwrap();

    let book = &plan.records.books[&key(r"D:\a.zip")];
    assert_eq!(
        book.setting.page, "009.jpg",
        "the bookmark loads last and wins"
    );
    assert_eq!(
        book.last_access,
        Some(Timestamp(17_698_716_000_000_000)),
        "the newer history entry is kept"
    );

    let conflicts: Vec<_> = plan
        .report
        .conflicts
        .iter()
        .map(|conflict| (conflict.file.as_str(), conflict.at.as_str()))
        .collect();
    assert_eq!(
        conflicts,
        [
            ("History.json", "Items[1]"),
            ("Foldres.json", "Folders[1]"),
            ("History.json, Bookmark.json", "Nodes.Children[0]"),
            ("Bookmark.json", "Nodes.Children[2]"),
            ("QuicAccess.json", "Items[1]"),
            ("Pagemark.json", "Nodes"),
        ]
    );
    let unmapped: Vec<_> = plan
        .report
        .unmapped
        .iter()
        .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
        .collect();
    assert_eq!(
        unmapped,
        [
            ("Items[2]", Why::EmptyTarget),
            ("Items[3].LastAccessTime", Why::NoUtcOffset),
            (
                "Items[3] Props",
                Why::UnknownEnumValue {
                    fallback: "FileName".into()
                }
            ),
            ("Folders[2]", Why::EmptyTarget),
            ("Nodes.Children[2].Children[0]", Why::EmptyTarget),
            ("Items[1].Children[0]", Why::EmptyTarget),
            ("Items[1]", Why::EmptyTarget),
        ]
    );
    assert_eq!(plan.report.unresolvable, [r"relative\place"]);
    assert!(
        plan.report
            .notes
            .iter()
            .any(|note| note.contains("newer than 2.0.1"))
    );
    assert_eq!(
        plan.records.playlists["Pagemark.nvpls"].len(),
        1,
        "an existing page-mark playlist is not converted over"
    );
}

#[test]
fn page_marks_keep_the_files_spelling_and_unusable_ones_are_reported() {
    let pagemark = json!({ "Format": "NeeView.Pagemark/38.0.0", "Nodes": { "Children": [
        { "Path": "\\\\NAS\\Comics\\Album.zip\\", "EntryName": "/001.jpg" },
        { "Path": "D:\\book.zip" },
        { "Path": "bookmark:x", "EntryName": "001.jpg" },
        { "EntryName": "orphan.jpg" }
    ]}});
    let profile = Profile::from_files([(
        "Pagemark.json".to_owned(),
        pagemark.to_string().into_bytes(),
    )]);
    let plan = dry_run(&profile, &mini_schema(), &no_map(), None).unwrap();
    let marks: Vec<_> = plan.records.playlists["Pagemark.nvpls"]
        .iter()
        .map(|item| item.target.0.as_str())
        .collect();
    assert_eq!(marks, [r"\\nas\comics\Album.zip\001.jpg", r"D:\book.zip"]);
    assert_eq!(
        plan.records.locations[&key(r"\\nas\comics\Album.zip\001.jpg")].original,
        r"\\NAS\Comics\Album.zip\001.jpg",
        "the spelling in the file, not the normalised key"
    );
    assert_eq!(plan.report.counts["page marks"], 2);
    assert_eq!(plan.report.unmapped.len(), 2);
}

#[test]
fn a_children_member_that_is_not_a_list_is_reported_in_every_tree() {
    let bookmark = json!({ "Format": "NeeView.Bookmark/46.3.0", "Nodes": { "Children": [
        { "Path": "D:\\a.zip", "Children": {} }
    ]}});
    let quick = json!({ "Format": "NeeView.QuickAccess/46.3.0", "Items": [
        { "Path": "D:\\Manga", "Children": 3 }
    ]});
    let pagemark = json!({ "Format": "NeeView.Pagemark/38.0.0", "Nodes": { "Children": [
        { "Path": "D:\\a.zip", "EntryName": "001.jpg", "Children": "none" }
    ]}});
    let profile = Profile::from_files([
        (
            "Bookmark.json".to_owned(),
            bookmark.to_string().into_bytes(),
        ),
        ("QuicAccess.json".to_owned(), quick.to_string().into_bytes()),
        (
            "Pagemark.json".to_owned(),
            pagemark.to_string().into_bytes(),
        ),
    ]);
    let plan = dry_run(&profile, &mini_schema(), &no_map(), None).unwrap();
    let found: Vec<_> = plan
        .report
        .unmapped
        .iter()
        .map(|unmapped| {
            (
                unmapped.file.as_str(),
                unmapped.at.as_str(),
                unmapped.why.clone(),
            )
        })
        .collect();
    let list = Why::WrongType { expected: "a list" };
    assert_eq!(
        found,
        [
            ("Bookmark.json", "Nodes.Children[0].Children", list.clone()),
            ("QuicAccess.json", "Items[0].Children", list.clone()),
            ("Pagemark.json", "Nodes.Children[0].Children", list),
        ]
    );
    assert_eq!(plan.records.bookmarks.len(), 1);
}

#[test]
fn a_file_neeview_would_refuse_stops_the_import_and_names_the_file() {
    let broken = dry_run(
        &profile_with(&[("History.json", "{ not json")]),
        schema(),
        &no_map(),
        None,
    )
    .unwrap_err();
    assert!(
        matches!(&broken, ImportError::Json { file, .. } if file == "History.json"),
        "{broken}"
    );

    for (file, text) in [
        ("UserSetting.json", r#"{ "Config": {} }"#),
        ("UserSetting.json", r#"[]"#),
        ("History.json", r#"{ "Format": "NeeView.Bookmark/46.3.0" }"#),
        ("Bookmark.json", r#"{ "Format": "NeeView.Bookmark/x.y" }"#),
        ("Foldres.json", r#"{ "Format": 46 }"#),
        (
            "QuicAccess.json",
            r#"{ "Format": "NeeView.Folders/46.3.0" }"#,
        ),
        (
            "Playlists\\Default.nvpls",
            r#"{ "Format": null, "Items": [] }"#,
        ),
        (
            "Playlists\\Default.nvpls",
            r#"{ "Format": "NeeView.Playlist/2.x" }"#,
        ),
        ("Pagemark.json", r#"{ "Format": "NeeView/38.0.0" }"#),
    ] {
        let error = dry_run(&profile_with(&[(file, text)]), schema(), &no_map(), None).unwrap_err();
        let expected = file.replace('\\', "/");
        assert!(
            matches!(&error, ImportError::Format { file, .. } if *file == expected),
            "{error}"
        );
        assert!(error.to_string().starts_with(&expected));
    }
}

#[test]
fn hand_edited_json_and_moved_save_files_are_noted() {
    let setting = r#"{
        // edited by hand
        "Format": "NeeView/46.3.0",
        "Config": { "History": { "HistoryFilePath": "D:\\Sync\\History.json", }, },
    }"#;
    let profile =
        Profile::from_files([("UserSetting.json".to_owned(), setting.as_bytes().to_vec())]);
    let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
    assert!(plan.report.files[0].hand_edited);
    assert_eq!(
        plan.report.notes,
        [
            r"History.HistoryFilePath keeps History.json at D:\Sync\History.json; only what is inside the profile was read"
        ]
    );
    let text = plan.report.to_string();
    assert!(
        text.contains("UserSetting.json: NeeView/46.3.0 (hand-edited JSON)"),
        "{text}"
    );
    assert!(
        text.contains("Note: History.HistoryFilePath keeps"),
        "{text}"
    );
}

#[test]
fn a_script_bound_only_by_its_header_is_staged_without_user_settings() {
    let profile = Profile::from_files([(
        "Scripts\\Volume.nvjs".to_owned(),
        b"// @shortcutkey F1".to_vec(),
    )]);
    let plan = dry_run(&profile, &mini_schema(), &no_map(), None).unwrap();
    assert_eq!(
        Vec::from_iter(plan.keymap.scripts.iter().cloned()),
        [Script {
            name: "Volume".into(),
            event: false
        }]
    );
    assert!(plan.settings.values.is_empty());
    let staged = &plan.keymap.commands["Script_Volume"];
    assert_eq!(
        staged.origin,
        Origin::Script {
            script: "Volume".into(),
            number: 0
        }
    );
    assert_eq!(staged.binding.shortcut, "F1");
}

#[test]
fn a_utf_32_script_header_binds_its_command() {
    let script = |mark: &[u8], unit: fn(u32) -> [u8; 4]| {
        let mut bytes = mark.to_vec();
        bytes.extend(
            "// @shortcutkey Ctrl+F2\r\n"
                .chars()
                .flat_map(|character| unit(u32::from(character))),
        );
        bytes
    };
    let profile = Profile::from_files([
        (
            "Scripts\\Little.nvjs".to_owned(),
            script(&[0xFF, 0xFE, 0x00, 0x00], u32::to_le_bytes),
        ),
        (
            "Scripts\\Big.nvjs".to_owned(),
            script(&[0x00, 0x00, 0xFE, 0xFF], u32::to_be_bytes),
        ),
    ]);
    let plan = dry_run(&profile, &mini_schema(), &no_map(), None).unwrap();
    for command in ["Script_Little", "Script_Big"] {
        assert_eq!(
            plan.keymap.commands[command].binding.shortcut, "Ctrl+F2",
            "{command}"
        );
    }
}

#[test]
fn malformed_tables_and_lists_are_reported_not_skipped() {
    let setting = json!({ "Format": "NeeView/39.5.0", "Config": 7, "Commands": "x" });
    let history = json!({ "Format": "NeeView.History/38.3.0", "Items": [42, { "Path": "D:\\a.zip" }], "Books": "none" });
    let bookmark = json!({ "Format": "NeeView.Bookmark/46.3.0", "Nodes": { "Children": { "Path": "D:\\a.zip" } } });
    let folders = json!({ "Format": "NeeView.Folders/46.3.0", "Folders": [null] });
    let playlist = json!({ "Format": "NeeView.Playlist/2.0.1", "Items": {} });
    let broken =
        json!({ "Format": "NeeView.Playlist/2.0.1", "Items": [{ "Path": "D:\\a.zip" }, 7] });
    let profile = Profile::from_files([
        (
            "UserSetting.json".to_owned(),
            setting.to_string().into_bytes(),
        ),
        ("History.json".to_owned(), history.to_string().into_bytes()),
        (
            "Bookmark.json".to_owned(),
            bookmark.to_string().into_bytes(),
        ),
        ("Foldres.json".to_owned(), folders.to_string().into_bytes()),
        (
            "Playlists\\Default.nvpls".to_owned(),
            playlist.to_string().into_bytes(),
        ),
        (
            "Playlists\\Broken.nvpls".to_owned(),
            broken.to_string().into_bytes(),
        ),
    ]);
    let plan = dry_run(&profile, &mini_schema(), &no_map(), None).unwrap();
    assert!(
        plan.records.playlists.is_empty(),
        "a playlist NeeView cannot read stages nothing"
    );
    let found: Vec<_> = plan
        .report
        .unmapped
        .iter()
        .map(|unmapped| {
            (
                unmapped.file.as_str(),
                unmapped.at.as_str(),
                unmapped.why.clone(),
            )
        })
        .collect();
    let object = Why::WrongType {
        expected: "an object",
    };
    let list = Why::WrongType { expected: "a list" };
    assert_eq!(
        found,
        [
            ("UserSetting.json", "Config", object.clone()),
            ("UserSetting.json", "Commands", object.clone()),
            ("History.json", "Books", list.clone()),
            ("History.json", "Items[0]", object.clone()),
            ("Foldres.json", "Folders[0]", object),
            ("Bookmark.json", "Nodes.Children", list.clone()),
            (
                "Playlists/Broken.nvpls",
                "Items[1]",
                Why::WrongType {
                    expected: "an object"
                }
            ),
            ("Playlists/Default.nvpls", "Items", list),
        ]
    );
    assert_eq!(plan.report.counts["history entries"], 1);
}

#[test]
fn the_report_prints_every_section() {
    let history = json!({ "Format": "NeeView.History/46.3.0", "Items": [
        { "Path": "D:\\a.zip", "Page": "", "Props": "Shiny" }, { "Path": "D:\\a.zip" }, { "Path": "loose" }
    ]});
    let mut map = no_map();
    map.add_rule(r"D:\=/mnt/d").unwrap();
    let profile =
        Profile::from_files([("History.json".to_owned(), history.to_string().into_bytes())]);
    let plan = dry_run(&profile, &mini_schema(), &map, Some(&Disk(&[]))).unwrap();
    let text = plan.report.to_string();
    for line in [
        "Files read: 1",
        "  History.json: NeeView.History/46.3.0",
        "  history entries: 2",
        "Unmapped values: 1",
        "  History.json Items[0] Props = \"Shiny\": not a NeeView 46.3 property",
        "Conflicts: 1",
        "Unresolved Windows roots: 0",
        "Unresolvable locations: 1",
        "  loose",
        "Mapped but not found: 1",
        "  D:\\a.zip -> /mnt/d/a.zip",
    ] {
        assert!(text.contains(line), "missing {line:?} in:\n{text}");
    }
}

#[test]
fn the_slider_section_is_staged_and_read_as_native_slider_settings() {
    use lt_core::slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction};
    use lt_settings::native::SliderSettings;

    let plan_for = |slider: &str| {
        let text =
            format!(r#"{{ "Format": "NeeView/46.3.0", "Config": {{ "Slider": {slider} }} }}"#);
        let profile = Profile::from_files([("UserSetting.json".to_owned(), text.into_bytes())]);
        dry_run(&profile, schema(), &no_map(), None).unwrap()
    };

    // NeeView writes only what differs from its defaults, so a profile that
    // names no `Slider` keeps the defaults.
    assert_eq!(plan_for("{}").settings.slider(), SliderSettings::default());

    // Every key `SliderConfig` serialises, spelled as upstream writes it.
    let plan = plan_for(
        r#"{ "IsEnabled": false, "IsHidePageSlider": true,
             "IsHidePageSliderInAutoHideMode": false, "IsVisiblePlaylistMark": false,
             "Thickness": 40.123456789, "Opacity": 0.5, "SliderIndexLayout": "Left",
             "SliderDirection": "LeftToRight", "IsSliderLinkedFilmStrip": false,
             "IsSyncPageMode": true, "MouseWheelAction": "CommandDependent" }"#,
    );
    assert!(
        plan.report.unmapped.is_empty(),
        "{:?}",
        plan.report.unmapped
    );
    assert_eq!(
        plan.settings.slider(),
        SliderSettings {
            is_enabled: false,
            // NeeView's setter rounds to five places.
            thickness: 40.12346,
            index_layout: SliderIndexLayout::Left,
            direction: SliderDirection::LeftToRight,
            is_sync_page_mode: true,
            mouse_wheel_action: SliderMouseWheelAction::CommandDependent,
            is_linked_film_strip: false,
            is_hide_page_slider: true,
            is_hide_page_slider_in_auto_hide_mode: false,
            opacity: 0.5,
        }
    );
    // Every key also stays staged under its NeeView path, including the one
    // with no native setting.
    for (path, value) in [
        ("Slider.IsHidePageSlider", json!(true)),
        ("Slider.IsHidePageSliderInAutoHideMode", json!(false)),
        ("Slider.IsVisiblePlaylistMark", json!(false)),
        ("Slider.Opacity", json!(0.5)),
    ] {
        assert_eq!(plan.settings.values[path], value, "{path}");
    }

    // The other members of each enumeration.
    let plan = plan_for(
        r#"{ "SliderIndexLayout": "None", "SliderDirection": "RightToLeft",
             "MouseWheelAction": "MovePage", "Thickness": 30 }"#,
    );
    let slider = plan.settings.slider();
    assert_eq!(slider.index_layout, SliderIndexLayout::None);
    assert_eq!(slider.direction, SliderDirection::RightToLeft);
    assert_eq!(slider.mouse_wheel_action, SliderMouseWheelAction::MovePage);
    assert_eq!(slider.thickness, 30.0);
    let plan =
        plan_for(r#"{ "SliderIndexLayout": "Right", "SliderDirection": "SyncBookReadDirection" }"#);
    assert_eq!(plan.settings.slider(), SliderSettings::default());

    // `Thickness` is clamped as upstream's setter clamps it.
    for (given, taken) in [("3", 15.0), ("90.5", 50.0), ("15", 15.0), ("50", 50.0)] {
        let plan = plan_for(&format!(r#"{{ "Thickness": {given} }}"#));
        assert_eq!(plan.settings.slider().thickness, taken, "{given}");
    }
    // `Opacity` is rounded as upstream's setter rounds it, and kept within the
    // range its settings page offers.
    for (given, taken) in [
        ("0.123456789", 0.12346),
        ("1.5", 1.0),
        ("-2", 0.0),
        ("1", 1.0),
    ] {
        let plan = plan_for(&format!(r#"{{ "Opacity": {given} }}"#));
        assert_eq!(plan.settings.slider().opacity, taken, "{given}");
    }

    // A member outside an enumeration reads as its zero member, as upstream's
    // converter reads it, and is reported.
    let plan = plan_for(
        r#"{ "SliderIndexLayout": "Top", "SliderDirection": "Up", "MouseWheelAction": "Zoom" }"#,
    );
    let slider = plan.settings.slider();
    assert_eq!(slider.index_layout, SliderIndexLayout::None);
    assert_eq!(slider.direction, SliderDirection::LeftToRight);
    assert_eq!(slider.mouse_wheel_action, SliderMouseWheelAction::MovePage);
    assert_eq!(plan.report.unmapped.len(), 3);

    // A value of the wrong type is reported and leaves the default.
    let plan = plan_for(r#"{ "Thickness": "thick", "IsEnabled": 0 }"#);
    assert_eq!(plan.settings.slider(), SliderSettings::default());
    assert_eq!(plan.report.unmapped.len(), 2);

    // The key NeeView 38 retired forwards to its successor.
    let profile = Profile::from_files([(
        "UserSetting.json".to_owned(),
        br#"{ "Format": "NeeView/37.0.0", "Config": { "Slider": { "IsHidePageSliderInFullscreen": false } } }"#
            .to_vec(),
    )]);
    let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
    assert_eq!(
        plan.settings.values["Slider.IsHidePageSliderInAutoHideMode"],
        json!(false)
    );
}

#[test]
fn cache_binaries_and_windows_features_are_explicitly_declined_never_dropped_silently() {
    let entries = vec![
        (
            "UserSetting.json".to_owned(),
            br#"{
                "Format": "NeeView/46.3.0",
                "Config": {
                    "Susie": { "IsEnabled": true },
                    "Image": { "Standard": { "UseWicInformation": true } },
                    "Archive": { "SevenZip": { "X64DllPath": "C:\\Tools\\7z.dll" } },
                    "Thumbnail": { "ThumbnailCacheFilePath": "C:\\NeeView\\Cache.db" }
                },
                "DragActions": {
                    "Move": { "Parameter": { "$type": "Move", "IsInertiaEnabled": true } },
                    "ScaleSlider": { "Parameter": { "$type": "Sensitive", "Sensitivity": 1.25 } },
                    "MoveScale": { "Parameter": { "$type": "MoveScale", "Sensitivity": 0.9, "IsInertiaEnabled": false } }
                },
                "ContextMenu": { "Children": [] },
                "SusiePlugins": { "ifjpeg.spi": { "IsEnabled": true } }
            }"#
            .to_vec(),
        ),
        (
            "History.json".to_owned(),
            br#"{
                "Format": "NeeView.History/46.3.0",
                "Items": [],
                "BookshelfSearchHistory": ["alpha", "beta", "alpha"],
                "BookmarkSearchHistory": ["fav"]
            }"#
            .to_vec(),
        ),
        ("Cache.db".to_owned(), b"NOT_READ_BINARY_CACHE".to_vec()),
        (
            r"Plugins\ifjpeg.spi".to_owned(),
            b"MZ_FAKE_SUSIE_BINARY".to_vec(),
        ),
    ];
    let profile = Profile::from_zip(backup_zip(&entries)).unwrap();
    assert!(profile.file("Cache.db").is_none());
    assert!(profile.file("Plugins/ifjpeg.spi").is_none());

    let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
    assert!(plan.report.unmapped.is_empty());
    assert_eq!(plan.keymap.drag_actions.len(), 3);
    assert_eq!(
        plan.search_histories["BookshelfSearchHistory"],
        vec!["alpha", "beta"]
    );
    assert_eq!(plan.search_histories["BookmarkSearchHistory"], vec!["fav"]);

    let declined: Vec<_> = plan
        .report
        .declined
        .iter()
        .map(|item| (item.at.as_str(), item.category))
        .collect();
    assert_eq!(
        declined,
        [
            ("Config.Susie.IsEnabled", DeclineCategory::Susie),
            (
                "Config.Image.Standard.UseWicInformation",
                DeclineCategory::Wic
            ),
            (
                "Config.Archive.SevenZip.X64DllPath",
                DeclineCategory::WindowsOnly
            ),
            (
                "Config.Thumbnail.ThumbnailCacheFilePath",
                DeclineCategory::CacheOrBinary
            ),
            ("ContextMenu", DeclineCategory::UnsupportedFeature),
            ("SusiePlugins", DeclineCategory::Susie),
            ("Cache.db", DeclineCategory::CacheOrBinary),
            ("Plugins/ifjpeg.spi", DeclineCategory::CacheOrBinary),
            ("DragActions.Move", DeclineCategory::UnsupportedFeature),
            ("DragActions.MoveScale", DeclineCategory::UnsupportedFeature),
            (
                "DragActions.ScaleSlider",
                DeclineCategory::UnsupportedFeature
            ),
        ]
    );

    let mut staged = StagedProfile::default();
    let first = plan.apply(&mut staged);
    assert_eq!(first.search_histories_changed, 3);
    let second = plan.apply(&mut staged);
    assert!(second.is_noop());
}

#[test]
fn playlists_stage_as_neeview_and_the_catalog_read_them() {
    let old = json!({ "Format": "NeeView.Playlist/2.0.0", "Items": [
        { "Path": "\\\\Nas\\Comics\\a.zip\\001.jpg", "Name": "001.jpg" },
        { "Invalid": true, "Path": "\\\\nas\\COMICS\\b.zip" },
        { "Path": "\\\\Nas\\Comics\\c.zip", "Name": "the cover", "Invalid": true }
    ]});
    let unstamped = json!({ "Items": [{ "Path": "D:\\a.zip" }] });
    let foreign = json!({ "Format": "NeeView.History/46.3.0", "Items": [{ "Path": "D:\\b.zip" }] });
    let profile = Profile::from_files([
        (
            "Playlists\\Old.nvpls".to_owned(),
            old.to_string().into_bytes(),
        ),
        (
            "Playlists\\Unstamped.nvpls".to_owned(),
            unstamped.to_string().into_bytes(),
        ),
        (
            "Playlists\\Foreign.nvpls".to_owned(),
            foreign.to_string().into_bytes(),
        ),
    ]);
    let plan = dry_run(&profile, &mini_schema(), &no_map(), None).unwrap();

    let old: Vec<_> = plan.records.playlists["Old.nvpls"]
        .iter()
        .map(|item| (item.name.as_deref(), item.unlinked))
        .collect();
    assert_eq!(
        old,
        [(None, false), (None, false), (Some("the cover"), true)],
        "a respelt root clears Invalid, one as first spelt keeps it, and a name that is the \
         file name is none"
    );
    assert_eq!(
        plan.records.locations[&plan.records.playlists["Old.nvpls"][1].target].original,
        r"\\Nas\Comics\b.zip",
        "the root takes the spelling first met in the file"
    );
    assert_eq!(plan.records.playlists["Unstamped.nvpls"].len(), 1);
    assert_eq!(plan.records.playlists["Foreign.nvpls"].len(), 1);
    assert!(
        plan.report
            .notes
            .iter()
            .any(|note| note.starts_with("Playlists/Foreign.nvpls: format NeeView.History/46.3.0"))
    );
    assert_eq!(plan.report.counts["playlists"], 3);
}

#[test]
fn invalid_per_book_scales_leave_other_memory_fields_and_books_intact() {
    let plan = import(&[(
        "History.json",
        r#"{"Format":"NeeView.History/46.3.0","Items":[
            {"Path":"D:\\zero","Page":"one.jpg","Props":"Base=0 IsRecursive"},
            {"Path":"D:\\nonfinite","Page":"two.jpg","Props":"Base=NaN Base=inf"},
            {"Path":"D:\\malformed","Page":"three.jpg","Props":"Base=oops"},
            {"Path":"D:\\valid","Page":"four.jpg","Props":"Base=2"}
        ]}"#,
    )]);
    for name in ["zero", "nonfinite", "malformed"] {
        let setting = &plan.records.books[&key(&format!(r"D:\{name}"))].setting;
        assert_eq!(setting.base_scale, 1.0, "{name}");
    }
    assert!(
        plan.records.books[&key(r"D:\zero")]
            .setting
            .recursive_folder
    );
    assert_eq!(
        plan.records.books[&key(r"D:\valid")].setting.base_scale,
        2.0
    );
    assert_eq!(plan.report.unmapped.len(), 4);

    let legacy = import(&[(
        "History.json",
        r#"{"Format":"NeeView.History/39.5.0",
            "Books":[{"Path":"D:\\legacy","Page":"five.jpg","BaseScale":-1}],
            "Items":[{"Path":"D:\\legacy"}]}"#,
    )]);
    let setting = &legacy.records.books[&key(r"D:\legacy")].setting;
    assert_eq!(setting.base_scale, 1.0);
    assert_eq!(setting.page, "five.jpg");
    assert!(
        legacy
            .report
            .unmapped
            .iter()
            .any(|item| item.at == "Books[0].BaseScale")
    );
}

#[test]
fn blank_tree_folder_names_are_reported_and_valid_siblings_apply() {
    let plan = import(&[
        (
            "Bookmark.json",
            r#"{"Format":"NeeView.Bookmark/46.3.0","Nodes":{"Children":[
            {"Name":"  ","Children":[{"Path":"D:\\under-blank"}]},
            {"Name":"Kept","Children":[{"Path":"D:\\bookmark"}]}
        ]}}"#,
        ),
        (
            "QuicAccess.json",
            r#"{"Format":"NeeView.QuickAccess/46.3.0","Items":[
            {"Children":[]},{"Name":42,"Children":[]},{"Name":"\t","Children":[]},
            {"Name":"Kept","Children":[{"Path":"D:\\access"}]}
        ]}"#,
        ),
    ]);
    assert_eq!(
        plan.records.bookmark_folders.keys().collect::<Vec<_>>(),
        [&vec!["Kept".to_owned()]]
    );
    assert_eq!(
        plan.records.quick_access_folders.keys().collect::<Vec<_>>(),
        [&vec!["Kept".to_owned()]]
    );
    assert_eq!(plan.records.bookmarks.len(), 1);
    assert_eq!(plan.records.quick_access.len(), 1);
    assert_eq!(plan.report.unmapped.len(), 4);
    assert!(
        plan.report
            .unmapped
            .iter()
            .all(|item| item.at.ends_with(".Name"))
    );
    let dir = tempfile::tempdir().unwrap();
    let target = lt_settings::neeview::apply::ProfileTarget::single(dir.path());
    let applied = lt_settings::neeview::apply::apply_to_profile(&plan, &target).unwrap();
    assert_eq!(applied.bookmarks_written, 1);
}

#[test]
fn invalid_native_numbers_are_reported_while_the_settings_file_stays_whole() {
    let profile = Profile::from_files([("UserSetting.json".into(), br#"{
        "Format":"NeeView/46.3.0","Config":{
            "BookSetting":{"BaseScale":0,"EffectProfileId":2147483648},
            "BookSettingDefault":{"BaseScale":-1,"EffectProfileId":-2147483649},
            "View":{"AngleFrequency":-1,"ViewOriginCenterRatio":0,"ScrollDuration":-1,"PageMoveDuration":-1},
            "Loupe":{"MinimumScale":0,"MaximumScale":-1,"DefaultScale":-1,"ScaleStep":0,"Speed":-1},
            "Mouse":{"LongButtonDownTime":0},
            "Theme":{"ThemeType":"Light"}
        }}"#.to_vec())]);
    let plan = dry_run(&profile, schema(), &no_map(), None).unwrap();
    assert!(plan.whole.settings && plan.whole.commands);
    assert_eq!(
        plan.settings.values.keys().collect::<Vec<_>>(),
        ["Theme.ThemeType"]
    );
    assert_eq!(plan.report.unmapped.len(), 14);
    assert!(
        plan.report
            .unmapped
            .iter()
            .all(|item| !matches!(item.why, Why::WrongType { .. }))
    );
    let defaults = lt_settings::native::NativeSettings::default();
    let (settings, _) =
        lt_settings::neeview::apply::apply_settings_to_native(&plan.settings, true, &defaults);
    assert_eq!(settings.current_book, defaults.current_book);
    assert_eq!(settings.default_book, defaults.default_book);
    assert_eq!(settings.view_transforms, defaults.view_transforms);
    assert_eq!(settings.loupe, defaults.loupe);
    assert_eq!(settings.mouse, defaults.mouse);
    assert_eq!(settings.theme, lt_theme::ThemeType::Light);
}
