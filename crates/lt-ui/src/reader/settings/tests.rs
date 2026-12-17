use std::{fs, path::Path};

use gpui_kit::{
    Context, Element as _, Entity, EntityInputHandler as _, KeyUpEvent, Keystroke, MouseButton,
    Role, TestApp, TestAppWindow, Toggled, WindowHandle, point, px,
};
use lt_command::{Argument, Background, CommandId};
use lt_core::{
    book_setting::PageMode,
    slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction},
    view_transform::TransformCenter,
};
use lt_settings::native::{
    NativeSettings, SettingsFile, SliderSettings,
    catalog::{self, Page},
};
use lt_theme::{BackgroundMode, ColorToken, ThemeType};
use toml::Table;

use super::shortcuts::{
    Edge, ZONE_ALTERNATE_FILL, ZONE_FILL, preview_caption, preview_description, preview_fills,
    preview_zones,
};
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
use gpui_kit::component::input::InputState;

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
        canvas: settings.canvas.clone(),
        slider: settings.slider,
        look: settings.look.clone(),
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
    expanded: Option<bool>,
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
        expanded: info.is_expanded(),
        value: info.value().map(str::to_owned),
    }
}

fn named(role: Role, name: &str) -> Node {
    Node {
        role: Some(role),
        name: name.into(),
        toggled: None,
        selected: None,
        expanded: None,
        value: None,
    }
}

#[test]
fn settings_window_finds_settings_by_leafturn_and_neeview_names() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.read(|view, _| {
        assert_eq!(view.page(), Section::Settings(Page::Appearance));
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
        ("slider thickness", Page::Slider, "Slider.Thickness"),
        (
            "slider.mousewheelaction",
            Page::Slider,
            "Slider.MouseWheelAction",
        ),
        (
            "wheel over the slider",
            Page::Slider,
            "Slider.MouseWheelAction",
        ),
        (
            "page number position",
            Page::Slider,
            "Slider.SliderIndexLayout",
        ),
        ("sliderdirection", Page::Slider, "Slider.SliderDirection"),
        ("spreads", Page::Slider, "Slider.IsSyncPageMode"),
        (
            "filmstrip link",
            Page::Slider,
            "Slider.IsSliderLinkedFilmStrip",
        ),
        ("show the page slider", Page::Slider, "Slider.IsEnabled"),
    ] {
        search(&mut window, query);
        assert_eq!(found(&window), Some(expected), "{query}");
        window.read(|view, _| {
            assert_eq!(view.page(), Section::Settings(page), "{query}");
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
        assert_eq!(view.page(), Section::Settings(Page::Book));
    });

    // Enter goes to the best match's control.
    search(&mut window, "canvas");
    window.simulate_keystroke("enter");
    assert!(editing(&mut window, "Background.BackgroundType"));

    // Escape clears the search and shows every setting again.
    window.simulate_keystroke("escape");
    window.read(|view, _| {
        assert_eq!(view.found(), None);
        // Every Appearance row, including the language chooser. The
        // Black/White/Custom shades refine their choices instead.
        assert_eq!(view.visible(Page::Appearance).len(), 8);
        assert_eq!(view.page(), Section::Settings(Page::Appearance));
    });

    // An unmatched search leaves the page and highlights nothing.
    search(&mut window, "zzzz");
    window.read(|view, _| {
        assert_eq!(view.found(), None);
        assert!(matches!(view.page(), Section::Settings(page) if view.visible(page).is_empty()));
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
        assert_eq!(view.page(), Section::Settings(Page::Opening));
        assert!(view.tabs[2].is_focused(window));
    });
    window.simulate_keystrokes("end up home");
    window.read(|view, _| assert_eq!(view.page(), Section::Settings(Page::Appearance)));
    // Scripts is the last page, after Shortcuts, Loupe, Slider and View.
    window.simulate_keystroke("end");
    window.read(|view, _| assert_eq!(view.page(), Section::Scripts));
    window.simulate_keystrokes("up");
    window.read(|view, _| assert_eq!(view.page(), Section::Shortcuts));
    window.simulate_keystrokes("up");
    window.read(|view, _| assert_eq!(view.page(), Section::Settings(Page::Loupe)));
    window.simulate_keystrokes("up");
    window.read(|view, _| assert_eq!(view.page(), Section::Settings(Page::Slider)));
    window.simulate_keystrokes("up tab");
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
                Section::ALL[position],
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
        view.set_query("  ", window, cx);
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
            model.edit(canvas, SettingValue::Text("Checker".into()), cx)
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
        // The surface-coloured label inside a checked tile, and the shade
        // button's focus ring, hover ring and swatch outline beside it.
        let tile = over(ink, 1.0, surface);
        assert!(contrast(surface, tile) >= 4.5, "{name}: checked label");
        for (pair, fraction) in [
            ("ring and outline", 1.0),
            ("hover ring", alpha::HOVER_BORDER),
        ] {
            let mark = over(theme.osd_background(BackgroundMode::Themed), fraction, tile);
            let ratio = contrast(mark, tile);
            assert!(
                ratio >= 3.0,
                "{name}: shade button {pair} on the checked tile is {ratio:.2}:1"
            );
        }
        // The shade menu: its edge on the window, and its rows' text, values
        // and focus ring on each fill a row takes.
        let edge = contrast(over(ink, alpha::HOVER_BORDER, surface), surface);
        assert!(edge >= 3.0, "{name}: shade menu edge is {edge:.2}:1");
        for (fill, base) in [
            ("menu", surface),
            ("checked shade", fill(ColorToken::ListCurrentBackground)),
            ("hovered shade", fill(ColorToken::ListHoverBackground)),
            ("pressed shade", fill(ColorToken::ListPressedBackground)),
        ] {
            for (pair, fraction, minimum) in [
                ("name and refusal", 1.0, 4.5),
                ("value", alpha::MUTED_TEXT, 4.5),
                ("focus ring", 1.0, 3.0),
                ("swatch outline", alpha::HOVER_BORDER, 3.0),
            ] {
                let ratio = contrast(over(ink, fraction, base), base);
                assert!(
                    ratio >= minimum,
                    "{name}: {pair} on the {fill} is {ratio:.2}:1, needs {minimum}:1"
                );
            }
        }
        let bar = fill(ColorToken::ListCurrentIndicator);
        let ratio = contrast(bar, fill(ColorToken::ListCurrentBackground));
        assert!(ratio >= 3.0, "{name}: checked shade bar is {ratio:.2}:1");
    }
}

#[test]
fn searching_a_shade_highlights_the_canvas_that_offers_it() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    let highlighted = |window: &TestAppWindow<SettingsWindow>| {
        window.read(|view, _| view.highlighted().map(|row| row.path))
    };
    // Labels, key paths, colour words and preset names find the shade and
    // highlight the Canvas row, the only row that shows it.
    for (query, shade) in [
        ("BlackColor", BLACK),
        ("background.whitecolor", WHITE),
        ("black canvas colour", BLACK),
        ("white color", WHITE),
        ("charcoal", BLACK),
        ("night blue", BLACK),
        ("paper", WHITE),
        ("cool white", WHITE),
        ("#F4F1EA", WHITE),
    ] {
        search(&mut window, query);
        assert_eq!(found(&window), Some(shade), "{query}");
        assert_eq!(highlighted(&window), Some(CANVAS), "{query}");
        window.read(|view, cx| {
            assert_eq!(view.page(), Section::Settings(Page::Appearance), "{query}");
            let rows: Vec<_> = view
                .visible(Page::Appearance)
                .iter()
                .map(|row| row.path)
                .collect();
            assert_eq!(rows, [CANVAS], "{query}");
            assert_eq!(view.status(cx), "1 match", "{query}");
        });
    }
    // Enter goes to the shade's button in that row.
    search(&mut window, "paper");
    window.simulate_keystroke("enter");
    assert!(editing(&mut window, WHITE));
    window.draw();
    // A term shared by the canvas and its shades shows the row once and
    // counts it once.
    search(&mut window, "canvas");
    assert_eq!(found(&window), Some(CANVAS));
    window.read(|view, cx| {
        let rows: Vec<_> = view
            .visible(Page::Appearance)
            .iter()
            .map(|row| row.path)
            .collect();
        assert_eq!(
            rows,
            [
                CANVAS,
                "Background.AutoIntensity",
                "Background.CustomBackground.Type",
            ]
        );
        let shortcuts = view.visible_shortcuts(cx).len();
        assert_eq!(view.status(cx), format!("{} matches", 3 + shortcuts));
    });
}

fn set_canvas(color: Background) -> lt_command::Invocation {
    CommandId::SetBackground
        .spec()
        .invocation(Some(Argument::Background(color)))
        .unwrap()
}

const BLACK: &str = "Background.BlackColor";
const WHITE: &str = "Background.WhiteColor";
const CANVAS: &str = "Background.BackgroundType";

/// The colour setting whose shade menu is open, if any.
fn shade_open(window: &TestAppWindow<SettingsWindow>) -> Option<&'static str> {
    window.read(|view, _| view.shade.map(|shade| shade.path))
}

/// Focuses the button of the shade at `path` and opens its menu with Down,
/// shown with every other setting of its page.
fn open_shades(window: &mut TestAppWindow<SettingsWindow>, path: &str) {
    window.update(|view, window, cx| {
        view.clear_search(window, cx);
        view.controls[index(setting(path))].focus(window, cx);
    });
    window.draw();
    window.simulate_keystroke("down");
    window.draw();
    assert_eq!(shade_open(window), Some(setting(path).path));
}

/// Types `text` into the `#RRGGBB` field of the shade at `path`, opening its
/// menu first if it is closed.
fn type_colour(window: &mut TestAppWindow<SettingsWindow>, path: &str, text: &str) {
    if shade_open(window) != Some(setting(path).path) {
        open_shades(window, path);
    }
    window.update(|view, window, cx| {
        let field = view.hex[index(setting(path))].clone().unwrap();
        field.update(cx, |field, cx| {
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
    });
    window.draw();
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

fn focused_on(
    window: &mut TestAppWindow<SettingsWindow>,
    handle: impl Fn(&SettingsWindow, &gpui_kit::App) -> gpui_kit::FocusHandle,
) -> bool {
    window.update(|view, window, cx| handle(view, cx).is_focused(window))
}

fn hex_focus(
    path: &'static str,
) -> impl Fn(&SettingsWindow, &gpui_kit::App) -> gpui_kit::FocusHandle {
    move |view, cx| {
        view.hex[index(setting(path))]
            .as_ref()
            .unwrap()
            .read(cx)
            .focus_handle(cx)
    }
}

fn canvas_value(window: &TestAppWindow<SettingsWindow>) -> SettingValue {
    window.read(|view, cx| setting(CANVAS).value(view.model.read(cx).settings()))
}

#[test]
fn canvas_black_and_white_use_the_configured_colours() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut app = TestApp::new();
    let (mut reader, mut window) = open(&mut app, NativeSettings::default(), Some(&path));
    window.update(|_, window, _| window.activate_window());
    let canvas =
        |reader: &TestAppWindow<ReaderView>| reader.read(|view, _| view.appearance.canvas());
    let mode =
        |reader: &TestAppWindow<ReaderView>| reader.read(|view, _| view.appearance.background);
    // By default they paint NeeView's black and white.
    reader.update(|view, _, cx| {
        for (color, painted) in [
            (Background::Black, [0, 0, 0, 255]),
            (Background::White, [255; 4]),
        ] {
            assert!(view.dispatch_background(set_canvas(color), cx));
            assert_eq!(view.appearance.canvas(), painted);
        }
        assert!(view.dispatch_background(set_canvas(Background::Themed), cx));
    });
    assert_eq!(field(&window, WHITE), "#FFFFFF");

    // The search goes to the White shade's button, beside its choice.
    search(&mut window, "white canvas colour");
    window.simulate_keystroke("enter");
    assert!(editing(&mut window, WHITE));
    assert_eq!(shade_open(&window), None);
    // Down opens its menu with the keyboard on the named shades, and a
    // shade applies at once, selecting White as it goes.
    window.simulate_keystroke("down");
    window.draw();
    assert_eq!(shade_open(&window), Some(WHITE));
    assert!(focused_on(&mut window, |view, _| view.presets.clone()));
    window.simulate_keystroke("right");
    assert_eq!(mode(&reader), BackgroundMode::White);
    assert_eq!(canvas(&reader), [0xF4, 0xF1, 0xEA, 255]);
    assert_eq!(field(&window, WHITE), "#F4F1EA");
    // Enter keeps it and gives the keyboard back to the button.
    window.simulate_keystroke("enter");
    window.draw();
    assert_eq!(shade_open(&window), None);
    assert!(editing(&mut window, WHITE));
    // The toolbar's surface is laid over the configured canvas.
    reader.read(|view, _| {
        let theme = &view.appearance.theme;
        assert_eq!(
            view.appearance.surface(),
            crate::reader::theme::paint(theme.osd_over([0xF4, 0xF1, 0xEA, 255]))
        );
    });

    // Any colour can be typed, with or without `#`, and applies on Enter,
    // which selects Black and closes the menu.
    type_colour(&mut window, BLACK, "1c1814");
    window.simulate_keystroke("enter");
    window.draw();
    assert_eq!(mode(&reader), BackgroundMode::Black);
    assert_eq!(canvas(&reader), [0x1C, 0x18, 0x14, 255]);
    assert_eq!(field(&window, BLACK), "#1C1814");
    assert_eq!(shade_open(&window), None);
    assert!(editing(&mut window, BLACK));
    // A value that is not a colour is refused, changes nothing and keeps
    // the menu open with the reason beside the field.
    type_colour(&mut window, BLACK, "#12");
    window.simulate_keystroke("enter");
    window.draw();
    window.read(|view, _| {
        let error = view.error.as_deref().unwrap();
        assert!(
            error.contains("Black canvas colour") && error.contains("#RRGGBB"),
            "{error}"
        );
        let (refused, issue) = view.refused.as_ref().unwrap();
        assert_eq!(refused.path, BLACK);
        assert!(error.ends_with(issue.as_str()));
    });
    assert_eq!(shade_open(&window), Some(BLACK));
    assert_eq!(canvas(&reader), [0x1C, 0x18, 0x14, 255]);
    // Typing the saved colour again clears the refusal and shows the field
    // as the file spells it.
    type_colour(&mut window, BLACK, "#1c1814");
    window.simulate_keystroke("enter");
    window.draw();
    window.read(|view, _| assert_eq!((&view.error, &view.refused), (&None, &None)));
    assert_eq!(field(&window, BLACK), "#1C1814");
    assert_eq!(shade_open(&window), None);
    // Leaving the field for Reset applies what it holds; the menu stays.
    type_colour(&mut window, BLACK, "#101820");
    window.simulate_keystroke("tab");
    window.draw();
    app.run_until_parked();
    assert_eq!(canvas(&reader), [0x10, 0x18, 0x20, 255]);
    window.read(|view, _| assert_eq!(view.error, None));
    assert!(focused_on(&mut window, |view, _| view.resets
        [index(setting(BLACK))]
    .clone()));
    assert_eq!(shade_open(&window), Some(BLACK));
    // Escape closes the menu, not the window.
    window.simulate_keystroke("escape");
    window.draw();
    assert_eq!(shade_open(&window), None);
    assert!(editing(&mut window, BLACK));
    assert!(app.windows().contains(&window.handle().into()));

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

    // Reset, the menu's last part, returns to black and the file drops the key.
    open_shades(&mut window, BLACK);
    window.simulate_keystrokes("tab tab");
    assert!(focused_on(&mut window, |view, _| view.resets
        [index(setting(BLACK))]
    .clone()));
    activate_focused(&mut window);
    assert_eq!(canvas(&reader), [0, 0, 0, 255]);
    assert_eq!(field(&window, BLACK), "#000000");
    assert_eq!(shade_open(&window), None);
    assert!(editing(&mut window, BLACK));
    app.run_until_parked();
    let document: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert!(
        !document["Background"]
            .as_table()
            .unwrap()
            .contains_key("BlackColor")
    );
    // At the default the menu has no Reset, so Tab goes round two parts.
    open_shades(&mut window, BLACK);
    window.simulate_keystrokes("tab tab");
    assert!(focused_on(&mut window, |view, _| view.presets.clone()));
    window.simulate_keystroke("shift-tab");
    assert!(focused_on(&mut window, hex_focus(BLACK)));
}

fn reader_with(app: &mut TestApp, options: ReaderOptions) -> TestAppWindow<ReaderView> {
    reader(app, options)
}

fn trigger(text: &str) -> lt_input::Trigger {
    text.parse().unwrap()
}

/// The triggers a slot answers to in the settings model.
fn bound(window: &TestAppWindow<SettingsWindow>, slot: lt_input::Slot) -> Vec<String> {
    window.read(|view, cx| {
        view.model
            .read(cx)
            .shortcuts()
            .shortcut(slot)
            .triggers
            .iter()
            .map(ToString::to_string)
            .collect()
    })
}

fn shown_rows(window: &TestAppWindow<SettingsWindow>) -> Vec<lt_input::Slot> {
    window.read(|view, cx| {
        view.visible_shortcuts(cx)
            .iter()
            .map(|row| row.slot)
            .collect()
    })
}

/// Searches for `query` and starts recording on the best match from the
/// keyboard: Enter goes to its Add button, which Enter activates.
fn record_found(window: &mut TestAppWindow<SettingsWindow>, query: &str) {
    window.update(|view, window, cx| view.select_page(Section::Shortcuts, window, cx));
    search(window, query);
    window.simulate_keystroke("enter");
    activate_focused(window);
    window.update(|view, window, _| assert!(view.shortcuts.pad.is_focused(window)));
}

fn angle(reader: &TestAppWindow<ReaderView>) -> f64 {
    reader.read(|view, _| view.transforms.manual.angle())
}

fn written_keymap(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn shortcut_editor_rebinds_a_command_and_reports_conflicts() {
    use lt_input::{Overrides, ShortcutEditor, editor::first_slot};
    let directory = tempfile::tempdir().unwrap();
    let keymap = directory.path().join("keymap.toml");
    let mut app = TestApp::new();
    let (mut reader, mut window) = open(&mut app, NativeSettings::default(), None);
    let model = app.read(|cx| SettingsModel::global(cx).unwrap());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&Overrides::new(lt_command::Preset::default()));
            model.use_keymap(editor.unwrap(), Some(keymap.clone()), cx);
        });
    });
    let rotate = first_slot(CommandId::RotateRight);
    let refit = first_slot(CommandId::RefitView);
    let next = first_slot(CommandId::NextPage);

    // Shortcuts, before the last page, lists every command's slots with
    // their shortcuts.
    window.simulate_keystrokes("tab end up");
    window.draw();
    window.read(|view, cx| {
        assert_eq!(view.page(), Section::Shortcuts);
        let rows = view.visible_shortcuts(cx);
        let every = view.model.read(cx).shortcuts().shortcuts();
        assert_eq!(rows, every);
        assert!(rows.len() > CommandId::all().len());
        assert!(rows.iter().all(|row| !row.modified));
    });
    assert_eq!(bound(&window, refit), ["r"]);
    assert_eq!(bound(&window, rotate), ["]"]);

    // Typing in the search stays in the settings window: the reader does
    // not rotate, and an unbound key finds nothing.
    search(&mut window, "Shift+Q");
    assert!(shown_rows(&window).is_empty());
    assert_eq!(angle(&reader), 0.0);

    // Record Shift+Q for Rotate right. Nothing holds it, so it binds, the
    // file holds only that change and the reader runs it at once.
    record_found(&mut window, "rotate right");
    window.simulate_keystroke("shift-q");
    window.read(|view, _| {
        assert_eq!(view.shortcuts.recording(), None);
        assert_eq!(
            view.shortcut_notice(),
            Some("Shift+q now runs Rotate right.")
        );
    });
    assert_eq!(bound(&window, rotate), ["]", "Shift+q"]);
    app.run_until_parked();
    let text = written_keymap(&keymap);
    assert!(text.contains("\"view.rotate.right\""), "{text}");
    assert!(!text.contains("view.refit"), "{text}");
    reader.simulate_keystroke("shift-q");
    let turned = angle(&reader);
    assert_ne!(turned, 0.0);

    // "What does Shift+Q do?" The key finds the command, from any page.
    window.simulate_keystroke("secondary-f");
    window.update(|view, window, cx| {
        view.select_page(Section::Settings(Page::View), window, cx);
    });
    search(&mut window, "Shift+Q");
    assert_eq!(shown_rows(&window), [rotate]);
    window.read(|view, _| assert_eq!(view.page(), Section::Shortcuts));
    search(&mut window, "view.rotate.right");
    assert_eq!(shown_rows(&window), [rotate]);

    // R belongs to Reapply stretch mode. Recording it reports the command
    // and waits; Escape leaves both as they were.
    record_found(&mut window, "rotate right");
    window.simulate_keystroke("r");
    window.read(|view, _| {
        assert_eq!(view.conflict(), Some((trigger("R"), vec![refit])));
    });
    window.draw();
    window.update(|view, window, _| assert!(view.shortcuts.reassign.is_focused(window)));
    window.simulate_keystroke("escape");
    window.read(|view, _| {
        assert_eq!(view.conflict(), None);
        assert_eq!(view.shortcuts.recording(), None);
    });
    assert_eq!(bound(&window, refit), ["r"]);
    assert_eq!(bound(&window, rotate), ["]", "Shift+q"]);
    // The window stays open: Escape only cancelled.
    assert!(app.windows().contains(&window.handle().into()));

    // This time, take it explicitly.
    record_found(&mut window, "rotate right");
    window.simulate_keystroke("r");
    activate_focused(&mut window);
    window.read(|view, _| {
        assert_eq!(view.conflict(), None);
        assert_eq!(
            view.shortcut_notice(),
            Some("r now runs Rotate right and no longer runs Reapply stretch mode.")
        );
    });
    assert_eq!(bound(&window, rotate), ["]", "Shift+q", "r"]);
    assert_eq!(bound(&window, refit), Vec::<String>::new());
    reader.simulate_keystroke("r");
    assert_ne!(angle(&reader), turned);
    app.run_until_parked();
    let text = written_keymap(&keymap);
    assert!(text.contains("\"view.refit\" = []"), "{text}");
    assert!(!text.contains("page.next"), "{text}");

    // A click: LeftClick turns the page, so it is a conflict too; Cancel
    // keeps it there.
    record_found(&mut window, "rotate right");
    let at = point(px(10.0), px(10.0));
    window.update(|view, window, cx| {
        view.pad_pressed(
            &gpui_kit::MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            },
            window,
            cx,
        );
        view.pad_released(
            &gpui_kit::MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
            },
            window,
            cx,
        );
        assert_eq!(view.conflict(), None);
    });
    app.advance_clock(std::time::Duration::from_secs(1));
    app.run_until_parked();
    window.read(|view, _| {
        assert_eq!(view.conflict(), Some((trigger("LeftClick"), vec![next])));
    });
    window.update(|view, window, cx| view.resolve(false, window, cx));
    assert!(bound(&window, next).contains(&"LeftClick".to_owned()));
    assert!(!bound(&window, rotate).contains(&"LeftClick".to_owned()));

    // A double click and a wheel turn with a button held record as such.
    record_found(&mut window, "rotate right");
    window.update(|view, window, cx| {
        for click_count in [1, 2] {
            view.pad_pressed(
                &gpui_kit::MouseDownEvent {
                    button: MouseButton::Middle,
                    position: at,
                    modifiers: gpui_kit::Modifiers::default(),
                    click_count,
                    first_mouse: false,
                },
                window,
                cx,
            );
            view.pad_released(
                &gpui_kit::MouseUpEvent {
                    button: MouseButton::Middle,
                    position: at,
                    modifiers: gpui_kit::Modifiers::default(),
                    click_count,
                },
                window,
                cx,
            );
        }
    });
    assert!(bound(&window, rotate).contains(&"MiddleDoubleClick".to_owned()));
    record_found(&mut window, "rotate right");
    window.update(|view, window, cx| {
        view.pad_pressed(
            &gpui_kit::MouseDownEvent {
                button: MouseButton::Navigate(gpui_kit::NavigationDirection::Back),
                position: at,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            },
            window,
            cx,
        );
        view.pad_wheel(
            &gpui_kit::ScrollEvent {
                position: at,
                delta: gpui_kit::ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
                modifiers: gpui_kit::Modifiers {
                    shift: true,
                    ..gpui_kit::Modifiers::default()
                },
                touch_phase: gpui_kit::TouchPhase::Moved,
                source: gpui_kit::ScrollSource::Pointer,
            },
            window,
            cx,
        );
    });
    assert!(bound(&window, rotate).contains(&"Shift+XButton1+WheelDown".to_owned()));

    // Remove one binding with its chip.
    search(&mut window, "rotate right");
    window.update(|view, window, cx| {
        view.shortcuts.remove[&(rotate, trigger("Shift+Q"))].focus(window, cx);
    });
    activate_focused(&mut window);
    assert!(!bound(&window, rotate).contains(&"Shift+q".to_owned()));
    window.read(|view, _| {
        assert_eq!(
            view.shortcut_notice(),
            Some("Shift+q no longer runs Rotate right.")
        );
    });

    // Reset one command: Reapply stretch mode gets R back from the preset,
    // and the row says Rotate right, which the user gave R, still runs it.
    search(&mut window, "view.refit");
    window.update(|view, window, cx| {
        let position = view.shortcuts.position(refit);
        view.shortcuts.reset[position].focus(window, cx);
    });
    activate_focused(&mut window);
    assert_eq!(bound(&window, refit), ["r"]);
    window.read(|view, cx| {
        let row = view.model.read(cx).shortcuts().shortcut(refit);
        assert!(!row.modified);
        assert_eq!(row.shadowed, [(trigger("R"), rotate)]);
        assert!(
            view.shortcut_notice()
                .unwrap()
                .ends_with("r stays with Rotate right."),
            "{:?}",
            view.shortcut_notice()
        );
    });

    // Reset all leaves the file with the preset alone and R refits again.
    window.update(|view, window, cx| view.shortcuts.reset_all.focus(window, cx));
    activate_focused(&mut window);
    window.read(|view, cx| {
        assert!(view.model.read(cx).shortcuts().overrides().is_empty());
        assert_eq!(
            view.shortcut_notice(),
            Some("Every shortcut follows the preset again.")
        );
    });
    app.run_until_parked();
    let text = written_keymap(&keymap);
    assert!(!text.contains("Shortcuts"), "{text}");
    let before = angle(&reader);
    reader.simulate_keystroke("r");
    assert_eq!(angle(&reader), before);
    reader.read(|view, _| assert!(view.input().keymap().conflicts().is_empty()));
    window.read(|view, cx| {
        assert_eq!(view.model.read(cx).keymap_file(), Some(keymap.as_path()));
    });
}

