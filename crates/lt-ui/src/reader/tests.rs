use super::*;

use gpui_kit::{
    KeyDownEvent, KeyUpEvent, Keystroke, TestApp, TestAppWindow, Toggled, WindowAppearance,
};
use lt_command::{Background, CommandId, InputSettings, Preset, resolve_neeview};
use lt_core::{
    book_setting::ReadOrder,
    page_order::{PageGeneration, PageHandle, PageOrder},
    pyramid::{Pyramid, TileGrid},
    spread::{Half, PagePortion},
};
use lt_input::{Assignment, Slot};
use lt_raster::source::{Pattern, TestCard};
use lt_theme::BackgroundMode;
use std::{
    borrow::Cow,
    fs,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// A keymap that flips horizontally on Q. The preset gives the command no key,
/// because every NeeView preset gives H to the history panel.
fn flip_on_q() -> InputRouter {
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        Slot {
            command: CommandId::FlipHorizontal,
            variant: 0,
        },
        vec![Assignment {
            trigger: "Q".parse().unwrap(),
            argument: None,
        }],
    );
    InputRouter::new(InputSettings::default(), &overrides).unwrap()
}

pub(super) fn page(index: usize) -> LoadedPage {
    picture(index, 400, 560)
}

pub(crate) fn picture(index: usize, width: u32, height: u32) -> LoadedPage {
    LoadedPage {
        animation: None,
        video: None,
        vector: None,
        pixel_aspect: 1.0,
        name: format!("page {index}"),
        sprites: Arc::new(TestCard::new(
            Pyramid::new(width, height, TileGrid::DEFAULT),
            Pattern::Scene,
            Duration::ZERO,
        )),
    }
}

pub(super) fn indices(view: &ReaderView) -> Vec<usize> {
    view.visible
        .iter()
        .flatten()
        .map(|p| p.placement.index)
        .collect()
}

/// A book of `count` pages that lists them, so the page list, the slider and
/// the filmstrip have a book to show.
pub(super) fn listed(count: u32) -> impl PageLoader {
    struct Listed(PageOrder);

    impl PageListing for Listed {
        fn order(&self) -> &PageOrder {
            &self.0
        }

        fn label(&self, _: PageHandle) -> Option<Cow<'_, str>> {
            Some("page".into())
        }
    }

    struct Book(Arc<Listed>);

    impl PageLoader for Book {
        fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
            Ok(page(index))
        }

        fn listing(&self) -> Option<Arc<dyn PageListing>> {
            Some(self.0.clone())
        }
    }

    let generation = PageGeneration::fresh();
    Book(Arc::new(Listed(PageOrder::new(
        generation,
        (0..count).collect(),
    ))))
}

/// Hides the page slider, for pixel tests that measure the page against the
/// whole height below the toolbar.
fn without_slider(mut view: ReaderView) -> ReaderView {
    view.page_slider.visible = false;
    view
}

#[test]
fn save_as_shortcut_captures_the_reader_and_can_be_cancelled() {
    let mut app = TestApp::new();
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || {
                Ok((2.try_into().unwrap(), |index| {
                    Ok(picture(index, if index == 0 { 400 } else { 240 }, 560))
                }))
            },
            window,
            cx,
        )
    });
    window.draw();
    let save_key = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    let directory = tempfile::tempdir().unwrap();
    window.simulate_keystroke(save_key);
    assert!(app.did_prompt_for_new_path());
    app.simulate_new_path_selection(|_| None);
    app.run_until_parked();
    assert!(!app.did_prompt_for_new_path());
    assert_eq!(directory.path().read_dir().unwrap().count(), 0);

    window.simulate_keystroke(save_key);
    assert!(app.did_prompt_for_new_path());
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [1]));
    let destination = directory.path().join("chosen..page.png");
    app.simulate_new_path_selection(|_| Some(destination.clone()));
    app.run_until_parked();
    // The page is taken once the path is picked, and the one the dialog
    // suggested a name for is no longer shown.
    assert!(!destination.exists());
    window.draw();
    window.simulate_keystroke(save_key);
    app.simulate_new_path_selection(|_| Some(destination.clone()));
    app.run_until_parked();
    let output = image::open(&destination).unwrap();
    assert_eq!((output.width(), output.height()), (240, 560));
    let original = fs::read(&destination).unwrap();
    window.draw();
    window.simulate_keystroke(save_key);
    app.simulate_new_path_selection(|_| Some(destination.clone()));
    app.run_until_parked();
    assert_eq!(fs::read(destination).unwrap(), original);

    window.draw();
    window.simulate_keystroke("ctrl-shift-p");
    window.draw();
    window.simulate_input("save view as");
    window.simulate_keystroke("enter");
    assert!(app.did_prompt_for_new_path());
    let destination = directory.path().join("chosen-view.webp");
    app.simulate_new_path_selection(|_| Some(destination.clone()));
    app.run_until_parked();
    let output = image::open(destination).unwrap();
    assert!(output.width() > 0 && output.height() > 0);

    window.simulate_keystroke(save_key);
    let destination = directory.path().join("page.JPEG");
    app.simulate_new_path_selection(|_| Some(destination.clone()));
    app.run_until_parked();
    let saved = fs::read(destination).unwrap();
    assert_eq!(
        image::guess_format(&saved).unwrap(),
        image::ImageFormat::Jpeg
    );
    let output = image::load_from_memory(&saved).unwrap();
    assert_eq!((output.width(), output.height()), (240, 560));

    window.simulate_keystroke(save_key);
    let unsupported = directory.path().join("page.gif");
    app.simulate_new_path_selection(|_| Some(unsupported.clone()));
    app.run_until_parked();
    assert!(!unsupported.exists());
    assert_eq!(directory.path().read_dir().unwrap().count(), 3);
}

#[test]
fn save_page_declines_previews_but_does_not_require_an_on_screen_view() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Preview".into(),
            ReaderOptions {
                transforms: TransformPreferences {
                    movement: lt_core::pan_zoom::MovementConstraint::None,
                    ..TransformPreferences::default()
                },
                ..ReaderOptions::default()
            },
            || Ok((NonZeroUsize::MIN, |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    struct Vector;
    impl crate::reader::vector::PageVector for Vector {
        fn intrinsic_size(&self) -> (u32, u32) {
            (800, 1120)
        }
        fn job(
            &self,
            _: u32,
            _: Option<crate::reader::DecodeCredit>,
            _: lt_sched::still::Limits,
        ) -> Result<crate::reader::decode::DecodeJob, String> {
            Err("the preview stays".into())
        }
    }
    window.update(|view, _, _| {
        let page = view.visible[0].as_mut().unwrap();
        // An SVG preview: its sprites are smaller than its intrinsic size.
        page.detail_size = Some((800, 1120));
        page.vector_source = Some(Arc::new(Vector));
    });
    window.draw();
    let page = CommandId::ExportImageAs;
    let view = CommandId::ExportViewAs;
    window.read(|reader, _| {
        assert!(!reader.can_save_image(page));
        assert!(reader.can_save_image(view));
    });
    window.update(|reader, window, cx| {
        let invocation = page.spec().invocation(None).unwrap();
        assert!(!reader.dispatch_registered(invocation, window, cx));
        // A vector raster re-rendered above its intrinsic size.
        reader.visible[0].as_mut().unwrap().detail_size = Some((200, 280));
    });
    window.draw();
    window.update(|reader, _, _| {
        assert!(reader.can_save_image(page));
        reader.visible[0].as_mut().unwrap().detail_size = None;
        reader.transforms.pan_zoom.detach();
        reader.transforms.manual = reader
            .transforms
            .manual
            .with_offset(Point::new(10_000.0, 0.0));
    });
    assert!(!app.did_prompt_for_new_path());
    window.draw();
    window.read(|reader, _| {
        assert!(reader.can_save_image(page));
        assert!(!reader.can_save_image(view));
    });

    // A command waits for the next paint before a save captures its result.
    window.update(|reader, window, cx| {
        let rotate = CommandId::RotateRight.spec().invocation(None).unwrap();
        assert!(reader.dispatch_registered(rotate, window, cx));
        assert!(!reader.can_save_image(page));
    });
    window.draw();
    window.read(|reader, _| assert!(reader.can_save_image(page)));
}

#[test]
fn keys_turn_single_pages_and_stop_at_book_ends() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || Ok((2.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(view.status.is_none());
    });
    window.simulate_keystrokes("pageup pagedown pagedown escape");
    window.read(|view, _| assert_eq!(indices(view), [1]));
    window.simulate_keystroke("pageup");
    window.read(|view, _| assert_eq!(indices(view), [0]));
}

#[test]
fn registered_jump_uses_one_based_positions_and_keeps_book_bounds() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || Ok((4.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    let jump = |number| {
        CommandId::JumpPage
            .spec()
            .invocation(Some(Argument::PageNumber(number)))
            .unwrap()
    };
    window.update(|view, window, cx| {
        assert!(!view.dispatch_jump(sort_invocation(CommandId::TogglePageSort), window, cx));
        assert!(!view.dispatch_jump(jump(0), window, cx));
        assert!(view.dispatch_jump(jump(4), window, cx));
    });
    window.update(|view, window, cx| {
        assert_eq!(indices(view), [3]);
        assert!(view.dispatch_jump(jump(2), window, cx));
    });
    window.update(|view, window, cx| {
        assert_eq!(indices(view), [1]);
        assert!(view.dispatch_jump(jump(5), window, cx));
    });
    window.read(|view, _| assert_eq!(indices(view), [1]));
}

#[test]
fn facing_toggle_and_shift_arrows_build_the_requested_spread() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || Ok((5.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.read(|view, cx| {
        assert_eq!(
            view.visible_page(0).unwrap().model.read(cx).settings(),
            PageSettings::default(),
        );
    });
    window.simulate_keystroke("s");
    window.update(|view, window, cx| {
        let pages = [0, 1].map(|slot| view.visible_page(slot).unwrap().model.clone());
        view.select_theme(ThemeSource::Light, window, cx);
        assert!(view.dispatch_background(background("SetBackgroundWhite"), cx));
        assert_eq!(
            view.appearance.theme.background(view.appearance.background),
            [255; 4]
        );
        assert_eq!(
            [0, 1].map(|slot| view.visible_page(slot).unwrap().model.clone()),
            pages,
        );
    });
    window.read(|view, cx| {
        assert_eq!(indices(view), [1, 0]);
        let solo = PageSettings::default();
        for page in view.visible.iter().flatten() {
            let settings = page.model.read(cx).settings();
            assert_eq!(settings.cpu_bytes, solo.cpu_bytes / 2);
            assert_eq!(settings.max_in_flight, solo.max_in_flight / 2);
            // The atlas cap is shared, not halved per page: the pages of a
            // facing view split their window's part of it.
            assert_eq!(settings.atlas_bytes, solo.atlas_bytes);
            assert_eq!(
                page.atlas.borrow().share_bytes(),
                Some(AtlasLimits::DEFAULT.tracked_bytes / 2)
            );
        }
    });
    window.simulate_keystroke("pagedown");
    let retained = window.read(|view, _| {
        assert_eq!(indices(view), [3, 2]);
        view.visible_page(1).unwrap().model.clone()
    });
    window.simulate_keystroke("shift-pageup");
    window.read(|view, _| {
        assert_eq!(indices(view), [2, 1]);
        assert_eq!(view.visible_page(0).unwrap().model, retained);
    });
    window.simulate_keystroke("shift-pagedown");
    window.read(|view, _| assert_eq!(indices(view), [3, 2]));
    window.simulate_keystroke("s");
    window.read(|view, _| assert_eq!(indices(view), [2]));
}

fn set_background(color: Background) -> Invocation {
    CommandId::SetBackground
        .spec()
        .invocation(Some(Argument::Background(color)))
        .unwrap()
}

fn background(name: &str) -> Invocation {
    resolve_neeview(name)
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap()
}

#[test]
fn a_rejected_theme_exposes_its_diagnostic_to_assistive_technology() {
    use gpui_kit::Element as _;

    let error = "Theme reader.json5: unexpected end of input";
    let alert = theme_diagnostic(error, gpui_kit::white(), gpui_kit::black()).into_element();
    assert_eq!(alert.a11y_role(), Some(Role::Alert));
    let mut node = Default::default();
    alert.write_a11y_info(&mut node);
    assert_eq!(
        node.label(),
        Some("Theme reader.json5: unexpected end of input · Kept the last valid theme")
    );
}

#[test]
fn the_plugin_banner_stays_until_cleared_and_is_announced_as_status() {
    use gpui_kit::Element as _;

    let text = "Unsigned plugins are running: Netpbm (org.example.netpbm, Unsigned Wasm)";
    let strip =
        plugin_banner(text.into(), gpui_kit::white(), gpui_kit::black(), 40.0).into_element();
    assert_eq!(strip.a11y_role(), Some(Role::Status));
    let mut node = Default::default();
    strip.write_a11y_info(&mut node);
    assert_eq!(node.label(), Some(text));

    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Missing".into(),
            || Err::<(NonZeroUsize, fn(usize) -> PageResult), _>("could not open".into()),
            window,
            cx,
        )
    });
    window.read(|view, _| assert_eq!(view.plugin_banner(), None));
    window.update(|view, _, cx| view.set_plugin_banner(Some(text.into()), cx));
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(view.plugin_banner(), Some(text)));
    window.update(|view, _, cx| view.set_plugin_banner(None, cx));
    window.read(|view, _| assert_eq!(view.plugin_banner(), None));
}

fn activate_focused(window: &mut TestAppWindow<ReaderView>) {
    window.simulate_keystroke("enter");
    window.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
}

fn await_theme(window: &mut TestAppWindow<ReaderView>, check: impl Fn(&ReaderView) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !window.update(|view, _, _| check(view)) {
        assert!(
            Instant::now() < deadline,
            "watcher did not publish the expected theme state"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn theme_hot_reload_keeps_the_last_valid_theme_and_reader_position() {
    use theme::Choice;

    const FIRST: &str = r##"{themes: [{colors: {background: "#111c25", foreground: "white"}}]}"##;
    const EDIT: &str = r##"{themes: [{colors: {background: "#5d3142", foreground: "white"}}]}"##;
    const RECOVERED: &str =
        r##"{themes: [{colors: {background: "#224031", foreground: "white"}}]}"##;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reader.json5");
    fs::write(&path, FIRST).unwrap();
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || Ok((5.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.simulate_keystrokes("s pagedown");
    let position = window.read(|view, _| indices(view));
    assert_eq!(position, [3, 2]);
    let models = window.read(|view, _| {
        view.visible
            .iter()
            .flatten()
            .map(|page| page.model.clone())
            .collect::<Vec<_>>()
    });
    window.read(|view, _| {
        assert_eq!(view.appearance.choice, Choice::Dark);
        assert_eq!(
            view.appearance.theme.background(BackgroundMode::Themed),
            [18, 20, 23, 255]
        );
    });
    window.simulate_keystrokes("tab tab");
    window.update(|view, window, cx| {
        assert!(
            view.appearance
                .theme_focus(Choice::Light)
                .is_focused(window)
        );
        assert!(window.last_input_was_keyboard());
        assert_eq!(view.transition(cx), Duration::from_millis(100));
        cx.set_reduce_motion(true);
        assert_eq!(view.transition(cx), Duration::ZERO);
    });
    activate_focused(&mut window);
    window.read(|view, _| {
        assert_eq!(view.appearance.choice, Choice::Light);
        assert_eq!(
            view.appearance.theme.background(BackgroundMode::Themed),
            [226, 228, 231, 255]
        );
    });
    // The toolbar holds no canvas buttons; the registered command picks one.
    window.update(|view, _, cx| {
        for (color, mode) in [
            (Background::Black, BackgroundMode::Black),
            (Background::White, BackgroundMode::White),
            (Background::Auto, BackgroundMode::Auto),
            (Background::Themed, BackgroundMode::Themed),
        ] {
            assert!(view.dispatch_background(set_background(color), cx));
            assert_eq!(view.appearance.background, mode);
        }
    });
    window.update(|view, window, cx| {
        for (name, color) in [
            ("SetBackgroundBlack", [0, 0, 0, 255]),
            ("SetBackgroundWhite", [255; 4]),
        ] {
            assert!(view.dispatch_background(background(name), cx));
            assert_eq!(
                view.appearance.theme.background(view.appearance.background),
                color
            );
        }
        assert!(
            !view.dispatch_background(CommandId::NextPage.spec().invocation(None).unwrap(), cx)
        );
        view.select_theme(ThemeSource::File(path.clone()), window, cx);
    });

    let canvas = |view: &ReaderView| view.appearance.theme.background(BackgroundMode::Themed);
    await_theme(&mut window, |view| canvas(view) == [17, 28, 37, 255]);
    fs::write(&path, EDIT).unwrap();
    await_theme(&mut window, |view| canvas(view) == [93, 49, 66, 255]);
    fs::write(&path, "{themes:").unwrap();
    await_theme(&mut window, |view| view.appearance.diagnostic.is_some());
    window.read(|view, _| {
        assert_eq!(canvas(view), [93, 49, 66, 255]);
        assert!(
            view.appearance
                .diagnostic
                .as_ref()
                .unwrap()
                .contains("reader.json5")
        );
    });

    let replacement = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
    fs::write(replacement.path(), RECOVERED).unwrap();
    replacement.persist(&path).unwrap();
    await_theme(&mut window, |view| {
        canvas(view) == [34, 64, 49, 255] && view.appearance.diagnostic.is_none()
    });
    window.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::White));
    window.simulate_keystroke("ctrl-alt-shift-t");
    window.update(|view, _, cx| {
        assert_eq!(view.appearance.choice, Choice::Safe);
        assert_eq!(view.appearance.background, BackgroundMode::Themed);
        assert_eq!(canvas(view), [0, 0, 0, 255]);
        cx.set_reduce_motion(false);
        assert_eq!(view.transition(cx), Duration::ZERO);
    });
    fs::write(&path, FIRST).unwrap();
    window.read(|view, _| {
        assert_eq!(indices(view), position);
        assert_eq!(
            view.visible
                .iter()
                .flatten()
                .map(|page| page.model.clone())
                .collect::<Vec<_>>(),
            models
        );
        assert_eq!(canvas(view), [0, 0, 0, 255]);
    });
    window.simulate_keystrokes("t t t t");
    await_theme(&mut window, |view| {
        view.appearance.choice == Choice::File && canvas(view) == [17, 28, 37, 255]
    });
}

/// Issue #170: a watched NeeView theme may be based on a file beside it,
/// which may itself be based on a bundled NeeView theme, and the inspector
/// names the file and line each colour came from.
#[test]
fn a_watched_neeview_theme_reads_its_based_on_beside_it_and_names_its_lines() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("base.json"),
        r##"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "themes://DarkTheme.json",
"Colors": {"Window.Background": "#FF101820"}}"##,
    )
    .unwrap();
    let path = directory.path().join("custom.json");
    fs::write(
        &path,
        r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "base.json", "Colors": {}}"#,
    )
    .unwrap();
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || Ok((NonZeroUsize::MIN, |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.update(|view, window, cx| {
        view.select_theme(ThemeSource::File(path.clone()), window, cx);
    });
    await_theme(&mut window, |view| {
        view.appearance.origin.file.ends_with("custom.json")
    });
    window.read(|view, _| {
        let appearance = &view.appearance;
        assert_eq!(
            appearance
                .theme
                .color(lt_theme::ColorToken::ViewerBackground),
            [0x10, 0x18, 0x20, 255]
        );
        let traced =
            token_inspector::source(lt_theme::ColorToken::ViewerBackground, &appearance.origin);
        assert!(
            traced.contains("Window.Background = #101820 (base.json:2)"),
            "{traced}"
        );
        let panel =
            token_inspector::source(lt_theme::ColorToken::OsdBackground, &appearance.origin);
        assert!(panel.contains("themes://DarkTheme.json"), "{panel}");
    });
    // A BasedOn outside the theme's folder is refused, and the theme stays.
    fs::write(
        &path,
        r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "../base.json"}"#,
    )
    .unwrap();
    await_theme(&mut window, |view| view.appearance.diagnostic.is_some());
    window.read(|view, _| {
        let diagnostic = view.appearance.diagnostic.as_deref().unwrap();
        assert!(diagnostic.contains("custom.json"), "{diagnostic}");
        assert_eq!(
            view.appearance
                .theme
                .color(lt_theme::ColorToken::ViewerBackground),
            [0x10, 0x18, 0x20, 255]
        );
    });
}

/// Issue #170: NeeView's three other canvases are commands of their own, the
/// palette reports which one is on, and `ToggleBackground` steps through
/// every canvas in NeeView's order.
#[test]
fn every_neeview_background_command_selects_its_canvas_and_the_toggle_steps_through_them() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || Ok((NonZeroUsize::MIN, |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.update(|view, window, cx| {
        let toggle = background("ToggleBackground");
        assert_eq!(view.appearance.background, BackgroundMode::Themed);
        assert!(view.dispatch_registered(toggle, window, cx));
        assert_eq!(view.appearance.background, BackgroundMode::Black);
        for (name, mode, color) in [
            (
                "SetBackgroundCheck",
                BackgroundMode::Check,
                Background::Check,
            ),
            (
                "SetBackgroundCheckDark",
                BackgroundMode::CheckDark,
                Background::CheckDark,
            ),
            (
                "SetBackgroundCustom",
                BackgroundMode::Custom,
                Background::Custom,
            ),
        ] {
            assert!(view.dispatch_registered(background(name), window, cx));
            assert_eq!(view.appearance.background, mode);
            let state = view.command_state(window, cx);
            assert_eq!(state.window.unwrap().background, Some(color));
            assert_eq!(set_background(color).checked(&state), Some(true));
        }
        let mut seen = Vec::new();
        for _ in 0..6 {
            assert!(view.dispatch_registered(toggle, window, cx));
            seen.push(view.appearance.background);
        }
        assert_eq!(
            seen,
            [
                BackgroundMode::Black,
                BackgroundMode::White,
                BackgroundMode::Auto,
                BackgroundMode::Check,
                BackgroundMode::CheckDark,
                BackgroundMode::Custom,
            ]
        );
    });
}

/// Opens a sample reader and records the theme types it reports for saving.
fn theme_reader(
    app: &mut TestApp,
    source: ThemeSource,
) -> (TestAppWindow<ReaderView>, Rc<RefCell<Vec<ThemeType>>>) {
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&chosen);
    let window = app.open_window(move |window, cx| {
        cx.subscribe_self(move |_, event: &ThemeTypeChanged, _| record.borrow_mut().push(event.0))
            .detach();
        let mut reader = ReaderView::new(
            "Sample".into(),
            || Ok((3.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        );
        reader.select_theme(source, window, cx);
        reader
    });
    (window, chosen)
}

/// What assistive technology reads from one theme toggle choice.
#[derive(Debug, PartialEq)]
struct ToggleChoice {
    role: Option<Role>,
    name: String,
    description: Option<String>,
    toggled: Option<Toggled>,
}

/// The rendered System, Light and Dark choices of the theme toggle.
fn theme_toggle(window: &mut TestAppWindow<ReaderView>) -> Vec<ToggleChoice> {
    use gpui_kit::Element as _;

    window.update(|view, _, cx| {
        (0..3)
            .map(|index| {
                let segment = view.appearance.segment(index, cx).into_element();
                let mut node = Default::default();
                segment.write_a11y_info(&mut node);
                ToggleChoice {
                    role: segment.a11y_role(),
                    name: node.label().unwrap_or_default().to_owned(),
                    description: node.description().map(str::to_owned),
                    toggled: node.toggled(),
                }
            })
            .collect()
    })
}

#[test]
fn theme_toggle_offers_system_light_and_dark_with_accessible_names() {
    use lt_settings::native::{NativeSettings, SettingsFile};
    use theme::Choice;

    let light = [226, 228, 231, 255];
    let dark = [18, 20, 23, 255];
    let canvas = |view: &ReaderView| view.appearance.theme.background(BackgroundMode::Themed);
    let mut app = TestApp::new();
    let (mut window, chosen) = theme_reader(&mut app, ThemeSource::Dark);
    let checked = |toggle: Vec<ToggleChoice>| {
        toggle
            .into_iter()
            .filter(|choice| choice.toggled == Some(Toggled::True))
            .map(|choice| choice.name)
            .collect::<Vec<_>>()
    };
    let choice = |name: &str, description: Option<&str>, checked| ToggleChoice {
        role: Some(Role::Button),
        name: name.into(),
        description: description.map(Into::into),
        toggled: Some(if checked {
            Toggled::True
        } else {
            Toggled::False
        }),
    };
    assert_eq!(
        theme_toggle(&mut window),
        [
            choice(
                "System theme",
                Some("Follows the OS light or dark appearance"),
                false
            ),
            choice("Light theme", None, false),
            choice("Dark theme", None, true),
        ]
    );
    window.read(|view, _| {
        let tips = [Choice::System, Choice::Light, Choice::Dark]
            .map(|choice| view.appearance.tooltip(choice));
        assert_eq!(
            tips,
            [
                "System theme · Follows the OS, now light",
                "Light theme",
                "Dark theme"
            ]
        );
    });

    // Each choice is a tab stop activated from the keyboard, in toggle order.
    window.simulate_keystroke("tab");
    window.update(|view, window, _| {
        assert!(
            view.appearance
                .theme_focus(Choice::System)
                .is_focused(window)
        );
    });
    activate_focused(&mut window);
    window.read(|view, _| {
        assert_eq!(view.appearance.choice, Choice::System);
        assert_eq!(canvas(view), light);
    });
    assert_eq!(checked(theme_toggle(&mut window)), ["System theme"]);
    window.simulate_keystroke("tab");
    activate_focused(&mut window);
    assert_eq!(checked(theme_toggle(&mut window)), ["Light theme"]);
    window.simulate_keystroke("tab");
    window.update(|view, window, _| {
        assert!(view.appearance.theme_focus(Choice::Dark).is_focused(window));
    });
    activate_focused(&mut window);
    window.read(|view, _| assert_eq!(canvas(view), dark));
    assert_eq!(checked(theme_toggle(&mut window)), ["Dark theme"]);
    // Activating the checked choice again reports nothing new.
    activate_focused(&mut window);
    assert_eq!(
        *chosen.borrow(),
        [ThemeType::System, ThemeType::Light, ThemeType::Dark]
    );

    // T cycles System, Light and Dark, and skips the absent theme file.
    chosen.borrow_mut().clear();
    for expected in [Choice::System, Choice::Light, Choice::Dark, Choice::System] {
        window.simulate_keystroke("t");
        window.read(|view, _| assert_eq!(view.appearance.choice, expected));
    }
    assert_eq!(
        *chosen.borrow(),
        [
            ThemeType::System,
            ThemeType::Light,
            ThemeType::Dark,
            ThemeType::System
        ]
    );

    // Safe mode checks no choice and is never saved; T leaves it for System.
    chosen.borrow_mut().clear();
    window.simulate_keystroke("ctrl-alt-shift-t");
    assert!(checked(theme_toggle(&mut window)).is_empty());
    assert!(chosen.borrow().is_empty());
    window.read(|view, _| assert_eq!(view.theme_source(), ThemeSource::Safe));
    window.simulate_keystrokes("t t");
    assert_eq!(*chosen.borrow(), [ThemeType::System, ThemeType::Light]);

    // The last choice survives a restart through the native settings file.
    let directory = tempfile::tempdir().unwrap();
    let file = SettingsFile::new(directory.path().join("settings.toml"));
    let theme = *chosen.borrow().last().unwrap();
    file.save(&NativeSettings {
        theme,
        ..NativeSettings::default()
    })
    .unwrap();
    let restored = file.load().unwrap().settings().theme;
    let (mut reopened, _) = theme_reader(&mut app, restored.into());
    assert_eq!(checked(theme_toggle(&mut reopened)), ["Light theme"]);
    reopened.read(|view, _| {
        assert_eq!(view.theme_source(), ThemeSource::Light);
        assert_eq!(canvas(view), light);
    });
}

#[test]
fn system_theme_follows_os_appearance_changes() {
    use theme::Choice;

    let light = [226, 228, 231, 255];
    let dark = [18, 20, 23, 255];
    let canvas = |view: &ReaderView| view.appearance.theme.background(BackgroundMode::Themed);
    let mut app = TestApp::new();
    let (mut window, chosen) = theme_reader(&mut app, ThemeSource::System);
    window.simulate_keystroke("pagedown");
    let (position, models, reader) = window.read(|view, _| {
        assert_eq!(view.appearance.choice, Choice::System);
        assert_eq!(canvas(view), light);
        let models = view
            .visible
            .iter()
            .flatten()
            .map(|page| page.model.clone())
            .collect::<Vec<_>>();
        (indices(view), models, view.focus.clone())
    });
    assert_eq!(position, [1]);
    let os = |window: &mut TestAppWindow<ReaderView>, appearance| {
        window.update(|view, _, cx| view.appearance.follow_os(appearance, cx));
        window.draw();
    };

    for (appearance, expected, now) in [
        (WindowAppearance::Dark, dark, "dark"),
        (WindowAppearance::VibrantLight, light, "light"),
        (WindowAppearance::VibrantDark, dark, "dark"),
    ] {
        os(&mut window, appearance);
        window.update(|view, window, _| {
            assert_eq!(canvas(view), expected);
            assert_eq!(
                view.appearance.tooltip(Choice::System),
                format!("System theme · Follows the OS, now {now}")
            );
            // The same reader restyled: same page, page models and focus.
            assert_eq!(indices(view), position);
            assert!(reader.is_focused(window));
            let current = view.visible.iter().flatten().map(|page| page.model.clone());
            assert!(current.eq(models.iter().cloned()));
        });
    }
    assert!(
        chosen.borrow().is_empty(),
        "following the OS is not a choice"
    );

    // An explicit theme ignores the OS, but the System tooltip still follows
    // it, and System picks up its latest state.
    window.simulate_keystroke("t");
    os(&mut window, WindowAppearance::Light);
    window.read(|view, _| {
        assert_eq!(view.appearance.choice, Choice::Light);
        assert_eq!(canvas(view), light);
    });
    os(&mut window, WindowAppearance::Dark);
    os(&mut window, WindowAppearance::VibrantDark);
    let tip = window.read(|view, _| {
        assert_eq!(canvas(view), light);
        view.appearance.tip(Choice::System)
    });
    assert_eq!(&*tip.text, "System theme · Follows the OS, now dark");
    // The hover tooltip renders the same text on the reader's surface.
    window.update(|_, window, cx| {
        let view = theme::tooltip(tip.clone())(window, cx);
        assert!(view.downcast::<theme::Tip>().is_ok());
    });
    let mut shown = app.open_window(move |_, _| tip);
    shown.draw();
    window.simulate_keystrokes("t t");
    window.read(|view, _| {
        assert_eq!(view.appearance.choice, Choice::System);
        assert_eq!(canvas(view), dark);
        assert_eq!(view.theme_source(), ThemeSource::System);
    });
}

#[test]
fn a_missing_theme_is_reported_and_loads_when_created() {
    let directory = tempfile::tempdir().unwrap();
    let missing_parent = directory.path().join("absent").join("reader.json");
    let path = directory.path().join("reader.json");
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            || Ok((NonZeroUsize::MIN, |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.update(|view, window, cx| {
        view.select_theme(ThemeSource::File(missing_parent), window, cx);
    });
    await_theme(&mut window, |view| {
        view.appearance
            .diagnostic
            .as_ref()
            .is_some_and(|error| error.starts_with("Cannot watch "))
    });
    window.update(|view, window, cx| {
        view.select_theme(ThemeSource::File(path.clone()), window, cx);
    });
    await_theme(&mut window, |view| view.appearance.diagnostic.is_some());
    fs::write(&path, br#"{"themes":[{"mode":"light"}]}"#).unwrap();
    await_theme(&mut window, |view| {
        view.appearance.diagnostic.is_none()
            && view.appearance.theme.background(BackgroundMode::Themed) == [255; 4]
    });
}

#[test]
fn queued_turns_use_the_latest_frame_and_the_configured_step() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Sample".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    read_order: ReadOrder::LeftToRight,
                    ..BookSetting::default()
                },
                turn_unit: TurnUnit::Page,
                ..ReaderOptions::default()
            },
            || Ok((6.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.read(|view, _| assert_eq!(indices(view), [0, 1]));
    window.update(|view, window, cx| {
        for (key, is_held) in [
            ("pagedown", false),
            ("pagedown", true),
            ("pageup", false),
            ("ctrl-j", false),
            ("s", true),
            ("shift-s", false),
        ] {
            let event = KeyDownEvent {
                keystroke: Keystroke::parse(key).unwrap(),
                is_held,
                prefer_character_input: false,
            };
            view.key_down(&event, window, cx);
        }
    });
    window.read(|view, _| assert_eq!(indices(view), [1, 2]));
}

#[test]
fn a_wide_neighbor_is_reused_and_divided_halves_share_one_page_model() {
    let mut app = TestApp::new();
    let selected = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&selected);
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Sample".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    divide_page: true,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            move || {
                Ok((2.try_into().unwrap(), move |index| {
                    record.lock().unwrap().push(index);
                    Ok(if index == 0 {
                        page(index)
                    } else {
                        picture(index, 801, 560)
                    })
                }))
            },
            window,
            cx,
        )
    });
    window.read(|view, _| assert_eq!(indices(view), [0]));
    window.simulate_keystroke("pagedown");
    let model = window.read(|view, _| {
        assert_eq!(indices(view), [1]);
        assert_eq!(
            view.visible_page(0).unwrap().placement.portion,
            PagePortion::Whole
        );
        view.visible_page(0).unwrap().model.clone()
    });
    window.simulate_keystroke("s");
    window.read(|view, cx| {
        let visible = view.visible_page(0).unwrap();
        assert_eq!(visible.placement.portion, PagePortion::Right);
        assert_eq!(
            visible.geometry(view.frames, false, cx).source,
            Rect::new(400.5, 0.0, 801.0, 560.0)
        );
        assert_eq!(visible.model, model);
    });
    window.simulate_keystroke("pagedown");
    window.read(|view, _| {
        assert_eq!(
            view.visible_page(0).unwrap().placement.portion,
            PagePortion::Left
        );
        assert_eq!(view.visible_page(0).unwrap().model, model);
    });
    assert_eq!(*selected.lock().unwrap(), [0, 1]);
}

