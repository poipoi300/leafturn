//! The live gesture overlay's state and the tap path, replayed through the
//! public router: the same events always give the same states.

use std::time::Duration;

use lt_command::{CommandId, InputSettings};
use lt_core::book_setting::ReadOrder;
use lt_input::{
    Assignment, Button, Chord, Context, GestureHudState, GestureNext, InputRouter, Modifiers,
    Outcome, Overrides, Scene, Slot, Stroke, TapArea, TapZone, TapZoneGrid, Trigger, mouse::Point,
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
        router.moved(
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
    router.moved(Context::Viewer, at(0.0, 0.0), none(), Some(Button::Right));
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
    router.moved(Context::Viewer, at(0.0, 0.0), none(), Some(Button::Right));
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
    router.moved(Context::Viewer, at(0.0, 0.0), none(), None);
    assert_eq!(hud(&router, RTL), None);
    // Another context taking the pointer.
    draw(&mut router, RTL, "L");
    router.moved(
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
            router.moved(Context::Viewer, at(x, y), none(), Some(Button::Right));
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

// Taps.

fn unbound_click_router(grid: Option<TapZoneGrid>) -> InputRouter {
    let settings = InputSettings::default();
    // Move the left click away from the page-turn pair, so a plain click is
    // free to be a tap.
    let mut overrides = Overrides::new(settings.preset);
    for command in [CommandId::NextPage, CommandId::PreviousPage] {
        overrides.set(
            Slot {
                command,
                variant: 0,
            },
            vec![Assignment {
                trigger: Trigger::Key("F9".parse().unwrap()),
                argument: None,
            }],
        );
    }
    let mut router = InputRouter::new(settings, &overrides).unwrap();
    if let Some(grid) = grid {
        router.set_tap_grid(grid);
    }
    router
}

fn tap(router: &mut InputRouter, book: ReadOrder, at: Point) -> Outcome {
    assert_eq!(
        router.press(scene(book), Button::Left, at, none(), 1),
        Outcome::Unbound
    );
    router.release_tap(scene(book), Button::Left, none(), at, AREA)
}

fn command(outcome: Outcome) -> Option<CommandId> {
    match outcome {
        Outcome::Run { invocation, .. } => Some(invocation.id()),
        _ => None,
    }
}

#[test]
fn an_unbound_primary_click_is_a_tap_in_the_zone_it_lands_in() {
    let mut router = unbound_click_router(None);
    // The presets bind the quarters on the left and right, and not the centre.
    let left = Point { x: 40.0, y: 80.0 };
    let right = Point { x: 360.0, y: 80.0 };
    let low_left = Point { x: 40.0, y: 220.0 };
    let low_right = Point { x: 360.0, y: 220.0 };
    let centre = Point { x: 200.0, y: 120.0 };
    // Bindings are NextPage on the left and PreviousPage on the right in a
    // right-to-left book, and reversed in a left-to-right one.
    assert_eq!(
        command(tap(&mut router, RTL, left)),
        Some(CommandId::NextPage)
    );
    assert_eq!(
        command(tap(&mut router, RTL, low_left)),
        Some(CommandId::NextPage)
    );
    assert_eq!(
        command(tap(&mut router, RTL, right)),
        Some(CommandId::PreviousPage)
    );
    assert_eq!(
        command(tap(&mut router, RTL, low_right)),
        Some(CommandId::PreviousPage)
    );
    assert_eq!(
        command(tap(&mut router, LTR, left)),
        Some(CommandId::PreviousPage)
    );
    assert_eq!(
        command(tap(&mut router, LTR, right)),
        Some(CommandId::NextPage)
    );
    assert_eq!(
        tap(&mut router, RTL, centre),
        Outcome::Unbound,
        "nothing in the centre"
    );
    assert!(router.held().is_empty());
}

#[test]
fn a_bound_click_a_drag_and_everything_else_never_taps() {
    // The default LeftClick is bound, so it runs and no tap follows.
    let mut router = router();
    let left = Point { x: 40.0, y: 80.0 };
    let outcome = tap(&mut router, RTL, left);
    assert_eq!(command(outcome), Some(CommandId::NextPage));
    let Outcome::Run { times, .. } = outcome else {
        unreachable!()
    };
    assert_eq!(times, 1, "one page, not the click's and the zone's");

    let mut router = unbound_click_router(None);
    // A drag past the distance is no click.
    router.press(scene(RTL), Button::Left, left, none(), 1);
    let moved = Point {
        x: left.x + 6.0,
        ..left
    };
    assert!(
        router
            .moved(Context::Viewer, moved, none(), Some(Button::Left))
            .is_some()
    );
    assert_eq!(
        router.release_tap(scene(RTL), Button::Left, none(), moved, AREA),
        Outcome::Unbound
    );
    // Within the distance it still is one.
    router.press(scene(RTL), Button::Left, left, none(), 1);
    let near = Point {
        x: left.x + 5.0,
        y: left.y - 5.0,
    };
    assert_eq!(
        router.moved(Context::Viewer, near, none(), Some(Button::Left)),
        None
    );
    assert_eq!(
        command(router.release_tap(scene(RTL), Button::Left, none(), near, AREA)),
        Some(CommandId::NextPage)
    );
    // Other buttons, modifiers, held buttons, loupe mode and text fields.
    let shift = Modifiers {
        shift: true,
        ..none()
    };
    for button in [Button::Right, Button::Middle] {
        router.press(scene(RTL), button, left, none(), 1);
        assert_eq!(
            router.release_tap(scene(RTL), button, none(), left, AREA),
            Outcome::Unbound,
            "{button:?}"
        );
    }
    router.press(scene(RTL), Button::Left, left, shift, 1);
    assert_eq!(
        router.release_tap(scene(RTL), Button::Left, shift, left, AREA),
        Outcome::Unbound
    );
    router.press(scene(RTL), Button::Middle, left, none(), 1);
    router.press(scene(RTL), Button::Left, left, none(), 1);
    assert_eq!(
        router.release_tap(scene(RTL), Button::Left, none(), left, AREA),
        Outcome::Unbound,
        "a click with another button held is a chord"
    );
    router.reset();
    let loupe = Scene {
        context: Context::ViewerLoupe {
            wheel_scaling: false,
        },
        ..scene(RTL)
    };
    router.press(loupe, Button::Left, left, none(), 1);
    assert_eq!(
        router.release_tap(loupe, Button::Left, none(), left, AREA),
        Outcome::Unbound
    );
    let typing = Scene {
        context: Context::TextInput,
        ..scene(RTL)
    };
    router.press(typing, Button::Left, left, none(), 1);
    assert_eq!(
        router.release_tap(typing, Button::Left, none(), left, AREA),
        Outcome::Captured
    );
    // Off the page area, such as over the toolbar, is no tap.
    router.press(scene(RTL), Button::Left, left, none(), 1);
    let toolbar = Point { x: 40.0, y: 10.0 };
    assert_eq!(
        router.release_tap(scene(RTL), Button::Left, none(), toolbar, AREA),
        Outcome::Unbound
    );
    // And a plain release is never a tap.
    router.press(scene(RTL), Button::Left, left, none(), 1);
    assert_eq!(
        router.release(scene(RTL), Button::Left, none()),
        Outcome::Unbound
    );
}

#[test]
fn an_edited_grid_moves_the_zones_and_a_mirroring_one_follows_the_book() {
    // A narrow left column of a quarter, mirrored for right-to-left books.
    let grid = TapZoneGrid::new(0.25, 0.5, None, true).unwrap();
    let mut router = unbound_click_router(Some(grid));
    assert_eq!(router.tap_grid(), &grid);
    // At 30% of the width: right of the split in a left-to-right book...
    let at = Point { x: 120.0, y: 80.0 };
    assert_eq!(
        command(tap(&mut router, LTR, at)),
        Some(CommandId::NextPage)
    );
    // ... and inside the mirrored left column of a right-to-left one.
    assert_eq!(
        command(tap(&mut router, RTL, at)),
        Some(CommandId::NextPage)
    );
    // 80% of the width: the right side in LTR; mirrored, the right side too.
    let far = Point { x: 320.0, y: 80.0 };
    assert_eq!(
        command(tap(&mut router, LTR, far)),
        Some(CommandId::NextPage)
    );
    // The two orders differ where the narrow column is: 10% of the width.
    let edge = Point { x: 40.0, y: 80.0 };
    assert_eq!(
        command(tap(&mut router, LTR, edge)),
        Some(CommandId::PreviousPage)
    );
    assert_eq!(
        command(tap(&mut router, RTL, edge)),
        Some(CommandId::NextPage)
    );
    // The column the mirror moved to is on the right.
    let mirrored_column = Point { x: 380.0, y: 80.0 };
    assert_eq!(
        command(tap(&mut router, RTL, mirrored_column)),
        Some(CommandId::PreviousPage)
    );
    // Reconfiguring keeps the grid.
    let settings = *router.settings();
    router
        .reconfigure(settings, &Overrides::new(settings.preset))
        .unwrap();
    assert_eq!(router.tap_grid(), &grid);
    // Sanity: tap zones follow the same grid the router reports.
    assert_eq!(
        router.tap_grid().zone_in(AREA, edge, RTL),
        Some(TapZone::L1)
    );
}
