use std::time::Duration;

use gpui_kit::{EntityInputHandler as _, TestApp, TestAppWindow};
use lt_input::{Chord, Context as InputContext, Continuation, Next, Scope};
use lt_theme::{BackgroundMode, ColorToken};

use super::*;
use crate::reader::{
    ReaderOptions,
    tests::{indices, page},
    theme::chrome_contrast::{BUILT_INS, contrast, over, theme},
};

const PAGES: usize = 5;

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
            "Which key".into(),
            ReaderOptions::default(),
            || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    settle(app, &mut window);
    window
}

/// A chord, the label beside it, and whether more chords follow it.
type Row = (String, String, bool);

fn shown(window: &TestAppWindow<ReaderView>) -> Option<(String, Vec<Row>)> {
    window.read(|view, _| {
        view.which_key().map(|(pressed, rows)| {
            (
                pressed,
                rows.into_iter()
                    .map(|row| (row.chord, row.label, row.prefix))
                    .collect(),
            )
        })
    })
}

/// Everything a key on the page could change, and who has the keyboard.
fn page_state(window: &mut TestAppWindow<ReaderView>) -> String {
    window.update(|view, window, _| {
        format!(
            "{:?}",
            (
                indices(view),
                view.palette_open(),
                view.quick_open_open(),
                view.inspector_open(),
                view.focus.is_focused(window),
                window.is_fullscreen(),
            )
        )
    })
}

#[test]
fn a_prefix_lists_what_can_follow_it_and_the_wait_ends_on_any_outcome() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    assert_eq!(shown(&window), None);
    let before = page_state(&mut window);

    window.simulate_keystroke("ctrl-k");
    window.draw();
    let (pressed, rows) = shown(&window).expect("Ctrl+K waits");
    assert_eq!(pressed, "Ctrl+k");
    assert_eq!(
        rows,
        [
            ("i".into(), "Binding inspector".into(), false),
            ("o".into(), "Quick open".into(), false),
            ("p".into(), "Command palette".into(), false),
            ("s".into(), "Open settings".into(), false),
        ]
    );
    // The overlay never takes the keyboard.
    assert_eq!(page_state(&mut window), before);

    // A repeat of the prefix is not the next chord, and the wait goes on.
    window.simulate_keystroke("shift");
    assert!(shown(&window).is_some());

    // A chord that continues nothing ends it, and does nothing else.
    window.simulate_keystroke("x");
    assert_eq!(shown(&window), None);
    assert_eq!(page_state(&mut window), before);
    assert!(window.read(|view, _| view.input().pending().is_none()));

    // Escape cancels, and is not the page's Escape.
    window.simulate_keystroke("ctrl-k");
    assert!(shown(&window).is_some());
    window.simulate_keystroke("escape");
    assert_eq!(shown(&window), None);
    assert_eq!(page_state(&mut window), before);

    // The chord that completes the sequence runs its command and ends it.
    window.simulate_keystroke("ctrl-k");
    window.simulate_keystroke("p");
    window.draw();
    assert_eq!(shown(&window), None);
    assert!(window.read(|view, _| view.palette_open()));
    window.simulate_keystroke("escape");
    assert_eq!(page_state(&mut window), before);

    window.simulate_keystroke("ctrl-k");
    window.simulate_keystroke("i");
    assert_eq!(shown(&window), None);
    assert!(window.read(|view, _| view.inspector_open()));
    window.simulate_keystroke("escape");
    assert_eq!(page_state(&mut window), before);

    window.simulate_keystroke("ctrl-k");
    window.simulate_keystroke("o");
    assert!(window.read(|view, _| view.quick_open_open()));
    window.simulate_keystroke("escape");
    assert_eq!(page_state(&mut window), before);
}

#[test]
fn a_sequence_that_waits_too_long_is_forgotten() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_keystroke("ctrl-k");
    assert!(shown(&window).is_some());

    app.advance_clock(sequence::TIMEOUT - Duration::from_millis(100));
    app.run_until_parked();
    assert!(shown(&window).is_some(), "still waiting just before");
    assert!(window.read(|view, _| view.input().pending().is_some()));

    app.advance_clock(Duration::from_millis(200));
    app.run_until_parked();
    window.draw();
    assert_eq!(shown(&window), None);
    assert!(window.read(|view, _| view.input().pending().is_none()));

    // A chord after the wait is an ordinary chord: it does not complete
    // the forgotten sequence.
    window.simulate_keystroke("p");
    assert!(!window.read(|view, _| view.palette_open()));
}

#[test]
fn leaving_the_window_or_changing_the_keymap_forgets_a_waiting_sequence() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_keystroke("ctrl-k");
    assert!(shown(&window).is_some());
    window.update(|view, window, cx| {
        view.input.reset();
        view.sync_which_key(window, cx);
    });
    assert_eq!(shown(&window), None);
}

#[test]
fn text_fields_and_compositions_never_start_or_see_a_sequence() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);

    // A field owns Ctrl+K: it is no prefix there.
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("ne");
    window.simulate_keystroke("ctrl-k");
    assert_eq!(shown(&window), None);
    assert!(window.read(|view, _| view.input().pending().is_none()));

    // A composition keeps every key, Ctrl+K included.
    window.update(|view, window, cx| {
        let field = view.palette.field().clone();
        field.update(cx, |field, cx| {
            field.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
        });
    });
    window.draw();
    window.simulate_keystroke("ctrl-k");
    window.simulate_keystroke("ctrl-k");
    assert_eq!(shown(&window), None);
    assert!(window.read(|view, _| view.input().pending().is_none()));
    let text = window.read(|view, cx| view.palette.field().read(cx).value().to_string());
    assert_eq!(text, "neにほ", "no key was typed beside the preedit");
    assert_eq!(
        window.update(|view, window, cx| view.scene(window, cx).context),
        InputContext::Composing
    );
}

#[test]
fn a_chord_with_more_sequences_beyond_it_says_how_many() {
    let mut app = TestApp::new();
    let window = open(&mut app);
    let row = |next| {
        window.read(|view, _| {
            view.continuation_row(&Continuation {
                chord: "g".parse::<Chord>().unwrap(),
                next,
                scope: Scope::Viewer,
            })
        })
    };
    let one = row(Next::Prefix { commands: 1 });
    assert_eq!(
        (one.chord.as_str(), one.label.as_str(), one.prefix),
        ("g", "1 command…", true)
    );
    assert_eq!(row(Next::Prefix { commands: 3 }).label, "3 commands…");
    assert_eq!(one.spoken(), "g, 1 command…");
}

#[test]
fn the_overlay_is_drawn_while_a_sequence_waits_and_its_colours_pass_wcag() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_keystroke("ctrl-k");
    window.draw();
    assert!(window.read(|view, _| view.which_key_overlay(0.0).is_some()));
    window.simulate_keystroke("escape");
    window.draw();
    assert!(window.read(|view, _| view.which_key_overlay(0.0).is_none()));

    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let ink = theme.color(ColorToken::OsdForeground);
        let surface = over(theme.osd_background(BackgroundMode::Themed), 1.0, [0.0; 3]);
        for (pair, fraction, minimum) in [
            ("command title and chord", 1.0, 4.5),
            ("prefix label and hint", alpha::MUTED_TEXT, 4.5),
            ("keycap outline", alpha::HOVER_BORDER, 3.0),
        ] {
            let ratio = contrast(over(ink, fraction, surface), surface);
            assert!(
                ratio >= minimum,
                "{name} {pair} is {ratio:.2}:1, needs {minimum}:1"
            );
        }
    }
}
