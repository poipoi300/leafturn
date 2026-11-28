//! Drag actions that move, zoom, rotate and flip the page, driven by real
//! window events: the buttons and modifiers that start each, what it does to
//! the transform, and every way it ends.

use std::{cell::Cell, rc::Rc};

use super::{
    DragSensitivity, ReaderOptions, ReaderView,
    drag_actions::WindowMover,
    tests::{indices, page},
};
use gpui_kit::{
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, TestApp, TestAppWindow,
    Window, point, px,
};
use lt_command::{Argument, CommandId};
use lt_core::{
    geom::Rect,
    pan_zoom::{MovementConstraint, ZOOM_LIMITS},
    view_transform::{FlipAxis, TransformPreferences},
};
use lt_input::{DragActionId, DragKey, DragKeymap, InputRouter, Overrides};

const PAGES: usize = 5;
const START: usize = 2;
type At = gpui_kit::Point<gpui_kit::Pixels>;

fn key(text: &str) -> DragKey {
    text.parse().unwrap()
}

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

fn options(keys: DragKeymap) -> ReaderOptions {
    let settings = lt_command::InputSettings::default();
    let mut input = InputRouter::new(settings, &Overrides::new(settings.preset)).unwrap();
    input.set_drag_keymap(keys);
    ReaderOptions {
        input,
        transforms: TransformPreferences {
            movement: MovementConstraint::None,
            ..TransformPreferences::default()
        },
        ..ReaderOptions::default()
    }
}

/// A five-page book on its middle page, with `keys` starting the drags.
fn open(app: &mut TestApp, keys: DragKeymap) -> TestAppWindow<ReaderView> {
    open_with(app, keys, |_| {})
}

fn open_with(
    app: &mut TestApp,
    keys: DragKeymap,
    edit: impl FnOnce(&mut ReaderOptions),
) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let mut options = options(keys);
    edit(&mut options);
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Drag".into(),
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
    window
}

fn shown(window: &TestAppWindow<ReaderView>) -> Vec<usize> {
    window.read(|view, _| indices(view))
}

fn centre() -> At {
    point(px(300.0), px(250.0))
}

fn by(base: At, x: f32, y: f32) -> At {
    base + point(px(x), px(y))
}

fn down(window: &mut TestAppWindow<ReaderView>, at: At, button: MouseButton, modifiers: Modifiers) {
    window.simulate_event(MouseDownEvent {
        position: at,
        button,
        modifiers,
        click_count: 1,
        first_mouse: false,
    });
}

fn up(window: &mut TestAppWindow<ReaderView>, at: At, button: MouseButton) {
    window.simulate_event(MouseUpEvent {
        position: at,
        button,
        modifiers: Modifiers::default(),
        click_count: 1,
    });
}

fn drag(window: &mut TestAppWindow<ReaderView>, at: At, button: MouseButton, modifiers: Modifiers) {
    window.simulate_event(MouseMoveEvent {
        position: at,
        pressed_button: Some(button),
        modifiers,
    });
    window.draw();
}

const NONE: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: false,
    platform: false,
    function: false,
};

fn ctrl() -> Modifiers {
    Modifiers {
        control: true,
        ..NONE
    }
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..NONE
    }
}

fn alt() -> Modifiers {
    Modifiers { alt: true, ..NONE }
}

fn manual(window: &TestAppWindow<ReaderView>) -> lt_core::view_transform::ViewTransform {
    window.read(|view, _| view.transforms.manual)
}

fn geometry(window: &TestAppWindow<ReaderView>) -> lt_core::pan_zoom::Geometry {
    window.read(|view, _| view.transforms.geometry.expect("a placed frame"))
}

fn scale_factor(window: &mut TestAppWindow<ReaderView>) -> f64 {
    window.update(|_, window, _| f64::from(window.scale_factor()))
}

/// The view's centre in logical pixels.
fn view_centre(window: &mut TestAppWindow<ReaderView>) -> At {
    let scale = scale_factor(window);
    let centre = geometry(window).view.center();
    #[allow(clippy::cast_possible_truncation)]
    let logical = |device: f64| px((device / scale) as f32);
    point(logical(centre.x), logical(centre.y))
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() < 1e-6 * right.abs().max(1.0)
}

fn assert_spent(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    settle(app, window);
    assert_eq!(shown(window), [START], "the drag spent the click");
}

#[test]
fn the_default_keys_start_move_angle_scale_slider_and_flip() {
    for (modifiers, action) in [
        (NONE, DragActionId::Move),
        (shift(), DragActionId::Angle),
        (ctrl(), DragActionId::ScaleSlider),
        (alt(), DragActionId::FlipHorizontal),
    ] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, DragKeymap::new());
        let from = view_centre(&mut window);
        down(&mut window, from, MouseButton::Left, modifiers);
        assert_eq!(window.read(|view, _| view.active_drag_action()), None);
        drag(
            &mut window,
            by(from, 20.0, 0.0),
            MouseButton::Left,
            modifiers,
        );
        assert_eq!(
            window.read(|view, _| view.active_drag_action()),
            Some(action)
        );
        up(&mut window, by(from, 20.0, 0.0), MouseButton::Left);
        assert_eq!(window.read(|view, _| view.active_drag_action()), None);
        assert_spent(&mut app, &mut window);
    }
}

#[test]
fn a_move_drag_pans_and_escape_ends_it_where_it_is() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let scale = scale_factor(&mut window);
    let before = manual(&window).offset();
    let from = centre();
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 30.0, -10.0), MouseButton::Left, NONE);
    let panned = manual(&window).offset();
    assert!(close(panned.x, before.x + 30.0 * scale));
    assert!(close(panned.y, before.y - 10.0 * scale));
    window.simulate_keystroke("escape");
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    drag(&mut window, by(from, 60.0, -10.0), MouseButton::Left, NONE);
    assert_eq!(
        manual(&window).offset(),
        panned,
        "the pan stays and the drag is over"
    );
    up(&mut window, by(from, 60.0, -10.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
}

#[test]
fn scale_slider_doubles_per_hundred_pixels_and_escape_restores_the_view() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let before = manual(&window);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
    assert!(close(manual(&window).scale(), before.scale() * 2.0));
    drag(
        &mut window,
        by(from, 200.0, 40.0),
        MouseButton::Left,
        ctrl(),
    );
    assert!(close(manual(&window).scale(), before.scale() * 4.0));
    drag(
        &mut window,
        by(from, -100.0, 0.0),
        MouseButton::Left,
        ctrl(),
    );
    assert!(close(manual(&window).scale(), before.scale() / 2.0));
    // Zooming about the view's centre leaves a centred page centred.
    let geometry = geometry(&window);
    let (page, view) = (geometry.content.center(), geometry.view.center());
    assert!(close(page.x, view.x) && close(page.y, view.y));
    up(&mut window, by(from, -100.0, 0.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
    let kept = manual(&window);
    assert!(
        close(kept.scale(), before.scale() / 2.0),
        "release keeps it"
    );

    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 80.0, 0.0), MouseButton::Left, ctrl());
    assert_ne!(manual(&window), kept);
    window.simulate_keystroke("escape");
    assert_eq!(
        manual(&window),
        kept,
        "Escape puts back the whole transform"
    );
    up(&mut window, by(from, 80.0, 0.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
    assert_eq!(manual(&window), kept);
}

#[test]
fn scale_slider_follows_sensitivity_and_stops_at_the_zoom_limits() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    window.update(|view, _, _| {
        view.set_drag_sensitivity(DragSensitivity {
            scale_slider: 0.5,
            angle_slider: 1.0,
            ..DragSensitivity::default()
        });
    });
    let before = manual(&window).scale();
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 200.0, 0.0), MouseButton::Left, ctrl());
    assert!(
        close(manual(&window).scale(), before * 2.0),
        "half the rate"
    );
    up(&mut window, by(from, 200.0, 0.0), MouseButton::Left);

    // Sensitivity is held to NeeView's range.
    window.update(|view, _, _| {
        view.set_drag_sensitivity(DragSensitivity {
            scale_slider: 50.0,
            angle_slider: 1.0,
            ..DragSensitivity::default()
        });
    });
    let kept = manual(&window).scale();
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 50.0, 0.0), MouseButton::Left, ctrl());
    assert!(close(manual(&window).scale(), kept * 2.0), "capped at 2.0");
    drag(
        &mut window,
        by(from, 2000.0, 0.0),
        MouseButton::Left,
        ctrl(),
    );
    assert_eq!(manual(&window).scale(), ZOOM_LIMITS.1);
    drag(
        &mut window,
        by(from, -2000.0, 0.0),
        MouseButton::Left,
        ctrl(),
    );
    assert_eq!(manual(&window).scale(), ZOOM_LIMITS.0);
    up(&mut window, from, MouseButton::Left);
}

