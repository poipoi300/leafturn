use std::{fs, path::Path};

use gpui_kit::{
    Element as _, KeyUpEvent, Keystroke, MouseButton, Role, TestApp, TestAppWindow, Toggled,
    WindowHandle, point, px,
};
use lt_command::{Argument, Background, CommandId};
use lt_core::{book_setting::PageMode, view_transform::TransformCenter};
use lt_settings::native::{
    NativeSettings, SettingsFile,
    catalog::{self, Page},
};
use lt_theme::{BackgroundMode, ColorToken, ThemeType};
use toml::Table;

use super::*;
use crate::reader::settings::SettingsModel;
use crate::reader::{
    ReaderOptions, ReaderView, ThemeSource,
    tests::page,
    theme::{
        Choice, alpha,
        chrome_contrast::{BUILT_INS, contrast, over, theme},
    },
};

fn reader(app: &mut TestApp, options: ReaderOptions) -> TestAppWindow<ReaderView> {
    app.open_window(move |window, cx| {
        ReaderView::with_options(
            "Sample".into(),
            options,
            || Ok((3.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    })
}

/// Installs the settings and opens a reader and a settings window on them.
fn open(
    app: &mut TestApp,
    settings: NativeSettings,
    file: Option<&Path>,
) -> (TestAppWindow<ReaderView>, TestAppWindow<SettingsWindow>) {
    let options = ReaderOptions {
        transforms: settings.view_transforms,
        background: settings.background,
        canvas: settings.canvas,
        ..ReaderOptions::default()
    };
    let theme = settings.theme;
    let model = app.update(|cx| {
        gpui_kit::init(cx);
        SettingsModel::install(settings, file.map(Path::to_path_buf), cx)
    });
    let mut reader = reader(app, options);
    reader.update(|view, window, cx| view.select_theme(theme.into(), window, cx));
    let root = reader.root();
    let mut window =
        app.open_window(move |window, cx| SettingsWindow::new(model, &root, window, cx));
    window.draw();
    (reader, window)
}

fn search(window: &mut TestAppWindow<SettingsWindow>, query: &str) {
    window.simulate_keystroke("secondary-f");
    window.update(|view, window, cx| view.clear_search(window, cx));
    window.simulate_input(query);
    window.draw();
}

fn found(window: &TestAppWindow<SettingsWindow>) -> Option<&'static str> {
    window.read(|view, _| view.found().map(|setting| setting.path))
}

fn setting(path: &str) -> &'static catalog::Setting {
    catalog::find(path).unwrap()
}

fn editing(window: &mut TestAppWindow<SettingsWindow>, path: &str) -> bool {
    window.update(|view, window, _| view.is_editing(setting(path), window))
}

fn activate_focused<V: 'static + gpui_kit::Render>(window: &mut TestAppWindow<V>) {
    window.simulate_keystroke("enter");
    window.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
    window.draw();
}

/// What assistive technology reads from one element.
#[derive(Debug, PartialEq)]
struct Node {
    role: Option<Role>,
    name: String,
    toggled: Option<Toggled>,
    selected: Option<bool>,
    value: Option<String>,
}

fn node(element: impl gpui_kit::IntoElement) -> Node {
    let element = element.into_element();
    let mut info = Default::default();
    element.write_a11y_info(&mut info);
    Node {
        role: element.a11y_role(),
        name: info.label().unwrap_or_default().to_owned(),
        toggled: info.toggled(),
        selected: info.is_selected(),
        value: info.value().map(str::to_owned),
    }
}

fn named(role: Role, name: &str) -> Node {
    Node {
        role: Some(role),
        name: name.into(),
        toggled: None,
        selected: None,
        value: None,
    }
}

