//! Trackpad pinch-to-zoom and the precision scroll pan, driven by real window
//! events: what a pinch does to the page, where it is ignored, and every way
//! it ends.

use super::{
    Command, ReaderOptions, ReaderView,
    tests::{indices, page},
};
use gpui_kit::{
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, ScrollDelta,
    ScrollEvent, ScrollSource, TestApp, TestAppWindow, TouchPhase, point, px,
};
use lt_command::{Argument, CommandId};
use lt_core::{
    geom::Rect,
    pan_zoom::{MovementConstraint, ZOOM_LIMITS},
    view_transform::{TransformCenter, TransformPreferences, ViewTransform},
};
use lt_input::{InputRouter, Overrides, pinch::Convention};

const PAGES: usize = 5;
const START: usize = 2;
type At = gpui_kit::Point<gpui_kit::Pixels>;

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

fn options(edit: impl FnOnce(&mut ReaderOptions)) -> ReaderOptions {
    let settings = lt_command::InputSettings::default();
    let input = InputRouter::new(settings, &Overrides::new(settings.preset)).unwrap();
    let mut options = ReaderOptions {
        input,
        transforms: TransformPreferences {
            movement: MovementConstraint::None,
            ..TransformPreferences::default()
        },
        ..ReaderOptions::default()
    };
    edit(&mut options);
    options
}

/// A five-page book on its middle page, reading pinch deltas as `convention`
/// does.
fn open_as(
    app: &mut TestApp,
    convention: Convention,
    edit: impl FnOnce(&mut ReaderOptions),
) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let options = options(edit);
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Pinch".into(),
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
    window.update(|view, _, _| view.pinch.set_convention(convention));
    window
}

fn open(app: &mut TestApp) -> TestAppWindow<ReaderView> {
    open_as(app, Convention::Absolute, |_| {})
}

fn manual(window: &TestAppWindow<ReaderView>) -> ViewTransform {
    window.read(|view, _| view.transforms.manual)
}

fn content(window: &TestAppWindow<ReaderView>) -> Rect {
    window.read(|view, _| view.transforms.geometry.expect("a placed frame").content)
}

fn scale_factor(window: &mut TestAppWindow<ReaderView>) -> f64 {
    window.update(|_, window, _| f64::from(window.scale_factor()))
}

fn shown(window: &TestAppWindow<ReaderView>) -> Vec<usize> {
    window.read(|view, _| indices(view))
}

/// The view's centre in logical pixels.
fn view_centre(window: &mut TestAppWindow<ReaderView>) -> At {
    let scale = scale_factor(window);
    let centre = window
        .read(|view, _| view.transforms.geometry.expect("a placed frame"))
        .view
        .center();
    #[allow(clippy::cast_possible_truncation)]
    let logical = |device: f64| px((device / scale) as f32);
    point(logical(centre.x), logical(centre.y))
}

fn by(base: At, x: f32, y: f32) -> At {
    base + point(px(x), px(y))
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() < 1e-6 * right.abs().max(1.0)
}

fn pinch(window: &mut TestAppWindow<ReaderView>, at: At, delta: f32, phase: TouchPhase) {
    window.simulate_event(PinchEvent {
        position: at,
        delta,
        modifiers: Modifiers::default(),
        phase,
    });
    window.draw();
}

fn started(window: &mut TestAppWindow<ReaderView>, at: At) {
    pinch(window, at, 0.0, TouchPhase::Started);
}

fn moved(window: &mut TestAppWindow<ReaderView>, at: At, delta: f32) {
    pinch(window, at, delta, TouchPhase::Moved);
}

fn ended(window: &mut TestAppWindow<ReaderView>, at: At) {
    pinch(window, at, 0.0, TouchPhase::Ended);
}

fn pinching(window: &TestAppWindow<ReaderView>) -> bool {
    window.read(|view, _| view.pinch.is_active())
}

fn dispatch(window: &mut TestAppWindow<ReaderView>, id: CommandId) {
    let command = id.spec().invocation(None).unwrap();
    window.update(|view, window, cx| {
        view.dispatch_registered(command, window, cx);
    });
}

