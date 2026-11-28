use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    EntityInputHandler as _, KeyBinding, Keystroke, MouseDownEvent, Pixels, Point as GpuiPoint,
    TestApp, TestAppWindow, point, px,
};
use lt_input::{Assignment, Overrides, Slot};
use lt_settings::native::NativeSettings;

use super::*;
use crate::reader::{
    ReaderOptions, TOOLBAR_HEIGHT,
    tests::{indices, page},
    theme::chrome_contrast::{BUILT_INS, contrast, over, theme},
};

const PAGES: usize = 5;

gpui_kit::actions!(
    lt_ui_inspector_tests,
    [
        /// Stands in for lt-app's global Ctrl+Shift+O.
        Probe
    ]
);

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

fn open(app: &mut TestApp) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Inspector".into(),
            ReaderOptions::default(),
            || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    // Focus events reach a field only in the window the user is typing in.
    window.update(|_, window, _| window.activate_window());
    settle(app, &mut window);
    window
}

/// An active reader with the inspector open through its own shortcut.
fn inspecting() -> (TestApp, TestAppWindow<ReaderView>) {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_keystrokes("ctrl-k i");
    window.draw();
    assert!(is_open(&window));
    (app, window)
}

fn is_open(window: &TestAppWindow<ReaderView>) -> bool {
    window.read(|view, _| view.inspector_open())
}

fn report(window: &TestAppWindow<ReaderView>) -> InspectorReport {
    window
        .read(|view, _| view.inspector_report())
        .expect("something was inspected")
}

fn pad_focused(window: &mut TestAppWindow<ReaderView>) -> bool {
    window.update(|view, window, _| view.binding_inspector.pad().is_focused(window))
}

fn field_focused(window: &mut TestAppWindow<ReaderView>) -> bool {
    window.update(|view, window, cx| {
        view.binding_inspector
            .field()
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    })
}

fn page_focused(window: &mut TestAppWindow<ReaderView>) -> bool {
    window.update(|view, window, _| view.focus.is_focused(window))
}

fn field(window: &mut TestAppWindow<ReaderView>) -> String {
    window.read(|view, cx| view.binding_inspector.field().read(cx).value().to_string())
}

fn message(window: &TestAppWindow<ReaderView>) -> Option<String> {
    window.read(|view, _| view.inspector_message().map(str::to_owned))
}

/// Everything a viewer command could change.
fn viewer(window: &TestAppWindow<ReaderView>) -> String {
    window.read(|view, _| {
        format!(
            "{:?}",
            (
                indices(view),
                view.sizing.selection.mode(),
                view.page_list.open,
                view.transforms.manual.angle(),
                view.transforms.book.page_mode,
            )
        )
    })
}

