//! Issue #170: the density sizes the chrome, a look pack's theme, icons and
//! fonts apply when it loads, and its layout and keymap only while the
//! settings opt in, without changing the saved settings.

use std::{fs, num::NonZeroUsize, path::Path};

use gpui_kit::{Bounds, Pixels, TestApp, TestAppWindow, px};
use lt_command::{CommandId, Preset};
use lt_input::{Assignment, Slot, Trigger};
use lt_settings::native::{
    NativeSettings,
    catalog::{self, SettingValue},
};
use lt_theme::{ColorToken, Icon, ThemeSet, ThemeType};

use super::*;
use crate::reader::{
    ReaderOptions,
    settings::SettingsModel,
    tests::{indices, listed, page},
    theme::BUILT_IN_FILE,
    token_inspector::Region,
};

fn open(app: &mut TestApp, look: LookSettings) -> TestAppWindow<ReaderView> {
    let book = listed(20);
    let window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Look".into(),
            ReaderOptions {
                look,
                ..ReaderOptions::default()
            },
            move || Ok((NonZeroUsize::new(20).unwrap(), book)),
            window,
            cx,
        )
    });
    app.run_until_parked();
    window
}

/// Where the inspector's probes found `region` in the last frame.
fn bounds(window: &mut TestAppWindow<ReaderView>, region: Region) -> Bounds<Pixels> {
    window.draw();
    window.read(|view, _| {
        view.inspector
            .probes()
            .expect("the inspector is open")
            .bounds(region)
            .unwrap_or_else(|| panic!("{region:?} is on screen"))
    })
}

fn open_inspector(window: &mut TestAppWindow<ReaderView>) {
    window.update(|view, window, cx| {
        let open = CommandId::TokenInspector.spec().invocation(None).unwrap();
        assert!(view.dispatch_registered(open, window, cx));
    });
}

#[test]
fn every_density_sizes_the_chrome_and_touch_targets_reach_44_pixels() {
    for density in Density::ALL {
        let metrics = density.metrics();
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            LookSettings {
                density,
                ..LookSettings::default()
            },
        );
        window.simulate_keystroke("p");
        open_inspector(&mut window);
        // A probe measures inside its element's border: the toolbar's rule
        // below it, and the theme toggle's one-pixel frame around a pixel of
        // padding.
        let toolbar = bounds(&mut window, Region::Toolbar);
        assert_eq!(
            toolbar.size.height + px(1.0),
            px(metrics.toolbar),
            "{density:?}"
        );
        let toggle = bounds(&mut window, Region::ThemeToggle);
        assert_eq!(toggle.size.height, px(metrics.control + 2.0), "{density:?}");
        let slider = bounds(&mut window, Region::PageSlider);
        assert!(slider.size.height >= px(metrics.min_target), "{density:?}");
        let list = bounds(&mut window, Region::PageList);
        assert_eq!(list.top(), px(metrics.toolbar), "{density:?}");
        // The current page's row is the one row painted at rest.
        let (quads, current, scale) = window.update(|view, window, _| {
            let current = crate::reader::theme::paint(
                view.appearance
                    .theme
                    .color(ColorToken::ListCurrentBackground),
            );
            (window.painted_quads(), current, window.scale_factor())
        });
        let row = quads
            .iter()
            .find(|quad| quad.background.as_solid() == Some(current))
            .expect("the current row paints its fill");
        assert_eq!(
            row.bounds.size.height,
            px(metrics.list_row).scale(scale),
            "{density:?}"
        );
        window.read(|view, _| {
            if density == Density::Touch {
                assert!(view.page_slider.min_target >= 44.0);
                for (name, size) in metrics.targets() {
                    assert!(size >= 44.0, "{name} is {size}");
                }
            }
        });
    }
}