#[test]
fn an_open_or_decode_error_is_visible_and_page_turns_can_recover() {
    let mut app = TestApp::new();
    let mut failed = app.open_window(|window, cx| {
        ReaderView::new(
            "Missing".into(),
            || Err::<(NonZeroUsize, fn(usize) -> PageResult), _>("could not open".into()),
            window,
            cx,
        )
    });
    failed.simulate_keystroke("pagedown");
    failed.read(|view, _| assert_eq!(view.status.as_deref(), Some("could not open")));
    let mut attempts = 0;
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "Sample".into(),
            move || {
                Ok((2.try_into().unwrap(), move |index| {
                    if index == 0 {
                        attempts += 1;
                        if attempts == 1 {
                            return Err("damaged image".into());
                        }
                    }
                    Ok(page(index))
                }))
            },
            window,
            cx,
        )
    });
    window.read(|view, _| {
        assert_eq!(view.status.as_deref(), Some("Page 1 — damaged image"));
        assert!(view.visible_page(0).is_none());
    });
    window.simulate_keystroke("pagedown");
    window.read(|view, _| {
        assert_eq!(indices(view), [1]);
        assert!(view.status.is_none());
    });
    window.simulate_keystroke("pageup");
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(view.status.is_none());
    });
}

#[test]
fn non_square_pixels_can_split_a_portrait_raster_without_moving_the_source_crop() {
    let mut app = TestApp::new();
    let window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Non-square pixels".into(),
            ReaderOptions {
                book: BookSetting {
                    divide_page: true,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            || {
                Ok((NonZeroUsize::MIN, |index| {
                    let mut page = picture(index, 400, 560);
                    page.pixel_aspect = 1.401;
                    Ok(page)
                }))
            },
            window,
            cx,
        )
    });
    window.read(|view, cx| {
        let page = view.visible_page(0).unwrap();
        assert_eq!(page.placement.portion, PagePortion::Right);
        let geometry = page.geometry(view.frames, false, cx);
        assert_eq!(geometry.source, Rect::new(200.0, 0.0, 400.0, 560.0));
        assert_eq!(geometry.display(), Rect::from_size(200.0 * 1.401, 560.0));
    });
}

#[test]
fn a_completed_listing_keeps_the_initial_page_at_its_new_ordinal() {
    struct Listing {
        completed: bool,
        decoded: Arc<Mutex<Vec<usize>>>,
    }

    impl PageLoader for Listing {
        fn decode(&mut self, index: usize) -> PageResult {
            self.decoded.lock().unwrap().push(index);
            Ok(page(index))
        }

        fn finish_listing(&mut self) -> Result<Option<(NonZeroUsize, usize)>, String> {
            assert_eq!(*self.decoded.lock().unwrap(), [0]);
            assert!(!self.completed);
            self.completed = true;
            Ok(Some((3.try_into().unwrap(), 1)))
        }
    }

    let mut app = TestApp::new();
    let decoded = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&decoded);
    let mut window = app.open_window(|window, cx| {
        let mut reader = ReaderView::with_loader(
            "Partial listing".into(),
            ReaderOptions::default(),
            move || {
                Ok((
                    1.try_into().unwrap(),
                    Listing {
                        completed: false,
                        decoded: log,
                    },
                ))
            },
            window,
            cx,
        );
        reader.select_theme(ThemeSource::Light, window, cx);
        reader
    });
    window.read(|view, _| {
        assert_eq!(indices(view), [1]);
        assert_eq!(view.appearance.choice, theme::Choice::Light);
    });
    window.simulate_keystroke("t");
    window.read(|view, _| {
        assert_eq!(indices(view), [1]);
        assert_eq!(view.appearance.choice, theme::Choice::Dark);
    });
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [2]));
    assert_eq!(*decoded.lock().unwrap(), [0, 1, 2]);
}

#[test]
fn sort_commands_keep_the_occurrence_and_decode_in_the_new_order() {
    struct Listing([usize; 3]);

    impl PageLoader for Listing {
        fn decode(&mut self, index: usize) -> PageResult {
            let slot = self.0[index];
            Ok(picture(slot, 400 + 10 * u32::try_from(slot).unwrap(), 560))
        }

        fn sort(&mut self, mode: PageSortMode, anchor: usize) -> Option<usize> {
            let selected = self.0[anchor];
            self.0 = match mode {
                PageSortMode::Entry => [0, 1, 2],
                PageSortMode::FileName => [1, 2, 0],
                PageSortMode::FileNameDescending => [0, 2, 1],
                _ => panic!("reader sent an unsupported order"),
            };
            self.0.iter().position(|&slot| slot == selected)
        }
    }

    let anchor = FrameAnchor::from_edge(1, Turn::Previous);
    let mut loader = FrameLoader {
        count: 3.try_into().unwrap(),
        options: ReaderOptions {
            book: BookSetting {
                page_mode: PageMode::WidePage,
                ..BookSetting::default()
            },
            ..ReaderOptions::default()
        },
        decode: Listing([0, 1, 2]),
        cache: VecDeque::new(),
        sortable: true,
        listing: None,
    };
    let spread = loader.load(anchor).frame;
    assert_eq!((spread.first(), spread.last()), (0, 1));
    assert_eq!(
        loader.command(spread, anchor, false, &Command::Sort(SortCommand::Toggle)),
        Some(FrameAnchor::from_edge(0, Turn::Previous))
    );

    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_loader(
            "Sort test".into(),
            ReaderOptions {
                book: BookSetting {
                    sort_mode: PageSortMode::FileName,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            || Ok((3.try_into().unwrap(), Listing([0, 1, 2]))),
            window,
            cx,
        )
    });
    let check = |view: &ReaderView, cx: &gpui_kit::App, mode, index, width| {
        assert_eq!(view.sort_mode, Some(mode));
        assert_eq!(indices(view), [index]);
        let page = view.visible_page(0).unwrap().model.read(cx);
        assert_eq!(page.source().pyramid().width(), width);
    };
    window.read(|view, cx| check(view, cx, PageSortMode::FileName, 0, 410));
    window.simulate_keystrokes("1 pageup pagedown");
    window.read(|view, cx| check(view, cx, PageSortMode::Entry, 1, 410));
    window.simulate_keystroke("2");
    window.read(|view, cx| check(view, cx, PageSortMode::FileName, 0, 410));
    window.simulate_keystroke("o");
    window.read(|view, cx| check(view, cx, PageSortMode::Entry, 1, 410));
    window.simulate_keystrokes("o pagedown");
    window.read(|view, cx| check(view, cx, PageSortMode::FileName, 1, 420));
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(background("SetSortModeFileNameDescending"), window, cx));
    });
    window.read(|view, cx| check(view, cx, PageSortMode::FileNameDescending, 1, 420));

    window.update(|view, window, cx| view.sort_focus.focus(window, cx));
    activate_focused(&mut window);
    window.read(|view, cx| check(view, cx, PageSortMode::Entry, 2, 420));

    window.update(|view, window, cx| {
        let unrelated = CommandId::ActualSize.spec().invocation(None).unwrap();
        assert!(!view.dispatch_sort(unrelated, window, cx));
    });
}

#[derive(Clone)]
pub(super) struct SortableTestListing {
    pub generation: PageGeneration,
    pub order: PageOrder,
}

impl PageListing for SortableTestListing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        self.generation
            .slot(handle)
            .map(|slot| format!("page {slot}").into())
    }
}

/// The frames a test book was told were on screen.
type Reports = Arc<Mutex<Vec<(usize, Option<Half>)>>>;

struct SortableTestBook {
    listing: SortableTestListing,
    pages: ScheduledTestBook,
    unavailable: Arc<AtomicBool>,
    start: Option<StartPage>,
    reported: Reports,
}

impl ScheduledBook for SortableTestBook {
    fn start(&self) -> Option<StartPage> {
        self.start
    }

    fn shown(&mut self, shown: Shown<'_>) {
        self.reported
            .lock()
            .unwrap()
            .push((shown.index, shown.half));
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.listing.clone()))
    }

    fn sort(&mut self, mode: PageSortMode, anchor: usize) -> Option<usize> {
        let order = &mut self.listing.order;
        let selected = order.request(anchor)?.handle();
        let rank = |slot| match mode {
            PageSortMode::Entry => slot,
            PageSortMode::FileName => (slot + 2) % 3,
            PageSortMode::FileNameDescending => 2 - (slot + 2) % 3,
            _ => panic!("reader sent an unsupported order"),
        };
        order.reorder(|&left, &right| rank(left).cmp(&rank(right)));
        order.ordinal(selected)
    }

    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        hint: Option<DetailHint>,
        urgency: DecodeUrgency,
        limits: lt_sched::still::Limits,
    ) -> Result<DecodeJob, String> {
        if self.unavailable.load(Ordering::Relaxed) {
            return Err("source changed after listing".into());
        }
        let request = self.listing.order.request(index).unwrap();
        let slot = self.listing.generation.slot(request.handle()).unwrap();
        self.pages.job(slot, quality, hint, urgency, limits)
    }
}

fn open_sortable_reader(
    app: &mut TestApp,
    book: BookSetting,
    unavailable: Arc<AtomicBool>,
) -> TestAppWindow<ReaderView> {
    open_remembered_reader(app, book, unavailable, None, Arc::default())
}

fn open_remembered_reader(
    app: &mut TestApp,
    book: BookSetting,
    unavailable: Arc<AtomicBool>,
    start: Option<StartPage>,
    reported: Reports,
) -> TestAppWindow<ReaderView> {
    app.open_window(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Scheduled sort".into(),
            ReaderOptions {
                book,
                input: flip_on_q(),
                ..Default::default()
            },
            lt_sched::still::Limits {
                prefetch: 0,
                ..Default::default()
            },
            move || {
                let generation = PageGeneration::fresh();
                Ok((
                    3.try_into().unwrap(),
                    SortableTestBook {
                        listing: SortableTestListing {
                            generation,
                            order: PageOrder::new(generation, vec![0, 1, 2]),
                        },
                        pages: ScheduledTestBook::default(),
                        unavailable,
                        start,
                        reported,
                    },
                ))
            },
            window,
            cx,
        )
    })
}

#[test]
fn a_reopened_book_starts_on_the_remembered_page_and_reports_what_settles() {
    let mut app = TestApp::new();
    let reported = Arc::new(Mutex::new(Vec::new()));
    // The remembered page is entry ordinal 2, which this book's FileName order
    // puts second, so the reader maps the occurrence, not the number.
    let mut window = open_remembered_reader(
        &mut app,
        BookSetting {
            sort_mode: PageSortMode::FileName,
            ..Default::default()
        },
        Arc::default(),
        Some(StartPage {
            index: 2,
            half: None,
        }),
        Arc::clone(&reported),
    );
    window.read(|view, _| {
        assert!(!view.loading);
        assert_eq!(indices(view), [1]);
    });
    assert_eq!(reported.lock().unwrap().as_slice(), [(1, None)]);
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [2]));
    assert_eq!(reported.lock().unwrap().as_slice(), [(1, None), (2, None)]);

    // A remembered first entry is a resumed page, not a fresh open: entry
    // ordinal 0 sorts to the end of this book's FileName order.
    let window = open_remembered_reader(
        &mut app,
        BookSetting {
            sort_mode: PageSortMode::FileName,
            ..Default::default()
        },
        Arc::default(),
        Some(StartPage {
            index: 0,
            half: None,
        }),
        Arc::default(),
    );
    window.read(|view, _| assert_eq!(indices(view), [2]));
    let fresh = open_sortable_reader(
        &mut app,
        BookSetting {
            sort_mode: PageSortMode::FileName,
            ..Default::default()
        },
        Arc::default(),
    );
    fresh.read(|view, _| assert_eq!(indices(view), [0]));
}

#[test]
fn scheduled_page_list_jumps_preserve_the_occurrence_across_a_queued_sort() {
    let mut app = TestApp::new();
    let mut window = open_sortable_reader(&mut app, BookSetting::default(), Arc::default());
    window.simulate_keystrokes("p down enter");
    let request = window.update(|view, window, cx| {
        assert_eq!(indices(view), [1]);
        assert!(view.page_list.open);
        assert_eq!(view.viewport_name.as_deref(), Some("Page 2 of 3, page 1"));
        let listing = view.page_list.listing.as_ref().unwrap();
        let request = listing.order().request(0).unwrap();
        assert!(view.dispatch_sort(sort_invocation(CommandId::SortPagesByName), window, cx));
        let jump = CommandId::JumpPage
            .spec()
            .invocation(Some(Argument::PageNumber(1)))
            .unwrap();
        assert!(view.queue_jump(jump, Some(request), window, cx));
        request
    });
    window.read(|view, _| {
        let order = view.page_list.listing.as_ref().unwrap().order();
        assert!(!order.owns(request));
        assert_eq!(order.ordinal(request.handle()), Some(2));
        assert_eq!(indices(view), [2]);
        assert_eq!(view.viewport_name.as_deref(), Some("Page 3 of 3, page 0"));
        assert_eq!(view.sort_mode, Some(PageSortMode::FileName));
        assert!(!view.loading);
    });
}

#[test]
fn leaving_strip_mode_preserves_the_occurrence_across_a_queued_sort() {
    let mut app = TestApp::new();
    let mut window = open_sortable_reader(&mut app, BookSetting::default(), Arc::default());
    let toggle = CommandId::ToggleStripMode.spec().invocation(None).unwrap();
    window.update(|view, window, cx| {
        assert!(view.dispatch_strip(toggle, window, cx));
    });
    window.draw();
    let request = window.update(|view, window, cx| {
        assert!(view.is_strip_mode());
        assert_eq!(view.strip_active_page(), 0);
        let listing = view.page_list.listing.as_ref().unwrap();
        let request = listing.order().request(0).unwrap();
        assert!(view.dispatch_sort(sort_invocation(CommandId::SortPagesByName), window, cx));
        assert!(view.dispatch_strip(toggle, window, cx));
        request
    });
    window.draw();
    window.read(|view, _| {
        assert!(!view.is_strip_mode());
        let order = view.page_list.listing.as_ref().unwrap().order();
        assert_eq!(order.ordinal(request.handle()), Some(2));
        assert_eq!(indices(view), [2]);
    });
}

#[test]
fn scheduled_sort_remaps_the_occurrence_and_ignores_the_old_frame() {
    use lt_core::locator::DecodeMember;

    let mut app = TestApp::new();
    let mut window = open_sortable_reader(
        &mut app,
        BookSetting {
            sort_mode: PageSortMode::FileName,
            ..Default::default()
        },
        Arc::default(),
    );
    let check = |view: &ReaderView, mode, ordinal, slot| {
        assert_eq!(view.sort_mode, Some(mode));
        assert_eq!(indices(view), [ordinal]);
        let lease = view.visible_page(0).unwrap().lease.as_ref().unwrap();
        assert_eq!(lease.key().member, Some(DecodeMember::ZipSlot(slot)));
    };
    window.read(|view, _| check(view, PageSortMode::FileName, 0, 1));
    window.simulate_keystroke("pagedown");
    window.update(|view, window, cx| {
        check(view, PageSortMode::FileName, 1, 2);
        let stale = view.fallback.clone().unwrap();
        let entry = CommandId::SortPagesByEntry.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(entry, window, cx));
        view.apply(Ok(stale), window, cx);
        assert!(view.loading);
        check(view, PageSortMode::FileName, 1, 2);
    });
    window.read(|view, _| {
        assert!(!view.loading);
        check(view, PageSortMode::Entry, 2, 2);
    });
    window.simulate_keystrokes("o pagedown 2");
    window.read(|view, _| {
        assert!(!view.loading);
        check(view, PageSortMode::FileName, 2, 0);
    });
    window.update(|view, window, cx| {
        assert!(view.dispatch_sort(sort_invocation(CommandId::SortPagesByEntry), window, cx));
        view.apply(Err("changed central directory".into()), window, cx);
        assert!(view.dispatch_sort(sort_invocation(CommandId::SortPagesByName), window, cx));
    });
    window.read(|view, _| check(view, PageSortMode::FileName, 2, 0));
    let descending = background("SetSortModeFileNameDescending");
    window.update(|view, window, cx| {
        assert_eq!(
            descending.checked(&view.command_state(window, cx)),
            Some(false)
        );
    });
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("SetSortModeFileNameDescending");
    window.simulate_keystroke("enter");
    window.update(|view, window, cx| {
        check(view, PageSortMode::FileNameDescending, 0, 0);
        assert_eq!(
            descending.checked(&view.command_state(window, cx)),
            Some(true)
        );
    });
}

#[test]
fn scheduled_sort_and_turn_finish_when_the_source_vanishes() {
    let mut app = TestApp::new();
    let unavailable = Arc::new(AtomicBool::new(false));
    let mut window = open_sortable_reader(
        &mut app,
        BookSetting {
            page_mode: PageMode::WidePage,
            sort_mode: PageSortMode::FileName,
            ..Default::default()
        },
        Arc::clone(&unavailable),
    );
    window.read(|view, _| assert_eq!(indices(view), [1, 0]));
    unavailable.store(true, Ordering::Relaxed);
    window.update(|view, window, cx| {
        assert!(view.dispatch_sort(sort_invocation(CommandId::SortPagesByEntry), window, cx));
        assert!(view.queue_navigation(Command::Turn(Turn::Previous, TurnUnit::Frame), window, cx));
    });
    window.read(|view, _| {
        assert!(!view.loading);
        assert_eq!(
            view.status.as_deref(),
            Some("Page 1 — source changed after listing")
        );
        assert_eq!(view.sort_mode, Some(PageSortMode::Entry));
        assert_eq!(view.book_setting().sort_mode, PageSortMode::Entry);
        assert_eq!(indices(view), [1, 0]);
    });
}

#[test]
fn selecting_the_current_sort_keeps_the_displayed_detail() {
    let mut app = TestApp::new();
    let unavailable = Arc::new(AtomicBool::new(false));
    let mut window =
        open_sortable_reader(&mut app, BookSetting::default(), Arc::clone(&unavailable));
    window.simulate_keystroke("pagedown");
    let check = |view: &ReaderView| {
        assert!(view.detailed);
        assert!(view.status.is_none());
        assert!(!view.loading);
        assert_eq!(indices(view), [1]);
    };
    window.read(|view, _| check(view));
    unavailable.store(true, Ordering::Relaxed);
    window.simulate_keystroke("1");
    window.read(|view, _| check(view));
}

#[test]
fn a_late_listing_failure_is_visible_and_preserves_the_preview() {
    struct InvalidListing;

    impl PageLoader for InvalidListing {
        fn decode(&mut self, index: usize) -> PageResult {
            Ok(page(index))
        }

        fn finish_listing(&mut self) -> Result<Option<(NonZeroUsize, usize)>, String> {
            Err("central directory is corrupt".into())
        }
    }

    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_loader(
            "Partial listing".into(),
            ReaderOptions::default(),
            || Ok((2.try_into().unwrap(), InvalidListing)),
            window,
            cx,
        )
    });
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert_eq!(view.status.as_deref(), Some("central directory is corrupt"));
    });
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [1]));
}

#[test]
fn stretch_shortcuts_and_registered_presets_share_the_reader_selection() {
    use StretchMode::{ActualSize, Fill, Fit, FitHeight, FitWidth, MatchArea};

    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Stretch".into(),
            ReaderOptions {
                book: BookSetting {
                    base_scale: 1.5,
                    ..BookSetting::default()
                },
                stretch: ReaderStretch {
                    cycle: StretchCycle {
                        wrap: false,
                        enabled: [true, true, false, false, true, false],
                    },
                    base_scale_enabled: false,
                    margin: 8.0,
                    ..ReaderStretch::default()
                },
                ..ReaderOptions::default()
            },
            || Ok((NonZeroUsize::MIN, |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.read(|view, _| {
        assert_eq!(view.sizing.selection.mode(), Fit);
        assert_eq!(view.sizing.base_scale(view.book_setting()), 1.0);
    });
    for (key, expected) in [
        ("z", FitHeight),
        ("z", FitHeight),
        ("0", ActualSize),
        ("f", Fit),
    ] {
        window.simulate_keystroke(key);
        window.read(|view, _| assert_eq!(view.sizing.selection.mode(), expected));
    }
    window.simulate_keystrokes("shift-z ctrl-0");
    window.read(|view, _| assert_eq!(view.sizing.selection.mode(), Fit));
    for (name, expected) in [
        ("SetStretchModeUniformToFill", Fill),
        ("SetStretchModeUniformToSize", MatchArea),
        ("SetStretchModeUniformToHorizontal", FitWidth),
        ("SetStretchModeUniformToVertical", FitHeight),
    ] {
        window.update(|view, _, cx| {
            let binding = resolve_neeview(name).unwrap();
            assert!(view.dispatch_stretch(binding.invocation(None).unwrap().unwrap(), cx));
            assert_eq!(view.sizing.selection.mode(), expected);
            let toggle = binding
                .invocation(Some(Argument::StretchToggle(true)))
                .unwrap()
                .unwrap();
            assert!(view.dispatch_stretch(toggle, cx));
            assert_eq!(view.sizing.selection.mode(), ActualSize);
        });
    }
    window.update(|view, _, cx| {
        assert!(!view.dispatch_stretch(background("SetBackgroundWhite"), cx));
        view.transforms.manual.set_scale(2.0);
    });
    window.simulate_keystroke("r");
    window.read(|view, _| {
        assert_eq!(view.sizing.selection.mode(), ActualSize);
        assert_eq!(view.transforms.manual.scale(), 1.0);
    });
}

#[test]
fn stretch_limits_toggle_independently_and_change_the_rendered_scale() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Stretch limits".into(),
            ReaderOptions {
                stretch: ReaderStretch {
                    tracking: true,
                    ..ReaderStretch::default()
                },
                ..ReaderOptions::default()
            },
            || {
                Ok((NonZeroUsize::new(2).unwrap(), |index| {
                    let (w, h) = if index == 0 { (40, 56) } else { (4_000, 5_600) };
                    Ok(picture(index, w, h))
                }))
            },
            window,
            cx,
        )
    });
    window.draw();

    let exercise =
        |window: &mut TestAppWindow<ReaderView>, name, allow: f64, stretches: fn(f64) -> bool| {
            let invocation = |toggle| {
                resolve_neeview(name)
                    .unwrap()
                    .invocation(Some(Argument::Toggle(toggle)))
                    .unwrap()
                    .unwrap()
            };
            let height = |view: &ReaderView| view.transforms.geometry.unwrap().content.height();
            let fitted = window.read(|view, _| height(view));
            assert!(stretches(fitted));
            window.update(|view, window, cx| {
                assert_eq!(
                    invocation(ToggleMode::Off).checked(&view.command_state(window, cx)),
                    Some(true)
                );
                // Manual zoom and pan must be cleared and reanchored when a limit changes.
                view.transforms.manual.set_scale(2.5);
                view.transforms.pan_zoom.detach();
                assert!(view.dispatch_registered(invocation(ToggleMode::Off), window, cx));
                assert_eq!(view.transforms.manual.scale(), 1.0);
                assert!(view.transforms.pan_zoom.anchored());
                assert_eq!(
                    invocation(ToggleMode::Off).checked(&view.command_state(window, cx)),
                    Some(false)
                );
                // A no-op Off preserves manual zoom.
                view.transforms.manual.set_scale(1.5);
                assert!(view.dispatch_registered(invocation(ToggleMode::Off), window, cx));
                assert_eq!(view.transforms.manual.scale(), 1.5);
                view.transforms.manual.set_scale(1.0);
            });
            window.draw();
            window.read(|view, _| assert!((height(view) - allow).abs() < 0.01));
            // Rotate 90 degrees and zoom before re-enabling the limit: tracking
            // must refit the rotated frame under the updated StretchPolicy.
            window.update(|view, window, cx| {
                let rotate_right = CommandId::RotateRight.spec().invocation(None).unwrap();
                assert!(view.dispatch_registered(rotate_right, window, cx));
                view.transforms.manual.set_scale(2.0);
                view.transforms.pan_zoom.detach();
                assert!(view.dispatch_registered(invocation(ToggleMode::Toggle), window, cx));
                assert_eq!(view.transforms.manual.scale(), 1.0);
                assert!(view.transforms.pan_zoom.anchored());
                assert_eq!(
                    invocation(ToggleMode::Toggle).checked(&view.command_state(window, cx)),
                    Some(true)
                );
            });
            window.draw();
            window.read(|view, _| {
                assert!(view.transforms.pan_zoom.anchored());
                assert_ne!(view.transforms.manual.scale(), 2.0);
                assert!(view.transforms.manual.scale() > 0.0);
                let bounds = view.transforms.geometry.unwrap().content;
                assert!(stretches(bounds.width().max(bounds.height())));
            });
            // Reset rotation and confirm the upright frame returns to `fitted`.
            window.update(|view, window, cx| {
                let reset = CommandId::ResetView.spec().invocation(None).unwrap();
                assert!(view.dispatch_registered(reset, window, cx));
                view.sizing.refit_requested = true;
            });
            window.draw();
            window.read(|view, _| assert!((height(view) - fitted).abs() < 0.01));
        };
    exercise(&mut window, "ToggleStretchAllowScaleUp", 56.0, |height| {
        height > 56.0
    });
    window.simulate_keystroke("pagedown");
    exercise(
        &mut window,
        "ToggleStretchAllowScaleDown",
        5600.0,
        |height| height < 5600.0,
    );
}

