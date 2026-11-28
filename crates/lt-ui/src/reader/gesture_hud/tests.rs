use gpui_kit::{
    AppContext, KeyDownEvent, Modifiers, MouseButton, MouseMoveEvent, TestApp, TestAppWindow,
    point, px,
};
use lt_command::{CommandId, InputScheme, InputSettings, PageReadOrder, Preset};
use lt_core::book_setting::{BookSetting, ReadOrder};
use lt_input::{InputRouter, Overrides};
use lt_theme::{BackgroundMode, ColorToken};

use super::*;
use crate::reader::{
    ReaderOptions,
    tests::{indices, page},
    theme::chrome_contrast::{BUILT_INS, contrast, over, theme},
};

const PAGES: usize = 5;
const START: usize = 2;

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

fn open(app: &mut TestApp) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let settings = InputSettings {
        preset: Preset {
            scheme: InputScheme::TypeA,
            order: PageReadOrder::RightToLeft,
        },
        ..InputSettings::default()
    };
    let options = ReaderOptions {
        book: BookSetting {
            read_order: ReadOrder::RightToLeft,
            ..BookSetting::default()
        },
        input: InputRouter::new(settings, &Overrides::default()).unwrap(),
        ..ReaderOptions::default()
    };
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Gesture HUD".into(),
            options,
            || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.draw();
    window.draw();
    let jump = CommandId::JumpPage
        .spec()
        .invocation(Some(lt_command::Argument::PageNumber(START + 1)))
        .unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_jump(jump, window, cx)));
    settle(app, &mut window);
    window
}

fn start() -> gpui_kit::Point<gpui_kit::Pixels> {
    point(px(300.0), px(250.0))
}

fn held_move(window: &mut TestAppWindow<ReaderView>, dx: f32, dy: f32) {
    window.simulate_event(MouseMoveEvent {
        position: start() + point(px(dx), px(dy)),
        pressed_button: Some(MouseButton::Right),
        modifiers: Modifiers::default(),
    });
    window.draw();
}

fn hud(window: &TestAppWindow<ReaderView>) -> Option<GestureHud> {
    window.read(|view, _| view.gesture_hud())
}

fn shown(window: &TestAppWindow<ReaderView>) -> Vec<usize> {
    window.read(|view, _| indices(view))
}

fn title(command: CommandId) -> String {
    command.spec().title.to_owned()
}

fn rows(hud: &GestureHud) -> Vec<(&str, &str, bool)> {
    hud.next
        .iter()
        .map(|row| (row.stroke.as_str(), row.label.as_str(), row.longer))
        .collect()
}

#[test]
fn the_overlay_follows_the_strokes_from_empty_to_exact_to_continuations() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    assert_eq!(hud(&window), None);

    // A right press alone shows nothing, so a plain right click never
    // flashes the overlay.
    window.simulate_mouse_down(start(), MouseButton::Right);
    window.draw();
    assert_eq!(hud(&window), None);
    assert!(window.read(|view, _| view.gesture_hud_overlay(40.0).is_none()));

    // A short move adds no stroke.
    held_move(&mut window, -10.0, 0.0);
    assert_eq!(hud(&window), None);

    // The first stroke names its command and what can follow.
    held_move(&mut window, -40.0, 0.0);
    let state = hud(&window).expect("one stroke");
    assert_eq!(state.strokes, "←");
    assert_eq!(state.matched, Some(title(CommandId::NextPage)));
    assert_eq!(
        rows(&state),
        [
            ("↑", title(CommandId::PreviousBook).as_str(), false),
            ("↓", title(CommandId::NextBook).as_str(), false),
            ("→", title(CommandId::PreviousOnePage).as_str(), false),
        ]
    );
    assert!(window.read(|view, _| view.gesture_hud_overlay(40.0).is_some()));

    // Drawing on replaces it: a stroke that nothing goes on from.
    held_move(&mut window, 0.0, 0.0);
    let state = hud(&window).expect("two strokes");
    assert_eq!(state.strokes, "←→");
    assert_eq!(state.matched, Some(title(CommandId::PreviousOnePage)));
    assert!(state.next.is_empty());
    assert!(state.spoken().contains("Releasing runs"));

    // A prefix whose own gesture is unbound only counts what is deeper:
    // "D" binds nothing and no preset gesture starts with it, so go the
    // other way and take "U", which runs a command and has three beyond it.
    window.simulate_mouse_up(start(), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(hud(&window), None, "release dismisses it");
    window.simulate_mouse_down(start(), MouseButton::Right);
    held_move(&mut window, 0.0, -40.0);
    let state = hud(&window).unwrap();
    assert_eq!(state.strokes, "↑");
    assert_eq!(state.matched, Some(title(CommandId::Fullscreen)));
    assert_eq!(
        rows(&state),
        [
            ("↓", title(CommandId::ReloadBook).as_str(), false),
            ("←", title(CommandId::LastPage).as_str(), false),
            ("→", title(CommandId::FirstPage).as_str(), false),
        ]
    );
    window.simulate_mouse_up(start(), MouseButton::Right);
    settle(&mut app, &mut window);
}

