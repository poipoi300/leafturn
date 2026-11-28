//! Reader input through the public router: keys, clicks and wheels become the
//! registered commands NeeView 46.3's presets and settings say they should.

use std::time::Duration;

use lt_command::{
    Argument, BookState, CommandId, DisabledReason, InputScheme, InputSettings, Invocation,
    PageReadOrder, Preset, ReaderState, TurnDirection, WindowState,
};
use lt_core::book_setting::ReadOrder;
use lt_input::{
    Assignment, Chord, Context, DragActionId, InputRouter, Modifiers, Outcome, Overrides, Scene,
    Slot, Trigger, mouse::Point, trigger::Button,
};

const RTL: ReadOrder = ReadOrder::RightToLeft;
const LTR: ReadOrder = ReadOrder::LeftToRight;
const NOTCH: f64 = 120.0;
const ORIGIN: Point = Point { x: 50.0, y: 50.0 };

fn preset(scheme: InputScheme, order: PageReadOrder) -> Preset {
    Preset { scheme, order }
}

fn router(preset: Preset) -> InputRouter {
    configured(InputSettings {
        preset,
        ..InputSettings::default()
    })
}

fn configured(settings: InputSettings) -> InputRouter {
    InputRouter::new(settings, &Overrides::new(settings.preset)).unwrap()
}

fn scene(book: ReadOrder, at_ms: u64) -> Scene {
    Scene {
        context: Context::Viewer,
        book,
        at: Duration::from_millis(at_ms),
    }
}

fn typing(at_ms: u64) -> Scene {
    Scene {
        context: Context::TextInput,
        ..scene(RTL, at_ms)
    }
}

fn chord(text: &str) -> Chord {
    text.parse().unwrap()
}

fn none() -> Modifiers {
    Modifiers::default()
}

/// A pointer move, and the pan the default move drag makes of it, if any.
/// Whatever else the move produced is dropped.
fn drag_pan(
    input: &mut InputRouter,
    context: Context,
    at: Point,
    modifiers: Modifiers,
    pressed: Option<Button>,
) -> Option<Point> {
    input.pointer_moved(context, at, modifiers, pressed);
    input
        .take_drag_events()
        .into_iter()
        .find(|event| event.action == DragActionId::Move && event.continues())
        .map(|event| event.delta)
}

fn run(outcome: Outcome) -> (CommandId, Option<Argument>, u32) {
    match outcome {
        Outcome::Run { invocation, times } => (invocation.id(), invocation.argument(), times),
        other => panic!("expected a command, got {other:?}"),
    }
}

fn id(outcome: Outcome) -> CommandId {
    run(outcome).0
}

fn dispatched(outcome: Outcome) -> Invocation {
    match outcome {
        Outcome::Run { invocation, .. } => invocation,
        other => panic!("expected a command, got {other:?}"),
    }
}

/// A click: press and release in place.
fn click(router: &mut InputRouter, scene: Scene, button: Button) -> Outcome {
    let pressed = router.press(scene, button, ORIGIN, none(), 1);
    assert_eq!(pressed, Outcome::Unbound, "a first press runs nothing");
    router.release(scene, button, none())
}

/// A book with `pages` pages open on `current`, where each end stops a turn.
fn book_at(order: ReadOrder, current: usize, pages: usize) -> ReaderState {
    let mut book = BookState {
        page_count: pages,
        can_turn_next: current + 1 < pages,
        can_turn_previous: current > 0,
        ..BookState::default()
    };
    book.settings.read_order = order;
    ReaderState {
        book: Some(book),
        window: Some(WindowState::default()),
        ..ReaderState::default()
    }
}

fn slot(command: CommandId) -> Slot {
    Slot {
        command,
        variant: 0,
    }
}

fn bind(text: &str, argument: Option<Argument>) -> Assignment {
    Assignment {
        trigger: text.parse::<Trigger>().unwrap(),
        argument,
    }
}

