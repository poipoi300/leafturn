//! Keys, clicks and the wheel turn pages through registered reader commands.

use super::tests::{indices, page};
use super::{ReaderOptions, ReaderView};
use gpui_kit::{
    AppContext, DispatchEventResult, InputEvent, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ScrollDelta, ScrollEvent, TestApp, TestAppWindow, TouchEvent,
    TouchId, TouchPhase, point, px,
};
use lt_command::{Argument, CommandId, InputScheme, InputSettings, PageReadOrder, Preset};
use lt_core::{
    book_setting::{BookSetting, PageMode, ReadOrder},
    geom::Point,
    pan_zoom::{Geometry, MovementConstraint},
    view_transform::TransformPreferences,
};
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

fn drag_move(window: &mut TestAppWindow<ReaderView>, x: f32, y: f32) {
    held_move(window, at_canvas() + point(px(x), px(y)), MouseButton::Left);
}

fn held_move(
    window: &mut TestAppWindow<ReaderView>,
    position: gpui_kit::Point<gpui_kit::Pixels>,
    button: MouseButton,
) {
    window.simulate_event(MouseMoveEvent {
        position,
        pressed_button: Some(button),
        modifiers: Modifiers::default(),
    });
}

fn dispatch_mouse(
    app: &mut TestApp,
    window: &TestAppWindow<ReaderView>,
    event: impl InputEvent,
) -> DispatchEventResult {
    app.update(|cx| {
        cx.update_window(window.handle().into(), |_, window, cx| {
            window.dispatch_event(event.to_platform_input(), cx)
        })
        .unwrap()
    })
}

fn open_unbounded(app: &mut TestApp) -> TestAppWindow<ReaderView> {
    open(
        app,
        ReaderOptions {
            transforms: TransformPreferences {
                movement: MovementConstraint::None,
                ..TransformPreferences::default()
            },
            ..ReaderOptions::default()
        },
    )
}

fn offset(window: &TestAppWindow<ReaderView>) -> Point {
    window.read(|view, _| view.transforms.manual.offset())
}

fn geometry(window: &TestAppWindow<ReaderView>) -> Geometry {
    window.read(|view, _| view.transforms.geometry.expect("a placed frame"))
}

