//! Keys, clicks and the wheel turn pages through registered reader commands.

use super::tests::{indices, page};
use super::{ReaderOptions, ReaderView};
use gpui_kit::{
    Modifiers, MouseButton, ScrollDelta, ScrollEvent, TestApp, TestAppWindow, point, px,
};
use lt_command::{Argument, CommandId, InputScheme, InputSettings, PageReadOrder, Preset};
use lt_core::book_setting::{BookSetting, PageMode, ReadOrder};
use lt_input::{Assignment, InputRouter, Overrides, Slot};

const PAGES: usize = 5;
const START: usize = 2;

fn settings(scheme: InputScheme, order: PageReadOrder) -> InputSettings {
    InputSettings {
        preset: Preset { scheme, order },
        ..InputSettings::default()
    }
}

fn options(book: ReadOrder, settings: InputSettings, overrides: &Overrides) -> ReaderOptions {
    ReaderOptions {
        book: BookSetting {
            read_order: book,
            ..BookSetting::default()
        },
        input: InputRouter::new(settings, overrides).unwrap(),
        ..ReaderOptions::default()
    }
}

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

/// A five-page book with the reader on its middle page.
fn open(app: &mut TestApp, options: ReaderOptions) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Input".into(),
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
        .invocation(Some(Argument::PageNumber(START + 1)))
        .unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_jump(jump, window, cx)));
    settle(app, &mut window);
    assert_eq!(shown(&window), [START]);
    window
}

fn shown(window: &TestAppWindow<ReaderView>) -> Vec<usize> {
    window.read(|view, _| indices(view))
}

const CANVAS: (f32, f32) = (300.0, 250.0);

fn at_canvas() -> gpui_kit::Point<gpui_kit::Pixels> {
    point(px(CANVAS.0), px(CANVAS.1))
}

fn click(window: &mut TestAppWindow<ReaderView>, button: MouseButton) {
    window.simulate_mouse_down(at_canvas(), button);
    window.simulate_mouse_up(at_canvas(), button);
}

fn notch_lines() -> f32 {
    lt_platform::wheel_scroll_lines().map_or(3.0, |lines| lines as f32)
}

fn notch_chars() -> f32 {
    lt_platform::wheel_scroll_chars().map_or(3.0, |chars| chars as f32)
}

/// A turn of the wheel, in notches: positive is WheelUp, and `across` tilts it.
fn wheel(window: &mut TestAppWindow<ReaderView>, notches: f32, across: f32) {
    window.simulate_event(ScrollEvent {
        position: at_canvas(),
        delta: ScrollDelta::Lines(point(across * notch_chars(), notches * notch_lines())),
        modifiers: Modifiers::default(),
        touch_phase: gpui_kit::TouchPhase::Moved,
        source: gpui_kit::ScrollSource::Pointer,
    });
}