#[test]
fn scale_follows_the_pointers_distance_from_the_centre() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::Scale, key("Ctrl+MiddleButton"));
    let mut app = TestApp::new();
    let mut window = open(&mut app, keys);
    let before = manual(&window).scale();
    let middle = view_centre(&mut window);
    // The first sweep starts from where the pointer is at least 32 pixels out.
    let start = by(middle, 10.0, 0.0);
    down(&mut window, start, MouseButton::Middle, ctrl());
    drag(
        &mut window,
        by(middle, 20.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert_eq!(manual(&window).scale(), before, "too close to measure from");
    drag(
        &mut window,
        by(middle, 100.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert_eq!(manual(&window).scale(), before, "that move set the start");
    drag(
        &mut window,
        by(middle, 150.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(close(manual(&window).scale(), before * 1.5));
    drag(
        &mut window,
        by(middle, 0.0, 200.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(
        close(manual(&window).scale(), before * 2.0),
        "any direction"
    );
    drag(
        &mut window,
        by(middle, -50.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(close(manual(&window).scale(), before * 0.5));
    up(&mut window, by(middle, -50.0, 0.0), MouseButton::Middle);
    assert_spent(&mut app, &mut window);
}

#[test]
fn angle_sweeps_about_the_view_centre_and_cancels_clean() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let before = manual(&window);
    let middle = view_centre(&mut window);
    down(
        &mut window,
        by(middle, 100.0, 0.0),
        MouseButton::Left,
        shift(),
    );
    drag(
        &mut window,
        by(middle, 100.0, 40.0),
        MouseButton::Left,
        shift(),
    );
    drag(
        &mut window,
        by(middle, 0.0, 100.0),
        MouseButton::Left,
        shift(),
    );
    assert!(
        close(manual(&window).angle(), 90.0),
        "clockwise on screen: {}",
        manual(&window).angle()
    );
    drag(
        &mut window,
        by(middle, -100.0, 0.0),
        MouseButton::Left,
        shift(),
    );
    assert!(close(manual(&window).angle().abs(), 180.0));
    drag(
        &mut window,
        by(middle, 0.0, -100.0),
        MouseButton::Left,
        shift(),
    );
    assert!(close(manual(&window).angle(), -90.0));
    up(&mut window, by(middle, 0.0, -100.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
    assert!(close(manual(&window).angle(), -90.0), "release keeps it");

    // The sweep restarts from zero for the next drag and cancels cleanly.
    let kept = manual(&window);
    down(
        &mut window,
        by(middle, 100.0, 0.0),
        MouseButton::Left,
        shift(),
    );
    drag(
        &mut window,
        by(middle, 0.0, 100.0),
        MouseButton::Left,
        shift(),
    );
    assert!(close(manual(&window).angle(), 0.0), "-90 + 90");
    window.simulate_keystroke("escape");
    assert_eq!(manual(&window), kept);
    assert_ne!(kept, before);
    up(&mut window, by(middle, 0.0, 100.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
}

#[test]
fn angle_waits_for_a_pointer_far_enough_from_the_centre() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let middle = view_centre(&mut window);
    down(
        &mut window,
        by(middle, 4.0, 0.0),
        MouseButton::Left,
        shift(),
    );
    drag(
        &mut window,
        by(middle, 0.0, 8.0),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(manual(&window).angle(), 0.0, "no reference vector yet");
    drag(
        &mut window,
        by(middle, 80.0, 8.0),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(manual(&window).angle(), 0.0, "that move set the reference");
    drag(
        &mut window,
        by(middle, 80.0, 80.0),
        MouseButton::Left,
        shift(),
    );
    assert!(manual(&window).angle() > 20.0);
    up(&mut window, by(middle, 80.0, 80.0), MouseButton::Left);
}

#[test]
fn angle_slider_turns_with_sideways_movement_and_sensitivity() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::AngleSlider, key("Ctrl+Alt+LeftButton"));
    let mut app = TestApp::new();
    let mut window = open(&mut app, keys);
    let from = view_centre(&mut window);
    let both = Modifiers {
        control: true,
        alt: true,
        ..NONE
    };
    down(&mut window, from, MouseButton::Left, both);
    drag(&mut window, by(from, -40.0, 0.0), MouseButton::Left, both);
    assert!(close(manual(&window).angle(), 20.0), "left is clockwise");
    drag(&mut window, by(from, 60.0, 9.0), MouseButton::Left, both);
    assert!(close(manual(&window).angle(), -30.0));
    up(&mut window, by(from, 60.0, 9.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);

    window.update(|view, _, _| {
        view.set_drag_sensitivity(DragSensitivity {
            scale_slider: 1.0,
            angle_slider: 2.0,
            ..DragSensitivity::default()
        });
    });
    down(&mut window, from, MouseButton::Left, both);
    drag(&mut window, by(from, -10.0, 0.0), MouseButton::Left, both);
    assert!(close(manual(&window).angle(), -30.0 + 10.0));
    up(&mut window, by(from, -10.0, 0.0), MouseButton::Left);
}

#[test]
fn angle_drag_rounds_to_the_angle_frequency() {
    let mut app = TestApp::new();
    app.update(|cx| cx.set_reduce_motion(true));
    let mut options = options(DragKeymap::new());
    options.transforms.angle_frequency = 45.0;
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Drag".into(),
            options,
            || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    settle(&mut app, &mut window);
    let centre = view_centre(&mut window);
    // Start 80 px to the right of centre (past the radial dead zone).
    let start = by(centre, 80.0, 0.0);
    down(&mut window, start, MouseButton::Left, shift());
    // Sweep ~30 degrees clockwise -> snaps to 45 degrees.
    drag(
        &mut window,
        by(
            centre,
            80.0 * 30.0_f32.to_radians().cos(),
            80.0 * 30.0_f32.to_radians().sin(),
        ),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(manual(&window).angle(), 45.0, "30 degrees rounds up to 45");
    // Sweep ~15 degrees clockwise -> snaps back to 0 degrees.
    drag(
        &mut window,
        by(
            centre,
            80.0 * 15.0_f32.to_radians().cos(),
            80.0 * 15.0_f32.to_radians().sin(),
        ),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(manual(&window).angle(), 0.0, "15 degrees rounds down to 0");
    up(&mut window, start, MouseButton::Left);
}

#[test]
fn angle_rounds_to_the_angle_frequency() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::AngleSlider, key("Ctrl+Alt+LeftButton"));
    let mut app = TestApp::new();
    app.update(|cx| cx.set_reduce_motion(true));
    let mut options = options(keys);
    options.transforms.angle_frequency = 45.0;
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Drag".into(),
            options,
            || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    settle(&mut app, &mut window);
    let from = view_centre(&mut window);
    let both = Modifiers {
        control: true,
        alt: true,
        ..NONE
    };
    down(&mut window, from, MouseButton::Left, both);
    drag(&mut window, by(from, -50.0, 0.0), MouseButton::Left, both);
    assert_eq!(manual(&window).angle(), 45.0, "25 degrees rounds up");
    drag(&mut window, by(from, -40.0, 0.0), MouseButton::Left, both);
    assert_eq!(manual(&window).angle(), 0.0, "20 degrees rounds down");
    drag(&mut window, by(from, -45.0, 0.0), MouseButton::Left, both);
    assert_eq!(manual(&window).angle(), 45.0, "22.5 degrees rounds up");
    drag(&mut window, by(from, -10.0, 0.0), MouseButton::Left, both);
    assert_eq!(manual(&window).angle(), 0.0, "5 degrees rounds to nothing");
    up(&mut window, by(from, -10.0, 0.0), MouseButton::Left);
}

#[test]
fn flip_horizontal_sets_the_flip_each_time_the_margin_is_crossed() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let flipped = |window: &TestAppWindow<ReaderView>| manual(window).flipped(FlipAxis::Horizontal);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, alt());
    drag(&mut window, by(from, 10.0, 0.0), MouseButton::Left, alt());
    assert!(!flipped(&window), "inside the 16 pixel margin");
    drag(&mut window, by(from, 40.0, 0.0), MouseButton::Left, alt());
    assert!(flipped(&window));
    // The mark followed to 24, so another 16 pixels on does not flip again.
    drag(&mut window, by(from, 80.0, 0.0), MouseButton::Left, alt());
    assert!(flipped(&window));
    drag(&mut window, by(from, 70.0, 0.0), MouseButton::Left, alt());
    assert!(flipped(&window), "a small step back stays flipped");
    drag(&mut window, by(from, 40.0, 0.0), MouseButton::Left, alt());
    assert!(!flipped(&window), "crossing the margin back unflips");
    assert!(!manual(&window).flipped(FlipAxis::Vertical));
    up(&mut window, by(from, 40.0, 0.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
}

#[test]
fn flip_vertical_follows_the_pointer_up_and_down_and_escape_unflips() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::FlipVertical, key("Alt+MiddleButton"));
    let mut app = TestApp::new();
    let mut window = open(&mut app, keys);
    let before = manual(&window);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Middle, alt());
    drag(&mut window, by(from, 3.0, 30.0), MouseButton::Middle, alt());
    assert!(manual(&window).flipped(FlipAxis::Vertical));
    assert!(!manual(&window).flipped(FlipAxis::Horizontal));
    window.simulate_keystroke("escape");
    assert_eq!(manual(&window), before, "the flip is undone");
    drag(&mut window, by(from, 3.0, 80.0), MouseButton::Middle, alt());
    assert_eq!(manual(&window), before, "and the drag is over");
    up(&mut window, by(from, 3.0, 80.0), MouseButton::Middle);
    assert_spent(&mut app, &mut window);

    // Dragging up from a flipped page unflips it.
    down(&mut window, from, MouseButton::Middle, alt());
    drag(&mut window, by(from, 0.0, 40.0), MouseButton::Middle, alt());
    up(&mut window, by(from, 0.0, 40.0), MouseButton::Middle);
    assert!(manual(&window).flipped(FlipAxis::Vertical));
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 0.0, -40.0),
        MouseButton::Middle,
        alt(),
    );
    assert!(!manual(&window).flipped(FlipAxis::Vertical));
    up(&mut window, by(from, 0.0, -40.0), MouseButton::Middle);
}

fn marquee_keys() -> DragKeymap {
    let mut keys = DragKeymap::new();
    keys.unbind(DragActionId::Angle);
    keys.bind(DragActionId::MarqueeZoom, key("Shift+LeftButton"));
    keys
}

fn marquee(window: &TestAppWindow<ReaderView>) -> Option<Rect> {
    window.read(|view, _| view.marquee())
}

#[test]
fn marquee_zoom_draws_a_band_and_zooms_to_the_selection_on_release() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, marquee_keys());
    let before = manual(&window);
    let content_before = geometry(&window).content;
    let scale = scale_factor(&mut window);
    let middle = view_centre(&mut window);
    let from = by(middle, 40.0, -20.0);
    down(&mut window, from, MouseButton::Left, shift());
    assert_eq!(marquee(&window), None);
    drag(
        &mut window,
        by(from, 60.0, 30.0),
        MouseButton::Left,
        shift(),
    );
    let band = marquee(&window).expect("a band while dragging");
    assert_eq!(
        (band.min.x, band.min.y, band.width(), band.height()),
        (
            f64::from(f32::from(from.x)),
            f64::from(f32::from(from.y)),
            60.0,
            30.0
        )
    );
    drag(
        &mut window,
        by(from, 100.0, 80.0),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(marquee(&window).unwrap().width(), 100.0);
    assert_eq!(manual(&window), before, "nothing zooms until the release");
    // Dragging back past the press flips the band, not its size.
    drag(
        &mut window,
        by(from, -50.0, -40.0),
        MouseButton::Left,
        shift(),
    );
    let flipped = marquee(&window).unwrap();
    assert_eq!((flipped.width(), flipped.height()), (50.0, 40.0));
    drag(
        &mut window,
        by(from, 100.0, 80.0),
        MouseButton::Left,
        shift(),
    );
    up(&mut window, by(from, 100.0, 80.0), MouseButton::Left);
    assert_eq!(marquee(&window), None);
    assert_spent(&mut app, &mut window);

    let view = geometry(&window).view;
    let zoom = (view.width() / (100.0 * scale)).min(view.height() / (80.0 * scale));
    assert!(
        close(manual(&window).scale(), before.scale() * zoom),
        "zoomed by {zoom}: {}",
        manual(&window).scale()
    );
    // The selected region is now centred. Where it was on the page is a
    // fraction of the content, and it is the same fraction after.
    let selected = (
        f64::from(f32::from(from.x)) * scale + 50.0 * scale,
        f64::from(f32::from(from.y)) * scale + 40.0 * scale,
    );
    let fraction = (
        (selected.0 - content_before.min.x) / content_before.width(),
        (selected.1 - content_before.min.y) / content_before.height(),
    );
    let content = geometry(&window).content;
    let landed = (
        content.min.x + fraction.0 * content.width(),
        content.min.y + fraction.1 * content.height(),
    );
    assert!(
        (landed.0 - view.center().x).abs() <= 1.5,
        "{landed:?} {view:?}"
    );
    assert!(
        (landed.1 - view.center().y).abs() <= 1.5,
        "{landed:?} {view:?}"
    );
}

/// The zoom that a band of `width` by `height` logical pixels asks for.
fn band_zoom(window: &mut TestAppWindow<ReaderView>, width: f64, height: f64) -> f64 {
    let scale = scale_factor(window);
    let view = geometry(window).view;
    (view.width() / (width * scale)).min(view.height() / (height * scale))
}

#[test]
fn a_narrow_marquee_zooms_within_the_limits_and_a_flat_one_zooms_nothing() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, marquee_keys());
    let before = manual(&window);
    let from = view_centre(&mut window);
    let zoom = band_zoom(&mut window, 6.5, 40.0);
    down(&mut window, from, MouseButton::Left, shift());
    drag(&mut window, by(from, 6.5, 40.0), MouseButton::Left, shift());
    assert!(marquee(&window).is_some());
    up(&mut window, by(from, 6.5, 40.0), MouseButton::Left);
    assert_eq!(marquee(&window), None);
    let expected = (before.scale() * zoom).min(ZOOM_LIMITS.1);
    assert!(
        close(manual(&window).scale(), expected),
        "{} against {expected}",
        manual(&window).scale()
    );
    assert_spent(&mut app, &mut window);

    // A band with no width has no region to zoom to.
    let kept = manual(&window);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, shift());
    drag(&mut window, by(from, 0.0, 40.0), MouseButton::Left, shift());
    assert_eq!(marquee(&window).unwrap().width(), 0.0);
    up(&mut window, by(from, 0.0, 40.0), MouseButton::Left);
    assert_eq!(manual(&window), kept);
    assert_spent(&mut app, &mut window);
}

/// Drags a marquee from `from` to `last`, releases it at `release`, and
/// returns the zoom it made over the start and the zoom a band of `band`
/// logical pixels asks for.
fn marquee_release(
    from_offset: (f32, f32),
    last: (f32, f32),
    release: impl FnOnce(At) -> At,
    band: impl FnOnce(At, f64) -> (f64, f64),
) -> (f64, f64) {
    let mut app = TestApp::new();
    let mut window = open(&mut app, marquee_keys());
    let before = manual(&window).scale();
    let from = by(view_centre(&mut window), from_offset.0, from_offset.1);
    let left = geometry(&window).view.min.x / scale_factor(&mut window);
    let (width, height) = band(from, left);
    let wanted = band_zoom(&mut window, width, height);
    down(&mut window, from, MouseButton::Left, shift());
    drag(
        &mut window,
        by(from, last.0, last.1),
        MouseButton::Left,
        shift(),
    );
    up(&mut window, release(from), MouseButton::Left);
    assert_eq!(marquee(&window), None);
    assert_spent(&mut app, &mut window);
    (manual(&window).scale() / before, wanted)
}

#[test]
fn a_marquee_zooms_to_where_the_button_came_up_not_where_it_last_moved() {
    // Up over the page, further than the last move.
    let (made, wanted) = marquee_release(
        (20.0, -10.0),
        (60.0, 30.0),
        |from| by(from, 100.0, 80.0),
        |_, _| (100.0, 80.0),
    );
    assert!(close(made, wanted), "{made} against {wanted}");
    // Up off the window, which the band clamps to the page's left edge.
    let (made, wanted) = marquee_release(
        (20.0, -10.0),
        (60.0, 30.0),
        |from| point(px(-100.0), from.y + px(30.0)),
        |from, left| (f64::from(f32::from(from.x)) - left, 30.0),
    );
    assert!(close(made, wanted), "{made} against {wanted}");
}

#[test]
fn marquee_zoom_cancels_on_escape_a_second_button_and_losing_the_window() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, marquee_keys());
    let mut other = app.open_window(|_, _| gpui_kit::Empty);
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    let before = manual(&window);
    let from = view_centre(&mut window);
    let to = by(from, 90.0, 60.0);

    for cancel in ["escape", "button", "deactivate"] {
        down(&mut window, from, MouseButton::Left, shift());
        drag(&mut window, to, MouseButton::Left, shift());
        assert!(marquee(&window).is_some(), "{cancel}");
        match cancel {
            "escape" => window.simulate_keystroke("escape"),
            "button" => down(&mut window, to, MouseButton::Right, shift()),
            _ => {
                other.update(|_, window, _| window.activate_window());
                settle(&mut app, &mut window);
                assert!(!window.update(|_, window, _| window.is_window_active()));
            }
        }
        assert_eq!(marquee(&window), None, "{cancel}");
        assert_eq!(window.read(|view, _| view.active_drag_action()), None);
        assert_eq!(manual(&window), before, "{cancel} zooms nothing");
        up(&mut window, to, MouseButton::Right);
        up(&mut window, to, MouseButton::Left);
        assert_spent(&mut app, &mut window);
        assert_eq!(manual(&window), before, "{cancel} release");
        window.update(|_, window, _| window.activate_window());
        settle(&mut app, &mut window);
    }
}

#[test]
fn marquee_zoom_stays_inside_the_page_area_over_docked_chrome() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, marquee_keys());
    let scale = scale_factor(&mut window);
    let view = geometry(&window).view;
    let top = view.min.y / scale;
    let bottom = view.max.y / scale;
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, shift());
    // Over the toolbar and, below, over the slider that occludes the page.
    drag(
        &mut window,
        point(from.x, px(2.0)),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(marquee(&window).unwrap().min.y, top);
    let window_height = window.update(|_, window, _| window.viewport_size().height);
    drag(
        &mut window,
        point(from.x, window_height - px(1.0)),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(marquee(&window).unwrap().max.y, bottom);
    up(&mut window, from, MouseButton::Left);
    assert_eq!(marquee(&window), None);
}

#[test]
fn nothing_new_starts_from_the_toolbar() {
    for modifiers in [shift(), ctrl(), alt()] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, marquee_keys());
        let before = manual(&window);
        let bar =
            window.read(|view, _| point(px(300.0), px(view.appearance.metrics().toolbar * 0.5)));
        down(&mut window, bar, MouseButton::Left, modifiers);
        drag(
            &mut window,
            by(bar, 90.0, 90.0),
            MouseButton::Left,
            modifiers,
        );
        assert_eq!(window.read(|view, _| view.active_drag_action()), None);
        assert_eq!(marquee(&window), None);
        assert_eq!(manual(&window), before);
        up(&mut window, by(bar, 90.0, 90.0), MouseButton::Left);
        assert_eq!(manual(&window), before);
        assert_spent(&mut app, &mut window);
    }
}