#[test]
fn base_scale_commands_snap_clamp_and_record_the_book_scale() {
    for enabled in [true, false] {
        let mut app = TestApp::new();
        let changes = Arc::new(Mutex::new(Vec::new()));
        let captured = changes.clone();
        let options = ReaderOptions {
            book: BookSetting {
                base_scale: 0.9,
                ..BookSetting::default()
            },
            stretch: ReaderStretch {
                base_scale_enabled: enabled,
                ..ReaderStretch::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = app.open_window(move |window, cx| {
            cx.subscribe_self(move |_, BaseScaleChanged(scale), _| {
                captured.lock().unwrap().push(*scale);
            })
            .detach();
            ReaderView::with_options(
                "Base scale".into(),
                options,
                || Ok((NonZeroUsize::new(3).unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        });
        window.draw();
        let mut step = |name, arg, expected| {
            let command = resolve_neeview(name)
                .unwrap()
                .invocation(arg)
                .unwrap()
                .unwrap();
            window.update(|view, window, cx| {
                assert!(view.dispatch_registered(command, window, cx));
                assert_eq!(view.book_setting().base_scale, expected);
                assert_eq!(view.transforms.manual.scale(), 1.0);
                assert_eq!(
                    view.sizing.base_scale(view.book_setting()),
                    if enabled { expected } else { 1.0 }
                );
            });
            window.draw();
        };
        step("ViewBaseScaleUp", None, 1.0);
        step(
            "ViewBaseScaleDown",
            Some(Argument::Zoom {
                fraction: 0.25,
                snap_to_default: false,
            }),
            0.8,
        );
        step("ViewBaseScaleUp", None, 0.96);
        for _ in 0..12 {
            window.update(|view, window, cx| {
                let double = CommandId::BaseScaleUp
                    .spec()
                    .invocation(Some(Argument::Zoom {
                        fraction: 1.0,
                        snap_to_default: false,
                    }))
                    .unwrap();
                assert!(view.dispatch_registered(double, window, cx));
            });
        }
        window.simulate_keystroke("pagedown");
        window.read(|view, _| {
            assert_eq!(indices(view), [1]);
            assert_eq!(
                view.book_setting().base_scale,
                lt_core::pan_zoom::ZOOM_LIMITS.1
            );
        });
        let changes = changes.lock().unwrap();
        assert_eq!(&changes[..3], &[1.0, 0.8, 0.96]);
        assert_eq!(changes.last(), Some(&lt_core::pan_zoom::ZOOM_LIMITS.1));
        assert_eq!(changes.len(), 14);
    }
}

#[test]
fn default_page_settings_copy_the_live_template_and_keep_the_visible_occurrence() {
    use lt_core::book_setting::AutoRotate;
    use lt_settings::native::{
        NativeSettings,
        catalog::{self, SettingValue},
    };

    let mut app = TestApp::new();
    let defaults = BookSetting {
        page: String::new(),
        page_mode: PageMode::WidePage,
        read_order: ReadOrder::LeftToRight,
        divide_page: true,
        single_first_page: true,
        single_last_page: true,
        wide_page: false,
        recursive_folder: true,
        sort_mode: PageSortMode::FileName,
        auto_rotate: AutoRotate::ForcedLeft,
        base_scale: 1.5,
        effect_profile_id: 0,
    };
    let model = app.update(|cx| {
        settings::SettingsModel::install(
            NativeSettings {
                default_book: defaults.clone(),
                ..NativeSettings::default()
            },
            None,
            cx,
        )
    });
    let mut window = open_sortable_reader(&mut app, BookSetting::default(), Arc::default());
    window.draw();
    let handle = window.read(|view, _| {
        view.page_list
            .listing
            .as_ref()
            .unwrap()
            .order()
            .request(0)
            .unwrap()
            .handle()
    });
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit(
                    catalog::find("BookSettingDefault.BaseScale").unwrap(),
                    SettingValue::Number(1.25),
                    cx,
                )
                .unwrap();
        })
    });
    let mut expected = defaults;
    expected.base_scale = 1.25;
    window.update(|view, window, cx| {
        let before_width = view.transforms.geometry.unwrap().content.width();
        assert!(view.dispatch_registered(background("SetDefaultPageSetting"), window, cx));
        // Base scale rebases synchronously without waiting for the next draw.
        let after_width = view.transforms.geometry.unwrap().content.width();
        assert!((after_width - before_width * 1.25).abs() < 0.01);
    });
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.book_setting(), &expected);
        assert_eq!(indices(view), [2]);
        let order = view.page_list.listing.as_ref().unwrap().order();
        assert_eq!(order.ordinal(handle), Some(2));
    });
    window.simulate_keystroke("pageup");
    window.read(|view, _| assert_eq!(view.book_setting(), &expected));

    // After arriving at a facing pair via a backward turn, SetDefaultPageSetting
    // must restart from frame.first() (and its first half when divide_page turns on)
    // across both the scheduled loader (with sort change) and the closure FrameLoader.
    let reset_single_divided = BookSetting {
        page_mode: PageMode::SinglePage,
        read_order: ReadOrder::LeftToRight,
        divide_page: true,
        sort_mode: PageSortMode::FileNameDescending,
        auto_rotate: AutoRotate::ForcedRight,
        base_scale: 1.0,
        ..BookSetting::default()
    };
    app.update(|cx| {
        settings::SettingsModel::install(
            NativeSettings {
                default_book: reset_single_divided.clone(),
                ..NativeSettings::default()
            },
            None,
            cx,
        )
    });

    // The ascending facing spread [0, 1] returns after a backward turn.
    // Its first occurrence moves to the last ordinal in descending order.
    let mut scheduled = open_sortable_reader(
        &mut app,
        BookSetting {
            page_mode: PageMode::WidePage,
            single_first_page: false,
            single_last_page: false,
            sort_mode: PageSortMode::FileName,
            ..BookSetting::default()
        },
        Arc::default(),
    );
    scheduled.draw();
    let slots = scheduled.read(|view, _| {
        let order = view.page_list.listing.as_ref().unwrap().order();
        [0, 1, 2].map(|index| order.request(index).unwrap().handle())
    });
    scheduled.simulate_keystroke("pagedown");
    scheduled.read(|view, _| assert_eq!(indices(view), [2]));
    scheduled.simulate_keystroke("pageup");
    scheduled.read(|view, _| assert_eq!(indices(view), [1, 0]));
    scheduled.update(|view, window, cx| {
        assert!(view.dispatch_registered(background("SetDefaultPageSetting"), window, cx));
    });
    scheduled.draw();
    scheduled.read(|view, _| {
        assert_eq!(indices(view), [2]);
        assert_eq!(
            view.book_setting().sort_mode,
            PageSortMode::FileNameDescending
        );
        let order = view.page_list.listing.as_ref().unwrap().order();
        assert_eq!(
            slots.map(|slot| order.ordinal(slot)),
            [Some(2), Some(1), Some(0)]
        );
    });

    // Closure-backed FrameLoader: 4 wide pages in facing mode with single_first_page
    // gives frames [0], [1, 2], [3]. Step to [3], then batch Turn::Previous +
    // SetDefaultPageSetting to exercise FrameLoader's batch reload and frame.restart().
    let mut direct = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Direct reset".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    single_first_page: true,
                    single_last_page: true,
                    wide_page: false,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            || {
                Ok((NonZeroUsize::new(4).unwrap(), |index| {
                    Ok(picture(index, 800, 400))
                }))
            },
            window,
            cx,
        )
    });
    direct.draw();
    direct.simulate_keystroke("pagedown");
    direct.read(|view, _| assert_eq!(indices(view), [2, 1]));
    direct.simulate_keystroke("pagedown");
    direct.read(|view, _| assert_eq!(indices(view), [3]));
    direct.update(|view, window, cx| {
        assert!(view.dispatch_registered(background("PrevPage"), window, cx));
        assert!(view.dispatch_registered(background("SetDefaultPageSetting"), window, cx));
    });
    direct.draw();
    direct.read(|view, _| {
        assert_eq!(indices(view), [1]);
        let page1 = view.visible[0].as_ref().unwrap();
        assert_eq!(page1.placement.portion, PagePortion::Left);
        assert_eq!(view.book_setting().page_mode, PageMode::SinglePage);
        assert!(view.book_setting().divide_page);
    });
}

#[test]
fn tracking_reapplies_stretch_without_changing_book_scale() {
    let book = BookSetting {
        base_scale: 2.0,
        ..BookSetting::default()
    };
    let mut sizing = ReaderSizing::new(&ReaderOptions {
        stretch: ReaderStretch {
            tracking: true,
            ..ReaderStretch::default()
        },
        ..ReaderOptions::default()
    });
    let policy = sizing.preferences.policy;
    let measure = |width: f64| {
        policy
            .measure(
                Rect::from_size(100.0, 200.0),
                None,
                Rect::from_size(width, 300.0),
                0.0,
                0.0,
            )
            .unwrap()
    };
    let frame = measure(150.0);
    let first = sizing.fit(frame, 0.0, 1.0, false, 0).unwrap();
    assert!(first.at_origin);
    assert_eq!(
        frame.place(sizing.base_scale(&book), first.scale).0.scale,
        3.0
    );
    // Tracking waits for a change: a zoom the user made is not undone.
    assert_eq!(sizing.fit(frame, 0.0, 1.5, false, 0), None);
    // A rotation is not a change tracking follows.
    assert_eq!(sizing.fit(frame, 90.0, 1.5, false, 0), None);
    // A resize keeps the zoom's ratio to the fitted size, both fitted at the
    // angle in effect now, and releases the frame from its origin.
    let wider = measure(200.0);
    let ratio = wider.refit_scale_at(90.0) * 1.5 / frame.refit_scale_at(90.0);
    assert_ne!(
        ratio,
        wider.refit_scale_at(0.0) * 1.5 / frame.refit_scale_at(0.0)
    );
    assert_eq!(
        sizing.fit(wider, 90.0, 1.5, false, 0),
        Some(Fit {
            scale: ratio,
            at_origin: false
        })
    );
    // A new frame fits again, at its origin.
    assert_eq!(
        sizing.fit(wider, 90.0, 1.5, false, 1),
        Some(Fit {
            scale: wider.refit_scale_at(90.0),
            at_origin: true
        })
    );
    // Changing stretch limits or automatic rotation on the same frame refits at origin.
    let no_enlarge = StretchPolicy {
        allow_up: false,
        ..policy
    }
    .measure(
        Rect::from_size(100.0, 200.0),
        None,
        Rect::from_size(200.0, 300.0),
        0.0,
        0.0,
    )
    .unwrap();
    assert_eq!(
        sizing.fit(no_enlarge, 90.0, 1.5, false, 1),
        Some(Fit {
            scale: no_enlarge.refit_scale_at(90.0),
            at_origin: true
        })
    );
    let auto_rotated = no_enlarge.with_auto_rotation(90.0);
    assert_eq!(
        sizing.fit(auto_rotated, 0.0, 1.5, false, 1),
        Some(Fit {
            scale: auto_rotated.refit_scale_at(0.0),
            at_origin: true
        })
    );
    // A shared zoom is never tracked, but an explicit refit still applies.
    let frame = measure(150.0);
    assert_eq!(sizing.fit(frame, 0.0, 1.0, true, 1), None);
    sizing.refit_requested = true;
    assert!(sizing.fit(frame, 0.0, 1.0, true, 1).is_some());
}

#[test]
fn a_divided_actual_size_page_keeps_a_pixel_when_its_crop_is_subpixel() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Tiny split".into(),
            ReaderOptions {
                book: BookSetting {
                    divide_page: true,
                    ..BookSetting::default()
                },
                frames: FrameConfig {
                    divide_rate: 0.1,
                    ..FrameConfig::default()
                },
                ..ReaderOptions::default()
            },
            || Ok((NonZeroUsize::MIN, |index| Ok(picture(index, 3, 2)))),
            window,
            cx,
        )
    });
    window.simulate_keystroke("0");
    for (portion, rect) in [
        (PagePortion::Right, Rect::new(2.0, 0.0, 3.0, 2.0)),
        (PagePortion::Left, Rect::new(0.0, 0.0, 1.0, 2.0)),
    ] {
        window.read(|view, cx| {
            let page = view.visible_page(0).unwrap();
            assert_eq!(page.placement.portion, portion);
            assert_eq!(page.geometry(view.frames, true, cx).source, rect);
        });
        window.simulate_keystroke("pagedown");
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a private headless Wayland session"]
fn stretch_frame_work_on_a_32k_tiled_page() {
    use gpui_kit::{
        Bounds, WindowBounds, WindowOptions, point,
        profiler::{FrameEvent, FrameTimingCollector, set_trace_enabled},
        size,
    };

    let runtime = std::env::var("XDG_RUNTIME_DIR").expect("private Wayland runtime");
    assert_eq!(
        std::env::var("LT_STRETCH_REFERENCE_RUNTIME").as_deref(),
        Ok(runtime.as_str())
    );
    assert!(std::env::var_os("DISPLAY").is_none());
    let display = std::env::var("WAYLAND_DISPLAY").expect("private Wayland display");
    assert!(!display.contains('/'));
    assert!(std::path::Path::new(&runtime).join(display).exists());

    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        assert!(set_trace_enabled(true));
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(2560.0), px(1440.0)));
        let window = crate::window::open(
            WindowOptions {
                window_bounds: Some(WindowBounds::Fullscreen(bounds)),
                ..WindowOptions::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    ReaderView::new(
                        "Stretch timing".into(),
                        || {
                            Ok((NonZeroUsize::MIN, |index| {
                                Ok(picture(index, 32_768, 32_768))
                            }))
                        },
                        window,
                        cx,
                    )
                })
            },
        )
        .expect("headless Wayland reader opens");
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let mut collector = FrameTimingCollector::new();
            let mut milliseconds = Vec::new();
            let mut draw = Duration::ZERO;
            for index in 0..252 {
                let command = if index % 2 == 0 {
                    CommandId::ActualSize
                } else {
                    CommandId::FitToWindow
                };
                cx.update(|cx| {
                    window
                        .update(cx, |reader, window, cx| {
                            let viewport = window.viewport_size();
                            assert_eq!(viewport, size(px(2560.0), px(1440.0)));
                            assert!(
                                reader
                                    .dispatch_stretch(command.spec().invocation(None).unwrap(), cx)
                            );
                        })
                        .unwrap();
                });
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                for event in collector.collect_unseen() {
                    match event {
                        FrameEvent::Draw(timing) if timing.window_id == window.window_id() => {
                            draw += timing.draw_duration();
                        }
                        FrameEvent::Present(timing)
                            if timing.window_id == window.window_id() && !draw.is_zero() =>
                        {
                            let work = std::mem::take(&mut draw) + timing.present_duration();
                            if index >= 12 {
                                milliseconds.push(work.as_secs_f64() * 1000.0);
                            }
                        }
                        _ => {}
                    }
                }
            }
            let summary = crate::probe::Summary::of(milliseconds);
            println!("32k² page, 2560×1440 viewport, draw and present in ms: {summary:?}");
            assert!(summary.count >= 230, "{summary:?}");
            assert!(summary.p95 <= 4.0, "{summary:?}");
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

#[test]
fn actual_size_keeps_one_image_pixel_per_device_pixel() {
    use gpui_kit::{HeadlessAppContext, NoopTextSystem, size};
    use lt_core::geom::Point;

    const WIDTH: u32 = 521;
    const HEIGHT: u32 = 127;
    const BG: [u8; 4] = [18, 20, 23, 255];
    let pattern = Pattern::Checker1px;
    let mut app =
        HeadlessAppContext::with_platform(Arc::new(NoopTextSystem::new()), Arc::new(()), || {
            if cfg!(target_os = "linux") {
                gpui_kit::platform::current_headless_renderer()
            } else {
                Ok(None)
            }
        });
    app.update(|cx| cx.set_reduce_motion(true));
    let window = app
        .open_window(size(px(640.0), px(360.0)), |window, cx| {
            cx.new(|cx| {
                without_slider(ReaderView::new(
                    "Pixel grid".into(),
                    move || {
                        Ok((NonZeroUsize::MIN, move |_| {
                            Ok(LoadedPage {
                                animation: None,
                                video: None,
                                vector: None,
                                pixel_aspect: 1.3,
                                name: "Grid".into(),
                                sprites: Arc::new(TestCard::new(
                                    Pyramid::new(WIDTH, HEIGHT, TileGrid::DEFAULT),
                                    pattern,
                                    Duration::ZERO,
                                )),
                            })
                        }))
                    },
                    window,
                    cx,
                ))
            })
        })
        .unwrap();
    let draw = |app: &mut HeadlessAppContext| {
        for _ in 0..12 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
    };
    let press = |app: &mut HeadlessAppContext, key| {
        app.update_window(window.into(), |_, window, cx| {
            window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
        })
        .unwrap();
    };
    draw(&mut app);
    press(&mut app, "0");

    // Keep the same reader and atlas as the window changes DPI.
    for (scale, x, y) in [
        (1.0f32, 60, 141),
        (1.25, 140, 192),
        (1.5, 220, 243),
        (2.0, 380, 345),
    ] {
        app.update_window(window.into(), |_, window, _| window.set_scale_factor(scale))
            .unwrap();
        draw(&mut app);
        window
            .read_with(&app, |reader, cx| {
                assert_eq!(reader.sizing.selection.mode(), StretchMode::ActualSize);
                let visible = reader.visible_page(0).unwrap();
                let geometry = visible.geometry(reader.frames, true, cx);
                let scale = f64::from(scale);
                let viewport = Rect::new(0.0, 48.0 * scale, 640.0 * scale, 360.0 * scale);
                let policy = StretchPolicy {
                    mode: StretchMode::ActualSize,
                    ..StretchPolicy::default()
                };
                let frame = policy
                    .measure(geometry.display(), None, viewport, 8.0 * scale, 0.0)
                    .unwrap();
                let view = geometry.view(frame.place(1.0, 1.0).0, frame.canvas(), true);
                assert_eq!(
                    view.viewport,
                    Rect::new(
                        f64::from(x),
                        f64::from(y),
                        f64::from(x + WIDTH),
                        f64::from(y + HEIGHT)
                    )
                );
                assert_eq!(
                    view.source_to_device.apply(Point::new(510.5, 1.5)),
                    Point::new(f64::from(x) + 510.5, f64::from(y) + 1.5)
                );
            })
            .unwrap();

        if cfg!(target_os = "linux") {
            let pixels = app
                .capture_screenshot(window.into())
                .expect("headless renderer reads back");
            for dy in 0..HEIGHT {
                for dx in 0..WIDTH {
                    assert_eq!(
                        pixels.get_pixel(x + dx, y + dy).0,
                        pattern.sample(dx, dy, WIDTH, HEIGHT),
                        "{scale}× at source ({dx}, {dy})"
                    );
                }
            }
            for (x, y) in [(x - 1, y), (x, y - 1), (x + WIDTH, y), (x, y + HEIGHT)] {
                assert_eq!(pixels.get_pixel(x, y).0, BG, "{scale}× at ({x}, {y})");
            }
        }
    }
    press(&mut app, "f");
    draw(&mut app);
    if cfg!(target_os = "linux") {
        assert_ne!(
            app.capture_screenshot(window.into())
                .unwrap()
                .get_pixel(379, 405)
                .0,
            BG
        );
    }
}

/// A mount that always answers. Work behind its guard runs on a thread of
/// its own, so it can wait for a test without holding up the executor.
#[derive(Debug)]
pub(super) struct AnsweringMount;

impl lt_core::read_guard::ReadGuard for AnsweringMount {
    fn stalled_for(&self, _: std::time::Instant) -> Option<Duration> {
        None
    }

    fn abandon(&self) {}
}

type PreviewAttempts = Arc<Mutex<Vec<(usize, DecodeUrgency, u64)>>>;

#[derive(Default)]
pub(super) struct ScheduledTestBook {
    pub requests: Arc<Mutex<Vec<(usize, Quality)>>>,
    bad_page: Option<usize>,
    large: bool,
    asymmetric: bool,
    wide_neighbor: bool,
    wide_first: bool,
    refuse_detail: bool,
    /// Detail decodes come out at the preview's `detail` hint size.
    sharp_detail: bool,
    listing_error: bool,
    listing_update: Option<(NonZeroUsize, usize)>,
    preview_credit: Option<(u64, PreviewAttempts)>,
    missing_page: Option<usize>,
    /// Page 1's preview seeks a solid archive: it reports each sample, then
    /// the seek's end, and then decodes, each after the test sends a step.
    solid_seek: Option<(
        Vec<lt_format_api::MemberProgress>,
        async_channel::Receiver<()>,
    )>,
}

impl ScheduledTestBook {
    /// A book whose page `index` fails to decode at any quality.
    pub(super) fn damaged(index: usize) -> Self {
        Self {
            bad_page: Some(index),
            ..Self::default()
        }
    }
}

impl ScheduledBook for ScheduledTestBook {
    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        if self.listing_error {
            return Err("changed central directory".into());
        }
        Ok(self.listing_update.take())
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        _: Option<DetailHint>,
        urgency: DecodeUrgency,
        _: lt_sched::still::Limits,
    ) -> Result<DecodeJob, String> {
        use lt_sched::still::{Bytes, Device, Work};

        if self.missing_page == Some(index) {
            return Err("source changed after listing".into());
        }
        let requests = Arc::clone(&self.requests);
        let bad_page = self.bad_page;
        let solid_seek = self
            .solid_seek
            .clone()
            .filter(|_| index == 1 && quality == Quality::Preview);
        let preview_credit = self
            .preview_credit
            .clone()
            .filter(|_| quality == Quality::Preview);
        let input = match urgency {
            DecodeUrgency::Retry(credit) | DecodeUrgency::PrefetchRetry(credit) => credit.input,
            _ => 1,
        };
        let size = if self.asymmetric {
            [(320, 600), (1536, 600)][index]
        } else if self.large {
            (1024, 1024)
        } else if (self.wide_neighbor && index == 1) || (self.wide_first && index == 0) {
            (40, 32)
        } else {
            (24, 32)
        };
        let size = if self.sharp_detail && quality == Quality::Detail {
            (48, 64)
        } else {
            size
        };
        let detail =
            (index > 0 || self.listing_error || self.refuse_detail) && quality == Quality::Preview;
        // A seek waits for the test on a thread of its own, as a guarded read
        // does, and not on the executor the test runs.
        let seeks = solid_seek.is_some();
        Ok(DecodeJob {
            guard: seeks
                .then(|| Arc::new(AnsweringMount) as Arc<dyn lt_core::read_guard::ReadGuard>),
            key: DecodeKey {
                source: lt_core::locator::RootLocator {
                    path: "virtual book".into(),
                    stamp: lt_core::locator::FileStamp {
                        id: None,
                        links: None,
                        size: 1,
                        modified: None,
                        changed: None,
                    },
                },
                member: Some(lt_core::locator::DecodeMember::ZipSlot(index as u64)),
                provider: "test@1".into(),
                name: format!("page {index}").into(),
                quality,
            },
            work: Work {
                data: Arc::new(move |_, progress: decode::ArchiveProgress| {
                    requests.lock().unwrap().push((index, quality));
                    if let Some((samples, steps)) = &solid_seek {
                        let samples = samples.iter().copied().map(Some);
                        for sample in samples.chain([None]) {
                            if steps.recv_blocking().is_err() {
                                return Err(DecodeFailure::Page("seek abandoned".into()));
                            }
                            progress.report(sample);
                        }
                        if steps.recv_blocking().is_err() {
                            return Err(DecodeFailure::Page("decode abandoned".into()));
                        }
                    }
                    if let Some((required, attempts)) = &preview_credit {
                        attempts.lock().unwrap().push((index, urgency, input));
                        if *required > input {
                            return Err(DecodeFailure::Credit {
                                bytes: DecodeCredit {
                                    input: *required,
                                    scratch: None,
                                },
                                error: "more encoded input credit required".into(),
                            });
                        }
                    }
                    if bad_page == Some(index) {
                        return Err(DecodeFailure::Page("damaged member".into()));
                    }
                    Ok(DecodeOutput {
                        page: picture(index, size.0, size.1),
                        bytes: if size.0 == 1024 { 5_505_024 } else { 0 },
                        display_size: (f64::from(size.0), f64::from(size.1)),
                        detail: detail.then_some(DetailHint {
                            input: 1,
                            oriented_size: (48, 64),
                            frame_bytes: 4,
                            frame_limit: u64::MAX,
                            peak_output: 4,
                            scratch: 0,
                            narrowed: None,
                        }),
                    })
                }),
                device: if seeks {
                    Device::Serial(9)
                } else {
                    Device::Local(0)
                },
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input,
                    scratch: 1,
                    output: if self.refuse_detail && quality == Quality::Detail {
                        1 << 40
                    } else if self.large {
                        8 << 20
                    } else {
                        TileGrid::DEFAULT.sprite_bytes()
                    },
                },
            },
        })
    }
}

#[test]
fn the_reader_retries_visible_and_speculative_previews_with_measured_credit() {
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&attempts);
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Decode credit".into(),
            ReaderOptions::default(),
            lt_sched::still::Limits::default(),
            move || {
                Ok((
                    2.try_into().unwrap(),
                    ScheduledTestBook {
                        preview_credit: Some((4096, attempts)),
                        ..Default::default()
                    },
                ))
            },
            window,
            cx,
        )
    });
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(view.status.is_none());
    });
    let previews = |index| {
        log.lock()
            .unwrap()
            .iter()
            .filter_map(|&(page, urgency, input)| (page == index).then_some((urgency, input)))
            .collect::<Vec<_>>()
    };
    let credit = DecodeCredit {
        input: 4096,
        scratch: None,
    };
    assert_eq!(
        previews(0),
        [
            (DecodeUrgency::Visible, 1),
            (DecodeUrgency::Retry(credit), 4096)
        ]
    );
    let prefetched = [
        (DecodeUrgency::Prefetch, 1),
        (DecodeUrgency::PrefetchRetry(credit), 4096),
    ];
    assert_eq!(previews(1), prefetched);
    window.simulate_keystrokes("pagedown");
    window.read(|view, _| {
        assert_eq!(indices(view), [1]);
        assert!(view.status.is_none());
        assert!(!view.loading);
    });
    assert_eq!(previews(1), prefetched);
}

#[test]
fn a_scheduled_listing_remaps_the_anchor_and_reports_a_missing_future_page() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Completed listing".into(),
            ReaderOptions::default(),
            lt_sched::still::Limits::default(),
            || {
                Ok((
                    1.try_into().unwrap(),
                    ScheduledTestBook {
                        listing_update: Some((3.try_into().unwrap(), 1)),
                        missing_page: Some(2),
                        ..Default::default()
                    },
                ))
            },
            window,
            cx,
        )
    });
    window.read(|view, _| {
        assert_eq!(indices(view), [1]);
        assert!(view.status.is_none());
    });
    window.simulate_keystrokes("pagedown");
    window.read(|view, _| {
        assert_eq!(
            view.status.as_deref(),
            Some("Page 3 — source changed after listing")
        );
        assert!(!view.loading);
    });
}

#[test]
fn scheduled_navigation_keeps_its_fallback_until_current_pixels_arrive() {
    for show_loading in [true, false] {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let records = Arc::clone(&requests);
        let mut app = TestApp::new();
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Scheduled".into(),
                ReaderOptions {
                    show_loading,
                    ..ReaderOptions::default()
                },
                lt_sched::still::Limits::low_memory(),
                move || {
                    Ok((
                        4.try_into().unwrap(),
                        ScheduledTestBook {
                            requests,
                            bad_page: Some(3),
                            large: false,
                            ..ScheduledTestBook::default()
                        },
                    ))
                },
                window,
                cx,
            )
        });
        window.read(|view, cx| {
            assert_eq!(indices(view), [0]);
            let model = view.visible_page(0).unwrap().model.read(cx);
            assert!(
                model
                    .sprite(lt_core::pyramid::TileKey {
                        level: 0,
                        col: 0,
                        row: 0
                    })
                    .is_some()
            );
        });
        window.update(|view, window, cx| {
            let turn = KeyDownEvent {
                keystroke: Keystroke::parse("pagedown").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            view.key_down(&turn, window, cx);
            let obsolete = LoadedFrame {
                book: BookSetting::default(),
                frame: PageFrame::resolve(
                    FrameAnchor::at(2),
                    4.try_into().unwrap(),
                    &BookSetting::default(),
                    FrameConfig::default(),
                    |_| Some((24, 32)),
                )
                .unwrap(),
                anchor: 2,
                count: 4.try_into().unwrap(),
                pages: vec![(
                    PagePlacement {
                        index: 2,
                        portion: PagePortion::Whole,
                    },
                    Ok(page(2)),
                )],
                intent: Some(0),
                answers: None,
                sort_mode: None,
                listing: None,
                thumbnails: None,
                refinement: false,
                edge: None,
                restated: false,
                refined: false,
                epoch: 0,
                seeds: vec![],
                detail_error: None,
                strip_window: None,
                strip_pages: vec![],
                provisional: false,
                settled_same_page: false,
            };
            view.apply(Ok(obsolete), window, cx);
            assert_eq!(indices(view), [0]);
            assert!(view.loading);
            assert_eq!(view.show_loading, show_loading);
        });
        window.read(|view, _| {
            assert_eq!(indices(view), [1]);
            assert!(!view.loading);
        });
        assert!(records.lock().unwrap().contains(&(1, Quality::Detail)));
        window.simulate_keystrokes("pagedown pagedown");
        window.read(|view, _| {
            assert!(!view.loading);
            assert_eq!(view.status.as_deref(), Some("Page 4 — damaged member"));
            assert!(!indices(view).is_empty());
        });
    }
}

