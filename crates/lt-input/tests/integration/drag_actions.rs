//! Drag actions through the public router: which button and modifier
//! combination starts which action, what spends the click, and every way a
//! drag ends. Each test replays pointer events and reads the drag events back.

use std::time::Duration;

use lt_command::{CommandId, InputSettings};
use lt_core::book_setting::ReadOrder;
use lt_input::{
    Button, Chord, Context, DragActionId, DragCancel, DragEvent, DragKey, DragKeymap, DragPhase,
    InputRouter, Modifiers, Outcome, Overrides, Scene, mouse::Point,
};

const ORIGIN: Point = Point { x: 100.0, y: 100.0 };

fn router() -> InputRouter {
    let settings = InputSettings::default();
    InputRouter::new(settings, &Overrides::new(settings.preset)).unwrap()
}

fn scene_in(context: Context) -> Scene {
    Scene {
        context,
        book: ReadOrder::RightToLeft,
        at: Duration::ZERO,
    }
}

fn scene() -> Scene {
    scene_in(Context::Viewer)
}

fn at(x: f64, y: f64) -> Point {
    Point { x, y }
}

fn mods(text: &str) -> Modifiers {
    let mut modifiers = Modifiers::default();
    for part in text.split('+').filter(|part| !part.is_empty()) {
        match part {
            "Ctrl" => modifiers.ctrl = true,
            "Alt" => modifiers.alt = true,
            "Shift" => modifiers.shift = true,
            other => panic!("{other}"),
        }
    }
    modifiers
}

fn key(text: &str) -> DragKey {
    text.parse().unwrap()
}

fn escape() -> Chord {
    "Escape".parse().unwrap()
}

/// Moves with `button` down, with no modifiers.
fn drag_to(router: &mut InputRouter, button: Button, point: Point) {
    router.pointer_moved(Context::Viewer, point, Modifiers::default(), Some(button));
}

fn phases(events: &[DragEvent]) -> Vec<DragPhase> {
    events.iter().map(|event| event.phase).collect()
}

/// Presses, drags past the threshold and returns the events.
fn start(modifiers: &str, button: Button) -> (InputRouter, Vec<DragEvent>) {
    let mut router = router();
    router.press(scene(), button, ORIGIN, mods(modifiers), 1);
    router.pointer_moved(
        Context::Viewer,
        at(130.0, 90.0),
        mods(modifiers),
        Some(button),
    );
    let events = router.take_drag_events();
    (router, events)
}

#[test]
fn each_default_key_starts_its_action_and_nothing_else_does() {
    for (modifiers, button, action) in [
        ("", Button::Left, Some(DragActionId::Move)),
        ("Shift", Button::Left, Some(DragActionId::Angle)),
        ("Ctrl", Button::Left, Some(DragActionId::ScaleSlider)),
        ("Alt", Button::Left, Some(DragActionId::FlipHorizontal)),
        // Not run yet, bound to nothing, or not exactly this combination.
        ("Ctrl+Shift", Button::Left, None),
        ("Ctrl+Alt", Button::Left, None),
        ("", Button::Middle, None),
        ("Ctrl", Button::Middle, None),
        ("Shift", Button::Right, None),
        ("", Button::Back, None),
    ] {
        let (router, events) = start(modifiers, button);
        match action {
            Some(action) => {
                assert_eq!(events.len(), 1, "{modifiers}+{button:?}");
                let event = events[0];
                assert_eq!(event.action, action, "{modifiers}+{button:?}");
                assert_eq!(event.phase, DragPhase::Start);
                assert_eq!(router.active_drag().map(|drag| drag.action), Some(action));
            }
            None => {
                assert!(events.is_empty(), "{modifiers}+{button:?}");
                assert_eq!(router.active_drag(), None);
            }
        }
    }
}

#[test]
fn the_start_reports_the_move_from_the_press_and_updates_the_move_since() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Left, at(104.0, 98.0));
    assert!(
        router.take_drag_events().is_empty(),
        "within the distance on both axes"
    );
    drag_to(&mut router, Button::Left, at(110.0, 98.0));
    drag_to(&mut router, Button::Left, at(112.0, 90.0));
    let events = router.take_drag_events();
    assert_eq!(
        events,
        [
            DragEvent {
                action: DragActionId::Move,
                phase: DragPhase::Start,
                origin: ORIGIN,
                at: at(110.0, 98.0),
                delta: at(10.0, -2.0),
            },
            DragEvent {
                action: DragActionId::Move,
                phase: DragPhase::Update,
                origin: ORIGIN,
                at: at(112.0, 90.0),
                delta: at(2.0, -8.0),
            },
        ]
    );
    assert!(events[0].continues() && events[1].continues());
    assert_eq!(router.take_drag_events(), [], "events are taken once");
    let active = router.active_drag().unwrap();
    assert_eq!(active.origin, ORIGIN);
    assert_eq!(active.last, at(112.0, 90.0));
}

#[test]
fn exactly_the_drag_distance_is_not_a_drag() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Left, at(105.0, 105.0));
    assert_eq!(router.active_drag(), None);
    drag_to(&mut router, Button::Left, at(105.0, 105.5));
    assert!(router.active_drag().is_some());
}

#[test]
fn a_finished_drag_spends_the_click_of_every_action() {
    for (modifiers, button) in [
        ("", Button::Left),
        ("Shift", Button::Left),
        ("Ctrl", Button::Left),
        ("Alt", Button::Left),
    ] {
        let (mut router, _) = start(modifiers, button);
        let outcome = router.release(scene(), button, mods(modifiers));
        assert_eq!(outcome, Outcome::Unbound, "{modifiers}+{button:?}");
        let events = router.take_drag_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].phase, DragPhase::End);
        assert_eq!(events[0].at, at(130.0, 90.0), "where the pointer last was");
        assert_eq!(events[0].delta, Point::default());
        assert_eq!(router.active_drag(), None);
        assert!(router.held().is_empty());
        // The next press is a fresh click.
        router.press(scene(), button, ORIGIN, mods(modifiers), 1);
        assert!(matches!(
            router.release(scene(), button, mods(modifiers)),
            Outcome::Unbound | Outcome::Run { .. }
        ));
        assert_eq!(router.take_drag_events(), []);
    }
}