#[test]
fn release_runs_the_shown_command_once_and_dismisses_the_overlay() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    assert_eq!(shown(&window), [START]);
    window.simulate_mouse_down(start(), MouseButton::Right);
    held_move(&mut window, -40.0, 0.0);
    assert!(hud(&window).is_some());
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "nothing runs while drawing");
    window.simulate_mouse_up(start() + point(px(-40.0), px(0.0)), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(hud(&window), None);
    assert_eq!(
        shown(&window),
        [START + 1],
        "NextPage ran, as the overlay said"
    );
    assert!(window.read(|view, _| view.gesture_hud_overlay(40.0).is_none()));
}

#[test]
fn escape_cancels_the_gesture_and_its_release_runs_nothing() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_mouse_down(start(), MouseButton::Right);
    held_move(&mut window, -40.0, 0.0);
    assert!(hud(&window).is_some());
    window.simulate_keystroke("escape");
    window.draw();
    assert_eq!(hud(&window), None, "Escape dismisses it");
    // The drawing goes on without effect, and the release runs nothing.
    held_move(&mut window, -80.0, 0.0);
    assert_eq!(hud(&window), None);
    window.simulate_mouse_up(start() + point(px(-80.0), px(0.0)), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "a cancelled gesture runs nothing");
    assert!(window.read(|view, _| view.input.held().is_empty()));

    // Escape before the first stroke is an ordinary key: the press still
    // waits for one, and the gesture can go on.
    window.simulate_mouse_down(start(), MouseButton::Right);
    window.simulate_keystroke("escape");
    held_move(&mut window, -40.0, 0.0);
    assert!(hud(&window).is_some());
    window.simulate_mouse_up(start(), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(hud(&window), None);
}

#[test]
fn a_release_away_from_the_page_and_a_lost_focus_dismiss_it() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_mouse_down(start(), MouseButton::Right);
    held_move(&mut window, -40.0, 0.0);
    assert!(hud(&window).is_some());
    // Released over the toolbar, away from the page.
    window.simulate_mouse_up(point(px(60.0), px(2.0)), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(hud(&window), None);
    assert_eq!(shown(&window), [START + 1], "the gesture still ends there");

    // The window losing focus forgets the buttons and the gesture.
    window.simulate_mouse_down(start(), MouseButton::Right);
    held_move(&mut window, -40.0, 0.0);
    assert!(hud(&window).is_some());
    window.update(|view, window, cx| {
        view.input.reset();
        view.sync_gesture_hud(window, cx);
    });
    assert_eq!(hud(&window), None);
}

fn draw_left(window: &mut TestAppWindow<ReaderView>) {
    window.simulate_mouse_down(start(), MouseButton::Right);
    held_move(window, -40.0, 0.0);
    assert!(hud(window).is_some());
}

#[test]
fn an_overlay_that_opens_under_a_gesture_ends_it_for_good() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    draw_left(&mut window);
    // Opened by a direct dispatch, with no pointer event in between.
    let palette = CommandId::CommandPalette.spec().invocation(None).unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(palette, window, cx)));
    assert!(window.read(|view, _| view.palette_open()));
    assert_eq!(hud(&window), None, "no overlay over a text field");
    // Closed again before the button comes up, the stale gesture must not run.
    window.update(|view, window, cx| view.close_palette(window, cx));
    settle(&mut app, &mut window);
    assert_eq!(hud(&window), None);
    window.simulate_mouse_up(start() + point(px(-40.0), px(0.0)), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "the release runs nothing");
    assert!(window.read(|view, _| view.input.held().is_empty()));
}

#[test]
fn loupe_mode_that_starts_under_a_gesture_ends_it_for_good() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    draw_left(&mut window);
    let toggle = CommandId::ToggleLoupe
        .spec()
        .invocation(Some(lt_command::Argument::Toggle(
            lt_command::ToggleMode::Toggle,
        )))
        .unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
    assert!(window.read(|view, _| view.loupe_active()));
    assert_eq!(hud(&window), None);
    window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
    window.simulate_mouse_up(start() + point(px(-40.0), px(0.0)), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "the release runs nothing");
}