#[test]
fn reset_all_on_shortcuts_page_preserves_hand_edited_drag_gesture_tap_and_grid_overrides() {
    use lt_command::Preset;
    use lt_input::{DragActionId, DragKey, Overrides, TapZone, TapZoneGrid, editor::first_slot};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let keymap = dir.path().join("keymap.toml");
    let rotate = first_slot(CommandId::RotateRight);
    let first = first_slot(CommandId::FirstPage);
    let middle: DragKey = "MiddleButton".parse().unwrap();
    let custom_grid = TapZoneGrid::new(0.35, 0.5, None, true).unwrap();

    let mut initial = Overrides::new(Preset::default());
    initial.set_drag(DragActionId::Scale, middle);
    initial.set_gestures(rotate, vec!["UC".parse().unwrap()]);
    initial.set_taps(first, vec![TapZone::Center]);
    initial.set_tap_grid(custom_grid);
    std::fs::write(&keymap, lt_input::keymap_file::encode(&initial).unwrap()).unwrap();

    let mut app = TestApp::new();
    let (reader, mut window) = open(&mut app, NativeSettings::default(), Some(&path));
    window.update(|view, window, cx| {
        let loaded = lt_input::ShortcutEditor::new(&initial).unwrap();
        view.model.update(cx, |model, cx| {
            model.use_keymap(loaded, Some(keymap.clone()), cx);
        });
        view.select_page(Section::Shortcuts, window, cx);
    });
    app.run_until_parked();
    window.draw();

    // Without `[Shortcuts]` overrides, `has_shortcut_changes` is false even
    // though `[DragActions]`, `[Gestures]`, `[TapZones]` and `[TapGrid]` exist.
    window.read(|view, cx| {
        let shortcuts = view.model.read(cx).shortcuts();
        assert!(shortcuts.has_changes());
        assert!(!shortcuts.has_shortcut_changes());
    });

    // Add a shortcut override, then Reset all on the Shortcuts page.
    search(&mut window, "view.rotate.right");
    window.update(|view, window, cx| view.record(rotate, window, cx));
    window.draw();
    window.simulate_keystroke("shift-q");
    window.draw();
    window.read(|view, cx| {
        assert!(view.model.read(cx).shortcuts().has_shortcut_changes());
    });

    window.update(|view, window, cx| view.shortcuts.reset_all.focus(window, cx));
    activate_focused(&mut window);
    app.run_until_parked();

    window.read(|view, cx| {
        let shortcuts = view.model.read(cx).shortcuts();
        assert!(!shortcuts.has_shortcut_changes());
        assert!(shortcuts.has_changes());
        assert_eq!(shortcuts.drag_action(DragActionId::Scale).key, middle);
        assert_eq!(shortcuts.gestures_for(rotate), ["UC".parse().unwrap()]);
        assert_eq!(shortcuts.taps_for(first), [TapZone::Center]);
        assert_eq!(shortcuts.tap_grid(), &custom_grid);
    });
    reader.read(|view, _| {
        assert_eq!(view.input().drag_keymap().key(DragActionId::Scale), middle);
        assert_eq!(view.input().tap_grid(), &custom_grid);
    });
    let saved = written_keymap(&keymap);
    assert!(!saved.contains("[Shortcuts]"), "{saved}");
    assert!(saved.contains("[DragActions]"), "{saved}");
    assert!(saved.contains("[Gestures]"), "{saved}");
    assert!(saved.contains("[TapZones]"), "{saved}");
    assert!(saved.contains("[TapGrid]"), "{saved}");
}

#[test]
fn shortcuts_page_names_its_controls_and_cancels_cleanly() {
    use lt_input::editor::first_slot;
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    let refit = first_slot(CommandId::RefitView);
    search(&mut window, "view.refit");
    window.read(|view, _| assert_eq!(view.page(), Section::Shortcuts));
    // Tab moves from the search to the page tab, then through the row.
    window.simulate_keystroke("tab");
    window.update(|view, window, _| assert!(view.tabs[Page::ALL.len()].is_focused(window)));
    window.simulate_keystroke("tab");
    window.update(|view, window, _| {
        assert!(view.shortcuts.remove[&(refit, trigger("R"))].is_focused(window));
    });
    window.simulate_keystroke("tab");
    window.update(|view, window, _| {
        let position = view.shortcuts.position(refit);
        assert!(view.shortcuts.add[position].is_focused(window));
    });

    window.update(|view, window, cx| {
        let palette = Palette::new(&view.theme);
        let row = view.model.read(cx).shortcuts().shortcut(refit);
        assert_eq!(
            node(view.shortcut_row(&row, true, palette, window, cx)),
            named(Role::Group, "Reapply stretch mode")
        );
        assert_eq!(
            node(view.tab(Section::Shortcuts, Page::ALL.len(), palette, window, cx)),
            Node {
                selected: Some(true),
                ..named(Role::Tab, "Shortcuts")
            }
        );
    });

    // The Cancel button and focus leaving the recorder both stop it.
    activate_focused(&mut window);
    window.draw();
    window.update(|view, window, cx| {
        assert_eq!(view.shortcuts.recording(), Some(refit));
        view.shortcuts.cancel.focus(window, cx);
    });
    activate_focused(&mut window);
    window.read(|view, _| {
        assert_eq!(view.shortcuts.recording(), None);
        assert_eq!(
            view.shortcut_notice(),
            Some("Nothing changed for Reapply stretch mode.")
        );
    });
    // A held key while recording does nothing; an unbindable one says so.
    window.update(|view, window, cx| view.record(refit, window, cx));
    window.simulate_event(gpui_kit::KeyDownEvent {
        keystroke: Keystroke::parse("x").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    window.read(|view, _| assert_eq!(view.shortcuts.recording(), Some(refit)));
    window.simulate_keystroke("capslock");
    window.read(|view, _| {
        assert_eq!(view.shortcuts.recording(), Some(refit));
        assert!(view.error.as_deref().unwrap().starts_with("That key"));
    });
    // Recording the key it already has says so and changes nothing.
    window.simulate_keystroke("r");
    window.read(|view, cx| {
        assert_eq!(
            view.shortcut_notice(),
            Some("r already runs Reapply stretch mode.")
        );
        assert!(view.model.read(cx).shortcuts().overrides().is_empty());
        // The earlier refusal is gone with it.
        assert_eq!(view.error, None);
    });

    // A click waiting for a second press is dropped once a key is
    // recorded instead: it never binds behind the user's back.
    let at = point(px(10.0), px(10.0));
    let up = |button| gpui_kit::MouseUpEvent {
        button,
        position: at,
        modifiers: gpui_kit::Modifiers::default(),
        click_count: 1,
    };
    let down = |button| gpui_kit::MouseDownEvent {
        button,
        position: at,
        modifiers: gpui_kit::Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    };
    window.update(|view, window, cx| {
        view.record(refit, window, cx);
        view.pad_pressed(&down(MouseButton::Left), window, cx);
        view.pad_released(&up(MouseButton::Left), window, cx);
    });
    window.draw();
    window.simulate_keystroke("ctrl-f12");
    app.advance_clock(std::time::Duration::from_secs(1));
    app.run_until_parked();
    window.read(|view, cx| {
        let row = view.model.read(cx).shortcuts().shortcut(refit);
        assert_eq!(row.triggers, [trigger("R"), trigger("Ctrl+F12")]);
        assert_eq!(view.conflict(), None);
    });
    // A button released outside the recorder is no longer held, and input
    // waits while a conflict is open.
    window.update(|view, window, cx| {
        view.record(refit, window, cx);
        view.pad_pressed(&down(MouseButton::Right), window, cx);
        view.pad_released_away(&up(MouseButton::Right), window, cx);
        let wheel = gpui_kit::ScrollEvent {
            position: at,
            delta: gpui_kit::ScrollDelta::Pixels(point(px(0.0), px(120.0))),
            modifiers: gpui_kit::Modifiers::default(),
            touch_phase: gpui_kit::TouchPhase::Moved,
            source: gpui_kit::ScrollSource::Pointer,
        };
        view.pad_wheel(&wheel, window, cx);
        let (held, _) = view.conflict().unwrap();
        assert_eq!(held, trigger("WheelUp"));
        view.pad_pressed(&down(MouseButton::Left), window, cx);
        view.pad_released(&up(MouseButton::Left), window, cx);
        view.pad_wheel(&wheel, window, cx);
        assert_eq!(view.conflict().unwrap().0, held);
        // Leaving the page ends the recording.
        view.select_page(Section::Settings(Page::View), window, cx);
        assert_eq!(view.shortcuts.recording(), None);
    });
    // Removing the key a search found hands the keyboard to the page tab.
    window.update(|view, window, cx| view.select_page(Section::Shortcuts, window, cx));
    search(&mut window, "Ctrl+F12");
    window.update(|view, window, cx| {
        view.shortcuts.remove[&(refit, trigger("Ctrl+F12"))].focus(window, cx);
    });
    activate_focused(&mut window);
    window.update(|view, window, cx| {
        assert!(view.visible_shortcuts(cx).is_empty());
        assert!(view.tabs[Section::Shortcuts.index()].is_focused(window));
    });

    // A command that needs a page number offers no Add button, and a key
    // recorded for it anyway is refused with the command named.
    let jump = first_slot(CommandId::JumpPage);
    search(&mut window, "page.jump");
    window.update(|view, window, cx| {
        let row = view.model.read(cx).shortcuts().shortcut(jump);
        assert!(!row.bindable);
        view.record(jump, window, cx);
    });
    window.draw();
    window.simulate_keystroke("j");
    window.read(|view, cx| {
        let error = view.error.as_deref().unwrap();
        assert!(error.starts_with("Jump to page:"), "{error}");
        assert_eq!(view.shortcut_notice(), None);
        assert_eq!(view.shortcuts.recording(), None);
        assert!(view.model.read(cx).shortcuts().overrides().is_empty());
    });
    // With no row that can take a shortcut, the keyboard stays on the tab.
    window.update(|view, window, _| {
        assert!(view.tabs[Section::Shortcuts.index()].is_focused(window));
    });
    window.simulate_keystroke("secondary-f");
    window.simulate_keystroke("enter");
    window.update(|view, window, _| {
        assert!(view.tabs[Section::Shortcuts.index()].is_focused(window));
    });
}

/// What the window system's input method asks of a field of the settings
/// window, as GPUI's platform input handler forwards it.
fn ime(
    app: &mut TestApp,
    window: &mut TestAppWindow<SettingsWindow>,
    field: impl FnOnce(&SettingsWindow) -> Entity<InputState>,
    call: impl FnOnce(&mut InputState, &mut gpui_kit::Window, &mut Context<InputState>),
) {
    window.update(|view, window, cx| {
        let field = field(view);
        field.update(cx, |field, cx| call(field, window, cx));
    });
    app.run_until_parked();
    window.draw();
}

fn search_field(view: &SettingsWindow) -> Entity<InputState> {
    view.search.clone()
}

fn marked(window: &mut TestAppWindow<SettingsWindow>) -> Option<std::ops::Range<usize>> {
    window.update(|view, window, cx| {
        let field = view.search.clone();
        field.update(cx, |field, cx| field.marked_text_range(window, cx))
    })
}

fn typed(window: &TestAppWindow<SettingsWindow>) -> String {
    window.read(|view, cx| view.search.read(cx).value().to_string())
}

#[test]
fn search_composition_commits_once_and_escape_cancels_without_clearing_or_closing() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    search(&mut window, "canvas");
    let windows = app.windows().len();
    let query = |window: &TestAppWindow<SettingsWindow>| window.read(|view, _| view.query.clone());
    let page = window.read(|view, _| view.page());
    assert_eq!(query(&window), "canvas");

    // The preedit is marked in the field, and the search stays what was
    // accepted. The keys the engine reads leave the window as it is.
    ime(&mut app, &mut window, search_field, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
    });
    assert_eq!(
        (typed(&window), marked(&mut window)),
        ("canvasにほ".into(), Some(6..8))
    );
    assert_eq!(query(&window), "canvas");
    for key in [
        "enter",
        "down",
        "tab",
        "secondary-f",
        "backspace",
        "delete",
        "left",
        "right",
        "home",
        "end",
        "secondary-a",
        "secondary-z",
    ] {
        window.simulate_keystroke(key);
        window.draw();
    }
    assert_eq!(
        (typed(&window), marked(&mut window)),
        ("canvasにほ".into(), Some(6..8))
    );
    assert_eq!(app.windows().len(), windows);
    assert_eq!(window.read(|view, _| view.page()), page);

    // Escape cancels the preedit and neither clears the search nor closes.
    window.simulate_keystroke("escape");
    window.draw();
    assert_eq!(
        (typed(&window), marked(&mut window)),
        ("canvas".into(), None)
    );
    assert_eq!(query(&window), "canvas");
    assert_eq!(app.windows().len(), windows);

    // The commit lands once and is what the window searches for.
    ime(&mut app, &mut window, search_field, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "にほん", None, window, cx);
    });
    ime(&mut app, &mut window, search_field, |field, window, cx| {
        field.replace_text_in_range(None, "日本", window, cx);
    });
    assert_eq!(
        (typed(&window), marked(&mut window)),
        ("canvas日本".into(), None)
    );
    assert_eq!(query(&window), "canvas日本");

    // With nothing marked Escape clears the search, as before.
    window.simulate_keystroke("escape");
    assert_eq!(
        (typed(&window), query(&window)),
        (String::new(), String::new())
    );
    assert_eq!(app.windows().len(), windows);
}

#[test]
fn a_colour_field_commits_the_accepted_text_when_focus_leaves_mid_composition() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    window.draw();
    let path = "Background.BlackColor";
    type_colour(&mut window, path, "1c1814");
    let hex = |view: &SettingsWindow| view.hex[index(setting(path))].clone().unwrap();
    ime(&mut app, &mut window, hex, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "か", None, window, cx);
    });
    assert_eq!(field(&window, path), "1c1814か");
    // Focus moves on, as Tab or a click would move it: the preedit is not
    // part of the colour, so it is not an error and not in the field.
    window.update(|view, window, cx| {
        view.search
            .update(cx, |search, cx| search.focus(window, cx))
    });
    app.run_until_parked();
    window.draw();
    window.read(|view, _| assert_eq!(view.error, None));
    assert_eq!(field(&window, path), "#1C1814");
    // The keyboard left the menu, so it closed behind it.
    assert_eq!(shade_open(&window), None);
}

#[test]
fn leaving_the_search_mid_composition_drops_the_preedit_and_a_colour_escape_cancels_it() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    search(&mut window, "canvas");
    ime(&mut app, &mut window, search_field, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "か", None, window, cx);
    });
    // The keyboard moves to a page tab: the preedit goes with the focus.
    window.update(|view, window, cx| {
        let tab = view.tabs[view.section.index()].clone();
        tab.focus(window, cx);
    });
    app.run_until_parked();
    window.draw();
    assert_eq!(
        (typed(&window), marked(&mut window)),
        ("canvas".into(), None)
    );

    // In a colour field Escape cancels the preedit, and Enter waits.
    let path = "Background.BlackColor";
    type_colour(&mut window, path, "1c1814");
    let hex = |view: &SettingsWindow| view.hex[index(setting(path))].clone().unwrap();
    for key in ["escape", "enter"] {
        ime(&mut app, &mut window, hex, |field, window, cx| {
            field.replace_and_mark_text_in_range(None, "か", None, window, cx);
        });
        window.simulate_keystroke(key);
        window.draw();
        window.read(|view, _| assert_eq!(view.error, None, "{key}"));
        // The engine's key neither closes the menu nor applies the colour.
        assert_eq!(shade_open(&window), Some(path), "{key}");
        assert_eq!(
            window.read(|view, cx| setting(path).value(view.model.read(cx).settings())),
            SettingValue::Text("#000000".into()),
            "{key}"
        );
        if key == "escape" {
            assert_eq!(field(&window, path), "1c1814");
        } else {
            assert_eq!(
                field(&window, path),
                "1c1814か",
                "Enter belongs to the engine"
            );
        }
    }
    // The commit lands once; with nothing marked Escape closes the menu,
    // drops the unapplied text and leaves the window open.
    ime(&mut app, &mut window, hex, |field, window, cx| {
        field.replace_text_in_range(None, "", window, cx);
    });
    assert_eq!(field(&window, path), "1c1814");
    window.simulate_keystroke("escape");
    window.draw();
    assert_eq!(shade_open(&window), None);
    assert_eq!(field(&window, path), "#000000");
    assert!(editing(&mut window, path));
    let handle = window.handle();
    assert!(app.windows().contains(&handle.into()));
}

/// The centre of a chip of the canvas choices, or of its shade button.
fn chip_point(
    window: &mut TestAppWindow<SettingsWindow>,
    chip: usize,
    button: bool,
) -> gpui_kit::Point<gpui_kit::Pixels> {
    window.draw();
    let bounds = window.read(|view, _| view.chips.bounds_for_item(chip).unwrap());
    let x = if button {
        // The button closes the tile: its chevron sits by the right edge.
        bounds.right() - px(14.0)
    } else {
        bounds.left() + px(20.0)
    };
    point(x, bounds.center().y)
}

/// The centre of a named shade in the open menu.
fn shade_point(
    window: &mut TestAppWindow<SettingsWindow>,
    row: usize,
) -> gpui_kit::Point<gpui_kit::Pixels> {
    window.draw();
    window.read(|view, _| view.shade_rows.bounds_for_item(row).unwrap().center())
}

fn click(window: &mut TestAppWindow<SettingsWindow>, at: gpui_kit::Point<gpui_kit::Pixels>) {
    window.simulate_mouse_move(at);
    window.simulate_click(at, MouseButton::Left);
    window.draw();
}

fn colour_of(window: &TestAppWindow<SettingsWindow>, path: &str) -> SettingValue {
    window.read(|view, cx| setting(path).value(view.model.read(cx).settings()))
}

#[test]
fn shade_menus_open_and_choose_by_pointer_for_every_reader() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let mut app = TestApp::new();
    let (first, mut window) = open(&mut app, NativeSettings::default(), Some(&path));
    let second = reader(&mut app, ReaderOptions::default());
    window.update(|_, window, _| window.activate_window());
    let painted = |reader: &TestAppWindow<ReaderView>| {
        reader.read(|view, _| (view.appearance.background, view.appearance.canvas()))
    };
    // The chips run Match theme, Black, White, Match page; Black and White
    // each end in a button showing their shade.
    let (black_chip, white_chip) = (1, 2);

    // A click on the shade button opens the menu without changing the
    // canvas; a click elsewhere closes it and does nothing more.
    let button = chip_point(&mut window, white_chip, true);
    click(&mut window, button);
    assert_eq!(shade_open(&window), Some(WHITE));
    assert_eq!(canvas_value(&window), SettingValue::Text("Themed".into()));
    let outside = chip_point(&mut window, black_chip, false);
    click(&mut window, outside);
    assert_eq!(shade_open(&window), None);
    assert_eq!(canvas_value(&window), SettingValue::Text("Themed".into()));
    assert!(
        editing(&mut window, WHITE),
        "the keyboard returns to the button"
    );
    // Pressing the button again lands on the backdrop and closes the menu.
    click(&mut window, button);
    assert_eq!(shade_open(&window), Some(WHITE));
    click(&mut window, button);
    assert_eq!(shade_open(&window), None);

    // A named shade, clicked while another canvas is selected, applies and
    // selects White in every reader, closes the menu and is saved.
    click(&mut window, button);
    let paper = shade_point(&mut window, 1);
    click(&mut window, paper);
    assert_eq!(shade_open(&window), None);
    assert_eq!(
        colour_of(&window, WHITE),
        SettingValue::Text("#F4F1EA".into())
    );
    for reader in [&first, &second] {
        assert_eq!(
            painted(reader),
            (BackgroundMode::White, [0xF4, 0xF1, 0xEA, 255])
        );
    }
    // While White is selected, another shade keeps it selected.
    click(&mut window, button);
    let grey = shade_point(&mut window, 2);
    click(&mut window, grey);
    for reader in [&first, &second] {
        assert_eq!(
            painted(reader),
            (BackgroundMode::White, [0xE6, 0xE6, 0xE6, 255])
        );
    }
    // The choice itself still selects without opening a menu, and Black
    // paints its own default.
    let black = chip_point(&mut window, black_chip, false);
    click(&mut window, black);
    assert_eq!(shade_open(&window), None);
    assert!(editing(&mut window, CANVAS));
    for reader in [&first, &second] {
        assert_eq!(painted(reader), (BackgroundMode::Black, [0, 0, 0, 255]));
    }
    // Picking a White shade from the Black canvas switches back to White.
    click(&mut window, button);
    let white = shade_point(&mut window, 0);
    click(&mut window, white);
    for reader in [&first, &second] {
        assert_eq!(painted(reader), (BackgroundMode::White, [255; 4]));
    }
    // Reset from the menu returns the shade to its default and closes it.
    click(&mut window, button);
    let grey = shade_point(&mut window, 2);
    click(&mut window, grey);
    click(&mut window, button);
    window.update(|view, window, cx| {
        view.resets[index(setting(WHITE))].focus(window, cx);
    });
    activate_focused(&mut window);
    assert_eq!(
        colour_of(&window, WHITE),
        SettingValue::Text("#FFFFFF".into())
    );
    assert_eq!(shade_open(&window), None);
    app.run_until_parked();
    assert_eq!(
        written(&path, "Background"),
        [r#"BackgroundType = "White""#]
    );
}