#[test]
fn a_drag_that_runs_no_action_still_spends_the_click_without_events() {
    // Middle has no action, and neither does the right button with the
    // side buttons, which no drag action is bound to.
    for chord in [vec![Button::Middle], vec![Button::Right, Button::Back]] {
        let mut router = router();
        for button in &chord {
            router.press(scene(), *button, ORIGIN, Modifiers::default(), 1);
        }
        let last = *chord.last().unwrap();
        drag_to(&mut router, last, at(140.0, 100.0));
        assert_eq!(router.take_drag_events(), []);
        for button in chord.iter().rev() {
            assert_eq!(
                router.release(scene(), *button, Modifiers::default()),
                Outcome::Unbound,
                "{button:?} fires no click"
            );
        }
    }
}

#[test]
fn a_move_that_stays_a_click_fires_the_click_and_no_drag() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Left, at(103.0, 103.0));
    let outcome = router.release(scene(), Button::Left, Modifiers::default());
    let Outcome::Run { invocation, .. } = outcome else {
        panic!("a short move still clicks, got {outcome:?}");
    };
    assert_eq!(invocation.id(), CommandId::NextPage);
    assert_eq!(router.take_drag_events(), []);
}

#[test]
fn escape_cancels_the_drag_spends_its_repeats_and_the_release() {
    for (modifiers, button) in [
        ("", Button::Left),
        ("Shift", Button::Left),
        ("Ctrl", Button::Left),
        ("Alt", Button::Left),
    ] {
        let (mut router, _) = start(modifiers, button);
        drag_to(&mut router, button, at(150.0, 80.0));
        router.take_drag_events();
        assert_eq!(
            router.key(scene(), escape(), false),
            Outcome::Cancelled,
            "{modifiers}"
        );
        assert_eq!(router.key(scene(), escape(), true), Outcome::Held);
        let events = router.take_drag_events();
        assert_eq!(
            phases(&events),
            [DragPhase::Cancel(DragCancel::Escape)],
            "{modifiers}"
        );
        assert_eq!(events[0].at, at(150.0, 80.0));
        assert_eq!(router.active_drag(), None);
        // Moving on and releasing do nothing.
        drag_to(&mut router, button, at(170.0, 80.0));
        assert_eq!(
            router.release(scene(), button, mods(modifiers)),
            Outcome::Unbound
        );
        assert_eq!(router.take_drag_events(), []);
    }
}

#[test]
fn escape_without_a_drag_is_still_an_ordinary_key() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Left, at(102.0, 100.0));
    assert_ne!(router.key(scene(), escape(), false), Outcome::Cancelled);
    assert_eq!(router.take_drag_events(), []);
}

#[test]
fn losing_focus_ends_the_drag_and_forgets_the_buttons() {
    let (mut router, _) = start("Ctrl", Button::Left);
    router.reset();
    let events = router.take_drag_events();
    assert_eq!(
        phases(&events),
        [DragPhase::Cancel(DragCancel::Deactivated)]
    );
    assert_eq!(events[0].action, DragActionId::ScaleSlider);
    assert!(router.held().is_empty());
    assert_eq!(
        router.release(scene(), Button::Left, Modifiers::default()),
        Outcome::Unbound
    );
    // Resetting with no drag says nothing.
    router.reset();
    assert_eq!(router.take_drag_events(), []);
}

#[test]
fn a_text_field_overlay_or_loupe_taking_the_pointer_cancels_the_drag() {
    let loupe = Context::ViewerLoupe {
        wheel_scaling: true,
    };
    for context in [Context::TextInput, Context::Composing, loupe] {
        // Seen on the next move,
        let (mut router, _) = start("", Button::Left);
        router.pointer_moved(
            context,
            at(150.0, 90.0),
            Modifiers::default(),
            Some(Button::Left),
        );
        assert_eq!(
            phases(&router.take_drag_events()),
            [DragPhase::Cancel(DragCancel::Context)],
            "{context:?} move"
        );
        assert_eq!(router.active_drag(), None);
        drag_to(&mut router, Button::Left, at(160.0, 90.0));
        assert_eq!(router.take_drag_events(), [], "no new drag starts mid-hold");
        // by the reader's own check,
        let (mut router, _) = start("Alt", Button::Left);
        assert!(router.end_gesture_outside_viewer(context));
        assert_eq!(
            phases(&router.take_drag_events()),
            [DragPhase::Cancel(DragCancel::Context)],
            "{context:?} sync"
        );
        assert!(!router.end_gesture_outside_viewer(context));
        // or at the release.
        let (mut router, _) = start("Shift", Button::Left);
        let outcome = router.release(scene_in(context), Button::Left, mods("Shift"));
        assert_eq!(
            outcome,
            if context.in_text() {
                Outcome::Captured
            } else {
                Outcome::Unbound
            }
        );
        assert_eq!(
            phases(&router.take_drag_events()),
            [DragPhase::Cancel(DragCancel::Context)],
            "{context:?} release"
        );
    }
    // A press that arrives in a text field mid-drag ends it too.
    let (mut router, _) = start("", Button::Left);
    let typing = scene_in(Context::TextInput);
    assert_eq!(
        router.press(typing, Button::Left, ORIGIN, Modifiers::default(), 1),
        Outcome::Captured
    );
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Context)]
    );
    // The viewer is outside the check.
    let (mut router, _) = start("", Button::Left);
    assert!(!router.end_gesture_outside_viewer(Context::Viewer));
    assert!(router.active_drag().is_some());
}

#[test]
fn another_button_cancels_the_drag_and_is_spent_with_it() {
    let (mut router, _) = start("", Button::Left);
    let outcome = router.press(
        scene(),
        Button::Right,
        at(140.0, 90.0),
        Modifiers::default(),
        1,
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Button)]
    );
    assert_eq!(router.active_drag(), None);
    // Neither release fires a click or draws a gesture.
    assert_eq!(
        router.release(scene(), Button::Right, Modifiers::default()),
        Outcome::Unbound
    );
    assert_eq!(
        router.release(scene(), Button::Left, Modifiers::default()),
        Outcome::Unbound
    );
    assert_eq!(router.take_drag_events(), []);
    assert!(router.held().is_empty());
}

