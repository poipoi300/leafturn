//! Physical frame geometry and preset selection against the 46.3 source.

use lt_core::{
    geom::Rect,
    stretch::{StretchCycle, StretchMode, StretchPolicy, StretchSelection},
};

use StretchMode::{ActualSize, Fill, Fit, FitHeight, FitWidth, MatchArea};

#[test]
fn stretch_policies_preserve_aspect_and_honor_scale_limits() {
    let page = Rect::from_size(100.0, 200.0);
    let viewport = Rect::new(10.0, 40.0, 430.0, 260.0);
    for (mode, expected) in [
        (ActualSize, 1.0),
        (Fit, 1.0),
        (Fill, 4.0),
        (MatchArea, 2.0),
        (FitHeight, 1.0),
        (FitWidth, 4.0),
    ] {
        let frame = StretchPolicy {
            mode,
            ..StretchPolicy::default()
        }
        .measure(page, None, viewport, 10.0, 8.0)
        .unwrap();
        assert_eq!(frame.canvas(), Rect::new(20.0, 50.0, 420.0, 250.0));
        let (fitted, second) = frame.place(1.0, 1.0);
        assert_eq!(fitted.scale, expected, "{mode:?}");
        assert_eq!(fitted.destination.center(), viewport.center());
        assert_eq!(fitted.destination.width(), 100.0 * expected);
        assert_eq!(fitted.destination.height(), 200.0 * expected);
        assert_eq!(frame.refit_scale(), 1.0);
        assert_eq!(second, None);
    }

    for (allow_up, allow_down, expected) in [
        (true, true, [0.5, 2.0]),
        (true, false, [1.0, 2.0]),
        (false, true, [0.5, 1.0]),
        (false, false, [1.0, 1.0]),
    ] {
        let policy = StretchPolicy {
            mode: Fit,
            allow_up,
            allow_down,
        };
        for (height, expected) in [100.0, 400.0].into_iter().zip(expected) {
            let frame = policy
                .measure(page, None, Rect::from_size(height, height), 0.0, 0.0)
                .unwrap();
            let (page, _) = frame.place(1.5, 0.5);
            assert_eq!(page.scale, expected * 0.75);
            assert_eq!(page.destination.height(), 200.0 * expected * 0.75);
        }
    }

    let right = Rect::from_size(300.0, 400.0);
    let fit = StretchPolicy::default()
        .measure(page, Some(right), viewport, 10.0, 2.0)
        .unwrap();
    let (left, right_fit) = fit.place(1.0, 1.0);
    let right_fit = right_fit.unwrap();
    assert_eq!(left.destination, Rect::new(95.0, 50.0, 195.0, 250.0));
    assert_eq!(right_fit.destination, Rect::new(193.0, 50.0, 343.0, 250.0));
    assert_eq!((left.scale, right_fit.scale), (1.0, 0.5));

    let actual = StretchPolicy {
        mode: ActualSize,
        ..StretchPolicy::default()
    }
    .measure(page, Some(right), viewport, 10.0, 2.0)
    .unwrap();
    let (left, right) = actual.place(1.0, 1.0);
    let right = right.unwrap();
    assert_eq!((left.scale, right.scale), (1.0, 1.0));
    assert_eq!(left.destination, Rect::new(20.0, 50.0, 120.0, 250.0));
    assert_eq!(right.destination, Rect::new(118.0, -50.0, 418.0, 350.0));

    assert!(
        StretchPolicy::default()
            .measure(page, None, viewport, 110.0, 0.0)
            .is_none()
    );

    let empty = Rect::from_size(0.0, 200.0);
    for (left, right) in [(empty, None), (page, Some(empty))] {
        assert!(
            StretchPolicy::default()
                .measure(left, right, viewport, 0.0, 0.0)
                .is_none()
        );
    }

    let mut mode = ActualSize;
    for expected in [Fit, Fill, MatchArea, FitHeight, FitWidth, ActualSize] {
        mode = StretchCycle::ALL.next(mode);
        assert_eq!(mode, expected);
    }
    let cycle = StretchCycle {
        wrap: false,
        enabled: [true, false, false, false, true, false],
    };
    assert_eq!(cycle.next(ActualSize), FitHeight);
    assert_eq!(cycle.next(FitHeight), FitHeight);
    assert_eq!(
        StretchCycle {
            wrap: true,
            ..cycle
        }
        .next(FitWidth),
        ActualSize
    );
    assert_eq!(
        StretchCycle {
            enabled: [false; 6],
            ..StretchCycle::ALL
        }
        .next(Fill),
        Fill
    );

    let mut mode = ActualSize;
    for expected in [FitWidth, FitHeight, MatchArea, Fill, Fit, ActualSize] {
        mode = StretchCycle::ALL.previous(mode);
        assert_eq!(mode, expected);
    }
    assert_eq!(cycle.previous(FitHeight), ActualSize);
    assert_eq!(cycle.previous(ActualSize), ActualSize);
    assert_eq!(
        StretchCycle {
            wrap: true,
            ..cycle
        }
        .previous(ActualSize),
        FitHeight
    );
    assert_eq!(
        StretchCycle {
            enabled: [false; 6],
            ..StretchCycle::ALL
        }
        .previous(Fill),
        Fill
    );
}

#[test]
fn explicit_actual_size_and_window_fit_select_the_requested_mode() {
    let mut selection = StretchSelection::new(Fill);
    selection.select(ActualSize, false);
    selection.select(ActualSize, false);
    assert_eq!(selection.mode(), ActualSize);
    selection.select(ActualSize, true);
    assert_eq!(selection.mode(), Fill);
    selection.select(Fit, false);
    selection.select(Fit, false);
    assert_eq!(selection.mode(), Fit);
    selection.select(Fit, true);
    assert_eq!(selection.mode(), ActualSize);
    selection.select(ActualSize, true);
    assert_eq!(selection.mode(), Fit);
}

#[test]
fn auto_rotation_fits_the_whole_spread_and_manual_rotation_refits_separately() {
    let left = Rect::from_size(50.0, 100.0);
    let right = Rect::from_size(100.0, 200.0);
    let viewport = Rect::from_size(500.0, 300.0);
    let frame = StretchPolicy::default()
        .measure(left, Some(right), viewport, 0.0, 1.0)
        .unwrap();
    assert_eq!(frame.policy(), StretchPolicy::default());
    assert_eq!(frame.automatic_angle(), 0.0);
    assert_eq!(frame.with_auto_rotation(90.0).automatic_angle(), 90.0);
    assert_eq!(frame.content_bounds(), Rect::from_size(200.0, 200.0));
    let portrait = Rect::from_size(100.0, 200.0);
    let frame = StretchPolicy::default()
        .measure(portrait, None, viewport, 0.0, 1.0)
        .unwrap();
    assert_eq!(frame.place(1.0, 1.0).0.scale, 1.5);
    let auto = frame.with_auto_rotation(-90.0);
    assert_eq!(auto.place(1.0, 1.0).0.scale, 2.5);
    assert_eq!(auto.refit_scale_at(90.0), 0.6);
    let fit_area = StretchPolicy {
        mode: StretchMode::MatchArea,
        ..StretchPolicy::default()
    }
    .measure(portrait, None, viewport, 0.0, 1.0)
    .unwrap();
    assert_eq!(fit_area.refit_scale_at(37.0), fit_area.refit_scale());
}
