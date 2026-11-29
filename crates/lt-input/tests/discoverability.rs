//! The discoverability tools' input model, through the public router: key
//! sequences that wait after a prefix for the which-key overlay, and the
//! binding inspector's account of what any input does in each context.

use std::time::Duration;

use lt_command::{CommandId, InputScheme, InputSettings, PageReadOrder, Preset};
use lt_core::book_setting::ReadOrder;
use lt_input::{
    Assignment, Chord, Context, Explanation, Input, InputRouter, KeySequence, Modifiers, Next,
    Origin, Outcome, Overrides, Scene, Scope, ScopeState, ShadowedBy, Slot, TapZone, Trigger,
    Verdict, mouse::Point, sequence::TIMEOUT, trigger::Button,
};

const RTL: ReadOrder = ReadOrder::RightToLeft;
const LTR: ReadOrder = ReadOrder::LeftToRight;

fn scene(context: Context, at_ms: u64) -> Scene {
    Scene {
        context,
        book: RTL,
        at: Duration::from_millis(at_ms),
    }
}

fn viewer(at_ms: u64) -> Scene {
    scene(Context::Viewer, at_ms)
}

fn chord(text: &str) -> Chord {
    text.parse().unwrap()
}

fn sequence(text: &str) -> KeySequence {
    text.parse().unwrap()
}

fn slot(command: CommandId) -> Slot {
    Slot {
        command,
        variant: 0,
    }
}

fn router() -> InputRouter {
    InputRouter::new(InputSettings::default(), &Overrides::new(Preset::default())).unwrap()
}

/// A router where the user bound `text` to `command` alone.
fn rebound(command: CommandId, text: &str) -> InputRouter {
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        slot(command),
        vec![Assignment {
            trigger: text.parse().unwrap(),
            argument: None,
        }],
    );
    InputRouter::new(InputSettings::default(), &overrides).unwrap()
}

fn ran(outcome: Outcome) -> CommandId {
    match outcome {
        Outcome::Run { invocation, times } => {
            assert_eq!(times, 1);
            invocation.id()
        }
        other => panic!("expected a command, got {other:?}"),
    }
}

fn explain(router: &InputRouter, scene: Scene, text: &str) -> Explanation {
    router.explain(scene, text.parse::<Input>().unwrap())
}

/// The command that runs and the slot whose binding runs it.
fn runs(explanation: &Explanation) -> (CommandId, Slot, Origin) {
    match &explanation.verdict {
        Verdict::Runs { invocation, bound } => (invocation.id(), bound.slot, bound.origin),
        other => panic!("{} does not run a command: {other:?}", explanation.input),
    }
}

fn states(explanation: &Explanation) -> Vec<(Scope, ScopeState)> {
    explanation
        .scopes
        .iter()
        .map(|report| (report.scope, report.state))
        .collect()
}

fn shadowed(explanation: &Explanation) -> Vec<(CommandId, Origin, ShadowedBy)> {
    explanation
        .shadowed
        .iter()
        .map(|shadowed| {
            (
                shadowed.bound.slot.command,
                shadowed.bound.origin,
                shadowed.by,
            )
        })
        .collect()
}

fn continuations(router: &InputRouter) -> Vec<(String, CommandId)> {
    router
        .continuations()
        .into_iter()
        .map(|continuation| match continuation.next {
            Next::Runs(binding) => (continuation.chord.to_string(), binding.invocation.id()),
            Next::Prefix { .. } => panic!("the roster's sequences have two chords"),
        })
        .collect()
}

