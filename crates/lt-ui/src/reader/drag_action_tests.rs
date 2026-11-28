//! Drag actions that move, zoom, rotate and flip the page, driven by real
//! window events: the buttons and modifiers that start each, what it does to
//! the transform, and every way it ends.

use super::{
    DragSensitivity, ReaderOptions, ReaderView,
    tests::{indices, page},
};
use gpui_kit::{
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, TestApp, TestAppWindow,
    point, px,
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
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Drag".into(),
            options(keys),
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
        });
    });
    down(&mut window, from, MouseButton::Left, both);
    drag(&mut window, by(from, -10.0, 0.0), MouseButton::Left, both);
    assert!(close(manual(&window).angle(), -30.0 + 10.0));
    up(&mut window, by(from, -10.0, 0.0), MouseButton::Left);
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

#[test]
fn a_trivial_marquee_zooms_nothing_but_still_spends_the_click() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, marquee_keys());
    let before = manual(&window);
    let from = view_centre(&mut window);
    down(&mut window, from, MouseButton::Left, shift());
    drag(&mut window, by(from, 6.5, 40.0), MouseButton::Left, shift());
    assert!(marquee(&window).is_some());
    up(&mut window, by(from, 6.5, 40.0), MouseButton::Left);
    assert_eq!(marquee(&window), None);
    assert_eq!(manual(&window), before, "7 pixels is no region");
    assert_spent(&mut app, &mut window);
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