#[test]
fn canvas_left_drag_pans_past_the_threshold_and_spends_the_click() {
    let mut app = TestApp::new();
    let mut window = open_unbounded(&mut app);
    let before = offset(&window);
    let scale = window.update(|_, window, _| f64::from(window.scale_factor()));
    let expected = |x, y| Point::new(before.x + x * scale, before.y + y * scale);
    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    drag_move(&mut window, 5.0, -5.0);
    assert_eq!(
        offset(&window),
        before,
        "the threshold still allows a click"
    );
    drag_move(&mut window, 20.0, -12.0);
    assert_eq!(offset(&window), expected(20.0, -12.0));
    drag_move(&mut window, 12.0, -24.0);
    assert_eq!(offset(&window), expected(12.0, -24.0));
    window.simulate_mouse_up(at_canvas() + point(px(12.0), px(-24.0)), MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "drag release spent the click");

    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    drag_move(&mut window, -32.0, 4.0);
    let moved = offset(&window);
    assert_ne!(moved, before);
    window.simulate_mouse_up(point(px(-20.0), px(-20.0)), MouseButton::Left);
    drag_move(&mut window, 26.0, 6.0);
    assert_eq!(offset(&window), moved, "a release away ends the drag");

    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    drag_move(&mut window, 5.0, -5.0);
    window.simulate_mouse_up(at_canvas() + point(px(5.0), px(-5.0)), MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(
        shown(&window),
        [START + 1],
        "a fresh short move still clicks"
    );
}

#[test]
fn drag_pan_accumulates_signed_subpixels_at_fractional_display_scale() {
    let mut app = TestApp::new();
    let mut window = open_unbounded(&mut app);
    window.update(|_, window, _| window.set_scale_factor(1.25));
    window.draw();
    let origin = offset(&window);
    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    for step in 0..=32_u16 {
        let step = f32::from(step);
        drag_move(&mut window, 20.0 + step * 0.25, -12.0 - step * 0.5);
    }
    let expected = Point::new(origin.x + 35.0, origin.y - 35.0);
    assert_eq!(offset(&window), expected, "tiny moves add up on both axes");

    drag_move(&mut window, 28.5, -28.5);
    let final_position = at_canvas() + point(px(28.5), px(-28.5));
    window.simulate_mouse_up(final_position, MouseButton::Left);
    assert_eq!(offset(&window), expected);
    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    drag_move(&mut window, 20.5, -12.5);
    assert_eq!(
        offset(&window),
        Point::new(expected.x + 25.0, expected.y - 15.0),
        "a fresh drag starts without the previous fraction"
    );
    window.simulate_mouse_up(at_canvas(), MouseButton::Left);
}

#[test]
fn a_reader_drag_tracks_over_the_occluding_slider_and_returns_without_clicking() {
    let mut app = TestApp::new();
    let mut window = open_unbounded(&mut app);
    let (bar, scale) = window.update(|view, window, _| {
        let height = view.slider_drawn_height(window);
        assert!(height > 0.0, "the slider covers the bottom of the viewport");
        let bar = point(
            at_canvas().x,
            window.viewport_size().height - px(height * 0.5),
        );
        (bar, f64::from(window.scale_factor()))
    });
    let before = offset(&window);
    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    held_move(&mut window, bar, MouseButton::Left);
    let at_bar = offset(&window);
    held_move(&mut window, at_canvas(), MouseButton::Left);
    window.simulate_mouse_up(at_canvas(), MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(
        at_bar,
        Point::new(
            before.x,
            before.y + (f64::from(f32::from(bar.y - at_canvas().y)) * scale).trunc()
        ),
        "the first move crosses the drag threshold over the bar"
    );
    assert_eq!(
        offset(&window),
        before,
        "the reverse movement reaches the reader"
    );
    assert_eq!(
        shown(&window),
        [START],
        "returning to the press does not click"
    );
}

#[test]
fn default_reader_drag_consumes_the_click_and_clamps_zoomed_page_placement() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    window.update(|_, window, _| window.set_scale_factor(1.25));
    window.draw();
    let fitted = geometry(&window);
    let lock = window.read(|view, _| view.transforms.pan_zoom.lock().locked());
    assert_eq!(lock, (true, true));
    let moved = at_canvas() + point(px(80.0), px(40.0));
    window.simulate_mouse_down(at_canvas(), MouseButton::Left);
    held_move(&mut window, moved, MouseButton::Left);
    window.simulate_mouse_up(moved, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(geometry(&window), fitted);
    assert_eq!(shown(&window), [START], "a fitted drag spends the click");

    // Zoom until both axes overflow by a distance the pointer can travel.
    let fraction = (fitted.view.width() + 37.5) / fitted.content.width() - 1.0;
    let zoom = |window: &mut TestAppWindow<ReaderView>, fraction| {
        let zoom = CommandId::ZoomIn
            .spec()
            .invocation(Some(Argument::Zoom {
                fraction,
                snap_to_default: false,
            }))
            .unwrap();
        window.update(|view, window, cx| assert!(view.dispatch_view(zoom, window, cx)));
        window.draw();
    };
    let factor = (1.0 + fraction).sqrt();
    assert!(factor <= 2.0);
    zoom(&mut window, factor - 1.0);
    zoom(&mut window, factor - 1.0);
    let zoomed = geometry(&window);
    assert!(zoomed.content.width() > zoomed.view.width());
    assert!(zoomed.content.height() > zoomed.view.height());
    let right =
        window.update(|_, window, _| point(window.viewport_size().width - px(1.0), at_canvas().y));
    let left = point(px(1.0), at_canvas().y);
    window.simulate_mouse_down(right, MouseButton::Left);
    held_move(&mut window, left, MouseButton::Left);
    let left_edge = geometry(&window);
    assert!((0.0..1.000001).contains(&(left_edge.content.max.x - left_edge.view.max.x)));
    assert_eq!(left_edge.content.min.y, zoomed.content.min.y);
    held_move(&mut window, right, MouseButton::Left);
    let right_edge = geometry(&window);
    let gap = right_edge.view.min.x - right_edge.content.min.x;
    assert!((0.625..1.0).contains(&gap));
    // The outward nudge is too small to hit the clamp, but there is
    // no room for a whole pixel. The next inward move must take effect.
    held_move(
        &mut window,
        right + point(px(0.5), px(0.0)),
        MouseButton::Left,
    );
    assert_eq!(geometry(&window), right_edge);
    held_move(
        &mut window,
        right - point(px(0.5), px(0.0)),
        MouseButton::Left,
    );
    let reversed = geometry(&window);
    assert_eq!(reversed.content.min.x, right_edge.content.min.x - 1.0);
    assert_eq!(reversed.content.min.y, right_edge.content.min.y);
    window.simulate_mouse_up(right, MouseButton::Left);
    settle(&mut app, &mut window);
    let painted = window.read(|view, cx| {
        let page = view.visible_page(0).expect("a visible page");
        let drawn = page.drawn.expect("a drawn page");
        drawn
            .view
            .source_to_device
            .map_rect_bounds(&page.geometry(view.frames, false, cx).source)
    });
    assert_eq!(painted.round_edges(), reversed.content.round_edges());
    assert_eq!(shown(&window), [START]);
}

#[test]
fn a_locked_drag_redraws_only_when_clearing_visible_motion_or_a_cue() {
    use std::{cell::Cell, rc::Rc, time::Duration};

    use lt_core::pan_zoom::{OverlapBand, OverlapEdge};

    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let notifications = Rc::new(Cell::new(0));
    let _observation = window.update(|_, _, cx| {
        let notifications = Rc::clone(&notifications);
        cx.observe_self(move |_, _| notifications.set(notifications.get() + 1))
    });
    let delta = Point::new(12.0, 16.0);
    window.update(|view, _, cx| assert!(view.pan_drag(delta, cx)));
    assert_eq!(notifications.get(), 0);

    window.update(|view, _, cx| {
        let now = view.transforms.now();
        view.transforms
            .glide
            .glide(delta, now, Duration::from_secs(1));
        assert!(view.transforms.is_gliding());
        assert!(view.pan_drag(delta, cx));
        assert!(!view.transforms.is_gliding());
    });
    assert_eq!(notifications.get(), 1);

    window.update(|view, _, cx| {
        let rect = view.transforms.geometry.unwrap().view;
        view.show_overlap_cue(
            OverlapBand {
                rect,
                frontier: OverlapEdge::Bottom,
            },
            cx,
        );
        assert!(view.has_active_overlap_cue());
        assert!(view.pan_drag(delta, cx));
        assert!(!view.has_active_overlap_cue());
    });
    assert_eq!(notifications.get(), 2);
    window.update(|view, _, cx| assert!(view.pan_drag(delta, cx)));
    assert_eq!(notifications.get(), 2);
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
        let end = at_canvas() + point(px(20.0), px(10.0));
        held_move(&mut window, end, button);
        window.simulate_mouse_up(end, button);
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
fn left_wheel_up_cycles_stretch_backward_and_spends_the_click() {
    use lt_core::stretch::{StretchCycle, StretchMode};
    let steps = [
        (
            false,
            [
                (1.0, StretchMode::Fit),
                (1.0, StretchMode::Fit),
                (-1.0, StretchMode::FitHeight),
            ],
        ),
        (
            true,
            [
                (1.0, StretchMode::Fit),
                (1.0, StretchMode::FitHeight),
                (1.0, StretchMode::Fit),
            ],
        ),
    ];
    for (wrap, sequence) in steps {
        let mut app = TestApp::new();
        let mut options = ReaderOptions::default();
        options.stretch.policy.mode = StretchMode::FitHeight;
        options.stretch.cycle = StretchCycle {
            wrap,
            enabled: [false, true, false, false, true, false],
        };
        let mut window = open(&mut app, options);
        let before = shown(&window);
        for (delta, expected) in sequence {
            window.simulate_mouse_down(at_canvas(), MouseButton::Left);
            wheel(&mut window, delta, 0.0);
            window.simulate_mouse_up(at_canvas(), MouseButton::Left);
            settle(&mut app, &mut window);
            window.read(|view, _| assert_eq!(view.sizing.selection.mode(), expected));
            assert_eq!(shown(&window), before);
        }
    }
}

#[test]
fn a_canvas_gesture_dispatches_once_on_release() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        options(
            ReadOrder::RightToLeft,
            settings(InputScheme::TypeA, PageReadOrder::RightToLeft),
            &Overrides::default(),
        ),
    );
    let end = at_canvas() - point(px(40.0), px(0.0));
    window.simulate_mouse_down(at_canvas(), MouseButton::Right);
    held_move(&mut window, end, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
    window.simulate_mouse_up(end, MouseButton::Right);
    window.simulate_mouse_up(end, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1]);
}

#[test]
fn a_strip_gesture_counts_logical_pixels_on_a_hidpi_display() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let strip = CommandId::ToggleStripMode.spec().invocation(None).unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(strip, window, cx)));
    window.simulate_scale_factor_change(2.0);
    settle(&mut app, &mut window);
    let offset =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.strip_scroll_offset());
    let before = offset(&window);
    assert_eq!(window.update(|_, window, _| window.scale_factor()), 2.0);
    assert!(window.read(|view, _| view.is_strip_mode()));

    for distance in [20.0, 30.0] {
        let end = at_canvas() - point(px(distance), px(0.0));
        window.simulate_mouse_down(at_canvas(), MouseButton::Right);
        held_move(&mut window, end, MouseButton::Right);
        assert_eq!(offset(&window), before, "a gesture runs on release");
        window.simulate_mouse_up(end, MouseButton::Right);
        settle(&mut app, &mut window);
        if distance < 30.0 {
            assert_eq!(offset(&window), before);
        } else {
            assert!(offset(&window) > before, "the gesture scrolls the strip");
        }
    }
}

