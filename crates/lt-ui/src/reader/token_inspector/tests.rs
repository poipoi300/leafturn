//! Issue #170: the token inspector opens from its command, describes the part
//! of the chrome under the pointer or chosen with the arrows, and gives the
//! keyboard back on Escape.

use std::{num::NonZeroUsize, sync::Arc};

use gpui_kit::{Bounds, TestApp, TestAppWindow, WindowBounds, WindowOptions, point, size};
use lt_command::CommandId;
use lt_theme::{CHECK, CanvasColors, CustomBackground, LookPack, ThemeSet};

use super::*;
use crate::reader::{
    ReaderOptions,
    tests::listed,
    theme::{Choice, chrome_contrast},
};

fn open(app: &mut TestApp) -> TestAppWindow<ReaderView> {
    let window = app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(1024.0), px(640.0)),
            ))),
            ..WindowOptions::default()
        },
        |window, cx| {
            ReaderView::with_loader(
                "Inspector".into(),
                ReaderOptions::default(),
                || Ok((NonZeroUsize::new(3).unwrap(), listed(3))),
                window,
                cx,
            )
        },
    );
    app.run_until_parked();
    window
}

fn toggle(window: &mut TestAppWindow<ReaderView>) {
    window.update(|view, window, cx| {
        let command = CommandId::TokenInspector.spec().invocation(None).unwrap();
        assert!(view.dispatch_registered(command, window, cx));
    });
}

fn region(window: &TestAppWindow<ReaderView>) -> Region {
    window.read(|view, _| view.inspector.region)
}

fn probe(window: &mut TestAppWindow<ReaderView>, region: Region) -> Bounds<Pixels> {
    window.draw();
    window.read(|view, _| view.inspector.probes.bounds(region).unwrap())
}

#[test]
fn the_inspector_opens_from_its_command_and_escape_gives_the_keyboard_back() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    // The keyboard is on the theme toggle's Light choice.
    window.update(|view, window, cx| {
        view.appearance.toolbar_focus()[1].focus(window, cx);
        let state = view.command_state(window, cx);
        assert_eq!(
            CommandId::TokenInspector.spec().checked(&state),
            Some(false)
        );
    });
    toggle(&mut window);
    window.update(|view, window, cx| {
        assert!(view.inspector.is_open());
        assert!(view.inspector.focus.is_focused(window));
        let state = view.command_state(window, cx);
        assert!(state.window.unwrap().token_inspector);
        assert_eq!(
            CommandId::TokenInspector.spec().checked(&state),
            Some(true),
            "the palette marks it open"
        );
    });
    window.draw();
    window.simulate_keystroke("escape");
    window.update(|view, window, _| {
        assert!(!view.inspector.is_open());
        assert!(view.appearance.toolbar_focus()[1].is_focused(window));
    });

    // The command closes it too, and with nothing focused before, the
    // keyboard goes to the page.
    window.update(|_, window, cx| window.blur(cx));
    toggle(&mut window);
    toggle(&mut window);
    window.update(|view, window, _| {
        assert!(!view.inspector.is_open());
        assert!(view.focus.is_focused(window));
    });
}

#[test]
fn closing_the_inspector_after_its_panel_closed_gives_the_keyboard_to_the_page() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_keystroke("p");
    window.draw();
    window.update(|view, window, _| {
        assert!(view.page_list.open);
        assert!(view.page_list.focus.is_focused(window));
    });
    toggle(&mut window);
    window.draw();
    // `P` closes the page list the inspector would give the keyboard back to.
    window.simulate_keystroke("p");
    window.draw();
    window.read(|view, _| {
        assert!(view.inspector.is_open());
        assert!(!view.page_list.open);
    });
    toggle(&mut window);
    window.update(|view, window, _| {
        assert!(!view.inspector.is_open());
        assert!(!view.page_list.focus.is_focused(window));
        assert!(view.focus.is_focused(window));
    });
}