#[test]
fn settings_window_finds_settings_by_leafturn_and_neeview_names() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.read(|view, _| {
        assert_eq!(view.page(), Page::Appearance);
        assert_eq!(view.found(), None);
    });

    // Leafturn's names, then NeeView's config paths in any case, open the
    // page that holds the best match and highlight it.
    for (query, page, expected) in [
        ("canvas", Page::Appearance, "Background.BackgroundType"),
        ("theme.themetype", Page::Appearance, "Theme.ThemeType"),
        ("rotation centre", Page::View, "View.RotateCenter"),
        ("view.rotatecenter", Page::View, "View.RotateCenter"),
        ("rotate center", Page::View, "View.RotateCenter"),
        (
            "booksettingpolicy.pagemode",
            Page::Opening,
            "BookSettingPolicy.PageMode",
        ),
        ("facing", Page::Book, "BookSettingDefault.PageMode"),
        (
            "backgroundtype",
            Page::Appearance,
            "Background.BackgroundType",
        ),
        ("scrollduration", Page::View, "View.ScrollDuration"),
    ] {
        search(&mut window, query);
        assert_eq!(found(&window), Some(expected), "{query}");
        window.read(|view, _| {
            assert_eq!(view.page(), page, "{query}");
            let visible = view.visible(page);
            assert!(visible.iter().all(|setting| setting.matches(query)));
            assert!(visible.iter().any(|setting| setting.path == expected));
        });
    }

    // Matching pages show counts; the others show what is missing.
    search(&mut window, "keep");
    window.read(|view, _| {
        let keep: Vec<_> = view.visible(Page::View).iter().map(|s| s.path).collect();
        for key in [
            "Angle",
            "AngleBooks",
            "Scale",
            "ScaleBooks",
            "Flip",
            "FlipBooks",
            "PageTransform",
        ] {
            assert!(
                keep.contains(&format!("View.IsKeep{key}").as_str()),
                "{key}"
            );
        }
        assert!(view.visible(Page::Appearance).is_empty());
        // "Entry keeps the archive's order" comes first.
        assert_eq!(view.page(), Page::Book);
    });

    // Enter goes to the best match's control.
    search(&mut window, "canvas");
    window.simulate_keystroke("enter");
    assert!(editing(&mut window, "Background.BackgroundType"));

    // Escape clears the search and shows every setting again.
    window.simulate_keystroke("escape");
    window.read(|view, _| {
        assert_eq!(view.found(), None);
        assert_eq!(view.visible(Page::Appearance).len(), 5);
        assert_eq!(view.page(), Page::Appearance);
    });

    // An unmatched search leaves the page and highlights nothing.
    search(&mut window, "zzzz");
    window.read(|view, _| {
        assert_eq!(view.found(), None);
        assert!(view.visible(view.page()).is_empty());
    });
    // Down also leaves the search field for the best match.
    search(&mut window, "page change time");
    window.simulate_keystroke("down");
    assert!(editing(&mut window, "View.PageMoveDuration"));
}

