//! The live gesture overlay's state and the tap path, replayed through the
//! public router: the same events always give the same states.

use std::time::Duration;

use lt_command::{CommandId, InputSettings};
use lt_core::book_setting::ReadOrder;
use lt_input::{
    Button, Chord, Context, GestureHudState, GestureNext, InputRouter, Modifiers, Outcome,
    Overrides, Scene, Stroke, TapArea, TapZone, TapZoneGrid, mouse::Point,
};

const RTL: ReadOrder = ReadOrder::RightToLeft;
const LTR: ReadOrder = ReadOrder::LeftToRight;
const START: Point = Point { x: 200.0, y: 200.0 };
const AREA: TapArea = TapArea {
    left: 0.0,
    top: 40.0,
    width: 400.0,
    height: 200.0,
};

fn scene(book: ReadOrder) -> Scene {
    Scene {
        context: Context::Viewer,
        book,
        at: Duration::ZERO,
    }
}

fn router() -> InputRouter {
    let settings = InputSettings::default();
    InputRouter::new(settings, &Overrides::new(settings.preset)).unwrap()
}

fn none() -> Modifiers {
    Modifiers::default()
}

fn at(x: f64, y: f64) -> Point {
    Point {
        x: START.x + x,
        y: START.y + y,
    }
}

/// Presses the right button and draws `strokes`, a leg of 40 pixels each.
fn draw(router: &mut InputRouter, book: ReadOrder, strokes: &str) {
    assert_eq!(
        router.press(scene(book), Button::Right, START, none(), 1),
        Outcome::Unbound
    );
    let mut now = (0.0, 0.0);
    for stroke in strokes.chars() {
        now = match stroke {
            'U' => (now.0, now.1 - 40.0),
            'D' => (now.0, now.1 + 40.0),
            'L' => (now.0 - 40.0, now.1),
            'R' => (now.0 + 40.0, now.1),
            other => panic!("{other}"),
        };
        router.pointer_moved(
            Context::Viewer,
            at(now.0, now.1),
            none(),
            Some(Button::Right),
        );
    }
}

fn hud(router: &InputRouter, book: ReadOrder) -> Option<GestureHudState> {
    router.gesture_hud(scene(book))
}

fn next(state: &GestureHudState) -> Vec<(char, Option<CommandId>, usize)> {
    state
        .next
        .iter()
        .map(
            |GestureNext {
                 stroke,
                 command,
                 longer,
             }| (stroke.letter(), *command, *longer),
        )
        .collect()
}

#[test]
fn there_is_no_overlay_state_without_a_gesture() {
    let mut router = router();
    assert_eq!(hud(&router, RTL), None);
    // A left press is no gesture.
    router.press(scene(RTL), Button::Left, START, none(), 1);
    assert_eq!(hud(&router, RTL), None);
    router.reset();
    // Nor is a right press with a modifier, or one in another context.
    let shift = Modifiers {
        shift: true,
        ..none()
    };
    router.press(scene(RTL), Button::Right, START, shift, 1);
    assert_eq!(hud(&router, RTL), None);
    router.reset();
    router.press(scene(RTL), Button::Right, START, none(), 1);
    assert!(hud(&router, RTL).is_some());
    let typing = Scene {
        context: Context::TextInput,
        ..scene(RTL)
    };
    assert_eq!(router.gesture_hud(typing), None);
    let loupe = Scene {
        context: Context::ViewerLoupe {
            wheel_scaling: false,
        },
        ..scene(RTL)
    };
    assert_eq!(router.gesture_hud(loupe), None);
}