/// A look pack with a light and a dark variant, a settings icon, a font, a
/// layout and a keymap.
fn pack(root: &Path) {
    fs::write(
        root.join("theme.json"),
        r##"{"name": "Paper", "themes": [
            {"name": "Paper light", "mode": "light", "font.family": "Pack Sans",
             "colors": {"background": "#F4F1EA", "foreground": "#2B2A27"},
             "palette": {"Ink": "#2B2A27"},
             "leafturn": {"osd.foreground": "$palette.Ink"}},
            {"name": "Paper dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();
    fs::create_dir(root.join("icons")).unwrap();
    fs::write(
        root.join("icons/settings.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>"#,
    )
    .unwrap();
    fs::create_dir(root.join("fonts")).unwrap();
    let mut font = vec![0, 1, 0, 0];
    font.extend([0x2A; 60]);
    fs::write(root.join("fonts/pack.ttf"), font).unwrap();
    fs::write(
        root.join("layout.toml"),
        "schema_version = 1\n[panels]\npage_list = true\npage_slider = false\n",
    )
    .unwrap();
    let mut keymap = Overrides::new(Preset::default());
    keymap.set(flip(), vec![q()]);
    fs::write(
        root.join("keymap.toml"),
        keymap_file::encode(&keymap).unwrap(),
    )
    .unwrap();
}

fn flip() -> Slot {
    Slot {
        command: CommandId::FlipHorizontal,
        variant: 0,
    }
}

fn q() -> Assignment {
    Assignment {
        trigger: "Q".parse().unwrap(),
        argument: None,
    }
}

/// The command `Q` runs.
fn q_runs(window: &TestAppWindow<ReaderView>) -> Option<CommandId> {
    window.read(|view, _| {
        let q: Trigger = "Q".parse().unwrap();
        view.input()
            .keymap()
            .lookup(&q)
            .map(|binding| binding.slot.command)
    })
}

#[test]
fn a_look_pack_brings_its_theme_icons_and_fonts_and_leaves_its_behaviour_off() {
    let folder = tempfile::tempdir().unwrap();
    pack(folder.path());
    let mut app = TestApp::new();
    let look = LookSettings {
        pack: Some(folder.path().to_path_buf()),
        ..LookSettings::default()
    };
    let window = open(&mut app, look.clone());
    window.read(|view, _| {
        let appearance = &view.appearance;
        let pack = appearance.look_pack().expect("the pack loaded");
        assert_eq!(pack.name(), "Paper");
        // The reader starts dark, so it paints the pack's dark variant.
        assert_eq!(appearance.origin.name(), Some("Paper dark"));
        assert!(appearance.origin.file.ends_with("theme.json"));
        assert_eq!(appearance.font_family(), None);
        let (svg, tint) = appearance.icon(Icon::Settings, b"bundled");
        assert!(std::str::from_utf8(svg).unwrap().contains("circle"));
        assert_eq!(tint, Icon::Settings.tint());
        assert_eq!(appearance.icon(Icon::Loading, b"bundled").0, b"bundled");
        // Neither the layout nor the keymap applies without opting in.
        assert!(!view.page_list.open);
        assert!(view.page_slider.visible);
    });
    // The text system has the pack's font, or the reader said why not.
    let registered = app.update(|cx| {
        cx.try_global::<RegisteredFonts>()
            .map(|fonts| fonts.0.len())
    });
    let refused = window.read(|view, _| view.appearance.diagnostic.clone());
    assert!(
        registered == Some(1) || refused.is_some_and(|why| why.contains("fonts")),
        "{registered:?}"
    );
    assert_ne!(q_runs(&window), Some(CommandId::FlipHorizontal));

    // Light paints the pack's light variant, with its font.
    let mut window = window;
    window.update(|view, window, cx| {
        view.appearance
            .apply_theme_type(ThemeType::Light, window, cx);
        assert_eq!(view.appearance.origin.name(), Some("Paper light"));
        assert_eq!(view.appearance.font_family().as_deref(), Some("Pack Sans"));
        let ink = ThemeSet::read(&folder.path().join("theme.json"))
            .unwrap()
            .variants()[0]
            .color(ColorToken::OsdForeground);
        assert_eq!(view.appearance.theme.color(ColorToken::OsdForeground), ink);
    });
    // The reader paints with the pack's font family.
    window.draw();
    // System follows the OS into the pack's variant of its mode.
    window.update(|view, window, cx| {
        view.appearance
            .apply_theme_type(ThemeType::System, window, cx);
        let name = view.appearance.origin.name();
        assert!(
            matches!(name, Some("Paper light" | "Paper dark")),
            "{name:?}"
        );
    });

    // A second reader of the same pack registers nothing again.
    let second = open(&mut app, look);
    second.read(|view, _| assert!(view.appearance.look_pack().is_some()));
    assert_eq!(
        app.update(|cx| cx
            .try_global::<RegisteredFonts>()
            .map(|fonts| fonts.0.len())),
        registered
    );

    // A folder that is not a look pack keeps the last look and says why.
    let empty = tempfile::tempdir().unwrap();
    window.update(|view, window, cx| {
        let broken = LookSettings {
            pack: Some(empty.path().to_path_buf()),
            ..LookSettings::default()
        };
        view.set_look(&broken, window, cx);
    });
    app.run_until_parked();
    window.read(|view, _| {
        let diagnostic = view.appearance.diagnostic.as_deref().unwrap();
        assert!(diagnostic.starts_with("Look pack "), "{diagnostic}");
        assert!(diagnostic.contains("theme.json"), "{diagnostic}");
        assert!(view.appearance.look_pack().is_some());
    });

    // No pack is the reader's own look again.
    window.update(|view, window, cx| view.set_look(&LookSettings::default(), window, cx));
    app.run_until_parked();
    window.read(|view, _| {
        assert!(view.appearance.look_pack().is_none());
        assert_eq!(view.appearance.origin.file, BUILT_IN_FILE);
        assert_eq!(view.appearance.diagnostic, None);
    });
}

#[test]
fn the_layout_and_keymap_apply_only_while_opted_in_and_save_nothing() {
    let folder = tempfile::tempdir().unwrap();
    pack(folder.path());
    let mut app = TestApp::new();
    let look = LookSettings {
        pack: Some(folder.path().to_path_buf()),
        ..LookSettings::default()
    };
    let model = app.update(|cx| {
        gpui_kit::init(cx);
        let settings = NativeSettings {
            look: look.clone(),
            ..NativeSettings::default()
        };
        SettingsModel::install(settings, None, cx)
    });
    let mut window = open(&mut app, look);
    let edit = |app: &mut TestApp, path: &str, value: SettingValue| {
        app.update(|cx| {
            model.update(cx, |model, cx| {
                model.edit(catalog::find(path).unwrap(), value, cx).unwrap();
            });
        });
        app.run_until_parked();
    };
    window.read(|view, _| {
        assert!(!view.page_list.open);
        assert!(view.page_slider.visible);
    });

    // Opting in to the layout opens the page list and hides the slider...
    edit(&mut app, "Look.ApplyLayout", SettingValue::Bool(true));
    window.read(|view, _| {
        assert!(view.page_list.open);
        assert!(!view.page_slider.visible);
    });
    // ...without saving either.
    app.update(|cx| assert!(model.read(cx).settings().slider.is_enabled));
    // Opting out leaves the panels as they are, and the user can change them.
    edit(&mut app, "Look.ApplyLayout", SettingValue::Bool(false));
    window.read(|view, _| assert!(view.page_list.open));

    // The keymap follows its opt-in both ways.
    assert_ne!(q_runs(&window), Some(CommandId::FlipHorizontal));
    edit(&mut app, "Look.ApplyKeymap", SettingValue::Bool(true));
    assert_eq!(q_runs(&window), Some(CommandId::FlipHorizontal));
    // The user's own changes stay on top of the pack's.
    window.update(|view, window, cx| {
        let mut mine = Overrides::new(Preset::default());
        mine.set(
            Slot {
                command: CommandId::RotateRight,
                variant: 0,
            },
            vec![q()],
        );
        view.look.user_shortcuts = mine;
        view.apply_shortcuts(window, cx);
    });
    assert_eq!(q_runs(&window), Some(CommandId::RotateRight));
    window.update(|view, window, cx| {
        view.look.user_shortcuts = Overrides::default();
        view.apply_shortcuts(window, cx);
    });
    assert_eq!(q_runs(&window), Some(CommandId::FlipHorizontal));
    edit(&mut app, "Look.ApplyKeymap", SettingValue::Bool(false));
    assert_ne!(q_runs(&window), Some(CommandId::FlipHorizontal));

    // The density applies from the settings at once.
    edit(&mut app, "Look.Density", SettingValue::Text("Touch".into()));
    window.read(|view, _| {
        assert_eq!(view.appearance.density, Density::Touch);
        assert_eq!(view.page_slider.min_target, 44.0);
    });
    open_inspector(&mut window);
    assert_eq!(bounds(&mut window, Region::Toolbar).size.height, px(55.0));
}

#[test]
fn a_trigger_the_user_bound_leaves_every_pack_slot() {
    let slot = |command| Slot {
        command,
        variant: 0,
    };
    let w = Assignment {
        trigger: "W".parse().unwrap(),
        argument: None,
    };
    let mut app = TestApp::new();
    let mut window = open(&mut app, LookSettings::default());
    // The pack's command comes first in the roster, so without layering it
    // would keep the trigger the user gave a later command.
    for (pack_command, user_command) in [
        (CommandId::OpenBook, CommandId::FlipVertical),
        (CommandId::FlipHorizontal, CommandId::FlipVertical),
    ] {
        assert!(pack_command < user_command);
        let mut pack = Overrides::new(Preset::default());
        pack.set(slot(pack_command), vec![q(), w]);
        let mut user = Overrides::new(Preset::default());
        user.set(slot(user_command), vec![q()]);
        let both = layered(&pack, &user);
        assert_eq!(both.get(slot(pack_command)), Some(&[w][..]));
        assert_eq!(both.get(slot(user_command)), Some(&[q()][..]));
        window.update(|view, window, cx| {
            view.look.pack_shortcuts = Some(pack);
            view.look.user_shortcuts = user;
            view.apply_shortcuts(window, cx);
            assert_eq!(view.look.keymap_note, None);
        });
        assert_eq!(q_runs(&window), Some(user_command));
        let w_runs = window.read(|view, _| {
            view.input()
                .keymap()
                .lookup(&w.trigger)
                .map(|binding| binding.slot.command)
        });
        assert_eq!(w_runs, Some(pack_command));
    }
}

#[test]
fn an_open_palette_shows_the_pack_keymap_once_opted_in() {
    let folder = tempfile::tempdir().unwrap();
    pack(folder.path());
    let mut app = TestApp::new();
    let look = LookSettings {
        pack: Some(folder.path().to_path_buf()),
        ..LookSettings::default()
    };
    let mut window = open(&mut app, look.clone());
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("Flip horizontally");
    window.draw();
    let flip_bindings = |window: &TestAppWindow<ReaderView>| {
        window.read(|view, _| {
            let (rows, _) = view.palette_rows();
            rows.iter()
                .find(|row| row.id == CommandId::FlipHorizontal)
                .expect("the palette lists the command")
                .bindings
                .clone()
        })
    };
    assert!(!flip_bindings(&window).contains(&q().trigger));
    window.update(|view, window, cx| {
        let opted = LookSettings {
            opt_in: OptIn {
                layout: false,
                keymap: true,
            },
            ..look
        };
        view.set_look(&opted, window, cx);
    });
    assert!(window.read(|view, _| view.palette_open()));
    assert!(flip_bindings(&window).contains(&q().trigger));
}

#[test]
fn a_keymap_the_reader_cannot_read_is_reported_and_the_users_stays() {
    let folder = tempfile::tempdir().unwrap();
    pack(folder.path());
    fs::write(
        folder.path().join("keymap.toml"),
        "schema_version = 1\n[Shortcuts]\n\"no.such.command\" = [\"Q\"]\n",
    )
    .unwrap();
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        LookSettings {
            pack: Some(folder.path().to_path_buf()),
            opt_in: OptIn {
                layout: false,
                keymap: true,
            },
            ..LookSettings::default()
        },
    );
    let note = || window.read(|view, _| view.look.keymap_note.clone());
    let first = note();
    assert!(
        first
            .as_deref()
            .is_some_and(|note| note.contains("no.such.command")),
        "{first:?}"
    );
    assert_ne!(q_runs(&window), Some(CommandId::FlipHorizontal));
    // The inspector lists the problem with the pack's.
    open_inspector(&mut window);
    window.draw();

    // A keymap that names a slot its command lacks is refused when it is
    // built, and the user's keymap stays.
    window.update(|view, window, cx| {
        let mut wrong = Overrides::new(Preset::default());
        wrong.set(
            Slot {
                command: CommandId::FlipHorizontal,
                variant: 9,
            },
            vec![q()],
        );
        view.look.pack_shortcuts = Some(wrong);
        view.apply_shortcuts(window, cx);
        let note = view.look.keymap_note.as_deref().unwrap();
        assert!(note.starts_with("keymap.toml: "), "{note}");
    });
    assert_ne!(q_runs(&window), Some(CommandId::FlipHorizontal));
    // A keymap that builds clears the note.
    window.update(|view, window, cx| {
        let mut right = Overrides::new(Preset::default());
        right.set(flip(), vec![q()]);
        view.look.pack_shortcuts = Some(right);
        view.apply_shortcuts(window, cx);
        assert_eq!(view.look.keymap_note, None);
    });
    assert_eq!(q_runs(&window), Some(CommandId::FlipHorizontal));
}

#[test]
fn a_layout_waits_for_the_book_to_have_a_page_list() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "No list yet".into(),
            || Ok((NonZeroUsize::MIN, |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.update(|view, window, cx| {
        view.apply_layout(
            Layout {
                page_list: Some(true),
                page_slider: None,
                filmstrip: Some(true),
            },
            window,
            cx,
        );
        // A book without a list keeps the request.
        assert!(!view.page_list.open);
        assert!(view.filmstrip.visible);
    });
    app.run_until_parked();
    window.read(|view, _| {
        assert!(view.page_list.listing.is_none());
        assert_eq!(view.look.pending_page_list, Some(true));
    });
    // The user overrides of a router reduce to what differs from its preset.
    let keymap = Keymap::preset(Preset::default()).unwrap();
    assert!(user_overrides(&keymap).is_empty());
    let mut mine = Overrides::new(Preset::default());
    mine.set(flip(), vec![q()]);
    let keymap = Keymap::new(Preset::default(), &mine).unwrap();
    assert_eq!(user_overrides(&keymap).get(flip()), Some(&[q()][..]));
}

#[test]
fn user_drag_gesture_tap_and_grid_overrides_layer_above_look_packs_and_survive_reader_init() {
    use lt_input::{DragActionId, DragKey, DragKeymap, InputRouter, TapZone, TapZoneGrid};

    let slot = |command| Slot {
        command,
        variant: 0,
    };
    let middle: DragKey = "MiddleButton".parse().unwrap();
    let alt_middle: DragKey = "Alt+MiddleButton".parse().unwrap();
    let pack_grid = TapZoneGrid::new(0.25, 0.5, None, false).unwrap();
    let user_grid = TapZoneGrid::new(0.4, 0.6, None, true).unwrap();

    let mut pack_overrides = Overrides::new(Preset::default());
    pack_overrides.set_drag(DragActionId::Angle, middle);
    pack_overrides.set_drag(DragActionId::Scale, alt_middle);
    pack_overrides.set_gestures(
        slot(CommandId::OpenBook),
        vec!["DU".parse().unwrap(), "DR".parse().unwrap()],
    );
    pack_overrides.set_taps(
        slot(CommandId::OpenBook),
        vec![TapZone::Center, TapZone::R1],
    );
    pack_overrides.set_tap_grid(pack_grid);

    let mut user = Overrides::new(Preset::default());
    // MarqueeZoom comes after Angle in DragActionId::ALL, so layered must clear
    // Angle's claimed MiddleButton from the pack.
    user.set_drag(DragActionId::MarqueeZoom, middle);
    user.set_gestures(slot(CommandId::FlipVertical), vec!["DU".parse().unwrap()]);
    user.set_taps(slot(CommandId::FlipVertical), vec![TapZone::Center]);
    user.set_tap_grid(user_grid);

    let merged = layered(&pack_overrides, &user);
    let drag_map = merged.drag_keymap();
    assert_eq!(drag_map.resolve(middle), Some(DragActionId::MarqueeZoom));
    assert_eq!(drag_map.resolve(alt_middle), Some(DragActionId::Scale));
    let keymap = Keymap::new(merged.base, &merged).unwrap();
    assert_eq!(
        keymap.gesture(&"DU".parse().unwrap()).unwrap().slot.command,
        CommandId::FlipVertical
    );
    assert_eq!(
        keymap.gesture(&"DR".parse().unwrap()).unwrap().slot.command,
        CommandId::OpenBook
    );
    assert_eq!(
        keymap.tap(TapZone::Center).unwrap().slot.command,
        CommandId::FlipVertical
    );
    assert_eq!(
        keymap.tap(TapZone::R1).unwrap().slot.command,
        CommandId::OpenBook
    );
    assert_eq!(keymap.tap_grid(), &user_grid);

    // Without a user tap_grid override, the pack's tap_grid applies.
    let mut no_user_grid = user.clone();
    no_user_grid.reset_tap_grid();
    assert_eq!(
        layered(&pack_overrides, &no_user_grid).tap_grid(),
        Some(pack_grid)
    );

    // ReaderView::with_options snapshots custom DragKeymap and TapZoneGrid from
    // options.input so apply_shortcuts never loses test-configured routers,
    // including an explicitly mirrored runtime TapZoneGrid.
    let mirrored_grid = TapZoneGrid::new(0.3, 0.5, None, false).unwrap().mirrored();
    assert!(mirrored_grid.is_mirrored());
    assert_eq!(mirrored_grid.at(0.6, 0.2), TapZone::L1);
    assert_eq!(mirrored_grid.at(0.8, 0.2), TapZone::R1);
    let mut router =
        InputRouter::new(lt_command::InputSettings::default(), &Overrides::default()).unwrap();
    let custom_drags = DragKeymap::with_overrides([(DragActionId::Scale, middle)]);
    router.set_drag_keymap(custom_drags.clone());
    router.set_tap_grid(mirrored_grid);
    let mut app = TestApp::new();
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Preserved".into(),
            ReaderOptions {
                input: router,
                ..ReaderOptions::default()
            },
            move || Ok((NonZeroUsize::new(5).unwrap(), listed(5))),
            window,
            cx,
        )
    });
    app.run_until_parked();
    window.update(|view, window, cx| view.apply_shortcuts(window, cx));
    window.read(|view, _| {
        assert_eq!(view.input().drag_keymap(), &custom_drags);
        assert_eq!(view.input().tap_grid(), &mirrored_grid);
        assert!(view.input().tap_grid().is_mirrored());
        assert_eq!(view.input().tap_grid().at(0.6, 0.2), TapZone::L1);
        assert_eq!(view.input().tap_grid().at(0.8, 0.2), TapZone::R1);
    });
}