#[test]
fn input_turns_distinct_pages_in_both_directions_through_reader_commands() {
    use InputScheme::{TypeA, TypeB, TypeC};
    use PageReadOrder::{LeftToRight, RightToLeft};
    const RTL: ReadOrder = ReadOrder::RightToLeft;
    const LTR: ReadOrder = ReadOrder::LeftToRight;
    #[derive(Clone, Copy, Debug)]
    enum Act {
        Key(&'static str),
        Click(MouseButton),
        Wheel(f32),
    }
    use Act::{Click, Key, Wheel};
    let reversal_off = InputSettings {
        reverse_page_move: false,
        ..settings(TypeA, RightToLeft)
    };
    // Where each input leaves a reader that starts on page 2.
    for (case, book, settings, input, expected) in [
        // The arrows follow the screen, so in a right-to-left book the left
        // arrow goes on and in a left-to-right book it goes back.
        (
            "arrow, RTL",
            RTL,
            settings(TypeA, RightToLeft),
            Key("left"),
            START + 1,
        ),
        (
            "arrow, RTL",
            RTL,
            settings(TypeA, RightToLeft),
            Key("right"),
            START - 1,
        ),
        (
            "arrow, LTR",
            LTR,
            settings(TypeA, RightToLeft),
            Key("left"),
            START - 1,
        ),
        (
            "arrow, LTR",
            LTR,
            settings(TypeA, RightToLeft),
            Key("right"),
            START + 1,
        ),
        // Page Up and Page Down name the reading order and never reverse.
        (
            "logical",
            RTL,
            settings(TypeA, RightToLeft),
            Key("pagedown"),
            START + 1,
        ),
        (
            "logical",
            LTR,
            settings(TypeA, RightToLeft),
            Key("pagedown"),
            START + 1,
        ),
        (
            "logical",
            LTR,
            settings(TypeA, RightToLeft),
            Key("pageup"),
            START - 1,
        ),
        // The ends of the book, by name and by screen edge.
        ("home", LTR, settings(TypeA, RightToLeft), Key("home"), 0),
        (
            "end",
            RTL,
            settings(TypeA, RightToLeft),
            Key("end"),
            PAGES - 1,
        ),
        (
            "edge, RTL",
            RTL,
            settings(TypeA, RightToLeft),
            Key("ctrl-right"),
            0,
        ),
        (
            "edge, RTL",
            RTL,
            settings(TypeA, RightToLeft),
            Key("ctrl-left"),
            PAGES - 1,
        ),
        (
            "edge, LTR",
            LTR,
            settings(TypeA, RightToLeft),
            Key("ctrl-right"),
            PAGES - 1,
        ),
        (
            "edge, LTR",
            LTR,
            settings(TypeA, RightToLeft),
            Key("ctrl-left"),
            0,
        ),
        // Type A clicks: left goes on in the book the preset assumes, and the
        // other button back. A book that reads the other way reverses them.
        (
            "click A, RTL",
            RTL,
            settings(TypeA, RightToLeft),
            Click(MouseButton::Left),
            START + 1,
        ),
        (
            "click A, RTL",
            RTL,
            settings(TypeA, RightToLeft),
            Click(MouseButton::Right),
            START - 1,
        ),
        (
            "click A, LTR book",
            LTR,
            settings(TypeA, RightToLeft),
            Click(MouseButton::Left),
            START - 1,
        ),
        (
            "click A, LTR book",
            LTR,
            settings(TypeA, RightToLeft),
            Click(MouseButton::Right),
            START + 1,
        ),
        (
            "click A, reversal off",
            LTR,
            reversal_off,
            Click(MouseButton::Left),
            START + 1,
        ),
        (
            "click A, LTR preset",
            LTR,
            settings(TypeA, LeftToRight),
            Click(MouseButton::Right),
            START + 1,
        ),
        (
            "click A, LTR preset",
            LTR,
            settings(TypeA, LeftToRight),
            Click(MouseButton::Left),
            START - 1,
        ),
        (
            "click C",
            RTL,
            settings(TypeC, RightToLeft),
            Click(MouseButton::Left),
            START + 1,
        ),
        (
            "click C",
            RTL,
            settings(TypeC, RightToLeft),
            Click(MouseButton::Right),
            START - 1,
        ),
        // Type B turns with the wheel and binds no click.
        (
            "click B",
            RTL,
            settings(TypeB, RightToLeft),
            Click(MouseButton::Left),
            START,
        ),
        (
            "click B",
            RTL,
            settings(TypeB, RightToLeft),
            Click(MouseButton::Right),
            START,
        ),
        (
            "wheel B",
            RTL,
            settings(TypeB, RightToLeft),
            Wheel(-1.0),
            START + 1,
        ),
        (
            "wheel B",
            RTL,
            settings(TypeB, RightToLeft),
            Wheel(1.0),
            START - 1,
        ),
        // The wheel is not reversed by default, even for a book read the
        // other way, and is when the setting says so.
        (
            "wheel B, LTR book",
            LTR,
            settings(TypeB, RightToLeft),
            Wheel(-1.0),
            START + 1,
        ),
        (
            "wheel B, reversed",
            LTR,
            InputSettings {
                reverse_page_move_wheel: true,
                ..settings(TypeB, RightToLeft)
            },
            Wheel(-1.0),
            START - 1,
        ),
    ] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, options(book, settings, &Overrides::default()));
        match input {
            Key(keys) => window.simulate_keystroke(keys),
            Click(button) => click(&mut window, button),
            Wheel(notches) => wheel(&mut window, notches, 0.0),
        }
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [expected], "{case}: {input:?} on {book:?}");
    }
}