#[test]
fn a_press_with_no_stroke_offers_every_first_stroke() {
    let mut router = router();
    draw(&mut router, RTL, "");
    let state = hud(&router, RTL).expect("a right press starts a gesture");
    assert!(state.strokes.is_empty());
    assert_eq!(state.exact, None);
    assert_eq!(
        (state.symbols(), state.letters()),
        (String::new(), String::new())
    );
    // NeeView's presets bind gestures that start with U, L and R, and each of
    // those starts three longer ones.
    assert_eq!(
        next(&state),
        [
            ('U', Some(CommandId::Fullscreen), 3),
            ('L', Some(CommandId::NextPage), 3),
            ('R', Some(CommandId::PreviousPage), 3),
        ]
    );
    // Stroke order is U, D, L, R, C, whatever order the map holds them in.
    let mut sorted = state.next.clone();
    sorted.sort_by_key(|next| next.stroke);
    assert_eq!(sorted, state.next);
    // A left-to-right book swaps the page-turn partners.
    let state = hud(&router, LTR).unwrap();
    assert_eq!(
        next(&state)[1..],
        [
            ('L', Some(CommandId::PreviousPage), 3),
            ('R', Some(CommandId::NextPage), 3),
        ]
    );
}

#[test]
fn strokes_accumulate_and_exact_matches_follow_the_keymap_and_reading_order() {
    let mut router = router();
    // The default preset runs reading right to left: "L" is NextPage there
    // and its partner in a left-to-right book.
    draw(&mut router, RTL, "L");
    let state = hud(&router, RTL).unwrap();
    assert_eq!(state.strokes, [Stroke::Left]);
    assert_eq!((state.symbols(), state.letters()), ("←".into(), "L".into()));
    assert_eq!(state.exact, Some(CommandId::NextPage));
    assert_eq!(
        hud(&router, LTR).unwrap().exact,
        Some(CommandId::PreviousPage),
        "the reading order reverses it as it would on release"
    );
    // Continuations: LR, LU and LD are bound.
    assert_eq!(
        next(&state),
        [
            ('U', Some(CommandId::PreviousBook), 0),
            ('D', Some(CommandId::NextBook), 0),
            ('R', Some(CommandId::PreviousOnePage), 0),
        ]
    );
    // A second stroke narrows it: LR is bound and nothing goes on from it.
    router.pointer_moved(Context::Viewer, at(0.0, 0.0), none(), Some(Button::Right));
    let state = hud(&router, RTL).unwrap();
    assert_eq!(state.letters(), "LR");
    assert_eq!(state.exact, Some(CommandId::PreviousOnePage));
    assert!(state.next.is_empty(), "{:?}", state.next);
    // The state is what release then does.
    let outcome = router.release(scene(RTL), Button::Right, none());
    assert!(matches!(
        outcome,
        Outcome::Run { invocation, .. } if invocation.id() == CommandId::PreviousOnePage
    ));
    assert_eq!(hud(&router, RTL), None);
}

#[test]
fn a_prefix_that_runs_nothing_lists_what_goes_on_from_it() {
    let mut router = router();
    // "U" is ToggleFullScreen; "UD" is ReLoad, "UR" FirstPage, "UL" LastPage.
    draw(&mut router, RTL, "U");
    let state = hud(&router, RTL).unwrap();
    assert_eq!(state.exact, Some(CommandId::Fullscreen));
    assert_eq!(
        next(&state),
        [
            ('D', Some(CommandId::ReloadBook), 0),
            ('L', Some(CommandId::LastPage), 0),
            ('R', Some(CommandId::FirstPage), 0),
        ]
    );
    // Drawing on gives the next prefix.
    router.pointer_moved(Context::Viewer, at(0.0, 0.0), none(), Some(Button::Right));
    let state = hud(&router, RTL).unwrap();
    assert_eq!(state.letters(), "UD");
    assert_eq!(state.exact, Some(CommandId::ReloadBook));
    assert!(state.next.is_empty());
}

#[test]
fn a_click_inside_the_gesture_is_a_stroke_and_ends_it() {
    let mut router = router();
    draw(&mut router, RTL, "L");
    assert!(router.captures_mouse_press());
    // The left button pressed inside the gesture submits a click stroke; no
    // preset binds "LC", so the gesture is cancelled.
    let outcome = router.press(scene(RTL), Button::Left, at(-40.0, 0.0), none(), 1);
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(hud(&router, RTL), None, "dismissed");
}