#[test]
fn the_next_spread_gets_both_previews_before_detail_in_the_reader() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&requests);
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Facing".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            lt_sched::still::Limits::default(),
            move || {
                Ok((
                    4.try_into().unwrap(),
                    ScheduledTestBook {
                        requests,
                        bad_page: None,
                        large: false,
                        ..ScheduledTestBook::default()
                    },
                ))
            },
            window,
            cx,
        )
    });
    window.read(|view, _| assert_eq!(indices(view), [1, 0]));
    {
        let log = log.lock().unwrap();
        let order = |index, quality| {
            log.iter()
                .position(|entry| *entry == (index, quality))
                .unwrap()
        };
        for last in [2, 3] {
            for first in [2, 3] {
                assert!(order(first, Quality::Preview) < order(last, Quality::Detail));
            }
        }
    }
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [3, 2]));
    let log = log.lock().unwrap();
    for page in [2, 3] {
        assert_eq!(
            log.iter()
                .filter(|entry| **entry == (page, Quality::Preview))
                .count(),
            1
        );
    }
}

#[test]
fn scheduled_windows_share_a_tile_allocation() {
    let mut app = TestApp::new();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut open = || {
        let requests = requests.clone();
        app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Shared".into(),
                ReaderOptions::default(),
                lt_sched::still::Limits::low_memory(),
                move || {
                    Ok((
                        1.try_into().unwrap(),
                        ScheduledTestBook {
                            requests,
                            bad_page: None,
                            large: true,
                            ..ScheduledTestBook::default()
                        },
                    ))
                },
                window,
                cx,
            )
        })
    };
    let mut left = open();
    let mut right = open();
    let tile = lt_core::pyramid::TileKey {
        level: 0,
        col: 1,
        row: 1,
    };
    for window in [&mut left, &mut right] {
        window.update(|view, window, cx| {
            let page = view.visible_page(0).unwrap();
            let id = window.window_handle().window_id().as_u64();
            page.model
                .update(cx, |model, cx| model.set_demand(id, vec![tile], cx));
        });
    }
    let first = left.read(|view, cx| {
        view.visible_page(0)
            .unwrap()
            .model
            .read(cx)
            .sprite(tile)
            .unwrap()
            .clone()
    });
    let second = right.read(|view, cx| {
        view.visible_page(0)
            .unwrap()
            .model
            .read(cx)
            .sprite(tile)
            .unwrap()
            .clone()
    });
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(
        requests.lock().unwrap().as_slice(),
        &[(0, Quality::Preview)]
    );
}

#[test]
fn two_preview_spreads_fit_the_minimum_reader_cache() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        use lt_sched::still::Limits;

        let defaults = Limits::default();
        let decoded = 32 << 20;
        let limits = Limits {
            decoded,
            bytes: defaults.bytes - defaults.decoded + decoded,
            prefetch: 0,
            ..defaults
        };
        ReaderView::with_scheduled_loader(
            "Small cache".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            limits,
            || {
                Ok((
                    4.try_into().unwrap(),
                    ScheduledTestBook {
                        requests: Arc::new(Mutex::new(Vec::new())),
                        bad_page: None,
                        large: true,
                        ..ScheduledTestBook::default()
                    },
                ))
            },
            window,
            cx,
        )
    });
    window.read(|view, _| assert_eq!(indices(view), [1, 0]));
    window.simulate_keystroke("pagedown");
    window.read(|view, _| {
        assert_eq!(indices(view), [3, 2], "reader status: {:?}", view.status);
        assert!(!view.loading);
    });
}

#[test]
fn facing_navigation_keeps_the_width_that_excluded_a_neighbor() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Mixed sizes".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            lt_sched::still::Limits {
                prefetch: 0,
                ..Default::default()
            },
            || {
                Ok((
                    3.try_into().unwrap(),
                    ScheduledTestBook {
                        wide_neighbor: true,
                        ..Default::default()
                    },
                ))
            },
            window,
            cx,
        )
    });
    window.read(|view, _| assert_eq!(indices(view), [0]));
    window.simulate_keystrokes("pageup pagedown");
    window.read(|view, _| assert_eq!(indices(view), [1]));
}

#[test]
fn scheduled_refinement_keeps_listing_and_detail_diagnostics_visible() {
    for listing_error in [true, false] {
        let mut app = TestApp::new();
        let window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Preview".into(),
                ReaderOptions::default(),
                lt_sched::still::Limits::default(),
                move || {
                    Ok((
                        1.try_into().unwrap(),
                        ScheduledTestBook {
                            listing_error,
                            refuse_detail: !listing_error,
                            ..Default::default()
                        },
                    ))
                },
                window,
                cx,
            )
        });
        window.read(|view, _| {
            assert_eq!(indices(view), [0]);
            let expected = if listing_error {
                "changed central directory"
            } else {
                "Page 1 detail — Page exceeds the decode budget"
            };
            assert_eq!(view.status.as_deref(), Some(expected));
        });
    }
}