/// Types `text` into the descriptor field and submits it.
fn type_input(window: &mut TestAppWindow<ReaderView>, text: &str) {
    if !field_focused(window) {
        window.simulate_keystroke("tab");
    }
    assert!(field_focused(window));
    window.simulate_keystroke(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    window.simulate_input(text);
    window.simulate_keystroke("enter");
    window.draw();
}

/// A point on the pad, found by trying points down the panel's middle: a
/// press on the pad inspects, a press elsewhere in the panel does nothing.
fn pad_point(window: &mut TestAppWindow<ReaderView>) -> GpuiPoint<Pixels> {
    let size = window.update(|_, window, _| window.viewport_size());
    let x = size.width / 2.0;
    for step in 0..40 {
        let at = point(x, px(TOOLBAR_HEIGHT + 16.0 + 8.0 * step as f32));
        window.simulate_mouse_down(at, MouseButton::Left);
        window.simulate_mouse_up(at, MouseButton::Left);
        if window.read(|view, _| view.inspector_report().is_some()) {
            return at;
        }
    }
    panic!("the pad is not under the middle of the panel");
}

#[test]
fn keys_on_the_pad_are_explained_with_where_they_came_from_and_never_run() {
    let (_app, mut window) = inspecting();
    assert!(pad_focused(&mut window));
    assert_eq!(window.read(|view, _| view.inspector_report()), None);
    assert_eq!(
        window.read(|view, _| view.inspector_context()),
        Some(lt_input::Context::Viewer)
    );
    let before = viewer(&window);

    // A binding of Leafturn's own.
    window.simulate_keystroke("f");
    let fit = report(&window);
    assert_eq!(fit.input, "f");
    assert_eq!(fit.command, Some(CommandId::FitToWindow));
    assert_eq!(fit.origin.as_deref(), Some("Leafturn's default"));
    assert_eq!(fit.scope, Some("Reader keymap"));
    assert_eq!(fit.scopes, ["Reader keymap: decides"]);
    assert_eq!(fit.verdict, "Runs Fit to window (view.stretch.fit)");
    assert!(fit.shadowed.is_empty() && fit.continuations.is_empty());
    assert_eq!(viewer(&window), before, "inspecting runs nothing");

    // NeeView's preset, named, and an unbound chord.
    window.simulate_keystroke("ctrl-right");
    let first = report(&window);
    assert_eq!(first.command, Some(CommandId::FirstPage));
    assert!(
        first
            .origin
            .as_deref()
            .unwrap()
            .starts_with("NeeView's preset (Type A, right to left)"),
        "{first:?}"
    );
    window.simulate_keystroke("ctrl-alt-shift-j");
    let unbound = report(&window);
    assert_eq!((unbound.command, unbound.origin), (None, None));
    assert_eq!(unbound.verdict, "Nothing is bound to it");
    assert_eq!(unbound.scope, None);
    assert_eq!(viewer(&window), before);

    // Tab is for the pad, so it moves to the field and is not explained.
    let last = report(&window).input;
    window.simulate_keystroke("tab");
    assert!(field_focused(&mut window));
    assert_eq!(report(&window).input, last);
    window.simulate_keystroke("tab");
    assert!(pad_focused(&mut window), "Tab in the field comes back");
    // A modifier on its own is no chord, and a key that is still down does
    // not press again.
    window.simulate_keystroke("shift");
    assert_eq!(report(&window).input, last);
    window.simulate_keystroke("f");
    window.simulate_keystroke("f");
    assert!(window.read(|view, _| {
        view.binding_inspector
            .session
            .as_ref()
            .unwrap()
            .held
            .is_some()
    }));
    window.update(|view, window, cx| {
        view.pad_key_up(
            &KeyUpEvent {
                keystroke: Keystroke::parse("f").unwrap(),
            },
            window,
            cx,
        );
        view.pad_key_up(
            &KeyUpEvent {
                keystroke: Keystroke::parse("g").unwrap(),
            },
            window,
            cx,
        );
    });
    assert!(window.read(|view, _| {
        view.binding_inspector
            .session
            .as_ref()
            .unwrap()
            .held
            .is_none()
    }));
    // Blur forgets what is held.
    window.simulate_keystroke("f");
    window.simulate_keystroke("tab");
    assert!(window.read(|view, _| {
        view.binding_inspector
            .session
            .as_ref()
            .unwrap()
            .held
            .is_none()
    }));
}

#[test]
fn a_global_shortcut_is_captured_not_run_and_runs_again_once_closed() {
    let (mut app, mut window) = inspecting();
    let runs = Rc::new(Cell::new(0));
    app.update(|cx| {
        let counted = runs.clone();
        cx.on_action(move |_: &Probe, _| counted.set(counted.get() + 1));
        cx.bind_keys([KeyBinding::new("ctrl-shift-o", Probe, None)]);
    });
    window.simulate_keystroke("ctrl-shift-o");
    assert_eq!(runs.get(), 0, "the pad took the chord");
    assert_eq!(report(&window).input, "Ctrl+Shift+o");
    window.simulate_keystroke("escape");
    assert!(!is_open(&window));
    window.simulate_keystroke("ctrl-shift-o");
    assert_eq!(runs.get(), 1, "closed, it runs");
}

#[test]
fn key_sequences_are_pressed_chord_by_chord_on_the_pad() {
    let (_app, mut window) = inspecting();
    window.simulate_keystroke("ctrl-k");
    let waiting = report(&window);
    assert_eq!(waiting.input, "Ctrl+k");
    assert_eq!(waiting.verdict, "Waits for the next key of a key sequence");
    assert_eq!(
        waiting.continuations,
        [
            "i — Binding inspector",
            "o — Quick open",
            "p — Command palette",
            "s — Open settings"
        ]
    );
    // The overlay of the page stays out of it: nothing waits in the router.
    assert!(window.read(|view, _| view.input().pending().is_none()));
    window.simulate_keystroke("o");
    let done = report(&window);
    assert_eq!(done.input, "Ctrl+k o");
    assert_eq!(done.command, Some(CommandId::QuickOpen));
    assert_eq!(done.origin.as_deref(), Some("Leafturn's default"));
    assert!(!window.read(|view, _| view.quick_open_open()), "not run");
    // A chord that continues nothing ends the sequence.
    window.simulate_keystroke("ctrl-k");
    window.simulate_keystroke("x");
    assert_eq!(
        report(&window).verdict,
        "Continues no key sequence, so the sequence ends and the key does nothing"
    );
    // The next chord starts afresh.
    window.simulate_keystroke("ctrl-k");
    assert_eq!(report(&window).input, "Ctrl+k");
}

#[test]
fn clicks_double_clicks_wheel_turns_and_gestures_are_explained_not_run() {
    let (_app, mut window) = inspecting();
    let before = viewer(&window);
    let at = pad_point(&mut window);
    let click = report(&window);
    assert_eq!(click.input, "LeftClick");
    assert_eq!(click.command, Some(CommandId::NextPage));
    assert!(click.origin.unwrap().starts_with("NeeView's preset"));

    // A double click is the press that makes it.
    window.simulate_event(MouseDownEvent {
        position: at,
        button: MouseButton::Left,
        modifiers: Default::default(),
        click_count: 2,
        first_mouse: false,
    });
    assert_eq!(report(&window).input, "LeftDoubleClick");
    window.simulate_mouse_up(at, MouseButton::Left);

    // The wheel, with a button held.
    window.simulate_scroll(at, point(px(0.0), px(120.0)));
    assert_eq!(report(&window).input, "WheelUp");
    window.simulate_scroll(at, point(px(0.0), px(-120.0)));
    assert_eq!(report(&window).input, "WheelDown");
    window.simulate_scroll(at, point(px(120.0), px(0.0)));
    assert_eq!(report(&window).input, "WheelLeft");
    window.simulate_scroll(at, point(px(-120.0), px(0.0)));
    assert_eq!(report(&window).input, "WheelRight");
    window.simulate_scroll(at, point(px(0.0), px(0.0)));
    assert_eq!(report(&window).input, "WheelRight", "no turn, no change");
    window.simulate_mouse_down(at, MouseButton::Middle);
    window.simulate_scroll(at, point(px(0.0), px(120.0)));
    assert_eq!(report(&window).input, "MiddleButton+WheelUp");
    window.simulate_mouse_up(at, MouseButton::Middle);

    // A gesture drawn with the right button, with a click inside it.
    window.simulate_mouse_down(at, MouseButton::Right);
    window.simulate_mouse_move(point(at.x + px(40.0), at.y));
    window.simulate_mouse_move(point(at.x + px(40.0), at.y + px(40.0)));
    window.simulate_mouse_down(at, MouseButton::Left);
    window.simulate_mouse_up(at, MouseButton::Left);
    window.simulate_mouse_up(at, MouseButton::Right);
    assert_eq!(report(&window).input, "Gesture:RDC");
    // A right click that drew nothing is a click.
    window.simulate_mouse_down(at, MouseButton::Right);
    window.simulate_mouse_up(at, MouseButton::Right);
    assert_eq!(report(&window).input, "RightClick");
    // A gesture that ends away from the pad still ends.
    window.simulate_mouse_down(at, MouseButton::Right);
    window.simulate_mouse_move(point(at.x, at.y - px(40.0)));
    window.simulate_mouse_up(point(px(2.0), px(2.0)), MouseButton::Right);
    assert_eq!(report(&window).input, "Gesture:U");
    // Other buttons and an unknown one.
    window.simulate_mouse_down(at, MouseButton::Navigate(NavigationDirection::Back));
    window.simulate_mouse_up(at, MouseButton::Navigate(NavigationDirection::Back));
    assert_eq!(report(&window).input, "XButton1Click");
    assert_eq!(viewer(&window), before, "nothing ran");
    assert!(is_open(&window));
}

#[test]
fn typed_descriptors_name_keys_sequences_gestures_and_tap_zones() {
    let (_app, mut window) = inspecting();
    let before = viewer(&window);
    type_input(&mut window, "Ctrl+K I");
    let sequence = report(&window);
    assert_eq!(sequence.input, "Ctrl+k i");
    assert_eq!(sequence.command, Some(CommandId::BindingInspector));
    assert_eq!(sequence.origin.as_deref(), Some("Leafturn's default"));
    type_input(&mut window, "Ctrl+K");
    assert_eq!(report(&window).continuations.len(), 4);
    type_input(&mut window, "Gesture:UD");
    let gesture = report(&window);
    assert_eq!(gesture.input, "Gesture:UD");
    assert_eq!(gesture.command, Some(CommandId::ReloadBook));
    assert!(gesture.origin.unwrap().starts_with("NeeView's preset"));
    type_input(&mut window, "touchl1");
    let tap = report(&window);
    assert_eq!(
        (tap.input.as_str(), tap.command),
        ("TouchL1", Some(CommandId::NextPage))
    );
    type_input(&mut window, "RightButton+WheelUp");
    assert_eq!(report(&window).input, "RightButton+WheelUp");

    // What names nothing says why, and keeps the last answer.
    // Escape after the prefix is a sequence that cancels.
    type_input(&mut window, "Ctrl+K Escape");
    assert_eq!(message(&window), None);
    assert!(
        report(&window)
            .verdict
            .starts_with("Continues no key sequence")
    );
    type_input(&mut window, "RightButton+WheelUp");
    type_input(&mut window, "Ctrl+K Bogus");
    assert!(
        message(&window)
            .unwrap()
            .starts_with("“Ctrl+K Bogus” is not an input")
    );
    assert_eq!(report(&window).input, "RightButton+WheelUp");
    type_input(&mut window, "Gesture:UX");
    assert!(message(&window).unwrap().contains("is not a stroke"));
    type_input(&mut window, "Hyper+Q");
    assert!(message(&window).is_some());
    type_input(&mut window, "f");
    assert_eq!(message(&window), None);
    assert_eq!(viewer(&window), before);
    assert!(window.update(|view, window, cx| view.typing(window, cx)));

    // The zone buttons inspect a zone.
    for zone in TapZone::ALL {
        window.update(|view, _, cx| view.inspect_tap(zone, cx));
        assert_eq!(report(&window).input, zone.name());
    }
    // Enter with the field empty names nothing.
    window.simulate_keystroke(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    window.simulate_keystroke("backspace");
    window.simulate_keystroke("enter");
    assert!(message(&window).is_some());
}

#[test]
fn the_context_switch_explains_the_same_input_where_a_field_or_an_engine_has_the_keys() {
    let (_app, mut window) = inspecting();
    window.simulate_keystroke("f");
    assert_eq!(report(&window).command, Some(CommandId::FitToWindow));

    window.update(|view, _, cx| view.set_inspector_context(lt_input::Context::TextInput, cx));
    let in_field = report(&window);
    assert_eq!(in_field.command, None);
    assert_eq!(in_field.verdict, "Nothing runs: the Text field takes it");
    assert_eq!(
        in_field.scopes,
        [
            "Text field: decides",
            "Reader keymap: would answer, but is shadowed"
        ]
    );
    assert_eq!(in_field.shadowed.len(), 1);
    assert!(
        in_field.shadowed[0].contains("Text field takes it first"),
        "{:?}",
        in_field.shadowed
    );

    window.update(|view, _, cx| view.set_inspector_context(lt_input::Context::Composing, cx));
    assert_eq!(
        report(&window).verdict,
        "Nothing runs: the Input method takes it"
    );
    assert_eq!(report(&window).scope, Some("Input method"));
    // New inputs are explained in that context.
    window.simulate_keystroke("space");
    assert_eq!(report(&window).scope, Some("Input method"));

    // Up and Down in the field walk the contexts and wrap.
    window.simulate_keystroke("tab");
    let mut seen = Vec::new();
    for key in ["down", "down", "up", "up", "up"] {
        window.simulate_keystroke(key);
        seen.push(window.read(|view, _| view.inspector_context().unwrap()));
    }
    use lt_input::Context::{Composing, TextInput, Viewer};
    assert_eq!(seen, [Viewer, TextInput, Viewer, Composing, TextInput]);
}

#[test]
fn a_users_binding_wins_and_the_default_it_beat_is_listed() {
    let (_app, mut window) = inspecting();
    let mut overrides = Overrides::new(lt_command::Preset::default());
    overrides.set(
        Slot {
            command: CommandId::RotateRight,
            variant: 0,
        },
        vec![Assignment {
            trigger: "f".parse().unwrap(),
            argument: None,
        }],
    );
    window.update(|view, window, cx| {
        view.use_shortcuts(&overrides, window, cx);
        view.restate_inspector(cx);
    });
    window.simulate_keystroke("f");
    let rotated = report(&window);
    assert_eq!(rotated.command, Some(CommandId::RotateRight));
    assert_eq!(
        rotated.origin.as_deref(),
        Some("your change, not saved to a file")
    );
    assert_eq!(rotated.shadowed.len(), 1);
    assert!(
        rotated.shadowed[0]
            .starts_with("f → Fit to window, by Leafturn's default: loses to Rotate right"),
        "{:?}",
        rotated.shadowed
    );
    assert!(rotated.spoken().contains("Made by your change"));
    // Changing the keymap while open explains the input again.
    window.update(|view, window, cx| {
        view.use_shortcuts(&Overrides::new(lt_command::Preset::default()), window, cx);
        view.restate_inspector(cx);
    });
    assert_eq!(report(&window).command, Some(CommandId::FitToWindow));
}

#[test]
fn a_change_saved_to_keymap_toml_names_the_file_and_its_line() {
    use lt_input::{ShortcutEditor, editor::first_slot};
    let directory = tempfile::tempdir().unwrap();
    let keymap = directory.path().join("keymap.toml");
    let mut app = TestApp::new();
    let model = app.update(|cx| SettingsModel::install(NativeSettings::default(), None, cx));
    let mut window = open(&mut app);
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&Overrides::new(lt_command::Preset::default()));
            model.use_keymap(editor.unwrap(), Some(keymap.clone()), cx);
        });
    });
    window.simulate_keystrokes("ctrl-k i");
    type_input(&mut window, "Shift+Q");
    assert_eq!(report(&window).command, None);

    // The change made while the inspector is open explains the input again.
    let rotate = first_slot(CommandId::RotateRight);
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit_shortcuts(
                    |editor| {
                        editor.bind(
                            rotate,
                            "Shift+Q".parse().unwrap(),
                            lt_input::Resolution::Refuse,
                        )
                    },
                    cx,
                )
                .unwrap();
        });
    });
    settle(&mut app, &mut window);
    let rebound = report(&window);
    assert_eq!(rebound.command, Some(CommandId::RotateRight));
    let origin = rebound.origin.unwrap();
    let prefix = format!("your change in {}, line ", keymap.display());
    assert!(origin.starts_with(&prefix), "{origin}");
    let line: usize = origin[prefix.len()..].parse().unwrap();
    let text = std::fs::read_to_string(&keymap).unwrap();
    assert!(
        text.lines()
            .nth(line - 1)
            .unwrap()
            .contains("view.rotate.right"),
        "line {line} of\n{text}"
    );

    // The file as it is on disk is read once the inspector opens, and
    // answers with the same line.
    window.simulate_keystroke("escape");
    window.simulate_keystrokes("ctrl-k i");
    settle(&mut app, &mut window);
    type_input(&mut window, "Shift+Q");
    assert_eq!(report(&window).origin.unwrap(), format!("{prefix}{line}"));

    // A file that no longer holds the changes is not trusted for lines.
    std::fs::write(&keymap, "# edited by hand\n").unwrap();
    window.simulate_keystroke("escape");
    window.simulate_keystrokes("ctrl-k i");
    settle(&mut app, &mut window);
    type_input(&mut window, "Shift+Q");
    assert_eq!(report(&window).origin.unwrap(), format!("{prefix}{line}"));

    // User-overridden gestures and tap zones report their own `[Gestures]` and
    // `[TapZones]` lines in `keymap.toml`, distinct from `[Shortcuts]` lines,
    // and list any preset binding they took the gesture or tap zone from.
    std::fs::remove_file(&keymap).unwrap();
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let mut overrides = Overrides::new(lt_command::Preset::default());
            overrides.set_gestures(rotate, vec!["UD".parse().unwrap()]);
            let editor = ShortcutEditor::new(&overrides).unwrap();
            model.use_keymap(editor, Some(keymap.clone()), cx);
            model
                .edit_shortcuts(
                    |editor| {
                        editor.bind(
                            rotate,
                            "Shift+Q".parse().unwrap(),
                            lt_input::Resolution::Refuse,
                        )?;
                        editor.bind_tap(rotate, TapZone::Center, lt_input::Resolution::Refuse)
                    },
                    cx,
                )
                .unwrap();
        });
    });
    settle(&mut app, &mut window);
    let saved_text = std::fs::read_to_string(&keymap).unwrap();

    type_input(&mut window, "Shift+Q");
    let shortcut_line: usize = report(&window).origin.unwrap()[prefix.len()..]
        .parse()
        .unwrap();

    type_input(&mut window, "Gesture:UD");
    let gesture_report = report(&window);
    assert_eq!(gesture_report.command, Some(CommandId::RotateRight));
    let gesture_line: usize = gesture_report.origin.unwrap()[prefix.len()..]
        .parse()
        .unwrap();
    assert_ne!(gesture_line, shortcut_line);
    assert!(
        saved_text
            .lines()
            .nth(gesture_line - 1)
            .unwrap()
            .contains("view.rotate.right"),
        "gesture line {gesture_line} of\n{saved_text}"
    );
    assert_eq!(gesture_report.shadowed.len(), 1);
    assert!(gesture_report.shadowed[0].contains("Reload book"));

    type_input(&mut window, "TouchCenter");
    let tap_report = report(&window);
    assert_eq!(tap_report.command, Some(CommandId::RotateRight));
    let tap_line: usize = tap_report.origin.unwrap()[prefix.len()..].parse().unwrap();
    assert_ne!(tap_line, shortcut_line);
    assert_ne!(tap_line, gesture_line);
    assert!(
        saved_text
            .lines()
            .nth(tap_line - 1)
            .unwrap()
            .contains("view.rotate.right"),
        "tap line {tap_line} of\n{saved_text}"
    );
}