#[test]
fn settings_edits_apply_live_and_persist_sparsely() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut app = TestApp::new();
    let (reader, mut window) = open(&mut app, NativeSettings::default(), Some(&path));
    reader.read(|view, _| {
        assert_eq!(view.appearance.background, BackgroundMode::Themed);
        assert_eq!(view.appearance.choice, Choice::Dark);
    });

    // Arrow keys move through a choice and apply each step at once.
    search(&mut window, "canvas");
    window.simulate_keystrokes("enter right");
    reader.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::Black));
    search(&mut window, "theme type");
    window.simulate_keystrokes("enter right");
    reader.read(|view, _| assert_eq!(view.appearance.choice, Choice::System));
    window.simulate_keystroke("left");
    reader.read(|view, _| assert_eq!(view.appearance.choice, Choice::Dark));
    search(&mut window, "rotation centre");
    window.simulate_keystrokes("enter right");
    reader.read(|view, _| {
        assert_eq!(
            view.transforms.preferences.rotate_center,
            TransformCenter::Target
        );
    });
    search(&mut window, "rotation snap");
    window.simulate_keystrokes("enter right right");
    reader.read(|view, _| assert_eq!(view.transforms.preferences.angle_frequency, 10.0));
    window.simulate_keystroke("home");
    // A book default applies to the next book, not this one.
    search(&mut window, "booksettingdefault.pagemode");
    window.simulate_keystrokes("enter right");
    window.read(|view, cx| {
        let settings = view.model.read(cx).settings();
        assert_eq!(settings.default_book.page_mode, PageMode::WidePage);
        assert_eq!(settings.view_transforms.angle_frequency, 0.0);
    });
    reader.read(|view, _| assert_eq!(view.transforms.book.page_mode, PageMode::SinglePage));

    // A toggle takes Enter; a second Enter puts the default back.
    search(&mut window, "include subfolders");
    window.simulate_keystroke("enter");
    activate_focused(&mut window);
    activate_focused(&mut window);
    app.run_until_parked();

    // Only the values that differ from the defaults are written.
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    let written = |table: &str| {
        document[table]
            .as_table()
            .unwrap()
            .iter()
            .filter(|(key, _)| *key != "default_source")
            .map(|(key, value)| format!("{key} = {value}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(written("Theme"), Vec::<String>::new());
    assert_eq!(written("Background"), [r#"BackgroundType = "Black""#]);
    assert_eq!(written("View"), [r#"RotateCenter = "Target""#]);
    assert_eq!(written("BookSettingDefault"), [r#"PageMode = "WidePage""#]);
    for table in ["BookSetting", "BookSettingPolicy"] {
        assert_eq!(written(table), Vec::<String>::new(), "{table}");
    }

    // A reset removes its key again.
    search(&mut window, "canvas");
    window.read(|view, cx| {
        assert!(!setting("Background.BackgroundType").is_default(view.model.read(cx).settings()));
    });
    // Reset comes before the control, as it reads.
    window.simulate_keystrokes("enter shift-tab");
    window.update(|view, window, _| {
        let reset = &view.resets[index(setting("Background.BackgroundType"))];
        assert!(reset.is_focused(window));
    });
    activate_focused(&mut window);
    reader.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::Themed));
    // Focus moves from the departing button to the setting's control.
    assert!(editing(&mut window, "Background.BackgroundType"));
    app.run_until_parked();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert!(document["Background"].get("BackgroundType").is_none());

    // The file reloads into a new session with the same values.
    let saved = file.load().unwrap().settings().clone();
    assert_eq!(saved.view_transforms.rotate_center, TransformCenter::Target);
    assert_eq!(saved.default_book.page_mode, PageMode::WidePage);
    let mut black = saved.clone();
    black.background = BackgroundMode::White;
    file.save(&black).unwrap();
    let mut next = TestApp::new();
    let reloaded = file.load().unwrap().settings().clone();
    let (reader, window) = open(&mut next, reloaded.clone(), Some(&path));
    reader.read(|view, _| {
        assert_eq!(view.appearance.background, BackgroundMode::White);
        assert_eq!(view.transforms.preferences, reloaded.view_transforms);
    });
    window.read(|view, cx| assert_eq!(view.model.read(cx).settings(), &reloaded));
}

#[test]
fn settings_window_is_keyboard_navigable_with_accessible_names() {
    let mut app = TestApp::new();
    let (mut reader, mut window) = open(&mut app, NativeSettings::default(), None);
    let search_focused = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, cx| view.search.read(cx).focus_handle(cx).is_focused(window))
    };
    assert!(search_focused(&mut window));

    // Tab reaches the selected page, then each control in order.
    window.simulate_keystroke("tab");
    window.update(|view, window, _| assert!(view.tabs[0].is_focused(window)));
    // The other pages are not tab stops.
    window.simulate_keystroke("tab");
    assert!(editing(&mut window, "Theme.ThemeType"));
    window.simulate_keystroke("shift-tab");
    window.update(|view, window, _| assert!(view.tabs[0].is_focused(window)));
    window.simulate_keystroke("shift-tab");
    assert!(search_focused(&mut window));
    window.simulate_keystroke("tab");
    window.simulate_keystrokes("down down");
    window.update(|view, window, _| {
        assert_eq!(view.page(), Page::Opening);
        assert!(view.tabs[2].is_focused(window));
    });
    window.simulate_keystrokes("end up home");
    window.read(|view, _| assert_eq!(view.page(), Page::Appearance));
    window.simulate_keystrokes("end tab");
    assert!(editing(&mut window, "View.RotateCenter"));
    window.simulate_keystroke("tab");
    assert!(editing(&mut window, "View.ScaleCenter"));
    window.simulate_keystroke("shift-tab");
    assert!(editing(&mut window, "View.RotateCenter"));
    // Tabbing past the fold scrolls the focused row into view.
    let offset = |window: &mut TestAppWindow<SettingsWindow>| {
        window.draw();
        window.read(|view, _| view.scroll.offset().y)
    };
    assert_eq!(offset(&mut window), px(0.0));
    for _ in 0..8 {
        window.simulate_keystroke("tab");
    }
    assert!(offset(&mut window) < px(0.0));
    for _ in 0..8 {
        window.simulate_keystroke("shift-tab");
    }
    assert!(editing(&mut window, "View.RotateCenter"));
    // The other pages are not tab stops: Shift-Tab returns to the selected one.
    window.simulate_keystroke("shift-tab");
    window.update(|view, window, _| assert!(view.tabs[3].is_focused(window)));
    window.simulate_keystroke("secondary-f");
    assert!(search_focused(&mut window));

    // Numbers step with the arrows and jump with Home and End.
    search(&mut window, "rotation snap");
    window.simulate_keystrokes("enter end");
    let snap = setting("View.AngleFrequency");
    let value = |window: &TestAppWindow<SettingsWindow>| {
        window.read(|view, cx| snap.value(view.model.read(cx).settings()))
    };
    assert_eq!(value(&window), SettingValue::Number(90.0));
    window.simulate_keystrokes("pagedown left");
    assert_eq!(value(&window), SettingValue::Number(35.0));
    window.simulate_keystrokes("home left");
    assert_eq!(value(&window), SettingValue::Number(0.0));

    // Every control names itself and its state.
    window.update(|view, window, cx| {
        let tab = |position| {
            node(view.tab(
                Page::ALL[position],
                position,
                Palette::new(&view.theme),
                window,
                cx,
            ))
        };
        assert_eq!(
            tab(3),
            Node {
                selected: Some(true),
                ..named(Role::Tab, "View")
            }
        );
        assert_eq!(
            tab(0),
            Node {
                selected: Some(false),
                ..named(Role::Tab, "Appearance")
            }
        );
        let palette = Palette::new(&view.theme);
        let theme = setting("Theme.ThemeType");
        let catalog::Control::Choice(choices) = theme.control else {
            unreachable!()
        };
        let dark = SettingValue::Text("Dark".into());
        assert_eq!(
            node(view.choices(theme, choices, &dark, palette, window, cx)),
            named(Role::RadioGroup, "Theme")
        );
        let radio = |label: &str, checked| Node {
            toggled: Some(if checked {
                Toggled::True
            } else {
                Toggled::False
            }),
            ..named(Role::RadioButton, label)
        };
        assert_eq!(
            node(chip((0, 0), "Dark", true, false, palette)),
            radio("Dark", true)
        );
        assert_eq!(
            node(chip((0, 1), "Light", false, false, palette)),
            radio("Light", false)
        );
        let subfolders = setting("BookSettingDefault.IsRecursiveFolder");
        assert_eq!(
            node(view.toggle(subfolders, true, palette, window, cx)),
            Node {
                toggled: Some(Toggled::True),
                ..named(Role::Switch, "Include subfolders")
            }
        );
        let catalog::Control::Number(range) = snap.control else {
            unreachable!()
        };
        assert_eq!(
            node(view.number(
                snap,
                range,
                &SettingValue::Number(15.0),
                palette,
                window,
                cx
            )),
            Node {
                value: Some("15°".into()),
                ..named(Role::SpinButton, "Rotation snap")
            }
        );
        let canvas = setting("Background.BackgroundType");
        assert_eq!(
            node(view.reset(canvas, &canvas.default_value(), palette, cx)),
            named(Role::Button, "Reset Canvas to Match theme")
        );
        let row = node(view.row(canvas, palette, window, cx));
        assert_eq!(row, named(Role::Group, "Canvas"));
    });
    reader.update(|view, _, cx| {
        assert_eq!(
            node(view.settings_button(cx)),
            named(Role::Button, "Settings")
        );
    });

    // Escape clears a blank-looking search rather than closing.
    window.simulate_keystroke("secondary-f");
    window.update(|view, window, cx| {
        view.search
            .update(cx, |search, cx| search.set_value("  ", window, cx));
        view.set_query("  ", cx);
    });
    window.simulate_keystroke("escape");
    window.read(|view, cx| assert!(view.search.read(cx).value().is_empty()));
    assert!(app.windows().contains(&window.handle().into()));
    // Escape with an empty search closes the window.
    window.read(|view, _| assert_eq!(view.found(), None));
    let handle = window.handle();
    window.simulate_keystroke("escape");
    assert!(!app.windows().contains(&handle.into()));
    // The reader is unaffected.
    reader.simulate_keystroke("t");
    reader.read(|view, _| assert_eq!(view.appearance.choice, Choice::System));
}

fn settings_handle(app: &TestApp) -> Option<WindowHandle<SettingsWindow>> {
    app.read(SettingsWindow::handle)
        .and_then(|handle| handle.downcast::<SettingsWindow>())
}

#[test]
fn the_shortcut_toolbar_and_command_open_one_settings_window() {
    let mut app = TestApp::new();
    app.update(gpui_kit::init);
    // Without a host model the window still opens, for this session only.
    let mut reader = reader(&mut app, ReaderOptions::default());
    assert!(settings_handle(&app).is_none());
    reader.simulate_keystroke("secondary-,");
    app.run_until_parked();
    let first = settings_handle(&app).expect("Ctrl+, opens the settings window");
    let windows = app.windows().len();
    app.read(|cx| {
        let model = SettingsModel::global(cx).unwrap();
        assert!(model.read(cx).file().is_none());
    });

    // Again, from the shortcut, the toolbar or the command: the same window.
    reader.simulate_keystroke("secondary-,");
    app.run_until_parked();
    assert_eq!(app.windows().len(), windows);
    reader.update(|view, window, cx| {
        let command = CommandId::OpenSettings.spec().invocation(None).unwrap();
        assert!(view.dispatch_settings(command, window, cx));
        let other = CommandId::SetBackground
            .spec()
            .invocation(Some(Argument::Background(Background::White)))
            .unwrap();
        assert!(!view.dispatch_settings(other, window, cx));
    });
    app.run_until_parked();
    assert_eq!(app.windows().len(), windows);
    assert_eq!(settings_handle(&app), Some(first));

    // Edits made in the window reach the reader that opened it.
    app.update(|cx| {
        first
            .update(cx, |view, _, cx| {
                view.edit(
                    setting("Background.BackgroundType"),
                    SettingValue::Text("White".into()),
                    cx,
                );
            })
            .unwrap();
    });
    reader.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::White));

    // Closed, it opens anew; the command palette reaches it by ID.
    app.update(|cx| {
        first
            .update(cx, |_, window, _| window.remove_window())
            .unwrap()
    });
    app.run_until_parked();
    assert!(settings_handle(&app).is_none());
    reader.update(|view, window, cx| {
        let command = CommandId::from_dotted("app.settings").unwrap();
        view.dispatch_settings(command.spec().invocation(None).unwrap(), window, cx);
    });
    app.run_until_parked();
    let second = settings_handle(&app).expect("the command opens a new window");
    assert_ne!(second, first);
    app.update(|cx| {
        second
            .update(cx, |_, window, _| window.remove_window())
            .unwrap()
    });

    // The toolbar button sits at the right of the narrowest window.
    for width in [570.0, 800.0] {
        let mut app = TestApp::new();
        app.update(gpui_kit::init);
        let mut reader = app.open_window_with_options(
            gpui_kit::WindowOptions {
                window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::new(
                    point(px(0.0), px(0.0)),
                    gpui_kit::size(px(width), px(320.0)),
                ))),
                ..gpui_kit::WindowOptions::default()
            },
            |window, cx| {
                ReaderView::new(
                    "A long book title that the toolbar truncates first".into(),
                    || Ok((3.try_into().unwrap(), |index| Ok(page(index)))),
                    window,
                    cx,
                )
            },
        );
        reader.update(|view, window, cx| view.select_theme(ThemeSource::Safe, window, cx));
        reader.draw();
        let pad = if width < 800.0 { 8.0 } else { 20.0 };
        let gear = point(px(width - pad - 15.0), px(24.0));
        reader.simulate_mouse_move(gear);
        reader.simulate_click(gear, MouseButton::Left);
        app.run_until_parked();
        assert!(settings_handle(&app).is_some(), "settings at {width}px");
    }
}