#[test]
fn the_slider_that_occludes_the_page_takes_every_drag_press() {
    for modifiers in [NONE, shift(), ctrl(), alt()] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, marquee_keys());
        let before = manual(&window);
        let bar = window.update(|view, window, _| {
            let height = view.slider_drawn_height(window);
            assert!(height > 0.0, "the slider covers the bottom of the viewport");
            point(px(300.0), window.viewport_size().height - px(height * 0.5))
        });
        down(&mut window, bar, MouseButton::Left, modifiers);
        drag(
            &mut window,
            by(bar, 60.0, -90.0),
            MouseButton::Left,
            modifiers,
        );
        assert_eq!(window.read(|view, _| view.active_drag_action()), None);
        assert_eq!(marquee(&window), None);
        assert_eq!(manual(&window), before);
        up(&mut window, by(bar, 60.0, -90.0), MouseButton::Left);
        assert_eq!(manual(&window), before);
    }
}

#[test]
fn a_text_overlay_blocks_drags_and_ends_one_in_progress() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let before = manual(&window);
    let from = view_centre(&mut window);

    // One that is running is put back when an overlay opens.
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
    assert_ne!(manual(&window), before);
    window.simulate_keystroke("ctrl-shift-p");
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.palette_open()));
    assert_eq!(manual(&window), before);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    drag(&mut window, by(from, 200.0, 0.0), MouseButton::Left, ctrl());
    assert_eq!(manual(&window), before, "the drag does not resume");
    up(&mut window, by(from, 200.0, 0.0), MouseButton::Left);
    window.simulate_keystroke("escape");
    settle(&mut app, &mut window);
    assert!(!window.read(|view, _| view.palette_open()));

    // And one cannot start under it.
    window.simulate_keystroke("ctrl-shift-p");
    settle(&mut app, &mut window);
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
    assert_eq!(manual(&window), before);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
}

#[test]
fn a_drag_with_no_run_action_spends_the_click_and_changes_nothing() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let before = manual(&window);
    let from = view_centre(&mut window);
    // The middle button has no drag action by default.
    down(&mut window, from, MouseButton::Middle, NONE);
    drag(&mut window, by(from, 60.0, 0.0), MouseButton::Middle, NONE);
    up(&mut window, by(from, 60.0, 0.0), MouseButton::Middle);
    assert_eq!(manual(&window), before);
    assert_spent(&mut app, &mut window);
    // A modifier no action takes does the same.
    let both = Modifiers {
        control: true,
        shift: true,
        ..NONE
    };
    down(&mut window, from, MouseButton::Left, both);
    drag(&mut window, by(from, 60.0, 0.0), MouseButton::Left, both);
    up(&mut window, by(from, 60.0, 0.0), MouseButton::Left);
    assert_eq!(manual(&window), before);
    assert_spent(&mut app, &mut window);
}

#[test]
fn drag_actions_wait_for_a_drawn_frame() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let before = manual(&window);
    let from = view_centre(&mut window);
    window.update(|view, _, _| view.frame_drawable = false);
    for modifiers in [NONE, ctrl(), shift(), alt()] {
        down(&mut window, from, MouseButton::Left, modifiers);
        drag(
            &mut window,
            by(from, 60.0, 30.0),
            MouseButton::Left,
            modifiers,
        );
        assert_eq!(window.read(|view, _| view.active_drag_action()), None);
        up(&mut window, by(from, 60.0, 30.0), MouseButton::Left);
    }
    assert_eq!(manual(&window), before);
}

fn angle_slider_keys() -> DragKeymap {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::AngleSlider, key("Ctrl+Alt+LeftButton"));
    keys
}

fn both() -> Modifiers {
    Modifiers {
        control: true,
        alt: true,
        ..NONE
    }
}

/// A page panned off centre, then a drag by `keys`'s action to `x` pixels
/// right of the press, in one move or in steps of one pixel.
fn dragged(
    keys: DragKeymap,
    modifiers: Modifiers,
    to: i16,
    stepped: bool,
) -> lt_core::view_transform::ViewTransform {
    let mut app = TestApp::new();
    let mut window = open(&mut app, keys);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 60.0, 40.0), MouseButton::Left, NONE);
    up(&mut window, by(from, 60.0, 40.0), MouseButton::Left);
    down(&mut window, from, MouseButton::Left, modifiers);
    if stepped {
        for step in 1..=to.unsigned_abs() {
            let x = f32::from(step).copysign(f32::from(to));
            drag(&mut window, by(from, x, 0.0), MouseButton::Left, modifiers);
        }
    } else {
        drag(
            &mut window,
            by(from, f32::from(to), 0.0),
            MouseButton::Left,
            modifiers,
        );
    }
    up(&mut window, by(from, f32::from(to), 0.0), MouseButton::Left);
    manual(&window)
}