#[test]
fn escape_and_a_press_outside_close_it_and_return_the_keyboard() {
    let (_app, mut window) = inspecting();
    window.simulate_keystroke("escape");
    assert!(!is_open(&window));
    assert!(page_focused(&mut window));
    assert_eq!(window.read(|view, _| view.inspector_report()), None);
    assert_eq!(window.read(|view, _| view.inspector_context()), None);

    window.simulate_keystrokes("ctrl-k i");
    window.draw();
    window.simulate_click(point(px(4.0), px(400.0)), MouseButton::Left);
    assert!(!is_open(&window));
    assert!(page_focused(&mut window));

    // Escape in the field closes it too, and so does the command.
    window.simulate_keystrokes("ctrl-k i");
    window.simulate_keystroke("tab");
    window.simulate_keystroke("escape");
    assert!(!is_open(&window));
    assert!(page_focused(&mut window));
    window.update(|view, window, cx| {
        let command = CommandId::BindingInspector.spec().invocation(None).unwrap();
        assert!(view.dispatch_registered(command, window, cx));
        assert!(view.inspector_open());
        assert!(view.dispatch_registered(command, window, cx));
        assert!(!view.inspector_open());
        let other = CommandId::NextPage.spec().invocation(None).unwrap();
        assert!(!view.dispatch_inspector(other, window, cx));
    });
    assert!(page_focused(&mut window));
}