#[test]
fn a_command_a_replaced_frame_and_a_lost_release_each_end_the_drag_once() {
    let (mut router, _) = start("", Button::Left);
    router.cancel_click();
    router.cancel_click();
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Command)]
    );

    let (mut router, _) = start("Shift", Button::Left);
    router.cancel_drag();
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Replaced)]
    );
    assert!(
        router.held().contains(Button::Left),
        "the button stays down"
    );
    drag_to(&mut router, Button::Left, at(200.0, 90.0));
    assert_eq!(router.take_drag_events(), [], "the frame's drag is over");

    let (mut router, _) = start("Alt", Button::Left);
    router.pointer_moved(Context::Viewer, at(131.0, 90.0), Modifiers::default(), None);
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Lost)]
    );
    assert!(router.held().is_empty());

    // A wheel that runs a command takes the gesture from the buttons held.
    let (mut router, _) = start("", Button::Left);
    let wheel = router.wheel(scene(), Modifiers::default(), false, -120.0);
    assert!(matches!(wheel, Outcome::Run { .. }));
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Command)]
    );
}

#[test]
fn a_release_off_the_page_finishes_the_drag_where_it_was() {
    let (mut router, _) = start("Alt", Button::Left);
    drag_to(&mut router, Button::Left, at(190.0, 60.0));
    router.take_drag_events();
    router.release_elsewhere(scene(), Button::Left);
    let events = router.take_drag_events();
    assert_eq!(phases(&events), [DragPhase::End]);
    assert_eq!(events[0].at, at(190.0, 60.0));
    assert!(router.held().is_empty());
    // A button that never went down here ends nothing.
    let (mut router, _) = start("Alt", Button::Left);
    router.release_elsewhere(scene(), Button::Right);
    assert_eq!(router.take_drag_events(), []);
    assert!(router.active_drag().is_some());
}

fn move_with(router: &mut InputRouter, x: f64, y: f64, modifiers: &str, button: Button) {
    router.pointer_moved(Context::Viewer, at(x, y), mods(modifiers), Some(button));
}

#[test]
fn the_modifiers_at_the_crossing_pick_the_action() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    move_with(&mut router, 120.0, 100.0, "Shift", Button::Left);
    move_with(&mut router, 130.0, 100.0, "Shift", Button::Left);
    let events = router.take_drag_events();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|event| event.action == DragActionId::Angle)
    );
}

#[test]
fn changing_the_modifiers_mid_drag_hands_it_to_the_action_they_now_start() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    move_with(&mut router, 120.0, 100.0, "", Button::Left);
    move_with(&mut router, 130.0, 100.0, "Ctrl", Button::Left);
    move_with(&mut router, 150.0, 90.0, "Ctrl", Button::Left);
    move_with(&mut router, 160.0, 90.0, "", Button::Left);
    let events = router.take_drag_events();
    let steps: Vec<_> = events
        .iter()
        .map(|event| (event.action, event.phase))
        .collect();
    assert_eq!(
        steps,
        [
            (DragActionId::Move, DragPhase::Start),
            (DragActionId::Move, DragPhase::Cancel(DragCancel::Modifiers)),
            (DragActionId::ScaleSlider, DragPhase::Start),
            (DragActionId::ScaleSlider, DragPhase::Update),
            (
                DragActionId::ScaleSlider,
                DragPhase::Cancel(DragCancel::Modifiers)
            ),
            (DragActionId::Move, DragPhase::Start),
        ]
    );
    // The new drag starts where the pointer is, not at the press.
    assert_eq!(events[2].origin, at(130.0, 100.0));
    assert_eq!(events[2].delta, Point::default());
    assert_eq!(events[3].delta, at(20.0, -10.0));
    assert_eq!(events[5].origin, at(160.0, 90.0));
    assert!(!DragCancel::Modifiers.restores());
    // The release ends the drag that is running.
    router.release(scene(), Button::Left, Modifiers::default());
    let end = router.take_drag_events();
    assert_eq!(end.len(), 1);
    assert_eq!(
        (end[0].action, end[0].phase),
        (DragActionId::Move, DragPhase::End)
    );
}

#[test]
fn a_modifier_that_starts_nothing_pauses_the_drag_and_it_resumes_when_the_key_matches_again() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    move_with(&mut router, 120.0, 100.0, "", Button::Left);
    move_with(&mut router, 130.0, 100.0, "Ctrl+Shift", Button::Left);
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Start, DragPhase::Cancel(DragCancel::Modifiers)]
    );
    assert_eq!(router.active_drag(), None);
    move_with(&mut router, 150.0, 100.0, "Ctrl+Shift", Button::Left);
    assert_eq!(router.take_drag_events(), [], "nothing is bound to it");
    // Letting go of both modifiers starts the pan again from where the
    // pointer is, as NeeView resolves the key on the next move.
    move_with(&mut router, 160.0, 90.0, "", Button::Left);
    let events = router.take_drag_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].action, events[0].phase),
        (DragActionId::Move, DragPhase::Start)
    );
    assert_eq!(events[0].origin, at(160.0, 90.0));
    assert_eq!(events[0].delta, Point::default());
    move_with(&mut router, 170.0, 90.0, "", Button::Left);
    assert_eq!(router.take_drag_events()[0].delta, at(10.0, 0.0));
    // Another action's modifiers can take it up too, from a pause.
    move_with(&mut router, 170.0, 90.0, "Ctrl+Alt", Button::Left);
    router.take_drag_events();
    move_with(&mut router, 175.0, 90.0, "Ctrl", Button::Left);
    assert_eq!(
        router.take_drag_events()[0].action,
        DragActionId::ScaleSlider
    );
    assert_eq!(
        router.release(scene(), Button::Left, Modifiers::default()),
        Outcome::Unbound
    );
    assert_eq!(phases(&router.take_drag_events()), [DragPhase::End]);
}