#[test]
fn zoom_turn_and_flip_do_not_depend_on_how_finely_the_pointer_moves() {
    let single = dragged(DragKeymap::new(), ctrl(), 100, false);
    let stepped = dragged(DragKeymap::new(), ctrl(), 100, true);
    assert!(close(single.scale(), stepped.scale()));
    assert_eq!(single, stepped, "a zoom off centre lands in one place");

    let single = dragged(angle_slider_keys(), both(), -180, false);
    let stepped = dragged(angle_slider_keys(), both(), -180, true);
    assert!(close(single.angle(), 90.0));
    assert_eq!(single, stepped, "a turn off centre lands in one place");

    let single = dragged(DragKeymap::new(), alt(), 40, false);
    let stepped = dragged(DragKeymap::new(), alt(), 40, true);
    assert!(single.flipped(FlipAxis::Horizontal));
    assert_eq!(single, stepped, "a flip off centre lands in one place");
}

#[test]
fn going_back_to_the_start_puts_the_view_back_exactly() {
    for (keys, modifiers, out) in [
        (DragKeymap::new(), ctrl(), 100_i16),
        (angle_slider_keys(), both(), -60),
        (DragKeymap::new(), alt(), 40),
    ] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, keys);
        let from = view_centre(&mut window);
        down(&mut window, from, MouseButton::Left, NONE);
        drag(&mut window, by(from, 60.0, 40.0), MouseButton::Left, NONE);
        up(&mut window, by(from, 60.0, 40.0), MouseButton::Left);
        let before = manual(&window);
        down(&mut window, from, MouseButton::Left, modifiers);
        let steps = out.unsigned_abs();
        for step in (1..=steps).chain((0..steps).rev()) {
            let x = f32::from(step).copysign(f32::from(out));
            drag(&mut window, by(from, x, 0.0), MouseButton::Left, modifiers);
        }
        assert_eq!(manual(&window), before, "{modifiers:?}");
        up(&mut window, from, MouseButton::Left);
        assert_eq!(manual(&window), before);
    }
}

#[test]
fn a_second_button_over_the_slider_or_toolbar_cancels_the_drag() {
    for over_toolbar in [false, true] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, DragKeymap::new());
        let before = manual(&window);
        let from = view_centre(&mut window);
        down(&mut window, from, MouseButton::Left, ctrl());
        drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
        assert_ne!(manual(&window), before);
        let chrome = window.update(|view, window, _| {
            if over_toolbar {
                point(px(60.0), px(view.appearance.metrics().toolbar * 0.5))
            } else {
                let height = view.slider_drawn_height(window);
                point(px(300.0), window.viewport_size().height - px(height * 0.5))
            }
        });
        down(&mut window, chrome, MouseButton::Right, ctrl());
        assert_eq!(
            window.read(|view, _| view.active_drag_action()),
            None,
            "over the toolbar: {over_toolbar}"
        );
        assert_eq!(manual(&window), before, "the zoom is put back");
        up(&mut window, chrome, MouseButton::Right);
        up(&mut window, chrome, MouseButton::Left);
        assert_spent(&mut app, &mut window);
        assert_eq!(manual(&window), before);
    }
}

fn run(window: &mut TestAppWindow<ReaderView>, command: CommandId) {
    let invocation = command.spec().invocation(None).unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(invocation, window, cx)));
}

#[test]
fn a_view_command_in_the_middle_of_a_drag_ends_it_and_escape_cannot_undo_the_command() {
    for command in [CommandId::ResetView, CommandId::ToggleStripMode] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, DragKeymap::new());
        let from = view_centre(&mut window);
        down(&mut window, from, MouseButton::Left, ctrl());
        drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
        up(&mut window, by(from, 100.0, 0.0), MouseButton::Left);
        let zoomed = manual(&window);
        down(&mut window, from, MouseButton::Left, ctrl());
        drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
        let during = manual(&window);
        assert!(during.scale() > zoomed.scale());
        run(&mut window, command);
        assert_eq!(
            window.read(|view, _| view.active_drag_action()),
            None,
            "{command:?}"
        );
        let after = manual(&window);
        window.simulate_keystroke("escape");
        assert_eq!(manual(&window), after, "{command:?}: Escape restored");
        if command == CommandId::ResetView {
            assert_eq!(after, lt_core::view_transform::ViewTransform::default());
        } else {
            assert_eq!(after, during, "the drag's zoom stays");
            assert!(window.read(|view, _| view.strip.enabled));
        }
        drag(&mut window, by(from, 300.0, 0.0), MouseButton::Left, ctrl());
        assert_eq!(manual(&window), after, "the drag does not resume");
        up(&mut window, by(from, 300.0, 0.0), MouseButton::Left);
    }
}

#[test]
fn changing_modifiers_hands_the_drag_to_the_action_they_now_start() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let scale = scale_factor(&mut window);
    let before = manual(&window);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 30.0, 0.0), MouseButton::Left, NONE);
    let panned = manual(&window);
    assert!(close(panned.offset().x, before.offset().x + 30.0 * scale));
    // Ctrl takes over from here, with the zoom measured from this point.
    drag(&mut window, by(from, 50.0, 0.0), MouseButton::Left, ctrl());
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::ScaleSlider)
    );
    assert_eq!(manual(&window), panned, "nothing moved at the hand over");
    drag(&mut window, by(from, 150.0, 0.0), MouseButton::Left, ctrl());
    assert!(close(manual(&window).scale(), before.scale() * 2.0));
    // Letting go of Ctrl is a pan again, and keeps the zoom.
    let zoomed = manual(&window);
    drag(&mut window, by(from, 150.0, 0.0), MouseButton::Left, NONE);
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::Move)
    );
    drag(&mut window, by(from, 160.0, 0.0), MouseButton::Left, NONE);
    assert_eq!(manual(&window).scale(), zoomed.scale());
    assert!(close(
        manual(&window).offset().x,
        zoomed.offset().x + 10.0 * scale
    ));
    up(&mut window, by(from, 160.0, 0.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);

    // A modifier nothing is bound to stops the drag, and Escape then has
    // nothing to put back.
    let kept = manual(&window);
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 20.0, 0.0), MouseButton::Left, NONE);
    let both = Modifiers {
        control: true,
        shift: true,
        ..NONE
    };
    drag(&mut window, by(from, 60.0, 0.0), MouseButton::Left, both);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    let stopped = manual(&window);
    assert_ne!(stopped, kept);
    window.simulate_keystroke("escape");
    assert_eq!(manual(&window), stopped);
    up(&mut window, by(from, 60.0, 0.0), MouseButton::Left);
}

/// A radial scale drag about the auto centre of `window`, which must be
/// open with that centre. Returns the pivot, in device pixels, and checks that
/// the zoom measures from it and holds it still.
fn auto_scale_holds_its_pivot(window: &mut TestAppWindow<ReaderView>) -> lt_core::geom::Point {
    let scale = scale_factor(window);
    let before = geometry(window);
    let pivot = window.read(|view, _| view.transforms.pan_zoom.auto_zoom_centre(before));
    // Out from the pivot towards the page's middle, off its row.
    let toward = |pivot: f64, middle: f64| if pivot > middle { -1.0 } else { 1.0 };
    let centre = before.view.center();
    let (sx, sy) = (toward(pivot.x, centre.x), toward(pivot.y, centre.y));
    #[allow(clippy::cast_possible_truncation)]
    let at = |radius: f64| {
        point(
            px((pivot.x / scale + sx * radius) as f32),
            px((pivot.y / scale + sy * 40.0) as f32),
        )
    };
    let start = manual(window).scale();
    down(window, at(100.0), MouseButton::Middle, ctrl());
    drag(window, at(200.0), MouseButton::Middle, ctrl());
    let expected = 200.0_f64.hypot(40.0) / 100.0_f64.hypot(40.0);
    assert!(
        close(manual(window).scale(), start * expected),
        "the radius is measured from the pivot: {} against {}",
        manual(window).scale(),
        start * expected
    );
    // The pivot is the point the zoom holds still.
    let content = geometry(window).content;
    let fraction = |point: f64, low: f64, size: f64| (point - low) / size;
    let (u, v) = (
        fraction(pivot.x, before.content.min.x, before.content.width()),
        fraction(pivot.y, before.content.min.y, before.content.height()),
    );
    let landed = (
        content.min.x + u * content.width(),
        content.min.y + v * content.height(),
    );
    assert!((landed.0 - pivot.x).abs() <= 1.5, "{landed:?} {pivot:?}");
    assert!((landed.1 - pivot.y).abs() <= 1.5, "{landed:?} {pivot:?}");
    up(window, at(200.0), MouseButton::Middle);
    pivot
}

fn auto_keys() -> DragKeymap {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::Scale, key("Ctrl+MiddleButton"));
    keys
}

#[test]
fn an_auto_scale_centre_is_one_point_for_the_radius_and_the_zoom() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, auto_keys(), |options| {
        options.transforms.scale_center = lt_core::view_transform::TransformCenter::Auto;
    });
    let middle = view_centre(&mut window);
    down(&mut window, middle, MouseButton::Left, NONE);
    drag(&mut window, by(middle, 60.0, 40.0), MouseButton::Left, NONE);
    up(&mut window, by(middle, 60.0, 40.0), MouseButton::Left);
    let centre = geometry(&window).view.center();
    let pivot = auto_scale_holds_its_pivot(&mut window);
    let off = (pivot.x - centre.x).abs() + (pivot.y - centre.y).abs();
    assert!(off > 1.0, "a panned page puts the pivot off the centre");
}

#[test]
fn an_auto_scale_centre_on_an_exact_fit_axis_keeps_the_edge_the_frame_was_placed_at() {
    use lt_core::pan_zoom::{HorizontalOrigin, VerticalOrigin};
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, auto_keys(), |options| {
        options.transforms.scale_center = lt_core::view_transform::TransformCenter::Auto;
        options.transforms.view_horizontal_origin = HorizontalOrigin::Right;
        options.transforms.view_vertical_origin = VerticalOrigin::Top;
    });
    let geometry = geometry(&window);
    let exact = |content: f64, view: f64| (content - view).abs() < 0.5;
    assert!(
        exact(geometry.content.width(), geometry.view.width())
            || exact(geometry.content.height(), geometry.view.height()),
        "a fitted page fills the view on one axis: {geometry:?}"
    );
    // Nothing has moved the page, so the frame still follows its origin and
    // that axis has no travel to read the pivot from.
    let pivot = auto_scale_holds_its_pivot(&mut window);
    let centre = geometry.view.center();
    let on_exact_axis_off_centre = (exact(geometry.content.width(), geometry.view.width())
        && (pivot.x - centre.x).abs() > 1.0)
        || (exact(geometry.content.height(), geometry.view.height())
            && (pivot.y - centre.y).abs() > 1.0);
    assert!(
        on_exact_axis_off_centre,
        "the placement edge, not the middle: {pivot:?} in {:?}",
        geometry.view
    );
}