#[test]
fn canvas_clicks_turn_pages_and_right_clicks_coexist_with_wheel_zoom() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        options(
            ReadOrder::RightToLeft,
            settings(InputScheme::TypeA, PageReadOrder::RightToLeft),
            &Overrides::default(),
        ),
    );
    let scale =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.transforms.manual.scale());

    // A press alone turns nothing. The click runs on release.
    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
    window.simulate_mouse_up(at_canvas(), MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1], "the left click goes on");
    click(&mut window, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "the right click goes back");
    click(&mut window, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START - 1], "and onward");

    // The right button held while the wheel zooms zooms and, released, does
    // not also turn the page.
    window.simulate_mouse_down(at_canvas(), MouseButton::Right);
    wheel(&mut window, 1.0, 0.0);
    window.draw();
    assert!((scale(&window) - 1.2).abs() < 1e-9, "the wheel zoomed in");
    wheel(&mut window, -1.0, 0.0);
    window.draw();
    assert!((scale(&window) - 1.0).abs() < 1e-9, "and back out");
    window.simulate_mouse_up(at_canvas(), MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(
        shown(&window),
        [START - 1],
        "releasing after zooming turns nothing"
    );

    // A right click with no wheel runs its binding again.
    click(&mut window, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START - 2]);

    // A drag does not click, whichever button drags.
    for (button, expected) in [
        (MouseButton::Right, START - 2),
        (MouseButton::Left, START - 2),
    ] {
        window.simulate_mouse_down(at_canvas(), button);
        window.simulate_mouse_move(point(px(CANVAS.0 + 40.0), px(CANVAS.1 + 10.0)));
        window.simulate_mouse_up(point(px(CANVAS.0 + 40.0), px(CANVAS.1 + 10.0)), button);
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [expected], "{button:?} drag");
    }
    // A click after a drag is a fresh gesture.
    click(&mut window, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START - 1]);

    // The left button with the wheel cycles the stretch and does not also
    // turn the page when it comes up.
    let mode =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.sizing.selection.mode());
    let before = mode(&window);
    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    wheel(&mut window, -1.0, 0.0);
    window.simulate_mouse_up(at_canvas(), MouseButton::Left);
    settle(&mut app, &mut window);
    assert_ne!(mode(&window), before, "the stretch cycled");
    assert_eq!(shown(&window), [START - 1]);
}

#[test]
fn a_focused_text_field_keeps_every_viewer_binding_quiet() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let field = window.update(|view, window, cx| {
        let field = cx.focus_handle();
        view.track_text_input(field.clone());
        field.focus(window, cx);
        field
    });
    assert!(window.update(|view, window, cx| view.typing(window, cx)));
    for keys in ["pagedown", "left", "right", "home", "end", "ctrl-left", "x"] {
        window.simulate_keystroke(keys);
    }
    wheel(&mut window, -3.0, 0.0);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "nothing reached the viewer");
    // A click on the page ends the field's turn: the press it made went to
    // the field, and the next ones are the viewer's.
    click(&mut window, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "the first click only moved focus");
    assert!(!window.update(|view, window, cx| view.typing(window, cx)));
    click(&mut window, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1], "the second one turns");
    // Focus can also go back by itself, and then the keys turn the page.
    window.update(|_, window, cx| field.focus(window, cx));
    window.simulate_keystroke("pageup");
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1]);
    window.update(|view, window, cx| view.focus.focus(window, cx));
    window.simulate_keystroke("pageup");
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
}