#[test]
fn a_prefix_waits_and_the_next_chord_completes_or_cancels_it() {
    let mut router = router();
    assert_eq!(
        router.key(viewer(0), chord("Ctrl+K"), false),
        Outcome::Pending(sequence("Ctrl+K"))
    );
    assert_eq!(router.pending(), Some(sequence("Ctrl+K")));
    assert_eq!(
        continuations(&router),
        [
            ("i".into(), CommandId::BindingInspector),
            ("o".into(), CommandId::QuickOpen),
            ("p".into(), CommandId::CommandPalette),
            ("s".into(), CommandId::OpenSettings),
        ]
    );
    assert_eq!(
        ran(router.key(viewer(10), chord("i"), false)),
        CommandId::BindingInspector
    );
    assert_eq!(router.pending(), None);
    assert!(router.continuations().is_empty());

    // Escape cancels, and does nothing else.
    router.key(viewer(20), chord("Ctrl+K"), false);
    assert_eq!(
        router.key(viewer(30), chord("Escape"), false),
        Outcome::Cancelled
    );
    assert_eq!(router.pending(), None);

    // A chord that continues nothing cancels, and does not run its own
    // binding: F alone fits the page.
    router.key(viewer(40), chord("Ctrl+K"), false);
    assert_eq!(
        router.key(viewer(50), chord("f"), false),
        Outcome::Cancelled
    );
    assert!(Outcome::Cancelled.consumed());
    assert_eq!(
        ran(router.key(viewer(60), chord("f"), false)),
        CommandId::FitToWindow
    );

    // The prefix held down repeats without continuing the sequence.
    router.key(viewer(70), chord("Ctrl+K"), false);
    assert_eq!(router.key(viewer(80), chord("Ctrl+K"), true), Outcome::Held);
    assert_eq!(router.pending(), Some(sequence("Ctrl+K")));
    assert_eq!(
        ran(router.key(viewer(90), chord("o"), false)),
        CommandId::QuickOpen
    );
    // A repeat with nothing waiting starts no sequence.
    assert_eq!(router.key(viewer(95), chord("Ctrl+K"), true), Outcome::Held);
    assert_eq!(router.pending(), None);
}

#[test]
fn a_waiting_sequence_times_out_and_the_late_chord_starts_afresh() {
    let timeout = u64::try_from(TIMEOUT.as_millis()).unwrap();
    let mut router = router();
    router.key(viewer(1000), chord("Ctrl+K"), false);
    assert_eq!(
        ran(router.key(viewer(1000 + timeout - 1), chord("p"), false)),
        CommandId::CommandPalette
    );
    router.key(viewer(1000), chord("Ctrl+K"), false);
    // P alone is NeeView's page list.
    assert_eq!(
        ran(router.key(viewer(1000 + timeout), chord("p"), false)),
        CommandId::TogglePageList
    );
    // The overlay's timer ends it without a key.
    router.key(viewer(0), chord("Ctrl+K"), false);
    assert!(!router.expire(Duration::from_millis(timeout - 1)));
    assert!(router.pending().is_some());
    assert!(router.expire(Duration::from_millis(timeout)));
    assert_eq!(router.pending(), None);
    assert!(!router.expire(Duration::from_millis(timeout * 2)));
    router.key(viewer(0), chord("Ctrl+K"), false);
    assert!(router.cancel_sequence());
    assert!(!router.cancel_sequence());
}