#[test]
fn reader_bindings_distinguish_physical_and_logical_turns_in_both_directions() {
    // The arrows always turn towards their edge of the screen, in every
    // preset and for a book in either direction.
    for preset in Preset::ALL {
        for book in [RTL, LTR] {
            let mut input = router(preset);
            let left = dispatched(input.key(scene(book, 0), chord("Left"), false));
            let right = dispatched(input.key(scene(book, 0), chord("Right"), false));
            assert_eq!((left.id(), left.argument()), (CommandId::PageLeft, None));
            assert_eq!((right.id(), right.argument()), (CommandId::PageRight, None));
        }
    }

    // The same arrow is forward in a right-to-left book and back in a
    // left-to-right one, which is what the page boundary then shows.
    let mut input = router(Preset::default());
    let left = dispatched(input.key(scene(RTL, 0), chord("Left"), false));
    let right = dispatched(input.key(scene(RTL, 0), chord("Right"), false));
    assert!(TurnDirection::Left.is_forward(RTL) && !TurnDirection::Left.is_forward(LTR));
    let first_of_rtl = book_at(RTL, 0, 3);
    let last_of_rtl = book_at(RTL, 2, 3);
    let first_of_ltr = book_at(LTR, 0, 3);
    let last_of_ltr = book_at(LTR, 2, 3);
    assert_eq!(left.enabled(&first_of_rtl), Ok(()), "Left goes on in RTL");
    assert_eq!(
        right.enabled(&first_of_rtl),
        Err(DisabledReason::PageBoundary),
        "Right has nowhere to go from the first page of an RTL book"
    );
    assert_eq!(right.enabled(&last_of_rtl), Ok(()));
    assert_eq!(
        left.enabled(&last_of_rtl),
        Err(DisabledReason::PageBoundary)
    );
    assert_eq!(right.enabled(&first_of_ltr), Ok(()), "Right goes on in LTR");
    assert_eq!(
        left.enabled(&first_of_ltr),
        Err(DisabledReason::PageBoundary)
    );
    assert_eq!(left.enabled(&last_of_ltr), Ok(()));

    // The logical commands follow the preset's buttons and then the book. A
    // preset names its forward button for the order it assumes. TypeB turns
    // with the wheel and binds no button.
    for (preset, forward) in [
        (
            preset(InputScheme::TypeA, PageReadOrder::RightToLeft),
            Button::Left,
        ),
        (
            preset(InputScheme::TypeA, PageReadOrder::LeftToRight),
            Button::Right,
        ),
        (
            preset(InputScheme::TypeC, PageReadOrder::RightToLeft),
            Button::Left,
        ),
        (
            preset(InputScheme::TypeC, PageReadOrder::LeftToRight),
            Button::Right,
        ),
    ] {
        let backward = if forward == Button::Left {
            Button::Right
        } else {
            Button::Left
        };
        for book in [RTL, LTR] {
            let mut input = router(preset);
            // A book read the way the preset assumes runs the commands as
            // bound. Any other book runs their partners.
            let (ahead, behind) = if book == preset.order.read_order() {
                (CommandId::NextPage, CommandId::PreviousPage)
            } else {
                (CommandId::PreviousPage, CommandId::NextPage)
            };
            assert_eq!(
                id(click(&mut input, scene(book, 0), forward)),
                ahead,
                "{preset:?} {book:?} {forward:?}"
            );
            assert_eq!(
                id(click(&mut input, scene(book, 0), backward)),
                behind,
                "{preset:?} {book:?} {backward:?}"
            );
        }
    }
    let mut wheel_scheme = router(preset(InputScheme::TypeB, PageReadOrder::RightToLeft));
    assert_eq!(
        click(&mut wheel_scheme, scene(RTL, 0), Button::Left),
        Outcome::Unbound,
        "TypeB binds no click"
    );

    // With the setting off, nothing reverses and the clicks run as bound.
    let mut fixed = configured(InputSettings {
        reverse_page_move: false,
        ..InputSettings::default()
    });
    assert_eq!(
        id(click(&mut fixed, scene(LTR, 0), Button::Left)),
        CommandId::NextPage
    );
    assert_eq!(
        id(click(&mut fixed, scene(LTR, 0), Button::Right)),
        CommandId::PreviousPage
    );

    // First and last are named by the screen edge, so a book that reads the
    // other way swaps them, while Home and End name the ends of the book.
    let mut input = router(Preset::default());
    for (book, ctrl_right, ctrl_left) in [
        (RTL, CommandId::FirstPage, CommandId::LastPage),
        (LTR, CommandId::LastPage, CommandId::FirstPage),
    ] {
        let at = scene(book, 0);
        assert_eq!(id(input.key(at, chord("Ctrl+Right"), false)), ctrl_right);
        assert_eq!(id(input.key(at, chord("Ctrl+Left"), false)), ctrl_left);
        let home = run(input.key(at, chord("Home"), false));
        let end = run(input.key(at, chord("End"), false));
        assert_eq!(home.0, CommandId::FirstPage);
        assert_eq!(end.0, CommandId::LastPage);
        assert_eq!(home.1, Some(Argument::Reversible(false)), "never reversed");
    }
    // The left-to-right preset gives each edge to the other end of the book.
    let mut ltr_preset = router(preset(InputScheme::TypeA, PageReadOrder::LeftToRight));
    let at = scene(LTR, 0);
    assert_eq!(
        id(ltr_preset.key(at, chord("Ctrl+Left"), false)),
        CommandId::FirstPage
    );
    assert_eq!(
        id(ltr_preset.key(at, chord("Ctrl+Right"), false)),
        CommandId::LastPage
    );
    assert_eq!(
        id(ltr_preset.key(at, chord("Home"), false)),
        CommandId::FirstPage
    );
    assert_eq!(
        id(ltr_preset.key(at, chord("End"), false)),
        CommandId::LastPage
    );

    // A held arrow keeps turning. A held jump runs once.
    let at = scene(RTL, 0);
    assert_eq!(id(input.key(at, chord("Left"), true)), CommandId::PageLeft);
    assert_eq!(input.key(at, chord("Home"), true), Outcome::Held);
    assert_eq!(input.key(at, chord("Ctrl+Right"), true), Outcome::Held);
    assert_eq!(input.key(at, chord("x"), true), Outcome::Unbound);

    // Sparse overrides replace a slot and leave the rest of the preset alone.
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        slot(CommandId::NextPage),
        vec![
            bind("N", None),
            bind("M", Some(Argument::Reversible(false))),
        ],
    );
    overrides.set(slot(CommandId::PageLeft), vec![bind("Q", None)]);
    overrides.unbind(slot(CommandId::PreviousPage));
    let mut custom = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    // N is logical and reverses in a book that reads the other way. M never does.
    assert_eq!(
        id(custom.key(scene(RTL, 0), chord("n"), false)),
        CommandId::NextPage
    );
    assert_eq!(
        id(custom.key(scene(LTR, 0), chord("n"), false)),
        CommandId::PreviousPage
    );
    assert_eq!(
        id(custom.key(scene(LTR, 0), chord("m"), false)),
        CommandId::NextPage
    );
    // Q is physical.
    assert_eq!(
        id(custom.key(scene(LTR, 0), chord("q"), false)),
        CommandId::PageLeft
    );
    // The replaced and unbound defaults are gone and the others remain.
    assert_eq!(
        custom.key(scene(RTL, 0), chord("Left"), false),
        Outcome::Unbound
    );
    assert_eq!(
        click(&mut custom, scene(RTL, 0), Button::Left),
        Outcome::Unbound
    );
    assert_eq!(
        click(&mut custom, scene(RTL, 0), Button::Right),
        Outcome::Unbound
    );
    assert_eq!(
        id(custom.key(scene(RTL, 0), chord("Right"), false)),
        CommandId::PageRight
    );
    assert_eq!(
        id(custom.key(scene(RTL, 0), chord("Home"), false)),
        CommandId::FirstPage
    );
    assert!(custom.keymap().conflicts().is_empty());

    // Reconfiguring applies another preset at once and keeps the overrides.
    let mut switched = router(Preset::default());
    let ltr = InputSettings {
        preset: preset(InputScheme::TypeA, PageReadOrder::LeftToRight),
        ..InputSettings::default()
    };
    switched
        .reconfigure(ltr, &Overrides::new(ltr.preset))
        .unwrap();
    assert_eq!(switched.settings().preset, ltr.preset);
    assert_eq!(
        id(click(&mut switched, scene(LTR, 0), Button::Right)),
        CommandId::NextPage
    );
}

