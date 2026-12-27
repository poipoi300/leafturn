use std::collections::BTreeMap;

use super::*;
use crate::bars::{Bar, BarId, BarItem, Bars};
use crate::dock::{DockTree, PanelId};
use crate::geometry::{Edge, Point, Rect, Size};
use crate::monitors::{MonitorId, WindowPlacement};
use crate::reveal::{ConflictMode, RevealConfig, RevealMode};
use crate::window::{
    Dock, DockSide, EdgeSetting, FloatingPanel, Home, Reader, Region, WindowContent, WindowId,
};

fn panel(text: &str) -> PanelId {
    PanelId::new(text).unwrap()
}

fn placement(x: f32) -> WindowPlacement {
    WindowPlacement {
        monitor: MonitorId::new("HEADLESS-1").unwrap(),
        bounds: Rect::new(Point::new(x, 20.0), Size::new(800.0, 600.0)),
        state: WindowState::Maximized,
    }
}

fn sample() -> Layout {
    let reveal = RevealConfig {
        hide_delay_secs: 0.5,
        conflict_top: ConflictMode::Deny,
        ..RevealConfig::default()
    };
    let mut reader = Reader::new(DockTree::tabs([panel("viewer")]));
    reader.docks = BTreeMap::from([(
        DockSide::Left,
        Dock {
            tree: DockTree::tabs([panel("bookshelf"), panel("page-list")]),
            size: 240.0,
            open: true,
        },
    )]);
    reader.edges = BTreeMap::from([(
        Edge::Left,
        EdgeSetting {
            mode: RevealMode::AutoHide,
            reveal,
        },
    )]);
    reader.bars = Bars::new().with(
        Edge::Top,
        Bar::new(BarId::new("menu").unwrap(), [BarItem::Workspaces]),
    );
    Layout {
        windows: vec![
            WindowLayout {
                id: WindowId::new("main").unwrap(),
                placement: placement(10.0),
                content: WindowContent::Reader(reader),
            },
            WindowLayout {
                id: WindowId::new("float-1").unwrap(),
                placement: placement(900.0),
                content: WindowContent::Panel(FloatingPanel {
                    panel: panel("file-info"),
                    home: Home {
                        window: WindowId::new("main").unwrap(),
                        region: Region::Bottom,
                    },
                }),
            },
        ],
    }
}

fn state(auto_hide: bool) -> StateLayout {
    StateLayout {
        auto_hide,
        layout: sample(),
    }
}

#[test]
fn dump_then_load_returns_the_same_layout() {
    let layout = sample();
    let text = dump(&layout).unwrap();
    assert!(text.starts_with("schema = 1\n"), "{text}");
    assert!(
        !text.lines().any(|line| line.starts_with("auto_hide")),
        "{text}"
    );
    assert_eq!(load(&text).unwrap(), layout);
}

#[test]
fn a_state_layout_keeps_its_auto_hide_flag_through_a_round_trip() {
    for flag in [false, true] {
        let text = dump_state(&state(flag)).unwrap();
        assert!(
            text.starts_with(&format!("schema = 1\nauto_hide = {flag}\n")),
            "{text}"
        );
        assert_eq!(load_state(&text).unwrap(), state(flag));
    }
    let plain = dump(&sample()).unwrap();
    assert!(!load_state(&plain).unwrap().auto_hide);
}

#[test]
fn dump_is_deterministic() {
    assert_eq!(dump(&sample()).unwrap(), dump(&sample()).unwrap());
}

#[test]
fn dump_refuses_an_invalid_layout() {
    let layout = Layout { windows: vec![] };
    let error = dump(&layout).unwrap_err();
    assert!(matches!(
        error,
        DumpError::Invalid(LayoutError::NoReaderWindow)
    ));
    assert!(error.to_string().contains("refusing"));
}

#[test]
fn load_rejects_garbage_text() {
    let error = load("this is = = not toml").unwrap_err();
    assert!(matches!(error, LoadError::Parse(_)));
    assert!(error.to_string().contains("cannot parse"));
}

#[test]
fn load_rejects_another_schema_version_by_number() {
    let text = dump(&sample())
        .unwrap()
        .replacen("schema = 1", "schema = 2", 1);
    let error = load(&text).unwrap_err();
    assert!(matches!(error, LoadError::UnsupportedSchema { found: 2 }));
    assert!(error.to_string().contains("schema 2"));
}

#[test]
fn load_rejects_unknown_top_level_fields() {
    let text = format!("extra = 1\n{}", dump(&sample()).unwrap());
    assert!(matches!(load(&text), Err(LoadError::Parse(_))));
}