#[test]
fn only_the_viewer_waits_and_a_composition_is_never_intercepted() {
    let mut router = router();
    // A text field takes the keyboard from a waiting sequence.
    router.key(viewer(0), chord("Ctrl+K"), false);
    assert_eq!(
        router.key(scene(Context::TextInput, 10), chord("i"), false),
        Outcome::Captured
    );
    assert_eq!(router.pending(), None);
    // In a field the prefix is the field's, and while an input method
    // composes every key is the engine's.
    for context in [Context::TextInput, Context::Composing] {
        for key in ["Ctrl+K", "i", "Escape", "Enter", "Down", "Space"] {
            assert_eq!(
                router.key(scene(context, 20), chord(key), false),
                Outcome::Captured,
                "{context:?} {key}"
            );
            assert_eq!(router.pending(), None, "{context:?} {key}");
        }
    }
    router.key(viewer(30), chord("Ctrl+K"), false);
    router.key(scene(Context::Composing, 40), chord("o"), false);
    assert_eq!(router.pending(), None, "composing ends the wait too");

    // The mouse, the wheel, losing focus and a new keymap end it.
    let origin = Point { x: 10.0, y: 10.0 };
    router.key(viewer(50), chord("Ctrl+K"), false);
    router.press(viewer(60), Button::Left, origin, Modifiers::default(), 1);
    assert_eq!(router.pending(), None);
    router.release(viewer(70), Button::Left, Modifiers::default());
    router.key(viewer(80), chord("Ctrl+K"), false);
    let wheel = router.wheel(viewer(90), Modifiers::default(), false, -120.0);
    assert_eq!(ran(wheel), CommandId::NextScrollPage);
    assert_eq!(router.pending(), None);
    router.key(viewer(100), chord("Ctrl+K"), false);
    router.reset();
    assert_eq!(router.pending(), None);
    router.key(viewer(110), chord("Ctrl+K"), false);
    router
        .reconfigure(InputSettings::default(), &Overrides::default())
        .unwrap();
    assert_eq!(router.pending(), None);
}

#[test]
fn a_trigger_the_user_puts_on_the_prefix_takes_the_sequences_under_it() {
    let mut router = rebound(CommandId::ZoomIn, "Ctrl+K");
    assert_eq!(
        ran(router.key(viewer(0), chord("Ctrl+K"), false)),
        CommandId::ZoomIn
    );
    assert_eq!(router.pending(), None);
    let explanation = explain(&router, viewer(0), "Ctrl+K I");
    assert_eq!(
        runs(&explanation),
        (CommandId::ZoomIn, slot(CommandId::ZoomIn), Origin::User)
    );
    assert_eq!(explanation.used, 1, "only the first chord is used");
    assert_eq!(
        shadowed(&explanation),
        [(
            CommandId::BindingInspector,
            Origin::Leafturn,
            ShadowedBy::FirstChord(slot(CommandId::ZoomIn))
        )]
    );
    // The which-key prefix is no longer one.
    assert!(matches!(
        explain(&router, viewer(0), "Ctrl+K").verdict,
        Verdict::Runs { .. }
    ));
}