#[test]
fn a_paused_drag_spends_the_click_and_ends_with_its_buttons_or_context() {
    let paused = || {
        let mut router = router();
        router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
        move_with(&mut router, 120.0, 100.0, "", Button::Left);
        move_with(&mut router, 130.0, 100.0, "Ctrl+Shift", Button::Left);
        router.take_drag_events();
        router
    };
    // Released while paused: no click, and the next press is fresh.
    let mut router = paused();
    assert_eq!(
        router.release(scene(), Button::Left, Modifiers::default()),
        Outcome::Unbound
    );
    move_with(&mut router, 190.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
    // A context that takes the pointer ends the pause for good.
    let mut router = paused();
    router.pointer_moved(
        Context::TextInput,
        at(140.0, 100.0),
        Modifiers::default(),
        Some(Button::Left),
    );
    move_with(&mut router, 150.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
    // So does another button, and losing focus.
    let mut router = paused();
    router.press(
        scene(),
        Button::Right,
        at(140.0, 100.0),
        Modifiers::default(),
        1,
    );
    move_with(&mut router, 150.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
    let mut router = paused();
    router.reset();
    move_with(&mut router, 150.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
}

#[test]
fn a_gesture_bound_with_a_modifier_keeps_drawing_while_the_modifier_is_held() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::Gesture, key("Ctrl+RightButton"));
    let mut router = router();
    router.set_drag_keymap(keys);
    // Pressed without Ctrl, which is nothing yet, then Ctrl goes down.
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    for x in [106.0, 135.0] {
        router.pointer_moved(
            Context::Viewer,
            at(x, 100.0),
            mods("Ctrl"),
            Some(Button::Right),
        );
    }
    assert_eq!(router.take_drag_events(), []);
    let state = router.gesture_hud(scene()).expect("the stroke is drawn");
    assert_eq!(state.letters(), "R");
    let outcome = router.release(scene(), Button::Right, mods("Ctrl"));
    assert!(matches!(outcome, Outcome::Run { .. }), "{outcome:?}");

    // Armed at the press, with its modifier already down, it does the same.
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::Gesture, key("Ctrl+RightButton"));
    let mut router = self::router();
    router.set_drag_keymap(keys);
    router.press(scene(), Button::Right, ORIGIN, mods("Ctrl"), 1);
    assert!(router.gesture_hud(scene()).is_some());
    for x in [106.0, 135.0] {
        router.pointer_moved(
            Context::Viewer,
            at(x, 100.0),
            mods("Ctrl"),
            Some(Button::Right),
        );
    }
    assert_eq!(router.gesture_hud(scene()).expect("drawn").letters(), "R");
    // A modifier other than the one it was armed with still drops a gesture
    // that has no stroke, and the default gesture is unchanged.
    let mut router = self::router();
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    router.pointer_moved(
        Context::Viewer,
        at(106.0, 100.0),
        mods("Shift"),
        Some(Button::Right),
    );
    assert!(router.gesture_hud(scene()).is_none());
}

#[test]
fn a_paused_drag_is_over_after_a_release_and_a_fresh_press_pans_cleanly() {
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    move_with(&mut router, 120.0, 100.0, "", Button::Left);
    move_with(&mut router, 130.0, 100.0, "Ctrl+Shift", Button::Left);
    router.take_drag_events();
    router.release(scene(), Button::Left, Modifiers::default());
    router.press(
        scene(),
        Button::Left,
        at(50.0, 50.0),
        Modifiers::default(),
        1,
    );
    move_with(&mut router, 80.0, 50.0, "", Button::Left);
    let events = router.take_drag_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].action, events[0].phase, events[0].origin),
        (DragActionId::Move, DragPhase::Start, at(50.0, 50.0))
    );
    assert_eq!(events[0].delta, at(30.0, 0.0), "from the new press");
    // A press alone, with no release between, starts afresh too.
    let mut router = self::router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    move_with(&mut router, 120.0, 100.0, "", Button::Left);
    move_with(&mut router, 130.0, 100.0, "Ctrl+Shift", Button::Left);
    router.release_elsewhere(scene(), Button::Left);
    router.take_drag_events();
    router.press(
        scene(),
        Button::Left,
        at(50.0, 50.0),
        Modifiers::default(),
        1,
    );
    move_with(&mut router, 80.0, 50.0, "", Button::Left);
    assert_eq!(router.take_drag_events()[0].origin, at(50.0, 50.0));
}

#[test]
fn a_paused_drag_does_not_resume_after_a_command_or_an_overlay_without_a_pointer_move() {
    let paused = || {
        let mut router = router();
        router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
        move_with(&mut router, 120.0, 100.0, "", Button::Left);
        move_with(&mut router, 130.0, 100.0, "Ctrl+Shift", Button::Left);
        router.take_drag_events();
        router
    };
    // A command that changes the view ends it, though no drag is running.
    let mut router = paused();
    assert!(router.end_drag(DragCancel::Command), "there was a pause");
    assert!(
        !router.end_drag(DragCancel::Command),
        "and now there is none"
    );
    move_with(&mut router, 150.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
    // So does the frame being replaced, and the click staying spent.
    let mut router = paused();
    router.cancel_drag();
    move_with(&mut router, 150.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
    assert_eq!(
        router.release(scene(), Button::Left, Modifiers::default()),
        Outcome::Unbound
    );
    // An overlay that opens and closes with no pointer move in between.
    let mut router = paused();
    assert!(!router.end_gesture_outside_viewer(Context::TextInput));
    assert!(!router.end_gesture_outside_viewer(Context::Viewer));
    move_with(&mut router, 150.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
    // The click command path.
    let mut router = paused();
    router.cancel_click();
    move_with(&mut router, 150.0, 100.0, "", Button::Left);
    assert_eq!(router.take_drag_events(), []);
}

#[test]
fn an_untracked_release_preserves_a_paused_drag_and_a_tracked_release_clears_it() {
    for elsewhere in [false, true] {
        let mut router = router();
        router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
        move_with(&mut router, 120.0, 100.0, "", Button::Left);
        move_with(&mut router, 130.0, 100.0, "Ctrl+Shift", Button::Left);
        router.take_drag_events();

        // An untracked right-button release (press began outside the reader)
        // must keep the left-button pause intact rather than dropping it while
        // the mouse recognizer stays in Dragging.
        let outcome = if elsewhere {
            router.release_elsewhere(scene(), Button::Right)
        } else {
            router.release(scene(), Button::Right, mods("Ctrl+Shift"))
        };
        assert_eq!(outcome, Outcome::Unbound);
        assert_eq!(router.take_drag_events(), []);

        // Releasing the modifiers with Left still held resumes cleanly from the
        // current pointer position with zero delta, NOT from ORIGIN.
        move_with(&mut router, 150.0, 100.0, "", Button::Left);
        let events = router.take_drag_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, DragActionId::Move);
        assert_eq!(events[0].phase, DragPhase::Start);
        assert_eq!(events[0].origin, at(150.0, 100.0));
        assert_eq!(events[0].at, at(150.0, 100.0));
        assert_eq!(events[0].delta, Point::default());
    }

    // Releasing the paused drag's own button clears both the pause and the
    // recognizer's dragging state together.
    let mut router = router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    move_with(&mut router, 120.0, 100.0, "", Button::Left);
    move_with(&mut router, 130.0, 100.0, "Ctrl+Shift", Button::Left);
    router.take_drag_events();
    assert_eq!(
        router.release(scene(), Button::Left, mods("Ctrl+Shift")),
        Outcome::Unbound
    );
    router.press(
        scene(),
        Button::Left,
        at(200.0, 200.0),
        Modifiers::default(),
        1,
    );
    move_with(&mut router, 220.0, 200.0, "", Button::Left);
    let events = router.take_drag_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].origin, at(200.0, 200.0));
    assert_eq!(events[0].delta, at(20.0, 0.0));
}