#[test]
fn toolbar_choices_reach_every_reader_and_persist() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut app = TestApp::new();
    let (mut first, window) = open(&mut app, NativeSettings::default(), Some(&path));
    let mut second = reader(&mut app, ReaderOptions::default());

    first.simulate_keystroke("t");
    second.read(|view, _| assert_eq!(view.appearance.choice, Choice::System));
    let command = CommandId::SetBackground
        .spec()
        .invocation(Some(Argument::Background(Background::White)))
        .unwrap();
    second.update(|view, _, cx| assert!(view.dispatch_background(command, cx)));
    first.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::White));
    window.read(|view, cx| {
        let settings = view.model.read(cx).settings();
        assert_eq!(settings.theme, ThemeType::System);
        assert_eq!(settings.background, BackgroundMode::White);
    });

    // The settings window follows the theme of the reader that opened it.
    first.simulate_keystrokes("t t");
    window.read(|view, _| assert_eq!(view.theme, theme(Choice::Dark)));
    first.simulate_keystroke("t");
    window.read(|view, _| assert_eq!(view.theme, theme(Choice::System)));

    // A session theme yields to an explicit choice in any window.
    first.update(|view, window, cx| view.select_theme(ThemeSource::Safe, window, cx));
    second.simulate_keystroke("t");
    first.read(|view, _| assert_eq!(view.appearance.choice, Choice::Light));
    window.read(|view, _| assert_eq!(view.theme, theme(Choice::Light)));

    // With its reader gone, the window still restyles for a theme edit.
    first.update(|_, window, _| window.remove_window());
    app.run_until_parked();
    second.simulate_keystroke("t");
    window.read(|view, _| assert_eq!(view.theme, theme(Choice::Dark)));
    second.simulate_keystroke("t");

    app.run_until_parked();
    let saved = file.load().unwrap().settings().clone();
    assert_eq!(saved.theme, ThemeType::System);
    assert_eq!(saved.background, BackgroundMode::White);
}