/// What the window system's input method asks of the focused field.
fn ime(
    window: &mut TestAppWindow<ReaderView>,
    call: impl FnOnce(&mut InputState, &mut Window, &mut Context<InputState>),
) {
    window.update(|view, window, cx| {
        let field = view.binding_inspector.field().clone();
        field.update(cx, |field, cx| call(field, window, cx));
    });
    window.draw();
}

fn marked(window: &mut TestAppWindow<ReaderView>) -> Option<std::ops::Range<usize>> {
    window.update(|view, window, cx| {
        let field = view.binding_inspector.field().clone();
        field.update(cx, |field, cx| field.marked_text_range(window, cx))
    })
}

#[test]
fn a_composition_in_the_descriptor_field_is_never_swallowed_or_submitted() {
    let (mut app, mut window) = inspecting();
    window.simulate_keystroke("tab");
    window.simulate_input("Ct");
    ime(&mut window, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
    });
    assert_eq!(field(&mut window), "Ctにほ");
    assert_eq!(marked(&mut window), Some(2..4));
    assert_eq!(
        window.update(|view, window, cx| view.scene(window, cx).context),
        lt_input::Context::Composing
    );
    assert!(window.update(|view, window, cx| view.inspector_composing(window, cx)));
    for key in [
        "enter",
        "down",
        "up",
        "tab",
        "ctrl-k",
        "ctrl-shift-p",
        "backspace",
        "left",
    ] {
        window.simulate_keystroke(key);
        window.draw();
        assert!(is_open(&window), "{key} closed it");
        assert_eq!(
            window.read(|view, _| view.inspector_report()),
            None,
            "{key} submitted"
        );
        assert_eq!(
            window.read(|view, _| view.inspector_context()),
            Some(lt_input::Context::Viewer),
            "{key} switched"
        );
    }
    assert_eq!(field(&mut window), "Ctにほ");
    assert_eq!(marked(&mut window), Some(2..4));

    // The first Escape cancels the preedit, the second closes.
    window.simulate_keystroke("escape");
    window.draw();
    assert!(is_open(&window));
    assert_eq!(
        (field(&mut window), marked(&mut window)),
        ("Ct".into(), None)
    );
    // A commit lands once, and Enter then submits what was accepted.
    ime(&mut window, |field, window, cx| {
        field.replace_text_in_range(None, "rl+K I", window, cx);
    });
    assert_eq!(field(&mut window), "Ctrl+K I");
    window.simulate_keystroke("enter");
    assert_eq!(report(&window).command, Some(CommandId::BindingInspector));

    // Losing the keyboard mid-composition drops the preedit.
    ime(&mut window, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, "かな", None, window, cx);
    });
    window.update(|view, window, cx| view.focus.clone().focus(window, cx));
    settle(&mut app, &mut window);
    assert_eq!(marked(&mut window), None);
    assert_eq!(field(&mut window), "Ctrl+K I");
}