#[test]
fn wheel_turns_respect_axis_reverse_limits_and_focused_text() {
    // The vertical wheel scrolls, then turns, towards the page it points at.
    // Reversal is off for it by default, so a book in the other direction
    // keeps the wheel's own meaning.
    let mut input = router(Preset::default());
    let down = run(input.wheel(scene(LTR, 0), none(), false, -NOTCH));
    let up = run(input.wheel(scene(LTR, 10), none(), false, NOTCH));
    assert_eq!((down.0, down.2), (CommandId::NextScrollPage, 1));
    assert_eq!((up.0, up.2), (CommandId::PreviousScrollPage, 1));
    assert!(matches!(down.1, Some(Argument::ScrollPage(page)) if page.reversible));
    // Three notches in one event run three times, up to the cap.
    assert_eq!(
        run(input.wheel(scene(RTL, 20), none(), false, -3.0 * NOTCH)).2,
        3
    );
    assert_eq!(
        run(input.wheel(scene(RTL, 30), none(), false, -40.0 * NOTCH)).2,
        8
    );
    // Half a notch is a handled wheel that has not run anything yet.
    let half = run(input.wheel(scene(RTL, 2000), none(), false, -60.0));
    assert_eq!((half.0, half.2), (CommandId::NextScrollPage, 0));
    assert_eq!(
        run(input.wheel(scene(RTL, 2100), none(), false, -60.0)).2,
        1
    );
    // A remainder older than a second decays.
    run(input.wheel(scene(RTL, 3000), none(), false, -100.0));
    assert_eq!(
        run(input.wheel(scene(RTL, 4500), none(), false, -100.0)).2,
        0
    );

    // With the vertical setting on, a book that reads the other way swaps it.
    let mut reversing = configured(InputSettings {
        reverse_page_move_wheel: true,
        ..InputSettings::default()
    });
    assert_eq!(
        id(reversing.wheel(scene(LTR, 0), none(), false, -NOTCH)),
        CommandId::PreviousScrollPage
    );
    assert_eq!(
        id(reversing.wheel(scene(RTL, 10), none(), false, -NOTCH)),
        CommandId::NextScrollPage
    );

    // TypeB turns pages with the wheel, and TypeC pans with it.
    let mut turning = router(preset(InputScheme::TypeB, PageReadOrder::RightToLeft));
    assert_eq!(
        id(turning.wheel(scene(RTL, 0), none(), false, -NOTCH)),
        CommandId::NextPage
    );
    assert_eq!(
        id(turning.wheel(scene(RTL, 10), none(), false, NOTCH)),
        CommandId::PreviousPage
    );
    let mut panning = router(preset(InputScheme::TypeC, PageReadOrder::RightToLeft));
    let pan = run(panning.wheel(scene(RTL, 0), none(), false, NOTCH));
    assert_eq!(pan.0, CommandId::PanView);
    assert!(matches!(
        pan.1,
        Some(Argument::Pan {
            direction: lt_command::Direction::Up,
            ..
        })
    ));

    // Nothing is bound to the tilt wheel by default; a user binds it.
    assert_eq!(
        input.wheel(scene(RTL, 0), none(), true, NOTCH),
        Outcome::Unbound
    );
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(slot(CommandId::NextPage), vec![bind("WheelRight", None)]);
    overrides.set(slot(CommandId::PreviousPage), vec![bind("WheelLeft", None)]);
    let mut tilt = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    // The tilt reverses by default, unlike the vertical wheel.
    assert_eq!(
        id(tilt.wheel(scene(RTL, 0), none(), true, NOTCH)),
        CommandId::NextPage
    );
    assert_eq!(
        id(tilt.wheel(scene(RTL, 10), none(), true, -NOTCH)),
        CommandId::PreviousPage
    );
    assert_eq!(
        id(tilt.wheel(scene(LTR, 20), none(), true, NOTCH)),
        CommandId::PreviousPage
    );
    // One tilt is one command, however far it reports; two events in the same
    // millisecond are one tilt.
    assert_eq!(
        run(tilt.wheel(scene(RTL, 1000), none(), true, 5.0 * NOTCH)).2,
        1
    );
    assert_eq!(run(tilt.wheel(scene(RTL, 1000), none(), true, NOTCH)).2, 0);
    assert_eq!(run(tilt.wheel(scene(RTL, 1001), none(), true, NOTCH)).2, 1);
    // A stepless wheel can opt out, and then every notch runs.
    let mut stepless = InputRouter::new(
        InputSettings {
            horizontal_wheel_limited_once: false,
            ..InputSettings::default()
        },
        &overrides,
    )
    .unwrap();
    assert_eq!(
        run(stepless.wheel(scene(RTL, 0), none(), true, 4.0 * NOTCH)).2,
        4
    );
    // Tilt input decays like the vertical wheel, and the two axes count apart.
    let mut decay = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    assert_eq!(run(decay.wheel(scene(RTL, 0), none(), true, 90.0)).2, 0);
    assert_eq!(
        run(decay.wheel(scene(RTL, 2000), none(), true, 90.0)).2,
        0,
        "decayed"
    );
    assert_eq!(run(decay.wheel(scene(RTL, 2100), none(), true, 90.0)).2, 1);
    assert_eq!(
        run(input.wheel(scene(RTL, 9000), none(), false, -90.0)).2,
        0
    );
    // The reversal settings are independent per axis.
    let mut axes = InputRouter::new(
        InputSettings {
            reverse_page_move_horizontal_wheel: false,
            reverse_page_move_wheel: true,
            ..InputSettings::default()
        },
        &overrides,
    )
    .unwrap();
    assert_eq!(
        id(axes.wheel(scene(LTR, 0), none(), true, NOTCH)),
        CommandId::NextPage
    );
    assert_eq!(
        id(axes.wheel(scene(LTR, 10), none(), false, -NOTCH)),
        CommandId::PreviousScrollPage
    );
    assert_eq!(
        axes.wheel(scene(LTR, 20), none(), false, 0.0),
        Outcome::Unbound
    );

    // Mouse chords. A click with no wheel and no drag runs on release.
    let mut input = router(Preset::default());
    let at = scene(RTL, 0);
    assert_eq!(
        id(click(&mut input, at, Button::Right)),
        CommandId::PreviousPage
    );
    // Holding the right button while the wheel zooms zooms, and releasing it
    // does not also turn the page.
    assert_eq!(
        input.press(at, Button::Right, ORIGIN, none(), 1),
        Outcome::Unbound
    );
    let zoom = run(input.wheel(scene(RTL, 10), none(), false, NOTCH));
    assert_eq!((zoom.0, zoom.2), (CommandId::ZoomIn, 1));
    let zoom_out = run(input.wheel(scene(RTL, 20), none(), false, -2.0 * NOTCH));
    assert_eq!((zoom_out.0, zoom_out.2), (CommandId::ZoomOut, 2));
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);
    // The next click is fresh.
    assert_eq!(
        id(click(&mut input, at, Button::Right)),
        CommandId::PreviousPage
    );
    // Dragging runs the default move and spends the click.
    input.press(at, Button::Left, ORIGIN, none(), 1);
    let far = Point { x: 80.0, y: 50.0 };
    assert_eq!(
        drag_pan(&mut input, at.context, far, none(), Some(Button::Left)),
        Some(Point { x: 30.0, y: 0.0 })
    );
    assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);
    // Left button and wheel is the stretch cycle, and also spends the click.
    input.press(at, Button::Left, ORIGIN, none(), 1);
    assert_eq!(
        id(input.wheel(scene(RTL, 30), none(), false, -NOTCH)),
        CommandId::CycleStretch
    );
    assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);
    // A wheel nothing is bound to leaves the click alone.
    input.press(at, Button::Right, ORIGIN, none(), 1);
    let ctrl = Modifiers {
        ctrl: true,
        ..none()
    };
    assert_eq!(
        input.wheel(scene(RTL, 40), ctrl, false, NOTCH),
        Outcome::Unbound
    );
    assert_eq!(
        id(input.release(at, Button::Right, none())),
        CommandId::PreviousPage
    );
    // Bindings match exactly: Shift on a click is another trigger.
    let shift = Modifiers {
        shift: true,
        ..none()
    };
    input.press(at, Button::Left, ORIGIN, shift, 1);
    assert_eq!(input.release(at, Button::Left, shift), Outcome::Unbound);
    // The chord of both buttons clicks once, as another trigger, unbound.
    input.press(at, Button::Left, ORIGIN, none(), 1);
    input.press(at, Button::Right, ORIGIN, none(), 1);
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);
    assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);
    // A release that began elsewhere is no click, and a lost window forgets
    // the buttons.
    assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);
    input.press(at, Button::Left, ORIGIN, none(), 1);
    input.release_elsewhere(at, Button::Left);
    assert!(input.held().is_empty());
    input.press(at, Button::Right, ORIGIN, none(), 1);
    input.reset();
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);
    // A double click has no default, so rapid clicks all turn pages.
    assert_eq!(id(click(&mut input, at, Button::Left)), CommandId::NextPage);
    assert_eq!(
        input.press(at, Button::Left, ORIGIN, none(), 2),
        Outcome::Unbound
    );
    assert_eq!(
        id(input.release(at, Button::Left, none())),
        CommandId::NextPage
    );
    // A bound double click runs on the press, and its release is spent.
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        slot(CommandId::BookmarkToggle),
        vec![bind("LeftDoubleClick", None)],
    );
    let mut double = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    assert_eq!(
        id(click(&mut double, at, Button::Left)),
        CommandId::NextPage
    );
    assert_eq!(
        id(double.press(at, Button::Left, ORIGIN, none(), 2)),
        CommandId::BookmarkToggle
    );
    assert_eq!(double.release(at, Button::Left, none()), Outcome::Unbound);

    // A focused text field owns typing, navigation and the mouse.
    let mut input = router(Preset::default());
    for text in [
        "a",
        "Space",
        "Left",
        "Right",
        "Home",
        "End",
        "Ctrl+Right",
        "Ctrl+a",
        "Backspace",
    ] {
        assert_eq!(
            input.key(typing(0), chord(text), false),
            Outcome::Captured,
            "{text}"
        );
        assert_eq!(
            input.key(typing(0), chord(text), true),
            Outcome::Captured,
            "{text}"
        );
    }
    assert_eq!(
        input.press(typing(0), Button::Left, ORIGIN, none(), 1),
        Outcome::Captured
    );
    assert_eq!(
        input.release(typing(0), Button::Left, none()),
        Outcome::Captured
    );
    assert_eq!(
        input.wheel(typing(0), none(), false, -NOTCH),
        Outcome::Captured
    );
    assert_eq!(
        input.wheel(typing(0), none(), true, -NOTCH),
        Outcome::Captured
    );
    // The wheel it captured counted for nothing, and the click it captured is
    // not pending when focus returns to the page.
    assert_eq!(run(input.wheel(scene(RTL, 10), none(), false, -60.0)).2, 0);
    assert_eq!(
        input.release(scene(RTL, 20), Button::Left, none()),
        Outcome::Unbound
    );
    assert_eq!(
        id(input.key(scene(RTL, 30), chord("Left"), false)),
        CommandId::PageLeft
    );
    // Application commands still reach past a field, on a chord that is not
    // typing or moving the caret.
    assert_eq!(
        id(input.key(typing(0), chord("Ctrl+OemComma"), false)),
        CommandId::OpenSettings
    );
    assert_eq!(
        input.key(typing(0), chord("Ctrl+o"), false),
        Outcome::Captured
    );
    assert_eq!(
        input.key(typing(0), chord("Ctrl+OemComma"), true),
        Outcome::Held,
        "a held application chord runs once"
    );
    assert!(Outcome::Captured.consumed() && !Outcome::Unbound.consumed());

    // Access keys: off, an unbound Alt chord is consumed so the window system
    // does not act on it. Bound chords and Alt+F4 are never touched.
    let alt = |text: &str| chord(&format!("Alt+{text}"));
    let mut guarded = configured(InputSettings {
        access_key_enabled: false,
        ..InputSettings::default()
    });
    assert_eq!(
        guarded.key(scene(RTL, 0), alt("x"), false),
        Outcome::AccessKey
    );
    assert_eq!(
        guarded.key(scene(RTL, 0), alt("f"), true),
        Outcome::AccessKey
    );
    assert_eq!(
        id(guarded.key(scene(RTL, 0), alt("Up"), false)),
        CommandId::ParentBook
    );
    assert_eq!(
        guarded.key(scene(RTL, 0), alt("F4"), false),
        Outcome::Unbound
    );
    assert_eq!(
        guarded.key(scene(RTL, 0), chord("Ctrl+Alt+x"), false),
        Outcome::Unbound
    );
    assert_eq!(
        guarded.key(scene(RTL, 0), chord("Alt+Shift+x"), false),
        Outcome::Unbound
    );
    let mut open = router(Preset::default());
    assert_eq!(open.key(scene(RTL, 0), alt("x"), false), Outcome::Unbound);
}