#[test]
fn pinching_out_zooms_in_and_pinching_in_zooms_out() {
    for (delta, rate) in [(0.5, 1.5), (-0.4, 0.6)] {
        let mut app = TestApp::new();
        let mut window = open(&mut app);
        let before = manual(&window).scale();
        let at = view_centre(&mut window);
        started(&mut window, at);
        assert!(pinching(&window));
        moved(&mut window, at, delta);
        assert!(close(manual(&window).scale(), before * rate), "{delta}");
        ended(&mut window, at);
        assert!(!pinching(&window));
        assert!(
            close(manual(&window).scale(), before * rate),
            "kept at the end"
        );
    }
}

#[test]
fn the_page_zooms_about_the_view_centre_by_default() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = content(&window);
    let at = by(view_centre(&mut window), 90.0, 40.0);
    started(&mut window, at);
    moved(&mut window, at, 1.0);
    let after = content(&window);
    assert!(close(after.width(), before.width() * 2.0));
    assert!(close(after.center().x, before.center().x));
    assert!(close(after.center().y, before.center().y));
}

#[test]
fn a_cursor_centred_pinch_holds_the_point_under_the_pinch_still() {
    let mut app = TestApp::new();
    let mut window = open_as(&mut app, Convention::Absolute, |options| {
        options.transforms.scale_center = TransformCenter::Cursor;
    });
    let scale = scale_factor(&mut window);
    let at = by(view_centre(&mut window), 120.0, 40.0);
    let before = content(&window);
    started(&mut window, at);
    moved(&mut window, at, 1.0);
    let after = content(&window);
    let (px_, py_) = (
        f64::from(f32::from(at.x)) * scale,
        f64::from(f32::from(at.y)) * scale,
    );
    let expect = |from: f64, pivot: f64| pivot + (from - pivot) * 2.0;
    assert!((after.min.x - expect(before.min.x, px_)).abs() <= 1.0);
    assert!((after.min.y - expect(before.min.y, py_)).abs() <= 1.0);
    // The pinch's start is the anchor, however the fingers drift.
    moved(&mut window, by(at, 60.0, 60.0), 0.0);
    let drifted = content(&window);
    assert!((drifted.min.x - after.min.x).abs() <= 1.0);
    assert!((drifted.min.y - after.min.y).abs() <= 1.0);
}

#[test]
fn a_platform_reports_deltas_as_the_scale_gained_or_as_magnification() {
    for (convention, total) in [(Convention::Absolute, 2.0), (Convention::Relative, 2.25)] {
        let mut app = TestApp::new();
        let mut window = open_as(&mut app, convention, |_| {});
        let before = manual(&window).scale();
        let at = view_centre(&mut window);
        started(&mut window, at);
        moved(&mut window, at, 0.5);
        moved(&mut window, at, 0.5);
        assert!(
            close(manual(&window).scale(), before * total),
            "{convention:?}"
        );
    }
}

#[test]
fn the_same_total_lands_in_the_same_place_however_finely_it_arrives() {
    let run = |steps: &[f32]| {
        let mut app = TestApp::new();
        let mut window = open_as(&mut app, Convention::Absolute, |options| {
            options.transforms.scale_center = TransformCenter::Cursor;
        });
        let at = by(view_centre(&mut window), 80.0, -30.0);
        started(&mut window, at);
        for delta in steps {
            moved(&mut window, at, *delta);
        }
        ended(&mut window, at);
        (manual(&window), content(&window))
    };
    let coarse = run(&[1.2]);
    let fine = run(&[0.15; 8]);
    assert!(close(coarse.0.scale(), fine.0.scale()));
    assert!((coarse.1.min.x - fine.1.min.x).abs() <= 1.0);
    assert!((coarse.1.min.y - fine.1.min.y).abs() <= 1.0);
    assert!((coarse.1.max.x - fine.1.max.x).abs() <= 1.0);
    // And a pinch that goes out and comes back is where it began.
    let there_and_back = run(&[0.7, -0.4, 0.3, -0.6]);
    let start = run(&[]);
    assert!(close(there_and_back.0.scale(), start.0.scale() * 1.0));
}