#[test]
fn the_overlay_is_drawn_and_its_colours_pass_wcag() {
    let (_app, mut window) = inspecting();
    window.simulate_keystroke("f");
    window.draw();
    assert!(window.update(|view, window, cx| view.inspector_overlay(window, cx).is_some()));
    window.simulate_keystroke("ctrl-k");
    window.draw();
    type_input(&mut window, "nonsense+");
    window.draw();
    window.simulate_keystroke("escape");
    assert!(window.update(|view, window, cx| view.inspector_overlay(window, cx).is_none()));

    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let ink = theme.color(ColorToken::OsdForeground);
        let surface = over(theme.osd_background(BackgroundMode::Themed), 1.0, [0.0; 3]);
        for (pair, fraction, minimum) in [
            ("answer and chips", 1.0, 4.5),
            ("labels, hint and idle chips", alpha::MUTED_TEXT, 4.5),
            (
                "pad and field outline, chosen chip",
                alpha::HOVER_BORDER,
                3.0,
            ),
            ("focused pad and field outline", 1.0, 3.0),
        ] {
            let ratio = contrast(over(ink, fraction, surface), surface);
            assert!(
                ratio >= minimum,
                "{name} {pair} is {ratio:.2}:1, needs {minimum}:1"
            );
        }
    }
}

#[test]
fn presets_and_verdicts_are_named_in_words() {
    use lt_command::{InputScheme, PageReadOrder};
    let preset = |scheme, order| Preset { scheme, order };
    assert_eq!(
        preset_name(preset(InputScheme::TypeB, PageReadOrder::LeftToRight)),
        "Type B, left to right"
    );
    assert_eq!(
        preset_name(preset(InputScheme::TypeC, PageReadOrder::RightToLeft)),
        "Type C, right to left"
    );
    assert_eq!(
        preset_name(preset(InputScheme::Modern, PageReadOrder::RightToLeft)),
        "Modern, right to left"
    );
    assert_eq!(
        preset_name(preset(InputScheme::Vim, PageReadOrder::LeftToRight)),
        "Vim, left to right"
    );
    assert_eq!(
        preset_name(preset(InputScheme::Mpv, PageReadOrder::RightToLeft)),
        "mpv, right to left"
    );
}