#[test]
fn drag_pan_replays_only_for_the_plain_left_button_in_the_viewer() {
    let at = scene(RTL, 0);
    let mut input = router(Preset::default());
    let origin = Point::default();
    let shift = Modifiers {
        shift: true,
        ..none()
    };
    let loupe = Context::ViewerLoupe {
        wheel_scaling: true,
    };
    let threshold = Point { x: 5.0, y: -5.0 };
    let first = Point { x: 4.0, y: -6.0 };
    let second = Point { x: 2.0, y: -7.0 };

    input.press(at, Button::Left, origin, none(), 1);
    assert_eq!(
        drag_pan(
            &mut input,
            at.context,
            threshold,
            none(),
            Some(Button::Left)
        ),
        None
    );
    assert_eq!(
        drag_pan(&mut input, at.context, first, none(), Some(Button::Left)),
        Some(first)
    );
    assert_eq!(
        drag_pan(&mut input, at.context, second, none(), Some(Button::Left)),
        Some(Point { x: -2.0, y: -1.0 }),
    );
    assert_eq!(
        id(input.wheel(at, none(), false, -NOTCH)),
        CommandId::CycleStretch
    );
    assert_eq!(
        drag_pan(&mut input, at.context, first, none(), Some(Button::Left)),
        None
    );
    assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);

    // Replacing a frame ends a drag while keeping the button held.
    input.press(at, Button::Left, origin, none(), 1);
    assert_eq!(
        drag_pan(&mut input, at.context, first, none(), Some(Button::Left)),
        Some(first)
    );
    input.cancel_drag();
    assert!(input.held().contains(Button::Left));
    assert_eq!(
        drag_pan(&mut input, at.context, second, none(), Some(Button::Left)),
        None
    );
    assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);

    for (context, modifiers, pressed, other_held) in [
        (loupe, none(), Some(Button::Left), false),
        (Context::TextInput, none(), Some(Button::Left), false),
        (at.context, shift, Some(Button::Left), false),
        (at.context, none(), None, false),
        (at.context, none(), Some(Button::Left), true),
    ] {
        input.press(at, Button::Left, origin, none(), 1);
        if other_held {
            input.press(at, Button::Right, origin, none(), 1);
        }
        assert_eq!(
            drag_pan(&mut input, context, first, modifiers, pressed),
            None
        );
        // The same modifiers keep the same action, which is not a pan.
        assert_eq!(
            drag_pan(
                &mut input,
                at.context,
                second,
                modifiers,
                Some(Button::Left)
            ),
            None
        );
        assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);
        input.reset();
    }

    input.press(at, Button::Right, origin, none(), 1);
    assert_eq!(
        drag_pan(&mut input, at.context, first, none(), Some(Button::Right)),
        None
    );
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);
}