#[test]
fn load_rejects_a_layout_that_parses_but_breaks_an_invariant() {
    let text = dump(&sample())
        .unwrap()
        .replace("size = 240.0", "size = -1.0");
    let error = load(&text).unwrap_err();
    assert!(matches!(
        error,
        LoadError::Invalid(LayoutError::BadDockSize(_))
    ));
    assert!(error.to_string().contains("invalid"));
}

#[test]
fn load_rejects_a_bad_identifier_in_the_file() {
    let text = dump(&sample())
        .unwrap()
        .replace("\"bookshelf\"", "\"Book Shelf\"");
    assert!(matches!(load(&text), Err(LoadError::Parse(_))));
}

#[test]
fn corrupt_text_falls_back_to_the_preset_and_names_the_reason() {
    let Loaded::Fallback { reason, preset } = load_or_preset("garbage {{", sample) else {
        panic!("expected a fallback");
    };
    assert!(matches!(reason, LoadError::Parse(_)));
    assert_eq!(preset, sample());
}

#[test]
fn a_good_file_is_restored_without_consulting_the_preset() {
    let text = dump(&sample()).unwrap();
    let Loaded::Restored(layout) = load_or_preset(&text, || unreachable!("preset unused")) else {
        panic!("expected a restore");
    };
    assert_eq!(layout, sample());
}

#[test]
fn a_missing_optional_table_loads_as_empty() {
    let text = "schema = 1\n\n[[windows]]\nid = \"main\"\n\n[windows.placement]\nmonitor = \"M\"\nstate = \"normal\"\n\n[windows.placement.bounds.origin]\nx = 0.0\ny = 0.0\n\n[windows.placement.bounds.size]\nwidth = 10.0\nheight = 10.0\n\n[windows.content]\nkind = \"reader\"\n\n[windows.content.center]\nkind = \"tabs\"\npanels = [\"viewer\"]\nactive = 0\n";
    let layout = load(text).unwrap();
    let WindowContent::Reader(reader) = &layout.windows[0].content else {
        panic!("expected a reader");
    };
    assert!(reader.docks.is_empty() && reader.edges.is_empty() && reader.bars.is_empty());
    assert!(reader.center.is_some());
}

// The directory of layout files.

fn store() -> (tempfile::TempDir, LayoutStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = LayoutStore::new(dir.path().join("layouts"));
    (dir, store)
}

fn preset_layout() -> StateLayout {
    Preset::Reader.layout(WindowState::Normal, MonitorId::new("HEADLESS-1").unwrap())
}