#[test]
fn leafturns_presets_are_credited_to_leafturn_and_neeviews_to_neeview() {
    use std::num::NonZeroUsize;

    use crate::reader::tests::listed;
    use lt_command::{InputScheme, PageReadOrder, Preset};
    use lt_input::ShortcutEditor;
    use lt_settings::native::NativeSettings;

    let mut app = TestApp::new();
    let model = app.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        SettingsModel::install(NativeSettings::default(), None, cx)
    });
    let book = listed(5);
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Inspector Presets".into(),
            ReaderOptions::default(),
            move || Ok((NonZeroUsize::new(5).unwrap(), book)),
            window,
            cx,
        )
    });
    window.update(|_, window, _| window.activate_window());
    let use_preset = |app: &mut TestApp, scheme, order| {
        let editor = ShortcutEditor::new(&Overrides::new(Preset { scheme, order })).unwrap();
        app.update(|cx| model.update(cx, |model, cx| model.use_keymap(editor, None, cx)));
    };
    for (scheme, order, input, command, origin) in [
        (
            InputScheme::Vim,
            PageReadOrder::LeftToRight,
            "Shift+G",
            CommandId::LastPage,
            "Leafturn's preset (Vim, left to right)",
        ),
        (
            InputScheme::Modern,
            PageReadOrder::RightToLeft,
            "Ctrl+WheelUp",
            CommandId::ZoomIn,
            "Leafturn's preset (Modern, right to left)",
        ),
        (
            InputScheme::Mpv,
            PageReadOrder::RightToLeft,
            "Backspace",
            CommandId::ResetView,
            "Leafturn's preset (mpv, right to left)",
        ),
        (
            InputScheme::TypeB,
            PageReadOrder::LeftToRight,
            "WheelDown",
            CommandId::NextPage,
            "NeeView's preset (Type B, left to right)",
        ),
    ] {
        use_preset(&mut app, scheme, order);
        settle(&mut app, &mut window);
        if !is_open(&window) {
            window.simulate_keystrokes("ctrl-k i");
            settle(&mut app, &mut window);
        }
        type_input(&mut window, input);
        let inspected = report(&window);
        assert_eq!(inspected.command, Some(command), "{scheme:?}");
        assert_eq!(inspected.origin.as_deref(), Some(origin), "{scheme:?}");
    }
}

#[test]
fn a_page_turn_that_the_reading_order_reverses_says_so() {
    // In a left-to-right book NeeView's left click runs the partner.
    let (_app, mut window) = inspecting();
    window.update(|view, _, _| {
        view.transforms.book.read_order = lt_core::book_setting::ReadOrder::LeftToRight;
    });
    window.update(|view, _, cx| {
        let click: Input = "LeftClick".parse().unwrap();
        view.inspect(click, cx);
    });
    let click = report(&window);
    assert_eq!(click.command, Some(CommandId::PreviousPage));
    assert!(
        click
            .verdict
            .contains("in place of Next page in this reading order"),
        "{}",
        click.verdict
    );
}

#[test]
fn the_key_that_opened_the_inspector_is_not_pressed_again_by_its_repeats() {
    let (_app, mut window) = inspecting();
    // The `i` of Ctrl+K I is still down when the pad takes the keyboard.
    let held = window.read(|view, _| {
        view.binding_inspector
            .session
            .as_ref()
            .unwrap()
            .held
            .clone()
    });
    assert_eq!(held.as_deref(), Some("i"));
    window.simulate_keystroke("i");
    assert_eq!(window.read(|view, _| view.inspector_report()), None);
    // Its release, or losing the window, lets the key press again.
    window.update(|view, _, _| view.forget_inspector_input());
    window.simulate_keystroke("i");
    assert_eq!(report(&window).input, "i");
}

#[test]
fn look_pack_shortcuts_gestures_and_taps_report_the_pack_not_personal_keymap() {
    use std::num::NonZeroUsize;

    use lt_input::{ShortcutEditor, Slot};
    use lt_settings::native::{LookSettings, NativeSettings};
    use lt_theme::OptIn;

    use crate::reader::tests::listed;

    let pack_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        pack_dir.path().join("theme.json"),
        r##"{"name": "Paper", "themes": [
            {"name": "Paper dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();
    let pack_keymap = pack_dir.path().join("keymap.toml");
    std::fs::write(
        &pack_keymap,
        "schema_version = 1\n\n\
         [Shortcuts]\n\"view.flip.horizontal\" = [\"Shift+Z\"]\n\n\
         [Gestures]\n\"view.rotate.right\" = [\"DR\"]\n\n\
         [TapZones]\n\"view.rotate.right\" = [\"TouchCenter\"]\n",
    )
    .unwrap();

    let user_dir = tempfile::tempdir().unwrap();
    let user_keymap = user_dir.path().join("keymap.toml");
    let mut user_overrides = Overrides::new(Preset::default());
    let rotate = Slot {
        command: CommandId::RotateRight,
        variant: 0,
    };
    user_overrides.set(
        rotate,
        vec![lt_input::Assignment {
            trigger: "Shift+Q".parse().unwrap(),
            argument: None,
        }],
    );
    std::fs::write(
        &user_keymap,
        lt_input::keymap_file::encode(&user_overrides).unwrap(),
    )
    .unwrap();

    let look = LookSettings {
        pack: Some(pack_dir.path().to_path_buf()),
        opt_in: OptIn {
            layout: false,
            keymap: true,
        },
        ..LookSettings::default()
    };
    let mut app = TestApp::new();
    let model = app.update(|cx| {
        gpui_kit::init(cx);
        let settings = NativeSettings {
            look: look.clone(),
            ..NativeSettings::default()
        };
        SettingsModel::install(settings, None, cx)
    });
    let book = listed(5);
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Inspector Pack".into(),
            ReaderOptions {
                look,
                ..ReaderOptions::default()
            },
            move || Ok((NonZeroUsize::new(5).unwrap(), book)),
            window,
            cx,
        )
    });
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&user_overrides).unwrap();
            model.use_keymap(editor, Some(user_keymap.clone()), cx);
        });
    });
    settle(&mut app, &mut window);
    window.simulate_keystrokes("ctrl-k i");
    settle(&mut app, &mut window);

    // Pack bindings in `[Shortcuts]`, `[Gestures]` and `[TapZones]` cite the
    // look pack's `keymap.toml`, never the user's personal `keymap.toml`, even
    // when the user overrode the same command's `[Shortcuts]` entry!
    for (typed, expected_cmd) in [
        ("Shift+Z", CommandId::FlipHorizontal),
        ("Gesture:DR", CommandId::RotateRight),
        ("TouchCenter", CommandId::RotateRight),
    ] {
        type_input(&mut window, typed);
        let inspected = report(&window);
        assert_eq!(inspected.command, Some(expected_cmd), "{typed}");
        let origin = inspected.origin.unwrap();
        assert!(origin.starts_with("look pack Paper ("), "{typed}: {origin}");
        assert!(
            origin.contains(&pack_keymap.display().to_string()),
            "{typed}: {origin}"
        );
        assert!(
            !origin.contains(&user_keymap.display().to_string()),
            "{typed}: {origin}"
        );
        assert!(!origin.contains("your change"), "{typed}: {origin}");
    }

    // The user's own binding on the same command still cites the personal
    // `keymap.toml` and its line number.
    type_input(&mut window, "Shift+Q");
    let personal = report(&window);
    assert_eq!(personal.command, Some(CommandId::RotateRight));
    let origin = personal.origin.unwrap();
    assert!(
        origin.starts_with(&format!("your change in {}, line ", user_keymap.display())),
        "{origin}"
    );
}