#[test]
fn a_move_with_no_button_ends_a_stale_press_and_preserves_a_waiting_key_sequence() {
    let at = scene(RTL, 0);
    let mut input = router(Preset::default());
    input.press(at, Button::Left, ORIGIN, none(), 1);
    assert!(matches!(
        input.key(at, chord("Ctrl+K"), false),
        Outcome::Pending(_)
    ));
    let pending = input.pending();

    assert_eq!(drag_pan(&mut input, at.context, ORIGIN, none(), None), None);
    assert_eq!(input.pending(), pending);
    assert!(
        input.held().is_empty(),
        "the platform reports no button held"
    );
    assert_eq!(input.release(at, Button::Left, none()), Outcome::Unbound);
    assert_eq!(
        id(input.wheel(at, none(), false, -NOTCH)),
        CommandId::NextScrollPage
    );
}

#[test]
fn a_live_right_drag_uses_the_gesture_threshold_and_preset_reversal() {
    use InputScheme::{TypeA, TypeB, TypeC};
    use PageReadOrder::{LeftToRight, RightToLeft};

    let at = scene(RTL, 0);
    let mut input = router(Preset::default());
    for (distance, expected) in [(5.0, Some(CommandId::PreviousPage)), (29.0, None)] {
        input.press(at, Button::Right, ORIGIN, none(), 1);
        drag_pan(
            &mut input,
            at.context,
            Point {
                x: ORIGIN.x - distance,
                ..ORIGIN
            },
            none(),
            Some(Button::Right),
        );
        let outcome = input.release(at, Button::Right, none());
        if let Some(command) = expected {
            assert_eq!(id(outcome), command);
        } else {
            assert_eq!(outcome, Outcome::Unbound);
        }
    }
    for (scheme, order, book, expected) in [
        (TypeA, RightToLeft, RTL, CommandId::NextPage),
        (TypeA, RightToLeft, LTR, CommandId::PreviousPage),
        (TypeB, LeftToRight, LTR, CommandId::PreviousPage),
        (TypeC, LeftToRight, RTL, CommandId::NextPage),
    ] {
        let mut input = router(preset(scheme, order));
        let at = scene(book, 0);
        input.press(at, Button::Right, ORIGIN, none(), 1);
        for distance in [18.0, 30.0, 60.0] {
            drag_pan(
                &mut input,
                at.context,
                Point {
                    x: ORIGIN.x - distance,
                    ..ORIGIN
                },
                none(),
                Some(Button::Right),
            );
        }
        assert_eq!(
            run(input.release(at, Button::Right, none())),
            (expected, Some(Argument::Reversible(true)), 1)
        );
    }
}