#[test]
fn the_inspector_explains_a_key_in_each_scope() {
    let router = router();
    let fit = explain(&router, viewer(0), "f");
    assert_eq!(
        runs(&fit),
        (
            CommandId::FitToWindow,
            slot(CommandId::FitToWindow),
            Origin::Leafturn
        )
    );
    assert_eq!(states(&fit), [(Scope::Viewer, ScopeState::Decides)]);
    assert_eq!((fit.used, fit.context), (1, Context::Viewer));
    assert!(fit.shadowed.is_empty());
    assert_eq!(
        fit.runs().map(|invocation| invocation.id()),
        Some(CommandId::FitToWindow)
    );

    // A text field keeps the viewer's command from running.
    let typed = explain(&router, scene(Context::TextInput, 0), "f");
    assert_eq!(typed.verdict, Verdict::Captured(Scope::TextInput));
    assert_eq!(
        states(&typed),
        [
            (Scope::TextInput, ScopeState::Decides),
            (Scope::Viewer, ScopeState::Shadowed)
        ]
    );
    assert_eq!(
        shadowed(&typed),
        [(
            CommandId::FitToWindow,
            Origin::Leafturn,
            ShadowedBy::Scope(Scope::TextInput)
        )]
    );
    assert_eq!(
        (typed.runs(), typed.deciding()),
        (None, Some(Scope::TextInput))
    );

    // An application command reaches past it, but not past a composition.
    let settings = explain(&router, scene(Context::TextInput, 0), "Ctrl+OemComma");
    assert_eq!(runs(&settings).0, CommandId::OpenSettings);
    assert_eq!(
        states(&settings),
        [
            (Scope::TextInput, ScopeState::Passes),
            (Scope::Viewer, ScopeState::Decides)
        ]
    );
    let composing = explain(&router, scene(Context::Composing, 0), "Ctrl+OemComma");
    assert_eq!(composing.verdict, Verdict::Captured(Scope::Composition));
    assert_eq!(
        states(&composing),
        [
            (Scope::Composition, ScopeState::Decides),
            (Scope::TextInput, ScopeState::Passes),
            (Scope::Viewer, ScopeState::Shadowed)
        ]
    );
    assert_eq!(
        states(&explain(&router, scene(Context::Composing, 0), "f")),
        [
            (Scope::Composition, ScopeState::Decides),
            (Scope::TextInput, ScopeState::Shadowed),
            (Scope::Viewer, ScopeState::Shadowed)
        ]
    );

    // A prefix waits in the viewer, and is the field's in a field.
    let prefix = explain(&router, viewer(0), "Ctrl+K");
    let Verdict::Waits(next) = &prefix.verdict else {
        panic!("Ctrl+K waits: {:?}", prefix.verdict);
    };
    assert_eq!(next.len(), 4);
    assert_eq!(states(&prefix), [(Scope::Viewer, ScopeState::Decides)]);
    let in_field = explain(&router, scene(Context::TextInput, 0), "Ctrl+K");
    assert_eq!(in_field.verdict, Verdict::Captured(Scope::TextInput));
    assert_eq!(in_field.scopes[1].state, ScopeState::Shadowed);
    assert!(in_field.shadowed.is_empty());

    let unbound = explain(&router, viewer(0), "Ctrl+Alt+Z");
    assert_eq!(unbound.verdict, Verdict::Unbound);
    assert_eq!(states(&unbound), [(Scope::Viewer, ScopeState::Passes)]);
    assert_eq!(unbound.deciding(), None);

    let quiet = InputRouter::new(
        InputSettings {
            access_key_enabled: false,
            ..InputSettings::default()
        },
        &Overrides::default(),
    )
    .unwrap();
    assert_eq!(
        explain(&quiet, viewer(0), "Alt+X").verdict,
        Verdict::AccessKey
    );
    assert_eq!(
        explain(&quiet, viewer(0), "Alt+X I").verdict,
        Verdict::AccessKey
    );
    assert_eq!(router.pending(), None, "explaining starts nothing");
}

#[test]
fn the_inspector_follows_a_sequence_chord_by_chord() {
    let router = router();
    let inspector = explain(&router, viewer(0), "Ctrl+K I");
    assert_eq!(
        runs(&inspector),
        (
            CommandId::BindingInspector,
            slot(CommandId::BindingInspector),
            Origin::Leafturn
        )
    );
    assert_eq!(inspector.used, 2);
    for (text, used) in [("Ctrl+K X", 2), ("Ctrl+K Escape", 2)] {
        let broken = explain(&router, viewer(0), text);
        assert_eq!(
            (broken.verdict.clone(), broken.used),
            (Verdict::Cancelled, used),
            "{text}"
        );
        assert_eq!(states(&broken), [(Scope::Viewer, ScopeState::Decides)]);
    }
    // A complete sequence runs, and the chords after it are keys of their own.
    let longer = explain(&router, viewer(0), "Ctrl+K I O");
    let Verdict::Runs { bound, .. } = longer.verdict else {
        panic!("Ctrl+K I runs");
    };
    assert_eq!(
        (bound.input, longer.used),
        (Input::Sequence(sequence("Ctrl+K I")), 2)
    );

    let field = explain(&router, scene(Context::TextInput, 0), "Ctrl+K I");
    assert_eq!(field.verdict, Verdict::Captured(Scope::TextInput));
    assert_eq!(
        shadowed(&field),
        [(
            CommandId::BindingInspector,
            Origin::Leafturn,
            ShadowedBy::Scope(Scope::TextInput)
        )]
    );
    assert_eq!(
        explain(&router, scene(Context::Composing, 0), "Ctrl+K I").verdict,
        Verdict::Captured(Scope::Composition)
    );
    let settings = explain(&router, scene(Context::TextInput, 0), "Ctrl+OemComma X");
    assert_eq!(
        (runs(&settings).0, settings.used),
        (CommandId::OpenSettings, 1)
    );
    let unbound = explain(&router, viewer(0), "Ctrl+Alt+Z I");
    assert_eq!((unbound.verdict, unbound.used), (Verdict::Unbound, 1));
}