#[test]
fn cross_preset_look_pack_preserves_personal_file_provenance() {
    use std::num::NonZeroUsize;

    use crate::reader::tests::listed;
    use lt_command::{InputScheme, PageReadOrder, Preset};
    use lt_input::{ShortcutEditor, editor::first_slot, keymap_file};
    use lt_settings::{
        keymap::KeymapFile,
        native::{LookSettings, NativeSettings},
    };
    use lt_theme::{Density, OptIn};

    let directory = tempfile::tempdir().unwrap();
    let pack_root = directory.path().join("paper-ltr");
    std::fs::create_dir_all(&pack_root).unwrap();
    std::fs::write(
        pack_root.join("theme.json"),
        r##"{"name": "Paper LTR", "themes": [
            {"name": "Paper LTR dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();

    // Look Pack uses LTR preset (where `page.next` defaults to `R`) and
    // overrides `page.next` to `DR` (plus `view.rotate.right` to `DU` so we
    // also prove the pack's keymap loaded).
    let ltr = Preset {
        scheme: InputScheme::TypeA,
        order: PageReadOrder::LeftToRight,
    };
    let mut pack_overrides = Overrides::new(ltr);
    pack_overrides.set_gestures(first_slot(CommandId::NextPage), vec!["DR".parse().unwrap()]);
    pack_overrides.set_gestures(
        first_slot(CommandId::RotateRight),
        vec!["DU".parse().unwrap()],
    );
    let pack_keymap = pack_root.join("keymap.toml");
    std::fs::write(&pack_keymap, keymap_file::encode(&pack_overrides).unwrap()).unwrap();

    // User's personal keymap uses RTL preset (where `page.next` defaults to `L`)
    // and explicitly binds `page.next` to `R`. Even though `R` matches the pack's
    // LTR preset default, the inspector must credit the user's personal file and line.
    let rtl = Preset {
        scheme: InputScheme::TypeA,
        order: PageReadOrder::RightToLeft,
    };
    let mut user_overrides = Overrides::new(rtl);
    user_overrides.set_gestures(first_slot(CommandId::NextPage), vec!["R".parse().unwrap()]);
    let user_keymap = directory.path().join("keymap.toml");
    KeymapFile::new(&user_keymap).save(&user_overrides).unwrap();

    let look = LookSettings {
        density: Density::Comfortable,
        pack: Some(pack_root),
        opt_in: OptIn {
            keymap: true,
            layout: false,
        },
    };
    let mut app = TestApp::new();
    let model = app.update(|cx| {
        gpui_kit::init(cx);
        let settings = NativeSettings {
            look: look.clone(),
            ..NativeSettings::default()
        };
        SettingsModel::install(settings, None, cx)
    });
    let book = listed(5);
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Inspector Cross-Preset".into(),
            ReaderOptions {
                look,
                ..ReaderOptions::default()
            },
            move || Ok((NonZeroUsize::new(5).unwrap(), book)),
            window,
            cx,
        )
    });
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&user_overrides).unwrap();
            model.use_keymap(editor, Some(user_keymap.clone()), cx);
        });
    });
    settle(&mut app, &mut window);
    window.update(|view, _, _| {
        view.transforms.book.read_order = lt_core::book_setting::ReadOrder::LeftToRight;
    });
    window.simulate_keystrokes("ctrl-k i");
    settle(&mut app, &mut window);

    // Confirm the LTR pack's own keymap is active.
    type_input(&mut window, "Gesture:DU");
    let pack_inspected = report(&window);
    assert_eq!(pack_inspected.command, Some(CommandId::RotateRight));
    assert!(
        pack_inspected
            .origin
            .as_deref()
            .is_some_and(|origin| origin.starts_with("look pack Paper LTR (")),
        "{:?}",
        pack_inspected.origin
    );

    type_input(&mut window, "Gesture:R");
    let inspected = report(&window);
    assert_eq!(inspected.command, Some(CommandId::NextPage));
    let origin = inspected.origin.unwrap();
    let prefix = format!("your change in {}, line ", user_keymap.display());
    assert!(origin.starts_with(&prefix), "{origin}");
    let line: usize = origin[prefix.len()..].parse().unwrap();
    let saved = std::fs::read_to_string(&user_keymap).unwrap();
    assert!(
        saved.lines().nth(line - 1).unwrap().contains("page.next"),
        "line {line} of\n{saved}"
    );
}