#[test]
fn the_zoom_stops_at_the_limits() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 1e9);
    assert_eq!(manual(&window).scale(), ZOOM_LIMITS.1);
    moved(&mut window, at, -2e9);
    assert_eq!(manual(&window).scale(), ZOOM_LIMITS.0);
    moved(&mut window, at, 3e9);
    assert!(manual(&window).scale() <= ZOOM_LIMITS.1);
    ended(&mut window, at);
}

#[test]
fn deltas_that_are_not_numbers_change_nothing() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    let zoomed = manual(&window);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        moved(&mut window, at, bad);
        assert_eq!(manual(&window), zoomed, "{bad}");
    }
    // The gesture goes on from where it was.
    moved(&mut window, at, 0.5);
    assert!(close(manual(&window).scale(), zoomed.scale() * 2.0 / 1.5));
    // A relative delta at or past -1 would take the factor through zero.
    let mut window = open_as(&mut app, Convention::Relative, |_| {});
    let at = view_centre(&mut window);
    let before = manual(&window);
    started(&mut window, at);
    for bad in [-1.0, -7.0] {
        moved(&mut window, at, bad);
        assert_eq!(manual(&window), before, "{bad}");
    }
}

#[test]
fn the_final_delta_counts_and_ends_the_gesture() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = manual(&window).scale();
    let at = view_centre(&mut window);
    started(&mut window, at);
    pinch(&mut window, at, 0.25, TouchPhase::Ended);
    assert!(close(manual(&window).scale(), before * 1.25));
    assert!(!pinching(&window));
    // What is left of the gesture does nothing.
    moved(&mut window, at, 0.5);
    assert!(close(manual(&window).scale(), before * 1.25));
}

#[test]
fn a_move_with_no_start_does_nothing() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = manual(&window);
    let at = view_centre(&mut window);
    moved(&mut window, at, 0.5);
    ended(&mut window, at);
    assert_eq!(manual(&window), before);
}

#[test]
fn a_pinch_the_system_cancels_puts_the_page_back() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = manual(&window);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    assert_ne!(manual(&window), before);
    pinch(&mut window, at, 0.0, TouchPhase::Cancelled);
    assert_eq!(manual(&window), before);
    assert!(!pinching(&window));
}

#[test]
fn a_pinch_over_chrome_does_nothing() {
    for over in ["toolbar", "slider"] {
        let mut app = TestApp::new();
        let mut window = open(&mut app);
        let before = manual(&window);
        let chrome = window.update(|view, window, _| {
            if over == "toolbar" {
                point(px(60.0), px(view.appearance.metrics().toolbar * 0.5))
            } else {
                let height = view.slider_drawn_height(window);
                assert!(height > 0.0, "the slider covers the bottom of the viewport");
                point(px(300.0), window.viewport_size().height - px(height * 0.5))
            }
        });
        started(&mut window, chrome);
        assert!(!pinching(&window), "{over}");
        moved(&mut window, chrome, 0.5);
        ended(&mut window, chrome);
        assert_eq!(manual(&window), before, "{over}");
    }
}

fn toolbar(window: &TestAppWindow<ReaderView>) -> At {
    window.read(|view, _| point(px(60.0), px(view.appearance.metrics().toolbar * 0.5)))
}

#[test]
fn a_pinch_that_crosses_chrome_loses_no_delta_and_ends_there() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = manual(&window);
    let at = view_centre(&mut window);
    let bar = toolbar(&window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    // The fingers cross the toolbar and come back: the gesture is still the
    // same one, so the deltas over the toolbar count.
    moved(&mut window, bar, 0.5);
    assert!(close(manual(&window).scale(), before.scale() * 2.0));
    moved(&mut window, at, -1.0);
    assert_eq!(manual(&window), before);
    ended(&mut window, bar);
    assert!(!pinching(&window), "the gesture ended anywhere");
}

#[test]
fn a_pinch_the_system_cancels_over_chrome_still_rolls_back() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = window.read(|view, _| (view.transforms.manual, view.transforms.pan_zoom));
    let at = view_centre(&mut window);
    let bar = toolbar(&window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    assert_ne!(manual(&window), before.0);
    pinch(&mut window, bar, 0.0, TouchPhase::Cancelled);
    let after = window.read(|view, _| (view.transforms.manual, view.transforms.pan_zoom));
    assert_eq!(after.0, before.0, "the transform is put back");
    assert_eq!(after.1, before.1, "and so is the position state");
    assert!(!pinching(&window));
}