#[test]
fn shade_buttons_follow_the_canvas_choices_in_tab_order_and_name_their_state() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    // Tab runs Canvas, its Black, White and Custom shades, then Page colour strength.
    window.update(|view, window, cx| view.controls[index(setting(CANVAS))].focus(window, cx));
    window.draw();
    for path in [
        BLACK,
        WHITE,
        "Background.CustomBackground.Color",
        "Background.AutoIntensity",
    ] {
        window.simulate_keystroke("tab");
        assert!(editing(&mut window, path), "{path}");
    }
    window.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab");
    assert!(editing(&mut window, CANVAS));
    // The arrows move the choice from the group, not from a shade button,
    // where Enter and Up open the menu.
    window.simulate_keystroke("tab");
    for key in [
        "right",
        "left",
        "home",
        "end",
        "shift-down",
        "secondary-down",
    ] {
        window.simulate_keystroke(key);
        assert_eq!(
            canvas_value(&window),
            SettingValue::Text("Themed".into()),
            "{key}"
        );
        assert_eq!(shade_open(&window), None, "{key}");
    }
    activate_focused(&mut window);
    assert_eq!(shade_open(&window), Some(BLACK));
    // The named shades take the arrows, and the canvas choice ignores them.
    window.simulate_keystrokes("down down up");
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#141414".into())
    );
    assert_eq!(canvas_value(&window), SettingValue::Text("Black".into()));
    window.simulate_keystrokes("end");
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#1C1814".into())
    );
    window.simulate_keystrokes("home");
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#000000".into())
    );
    window.simulate_keystrokes("up");
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#1C1814".into())
    );
    window.simulate_keystroke("space");
    window.draw();
    assert_eq!(shade_open(&window), None);
    assert!(editing(&mut window, BLACK));
    window.simulate_keystroke("up");
    window.draw();
    assert_eq!(shade_open(&window), Some(BLACK));
    // A custom shade leaves no named shade checked; the arrows start over.
    // From the field, Tab applies it and goes round Reset to the shades.
    type_colour(&mut window, BLACK, "#123456");
    window.simulate_keystrokes("tab tab");
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#123456".into())
    );
    assert!(focused_on(&mut window, |view, _| view.presets.clone()));
    window.simulate_keystroke("down");
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#000000".into())
    );
    // Other keys are not the shades', and Tab from the menu's own surface,
    // where a click on its padding leaves the keyboard, enters the shades.
    window.simulate_keystroke("a");
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#000000".into())
    );
    window.update(|view, window, cx| view.menu.focus(window, cx));
    window.simulate_keystroke("tab");
    assert!(focused_on(&mut window, |view, _| view.presets.clone()));
    window.simulate_keystroke("escape");
    window.draw();

    // Escape drops what the field holds, unapplied.
    type_colour(&mut window, BLACK, "#654321");
    window.simulate_keystroke("escape");
    window.draw();
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#000000".into())
    );
    assert_eq!(field(&window, BLACK), "#000000");
    // Ctrl+F takes the keyboard to the search, and the menu closes behind it.
    open_shades(&mut window, BLACK);
    window.simulate_keystroke("secondary-f");
    window.draw();
    assert_eq!(shade_open(&window), None);

    // The button names the shade it shows and whether its menu is open,
    // and the menu names itself and its named shades.
    let black = setting(BLACK);
    let names = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, cx| {
            let palette = Palette::new(&view.theme);
            let button = node(view.shade_button(black, false, palette, window, cx));
            let menu = view
                .shade
                .map(|shade| node(view.shade_menu(shade, palette, window, cx)));
            (button, menu)
        })
    };
    let button = |expanded| Node {
        expanded: Some(expanded),
        ..named(Role::Button, "Black canvas colour")
    };
    assert_eq!(names(&mut window), (button(false), None));
    open_shades(&mut window, BLACK);
    assert_eq!(
        names(&mut window),
        (
            button(true),
            Some(named(Role::Dialog, "Black canvas colour"))
        )
    );
    let catalog::Control::Color(presets) = black.control else {
        unreachable!()
    };
    let palette = window.read(|view, _| Palette::new(&view.theme));
    assert_eq!(
        node(shade_row(&presets[1], true, false, palette)),
        Node {
            toggled: Some(Toggled::True),
            ..named(Role::RadioButton, "Charcoal")
        }
    );
}

fn toggle_slider(reader: &mut TestAppWindow<ReaderView>) {
    let toggle = CommandId::TogglePageSlider
        .spec()
        .invocation(Some(Argument::Toggle(lt_command::ToggleMode::Toggle)))
        .unwrap();
    reader.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
}

fn written(path: &Path, table: &str) -> Vec<String> {
    let document: Table = fs::read_to_string(path).unwrap().parse().unwrap();
    document[table]
        .as_table()
        .unwrap()
        .iter()
        .filter(|(key, _)| *key != "default_source")
        .map(|(key, value)| format!("{key} = {value}"))
        .collect()
}

/// Saves `colour` as the Black shade through its menu, which closes.
fn save_black(window: &mut TestAppWindow<SettingsWindow>, colour: &str) {
    type_colour(window, BLACK, colour);
    window.simulate_keystroke("enter");
    window.draw();
    assert_eq!(colour_of(window, BLACK), SettingValue::Text(colour.into()));
    assert_eq!(shade_open(window), None);
}

/// Whether the window shows no refusal, in the footer or in a menu.
fn unrefused(window: &TestAppWindow<SettingsWindow>) -> bool {
    window.read(|view, _| view.error.is_none() && view.refused.is_none())
}

#[test]
fn tab_from_a_shade_field_counts_reset_by_the_colour_it_applies() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    let in_menu = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, cx| view.menu.contains_focused(window, cx))
    };
    save_black(&mut window, "#1C1814");

    // Typing the default over a custom shade and leaving with Tab applies
    // it, and Reset, gone with it, is skipped: the keyboard stays inside.
    type_colour(&mut window, BLACK, "000000");
    window.simulate_keystroke("tab");
    window.draw();
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#000000".into())
    );
    assert!(focused_on(&mut window, |view, _| view.presets.clone()));
    assert!(in_menu(&mut window));
    window.simulate_keystroke("tab");
    assert!(focused_on(&mut window, hex_focus(BLACK)));
    assert_eq!(shade_open(&window), Some(BLACK));

    // Typing a custom shade over the default and leaving with Tab applies
    // it and lands on the Reset that it brings.
    type_colour(&mut window, BLACK, "#123456");
    window.simulate_keystroke("tab");
    window.draw();
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#123456".into())
    );
    assert!(focused_on(&mut window, |view, _| view.resets
        [index(setting(BLACK))]
    .clone()));
    assert!(in_menu(&mut window));
    // Ctrl+F still takes the keyboard to the search and closes the menu.
    window.simulate_keystroke("secondary-f");
    window.draw();
    assert_eq!(shade_open(&window), None);
    assert!(
        window.update(|view, window, cx| {
            view.search.read(cx).focus_handle(cx).is_focused(window)
        })
    );
}

/// The centre of the open shade menu's Reset, its last part.
fn reset_point(window: &mut TestAppWindow<SettingsWindow>) -> gpui_kit::Point<gpui_kit::Pixels> {
    window.draw();
    window.read(|view, _| {
        let last = view.shade_parts.children_count() - 1;
        view.shade_parts.bounds_for_item(last).unwrap().center()
    })
}

/// Presses, draws, then releases, as a slow click lets the window repaint
/// between the two.
fn press(window: &mut TestAppWindow<SettingsWindow>, at: gpui_kit::Point<gpui_kit::Pixels>) {
    window.simulate_mouse_move(at);
    window.simulate_mouse_down(at, MouseButton::Left);
    window.draw();
    window.simulate_mouse_up(at, MouseButton::Left);
    window.draw();
}

#[test]
fn reset_and_named_shades_take_a_slow_click_over_unapplied_field_text() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    let edits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    window.update(|view, _, cx| {
        let edits = edits.clone();
        cx.subscribe(&view.model, move |_, _, SettingEdited(setting), _| {
            edits.borrow_mut().push(setting.path);
        })
        .detach();
    });
    let black_edits = |edits: &std::cell::RefCell<Vec<&str>>| {
        edits.borrow().iter().filter(|path| **path == BLACK).count()
    };
    let catalog::Control::Color(presets) = setting(BLACK).control else {
        unreachable!()
    };

    // Text that is not a colour neither refuses nor moves Reset on the press.
    for typed in ["#12", "000000", "#123456"] {
        save_black(&mut window, "#1C1814");
        type_colour(&mut window, BLACK, typed);
        let reset = reset_point(&mut window);
        edits.borrow_mut().clear();
        press(&mut window, reset);
        assert_eq!(shade_open(&window), None, "{typed}");
        assert_eq!(
            colour_of(&window, BLACK),
            SettingValue::Text("#000000".into()),
            "{typed}"
        );
        assert_eq!(field(&window, BLACK), "#000000", "{typed}");
        assert!(unrefused(&window), "{typed}");
        assert!(editing(&mut window, BLACK), "{typed}");
        assert_eq!(black_edits(&edits), 1, "{typed}: only Reset applies");
    }
    // A named shade, likewise, applies alone.
    for typed in ["#12", "#123456"] {
        type_colour(&mut window, BLACK, typed);
        let row = shade_point(&mut window, 2);
        edits.borrow_mut().clear();
        press(&mut window, row);
        assert_eq!(shade_open(&window), None, "{typed}");
        assert_eq!(colour_of(&window, BLACK), text(presets[2].value), "{typed}");
        assert_eq!(field(&window, BLACK), presets[2].value, "{typed}");
        assert!(unrefused(&window), "{typed}");
        assert_eq!(black_edits(&edits), 1, "{typed}: only the shade applies");
        // Back to the default for the next round.
        save_black(&mut window, "#000000");
    }
}

/// The Black shade's menu is closed and left nothing behind: no refusal,
/// and the field and the setting both hold the default.
fn settled(window: &mut TestAppWindow<SettingsWindow>, case: &str) {
    assert_eq!(shade_open(window), None, "{case}");
    assert!(unrefused(window), "{case}");
    assert_eq!(field(window, BLACK), "#000000", "{case}");
    assert_eq!(
        colour_of(window, BLACK),
        SettingValue::Text("#000000".into()),
        "{case}"
    );
}

#[test]
fn closing_a_shade_menu_leaves_no_refusal_or_unapplied_text_behind() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    // A refusal shows beside the field while the menu is open.
    let refuse = |window: &mut TestAppWindow<SettingsWindow>| {
        type_colour(window, BLACK, "#12");
        window.simulate_keystroke("tab");
        window.draw();
        let refused = window.read(|view, _| view.refused.clone());
        assert_eq!(refused.map(|(setting, _)| setting.path), Some(BLACK));
        assert!(focused_on(window, |view, _| view.presets.clone()));
    };

    // Escape, from outside the field.
    refuse(&mut window);
    window.simulate_keystroke("escape");
    window.draw();
    settled(&mut window, "escape");
    // Enter on the named shades keeps the shade and drops the text.
    refuse(&mut window);
    window.simulate_keystroke("enter");
    window.draw();
    settled(&mut window, "enter");
    // A click outside, with the text still in the field.
    type_colour(&mut window, BLACK, "#12");
    let outside = chip_point(&mut window, 0, false);
    click(&mut window, outside);
    app.run_until_parked();
    settled(&mut window, "click outside");
    // Ctrl+F, with the text still in the field.
    type_colour(&mut window, BLACK, "#12");
    window.simulate_keystroke("secondary-f");
    window.draw();
    app.run_until_parked();
    settled(&mut window, "ctrl-f");
    // Ctrl+F, or any other move of the keyboard out of the menu, from the
    // named shades while the field's refusal shows.
    refuse(&mut window);
    window.simulate_keystroke("secondary-f");
    window.draw();
    settled(&mut window, "ctrl-f from the shades");
    refuse(&mut window);
    window.update(|view, window, cx| view.tabs[0].focus(window, cx));
    window.draw();
    settled(&mut window, "focus out");
    // A colour left in the field is applied as the menu closes, so the
    // field never holds what the canvas does not show.
    type_colour(&mut window, BLACK, "#123456");
    window.simulate_keystroke("secondary-f");
    window.draw();
    assert_eq!(shade_open(&window), None);
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#123456".into())
    );
    assert_eq!(field(&window, BLACK), "#123456");
    save_black(&mut window, "#000000");

    // Another page closes it, even before the menu was first drawn.
    refuse(&mut window);
    window.update(|view, window, cx| view.select_page(Section::Settings(Page::View), window, cx));
    window.draw();
    settled(&mut window, "page");
    window.update(|view, window, cx| {
        view.select_page(Section::Settings(Page::Appearance), window, cx);
        view.open_shade(setting(BLACK), window, cx);
        view.select_page(Section::Settings(Page::View), window, cx);
    });
    window.draw();
    settled(&mut window, "page before paint");
    // So does a search that hides its row, but not one that shows it.
    window.update(|view, window, cx| {
        view.select_page(Section::Settings(Page::Appearance), window, cx);
        view.open_shade(setting(BLACK), window, cx);
        view.set_query("canvas", window, cx);
    });
    assert_eq!(shade_open(&window), Some(BLACK));
    window.update(|view, window, cx| view.set_query("zoom", window, cx));
    window.draw();
    settled(&mut window, "search");
}

#[test]
fn a_shade_refusal_is_named_in_place_as_a_status() {
    assert_eq!(
        node(refusal("Use #RRGGBB".into())),
        named(Role::Status, "Use #RRGGBB")
    );
}

/// Runs the window's own handling of `keystroke` on the state as it
/// stands. GPUI draws a pending frame before it dispatches a key, so this
/// is how a test reaches focus that is ahead of the frame last drawn.
fn handle_key(
    view: &mut SettingsWindow,
    keystroke: &str,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) {
    let keystroke = Keystroke::parse_with_os(keystroke, cx.platform_info().os).unwrap();
    let event = KeyDownEvent {
        keystroke,
        is_held: false,
        prefer_character_input: false,
    };
    view.capture_key(&event, window, cx);
}

#[test]
fn a_shade_menu_closes_for_the_search_before_it_is_ever_drawn() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    // A search that hides the shade's row closes its menu at once, though
    // the menu was never drawn to tell it the keyboard left; a search that
    // shows the row leaves it open.
    window.update(|view, window, cx| {
        view.open_shade(setting(BLACK), window, cx);
        view.set_query("canvas", window, cx);
        assert_eq!(view.shade.map(|shade| shade.path), Some(BLACK));
        view.set_query("zoom", window, cx);
        assert_eq!(view.shade, None);
    });
    window.draw();
    settled(&mut window, "search");
    // Ctrl+F, likewise, closes it as it takes the keyboard to the search.
    window.update(|view, window, cx| {
        view.clear_search(window, cx);
        view.select_page(Section::Settings(Page::Appearance), window, cx);
        view.open_shade(setting(BLACK), window, cx);
        handle_key(view, "secondary-f", window, cx);
        assert_eq!(view.shade, None);
        assert!(view.search.read(cx).focus_handle(cx).is_focused(window));
    });
    window.draw();
    settled(&mut window, "ctrl-f");
    assert!(
        window.update(|view, window, cx| {
            view.search.read(cx).focus_handle(cx).is_focused(window)
        })
    );
}

#[test]
fn tab_keeps_to_a_shade_menu_before_it_or_its_reset_is_drawn() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    let reset = |view: &SettingsWindow| view.resets[index(setting(BLACK))].clone();
    // Tab straight after the menu opens goes round the menu's parts.
    window.update(|view, window, cx| {
        view.open_shade(setting(BLACK), window, cx);
        handle_key(view, "tab", window, cx);
        assert!(hex_focus(BLACK)(view, cx).is_focused(window));
        handle_key(view, "tab", window, cx);
        assert!(view.presets.is_focused(window));
        handle_key(view, "shift-tab", window, cx);
        assert!(hex_focus(BLACK)(view, cx).is_focused(window));
        assert_eq!(view.shade.map(|shade| shade.path), Some(BLACK));
    });
    window.draw();
    assert!(focused_on(&mut window, hex_focus(BLACK)));
    assert_eq!(shade_open(&window), Some(BLACK));
    // From a custom shade typed over the default, Tab applies it and lands
    // on the Reset it brings, and Tab again, before that Reset is drawn,
    // goes on round to the named shades.
    type_colour(&mut window, BLACK, "#123456");
    window.update(|view, window, cx| {
        handle_key(view, "tab", window, cx);
        assert!(reset(view).is_focused(window));
        handle_key(view, "tab", window, cx);
        assert!(view.presets.is_focused(window));
        handle_key(view, "shift-tab", window, cx);
        assert!(reset(view).is_focused(window));
        assert_eq!(view.shade.map(|shade| shade.path), Some(BLACK));
    });
    window.draw();
    assert_eq!(
        colour_of(&window, BLACK),
        SettingValue::Text("#123456".into())
    );
    assert!(focused_on(&mut window, |view, _| reset(view)));
    assert_eq!(shade_open(&window), Some(BLACK));
}

#[test]
fn another_window_taking_activation_closes_a_shade_menu_and_repaints_it_away() {
    let mut app = TestApp::new();
    let (mut reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    open_shades(&mut window, BLACK);
    type_colour(&mut window, BLACK, "#12");
    // The reader takes activation. The frame drawn as the settings window
    // loses it closes the menu, settling its field, and the next paints the
    // menu away.
    reader.update(|_, window, _| window.activate_window());
    settled(&mut window, "deactivated");
    painted_afresh(&mut window, "deactivated");
    // Back in the settings window, the keyboard is on the button that
    // opened the menu, which Down opens again.
    window.update(|_, window, _| window.activate_window());
    window.draw();
    assert!(editing(&mut window, BLACK));
    window.simulate_keystroke("down");
    window.draw();
    assert_eq!(shade_open(&window), Some(BLACK));
}

/// What the frame last drawn painted.
fn painted(window: &mut TestAppWindow<SettingsWindow>) -> String {
    window.update(|_, window, _| format!("{:?}", window.painted_quads()))
}

/// Asserts the frame on screen is what a draw of the window's state paints
/// now. The test platform delivers the frames a window asks for, as the
/// platform does, so a stale frame means the window never asked.
fn painted_afresh(window: &mut TestAppWindow<SettingsWindow>, case: &str) {
    let shown = painted(window);
    window.draw();
    assert!(
        painted(window) == shown,
        "{case}: the frame on screen is stale"
    );
}

#[test]
fn a_shade_menu_the_keyboard_leaves_is_painted_away() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, window, _| window.activate_window());
    // Two draws of the same state paint the same frame.
    painted_afresh(&mut window, "settled window");
    open_shades(&mut window, BLACK);
    painted_afresh(&mut window, "open menu");
    // The keyboard goes elsewhere without the window moving it. The frame
    // that tells the window so closes the menu after painting it, and the
    // window asks for the next frame, which paints it and its backdrop
    // away.
    window.update(|view, window, cx| view.tabs[0].focus(window, cx));
    assert_eq!(shade_open(&window), None);
    painted_afresh(&mut window, "keyboard left");
}

#[test]
fn the_page_slider_toggle_is_saved_and_every_reader_follows_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut app = TestApp::new();
    let (mut first, window) = open(&mut app, NativeSettings::default(), Some(&path));
    let mut second = reader(&mut app, ReaderOptions::default());
    let shown =
        |reader: &TestAppWindow<ReaderView>| reader.read(|view, _| view.page_slider.visible);
    assert!(shown(&first) && shown(&second));

    // `panel.page-slider.toggle` in one reader saves the setting, and the
    // other readers follow it.
    toggle_slider(&mut first);
    app.run_until_parked();
    assert!(!shown(&first) && !shown(&second));
    window.read(|view, cx| assert!(!view.model.read(cx).settings().slider.is_enabled));
    assert!(!file.load().unwrap().settings().slider.is_enabled);
    assert_eq!(written(&path, "Slider"), ["IsEnabled = false"]);

    // A reader opened afterwards starts as the setting says.
    let options = window.read(|view, cx| ReaderOptions {
        slider: view.model.read(cx).settings().slider,
        ..ReaderOptions::default()
    });
    let third = reader(&mut app, options);
    assert!(!shown(&third));

    // Showing it again returns the key to its default, which the file omits.
    toggle_slider(&mut second);
    app.run_until_parked();
    assert!(shown(&first) && shown(&second) && shown(&third));
    assert!(file.load().unwrap().settings().slider.is_enabled);
    assert_eq!(written(&path, "Slider"), Vec::<String>::new());

    // A reader with the bar hidden takes it back to the page, not the bar.
    first.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    toggle_slider(&mut first);
    first.update(|view, window, _| assert!(view.focus.is_focused(window)));
}