#[test]
fn the_inspector_explains_clicks_wheels_gestures_and_taps() {
    let router = router();
    let preset = Origin::Preset(Preset::default());
    let left = explain(&router, viewer(0), "LeftClick");
    assert_eq!(
        runs(&left),
        (CommandId::NextPage, slot(CommandId::NextPage), preset)
    );
    // A left-to-right book runs the partner of a reversible binding.
    let reversed = explain(
        &router,
        Scene {
            book: LTR,
            ..viewer(0)
        },
        "LeftClick",
    );
    assert_eq!(runs(&reversed).0, CommandId::PreviousPage);
    assert_eq!(runs(&reversed).1, slot(CommandId::NextPage));
    // The vertical wheel does not reverse unless asked to.
    let wheel = explain(
        &router,
        Scene {
            book: LTR,
            ..viewer(0)
        },
        "WheelDown",
    );
    assert_eq!(runs(&wheel).0, CommandId::NextScrollPage);
    assert_eq!(
        explain(&router, viewer(0), "WheelLeft").verdict,
        Verdict::Unbound
    );

    let gesture = explain(&router, viewer(0), "Gesture:UD");
    assert_eq!(
        runs(&gesture),
        (CommandId::ReloadBook, slot(CommandId::ReloadBook), preset)
    );
    let tap = explain(&router, viewer(0), "TouchL1");
    assert_eq!(runs(&tap).0, CommandId::NextPage);
    let tap_ltr = explain(
        &router,
        Scene {
            book: LTR,
            ..viewer(0)
        },
        "TouchL1",
    );
    assert_eq!(runs(&tap_ltr).0, CommandId::PreviousPage, "touch reverses");

    let field = explain(&router, scene(Context::TextInput, 0), "LeftClick");
    assert_eq!(field.verdict, Verdict::Captured(Scope::TextInput));
    assert_eq!(
        states(&field),
        [
            (Scope::TextInput, ScopeState::Decides),
            (Scope::Viewer, ScopeState::Shadowed)
        ]
    );
    assert_eq!(
        shadowed(&field),
        [(
            CommandId::NextPage,
            preset,
            ShadowedBy::Scope(Scope::TextInput)
        )]
    );
    assert_eq!(
        explain(&router, scene(Context::Composing, 0), "Gesture:UD").verdict,
        Verdict::Captured(Scope::Composition)
    );
    let middle = explain(&router, scene(Context::TextInput, 0), "MiddleClick");
    assert_eq!(
        states(&middle),
        [
            (Scope::TextInput, ScopeState::Decides),
            (Scope::Viewer, ScopeState::Passes)
        ]
    );
    assert_eq!(
        states(&explain(&router, viewer(0), "MiddleClick")),
        [(Scope::Viewer, ScopeState::Passes)]
    );
}