#[test]
fn a_radial_scale_onto_its_pivot_goes_to_the_smallest_zoom_and_comes_back_out() {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::Scale, key("Ctrl+MiddleButton"));
    let mut app = TestApp::new();
    let mut window = open(&mut app, keys);
    let start = manual(&window).scale();
    let middle = view_centre(&mut window);
    down(
        &mut window,
        by(middle, 100.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    drag(
        &mut window,
        by(middle, 50.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(close(manual(&window).scale(), start * 0.5));
    drag(&mut window, middle, MouseButton::Middle, ctrl());
    assert!(
        close(manual(&window).scale(), ZOOM_LIMITS.0),
        "on the pivot is the least zoom, not the starting size: {}",
        manual(&window).scale()
    );
    drag(
        &mut window,
        by(middle, 50.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(close(manual(&window).scale(), start * 0.5));
    up(&mut window, by(middle, 50.0, 0.0), MouseButton::Middle);
}

#[test]
fn a_quarter_turn_key_in_the_middle_of_a_drag_ends_it_and_keeps_the_turn() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
    let zoomed = manual(&window).scale();
    assert!(zoomed > 1.0);
    window.simulate_keystroke("shift-]");
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    let turned = manual(&window);
    assert_eq!(turned.angle(), 90.0);
    window.simulate_keystroke("escape");
    assert_eq!(manual(&window), turned, "Escape keeps the quarter turn");
    drag(&mut window, by(from, 200.0, 0.0), MouseButton::Left, ctrl());
    assert_eq!(manual(&window), turned, "and the drag does not resume");
    // The turn refits the page, so the zoom is the refit's, and Escape kept it.
    assert_ne!(turned.scale(), 1.0);
    up(&mut window, by(from, 200.0, 0.0), MouseButton::Left);
}

#[test]
fn escape_with_the_starting_modifiers_held_cancels_and_its_repeats_stay_spent() {
    use gpui_kit::{KeyDownEvent, KeyUpEvent};
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let before = manual(&window);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
    assert_ne!(manual(&window), before);
    window.simulate_keystroke("ctrl-escape");
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert_eq!(manual(&window), before, "Ctrl+Escape cancels the drag");
    assert!(window.read(|view, _| view.escape_spent));
    let repeat = || KeyDownEvent {
        keystroke: gpui_kit::Keystroke::parse("ctrl-escape").unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    window.simulate_event(repeat());
    window.simulate_event(repeat());
    assert!(
        window.read(|view, _| view.escape_spent),
        "repeats are consumed"
    );
    // Ctrl comes up with Escape still held: its repeats are plain Escapes.
    let plain = || KeyDownEvent {
        keystroke: gpui_kit::Keystroke::parse("escape").unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    window.simulate_event(plain());
    assert!(window.read(|view, _| view.escape_spent), "still consumed");
    assert_eq!(manual(&window), before);
    window.simulate_event(KeyUpEvent {
        keystroke: gpui_kit::Keystroke::parse("escape").unwrap(),
    });
    assert!(!window.read(|view, _| view.escape_spent));
    up(&mut window, from, MouseButton::Left);
    assert_spent(&mut app, &mut window);
}

#[test]
fn rebinding_the_drag_keys_clears_a_stationary_marquee_at_once() {
    use std::{cell::Cell, rc::Rc};
    let mut app = TestApp::new();
    let mut window = open(&mut app, marquee_keys());
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, shift());
    drag(
        &mut window,
        by(from, 90.0, 60.0),
        MouseButton::Left,
        shift(),
    );
    assert!(marquee(&window).is_some());
    let notifications = Rc::new(Cell::new(0));
    let _observation = window.update(|_, _, cx| {
        let notifications = Rc::clone(&notifications);
        cx.observe_self(move |_, _| notifications.set(notifications.get() + 1))
    });
    window.update(|view, window, cx| view.set_drag_keymap(DragKeymap::new(), window, cx));
    assert_eq!(marquee(&window), None, "without any further pointer move");
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert!(notifications.get() > 0, "and the window is told to redraw");
    up(&mut window, by(from, 90.0, 60.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
}

/// A pan that Ctrl+Shift has paused, with the page where it was left.
fn paused_pan(
    app: &mut TestApp,
) -> (
    TestAppWindow<ReaderView>,
    At,
    lt_core::view_transform::ViewTransform,
) {
    let mut window = open(app, DragKeymap::new());
    let from = view_centre(&mut window);
    let both = Modifiers {
        control: true,
        shift: true,
        ..NONE
    };
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 30.0, 0.0), MouseButton::Left, NONE);
    drag(&mut window, by(from, 50.0, 0.0), MouseButton::Left, both);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    let left = manual(&window);
    (window, from, left)
}

#[test]
fn a_paused_pan_does_not_resume_after_a_quarter_turn_or_an_overlay_without_a_pointer_move() {
    // A quarter turn.
    let mut app = TestApp::new();
    let (mut window, from, _) = paused_pan(&mut app);
    window.simulate_keystroke("shift-]");
    let turned = manual(&window);
    drag(&mut window, by(from, 80.0, 0.0), MouseButton::Left, NONE);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert_eq!(manual(&window), turned, "the pan did not take up again");
    up(&mut window, by(from, 80.0, 0.0), MouseButton::Left);

    // A palette that opens and closes while the pointer stays where it is.
    let mut app = TestApp::new();
    let (mut window, from, left) = paused_pan(&mut app);
    window.simulate_keystroke("ctrl-shift-p");
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.palette_open()));
    window.simulate_keystroke("escape");
    settle(&mut app, &mut window);
    assert!(!window.read(|view, _| view.palette_open()));
    drag(&mut window, by(from, 80.0, 0.0), MouseButton::Left, NONE);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert_eq!(manual(&window), left);
    up(&mut window, by(from, 80.0, 0.0), MouseButton::Left);
}

#[test]
fn a_released_paused_pan_leaves_the_next_press_free_to_pan() {
    let mut app = TestApp::new();
    let (mut window, from, left) = paused_pan(&mut app);
    up(&mut window, by(from, 50.0, 0.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
    let scale = scale_factor(&mut window);
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 40.0, 0.0), MouseButton::Left, NONE);
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::Move)
    );
    assert!(close(
        manual(&window).offset().x,
        left.offset().x + 40.0 * scale
    ));
    up(&mut window, by(from, 40.0, 0.0), MouseButton::Left);
}

#[test]
fn a_second_button_over_chrome_or_escape_ends_a_paused_pan() {
    let both = Modifiers {
        control: true,
        shift: true,
        ..NONE
    };
    for over_toolbar in [false, true] {
        let mut app = TestApp::new();
        let (mut window, from, left) = paused_pan(&mut app);
        let chrome = window.update(|view, window, _| {
            if over_toolbar {
                point(px(60.0), px(view.appearance.metrics().toolbar * 0.5))
            } else {
                let height = view.slider_drawn_height(window);
                assert!(height > 0.0, "the slider covers the bottom of the viewport");
                point(px(300.0), window.viewport_size().height - px(height * 0.5))
            }
        });
        down(&mut window, chrome, MouseButton::Right, both);
        up(&mut window, chrome, MouseButton::Right);
        drag(&mut window, by(from, 90.0, 0.0), MouseButton::Left, NONE);
        assert_eq!(
            window.read(|view, _| view.active_drag_action()),
            None,
            "over the toolbar: {over_toolbar}"
        );
        assert_eq!(manual(&window), left, "the paused pan stayed ended");
        up(&mut window, by(from, 90.0, 0.0), MouseButton::Left);
        assert_spent(&mut app, &mut window);
        let scale = scale_factor(&mut window);
        down(&mut window, from, MouseButton::Left, NONE);
        drag(&mut window, by(from, 40.0, 0.0), MouseButton::Left, NONE);
        assert_eq!(
            window.read(|view, _| view.active_drag_action()),
            Some(DragActionId::Move)
        );
        assert!(close(
            manual(&window).offset().x,
            left.offset().x + 40.0 * scale
        ));
        up(&mut window, by(from, 40.0, 0.0), MouseButton::Left);
    }

    let mut app = TestApp::new();
    let (mut window, from, left) = paused_pan(&mut app);
    window.simulate_keystroke("ctrl-shift-escape");
    assert!(window.read(|view, _| view.escape_spent));
    drag(&mut window, by(from, 90.0, 0.0), MouseButton::Left, NONE);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert_eq!(manual(&window), left, "Escape ended the paused pan");
    up(&mut window, by(from, 90.0, 0.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
}

#[test]
fn zooming_a_panned_page_down_to_exact_fit_keeps_the_auto_anchor_it_measured() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, DragKeymap::new(), |options| {
        options.transforms.scale_center = lt_core::view_transform::TransformCenter::Auto;
    });
    let from = view_centre(&mut window);
    // Zoom in to twice the fit, and pan, so the auto anchor is read off a
    // page with room to travel on both axes.
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(&mut window, by(from, 100.0, 0.0), MouseButton::Left, ctrl());
    up(&mut window, by(from, 100.0, 0.0), MouseButton::Left);
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 60.0, 40.0), MouseButton::Left, NONE);
    up(&mut window, by(from, 60.0, 40.0), MouseButton::Left);
    let start = geometry(&window);
    let measured = window.read(|view, _| view.transforms.pan_zoom.auto_zoom_centre(start));
    // And back down to the fit, which is exactly the view's size on one axis.
    down(&mut window, from, MouseButton::Left, ctrl());
    drag(
        &mut window,
        by(from, -100.0, 0.0),
        MouseButton::Left,
        ctrl(),
    );
    up(&mut window, by(from, -100.0, 0.0), MouseButton::Left);
    let fitted = geometry(&window);
    let exact = |content: f64, view: f64| (content - view).abs() < 0.005;
    let (wide, tall) = (
        exact(fitted.content.width(), fitted.view.width()),
        exact(fitted.content.height(), fitted.view.height()),
    );
    assert!(
        wide || tall,
        "the fit fills the view on one axis: {fitted:?}"
    );
    let anchor = window.read(|view, _| view.transforms.pan_zoom.auto_zoom_centre(fitted));
    // That axis can no longer say where the anchor is, so the zoom's own
    // record decides, and it recorded the one it measured.
    if wide {
        assert!(
            close(anchor.x, measured.x),
            "{anchor:?} against {measured:?}"
        );
    }
    if tall {
        assert!(
            close(anchor.y, measured.y),
            "{anchor:?} against {measured:?}"
        );
    }
}

fn base_keys() -> DragKeymap {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::BaseScale, key("Ctrl+MiddleButton"));
    keys.bind(DragActionId::BaseScaleSlider, key("Alt+MiddleButton"));
    keys.bind(DragActionId::MoveScale, key("Shift+MiddleButton"));
    keys
}

fn base_scale(window: &TestAppWindow<ReaderView>) -> f64 {
    window.read(|view, _| view.book_setting().base_scale)
}

fn content(window: &TestAppWindow<ReaderView>) -> Rect {
    geometry(window).content
}