#[test]
fn a_hidden_actual_size_page_releases_its_shared_tiles() {
    use gpui_kit::{HeadlessAppContext, NoopTextSystem, size};

    let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
    let window = cx
        .open_window(size(px(2400.0), px(800.0)), |window, cx| {
            cx.new(|cx| {
                ReaderView::with_scheduled_loader(
                    "Asymmetric spread".into(),
                    ReaderOptions {
                        book: BookSetting {
                            page_mode: PageMode::WidePage,
                            wide_page: false,
                            ..BookSetting::default()
                        },
                        stretch: ReaderStretch {
                            policy: StretchPolicy {
                                mode: StretchMode::ActualSize,
                                ..StretchPolicy::default()
                            },
                            ..ReaderStretch::default()
                        },
                        // The narrow page is hidden only when the spread is
                        // centred, rather than starting at the reading edge.
                        transforms: TransformPreferences {
                            view_horizontal_origin: lt_core::pan_zoom::HorizontalOrigin::Center,
                            ..TransformPreferences::default()
                        },
                        ..ReaderOptions::default()
                    },
                    lt_sched::still::Limits {
                        decoded: 32 << 20,
                        prefetch: 0,
                        ..Default::default()
                    },
                    || {
                        Ok((
                            2.try_into().unwrap(),
                            ScheduledTestBook {
                                asymmetric: true,
                                ..Default::default()
                            },
                        ))
                    },
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    let paint = |cx: &mut HeadlessAppContext| {
        for _ in 0..5 {
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            cx.run_until_parked();
        }
    };
    cx.run_until_parked();
    paint(&mut cx);
    let tile = TileGrid::DEFAULT.sprite_bytes();
    let narrow = window
        .read_with(&cx, |view, cx| {
            let page = view
                .visible
                .iter()
                .flatten()
                .find(|page| page.placement.index == 0)
                .unwrap();
            assert!(page.model.read(cx).cached_bytes() > tile);
            assert!(page.atlas.borrow().atlas_bytes() > tile);
            page.model.clone()
        })
        .unwrap();

    window
        .update(&mut cx, |_, window, cx| {
            window.resize(size(px(480.0), px(800.0)));
            window.bounds_changed(cx);
        })
        .unwrap();
    paint(&mut cx);
    assert_eq!(narrow.read_with(&cx, |model, _| model.cached_bytes()), tile);
    window
        .read_with(&cx, |view, _| {
            let page = view
                .visible
                .iter()
                .flatten()
                .find(|page| page.placement.index == 0)
                .unwrap();
            assert_eq!(page.atlas.borrow().atlas_bytes(), 0);
        })
        .unwrap();
}

#[test]
fn registered_rotate_and_flip_commands_share_shortcut_state_and_respect_retention() {
    use lt_core::view_transform::{FlipAxis, TransformCenter};

    let preferences = TransformPreferences {
        keep_angle: true,
        keep_flip: true,
        keep_flip_books: true,
        rotate_center: TransformCenter::Cursor,
        flip_center: TransformCenter::Target,
        ..TransformPreferences::default()
    };
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Transforms".into(),
            ReaderOptions {
                transforms: preferences,
                ..ReaderOptions::default()
            },
            || Ok((2.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    app.update(|cx| {
        cx.update_window(window.handle().into(), |_, window, cx| {
            window.draw(cx).clear(cx)
        })
        .unwrap();
    });
    window.simulate_mouse_move(gpui_kit::point(px(300.0), px(250.0)));
    window.update(|view, window, cx| {
        assert!(!view.dispatch_transform(background("SetBackgroundWhite"), window, cx));
        let invoke = |name: &str, arg| {
            resolve_neeview(name)
                .unwrap()
                .invocation(arg)
                .unwrap()
                .unwrap()
        };
        let rotation = invoke(
            "ViewRotateRight",
            Some(Argument::Rotate {
                degrees: 45,
                stretch: true,
            }),
        );
        assert!(view.dispatch_transform(rotation, window, cx));
        assert_eq!(view.transforms.manual.angle(), 45.0);
        assert!(view.sizing.refit_requested);
        let flip = invoke(
            "ToggleViewFlipHorizontal",
            Some(Argument::Toggle(lt_command::ToggleMode::On)),
        );
        assert!(view.dispatch_transform(flip, window, cx));
        assert_eq!(view.transforms.manual.angle(), -45.0);
        assert!(view.transforms.manual.flipped(FlipAxis::Horizontal));
    });
    window.simulate_keystrokes("v [ pagedown");
    window.read(|view, _| {
        assert_eq!(indices(view), [1]);
        assert!(view.transforms.manual.flipped(FlipAxis::Horizontal));
        assert!(view.transforms.manual.flipped(FlipAxis::Vertical));
        assert_eq!(view.transforms.manual.angle(), 0.0);
    });
    window.simulate_mouse_move(gpui_kit::point(px(140.0), px(180.0)));
    window.simulate_keystroke("]");
    window.read(|view, _| {
        let (_, centre) = view.transforms.centres.unwrap();
        assert_ne!(view.transforms.manual.target(centre), centre);
    });
    window.simulate_keystrokes("shift-] n n");
    window.read(|view, _| {
        let (_, centre) = view.transforms.centres.unwrap();
        assert_eq!(view.transforms.manual.target(centre), centre);
        assert_eq!(view.transforms.manual.angle(), 90.0);
        assert_eq!(view.transforms.filter, Filter::Bilinear);
    });
    window.update(|view, window, cx| {
        let (_, outgoing) = view.release_book(window, cx);
        view.inherit_book_transform(outgoing);
        assert_eq!(view.transforms.manual.angle(), 0.0);
        assert!(view.transforms.manual.flipped(FlipAxis::Horizontal));
        assert!(view.transforms.manual.flipped(FlipAxis::Vertical));
        view.set_transform_preferences(TransformPreferences::default(), cx);
        assert!(!view.transforms.manual.flipped(FlipAxis::Horizontal));
        assert!(!view.transforms.manual.flipped(FlipAxis::Vertical));
    });
}

#[test]
fn reader_presents_refined_auto_rotation_and_flips_at_fractional_dpi() {
    use gpui_kit::{HeadlessAppContext, NoopTextSystem, size};
    use lt_core::book_setting::AutoRotate;
    use lt_raster::source::LevelSprites;

    const COLORS: [[u8; 4]; 4] = [
        [231, 47, 66, 255],
        [20, 164, 94, 255],
        [46, 91, 210, 255],
        [247, 184, 24, 255],
    ];
    let mut app =
        HeadlessAppContext::with_platform(Arc::new(NoopTextSystem::new()), Arc::new(()), || {
            if cfg!(target_os = "linux") {
                gpui_kit::platform::current_headless_renderer()
            } else {
                Ok(None)
            }
        });
    app.update(|cx| cx.set_reduce_motion(true));
    let window = app
        .open_window(size(px(321.0), px(240.0)), |window, cx| {
            window.set_scale_factor(1.25);
            cx.new(|cx| {
                without_slider(ReaderView::with_options(
                    "Orientation".into(),
                    ReaderOptions {
                        book: BookSetting {
                            auto_rotate: AutoRotate::ForcedRight,
                            ..BookSetting::default()
                        },
                        input: flip_on_q(),
                        ..ReaderOptions::default()
                    },
                    || {
                        Ok((NonZeroUsize::MIN, |_| {
                            let rgba = (0u32..48)
                                .flat_map(|y| {
                                    (0..64).flat_map(move |x| {
                                        if (24..40).contains(&x) && (16..32).contains(&y) {
                                            let channel =
                                                if (x + y).is_multiple_of(2) { 0 } else { 255 };
                                            [channel, channel, channel, 255]
                                        } else {
                                            COLORS[usize::from(y >= 24) * 2 + usize::from(x >= 32)]
                                        }
                                    })
                                })
                                .collect();
                            Ok(LoadedPage {
                                animation: None,
                                video: None,
                                vector: None,
                                pixel_aspect: 1.0,
                                name: "Orientation chart".into(),
                                sprites: Arc::new(LevelSprites::from_rgba(64, 48, rgba, 1)),
                            })
                        }))
                    },
                    window,
                    cx,
                ))
            })
        })
        .unwrap();
    let draw = |app: &mut HeadlessAppContext| {
        for _ in 0..4 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
    };
    let press = |app: &mut HeadlessAppContext, key| {
        app.update_window(window.into(), |_, window, cx| {
            window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
        })
        .unwrap();
    };
    draw(&mut app);
    press(&mut app, "0");
    for (key, order) in [
        (None, [2, 0, 3, 1]),
        (Some("q"), [0, 2, 1, 3]),
        (Some("v"), [1, 3, 0, 2]),
    ] {
        if let Some(key) = key {
            press(&mut app, key);
        }
        if key == Some("q") {
            press(&mut app, "n");
        }
        draw(&mut app);
        app.advance_clock(Duration::from_millis(120));
        draw(&mut app);
        if !cfg!(target_os = "linux") {
            continue;
        }
        let screenshot = app
            .capture_screenshot(window.into())
            .expect("Linux headless pixel readback");
        for (sample, (x, y)) in [(186, 164), (214, 164), (186, 196), (214, 196)]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                screenshot.get_pixel(x, y).0,
                COLORS[order[sample]],
                "{key:?} at {x},{y}"
            );
        }
        let parity = u32::from(key == Some("q"));
        for y in 174..186 {
            for x in 194..206 {
                let channel = if (x + y + parity).is_multiple_of(2) {
                    0
                } else {
                    255
                };
                assert_eq!(
                    screenshot.get_pixel(x, y).0,
                    [channel, channel, channel, 255],
                    "refined one-to-one pixels for {key:?} at {x},{y}"
                );
            }
        }
    }
}

#[test]
fn transform_survives_a_scheduled_source_revision_with_its_own_sample_grid() {
    use lt_core::view_transform::FlipAxis;

    let mut app = TestApp::new();
    let mut window = open_sortable_reader(&mut app, BookSetting::default(), Arc::default());
    window.simulate_keystroke("pagedown");
    app.update(|cx| {
        cx.update_window(window.handle().into(), |_, window, cx| {
            window.draw(cx).clear(cx)
        })
        .unwrap();
    });
    window.simulate_keystrokes("] q n");
    window.update(|view, window, cx| {
        assert!(view.detailed);
        assert_eq!(view.transforms.manual.angle(), -45.0);
        assert!(view.transforms.manual.flipped(FlipAxis::Horizontal));
        assert_eq!(view.transforms.filter, Filter::Nearest);
        let detail = view.visible_page(0).unwrap().model.clone();

        // A turn can replace detail with the preview of the same occurrence
        // while the next frame is still being decoded.
        let mut fallback = view.fallback.clone().unwrap();
        fallback.refinement = true;
        view.apply(Ok(fallback), window, cx);
        let preview = view.visible_page(0).unwrap();
        assert_ne!(preview.model.entity_id(), detail.entity_id());
        let geometry = preview.geometry(view.frames, true, cx);
        assert_eq!(geometry.source, Rect::from_size(24.0, 32.0));
        assert_eq!(geometry.display(), Rect::from_size(48.0, 64.0));
        assert_eq!(view.transforms.manual.angle(), -45.0);
        assert!(view.transforms.manual.flipped(FlipAxis::Horizontal));
        assert_eq!(view.transforms.filter, Filter::Nearest);
    });
}

mod viewport {
    use super::*;
    use gpui_kit::{MouseButton, ScrollDelta, ScrollEvent, point};
    use lt_core::{
        pan_zoom::{Geometry, PageMoveType},
        view_transform::TransformPreferences,
    };

    /// A book of pages far larger than any test window, at actual size, so
    /// every page overflows the view on both axes.
    fn open(
        app: &mut TestApp,
        transforms: TransformPreferences,
        reduced_motion: bool,
    ) -> TestAppWindow<ReaderView> {
        open_sized(app, transforms, reduced_motion, 8000)
    }

    fn open_sized(
        app: &mut TestApp,
        transforms: TransformPreferences,
        reduced_motion: bool,
        height: u32,
    ) -> TestAppWindow<ReaderView> {
        open_with(
            app,
            ReaderOptions {
                transforms,
                input: flip_on_q(),
                ..ReaderOptions::default()
            },
            reduced_motion,
            (6000, height),
        )
    }

    /// Opens three pages of `size` at actual size with the given options.
    fn open_with(
        app: &mut TestApp,
        mut options: ReaderOptions,
        reduced_motion: bool,
        (width, height): (u32, u32),
    ) -> TestAppWindow<ReaderView> {
        app.update(|cx| cx.set_reduce_motion(reduced_motion));
        options.stretch = ReaderStretch {
            policy: StretchPolicy {
                mode: StretchMode::ActualSize,
                ..StretchPolicy::default()
            },
            ..ReaderStretch::default()
        };
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_options(
                "Zoom".into(),
                options,
                move || {
                    Ok((3.try_into().unwrap(), move |index| {
                        Ok(picture(index, width, height))
                    }))
                },
                window,
                cx,
            )
        });
        window.draw();
        window.draw();
        window
    }

    pub(super) fn run(
        window: &mut TestAppWindow<ReaderView>,
        name: &str,
        argument: Option<Argument>,
    ) -> bool {
        let command = resolve_neeview(name)
            .unwrap()
            .invocation(argument)
            .unwrap()
            .unwrap();
        let handled = window.update(|view, window, cx| match command.id() {
            CommandId::PanView
            | CommandId::ZoomIn
            | CommandId::ZoomOut
            | CommandId::ResetView
            | CommandId::NextScrollPage
            | CommandId::PreviousScrollPage => view.dispatch_view(command, window, cx),
            _ => unreachable!("not a view command"),
        });
        window.draw();
        handled
    }

    pub(super) fn geometry(window: &TestAppWindow<ReaderView>) -> Geometry {
        window.read(|view, _| view.transforms.geometry.expect("a placed frame"))
    }

    fn scale(window: &TestAppWindow<ReaderView>) -> f64 {
        window.read(|view, _| view.transforms.manual.scale())
    }

    /// The lines the platform reports for one notch, so these interaction
    /// tests do not depend on a Windows user's scroll-lines setting. The `y`
    /// of [`lines`] is in the three-line notches of Wayland and X11.
    fn lines_per_notch() -> f32 {
        lt_platform::wheel_scroll_lines().map_or(3.0, |setting| setting as f32)
    }

    fn lines(window: &mut TestAppWindow<ReaderView>, y: f32) {
        window.simulate_event(ScrollEvent {
            position: point(px(300.0), px(250.0)),
            delta: ScrollDelta::Lines(point(0.0, y * lines_per_notch() / 3.0)),
            modifiers: Default::default(),
            touch_phase: gpui_kit::TouchPhase::Moved,
            source: gpui_kit::ScrollSource::Pointer,
        });
        window.draw();
    }

    #[test]
    fn registered_view_commands_pan_zoom_reset_and_scroll_through_pages() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, TransformPreferences::default(), true);
        assert!(!window.read(|view, _| view.transforms.manual.scale() != 1.0));
        // A right-to-left page too large for the view starts at its top right.
        let start = geometry(&window);
        assert!((start.content.max.x - start.view.max.x).abs() < 1e-6);
        assert!((start.content.min.y - start.view.min.y).abs() < 1e-6);

        // A pan moves content a quarter of the view, and the origin no longer
        // holds the frame afterwards.
        assert!(run(&mut window, "ViewScrollLeft", None));
        let panned = geometry(&window);
        assert!(
            (panned.content.min.x - start.content.min.x - start.view.width() * 0.25).abs() < 1e-6
        );
        assert!(!window.read(|view, _| view.transforms.pan_zoom.anchored()));
        assert!(run(&mut window, "ViewScrollDown", None));
        let down = geometry(&window);
        assert!(
            (down.content.min.y - panned.content.min.y + start.view.height() * 0.25).abs() < 1e-6
        );

        // Zoom in and out about the view centre, snapping back to 100%.
        assert!(run(&mut window, "ViewScaleUp", None));
        assert_eq!(scale(&window), 1.2);
        let zoomed = geometry(&window);
        assert!((zoomed.content.width() - down.content.width() * 1.2).abs() < 1e-3);
        assert!(run(&mut window, "ViewScaleDown", None));
        assert_eq!(scale(&window), 1.0);

        // Reset clears the zoom and the displacement, as upstream's cleared
        // transform map does: the frame is centred, not at its origin.
        assert!(run(&mut window, "ViewScaleUp", None));
        assert!(run(&mut window, "ViewReset", None));
        assert_eq!(scale(&window), 1.0);
        assert_eq!(
            window.read(|view, _| view.transforms.manual.offset()),
            lt_core::geom::Point::default()
        );
        let reset = geometry(&window);
        assert!((reset.content.center().x - reset.view.center().x).abs() < 1.0);
        assert!((reset.content.center().y - reset.view.center().y).abs() < 1.0);

        // Other commands are not the viewport's.
        assert!(!window.update(|view, window, cx| view.dispatch_view(
            background("SetBackgroundWhite"),
            window,
            cx
        )));

        // Scroll-then-turn crosses the whole page before it turns, and only
        // then: every step before the page's end leaves the page selected.
        let mut steps = 0;
        loop {
            let g = geometry(&window);
            let at_end = (g.content.min.x - g.view.min.x).abs() < 10.0
                && (g.content.max.y - g.view.max.y).abs() < 10.0;
            assert!(run(&mut window, "NextScrollPage", None));
            window.draw();
            let page = window.read(|view, _| indices(view));
            if at_end {
                assert_eq!(page, [1], "the turn comes only at the end");
                break;
            }
            assert_eq!(page, [0], "step {steps} scrolled instead");
            steps += 1;
            assert!(steps < 200);
        }
        assert!(steps > 2, "a large page takes several steps");
        // The new page starts at its own origin, and the frame no longer
        // holds the old page's geometry.
        let entered = geometry(&window);
        assert!((entered.content.max.x - entered.view.max.x).abs() < 1e-6);
        // Back from the start of page 1 goes through it in reverse, to the
        // previous page's end.
        let mut back = 0;
        while window.read(|view, _| indices(view)) == [1] {
            assert!(run(&mut window, "PrevScrollPage", None));
            window.draw();
            back += 1;
            assert!(back < 200);
        }
        assert_eq!(window.read(|view, _| indices(view)), [0]);
        let end = geometry(&window);
        assert!((end.content.min.x - end.view.min.x).abs() < 1e-6);
        assert!((end.content.max.y - end.view.max.y).abs() < 1e-6);
    }

    #[test]
    fn wheel_notches_scroll_pages_and_the_right_button_zooms() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, TransformPreferences::default(), true);
        let start = geometry(&window).content;
        lines(&mut window, -3.0);
        let scrolled = geometry(&window).content;
        assert!(scrolled.min.y < start.min.y, "WheelDown scrolls forward");
        lines(&mut window, 3.0);
        assert!((geometry(&window).content.min.y - start.min.y).abs() < 1e-6);

        // A precise device sends fractions of a notch, which add up.
        let before = geometry(&window).content;
        window.simulate_scroll(point(px(300.0), px(250.0)), point(px(0.0), px(-60.0)));
        assert_eq!(geometry(&window).content, before, "half a notch waits");
        window.simulate_scroll(point(px(300.0), px(250.0)), point(px(0.0), px(-60.0)));
        window.draw();
        assert_ne!(geometry(&window).content, before);

        // With the right button held the wheel zooms.
        let position = point(px(300.0), px(250.0));
        window.simulate_mouse_down(position, MouseButton::Right);
        lines(&mut window, 3.0);
        assert_eq!(scale(&window), 1.2);
        lines(&mut window, -3.0);
        assert_eq!(scale(&window), 1.0);
        window.simulate_mouse_up(position, MouseButton::Right);
        let before = geometry(&window).content;
        lines(&mut window, -3.0);
        assert_ne!(geometry(&window).content, before, "the wheel scrolls again");

        // Modified wheels belong to someone else.
        let before = geometry(&window).content;
        window.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0.0, -lines_per_notch())),
            modifiers: gpui_kit::Modifiers::control(),
            touch_phase: gpui_kit::TouchPhase::Moved,
            source: gpui_kit::ScrollSource::Pointer,
        });
        window.draw();
        assert_eq!(geometry(&window).content, before);
        // Zoom keys, and held repeats of them.
        window.simulate_keystroke("=");
        assert_eq!(scale(&window), 1.2);
        window.simulate_keystroke("-");
        assert_eq!(scale(&window), 1.0);
        window.simulate_keystroke("=");
        window.simulate_keystroke("shift-r");
        assert_eq!(scale(&window), 1.0);
    }

    #[test]
    fn page_transforms_follow_retention_settings_across_turns_and_books() {
        let zoom = |window: &mut TestAppWindow<ReaderView>| {
            assert!(run(window, "ViewScaleUp", None));
        };
        for (preferences, back_to_first, next_page, next_book) in [
            // Each page remembers its own zoom.
            (
                TransformPreferences {
                    keep_page_transform: true,
                    ..TransformPreferences::default()
                },
                1.2,
                1.0,
                1.0,
            ),
            // Nothing is kept by default.
            (TransformPreferences::default(), 1.0, 1.0, 1.0),
            // A shared zoom follows the reader, but only into another book
            // when books share it.
            (
                TransformPreferences {
                    keep_scale: true,
                    ..TransformPreferences::default()
                },
                1.2,
                1.2,
                1.0,
            ),
            (
                TransformPreferences {
                    keep_scale: true,
                    keep_scale_books: true,
                    ..TransformPreferences::default()
                },
                1.2,
                1.2,
                1.2,
            ),
        ] {
            let mut app = TestApp::new();
            let mut window = open(&mut app, preferences, true);
            zoom(&mut window);
            window.simulate_keystroke("pagedown");
            window.draw();
            assert_eq!(window.read(|view, _| indices(view)), [1]);
            assert_eq!(scale(&window), next_page, "{preferences:?}");
            window.simulate_keystroke("pageup");
            window.draw();
            assert_eq!(window.read(|view, _| indices(view)), [0]);
            assert_eq!(scale(&window), back_to_first, "{preferences:?}");
            let carried = window.update(|view, window, cx| {
                let (_, outgoing) = view.release_book(window, cx);
                view.inherit_book_transform(outgoing);
                view.transforms.manual.scale()
            });
            assert_eq!(carried, next_book, "{preferences:?}");
        }
        // Stretch tracking does not undo a zoom, and a shared zoom is not tracked.
        let mut app = TestApp::new();
        let mut window = open(&mut app, TransformPreferences::default(), true);
        window.update(|view, _, _| view.sizing.preferences.tracking = true);
        window.draw();
        zoom(&mut window);
        window.draw();
        assert_eq!(scale(&window), 1.2);
        window.simulate_keystroke("r");
        window.draw();
        assert_eq!(scale(&window), 1.0);
    }

    #[test]
    fn scrolls_glide_and_page_moves_slide_for_their_own_durations() {
        let glide = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| {
                let now = view.transforms.now();
                (
                    view.transforms.glide.residual(now),
                    view.transforms.slide.is_active(now),
                )
            })
        };
        let slow = TransformPreferences {
            scroll_duration: 5.0,
            page_move_duration: 0.0,
            ..TransformPreferences::default()
        };
        let mut app = TestApp::new();
        let mut window = open(&mut app, slow, false);
        assert!(run(&mut window, "NextScrollPage", None));
        let (lag, sliding) = glide(&window);
        assert!(lag.y < -1.0, "the drawn page trails its logical position");
        assert!(!sliding, "a scroll does not slide pages");
        // The logical position already moved, so the next step is computed
        // from where the scroll is going.
        let logical = geometry(&window).content.min.y;
        assert!(run(&mut window, "NextScrollPage", None));
        assert!(geometry(&window).content.min.y < logical);
        // Zooming draws at once.
        assert!(run(&mut window, "ViewScaleUp", None));
        assert_eq!(glide(&window).0, lt_core::geom::Point::default());
        // Turning reduced motion on ends a glide that is still running.
        assert!(run(&mut window, "ViewScrollDown", None));
        assert!(window.read(|view, _| view.transforms.is_gliding()));
        app.update(|cx| cx.set_reduce_motion(true));
        window.draw();
        assert!(!window.read(|view, _| view.transforms.is_gliding()));

        // Reduced motion removes the glide and the slide.
        let mut app = TestApp::new();
        let mut window = open(&mut app, slow, true);
        assert!(run(&mut window, "NextScrollPage", None));
        assert_eq!(glide(&window).0, lt_core::geom::Point::default());

        // A page change slides for its own duration, independent of the
        // scroll duration, and a fade does not slide.
        for (kind, scroll, slides) in [
            (PageMoveType::Scroll, 0.0, true),
            (PageMoveType::Fade, 0.2, false),
        ] {
            let preferences = TransformPreferences {
                scroll_duration: scroll,
                page_move_duration: 5.0,
                page_move_type: kind,
                ..TransformPreferences::default()
            };
            let mut app = TestApp::new();
            let mut window = open(&mut app, preferences, false);
            window.simulate_keystroke("pagedown");
            window.draw();
            assert_eq!(window.read(|view, _| indices(view)), [1]);
            assert_eq!(glide(&window).1, slides, "{kind:?}");
            assert_eq!(
                window.read(|view, _| view.transforms.is_gliding()),
                slides,
                "{kind:?}"
            );
        }
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            TransformPreferences {
                page_move_duration: 5.0,
                ..TransformPreferences::default()
            },
            true,
        );
        window.simulate_keystroke("pagedown");
        window.draw();
        assert!(!glide(&window).1, "reduced motion changes pages at once");
    }

    #[test]
    fn viewport_interaction_keeps_preview_while_refinement_settles() {
        let mut app = TestApp::new();
        // The rotation follows the reader to the next page.
        let shared = TransformPreferences {
            keep_angle: true,
            ..TransformPreferences::default()
        };
        let mut window = open(&mut app, shared, true);
        let presented = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.transforms.compositor.presented())
        };
        let settle = |app: &mut TestApp, window: &mut TestAppWindow<ReaderView>| {
            for _ in 0..3 {
                app.run_until_parked();
                window.draw();
            }
        };

        // An unrotated page is drawn from atlas tiles. Zooming keeps every
        // resident tile, so the page stays visible while finer ones load.
        settle(&mut app, &mut window);
        let resident = window.read(|view, cx| {
            let page = view.visible_page(0).unwrap();
            (
                page.model.read(cx).cached_bytes(),
                page.atlas.borrow().atlas_bytes(),
            )
        });
        assert!(resident.0 > 0 && resident.1 > 0);
        assert!(run(&mut window, "ViewScaleUp", None));
        window.read(|view, cx| {
            let page = view.visible_page(0).unwrap();
            assert!(page.model.read(cx).cached_bytes() >= resident.0);
            assert!(page.atlas.borrow().atlas_bytes() >= resident.1);
        });
        assert_eq!(
            presented(&window).0,
            None,
            "no composite without a rotation"
        );

        // Rotating hands the page to the compositor, which first shows a
        // preview and refines it once the view rests.
        window.simulate_keystroke("]");
        settle(&mut app, &mut window);
        let (first, settled) = presented(&window);
        assert!(first.is_some() && !settled, "a preview is on screen");

        // A pan while the preview is up always has a composite on screen, and
        // the next one is a preview too.
        assert!(run(&mut window, "ViewScrollLeft", None));
        let (during, settled) = presented(&window);
        assert!(
            during.is_some() && !settled,
            "never blank, never refined early"
        );
        settle(&mut app, &mut window);
        let (second, settled) = presented(&window);
        assert!(second.is_some() && second != first && !settled);
        // Once the view rests the composite refines.
        app.advance_clock(Duration::from_millis(150));
        settle(&mut app, &mut window);
        let (refined, settled) = presented(&window);
        assert!(settled && refined != second);

        // A response still in flight for the old view cannot replace the
        // page: turn while a composite is being made for the previous one.
        assert!(run(&mut window, "ViewScrollRight", None));
        let old_source = window.read(|view, _| view.transforms.compositor.scene_source().unwrap());
        let (old_generation, old_extent) = window.read(|view, _| {
            (
                view.transforms.compositor.generation(),
                view.transforms.compositor.extent().unwrap(),
            )
        });
        window.simulate_keystroke("pagedown");
        settle(&mut app, &mut window);
        window.read(|view, cx| {
            assert_eq!(indices(view), [1]);
            let current = view
                .visible_page(0)
                .unwrap()
                .model
                .read(cx)
                .source()
                .clone();
            let scene = view.transforms.compositor.scene_source().unwrap();
            assert!(
                Arc::ptr_eq(&scene, &current),
                "the scene is the current page's"
            );
            assert!(!Arc::ptr_eq(&scene, &old_source));
        });
        let current = presented(&window);
        assert!(current.0.is_some(), "the new page has a preview");
        // The old view's response arrives after the turn. It is refused, and
        // what is on screen stays the new page's composite.
        let stale = Arc::new(crate::page::render_image(
            lt_raster::image::Bgra8Image::filled(2, 2, [255, 0, 255, 255]),
        ));
        let delivered = window.update(|view, _, _| {
            view.transforms
                .compositor
                .deliver(old_generation, old_extent, stale.clone())
        });
        assert!(!delivered);
        assert_eq!(presented(&window), current);
        // A response for the current view is presented.
        let fresh = Arc::new(crate::page::render_image(
            lt_raster::image::Bgra8Image::filled(2, 2, [0, 255, 0, 255]),
        ));
        let delivered = window.update(|view, _, _| {
            let compositor = &mut view.transforms.compositor;
            compositor.deliver(compositor.generation(), old_extent, fresh.clone())
        });
        assert!(delivered);
        assert_eq!(presented(&window).0, Some(Arc::as_ptr(&fresh) as usize));
    }

    fn content(window: &TestAppWindow<ReaderView>) -> lt_core::geom::Rect {
        geometry(window).content
    }

    #[test]
    fn notches_in_one_event_scroll_from_the_position_the_last_one_left() {
        // A page whose overflow is a single step: the second notch must start
        // the next line instead of repeating the step off the page's end.
        let mut probe = TestApp::new();
        let view = geometry(&open(&mut probe, TransformPreferences::default(), true)).view;
        let height = 2 * lt_core::geom::floor_clamped(view.height(), 100_000) - 3;
        let reader =
            |app: &mut TestApp| open_sized(app, TransformPreferences::default(), true, height);
        let mut app = TestApp::new();
        let mut one = reader(&mut app);
        let first = content(&one);
        let notches = |window: &mut TestAppWindow<ReaderView>, count| {
            window.update(|view, window, cx| view.wheel_notches(count, window, cx));
            window.draw();
        };
        notches(&mut one, -2);
        let mut other = TestApp::new();
        let mut two = reader(&mut other);
        notches(&mut two, -1);
        let after_first = content(&two);
        assert!(after_first.min.y < first.min.y, "the first notch scrolls");
        notches(&mut two, -1);
        assert!(content(&two).min.y > after_first.min.y, "the second wraps");
        assert_eq!(content(&one), content(&two));
        // A backend that reports a screen per notch cannot flip through the book.
        notches(&mut one, 1_000_000);
        assert!(one.read(|view, _| indices(view)).len() == 1);
        // Zooming with the right button held shows the cap: eight steps.
        one.simulate_mouse_down(point(px(300.0), px(250.0)), MouseButton::Right);
        let before = scale(&one);
        notches(&mut one, 1_000_000);
        let expected = before * 1.2_f64.powi(8);
        assert!((scale(&one) - expected).abs() < 1e-9, "eight zoom steps");
    }

    #[test]
    fn a_redraw_cannot_reopen_a_frame_whose_turn_is_pending() {
        use crate::reader::transforms::Transforms;
        use lt_core::{geom::Rect, stretch::FittedPage};

        let mut transforms = Transforms::new(&ReaderOptions::default());
        let canvas = Rect::new(0.0, 0.0, 200.0, 100.0);
        let fit = Some(FittedPage {
            destination: canvas,
            scale: 1.0,
        });
        let place = |transforms: &mut Transforms| {
            transforms.place(canvas.center(), 0.0, canvas, 1.0, [fit, None]);
        };
        place(&mut transforms);
        assert!(transforms.geometry.is_some());
        // A turn is requested: until the next frame is published every
        // render shows the frame that ended, which must not scroll again.
        transforms.awaiting_turn = true;
        transforms.geometry = None;
        place(&mut transforms);
        assert!(transforms.geometry.is_none());
        transforms.awaiting_turn = false;
        place(&mut transforms);
        assert!(transforms.geometry.is_some());
    }

    #[test]
    fn a_published_turn_makes_the_new_page_scrollable() {
        let mut app = TestApp::new();
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Fit".into(),
                || Ok((3.try_into().unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        });
        window.draw();
        window.draw();
        // A fitted page ends at once, so the first notch asks for the turn.
        assert!(run(&mut window, "NextScrollPage", None));
        window.simulate_keystroke("escape");
        window.draw();
        assert_eq!(window.read(|view, _| indices(view)), [1]);
        assert!(!window.read(|view, _| view.transforms.awaiting_turn));
        assert!(run(&mut window, "NextScrollPage", None));
    }

    #[test]
    fn scrolling_back_at_the_start_changes_nothing() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, TransformPreferences::default(), true);
        let start = content(&window);
        assert!(run(&mut window, "PrevScrollPage", None));
        assert_eq!(content(&window), start, "no turn, so no new origin");
        assert_eq!(window.read(|view, _| indices(view)), [0]);
        // Nor does a scroll past the last page's end.
        for _ in 0..2 {
            window.simulate_keystroke("pagedown");
            window.draw();
        }
        assert_eq!(window.read(|view, _| indices(view)), [2]);
        let enter = content(&window);
        assert!(run(&mut window, "NextScrollPage", None));
        assert!(content(&window).min.y < enter.min.y);
        for _ in 0..80 {
            run(&mut window, "NextScrollPage", None);
        }
        assert_eq!(window.read(|view, _| indices(view)), [2]);
        let end = content(&window);
        run(&mut window, "NextScrollPage", None);
        assert_eq!(content(&window), end);
        run(&mut window, "PrevScrollPage", None);
        assert!(content(&window) != end, "back scrolls the last page");
    }

    #[test]
    fn other_mouse_chords_leave_the_wheel_alone() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, TransformPreferences::default(), true);
        let position = point(px(300.0), px(250.0));
        let before = content(&window);
        // No command is bound to the middle button with the wheel.
        window.simulate_mouse_down(position, MouseButton::Middle);
        lines(&mut window, -3.0);
        window.simulate_mouse_up(position, MouseButton::Middle);
        assert_eq!(content(&window), before);
        lines(&mut window, -3.0);
        assert_ne!(content(&window), before);
    }

    #[test]
    fn tracking_keeps_a_zoom_through_a_resize() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, TransformPreferences::default(), true);
        window.update(|view, _, _| view.sizing.preferences.tracking = true);
        window.draw();
        assert!(run(&mut window, "ViewScaleUp", None));
        assert_eq!(scale(&window), 1.2);
        let canvas = geometry(&window).view;
        window.update(|_, window, cx| {
            window.resize(gpui_kit::size(px(700.0), px(500.0)));
            window.bounds_changed(cx);
        });
        window.draw();
        window.draw();
        assert_ne!(geometry(&window).view, canvas, "the canvas changed");
        assert_eq!(scale(&window), 1.2);
    }

    #[test]
    fn snap_keeps_flips_inside_the_view() {
        let flipped = |movement| {
            let mut app = TestApp::new();
            let mut window = open(
                &mut app,
                TransformPreferences {
                    movement,
                    flip_center: lt_core::view_transform::TransformCenter::Cursor,
                    ..TransformPreferences::default()
                },
                true,
            );
            let view = geometry(&window).view;
            window.simulate_mouse_move(point(
                px(lt_core::geom::floor_clamped(view.max.x * 0.9, 100_000) as f32),
                px(250.0),
            ));
            window.simulate_keystroke("q");
            window.draw();
            window.draw();
            let g = geometry(&window);
            (g.content.min.x, g.view.min.x)
        };
        let (free, edge) = flipped(lt_core::pan_zoom::MovementConstraint::LockUntilResized);
        assert!(free > edge + 1.0, "without Snap a gap opens at the left");
        let (snapped, edge) = flipped(lt_core::pan_zoom::MovementConstraint::Snap);
        assert!((snapped - edge).abs() < 1.0, "Snap closes it");
    }

    #[test]
    fn toggling_zoom_sharing_forgets_every_pages_zoom() {
        let preferences = TransformPreferences {
            keep_page_transform: true,
            ..TransformPreferences::default()
        };
        let mut app = TestApp::new();
        let mut window = open(&mut app, preferences, true);
        assert!(run(&mut window, "ViewScaleUp", None));
        window.simulate_keystroke("pagedown");
        window.draw();
        for keep in [true, false] {
            window.update(|view, _, cx| {
                view.set_transform_preferences(
                    TransformPreferences {
                        keep_scale: keep,
                        ..preferences
                    },
                    cx,
                );
            });
        }
        window.simulate_keystroke("pageup");
        window.draw();
        assert_eq!(window.read(|view, _| indices(view)), [0]);
        assert_eq!(scale(&window), 1.0);
    }

    #[test]
    fn a_new_page_ends_the_previous_pages_slide() {
        let preferences = TransformPreferences {
            page_move_duration: 5.0,
            ..TransformPreferences::default()
        };
        let mut app = TestApp::new();
        let mut window = open(&mut app, preferences, false);
        let sliding = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.transforms.slide.is_active(view.transforms.now()))
        };
        window.simulate_keystroke("pagedown");
        window.draw();
        assert!(sliding(&window));
        app.update(|cx| cx.set_reduce_motion(true));
        window.simulate_keystroke("pagedown");
        window.draw();
        assert_eq!(window.read(|view, _| indices(view)), [2]);
        assert!(!sliding(&window), "reduced motion changes pages at once");
    }

    #[test]
    fn wheel_units_undo_the_platforms_scroll_lines_setting() {
        use super::super::input::wheel_units;
        use gpui_kit::{ScrollDelta, point};
        use lt_core::pan_zoom::WheelNotches;
        let lines = |y| ScrollDelta::Lines(point(0.0, y));
        // Without a setting a notch is three lines.
        assert_eq!(wheel_units(lines(3.0), None), 120.0);
        assert_eq!(wheel_units(lines(-3.0), None), -120.0);
        // Windows reports raw / 120 * setting, so a whole notch is `setting`
        // lines whatever the setting: one, three, six or a page.
        for setting in [1_u32, 3, 6, u32::MAX] {
            let notch = setting as f32;
            assert!((wheel_units(lines(notch), Some(setting)) - 120.0).abs() < 1e-3);
            assert!((wheel_units(lines(-notch), Some(setting)) + 120.0).abs() < 1e-3);
        }
        assert_eq!(wheel_units(lines(5.0), Some(0)), 0.0);
        // A high-resolution wheel sends quarter notches. Four of them make
        // one notch, as NeeView's accumulated rotation does.
        let mut wheel = WheelNotches::default();
        let counts: Vec<i32> = (0..4)
            .map(|i| {
                let units = wheel_units(lines(0.75), Some(3));
                wheel.count_scaled(units, std::time::Duration::from_millis(100 * i))
            })
            .collect();
        assert_eq!(counts, [0, 0, 0, 1]);
        assert_eq!(
            wheel_units(ScrollDelta::Pixels(point(px(0.0), px(-42.0))), None),
            -42.0
        );
    }

    #[test]
    fn scroll_then_turn_crosses_both_halves_of_a_divided_page() {
        let mut app = TestApp::new();
        let mut window = open_with(
            &mut app,
            ReaderOptions {
                book: BookSetting {
                    divide_page: true,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            true,
            (8000, 6000),
        );
        let portion = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.visible_page(0).unwrap().placement.portion)
        };
        let first = portion(&window);
        assert_ne!(first, PagePortion::Whole);
        assert!(window.read(|view, _| view.can_turn(Turn::Next, TurnUnit::Frame)));
        let mut steps = 0;
        while portion(&window) == first {
            assert!(run(&mut window, "NextScrollPage", None));
            window.simulate_keystroke("escape");
            window.draw();
            steps += 1;
            assert!(steps < 200, "the second half is reachable");
        }
        assert_eq!(window.read(|view, _| indices(view)), [0]);
        // From the second half a previous scroll goes back to the first.
        let mut back = 0;
        while portion(&window) != first {
            assert!(run(&mut window, "PrevScrollPage", None));
            window.simulate_keystroke("escape");
            window.draw();
            back += 1;
            assert!(back < 200);
        }
    }

    #[test]
    fn scroll_then_turn_passes_a_page_that_failed_to_load() {
        let mut app = TestApp::new();
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Damaged".into(),
                || {
                    Ok((4.try_into().unwrap(), |index| {
                        if index == 1 {
                            Err("damaged".to_owned())
                        } else {
                            Ok(page(index))
                        }
                    }))
                },
                window,
                cx,
            )
        });
        window.draw();
        window.draw();
        let position = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.frame.unwrap().0.first())
        };
        assert!(run(&mut window, "NextScrollPage", None));
        window.simulate_keystroke("escape");
        window.draw();
        assert_eq!(position(&window), 1);
        assert!(window.read(|view, _| view.transforms.geometry.is_none()));
        // Nothing of the damaged page can scroll, so the next one turns.
        assert!(run(&mut window, "NextScrollPage", None));
        window.simulate_keystroke("escape");
        window.draw();
        assert_eq!(position(&window), 2);
        assert!(run(&mut window, "PrevScrollPage", None));
        window.simulate_keystroke("escape");
        window.draw();
        assert_eq!(position(&window), 1);
    }

    #[test]
    fn tracking_resizes_and_resets_leave_the_reader_where_it_was() {
        let mut app = TestApp::new();
        let mut window = open(&mut app, TransformPreferences::default(), true);
        window.update(|view, _, _| view.sizing.preferences.tracking = true);
        window.draw();
        assert!(run(&mut window, "ViewScrollLeft", None));
        assert!(run(&mut window, "ViewScaleUp", None));
        let before = window.read(|view, _| view.transforms.manual.offset());
        let canvas = geometry(&window).view;
        window.update(|_, window, cx| {
            window.resize(gpui_kit::size(px(500.0), px(400.0)));
            window.bounds_changed(cx);
        });
        window.draw();
        window.draw();
        assert_ne!(geometry(&window).view, canvas, "the canvas changed");
        assert_eq!(scale(&window), 1.2);
        assert!(!window.read(|view, _| view.transforms.pan_zoom.anchored()));
        assert_ne!(
            window.read(|view, _| view.transforms.manual.offset()),
            lt_core::geom::Point::default()
        );
        let _ = before;
        // A rotation is not a tracking event, so a reset after one stays centred.
        window.simulate_keystroke("]");
        window.draw();
        assert!(run(&mut window, "ViewReset", None));
        window.draw();
        assert_eq!(
            window.read(|view, _| view.transforms.manual.offset()),
            lt_core::geom::Point::default()
        );
        assert!(!window.read(|view, _| view.transforms.pan_zoom.anchored()));
    }

    #[test]
    fn a_right_to_left_spread_keeps_its_transform_under_its_first_page() {
        let mut app = TestApp::new();
        let mut window = open_with(
            &mut app,
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    wide_page: false,
                    ..BookSetting::default()
                },
                transforms: TransformPreferences {
                    keep_page_transform: true,
                    ..TransformPreferences::default()
                },
                ..ReaderOptions::default()
            },
            true,
            (3000, 4000),
        );
        assert_eq!(window.read(|view, _| indices(view)), [1, 0]);
        assert!(run(&mut window, "ViewScaleUp", None));
        window.simulate_keystroke("s");
        window.draw();
        assert_eq!(window.read(|view, _| indices(view)), [0]);
        assert_eq!(scale(&window), 1.2, "page 1 owns the spread's zoom");
        window.simulate_keystroke("pagedown");
        window.draw();
        assert_eq!(window.read(|view, _| indices(view)), [1]);
        assert_eq!(scale(&window), 1.0);
    }

    #[test]
    fn a_flip_that_changes_nothing_does_not_move_the_page_under_snap() {
        let mut app = TestApp::new();
        // A page smaller than the view, which Snap would otherwise pull to
        // its top-left origin once the reset has centred it.
        let mut window = open_with(
            &mut app,
            ReaderOptions {
                transforms: TransformPreferences {
                    movement: lt_core::pan_zoom::MovementConstraint::Snap,
                    view_horizontal_origin: lt_core::pan_zoom::HorizontalOrigin::Left,
                    view_vertical_origin: lt_core::pan_zoom::VerticalOrigin::Top,
                    ..TransformPreferences::default()
                },
                ..ReaderOptions::default()
            },
            true,
            (400, 300),
        );
        assert!(run(&mut window, "ViewReset", None));
        window.draw();
        let before = window.read(|view, _| view.transforms.manual.offset());
        let off = resolve_neeview("ToggleViewFlipHorizontal")
            .unwrap()
            .invocation(Some(Argument::Toggle(lt_command::ToggleMode::Off)))
            .unwrap()
            .unwrap();
        assert!(window.update(|view, window, cx| view.dispatch_transform(off, window, cx)));
        window.draw();
        window.draw();
        assert_eq!(
            window.read(|view, _| view.transforms.manual.offset()),
            before
        );
    }

    fn open_scheduled(
        app: &mut TestApp,
        book: ScheduledTestBook,
        transforms: TransformPreferences,
    ) -> TestAppWindow<ReaderView> {
        app.update(|cx| cx.set_reduce_motion(true));
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Scheduled".into(),
                ReaderOptions {
                    transforms,
                    ..ReaderOptions::default()
                },
                lt_sched::still::Limits {
                    prefetch: 0,
                    ..Default::default()
                },
                move || Ok((3.try_into().unwrap(), book)),
                window,
                cx,
            )
        });
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
        window
    }

    #[test]
    fn a_damaged_page_does_not_hand_wheel_input_to_the_fallback_before_it() {
        let mut app = TestApp::new();
        let mut window = open_scheduled(
            &mut app,
            ScheduledTestBook {
                bad_page: Some(1),
                ..Default::default()
            },
            TransformPreferences::default(),
        );
        // Zoom the first page so the fallback has something to scroll.
        assert!(run(&mut window, "ViewScaleUp", None));
        window.simulate_keystroke("pagedown");
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
        let position = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.frame.unwrap().0.first())
        };
        assert_eq!(position(&window), 1);
        assert!(!window.read(|view, _| view.frame_drawable));
        let before = window.read(|view, _| view.transforms.manual.offset());
        assert!(run(&mut window, "NextScrollPage", None));
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
        assert_eq!(position(&window), 2, "the damaged page is passed");
        assert_eq!(
            window.read(|view, _| view.transforms.manual.offset()),
            before,
            "the fallback was not scrolled"
        );
    }

    #[test]
    fn republishing_the_same_frame_does_not_refit_a_tracked_zoom() {
        let mut app = TestApp::new();
        let mut window = open_scheduled(
            &mut app,
            ScheduledTestBook::default(),
            TransformPreferences::default(),
        );
        window.update(|view, _, _| view.sizing.preferences.tracking = true);
        window.draw();
        assert!(run(&mut window, "ViewScaleUp", None));
        assert_eq!(scale(&window), 1.2);
        // A turn at the book's start publishes the same frame again, which
        // neither refits nor replays the page-move animation.
        let revision = window.read(|view, _| view.frame_revision);
        window.simulate_keystroke("pageup");
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
        assert_eq!(window.read(|view, _| indices(view)), [0]);
        assert_eq!(scale(&window), 1.2);
        assert_eq!(window.read(|view, _| view.frame_revision), revision);
    }

    #[test]
    fn a_reset_discards_the_snap_a_flip_left_for_the_next_placement() {
        let mut app = TestApp::new();
        let mut window = open_with(
            &mut app,
            ReaderOptions {
                transforms: TransformPreferences {
                    movement: lt_core::pan_zoom::MovementConstraint::Snap,
                    view_horizontal_origin: lt_core::pan_zoom::HorizontalOrigin::Left,
                    view_vertical_origin: lt_core::pan_zoom::VerticalOrigin::Top,
                    ..TransformPreferences::default()
                },
                ..ReaderOptions::default()
            },
            true,
            (400, 300),
        );
        // Both commands run before the next draw, in one update.
        let flip = resolve_neeview("ToggleViewFlipHorizontal")
            .unwrap()
            .invocation(Some(Argument::Toggle(lt_command::ToggleMode::On)))
            .unwrap()
            .unwrap();
        let reset = resolve_neeview("ViewReset")
            .unwrap()
            .invocation(None)
            .unwrap()
            .unwrap();
        window.update(|view, window, cx| {
            assert!(view.dispatch_transform(flip, window, cx));
            assert!(view.dispatch_view(reset, window, cx));
        });
        window.draw();
        window.draw();
        assert_eq!(
            window.read(|view, _| view.transforms.manual.offset()),
            lt_core::geom::Point::default()
        );
    }

    #[test]
    fn a_damaged_page_waits_between_page_breaks_like_any_other() {
        use lt_command::{LineBreakStop, ScrollPage, ScrollPattern};
        let pause = ScrollPage {
            reversible: true,
            pattern: ScrollPattern::NType,
            fraction: 1.0,
            end_margin: 10.0,
            stop_seconds: 0.3,
            stop_at: LineBreakStop::Page,
            pages_as_one: false,
        };
        let mut app = TestApp::new();
        let mut window = open_scheduled(
            &mut app,
            ScheduledTestBook {
                bad_page: Some(1),
                ..Default::default()
            },
            TransformPreferences::default(),
        );
        let position = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.frame.unwrap().0.first())
        };
        let step = |app: &mut TestApp, window: &mut TestAppWindow<ReaderView>| {
            assert!(run(
                window,
                "NextScrollPage",
                Some(Argument::ScrollPage(pause))
            ));
            for _ in 0..3 {
                app.run_until_parked();
                window.draw();
            }
        };
        // The pause counts from the reader's start, so let it pass first.
        std::thread::sleep(Duration::from_millis(350));
        step(&mut app, &mut window);
        assert_eq!(position(&window), 1);
        step(&mut app, &mut window);
        assert_eq!(position(&window), 1, "the damaged page's end waits too");
        std::thread::sleep(Duration::from_millis(350));
        step(&mut app, &mut window);
        assert_eq!(position(&window), 2);
    }
}

/// Tiled pages of a procedural 2 px checkerboard, one decode job per page.
/// The page is not a whole number of tiles, and at the sizes the test uses it
/// draws level 1, whose texels form a visible 1 px checkerboard.
pub(super) struct TiledBook;

const TILED_PAGE: (u32, u32) = (1500, 1700);

impl ScheduledBook for TiledBook {
    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        _: Option<DetailHint>,
        _: DecodeUrgency,
        _: lt_sched::still::Limits,
    ) -> Result<DecodeJob, String> {
        use lt_sched::still::{Bytes, Device, Work};

        Ok(DecodeJob {
            guard: None,
            key: DecodeKey {
                source: lt_core::locator::RootLocator {
                    path: "tiled book".into(),
                    stamp: lt_core::locator::FileStamp {
                        id: None,
                        links: None,
                        size: 1,
                        modified: None,
                        changed: None,
                    },
                },
                member: Some(lt_core::locator::DecodeMember::ZipSlot(index as u64)),
                provider: "test@1".into(),
                name: format!("tiled {index}").into(),
                quality,
            },
            work: Work {
                data: Arc::new(move |_, _| {
                    Ok(DecodeOutput {
                        page: LoadedPage {
                            animation: None,
                            video: None,
                            vector: None,
                            pixel_aspect: 1.0,
                            name: format!("tiled {index}"),
                            sprites: Arc::new(TestCard::new(
                                Pyramid::new(TILED_PAGE.0, TILED_PAGE.1, TileGrid::DEFAULT),
                                Pattern::Checker2px,
                                Duration::ZERO,
                            )),
                        },
                        bytes: 0,
                        display_size: (f64::from(TILED_PAGE.0), f64::from(TILED_PAGE.1)),
                        detail: None,
                    })
                }),
                device: Device::Local(0),
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input: 1,
                    scratch: 1,
                    output: TileGrid::DEFAULT.sprite_bytes(),
                },
            },
        })
    }
}

/// Pixels of the reader's background inside the bounding box of each page in
/// a capture: holes where no tile, fallback or preview was drawn. Pages are
/// the runs of columns below the toolbar that show anything but `bg`.
fn holes_in_pages(
    shot: &image::RgbaImage,
    bg: [u8; 3],
    top: u32,
    (width, height): (u32, u32),
) -> (usize, u64) {
    let is_bg = |x: u32, y: u32| shot.get_pixel(x, y).0[..3] == bg;
    let occupied: Vec<bool> = (0..width)
        .map(|x| (top..height).any(|y| !is_bg(x, y)))
        .collect();
    let (mut pages, mut holes) = (0, 0);
    let mut x = 0;
    while x < occupied.len() {
        if !occupied[x] {
            x += 1;
            continue;
        }
        let start = x;
        while x < occupied.len() && occupied[x] {
            x += 1;
        }
        let (first, last) = (u32::try_from(start).unwrap(), u32::try_from(x).unwrap());
        let rows: Vec<u32> = (top..height)
            .filter(|&y| (first..last).any(|x| !is_bg(x, y)))
            .collect();
        let (low, high) = (*rows.first().unwrap(), *rows.last().unwrap());
        holes += (low..=high)
            .flat_map(|y| (first..last).map(move |x| (x, y)))
            .filter(|&(x, y)| is_bg(x, y))
            .count() as u64;
        pages += 1;
    }
    (pages, holes)
}