fn secondary_press_over_slider(button: MouseButton, distance: f32) {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let over_slider = window.read(|view, _| {
        let track = view.page_slider.track.get().expect("the slider is visible");
        point(track.left() + px(2.0), track.center().y)
    });
    let end = at_canvas() - point(px(distance), px(0.0));
    window.simulate_mouse_down(at_canvas(), MouseButton::Right);
    held_move(&mut window, end, MouseButton::Right);
    let press = dispatch_mouse(
        &mut app,
        &window,
        MouseDownEvent {
            button,
            position: over_slider,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        },
    );
    assert!(!window.read(|view, _| view.page_slider.dragging()));
    assert!(!press.propagate, "the gesture owns the secondary press");
    window.simulate_mouse_up(over_slider, button);
    window.simulate_mouse_up(end, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
    assert!(window.read(|view, _| view.input.held().is_empty()));

    window.simulate_click(over_slider, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_ne!(shown(&window), [START], "the slider still scrubs");
}

#[test]
fn a_gesture_takes_the_left_press_before_the_slider_can_scrub() {
    secondary_press_over_slider(MouseButton::Left, 40.0);
}

#[test]
fn a_gesture_takes_a_middle_press_over_the_slider_and_cancels() {
    secondary_press_over_slider(MouseButton::Middle, 40.0);
}

#[test]
fn a_right_drag_without_a_full_stroke_still_takes_the_left_press() {
    secondary_press_over_slider(MouseButton::Left, 10.0);
}

#[test]
fn a_palette_scrim_receives_the_first_press_during_a_gesture() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let end = at_canvas() - point(px(40.0), px(0.0));
    window.simulate_mouse_down(at_canvas(), MouseButton::Right);
    held_move(&mut window, end, MouseButton::Right);
    window.simulate_keystroke("ctrl-shift-p");
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.palette_open()));
    // The palette took over, so the gesture is abandoned and no longer
    // claims the next press.
    assert!(!window.read(|view, _| view.input.captures_mouse_press()));

    window.simulate_click(point(px(4.0), px(4.0)), MouseButton::Left);
    assert!(!window.read(|view, _| view.palette_open()));
    window.simulate_mouse_up(end, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
}

#[test]
fn a_gesture_takes_bound_wheel_input_over_the_slider() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let over_slider = window.read(|view, _| view.page_slider.track.get().unwrap().center());
    let zoom =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.transforms.manual.scale());
    let before = zoom(&window);
    let end = at_canvas() - point(px(40.0), px(0.0));
    window.simulate_mouse_down(at_canvas(), MouseButton::Right);
    held_move(&mut window, end, MouseButton::Right);
    window.simulate_event(ScrollEvent {
        position: over_slider,
        delta: ScrollDelta::Lines(point(0.0, notch_lines())),
        modifiers: Modifiers::default(),
        touch_phase: gpui_kit::TouchPhase::Moved,
        source: gpui_kit::ScrollSource::Pointer,
    });
    assert!(zoom(&window) > before);
    assert!(!window.read(|view, _| view.input.captures_mouse_press()));
    window.simulate_mouse_up(end, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
    assert!(window.read(|view, _| view.input.held().is_empty()));
}

#[test]
fn right_releases_on_toolbar_and_inspector_end_canvas_presses() {
    use super::token_inspector::Region;

    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    for inspector in [false, true] {
        let edge = if inspector {
            let toggle = CommandId::TokenInspector.spec().invocation(None).unwrap();
            window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
            settle(&mut app, &mut window);
            window.read(|view, _| {
                let bounds = view
                    .inspector
                    .probes()
                    .unwrap()
                    .bounds(Region::Inspector)
                    .unwrap();
                point(bounds.right(), bounds.center().y)
            })
        } else {
            window.read(|view, _| point(px(300.0), px(view.appearance.metrics().toolbar)))
        };
        let into_canvas = if inspector {
            point(px(2.0), px(0.0))
        } else {
            point(px(0.0), px(2.0))
        };
        let start = edge + into_canvas;
        let end = edge - into_canvas;
        window.simulate_mouse_down(start, MouseButton::Right);
        assert!(window.read(|view, _| view.input.held().contains(lt_input::Button::Right)));
        held_move(&mut window, end, MouseButton::Right);
        window.simulate_mouse_up(end, MouseButton::Right);
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [START], "inspector={inspector}");
        assert!(window.read(|view, _| view.input.held().is_empty()));
    }
}

#[test]
fn a_right_drag_on_the_toolbar_does_not_start_a_gesture() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let start =
        window.read(|view, _| point(px(300.0), px(view.appearance.metrics().toolbar / 2.0)));
    let end = start - point(px(40.0), px(0.0));
    window.simulate_mouse_down(start, MouseButton::Right);
    let held = window.read(|view, _| view.input.held());
    held_move(&mut window, end, MouseButton::Right);
    window.simulate_mouse_up(end, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
    assert!(held.is_empty());
}

#[test]
fn a_right_drag_from_the_token_inspector_does_not_start_a_gesture() {
    use super::token_inspector::Region;

    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let toggle = CommandId::TokenInspector.spec().invocation(None).unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
    window.draw();
    let start = window.read(|view, _| {
        let bounds = view
            .inspector
            .probes()
            .unwrap()
            .bounds(Region::Inspector)
            .unwrap();
        point(bounds.left() + px(35.0), bounds.center().y)
    });
    let end = point(px(3.0), start.y);
    window.simulate_mouse_down(start, MouseButton::Right);
    let held = window.read(|view, _| view.input.held());
    held_move(&mut window, end, MouseButton::Right);
    window.simulate_mouse_up(end, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);
    assert!(held.is_empty());
}

#[test]
fn a_canvas_gesture_released_over_the_slider_reaches_the_command_host() {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{AnyWindowHandle, App, WindowId};
    use lt_command::{Invocation, ReaderState};

    struct Host(Rc<RefCell<Vec<CommandId>>>);
    impl super::CommandHost for Host {
        fn runs(&self, id: CommandId) -> bool {
            id == CommandId::NextBook
        }

        fn describe(&self, _: WindowId, _: &mut ReaderState, _: &App) {}

        fn run(&self, invocation: Invocation, _: AnyWindowHandle, _: &mut App) {
            self.0.borrow_mut().push(invocation.id());
        }
    }

    let mut app = TestApp::new();
    let calls = Rc::new(RefCell::new(Vec::new()));
    app.update(|cx| super::install_command_host(Host(Rc::clone(&calls)), cx));
    let mut window = open(&mut app, ReaderOptions::default());
    let left = at_canvas() - point(px(40.0), px(0.0));
    let over_slider = window.update(|view, window, _| {
        let height = view.slider_drawn_height(window);
        assert!(height > 0.0);
        let position = point(left.x, window.viewport_size().height - px(height * 0.5));
        assert!(position.y - left.y >= px(30.0));
        position
    });

    // LD opens the next book. The D arrives over a control that occludes
    // the viewport, and the release there still completes the gesture.
    window.simulate_mouse_down(at_canvas(), MouseButton::Right);
    held_move(&mut window, left, MouseButton::Right);
    held_move(&mut window, over_slider, MouseButton::Right);
    assert!(calls.borrow().is_empty());
    let release = dispatch_mouse(
        &mut app,
        &window,
        MouseUpEvent {
            button: MouseButton::Right,
            position: over_slider,
            modifiers: Modifiers::default(),
            click_count: 1,
        },
    );
    assert!(
        !release.propagate,
        "the gesture owns the release over chrome"
    );
    settle(&mut app, &mut window);
    assert_eq!(*calls.borrow(), [CommandId::NextBook]);
    assert_eq!(shown(&window), [START]);

    // A press that starts over the slider belongs to the control.
    window.simulate_mouse_down(over_slider, MouseButton::Right);
    held_move(&mut window, left, MouseButton::Right);
    window.simulate_mouse_up(left, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(*calls.borrow(), [CommandId::NextBook]);
    assert_eq!(shown(&window), [START]);
    assert!(window.read(|view, _| view.input.held().is_empty()));
}

#[test]
fn a_drawn_gesture_is_cancelled_by_focus_loss_or_a_move_without_a_button() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    let mut other = app.open_window(|_, _| gpui_kit::Empty);
    let end = at_canvas() - point(px(40.0), px(0.0));

    for lose_focus in [false, true] {
        window.update(|_, window, _| window.activate_window());
        settle(&mut app, &mut window);
        window.simulate_mouse_down(at_canvas(), MouseButton::Right);
        held_move(&mut window, end, MouseButton::Right);
        assert!(window.read(|view, _| view.input.held().contains(lt_input::Button::Right)));
        if lose_focus {
            other.update(|_, window, _| window.activate_window());
            settle(&mut app, &mut window);
            assert!(!window.update(|_, window, _| window.is_window_active()));
        } else {
            window.simulate_mouse_move(end);
        }
        assert!(window.read(|view, _| view.input.held().is_empty()));
        window.simulate_mouse_up(end, MouseButton::Right);
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [START]);
    }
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