#[test]
fn release_cancel_escape_and_focus_loss_all_dismiss_the_overlay() {
    let escape: Chord = "Escape".parse().unwrap();
    // Release.
    let mut router = router();
    draw(&mut router, RTL, "L");
    router.release(scene(RTL), Button::Right, none());
    assert_eq!(hud(&router, RTL), None);
    // Release away from the page.
    draw(&mut router, RTL, "L");
    router.release_elsewhere(scene(RTL), Button::Right);
    assert_eq!(hud(&router, RTL), None);
    // Escape cancels a drawn gesture, once, and the release then does nothing.
    draw(&mut router, RTL, "L");
    assert!(hud(&router, RTL).is_some());
    assert_eq!(router.key(scene(RTL), escape, false), Outcome::Cancelled);
    assert_eq!(hud(&router, RTL), None);
    assert!(!router.captures_mouse_press());
    assert_eq!(
        router.release(scene(RTL), Button::Right, none()),
        Outcome::Unbound,
        "the abandoned gesture runs nothing"
    );
    assert!(router.held().is_empty());
    // A repeat of the held Escape cancels it as well, without a second
    // meaning.
    draw(&mut router, RTL, "L");
    assert_eq!(router.key(scene(RTL), escape, true), Outcome::Held);
    assert_eq!(hud(&router, RTL), None);
    router.release(scene(RTL), Button::Right, none());
    // Before the first stroke Escape is an ordinary key.
    draw(&mut router, RTL, "");
    let plain = router.key(scene(RTL), escape, false);
    assert_ne!(plain, Outcome::Cancelled, "{plain:?}");
    assert!(
        hud(&router, RTL).is_some(),
        "the press still waits for a stroke"
    );
    router.release(scene(RTL), Button::Right, none());
    // Focus loss.
    draw(&mut router, RTL, "L");
    router.reset();
    assert_eq!(hud(&router, RTL), None);
    // A move with no button down, as after a release the window missed.
    draw(&mut router, RTL, "L");
    router.pointer_moved(Context::Viewer, at(0.0, 0.0), none(), None);
    assert_eq!(hud(&router, RTL), None);
    // Another context taking the pointer.
    draw(&mut router, RTL, "L");
    router.pointer_moved(
        Context::TextInput,
        at(-80.0, 0.0),
        none(),
        Some(Button::Right),
    );
    assert_eq!(hud(&router, RTL), None);
}

#[test]
fn replaying_the_same_events_replays_the_same_states() {
    let replay = || {
        let mut router = router();
        let mut states = Vec::new();
        router.press(scene(RTL), Button::Right, START, none(), 1);
        states.push(hud(&router, RTL));
        for (x, y) in [(10.0, 0.0), (-40.0, 0.0), (-40.0, 40.0), (-40.0, -40.0)] {
            router.pointer_moved(Context::Viewer, at(x, y), none(), Some(Button::Right));
            states.push(hud(&router, RTL));
        }
        router.release(scene(RTL), Button::Right, none());
        states.push(hud(&router, RTL));
        states
    };
    let first = replay();
    assert_eq!(first, replay());
    let letters: Vec<String> = first
        .iter()
        .map(|state| state.as_ref().map_or("-".into(), GestureHudState::letters))
        .collect();
    assert_eq!(letters, ["", "", "L", "LD", "LDU", "-"]);
}

// Touch taps.

fn command(outcome: Outcome) -> Option<CommandId> {
    match outcome {
        Outcome::Run { invocation, .. } => Some(invocation.id()),
        _ => None,
    }
}

/// A finger lifted at `at`.
fn tap(router: &mut InputRouter, book: ReadOrder, at: Point) -> Outcome {
    router.touch_tap(scene(book), none(), None, at, AREA)
}