#[test]
fn tiled_reader_preserves_seams_and_pinned_preview_at_fractional_scale() {
    use crate::page::AtlasReport;
    use gpui_kit::{HeadlessAppContext, NoopTextSystem, size};
    use lt_core::{atlas_budget::AtlasLimits, pan_zoom::Direction};

    // The pixel readback needs the Linux headless renderer; every other
    // assertion runs on all lanes.
    let readback = cfg!(target_os = "linux");
    // A cap two windows' facing views fit under with room to spare, and an
    // allowance of one sprite per window at the start of a frame.
    let limits = AtlasLimits {
        tracked_bytes: 24 << 20,
        upload_bytes_per_frame: 1 << 20,
    };
    let sprite = TileGrid::DEFAULT.sprite_bytes();
    for scale in [1.25_f32, 1.5] {
        let mut app = HeadlessAppContext::with_platform(
            Arc::new(NoopTextSystem::new()),
            Arc::new(()),
            move || {
                if readback {
                    gpui_kit::platform::current_headless_renderer()
                } else {
                    Ok(None)
                }
            },
        );
        app.update(|cx| cx.set_reduce_motion(true));
        // 1200 × 720 device pixels, whole in logical pixels at both scales.
        let logical = size(px(1200.0 / scale), px(720.0 / scale));
        let windows: Vec<_> = (0..2)
            .map(|_| {
                app.open_window(logical, |window, cx| {
                    window.set_scale_factor(scale);
                    cx.new(|cx| {
                        without_slider(ReaderView::with_scheduled_loader(
                            "Tiled".into(),
                            ReaderOptions {
                                show_loading: false,
                                atlas: limits,
                                ..ReaderOptions::default()
                            },
                            lt_sched::still::Limits::default(),
                            || Ok((3.try_into().unwrap(), TiledBook)),
                            window,
                            cx,
                        ))
                    })
                })
                .expect("headless window opens")
            })
            .collect();
        for window in &windows {
            window
                .update(&mut app, |view, _, _| view.record_atlas())
                .unwrap();
        }
        let mut reports: Vec<AtlasReport> =
            windows.iter().map(|_| AtlasReport::default()).collect();
        let tracked = |app: &mut HeadlessAppContext| {
            app.update(|cx| cx.global::<SharedAtlas>().tracked_bytes())
        };
        let settle = |app: &mut HeadlessAppContext, reports: &mut Vec<AtlasReport>| {
            for _ in 0..40 {
                app.run_until_parked();
                for (window, report) in windows.iter().zip(reports.iter_mut()) {
                    app.update_window((*window).into(), |_, window, cx| window.draw(cx).clear(cx))
                        .unwrap();
                    report.merge(
                        window
                            .update(app, |view, _, _| view.take_atlas_report())
                            .unwrap(),
                    );
                    assert!(
                        tracked(app) <= limits.tracked_bytes + 2 * sprite,
                        "the shared cap holds at {scale}"
                    );
                }
            }
        };
        let background = |app: &mut HeadlessAppContext| {
            windows[0]
                .read_with(app, |view, _| {
                    let [r, g, b, _] = view.appearance.theme.background(view.appearance.background);
                    [r, g, b]
                })
                .unwrap()
        };
        let toolbar =
            lt_core::geom::ceil_clamped(f64::from(TOOLBAR_HEIGHT) * f64::from(scale), u32::MAX) + 1;
        let check = |app: &mut HeadlessAppContext, pages: usize, what: &str| {
            let bg = background(app);
            for window in &windows {
                // The top tile stays in every page's atlas whether or not
                // anything draws it, so a gap never has to wait for it.
                window
                    .read_with(app, |view, cx| {
                        for page in view.visible.iter().flatten() {
                            let top = page.model.read(cx).source().pyramid().top_level();
                            let top = lt_core::pyramid::TileKey {
                                level: top,
                                col: 0,
                                row: 0,
                            };
                            assert!(
                                page.atlas.borrow().holds(top),
                                "{what} at {scale}: top tile"
                            );
                        }
                    })
                    .unwrap();
                if !readback {
                    continue;
                }
                let shot = app.capture_screenshot((*window).into()).unwrap();
                let (found, holes) = holes_in_pages(&shot, bg, toolbar, (1200, 720));
                assert_eq!(found, pages, "{what} at {scale}: pages on screen");
                assert_eq!(holes, 0, "{what} at {scale}: background inside a page");
            }
        };
        let key = |app: &mut HeadlessAppContext, name: &'static str| {
            let stroke = Keystroke::parse(name).unwrap();
            for window in &windows {
                let stroke = stroke.clone();
                app.update_window((*window).into(), move |_, window, cx| {
                    window.dispatch_keystroke(stroke, cx);
                })
                .unwrap();
            }
        };

        // A single view, fitted: level 1, two windows sharing one budget.
        settle(&mut app, &mut reports);
        check(&mut app, 1, "single");
        for window in &windows {
            window
                .read_with(&app, |view, _| {
                    let page = view.visible_page(0).unwrap();
                    assert_eq!(
                        page.atlas.borrow().share_bytes(),
                        Some(limits.tracked_bytes / 2),
                        "two windows split the cap"
                    );
                })
                .unwrap();
        }
        for (index, report) in reports.iter().enumerate() {
            assert!(
                report
                    .frames
                    .iter()
                    .rev()
                    .take(5)
                    .all(|frame| frame.level == 1),
                "window {index} draws level 1 at {scale}"
            );
        }
        // A turn keeps the old pixels until the new page's first arrive.
        key(&mut app, "pagedown");
        for window in &windows {
            app.update_window((*window).into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
        check(&mut app, 1, "retained fallback");
        settle(&mut app, &mut reports);
        check(&mut app, 1, "turned");

        // A facing view: both pages tiled, each with half its window's share.
        key(&mut app, "s");
        settle(&mut app, &mut reports);
        // The pages of a facing frame touch, so they form one run on screen.
        check(&mut app, 1, "facing");
        for window in &windows {
            window
                .read_with(&app, |view, _| {
                    assert_eq!(indices(view).len(), 2);
                    for page in view.visible.iter().flatten() {
                        assert_eq!(
                            page.atlas.borrow().share_bytes(),
                            Some(limits.tracked_bytes / 4)
                        );
                    }
                })
                .unwrap();
        }
        key(&mut app, "s");
        settle(&mut app, &mut reports);

        // Actual size and a pan: level 0 replaces level 1 tile by tile, and
        // the pinned top tile covers every gap meanwhile.
        key(&mut app, "0");
        for direction in [Direction::Left, Direction::Down, Direction::Right] {
            let pan = lt_command::CommandId::PanView
                .spec()
                .invocation(Some(lt_command::Argument::Pan {
                    direction,
                    fraction: 0.5,
                    allow_cross_scroll: false,
                }))
                .unwrap();
            for window in &windows {
                window
                    .update(&mut app, |view, window, cx| {
                        view.dispatch_view(pan, window, cx)
                    })
                    .unwrap();
            }
            settle(&mut app, &mut reports);
            check(&mut app, 1, "panned");
        }

        let cap = |windows: u64, pages: u64| 4 * limits.upload_bytes_per_frame / (windows * pages);
        for (index, report) in reports.iter().enumerate() {
            let frames = &report.frames;
            assert!(!frames.is_empty());
            assert!(
                frames.iter().all(|frame| frame.allowance <= cap(1, 1)
                    && frame.upload_bytes <= frame.allowance.max(sprite)),
                "window {index} uploads stay inside the paced allowance at {scale}: no paint \
                 gets more than the credit ceiling, even in the instants when the other window \
                 holds no page and this one is the only holder"
            );
            assert!(
                frames.iter().any(|frame| frame.evicted > 0),
                "window {index} dropped sprites at {scale}"
            );
            assert!(
                frames.iter().all(|frame| frame.uncovered_detail == 0),
                "window {index} never showed a gap at {scale}"
            );
            assert!(
                frames
                    .iter()
                    .all(|frame| frame.atlas_bytes <= limits.tracked_bytes)
            );
        }
    }
}

mod book_edge {
    use super::*;
    use gpui_kit::Entity;
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone, Copy, Debug)]
    enum Loader {
        Plain,
        Scheduled,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Action {
        /// `NextPage` or `PrevPage`, from the arrow keys.
        Key,
        /// `NextScrollPage` or `PrevScrollPage`.
        ScrollPage,
        /// The wheel's turn when the scroll reaches the end.
        Wheel,
    }

    /// What the reader shows, as far as a turn that moves nowhere may change it.
    struct Shown {
        indices: Vec<usize>,
        models: Vec<Entity<PageModel>>,
        revision: u64,
        frame: Option<(PageFrame, NonZeroUsize)>,
        resident: usize,
    }

    fn shown(view: &ReaderView) -> Shown {
        Shown {
            indices: indices(view),
            models: view
                .visible
                .iter()
                .flatten()
                .map(|page| page.model.clone())
                .collect(),
            revision: view.frame_revision,
            frame: view.frame,
            resident: resident(view),
        }
    }

    fn resident(view: &ReaderView) -> usize {
        view.visible
            .iter()
            .flatten()
            .map(|page| page.atlas.borrow().resident_images())
            .sum()
    }

    /// The frame, its pages and their atlas are the ones that were up, and
    /// nothing says a page is loading.
    fn assert_kept(view: &ReaderView, before: &Shown, case: &str) {
        assert!(!view.loading, "{case}: marked loading");
        assert!(!view.placeholder_visible(), "{case}: a placeholder shows");
        assert_eq!(view.status, None, "{case}: a message shows");
        assert_eq!(indices(view), before.indices, "{case}: another frame");
        assert!(
            view.visible
                .iter()
                .flatten()
                .map(|page| page.model.clone())
                .eq(before.models.iter().cloned()),
            "{case}: the pages were rebuilt"
        );
        assert_eq!(view.frame_revision, before.revision, "{case}: refitted");
        assert!(view.frame == before.frame, "{case}: another frame");
        assert_eq!(resident(view), before.resident, "{case}: atlas reset");
    }

    /// Which page of a test book is wide.
    #[derive(Clone, Copy, Debug)]
    enum Wide {
        Nowhere,
        First,
        Second,
    }

    /// Opens a book, with a count of its decodes.
    fn open(
        app: &mut TestApp,
        loader: Loader,
        count: usize,
        wide: Wide,
        book: BookSetting,
    ) -> (TestAppWindow<ReaderView>, Box<dyn Fn() -> usize>) {
        let options = ReaderOptions {
            book,
            ..ReaderOptions::default()
        };
        let count = count.try_into().unwrap();
        match loader {
            Loader::Plain => {
                let decodes = Arc::new(AtomicUsize::new(0));
                let counted = Arc::clone(&decodes);
                let window = app.open_window(|window, cx| {
                    ReaderView::with_options(
                        "Edge".into(),
                        options,
                        move || {
                            Ok((count, move |index| {
                                counted.fetch_add(1, Ordering::SeqCst);
                                Ok(
                                    if matches!((wide, index), (Wide::First, 0) | (Wide::Second, 1))
                                    {
                                        picture(index, 560, 400)
                                    } else {
                                        page(index)
                                    },
                                )
                            }))
                        },
                        window,
                        cx,
                    )
                });
                (window, Box::new(move || decodes.load(Ordering::SeqCst)))
            }
            Loader::Scheduled => {
                let requests = Arc::new(Mutex::new(Vec::new()));
                let log = Arc::clone(&requests);
                let window = app.open_window(|window, cx| {
                    ReaderView::with_scheduled_loader(
                        "Edge".into(),
                        options,
                        lt_sched::still::Limits::default(),
                        move || {
                            Ok((
                                count,
                                ScheduledTestBook {
                                    requests,
                                    wide_neighbor: matches!(wide, Wide::Second),
                                    wide_first: matches!(wide, Wide::First),
                                    ..ScheduledTestBook::default()
                                },
                            ))
                        },
                        window,
                        cx,
                    )
                });
                (window, Box::new(move || log.lock().unwrap().len()))
            }
        }
    }

    fn key(name: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse(name).unwrap(),
            is_held: false,
            prefer_character_input: false,
        }
    }

    fn scroll_page(turn: Turn) -> Invocation {
        match turn {
            Turn::Next => CommandId::NextScrollPage,
            Turn::Previous => CommandId::PreviousScrollPage,
        }
        .spec()
        .invocation(None)
        .expect("scroll pages have default arguments")
    }

    /// Turns until the book has no frame beyond this one in `turn`'s direction.
    fn go_to_the_edge(window: &mut TestAppWindow<ReaderView>, turn: Turn, case: &str) {
        let name = match turn {
            Turn::Next => "pagedown",
            Turn::Previous => "pageup",
        };
        for _ in 0..8 {
            if !window.read(|view, _| view.can_turn(turn, view.turn_unit)) {
                break;
            }
            window.simulate_keystroke(name);
        }
        window.draw();
        assert!(
            !window.read(|view, _| view.can_turn(turn, TurnUnit::Frame)),
            "{case}: not at the edge"
        );
    }

    #[test]
    fn turning_past_a_book_edge_keeps_the_current_frame() {
        for loader in [Loader::Plain, Loader::Scheduled] {
            for (count, wide) in [
                (1, Wide::Nowhere),
                (1, Wide::First),
                (2, Wide::Nowhere),
                (2, Wide::First),
                (2, Wide::Second),
                (3, Wide::Nowhere),
                (3, Wide::Second),
            ] {
                for (layout, page_mode, divide_page) in [
                    ("single", PageMode::SinglePage, false),
                    ("divided", PageMode::SinglePage, true),
                    ("facing", PageMode::WidePage, false),
                ] {
                    for read_order in [ReadOrder::RightToLeft, ReadOrder::LeftToRight] {
                        let mut app = TestApp::new();
                        let book = BookSetting {
                            page_mode,
                            read_order,
                            divide_page,
                            ..BookSetting::default()
                        };
                        let (mut window, decodes) = open(&mut app, loader, count, wide, book);
                        for turn in [Turn::Next, Turn::Previous] {
                            let case = format!(
                                "{loader:?} {count} pages, wide {wide:?}, {layout} {read_order:?} {turn:?}"
                            );
                            go_to_the_edge(&mut window, turn, &case);
                            let before = window.read(|view, _| shown(view));
                            assert!(!before.indices.is_empty(), "{case}");
                            assert!(before.resident > 0, "{case}: nothing is in the atlas");
                            if layout == "facing"
                                && matches!(wide, Wide::Nowhere)
                                && count >= 2
                                && (count == 2 || turn == Turn::Previous)
                            {
                                assert_eq!(before.indices.len(), 2, "{case}: not a spread");
                            }
                            let decoded = decodes();
                            let notice = match turn {
                                Turn::Next => "Last page",
                                Turn::Previous => "First page",
                            };
                            for action in [Action::Key, Action::ScrollPage, Action::Wheel] {
                                let case = format!("{case} {action:?}");
                                window.update(|view, _, _| view.notice = None);
                                // A scroll turns only once it reaches the page's end.
                                let mut tries = 0;
                                while window.read(|view, _| view.notice.is_none()) {
                                    tries += 1;
                                    assert!(tries < 300, "{case}: never reached the edge");
                                    window.update(|view, window, cx| {
                                        match (action, turn) {
                                            (Action::Key, Turn::Next) => {
                                                view.key_down(&key("pagedown"), window, cx);
                                            }
                                            (Action::Key, Turn::Previous) => {
                                                view.key_down(&key("pageup"), window, cx);
                                            }
                                            (Action::ScrollPage, turn) => {
                                                view.dispatch_view(scroll_page(turn), window, cx);
                                            }
                                            (Action::Wheel, Turn::Next) => {
                                                view.wheel_notches(-1, window, cx);
                                            }
                                            (Action::Wheel, Turn::Previous) => {
                                                view.wheel_notches(1, window, cx);
                                            }
                                        }
                                        // At once, before the loader can answer.
                                        assert_kept(view, &before, &case);
                                    });
                                    window.draw();
                                }
                                window.read(|view, _| {
                                    assert_eq!(
                                        view.notice.as_ref().map(|notice| notice.text.as_ref()),
                                        Some(notice),
                                        "{case}"
                                    );
                                    assert_kept(view, &before, &case);
                                });
                                assert_eq!(decodes(), decoded, "{case}: decoded again");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_turn_the_loader_cannot_make_publishes_its_frame_for_the_latest_intent() {
        let mut app = TestApp::new();
        let (mut window, decodes) = open(
            &mut app,
            Loader::Scheduled,
            2,
            Wide::Second,
            BookSetting::default(),
        );
        window.simulate_keystroke("pagedown");
        let (shown, decoded) = window.read(|view, _| (shown(view), decodes()));
        assert_eq!(shown.indices, [1]);
        // A second turn queued while the reader's published frame was still the
        // first page reaches the loader at the last one. The reader dropped
        // the frame its first turn produced, so the loader publishes the page
        // again under the new intent rather than leaving the reader loading.
        window.update(|view, _, _| {
            view.intent += 1;
            view.loading = true;
            let queued = view.commands.try_send(Navigation::new(
                view.intent,
                Command::Turn(Turn::Next, TurnUnit::Frame),
            ));
            assert!(queued.is_ok());
        });
        window.read(|view, _| {
            assert_eq!(indices(view), [1]);
            assert!(!view.loading);
            assert!(!view.placeholder_visible());
            assert_eq!(view.status, None);
            assert_eq!(view.completed_intent, view.intent);
            assert_eq!(
                view.notice.as_ref().map(|n| n.text.as_ref()),
                Some("Last page")
            );
        });
        assert_eq!(decodes(), decoded, "the same page decoded again");
    }

    #[test]
    fn a_second_turn_queued_at_the_last_page_still_shows_the_notice_once() {
        for loader in [Loader::Plain, Loader::Scheduled] {
            let mut app = TestApp::new();
            let (mut window, _) = open(&mut app, loader, 2, Wide::Nowhere, BookSetting::default());
            // Both turns queue against the published first page, so the reader
            // cannot tell that the second has nowhere to go.
            window.update(|view, window, cx| {
                view.key_down(&key("pagedown"), window, cx);
                view.key_down(&key("pagedown"), window, cx);
                assert!(view.notice.is_none());
            });
            window.read(|view, _| {
                assert_eq!(indices(view), [1], "{loader:?}");
                assert!(!view.loading);
                assert_eq!(view.completed_intent, view.intent);
                assert_eq!(
                    view.notice.as_ref().map(|n| n.text.as_ref()),
                    Some("Last page")
                );
            });
            // Moving away, even from the detailed frame the scheduled reader
            // falls back from, does not say it again.
            window.update(|view, _, _| view.notice = None);
            window.simulate_keystroke("pageup");
            window.read(|view, _| {
                assert_eq!(indices(view), [0], "{loader:?}");
                assert!(view.notice.is_none(), "{loader:?}: a phantom notice");
            });
        }
    }

    #[test]
    fn turns_queued_behind_each_other_are_not_refused_against_a_stale_frame() {
        for loader in [Loader::Plain, Loader::Scheduled] {
            let mut app = TestApp::new();
            let (mut window, _) = open(&mut app, loader, 3, Wide::Nowhere, BookSetting::default());
            // At the first page, a turn back that follows a turn forward is
            // not past the edge: the forward turn has not been answered yet.
            window.update(|view, window, cx| {
                view.key_down(&key("pagedown"), window, cx);
                view.key_down(&key("pageup"), window, cx);
            });
            window.read(|view, _| {
                assert_eq!(indices(view), [0], "{loader:?}");
                assert!(view.notice.is_none(), "{loader:?}: refused");
                assert_eq!(view.completed_intent, view.intent);
            });
        }
    }

    #[test]
    fn a_restated_frame_keeps_the_fallback_in_step_with_its_pixels() {
        let mut app = TestApp::new();
        let (mut window, _) = open(
            &mut app,
            Loader::Scheduled,
            2,
            Wide::Nowhere,
            BookSetting::default(),
        );
        // A jump past the end of the book changes nothing, so the loader
        // restates the frame it is on.
        let nowhere = |window: &mut TestAppWindow<ReaderView>| {
            window.update(|view, window, cx| {
                assert!(view.queue_navigation(Command::Jump(7, None), window, cx));
            });
        };
        let state = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| {
                (
                    view.detailed,
                    view.fallback.as_ref().map(|fallback| fallback.anchor),
                    indices(view),
                    view.loading,
                )
            })
        };
        // The first page has no detail, so its preview is the fallback.
        nowhere(&mut window);
        assert_eq!(state(&window), (false, Some(0), vec![0], false));
        // The second has, and the restated frame shows it while the preview
        // it replaced stays the fallback.
        window.simulate_keystroke("pagedown");
        assert_eq!(state(&window), (true, Some(1), vec![1], false));
        nowhere(&mut window);
        assert_eq!(state(&window), (true, Some(1), vec![1], false));
        // A fallback from another frame, even one with the same ordinals as
        // this one, is dropped rather than kept for the next turn to replay.
        window.update(|view, _, _| view.fallback.as_mut().unwrap().epoch += 1);
        nowhere(&mut window);
        assert_eq!(state(&window), (false, None, vec![1], false));
    }

    #[test]
    fn an_edge_notice_is_a_status_that_clears_itself_when_its_time_is_up() {
        use gpui_kit::Element as _;

        let mut app = TestApp::new();
        let (mut window, _) = open(
            &mut app,
            Loader::Plain,
            1,
            Wide::Nowhere,
            BookSetting::default(),
        );
        let text = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.notice.as_ref().map(|notice| notice.text.clone()))
        };
        assert_eq!(text(&window), None);
        window.simulate_keystroke("pagedown");
        window.draw();
        assert_eq!(text(&window).as_deref(), Some("Last page"));
        let toast =
            notice_toast("Last page".into(), gpui_kit::white(), gpui_kit::black()).into_element();
        assert_eq!(toast.a11y_role(), Some(Role::Status));
        let mut node = Default::default();
        toast.write_a11y_info(&mut node);
        assert_eq!(node.label(), Some("Last page"));

        // Another notice restarts the time rather than ending with the first.
        app.advance_clock(NOTICE_TIME / 2);
        window.simulate_keystroke("pageup");
        assert_eq!(text(&window).as_deref(), Some("First page"));
        app.advance_clock(NOTICE_TIME * 3 / 4);
        assert_eq!(text(&window).as_deref(), Some("First page"));
        app.advance_clock(NOTICE_TIME / 2);
        assert_eq!(text(&window), None);
    }
}

mod loading_placeholder {
    use super::*;
    use crate::reader::placeholder::GRACE;
    use lt_core::notice::ShowMessageStyle;
    use lt_settings::native::{NativeSettings, catalog::SettingValue};
    use settings::SettingsModel;

    /// A reader whose loader does not start until the test says so, which is
    /// as slow a decode as the test's own clock can describe. Until then the
    /// reader has nothing to draw.
    struct Held {
        window: TestAppWindow<ReaderView>,
        release: async_channel::Sender<()>,
    }

    impl Held {
        /// Lets the loader open the book, and the reader receive its pages.
        fn release(&self, app: &TestApp) {
            self.release.try_send(()).unwrap();
            app.run_until_parked();
        }
    }

    fn open(
        app: &mut TestApp,
        options: ReaderOptions,
        book: ScheduledTestBook,
        hold: bool,
    ) -> Held {
        // The spinner and the fade are animations, which these tests do not
        // time. Reduced motion shows the placeholder at once and still.
        app.update(|cx| cx.set_reduce_motion(true));
        let (release, held) = async_channel::bounded(1);
        let window = app.open_window(|window, cx| {
            let client =
                decode::DecodeService::shared(cx, lt_sched::still::Limits::default()).client();
            let mut view = ReaderView::with_runner(
                "Loading".into(),
                options.clone(),
                window,
                cx,
                move |commands, completed| async move {
                    if hold {
                        let _ = held.recv().await;
                    }
                    scheduled::run(
                        4.try_into().unwrap(),
                        options,
                        book,
                        None,
                        client,
                        commands,
                        completed,
                    )
                    .await;
                },
            );
            view.scheduled = true;
            view
        });
        app.run_until_parked();
        Held { window, release }
    }

    fn shown(window: &TestAppWindow<ReaderView>) -> bool {
        window.read(|view, _| view.placeholder_visible())
    }

    /// Whether the reader holds a grace timer. An idle reader holds none.
    fn timer(window: &TestAppWindow<ReaderView>) -> bool {
        window.read(|view, _| view.grace.is_some())
    }

    /// How many times the placeholder has come up.
    fn appearances(window: &TestAppWindow<ReaderView>) -> u64 {
        window.read(|view, _| view.placeholder_serial)
    }

    fn pixels(window: &TestAppWindow<ReaderView>) -> bool {
        window.read(|view, _| !indices(view).is_empty())
    }

    #[test]
    fn loading_placeholder_appears_only_for_pages_without_pixels() {
        // 1. A cached page: the book is open and its first page decoded before
        // anyone looked, and a turn finds the next one prefetched.
        let mut app = TestApp::new();
        let mut cached = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook::default(),
            false,
        );
        assert!(pixels(&cached.window));
        cached.window.simulate_keystroke("pagedown");
        assert_eq!(cached.window.read(|view, _| indices(view)), [1]);
        app.advance_clock(GRACE * 2);
        assert_eq!(appearances(&cached.window), 0, "a cached page showed it");
        assert!(!timer(&cached.window), "an idle reader holds a timer");

        // 2. A page with only a preview: its detail is refused, so the
        // preview is all it will ever have. It is a page.
        let mut app = TestApp::new();
        let mut preview = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook {
                refuse_detail: true,
                ..ScheduledTestBook::default()
            },
            false,
        );
        preview.window.simulate_keystroke("pagedown");
        preview.window.read(|view, _| {
            assert_eq!(indices(view), [1]);
            assert!(view.status.is_some(), "the detail was not refused");
        });
        app.advance_clock(GRACE * 3);
        assert_eq!(appearances(&preview.window), 0, "a preview showed it");
        assert!(!timer(&preview.window));

        // 3. A page that decodes within the grace period. The reader has
        // nothing to draw until it does, and keeps time while it waits, but
        // it never gets as far as showing.
        let mut app = TestApp::new();
        let prompt = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook::default(),
            true,
        );
        assert!(!pixels(&prompt.window));
        assert!(timer(&prompt.window), "the wait has no timer");
        app.advance_clock(GRACE - Duration::from_millis(1));
        assert!(!shown(&prompt.window), "it showed before the grace period");
        prompt.release(&app);
        assert!(pixels(&prompt.window));
        assert!(!timer(&prompt.window), "pixels left the timer running");
        app.advance_clock(GRACE * 2);
        assert_eq!(appearances(&prompt.window), 0, "a prompt page showed it");

        // 4. A slow decode with no pixels shows it, but only once the grace
        // period is up, and hides it the moment pixels arrive.
        let mut app = TestApp::new();
        let slow = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook::default(),
            true,
        );
        app.advance_clock(GRACE / 2);
        assert!(!shown(&slow.window));
        app.advance_clock(GRACE / 2 - Duration::from_millis(1));
        assert!(!shown(&slow.window), "it showed a millisecond early");
        app.advance_clock(Duration::from_millis(1));
        assert!(shown(&slow.window), "it never showed");
        assert!(!timer(&slow.window), "a shown placeholder holds a timer");
        assert_eq!(appearances(&slow.window), 1);
        slow.window
            .read(|view, _| assert_eq!(view.placeholder_text(), Some("Opening archive…")));
        slow.release(&app);
        assert!(pixels(&slow.window));
        assert!(!shown(&slow.window), "it stayed over pixels");
        assert!(!timer(&slow.window));
        app.advance_clock(GRACE * 2);
        assert_eq!(appearances(&slow.window), 1, "it came back over pixels");

        // 5. With IsLoadingPageVisible off it never shows, however slow, and
        // the reader does not even keep time.
        let mut app = TestApp::new();
        let off = open(
            &mut app,
            ReaderOptions {
                show_loading: false,
                ..ReaderOptions::default()
            },
            ScheduledTestBook::default(),
            true,
        );
        assert!(off.window.read(|view, _| view.awaiting_pixels()));
        assert!(!timer(&off.window), "a disabled placeholder holds a timer");
        app.advance_clock(GRACE * 10);
        assert_eq!(appearances(&off.window), 0, "a disabled placeholder showed");
        off.release(&app);
        assert!(pixels(&off.window));
        assert_eq!(appearances(&off.window), 0);
    }

    #[test]
    fn a_turn_over_a_retained_page_never_shows_the_placeholder() {
        // The page on screen is a fallback for the one being loaded, however
        // slowly. The placeholder is for a page with nothing to draw.
        let mut app = TestApp::new();
        let mut held = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook::default(),
            false,
        );
        held.window.update(|view, _, cx| {
            // A turn the loader has not answered.
            view.loading = true;
            view.restart_grace(cx);
        });
        assert!(held.window.read(|view, _| indices(view) == [0]));
        assert!(!timer(&held.window), "a retained page started a timer");
        app.advance_clock(GRACE * 4);
        assert_eq!(appearances(&held.window), 0);
        assert!(!shown(&held.window));
    }

    #[test]
    fn only_current_solid_seek_progress_uses_the_short_delay_over_retained_pixels() {
        let mut app = TestApp::new();
        let mut held = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook::default(),
            false,
        );
        let sample = lt_format_api::MemberProgress {
            packed: 3,
            total: 4,
        };
        held.window.update(|view, _, cx| {
            view.loading = true;
            view.intent = 2;
            view.report_archive_progress(1, sample, cx);
        });
        assert!(!timer(&held.window));
        held.window.update(|view, _, cx| {
            view.report_archive_progress(2, sample, cx);
            view.finish_archive_progress(2, cx);
        });
        app.advance_clock(Duration::from_millis(100));
        assert!(!shown(&held.window) && !timer(&held.window));

        held.window
            .update(|view, _, cx| view.report_archive_progress(2, sample, cx));
        app.advance_clock(Duration::from_millis(50));
        // The same share again keeps the delay already running.
        held.window
            .update(|view, _, cx| view.report_archive_progress(2, sample, cx));
        app.advance_clock(Duration::from_millis(49));
        assert!(!shown(&held.window));
        app.advance_clock(Duration::from_millis(1));
        held.window.read(|view, _| {
            assert_eq!(indices(view), [0]);
            assert_eq!(view.placeholder_text(), Some("Loading archive page…"));
            assert_eq!(view.archive_progress, Some(75));
        });

        held.window.update(|view, _, cx| {
            view.finish_archive_progress(1, cx);
            assert_eq!(view.archive_progress, Some(75));
            view.finish_archive_progress(2, cx);
            view.loading = false;
            view.sync_placeholder(cx);
            view.report_archive_progress(2, sample, cx);
        });
        assert!(!shown(&held.window) && !timer(&held.window));

        held.window.update(|view, _, cx| {
            view.strip.enabled = true;
            view.report_archive_progress(2, sample, cx);
            assert_eq!(view.archive_progress, Some(75));
            view.finish_archive_progress(2, cx);
            view.strip.enabled = false;
            view.show_loading = false;
            view.loading = true;
            view.intent = 3;
            view.report_archive_progress(3, sample, cx);
        });
        app.advance_clock(Duration::from_millis(250));
        assert!(!shown(&held.window) && !timer(&held.window));
    }

    /// Runs the reader until `done`, while decode workers run on their own
    /// threads, without moving the test clock.
    fn until(
        app: &mut TestApp,
        window: &TestAppWindow<ReaderView>,
        done: impl Fn(&ReaderView) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !window.read(|view, _| done(view)) {
            assert!(
                std::time::Instant::now() < deadline,
                "the reader did not settle"
            );
            app.run_until_parked();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_solid_seek_reports_progress_over_the_retained_page_until_it_ends() {
        let mut app = TestApp::new();
        let (step, steps) = async_channel::unbounded();
        let sample = |packed| lt_format_api::MemberProgress { packed, total: 8 };
        let book = ScheduledTestBook {
            solid_seek: Some((vec![sample(2), sample(6)], steps)),
            ..ScheduledTestBook::default()
        };
        let mut held = open(&mut app, ReaderOptions::default(), book, false);
        assert_eq!(held.window.read(|view, _| indices(view)), [0]);

        held.window.simulate_keystroke("pagedown");
        step.try_send(()).unwrap();
        until(&mut app, &held.window, |view| {
            view.archive_progress == Some(25)
        });
        assert_eq!(held.window.read(|view, _| indices(view)), [0], "page kept");
        assert!(!shown(&held.window));
        app.advance_clock(Duration::from_millis(100));
        assert!(
            shown(&held.window),
            "seek progress shows after its short delay"
        );
        assert_eq!(
            held.window.read(|view, _| view.placeholder_text()),
            Some("Loading archive page…")
        );
        let serial = appearances(&held.window);

        step.try_send(()).unwrap();
        until(&mut app, &held.window, |view| {
            view.archive_progress == Some(75)
        });
        assert!(shown(&held.window));
        assert_eq!(appearances(&held.window), serial, "progress kept its place");

        // The seek's end takes the notice down while the page still decodes,
        // and the retained page stays without a placeholder over it.
        step.try_send(()).unwrap();
        until(&mut app, &held.window, |view| {
            view.archive_progress.is_none()
        });
        assert_eq!(held.window.read(|view, _| indices(view)), [0]);
        assert!(!shown(&held.window), "the ended seek left its notice up");
        app.advance_clock(GRACE * 2);
        assert!(!shown(&held.window));

        step.try_send(()).unwrap();
        until(&mut app, &held.window, |view| indices(view) == [1]);
        assert!(!shown(&held.window));
    }

    #[test]
    fn a_turn_gives_the_wait_for_its_page_a_grace_period_of_its_own() {
        let mut app = TestApp::new();
        let mut held = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook::default(),
            true,
        );
        app.advance_clock(GRACE * 3 / 4);
        // A turn queued mid-wait is for another page, which has had no time.
        held.window.update(|view, window, cx| {
            view.queue_navigation(Command::Turn(Turn::Next, TurnUnit::Frame), window, cx);
        });
        app.advance_clock(GRACE / 2);
        assert!(!shown(&held.window), "the new page had no grace period");
        app.advance_clock(GRACE / 2);
        assert!(shown(&held.window));
        // Once it is up, another turn does not take it away and bring it back.
        held.window.update(|view, window, cx| {
            view.queue_navigation(Command::Turn(Turn::Next, TurnUnit::Frame), window, cx);
        });
        assert!(shown(&held.window));
        assert_eq!(appearances(&held.window), 1);
        held.release(&app);
        assert!(!shown(&held.window) && !timer(&held.window));
    }

    #[test]
    fn a_failed_page_with_nothing_to_show_waits_to_say_it_is_loading() {
        let mut app = TestApp::new();
        let mut broken = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook {
                bad_page: Some(0),
                ..ScheduledTestBook::default()
            },
            false,
        );
        broken.window.read(|view, _| {
            assert!(indices(view).is_empty());
            assert!(view.status.is_some());
            assert!(!view.awaiting_pixels());
        });
        // A turn that is not answered yet: the error is all that is up, and
        // the placeholder takes the view's message after the grace period.
        broken.window.update(|view, _, cx| {
            view.loading = true;
            view.restart_grace(cx);
        });
        assert!(!shown(&broken.window));
        app.advance_clock(GRACE);
        broken
            .window
            .read(|view, _| assert_eq!(view.placeholder_text(), Some("Loading page…")));
        // The frame that ends the wait ends the placeholder, and the error
        // the reader keeps is the view's message again.
        broken.window.update(|view, _, cx| {
            view.loading = false;
            view.sync_placeholder(cx);
        });
        assert!(!shown(&broken.window) && !timer(&broken.window));
    }

    #[test]
    fn the_placeholder_follows_edits_of_its_settings() {
        let mut app = TestApp::new();
        let model = app.update(|cx| SettingsModel::install(NativeSettings::default(), None, cx));
        let held = open(
            &mut app,
            ReaderOptions::default(),
            ScheduledTestBook::default(),
            true,
        );
        let edit = |app: &mut TestApp, path: &str, value: SettingValue| {
            let setting = lt_settings::native::catalog::find(path).unwrap();
            app.update(|cx| {
                model.update(cx, |model, cx| model.edit(setting, value, cx).unwrap());
            });
        };
        let look = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| (view.placeholder_visible(), view.placeholder_text()))
        };
        app.advance_clock(GRACE);
        assert_eq!(look(&held.window), (true, Some("Opening archive…")));

        // Off takes it down and drops the timer, on starts the wait again.
        edit(
            &mut app,
            "Performance.IsLoadingPageVisible",
            SettingValue::Bool(false),
        );
        assert_eq!(look(&held.window), (false, None));
        assert!(!timer(&held.window));
        edit(
            &mut app,
            "Performance.IsLoadingPageVisible",
            SettingValue::Bool(true),
        );
        assert!(timer(&held.window));
        app.advance_clock(GRACE);
        assert_eq!(look(&held.window), (true, Some("Opening archive…")));

        // The style restyles it in place, and `None` is another way off.
        edit(
            &mut app,
            "Notice.NowLoadingShowMessageStyle",
            SettingValue::Text("TinyIconOnly".into()),
        );
        assert_eq!(look(&held.window), (true, None));
        held.window.read(|view, _| {
            assert_eq!(view.loading_style, ShowMessageStyle::TinyIconOnly);
        });
        edit(
            &mut app,
            "Notice.NowLoadingShowMessageStyle",
            SettingValue::Text("None".into()),
        );
        assert_eq!(look(&held.window), (false, None));
        assert!(!timer(&held.window));
        edit(
            &mut app,
            "Notice.NowLoadingShowMessageStyle",
            SettingValue::Text("Tiny".into()),
        );
        app.advance_clock(GRACE);
        assert_eq!(look(&held.window), (true, Some("Opening archive…")));
        held.release(&app);
        assert_eq!(look(&held.window), (false, None));
        assert!(pixels(&held.window));
    }

    #[test]
    fn the_placeholder_draws_in_every_style_with_an_accessible_status() {
        use gpui_kit::Element as _;

        for (style, words) in [
            (ShowMessageStyle::Normal, true),
            (ShowMessageStyle::NormalIconOnly, false),
            (ShowMessageStyle::Tiny, true),
            (ShowMessageStyle::TinyIconOnly, false),
        ] {
            for reduce_motion in [true, false] {
                let mut app = TestApp::new();
                let mut held = open(
                    &mut app,
                    ReaderOptions {
                        loading_style: style,
                        ..ReaderOptions::default()
                    },
                    ScheduledTestBook::default(),
                    true,
                );
                app.update(|cx| cx.set_reduce_motion(reduce_motion));
                app.advance_clock(GRACE);
                let case = format!("{style:?}, reduce motion {reduce_motion}");
                assert!(shown(&held.window), "{case}");
                held.window.draw();
                assert!(shown(&held.window), "{case}: hidden by a draw");
                // The status names what the reader waits for, with or
                // without the words on screen.
                held.window.update(|view, _, cx| {
                    assert_eq!(
                        view.placeholder_text(),
                        words.then_some("Opening archive…"),
                        "{case}"
                    );
                    let status = view.placeholder_status(cx).unwrap().into_element();
                    assert!(view.placeholder_element(cx).is_some(), "{case}");
                    let mut node = Default::default();
                    status.write_a11y_info(&mut node);
                    assert_eq!(node.label(), Some("Opening archive…"), "{case}");
                });
                held.release(&app);
                held.window.draw();
                assert!(!shown(&held.window), "{case}");
            }
        }
    }
}