#[test]
fn a_pinch_over_a_text_overlay_or_the_loupe_does_nothing() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = manual(&window);
    let at = view_centre(&mut window);
    dispatch(&mut window, CommandId::CommandPalette);
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.palette_open()));
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    ended(&mut window, at);
    assert_eq!(manual(&window), before, "the palette owns the window");

    let mut window = open(&mut app);
    let before = manual(&window);
    dispatch(&mut window, CommandId::ToggleLoupe);
    assert!(window.read(|view, _| view.loupe_active()));
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    ended(&mut window, at);
    assert_eq!(manual(&window), before, "the loupe owns the page");
}

#[test]
fn an_overlay_that_opens_mid_pinch_ends_it() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    let zoomed = manual(&window);
    dispatch(&mut window, CommandId::CommandPalette);
    settle(&mut app, &mut window);
    moved(&mut window, at, 0.5);
    assert_eq!(manual(&window), zoomed);
    assert!(!pinching(&window));
}

#[test]
fn a_frame_nothing_was_drawn_for_takes_no_pinch() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.update(|view, _, _| view.frame_drawable = false);
    let before = manual(&window);
    let at = view_centre(&mut window);
    started(&mut window, at);
    assert!(!pinching(&window));
    moved(&mut window, at, 0.5);
    assert_eq!(manual(&window), before);

    // A frame that stops being drawable under a pinch ends it.
    let mut window = open(&mut app);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    let zoomed = manual(&window);
    window.update(|view, _, _| view.frame_drawable = false);
    moved(&mut window, at, 0.5);
    assert_eq!(manual(&window), zoomed);
    assert!(!pinching(&window));
}

#[test]
fn a_view_command_ends_the_pinch_and_what_is_left_of_it() {
    for command in [
        CommandId::ResetView,
        CommandId::ZoomIn,
        CommandId::RotateLeft,
    ] {
        let mut app = TestApp::new();
        let mut window = open(&mut app);
        let at = view_centre(&mut window);
        started(&mut window, at);
        moved(&mut window, at, 0.5);
        dispatch(&mut window, command);
        assert!(!pinching(&window), "{command:?}");
        let after = manual(&window);
        moved(&mut window, at, 0.5);
        ended(&mut window, at);
        assert_eq!(
            manual(&window),
            after,
            "{command:?}: the old state stays gone"
        );
        // The next pinch starts from the page as the command left it.
        started(&mut window, at);
        moved(&mut window, at, 0.5);
        assert!(
            close(manual(&window).scale(), after.scale() * 1.5),
            "{command:?}"
        );
    }
}

#[test]
fn a_new_frame_ends_the_pinch() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    // A frame the pinch did not choose, as a slideshow or a loader brings.
    window.update(|view, window, cx| {
        view.queue_navigation(Command::Jump(START + 1, None), window, cx);
    });
    settle(&mut app, &mut window);
    assert_eq!(shown(&window), [START + 1]);
    assert!(!pinching(&window));
    let after = manual(&window);
    moved(&mut window, at, 0.5);
    assert_eq!(
        manual(&window),
        after,
        "the new page is not zoomed by the old gesture"
    );
}

#[test]
fn losing_focus_forgets_the_gesture() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let mut other = app.open_window(|_, _| gpui_kit::Empty);
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    let zoomed = manual(&window);
    other.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    assert!(!window.update(|_, window, _| window.is_window_active()));
    assert!(!pinching(&window));
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    moved(&mut window, at, 0.5);
    assert_eq!(manual(&window), zoomed);
}