#[test]
fn the_tilt_wheel_turns_one_page_per_tilt_and_follows_its_own_reversal() {
    let slot = |command| Slot {
        command,
        variant: 0,
    };
    let bind = |text: &str| Assignment {
        trigger: text.parse().unwrap(),
        argument: None,
    };
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(slot(CommandId::NextPage), vec![bind("WheelRight")]);
    overrides.set(slot(CommandId::PreviousPage), vec![bind("WheelLeft")]);
    for (book, tilt, expected) in [
        // GPUI reports a tilt to the right as content moving left.
        (ReadOrder::RightToLeft, -1.0, START + 1),
        (ReadOrder::RightToLeft, 1.0, START - 1),
        // The tilt reverses by default, so a left-to-right book swaps it.
        (ReadOrder::LeftToRight, -1.0, START - 1),
        // Five notches in one event is one tilt.
        (ReadOrder::RightToLeft, -5.0, START + 1),
    ] {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(
                book,
                settings(InputScheme::TypeA, PageReadOrder::RightToLeft),
                &overrides,
            ),
        );
        wheel(&mut window, 0.0, tilt);
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [expected], "{book:?} {tilt}");
    }
}

#[test]
fn shift_with_an_arrow_steps_one_page_towards_that_edge() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    window.simulate_keystroke("shift-left");
    settle(&mut app, &mut window);
    assert_eq!(
        shown(&window),
        [START + 1],
        "left goes on in a right-to-left book"
    );
    window.simulate_keystroke("shift-right");
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
}

#[test]
fn user_bindings_reach_extra_buttons_the_settings_key_and_the_canvas_command() {
    let slot = |command| Slot {
        command,
        variant: 0,
    };
    let bind = |text: &str, argument| Assignment {
        trigger: text.parse().unwrap(),
        argument,
    };
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(slot(CommandId::NextPage), vec![bind("XButton1Click", None)]);
    overrides.set(
        slot(CommandId::PreviousPage),
        vec![bind("XButton2Click", None), bind("Ctrl+OemComma", None)],
    );
    overrides.unbind(slot(CommandId::OpenSettings));
    overrides.set(
        slot(CommandId::SetBackground),
        vec![bind(
            "b",
            Some(Argument::Background(lt_command::Background::Black)),
        )],
    );
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        options(ReadOrder::RightToLeft, InputSettings::default(), &overrides),
    );
    let back = MouseButton::Navigate(gpui_kit::NavigationDirection::Back);
    let forward = MouseButton::Navigate(gpui_kit::NavigationDirection::Forward);
    click(&mut window, back);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1], "the back button went on");
    click(&mut window, forward);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
    // Ctrl+Comma is in the keymap, so a user's binding for it wins and the
    // settings window does not open.
    window.simulate_keystroke("ctrl-,");
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START - 1]);
    assert!(window.read(|view, _| view.settings.is_none()));
    window.simulate_keystroke("b");
    assert_eq!(
        window.read(|view, _| view.appearance.background),
        lt_theme::BackgroundMode::Black
    );
}

#[test]
fn the_page_mode_toggle_answers_to_the_key_the_user_binds_and_not_to_s() {
    let page_mode =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.transforms.book.page_mode);
    let slot = Slot {
        command: CommandId::TogglePageMode,
        variant: 0,
    };
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        options(
            ReadOrder::RightToLeft,
            InputSettings::default(),
            &Overrides::default(),
        ),
    );
    assert_eq!(page_mode(&window), PageMode::SinglePage);
    window.simulate_keystroke("s");
    settle(&mut app, &mut window);
    assert_eq!(page_mode(&window), PageMode::WidePage, "S is the default");

    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        slot,
        vec![Assignment {
            trigger: "Q".parse().unwrap(),
            argument: None,
        }],
    );
    let mut window = open(
        &mut app,
        options(ReadOrder::RightToLeft, InputSettings::default(), &overrides),
    );
    window.simulate_keystroke("s");
    settle(&mut app, &mut window);
    assert_eq!(page_mode(&window), PageMode::SinglePage, "S is retired");
    window.simulate_keystroke("q");
    settle(&mut app, &mut window);
    assert_eq!(page_mode(&window), PageMode::WidePage);
}