#[test]
fn releasing_a_modifier_before_the_threshold_still_draws_the_gesture() {
    let mut router = router();
    // Ctrl+Right is nothing, so no stroke is armed at the press.
    router.press(scene(), Button::Right, ORIGIN, mods("Ctrl"), 1);
    assert!(!router.captures_mouse_press());
    // Ctrl comes up, and the sweep past the threshold is a right drag.
    router.pointer_moved(
        Context::Viewer,
        at(160.0, 100.0),
        Modifiers::default(),
        Some(Button::Right),
    );
    assert_eq!(router.take_drag_events(), []);
    assert!(router.captures_mouse_press(), "the gesture has begun");
    let state = router.gesture_hud(scene()).expect("a stroke");
    assert_eq!(state.letters(), "R");
    // The stroke runs what a gesture to the right does.
    let outcome = router.release(scene(), Button::Right, Modifiers::default());
    assert!(
        matches!(outcome, Outcome::Run { .. }),
        "released as a gesture: {outcome:?}"
    );
    // A bound drag key that Ctrl+Right is not stays what it was.
    let mut router = self::router();
    router.press(scene(), Button::Right, ORIGIN, mods("Ctrl"), 1);
    router.pointer_moved(
        Context::Viewer,
        at(160.0, 100.0),
        mods("Ctrl"),
        Some(Button::Right),
    );
    assert!(!router.captures_mouse_press());
    assert_eq!(
        router.release(scene(), Button::Right, mods("Ctrl")),
        Outcome::Unbound
    );
}

#[test]
fn escape_cancels_a_drag_with_its_modifiers_still_held_and_repeats_stay_spent() {
    let (mut router, _) = start("Ctrl", Button::Left);
    let ctrl_escape: Chord = "Ctrl+Escape".parse().unwrap();
    assert_eq!(router.key(scene(), ctrl_escape, false), Outcome::Cancelled);
    assert_eq!(router.key(scene(), ctrl_escape, true), Outcome::Held);
    assert_eq!(router.key(scene(), ctrl_escape, true), Outcome::Held);
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Escape)]
    );
    // Letting go of Ctrl with Escape still held leaves its repeats spent, until
    // another key goes down.
    let escape_repeat = |router: &mut InputRouter| router.key(scene(), escape(), true);
    assert_eq!(escape_repeat(&mut router), Outcome::Held);
    assert_eq!(escape_repeat(&mut router), Outcome::Held);
    router.key(scene(), "x".parse().unwrap(), false);
    assert_ne!(
        escape_repeat(&mut router),
        Outcome::Held,
        "a new key ends it"
    );
    // With no drag, a modified Escape is an ordinary key.
    assert_ne!(
        router.key(scene(), "Shift+Escape".parse().unwrap(), false),
        Outcome::Cancelled
    );
}

#[test]
fn a_release_ends_the_drag_where_the_pointer_was_released() {
    let (mut router, _) = start("Alt", Button::Left);
    drag_to(&mut router, Button::Left, at(150.0, 80.0));
    router.take_drag_events();
    router.release_at(scene(), Button::Left, mods("Alt"), Some(at(190.0, 60.0)));
    let events = router.take_drag_events();
    assert_eq!(phases(&events), [DragPhase::End]);
    assert_eq!(events[0].at, at(190.0, 60.0));
    assert_eq!(events[0].delta, at(40.0, -20.0), "from the last move");

    let (mut router, _) = start("Alt", Button::Left);
    router.release_elsewhere_at(scene(), Button::Left, Some(at(10.0, 20.0)));
    let events = router.take_drag_events();
    assert_eq!(events[0].at, at(10.0, 20.0));

    // Without a position the drag ends where it last was.
    let (mut router, _) = start("Alt", Button::Left);
    router.release(scene(), Button::Left, mods("Alt"));
    assert_eq!(router.take_drag_events()[0].at, at(130.0, 90.0));
    // A cancelled drag reports where it last was, whatever the release says.
    let (mut router, _) = start("Alt", Button::Left);
    router.release_at(
        scene_in(Context::TextInput),
        Button::Left,
        mods("Alt"),
        Some(at(1.0, 2.0)),
    );
    assert_eq!(router.take_drag_events()[0].at, at(130.0, 90.0));
}

#[test]
fn an_earlier_action_in_the_table_wins_the_right_button_from_the_gesture() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::MarqueeZoom, key("RightButton"));
    let mut router = router();
    router.set_drag_keymap(keys);
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    assert_eq!(router.gesture_hud(scene()), None, "no gesture is drawn");
    assert!(!router.captures_mouse_press());
    drag_to(&mut router, Button::Right, at(160.0, 140.0));
    let events = router.take_drag_events();
    assert_eq!(events[0].action, DragActionId::MarqueeZoom);
    assert_eq!(
        router.release(scene(), Button::Right, Modifiers::default()),
        Outcome::Unbound
    );
    // An action after the gesture in the table loses to it.
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::Gesture, key("MiddleButton"));
    keys.bind(DragActionId::Scale, key("MiddleButton"));
    let mut router = self::router();
    router.set_drag_keymap(keys);
    router.press(scene(), Button::Middle, ORIGIN, Modifiers::default(), 1);
    assert!(router.gesture_hud(scene()).is_none());
    drag_to(&mut router, Button::Middle, at(160.0, 100.0));
    assert_eq!(router.take_drag_events()[0].action, DragActionId::Scale);
}