#[test]
fn slider_edits_apply_live_to_every_reader_and_save_sparsely() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let file = SettingsFile::new(&path);
    let mut app = TestApp::new();
    let (reader, mut window) = open(&mut app, NativeSettings::default(), Some(&path));
    reader.read(|view, _| {
        assert_eq!(view.page_slider.config, SliderSettings::default());
        assert_eq!(view.page_slider.height(), 36.0);
    });

    // The settings window edits each key through its own control.
    search(&mut window, "slider thickness");
    window.simulate_keystrokes("enter right right");
    reader.read(|view, _| {
        assert_eq!(view.page_slider.config.thickness, 27.0);
        assert_eq!(view.page_slider.height(), 38.0);
    });
    search(&mut window, "slider direction");
    window.simulate_keystrokes("enter left");
    reader.read(|view, _| {
        assert_eq!(
            view.page_slider.config.direction,
            SliderDirection::RightToLeft
        );
    });
    search(&mut window, "page number position");
    window.simulate_keystrokes("enter left");
    reader.read(|view, _| {
        assert_eq!(
            view.page_slider.config.index_layout,
            SliderIndexLayout::Left
        );
    });
    search(&mut window, "wheel over the slider");
    window.simulate_keystrokes("enter right");
    reader.read(|view, _| {
        assert_eq!(
            view.page_slider.config.mouse_wheel_action,
            SliderMouseWheelAction::CommandDependent
        );
    });
    search(&mut window, "move by spreads");
    window.simulate_keystroke("enter");
    activate_focused(&mut window);
    reader.read(|view, _| assert!(view.page_slider.config.is_sync_page_mode));
    search(&mut window, "link the slider to the filmstrip");
    window.simulate_keystroke("enter");
    activate_focused(&mut window);
    reader.read(|view, _| assert!(!view.page_slider.config.is_linked_film_strip));
    search(&mut window, "show the page slider");
    window.simulate_keystroke("enter");
    activate_focused(&mut window);
    reader.read(|view, _| assert!(!view.page_slider.visible));
    app.run_until_parked();

    let saved = file.load().unwrap().settings().slider;
    assert_eq!(
        saved,
        SliderSettings {
            is_enabled: false,
            thickness: 27.0,
            index_layout: SliderIndexLayout::Left,
            direction: SliderDirection::RightToLeft,
            is_sync_page_mode: true,
            mouse_wheel_action: SliderMouseWheelAction::CommandDependent,
            is_linked_film_strip: false,
            is_hide_page_slider: false,
            is_hide_page_slider_in_auto_hide_mode: true,
            opacity: 1.0,
        }
    );
    // Only what differs is written, under NeeView's spellings.
    assert_eq!(
        written(&path, "Slider"),
        [
            "IsEnabled = false",
            "IsSliderLinkedFilmStrip = false",
            "IsSyncPageMode = true",
            r#"MouseWheelAction = "CommandDependent""#,
            r#"SliderDirection = "RightToLeft""#,
            r#"SliderIndexLayout = "Left""#,
            "Thickness = 27.0",
        ]
    );

    // A key set back to its default leaves the file.
    search(&mut window, "show the page slider");
    window.simulate_keystroke("enter");
    activate_focused(&mut window);
    reader.read(|view, _| assert!(view.page_slider.visible));
    app.run_until_parked();
    assert!(!written(&path, "Slider").contains(&"IsEnabled = false".to_owned()));
}

// Switching the interface language keeps the settings the window holds. The
// language is process-wide: these rely on nextest running each test in its
// own process.

#[test]
fn language_choice_updates_the_open_settings_and_is_used_on_startup() {
    use lt_i18n::Language;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let mut app = TestApp::new();
    let (mut reader, mut window) = open(&mut app, NativeSettings::default(), Some(&path));
    search(&mut window, "System.Language");
    assert_eq!(found(&window), Some("System.Language"));
    window.simulate_keystroke("enter");
    assert!(editing(&mut window, "System.Language"));
    for _ in 0..3 {
        window.simulate_keystroke("right");
        window.draw();
    }
    assert_eq!(crate::i18n::ui_language(), Language::Japanese);
    assert_eq!(found(&window), Some("System.Language"));
    search(&mut window, "Center of rotation");
    assert_eq!(found(&window), Some("View.RotateCenter"));
    window.update(|view, window, cx| {
        let rotate = setting("View.RotateCenter");
        assert_eq!(
            node(view.row(rotate, Palette::new(&view.theme), window, cx)).name,
            "回転の中心"
        );
    });
    reader.update(|view, _, cx| assert_eq!(node(view.settings_button(cx)).name, "設定"));

    app.run_until_parked();
    let saved = SettingsFile::new(path).load().unwrap();
    assert_eq!(saved.settings().language, Language::Japanese);
    app.update(|cx| {
        assert!(crate::i18n::set_ui_language(Language::English, cx));
        SettingsModel::install(saved.settings().clone(), None, cx);
        assert_eq!(crate::i18n::ui_language(), Language::Japanese);
    });
}

#[test]
fn colour_edit_after_language_switch() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    window.update(|_, _, cx| {
        assert!(crate::i18n::set_ui_language(
            lt_i18n::Language::Japanese,
            cx
        ));
    });
    window.draw();
    type_colour(&mut window, "Background.BlackColor", "1c1814");
    window.simulate_keystroke("enter");
    window.draw();
    assert_eq!(field(&window, "Background.BlackColor"), "#1C1814");
}

#[test]
fn found_after_language_switch() {
    let mut app = TestApp::new();
    let (_reader, mut window) = open(&mut app, NativeSettings::default(), None);
    search(&mut window, "black canvas colour");
    assert_eq!(found(&window), Some("Background.BlackColor"));
    window.update(|_, _, cx| {
        assert!(crate::i18n::set_ui_language(
            lt_i18n::Language::Japanese,
            cx
        ));
    });
    window.draw();
    window.simulate_keystroke("enter");
    window.draw();
    assert!(editing(&mut window, "Background.BlackColor"));
}

// Shortcuts sub-tabs: drag actions, mouse gestures, tap zones and the grid.

fn mouse_down(
    button: MouseButton,
    modifiers: gpui_kit::Modifiers,
    x: f32,
    y: f32,
) -> gpui_kit::MouseDownEvent {
    gpui_kit::MouseDownEvent {
        button,
        position: point(px(x), px(y)),
        modifiers,
        click_count: 1,
        first_mouse: false,
    }
}

fn mouse_up(button: MouseButton, x: f32, y: f32) -> gpui_kit::MouseUpEvent {
    gpui_kit::MouseUpEvent {
        button,
        position: point(px(x), px(y)),
        modifiers: gpui_kit::Modifiers::default(),
        click_count: 1,
    }
}

fn mouse_move(button: MouseButton, x: f32, y: f32) -> gpui_kit::MouseMoveEvent {
    gpui_kit::MouseMoveEvent {
        position: point(px(x), px(y)),
        pressed_button: Some(button),
        modifiers: gpui_kit::Modifiers::default(),
    }
}

fn plain() -> gpui_kit::Modifiers {
    gpui_kit::Modifiers::default()
}

/// A reader and a settings window on the Shortcuts page, with `keymap.toml`
/// saved in a directory that lives as long as the returned guard.
fn shortcuts_window(
    app: &mut TestApp,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    TestAppWindow<ReaderView>,
    TestAppWindow<SettingsWindow>,
) {
    use lt_input::{Overrides, ShortcutEditor};
    let directory = tempfile::tempdir().unwrap();
    let keymap = directory.path().join("keymap.toml");
    let (reader, mut window) = open(app, NativeSettings::default(), None);
    let model = app.read(|cx| SettingsModel::global(cx).unwrap());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&Overrides::new(lt_command::Preset::default()));
            model.use_keymap(editor.unwrap(), Some(keymap.clone()), cx);
        });
    });
    window.update(|view, window, cx| view.select_page(Section::Shortcuts, window, cx));
    window.draw();
    (directory, keymap, reader, window)
}

/// Changes the editor behind the window as another part of the app would.
fn edit_shortcuts(
    app: &mut TestApp,
    change: impl FnOnce(&mut lt_input::ShortcutEditor) -> Result<bool, lt_input::EditError>,
) {
    let model = app.read(|cx| SettingsModel::global(cx).unwrap());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.edit_shortcuts(change, cx).unwrap();
        });
    });
    app.run_until_parked();
}

fn current(window: &TestAppWindow<SettingsWindow>) -> lt_input::ShortcutEditor {
    window.read(|view, cx| view.model.read(cx).shortcuts().clone())
}

fn show(window: &mut TestAppWindow<SettingsWindow>, tab: SubTab) {
    window.update(|view, window, cx| view.select_shortcut_tab(tab, window, cx));
    window.draw();
}

/// A command's title, as its rows show it.
fn title(window: &TestAppWindow<SettingsWindow>, slot: lt_input::Slot) -> String {
    current(window).gesture_binding(slot).title()
}

/// Asks the search for `query` in one go, as pasting it would, so that the
/// page does not follow the words typed on the way.
fn ask(window: &mut TestAppWindow<SettingsWindow>, query: &str) {
    window.update(|view, window, cx| view.set_query(query, window, cx));
    window.draw();
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

fn notice(window: &TestAppWindow<SettingsWindow>) -> Option<String> {
    window.read(|view, _| view.shortcut_notice().map(str::to_owned))
}

#[test]
fn shortcut_sub_tabs_switch_by_pointer_and_keyboard_and_drop_recordings() {
    use lt_input::{DragActionId, TapZone, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    window.read(|view, _| {
        assert_eq!(view.page(), Section::Shortcuts);
        assert_eq!(view.shortcut_tab(), SubTab::Keys);
    });
    window.update(|view, window, cx| {
        let palette = Palette::new(&view.theme);
        assert_eq!(
            node(view.shortcut_tabs(palette, window, cx)),
            named(Role::TabList, "Kinds of shortcut")
        );
    });
    assert_eq!(
        SubTab::ALL.map(SubTab::title),
        [
            "Keys & Clicks",
            "Drag Actions",
            "Mouse Gestures",
            "Tap Zones"
        ]
    );

    // Right on the page tab enters the kinds, which Left, Right, Home and
    // End move through; Up returns to the page tab.
    window.update(|view, window, cx| view.tabs[Section::Shortcuts.index()].focus(window, cx));
    window.simulate_keystroke("right");
    window.update(|view, window, _| assert!(view.shortcuts.sub_tabs[0].is_focused(window)));
    for (key, tab) in [
        ("right", SubTab::Drags),
        ("right", SubTab::Gestures),
        ("end", SubTab::Taps),
        ("right", SubTab::Keys),
        ("left", SubTab::Taps),
        ("home", SubTab::Keys),
    ] {
        window.simulate_keystroke(key);
        window.read(|view, _| assert_eq!(view.shortcut_tab(), tab, "{key}"));
        window.update(|view, window, _| {
            assert!(
                view.shortcuts.sub_tabs[tab.index()].is_focused(window),
                "{key}"
            );
        });
    }
    window.simulate_keystroke("up");
    window.update(|view, window, _| {
        assert!(view.tabs[Section::Shortcuts.index()].is_focused(window));
    });
    // Tab from a kind goes into the page, Shift+Tab to the page tab.
    window.update(|view, window, cx| view.shortcuts.sub_tabs[0].focus(window, cx));
    window.simulate_keystroke("shift-tab");
    window.update(|view, window, _| {
        assert!(view.tabs[Section::Shortcuts.index()].is_focused(window));
    });
    window.update(|view, window, cx| view.shortcuts.sub_tabs[0].focus(window, cx));
    window.simulate_keystroke("tab");
    window.update(|view, window, _| assert!(!view.sub_tab_focused(window)));

    // A click shows a kind and drops the notice of the one left.
    window.update(|view, window, cx| {
        view.shortcuts.notice = Some("old".into());
        view.select_shortcut_tab(SubTab::Drags, window, cx);
        assert_eq!(view.shortcut_notice(), None);
        assert_eq!(view.shortcut_tab(), SubTab::Drags);
    });

    // Every kind's recording ends when the kind or the page changes.
    let rotate = first_slot(CommandId::RotateRight);
    window.update(|view, window, cx| {
        view.select_shortcut_tab(SubTab::Keys, window, cx);
        view.record(rotate, window, cx);
        assert_eq!(view.shortcuts.recording(), Some(rotate));
        view.select_shortcut_tab(SubTab::Drags, window, cx);
        assert_eq!(view.shortcuts.recording(), None);
        view.record_drag(DragActionId::Scale, window, cx);
        assert_eq!(view.shortcuts.drags.recording(), Some(DragActionId::Scale));
        view.select_shortcut_tab(SubTab::Gestures, window, cx);
        assert_eq!(view.shortcuts.drags.recording(), None);
        view.record_gesture(rotate, window, cx);
        assert_eq!(view.shortcuts.gestures.recording(), Some(rotate));
        view.select_shortcut_tab(SubTab::Taps, window, cx);
        assert_eq!(view.shortcuts.gestures.recording(), None);
        view.record_tap(rotate, window, cx);
        assert_eq!(view.shortcuts.taps.recording(), Some(rotate));
        view.select_page(Section::Settings(Page::View), window, cx);
        assert_eq!(view.shortcuts.taps.recording(), None);
        view.select_page(Section::Shortcuts, window, cx);
        // The kind stays across pages.
        assert_eq!(view.shortcut_tab(), SubTab::Taps);
        view.record_tap(rotate, window, cx);
        view.record_gesture(rotate, window, cx);
        view.select_page(Section::Settings(Page::View), window, cx);
        assert_eq!(view.shortcuts.gestures.recording(), None);
        assert_eq!(view.shortcuts.taps.recording(), None);
    });
    let _ = TapZone::L1;
}

#[test]
fn the_shortcuts_tab_opens_towards_the_mirrored_settings_pane() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    window.update(|view, window, cx| {
        crate::i18n::set_ui_direction(Some(lt_i18n::UiDirection::RightToLeft), cx);
        view.tabs[Section::Shortcuts.index()].focus(window, cx);
    });
    window.draw();
    window.simulate_keystroke("left");
    window.update(|view, window, _| assert!(view.shortcuts.sub_tabs[0].is_focused(window)));
}

#[test]
fn drag_actions_record_resolve_clear_reset_and_reach_readers_and_the_file() {
    use lt_input::{DragActionId, DragKey, TapZone, TapZoneGrid, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, keymap, reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Drags);
    let shown = |window: &TestAppWindow<SettingsWindow>| -> Vec<DragActionId> {
        window.read(|view, cx| {
            view.visible_drags(cx)
                .iter()
                .map(|row| row.action)
                .collect()
        })
    };
    let key = |text: &str| -> DragKey { text.parse().unwrap() };
    assert_eq!(shown(&window), DragActionId::ALL);

    // The search answers by name, title, category and key spelling.
    search(&mut window, "scale");
    assert_eq!(
        shown(&window),
        [
            DragActionId::Scale,
            DragActionId::ScaleSlider,
            DragActionId::BaseScale,
            DragActionId::BaseScaleSlider,
            DragActionId::MoveScale,
            DragActionId::MarqueeZoom
        ]
    );
    window.read(|view, _| assert_eq!(view.shortcut_tab(), SubTab::Drags));
    search(&mut window, "Ctrl+LeftButton");
    assert_eq!(shown(&window), [DragActionId::ScaleSlider]);
    window.read(|view, cx| assert_eq!(view.status(cx), "1 match"));
    search(&mut window, "zoom to a region");
    assert_eq!(shown(&window), [DragActionId::MarqueeZoom]);
    ask(&mut window, "no such drag");
    assert!(shown(&window).is_empty());
    window.update(|view, window, cx| view.clear_search(window, cx));
    assert_eq!(shown(&window), DragActionId::ALL);
    window.update(|view, window, cx| {
        let palette = Palette::new(&view.theme);
        let row = view
            .model
            .read(cx)
            .shortcuts()
            .drag_action(DragActionId::Scale);
        assert_eq!(
            node(view.drag_row(&row, false, palette, window, cx)),
            named(Role::Group, "Zoom")
        );
    });

    // One button: a middle-button drag starts Zoom.
    let middle = key("MiddleButton");
    window.update(|view, window, cx| view.record_drag(DragActionId::Scale, window, cx));
    window.draw();
    window.update(|view, window, _| assert!(view.shortcuts.drags.pad.is_focused(window)));
    window.update(|view, window, cx| {
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Middle, plain(), 5.0, 5.0),
            window,
            cx,
        );
        // Nothing binds while a button is down.
        assert_eq!(view.shortcuts.drags.recording(), Some(DragActionId::Scale));
        view.drag_pad_released(&mouse_up(MouseButton::Middle, 5.0, 5.0), window, cx);
    });
    assert_eq!(
        notice(&window).as_deref(),
        Some("MiddleButton now starts Zoom.")
    );
    assert_eq!(
        current(&window).drag_action(DragActionId::Scale).key,
        middle
    );
    app.run_until_parked();
    reader.read(|view, _| {
        assert_eq!(view.input().drag_keymap().key(DragActionId::Scale), middle);
    });
    let saved = written_keymap(&keymap);
    assert!(
        saved.contains("[DragActions]") && saved.contains("MiddleButton"),
        "{saved}"
    );

    // Two buttons, pressed before the first is released, with modifiers: the
    // key commits when the last comes up.
    let chord = key("Ctrl+LeftButton+RightButton");
    let control = gpui_kit::Modifiers {
        control: true,
        ..plain()
    };
    window.update(|view, window, cx| {
        view.record_drag(DragActionId::BaseScale, window, cx);
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Left, control, 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Right, control, 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_released(&mouse_up(MouseButton::Left, 5.0, 5.0), window, cx);
        assert_eq!(
            view.shortcuts.drags.recording(),
            Some(DragActionId::BaseScale)
        );
        view.drag_pad_released(&mouse_up(MouseButton::Right, 5.0, 5.0), window, cx);
        assert_eq!(view.shortcuts.drags.recording(), None);
    });
    assert_eq!(
        current(&window).drag_action(DragActionId::BaseScale).key,
        chord
    );
    assert_eq!(
        notice(&window).as_deref(),
        Some("Ctrl+LeftButton+RightButton now starts Zoom the book's base scale.")
    );

    // Escape cancels and the window stays open. The row is searched up so
    // that the recorder is on screen.
    search(&mut window, "flip top");
    window.update(|view, window, cx| view.record_drag(DragActionId::FlipVertical, window, cx));
    window.draw();
    window.simulate_keystroke("escape");
    window.read(|view, _| assert_eq!(view.shortcuts.drags.recording(), None));
    assert_eq!(
        notice(&window).as_deref(),
        Some("Nothing changed for Flip top to bottom.")
    );
    assert!(app.windows().contains(&window.handle().into()));
    assert!(
        !current(&window)
            .drag_action(DragActionId::FlipVertical)
            .changed
    );

    // Shift+LeftButton belongs to Rotate. Cancel keeps it there, and Reassign
    // takes it, naming both actions.
    let shift = gpui_kit::Modifiers {
        shift: true,
        ..plain()
    };
    let record_shift_left = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, cx| {
            view.record_drag(DragActionId::MarqueeZoom, window, cx);
            view.drag_pad_pressed(&mouse_down(MouseButton::Left, shift, 5.0, 5.0), window, cx);
            view.drag_pad_released(&mouse_up(MouseButton::Left, 5.0, 5.0), window, cx);
        });
        window.draw();
    };
    search(&mut window, "zoom to a region");
    record_shift_left(&mut window);
    window.read(|view, _| {
        assert_eq!(
            view.drag_conflict(),
            Some((key("Shift+LeftButton"), vec![DragActionId::Angle]))
        );
    });
    window.update(|view, window, _| assert!(view.shortcuts.drags.reassign.is_focused(window)));
    // While a conflict waits, buttons on the pad do nothing.
    window.update(|view, window, cx| {
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Middle, plain(), 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_released(&mouse_up(MouseButton::Middle, 5.0, 5.0), window, cx);
        assert!(view.drag_conflict().is_some());
        view.resolve_drag(false, window, cx);
    });
    assert_eq!(
        current(&window).drag_action(DragActionId::Angle).key,
        key("Shift+LeftButton")
    );
    assert_eq!(
        current(&window).drag_action(DragActionId::MarqueeZoom).key,
        DragKey::NONE
    );
    assert_eq!(
        notice(&window).as_deref(),
        Some("Nothing changed for Zoom to a region.")
    );
    record_shift_left(&mut window);
    activate_focused(&mut window);
    assert_eq!(
        notice(&window).as_deref(),
        Some("Shift+LeftButton now starts Zoom to a region and no longer starts Rotate.")
    );
    let editor = current(&window);
    assert_eq!(editor.drag_action(DragActionId::Angle).key, DragKey::NONE);
    assert!(editor.drag_action(DragActionId::Angle).changed);
    assert_eq!(
        editor.drag_action(DragActionId::MarqueeZoom).key,
        key("Shift+LeftButton")
    );
    app.run_until_parked();
    reader.read(|view, _| {
        let keys = view.input().drag_keymap();
        assert_eq!(keys.key(DragActionId::Angle), DragKey::NONE);
        assert_eq!(keys.key(DragActionId::MarqueeZoom), key("Shift+LeftButton"));
    });

    // Clear and Reset, one row at a time, by keyboard.
    window.update(|view, window, cx| view.clear_search(window, cx));
    window.draw();
    window.update(|view, window, cx| {
        view.shortcuts.drags.clear[DragActionId::ALL
            .iter()
            .position(|action| *action == DragActionId::Scale)
            .unwrap()]
        .focus(window, cx);
    });
    activate_focused(&mut window);
    assert_eq!(notice(&window).as_deref(), Some("Zoom has no drag key."));
    assert_eq!(
        current(&window).drag_action(DragActionId::Scale).key,
        DragKey::NONE
    );
    window.update(|view, window, cx| view.reset_drag(DragActionId::Angle, window, cx));
    assert_eq!(
        notice(&window).as_deref(),
        Some("Rotate starts with Shift+LeftButton again.")
    );
    window.update(|view, window, cx| view.reset_drag(DragActionId::Scale, window, cx));
    assert_eq!(
        notice(&window).as_deref(),
        Some("Zoom starts with no drag key again.")
    );

    // Reset all drag actions leaves shortcuts, gestures, tap zones and the
    // grid alone, in readers and in the file.
    let rotate = first_slot(CommandId::RotateRight);
    let first = first_slot(CommandId::FirstPage);
    let grid = TapZoneGrid::new(0.35, 0.5, None, true).unwrap();
    edit_shortcuts(&mut app, |editor| {
        editor.bind(rotate, trigger("Shift+Q"), lt_input::Resolution::Refuse)?;
        editor.bind_gesture(rotate, "DU".parse().unwrap(), lt_input::Resolution::Refuse)?;
        editor.bind_tap(first, TapZone::Center, lt_input::Resolution::Refuse)?;
        Ok(editor.set_tap_grid(grid)?)
    });
    window.draw();
    assert!(current(&window).has_drag_changes());
    window.update(|view, window, cx| view.shortcuts.drags.reset_all.focus(window, cx));
    activate_focused(&mut window);
    app.run_until_parked();
    assert_eq!(
        notice(&window).as_deref(),
        Some("Every drag action has NeeView's key again.")
    );
    let editor = current(&window);
    assert!(!editor.has_drag_changes());
    assert!(editor.has_shortcut_changes());
    assert_eq!(editor.gestures_for(rotate), ["DU".parse().unwrap()]);
    assert_eq!(editor.taps_for(first), [TapZone::Center]);
    assert_eq!(editor.tap_grid(), &grid);
    reader.read(|view, _| {
        assert_eq!(
            view.input().drag_keymap().key(DragActionId::BaseScale),
            DragKey::NONE
        );
        assert_eq!(view.input().tap_grid(), &grid);
    });
    let saved = written_keymap(&keymap);
    assert!(!saved.contains("[DragActions]"), "{saved}");
    for section in ["[Shortcuts]", "[Gestures]", "[TapZones]", "[TapGrid]"] {
        assert!(saved.contains(section), "{section}: {saved}");
    }
    // With nothing changed, there is no Reset all to press.
    window.update(|view, window, cx| {
        let editor = view.model.read(cx).shortcuts();
        assert!(!editor.has_drag_changes());
        let _ = window;
    });
}

