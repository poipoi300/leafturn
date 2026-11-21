use super::*;

use gpui_kit::{KeyDownEvent, KeyUpEvent, Keystroke, TestApp, TestAppWindow};
use lt_command::{CommandId, resolve_neeview};
use lt_core::{
    book_setting::ReadOrder,
    pyramid::{Pyramid, TileGrid},
    spread::PagePortion,
};
use lt_raster::source::{Pattern, TestCard};
use lt_theme::BackgroundMode;
use std::{
    fs,
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

pub(super) fn page(index: usize) -> LoadedPage {
    picture(index, 400, 560)
}

fn picture(index: usize, width: u32, height: u32) -> LoadedPage {
    LoadedPage {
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
    window.simulate_keystrokes("pageup right pagedown escape");
    window.read(|view, _| assert_eq!(indices(view), [1]));
    window.simulate_keystroke("left");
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
    window.update(|view, _, _| {
        assert!(!view.dispatch_jump(sort_invocation(CommandId::TogglePageSort)));
        assert!(!view.dispatch_jump(jump(0)));
        assert!(view.dispatch_jump(jump(4)));
    });
    window.update(|view, _, _| {
        assert_eq!(indices(view), [3]);
        assert!(view.dispatch_jump(jump(2)));
    });
    window.update(|view, _, _| {
        assert_eq!(indices(view), [1]);
        assert!(view.dispatch_jump(jump(5)));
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
            assert_eq!(settings.atlas_bytes, solo.atlas_bytes / 2);
            assert_eq!(
                settings.upload_bytes_per_frame,
                solo.upload_bytes_per_frame / 2
            );
            assert_eq!(settings.max_in_flight, solo.max_in_flight / 2);
        }
    });
    window.simulate_keystroke("right");
    let retained = window.read(|view, _| {
        assert_eq!(indices(view), [3, 2]);
        view.visible_page(1).unwrap().model.clone()
    });
    window.simulate_keystroke("shift-left");
    window.read(|view, _| {
        assert_eq!(indices(view), [2, 1]);
        assert_eq!(view.visible_page(0).unwrap().model, retained);
    });
    window.simulate_keystroke("shift-right");
    window.read(|view, _| assert_eq!(indices(view), [3, 2]));
    window.simulate_keystroke("s");
    window.read(|view, _| assert_eq!(indices(view), [2]));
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
    window.simulate_keystrokes("s right");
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
            [23, 25, 28, 255]
        );
    });
    window.simulate_keystroke("tab");
    window.update(|view, window, cx| {
        assert!(view.appearance.light_focus().is_focused(window));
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
            [233, 225, 209, 255]
        );
    });
    window.simulate_keystrokes("tab tab tab");
    activate_focused(&mut window);
    window.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::Black));
    window.simulate_keystroke("tab");
    activate_focused(&mut window);
    window.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::White));
    window.simulate_keystrokes("shift-tab shift-tab");
    activate_focused(&mut window);
    window.read(|view, _| assert_eq!(view.appearance.background, BackgroundMode::Themed));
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
    window.simulate_keystrokes("t t t");
    await_theme(&mut window, |view| {
        view.appearance.choice == Choice::File && canvas(view) == [17, 28, 37, 255]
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
            ("right", false),
            ("right", true),
            ("left", false),
            ("ctrl-s", false),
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
    window.simulate_keystroke("right");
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
    window.simulate_keystroke("right");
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
    failed.simulate_keystroke("right");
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
    window.simulate_keystroke("left");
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
    window.simulate_keystroke("right");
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
        loader.command(spread, anchor, Command::Sort(SortCommand::Toggle)),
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
    window.simulate_keystrokes("1 left right");
    window.read(|view, cx| check(view, cx, PageSortMode::Entry, 1, 410));
    window.simulate_keystroke("2");
    window.read(|view, cx| check(view, cx, PageSortMode::FileName, 0, 410));
    window.simulate_keystroke("o");
    window.read(|view, cx| check(view, cx, PageSortMode::Entry, 1, 410));
    window.simulate_keystrokes("o right");
    window.read(|view, cx| check(view, cx, PageSortMode::FileName, 1, 420));

    window.update(|view, window, cx| view.sort_focus.focus(window, cx));
    activate_focused(&mut window);
    window.read(|view, cx| check(view, cx, PageSortMode::Entry, 2, 420));

    window.read(|view, _| {
        let unrelated = CommandId::ActualSize.spec().invocation(None).unwrap();
        assert!(!view.dispatch_sort(unrelated));
    });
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
    window.simulate_keystroke("right");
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
        assert_eq!(view.sizing.base_scale, 1.0);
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
        view.sizing.view_scale = 2.0;
    });
    window.simulate_keystroke("r");
    window.read(|view, _| {
        assert_eq!(view.sizing.selection.mode(), ActualSize);
        assert_eq!(view.sizing.view_scale, 1.0);
    });
}

#[test]
fn tracking_reapplies_stretch_without_changing_book_scale() {
    let mut sizing = ReaderSizing::new(&ReaderOptions {
        book: BookSetting {
            base_scale: 2.0,
            ..BookSetting::default()
        },
        stretch: ReaderStretch {
            tracking: true,
            ..ReaderStretch::default()
        },
        ..ReaderOptions::default()
    });
    sizing.view_scale = 3.0;
    let frame = sizing
        .preferences
        .policy
        .measure(
            Rect::from_size(100.0, 200.0),
            None,
            Rect::from_size(150.0, 300.0),
            0.0,
            0.0,
        )
        .unwrap();
    let zoom = sizing.view_scale(frame);
    assert_eq!(frame.place(sizing.base_scale, zoom).0.scale, 3.0);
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
        window.simulate_keystroke("right");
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
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Fullscreen(bounds)),
                    ..WindowOptions::default()
                },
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
    const BG: [u8; 4] = [23, 25, 28, 255];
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
                ReaderView::new(
                    "Pixel grid".into(),
                    move || {
                        Ok((NonZeroUsize::MIN, move |_| {
                            Ok(LoadedPage {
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
                )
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