#[test]
fn a_chord_that_starts_a_drag_takes_over_a_gesture_with_no_stroke() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::MarqueeZoom, key("LeftButton+RightButton"));
    let mut router = router();
    router.set_drag_keymap(keys);
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    // Six pixels is past the click distance and short of a stroke.
    drag_to(&mut router, Button::Right, at(106.0, 100.0));
    assert!(router.captures_mouse_press(), "a gesture is waiting");
    let outcome = router.press(
        scene(),
        Button::Left,
        at(106.0, 100.0),
        Modifiers::default(),
        1,
    );
    assert_eq!(outcome, Outcome::Unbound, "the second press is not spent");
    assert!(!router.captures_mouse_press(), "the gesture gave way");
    // The drag state opens with the press, as in NeeView.
    let started = router.take_drag_events();
    assert_eq!(phases(&started), [DragPhase::Start]);
    assert_eq!(started[0].action, DragActionId::MarqueeZoom);
    assert_eq!(
        started[0].origin,
        at(106.0, 100.0),
        "measured from the chord"
    );
    assert_eq!(started[0].delta, Point::default());
    router.pointer_moved(
        Context::Viewer,
        at(140.0, 140.0),
        Modifiers::default(),
        Some(Button::Left),
    );
    let events = router.take_drag_events();
    assert_eq!(phases(&events), [DragPhase::Update]);
    assert_eq!(events[0].delta, at(34.0, 40.0));
    for button in [Button::Left, Button::Right] {
        assert_eq!(
            router.release(scene(), button, Modifiers::default()),
            Outcome::Unbound
        );
    }
    assert_eq!(phases(&router.take_drag_events()), [DragPhase::End]);
}

#[test]
fn the_default_chord_of_both_buttons_is_the_window_move_from_the_second_press() {
    // Right then left, as NeeView's default `RightButton+LeftButton`.
    let mut router = router();
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Right, at(106.0, 100.0));
    assert!(router.captures_mouse_press(), "a gesture is waiting");
    router.press(
        scene(),
        Button::Left,
        at(106.0, 100.0),
        Modifiers::default(),
        1,
    );
    assert!(!router.captures_mouse_press(), "the gesture gave way");
    assert!(router.gesture_hud(scene()).is_none());
    // The first press had already crossed the distance, so the window move
    // starts with the press, and two pixels more is a step of it.
    let events = router.take_drag_events();
    assert_eq!(phases(&events), [DragPhase::Start]);
    assert_eq!(events[0].action, DragActionId::WindowMove);
    assert_eq!(
        events[0].origin,
        at(106.0, 100.0),
        "measured from the chord"
    );
    drag_to(&mut router, Button::Left, at(108.0, 100.0));
    let events = router.take_drag_events();
    assert_eq!(phases(&events), [DragPhase::Update]);
    assert_eq!(events[0].delta, at(2.0, 0.0));
    for button in [Button::Left, Button::Right] {
        assert_eq!(
            router.release(scene(), button, Modifiers::default()),
            Outcome::Unbound
        );
    }
    assert_eq!(phases(&router.take_drag_events()), [DragPhase::End]);
    // Left first and then right waits for the distance, as a press in place.
    let mut router = self::router();
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    assert_eq!(router.take_drag_events(), []);
    drag_to(&mut router, Button::Right, at(150.0, 140.0));
    let events = router.take_drag_events();
    assert_eq!(events[0].action, DragActionId::WindowMove);
}

#[test]
fn releasing_the_pointer_forgets_its_buttons_and_leaves_the_keyboard_alone() {
    let mut router = router();
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Right, at(106.0, 100.0));
    router.press(
        scene(),
        Button::Left,
        at(106.0, 100.0),
        Modifiers::default(),
        1,
    );
    assert!(router.drag_in_progress());
    router.release_pointer();
    assert!(router.held().is_empty());
    assert!(!router.drag_in_progress());
    assert_eq!(router.active_drag(), None);
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Start, DragPhase::Cancel(DragCancel::Replaced)]
    );
    // The platform's swallowed releases never arrive. The next click is plain.
    router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    let outcome = router.release(scene(), Button::Left, Modifiers::default());
    let Outcome::Run { invocation, .. } = outcome else {
        panic!("a plain left click turns the page, got {outcome:?}");
    };
    assert_eq!(invocation.id(), CommandId::NextPage);
}

#[test]
fn a_left_press_after_a_stroke_is_the_click_stroke_not_the_window_move() {
    // NeeView ends a drawn gesture with the left button, and only a gesture
    // with no stroke gives way to the chord.
    let mut router = router();
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Right, at(160.0, 100.0));
    assert!(
        router
            .gesture_hud(scene())
            .is_some_and(|hud| !hud.strokes.is_empty())
    );
    let outcome = router.press(
        scene(),
        Button::Left,
        at(160.0, 100.0),
        Modifiers::default(),
        1,
    );
    assert!(
        matches!(
            outcome,
            Outcome::Run { .. } | Outcome::Cancelled | Outcome::Unbound
        ),
        "the stroke ends: {outcome:?}"
    );
    drag_to(&mut router, Button::Left, at(220.0, 160.0));
    assert_eq!(router.take_drag_events(), [], "no window move starts");
    assert!(!router.captures_mouse_press());
}

#[test]
fn keys_can_be_rebound_and_unbound() {
    let mut router = router();
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::MarqueeZoom, key("Shift+RightButton"));
    keys.bind(DragActionId::Angle, key("Shift+LeftButton"));
    keys.bind(DragActionId::FlipVertical, key("Alt+MiddleButton"));
    keys.bind(DragActionId::Scale, key("Ctrl+MiddleButton"));
    keys.bind(DragActionId::AngleSlider, key("Ctrl+Alt+LeftButton"));
    keys.unbind(DragActionId::Move);
    router.set_drag_keymap(keys.clone());
    assert_eq!(router.drag_keymap(), &keys);

    for (modifiers, button, action) in [
        ("Shift", Button::Right, Some(DragActionId::MarqueeZoom)),
        ("Alt", Button::Middle, Some(DragActionId::FlipVertical)),
        ("Ctrl", Button::Middle, Some(DragActionId::Scale)),
        ("Ctrl+Alt", Button::Left, Some(DragActionId::AngleSlider)),
        ("", Button::Left, None),
    ] {
        let mut router = router.clone();
        router.press(scene(), button, ORIGIN, mods(modifiers), 1);
        router.pointer_moved(
            Context::Viewer,
            at(140.0, 100.0),
            mods(modifiers),
            Some(button),
        );
        assert_eq!(
            router.take_drag_events().first().map(|event| event.action),
            action,
            "{modifiers}+{button:?}"
        );
    }
}