#[test]
fn a_reading_order_that_changes_mid_gesture_updates_the_overlay() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    draw_left(&mut window);
    assert_eq!(
        hud(&window).unwrap().matched,
        Some(title(CommandId::NextPage))
    );
    let toggle = CommandId::ToggleReadOrder.spec().invocation(None).unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
    // The new order arrives with the loaded frame.
    settle(&mut app, &mut window);
    assert_eq!(
        window.read(|view, _| view.transforms.book.read_order),
        ReadOrder::LeftToRight
    );
    let state = hud(&window).expect("the gesture goes on");
    assert_eq!(
        state.matched,
        Some(title(CommandId::PreviousPage)),
        "the left stroke now turns back"
    );
    // Release runs what the overlay says.
    window.simulate_mouse_up(start() + point(px(-40.0), px(0.0)), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START - 1]);
}

fn escape(is_held: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: gpui_kit::Keystroke::parse("escape").unwrap(),
        is_held,
        prefer_character_input: false,
    }
}

fn dispatch_key(
    app: &mut TestApp,
    window: &TestAppWindow<ReaderView>,
    event: KeyDownEvent,
) -> gpui_kit::DispatchEventResult {
    app.update(|cx| {
        cx.update_window(window.handle().into(), |_, window, cx| {
            window.dispatch_event(gpui_kit::InputEvent::to_platform_input(event), cx)
        })
        .unwrap()
    })
}

#[test]
fn escape_ends_a_waiting_sequence_and_its_repeats_stay_consumed() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    draw_left(&mut window);
    // A key sequence starts beside the gesture.
    window.simulate_keystroke("ctrl-k");
    window.draw();
    assert!(window.read(|view, _| view.which_key().is_some()));
    let result = dispatch_key(&mut app, &window, escape(false));
    assert!(!result.propagate, "Escape is spent on the gesture");
    window.draw();
    assert_eq!(hud(&window), None);
    assert!(
        window.read(|view, _| view.which_key().is_none()),
        "the sequence ended"
    );
    assert!(window.read(|view, _| view.input.pending().is_none()));
    // Held repeats of that Escape reach no panel and no binding: the capture
    // phase takes them, before anything focused can hear them.
    assert!(window.read(|view, _| view.gesture_escape_held));
    for _ in 0..3 {
        let result = dispatch_key(&mut app, &window, escape(true));
        assert!(
            !result.propagate,
            "a repeat of the cancelling Escape is consumed"
        );
    }
    // A fresh press is an ordinary key again.
    window.simulate_keystroke("a");
    assert!(!window.read(|view, _| view.gesture_escape_held));
    let result = dispatch_key(&mut app, &window, escape(true));
    assert!(result.propagate, "once another key was pressed");
    window.simulate_mouse_up(start(), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
}

#[test]
fn the_overlay_reads_in_every_built_in_theme_with_existing_tokens() {
    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let ink = theme.color(ColorToken::OsdForeground);
        let surface = over(theme.osd_background(BackgroundMode::Themed), 1.0, [0.0; 3]);
        for (pair, fraction, minimum) in [
            ("strokes and command title", 1.0, 4.5),
            ("muted rows and hint", alpha::MUTED_TEXT, 4.5),
            ("stroke outline", alpha::HOVER_BORDER, 3.0),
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
fn rows_say_how_many_longer_gestures_go_on() {
    use lt_input::{GestureHudState, GestureNext, Stroke};
    let state = GestureHudState {
        strokes: vec![Stroke::Down, Stroke::Left],
        exact: None,
        next: vec![
            GestureNext {
                stroke: Stroke::Up,
                command: None,
                longer: 1,
            },
            GestureNext {
                stroke: Stroke::Right,
                command: None,
                longer: 3,
            },
            GestureNext {
                stroke: Stroke::Click,
                command: Some(CommandId::NextPage),
                longer: 2,
            },
        ],
    };
    let hud = GestureHud::of(&state);
    assert_eq!(hud.strokes, "↓←");
    assert_eq!(hud.matched, None);
    assert_eq!(
        rows(&hud),
        [
            ("↑", "1 gesture…", true),
            ("→", "3 gestures…", true),
            (
                "Click",
                format!("{}, or 2 longer", title(CommandId::NextPage)).as_str(),
                true
            ),
        ]
    );
    assert!(hud.spoken().contains("Releasing runs nothing"));
}