#[test]
fn edits_are_written_in_order_and_a_failed_write_keeps_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let theme = setting("Theme.ThemeType");
    let canvas = setting("Background.BackgroundType");
    let app = gpui_kit::TestAppContext::single();
    let model =
        app.update(|cx| SettingsModel::install(NativeSettings::default(), Some(path.clone()), cx));
    let edit = |setting, value: &str, cx: &mut gpui_kit::App| {
        model.update(cx, |model, cx| {
            model
                .edit(setting, SettingValue::Text(value.into()), cx)
                .unwrap();
        });
    };

    // An unreadable file is left for the user to correct.
    fs::write(&path, "schema_version = 99\n").unwrap();
    app.update(|cx| edit(theme, "Light", cx));
    app.run_until_parked();
    assert_eq!(fs::read_to_string(&path).unwrap(), "schema_version = 99\n");

    // A burst is written once, in order, onto what the file holds.
    fs::remove_file(&path).unwrap();
    file.save(&NativeSettings {
        background: BackgroundMode::Black,
        ..NativeSettings::default()
    })
    .unwrap();
    app.update(|cx| {
        for value in ["Light", "System", "Dark"] {
            edit(theme, value, cx);
        }
        edit(theme, "System", cx);
    });
    app.run_until_parked();
    let saved = file.load().unwrap().settings().clone();
    assert_eq!(saved.theme, ThemeType::System);
    assert_eq!(saved.background, BackgroundMode::Black);

    // A refused value changes nothing and is never queued.
    let refused = app.update(|cx| {
        model.update(cx, |model, cx| {
            model.edit(canvas, SettingValue::Text("Check".into()), cx)
        })
    });
    assert!(refused.is_err());

    // Quitting writes what is queued; later edits are dropped.
    app.update(|cx| {
        edit(theme, "Light", cx);
        cx.shutdown();
        edit(theme, "Dark", cx);
    });
    app.run_until_parked();
    assert_eq!(file.load().unwrap().settings().theme, ThemeType::Light);
}