#[test]
fn rebinding_in_the_middle_of_a_drag_ends_it() {
    let (mut router, _) = start("", Button::Left);
    router.set_drag_keymap(DragKeymap::new());
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Command)]
    );
    assert_eq!(router.active_drag(), None);
    // Reconfiguring with unchanged drag keys keeps an active drag running,
    // while reconfiguring with changed drag keys cancels it cleanly.
    let (mut router, _) = start("", Button::Left);
    let settings = InputSettings::default();
    let mut shortcut_only = Overrides::new(settings.preset);
    shortcut_only.unbind(lt_input::editor::first_slot(
        lt_command::CommandId::RefitView,
    ));
    router.reconfigure(settings, &shortcut_only).unwrap();
    assert!(
        router.active_drag().is_some(),
        "an unrelated shortcut edit leaves the active drag running"
    );
    assert_eq!(router.take_drag_events(), []);

    let mut drag_override = Overrides::new(settings.preset);
    drag_override.set_drag(DragActionId::Move, key("MiddleButton"));
    drag_override.unbind_drag(DragActionId::Gesture);
    router.reconfigure(settings, &drag_override).unwrap();
    assert_eq!(
        phases(&router.take_drag_events()),
        [DragPhase::Cancel(DragCancel::Command)]
    );
    assert_eq!(router.active_drag(), None);
    assert_eq!(router.drag_keymap(), &drag_override.drag_keymap());

    // Initializing a router from overrides starts with those drag keys too.
    let fresh = InputRouter::new(settings, &drag_override).unwrap();
    assert_eq!(fresh.drag_keymap(), &drag_override.drag_keymap());
}

#[test]
fn the_gesture_follows_its_drag_key_and_a_plain_right_drag_is_still_one() {
    // By default a right drag draws a gesture and spends the click.
    let mut router = router();
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    assert!(router.captures_mouse_press() || router.gesture_hud(scene()).is_some());
    drag_to(&mut router, Button::Right, at(160.0, 100.0));
    assert_eq!(router.take_drag_events(), []);
    assert!(
        router
            .gesture_hud(scene())
            .is_some_and(|hud| !hud.strokes.is_empty())
    );

    // Unbound, the right button draws nothing and a marquee can take it.
    let mut keys = DragKeymap::new();
    keys.unbind(DragActionId::Gesture);
    keys.bind(DragActionId::MarqueeZoom, key("RightButton"));
    let mut router = self::router();
    router.set_drag_keymap(keys);
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    assert_eq!(router.gesture_hud(scene()), None);
    drag_to(&mut router, Button::Right, at(160.0, 140.0));
    let events = router.take_drag_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, DragActionId::MarqueeZoom);
    assert_eq!(
        router.release(scene(), Button::Right, Modifiers::default()),
        Outcome::Unbound
    );
    assert_eq!(phases(&router.take_drag_events()), [DragPhase::End]);
}

#[test]
fn replaying_the_same_input_replays_the_same_events() {
    fn run() -> Vec<DragEvent> {
        let mut router = router();
        let mut events = Vec::new();
        router.press(scene(), Button::Left, ORIGIN, mods("Ctrl"), 1);
        for step in 0..6 {
            let x = 100.0 + f64::from(step) * 7.0;
            router.pointer_moved(
                Context::Viewer,
                at(x, 100.0 - x / 4.0),
                mods("Ctrl"),
                Some(Button::Left),
            );
        }
        router.key(scene(), escape(), false);
        router.release(scene(), Button::Left, Modifiers::default());
        router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
        router.pointer_moved(
            Context::Viewer,
            at(90.0, 70.0),
            Modifiers::default(),
            Some(Button::Left),
        );
        router.release(scene(), Button::Left, Modifiers::default());
        events.extend(router.take_drag_events());
        events
    }
    let first = run();
    assert_eq!(first, run());
    let phases: Vec<_> = first.iter().map(|event| event.phase).collect();
    assert_eq!(phases.len(), 9);
    assert_eq!(phases[0], DragPhase::Start);
    assert_eq!(phases[6], DragPhase::Cancel(DragCancel::Escape));
    assert_eq!(phases[7], DragPhase::Start);
    assert_eq!(phases[8], DragPhase::End);
}

#[test]
fn touch_taps_are_unaffected_by_a_drag() {
    use lt_input::TapArea;
    let area = TapArea {
        left: 0.0,
        top: 0.0,
        width: 400.0,
        height: 300.0,
    };
    let mut router = router();
    let tap = |router: &mut InputRouter| {
        router.touch_tap(scene(), Modifiers::default(), None, at(20.0, 150.0), area)
    };
    assert!(matches!(tap(&mut router), Outcome::Run { .. }));
    // A mouse button held, as during a drag, makes a tap run nothing.
    let (mut router, _) = start("", Button::Left);
    assert_eq!(tap(&mut router), Outcome::Unbound);
    assert!(
        router.active_drag().is_some(),
        "and the tap leaves the drag"
    );
}