fn same_rect(left: Rect, right: Rect) -> bool {
    close(left.min.x, right.min.x)
        && close(left.min.y, right.min.y)
        && close(left.max.x, right.max.x)
        && close(left.max.y, right.max.y)
}

#[test]
fn base_scale_slider_doubles_per_hundred_pixels_and_escape_restores_the_book() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let before = (manual(&window), content(&window));
    assert_eq!(base_scale(&window), 1.0);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::BaseScaleSlider)
    );
    assert_eq!(base_scale(&window), 2.0);
    assert_eq!(manual(&window).scale(), before.0.scale(), "not the zoom");
    // The frame grows about the view's centre at once, and the next render
    // lays the page out where the drag already put it.
    let doubled = content(&window);
    assert!(close(doubled.width(), before.1.width() * 2.0));
    assert!(close(doubled.height(), before.1.height() * 2.0));
    window.draw();
    assert!(same_rect(content(&window), doubled), "render agrees");
    drag(
        &mut window,
        by(from, -100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert!(close(base_scale(&window), 0.5));
    up(&mut window, by(from, -100.0, 0.0), MouseButton::Middle);
    assert_spent(&mut app, &mut window);
    assert!(close(base_scale(&window), 0.5), "release keeps it");
    let kept = (manual(&window), content(&window));

    down(&mut window, from, MouseButton::Middle, alt());
    drag(&mut window, by(from, 80.0, 0.0), MouseButton::Middle, alt());
    assert!(base_scale(&window) > 0.5);
    window.simulate_keystroke("escape");
    assert_eq!(base_scale(&window), 0.5, "Escape puts back the base scale");
    assert_eq!(manual(&window), kept.0);
    window.draw();
    assert!(same_rect(content(&window), kept.1));
    drag(
        &mut window,
        by(from, 300.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(base_scale(&window), 0.5, "the drag does not resume");
    up(&mut window, by(from, 300.0, 0.0), MouseButton::Middle);
    assert_spent(&mut app, &mut window);
}

#[test]
fn base_scale_follows_the_pointers_distance_from_the_centre() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let from = view_centre(&mut window);
    let start = by(from, 100.0, 0.0);
    down(&mut window, start, MouseButton::Middle, ctrl());
    drag(
        &mut window,
        by(from, 200.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::BaseScale)
    );
    assert!(close(base_scale(&window), 2.0));
    drag(
        &mut window,
        by(from, 0.0, 50.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(
        close(base_scale(&window), 0.5),
        "twice as near, from any side"
    );
    up(&mut window, by(from, 0.0, 50.0), MouseButton::Middle);
    assert_spent(&mut app, &mut window);
    assert!(close(base_scale(&window), 0.5));

    // Pressed too near the centre to measure from, the sweep starts again
    // from where the pointer goes.
    let near = by(from, 10.0, 0.0);
    down(&mut window, near, MouseButton::Middle, ctrl());
    drag(
        &mut window,
        by(from, 20.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(close(base_scale(&window), 0.5), "nothing to measure yet");
    drag(
        &mut window,
        by(from, 40.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(close(base_scale(&window), 0.5), "that is the new start");
    drag(
        &mut window,
        by(from, 160.0, 0.0),
        MouseButton::Middle,
        ctrl(),
    );
    assert!(close(base_scale(&window), 0.5 * 4.0));
    up(&mut window, by(from, 160.0, 0.0), MouseButton::Middle);
}

#[test]
fn base_scale_slider_follows_sensitivity_and_stays_a_positive_number() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    window.update(|view, _, _| {
        view.set_drag_sensitivity(DragSensitivity {
            base_scale_slider: 0.5,
            ..DragSensitivity::default()
        });
    });
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 200.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert!(close(base_scale(&window), 2.0), "half the rate");
    up(&mut window, from, MouseButton::Middle);

    window.update(|view, _, _| {
        view.set_drag_sensitivity(DragSensitivity {
            base_scale_slider: 50.0,
            ..DragSensitivity::default()
        });
    });
    down(&mut window, from, MouseButton::Middle, alt());
    drag(&mut window, by(from, 50.0, 0.0), MouseButton::Middle, alt());
    assert!(close(base_scale(&window), 4.0), "capped at 2.0");
    drag(
        &mut window,
        by(from, 5000.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(base_scale(&window), ZOOM_LIMITS.1 * 1.0);
    drag(
        &mut window,
        by(from, -5000.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    let smallest = base_scale(&window);
    assert!(smallest > 0.0 && smallest.is_finite(), "{smallest}");
    assert!(close(smallest, 0.00098));
    window.draw();
    assert!(content(&window).width() > 0.0);
    up(&mut window, from, MouseButton::Middle);
}

#[test]
fn base_scale_does_not_depend_on_how_finely_the_pointer_moves() {
    let mut results = Vec::new();
    for fine in [false, true] {
        let mut app = TestApp::new();
        let mut window = open(&mut app, base_keys());
        let from = view_centre(&mut window);
        down(&mut window, from, MouseButton::Middle, alt());
        if fine {
            for x in 1..=137 {
                drag(
                    &mut window,
                    by(from, x as f32, 0.0),
                    MouseButton::Middle,
                    alt(),
                );
            }
        } else {
            drag(
                &mut window,
                by(from, 137.0, 0.0),
                MouseButton::Middle,
                alt(),
            );
        }
        up(&mut window, by(from, 137.0, 0.0), MouseButton::Middle);
        results.push((base_scale(&window), manual(&window), content(&window)));
    }
    assert_eq!(results[0], results[1]);
}

#[test]
fn going_back_to_the_start_puts_the_base_scale_back_exactly() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let from = view_centre(&mut window);
    let before = (manual(&window), content(&window));
    down(&mut window, from, MouseButton::Middle, alt());
    for step in (1..=90_u16).chain((0..90).rev()) {
        drag(
            &mut window,
            by(from, f32::from(step), 0.0),
            MouseButton::Middle,
            alt(),
        );
    }
    assert_eq!(base_scale(&window), 1.0);
    assert_eq!(manual(&window), before.0);
    assert!(same_rect(content(&window), before.1));
    up(&mut window, from, MouseButton::Middle);
}

#[test]
fn a_base_scale_drag_zooms_about_the_scale_centre_of_the_cursor() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, base_keys(), |options| {
        options.transforms.scale_center = lt_core::view_transform::TransformCenter::Cursor;
    });
    let scale = scale_factor(&mut window);
    let from = view_centre(&mut window);
    let pivot = by(from, 120.0, 40.0);
    let before = content(&window);
    down(&mut window, pivot, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(pivot, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert!(close(base_scale(&window), 2.0));
    let after = content(&window);
    let (px_, py_) = (
        f64::from(f32::from(pivot.x)) * scale,
        f64::from(f32::from(pivot.y)) * scale,
    );
    // The point under the cursor stays under it, to the device pixel the
    // transform keeps its offset on.
    let expect = |from: f64, pivot: f64| pivot + (from - pivot) * 2.0;
    assert!((after.min.x - expect(before.min.x, px_)).abs() <= 1.0);
    assert!((after.min.y - expect(before.min.y, py_)).abs() <= 1.0);
    window.draw();
    assert!(same_rect(content(&window), after), "render agrees");
    up(&mut window, by(pivot, 100.0, 0.0), MouseButton::Middle);
}

#[test]
fn a_disabled_base_scale_still_changes_the_setting_but_not_the_page() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, base_keys(), |options| {
        options.stretch.base_scale_enabled = false;
    });
    let before = (manual(&window), content(&window));
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(base_scale(&window), 2.0, "NeeView sets it either way");
    assert_eq!(manual(&window), before.0);
    window.draw();
    assert!(same_rect(content(&window), before.1), "nothing to show yet");
    window.simulate_keystroke("escape");
    assert_eq!(base_scale(&window), 1.0);
    up(&mut window, from, MouseButton::Middle);
    assert_spent(&mut app, &mut window);
}

#[test]
fn a_command_in_the_middle_of_a_base_scale_drag_keeps_its_work() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(base_scale(&window), 2.0);
    run(&mut window, CommandId::ToggleStripMode);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert_eq!(base_scale(&window), 2.0, "the command keeps it");
    window.simulate_keystroke("escape");
    assert_eq!(base_scale(&window), 2.0, "Escape cannot undo the command");
    drag(
        &mut window,
        by(from, 300.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(base_scale(&window), 2.0, "the drag does not resume");
    up(&mut window, by(from, 300.0, 0.0), MouseButton::Middle);
}

#[test]
fn a_second_button_ends_a_base_scale_drag_and_puts_the_base_scale_back() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let from = view_centre(&mut window);
    let before = (manual(&window), content(&window));
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(base_scale(&window), 2.0);
    down(&mut window, by(from, 100.0, 0.0), MouseButton::Left, alt());
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert_eq!(base_scale(&window), 1.0);
    assert_eq!(manual(&window), before.0);
    window.draw();
    assert!(same_rect(content(&window), before.1));
    up(&mut window, from, MouseButton::Left);
    up(&mut window, from, MouseButton::Middle);
    assert_spent(&mut app, &mut window);
}

#[test]
fn a_base_scale_drag_zooms_the_page_within_the_movement_constraint() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, base_keys(), |options| {
        options.transforms.movement = MovementConstraint::Snap;
    });
    let from = view_centre(&mut window);
    let view = geometry(&window).view;
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    let grown = content(&window);
    // A page that fills more than the view cannot leave a gap at its edge.
    assert!(grown.min.x <= view.min.x + 1.0 || grown.width() <= view.width() + 1.0);
    drag(
        &mut window,
        by(from, -100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    window.draw();
    up(&mut window, from, MouseButton::Middle);
}

/// Zooms the page in with `ScaleSlider`, so it is larger than the view.
fn zoom_in(window: &mut TestAppWindow<ReaderView>, from: At) {
    down(window, from, MouseButton::Left, ctrl());
    drag(window, by(from, 300.0, 0.0), MouseButton::Left, ctrl());
    up(window, by(from, 300.0, 0.0), MouseButton::Left);
}

#[test]
fn move_scale_pans_faster_the_larger_the_page_is_against_the_view() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let scale = scale_factor(&mut window);
    let from = view_centre(&mut window);
    // A page smaller than the view pans one for one.
    let before = manual(&window).offset();
    down(&mut window, from, MouseButton::Middle, shift());
    drag(
        &mut window,
        by(from, 20.0, -10.0),
        MouseButton::Middle,
        shift(),
    );
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::MoveScale)
    );
    let panned = manual(&window).offset();
    let small = geometry(&window);
    let fit = (small.content.width() / small.view.width())
        .max(small.content.height() / small.view.height());
    let rate = fit.max(1.0);
    assert!(close(panned.x, before.x + 20.0 * scale * rate));
    assert!(close(panned.y, before.y - 10.0 * scale * rate));
    up(&mut window, by(from, 20.0, -10.0), MouseButton::Middle);
    assert_spent(&mut app, &mut window);

    zoom_in(&mut window, from);
    let big = geometry(&window);
    let ratio =
        (big.content.width() / big.view.width()).max(big.content.height() / big.view.height());
    assert!(ratio > 2.0, "the page is larger than the view: {ratio}");
    let before = manual(&window).offset();
    down(&mut window, from, MouseButton::Middle, shift());
    drag(
        &mut window,
        by(from, 12.0, 0.0),
        MouseButton::Middle,
        shift(),
    );
    let moved = manual(&window).offset().x - before.x;
    assert!(close(moved, 12.0 * scale * ratio), "{moved} for {ratio}");
    // The next move is at the ratio of the page when the drag began.
    drag(
        &mut window,
        by(from, 15.0, 0.0),
        MouseButton::Middle,
        shift(),
    );
    let moved = manual(&window).offset().x - before.x;
    assert!(close(moved, 15.0 * scale * ratio), "{moved} for {ratio}");

    // Escape ends the pan where it is, as for `Move`.
    window.simulate_keystroke("escape");
    drag(
        &mut window,
        by(from, 25.0, 0.0),
        MouseButton::Middle,
        shift(),
    );
    assert!(close(
        manual(&window).offset().x - before.x,
        15.0 * scale * ratio
    ));
    up(&mut window, by(from, 25.0, 0.0), MouseButton::Middle);
}

#[test]
fn move_scale_follows_sensitivity_and_never_goes_below_the_pointer() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let scale = scale_factor(&mut window);
    let from = view_centre(&mut window);
    zoom_in(&mut window, from);
    let big = geometry(&window);
    let ratio =
        (big.content.width() / big.view.width()).max(big.content.height() / big.view.height());
    for (sensitivity, rate) in [
        (0.5, ratio * 0.5),
        (2.0, ratio * 2.0),
        (0.0, 1.0),
        (50.0, ratio * 2.0),
    ] {
        window.update(|view, _, _| {
            view.set_drag_sensitivity(DragSensitivity {
                move_scale: sensitivity,
                ..DragSensitivity::default()
            });
        });
        let before = manual(&window).offset().x;
        down(&mut window, from, MouseButton::Middle, shift());
        drag(
            &mut window,
            by(from, 10.0, 0.0),
            MouseButton::Middle,
            shift(),
        );
        let moved = manual(&window).offset().x - before;
        assert!(
            close(moved, 10.0 * scale * rate.max(1.0)),
            "{sensitivity}: {moved} against {rate}"
        );
        up(&mut window, by(from, 10.0, 0.0), MouseButton::Middle);
    }
}

/// Counts the native window moves it is asked for.
struct Recorder(Rc<Cell<usize>>);

impl WindowMover for Recorder {
    fn start(&mut self, _: &Window) -> bool {
        self.0.set(self.0.get() + 1);
        true
    }
}

/// A platform that refuses to move the window.
struct Refuser(Rc<Cell<usize>>);

impl WindowMover for Refuser {
    fn start(&mut self, _: &Window) -> bool {
        self.0.set(self.0.get() + 1);
        false
    }
}

fn recorded(window: &mut TestAppWindow<ReaderView>) -> Rc<Cell<usize>> {
    let count = Rc::new(Cell::new(0));
    let mover = Rc::clone(&count);
    window.update(move |view, _, _| view.set_window_mover(Box::new(Recorder(mover))));
    count
}

fn held(window: &mut TestAppWindow<ReaderView>, at: At, button: MouseButton) {
    window.simulate_event(MouseMoveEvent {
        position: at,
        pressed_button: Some(button),
        modifiers: NONE,
    });
    window.draw();
}

#[test]
fn right_then_left_before_a_stroke_moves_the_window_and_touches_nothing_else() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let moves = recorded(&mut window);
    let before = (manual(&window), content(&window), base_scale(&window));
    let from = centre();
    down(&mut window, from, MouseButton::Right, NONE);
    // Past the click distance and short of a stroke.
    let near = by(from, 6.0, 0.0);
    held(&mut window, near, MouseButton::Right);
    down(&mut window, near, MouseButton::Left, NONE);
    // The right button had already moved on, so the window move starts with
    // the left press, with no second distance to cross.
    assert_eq!(moves.get(), 1, "the platform is handed the window once");
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        None,
        "no session is left running"
    );
    held(&mut window, by(near, 2.0, 0.0), MouseButton::Left);
    held(&mut window, by(near, 60.0, 40.0), MouseButton::Left);
    assert_eq!(moves.get(), 1);
    // The platform swallows both releases and the pointer never reports a
    // move with nothing held. The next click is still a plain click, not
    // `RightButton+LeftClick`.
    assert!(window.read(|view, _| view.input.held().is_empty()));
    assert_eq!(
        (manual(&window), content(&window), base_scale(&window)),
        before
    );
    down(&mut window, from, MouseButton::Left, NONE);
    up(&mut window, from, MouseButton::Left);
    settle(&mut app, &mut window);
    assert_ne!(shown(&window), [START], "the click turned the page");
    assert_eq!(moves.get(), 1);
}

#[test]
fn a_right_then_left_press_in_place_waits_for_the_distance() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let moves = recorded(&mut window);
    let from = centre();
    down(&mut window, from, MouseButton::Right, NONE);
    down(&mut window, from, MouseButton::Left, NONE);
    assert_eq!(moves.get(), 0, "still a click chord");
    held(&mut window, by(from, 2.0, 0.0), MouseButton::Left);
    assert_eq!(moves.get(), 0, "within the distance");
    held(&mut window, by(from, 30.0, 0.0), MouseButton::Left);
    assert_eq!(moves.get(), 1);
}

#[test]
fn a_platform_that_refuses_the_move_leaves_the_buttons_held() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let asked = Rc::new(Cell::new(0));
    let refuser = Rc::clone(&asked);
    window.update(move |view, _, _| view.set_window_mover(Box::new(Refuser(refuser))));
    let from = centre();
    down(&mut window, from, MouseButton::Right, NONE);
    down(&mut window, from, MouseButton::Left, NONE);
    held(&mut window, by(from, 30.0, 0.0), MouseButton::Left);
    assert_eq!(asked.get(), 1);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    // Both buttons are still down as far as the reader knows, and the click
    // is spent: releasing them turns no page and fires no chord.
    assert!(window.read(|view, _| view.input.held().iter().count() == 2));
    held(&mut window, by(from, 60.0, 0.0), MouseButton::Left);
    assert_eq!(asked.get(), 1, "one ask per press");
    up(&mut window, by(from, 60.0, 0.0), MouseButton::Left);
    up(&mut window, by(from, 60.0, 0.0), MouseButton::Right);
    assert_spent(&mut app, &mut window);
    assert!(window.read(|view, _| view.input.held().is_empty()));
}