const LEFT_STROKE_END: Point = Point { x: 10.0, ..ORIGIN };

fn draw_left(input: &mut InputRouter, scene: Scene) {
    assert_eq!(
        input.press(scene, Button::Right, ORIGIN, none(), 1),
        Outcome::Unbound
    );
    assert_eq!(
        drag_pan(
            input,
            scene.context,
            LEFT_STROKE_END,
            none(),
            Some(Button::Right)
        ),
        None
    );
}

#[test]
fn a_press_inside_a_drawn_gesture_finishes_it_and_spends_both_releases() {
    let at = scene(RTL, 0);
    let mut overrides = Overrides::default();
    overrides.set(
        slot(CommandId::BookmarkToggle),
        vec![bind("RightButton+LeftClick", None)],
    );
    let mut input = InputRouter::new(InputSettings::default(), &overrides).unwrap();

    // Before any stroke, the same two buttons are an ordinary mouse chord.
    input.press(at, Button::Right, ORIGIN, none(), 1);
    assert_eq!(
        input.press(at, Button::Left, ORIGIN, none(), 1),
        Outcome::Unbound
    );
    assert_eq!(
        id(input.release(at, Button::Left, none())),
        CommandId::BookmarkToggle
    );
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);

    for button in [Button::Left, Button::Middle] {
        draw_left(&mut input, at);
        assert_eq!(
            input.press(at, button, LEFT_STROKE_END, none(), 1),
            Outcome::Cancelled
        );
        // LC has no preset binding, and a middle press cancels L outright.
        assert_eq!(input.release(at, button, none()), Outcome::Unbound);
        drag_pan(&mut input, at.context, ORIGIN, none(), Some(Button::Right));
        assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);
    }
    assert!(input.held().is_empty());
}

