//! A native input method composing in a text field: what the field keeps, and
//! what the router lets past it.

use std::time::Duration;

use lt_command::{CommandId, InputSettings, Preset};
use lt_core::book_setting::ReadOrder;
use lt_input::{
    Assignment, Chord, Composition, Context, Ime, InputRouter, Modifiers, Outcome, Overrides,
    Scene, Slot, Trigger, mouse::Point, trigger::Button,
};

fn scene(context: Context) -> Scene {
    Scene {
        context,
        book: ReadOrder::RightToLeft,
        at: Duration::ZERO,
    }
}

fn chord(text: &str) -> Chord {
    text.parse().unwrap()
}

/// A router whose keymap also binds the keys an input method uses while it
/// composes to application commands, which is the worst a user can configure.
fn router_with_keys_on_application_commands(settings: InputSettings) -> InputRouter {
    let mut overrides = Overrides::new(settings.preset);
    for (command, key) in [
        (CommandId::CommandPalette, "Escape"),
        (CommandId::FocusReader, "Enter"),
        (CommandId::CloseApplication, "Backspace"),
        (CommandId::Fullscreen, "Down"),
        (CommandId::CycleStretch, "Space"),
    ] {
        overrides.set(
            Slot {
                command,
                variant: 0,
            },
            vec![Assignment {
                trigger: key.parse::<Trigger>().unwrap(),
                argument: None,
            }],
        );
    }
    InputRouter::new(settings, &overrides).unwrap()
}

/// Every chord the keymap binds, and the keys an engine reads.
fn keys(router: &InputRouter) -> Vec<Chord> {
    let keymap = router.keymap();
    let mut chords: Vec<Chord> = keymap
        .slots()
        .flat_map(|slot| keymap.assignments(slot).iter().copied())
        .filter_map(|assignment| match assignment.trigger {
            Trigger::Key(chord) => Some(chord),
            _ => None,
        })
        .collect();
    chords.extend(
        [
            "Escape",
            "Enter",
            "Space",
            "Backspace",
            "Delete",
            "Tab",
            "Left",
            "Right",
            "Up",
            "Down",
            "PageUp",
            "PageDown",
            "Home",
            "End",
            "F6",
            "F11",
            "Ctrl+Shift+P",
            "Ctrl+OemComma",
            "Alt+x",
            "n",
        ]
        .map(chord),
    );
    chords
}

/// No key, held or not, no click and no wheel turn does anything beyond the
/// field while `field` composes.
fn assert_nothing_leaks(router: &mut InputRouter, field: &Composition) {
    let scene = scene(field.context());
    for key in keys(router) {
        for repeat in [false, true] {
            assert_eq!(
                router.key(scene, key, repeat),
                Outcome::Captured,
                "{key} while composing {:?}",
                field.marked()
            );
        }
    }
    let origin = Point { x: 5.0, y: 5.0 };
    assert_eq!(
        router.press(scene, Button::Left, origin, Modifiers::default(), 2),
        Outcome::Captured
    );
    assert_eq!(
        router.release(scene, Button::Left, Modifiers::default()),
        Outcome::Captured
    );
    assert_eq!(
        router.wheel(scene, Modifiers::default(), false, -120.0),
        Outcome::Captured
    );
}

#[test]
fn composition_commits_once_and_cancel_leaves_no_query_or_global_shortcut() {
    let mut router = router_with_keys_on_application_commands(InputSettings::default());
    let mut field = Composition::with_text("ab");
    assert_eq!(field.context(), Context::TextInput);
    // Outside a composition an application command still reaches past the
    // field, on a chord that is not typing or moving the caret.
    assert!(matches!(
        router.key(scene(field.context()), chord("Ctrl+OemComma"), false),
        Outcome::Run { .. }
    ));
    assert_eq!(
        router.key(scene(field.context()), chord("Escape"), false),
        Outcome::Captured,
        "the field owns Escape even when it is bound"
    );

    // Commit: each preedit update is marked, never the query, and no key an
    // engine reads reaches a binding, an application command included.
    for preedit in ["に", "にほ", "にほん"] {
        field.apply(Ime::Preedit(preedit));
        assert_eq!(field.query(), "ab", "{preedit} is not part of the query");
        assert_eq!(field.display(), format!("ab{preedit}"));
        assert_eq!(field.context(), Context::Composing);
        assert_nothing_leaks(&mut router, &field);
    }
    field.apply(Ime::Commit("日本"));
    assert_eq!((field.query(), field.marked()), ("ab日本", None));
    assert_eq!(field.display(), "ab日本", "the commit lands once");
    assert_eq!(field.context(), Context::TextInput);
    assert!(
        matches!(
            router.key(scene(field.context()), chord("Ctrl+OemComma"), false),
            Outcome::Run { .. }
        ),
        "the keyboard is the field's again"
    );
    field.typed("!");
    assert_eq!(field.query(), "ab日本!");

    // A platform that commits through a keystroke, as Wayland does for one
    // character, replaces the preedit once.
    field.apply(Ime::Preedit("e"));
    field.typed("e");
    assert_eq!((field.query(), field.marked()), ("ab日本!e", None));
    field.typed("!");
    assert_eq!(field.query(), "ab日本!e!");

    // Cancel: an engine's empty preedit, its explicit cancel and Escape all
    // clear the mark without touching the query.
    for cancel in [Ime::Preedit(""), Ime::Cancel] {
        field.apply(Ime::Preedit("かな"));
        assert_nothing_leaks(&mut router, &field);
        field.apply(cancel);
        assert_eq!(field.query(), "ab日本!e!", "{cancel:?} leaves the query");
        assert_eq!(field.display(), "ab日本!e!");
        assert_eq!(field.context(), Context::TextInput);
    }

    // Focus moves while composing: the preedit is cancelled, the query is
    // kept, and the next key is the new holder's.
    field.apply(Ime::Preedit("かな"));
    assert_nothing_leaks(&mut router, &field);
    field.lose_focus();
    assert_eq!((field.query(), field.marked()), ("ab日本!e!", None));
    assert_eq!(
        router.key(scene(Context::Viewer), chord("F6"), false),
        Outcome::Unbound,
        "the page sees an ordinary key, with no mark left behind"
    );
}

#[test]
fn composing_leaves_alt_chords_to_the_engine_whether_or_not_access_keys_are_on() {
    for access_key_enabled in [true, false] {
        let settings = InputSettings {
            access_key_enabled,
            preset: Preset::default(),
            ..InputSettings::default()
        };
        let mut router = router_with_keys_on_application_commands(settings);
        let mut field = Composition::new();
        field.apply(Ime::Preedit("あ"));
        assert_eq!(
            router.key(scene(field.context()), chord("Alt+x"), false),
            Outcome::Captured,
            "access keys {access_key_enabled}"
        );
        field.apply(Ime::Cancel);
        assert_eq!(
            router.key(scene(Context::Viewer), chord("Alt+x"), false),
            if access_key_enabled {
                Outcome::Unbound
            } else {
                Outcome::AccessKey
            },
            "back on the page the setting applies again"
        );
    }
}