#[test]
fn gesture_rebound_to_middle_button_or_chord_updates_hud_clicks_and_dispatches_on_release() {
    let mut overrides = Overrides::default();
    overrides.set_drag(DragActionId::Gesture, key("MiddleButton"));
    overrides.set_gestures(
        lt_input::editor::first_slot(CommandId::FirstPage),
        vec!["LC".parse().unwrap()],
    );
    let mut router = InputRouter::new(InputSettings::default(), &overrides).unwrap();

    // Right button no longer starts a gesture when Gesture moved to MiddleButton.
    router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    drag_to(&mut router, Button::Right, at(160.0, 100.0));
    assert_eq!(router.gesture_hud(scene()), None);
    assert_eq!(
        router.release(scene(), Button::Right, Modifiers::default()),
        Outcome::Unbound
    );

    // MiddleButton arms, updates the live HUD across strokes, and dispatches on
    // middle-button release.
    router.press(scene(), Button::Middle, ORIGIN, Modifiers::default(), 1);
    assert!(router.gesture_hud(scene()).unwrap().strokes.is_empty());
    router.pointer_moved(
        Context::Viewer,
        at(100.0, 60.0),
        Modifiers::default(),
        Some(Button::Middle),
    );
    assert!(router.captures_mouse_press());
    let up_hud = router.gesture_hud(scene()).expect("live HUD on U");
    assert_eq!(up_hud.letters(), "U");
    router.pointer_moved(
        Context::Viewer,
        at(100.0, 105.0),
        Modifiers::default(),
        Some(Button::Middle),
    );
    let ud_hud = router.gesture_hud(scene()).expect("live HUD on UD");
    assert_eq!(ud_hud.letters(), "UD");
    assert_eq!(ud_hud.exact, Some(CommandId::ReloadBook));
    let outcome = router.release(scene(), Button::Middle, Modifiers::default());
    assert!(
        matches!(outcome, Outcome::Run { invocation, times: 1 } if invocation.id() == CommandId::ReloadBook),
        "{outcome:?}"
    );
    assert_eq!(router.gesture_hud(scene()), None);

    // Secondary LeftButton click submits Stroke::Click ("LC") during a
    // MiddleButton gesture and spends both releases cleanly.
    router.press(scene(), Button::Middle, ORIGIN, Modifiers::default(), 1);
    router.pointer_moved(
        Context::Viewer,
        at(60.0, 100.0),
        Modifiers::default(),
        Some(Button::Middle),
    );
    assert_eq!(router.gesture_hud(scene()).unwrap().letters(), "L");
    let click_outcome = router.press(
        scene(),
        Button::Left,
        at(60.0, 100.0),
        Modifiers::default(),
        1,
    );
    assert!(
        matches!(click_outcome, Outcome::Run { invocation, times: 1 } if invocation.id() == CommandId::FirstPage),
        "{click_outcome:?}"
    );
    assert_eq!(
        router.release(scene(), Button::Left, Modifiers::default()),
        Outcome::Unbound
    );
    assert_eq!(
        router.release(scene(), Button::Middle, Modifiers::default()),
        Outcome::Unbound
    );

    // Non-Left secondary button (Right) cancels a MiddleButton gesture cleanly.
    router.press(scene(), Button::Middle, ORIGIN, Modifiers::default(), 1);
    router.pointer_moved(
        Context::Viewer,
        at(60.0, 100.0),
        Modifiers::default(),
        Some(Button::Middle),
    );
    assert_eq!(
        router.press(
            scene(),
            Button::Right,
            at(60.0, 100.0),
            Modifiers::default(),
            1,
        ),
        Outcome::Cancelled
    );
    assert_eq!(
        router.release(scene(), Button::Right, Modifiers::default()),
        Outcome::Unbound
    );
    assert_eq!(
        router.release(scene(), Button::Middle, Modifiers::default()),
        Outcome::Unbound
    );

    // A modifier+button chord ("Alt+MiddleButton") tracks both modifiers and button.
    let mut chord_overrides = Overrides::default();
    chord_overrides.set_drag(DragActionId::Gesture, key("Alt+MiddleButton"));
    let mut chord_router = InputRouter::new(InputSettings::default(), &chord_overrides).unwrap();
    chord_router.press(scene(), Button::Middle, ORIGIN, mods("Alt"), 1);
    chord_router.pointer_moved(
        Context::Viewer,
        at(60.0, 100.0),
        mods("Alt"),
        Some(Button::Middle),
    );
    assert_eq!(chord_router.gesture_hud(scene()).unwrap().letters(), "L");
    let chord_outcome = chord_router.release(scene(), Button::Middle, mods("Alt"));
    assert!(
        matches!(chord_outcome, Outcome::Run { invocation, times: 1 } if invocation.id() == CommandId::NextPage),
        "{chord_outcome:?}"
    );

    // When `Gesture` itself includes `LeftButton` (e.g. `LeftButton+RightButton`),
    // `Stroke::Click` cannot fire while `LeftButton` is held, so the HUD must not
    // advertise `C`, and releasing either button first finishes the drawn gesture.
    let mut multi_overrides = Overrides::default();
    multi_overrides.set_drag(DragActionId::WindowMove, DragKey::NONE);
    multi_overrides.set_drag(DragActionId::Gesture, key("LeftButton+RightButton"));
    multi_overrides.set_gestures(
        lt_input::Slot {
            command: CommandId::FirstPage,
            variant: 0,
        },
        vec!["LC".parse().unwrap(), "LRUC".parse().unwrap()],
    );
    let mut multi_router = InputRouter::new(InputSettings::default(), &multi_overrides).unwrap();
    for (first_release, second_release) in
        [(Button::Left, Button::Right), (Button::Right, Button::Left)]
    {
        multi_router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
        multi_router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
        multi_router.pointer_moved(
            Context::Viewer,
            at(60.0, 100.0),
            Modifiers::default(),
            Some(Button::Right),
        );
        let hud = multi_router.gesture_hud(scene()).unwrap();
        assert_eq!(hud.letters(), "L");
        assert!(
            hud.next
                .iter()
                .all(|step| step.stroke != lt_input::Stroke::Click),
            "HUD must not offer Click when LeftButton is part of the armed gesture key: {:?}",
            hud.next
        );
        let first_out = multi_router.release(scene(), first_release, Modifiers::default());
        assert!(
            matches!(first_out, Outcome::Run { invocation, times: 1 } if invocation.id() == CommandId::NextPage),
            "release {first_release:?} first: {first_out:?}"
        );
        assert_eq!(
            multi_router.release(scene(), second_release, Modifiers::default()),
            Outcome::Unbound,
            "release {second_release:?} second should not click"
        );
    }

    // Longer click-ending gestures (`LRUC`) must also be excluded before grouping
    // so drawing `LR` does not advertise `U` as leading to an unreachable gesture.
    multi_router.press(scene(), Button::Left, ORIGIN, Modifiers::default(), 1);
    multi_router.press(scene(), Button::Right, ORIGIN, Modifiers::default(), 1);
    multi_router.pointer_moved(
        Context::Viewer,
        at(60.0, 100.0),
        Modifiers::default(),
        Some(Button::Right),
    );
    multi_router.pointer_moved(
        Context::Viewer,
        at(100.0, 100.0),
        Modifiers::default(),
        Some(Button::Right),
    );
    let lr_hud = multi_router.gesture_hud(scene()).unwrap();
    assert_eq!(lr_hud.letters(), "LR");
    assert!(
        lr_hud
            .next
            .iter()
            .all(|step| step.stroke != lt_input::Stroke::Up),
        "HUD must not advertise Up when its only continuation ends with Click: {:?}",
        lr_hud.next
    );
    let _ = multi_router.release(scene(), Button::Left, Modifiers::default());
    let _ = multi_router.release(scene(), Button::Right, Modifiers::default());
}