/// What the keys changed: angle, scale and the two flips.
fn view_state(window: &TestAppWindow<ReaderView>) -> (f64, f64, bool, bool) {
    use lt_core::view_transform::FlipAxis;
    window.read(|view, _| {
        let manual = view.transforms.manual;
        (
            manual.angle(),
            manual.scale(),
            manual.flipped(FlipAxis::Horizontal),
            manual.flipped(FlipAxis::Vertical),
        )
    })
}

/// A reader whose keymap moved each command from its keys to `new`, through
/// the editor the settings window uses.
fn rebound(app: &mut TestApp, moves: &[(CommandId, &str)]) -> TestAppWindow<ReaderView> {
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot};
    let mut editor = ShortcutEditor::new(&Overrides::new(Preset::default())).unwrap();
    for &(command, new) in moves {
        let slot = first_slot(command);
        for old in editor.shortcut(slot).triggers {
            editor.unbind(slot, old).unwrap();
        }
        editor
            .bind(slot, new.parse().unwrap(), Resolution::Refuse)
            .unwrap();
    }
    open(
        app,
        options(
            ReadOrder::RightToLeft,
            InputSettings::default(),
            editor.overrides(),
        ),
    )
}

#[test]
fn the_preset_runs_rotate_flip_zoom_and_reset_from_the_keymap() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default());
    window.simulate_keystroke("[");
    assert_eq!(view_state(&window).0, -45.0, "[ rotates left");
    window.simulate_keystroke("]");
    assert_eq!(view_state(&window).0, 0.0, "] rotates right");
    window.simulate_keystroke("v");
    assert!(view_state(&window).3, "V flips vertically");
    // H belongs to the history panel in every NeeView preset, so flipping
    // horizontally has no key until the user gives it one.
    window.simulate_keystroke("h");
    assert!(!view_state(&window).2);
    // The window system names the shifted keys either way: by the symbol, or
    // by the base key with Shift held.
    let mut zoomed = 1.0;
    for key in ["=", "+", "shift-="] {
        window.simulate_keystroke(key);
        let scale = view_state(&window).1;
        assert!(scale > zoomed, "{key} zooms in");
        zoomed = scale;
    }
    for key in ["-", "_"] {
        window.simulate_keystroke(key);
        let scale = view_state(&window).1;
        assert!(scale < zoomed, "{key} zooms out");
        zoomed = scale;
    }
    window.simulate_keystroke("shift-r");
    assert_eq!(view_state(&window), (0.0, 1.0, false, false), "Shift+R");
}

#[test]
fn rebound_rotate_flip_zoom_and_reset_answer_to_their_new_keys_only() {
    let mut app = TestApp::new();
    let mut window = rebound(
        &mut app,
        &[
            (CommandId::RotateLeft, "Q"),
            (CommandId::FlipHorizontal, "W"),
            // E is the Effects panel's and I is File info's in every preset, as in NeeView.
            (CommandId::ZoomIn, "J"),
            (CommandId::ResetView, "Y"),
            (CommandId::RotateRight, "U"),
            (CommandId::FlipVertical, "L"),
            (CommandId::ZoomOut, "K"),
        ],
    );
    let untouched = view_state(&window);
    assert_eq!(untouched, (0.0, 1.0, false, false));

    // The old keys do nothing, however the window system spells them.
    for key in ["[", "]", "h", "v", "=", "+", "shift-=", "-", "_", "shift-r"] {
        window.simulate_keystroke(key);
        assert_eq!(view_state(&window), untouched, "{key} is retired");
    }

    // A text field owns typing, so the new keys run nothing there either.
    let field = window.update(|view, window, cx| {
        let field = cx.focus_handle();
        view.track_text_input(field.clone());
        field.focus(window, cx);
        field
    });
    for key in ["q", "w", "j", "y", "u", "l", "k"] {
        window.simulate_keystroke(key);
        assert_eq!(view_state(&window), untouched, "{key} types");
    }
    window.update(|view, window, cx| view.focus.focus(window, cx));
    drop(field);

    // The new keys run them.
    window.simulate_keystroke("q");
    assert_eq!(view_state(&window).0, -45.0, "Q rotates left");
    window.simulate_keystroke("w");
    assert!(view_state(&window).2, "W flips horizontally");
    window.simulate_keystroke("j");
    let zoomed = view_state(&window).1;
    assert!(zoomed > 1.0, "J zooms in");
    window.simulate_keystroke("k");
    assert!(view_state(&window).1 < zoomed, "K zooms out");
    window.simulate_keystroke("u");
    window.simulate_keystroke("l");
    let (angle, _, _, vertical) = view_state(&window);
    assert!(vertical, "L flips vertically");
    assert_ne!(angle, -45.0, "U rotates right");
    // Shift+R reset the view before the edit. It must not now.
    let before = view_state(&window);
    window.simulate_keystroke("shift-r");
    assert_eq!(view_state(&window), before, "Shift+R is retired");
    window.simulate_keystroke("y");
    assert_eq!(view_state(&window), untouched, "Y resets");
}