#[test]
fn settings_window_colours_meet_wcag_on_every_surface() {
    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let ink = theme.color(ColorToken::OsdForeground);
        let surface = over(theme.osd_background(BackgroundMode::Themed), 1.0, [0.0; 3]);
        let fill = |token| over(theme.color(token), 1.0, surface);
        // Rows sit on the surface, or on the current fill when found.
        for (background, base) in [
            ("surface", surface),
            ("found row", fill(ColorToken::ListCurrentBackground)),
        ] {
            for (pair, fraction, minimum) in [
                ("text and focus rings", 1.0, 4.5),
                ("muted text", alpha::MUTED_TEXT, 4.5),
                ("control boundaries", alpha::HOVER_BORDER, 3.0),
            ] {
                let ratio = contrast(over(ink, fraction, base), base);
                assert!(
                    ratio >= minimum,
                    "{name}: {pair} on the {background} is {ratio:.2}:1, needs {minimum}:1"
                );
            }
            // A checked choice and an on switch are ink tiles.
            let tile = over(ink, 1.0, base);
            assert!(
                contrast(tile, base) >= 3.0,
                "{name}: checked tile on {background}"
            );
        }
        // The surface-coloured label inside a checked tile.
        let tile = over(ink, 1.0, surface);
        assert!(contrast(surface, tile) >= 4.5, "{name}: checked label");
    }
}