#[test]
fn left_then_right_is_the_same_window_move() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let moves = recorded(&mut window);
    let from = centre();
    down(&mut window, from, MouseButton::Left, NONE);
    down(&mut window, from, MouseButton::Right, NONE);
    held(&mut window, by(from, 30.0, 0.0), MouseButton::Right);
    assert_eq!(moves.get(), 1);
    up(&mut window, by(from, 30.0, 0.0), MouseButton::Right);
    up(&mut window, by(from, 30.0, 0.0), MouseButton::Left);
    assert_spent(&mut app, &mut window);
}

#[test]
fn a_left_press_after_a_stroke_is_drawn_does_not_move_the_window() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let moves = recorded(&mut window);
    let from = centre();
    down(&mut window, from, MouseButton::Right, NONE);
    held(&mut window, by(from, 80.0, 0.0), MouseButton::Right);
    down(&mut window, by(from, 80.0, 0.0), MouseButton::Left, NONE);
    held(&mut window, by(from, 140.0, 30.0), MouseButton::Left);
    assert_eq!(moves.get(), 0);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    up(&mut window, by(from, 140.0, 30.0), MouseButton::Left);
    up(&mut window, by(from, 140.0, 30.0), MouseButton::Right);
    assert_eq!(moves.get(), 0);
    assert!(window.read(|view, _| view.input.held().is_empty()));
}

#[test]
fn the_window_does_not_move_while_fullscreen_or_maximized_or_from_the_toolbar() {
    use super::window_commands::Chrome;

    struct Maximized;
    impl Chrome for Maximized {
        fn maximized(&self, _: &Window) -> bool {
            true
        }
        fn toggle_maximized(&mut self, _: &mut Window) {}
    }

    let mut app = TestApp::new();
    let mut window = open(&mut app, DragKeymap::new());
    let moves = recorded(&mut window);
    let both_buttons = |window: &mut TestAppWindow<ReaderView>, from: At| {
        down(window, from, MouseButton::Left, NONE);
        down(window, from, MouseButton::Right, NONE);
        held(window, by(from, 30.0, 0.0), MouseButton::Right);
        up(window, by(from, 30.0, 0.0), MouseButton::Right);
        up(window, by(from, 30.0, 0.0), MouseButton::Left);
    };
    window.update(|view, _, _| view.chrome = Box::new(Maximized));
    both_buttons(&mut window, centre());
    assert_eq!(moves.get(), 0, "maximized");
    assert_spent(&mut app, &mut window);
    window.update(|view, window, _| {
        view.chrome = Box::new(super::window_commands::NativeChrome);
        window.toggle_fullscreen();
    });
    both_buttons(&mut window, centre());
    assert_eq!(moves.get(), 0, "fullscreen");
    window.update(|_, window, _| window.toggle_fullscreen());
    assert_eq!(moves.get(), 0);
    // The toolbar is no page: the chord pressed there moves nothing.
    let bar = window.read(|view, _| point(px(300.0), px(view.appearance.metrics().toolbar * 0.5)));
    both_buttons(&mut window, bar);
    assert_eq!(moves.get(), 0, "from the toolbar");
    assert_spent(&mut app, &mut window);
    both_buttons(&mut window, centre());
    assert_eq!(moves.get(), 1, "a normal window");
}

#[test]
fn the_dragged_base_scale_survives_the_next_published_frame() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, base_keys());
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    up(&mut window, by(from, 100.0, 0.0), MouseButton::Middle);
    assert_eq!(base_scale(&window), 2.0);
    let wide = content(&window).width();
    run(&mut window, CommandId::NextPage);
    settle(&mut app, &mut window);
    assert_ne!(shown(&window), [START], "the page turned");
    assert_eq!(base_scale(&window), 2.0, "the loader's old value is not it");
    assert!(
        content(&window).width() > wide * 0.99,
        "the new page is laid out at the base scale"
    );
}

/// A book that journals the base scale each settled frame reports, and
/// recalls the one it is given when it opens.
struct JournalBook {
    pages: super::tests::ScheduledTestBook,
    initial: Option<lt_core::book_setting::BookSetting>,
    journal: std::sync::Arc<std::sync::Mutex<Vec<(usize, f64)>>>,
}

impl super::decode::ScheduledBook for JournalBook {
    fn initial_settings(&mut self) -> Option<lt_core::book_setting::BookSetting> {
        self.initial.take()
    }