#[test]
fn page_setting_commands_run_from_default_and_rebound_shortcuts() {
    use CommandId::{
        SetReadOrder, SetSinglePage, ToggleDividePages, ToggleReadOrder, ToggleWidePages,
    };
    use lt_core::spread::PagePortion;
    use lt_input::{Resolution, ShortcutEditor};

    let open_mixed = |app: &mut TestApp, overrides: &Overrides| {
        app.update(|cx| cx.set_reduce_motion(true));
        let opts = options(ReadOrder::RightToLeft, InputSettings::default(), overrides);
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_options(
                "Mixed".into(),
                opts,
                || {
                    Ok((4.try_into().unwrap(), |index| {
                        Ok(if index == 0 {
                            super::tests::picture(0, 800, 560)
                        } else {
                            page(index)
                        })
                    }))
                },
                window,
                cx,
            )
        });
        settle(app, &mut window);
        window
    };
    let placements = |window: &TestAppWindow<ReaderView>| {
        window.read(|view, _| {
            view.visible
                .iter()
                .flatten()
                .map(|p| (p.placement.index, p.placement.portion))
                .collect::<Vec<_>>()
        })
    };
    let book =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.transforms.book.clone());

    // Default preset shortcuts: Ctrl+2 enters facing mode, Ctrl+1 returns to single-page mode.
    let mut app = TestApp::new();
    let mut window = open_mixed(&mut app, &Overrides::new(Preset::default()));
    window.simulate_keystroke("pagedown");
    settle(&mut app, &mut window);
    assert_eq!(placements(&window), [(1, PagePortion::Whole)]);
    window.simulate_keystroke("ctrl-2");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).page_mode, PageMode::WidePage);
    assert_eq!(book(&window).read_order, ReadOrder::RightToLeft);
    assert_eq!(
        placements(&window),
        [(2, PagePortion::Whole), (1, PagePortion::Whole)]
    );
    window.simulate_keystroke("ctrl-1");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).page_mode, PageMode::SinglePage);
    assert_eq!(placements(&window), [(1, PagePortion::Whole)]);

    // Rebind SetPageModeOne (retiring Ctrl+1) and bind the five remaining commands through
    // ShortcutEditor, including both SetReadOrder variant slots.
    let mut editor = ShortcutEditor::new(&Overrides::new(Preset::default())).unwrap();
    let single_slot = Slot {
        command: SetSinglePage,
        variant: 0,
    };
    let ltr_slot = Slot {
        command: SetReadOrder,
        variant: 0,
    };
    let rtl_slot = Slot {
        command: SetReadOrder,
        variant: 1,
    };
    assert_eq!(
        editor.shortcut(ltr_slot).upstream,
        Some("SetBookReadOrderLeft")
    );
    assert_eq!(
        editor.shortcut(rtl_slot).upstream,
        Some("SetBookReadOrderRight")
    );
    for old in editor.shortcut(single_slot).triggers {
        editor.unbind(single_slot, old).unwrap();
    }
    for (slot, key) in [
        (single_slot, "Q"),
        (
            Slot {
                command: ToggleReadOrder,
                variant: 0,
            },
            "W",
        ),
        (ltr_slot, "T"),
        (rtl_slot, "Y"),
        (
            Slot {
                command: ToggleDividePages,
                variant: 0,
            },
            "U",
        ),
        (
            Slot {
                command: ToggleWidePages,
                variant: 0,
            },
            "L",
        ),
    ] {
        editor
            .bind(slot, key.parse().unwrap(), Resolution::Refuse)
            .unwrap();
    }

    let mut window = open_mixed(&mut app, editor.overrides());
    let initial = book(&window);
    assert_eq!(initial.page_mode, PageMode::SinglePage);
    assert_eq!(initial.read_order, ReadOrder::RightToLeft);
    assert!(initial.wide_page);
    assert!(!initial.divide_page);

    // A focused text field owns typing, so none of the six shortcuts fire while typing.
    let field = window.update(|view, window, cx| {
        let field = cx.focus_handle();
        view.track_text_input(field.clone());
        field.focus(window, cx);
        field
    });
    for key in ["q", "w", "t", "y", "u", "l"] {
        window.simulate_keystroke(key);
        settle(&mut app, &mut window);
        assert_eq!(book(&window), initial, "{key} types into the text field");
    }
    window.update(|view, window, cx| view.focus.focus(window, cx));
    drop(field);

    // Wide-page toggle is ignored while in single-page mode.
    window.simulate_keystroke("l");
    settle(&mut app, &mut window);
    assert!(book(&window).wide_page, "L is disabled in single-page mode");

    // Divide wide page 0, then verify ToggleBookReadOrder, SetBookReadOrderRight and
    // SetBookReadOrderLeft update both leading halves and physical arrow directions.
    window.simulate_keystroke("u");
    settle(&mut app, &mut window);
    assert!(book(&window).divide_page);
    assert_eq!(placements(&window), [(0, PagePortion::Right)]);

    window.simulate_keystroke("w");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::LeftToRight);
    assert_eq!(placements(&window), [(0, PagePortion::Left)]);
    window.simulate_keystroke("right");
    settle(&mut app, &mut window);
    assert_eq!(
        placements(&window),
        [(0, PagePortion::Right)],
        "Right arrow advances in LTR"
    );

    window.simulate_keystroke("y");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::RightToLeft);
    assert_eq!(placements(&window), [(0, PagePortion::Right)]);
    window.simulate_keystroke("left");
    settle(&mut app, &mut window);
    assert_eq!(
        placements(&window),
        [(0, PagePortion::Left)],
        "Left arrow advances in RTL"
    );

    window.simulate_keystroke("t");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::LeftToRight);
    assert_eq!(placements(&window), [(0, PagePortion::Left)]);

    window.simulate_keystroke("u");
    settle(&mut app, &mut window);
    assert!(!book(&window).divide_page);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);

    // Enter facing mode with Ctrl+2 (kept), confirm U (divide) is ignored in facing mode,
    // toggle wide-as-two off and back on with L, flip back to RTL with Y, confirm retired
    // Ctrl+1 does nothing, and return to single-page mode with Q.
    window.simulate_keystroke("ctrl-2");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).page_mode, PageMode::WidePage);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);

    window.simulate_keystroke("u");
    settle(&mut app, &mut window);
    assert!(
        !book(&window).divide_page,
        "U is disabled in facing-page mode"
    );

    window.simulate_keystroke("l");
    settle(&mut app, &mut window);
    assert!(!book(&window).wide_page);
    assert_eq!(
        placements(&window),
        [(0, PagePortion::Whole), (1, PagePortion::Whole)]
    );

    window.simulate_keystroke("y");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::RightToLeft);
    assert_eq!(
        placements(&window),
        [(1, PagePortion::Whole), (0, PagePortion::Whole)]
    );

    window.simulate_keystroke("l");
    settle(&mut app, &mut window);
    assert!(book(&window).wide_page);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);

    window.simulate_keystroke("ctrl-1");
    settle(&mut app, &mut window);
    assert_eq!(
        book(&window).page_mode,
        PageMode::WidePage,
        "Ctrl+1 is retired"
    );

    window.simulate_keystroke("q");
    settle(&mut app, &mut window);
    assert_eq!(
        book(&window).page_mode,
        PageMode::SinglePage,
        "Q sets single page"
    );
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);
}

// Touch taps: a plain tap runs the binding of the zone it lands in, and the
// mouse's click keeps its own binding.

fn touch_options(book: ReadOrder, scheme: InputScheme) -> ReaderOptions {
    // Reversal is off so the zones, not the reading order, decide the page.
    options(
        book,
        InputSettings {
            reverse_page_move: false,
            ..settings(scheme, PageReadOrder::RightToLeft)
        },
        &Overrides::default(),
    )
}

/// The point a fraction of the way across and down the page area.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a test window's pixels fit an f32"
)]
fn in_page(
    window: &mut TestAppWindow<ReaderView>,
    x: f64,
    y: f64,
) -> gpui_kit::Point<gpui_kit::Pixels> {
    window.update(|view, window, _| {
        let scale = f64::from(window.scale_factor());
        let page = view.viewport_rect(window);
        point(
            px(((page.min.x + x * page.width()) / scale) as f32),
            px(((page.min.y + y * page.height()) / scale) as f32),
        )
    })
}

fn touch(
    window: &mut TestAppWindow<ReaderView>,
    phase: TouchPhase,
    at: gpui_kit::Point<gpui_kit::Pixels>,
) {
    window.simulate_event(TouchEvent {
        id: TouchId(1),
        phase,
        position: at,
        ..TouchEvent::default()
    });
}

/// A finger put down and lifted at `at`.
fn tap(window: &mut TestAppWindow<ReaderView>, at: gpui_kit::Point<gpui_kit::Pixels>) {
    touch(window, TouchPhase::Started, at);
    touch(window, TouchPhase::Ended, at);
}