#[test]
fn pointing_at_a_part_describes_it_and_the_arrows_step_through_the_rest() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    toggle(&mut window);
    let toggle_bounds = probe(&mut window, Region::ThemeToggle);
    let toolbar = probe(&mut window, Region::Toolbar);
    let canvas = probe(&mut window, Region::Canvas);
    let panel = probe(&mut window, Region::Inspector);
    let slider = probe(&mut window, Region::PageSlider);

    window.simulate_mouse_move(toggle_bounds.center());
    assert_eq!(region(&window), Region::ThemeToggle);
    window.simulate_mouse_move(point(toolbar.left() + px(12.0), toolbar.center().y));
    assert_eq!(region(&window), Region::Toolbar);
    let open_canvas = point(canvas.right() - px(24.0), canvas.center().y);
    assert!(!panel.contains(&open_canvas));
    window.simulate_mouse_move(open_canvas);
    assert_eq!(region(&window), Region::Canvas);
    window.simulate_mouse_move(slider.center());
    assert_eq!(region(&window), Region::PageSlider);
    // The inspector itself describes nothing, so the last part stays.
    window.simulate_mouse_move(panel.center());
    assert_eq!(region(&window), Region::PageSlider);

    // The page list joins the parts once it is open.
    window.update(|view, window, cx| {
        view.inspector.region = Region::Canvas;
        view.inspector.focus.focus(window, cx);
    });
    window.draw();
    window.simulate_keystroke("down");
    assert_eq!(region(&window), Region::Toolbar);
    window.simulate_keystroke("down");
    assert_eq!(region(&window), Region::ThemeToggle);
    window.simulate_keystroke("down");
    assert_eq!(region(&window), Region::PageSlider);
    window.simulate_keystroke("up");
    assert_eq!(region(&window), Region::ThemeToggle);
    window.update(|view, _, _| view.inspector.region = Region::Canvas);
    window.simulate_keystroke("up");
    assert_eq!(
        region(&window),
        Region::PageSlider,
        "up from the first wraps"
    );
    // Other keys reach the reader: the page list opens and can be described.
    window.simulate_keystroke("p");
    window.draw();
    window.update(|view, window, cx| view.inspector.focus.focus(window, cx));
    window.simulate_keystroke("down");
    assert_eq!(region(&window), Region::Canvas, "down from the last wraps");
    let list = probe(&mut window, Region::PageList);
    window.simulate_mouse_move(list.center());
    assert_eq!(region(&window), Region::PageList);
}

/// A theme set whose lines the report can name.
const PAPER: &str = r##"{
  "name": "Paper",
  "themes": [{
    "name": "Paper",
    "colors": {"background": "#F4F1EA", "foreground": "#2B2A27"},
    "palette": {"Ink": "#2B2A27"},
    "leafturn": {
      "osd.foreground": "$palette.Ink"
    }
  }]
}"##;

fn paper() -> ThemeOrigin {
    ThemeOrigin {
        set: Arc::new(ThemeSet::load(PAPER.as_bytes()).unwrap()),
        index: 0,
        file: "paper.json".into(),
    }
}

#[test]
fn hovering_the_toolbar_reports_the_icon_colours_it_paints() {
    let folder = tempfile::tempdir().unwrap();
    let icons = folder.path().join("icons");
    std::fs::create_dir(&icons).unwrap();
    std::fs::write(folder.path().join("theme.json"), PAPER).unwrap();
    std::fs::write(
        icons.join("icons.json"),
        r#"{"icons": {
            "system": {"file": "dot.svg", "tint": "list.focus.border"},
            "light": {"file": "dot.svg", "tint": "list.current.indicator"},
            "dark": {"file": "dot.svg", "tint": "list.focus.border"},
            "settings": {"file": "dot.svg", "tint": "list.hover.background"}
        }}"#,
    )
    .unwrap();
    std::fs::write(
        icons.join("dot.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>"#,
    )
    .unwrap();
    let pack = Arc::new(LookPack::open(folder.path()).unwrap());
    assert!(pack.diagnostics().is_empty());
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.update(|view, window, cx| {
        view.appearance.adopt_look(Some(pack), window, cx);
        assert_eq!(view.appearance.choice, Choice::Dark);
    });
    toggle(&mut window);

    let bounds = probe(&mut window, Region::ThemeToggle);
    window.simulate_mouse_move(bounds.center());
    window.read(|view, _| {
        assert_eq!(view.inspector.region, Region::ThemeToggle);
        let inputs = Inputs::of(&view.appearance);
        let swatches = describe(view.inspector.region, &inputs);
        let theme = inputs.origin.theme();
        let surface = theme.osd_over(inputs.canvas);
        let checked_tile = over(theme.color(ColorToken::OsdForeground), surface);
        for (role, token) in [
            ("System theme", ColorToken::ListFocusBorder),
            ("Light theme", ColorToken::ListCurrentIndicator),
            ("Dark theme", ColorToken::OsdBackground),
        ] {
            let swatch = swatches.iter().find(|swatch| swatch.role == role).unwrap();
            let color = theme.color(token);
            let (painted, base) = if token == ColorToken::OsdBackground {
                (surface, checked_tile)
            } else {
                (over(color, surface), surface)
            };
            assert_eq!(swatch.token, Some(token), "{role}");
            assert_eq!(swatch.source, source(token, inputs.origin), "{role}");
            assert_eq!(swatch.color, color, "{role}");
            assert_eq!(swatch.painted, painted, "{role}");
            assert_eq!(
                swatch.contrast,
                Some((contrast(painted, base), 3.0)),
                "{role}"
            );
        }
        assert!(swatches.iter().all(|swatch| swatch.role != "Theme file"));
    });

    let bounds = probe(&mut window, Region::Toolbar);
    window.simulate_mouse_move(point(bounds.left() + px(12.0), bounds.center().y));
    window.read(|view, _| {
        assert_eq!(view.inspector.region, Region::Toolbar);
        let swatches = describe(view.inspector.region, &Inputs::of(&view.appearance));
        let settings = swatches
            .iter()
            .find(|swatch| swatch.role == "Settings icon");
        assert_eq!(
            settings.and_then(|swatch| swatch.token),
            Some(ColorToken::ListHoverBackground)
        );
    });
}