#[test]
fn surviving_look_pack_binding_keeps_pack_provenance_when_trimmed_to_preset() {
    use std::num::NonZeroUsize;

    use crate::reader::tests::listed;
    use lt_command::Preset;
    use lt_input::{ShortcutEditor, editor::first_slot, keymap_file};
    use lt_settings::{
        keymap::KeymapFile,
        native::{LookSettings, NativeSettings},
    };
    use lt_theme::{Density, OptIn};

    let directory = tempfile::tempdir().unwrap();
    let pack_root = directory.path().join("paper-trim");
    std::fs::create_dir_all(&pack_root).unwrap();
    std::fs::write(
        pack_root.join("theme.json"),
        r##"{"name": "Paper Trim", "themes": [
            {"name": "Paper Trim dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();

    // Pack overrides NextPage to `[L, DR]` (default is `[L]`). User claims `DR`
    // for RotateRight, trimming pack's NextPage down to `[L]`. The surviving `L`
    // must still cite the Look Pack's `keymap.toml` and line.
    let preset = Preset::default();
    let mut pack_overrides = Overrides::new(preset);
    pack_overrides.set_gestures(
        first_slot(CommandId::NextPage),
        vec!["L".parse().unwrap(), "DR".parse().unwrap()],
    );
    let pack_keymap = pack_root.join("keymap.toml");
    std::fs::write(&pack_keymap, keymap_file::encode(&pack_overrides).unwrap()).unwrap();

    let mut user_overrides = Overrides::new(preset);
    user_overrides.set_gestures(
        first_slot(CommandId::RotateRight),
        vec!["DR".parse().unwrap()],
    );
    let user_keymap = directory.path().join("keymap.toml");
    KeymapFile::new(&user_keymap).save(&user_overrides).unwrap();

    let look = LookSettings {
        density: Density::Comfortable,
        pack: Some(pack_root),
        opt_in: OptIn {
            keymap: true,
            layout: false,
        },
    };
    let mut app = TestApp::new();
    let model = app.update(|cx| {
        gpui_kit::init(cx);
        let settings = NativeSettings {
            look: look.clone(),
            ..NativeSettings::default()
        };
        SettingsModel::install(settings, None, cx)
    });
    let book = listed(5);
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Inspector Trimmed Pack".into(),
            ReaderOptions {
                look,
                ..ReaderOptions::default()
            },
            move || Ok((NonZeroUsize::new(5).unwrap(), book)),
            window,
            cx,
        )
    });
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&user_overrides).unwrap();
            model.use_keymap(editor, Some(user_keymap.clone()), cx);
        });
    });
    settle(&mut app, &mut window);
    window.simulate_keystrokes("ctrl-k i");
    settle(&mut app, &mut window);

    type_input(&mut window, "Gesture:L");
    let inspected = report(&window);
    assert_eq!(inspected.command, Some(CommandId::NextPage));
    let origin = inspected.origin.unwrap();
    assert!(
        origin.starts_with("look pack Paper Trim (")
            && origin.contains(&pack_keymap.display().to_string())
            && origin.contains(", line "),
        "{origin}"
    );
}

#[test]
fn a_chosen_scheme_under_a_pack_is_the_presets_and_a_kept_choice_is_the_users() {
    use std::num::NonZeroUsize;

    use lt_command::{InputScheme, PageReadOrder};
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot};
    use lt_settings::native::{LookSettings, NativeSettings};
    use lt_theme::OptIn;

    use crate::reader::tests::listed;

    let pack_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        pack_dir.path().join("theme.json"),
        r##"{"name": "Paper", "themes": [
            {"name": "Paper dark", "mode": "dark",
             "colors": {"background": "#1B1A18", "foreground": "#ECE6DA"}}
        ]}"##,
    )
    .unwrap();
    // A Type A pack that gives zooming in a key of its own.
    let pack_text = "schema_version = 1\n[Shortcuts]\n\"view.zoom.in\" = [\"F9\"]\n";
    std::fs::write(pack_dir.path().join("keymap.toml"), pack_text).unwrap();
    let pack = lt_input::keymap_file::decode(pack_text).unwrap();

    // The user adds Ctrl+WheelUp under Type A, then moves to Modern, which
    // gives it too. The pack shadows the slot, so the choice is kept.
    let zoom = first_slot(CommandId::ZoomIn);
    let mut editor = ShortcutEditor::new(&Overrides::new(Preset::default())).unwrap();
    editor
        .bind(zoom, "Ctrl+WheelUp".parse().unwrap(), Resolution::Refuse)
        .unwrap();
    let modern = Preset {
        scheme: InputScheme::Modern,
        order: PageReadOrder::RightToLeft,
    };
    assert!(editor.set_preset_preserving(modern, Some(&pack)).unwrap());
    assert!(editor.shortcut(zoom).modified);
    let user_dir = tempfile::tempdir().unwrap();
    let user_keymap = user_dir.path().join("keymap.toml");
    std::fs::write(
        &user_keymap,
        lt_input::keymap_file::encode(editor.overrides()).unwrap(),
    )
    .unwrap();
    let editor = ShortcutEditor::new(
        &lt_input::keymap_file::decode(&std::fs::read_to_string(&user_keymap).unwrap()).unwrap(),
    )
    .unwrap();
    assert!(editor.shortcut(zoom).modified, "the file keeps the slot");

    let look = LookSettings {
        pack: Some(pack_dir.path().to_path_buf()),
        opt_in: OptIn {
            layout: false,
            keymap: true,
        },
        ..LookSettings::default()
    };
    let mut app = TestApp::new();
    let model = app.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let settings = NativeSettings {
            look: look.clone(),
            ..NativeSettings::default()
        };
        SettingsModel::install(settings, None, cx)
    });
    let book = listed(5);
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_loader(
            "Inspector Scheme".into(),
            ReaderOptions {
                look,
                ..ReaderOptions::default()
            },
            move || Ok((NonZeroUsize::new(5).unwrap(), book)),
            window,
            cx,
        )
    });
    window.update(|_, window, _| window.activate_window());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.use_keymap(editor, Some(user_keymap.clone()), cx);
        });
    });
    settle(&mut app, &mut window);
    window.simulate_keystrokes("ctrl-k i");
    settle(&mut app, &mut window);

    // Modern's Space is the preset's own, never a line of any file.
    type_input(&mut window, "Space");
    let space = report(&window);
    assert_eq!(space.command, Some(CommandId::NextPage));
    assert_eq!(
        space.origin.as_deref(),
        Some("Leafturn's preset (Modern, right to left)")
    );
    // The kept choice is the user's, with the line that lists it.
    type_input(&mut window, "Ctrl+WheelUp");
    let kept = report(&window);
    assert_eq!(kept.command, Some(CommandId::ZoomIn));
    let origin = kept.origin.unwrap();
    let prefix = format!("your change in {}, line ", user_keymap.display());
    assert!(origin.starts_with(&prefix), "{origin}");
    let line: usize = origin[prefix.len()..].parse().unwrap();
    let saved = std::fs::read_to_string(&user_keymap).unwrap();
    assert!(
        saved
            .lines()
            .nth(line - 1)
            .unwrap()
            .contains("view.zoom.in"),
        "line {line} of\n{saved}"
    );
    // The user's list for the slot replaced the pack's, F9 included.
    type_input(&mut window, "F9");
    assert_eq!(report(&window).command, None);
}