#[test]
fn a_touch_tap_runs_the_binding_of_the_zone_it_lands_in() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
    );
    for (x, y, expected) in [
        // The left of the page turns forward in a right-to-left book.
        (0.1, 0.2, START + 1),
        (0.1, 0.9, START + 2),
        // The right turns back.
        (0.9, 0.2, START + 1),
        (0.9, 0.9, START),
        // Nothing is bound to the centre, so a tap there falls through to the
        // quarter under it: the upper right, then the upper left.
        (0.55, 0.3, START - 1),
        (0.45, 0.3, START),
        // The lower middle is outside the centre.
        (0.6, 0.9, START - 1),
        (0.32, 0.2, START),
        (0.31, 0.9, START + 1),
    ] {
        let at = in_page(&mut window, x, y);
        tap(&mut window, at);
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [expected], "tap at ({x}, {y})");
    }
}

#[test]
fn a_mouse_click_keeps_its_binding_and_a_touch_tap_uses_the_zone() {
    // Type B binds no click: the mouse does nothing and the touch turns.
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
    );
    let left = in_page(&mut window, 0.1, 0.2);
    window.simulate_mouse_down(left, MouseButton::Left);
    window.simulate_mouse_up(left, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(
        shown(&window),
        [START],
        "a mouse click on Type B does nothing"
    );
    tap(&mut window, left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1], "a touch on Type B turns");
    // A mouse event after the touch is a mouse again.
    window.simulate_mouse_down(left, MouseButton::Left);
    window.simulate_mouse_up(left, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1]);

    // Type A binds the left click to NextPage wherever it lands. A touch on
    // the right runs its zone's PreviousPage instead, and once.
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeA),
    );
    let right = in_page(&mut window, 0.9, 0.2);
    window.simulate_mouse_down(right, MouseButton::Left);
    window.simulate_mouse_up(right, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1], "the click turns forward");
    tap(&mut window, right);
    settle(&mut app, &mut window);
    assert_eq!(
        shown(&window),
        [START],
        "the right-side touch turns back, once"
    );
}

#[test]
fn a_touch_that_moves_is_no_tap() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
    );
    let start = in_page(&mut window, 0.1, 0.2);
    touch(&mut window, TouchPhase::Started, start);
    let end = start + point(px(60.0), px(0.0));
    touch(&mut window, TouchPhase::Moved, end);
    touch(&mut window, TouchPhase::Ended, end);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "a swipe does not tap a zone");
}

#[test]
fn a_touch_gesture_shows_the_shared_binding_and_runs_once_on_lift() {
    let mut overrides = Overrides::new(Preset::default());
    for (command, gesture) in [
        (CommandId::NextOnePage, "L"),
        (CommandId::LastPage, "LU"),
        (CommandId::RotateRight, "LC"),
    ] {
        overrides.set_gestures(
            Slot {
                command,
                variant: 0,
            },
            vec![gesture.parse().unwrap()],
        );
    }
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        options(
            ReadOrder::RightToLeft,
            settings(InputScheme::TypeB, PageReadOrder::RightToLeft),
            &overrides,
        ),
    );
    let start = in_page(&mut window, 0.5, 0.3);
    let near = start - point(px(16.0), px(0.0));
    let entered = start - point(px(20.0), px(0.0));
    let left = start - point(px(35.0), px(0.0));
    touch(&mut window, TouchPhase::Started, start);
    for at in [near, entered] {
        touch(&mut window, TouchPhase::Moved, at);
        assert!(window.read(|view, _| view.gesture_hud().is_none()));
    }
    touch(&mut window, TouchPhase::Moved, left);
    let hud = window.read(|view, _| view.gesture_hud().expect("touch gesture HUD"));
    assert_eq!(hud.strokes, "←");
    assert_eq!(
        hud.matched.as_deref(),
        Some(CommandId::NextOnePage.spec().title)
    );
    assert!(hud.next.iter().any(|row| row.stroke == "↑"));
    assert!(hud.next.iter().all(|row| row.stroke != "Click"));
    assert_eq!(shown(&window), [START]);

    // Release over the toolbar with no further move. The captured gesture
    // still runs, and the up event cannot itself supply a second stroke.
    let toolbar = point(left.x, px(4.0));
    touch(&mut window, TouchPhase::Ended, toolbar);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1]);
    assert!(window.read(|view, _| view.gesture_hud().is_none()));
}

#[test]
fn a_finger_scrolls_the_strip_and_a_stationary_touch_still_taps_its_zone() {
    let mut app = TestApp::new();
    let mut options = touch_options(ReadOrder::RightToLeft, InputScheme::TypeB);
    options.strip.orientation = lt_core::strip::StripOrientation::Vertical;
    let mut window = open(&mut app, options);
    let strip = CommandId::ToggleStripMode.spec().invocation(None).unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(strip, window, cx)));
    settle(&mut app, &mut window);

    let start = in_page(&mut window, 0.1, 0.5);
    let before = window.read(|view, _| view.strip_scroll_offset());
    tap(&mut window, start);
    settle(&mut app, &mut window);
    let after_tap = window.read(|view, _| view.strip_scroll_offset());
    assert!(after_tap > before, "the left zone turns forward");

    touch(&mut window, TouchPhase::Started, start);
    let beyond_slop = start + point(px(0.0), px(-20.0));
    let end = start + point(px(0.0), px(-80.0));
    touch(&mut window, TouchPhase::Moved, beyond_slop);
    touch(&mut window, TouchPhase::Moved, end);
    assert!(window.read(|view, _| view.gesture_hud().is_none()));
    let scrolled = window.read(|view, _| view.strip_scroll_offset());
    assert_ne!(
        after_tap, scrolled,
        "the raw finger motion scrolls the strip"
    );
    touch(&mut window, TouchPhase::Ended, end);
}

#[test]
fn cancelling_a_touch_gesture_spends_the_contact_but_keeps_the_next_zone_tap() {
    let grid = lt_input::TapZoneGrid::new(0.25, 0.5, None, true).unwrap();
    for escape in [false, true] {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            touch_options(ReadOrder::RightToLeft, InputScheme::TypeA),
        );
        window.update(|view, _, _| view.input.set_tap_grid(grid));
        let start = in_page(&mut window, 0.5, 0.2);
        let end = start - point(px(40.0), px(0.0));
        touch(&mut window, TouchPhase::Started, start);
        touch(
            &mut window,
            TouchPhase::Moved,
            start - point(px(20.0), px(0.0)),
        );
        touch(&mut window, TouchPhase::Moved, end);
        assert!(window.read(|view, _| view.gesture_hud().is_some()));
        if escape {
            window.simulate_keystroke("escape");
            assert!(window.read(|view, _| view.gesture_hud().is_none()));
            touch(&mut window, TouchPhase::Moved, start);
            touch(&mut window, TouchPhase::Ended, start);
        } else {
            touch(&mut window, TouchPhase::Cancelled, end);
        }
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [START]);
        assert!(window.read(|view, _| view.gesture_hud().is_none()));

        tap(&mut window, start);
        settle(&mut app, &mut window);
        assert_eq!(
            shown(&window),
            [START + 1],
            "RTL mirrors the new tap's zone"
        );
    }
}