#[test]
fn mouse_gestures_are_typed_or_drawn_checked_resolved_removed_and_reset() {
    use lt_input::{Gesture, Stroke, TapZone, TapZoneGrid, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, keymap, reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Gestures);
    let rotate = first_slot(CommandId::RotateRight);
    let reload = first_slot(CommandId::ReloadBook);
    let first = first_slot(CommandId::FirstPage);
    let last = first_slot(CommandId::LastPage);
    let gesture = |text: &str| -> Gesture { text.parse().unwrap() };
    let shown = |window: &TestAppWindow<SettingsWindow>| -> Vec<lt_input::Slot> {
        window.read(|view, cx| {
            view.visible_gestures(cx)
                .iter()
                .map(|row| row.slot)
                .collect()
        })
    };
    let every = current(&window).shortcuts().len();
    assert_eq!(shown(&window).len(), every);

    // The search answers by command, ID, and by gesture letters.
    search(&mut window, "view.rotate.right");
    assert_eq!(shown(&window), [rotate]);
    search(&mut window, "UD");
    assert!(shown(&window).contains(&reload));
    assert!(!shown(&window).contains(&rotate));
    search(&mut window, "Gesture:UD");
    assert!(shown(&window).contains(&reload));
    ask(&mut window, "zzz-nothing");
    assert!(shown(&window).is_empty());
    search(&mut window, "view.rotate.right");

    // Typed strokes: Backspace takes one away, Enter confirms.
    window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
    window.draw();
    window.update(|view, window, _| assert!(view.shortcuts.gestures.pad.is_focused(window)));
    let strokes = |window: &TestAppWindow<SettingsWindow>| -> Vec<Stroke> {
        window.read(|view, _| view.shortcuts.gestures.strokes().unwrap().to_vec())
    };
    window.simulate_keystrokes("d u u");
    assert_eq!(strokes(&window), [Stroke::Down, Stroke::Up, Stroke::Up]);
    // UU cannot be drawn: the pad says so and stays open.
    window.simulate_keystroke("enter");
    window.read(|view, _| {
        let error = view.error.as_deref().unwrap();
        assert!(error.contains("repeat U"), "{error}");
        assert_eq!(view.shortcuts.gestures.recording(), Some(rotate));
    });
    window.simulate_keystroke("backspace");
    assert_eq!(strokes(&window), [Stroke::Down, Stroke::Up]);
    window.read(|view, _| assert_eq!(view.error, None));
    window.simulate_keystroke("enter");
    assert_eq!(
        notice(&window).as_deref(),
        Some("Gesture:DU now runs Rotate right.")
    );
    assert_eq!(current(&window).gestures_for(rotate), [gesture("DU")]);
    app.run_until_parked();
    reader.read(|view, _| {
        assert_eq!(
            view.input().keymap().gesture(&gesture("DU")).unwrap().slot,
            rotate
        );
    });
    assert!(written_keymap(&keymap).contains("[Gestures]"));

    // C alone, a stroke after C, and an empty gesture are refused with their
    // reasons.
    search(&mut window, "page.first");
    let preset_first = current(&window).gestures_for(first).to_vec();
    for (typed, reason) in [
        ("c", "cannot start with C"),
        ("u c d", "ends on C"),
        ("", "needs a stroke"),
    ] {
        window.update(|view, window, cx| view.record_gesture(first, window, cx));
        window.draw();
        if !typed.is_empty() {
            window.simulate_keystrokes(typed);
        }
        window.simulate_keystroke("enter");
        window.read(|view, _| {
            let error = view.error.as_deref().unwrap();
            assert!(error.contains(reason), "{typed}: {error}");
            assert_eq!(view.shortcuts.gestures.recording(), Some(first), "{typed}");
        });
        assert_eq!(current(&window).gestures_for(first), preset_first);
    }
    // Escape cancels.
    window.simulate_keystroke("escape");
    window.read(|view, _| {
        assert_eq!(view.shortcuts.gestures.recording(), None);
        assert_eq!(view.error, None);
    });
    assert!(app.windows().contains(&window.handle().into()));

    // Drawing with the pointer: down, then right.
    search(&mut window, "page.first");
    window.update(|view, window, cx| view.record_gesture(first, window, cx));
    window.draw();
    window.update(|view, window, cx| {
        view.gesture_pad_pressed(
            &mouse_down(MouseButton::Right, plain(), 100.0, 100.0),
            window,
            cx,
        );
        view.gesture_pad_moved(&mouse_move(MouseButton::Right, 100.0, 140.0), window, cx);
        view.gesture_pad_moved(&mouse_move(MouseButton::Right, 160.0, 140.0), window, cx);
        let live = view.shortcuts.gestures.strokes().unwrap();
        assert_eq!(live, [Stroke::Down, Stroke::Right]);
        view.gesture_pad_released(&mouse_up(MouseButton::Right, 160.0, 140.0), window, cx);
    });
    assert!(
        current(&window)
            .gestures_for(first)
            .contains(&gesture("DR"))
    );
    assert_eq!(
        notice(&window),
        Some(format!("Gesture:DR now runs {}.", title(&window, first)))
    );
    // A second button's click ends it with C.
    window.update(|view, window, cx| {
        view.record_gesture(last, window, cx);
        view.gesture_pad_pressed(
            &mouse_down(MouseButton::Right, plain(), 100.0, 100.0),
            window,
            cx,
        );
        view.gesture_pad_moved(&mouse_move(MouseButton::Right, 100.0, 140.0), window, cx);
        view.gesture_secondary_pressed(
            &mouse_down(MouseButton::Left, plain(), 100.0, 140.0),
            window,
            cx,
        );
        // The click ends the gesture, as it does in the reader.
        assert_eq!(view.shortcuts.gestures.recording(), None);
        view.gesture_pad_released(&mouse_up(MouseButton::Left, 100.0, 140.0), window, cx);
        view.gesture_pad_released(&mouse_up(MouseButton::Right, 100.0, 140.0), window, cx);
    });
    assert!(current(&window).gestures_for(last).contains(&gesture("DC")));
    // A press that draws nothing records nothing.
    window.update(|view, window, cx| {
        view.record_gesture(first, window, cx);
        view.gesture_pad_pressed(
            &mouse_down(MouseButton::Right, plain(), 10.0, 10.0),
            window,
            cx,
        );
        view.gesture_pad_released(&mouse_up(MouseButton::Right, 10.0, 10.0), window, cx);
        assert_eq!(view.shortcuts.gestures.recording(), Some(first));
        view.cancel_gesture_recording(window, cx);
    });

    // UD belongs to Reload. Cancel keeps it there; Reassign takes it.
    search(&mut window, "view.rotate.right");
    let type_ud = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
        window.draw();
        window.simulate_keystrokes("u d enter");
        window.draw();
    };
    type_ud(&mut window);
    window.read(|view, _| {
        assert_eq!(view.gesture_conflict(), Some((gesture("UD"), vec![reload])));
    });
    window.update(|view, window, _| assert!(view.shortcuts.gestures.reassign.is_focused(window)));
    window.simulate_keystroke("escape");
    assert_eq!(current(&window).gestures_for(rotate), [gesture("DU")]);
    assert!(!current(&window).gesture_binding(reload).modified);
    type_ud(&mut window);
    activate_focused(&mut window);
    assert_eq!(
        notice(&window),
        Some(format!(
            "Gesture:UD now runs {} and no longer runs {}.",
            title(&window, rotate),
            title(&window, reload)
        ))
    );
    let editor = current(&window);
    assert_eq!(editor.gestures_for(rotate), [gesture("DU"), gesture("UD")]);
    assert!(editor.gesture_binding(reload).gestures.is_empty());
    assert!(editor.gesture_binding(reload).modified);
    app.run_until_parked();
    reader.read(|view, _| {
        assert_eq!(
            view.input().keymap().gesture(&gesture("UD")).unwrap().slot,
            rotate
        );
    });

    // A chip removes its gesture, Reset returns a row to the preset.
    window.update(|view, window, cx| {
        view.shortcuts.gestures.remove[&(rotate, gesture("UD"))].focus(window, cx);
    });
    window.draw();
    activate_focused(&mut window);
    assert_eq!(
        notice(&window).as_deref(),
        Some("Gesture:UD no longer runs Rotate right.")
    );
    assert_eq!(current(&window).gestures_for(rotate), [gesture("DU")]);
    window.update(|view, window, cx| view.reset_gesture(reload, window, cx));
    assert_eq!(
        notice(&window),
        Some(format!(
            "{} has the preset's gestures again.",
            title(&window, reload)
        ))
    );
    assert!(!current(&window).gesture_binding(reload).modified);

    // Reset all gestures leaves the other sections alone.
    let grid = TapZoneGrid::new(0.35, 0.5, None, true).unwrap();
    edit_shortcuts(&mut app, |editor| {
        editor.bind(rotate, trigger("Shift+Q"), lt_input::Resolution::Refuse)?;
        editor.bind_drag(
            lt_input::DragActionId::Scale,
            "MiddleButton".parse().unwrap(),
            lt_input::Resolution::Refuse,
        )?;
        editor.bind_tap(first, TapZone::Center, lt_input::Resolution::Refuse)?;
        Ok(editor.set_tap_grid(grid)?)
    });
    window.draw();
    window.update(|view, window, cx| view.shortcuts.gestures.reset_all.focus(window, cx));
    activate_focused(&mut window);
    app.run_until_parked();
    assert_eq!(
        notice(&window).as_deref(),
        Some("Every mouse gesture follows the preset again.")
    );
    let editor = current(&window);
    assert!(!editor.has_gesture_changes());
    assert!(editor.has_shortcut_changes() && editor.has_drag_changes() && editor.has_tap_changes());
    assert_eq!(editor.tap_grid(), &grid);
    let saved = written_keymap(&keymap);
    assert!(!saved.contains("[Gestures]"), "{saved}");
    for section in ["[Shortcuts]", "[DragActions]", "[TapZones]", "[TapGrid]"] {
        assert!(saved.contains(section), "{section}: {saved}");
    }
    reader.read(|view, _| {
        assert!(view.input().keymap().gesture(&gesture("DU")).is_none());
    });
}

#[test]
fn tap_zone_grid_edits_apply_to_readers_save_and_preview_both_directions() {
    use lt_input::{TapRect, TapZone, TapZoneGrid};
    let mut app = TestApp::new();
    let (_directory, keymap, reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Taps);
    let grid = |window: &TestAppWindow<SettingsWindow>| *current(window).tap_grid();
    assert_eq!(grid(&window), TapZoneGrid::neeview());
    window.update(|view, window, cx| {
        let palette = Palette::new(&view.theme);
        assert_eq!(
            node(view.tap_grid_card(palette, window, cx)),
            named(Role::Group, "Tap-zone grid")
        );
    });
    // Nothing to reset yet: no Reset grid button to focus.
    let step = |window: &mut TestAppWindow<SettingsWindow>, edge: Edge, steps: i32| {
        window.update(|view, _, cx| view.step_tap_grid(edge, steps, cx));
        window.draw();
    };

    // The column split steps by 5%, from the keyboard and by the buttons.
    window.update(|view, window, cx| view.shortcuts.taps.grid.column.focus(window, cx));
    window.simulate_keystroke("right");
    assert!(close(grid(&window).column(), 0.55));
    assert_eq!(notice(&window).as_deref(), Some("Column split is now 55%."));
    window.simulate_keystroke("left");
    window.simulate_keystroke("left");
    assert!(close(grid(&window).column(), 0.45));
    window.simulate_keystroke("down");
    assert!(close(grid(&window).column(), 0.40));
    app.run_until_parked();
    reader.read(|view, _| {
        assert!(close(view.input().tap_grid().column(), 0.40));
        // 45% is now in the right-hand zones.
        assert_eq!(view.input().tap_grid().at(0.45, 0.9), TapZone::R2);
    });
    let saved = written_keymap(&keymap);
    assert!(saved.contains("[TapGrid]"), "{saved}");

    // The split stops short of the view's edges.
    for _ in 0..12 {
        step(&mut window, Edge::Column, -1);
    }
    assert!(close(grid(&window).column(), 0.05));
    assert!(notice(&window).unwrap().contains("cannot go further"));
    step(&mut window, Edge::Row, 1);
    assert!(close(grid(&window).row(), 0.55));
    for _ in 0..12 {
        step(&mut window, Edge::Row, 1);
    }
    assert!(close(grid(&window).row(), 0.95));

    // Reset grid returns NeeView's, and with it the button.
    window.draw();
    window.update(|view, window, cx| view.shortcuts.taps.grid.reset.focus(window, cx));
    activate_focused(&mut window);
    assert_eq!(grid(&window), TapZoneGrid::neeview());
    // The button left with the custom grid; the keyboard stays in the card.
    window.update(|view, window, _| assert!(view.shortcuts.taps.grid.column.is_focused(window)));
    assert!(!current(&window).has_changes());
    assert!(!written_keymap(&keymap).contains("[TapGrid]"));

    // Mirroring for right-to-left books, from the keyboard.
    window.update(|view, window, cx| view.shortcuts.taps.grid.mirror.focus(window, cx));
    activate_focused(&mut window);
    assert!(grid(&window).mirrors_rtl());
    assert_eq!(
        notice(&window).as_deref(),
        Some("Right-to-left books mirror the grid.")
    );
    app.run_until_parked();
    reader.read(|view, _| assert!(view.input().tap_grid().mirrors_rtl()));

    // The centre zone goes off and comes back as NeeView has it.
    window.update(|view, window, cx| view.shortcuts.taps.grid.center.focus(window, cx));
    activate_focused(&mut window);
    assert_eq!(grid(&window).center(), None);
    assert!(grid(&window).mirrors_rtl());
    app.run_until_parked();
    reader.read(|view, _| assert_eq!(view.input().tap_grid().center(), None));
    window.draw();
    window.update(|view, window, cx| view.shortcuts.taps.grid.center.focus(window, cx));
    activate_focused(&mut window);
    assert_eq!(grid(&window).center(), TapZoneGrid::neeview().center());

    // The centre's edges step too, and stop short of crossing.
    step(&mut window, Edge::Left, 1);
    assert!(close(grid(&window).center().unwrap().left, 0.35));
    step(&mut window, Edge::Right, -1);
    assert!(close(grid(&window).center().unwrap().right, 0.65));
    step(&mut window, Edge::Top, 1);
    assert!(close(grid(&window).center().unwrap().top, 0.05));
    step(&mut window, Edge::Bottom, 1);
    assert!(close(grid(&window).center().unwrap().bottom, 0.80));
    for _ in 0..5 {
        step(&mut window, Edge::Left, 1);
    }
    let rect = grid(&window).center().unwrap();
    assert!(close(rect.left, 0.60), "{rect:?}");
    window.read(|view, _| assert_eq!(view.error, None));
    step(&mut window, Edge::Left, 1);
    window.read(|view, _| {
        let error = view.error.as_deref().unwrap();
        assert!(error.starts_with("Center left:"), "{error}");
    });
    assert!(close(grid(&window).center().unwrap().left, 0.60));
    step(&mut window, Edge::Top, 1);
    window.read(|view, _| assert_eq!(view.error, None));
    window.read(|view, cx| {
        assert_eq!(
            view.model
                .read(cx)
                .shortcuts()
                .tap_grid()
                .center()
                .map(|r| r.top),
            Some(0.10)
        );
    });
    app.run_until_parked();
    reader.read(|view, _| assert_eq!(view.input().tap_grid(), &grid(&window)));

    // The preview shows a right-to-left book mirrored, only when the grid asks.
    let sample = TapZoneGrid::new(
        0.3,
        0.5,
        Some(TapRect {
            left: 0.2,
            top: 0.0,
            right: 0.6,
            bottom: 0.75,
        }),
        true,
    )
    .unwrap();
    let ltr = preview_zones(&sample, false);
    assert_eq!(ltr.quarters[0], (TapZone::L1, [0.0, 0.0, 0.3, 0.5]));
    assert_eq!(ltr.quarters[3], (TapZone::R2, [0.3, 0.5, 0.7, 0.5]));
    let center = ltr.center.unwrap();
    for (got, want) in center.into_iter().zip([0.2, 0.0, 0.4, 0.75]) {
        assert!(close(got, want), "{center:?}");
    }
    let rtl = preview_zones(&sample, true);
    assert!(close(rtl.quarters[0].1[2], 0.7));
    assert!(close(rtl.center.unwrap()[0], 0.4));
    assert!(close(rtl.center.unwrap()[2], 0.4));
    assert_eq!(
        preview_zones(&TapZoneGrid::new(0.3, 0.5, None, false).unwrap(), true),
        preview_zones(&TapZoneGrid::new(0.3, 0.5, None, false).unwrap(), false)
    );
    window.update(|view, window, cx| view.shortcuts.taps.grid.rtl.focus(window, cx));
    activate_focused(&mut window);
    window.read(|view, _| assert!(view.shortcuts.taps.rtl_preview));
    window.update(|view, window, cx| view.shortcuts.taps.grid.ltr.focus(window, cx));
    activate_focused(&mut window);
    window.read(|view, _| assert!(!view.shortcuts.taps.rtl_preview));
}

#[test]
fn tap_zone_bindings_add_resolve_remove_reset_and_follow_the_search() {
    use lt_input::{Resolution, TapZone, TapZoneGrid, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, keymap, reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Taps);
    let first = first_slot(CommandId::FirstPage);
    let next = first_slot(CommandId::NextPage);
    let rotate = first_slot(CommandId::RotateRight);
    let shown = |window: &TestAppWindow<SettingsWindow>| -> Vec<lt_input::Slot> {
        window.read(|view, cx| view.visible_taps(cx).iter().map(|row| row.slot).collect())
    };
    assert_eq!(shown(&window).len(), current(&window).shortcuts().len());

    // The search answers by command and zone, with the grid still on show.
    search(&mut window, "page.first");
    assert_eq!(shown(&window), [first]);
    search(&mut window, "TouchL1");
    assert_eq!(shown(&window), [next]);
    ask(&mut window, "zzz-nothing");
    assert!(shown(&window).is_empty());
    window.draw();
    window.update(|view, window, cx| {
        let palette = Palette::new(&view.theme);
        assert_eq!(
            node(view.tap_grid_card(palette, window, cx)),
            named(Role::Group, "Tap-zone grid")
        );
    });
    search(&mut window, "page.first");

    // Zones are chosen with buttons: L1 is Next page's, so the choice waits.
    let add = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, cx| {
            view.shortcuts.taps.add[view.shortcuts.position(first)].focus(window, cx)
        });
        activate_focused(window);
        window.draw();
    };
    add(&mut window);
    window.read(|view, _| assert_eq!(view.shortcuts.taps.recording(), Some(first)));
    window.update(|view, window, _| assert!(view.shortcuts.taps.zones[0].is_focused(window)));
    activate_focused(&mut window);
    window.read(|view, _| {
        assert_eq!(view.tap_conflict(), Some((TapZone::L1, vec![next])));
    });
    window.update(|view, window, _| assert!(view.shortcuts.taps.reassign.is_focused(window)));
    window.update(|view, window, cx| view.resolve_tap(false, window, cx));
    assert!(current(&window).taps_for(first).is_empty());
    assert_eq!(
        notice(&window),
        Some(format!("Nothing changed for {}.", title(&window, first)))
    );
    add(&mut window);
    window.update(|view, window, cx| view.shortcuts.taps.zones[0].focus(window, cx));
    activate_focused(&mut window);
    activate_focused(&mut window);
    assert_eq!(
        notice(&window),
        Some(format!(
            "TouchL1 now runs {} and no longer runs {}.",
            title(&window, first),
            title(&window, next)
        ))
    );
    assert_eq!(current(&window).taps_for(first), [TapZone::L1]);
    assert_eq!(current(&window).taps_for(next), [TapZone::L2]);
    app.run_until_parked();
    reader.read(|view, _| {
        assert_eq!(view.input().keymap().tap(TapZone::L1).unwrap().slot, first);
    });
    assert!(written_keymap(&keymap).contains("[TapZones]"));

    // A free zone binds at once; the zone it already has says so.
    window.update(|view, window, cx| {
        view.record_tap(first, window, cx);
        view.choose_tap_zone(TapZone::Center, window, cx);
    });
    assert_eq!(
        notice(&window),
        Some(format!("TouchCenter now runs {}.", title(&window, first)))
    );
    window.update(|view, window, cx| {
        view.record_tap(first, window, cx);
        view.choose_tap_zone(TapZone::Center, window, cx);
    });
    assert_eq!(
        notice(&window),
        Some(format!(
            "TouchCenter already runs {}.",
            title(&window, first)
        ))
    );
    // Escape cancels the choice and the window stays open.
    window.update(|view, window, cx| view.record_tap(first, window, cx));
    window.draw();
    window.simulate_keystroke("escape");
    window.read(|view, _| assert_eq!(view.shortcuts.taps.recording(), None));
    assert!(app.windows().contains(&window.handle().into()));

    // A chip removes its zone; Reset returns the row to the preset.
    window.update(|view, window, cx| {
        view.shortcuts.taps.remove[&(first, TapZone::Center)].focus(window, cx);
    });
    window.draw();
    activate_focused(&mut window);
    assert_eq!(
        notice(&window),
        Some(format!(
            "TouchCenter no longer runs {}.",
            title(&window, first)
        ))
    );
    assert_eq!(current(&window).taps_for(first), [TapZone::L1]);
    window.update(|view, window, cx| view.reset_tap(first, window, cx));
    assert_eq!(
        notice(&window),
        Some(format!(
            "{} has the preset's tap zones again.",
            title(&window, first)
        ))
    );
    assert!(current(&window).taps_for(first).is_empty());
    // Next page lost L1 to First page, and Reset does not give it back.
    assert_eq!(current(&window).taps_for(next), [TapZone::L2]);
    window.update(|view, window, cx| view.reset_tap(next, window, cx));
    assert_eq!(current(&window).taps_for(next), [TapZone::L1, TapZone::L2]);

    // Reset all tap zones leaves the rest alone.
    let grid = TapZoneGrid::new(0.35, 0.5, None, true).unwrap();
    edit_shortcuts(&mut app, |editor| {
        editor.bind(rotate, trigger("Shift+Q"), Resolution::Refuse)?;
        editor.bind_drag(
            lt_input::DragActionId::Scale,
            "MiddleButton".parse().unwrap(),
            Resolution::Refuse,
        )?;
        editor.bind_gesture(rotate, "DU".parse().unwrap(), Resolution::Refuse)?;
        editor.bind_tap(first, TapZone::Center, Resolution::Refuse)?;
        Ok(editor.set_tap_grid(grid)?)
    });
    window.draw();
    window.update(|view, window, cx| view.shortcuts.taps.reset_all.focus(window, cx));
    activate_focused(&mut window);
    app.run_until_parked();
    assert_eq!(
        notice(&window).as_deref(),
        Some("Every tap zone follows the preset again.")
    );
    let editor = current(&window);
    assert!(!editor.has_tap_changes());
    assert!(
        editor.has_shortcut_changes() && editor.has_drag_changes() && editor.has_gesture_changes()
    );
    assert_eq!(editor.tap_grid(), &grid);
    let saved = written_keymap(&keymap);
    assert!(!saved.contains("[TapZones]"), "{saved}");
    for section in ["[Shortcuts]", "[DragActions]", "[Gestures]", "[TapGrid]"] {
        assert!(saved.contains(section), "{section}: {saved}");
    }
    reader.read(|view, _| assert_eq!(view.input().tap_grid(), &grid));
}

#[test]
fn shortcut_sub_tab_rows_and_the_grid_preview_meet_wcag_on_every_theme() {
    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let ink = theme.color(ColorToken::OsdForeground);
        let surface = over(theme.osd_background(BackgroundMode::Themed), 1.0, [0.0; 3]);
        let current = over(theme.color(ColorToken::ListCurrentBackground), 1.0, surface);
        for (fill, base) in [
            ("quarter", over(ink, ZONE_FILL, surface)),
            ("alternate quarter", over(ink, ZONE_ALTERNATE_FILL, surface)),
            ("center", current),
        ] {
            let label = contrast(over(ink, 1.0, base), base);
            assert!(label >= 4.5, "{name}: label on the {fill} is {label:.2}:1");
            let outline = contrast(over(ink, alpha::HOVER_BORDER, base), base);
            assert!(
                outline >= 3.0,
                "{name}: outline on the {fill} is {outline:.2}:1"
            );
        }
    }
}