fn inputs<'a>(
    origin: &'a ThemeOrigin,
    mode: BackgroundMode,
    custom: &'a CustomBackground,
    failure: Option<&'a str>,
) -> Inputs<'a> {
    let colors = CanvasColors {
        custom: custom.clone(),
        ..CanvasColors::default()
    };
    Inputs {
        origin,
        mode,
        canvas: origin.theme().canvas(mode, &colors),
        custom: (custom, failure),
        theme_icons: [Choice::System, Choice::Light, Choice::Dark]
            .into_iter()
            .map(|choice| (choice, ColorToken::OsdForeground))
            .collect(),
        theme_choice: Choice::Dark,
        settings_tint: ColorToken::OsdForeground,
    }
}

#[test]
fn each_token_is_traced_to_its_line_through_its_references() {
    let origin = paper();
    assert_eq!(
        source(ColorToken::OsdForeground, &origin),
        "$palette.Ink (paper.json:8) → palette.Ink = #2B2A27 (paper.json:6)"
    );
    assert_eq!(
        source(ColorToken::ViewerBackground, &origin),
        "colors.background = #F4F1EA (paper.json:5)"
    );
    // A token the file leaves out is Leafturn's default, which may follow
    // the file's own tokens.
    let border = source(ColorToken::ListFocusBorder, &origin);
    assert!(border.contains("(Leafturn default)"), "{border}");
    // The bundled themes name their file.
    let dark = crate::reader::theme::built_in_origin(Choice::Dark, false).unwrap();
    let bundled = source(ColorToken::OsdForeground, &dark);
    assert!(
        bundled.contains(crate::reader::theme::BUILT_IN_FILE),
        "{bundled}"
    );
}