fn set_canvas(color: Background) -> lt_command::Invocation {
    CommandId::SetBackground
        .spec()
        .invocation(Some(Argument::Background(color)))
        .unwrap()
}

/// Types `text` into the `#RRGGBB` field of the colour setting at `path`,
/// shown with every other setting of its page.
fn type_colour(window: &mut TestAppWindow<SettingsWindow>, path: &str, text: &str) {
    window.update(|view, window, cx| view.clear_search(window, cx));
    window.draw();
    window.update(|view, window, cx| {
        let field = view.hex[index(setting(path))].clone().unwrap();
        field.update(cx, |field, cx| {
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
    });
    window.simulate_input(text);
    window.draw();
}

fn field(window: &TestAppWindow<SettingsWindow>, path: &str) -> String {
    window.read(|view, cx| {
        view.hex[index(setting(path))]
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()
    })
}

#[test]
fn canvas_black_and_white_use_the_configured_colours() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut app = TestApp::new();
    let (mut reader, mut window) = open(&mut app, NativeSettings::default(), Some(&path));
    let canvas =
        |reader: &TestAppWindow<ReaderView>| reader.read(|view, _| view.appearance.canvas());
    // By default they paint NeeView's black and white.
    reader.update(|view, _, cx| {
        for (color, painted) in [
            (Background::Black, [0, 0, 0, 255]),
            (Background::White, [255; 4]),
        ] {
            assert!(view.dispatch_background(set_canvas(color), cx));
            assert_eq!(view.appearance.canvas(), painted);
        }
    });
    assert_eq!(field(&window, "Background.WhiteColor"), "#FFFFFF");

    // A swatch applies at once, chosen by name with the keyboard.
    search(&mut window, "white canvas colour");
    window.simulate_keystroke("enter");
    assert!(editing(&mut window, "Background.WhiteColor"));
    window.simulate_keystroke("right");
    assert_eq!(canvas(&reader), [0xF4, 0xF1, 0xEA, 255]);
    assert_eq!(field(&window, "Background.WhiteColor"), "#F4F1EA");
    // The toolbar's surface is laid over the configured canvas.
    reader.read(|view, _| {
        let theme = &view.appearance.theme;
        assert_eq!(
            view.appearance.surface(),
            crate::reader::theme::paint(theme.osd_over([0xF4, 0xF1, 0xEA, 255]))
        );
    });

    // Any colour can be typed, with or without `#`, and applies on Enter.
    reader
        .update(|view, _, cx| assert!(view.dispatch_background(set_canvas(Background::Black), cx)));
    type_colour(&mut window, "Background.BlackColor", "1c1814");
    window.simulate_keystroke("enter");
    window.draw();
    assert_eq!(canvas(&reader), [0x1C, 0x18, 0x14, 255]);
    assert_eq!(field(&window, "Background.BlackColor"), "#1C1814");
    // A value that is not a colour is refused and changes nothing.
    type_colour(&mut window, "Background.BlackColor", "#12");
    window.simulate_keystroke("enter");
    window.draw();
    window.read(|view, _| {
        let error = view.error.as_deref().unwrap();
        assert!(
            error.contains("Black canvas colour") && error.contains("#RRGGBB"),
            "{error}"
        );
    });
    assert_eq!(canvas(&reader), [0x1C, 0x18, 0x14, 255]);
    // Typing the saved colour again clears the refusal and shows the field
    // as the file spells it.
    type_colour(&mut window, "Background.BlackColor", "#1c1814");
    window.simulate_keystroke("enter");
    window.draw();
    window.read(|view, _| assert_eq!(view.error, None));
    assert_eq!(field(&window, "Background.BlackColor"), "#1C1814");
    // Leaving the field applies what it holds.
    type_colour(&mut window, "Background.BlackColor", "#101820");
    window.update(|_, window, _| window.activate_window());
    window.draw();
    window.simulate_keystroke("tab");
    window.draw();
    app.run_until_parked();
    assert_eq!(canvas(&reader), [0x10, 0x18, 0x20, 255]);
    window.read(|view, _| assert_eq!(view.error, None));

    // Both are saved sparsely under Leafturn's keys and reach a new reader.
    app.run_until_parked();
    let text = fs::read_to_string(&path).unwrap();
    let document: Table = text.parse().unwrap();
    let table = document["Background"].as_table().unwrap();
    assert_eq!(table["BlackColor"].as_str(), Some("#101820"), "{text}");
    assert_eq!(table["WhiteColor"].as_str(), Some("#F4F1EA"), "{text}");
    assert_eq!(table["BackgroundType"].as_str(), Some("Black"), "{text}");
    assert!(!table.contains_key("AutoIntensity"), "{text}");
    let saved = file.load().unwrap().settings().clone();
    assert_eq!(saved.canvas.black, [0x10, 0x18, 0x20, 255]);
    assert_eq!(saved.canvas.white, [0xF4, 0xF1, 0xEA, 255]);
    let reopened = reader_with(
        &mut app,
        ReaderOptions {
            background: BackgroundMode::White,
            canvas: saved.canvas,
            ..ReaderOptions::default()
        },
    );
    assert_eq!(canvas(&reopened), [0xF4, 0xF1, 0xEA, 255]);

    // A reset returns to black, and the file drops the key.
    window.update(|view, _, cx| {
        let black = setting("Background.BlackColor");
        view.edit(black, black.default_value(), cx);
    });
    assert_eq!(canvas(&reader), [0, 0, 0, 255]);
    assert_eq!(field(&window, "Background.BlackColor"), "#000000");
    app.run_until_parked();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert!(
        !document["Background"]
            .as_table()
            .unwrap()
            .contains_key("BlackColor")
    );
}

fn reader_with(app: &mut TestApp, options: ReaderOptions) -> TestAppWindow<ReaderView> {
    reader(app, options)
}