/// What a page move does with the frame it leaves (issue #88).
mod transition {
    use super::*;
    use crate::reader::transition::{Drawn, Fade, Motion, Outgoing, Pose, moved};
    use gpui_kit::Task;
    use lt_core::{
        frame::View,
        geom::{Affine, Point, Rect},
        pan_zoom::{Glide, PageMoveType},
        view_transform::TransformPreferences,
    };

    /// Long enough that no test runs past it on the real clock.
    const SECONDS: f64 = 5.0;

    fn options(order: ReadOrder, kind: PageMoveType, seconds: f64) -> ReaderOptions {
        ReaderOptions {
            book: BookSetting {
                read_order: order,
                ..BookSetting::default()
            },
            transforms: TransformPreferences {
                page_move_duration: seconds,
                page_move_type: kind,
                ..TransformPreferences::default()
            },
            ..ReaderOptions::default()
        }
    }

    fn open(app: &mut TestApp, options: ReaderOptions, count: usize) -> TestAppWindow<ReaderView> {
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_options(
                "Move".into(),
                options,
                move || Ok((count.try_into().unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        });
        window.update(|view, _, _| view.record_atlas());
        window.draw();
        window.draw();
        window
    }

    /// Turns and lets the page's tiles arrive and paint.
    fn turn(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>, key: &str) {
        window.simulate_keystroke(key);
        settle(app, window);
    }

    /// Lets tiles arrive and paint until nothing more changes.
    fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
    }

    /// Moves the reader's clock a `fraction` of the move on, and paints there.
    fn advance(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>, fraction: f64) {
        window.update(|view, _, _| {
            view.transforms
                .advance(Duration::from_secs_f64(SECONDS * fraction));
        });
        settle(app, window);
    }

    /// Ends the move now, as its timer would.
    fn finish(window: &mut TestAppWindow<ReaderView>) {
        window.update(|view, window, cx| view.end_outgoing(window, cx));
        window.draw();
    }

    fn tracked(app: &mut TestApp) -> u64 {
        app.update(|cx| cx.global::<SharedAtlas>().tracked_bytes())
    }

    /// Atlas bytes of the frame on screen and of the one leaving it.
    fn resident(view: &ReaderView) -> (u64, u64) {
        let bytes = |pages: &mut dyn Iterator<Item = &VisiblePage>| {
            pages.map(|page| page.atlas.borrow().atlas_bytes()).sum()
        };
        (
            bytes(&mut view.visible.iter().flatten()),
            view.outgoing
                .as_ref()
                .map_or(0, |outgoing| bytes(&mut outgoing.pages.iter())),
        )
    }

    /// How many scene snapshots hold atlas images: the frame on screen and
    /// the frame it replaced.
    fn snapshots(view: &ReaderView) -> usize {
        usize::from(view.visible.iter().any(Option::is_some)) + usize::from(view.outgoing.is_some())
    }

    fn leaving(view: &ReaderView) -> Vec<usize> {
        view.outgoing.as_ref().map_or_else(Vec::new, |outgoing| {
            outgoing
                .pages
                .iter()
                .map(|page| page.placement.index)
                .collect()
        })
    }

    #[test]
    fn both_frames_are_drawn_while_a_move_runs_in_either_direction() {
        for order in [ReadOrder::LeftToRight, ReadOrder::RightToLeft] {
            for back in [false, true] {
                for kind in [PageMoveType::Scroll, PageMoveType::Fade] {
                    let case = format!("{order:?} back {back} {kind:?}");
                    let mut app = TestApp::new();
                    let mut window = open(&mut app, options(order, kind, SECONDS), 4);
                    if back {
                        turn(&mut app, &mut window, "pagedown");
                        advance(&mut app, &mut window, 1.0);
                        finish(&mut window);
                    }
                    let (from, to) = if back { (1, 0) } else { (0, 1) };
                    let before = window.read(|view, _| {
                        let frame = view
                            .visible_page(0)
                            .unwrap()
                            .atlas
                            .borrow_mut()
                            .take_frames();
                        frame.last().expect("the page painted").raster_pixels
                    });
                    turn(
                        &mut app,
                        &mut window,
                        if back { "pageup" } else { "pagedown" },
                    );
                    // A third of the way: the pages meet on screen, or cross-fade.
                    advance(&mut app, &mut window, 0.3);
                    window.read(|view, _| {
                        assert_eq!(indices(view), [to], "{case}");
                        assert_eq!(leaving(view), [from], "{case}");
                        assert_eq!(snapshots(view), 2, "{case}");
                        let outgoing = view.outgoing.as_ref().unwrap();
                        let now = view.transforms.now();
                        let pose = outgoing.pose(now);
                        match kind {
                            PageMoveType::Scroll => {
                                // The next page lies on the right in a left-to-right
                                // book, and the incoming frame starts there.
                                let ahead = (order == ReadOrder::LeftToRight) != back;
                                let towards = if ahead { 1.0 } else { -1.0 };
                                let incoming = -view.transforms.slide.residual(now).x;
                                assert!(incoming * towards > 0.0, "{case}: incoming {incoming}");
                                assert!(pose.dx * towards < 0.0, "{case}: outgoing {}", pose.dx);
                                assert_eq!(pose.opacity, 1.0, "{case}");
                                assert!(view.fade_opacity().is_none(), "{case}");
                            }
                            PageMoveType::Fade => {
                                let incoming = view.fade_opacity().expect("the frame fades in");
                                assert_eq!(pose.dx, 0.0, "{case}");
                                assert!(
                                    (pose.opacity + incoming - 1.0).abs() < 1e-3,
                                    "{case}: {} and {incoming} cross-fade",
                                    pose.opacity
                                );
                                assert!(pose.opacity > 0.0, "{case}");
                            }
                        }
                        // Both are in the atlas and were painted this frame, and the
                        // old one draws no more than it did on its own.
                        for page in view.visible.iter().flatten() {
                            assert!(page.atlas.borrow().resident_images() > 0, "{case}");
                            let frames = page.atlas.borrow_mut().take_frames();
                            assert!(frames.last().is_some_and(|f| f.draws > 0), "{case}");
                        }
                        for page in &outgoing.pages {
                            assert!(page.atlas.borrow().resident_images() > 0, "{case}");
                            let frames = page.atlas.borrow_mut().take_frames();
                            let last = frames.last().expect("the old page painted again");
                            assert!(last.draws > 0, "{case}: not drawn");
                            assert!(last.raster_pixels <= before, "{case}: overdraw");
                        }
                        assert!(!view.placeholder_visible() && !view.awaiting_pixels());
                    });
                }
            }
        }
    }

    #[test]
    fn the_outgoing_frame_and_its_budget_go_when_the_move_ends() {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS),
            3,
        );
        let shared = app.update(|cx| cx.global::<SharedAtlas>().clone());
        let alone = tracked(&mut app);
        assert!(alone > 0);
        turn(&mut app, &mut window, "pagedown");
        advance(&mut app, &mut window, 0.3);
        let old = window.read(|view, _| {
            let (frame, leaving) = resident(view);
            assert!(frame > 0 && leaving > 0);
            view.outgoing.as_ref().unwrap().pages[0].atlas.clone()
        });
        // Both snapshots count, to the byte.
        let during = window.read(|view, _| resident(view));
        assert_eq!(tracked(&mut app), during.0 + during.1);
        assert!(old.borrow().share_bytes().is_some());

        // The timer ends the move, whatever the clock the paint reads.
        app.advance_clock(Duration::from_secs_f64(SECONDS) - Duration::from_millis(1));
        app.run_until_parked();
        window.draw();
        assert!(window.read(|view, _| view.outgoing.is_some()));
        app.advance_clock(Duration::from_millis(2));
        app.run_until_parked();
        window.draw();
        window.read(|view, _| {
            assert!(view.outgoing.is_none());
            assert_eq!(snapshots(view), 1);
            assert_eq!(indices(view), [1]);
        });
        assert_eq!(old.borrow().resident_images(), 0);
        assert_eq!(old.borrow().atlas_bytes(), 0);
        let after = window.read(|view, _| resident(view));
        assert_eq!(after.1, 0);
        assert_eq!(tracked(&mut app), after.0, "nothing is left tracked");
        assert!(shared.tracked_bytes() > 0);
    }

    #[test]
    fn rapid_turns_keep_two_snapshots_and_drop_what_they_supersede() {
        for kind in [PageMoveType::Scroll, PageMoveType::Fade] {
            let mut app = TestApp::new();
            let mut window = open(&mut app, options(ReadOrder::LeftToRight, kind, SECONDS), 8);
            let mut superseded = Vec::new();
            for step in 1..=5 {
                turn(&mut app, &mut window, "pagedown");
                advance(&mut app, &mut window, 0.3);
                let counted = tracked(&mut app);
                window.read(|view, _| {
                    let case = format!("{kind:?} step {step}");
                    assert_eq!(indices(view), [step], "{case}");
                    assert_eq!(leaving(view), [step - 1], "{case}");
                    assert!(snapshots(view) <= 2, "{case}");
                    let (frame, old) = resident(view);
                    assert_eq!(counted, frame + old, "{case}: leaked bytes");
                });
                let atlas =
                    window.read(|view, _| view.outgoing.as_ref().unwrap().pages[0].atlas.clone());
                for older in &superseded {
                    let older: &Rc<RefCell<AtlasState>> = older;
                    assert_eq!(older.borrow().resident_images(), 0, "{kind:?} {step}");
                    assert_eq!(older.borrow().atlas_bytes(), 0, "{kind:?} {step}");
                }
                superseded.push(atlas);
                // Every superseded snapshot but the one now leaving is gone.
                superseded.retain(|atlas| atlas.borrow().resident_images() > 0);
                assert_eq!(superseded.len(), 1, "{kind:?} step {step}");
            }
            // Two turns before the next paint: the frame between them was never
            // drawn, so it has nothing to keep, and the count still holds.
            window.simulate_keystroke("pagedown");
            window.simulate_keystroke("pagedown");
            window.read(|view, _| assert!(snapshots(view) <= 2, "{kind:?}"));
            window.draw();
            window.read(|view, _| {
                let (frame, old) = resident(view);
                assert!(snapshots(view) <= 2, "{kind:?}");
                assert_eq!(view.atlas_budget.tracked_bytes(), frame + old, "{kind:?}");
            });
        }
    }

    #[test]
    fn immediate_page_changes_keep_no_outgoing_frame() {
        // The default duration is zero, and reduced motion removes any.
        assert_eq!(TransformPreferences::default().page_move_duration, 0.0);
        for (reduced, seconds) in [(false, 0.0), (true, SECONDS)] {
            for kind in [PageMoveType::Scroll, PageMoveType::Fade] {
                let case = format!("reduced {reduced}, {seconds} s, {kind:?}");
                let mut app = TestApp::new();
                app.update(|cx| cx.set_reduce_motion(reduced));
                let mut window = open(&mut app, options(ReadOrder::LeftToRight, kind, seconds), 3);
                let old = window.read(|view, _| view.visible_page(0).unwrap().atlas.clone());
                assert!(old.borrow().resident_images() > 0);
                turn(&mut app, &mut window, "pagedown");
                window.read(|view, _| {
                    assert_eq!(indices(view), [1], "{case}");
                    assert!(view.outgoing.is_none(), "{case}");
                    assert!(view.fade.is_none(), "{case}");
                    assert!(view.fade_opacity().is_none(), "{case}");
                    assert!(!view.transforms.is_gliding(), "{case}");
                    assert_eq!(snapshots(view), 1, "{case}");
                });
                assert_eq!(old.borrow().resident_images(), 0, "{case}");
                assert_eq!(old.borrow().atlas_bytes(), 0, "{case}");
                let frame = window.read(|view, _| resident(view).0);
                assert_eq!(tracked(&mut app), frame, "{case}");
            }
        }
    }

    #[test]
    fn a_move_ends_when_reduced_motion_or_a_zero_duration_arrives() {
        for kind in [PageMoveType::Scroll, PageMoveType::Fade] {
            for reduce in [true, false] {
                let case = format!("{kind:?}, reduced motion {reduce}");
                let mut app = TestApp::new();
                let mut window = open(&mut app, options(ReadOrder::LeftToRight, kind, SECONDS), 3);
                turn(&mut app, &mut window, "pagedown");
                let old = window.read(|view, _| {
                    assert!(view.outgoing.is_some(), "{case}");
                    assert!(
                        view.transforms.is_gliding() || view.fade.is_some(),
                        "{case}"
                    );
                    view.outgoing.as_ref().unwrap().pages[0].atlas.clone()
                });
                if reduce {
                    app.update(|cx| cx.set_reduce_motion(true));
                } else {
                    window.update(|view, _, cx| {
                        view.set_transform_preferences(TransformPreferences::default(), cx);
                    });
                }
                window.draw();
                window.read(|view, _| {
                    assert!(view.outgoing.is_none(), "{case}");
                    assert!(view.fade.is_none(), "{case}");
                    assert!(!view.transforms.is_gliding(), "{case}: still sliding");
                });
                assert_eq!(old.borrow().resident_images(), 0, "{case}");
                let frame = window.read(|view, _| resident(view).0);
                assert_eq!(tracked(&mut app), frame, "{case}");
            }
        }
    }

    #[test]
    fn a_turn_at_the_book_edge_starts_no_move() {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS),
            2,
        );
        turn(&mut app, &mut window, "pagedown");
        let (revision, leaving_atlas) = window.read(|view, _| {
            (
                view.frame_revision,
                view.outgoing.as_ref().unwrap().pages[0].atlas.clone(),
            )
        });
        advance(&mut app, &mut window, 1.0);
        finish(&mut window);
        settle(&mut app, &mut window);
        let tracked_before = tracked(&mut app);
        assert!(tracked_before > 0);
        for _ in 0..3 {
            turn(&mut app, &mut window, "pagedown");
            window.read(|view, _| {
                assert_eq!(indices(view), [1]);
                assert_eq!(view.frame_revision, revision, "refitted");
                assert!(view.outgoing.is_none(), "an edge turn moves nothing");
                assert!(view.fade.is_none());
                assert!(!view.transforms.is_gliding());
                assert!(!view.placeholder_visible());
            });
        }
        assert_eq!(tracked(&mut app), tracked_before);
        assert_eq!(leaving_atlas.borrow().resident_images(), 0);
    }

    #[test]
    fn an_edge_turn_in_the_middle_of_a_move_keeps_that_move() {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS),
            2,
        );
        turn(&mut app, &mut window, "pagedown");
        let kept = window.read(|view, _| view.outgoing.as_ref().unwrap().pages[0].atlas.clone());
        turn(&mut app, &mut window, "pagedown");
        window.read(|view, _| {
            assert_eq!(leaving(view), [0]);
            assert!(Rc::ptr_eq(
                &view.outgoing.as_ref().unwrap().pages[0].atlas,
                &kept
            ));
            assert!(kept.borrow().resident_images() > 0);
        });
    }

    fn scheduled(app: &mut TestApp, options: ReaderOptions) -> TestAppWindow<ReaderView> {
        scheduled_book(app, options, ScheduledTestBook::default())
    }

    fn scheduled_book(
        app: &mut TestApp,
        options: ReaderOptions,
        book: ScheduledTestBook,
    ) -> TestAppWindow<ReaderView> {
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Move".into(),
                options,
                lt_sched::still::Limits::default(),
                || Ok((3.try_into().unwrap(), book)),
                window,
                cx,
            )
        });
        window.update(|view, _, _| view.record_atlas());
        for _ in 0..3 {
            settle(app, &mut window);
            app.advance_clock(Duration::from_millis(50));
        }
        window
    }

    #[test]
    fn a_scheduled_reader_keeps_the_outgoing_tiles_and_never_shows_loading() {
        let mut app = TestApp::new();
        let mut window = scheduled_book(
            &mut app,
            ReaderOptions {
                show_loading: true,
                ..options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS)
            },
            ScheduledTestBook {
                large: true,
                ..ScheduledTestBook::default()
            },
        );
        // A tile besides the top one, so that dropping tiles shows.
        window.update(|view, window, cx| {
            let id = window.window_handle().window_id().as_u64();
            let tile = lt_core::pyramid::TileKey {
                level: 0,
                col: 1,
                row: 1,
            };
            let page = view.visible_page(0).unwrap();
            page.model
                .update(cx, |model, cx| model.set_demand(id, vec![tile], cx));
        });
        window.draw();
        let (cached, atlas, model) = window.read(|view, cx| {
            let page = view.visible_page(0).unwrap();
            (
                page.model.read(cx).cached_bytes(),
                page.atlas.clone(),
                page.model.clone(),
            )
        });
        assert!(cached > 1 << 20 && atlas.borrow().resident_images() > 0);
        // Queueing the turn keeps the frame's atlas images for the move.
        window.update(|view, window, cx| {
            let turn = Command::Turn(Turn::Next, TurnUnit::Frame);
            assert!(view.queue_navigation(turn, window, cx));
        });
        assert!(atlas.borrow().resident_images() > 0, "released at the turn");
        window.read(|_, cx| {
            let kept = model.read(cx).cached_bytes();
            assert_eq!(kept, cached, "tiles dropped at the turn");
        });
        for _ in 0..3 {
            settle(&mut app, &mut window);
            app.advance_clock(Duration::from_millis(50));
            window.read(|view, _| {
                assert!(!view.placeholder_visible(), "loading flashed");
                assert!(!view.awaiting_pixels());
            });
        }
        advance(&mut app, &mut window, 0.3);
        let old = window.read(|view, cx| {
            assert_eq!(leaving(view), [0]);
            let page = &view.outgoing.as_ref().unwrap().pages[0];
            // The paint keeps the tiles it draws, so some may go, but not down
            // to the top tile that every page keeps.
            let kept = page.model.read(cx).cached_bytes();
            assert!(kept > 1 << 20 && kept <= cached, "{kept} of {cached} kept");
            assert!(Rc::ptr_eq(&page.atlas, &atlas));
            assert!(page.atlas.borrow().resident_images() > 0);
            page.model.clone()
        });
        app.advance_clock(Duration::from_secs_f64(SECONDS));
        app.run_until_parked();
        window.draw();
        window.read(|view, _| assert!(view.outgoing.is_none()));
        assert_eq!(atlas.borrow().resident_images(), 0);
        assert_eq!(atlas.borrow().atlas_bytes(), 0);
        window.read(|_, cx| {
            let top = old.read(cx).cached_bytes();
            assert_eq!(top, 1 << 20, "only the top tile stays after the move");
        });
    }

    #[test]
    fn a_scheduled_turn_without_a_move_releases_the_frame_at_once() {
        let mut app = TestApp::new();
        let mut window = scheduled(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Scroll, 0.0),
        );
        let atlas = window.read(|view, _| view.visible_page(0).unwrap().atlas.clone());
        assert!(atlas.borrow().resident_images() > 0);
        window.update(|view, window, cx| {
            let turn = Command::Turn(Turn::Next, TurnUnit::Frame);
            assert!(view.queue_navigation(turn, window, cx));
        });
        assert_eq!(atlas.borrow().resident_images(), 0);
    }

    #[test]
    fn a_scheduled_jump_keeps_the_frame_for_the_move_like_a_turn() {
        for command in [
            Command::Jump(2, None),
            Command::Book(BookEdit::PageMode(PageMode::WidePage)),
        ] {
            let mut app = TestApp::new();
            let mut window = scheduled(
                &mut app,
                options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS),
            );
            let atlas = window.read(|view, _| view.visible_page(0).unwrap().atlas.clone());
            window.update(|view, window, cx| {
                view.queue_navigation(command, window, cx);
            });
            assert!(
                atlas.borrow().resident_images() > 0,
                "released at the command"
            );
        }
    }

    #[test]
    fn a_page_redrawn_from_its_preview_still_leaves_with_the_move() {
        let mut app = TestApp::new();
        let mut window = scheduled_book(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS),
            ScheduledTestBook {
                sharp_detail: true,
                ..ScheduledTestBook::default()
            },
        );
        // Page 1 refines to its detail; turning away first puts its preview
        // back, a fresh page that no paint has drawn yet.
        window.simulate_keystroke("pagedown");
        for _ in 0..30 {
            settle(&mut app, &mut window);
            app.advance_clock(Duration::from_millis(50));
        }
        advance(&mut app, &mut window, 1.0);
        finish(&mut window);
        assert!(window.read(|view, _| view.detailed && indices(view) == [1]));
        let (before, before_size) = window.read(|view, cx| {
            let page = view.visible_page(0).unwrap();
            let pyramid = page.model.read(cx).source().pyramid().clone();
            let size = Point::new(f64::from(pyramid.width()), f64::from(pyramid.height()));
            (page.drawn.unwrap(), size)
        });
        // Turning away puts the preview back first, as `queue_navigation`
        // does: a fresh page that no paint has drawn, which still knows where
        // the detail was drawn, in the preview's own pixels.
        window.update(|view, window, cx| {
            let mut fallback = view.fallback.clone().expect("the preview is kept");
            fallback.intent = Some(view.intent);
            fallback.refinement = true;
            view.apply(Ok(fallback), window, cx);
            let page = view.visible_page(0).unwrap();
            let pyramid = page.model.read(cx).source().pyramid().clone();
            let size = Point::new(f64::from(pyramid.width()), f64::from(pyramid.height()));
            assert_eq!(size, Point::new(24.0, 32.0), "the preview is back");
            assert_eq!(before_size, Point::new(48.0, 64.0), "the page had refined");
            let inherited = page.drawn.expect("the preview kept the place");
            let end = inherited.view.source_to_device.apply(size);
            let start = before.view.source_to_device.apply(before_size);
            assert!((end.x - start.x).abs() < 1e-6 && (end.y - start.y).abs() < 1e-6);
            assert_eq!(inherited.view.viewport, before.view.viewport);
        });
        // And the turn that follows moves it out.
        window.update(|view, window, cx| {
            let turn = Command::Turn(Turn::Next, TurnUnit::Frame);
            assert!(view.queue_navigation(turn, window, cx));
        });
        settle(&mut app, &mut window);
        window.read(|view, _| {
            assert_eq!(indices(view), [2]);
            assert_eq!(leaving(view), [1], "the preview page was not kept");
        });
    }

    #[test]
    fn a_page_shared_by_two_frames_still_leaves_with_the_first() {
        // A divided page's halves are one page and one model; the half that
        // goes and the half that comes each get their own.
        let mut app = TestApp::new();
        let book = ReaderOptions {
            book: BookSetting {
                divide_page: true,
                ..BookSetting::default()
            },
            ..options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS)
        };
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_options(
                "Divided".into(),
                book,
                || Ok((2.try_into().unwrap(), |index| Ok(picture(index, 560, 400)))),
                window,
                cx,
            )
        });
        window.update(|view, _, _| view.record_atlas());
        settle(&mut app, &mut window);
        let first = window.read(|view, _| view.visible_page(0).unwrap().placement);
        turn(&mut app, &mut window, "pagedown");
        advance(&mut app, &mut window, 0.3);
        window.read(|view, _| {
            let leaving_page = &view.outgoing.as_ref().expect("the half leaves").pages[0];
            let arriving = view.visible_page(0).unwrap();
            assert_eq!(leaving_page.placement, first);
            assert_eq!(arriving.placement.index, first.index);
            assert_ne!(arriving.placement.portion, first.portion);
            assert_ne!(leaving_page.model.entity_id(), arriving.model.entity_id());
            assert!(leaving_page.atlas.borrow().resident_images() > 0);
        });
    }

    #[test]
    fn a_book_change_releases_the_outgoing_frame_and_dropping_it_leaves_the_budget() {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Fade, SECONDS),
            3,
        );
        turn(&mut app, &mut window, "pagedown");
        let old = window.read(|view, _| view.outgoing.as_ref().unwrap().pages[0].atlas.clone());
        window.update(|view, window, cx| {
            view.release_book(window, cx);
        });
        window.read(|view, _| {
            assert!(view.outgoing.is_none() && view.fade.is_none());
            assert!(view.visible.is_empty());
        });
        assert_eq!(old.borrow().resident_images(), 0);
        assert_eq!(tracked(&mut app), 0, "the whole budget is back");

        // A window that closes drops the snapshot, and its holders with it.
        let mut window = open(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS),
            3,
        );
        turn(&mut app, &mut window, "pagedown");
        let both = tracked(&mut app);
        window.update(|view, _, _| drop(view.outgoing.take()));
        let (frame, _) = window.read(|view, _| resident(view));
        assert!(tracked(&mut app) < both);
        assert_eq!(tracked(&mut app), frame);
    }

    #[test]
    fn the_atlas_report_includes_the_leaving_frame() {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(ReadOrder::LeftToRight, PageMoveType::Scroll, SECONDS),
            3,
        );
        window.update(|view, _, _| view.take_atlas_report());
        turn(&mut app, &mut window, "pagedown");
        // The incoming frame starts off screen and paints nothing, so what
        // the three paints recorded is the leaving page's.
        let report = window.update(|view, _, _| view.take_atlas_report());
        assert!(report.frames.len() >= 3, "{} frames", report.frames.len());
        assert!(report.frames.iter().all(|frame| frame.draws > 0));
    }

    fn drawn() -> Drawn {
        Drawn {
            view: View {
                source_to_device: Affine::translate(10.0, 20.0),
                viewport: Rect::new(10.0, 20.0, 110.0, 220.0),
            },
            pixel_exact: true,
            canvas: Rect::new(0.0, 0.0, 200.0, 300.0),
        }
    }

    #[test]
    fn a_moved_view_stays_on_the_grid_and_inside_the_canvas() {
        let drawn = drawn();
        let view = moved(&drawn, 15.4);
        assert_eq!(view.source_to_device.e, 25.0);
        assert_eq!(view.source_to_device.f, 20.0);
        assert_eq!(view.viewport, Rect::new(25.0, 20.0, 125.0, 220.0));
        let view = moved(&drawn, 150.0);
        assert_eq!(view.viewport, Rect::new(160.0, 20.0, 200.0, 220.0));
        assert!(moved(&drawn, -150.0).viewport.is_empty());
        assert!(moved(&drawn, 400.0).viewport.is_empty());
        // What lay past the canvas edge comes into view as the page moves.
        let zoomed = Drawn {
            view: View {
                viewport: Rect::new(-100.0, 20.0, 300.0, 220.0),
                ..drawn.view
            },
            ..drawn
        };
        assert_eq!(
            moved(&zoomed, 50.0).viewport,
            Rect::new(0.0, 20.0, 200.0, 220.0)
        );
        assert_eq!(
            moved(&zoomed, -50.0).viewport,
            Rect::new(0.0, 20.0, 200.0, 220.0)
        );
        assert_eq!(
            moved(&zoomed, 150.0).viewport,
            Rect::new(50.0, 20.0, 200.0, 220.0)
        );
    }

    #[test]
    fn a_slide_moves_the_outgoing_frame_by_what_the_incoming_one_has_come() {
        let length = Duration::from_millis(400);
        let start = Duration::from_millis(100);
        for distance in [800.0, -800.0] {
            let mut slide = Glide::default();
            slide.glide(Point::new(-distance, 0.0), start, length);
            let outgoing = Outgoing::new(
                Vec::new(),
                Motion::Slide { slide, distance },
                Task::ready(()),
            );
            let at = |fraction: f64| start + length.mul_f64(fraction);
            let incoming = |now| -slide.residual(now).x;
            assert_eq!(outgoing.pose(start).dx, 0.0);
            for fraction in [0.1, 0.5, 0.9] {
                let now = at(fraction);
                let pose = outgoing.pose(now);
                // They stay `distance` apart, so they never overlap or leave a gap.
                assert!((incoming(now) - pose.dx - distance).abs() < 1e-9);
                assert!(pose.dx * distance < 0.0, "leaves away from the incoming");
                assert_eq!(pose.opacity, 1.0);
                assert!(outgoing.is_active(now));
            }
            let end = at(1.0);
            assert!(!outgoing.is_active(end));
            assert!((outgoing.pose(end).dx + distance).abs() < 1e-9);
        }
    }

    #[test]
    fn a_fade_takes_the_outgoing_frame_from_the_opacity_it_had_to_none() {
        let time = Duration::from_millis(200);
        let started = Duration::from_millis(50);
        let clock = Fade::begin(started, time);
        assert_eq!(clock.progress(Duration::ZERO), 0.0);
        assert_eq!(clock.progress(started + time / 2), 0.5);
        assert_eq!(clock.progress(started + time * 3), 1.0);
        assert!(clock.is_active(started + time / 2));
        assert!(!clock.is_active(started + time));
        assert_eq!(Fade::begin(started, Duration::ZERO).progress(started), 1.0);
        for from in [1.0_f32, 0.4] {
            let outgoing = Outgoing::new(Vec::new(), Motion::Fade { clock, from }, Task::ready(()));
            assert_eq!(
                outgoing.pose(started),
                Pose {
                    dx: 0.0,
                    opacity: from
                }
            );
            assert_eq!(outgoing.pose(started + time / 2).opacity, from * 0.5);
            assert_eq!(outgoing.pose(started + time).opacity, 0.0);
            assert!(!outgoing.is_active(started + time));
        }
    }
}