#[test]
fn a_users_binding_wins_and_the_default_it_took_is_listed() {
    let bookmark = rebound(CommandId::BookmarkToggle, "LeftClick");
    let left = explain(&bookmark, viewer(0), "LeftClick");
    assert_eq!(
        runs(&left),
        (
            CommandId::BookmarkToggle,
            slot(CommandId::BookmarkToggle),
            Origin::User
        )
    );
    assert_eq!(
        shadowed(&left),
        [(
            CommandId::NextPage,
            Origin::Preset(Preset::default()),
            ShadowedBy::Binding(slot(CommandId::BookmarkToggle))
        )]
    );
    let zoom = rebound(CommandId::ZoomIn, "F");
    assert_eq!(
        shadowed(&explain(&zoom, viewer(0), "f")),
        [(
            CommandId::FitToWindow,
            Origin::Leafturn,
            ShadowedBy::Binding(slot(CommandId::ZoomIn))
        )]
    );
    // In a field both lose: the one that would run to the field, the other
    // to the binding that took it.
    assert_eq!(
        shadowed(&explain(&zoom, scene(Context::TextInput, 0), "f")),
        [
            (
                CommandId::ZoomIn,
                Origin::User,
                ShadowedBy::Scope(Scope::TextInput)
            ),
            (
                CommandId::FitToWindow,
                Origin::Leafturn,
                ShadowedBy::Binding(slot(CommandId::ZoomIn))
            )
        ]
    );

    // User-overridden gestures and tap zones report Origin::User and the
    // preset bindings they shadow.
    let mut overrides = Overrides::new(Preset::default());
    overrides.set_gestures(slot(CommandId::RotateRight), vec!["UD".parse().unwrap()]);
    overrides.set_taps(slot(CommandId::FirstPage), vec![TapZone::L1]);
    let custom = InputRouter::new(InputSettings::default(), &overrides).unwrap();
    let ud = explain(&custom, viewer(0), "Gesture:UD");
    assert_eq!(
        runs(&ud),
        (
            CommandId::RotateRight,
            slot(CommandId::RotateRight),
            Origin::User
        )
    );
    assert_eq!(
        shadowed(&ud),
        [(
            CommandId::ReloadBook,
            Origin::Preset(Preset::default()),
            ShadowedBy::Binding(slot(CommandId::RotateRight))
        )]
    );
    let l1 = explain(&custom, viewer(0), "TouchL1");
    assert_eq!(
        runs(&l1),
        (
            CommandId::FirstPage,
            slot(CommandId::FirstPage),
            Origin::User
        )
    );
    assert_eq!(
        shadowed(&l1),
        [(
            CommandId::NextPage,
            Origin::Preset(Preset::default()),
            ShadowedBy::Binding(slot(CommandId::FirstPage))
        )]
    );
}

#[test]
fn recognised_gestures_and_taps_run_through_the_router() {
    let mut router = router();
    let ud = "UD".parse().unwrap();
    assert_eq!(ran(router.gesture(viewer(0), ud)), CommandId::ReloadBook);
    assert_eq!(
        router.gesture(viewer(0), "DU".parse().unwrap()),
        Outcome::Unbound
    );
    assert_eq!(
        router.gesture(scene(Context::TextInput, 0), ud),
        Outcome::Captured
    );
    assert_eq!(ran(router.tap(viewer(0), TapZone::L1)), CommandId::NextPage);
    let ltr = Scene {
        book: LTR,
        ..viewer(0)
    };
    assert_eq!(ran(router.tap(ltr, TapZone::L1)), CommandId::PreviousPage);
    assert_eq!(router.tap(viewer(0), TapZone::Center), Outcome::Unbound);
    // A gesture ends a waiting sequence, as the mouse does.
    router.key(viewer(0), chord("Ctrl+K"), false);
    router.tap(viewer(0), TapZone::R1);
    assert_eq!(router.pending(), None);
    // The left-to-right preset swaps the page pairs' gestures.
    let swapped = InputRouter::new(
        InputSettings {
            preset: Preset {
                scheme: InputScheme::TypeA,
                order: PageReadOrder::LeftToRight,
            },
            ..InputSettings::default()
        },
        &Overrides::default(),
    )
    .unwrap();
    let explanation = swapped.explain(
        Scene {
            book: LTR,
            ..viewer(0)
        },
        Input::Gesture("L".parse().unwrap()),
    );
    assert_eq!(runs(&explanation).0, CommandId::PreviousPage);
    assert!(matches!(
        swapped
            .explain(viewer(0), Input::Trigger(Trigger::Key(chord("Ctrl+G"))))
            .verdict,
        Verdict::Runs { .. }
    ));
}
