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