#[test]
fn every_canvas_reports_its_own_colours() {
    let origin = paper();
    let plain = CustomBackground::default();
    let roles = |mode, custom: &CustomBackground, failure| {
        describe(Region::Canvas, &inputs(&origin, mode, custom, failure))
            .into_iter()
            .map(|swatch| (swatch.role, swatch.token, swatch.color))
            .collect::<Vec<_>>()
    };
    let canvas = origin.theme().color(ColorToken::ViewerBackground);
    let surface = Some(ColorToken::OsdBackground);
    let osd = origin.theme().color(ColorToken::OsdBackground);
    assert_eq!(
        roles(BackgroundMode::Themed, &plain, None),
        [
            ("Canvas", Some(ColorToken::ViewerBackground), canvas),
            ("Status surface", surface, osd)
        ]
    );
    assert_eq!(
        roles(BackgroundMode::Check, &plain, None)[..2],
        [
            ("Even squares", None, CHECK.even),
            ("Odd squares", None, CHECK.odd)
        ]
    );
    let black = describe(
        Region::Canvas,
        &inputs(&origin, BackgroundMode::Black, &plain, None),
    );
    assert_eq!(black[0].source, "Settings: Background.BlackColor");
    let white = describe(
        Region::Canvas,
        &inputs(&origin, BackgroundMode::White, &plain, None),
    );
    assert_eq!(white[0].source, "Settings: Background.WhiteColor");
    let auto = describe(
        Region::Canvas,
        &inputs(&origin, BackgroundMode::Auto, &plain, None),
    );
    assert!(auto[0].source.starts_with("Auto"));
    // The custom canvas names its image, and why it did not load.
    let tiled = CustomBackground {
        brush: BrushType::ImageTile,
        image: Some("/pictures/paper.png".into()),
        ..CustomBackground::default()
    };
    let custom = describe(
        Region::Canvas,
        &inputs(&origin, BackgroundMode::Custom, &tiled, None),
    );
    assert_eq!(custom[0].role, "Custom colour");
    assert!(
        custom[1].source.contains("paper.png"),
        "{}",
        custom[1].source
    );
    let failed = describe(
        Region::Canvas,
        &inputs(
            &origin,
            BackgroundMode::Custom,
            &tiled,
            Some("no such file"),
        ),
    );
    assert!(
        failed[1].source.contains("did not load"),
        "{}",
        failed[1].source
    );
    let unset = CustomBackground {
        image: None,
        ..tiled
    };
    let unset = describe(
        Region::Canvas,
        &inputs(&origin, BackgroundMode::Custom, &unset, None),
    );
    assert!(unset[1].source.contains("no image chosen"));
    let nothing = inputs(&origin, BackgroundMode::Themed, &plain, None);
    assert!(describe(Region::Inspector, &nothing).is_empty());
}

#[test]
fn a_swatch_reads_out_its_colours_token_and_verdict() {
    let passing = Swatch {
        role: "Text",
        token: Some(ColorToken::OsdForeground),
        color: [0x2B, 0x2A, 0x27, 0x80],
        painted: [0x90, 0x8D, 0x88, 0xFF],
        contrast: Some((4.6, 4.5)),
        source: String::new(),
    };
    assert_eq!(passing.passes(), Some(true));
    assert_eq!(
        passing.line(),
        "Text: #2B2A2780, painted #908D88, osd.foreground, contrast 4.60:1 passes 4.5:1"
    );
    let failing = Swatch {
        contrast: Some((2.0, 3.0)),
        painted: passing.color,
        ..passing.clone()
    };
    assert_eq!(failing.passes(), Some(false));
    assert!(failing.line().ends_with("contrast 2.00:1 fails 3:1"));
    let decorative = Swatch {
        contrast: None,
        token: None,
        ..passing
    };
    assert_eq!(decorative.passes(), None);
    assert!(!decorative.line().contains("contrast"));
}

#[test]
fn the_built_in_themes_pass_every_pair_the_inspector_checks() {
    let plain = CustomBackground::default();
    for (name, choice) in chrome_contrast::BUILT_INS {
        let origin = crate::reader::theme::built_in_origin(choice, false).unwrap();
        for mode in [
            BackgroundMode::Themed,
            BackgroundMode::Black,
            BackgroundMode::White,
            BackgroundMode::Check,
            BackgroundMode::CheckDark,
        ] {
            for region in Region::ORDER {
                for swatch in describe(region, &inputs(&origin, mode, &plain, None)) {
                    assert_ne!(
                        swatch.passes(),
                        Some(false),
                        "{name} on {mode:?}, {}: {}",
                        region.name(),
                        swatch.line()
                    );
                }
            }
        }
    }
}

#[test]
fn the_panel_lists_a_look_packs_problems() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("theme.json"), PAPER).unwrap();
    std::fs::create_dir(folder.path().join("icons")).unwrap();
    std::fs::write(
        folder.path().join("icons/settings.svg"),
        "<svg><script>alert(1)</script></svg>",
    )
    .unwrap();
    let pack = Arc::new(LookPack::open(folder.path()).unwrap());
    assert!(!pack.diagnostics().is_empty());
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.update(|view, window, cx| {
        view.appearance.adopt_look(Some(pack), window, cx);
        // Without a dark variant the pack leaves the dark theme built in.
        assert_eq!(
            view.appearance.origin.file,
            crate::reader::theme::BUILT_IN_FILE
        );
    });
    toggle(&mut window);
    for part in Region::ORDER {
        window.update(|view, _, cx| {
            view.inspector.region = part;
            cx.notify();
        });
        window.draw();
    }
    window.read(|view, _| assert!(view.appearance.look_pack().is_some()));
}