#[test]
fn a_touch_tap_runs_its_zone_and_the_mouse_click_keeps_its_binding() {
    let mut router = router();
    let left = Point { x: 40.0, y: 80.0 };
    let right = Point { x: 360.0, y: 80.0 };
    let lower_right = Point { x: 360.0, y: 220.0 };
    // The presets bind LeftClick to NextPage wherever it lands, and the right
    // zones to PreviousPage. A mouse click on the right turns forward; a touch
    // there turns back, and runs once.
    for at in [right, lower_right] {
        router.press(scene(RTL), Button::Left, at, none(), 1);
        let click = router.release(scene(RTL), Button::Left, none());
        assert_eq!(command(click), Some(CommandId::NextPage), "mouse {at:?}");
        let touch = tap(&mut router, RTL, at);
        assert_eq!(
            command(touch),
            Some(CommandId::PreviousPage),
            "touch {at:?}"
        );
        assert!(matches!(touch, Outcome::Run { times: 1, .. }));
    }
    assert_eq!(
        command(tap(&mut router, RTL, left)),
        Some(CommandId::NextPage)
    );
    // A left-to-right book reverses the partners, as it does the click.
    assert_eq!(
        command(tap(&mut router, LTR, left)),
        Some(CommandId::PreviousPage)
    );
    assert_eq!(
        command(tap(&mut router, LTR, right)),
        Some(CommandId::NextPage)
    );
    assert!(router.held().is_empty());
}

#[test]
fn a_tap_while_a_mouse_button_is_down_leaves_the_mouse_click_alone() {
    let mut router = router();
    let right = Point { x: 360.0, y: 80.0 };
    // The mouse presses on the right of the page and a finger taps meanwhile.
    router.press(scene(RTL), Button::Left, right, none(), 1);
    assert_eq!(
        tap(&mut router, RTL, right),
        Outcome::Unbound,
        "a chord is in progress"
    );
    assert!(
        router.held().contains(Button::Left),
        "the press is still down"
    );
    // The mouse releases where it pressed: its own LeftClick, not a zone.
    let click = router.release(scene(RTL), Button::Left, none());
    assert_eq!(command(click), Some(CommandId::NextPage));
    assert!(router.held().is_empty());
    // And a tap leaves no state behind for the mouse to find.
    assert!(!router.captures_mouse_press());
    assert_eq!(
        router.release(scene(RTL), Button::Left, none()),
        Outcome::Unbound
    );
}

#[test]
fn an_unbound_centre_falls_through_to_the_quarter_under_it() {
    let mut router = router();
    // No preset binds the centre zone, so its taps go to the quarters.
    let upper_left = Point { x: 180.0, y: 80.0 };
    let upper_right = Point { x: 220.0, y: 80.0 };
    let lower = Point { x: 200.0, y: 200.0 };
    assert_eq!(router.tap_grid().at(0.45, 0.2), TapZone::Center);
    assert_eq!(
        command(tap(&mut router, RTL, upper_left)),
        Some(CommandId::NextPage)
    );
    assert_eq!(
        command(tap(&mut router, RTL, upper_right)),
        Some(CommandId::PreviousPage)
    );
    // The lower middle is outside the centre and always was a quarter.
    assert_eq!(
        command(tap(&mut router, RTL, lower)),
        Some(CommandId::PreviousPage)
    );
}

#[test]
fn only_a_plain_touch_on_the_page_in_the_viewer_taps() {
    let mut router = router();
    let left = Point { x: 40.0, y: 80.0 };
    let shift = Modifiers {
        shift: true,
        ..none()
    };
    assert_eq!(
        router.touch_tap(scene(RTL), shift, None, left, AREA),
        Outcome::Unbound,
        "a modifier makes it a chord"
    );
    // Text fields take it, and a loupe does not run a zone.
    let typing = Scene {
        context: Context::TextInput,
        ..scene(RTL)
    };
    assert_eq!(
        router.touch_tap(typing, none(), None, left, AREA),
        Outcome::Captured
    );
    let loupe = Scene {
        context: Context::ViewerLoupe {
            wheel_scaling: false,
        },
        ..scene(RTL)
    };
    assert_eq!(
        router.touch_tap(loupe, none(), None, left, AREA),
        Outcome::Unbound
    );
    // Off the page area, such as over the toolbar, it is nothing.
    let toolbar = Point { x: 40.0, y: 10.0 };
    assert_eq!(tap(&mut router, RTL, toolbar), Outcome::Unbound);
    let beyond = Point { x: 401.0, y: 80.0 };
    assert_eq!(tap(&mut router, RTL, beyond), Outcome::Unbound);
    // A right press holds a gesture, and a tap beside it does nothing.
    router.press(scene(RTL), Button::Right, left, none(), 1);
    assert_eq!(tap(&mut router, RTL, left), Outcome::Unbound);
    router.reset();
    assert!(command(tap(&mut router, RTL, left)).is_some());
}