fn write_file(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn files_are_named_by_workspace_and_state_and_backups_append_bak() {
    let (_dir, store) = store();
    assert_eq!(
        LayoutStore::file_name(Preset::NeeViewClassic, WindowState::Fullscreen),
        "neeview-classic.fullscreen.toml"
    );
    let path = store.path(Preset::Reader, WindowState::Maximized);
    assert_eq!(path, store.dir().join("reader.maximized.toml"));
    assert_eq!(
        LayoutStore::backup_path(&path),
        store.dir().join("reader.maximized.toml.bak")
    );
}

#[test]
fn nothing_saved_loads_the_preset() {
    let (_dir, store) = store();
    let restored = store.load(Preset::Reader, WindowState::Normal, preset_layout);
    assert!(matches!(restored.origin, Origin::Preset));
    assert!(!restored.origin.is_saved());
    assert_eq!(restored.value, preset_layout());
}

#[test]
fn a_saved_layout_loads_back_and_each_state_has_its_own_file() {
    let (_dir, store) = store();
    store
        .save(Preset::Browser, WindowState::Normal, &state(false))
        .unwrap();
    store
        .save(Preset::Browser, WindowState::Fullscreen, &state(true))
        .unwrap();
    let normal = store.load(Preset::Browser, WindowState::Normal, preset_layout);
    assert!(normal.origin.is_saved());
    assert_eq!(normal.value, state(false));
    let fullscreen = store.load(Preset::Browser, WindowState::Fullscreen, preset_layout);
    assert_eq!(fullscreen.value, state(true));
    let maximized = store.load(Preset::Browser, WindowState::Maximized, preset_layout);
    assert!(matches!(maximized.origin, Origin::Preset));
    // A later save replaces the file whole.
    store
        .save(Preset::Browser, WindowState::Normal, &preset_layout())
        .unwrap();
    let again = store.load(Preset::Browser, WindowState::Normal, || unreachable!());
    assert_eq!(again.value, preset_layout());
}

#[test]
fn a_corrupt_layout_is_kept_as_bak_and_the_preset_takes_its_place() {
    let (_dir, store) = store();
    let path = store.path(Preset::Reader, WindowState::Normal);
    write_file(&path, b"schema = 1\nwindows = \"broken\"\n");
    let restored = store.load(Preset::Reader, WindowState::Normal, preset_layout);
    assert_eq!(restored.value, preset_layout());
    let Origin::Recovered { reason, backup } = restored.origin else {
        panic!("expected a recovery, got {:?}", restored.origin);
    };
    assert!(matches!(reason, LoadError::Parse(_)));
    assert_eq!(backup, LayoutStore::backup_path(&path));
    assert_eq!(
        fs::read(&backup).unwrap(),
        b"schema = 1\nwindows = \"broken\"\n"
    );
    assert!(!path.exists(), "the corrupt file moved aside");
    // The next save writes a fresh file and leaves the backup alone.
    store
        .save(Preset::Reader, WindowState::Normal, &preset_layout())
        .unwrap();
    assert!(
        store
            .load(Preset::Reader, WindowState::Normal, || unreachable!())
            .origin
            .is_saved()
    );
    assert!(backup.exists());
}

#[test]
fn a_newer_schema_or_invalid_text_counts_as_corrupt_and_a_newer_backup_wins() {
    let (_dir, store) = store();
    let path = store.path(Preset::Organiser, WindowState::Maximized);
    let newer = dump_state(&state(false))
        .unwrap()
        .replacen("schema = 1", "schema = 9", 1);
    write_file(&path, newer.as_bytes());
    let first = store.load(Preset::Organiser, WindowState::Maximized, preset_layout);
    assert!(matches!(
        first.origin,
        Origin::Recovered {
            reason: LoadError::UnsupportedSchema { found: 9 },
            ..
        }
    ));
    write_file(&path, &[0xff, 0xfe, 0x00]);
    let second = store.load(Preset::Organiser, WindowState::Maximized, preset_layout);
    let Origin::Recovered { reason, backup } = second.origin else {
        panic!("expected a recovery");
    };
    assert!(matches!(reason, LoadError::Encoding(_)));
    assert!(reason.to_string().contains("UTF-8"));
    assert_eq!(fs::read(backup).unwrap(), [0xff, 0xfe, 0x00]);
}

#[test]
fn a_corrupt_file_that_cannot_move_aside_stays_and_the_preset_is_used() {
    let (_dir, store) = store();
    let path = store.path(Preset::Reader, WindowState::Normal);
    write_file(&path, b"garbage {{");
    let blocker = LayoutStore::backup_path(&path);
    fs::create_dir_all(blocker.join("occupied")).unwrap();
    let restored = store.load(Preset::Reader, WindowState::Normal, preset_layout);
    assert!(matches!(restored.origin, Origin::Unrecovered { .. }));
    assert_eq!(restored.value, preset_layout());
    assert_eq!(fs::read(&path).unwrap(), b"garbage {{");

    // Nor will a save write over it while it cannot be kept.
    let error = store
        .save(Preset::Reader, WindowState::Normal, &preset_layout())
        .unwrap_err();
    assert!(matches!(error, StoreError::Backup { .. }), "{error}");
    assert!(error.to_string().contains("backup"));
    assert_eq!(fs::read(&path).unwrap(), b"garbage {{");
}

#[test]
fn an_unreadable_path_falls_back_without_touching_it() {
    let (_dir, store) = store();
    let path = store.path(Preset::Browser, WindowState::Normal);
    fs::create_dir_all(path.join("inside")).unwrap();
    let restored = store.load(Preset::Browser, WindowState::Normal, preset_layout);
    assert!(matches!(restored.origin, Origin::Unreadable { .. }));
    assert!(path.join("inside").exists());
}

#[test]
fn a_file_in_place_of_the_layout_directory_is_reported_unreadable() {
    let (_dir, store) = store();
    let path = store.path(Preset::Browser, WindowState::Normal);
    write_file(path.parent().unwrap(), b"not a directory");
    let restored = store.load(Preset::Browser, WindowState::Normal, preset_layout);
    assert!(matches!(restored.origin, Origin::Unreadable { .. }));
    assert_eq!(
        fs::read(path.parent().unwrap()).unwrap(),
        b"not a directory"
    );
}

#[test]
fn saving_over_a_corrupt_file_keeps_it_as_bak_first() {
    let (_dir, store) = store();
    let path = store.path(Preset::Browser, WindowState::Normal);
    write_file(&path, b"not a layout");
    store
        .save(Preset::Browser, WindowState::Normal, &state(true))
        .unwrap();
    assert_eq!(
        fs::read(LayoutStore::backup_path(&path)).unwrap(),
        b"not a layout"
    );
    let loaded = store.load(Preset::Browser, WindowState::Normal, || unreachable!());
    assert_eq!(loaded.value, state(true));
}

#[test]
fn saving_an_invalid_layout_or_into_an_unusable_directory_fails_cleanly() {
    let (dir, store) = store();
    let invalid = StateLayout {
        auto_hide: false,
        layout: Layout { windows: vec![] },
    };
    let error = store
        .save(Preset::Reader, WindowState::Normal, &invalid)
        .unwrap_err();
    assert!(matches!(error, StoreError::Dump(_)));
    assert!(!store.dir().exists());

    let file = dir.path().join("plain-file");
    fs::write(&file, b"x").unwrap();
    let blocked = LayoutStore::new(&file);
    let error = blocked
        .save(Preset::Reader, WindowState::Normal, &preset_layout())
        .unwrap_err();
    assert!(matches!(error, StoreError::Write { .. }), "{error}");
    assert!(error.to_string().contains("cannot write"));
}

#[test]
fn reset_forgets_a_workspace_but_keeps_its_backups_and_other_workspaces() {
    let (_dir, store) = store();
    for state_kind in WindowState::ALL {
        store
            .save(Preset::Reader, state_kind, &preset_layout())
            .unwrap();
    }
    store
        .save(Preset::Browser, WindowState::Normal, &preset_layout())
        .unwrap();
    let backup = LayoutStore::backup_path(&store.path(Preset::Reader, WindowState::Normal));
    fs::write(&backup, b"old").unwrap();
    store.reset(Preset::Reader).unwrap();
    for state_kind in WindowState::ALL {
        assert!(!store.path(Preset::Reader, state_kind).exists());
    }
    assert!(backup.exists());
    assert!(store.path(Preset::Browser, WindowState::Normal).exists());
    // Resetting again, with nothing left, is fine.
    store.reset(Preset::Reader).unwrap();
    // A directory in a file's place cannot be removed and is reported.
    fs::create_dir_all(store.path(Preset::Reader, WindowState::Normal).join("x")).unwrap();
    assert!(matches!(
        store.reset(Preset::Reader),
        Err(StoreError::Write { .. })
    ));
}

#[test]
fn the_active_workspace_defaults_to_reader_and_is_remembered() {
    let (_dir, store) = store();
    let first = store.active();
    assert_eq!(first.value, Preset::Reader);
    assert!(matches!(first.origin, Origin::Preset));
    store.set_active(Preset::NeeViewClassic).unwrap();
    let text = fs::read_to_string(store.dir().join(ACTIVE_FILE)).unwrap();
    assert_eq!(text, "schema = 1\nworkspace = \"neeview-classic\"\n");
    let classic = store.active();
    assert_eq!(classic.value, Preset::NeeViewClassic);
    assert!(classic.origin.is_saved());
    store.set_active(Preset::Reader).unwrap();
    assert_eq!(store.active().value, Preset::Reader);
    assert!(store.active().origin.is_saved());
}

#[test]
fn a_corrupt_or_unknown_active_workspace_is_kept_as_bak() {
    let (_dir, store) = store();
    let path = store.dir().join(ACTIVE_FILE);
    for text in [
        "schema = 1\nworkspace = \"gallery\"\n",
        "schema = 2\nworkspace = \"reader\"\n",
        "workspace = ",
    ] {
        write_file(&path, text.as_bytes());
        let restored = store.active();
        assert_eq!(restored.value, Preset::Reader, "{text}");
        let Origin::Recovered { backup, .. } = restored.origin else {
            panic!("expected a recovery for {text}");
        };
        assert_eq!(fs::read_to_string(backup).unwrap(), text);
    }
    // Saving over a corrupt workspace file keeps it first, as layouts do.
    write_file(&path, b"junk");
    store.set_active(Preset::Reader).unwrap();
    assert_eq!(fs::read(LayoutStore::backup_path(&path)).unwrap(), b"junk");
    assert_eq!(store.active().value, Preset::Reader);
}

#[test]
fn a_layout_that_cannot_be_a_workspace_is_kept_as_bak() {
    let (_dir, store) = store();
    let path = store.path(Preset::Browser, WindowState::Normal);
    let text = dump_state(&state(false)).unwrap();
    // A panel this build does not know and a page view with no place each
    // count as corrupt.
    let unknown = text.replace("\"bookshelf\"", "\"telescope\"");
    let mut launcher = state(false);
    launcher
        .layout
        .reader_mut(&WindowId::new("main").unwrap())
        .unwrap()
        .bars = Bars::new().with(
        Edge::Left,
        Bar::new(
            BarId::new("side-left").unwrap(),
            [BarItem::Panel(panel("periscope"))],
        ),
    );
    let mut no_viewer = state(false);
    no_viewer
        .layout
        .reader_mut(&WindowId::new("main").unwrap())
        .unwrap()
        .center = Some(DockTree::tabs([panel("history")]));
    for (bad, fragment) in [
        (unknown, "telescope"),
        (dump_state(&launcher).unwrap(), "periscope"),
        (dump_state(&no_viewer).unwrap(), "page view"),
    ] {
        write_file(&path, bad.as_bytes());
        let restored = store.load(Preset::Browser, WindowState::Normal, preset_layout);
        let Origin::Recovered { reason, backup } = restored.origin else {
            panic!("expected a recovery, got {:?}", restored.origin);
        };
        assert!(
            matches!(&reason, LoadError::Workspace(why) if why.contains(fragment)),
            "{reason}"
        );
        assert!(reason.to_string().contains("not a usable workspace"));
        assert_eq!(fs::read_to_string(&backup).unwrap(), bad);
        assert_eq!(restored.value, preset_layout());
    }
    // Saving over such a file keeps it as a backup first.
    let unusable = dump_state(&no_viewer).unwrap();
    write_file(&path, unusable.as_bytes());
    fs::remove_file(LayoutStore::backup_path(&path)).unwrap();
    store
        .save(Preset::Browser, WindowState::Normal, &state(false))
        .unwrap();
    assert_eq!(
        fs::read_to_string(LayoutStore::backup_path(&path)).unwrap(),
        unusable
    );
    // The generic loader still reads it.
    assert!(load_state(&unusable).is_ok());
}

#[test]
fn an_unknown_key_anywhere_in_the_layout_is_kept_as_bak() {
    let (_dir, store) = store();
    let path = store.path(Preset::Reader, WindowState::Normal);
    let text = dump_state(&state(false)).unwrap();
    // Each table the file nests, from a window down to a point, refuses a
    // key it does not know.
    let tables = [
        ("[[windows]]\n", "[[windows]]\ncolour = 1\n"),
        ("[windows.placement]\n", "[windows.placement]\nscreen = 1\n"),
        (
            "[windows.placement.bounds.origin]\n",
            "[windows.placement.bounds.origin]\nz = 1.0\n",
        ),
        (
            "[windows.placement.bounds.size]\n",
            "[windows.placement.bounds.size]\ndepth = 1.0\n",
        ),
        ("[windows.content]\n", "[windows.content]\ntheme = 1\n"),
        (
            "[windows.content.center]\n",
            "[windows.content.center]\nlabel = 1\n",
        ),
        (
            "[windows.content.docks.left]\n",
            "[windows.content.docks.left]\npinned = 1\n",
        ),
        (
            "[windows.content.edges.left]\n",
            "[windows.content.edges.left]\nspeed = 1\n",
        ),
        (
            "[windows.content.home]\n",
            "[windows.content.home]\nedge = 1\n",
        ),
    ];
    for (table, with_key) in tables {
        assert!(text.contains(table), "{table:?} is not in\n{text}");
        let bad = text.replacen(table, with_key, 1);
        assert!(
            matches!(load_state(&bad), Err(LoadError::Parse(_))),
            "{with_key:?} loaded"
        );
        write_file(&path, bad.as_bytes());
        let restored = store.load(Preset::Reader, WindowState::Normal, preset_layout);
        assert!(
            matches!(restored.origin, Origin::Recovered { .. }),
            "{with_key:?}: {:?}",
            restored.origin
        );
        assert_eq!(restored.value, preset_layout());
    }
    // A split's slots refuse unknown keys too.
    let mut split = state(false);
    split
        .layout
        .reader_mut(&WindowId::new("main").unwrap())
        .unwrap()
        .center = Some(DockTree::split(
        crate::dock::Axis::Vertical,
        [
            DockTree::tabs([panel("viewer")]),
            DockTree::tabs([panel("history")]),
        ],
    ));
    let text = dump_state(&split).unwrap();
    assert!(load_state(&text).is_ok());
    let slot = "[[windows.content.center.slots]]\n";
    assert!(text.contains(slot), "{text}");
    let bad = text.replacen(slot, "[[windows.content.center.slots]]\nflex = 1\n", 1);
    assert!(matches!(load_state(&bad), Err(LoadError::Parse(_))));
}