#[test]
fn only_a_bound_wheel_turn_spends_a_drawn_gesture() {
    let at = scene(RTL, 0);
    let mut input = router(Preset::default());
    draw_left(&mut input, at);
    assert_eq!(run(input.wheel(at, none(), false, NOTCH / 2.0)).2, 0);
    assert!(input.held().contains(Button::Right));
    drag_pan(&mut input, at.context, ORIGIN, none(), Some(Button::Right));
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);

    draw_left(&mut input, at);
    assert_eq!(input.wheel(at, none(), true, NOTCH), Outcome::Unbound);
    assert_eq!(
        id(input.release(at, Button::Right, none())),
        CommandId::NextPage
    );
}

#[test]
fn a_modified_drag_cannot_supply_a_later_unmodified_stroke() {
    let at = scene(RTL, 0);
    let ctrl = chord("Ctrl+a").modifiers;
    let mut overrides = Overrides::default();
    overrides.set(
        slot(CommandId::BookmarkToggle),
        vec![bind("Ctrl+RightClick", None)],
    );
    let mut input = InputRouter::new(InputSettings::default(), &overrides).unwrap();

    input.press(at, Button::Right, ORIGIN, none(), 1);
    drag_pan(
        &mut input,
        at.context,
        Point {
            x: ORIGIN.x + 100.0,
            ..ORIGIN
        },
        ctrl,
        Some(Button::Right),
    );
    drag_pan(
        &mut input,
        at.context,
        Point {
            x: ORIGIN.x + 99.0,
            ..ORIGIN
        },
        none(),
        Some(Button::Right),
    );
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);

    input.press(at, Button::Right, ORIGIN, none(), 1);
    drag_pan(
        &mut input,
        at.context,
        Point {
            x: ORIGIN.x + 4.0,
            ..ORIGIN
        },
        ctrl,
        Some(Button::Right),
    );
    assert_eq!(
        id(input.release(at, Button::Right, ctrl)),
        CommandId::BookmarkToggle
    );
}

#[test]
fn a_drag_without_a_stroke_or_a_scope_change_cannot_rearm_a_click_chord() {
    let at = scene(RTL, 0);
    let loupe = Scene {
        context: Context::ViewerLoupe {
            wheel_scaling: true,
        },
        ..at
    };
    let mut overrides = Overrides::default();
    overrides.set(
        slot(CommandId::BookmarkToggle),
        vec![
            bind("RightButton+LeftClick", None),
            bind("RightButton+LeftDoubleClick", None),
        ],
    );
    let mut input = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    for (end, second_press, expected) in [
        (
            Point {
                x: ORIGIN.x + 6.0,
                ..ORIGIN
            },
            at,
            Outcome::Unbound,
        ),
        (
            Point {
                x: ORIGIN.x + 40.0,
                y: ORIGIN.y + 40.0,
            },
            at,
            Outcome::Unbound,
        ),
        (LEFT_STROKE_END, loupe, Outcome::Cancelled),
    ] {
        for count in [1, 2] {
            input.press(at, Button::Right, ORIGIN, none(), 1);
            drag_pan(&mut input, at.context, end, none(), Some(Button::Right));
            assert!(input.captures_mouse_press());
            assert_eq!(
                input.press(second_press, Button::Left, end, none(), count),
                expected
            );
            assert_eq!(
                input.release(second_press, Button::Left, none()),
                Outcome::Unbound
            );
            assert_eq!(
                input.release(second_press, Button::Right, none()),
                Outcome::Unbound
            );
            assert!(input.held().is_empty());
        }
    }
}

#[test]
fn a_right_then_left_click_with_no_drag_still_runs_its_click_chord() {
    // The default window move is the same two buttons, but it needs a drag:
    // a press and release in place is still `RightButton+LeftClick`.
    let at = scene(RTL, 0);
    let mut overrides = Overrides::default();
    overrides.set(
        slot(CommandId::BookmarkToggle),
        vec![bind("RightButton+LeftClick", None)],
    );
    let mut input = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    input.press(at, Button::Right, ORIGIN, none(), 1);
    assert_eq!(
        input.press(at, Button::Left, ORIGIN, none(), 1),
        Outcome::Unbound
    );
    assert_eq!(
        id(input.release(at, Button::Left, none())),
        CommandId::BookmarkToggle
    );
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);
    assert_eq!(input.take_drag_events(), []);
}

#[test]
fn live_gestures_follow_the_viewer_scope_and_cancel_with_lost_buttons() {
    let at = scene(RTL, 0);
    let mut input = router(Preset::default());
    let ctrl = chord("Ctrl+a").modifiers;
    let loupe = Scene {
        context: Context::ViewerLoupe {
            wheel_scaling: true,
        },
        ..at
    };
    for (scope, modifiers, expected) in [
        (at, ctrl, Outcome::Unbound),
        (loupe, none(), Outcome::Unbound),
        (typing(0), none(), Outcome::Captured),
    ] {
        input.press(scope, Button::Right, ORIGIN, modifiers, 1);
        drag_pan(
            &mut input,
            scope.context,
            LEFT_STROKE_END,
            modifiers,
            Some(Button::Right),
        );
        assert_eq!(input.release(scope, Button::Right, modifiers), expected);
    }

    // An already drawn stroke still finishes if a key modifier changes.
    draw_left(&mut input, at);
    assert_eq!(
        id(input.release(at, Button::Right, ctrl)),
        CommandId::NextPage
    );

    draw_left(&mut input, at);
    input.reset();
    assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);

    for (context, pressed) in [
        (Context::Viewer, None),
        (Context::Viewer, Some(Button::Middle)),
        (Context::TextInput, Some(Button::Right)),
        (loupe.context, Some(Button::Right)),
    ] {
        draw_left(&mut input, at);
        drag_pan(&mut input, context, ORIGIN, none(), pressed);
        assert_eq!(input.release(at, Button::Right, none()), Outcome::Unbound);
    }
    assert_eq!(
        id(click(&mut input, at, Button::Right)),
        CommandId::PreviousPage
    );
}