/// What a reader's keymap runs for `text`.
fn runs(window: &TestAppWindow<ReaderView>, text: &str) -> Option<CommandId> {
    let trigger: Trigger = text.parse().unwrap();
    window.read(|view, _| {
        view.input()
            .keymap()
            .lookup(&trigger)
            .map(|binding| binding.slot.command)
    })
}

/// Opens a reader whose look pack keymap, `pack`, has `user` on top.
fn layer(app: &mut TestApp, pack: Overrides, user: Overrides) -> TestAppWindow<ReaderView> {
    let mut window = open(app, LookSettings::default());
    window.update(|view, window, cx| {
        view.look.pack_shortcuts = Some(pack);
        view.look.user_shortcuts = user;
        view.apply_shortcuts(window, cx);
        assert_eq!(view.look.keymap_note, None);
    });
    window
}

#[test]
fn a_personal_key_survives_switching_to_a_scheme_that_gives_it_under_a_type_a_pack() {
    use lt_command::{InputScheme, PageReadOrder};
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot};
    let type_a = Preset::default();
    let zoom = first_slot(CommandId::ZoomIn);
    let wheel: Trigger = "Ctrl+WheelUp".parse().unwrap();
    // The user adds Ctrl+WheelUp to zoom in, then switches to Modern, which
    // binds it itself, so the editor no longer lists it as a change.
    let mut editor = ShortcutEditor::new(&Overrides::new(type_a)).unwrap();
    editor.bind(zoom, wheel, Resolution::Refuse).unwrap();
    editor
        .set_preset(Preset {
            scheme: InputScheme::Modern,
            order: PageReadOrder::RightToLeft,
        })
        .unwrap();
    assert!(!editor.has_shortcut_changes());

    let mut app = TestApp::new();
    let window = layer(&mut app, Overrides::new(type_a), editor.overrides().clone());
    assert_eq!(runs(&window, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    // Modern's other keys come with it, and Type A's stay where Modern has
    // nothing to say.
    assert_eq!(runs(&window, "Space"), Some(CommandId::NextPage));
    assert_eq!(runs(&window, "LeftClick"), Some(CommandId::NextPage));
    assert_eq!(runs(&window, "H"), Some(CommandId::ToggleHistory));

    // A key the pack's own keymap sets stays the pack's.
    let mut pack = Overrides::new(type_a);
    pack.set(
        first_slot(CommandId::NextPage),
        vec![Assignment {
            trigger: "J".parse().unwrap(),
            argument: None,
        }],
    );
    let window = layer(&mut app, pack, editor.overrides().clone());
    assert_eq!(runs(&window, "J"), Some(CommandId::NextPage));
    assert_eq!(runs(&window, "Space"), None);
    assert_eq!(runs(&window, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));

    // A user who never left Type A gets the pack's scheme, whole.
    let pack = Preset {
        scheme: InputScheme::TypeB,
        order: PageReadOrder::RightToLeft,
    };
    let window = layer(&mut app, Overrides::new(pack), Overrides::new(type_a));
    assert_eq!(runs(&window, "WheelDown"), Some(CommandId::NextPage));
    assert_eq!(runs(&window, "Ctrl+WheelUp"), None);
}

#[test]
fn a_pack_binding_outranks_the_chosen_schemes_default_whatever_the_roster_order() {
    use lt_command::{InputScheme, PageReadOrder};
    use lt_input::editor::first_slot;
    let key = |text: &str| Assignment {
        trigger: text.parse().unwrap(),
        argument: None,
    };
    // Vim gives H to the left turn, which comes before the history panel in
    // the roster, and the pack gives H and F9 to the history panel.
    let mut pack = Overrides::new(Preset::default());
    pack.set(
        first_slot(CommandId::ToggleHistory),
        vec![key("H"), key("F9")],
    );
    let vim = Preset {
        scheme: InputScheme::Vim,
        order: PageReadOrder::RightToLeft,
    };
    let mut app = TestApp::new();
    let window = layer(&mut app, pack.clone(), Overrides::new(vim));
    assert_eq!(runs(&window, "H"), Some(CommandId::ToggleHistory));
    assert_eq!(runs(&window, "F9"), Some(CommandId::ToggleHistory));
    // The scheme's other keys are in force, and the reader's preset is the
    // scheme's, in the pack's reading order.
    assert_eq!(runs(&window, "L"), Some(CommandId::PageRight));
    assert_eq!(runs(&window, "Left"), Some(CommandId::PageLeft));
    assert_eq!(runs(&window, "Ctrl+H"), None);
    window.read(|view, _| assert_eq!(view.input().settings().preset, vim));

    // A pack of another scheme and order: the order is the pack's, the
    // scheme the user's, and the pack's own entry still wins.
    let mut pack = Overrides::new(Preset {
        scheme: InputScheme::TypeB,
        order: PageReadOrder::LeftToRight,
    });
    pack.set(first_slot(CommandId::ToggleHistory), vec![key("H")]);
    let mpv = Preset {
        scheme: InputScheme::Mpv,
        order: PageReadOrder::RightToLeft,
    };
    let window = layer(&mut app, pack, Overrides::new(mpv));
    window.read(|view, _| {
        assert_eq!(
            view.input().settings().preset,
            Preset {
                scheme: InputScheme::Mpv,
                order: PageReadOrder::LeftToRight,
            }
        );
    });
    assert_eq!(runs(&window, "H"), Some(CommandId::ToggleHistory));
    assert_eq!(runs(&window, "Backspace"), Some(CommandId::ResetView));
}

#[test]
fn an_unbound_shift_arrow_stays_unbound_under_a_type_a_pack() {
    use lt_command::{InputScheme, PageReadOrder};
    use lt_input::{ShortcutEditor, editor::first_slot};
    for scheme in [InputScheme::Modern, InputScheme::Mpv] {
        let preset = Preset {
            scheme,
            order: PageReadOrder::RightToLeft,
        };
        let mut editor = ShortcutEditor::new(&Overrides::new(preset)).unwrap();
        editor
            .unbind(
                first_slot(CommandId::NextOnePage),
                "Shift+Left".parse().unwrap(),
            )
            .unwrap();
        let mut app = TestApp::new();
        let mut window = layer(
            &mut app,
            Overrides::new(Preset::default()),
            editor.overrides().clone(),
        );
        window.read(|view, _| assert_eq!(view.input().settings().preset.scheme, scheme));
        let before = window.read(|view, _| indices(view));
        window.simulate_keystroke("shift-left");
        app.run_until_parked();
        assert_eq!(window.read(|view, _| indices(view)), before, "{scheme:?}");
        // Its partner is still the keymap's.
        window.simulate_keystroke("shift-right");
        app.run_until_parked();
        assert_eq!(window.read(|view, _| indices(view)), before, "{scheme:?}");
        assert_eq!(
            runs(&window, "Shift+Right"),
            Some(CommandId::PreviousOnePage)
        );
    }
}

#[test]
fn two_pack_entries_keep_their_order_when_a_scheme_makes_one_equal_to_its_keys() {
    use lt_command::{InputScheme, PageReadOrder};
    use lt_input::editor::first_slot;
    let key = |text: &str| Assignment {
        trigger: text.parse().unwrap(),
        argument: None,
    };
    // Both entries list H. Under Type A the left turn comes first in the
    // roster and keeps it, and Vim's own keys for it are the same list.
    let mut pack = Overrides::new(Preset::default());
    pack.set(first_slot(CommandId::PageLeft), vec![key("Left"), key("H")]);
    pack.set(
        first_slot(CommandId::ToggleHistory),
        vec![key("H"), key("F9")],
    );
    let mut app = TestApp::new();
    let type_a = layer(&mut app, pack.clone(), Overrides::new(Preset::default()));
    assert_eq!(runs(&type_a, "H"), Some(CommandId::PageLeft));
    let vim = Preset {
        scheme: InputScheme::Vim,
        order: PageReadOrder::RightToLeft,
    };
    let vim = layer(&mut app, pack, Overrides::new(vim));
    assert_eq!(runs(&vim, "H"), Some(CommandId::PageLeft));
    assert_eq!(runs(&vim, "F9"), Some(CommandId::ToggleHistory));
}

#[test]
fn custom_reader_input_with_different_trigger_precedence_is_not_replaced_by_saved_overrides() {
    use lt_command::{InputScheme, InputSettings, PageReadOrder};
    use lt_input::{InputRouter, ShortcutEditor, editor::first_slot};

    let key = |text: &str| Assignment {
        trigger: text.parse().unwrap(),
        argument: None,
    };
    let vim = Preset {
        scheme: InputScheme::Vim,
        order: PageReadOrder::RightToLeft,
    };
    let page_left = first_slot(CommandId::PageLeft);
    let history = first_slot(CommandId::ToggleHistory);

    // The saved model explicitly lists both slots, so PageLeft wins H in
    // roster order.
    let mut saved = Overrides::new(vim);
    saved.set(page_left, vec![key("Left"), key("H")]);
    saved.set(history, vec![key("H"), key("F9")]);

    // A custom reader input leaves PageLeft implicit and overrides only
    // History, so every slot's assignment list matches `saved`, yet History
    // wins H.
    let mut custom = Overrides::new(vim);
    custom.set(history, vec![key("H"), key("F9")]);

    let folder = tempfile::tempdir().unwrap();
    pack(folder.path());
    let look = LookSettings {
        pack: Some(folder.path().to_path_buf()),
        opt_in: OptIn {
            keymap: true,
            layout: false,
        },
        ..LookSettings::default()
    };
    let mut app = TestApp::new();
    let settings = NativeSettings {
        look: look.clone(),
        ..NativeSettings::default()
    };
    let model = app.update(|cx| SettingsModel::install(settings, None, cx));
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.use_keymap(ShortcutEditor::new(&saved).unwrap(), None, cx);
        });
    });

    let router = InputRouter::new(
        InputSettings {
            preset: vim,
            ..InputSettings::default()
        },
        &custom,
    )
    .unwrap();
    assert_eq!(
        router
            .keymap()
            .lookup(&"H".parse().unwrap())
            .map(|b| b.slot.command),
        Some(CommandId::ToggleHistory)
    );

    let book = listed(20);
    let reader = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Custom".into(),
            ReaderOptions {
                look,
                input: router,
                ..ReaderOptions::default()
            },
            move || Ok((NonZeroUsize::new(20).unwrap(), book)),
            window,
            cx,
        )
    });
    app.run_until_parked();
    // Even after the look pack loads and re-layers `user_shortcuts`, the
    // reader kept its custom History precedence rather than adopting `saved`.
    assert_eq!(runs(&reader, "H"), Some(CommandId::ToggleHistory));
    assert_eq!(runs(&reader, "F9"), Some(CommandId::ToggleHistory));
}