#[test]
fn an_edited_grid_moves_the_zones_and_a_mirroring_one_follows_the_book() {
    // A narrow left column of a quarter, mirrored for right-to-left books.
    let grid = TapZoneGrid::new(0.25, 0.5, None, true).unwrap();
    let mut router = router();
    router.set_tap_grid(grid);
    assert_eq!(router.tap_grid(), &grid);
    // Presets run backwards for a left-to-right book, so compare the zones.
    let zone = |router: &InputRouter, book, at| router.tap_grid().zone_in(AREA, at, book);
    let middle = Point { x: 200.0, y: 80.0 };
    let edge = Point { x: 40.0, y: 80.0 };
    assert_eq!(zone(&router, LTR, middle), Some(TapZone::R1));
    assert_eq!(zone(&router, RTL, middle), Some(TapZone::L1), "mirrored");
    // The router taps the same zones: with the book reading right to left the
    // middle is on the left, which turns forward.
    assert_eq!(
        command(tap(&mut router, RTL, middle)),
        Some(CommandId::NextPage)
    );
    assert_eq!(
        command(tap(&mut router, RTL, edge)),
        Some(CommandId::NextPage)
    );
    // The narrow column is on the right of a mirrored grid, past 0.75.
    let narrow = Point { x: 380.0, y: 80.0 };
    assert_eq!(
        command(tap(&mut router, RTL, narrow)),
        Some(CommandId::PreviousPage)
    );
    // Reconfiguring applies the overrides' tap-zone grid, and empty overrides
    // restore NeeView's grid.
    let settings = *router.settings();
    let mut with_grid = Overrides::new(settings.preset);
    let wider = TapZoneGrid::new(0.4, 0.5, None, true).unwrap();
    with_grid.set_tap_grid(wider);
    router.reconfigure(settings, &with_grid).unwrap();
    assert_eq!(router.tap_grid(), &wider);
    let fresh = InputRouter::new(settings, &with_grid).unwrap();
    assert_eq!(fresh.tap_grid(), &wider);
    router
        .reconfigure(settings, &Overrides::new(settings.preset))
        .unwrap();
    assert_eq!(router.tap_grid(), &TapZoneGrid::neeview());
}

#[test]
fn a_lift_beyond_the_touch_drag_distance_from_the_landing_is_no_tap() {
    let mut router = router();
    let from = Point { x: 40.0, y: 80.0 };
    let lift = |router: &mut InputRouter, dx: f64, dy: f64| {
        let at = Point {
            x: from.x + dx,
            y: from.y + dy,
        };
        router.touch_tap(scene(RTL), none(), Some(from), at, AREA)
    };
    for (dx, dy, taps) in [
        (0.0, 0.0, true),
        (16.0, 0.0, true),
        (-16.0, 16.0, true),
        (16.5, 0.0, false),
        (0.0, -17.0, false),
        (40.0, 0.0, false),
    ] {
        let outcome = lift(&mut router, dx, dy);
        assert_eq!(
            command(outcome).is_some(),
            taps,
            "({dx}, {dy}) gave {outcome:?}"
        );
    }
    // Unknown where it landed: nothing to reject.
    assert!(command(router.touch_tap(scene(RTL), none(), None, from, AREA)).is_some());
}