#[test]
fn a_pinch_ends_a_drag_that_was_moving_the_page_and_keeps_its_work() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let from = view_centre(&mut window);
    window.simulate_event(MouseDownEvent {
        position: from,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_event(MouseMoveEvent {
        position: by(from, 40.0, 0.0),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    });
    window.draw();
    assert_eq!(
        window.read(|view, _| view.active_drag_action()),
        Some(lt_input::DragActionId::Move)
    );
    let panned = manual(&window).offset();
    assert_ne!(panned.x, 0.0);

    started(&mut window, from);
    assert_eq!(window.read(|view, _| view.active_drag_action()), None);
    moved(&mut window, from, 1.0);
    ended(&mut window, from);
    // The pan stays, scaled with the page about the view's centre.
    assert!(close(manual(&window).offset().x, panned.x * 2.0));
    // The button coming up later puts nothing back.
    let zoomed = manual(&window);
    window.simulate_event(MouseUpEvent {
        position: from,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 1,
    });
    settle(&mut app, &mut window);
    assert_eq!(manual(&window), zoomed);
    assert_eq!(shown(&window), [START], "the drag spent the click");
}

#[test]
fn a_drag_that_begins_mid_pinch_ends_the_pinch() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let from = view_centre(&mut window);
    started(&mut window, from);
    moved(&mut window, from, 0.5);
    window.simulate_event(MouseDownEvent {
        position: from,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_event(MouseMoveEvent {
        position: by(from, 40.0, 0.0),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    });
    window.draw();
    assert!(!pinching(&window));
    let dragged = manual(&window);
    moved(&mut window, from, 0.5);
    assert_eq!(manual(&window), dragged, "the pinch does not undo the drag");
}

#[test]
fn a_pinch_clears_the_overlap_cue_and_pauses_nothing_it_does_not_touch() {
    use lt_core::pan_zoom::{OverlapBand, OverlapEdge};

    let mut app = TestApp::new();
    let mut window = open(&mut app);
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
    });
    let at = view_centre(&mut window);
    started(&mut window, at);
    assert!(!window.read(|view, _| view.has_active_overlap_cue()));
}

#[test]
fn a_pinch_notifies_the_view_only_when_the_page_moves() {
    use std::{cell::Cell, rc::Rc};

    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let notifications = Rc::new(Cell::new(0));
    let _observation = window.update(|_, _, cx| {
        let notifications = Rc::clone(&notifications);
        cx.observe_self(move |_, _| notifications.set(notifications.get() + 1))
    });
    let at = view_centre(&mut window);
    started(&mut window, at);
    let baseline = notifications.get();
    moved(&mut window, at, 0.5);
    assert!(notifications.get() > baseline, "a zoom redraws");
    let zoomed = notifications.get();
    moved(&mut window, at, 0.0);
    moved(&mut window, at, f32::NAN);
    assert_eq!(notifications.get(), zoomed, "no change, no redraw");
}

fn pixels(window: &mut TestAppWindow<ReaderView>, at: At, x: f32, y: f32, modifiers: Modifiers) {
    window.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(x), px(y))),
        modifiers,
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    window.draw();
}

/// Pinches the page out until it is larger than the view, so it can move.
fn zoom_past_the_view(window: &mut TestAppWindow<ReaderView>, at: At) {
    started(window, at);
    moved(window, at, 3.0);
    ended(window, at);
    let geometry = window.read(|view, _| view.transforms.geometry.unwrap());
    assert!(geometry.content.width() > geometry.view.width());
    assert!(geometry.content.height() > geometry.view.height());
}

#[test]
fn a_two_finger_scroll_pans_the_axis_nothing_is_bound_to() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let scale = scale_factor(&mut window);
    let at = view_centre(&mut window);
    zoom_past_the_view(&mut window, at);
    let before = manual(&window).offset();
    // The sideways wheel has no default binding, so the page follows the
    // fingers across it.
    pixels(&mut window, at, 30.0, 0.0, Modifiers::default());
    let panned = manual(&window).offset();
    assert!(close(panned.x - before.x, 30.0 * scale));
    assert_eq!(panned.y, before.y);
    pixels(&mut window, at, -12.0, 0.0, Modifiers::default());
    assert!(close(manual(&window).offset().x - before.x, 18.0 * scale));
}