    fn shown(&mut self, shown: super::decode::Shown<'_>) {
        self.journal
            .lock()
            .unwrap()
            .push((shown.index, shown.setting.base_scale));
    }

    fn finish_listing(
        &mut self,
        count: usize,
    ) -> Result<Option<(std::num::NonZeroUsize, usize)>, String> {
        self.pages.finish_listing(count)
    }

    fn job(
        &self,
        index: usize,
        quality: super::decode::Quality,
        detail: Option<super::decode::DetailHint>,
        urgency: super::decode::DecodeUrgency,
        limits: lt_sched::still::Limits,
    ) -> Result<super::decode::DecodeJob, String> {
        self.pages.job(index, quality, detail, urgency, limits)
    }
}

type Journal = std::sync::Arc<std::sync::Mutex<Vec<(usize, f64)>>>;

/// A scheduled reader of a three-page book that recalls `recalled`.
fn open_journalled(
    app: &mut TestApp,
    recalled: Option<f64>,
) -> (TestAppWindow<ReaderView>, Journal) {
    let journal = Journal::default();
    let book = JournalBook {
        pages: super::tests::ScheduledTestBook::default(),
        initial: recalled.map(|base_scale| lt_core::book_setting::BookSetting {
            base_scale,
            ..lt_core::book_setting::BookSetting::default()
        }),
        journal: Journal::clone(&journal),
    };
    app.update(|cx| cx.set_reduce_motion(true));
    let options = options(base_keys());
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_scheduled_loader(
            "Journal".into(),
            options,
            lt_sched::still::Limits::default(),
            move || Ok((3.try_into().unwrap(), book)),
            window,
            cx,
        )
    });
    settle(app, &mut window);
    (window, journal)
}

fn journalled(journal: &Journal) -> Vec<(usize, f64)> {
    journal.lock().unwrap().clone()
}

#[test]
fn a_committed_base_scale_is_told_to_the_host_and_the_loader() {
    let mut app = TestApp::new();
    let (mut window, journal) = open_journalled(&mut app, None);
    // The host hears in the update that ends the drag, not in the loader's turn.
    let told = Rc::new(std::cell::RefCell::new(Vec::new()));
    let hearer = Rc::clone(&told);
    window.update(move |_, _, cx| {
        cx.subscribe_self(move |_, super::BaseScaleChanged(base), _| {
            hearer.borrow_mut().push(*base);
        })
        .detach();
    });
    assert_eq!(journalled(&journal).last(), Some(&(0, 1.0)));
    let from = view_centre(&mut window);

    // A drag that Escape puts back is never told to anyone.
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    assert_eq!(base_scale(&window), 2.0);
    window.simulate_keystroke("escape");
    up(&mut window, by(from, 100.0, 0.0), MouseButton::Middle);
    settle(&mut app, &mut window);
    assert_eq!(base_scale(&window), 1.0);
    assert_eq!(*told.borrow(), [] as [f64; 0]);
    assert!(journalled(&journal).iter().all(|&(_, base)| base == 1.0));

    // One that finishes is, at once, and the loader's book hears of it for
    // the page it is on.
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, 100.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    up(&mut window, by(from, 100.0, 0.0), MouseButton::Middle);
    assert_eq!(*told.borrow(), [2.0]);
    settle(&mut app, &mut window);
    assert_eq!(journalled(&journal).last(), Some(&(0, 2.0)));

    // It stays with the book across a turn.
    window.simulate_keystroke("pagedown");
    settle(&mut app, &mut window);
    let last = *journalled(&journal).last().unwrap();
    assert_ne!(last.0, 0, "the page turned");
    assert_eq!(last.1, 2.0);
    assert_eq!(base_scale(&window), 2.0);

    // A command that ends a drag keeps the drag's work, and tells it. The
    // value is none the book has had, so nothing else can be mistaken for it.
    down(&mut window, from, MouseButton::Middle, alt());
    drag(
        &mut window,
        by(from, -50.0, 0.0),
        MouseButton::Middle,
        alt(),
    );
    let dragged = base_scale(&window);
    assert!(dragged != 1.0 && dragged != 2.0, "{dragged}");
    run(&mut window, CommandId::ToggleStripMode);
    assert_eq!(*told.borrow(), [2.0, dragged]);
    settle(&mut app, &mut window);
    assert!(
        journalled(&journal)
            .iter()
            .any(|&(_, base)| base == dragged),
        "the drag's result reached the book: {:?}",
        journalled(&journal)
    );
    up(&mut window, from, MouseButton::Middle);
}

fn handover_keys() -> DragKeymap {
    let mut keys = DragKeymap::new();
    keys.bind(DragActionId::BaseScaleSlider, key("Ctrl+Alt+LeftButton"));
    keys
}

#[test]
fn handing_a_pan_to_the_base_scale_slider_leaves_a_saved_base_scale_alone() {
    // 2048 is past what a drag stores, and a book can still open at it.
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, handover_keys(), |options| {
        options.book.base_scale = 2048.0;
    });
    assert_eq!(base_scale(&window), 2048.0);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, NONE);
    drag(&mut window, by(from, 30.0, 0.0), MouseButton::Left, NONE);
    let panned = manual(&window);
    // Ctrl and Alt hand the drag over with no movement behind it.
    drag(&mut window, by(from, 30.0, 0.0), MouseButton::Left, both());
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::BaseScaleSlider)
    );
    assert_eq!(base_scale(&window), 2048.0, "nothing to change yet");
    assert_eq!(manual(&window), panned);
    // Moving away is a change, which a drag keeps within its limits.
    drag(&mut window, by(from, 80.0, 0.0), MouseButton::Left, both());
    assert_eq!(base_scale(&window), ZOOM_LIMITS.1);
    drag(&mut window, by(from, 30.0, 0.0), MouseButton::Left, both());
    assert_eq!(base_scale(&window), 2048.0, "and back is where it was");
    up(&mut window, by(from, 30.0, 0.0), MouseButton::Left);
}

#[test]
fn returning_to_the_start_keeps_a_base_scale_with_more_places_than_a_drag_stores() {
    let mut app = TestApp::new();
    let mut window = open_with(&mut app, base_keys(), |options| {
        options.book.base_scale = 1.123_456_7;
    });
    let from = view_centre(&mut window);
    let before = (manual(&window), content(&window));
    down(&mut window, from, MouseButton::Middle, alt());
    drag(&mut window, by(from, 40.0, 0.0), MouseButton::Middle, alt());
    assert_ne!(base_scale(&window), 1.123_456_7);
    drag(&mut window, from, MouseButton::Middle, alt());
    assert_eq!(base_scale(&window), 1.123_456_7);
    assert_eq!(manual(&window), before.0);
    window.draw();
    assert!(same_rect(content(&window), before.1));
    up(&mut window, from, MouseButton::Middle);
}

#[test]
fn settings_model_edits_propagate_drags_gestures_taps_and_grid_live_and_persist() {
    use crate::reader::settings::SettingsModel;
    use lt_command::Preset;
    use lt_input::{Resolution, ShortcutEditor, TapZone, TapZoneGrid, editor::first_slot};
    use lt_settings::{keymap::KeymapFile, native::NativeSettings};

    let dir = tempfile::tempdir().unwrap();
    let keymap_path = dir.path().join("keymap.toml");
    let mut app = TestApp::new();
    let model = app.update(|cx| SettingsModel::install(NativeSettings::default(), None, cx));
    let mut window = open(&mut app, DragKeymap::new());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            let editor = ShortcutEditor::new(&Overrides::new(Preset::default())).unwrap();
            model.use_keymap(editor, Some(keymap_path.clone()), cx);
        });
    });
    settle(&mut app, &mut window);

    // Start a marquee drag after binding MarqueeZoom to Shift+LeftButton.
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit_shortcuts(
                    |editor| {
                        editor.bind_drag(
                            DragActionId::MarqueeZoom,
                            key("Shift+LeftButton"),
                            Resolution::Reassign,
                        )
                    },
                    cx,
                )
                .unwrap();
        });
    });
    settle(&mut app, &mut window);

    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, shift());
    drag(
        &mut window,
        by(from, 50.0, 40.0),
        MouseButton::Left,
        shift(),
    );
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::MarqueeZoom)
    );
    assert!(marquee(&window).is_some());

    // Editing gestures, tap zones and the tap-zone grid without changing drag
    // keys leaves the active marquee drag running while updating the reader.
    let first = first_slot(CommandId::FirstPage);
    let custom_grid = TapZoneGrid::new(0.3, 0.5, None, true).unwrap();
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit_shortcuts(
                    |editor| {
                        editor.bind_gesture(first, "DU".parse().unwrap(), Resolution::Refuse)?;
                        editor.bind_tap(first, TapZone::Center, Resolution::Refuse)?;
                        Ok::<_, lt_input::EditError>(editor.set_tap_grid(custom_grid)?)
                    },
                    cx,
                )
                .unwrap();
        });
    });
    settle(&mut app, &mut window);
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(DragActionId::MarqueeZoom),
        "non-drag edits keep the active drag session intact"
    );
    assert!(marquee(&window).is_some());
    window.read(|view, _| {
        assert_eq!(view.input().tap_grid(), &custom_grid);
        assert_eq!(
            view.input().keymap().tap(TapZone::Center).unwrap().slot,
            first
        );
        assert_eq!(
            view.input()
                .keymap()
                .gesture(&"DU".parse().unwrap())
                .unwrap()
                .slot,
            first
        );
    });

    // Editing drag actions while the marquee drag is active cancels the session
    // and clears its rubber band immediately.
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit_shortcuts(
                    |editor| {
                        editor.bind_drag(
                            DragActionId::Scale,
                            key("MiddleButton"),
                            Resolution::Refuse,
                        )
                    },
                    cx,
                )
                .unwrap();
        });
    });
    settle(&mut app, &mut window);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    assert_eq!(marquee(&window), None);
    up(&mut window, by(from, 50.0, 40.0), MouseButton::Left);

    // Drawing the newly bound `DU` gesture shows First page in the live HUD and
    // jumps to page 0 on release.
    down(&mut window, from, MouseButton::Right, NONE);
    drag(&mut window, by(from, 0.0, 40.0), MouseButton::Right, NONE);
    drag(&mut window, from, MouseButton::Right, NONE);
    assert_eq!(
        window.read(|view, _| view.gesture_hud().and_then(|hud| hud.matched)),
        Some(CommandId::FirstPage.spec().title.to_owned())
    );
    up(&mut window, from, MouseButton::Right);
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [0]);

    // Everything persisted sparsely to `keymap.toml` and reloads identically.
    let loaded = KeymapFile::new(&keymap_path).load().unwrap();
    let expected = app.read(|cx| model.read(cx).shortcuts().overrides().clone());
    assert_eq!(loaded.overrides(), &expected);
    assert_eq!(loaded.overrides().tap_grid(), Some(custom_grid));
    assert_eq!(
        loaded.overrides().get_drag(DragActionId::Scale),
        Some(key("MiddleButton"))
    );
}