// Review fixes for the Shortcuts sub-tabs.

/// The centre of the pad (`0`) or Cancel button (`1`) of the open recorder.
fn recorder_part(
    window: &TestAppWindow<SettingsWindow>,
    item: usize,
) -> gpui_kit::Point<gpui_kit::Pixels> {
    window.read(|view, _| view.recorder_parts.bounds_for_item(item).unwrap().center())
}

#[test]
fn a_real_click_on_cancel_reaches_the_button_while_a_recorder_is_open() {
    use lt_input::{DragActionId, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);

    // Drag actions: Cancel, then the pad itself still records a click.
    show(&mut window, SubTab::Drags);
    search(&mut window, "flip top");
    window.update(|view, window, cx| view.record_drag(DragActionId::FlipVertical, window, cx));
    window.draw();
    let cancel = recorder_part(&window, 1);
    window.simulate_click(cancel, MouseButton::Left);
    window.read(|view, _| assert_eq!(view.shortcuts.drags.recording(), None));
    assert_eq!(
        notice(&window),
        Some("Nothing changed for Flip top to bottom.".to_owned())
    );
    window.update(|view, window, cx| view.record_drag(DragActionId::FlipVertical, window, cx));
    window.draw();
    let pad = recorder_part(&window, 0);
    window.simulate_click(pad, MouseButton::Middle);
    assert_eq!(
        notice(&window),
        Some("MiddleButton now starts Flip top to bottom.".to_owned())
    );

    // Mouse gestures: the same.
    show(&mut window, SubTab::Gestures);
    search(&mut window, "view.rotate.right");
    let rotate = first_slot(CommandId::RotateRight);
    window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
    window.draw();
    let cancel = recorder_part(&window, 1);
    window.simulate_click(cancel, MouseButton::Left);
    window.read(|view, _| assert_eq!(view.shortcuts.gestures.recording(), None));
    assert!(
        notice(&window)
            .unwrap()
            .starts_with("Nothing changed for Rotate right")
    );
}

#[test]
fn a_drag_key_is_the_chord_held_at_once_with_the_modifiers_held_with_it() {
    use lt_input::{DragActionId, DragKey};
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Drags);
    let key = |text: &str| -> DragKey { text.parse().unwrap() };
    let control = gpui_kit::Modifiers {
        control: true,
        ..plain()
    };
    let shift = gpui_kit::Modifiers {
        shift: true,
        ..plain()
    };
    // Ctrl+Left, Ctrl let go, Shift+Right with Left still down: the buttons
    // were held together with Shift, never with Ctrl.
    window.update(|view, window, cx| {
        view.record_drag(DragActionId::BaseScale, window, cx);
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Left, control, 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_pressed(&mouse_down(MouseButton::Right, shift, 5.0, 5.0), window, cx);
        view.drag_pad_released(&mouse_up(MouseButton::Left, 5.0, 5.0), window, cx);
        view.drag_pad_released(&mouse_up(MouseButton::Right, 5.0, 5.0), window, cx);
    });
    assert_eq!(
        current(&window).drag_action(DragActionId::BaseScale).key,
        key("Shift+LeftButton+RightButton")
    );
    // Left, Right, Left up, Middle: Left and Middle were never down together.
    window.update(|view, window, cx| {
        view.record_drag(DragActionId::FlipVertical, window, cx);
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Left, plain(), 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Right, plain(), 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_released(&mouse_up(MouseButton::Left, 5.0, 5.0), window, cx);
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Middle, plain(), 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_released(&mouse_up(MouseButton::Right, 5.0, 5.0), window, cx);
        view.drag_pad_released(&mouse_up(MouseButton::Middle, 5.0, 5.0), window, cx);
    });
    assert_eq!(
        current(&window).drag_action(DragActionId::FlipVertical).key,
        key("MiddleButton+RightButton")
    );
    // A button released that was never pressed there changes nothing.
    window.update(|view, window, cx| {
        view.record_drag(DragActionId::Move, window, cx);
        view.drag_pad_released(&mouse_up(MouseButton::Left, 5.0, 5.0), window, cx);
        assert_eq!(view.shortcuts.drags.recording(), Some(DragActionId::Move));
    });
}

#[test]
fn editing_a_mirrored_grid_keeps_it_mirrored_until_it_is_reset() {
    use lt_input::{TapZoneGrid, keymap_file};
    let mut app = TestApp::new();
    let (_directory, keymap, _reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Taps);
    let mirrored = TapZoneGrid::new(0.3, 0.5, TapZoneGrid::neeview().center(), false)
        .unwrap()
        .mirrored();
    edit_shortcuts(&mut app, |editor| Ok(editor.set_tap_grid(mirrored)?));
    let saved_mirrored = |window: &TestAppWindow<SettingsWindow>, app: &mut TestApp| {
        app.run_until_parked();
        assert!(current(window).tap_grid().is_mirrored());
        let text = written_keymap(&keymap);
        assert!(text.contains("mirrored = true"), "{text}");
        let loaded = keymap_file::decode(&text).unwrap();
        assert!(loaded.tap_grid().unwrap().is_mirrored());
    };
    saved_mirrored(&window, &mut app);
    window.update(|view, _, cx| view.step_tap_grid(Edge::Row, 1, cx));
    assert!(close(current(&window).tap_grid().row(), 0.55));
    saved_mirrored(&window, &mut app);
    window.update(|view, _, cx| view.set_tap_mirror(true, cx));
    assert!(current(&window).tap_grid().mirrors_rtl());
    saved_mirrored(&window, &mut app);
    window.update(|view, _, cx| view.set_tap_center(false, cx));
    assert_eq!(current(&window).tap_grid().center(), None);
    saved_mirrored(&window, &mut app);
    window.update(|view, _, cx| view.step_tap_grid(Edge::Column, -1, cx));
    saved_mirrored(&window, &mut app);
    // Only Reset grid gives NeeView's orientation back.
    window.update(|view, window, cx| view.reset_tap_grid(window, cx));
    assert!(!current(&window).tap_grid().is_mirrored());
    assert_eq!(current(&window).tap_grid(), &TapZoneGrid::neeview());
}

#[test]
fn a_stroke_that_leaves_the_pad_still_counts_and_a_click_ends_the_gesture() {
    use lt_input::{Stroke, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Gestures);
    search(&mut window, "view.rotate.right");
    let rotate = first_slot(CommandId::RotateRight);
    let gesture = |text: &str| -> lt_input::Gesture { text.parse().unwrap() };

    // Press near the pad's lower edge, cross the minimum distance below it,
    // and let go out there: the pointer is followed across the window.
    window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
    window.draw();
    let bounds = window.read(|view, _| view.recorder_parts.bounds_for_item(0).unwrap());
    let start = point(bounds.center().x, bounds.bottom() - px(5.0));
    let below = point(start.x, bounds.bottom() + px(60.0));
    assert!(!bounds.contains(&below));
    window.simulate_event(gpui_kit::MouseDownEvent {
        button: MouseButton::Right,
        position: start,
        modifiers: plain(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_event(gpui_kit::MouseMoveEvent {
        position: below,
        pressed_button: Some(MouseButton::Right),
        modifiers: plain(),
    });
    window.read(|view, _| {
        assert_eq!(view.shortcuts.gestures.strokes().unwrap(), [Stroke::Down]);
    });
    window.simulate_mouse_up(below, MouseButton::Right);
    assert_eq!(current(&window).gestures_for(rotate), [gesture("D")]);

    // A click before any direction is refused; the drawing goes on.
    let last = first_slot(CommandId::LastPage);
    window.update(|view, window, cx| {
        view.record_gesture(last, window, cx);
        view.gesture_pad_pressed(
            &mouse_down(MouseButton::Right, plain(), 100.0, 100.0),
            window,
            cx,
        );
        view.gesture_secondary_pressed(
            &mouse_down(MouseButton::Left, plain(), 100.0, 100.0),
            window,
            cx,
        );
        assert_eq!(view.shortcuts.gestures.strokes().unwrap(), []);
        assert!(view.error.as_deref().unwrap().contains("direction"));
        view.gesture_pad_moved(&mouse_move(MouseButton::Right, 100.0, 140.0), window, cx);
        view.gesture_pad_moved(&mouse_move(MouseButton::Right, 160.0, 140.0), window, cx);
        assert_eq!(
            view.shortcuts.gestures.strokes().unwrap(),
            [Stroke::Down, Stroke::Right]
        );
        // After a direction the click ends the gesture; motion afterwards
        // adds nothing, so there is no D after the C.
        view.gesture_secondary_pressed(
            &mouse_down(MouseButton::Left, plain(), 160.0, 140.0),
            window,
            cx,
        );
        assert_eq!(view.shortcuts.gestures.recording(), None);
        view.gesture_pad_moved(&mouse_move(MouseButton::Right, 160.0, 200.0), window, cx);
        view.gesture_pad_released(&mouse_up(MouseButton::Right, 160.0, 200.0), window, cx);
        assert_eq!(view.error, None);
    });
    assert!(
        current(&window)
            .gestures_for(last)
            .contains(&gesture("DRC"))
    );

    // At the most strokes a gesture holds, a click is refused and no C joins.
    window.update(|view, window, cx| {
        view.record_gesture(rotate, window, cx);
        view.gesture_pad_pressed(
            &mouse_down(MouseButton::Right, plain(), 100.0, 100.0),
            window,
            cx,
        );
        for step in 0..lt_input::gesture::MAX_STROKES {
            let y = if step % 2 == 0 { 140.0 } else { 100.0 };
            view.gesture_pad_moved(&mouse_move(MouseButton::Right, 100.0, y), window, cx);
        }
        assert_eq!(
            view.shortcuts.gestures.strokes().unwrap().len(),
            lt_input::gesture::MAX_STROKES
        );
        view.gesture_secondary_pressed(
            &mouse_down(MouseButton::Left, plain(), 100.0, 100.0),
            window,
            cx,
        );
        assert_eq!(view.shortcuts.gestures.recording(), Some(rotate));
        assert_eq!(
            view.shortcuts.gestures.strokes().unwrap().len(),
            lt_input::gesture::MAX_STROKES
        );
        assert!(view.error.as_deref().unwrap().contains("at most 16"));
    });
}

#[test]
fn escape_belongs_to_the_recorder_only_while_the_keyboard_is_in_it() {
    use lt_input::{DragActionId, DragKey, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    let open = |app: &TestApp, window: &TestAppWindow<SettingsWindow>| {
        app.windows().contains(&window.handle().into())
    };

    // A drag conflict is open; Ctrl+F moves to the search, whose Escape
    // clears it and leaves the conflict alone.
    show(&mut window, SubTab::Drags);
    search(&mut window, "zoom to a region");
    let shift = gpui_kit::Modifiers {
        shift: true,
        ..plain()
    };
    window.update(|view, window, cx| {
        view.record_drag(DragActionId::MarqueeZoom, window, cx);
        view.drag_pad_pressed(&mouse_down(MouseButton::Left, shift, 5.0, 5.0), window, cx);
        view.drag_pad_released(&mouse_up(MouseButton::Left, 5.0, 5.0), window, cx);
    });
    window.draw();
    window.read(|view, _| assert!(view.drag_conflict().is_some()));
    window.simulate_keystroke("secondary-f");
    window.simulate_keystroke("escape");
    window.read(|view, _| {
        assert!(view.query.is_empty());
        assert!(view.drag_conflict().is_some());
    });
    assert!(open(&app, &window));
    // On its own button the prompt takes Escape.
    window.update(|view, window, cx| view.shortcuts.drags.reassign.focus(window, cx));
    window.draw();
    window.simulate_keystroke("escape");
    window.read(|view, _| assert!(view.drag_conflict().is_none()));
    assert!(open(&app, &window));

    // Tabbing from a listening pad to Cancel: Escape cancels the recording,
    // it does not close the window.
    window.update(|view, window, cx| view.record_drag(DragActionId::Angle, window, cx));
    window.draw();
    window.update(|view, window, cx| view.shortcuts.drags.cancel.focus(window, cx));
    window.draw();
    window.simulate_keystroke("escape");
    window.read(|view, _| assert_eq!(view.shortcuts.drags.recording(), None));
    assert!(open(&app, &window));
    let _ = DragKey::NONE;

    // The same for gestures: a conflict, the search, and the Cancel button.
    show(&mut window, SubTab::Gestures);
    search(&mut window, "view.rotate.right");
    let rotate = first_slot(CommandId::RotateRight);
    window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
    window.draw();
    window.simulate_keystrokes("u d enter");
    window.draw();
    window.read(|view, _| assert!(view.gesture_conflict().is_some()));
    window.simulate_keystroke("secondary-f");
    window.simulate_keystroke("escape");
    window.read(|view, _| {
        assert!(view.query.is_empty());
        assert!(view.gesture_conflict().is_some());
    });
    assert!(open(&app, &window));
    window.update(|view, window, cx| view.cancel_gesture_recording(window, cx));
    search(&mut window, "view.rotate.right");
    window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
    window.draw();
    window.update(|view, window, cx| view.shortcuts.gestures.cancel.focus(window, cx));
    window.draw();
    window.simulate_keystroke("escape");
    window.read(|view, _| assert_eq!(view.shortcuts.gestures.recording(), None));
    assert!(open(&app, &window));

    // And the chooser of tap zones.
    show(&mut window, SubTab::Taps);
    window.update(|view, window, cx| view.clear_search(window, cx));
    window.update(|view, window, cx| view.record_tap(rotate, window, cx));
    window.draw();
    window.update(|view, window, cx| view.shortcuts.taps.cancel.focus(window, cx));
    window.draw();
    window.simulate_keystroke("escape");
    window.read(|view, _| assert_eq!(view.shortcuts.taps.recording(), None));
    assert!(open(&app, &window));
}

#[test]
fn opening_a_recorder_or_focusing_the_grid_scrolls_it_into_view() {
    use lt_input::DragActionId;
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Drags);
    window.read(|view, _| assert_eq!(view.scroll.top_item(), 0));
    // The last action's recorder opens far below the first screen.
    window.update(|view, window, cx| view.record_drag(DragActionId::Gesture, window, cx));
    window.draw();
    window.draw();
    window.read(|view, _| assert!(view.scroll.top_item() >= 5, "{}", view.scroll.top_item()));
    // Tab to its Cancel button keeps that row in view.
    window.update(|view, window, cx| {
        view.scroll.scroll_to_item(0);
        view.shortcuts.drags.cancel.focus(window, cx);
        view.reveal_focus(window, cx);
    });
    window.draw();
    window.draw();
    window.read(|view, _| assert!(view.scroll.top_item() >= 5));

    // The grid card is the first thing in the tap zones' panel.
    show(&mut window, SubTab::Taps);
    window.update(|view, _, _| view.scroll.scroll_to_item(40));
    window.draw();
    window.draw();
    window.read(|view, _| assert!(view.scroll.top_item() > 5));
    window.update(|view, window, cx| {
        view.shortcuts.taps.grid.bottom.focus(window, cx);
        view.reveal_focus(window, cx);
    });
    window.draw();
    window.draw();
    // The summary above the grid card may stay in view with it.
    window.read(|view, _| assert!(view.scroll.top_item() <= 1));
}

#[test]
fn searching_from_another_page_lands_on_the_kind_of_shortcut_that_matches() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    for (query, tab) in [
        ("Gesture:UD", SubTab::Gestures),
        ("TouchL1", SubTab::Taps),
        ("MarqueeZoom", SubTab::Drags),
    ] {
        // From a settings page, and from a different kind of shortcut.
        window.update(|view, window, cx| {
            view.select_page(Section::Settings(Page::View), window, cx);
            view.shortcuts.tab = SubTab::Keys;
            view.set_query(query, window, cx);
        });
        window.draw();
        window.read(|view, cx| {
            assert_eq!(view.page(), Section::Shortcuts, "{query}");
            assert_eq!(view.shortcut_tab(), tab, "{query}");
            // The tab count, the status and the page agree.
            let shown = view.shortcut_counts(cx)[tab.index()];
            assert!(shown > 0, "{query}");
            assert_eq!(view.shortcut_match_count(cx), shown, "{query}");
            let rows: usize = Page::ALL.iter().map(|page| view.visible(*page).len()).sum();
            assert_eq!(
                view.status(cx),
                match rows + shown {
                    1 => "1 match".to_owned(),
                    count => format!("{count} matches"),
                },
                "{query}"
            );
        });
        // Enter goes to a control of the page that answered.
        window.update(|view, window, cx| view.go_to_found_shortcut(window, cx));
        window.draw();
        window.update(|view, window, _| {
            let focused = match tab {
                SubTab::Gestures => view
                    .shortcuts
                    .gestures
                    .add
                    .iter()
                    .any(|h| h.is_focused(window)),
                SubTab::Taps => view.shortcuts.taps.add.iter().any(|h| h.is_focused(window)),
                SubTab::Drags => view
                    .shortcuts
                    .drags
                    .record
                    .iter()
                    .any(|h| h.is_focused(window)),
                SubTab::Keys => unreachable!(),
            };
            assert!(focused, "{query}");
        });
        // The kind shown stays while it has a match; one that has none gives
        // way to one that does.
        window.update(|view, window, cx| {
            view.shortcuts.tab = SubTab::Keys;
            view.set_query(query, window, cx);
            assert_eq!(view.shortcut_tab(), tab, "{query}");
        });
    }
    window.update(|view, window, cx| {
        view.select_shortcut_tab(SubTab::Gestures, window, cx);
        view.set_query("reload", window, cx);
        assert_eq!(view.shortcut_tab(), SubTab::Gestures);
        view.set_query("TouchL1", window, cx);
        assert_eq!(view.shortcut_tab(), SubTab::Taps);
        view.set_query("MarqueeZoom", window, cx);
        assert_eq!(view.shortcut_tab(), SubTab::Drags);
    });
}

#[test]
fn splits_saved_outside_the_stepper_range_step_back_in_and_never_the_other_way() {
    use lt_input::TapZoneGrid;
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Taps);
    edit_shortcuts(&mut app, |editor| {
        Ok(editor.set_tap_grid(TapZoneGrid::new(0.01, 0.99, None, false).unwrap())?)
    });
    let grid = |window: &TestAppWindow<SettingsWindow>| *current(window).tap_grid();
    window.update(|view, _, cx| view.step_tap_grid(Edge::Column, -1, cx));
    assert!(close(grid(&window).column(), 0.01));
    window.update(|view, _, cx| view.step_tap_grid(Edge::Row, 1, cx));
    assert!(close(grid(&window).row(), 0.99));
    window.update(|view, _, cx| view.step_tap_grid(Edge::Column, 1, cx));
    assert!(close(grid(&window).column(), 0.05));
    window.update(|view, _, cx| view.step_tap_grid(Edge::Row, -1, cx));
    assert!(close(grid(&window).row(), 0.95));
}

#[test]
fn the_preview_is_described_from_what_it_draws_and_its_fills_are_opaque_and_readable() {
    use lt_input::{TapRect, TapZoneGrid};
    let rect = TapRect {
        left: 0.2,
        top: 0.0,
        right: 0.6,
        bottom: 0.75,
    };
    // A grid saved mirrored is drawn mirrored for every book.
    let saved = TapZoneGrid::new(0.3, 0.5, Some(rect), false)
        .unwrap()
        .mirrored();
    for rtl in [false, true] {
        let text = preview_description(&saved, rtl);
        assert!(text.contains("split at 70% across and 50% down"), "{text}");
        assert!(
            text.contains("center zone from 40% to 80% across"),
            "{text}"
        );
        assert!(text.ends_with(", mirrored."), "{text}");
        assert!(preview_caption(&saved, rtl).contains("saved grid is mirrored"));
    }
    // A grid that mirrors for right-to-left books is mirrored only there.
    let asks = TapZoneGrid::new(0.3, 0.5, Some(rect), true).unwrap();
    let ltr = preview_description(&asks, false);
    assert!(ltr.starts_with("Left-to-right book: split at 30%"), "{ltr}");
    assert!(!ltr.contains("mirrored"), "{ltr}");
    let rtl = preview_description(&asks, true);
    assert!(rtl.starts_with("Right-to-left book: split at 70%"), "{rtl}");
    assert!(rtl.ends_with(", mirrored."), "{rtl}");
    assert_eq!(
        preview_caption(&asks, true),
        "A right-to-left book mirrors the grid."
    );
    assert_eq!(
        preview_caption(&asks, false),
        "A left-to-right book never mirrors the grid."
    );
    let none = TapZoneGrid::new(0.3, 0.5, None, false).unwrap();
    assert!(preview_description(&none, false).contains("no center zone"));

    // The fills hide whatever is under them, and read on every theme.
    let rgb = |color: gpui_kit::Hsla| {
        let rgba = gpui_kit::Rgba::from(color);
        [rgba.r, rgba.g, rgba.b]
    };
    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let palette = Palette::new(&theme);
        let fills = preview_fills(palette);
        for (what, fill) in [
            ("base", fills.base),
            ("quarter", fills.quarter),
            ("alternate quarter", fills.alternate),
            ("center", fills.center),
        ] {
            assert!(
                (fill.a - 1.0).abs() < f32::EPSILON,
                "{name}: {what} is translucent"
            );
            let label = contrast(rgb(palette.ink), rgb(fill));
            assert!(label >= 4.5, "{name}: label on the {what} is {label:.2}:1");
            let outline = fill.blend(palette.ink.opacity(alpha::HOVER_BORDER));
            let edge = contrast(rgb(outline), rgb(fill));
            assert!(edge >= 3.0, "{name}: outline on the {what} is {edge:.2}:1");
        }
        // The center's edge shows against the quarters around it.
        let against = contrast(rgb(fills.center), rgb(fills.quarter));
        assert!(
            against > 1.0 || fills.center != fills.quarter,
            "{name}: center is not told from a quarter"
        );
    }
}

#[test]
fn the_shown_kind_has_its_own_named_tab_panel() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    for tab in SubTab::ALL {
        show(&mut window, tab);
        window.update(|view, window, cx| {
            let palette = Palette::new(&view.theme);
            let frame = view.shortcuts_frame("", None, palette, window, cx);
            assert_eq!(node(frame.panel), named(Role::TabPanel, tab.title()));
            assert_eq!(
                node(view.shortcut_tabs(palette, window, cx)),
                named(Role::TabList, "Kinds of shortcut")
            );
        });
    }
}

// Second review round.

/// Resizes the window to the least the settings window is built for, and
/// tells the window so, as the platform would.
fn smallest(window: &mut TestAppWindow<SettingsWindow>) {
    window.simulate_resize(gpui_kit::size(px(480.0), px(360.0)));
    window.update(|_, window, cx| window.bounds_changed(cx));
    window.draw();
}