#[test]
fn viewer_loupe_context_preempts_wheel_scaling_when_enabled() {
    let loupe = |book: ReadOrder, wheel_scaling: bool, at_ms: u64| Scene {
        context: Context::ViewerLoupe { wheel_scaling },
        book,
        at: Duration::from_millis(at_ms),
    };
    assert_eq!(Context::Viewer.scope(), "viewer");
    assert_eq!(
        Context::ViewerLoupe {
            wheel_scaling: true
        }
        .scope(),
        "viewer.loupe"
    );
    assert!(
        Context::ViewerLoupe {
            wheel_scaling: true
        }
        .in_viewer()
    );
    assert!(
        Context::ViewerLoupe {
            wheel_scaling: false
        }
        .in_loupe()
    );
    assert!(!Context::Viewer.in_loupe());

    // Across every preset (TypeA scroll, TypeB page-turn, TypeC pan), wheel up/down
    // in `viewer.loupe` with wheel scaling enabled emits LoupeScaleUp / LoupeScaleDown.
    for preset in Preset::ALL {
        let mut input = router(preset);
        let up = run(input.wheel(loupe(RTL, true, 10), none(), false, NOTCH));
        let down = run(input.wheel(loupe(RTL, true, 20), none(), false, -2.0 * NOTCH));
        assert_eq!((up.0, up.2), (CommandId::LoupeScaleUp, 1), "{preset:?}");
        assert_eq!(
            (down.0, down.2),
            (CommandId::LoupeScaleDown, 2),
            "{preset:?}"
        );
    }

    // While holding a mouse button (hold-to-zoom), vertical wheel still scales the
    // loupe instead of triggering RightButton+WheelUp (ZoomIn) or LeftButton+WheelDown
    // (CycleStretch), and cancels any pending click.
    let mut input = router(Preset::default());
    assert_eq!(
        input.press(loupe(RTL, true, 0), Button::Right, ORIGIN, none(), 1),
        Outcome::Unbound
    );
    assert_eq!(
        run(input.wheel(loupe(RTL, true, 10), none(), false, NOTCH)),
        (CommandId::LoupeScaleUp, None, 1)
    );
    assert_eq!(
        input.release(loupe(RTL, true, 20), Button::Right, none()),
        Outcome::Unbound,
        "wheel scaling cancelled the click"
    );
    assert_eq!(
        input.press(loupe(RTL, true, 30), Button::Left, ORIGIN, none(), 1),
        Outcome::Unbound
    );
    assert_eq!(
        run(input.wheel(loupe(RTL, true, 40), none(), false, -NOTCH)),
        (CommandId::LoupeScaleDown, None, 1)
    );
    assert_eq!(
        input.release(loupe(RTL, true, 50), Button::Left, none()),
        Outcome::Unbound
    );

    // Partial notches accumulate and are capped cleanly; zero / NaN are unbound.
    assert_eq!(
        run(input.wheel(loupe(RTL, true, 100), none(), false, 60.0)),
        (CommandId::LoupeScaleUp, None, 0)
    );
    assert_eq!(
        run(input.wheel(loupe(RTL, true, 120), none(), false, 60.0)),
        (CommandId::LoupeScaleUp, None, 1)
    );
    assert_eq!(
        run(input.wheel(loupe(RTL, true, 200), none(), false, 20.0 * NOTCH)).2,
        8
    );
    assert_eq!(
        input.wheel(loupe(RTL, true, 210), none(), false, 0.0),
        Outcome::Unbound
    );
    assert_eq!(
        input.wheel(loupe(RTL, true, 220), none(), false, f64::NAN),
        Outcome::Unbound
    );

    // With wheel scaling disabled, `viewer.loupe` falls back to normal wheel bindings.
    let mut type_b = router(preset(InputScheme::TypeB, PageReadOrder::RightToLeft));
    assert_eq!(
        id(type_b.wheel(loupe(RTL, false, 10), none(), false, -NOTCH)),
        CommandId::NextPage
    );
    assert_eq!(
        id(type_b.wheel(loupe(RTL, false, 20), none(), false, NOTCH)),
        CommandId::PreviousPage
    );

    // Horizontal tilt wheel continues to follow normal horizontal bindings.
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(slot(CommandId::NextPage), vec![bind("WheelRight", None)]);
    let mut tilt = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    assert_eq!(
        id(tilt.wheel(loupe(RTL, true, 10), none(), true, NOTCH)),
        CommandId::NextPage
    );

    // Explicit click cancellation disarms release without losing held-button tracking.
    let mut held = router(Preset::default());
    assert_eq!(
        held.press(scene(RTL, 0), Button::Left, ORIGIN, none(), 1),
        Outcome::Unbound
    );
    held.cancel_click();
    assert!(held.held().contains(Button::Left));
    assert_eq!(
        held.release(scene(RTL, 10), Button::Left, none()),
        Outcome::Unbound
    );
    assert!(held.held().is_empty());
}