/// Where the page is after a touch tap at the point `at` finds.
fn shown_after_tap(
    at: impl Fn(&mut TestAppWindow<ReaderView>) -> gpui_kit::Point<gpui_kit::Pixels>,
) -> Vec<usize> {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
    );
    let at = at(&mut window);
    tap(&mut window, at);
    settle(&mut app, &mut window);
    shown(&window)
}

#[test]
fn taps_on_the_toolbar_and_the_slider_never_reach_a_zone() {
    // The toolbar is not the page: a tap on it leaves the page where it was,
    // though the same x on the page would turn it.
    let toolbar = |window: &mut TestAppWindow<ReaderView>| {
        window.read(|view, _| point(px(60.0), px(view.appearance.metrics().toolbar * 0.5)))
    };
    assert_eq!(shown_after_tap(toolbar), [START]);
    // A slider tap scrubs, and no zone adds a turn to it: the result is what
    // a mouse click on the slider gives, which has no zones.
    let slider = |window: &mut TestAppWindow<ReaderView>| {
        window.read(|view, _| {
            let track = view.page_slider.track.get().expect("the slider is visible");
            point(track.left() + px(2.0), track.center().y)
        })
    };
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
    );
    let at = slider(&mut window);
    window.simulate_click(at, MouseButton::Left);
    settle(&mut app, &mut window);
    let clicked = shown(&window);
    assert_ne!(clicked, [START], "the slider scrubbed");
    assert_eq!(shown_after_tap(slider), clicked);
}

#[test]
fn touch_taps_stay_out_of_loupe_mode_and_open_overlays() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
    );
    let at = in_page(&mut window, 0.1, 0.2);
    let toggle = CommandId::ToggleLoupe
        .spec()
        .invocation(Some(Argument::Toggle(lt_command::ToggleMode::Toggle)))
        .unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
    window.draw();
    assert!(window.read(|view, _| view.loupe_active()));
    tap(&mut window, at);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "loupe mode owns the tap");
    window.update(|view, window, cx| assert!(view.dispatch_registered(toggle, window, cx)));
    assert!(!window.read(|view, _| view.loupe_active()));

    // An open palette is a text field: the page behind it takes no tap.
    let palette = CommandId::CommandPalette.spec().invocation(None).unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(palette, window, cx)));
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.palette_open()));
    tap(&mut window, at);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START], "the palette takes the tap");
}

#[test]
fn a_grid_that_mirrors_follows_the_books_reading_order() {
    // A column a quarter wide on the left, which a right-to-left book mirrors
    // to the right. The middle of the page is on the right of a left-to-right
    // book's column and on the left of a right-to-left book's.
    let grid = lt_input::TapZoneGrid::new(0.25, 0.5, None, true).unwrap();
    for (book, expected) in [
        (ReadOrder::LeftToRight, START - 1),
        (ReadOrder::RightToLeft, START + 1),
    ] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, touch_options(book, InputScheme::TypeB));
        window.update(|view, _, _| view.input.set_tap_grid(grid));
        let at = in_page(&mut window, 0.5, 0.2);
        tap(&mut window, at);
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [expected], "{book:?}");
    }
}

#[test]
fn a_mouse_press_held_across_a_touch_still_clicks_when_it_comes_up() {
    // Type A: the mouse's LeftClick turns forward wherever it lands, and a
    // touch on the right of the page would turn back.
    for tapped_between in [false, true] {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            touch_options(ReadOrder::RightToLeft, InputScheme::TypeA),
        );
        let right = in_page(&mut window, 0.9, 0.2);
        window.simulate_mouse_down(right, MouseButton::Left);
        // A finger lands, and perhaps lifts, while the button is down. The
        // window's modality is now touch, though the press was the mouse's.
        if tapped_between {
            tap(&mut window, right);
        } else {
            touch(&mut window, TouchPhase::Started, right);
        }
        assert!(window.update(|_, window, _| window.last_input_was_touch()));
        window.simulate_mouse_up(right, MouseButton::Left);
        settle(&mut app, &mut window);
        assert_eq!(
            shown(&window),
            [START + 1],
            "the mouse's own LeftClick ran (tapped between: {tapped_between})"
        );
        assert!(window.read(|view, _| view.input.held().is_empty()));
    }
}

#[test]
fn two_quick_touch_taps_are_zone_taps_and_never_a_mouse_double_click() {
    // A bound LeftDoubleClick turns to the first page. GPUI gives the second
    // tap a click count of two, which must not reach it.
    let double = Assignment {
        trigger: "LeftDoubleClick".parse().unwrap(),
        argument: None,
    };
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        Slot {
            command: CommandId::FirstPage,
            variant: 0,
        },
        vec![double],
    );
    let build = |app: &mut TestApp| {
        open(
            app,
            options(
                ReadOrder::RightToLeft,
                InputSettings {
                    reverse_page_move: false,
                    ..settings(InputScheme::TypeB, PageReadOrder::RightToLeft)
                },
                &overrides,
            ),
        )
    };
    let mut app = TestApp::new();
    let mut window = build(&mut app);
    let left = in_page(&mut window, 0.1, 0.2);
    tap(&mut window, left);
    tap(&mut window, left);
    settle(&mut app, &mut window);
    assert_eq!(
        shown(&window),
        [START + 2],
        "two forward turns, not the first page"
    );

    // The binding does work for a mouse double click.
    let mut app = TestApp::new();
    let mut window = build(&mut app);
    let at = in_page(&mut window, 0.1, 0.2);
    window.simulate_mouse_down(at, MouseButton::Left);
    window.simulate_mouse_up(at, MouseButton::Left);
    let press = MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    };
    dispatch_mouse(&mut app, &window, press);
    window.simulate_mouse_up(at, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [0], "the mouse double click ran FirstPage");
}

#[test]
fn a_touch_tap_uses_the_platform_slop() {
    // The reader preserves the platform's 8 logical pixel tap slop.
    for (travel, taps) in [
        (0.0, true),
        (5.0, true),
        (6.0, true),
        (8.0, true),
        (9.0, false),
    ] {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
        );
        let start = in_page(&mut window, 0.1, 0.2);
        let end = start + point(px(travel), px(0.0));
        touch(&mut window, TouchPhase::Started, start);
        touch(&mut window, TouchPhase::Moved, end);
        touch(&mut window, TouchPhase::Ended, end);
        settle(&mut app, &mut window);
        let expected = if taps { START + 1 } else { START };
        assert_eq!(shown(&window), [expected], "{travel}px of travel");
    }
}

#[test]
fn a_touch_tap_on_docked_chrome_leaves_a_held_mouse_press_alone() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeA),
    );
    let on_page = in_page(&mut window, 0.9, 0.2);
    let on_slider = window.read(|view, _| view.page_slider.track.get().expect("slider").center());
    window.simulate_mouse_down(on_page, MouseButton::Left);
    // The synthesized press lands on the slider, outside the page, and its
    // release comes to the page's outside-release handler.
    tap(&mut window, on_slider);
    settle(&mut app, &mut window);
    assert!(
        window.read(|view, _| view.input.held().contains(lt_input::Button::Left)),
        "the physical press is still down"
    );
    let before = shown(&window);
    assert!(
        before[0] + 1 < PAGES,
        "room to turn forward from {before:?}"
    );
    window.simulate_mouse_up(on_page, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [before[0] + 1], "the mouse's LeftClick ran");
    assert!(window.read(|view, _| view.input.held().is_empty()));
}