#[test]
fn another_button_pressed_while_a_stroke_is_drawn_is_heard_off_the_pad() {
    use lt_input::{Stroke, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Gestures);
    search(&mut window, "view.rotate.right");
    let rotate = first_slot(CommandId::RotateRight);
    let gesture = |text: &str| -> lt_input::Gesture { text.parse().unwrap() };
    window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
    window.draw();
    let down = |button, position| gpui_kit::MouseDownEvent {
        button,
        position,
        modifiers: plain(),
        click_count: 1,
        first_mouse: false,
    };
    let moved = |position| gpui_kit::MouseMoveEvent {
        position,
        pressed_button: Some(MouseButton::Right),
        modifiers: plain(),
    };
    let bounds = window.read(|view, _| view.recorder_parts.bounds_for_item(0).unwrap());
    let start = point(bounds.center().x, bounds.bottom() - px(5.0));
    let below = point(start.x, bounds.bottom() + px(60.0));

    // Drawing with Right, a Middle press off the pad cancels the stroke: no
    // stray C, and the pad stays open and empty.
    window.simulate_event(down(MouseButton::Right, start));
    window.simulate_event(moved(below));
    window.read(|view, _| {
        assert_eq!(view.shortcuts.gestures.strokes().unwrap(), [Stroke::Down]);
    });
    window.simulate_event(down(MouseButton::Middle, below));
    window.read(|view, _| {
        assert_eq!(view.shortcuts.gestures.recording(), Some(rotate));
        assert_eq!(view.shortcuts.gestures.strokes().unwrap(), []);
    });
    window.simulate_mouse_up(below, MouseButton::Right);
    assert_eq!(
        current(&window).gestures_for(rotate),
        [] as [lt_input::Gesture; 0]
    );
    window.read(|view, _| assert_eq!(view.shortcuts.gestures.recording(), Some(rotate)));

    // Drawing up with Right outside the pad, the Left button pressed outside
    // it ends the gesture with C.
    let above = point(start.x, bounds.top() - px(60.0));
    window.simulate_event(down(MouseButton::Right, start));
    window.simulate_event(moved(above));
    window.read(|view, _| {
        assert_eq!(view.shortcuts.gestures.strokes().unwrap(), [Stroke::Up]);
    });
    window.simulate_event(down(MouseButton::Left, above));
    assert_eq!(current(&window).gestures_for(rotate), [gesture("UC")]);
    window.read(|view, _| assert_eq!(view.shortcuts.gestures.recording(), None));
    window.simulate_mouse_up(above, MouseButton::Left);
    window.simulate_mouse_up(above, MouseButton::Right);
    assert_eq!(current(&window).gestures_for(rotate), [gesture("UC")]);
}

/// One turn of the platform's frame loop: a draw, then what that draw asked
/// the next frame to do, then the draw that follows if it moved anything.
/// Returns how many follow-ups the draw asked for.
fn frame(window: &mut TestAppWindow<SettingsWindow>) -> usize {
    window.draw();
    let asked = window.update(|_, window, cx| window.simulate_next_frame(cx));
    if asked > 0 {
        window.draw();
    }
    asked
}

#[test]
fn a_press_of_another_button_before_any_stroke_cancels_the_draw_too() {
    use lt_input::editor::first_slot;
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    show(&mut window, SubTab::Gestures);
    search(&mut window, "view.rotate.right");
    let rotate = first_slot(CommandId::RotateRight);
    window.update(|view, window, cx| view.record_gesture(rotate, window, cx));
    window.draw();
    let down = |button, position| gpui_kit::MouseDownEvent {
        button,
        position,
        modifiers: plain(),
        click_count: 1,
        first_mouse: false,
    };
    let moved = |position| gpui_kit::MouseMoveEvent {
        position,
        pressed_button: Some(MouseButton::Right),
        modifiers: plain(),
    };
    let bounds = window.read(|view, _| view.recorder_parts.bounds_for_item(0).unwrap());
    let start = point(bounds.center().x, bounds.bottom() - px(5.0));
    let below = point(start.x, bounds.bottom() + px(60.0));

    // Right goes down, Middle goes down before the pointer has moved, then
    // the pointer draws and Right comes up: nothing binds.
    window.simulate_event(down(MouseButton::Right, start));
    window.simulate_event(down(MouseButton::Middle, start));
    window.read(|view, _| {
        assert_eq!(view.shortcuts.gestures.recording(), Some(rotate));
        assert_eq!(view.shortcuts.gestures.strokes().unwrap(), []);
    });
    window.simulate_event(moved(below));
    window.read(|view, _| assert_eq!(view.shortcuts.gestures.strokes().unwrap(), []));
    window.simulate_mouse_up(below, MouseButton::Right);
    window.simulate_mouse_up(below, MouseButton::Middle);
    assert_eq!(
        current(&window).gestures_for(rotate),
        [] as [lt_input::Gesture; 0]
    );
    window.read(|view, _| assert_eq!(view.shortcuts.gestures.recording(), Some(rotate)));
    assert_eq!(
        notice(&window).as_deref(),
        Some("The stroke was cancelled.")
    );

    // The pad's description names the left mouse button for the click.
    assert!(super::shortcuts::PAD_DESCRIPTION.contains("left mouse button"));
    assert!(!super::shortcuts::PAD_DESCRIPTION.contains("another button"));
}

#[test]
fn the_focused_control_is_brought_into_view_at_the_smallest_window() {
    use lt_input::DragActionId;
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    smallest(&mut window);
    // The whole border box of the control, ring included, is in the panel.
    let in_view = |window: &TestAppWindow<SettingsWindow>,
                   pick: fn(&SettingsWindow) -> gpui_kit::FocusHandle| {
        window.read(|view, _| {
            let control = view
                .shortcuts
                .reveal
                .bounds_of(&pick(view))
                .expect("laid out");
            let panel = view.scroll.bounds();
            control.top() >= panel.top() && control.bottom() <= panel.bottom()
        })
    };
    let visible = |window: &TestAppWindow<SettingsWindow>,
                   pick: fn(&SettingsWindow) -> gpui_kit::FocusHandle| {
        assert!(in_view(window, pick), "the control is not in the panel");
    };

    // Tabbing through the grid reaches Center bottom, below the panel's edge.
    show(&mut window, SubTab::Taps);
    frame(&mut window);
    window.update(|view, window, cx| view.shortcuts.taps.grid.column.focus(window, cx));
    let mut follow_ups = 0;
    for _ in 0..30 {
        if window.update(|view, window, _| view.shortcuts.taps.grid.bottom.is_focused(window)) {
            break;
        }
        window.simulate_keystroke("tab");
        // Each tab is followed by frames as the platform runs them: the
        // panel moves when the draw asked for it, not by redrawing blindly.
        for _ in 0..3 {
            follow_ups += frame(&mut window);
        }
    }
    window.update(|view, window, _| assert!(view.shortcuts.taps.grid.bottom.is_focused(window)));
    assert!(follow_ups > 0, "no frame was asked for");
    window.read(|view, _| assert!(view.scroll.offset().y < px(0.0)));
    visible(&window, |view| view.shortcuts.taps.grid.bottom.clone());

    // A request made with the panel at the top: the row scrolls to its top at
    // once, which leaves the control below the panel's edge, and the control
    // is brought in by the follow-up frame the draw asked for, no sooner.
    window.update(|view, _, _| view.scroll.set_offset(point(px(0.0), px(0.0))));
    window.draw();
    window.update(|view, window, cx| view.reveal_focus(window, cx));
    window.draw();
    let after_draw = window.read(|view, _| view.scroll.offset().y);
    assert!(!in_view(&window, |view| view
        .shortcuts
        .taps
        .grid
        .bottom
        .clone()));
    window.read(|view, _| assert!(view.shortcuts.reveal.pending()));
    let asked = window.update(|_, window, cx| window.simulate_next_frame(cx));
    assert!(asked >= 1, "the draw asked for a follow-up");
    window.read(|view, _| {
        assert!(
            view.scroll.offset().y < after_draw,
            "on_next_frame must scroll past the row-level draw offset ({after_draw:?}), got {:?}",
            view.scroll.offset().y
        );
    });
    window.draw();
    window.draw();
    visible(&window, |view| view.shortcuts.taps.grid.bottom.clone());
    window.read(|view, _| assert!(!view.shortcuts.reveal.pending()));

    // A request for a control the keyboard has left is dropped, not obeyed.
    window.update(|view, _, _| view.scroll.set_offset(point(px(0.0), px(0.0))));
    window.draw();
    window.update(|view, window, cx| {
        view.reveal_focus(window, cx);
        view.shortcuts.taps.grid.column.focus(window, cx);
    });
    window.draw();
    let before = window.read(|view, _| view.scroll.offset());
    window.update(|_, window, cx| window.simulate_next_frame(cx));
    window.read(|view, _| {
        assert_eq!(view.scroll.offset(), before);
        assert!(!view.shortcuts.reveal.pending());
    });

    // A conflict opened on the last row puts Reassign in view.
    show(&mut window, SubTab::Drags);
    frame(&mut window);
    window.update(|view, window, cx| {
        view.record_drag(DragActionId::Gesture, window, cx);
    });
    for _ in 0..3 {
        frame(&mut window);
    }
    // The probe reports the exact outer border box (origin and size) of padded
    // controls, not shifted by the control's padding.
    window.read(|view, _| {
        assert_eq!(
            view.shortcuts.reveal.bounds_of(&view.shortcuts.drags.pad),
            view.recorder_parts.bounds_for_item(0),
            "pad probe must match the padded pad's outer bounds"
        );
        assert_eq!(
            view.shortcuts
                .reveal
                .bounds_of(&view.shortcuts.drags.cancel),
            view.recorder_parts.bounds_for_item(1),
            "button probe must match the padded button's outer bounds"
        );
    });
    window.update(|view, window, cx| {
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Left, plain(), 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_pressed(
            &mouse_down(MouseButton::Right, plain(), 5.0, 5.0),
            window,
            cx,
        );
        view.drag_pad_released(&mouse_up(MouseButton::Left, 5.0, 5.0), window, cx);
        view.drag_pad_released(&mouse_up(MouseButton::Right, 5.0, 5.0), window, cx);
    });
    for _ in 0..3 {
        frame(&mut window);
    }
    window.read(|view, _| assert!(view.drag_conflict().is_some()));
    window.update(|view, window, _| assert!(view.shortcuts.drags.reassign.is_focused(window)));
    visible(&window, |view| view.shortcuts.drags.reassign.clone());
    // The control's own border box, ring and all: a button is 28 px tall.
    window.read(|view, _| {
        let button = view
            .shortcuts
            .reveal
            .bounds_of(&view.shortcuts.drags.reassign)
            .unwrap();
        assert_eq!(button.size.height, px(28.0));
    });
}

#[test]
fn two_settings_windows_keep_their_own_reveal_requests() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut first) = shortcuts_window(&mut app);
    let (_second_reader, mut second) = open(&mut app, NativeSettings::default(), None);
    smallest(&mut first);
    show(&mut first, SubTab::Taps);
    frame(&mut first);
    first.update(|view, window, cx| {
        view.shortcuts
            .reveal
            .focus(&view.shortcuts.taps.grid.bottom, window, cx);
    });
    second.update(|view, window, cx| {
        view.shortcuts
            .reveal
            .focus(&view.shortcuts.taps.grid.column, window, cx);
    });
    first.read(|view, _| assert!(view.shortcuts.reveal.pending()));
    // Drawing the first window moves its panel for its own request.
    for _ in 0..4 {
        frame(&mut first);
    }
    first.read(|view, _| assert!(view.scroll.offset().y < px(0.0)));
}

#[test]
fn focusing_reset_all_leaves_the_panel_where_it_is() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    smallest(&mut window);
    let rotate = lt_input::editor::first_slot(CommandId::RotateRight);
    edit_shortcuts(&mut app, |editor| {
        editor.bind(rotate, trigger("Shift+Q"), lt_input::Resolution::Refuse)
    });
    show(&mut window, SubTab::Keys);
    frame(&mut window);
    window.update(|view, _, _| view.scroll.set_offset(point(px(0.0), px(-200.0))));
    frame(&mut window);
    let scrolled = window.read(|view, _| view.scroll.offset());
    assert!(scrolled.y < px(0.0));
    // Shift+Tab onto the heading's button, as the keyboard does.
    window.update(|view, window, cx| {
        view.shortcuts.reset_all.focus(window, cx);
        view.reveal_focus(window, cx);
    });
    for _ in 0..4 {
        frame(&mut window);
    }
    window.read(|view, _| {
        assert_eq!(view.scroll.offset(), scrolled);
        // It is outside the panel: nothing in the panel reports it.
        assert!(
            view.shortcuts
                .reveal
                .bounds_of(&view.shortcuts.reset_all)
                .is_none()
        );
    });
}

#[test]
fn enter_goes_where_the_counts_say_the_search_is_answered() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    window.update(|view, window, cx| view.set_query("TouchL1", window, cx));
    window.read(|view, _| assert_eq!(view.shortcut_tab(), SubTab::Taps));
    // Another kind is shown by hand; the counts still say Tap Zones.
    show(&mut window, SubTab::Keys);
    window.read(|view, cx| {
        assert_eq!(view.routed_tab(cx), SubTab::Taps);
        assert_eq!(view.shortcut_match_count(cx), 1);
    });
    window.simulate_keystroke("secondary-f");
    window.simulate_keystroke("enter");
    window.draw();
    window.read(|view, _| assert_eq!(view.shortcut_tab(), SubTab::Taps));
    window.update(|view, window, _| {
        assert!(
            view.shortcuts
                .taps
                .add
                .iter()
                .any(|add| add.is_focused(window))
        );
    });
}

#[test]
fn the_status_line_has_room_for_exactly_the_two_lines_it_shows() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    window.update(|view, _, _| {
        let mut status = view.status_line();
        let style = status.style();
        let line = style.text.line_height.expect("the line height is its own");
        let cap = style.max_size.height.expect("the height is capped");
        // The cap is two of those lines, whatever the text inherits.
        assert_eq!(line, px(18.0).into());
        assert_eq!(cap, px(36.0).into());
    });
}

#[test]
fn a_long_notice_leaves_the_rows_room_at_the_smallest_window() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    smallest(&mut window);
    show(&mut window, SubTab::Keys);
    window.draw();
    let room = |window: &TestAppWindow<SettingsWindow>| {
        window.read(|view, _| f32::from(view.scroll.bounds().size.height))
    };
    let before = room(&window);
    let holders: Vec<String> = (1..=40)
        .map(|number| format!("Command number {number}"))
        .collect();
    let long = format!(
        "Shift+q now runs Rotate right and no longer runs {}.",
        holders.join(", ")
    );
    window.update(|view, _, cx| {
        view.shortcuts.notice = Some(long.clone());
        cx.notify();
    });
    window.draw();
    window.draw();
    let after = room(&window);
    assert!(after >= 80.0, "the rows have {after} px left");
    assert!(before - after <= 40.0, "{before} px shrank to {after} px");
    // The whole notice is still what the status says.
    window.update(|view, _, _| {
        assert_eq!(node(view.status_line()), named(Role::Status, &long));
    });
}

// The preset switcher.

/// Which of the switcher's two groups has the keyboard.
#[derive(Clone, Copy)]
enum Group {
    Scheme,
    Order,
}

fn group_focus(view: &SettingsWindow, group: Group) -> gpui_kit::FocusHandle {
    match group {
        Group::Scheme => view.shortcuts.preset_scheme.clone(),
        Group::Order => view.shortcuts.preset_order.clone(),
    }
}

/// Puts the keyboard in a group and types `keys` there, as the window's
/// own key handling gets them.
fn type_in(window: &mut TestAppWindow<SettingsWindow>, group: Group, keys: &str) {
    window.update(|view, window, cx| group_focus(view, group).focus(window, cx));
    window.simulate_keystrokes(keys);
    window.draw();
}

fn preset_of(window: &TestAppWindow<SettingsWindow>) -> lt_command::Preset {
    window.read(|view, cx| view.preset(cx))
}

#[test]
fn the_preset_switcher_applies_live_saves_and_survives_a_reload() {
    use lt_command::{InputScheme, PageReadOrder, Preset};
    use lt_input::{Overrides, ShortcutEditor, editor::first_slot, keymap_file};
    let mut app = TestApp::new();
    let (_directory, keymap, mut reader, mut window) = shortcuts_window(&mut app);
    let (page_left, rotate, refit) = (
        first_slot(CommandId::PageLeft),
        first_slot(CommandId::RotateRight),
        first_slot(CommandId::RefitView),
    );
    assert_eq!(preset_of(&window), Preset::default());
    assert_eq!(bound(&window, refit), ["r"]);
    // Type A's R reapplies the stretch mode and rotates nothing.
    reader.simulate_keystroke("r");
    assert_eq!(angle(&reader), 0.0);

    // mpv, left to right, by the keyboard: both groups say what is chosen.
    type_in(&mut window, Group::Scheme, "end");
    type_in(&mut window, Group::Order, "right");
    let expected = Preset {
        scheme: InputScheme::Mpv,
        order: PageReadOrder::LeftToRight,
    };
    assert_eq!(preset_of(&window), expected);
    assert_eq!(
        notice(&window).as_deref(),
        Some("Preset set to mpv, left to right.")
    );
    // The page shows the new preset's keys at once, and the open reader
    // runs them: R now rotates.
    assert_eq!(bound(&window, rotate), ["]", "r"]);
    assert_eq!(bound(&window, refit), ["Ctrl+r"]);
    reader.simulate_keystroke("r");
    assert_ne!(angle(&reader), 0.0);
    // The file holds the preset and no changes beside it, and loads back.
    app.run_until_parked();
    let text = written_keymap(&keymap);
    assert!(text.contains("PresetInputScheme = \"Mpv\""), "{text}");
    assert!(
        text.contains("PresetPageReadOrder = \"LeftToRight\""),
        "{text}"
    );
    assert!(!text.contains("[Shortcuts"), "{text}");
    let loaded = keymap_file::decode(&text).unwrap();
    assert_eq!(loaded, Overrides::new(expected));
    assert_eq!(ShortcutEditor::new(&loaded).unwrap().preset(), expected);

    // Vim, right to left: its keys replace mpv's, and the status says so.
    type_in(&mut window, Group::Scheme, "left");
    type_in(&mut window, Group::Order, "left");
    assert_eq!(bound(&window, page_left), ["Left", "h"]);
    assert_eq!(
        notice(&window).as_deref(),
        Some("Preset set to Vim, right to left.")
    );
    // Choosing what is chosen changes nothing and says so.
    type_in(&mut window, Group::Scheme, "enter");
    assert_eq!(
        notice(&window).as_deref(),
        Some("The preset is already Vim, right to left.")
    );
    app.run_until_parked();
    assert!(written_keymap(&keymap).contains("PresetInputScheme = \"Vim\""));
}

#[test]
fn switching_preset_ends_a_recording_and_keeps_the_users_changes() {
    use lt_command::{InputScheme, PageReadOrder, Preset};
    use lt_input::{Resolution, editor::first_slot};
    let mut app = TestApp::new();
    let (_directory, keymap, _reader, mut window) = shortcuts_window(&mut app);
    let rotate = first_slot(CommandId::RotateRight);
    let zoom = first_slot(CommandId::ZoomIn);
    edit_shortcuts(&mut app, |editor| {
        editor.bind(rotate, trigger("Shift+Q"), Resolution::Refuse)?;
        editor.bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
    });
    window.read(|view, cx| {
        let editor = view.model.read(cx).shortcuts();
        assert!(editor.shortcut(rotate).modified && editor.shortcut(zoom).modified);
    });

    record_found(&mut window, "rotate right");
    window.read(|view, _| assert_eq!(view.shortcuts.recording(), Some(rotate)));
    let modern = Preset {
        scheme: InputScheme::Modern,
        order: PageReadOrder::RightToLeft,
    };
    window.update(|view, _, cx| view.set_preset(modern, cx));
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.shortcuts.recording(), None);
        assert_eq!(view.conflict(), None);
    });
    assert_eq!(preset_of(&window), modern);
    // Shift+Q is still the user's. Ctrl+WheelUp is Modern's own, so the
    // change that made it is redundant and goes.
    assert_eq!(bound(&window, rotate), ["]", "Shift+q"]);
    window.read(|view, cx| {
        let editor = view.model.read(cx).shortcuts();
        assert!(editor.shortcut(rotate).modified);
        assert!(!editor.shortcut(zoom).modified);
        assert!(
            editor
                .shortcut(zoom)
                .triggers
                .contains(&trigger("Ctrl+WheelUp"))
        );
    });
    app.run_until_parked();
    let text = written_keymap(&keymap);
    assert!(text.contains("PresetInputScheme = \"Modern\""), "{text}");
    assert!(text.contains("view.rotate.right"), "{text}");
    assert!(!text.contains("view.zoom.in"), "{text}");
}

#[test]
fn the_preset_switcher_scrolls_with_the_rows_and_stays_reachable_when_small() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    smallest(&mut window);
    show(&mut window, SubTab::Keys);
    frame(&mut window);
    // The fixed heading is no taller than before the switcher: the rows keep
    // the room the smallest window gives them.
    let room = window.read(|view, _| f32::from(view.scroll.bounds().size.height));
    assert!(room >= 100.0, "the panel has {room} px");
    for group in [Group::Scheme, Group::Order, Group::Scheme] {
        window.update(|view, _, _| view.scroll.set_offset(point(px(0.0), px(-600.0))));
        frame(&mut window);
        window.update(|view, window, cx| {
            let focus = group_focus(view, group);
            view.shortcuts.reveal.focus(&focus, window, cx);
        });
        for _ in 0..4 {
            frame(&mut window);
        }
        let (focused, control, panel) = window.update(|view, window, _| {
            let focus = group_focus(view, group);
            (
                focus.is_focused(window),
                view.shortcuts.reveal.bounds_of(&focus),
                view.scroll.bounds(),
            )
        });
        assert!(focused);
        let control = control.expect("laid out");
        assert!(
            control.top() >= panel.top() && control.bottom() <= panel.bottom(),
            "{control:?} in {panel:?}"
        );
    }
    // The rows still follow the switcher, one lead child above the first.
    window.update(|view, window, cx| view.go_to_found_shortcut(window, cx));
    window.draw();
}

#[test]
fn a_failed_keymap_write_is_reported_and_retried_by_choosing_again() {
    use lt_command::{InputScheme, PageReadOrder, Preset};
    let mut app = TestApp::new();
    let (directory, keymap, _reader, mut window) = shortcuts_window(&mut app);
    // A directory where the file belongs cannot be written to, on any system.
    std::fs::create_dir(&keymap).unwrap();
    let vim = Preset {
        scheme: InputScheme::Vim,
        order: PageReadOrder::RightToLeft,
    };
    window.update(|view, _, cx| view.set_preset(vim, cx));
    app.run_until_parked();
    window.draw();
    let save_failure = |window: &TestAppWindow<SettingsWindow>| {
        window.read(|view, cx| view.model.read(cx).keymap_save_error().map(str::to_owned))
    };
    let failure = save_failure(&window).expect("the write failed");
    assert!(!failure.is_empty());
    // The footer does not claim the file was saved, and names the failure.
    let footer = |window: &TestAppWindow<SettingsWindow>| {
        window.read(|view, cx| (view.saved_line(cx), view.save_failure(cx)))
    };
    let (line, alert) = footer(&window);
    assert!(line.starts_with("Not saved to"), "{line}");
    let alert = alert.expect("an alert");
    // The alert as drawn says it once: what failed, why, and how to retry.
    let drawn = window.update(|view, _, cx| {
        let palette = Palette::new(&view.theme);
        node(view.save_alert(palette, cx).expect("the footer draws it"))
    });
    assert_eq!(drawn.role, Some(Role::Alert));
    assert_eq!(drawn.name, alert);
    for part in ["Could not save the shortcuts", "Choose again to retry"] {
        assert_eq!(alert.matches(part).count(), 1, "{alert}");
    }
    assert!(alert.contains(&failure), "{alert}");
    assert_eq!(preset_of(&window), vim);

    // Choosing the same preset again changes nothing and writes again.
    std::fs::remove_dir(&keymap).unwrap();
    window.update(|view, _, cx| view.set_preset(vim, cx));
    app.run_until_parked();
    window.draw();
    assert_eq!(save_failure(&window), None);
    let text = written_keymap(&keymap);
    assert!(text.contains("PresetInputScheme = \"Vim\""), "{text}");
    let (line, alert) = footer(&window);
    assert!(line.starts_with("Saved to"), "{line}");
    assert_eq!(alert, None);
    drop(directory);
}