#[test]
fn a_two_finger_scroll_leaves_a_bound_axis_to_its_command() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    zoom_past_the_view(&mut window, at);
    let before = manual(&window).offset();
    // WheelUp and WheelDown are bound, so the up and down of a two-finger
    // scroll still counts notches for them rather than panning.
    pixels(&mut window, at, 0.0, 30.0, Modifiers::default());
    assert_eq!(manual(&window).offset().y, before.y);
}

#[test]
fn a_two_finger_scroll_pans_only_the_page_and_only_plainly() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    zoom_past_the_view(&mut window, at);
    let before = manual(&window).offset();
    let bar = window.read(|view, _| point(px(60.0), px(view.appearance.metrics().toolbar * 0.5)));
    pixels(&mut window, bar, 30.0, 0.0, Modifiers::default());
    assert_eq!(
        manual(&window).offset(),
        before,
        "the toolbar is not the page"
    );
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    pixels(&mut window, at, 30.0, 0.0, shift);
    assert_eq!(
        manual(&window).offset(),
        before,
        "a modified turn is a chord"
    );
    // A wheel's line delta is never a pan.
    window.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Lines(point(1.0, 0.0)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    assert_eq!(manual(&window).offset(), before, "lines are notches");
    pixels(&mut window, at, f32::NAN, 0.0, Modifiers::default());
    assert_eq!(manual(&window).offset(), before, "no number, no pan");
    dispatch(&mut window, CommandId::CommandPalette);
    pixels(&mut window, at, 30.0, 0.0, Modifiers::default());
    assert_eq!(
        manual(&window).offset(),
        before,
        "a text field owns the turn"
    );
}

#[test]
fn an_overlay_that_opens_and_closes_between_events_still_ends_the_pinch() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    let zoomed = manual(&window);
    dispatch(&mut window, CommandId::CommandPalette);
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.palette_open()));
    assert!(!pinching(&window), "the viewer lost the page");
    window.simulate_keystroke("escape");
    settle(&mut app, &mut window);
    assert!(!window.read(|view, _| view.palette_open()));
    moved(&mut window, at, 0.5);
    assert_eq!(manual(&window), zoomed, "the old gesture does not resume");
    // A new pinch does, once the pointer has moved over the page again.
    window.simulate_event(MouseMoveEvent {
        position: at,
        pressed_button: None,
        modifiers: Modifiers::default(),
    });
    window.draw();
    started(&mut window, at);
    moved(&mut window, at, 0.5);
    assert!(close(manual(&window).scale(), zoomed.scale() * 1.5));
}

#[test]
fn a_precision_pan_ends_the_pinch_and_the_next_move_does_not_undo_it() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 3.0);
    let zoomed = manual(&window);
    pixels(&mut window, at, 30.0, 0.0, Modifiers::default());
    let panned = manual(&window);
    assert_ne!(panned.offset(), zoomed.offset());
    assert!(!pinching(&window));
    moved(&mut window, at, 0.5);
    ended(&mut window, at);
    assert_eq!(manual(&window), panned, "the pan and the zoom both stay");
}

#[test]
fn a_touchscreen_pan_is_not_a_precision_pan() {
    for (source, pans) in [(ScrollSource::Pointer, true), (ScrollSource::Touch, false)] {
        let mut app = TestApp::new();
        let mut window = open(&mut app);
        let at = view_centre(&mut window);
        zoom_past_the_view(&mut window, at);
        let before = manual(&window).offset();
        window.simulate_event(ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(30.0), px(0.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source,
        });
        window.draw();
        assert_eq!(manual(&window).offset() != before, pans, "{source:?}");
    }
}

#[test]
fn a_bound_notch_in_a_diagonal_scroll_keeps_its_glide() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    zoom_past_the_view(&mut window, at);
    app.update(|cx| cx.set_reduce_motion(false));
    let before = manual(&window).offset();
    // One notch of WheelDown, which scrolls the zoomed page and glides there,
    // with a sideways part nothing is bound to.
    pixels(&mut window, at, 30.0, -120.0, Modifiers::default());
    let after = manual(&window).offset();
    assert_ne!(after.y, before.y, "the bound notch scrolled");
    assert_eq!(after.x, before.x, "the command had the event");
    assert!(
        window.read(|view, _| view.transforms.is_gliding()),
        "the glide it began is still running"
    );
}