/// The Auto canvas (issue #94).
mod auto_canvas {
    use super::*;
    use crate::reader::{
        canvas::{Shown, auto_color, chrome_failure, contrast, over, sample},
        theme::{Choice, chrome_contrast::theme},
    };
    use lt_core::{pan_zoom::PageMoveType, view_transform::TransformPreferences};
    use lt_raster::{image::Bgra8Image, source::LevelSprites};
    use lt_theme::CanvasColors;

    const LIGHT: [u8; 4] = [0xF6, 0xF1, 0xE4, 255];
    const DARK: [u8; 4] = [0x14, 0x10, 0x0C, 255];
    const SATURATED: [u8; 4] = [0xD0, 0x10, 0x48, 255];
    const PAGES: [(&str, [u8; 4]); 3] =
        [("light", LIGHT), ("dark", DARK), ("saturated", SATURATED)];
    /// Long enough that no test runs past a move on the real clock.
    const SECONDS: f64 = 5.0;

    /// A page of straight RGBA pixels.
    fn painted(
        width: u32,
        height: u32,
        rgba: impl Fn(u32, u32) -> [u8; 4],
    ) -> Arc<dyn SpriteSource> {
        let image = Bgra8Image::from_fn(width, height, |x, y| {
            let [r, g, b, a] = rgba(x, y);
            [b, g, r, a]
        });
        Arc::new(LevelSprites::new(
            image,
            Pyramid::new(width, height, TileGrid::DEFAULT),
        ))
    }

    /// A page whose 8 px margin is `margin`, whose inside is mid grey, and
    /// whose top-left pixel is a cyan marker, so only the margin can give
    /// its colour.
    fn bordered(width: u32, height: u32, margin: [u8; 4]) -> Arc<dyn SpriteSource> {
        painted(width, height, move |x, y| {
            if (x, y) == (0, 0) {
                [0x00, 0xFF, 0xFF, 255]
            } else if x < 8 || y < 8 || x + 8 >= width || y + 8 >= height {
                margin
            } else {
                [0x80, 0x80, 0x80, 255]
            }
        })
    }

    fn bordered_page(index: usize, margin: [u8; 4]) -> LoadedPage {
        LoadedPage {
            animation: None,
            video: None,
            vector: None,
            pixel_aspect: 1.0,
            name: format!("page {index}"),
            sprites: bordered(40, 56, margin),
        }
    }

    /// The colour of a whole page on its own.
    fn page_colour(sprites: &dyn SpriteSource) -> Option<[u8; 4]> {
        let pyramid = sprites.pyramid();
        let crop = Rect::from_size(f64::from(pyramid.width()), f64::from(pyramid.height()));
        sample(&Shown::frame([Some((sprites, crop, PagePortion::Whole))]))
    }

    fn canvas(window: &TestAppWindow<ReaderView>) -> [u8; 4] {
        window.read(|view, _| view.appearance.canvas())
    }

    fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
    }

    fn advance(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>, fraction: f64) {
        window.update(|view, _, _| {
            view.transforms
                .advance(Duration::from_secs_f64(SECONDS * fraction));
        });
        settle(app, window);
    }

    /// Light, dark and saturated pages at three intensities, in every
    /// built-in theme: intensity moves from the theme's canvas to the page's
    /// colour, and the clamp stops it where chrome would lose contrast.
    fn check_the_colour_and_its_clamp() {
        for (name, choice) in [
            ("Dark", Choice::Dark),
            ("Light", Choice::Light),
            ("Safe", Choice::Safe),
        ] {
            let theme = theme(choice);
            let base = theme.background(BackgroundMode::Themed);
            assert_eq!(chrome_failure(&theme, base), None, "{name} canvas");
            assert_eq!(auto_color(&theme, None, 1.0), base, "{name} with no page");
            for (page_name, page) in PAGES {
                let mut reach = 1.0;
                for intensity in [0.0, 0.5, 1.0] {
                    let case = format!("{name} theme, {page_name} page at {intensity}");
                    let painted = auto_color(&theme, Some(page), intensity);
                    assert_eq!(chrome_failure(&theme, painted), None, "{case}");
                    let wanted = lt_theme::mix(base, page, intensity);
                    if chrome_failure(&theme, wanted).is_none() {
                        assert_eq!(painted, wanted, "{case}: a colour that reads is kept");
                    } else {
                        // Clamped as little as the chrome needs: a tenth
                        // further towards the page no longer reads.
                        assert_ne!(painted, wanted, "{case}");
                        let further = lt_theme::mix(painted, wanted, 0.1);
                        assert!(
                            further == painted || chrome_failure(&theme, further).is_some(),
                            "{case}: {painted:?} stops short of the edge"
                        );
                    }
                    if intensity == 0.0 {
                        assert_eq!(painted, base, "{case}");
                    } else {
                        assert_ne!(painted, base, "{case}: follows the page");
                    }
                    // A stronger intensity never moves back towards the theme.
                    let rgb = |color| over(color, 1.0, [0.0; 3]);
                    let moved = contrast(rgb(painted), rgb(base));
                    assert!(moved >= reach - 1e-4, "{case}: {moved} after {reach}");
                    reach = moved;
                }
            }
        }
        // The clamp is what keeps these readable: at full strength a light
        // page under dark chrome and a dark page under light chrome would
        // drop the loading icon or the list below WCAG.
        for (choice, page) in [
            (Choice::Dark, LIGHT),
            (Choice::Light, DARK),
            (Choice::Safe, LIGHT),
        ] {
            let theme = theme(choice);
            let wanted = lt_theme::mix(theme.background(BackgroundMode::Themed), page, 1.0);
            assert_eq!(wanted, page);
            assert!(chrome_failure(&theme, wanted).is_some(), "{choice:?}");
            assert_ne!(auto_color(&theme, Some(page), 1.0), page, "{choice:?}");
        }
        // And pages that already read keep their exact colour.
        assert_eq!(auto_color(&theme(Choice::Dark), Some(DARK), 1.0), DARK);
        assert_eq!(auto_color(&theme(Choice::Light), Some(LIGHT), 1.0), LIGHT);
    }

    /// In a reader: the margin of the page, at the configured intensity,
    /// changed once each page settles and never during a move.
    fn check_turns_and_moves(kind: PageMoveType) {
        let colors = [LIGHT, DARK, SATURATED, LIGHT];
        let mut app = TestApp::new();
        let options = ReaderOptions {
            background: BackgroundMode::Auto,
            canvas: CanvasColors {
                auto_intensity: 0.5,
                ..CanvasColors::default()
            },
            transforms: TransformPreferences {
                page_move_duration: SECONDS,
                page_move_type: kind,
                ..TransformPreferences::default()
            },
            ..ReaderOptions::default()
        };
        let mut window = app.open_window(move |window, cx| {
            ReaderView::with_options(
                "Auto".into(),
                options,
                move || {
                    Ok((colors.len().try_into().unwrap(), move |index| {
                        Ok(bordered_page(index, colors[index]))
                    }))
                },
                window,
                cx,
            )
        });
        settle(&mut app, &mut window);
        let theme = window.read(|view, _| view.appearance.theme.clone());
        let expected = |index: usize, intensity| auto_color(&theme, Some(colors[index]), intensity);
        // The first page shows its colour at once: there is no move.
        assert_eq!(canvas(&window), expected(0, 0.5));
        window.read(|view, _| assert_eq!(view.appearance.auto.shown(), Some(LIGHT)));

        // The intensity applies live, from the theme's canvas to the page.
        for intensity in [0.0, 1.0, 0.5] {
            window.update(|view, _, cx| {
                view.appearance.colors.auto_intensity = intensity;
                cx.notify();
            });
            window.draw();
            assert_eq!(canvas(&window), expected(0, intensity), "{intensity}");
        }
        assert_eq!(canvas(&window,), expected(0, 0.5));
        let mut seen = vec![canvas(&window)];
        let mut record = |window: &TestAppWindow<ReaderView>| {
            let now = canvas(window);
            if seen.last() != Some(&now) {
                seen.push(now);
            }
        };

        // A turn keeps the old canvas through the whole slide, and a second
        // turn during it replaces the colour waiting, so page 1's never shows.
        window.simulate_keystroke("pagedown");
        settle(&mut app, &mut window);
        record(&window);
        advance(&mut app, &mut window, 0.3);
        record(&window);
        window.read(|view, _| {
            assert_eq!(indices(view), [1]);
            assert!(view.outgoing.is_some() && view.page_moving());
        });
        assert_eq!(canvas(&window), expected(0, 0.5));
        window.simulate_keystroke("pagedown");
        settle(&mut app, &mut window);
        record(&window);
        advance(&mut app, &mut window, 0.6);
        record(&window);
        window.read(|view, _| assert_eq!(indices(view), [2]));
        assert_eq!(canvas(&window), expected(0, 0.5));
        // The move ends: the page has settled, and its colour shows.
        advance(&mut app, &mut window, 1.0);
        window.update(|view, window, cx| view.end_outgoing(window, cx));
        settle(&mut app, &mut window);
        record(&window);
        assert_eq!(canvas(&window), expected(2, 0.5));
        assert_eq!(seen, [expected(0, 0.5), expected(2, 0.5)]);

        // A change of canvas and back samples the page on screen again.
        window.update(|view, _, cx| {
            assert!(view.dispatch_background(set_background(Background::Black), cx));
            assert_eq!(view.appearance.canvas(), [0, 0, 0, 255]);
            // NeeView's SetBackgroundAuto selects it.
            assert!(view.dispatch_background(background("SetBackgroundAuto"), cx));
            assert_eq!(view.appearance.background, BackgroundMode::Auto);
        });
        window.draw();
        assert_eq!(canvas(&window), expected(2, 0.5));
    }

    /// A scheduled book whose detail decode has another margin colour than
    /// its preview.
    struct RefinedBook {
        requests: Arc<Mutex<Vec<(usize, Quality)>>>,
    }

    impl ScheduledBook for RefinedBook {
        fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
            Ok(None)
        }

        fn job(
            &self,
            index: usize,
            quality: Quality,
            _: Option<DetailHint>,
            _: DecodeUrgency,
            _: lt_sched::still::Limits,
        ) -> Result<DecodeJob, String> {
            use lt_sched::still::{Bytes, Device, Work};

            let requests = Arc::clone(&self.requests);
            let (size, corner) = match quality {
                Quality::Preview => ((24, 32), SATURATED),
                Quality::Detail => ((48, 64), LIGHT),
                Quality::Scaled(_) => return Err("the fixture has no SVG pages".into()),
            };
            Ok(DecodeJob {
                guard: None,
                key: DecodeKey {
                    source: lt_core::locator::RootLocator {
                        path: "refined book".into(),
                        stamp: lt_core::locator::FileStamp {
                            id: None,
                            links: None,
                            size: 1,
                            modified: None,
                            changed: None,
                        },
                    },
                    member: Some(lt_core::locator::DecodeMember::ZipSlot(index as u64)),
                    provider: "test@1".into(),
                    name: format!("page {index}").into(),
                    quality,
                },
                work: Work {
                    data: Arc::new(move |_, _| {
                        requests.lock().unwrap().push((index, quality));
                        Ok(DecodeOutput {
                            page: LoadedPage {
                                animation: None,
                                video: None,
                                vector: None,
                                pixel_aspect: 1.0,
                                name: format!("page {index}"),
                                sprites: bordered(size.0, size.1, corner),
                            },
                            bytes: 0,
                            display_size: (f64::from(size.0), f64::from(size.1)),
                            detail: (quality == Quality::Preview).then_some(DetailHint {
                                input: 1,
                                oriented_size: (48, 64),
                                frame_bytes: 4,
                                frame_limit: u64::MAX,
                                peak_output: 4,
                                scratch: 0,
                                narrowed: None,
                            }),
                        })
                    }),
                    device: Device::Local(0),
                    service: 0,
                    cpu: 1,
                    bytes: Bytes {
                        input: 1,
                        scratch: 1,
                        output: TileGrid::DEFAULT.sprite_bytes(),
                    },
                },
            })
        }
    }

    /// Detail that arrives after the preview never changes the colour: the
    /// page keeps the colour of the first pixels it had, as NeeView does.
    fn check_refinement() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let mut app = TestApp::new();
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Refined".into(),
                ReaderOptions {
                    background: BackgroundMode::Auto,
                    ..ReaderOptions::default()
                },
                lt_sched::still::Limits::default(),
                move || Ok((2.try_into().unwrap(), RefinedBook { requests })),
                window,
                cx,
            )
        });
        let theme = window.read(|view, _| view.appearance.theme.clone());
        let preview = auto_color(&theme, Some(SATURATED), 1.0);
        assert_ne!(preview, auto_color(&theme, Some(LIGHT), 1.0));
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            settle(&mut app, &mut window);
            let now = canvas(&window);
            if seen.last() != Some(&now) {
                seen.push(now);
            }
            let refined = window.read(|view, cx| {
                view.detailed
                    && page_colour(
                        view.visible_page(0)
                            .unwrap()
                            .model
                            .read(cx)
                            .source()
                            .as_ref(),
                    ) == Some(LIGHT)
            });
            if refined {
                break;
            }
            assert!(Instant::now() < deadline, "the detail never arrived");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(log.lock().unwrap().contains(&(0, Quality::Detail)));
        // Before the first pixels the theme's canvas shows; then the
        // preview's colour, which the detail does not replace.
        let base = theme.background(BackgroundMode::Themed);
        assert!(seen == [preview] || seen == [base, preview], "{seen:?}");
        assert_eq!(canvas(&window), preview);
    }

    /// A sort that keeps the page on screen at another ordinal keeps its
    /// colour: the page is the same, so it is not sampled again.
    fn check_a_sort_keeps_the_page() {
        let mut app = TestApp::new();
        let mut window = open_sortable_reader(&mut app, BookSetting::default(), Arc::default());
        window.simulate_keystroke("pagedown");
        window.update(|view, _, cx| {
            assert!(view.dispatch_background(set_background(Background::Auto), cx));
        });
        settle(&mut app, &mut window);
        let (samples, shown) = window.read(|view, _| {
            assert!(view.detailed);
            assert_eq!(indices(view), [1]);
            (view.appearance.auto.samples, view.appearance.auto.shown())
        });
        assert!(shown.is_some());
        window.update(|view, window, cx| {
            assert!(view.dispatch_sort(sort_invocation(CommandId::SortPagesByName), window, cx));
        });
        settle(&mut app, &mut window);
        window.read(|view, _| {
            assert_eq!(view.sort_mode, Some(PageSortMode::FileName));
            assert_eq!(indices(view), [0], "the same page, at a new ordinal");
            assert_eq!(view.appearance.auto.samples, samples);
            assert_eq!(view.appearance.auto.shown(), shown);
        });
        // A different page is sampled.
        window.simulate_keystroke("pagedown");
        settle(&mut app, &mut window);
        window.read(|view, _| assert_eq!(view.appearance.auto.samples, samples + 1));
    }

    /// Opens an Auto reader at full intensity over `pages`, settled.
    fn open_auto(
        app: &mut TestApp,
        book: BookSetting,
        pages: Vec<Arc<dyn SpriteSource>>,
    ) -> TestAppWindow<ReaderView> {
        let mut window = app.open_window(move |window, cx| {
            ReaderView::with_options(
                "Auto".into(),
                ReaderOptions {
                    background: BackgroundMode::Auto,
                    book,
                    ..ReaderOptions::default()
                },
                move || {
                    Ok((pages.len().try_into().unwrap(), move |index: usize| {
                        Ok(LoadedPage {
                            animation: None,
                            video: None,
                            vector: None,
                            pixel_aspect: 1.0,
                            name: format!("page {index}"),
                            sprites: Arc::clone(&pages[index]),
                        })
                    }))
                },
                window,
                cx,
            )
        });
        settle(app, &mut window);
        window
    }

    fn shown(window: &TestAppWindow<ReaderView>) -> Option<[u8; 4]> {
        window.read(|view, _| view.appearance.auto.shown())
    }

    /// A tall page whose left and right margins are `left` and `right`, and
    /// whose top and bottom margins, shorter than the sides, are `rows`.
    fn margins(left: [u8; 4], right: [u8; 4], rows: [u8; 4]) -> Arc<dyn SpriteSource> {
        painted(24, 120, move |x, y| {
            if !(6..114).contains(&y) {
                rows
            } else if x < 6 {
                left
            } else if x >= 18 {
                right
            } else {
                [0x80, 0x80, 0x80, 255]
            }
        })
    }

    /// A facing pair takes the colour of its outer sides, in either reading
    /// order, and never of the sides against the spine. Page 0 is red on
    /// the left and dark on the right; page 1 the other way round.
    fn check_spreads() {
        for (order, rows, outer, pages) in [
            (ReadOrder::LeftToRight, DARK, SATURATED, [0, 1]),
            (ReadOrder::RightToLeft, SATURATED, DARK, [1, 0]),
        ] {
            // The rows are the colour of the inner sides, so reading the
            // spine would give that colour.
            let mut app = TestApp::new();
            let window = open_auto(
                &mut app,
                BookSetting {
                    page_mode: PageMode::WidePage,
                    read_order: order,
                    ..BookSetting::default()
                },
                vec![
                    margins(SATURATED, DARK, rows),
                    margins(DARK, SATURATED, rows),
                ],
            );
            window.read(|view, _| assert_eq!(indices(view), pages, "{order:?}"));
            assert_eq!(shown(&window), Some(outer), "{order:?}");
        }
    }

    /// A divided wide page takes each half's own outer margin, not the
    /// middle at the cut.
    fn check_divided_halves() {
        let wide = painted(120, 100, |x, y| {
            if !(8..92).contains(&y) {
                if (30..90).contains(&x) {
                    SATURATED
                } else {
                    DARK
                }
            } else if x < 8 {
                LIGHT
            } else if x >= 112 {
                DARK
            } else if (52..68).contains(&x) {
                SATURATED
            } else {
                [0x80, 0x80, 0x80, 255]
            }
        });
        let mut app = TestApp::new();
        let mut window = open_auto(
            &mut app,
            BookSetting {
                divide_page: true,
                read_order: ReadOrder::LeftToRight,
                ..BookSetting::default()
            },
            vec![wide],
        );
        let portion = |window: &TestAppWindow<ReaderView>| {
            window.read(|view, _| view.visible_page(0).unwrap().placement.portion)
        };
        assert_eq!(portion(&window), PagePortion::Left);
        assert_eq!(shown(&window), Some(LIGHT));
        window.simulate_keystroke("pagedown");
        window.update(|view, window, cx| view.end_outgoing(window, cx));
        settle(&mut app, &mut window);
        assert_eq!(portion(&window), PagePortion::Right);
        assert_eq!(shown(&window), Some(DARK));
    }

    #[test]
    fn auto_canvas_follows_the_page_at_the_configured_intensity() {
        check_the_colour_and_its_clamp();
        check_turns_and_moves(PageMoveType::Scroll);
        check_turns_and_moves(PageMoveType::Fade);
        check_refinement();
        check_a_sort_keeps_the_page();
        check_spreads();
        check_divided_halves();
    }
}

#[test]
fn the_quarter_turn_keys_turn_by_ninety_degrees_in_either_spelling() {
    let mut app = TestApp::new();
    let mut window = open_sortable_reader(&mut app, BookSetting::default(), Arc::default());
    window.draw();
    let angle =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.transforms.manual.angle());
    // The window system names a shifted bracket by the brace or by the
    // bracket with Shift held.
    window.simulate_keystroke("{");
    assert_eq!(angle(&window), -90.0);
    window.simulate_keystroke("shift-[");
    assert_eq!(angle(&window), -180.0);
    window.simulate_keystroke("}");
    window.simulate_keystroke("shift-]");
    assert_eq!(angle(&window), 0.0);
    // A bracket alone is Rotate left and right, run by the keymap, so the
    // quarter turn leaves it alone.
    window.update(|view, window, cx| {
        assert!(!view.transform_key("[", false, window, cx));
        assert!(!view.transform_key("]", false, window, cx));
    });
    window.update(|view, window, cx| {
        view.transforms.preferences.rotate_stretch_enabled = true;
        assert!(view.transform_key("{", false, window, cx));
        assert!(view.sizing.refit_requested);
        view.transforms.centres = None;
        assert!(!view.transform_key("{", false, window, cx));
    });
}