#[test]
fn each_preset_group_is_one_tab_stop_that_the_arrows_move_through() {
    use lt_command::{InputScheme, PageReadOrder};
    use lt_input::editor::first_slot;
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    let focused = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, _| {
            (
                view.shortcuts.preset_scheme.is_focused(window),
                view.shortcuts.preset_order.is_focused(window),
            )
        })
    };
    // Tab from the page's tab enters the scheme group, then the order group,
    // then the rows, and Shift+Tab goes back the same way.
    window.update(|view, window, cx| view.tabs[Page::ALL.len()].focus(window, cx));
    window.simulate_keystroke("tab");
    assert_eq!(focused(&mut window), (true, false));
    window.simulate_keystroke("tab");
    assert_eq!(focused(&mut window), (false, true));
    window.simulate_keystroke("tab");
    assert_eq!(focused(&mut window), (false, false));
    window.simulate_keystroke("shift-tab");
    assert_eq!(focused(&mut window), (false, true));
    window.simulate_keystroke("shift-tab");
    assert_eq!(focused(&mut window), (true, false));

    // The arrows choose, wrapping at the ends; Home and End jump.
    let scheme = |window: &TestAppWindow<SettingsWindow>| preset_of(window).scheme;
    let order = |window: &TestAppWindow<SettingsWindow>| preset_of(window).order;
    window.simulate_keystroke("right");
    assert_eq!(scheme(&window), InputScheme::TypeB);
    window.simulate_keystroke("down");
    assert_eq!(scheme(&window), InputScheme::TypeC);
    window.simulate_keystroke("end");
    assert_eq!(scheme(&window), InputScheme::Mpv);
    window.simulate_keystroke("right");
    assert_eq!(
        scheme(&window),
        InputScheme::TypeA,
        "right wraps to the first"
    );
    window.simulate_keystroke("left");
    assert_eq!(scheme(&window), InputScheme::Mpv, "left wraps to the last");
    window.simulate_keystroke("up");
    assert_eq!(scheme(&window), InputScheme::Vim);
    window.simulate_keystroke("home");
    assert_eq!(scheme(&window), InputScheme::TypeA);
    // A key with a modifier, or one the group does not use, is not its own.
    window.simulate_keystroke("ctrl-right");
    window.simulate_keystroke("x");
    assert_eq!(scheme(&window), InputScheme::TypeA);
    assert_eq!(
        notice(&window).as_deref(),
        Some("Preset set to Type A, right to left.")
    );
    // The group stays focused as its choice moves.
    assert_eq!(focused(&mut window), (true, false));

    window.simulate_keystroke("tab");
    assert_eq!(order(&window), PageReadOrder::RightToLeft);
    window.simulate_keystroke("right");
    assert_eq!(order(&window), PageReadOrder::LeftToRight);
    window.simulate_keystroke("end");
    assert_eq!(order(&window), PageReadOrder::LeftToRight);
    window.simulate_keystroke("home");
    assert_eq!(order(&window), PageReadOrder::RightToLeft);
    window.simulate_keystroke("left");
    assert_eq!(order(&window), PageReadOrder::LeftToRight);

    // Enter and Space choose what is chosen again.
    for key in ["enter", "space"] {
        window.simulate_keystroke(key);
        assert_eq!(
            notice(&window).as_deref(),
            Some("The preset is already Type A, left to right."),
            "{key}"
        );
    }
    // The rows follow: in a left-to-right preset the right click turns on.
    assert_eq!(
        bound(&window, first_slot(CommandId::NextPage)),
        ["PageDown", "RightClick"]
    );
}

#[test]
fn a_look_pack_keymap_is_named_on_the_shortcuts_page_while_it_is_on() {
    use lt_settings::native::LookSettings;
    use lt_theme::{Density, OptIn};
    let notice =
        |window: &TestAppWindow<SettingsWindow>| window.read(|view, cx| view.look_pack_notice(cx));
    let mut app = TestApp::new();
    let (_reader, window) = open(&mut app, NativeSettings::default(), None);
    assert_eq!(notice(&window), None);
    for (pack, keymap, named) in [
        (Some("pack"), true, true),
        (Some("pack"), false, false),
        (None, true, false),
    ] {
        let mut app = TestApp::new();
        let settings = NativeSettings {
            look: LookSettings {
                density: Density::Comfortable,
                pack: pack.map(Into::into),
                opt_in: OptIn {
                    keymap,
                    layout: false,
                },
            },
            ..NativeSettings::default()
        };
        let (_reader, mut window) = open(&mut app, settings, None);
        window.update(|view, window, cx| view.select_page(Section::Shortcuts, window, cx));
        window.draw();
        let shown = notice(&window);
        assert_eq!(shown.is_some(), named, "{pack:?} {keymap}");
        if let Some(shown) = shown {
            assert!(shown.contains("Type A"), "{shown}");
        }
    }
}

#[test]
fn a_key_a_pack_would_take_back_survives_a_preset_switch_a_save_and_a_reload() {
    use lt_command::{InputScheme, PageReadOrder, Preset};
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot, keymap_file};
    use lt_settings::native::LookSettings;
    use lt_theme::{Density, OptIn};

    let pack = tempfile::tempdir().unwrap();
    std::fs::write(
        pack.path().join("theme.json"),
        r##"{"name": "Paper", "themes": [
            {"name": "Paper dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();
    std::fs::write(
        pack.path().join("keymap.toml"),
        "schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = [\"F9\"]\n",
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let keymap = directory.path().join("keymap.toml");
    let settings = NativeSettings {
        look: LookSettings {
            density: Density::Comfortable,
            pack: Some(pack.path().to_path_buf()),
            opt_in: OptIn {
                keymap: true,
                layout: false,
            },
        },
        ..NativeSettings::default()
    };
    let mut app = TestApp::new();
    let (reader, mut window) = open(&mut app, settings, None);
    let model = app.read(|cx| SettingsModel::global(cx).unwrap());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&lt_input::Overrides::default()).unwrap();
            model.use_keymap(editor, Some(keymap.clone()), cx);
        });
    });
    window.update(|view, window, cx| view.select_page(Section::Shortcuts, window, cx));
    app.run_until_parked();
    window.draw();
    let zoom = first_slot(CommandId::ZoomIn);
    let runs = |reader: &TestAppWindow<ReaderView>, text: &str| {
        let wanted = trigger(text);
        reader.read(|view, _| {
            view.input()
                .keymap()
                .lookup(&wanted)
                .map(|binding| binding.slot.command)
        })
    };
    // The pack gives zooming in F9, and the pack's keymap is in force.
    assert_eq!(runs(&reader, "F9"), Some(CommandId::ZoomIn));
    assert_eq!(runs(&reader, "Ctrl+WheelUp"), None);

    // The pack's file changes on disk afterwards, or goes: opening a second
    // reader still shares the first reader's loaded snapshot rather than
    // clearing the cached pack keymap.
    let pack_keymap = pack.path().join("keymap.toml");
    let pack_text = std::fs::read_to_string(&pack_keymap).unwrap();
    std::fs::remove_file(&pack_keymap).unwrap();
    let second_look = app.read(|cx| model.read(cx).settings().look.clone());
    let second = reader_with(
        &mut app,
        ReaderOptions {
            look: second_look,
            ..ReaderOptions::default()
        },
    );
    app.run_until_parked();
    assert_eq!(runs(&second, "F9"), Some(CommandId::ZoomIn));

    // The user adds Ctrl+WheelUp, then moves to Modern, which gives it too.
    edit_shortcuts(&mut app, |editor| {
        editor.bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
    });
    assert_eq!(runs(&reader, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    assert_eq!(runs(&second, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    let modern = Preset {
        scheme: InputScheme::Modern,
        order: PageReadOrder::RightToLeft,
    };
    window.update(|view, _, cx| view.set_preset(modern, cx));
    app.run_until_parked();
    assert_eq!(runs(&reader, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    assert_eq!(runs(&second, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    assert_eq!(runs(&reader, "Space"), Some(CommandId::NextPage));
    assert_eq!(current(&window).preset(), modern);
    let row = current(&window).shortcut(zoom);
    assert!(row.modified && row.kept);
    // The row does not call it a change from the preset, which it matches.
    let note = super::shortcuts::row_note(&row);
    assert!(note.contains("matches the preset"), "{note}");
    assert!(!note.contains("Changed from the preset"), "{note}");
    assert!(current(&window).has_changes());
    let plain = current(&window).shortcut(first_slot(CommandId::NextPage));
    assert!(!plain.kept && super::shortcuts::row_note(&plain).ends_with("· Preset"));
    let text = written_keymap(&keymap);
    assert!(text.contains("PresetInputScheme = \"Modern\""), "{text}");
    assert!(text.contains("view.zoom.in"), "{text}");

    // After a restart: the saved file, read again, keeps it.
    let loaded = keymap_file::decode(&text).unwrap();
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.use_keymap(
                ShortcutEditor::new(&loaded).unwrap(),
                Some(keymap.clone()),
                cx,
            );
        });
    });
    app.run_until_parked();
    assert_eq!(runs(&reader, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));

    // A reader opened afterwards, as the application opens one from the saved
    // file, starts with the entry too.
    std::fs::write(&pack_keymap, pack_text).unwrap();
    let look = app.read(|cx| model.read(cx).settings().look.clone());
    let fresh = reader_with(
        &mut app,
        ReaderOptions {
            look,
            input: lt_input::InputRouter::new(
                lt_command::InputSettings {
                    preset: loaded.base,
                    ..lt_command::InputSettings::default()
                },
                &loaded,
            )
            .unwrap(),
            ..ReaderOptions::default()
        },
    );
    app.run_until_parked();
    assert_eq!(runs(&fresh, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    assert_eq!(
        runs(&fresh, "F9"),
        None,
        "the user's list replaced the pack's"
    );

    // Reset gives the slot back to the pack.
    window.update(|view, window, cx| view.reset_shortcut(zoom, window, cx));
    app.run_until_parked();
    assert_eq!(runs(&reader, "Ctrl+WheelUp"), None);
    assert_eq!(runs(&reader, "F9"), Some(CommandId::ZoomIn));
    assert!(!written_keymap(&keymap).contains("view.zoom.in"));
}

#[test]
fn switching_preset_before_an_opted_in_pack_finishes_loading_keeps_personal_choices() {
    use lt_command::{InputScheme, PageReadOrder, Preset};
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot};
    use lt_settings::native::LookSettings;
    use lt_theme::{Density, OptIn};

    let pack = tempfile::tempdir().unwrap();
    std::fs::write(
        pack.path().join("theme.json"),
        r##"{"name": "Paper", "themes": [
            {"name": "Paper dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();
    std::fs::write(
        pack.path().join("keymap.toml"),
        "schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = [\"F9\"]\n",
    )
    .unwrap();
    let settings = NativeSettings {
        look: LookSettings {
            density: Density::Comfortable,
            pack: Some(pack.path().to_path_buf()),
            opt_in: OptIn {
                keymap: true,
                layout: false,
            },
        },
        ..NativeSettings::default()
    };
    let mut app = TestApp::new();
    app.update(gpui_kit::init);
    let model = app.update(|cx| SettingsModel::install(settings.clone(), None, cx));
    assert_eq!(
        app.read(|cx| model.read(cx).pack_keymap_state().clone()),
        super::super::PackKeymap::Pending
    );
    let zoom = first_slot(CommandId::ZoomIn);
    let mut initial = ShortcutEditor::new(&lt_input::Overrides::default()).unwrap();
    initial
        .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
        .unwrap();
    app.update(|cx| {
        model.update(cx, |model, cx| model.use_keymap(initial, None, cx));
    });
    let mut reader_win = reader(&mut app, ReaderOptions::default());
    let root = reader_win.root();
    let model_for_window = model.clone();
    let window =
        app.open_window(move |window, cx| SettingsWindow::new(model_for_window, &root, window, cx));
    // Switch to Modern while the initial pack load is still Pending, before the
    // background `LookPack::open` finishes, then let the load complete.
    let modern = Preset {
        scheme: InputScheme::Modern,
        order: PageReadOrder::RightToLeft,
    };
    let look = settings.look.clone();
    let settings_entity = window.root();
    let model_for_check = model.clone();
    reader_win.update(|view, window, cx| {
        view.set_look(&look, window, cx);
        assert_eq!(
            model_for_check.read(cx).pack_keymap_state(),
            &super::super::PackKeymap::Pending
        );
        settings_entity.update(cx, |settings, cx| settings.set_preset(modern, cx));
    });
    app.run_until_parked();
    let runs = |text: &str| {
        let wanted = trigger(text);
        reader_win.read(|view, _| {
            view.input()
                .keymap()
                .lookup(&wanted)
                .map(|binding| binding.slot.command)
        })
    };
    assert_eq!(runs("Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    assert_eq!(runs("F9"), None);
    assert!(matches!(
        app.read(|cx| model.read(cx).pack_keymap_state().clone()),
        super::super::PackKeymap::Loaded(_)
    ));

    // Toggling Look.ApplyKeymap off clears the pack state and toggling it back
    // on restores the cached Loaded state without hitting disk again.
    let apply_keymap = setting("Look.ApplyKeymap");
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit(apply_keymap, SettingValue::Bool(false), cx)
                .unwrap();
        });
    });
    assert_eq!(
        app.read(|cx| model.read(cx).pack_keymap_state().clone()),
        super::super::PackKeymap::None
    );
    std::fs::remove_file(pack.path().join("keymap.toml")).unwrap();
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit(apply_keymap, SettingValue::Bool(true), cx)
                .unwrap();
        });
    });
    assert!(matches!(
        app.read(|cx| model.read(cx).pack_keymap_state().clone()),
        super::super::PackKeymap::Loaded(_)
    ));

    // A pack path that cannot open starts Pending, then settles to None once
    // the background load fails, so switching preset afterwards prunes normally.
    let missing = pack.path().join("does-not-exist");
    let broken_settings = NativeSettings {
        look: LookSettings {
            density: Density::Comfortable,
            pack: Some(missing.clone()),
            opt_in: OptIn {
                keymap: true,
                layout: false,
            },
        },
        ..NativeSettings::default()
    };
    let mut broken_app = TestApp::new();
    broken_app.update(gpui_kit::init);
    let broken_model =
        broken_app.update(|cx| SettingsModel::install(broken_settings.clone(), None, cx));
    assert_eq!(
        broken_app.read(|cx| broken_model.read(cx).pack_keymap_state().clone()),
        super::super::PackKeymap::Pending
    );
    let mut initial_broken = ShortcutEditor::new(&lt_input::Overrides::default()).unwrap();
    initial_broken
        .bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Refuse)
        .unwrap();
    broken_app.update(|cx| {
        broken_model.update(cx, |model, cx| model.use_keymap(initial_broken, None, cx));
    });
    let first_broken = reader_with(
        &mut broken_app,
        ReaderOptions {
            look: broken_settings.look.clone(),
            ..ReaderOptions::default()
        },
    );
    broken_app.run_until_parked();
    assert_eq!(
        broken_app.read(|cx| broken_model.read(cx).pack_keymap_state().clone()),
        super::super::PackKeymap::None
    );

    // Open Settings and a second reader (initially with no pack) while the
    // model is settled at None, then restore the pack on disk and trigger the
    // second reader's retry without parking: the retry returns the model to
    // Pending so switching preset mid-retry preserves personal ZoomIn over F9.
    let mut recovered = reader(&mut broken_app, ReaderOptions::default());
    let rec_root = first_broken.root();
    let rec_model = broken_model.clone();
    let rec_window = broken_app
        .open_window(move |window, cx| SettingsWindow::new(rec_model, &rec_root, window, cx));
    std::fs::create_dir(&missing).unwrap();
    std::fs::write(
        missing.join("theme.json"),
        r##"{"name": "Recovered", "themes": [
            {"name": "Recovered dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();
    std::fs::write(
        missing.join("keymap.toml"),
        "schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = [\"F9\"]\n",
    )
    .unwrap();
    let retry_look = broken_settings.look;
    let rec_settings_entity = rec_window.root();
    let rec_model_check = broken_model.clone();
    recovered.update(|view, window, cx| {
        view.set_look(&retry_look, window, cx);
        assert_eq!(
            rec_model_check.read(cx).pack_keymap_state(),
            &super::super::PackKeymap::Pending
        );
        rec_settings_entity.update(cx, |settings, cx| settings.set_preset(modern, cx));
    });
    broken_app.run_until_parked();
    let rec_runs = |text: &str| {
        let wanted = trigger(text);
        recovered.read(|view, _| {
            view.input()
                .keymap()
                .lookup(&wanted)
                .map(|binding| binding.slot.command)
        })
    };
    assert_eq!(rec_runs("Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    assert_eq!(rec_runs("F9"), None);
    assert!(matches!(
        broken_app.read(|cx| broken_model.read(cx).pack_keymap_state().clone()),
        super::super::PackKeymap::Loaded(_)
    ));
}

#[test]
fn the_checked_choice_of_the_focused_preset_group_is_the_active_descendant() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    let ringed = |window: &mut TestAppWindow<SettingsWindow>| {
        window.update(|view, window, cx| view.ringed_preset_choices(window, cx))
    };
    assert_eq!(
        ringed(&mut window),
        (None, None),
        "no group has the keyboard"
    );
    window.update(|view, window, cx| view.shortcuts.preset_scheme.focus(window, cx));
    assert_eq!(ringed(&mut window), (Some(0), None));
    // The arrows move the choice, and the ring and the descendant with it.
    window.simulate_keystroke("right");
    assert_eq!(ringed(&mut window), (Some(1), None));
    window.simulate_keystroke("end");
    assert_eq!(ringed(&mut window), (Some(5), None));
    window.update(|view, window, cx| view.shortcuts.preset_order.focus(window, cx));
    assert_eq!(ringed(&mut window), (None, Some(0)));
    window.simulate_keystroke("right");
    assert_eq!(ringed(&mut window), (None, Some(1)));
    // The groups still draw with it.
    window.draw();
}

#[test]
fn an_arrow_in_a_preset_group_brings_it_back_into_view() {
    let mut app = TestApp::new();
    let (_directory, _keymap, _reader, mut window) = shortcuts_window(&mut app);
    smallest(&mut window);
    show(&mut window, SubTab::Keys);
    frame(&mut window);
    for (group, keys) in [
        (Group::Scheme, ["right", "home"]),
        (Group::Order, ["right", "left"]),
    ] {
        window.update(|view, window, cx| group_focus(view, group).focus(window, cx));
        for key in keys {
            // The panel scrolls away while the group keeps the keyboard.
            window.update(|view, _, _| view.scroll.set_offset(point(px(0.0), px(-800.0))));
            frame(&mut window);
            let away = window.update(|view, _, _| {
                let focus = group_focus(view, group);
                view.shortcuts
                    .reveal
                    .bounds_of(&focus)
                    .map(|bounds| bounds.bottom())
                    .is_none_or(|bottom| bottom <= view.scroll.bounds().top())
            });
            assert!(away, "the group left the panel");
            window.simulate_keystroke(key);
            for _ in 0..4 {
                frame(&mut window);
            }
            let (focused, control, panel) = window.update(|view, window, _| {
                let focus = group_focus(view, group);
                (
                    focus.is_focused(window),
                    view.shortcuts.reveal.bounds_of(&focus),
                    view.scroll.bounds(),
                )
            });
            assert!(focused);
            let control = control.expect("laid out");
            assert!(
                control.top() >= panel.top() && control.bottom() <= panel.bottom(),
                "after {key}: {control:?} in {panel:?}"
            );
        }
    }
}

#[test]
fn a_key_a_pack_gives_to_another_command_stays_the_users_after_a_switch() {
    use lt_command::{InputScheme, PageReadOrder, Preset};
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot, keymap_file};
    use lt_settings::native::LookSettings;
    use lt_theme::{Density, OptIn};

    let pack = tempfile::tempdir().unwrap();
    std::fs::write(
        pack.path().join("theme.json"),
        r##"{"name": "Paper", "themes": [
            {"name": "Paper dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();
    // The pack flips on Ctrl+WheelUp, a key Modern gives to zooming in.
    std::fs::write(
        pack.path().join("keymap.toml"),
        "schema_version = 1\n[Shortcuts]\n\"view.flip.horizontal\" = [\"Ctrl+WheelUp\"]\n",
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let keymap = directory.path().join("keymap.toml");
    let settings = NativeSettings {
        look: LookSettings {
            density: Density::Comfortable,
            pack: Some(pack.path().to_path_buf()),
            opt_in: OptIn {
                keymap: true,
                layout: false,
            },
        },
        ..NativeSettings::default()
    };
    let mut app = TestApp::new();
    let (reader, mut window) = open(&mut app, settings, None);
    let model = app.read(|cx| SettingsModel::global(cx).unwrap());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&lt_input::Overrides::default()).unwrap();
            model.use_keymap(editor, Some(keymap.clone()), cx);
        });
    });
    window.update(|view, window, cx| view.select_page(Section::Shortcuts, window, cx));
    app.run_until_parked();
    let zoom = first_slot(CommandId::ZoomIn);
    let runs = |reader: &TestAppWindow<ReaderView>, text: &str| {
        let wanted = trigger(text);
        reader.read(|view, _| {
            view.input()
                .keymap()
                .lookup(&wanted)
                .map(|binding| binding.slot.command)
        })
    };
    assert_eq!(
        runs(&reader, "Ctrl+WheelUp"),
        Some(CommandId::FlipHorizontal)
    );
    edit_shortcuts(&mut app, |editor| {
        editor.bind(zoom, trigger("Ctrl+WheelUp"), Resolution::Reassign)
    });
    assert_eq!(runs(&reader, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));

    let modern = Preset {
        scheme: InputScheme::Modern,
        order: PageReadOrder::RightToLeft,
    };
    window.update(|view, _, cx| view.set_preset(modern, cx));
    app.run_until_parked();
    assert_eq!(runs(&reader, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
    let text = written_keymap(&keymap);
    assert!(text.contains("view.zoom.in"), "{text}");

    // A reader opened from the saved file zooms too.
    let loaded = keymap_file::decode(&text).unwrap();
    let look = app.read(|cx| model.read(cx).settings().look.clone());
    let fresh = reader_with(
        &mut app,
        ReaderOptions {
            look,
            input: lt_input::InputRouter::new(
                lt_command::InputSettings {
                    preset: loaded.base,
                    ..lt_command::InputSettings::default()
                },
                &loaded,
            )
            .unwrap(),
            ..ReaderOptions::default()
        },
    );
    app.run_until_parked();
    assert_eq!(runs(&fresh, "Ctrl+WheelUp"), Some(CommandId::ZoomIn));
}