#[test]
fn a_pan_that_moves_nothing_leaves_a_glide_and_the_cue_alone() {
    use lt_core::pan_zoom::{OverlapBand, OverlapEdge};

    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    zoom_past_the_view(&mut window, at);
    app.update(|cx| cx.set_reduce_motion(false));
    window.update(|view, _, cx| {
        let now = view.transforms.now();
        view.transforms.glide.glide(
            lt_core::geom::Point::new(10.0, 10.0),
            now,
            std::time::Duration::from_secs(1),
        );
        let rect = view.transforms.geometry.unwrap().view;
        view.show_overlap_cue(
            OverlapBand {
                rect,
                frontier: OverlapEdge::Bottom,
            },
            cx,
        );
    });
    let before = manual(&window).offset();
    // Less than a device pixel across, and a part for the bound axis that
    // does not complete a notch.
    window.draw();
    pixels(&mut window, at, 0.2, -10.0, Modifiers::default());
    assert_eq!(manual(&window).offset(), before);
    assert!(window.read(|view, _| view.transforms.is_gliding()));
    assert!(window.read(|view, _| view.has_active_overlap_cue()));
    // The fractions it carried add up to a pixel and then move the page, even
    // while every event carries a sub-notch vertical component for the bound axis.
    for _ in 0..4 {
        pixels(&mut window, at, 0.2, -10.0, Modifiers::default());
    }
    assert_ne!(manual(&window).offset(), before);
}

#[test]
fn a_declined_bound_notch_still_lets_the_unbound_axis_pan() {
    let mut app = TestApp::new();
    let settings = lt_command::InputSettings::default();
    let mut overrides = lt_input::Overrides::new(settings.preset);
    overrides.unbind(lt_input::Slot {
        command: lt_command::CommandId::NextScrollPage,
        variant: 0,
    });
    overrides.set(
        lt_input::Slot {
            command: lt_command::CommandId::ReloadBook,
            variant: 0,
        },
        vec![lt_input::Assignment {
            trigger: "WheelDown".parse().unwrap(),
            argument: None,
        }],
    );
    let mut window = open_as(&mut app, Convention::Absolute, |options| {
        options.input = lt_input::InputRouter::new(settings, &overrides).unwrap();
    });
    let at = view_centre(&mut window);
    zoom_past_the_view(&mut window, at);
    let before = manual(&window).offset();
    // No command host is installed in TestApp, so ReloadBook declines the
    // notch; the unbound horizontal pixel delta must still pan.
    pixels(&mut window, at, 30.0, -120.0, Modifiers::default());
    assert_ne!(manual(&window).offset().x, before.x);
}

/// Pinches out to the zoom limit and lets go, so the next pinch starts there.
fn zoom_to_the_limit(window: &mut TestAppWindow<ReaderView>, at: At) {
    started(window, at);
    moved(window, at, 1e9);
    ended(window, at);
    assert_eq!(manual(window).scale(), ZOOM_LIMITS.1);
}

#[test]
fn an_overshoot_that_comes_back_ends_where_it_began() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let before = manual(&window);
    let at = view_centre(&mut window);
    started(&mut window, at);
    moved(&mut window, at, 8191.0);
    assert_eq!(manual(&window).scale(), ZOOM_LIMITS.1);
    moved(&mut window, at, -8191.0);
    assert_eq!(manual(&window), before);
}

#[test]
fn a_pinch_from_the_top_limit_reaches_the_bottom_one() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    let at = view_centre(&mut window);
    zoom_to_the_limit(&mut window, at);
    started(&mut window, at);
    moved(&mut window, at, -1.0);
    assert_eq!(manual(&window).scale(), ZOOM_LIMITS.0);
    ended(&mut window, at);
    // And as magnification, where it takes steps to get there.
    let mut window = open_as(&mut app, Convention::Relative, |_| {});
    zoom_to_the_limit(&mut window, at);
    started(&mut window, at);
    for _ in 0..40 {
        moved(&mut window, at, -0.5);
    }
    assert_eq!(manual(&window).scale(), ZOOM_LIMITS.0);
}