#[test]
fn a_lift_far_from_where_the_finger_landed_is_no_tap_even_with_no_move() {
    // No movement events arrive. NeeView's 16 logical pixel threshold
    // on either axis still rejects an overly distant lift.
    for (dx, dy, taps) in [
        (0.0, 0.0, true),
        (16.0, 0.0, true),
        (0.0, -16.0, true),
        (17.0, 0.0, false),
        (0.0, 17.0, false),
        (-40.0, 0.0, false),
        (10.0, 10.0, true),
    ] {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
        );
        // Both ends stay inside the left zone.
        let start = in_page(&mut window, 0.2, 0.2) + point(px(40.0), px(40.0));
        let end = start + point(px(dx), px(dy));
        touch(&mut window, TouchPhase::Started, start);
        touch(&mut window, TouchPhase::Ended, end);
        settle(&mut app, &mut window);
        let expected = if taps { START + 1 } else { START };
        assert_eq!(
            shown(&window),
            [expected],
            "lift ({dx}, {dy}) from the landing"
        );
    }
}

#[test]
fn a_touch_lift_after_deactivation_and_reactivation_does_not_tap() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        touch_options(ReadOrder::RightToLeft, InputScheme::TypeB),
    );
    let mut other = app.open_window(|_, _| gpui_kit::Empty);
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);

    let start = in_page(&mut window, 0.2, 0.2) + point(px(40.0), px(40.0));
    touch(&mut window, TouchPhase::Started, start);
    other.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    assert!(!window.update(|_, window, _| window.is_window_active()));
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    assert!(window.update(|_, window, _| window.is_window_active()));

    // GPUI may still deliver the lift after reactivation; without the cleared
    // touch origin, the reader must not dispatch a zone tap.
    touch(&mut window, TouchPhase::Ended, start);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START]);

    // A fresh tap after reactivation still works normally.
    tap(&mut window, start);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1]);
}

// Shift with an arrow steps one page. NeeView's presets leave it to the
// reader; Leafturn's schemes bind it, so it can be unbound and reversal decides
// its direction.

#[test]
fn shift_arrows_step_by_the_keymap_in_leafturns_schemes_and_obey_reversal() {
    for scheme in [InputScheme::Modern, InputScheme::Mpv] {
        for book in [ReadOrder::RightToLeft, ReadOrder::LeftToRight] {
            for reverse_page_move in [true, false] {
                let case = format!("{scheme:?} {book:?} reversal {reverse_page_move}");
                let mut app = TestApp::new();
                let mut window = open(
                    &mut app,
                    options(
                        book,
                        InputSettings {
                            reverse_page_move,
                            ..settings(scheme, PageReadOrder::RightToLeft)
                        },
                        &Overrides::default(),
                    ),
                );
                // The preset's left is the next page. A book that reads the
                // other way sends it back when reversal is on.
                let reversed = reverse_page_move && book == ReadOrder::LeftToRight;
                let (left, right) = if reversed {
                    (START - 1, START + 1)
                } else {
                    (START + 1, START - 1)
                };
                window.simulate_keystroke("shift-left");
                settle(&mut app, &mut window);
                assert_eq!(shown(&window), [left], "{case}: Shift+Left");
                window.simulate_keystroke("shift-right");
                settle(&mut app, &mut window);
                assert_eq!(shown(&window), [START], "{case}: Shift+Right undoes it");
                window.simulate_keystroke("shift-right");
                settle(&mut app, &mut window);
                assert_eq!(shown(&window), [right], "{case}: Shift+Right");
            }
        }
    }
}

#[test]
fn unbinding_a_shift_arrow_in_leafturns_schemes_leaves_it_doing_nothing() {
    use lt_input::{ShortcutEditor, editor::first_slot};
    for scheme in [InputScheme::Modern, InputScheme::Mpv] {
        let preset = Preset {
            scheme,
            order: PageReadOrder::RightToLeft,
        };
        let mut editor = ShortcutEditor::new(&Overrides::new(preset)).unwrap();
        assert!(
            editor
                .unbind(
                    first_slot(CommandId::NextOnePage),
                    "Shift+Left".parse().unwrap()
                )
                .unwrap()
        );
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(
                ReadOrder::RightToLeft,
                settings(scheme, PageReadOrder::RightToLeft),
                editor.overrides(),
            ),
        );
        window.simulate_keystroke("shift-left");
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [START], "{scheme:?}: the unbound key moved");
        // Its partner still works.
        window.simulate_keystroke("shift-right");
        settle(&mut app, &mut window);
        assert_eq!(shown(&window), [START - 1], "{scheme:?}");
    }
}

#[test]
fn neeviews_presets_keep_the_readers_own_shift_arrows() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        options(
            ReadOrder::RightToLeft,
            settings(InputScheme::TypeA, PageReadOrder::RightToLeft),
            &Overrides::default(),
        ),
    );
    window.simulate_keystroke("shift-left");
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1]);
}

#[test]
fn sampling_toggles_on_n_and_on_shift_s_where_a_scheme_gives_n_away() {
    use lt_raster::compose::Filter;
    for (scheme, key) in [
        (InputScheme::TypeA, "n"),
        (InputScheme::Modern, "n"),
        (InputScheme::Vim, "shift-s"),
        (InputScheme::Mpv, "shift-s"),
    ] {
        let mut app = TestApp::new();
        let mut window = open(
            &mut app,
            options(
                ReadOrder::RightToLeft,
                settings(scheme, PageReadOrder::RightToLeft),
                &Overrides::default(),
            ),
        );
        let filter =
            |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.transforms.filter);
        let start = filter(&window);
        let other = if start == Filter::Nearest {
            Filter::Bilinear
        } else {
            Filter::Nearest
        };
        window.simulate_keystroke(key);
        assert_eq!(filter(&window), other, "{scheme:?} {key}");
        window.simulate_keystroke(key);
        assert_eq!(filter(&window), start, "{scheme:?} {key}");
    }
    // Vim's N is the next book's, even in a reader with no other book, and
    // the sampling stays where it was.
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        options(
            ReadOrder::RightToLeft,
            settings(InputScheme::Vim, PageReadOrder::RightToLeft),
            &Overrides::default(),
        ),
    );
    let start = window.read(|view, _| view.transforms.filter);
    window.simulate_keystroke("n");
    window.read(|view, _| assert_eq!(view.transforms.filter, start));
}

#[test]
fn a_bound_shift_s_is_left_to_its_command_even_when_that_runs_nowhere() {
    use lt_input::{Resolution, ShortcutEditor, editor::first_slot};
    let mut editor = ShortcutEditor::new(&Overrides::new(Preset::default())).unwrap();
    editor
        .bind(
            first_slot(CommandId::NextBook),
            "Shift+S".parse().unwrap(),
            Resolution::Refuse,
        )
        .unwrap();
    let mut app = TestApp::new();
    // A reader with no other book declines the key, which must not switch
    // the sampling instead.
    let mut window = open(
        &mut app,
        options(
            ReadOrder::RightToLeft,
            settings(InputScheme::TypeA, PageReadOrder::RightToLeft),
            editor.overrides(),
        ),
    );
    let start = window.read(|view, _| view.transforms.filter);
    window.simulate_keystroke("shift-s");
    window.read(|view, _| assert_eq!(view.transforms.filter, start));
    window.simulate_keystroke("n");
    window.read(|view, _| assert_ne!(view.transforms.filter, start));
}
