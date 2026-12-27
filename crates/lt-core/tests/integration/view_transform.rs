//! Source-derived expectations for the reader transform replays.

use lt_core::{
    book_setting::AutoRotate,
    geom::{Point, Rect},
    view_transform::{
        AutoRotatePolicy, FlipAxis, TransformCenter, TransformPreferences, ViewTransform,
    },
};

#[test]
fn rotate_manual_uses_reference_increments_centres_and_retention() {
    let view = Rect::from_size(100.0, 80.0);
    let frame = Point::new(40.0, 30.0);
    let cursor = Point::new(20.0, 10.0);
    let mut transform = ViewTransform::default();
    assert_eq!(
        TransformCenter::Auto.resolve(view, frame, cursor),
        view.center()
    );
    assert_eq!(
        TransformCenter::View.resolve(view, frame, cursor),
        view.center()
    );
    assert_eq!(TransformCenter::Target.resolve(view, frame, cursor), frame);
    let pivot = TransformCenter::Cursor.resolve(view, frame, cursor);
    transform.rotate(15.0, 90.0, frame, pivot);
    assert_eq!(transform.angle(), 90.0);
    assert_eq!(transform.target(frame), Point::new(0.0, 30.0));
    transform.flip(FlipAxis::Horizontal, true, frame, pivot);
    assert_eq!(transform.angle(), -90.0);
    assert_eq!(transform.target(frame), Point::new(40.0, 30.0));
    transform.flip(FlipAxis::Horizontal, true, frame, view.center());
    assert_eq!(transform.angle(), -90.0);
    transform.flip(FlipAxis::Vertical, true, frame, pivot);
    assert_eq!(transform.angle(), 90.0);
    assert_eq!(transform.target(frame), Point::new(40.0, -10.0));
    transform.rotate(-90.0, 0.0, frame, pivot);
    assert_eq!(transform.angle(), 0.0);
    transform.rotate(-45.0, 0.0, frame, pivot);
    transform.rotate_quarter(90.0, frame);
    assert_eq!(transform.angle(), 0.0);
    transform.rotate_quarter(-90.0, frame);
    let settings = TransformPreferences {
        keep_angle: true,
        keep_flip: true,
        keep_flip_books: true,
        ..TransformPreferences::default()
    };
    transform.change_frame(settings, false);
    assert_eq!(transform.target(frame), frame);
    assert_eq!(transform.angle(), -90.0);
    assert!(transform.flipped(FlipAxis::Horizontal));
    assert!(transform.flipped(FlipAxis::Vertical));
    let mut independent = transform;
    independent.change_frame(
        TransformPreferences {
            keep_angle_books: true,
            keep_flip_books: true,
            ..TransformPreferences::default()
        },
        true,
    );
    assert_eq!(independent, ViewTransform::default());

    let mut angle_only = transform;
    angle_only.change_frame(
        TransformPreferences {
            keep_angle_books: true,
            keep_flip_books: false,
            ..settings
        },
        true,
    );
    assert_eq!(angle_only.angle(), -90.0);
    assert!(!angle_only.flipped(FlipAxis::Horizontal));
    assert!(!angle_only.flipped(FlipAxis::Vertical));

    transform.change_frame(settings, true);
    assert_eq!(transform.angle(), 0.0);
    assert!(transform.flipped(FlipAxis::Horizontal));
    assert!(transform.flipped(FlipAxis::Vertical));
}

#[test]
fn rotate_auto_left_right_uses_raw_frame_orientation_and_policy() {
    let landscape = Rect::from_size(150.0, 100.0);
    let portrait = Rect::from_size(100.0, 150.0);
    let square = Rect::from_size(100.0, 100.0);
    let settings = TransformPreferences::default();
    for (mode, expected) in [(AutoRotate::Left, -90.0), (AutoRotate::Right, 90.0)] {
        assert_eq!(
            settings.automatic_angle(mode, portrait, landscape, 1.0, false),
            expected
        );
        assert_eq!(
            settings.automatic_angle(mode, landscape, portrait, 1.0, false),
            expected
        );
        assert_eq!(
            settings.automatic_angle(mode, portrait, square, 1.0, false),
            expected
        );
        assert_eq!(
            settings.automatic_angle(mode, landscape, landscape, 1.5, false),
            expected
        );
        assert_eq!(
            settings.automatic_angle(mode, portrait, portrait, 1.0, false),
            0.0
        );
        let to_landscape = TransformPreferences {
            auto_rotate_policy: AutoRotatePolicy::ToLandscape,
            ..settings
        };
        assert_eq!(
            to_landscape.automatic_angle(mode, portrait, portrait, 1.0, false),
            expected
        );
        assert_eq!(
            to_landscape.automatic_angle(mode, landscape, portrait, 1.0, false),
            0.0
        );
        let to_portrait = TransformPreferences {
            auto_rotate_policy: AutoRotatePolicy::ToPortrait,
            ..settings
        };
        assert_eq!(
            to_portrait.automatic_angle(mode, landscape, landscape, 1.0, false),
            expected
        );
        assert_eq!(
            to_portrait.automatic_angle(mode, portrait, landscape, 1.0, false),
            0.0
        );
    }
    assert_eq!(
        settings.automatic_angle(AutoRotate::None, portrait, landscape, 1.0, false),
        0.0
    );
}

#[test]
fn rotate_auto_forced_ignores_policy_but_respects_placeholder_gate() {
    let square = Rect::from_size(100.0, 100.0);
    let center = square.center();
    let top = Point::new(50.0, 0.0);
    let settings = TransformPreferences::default();
    let allowed = TransformPreferences {
        allow_file_content_auto_rotate: true,
        ..settings
    };
    for (mode, angle, x) in [
        (AutoRotate::ForcedLeft, -90.0, 0.0),
        (AutoRotate::ForcedRight, 90.0, 100.0),
    ] {
        assert_eq!(
            settings.automatic_angle(mode, square, square, 1.0, true),
            0.0
        );
        assert_eq!(
            settings.automatic_angle(mode, square, square, 1.0, false),
            angle
        );
        let automatic = allowed.automatic_angle(mode, square, square, 1.0, true);
        assert_eq!(automatic, angle);
        let mut transform = ViewTransform::default();
        assert_eq!(
            transform.map(center, automatic).apply(top),
            Point::new(x, 50.0)
        );
        transform.flip(FlipAxis::Horizontal, true, center, center);
        assert_eq!(
            transform.map(center, automatic).apply(top),
            Point::new(100.0 - x, 50.0)
        );
        transform.rotate(90.0, 0.0, center, center);
        assert_eq!(
            transform.map(center, automatic).apply(top),
            Point::new(50.0, 100.0 - x)
        );
    }
}

#[test]
fn rotation_rounds_the_offset_and_snaps_the_absolute_angle() {
    let center = Point::new(50.0, 50.0);
    let cursor = Point::new(40.0, 50.0);
    let mut transform = ViewTransform::default();
    transform.rotate(45.0, 0.0, center, cursor);
    assert_eq!(transform.target(center), Point::new(47.0, 57.0));
    transform.rotate(-30.0, 0.0, center, transform.target(center));
    transform.rotate(1.0, 30.0, center, transform.target(center));
    assert_eq!(transform.angle(), 60.0);

    transform.flip(FlipAxis::Horizontal, true, center, cursor);
    let defaults = TransformPreferences::default();
    let share_angle = TransformPreferences {
        keep_angle: true,
        ..defaults
    };
    let share_flip = TransformPreferences {
        keep_flip: true,
        ..share_angle
    };
    let position = transform.target(center);
    transform.change_preferences(defaults, share_angle);
    assert_eq!(transform.angle(), 0.0);
    assert!(transform.flipped(FlipAxis::Horizontal));
    transform.rotate(90.0, 0.0, center, position);
    transform.change_preferences(share_angle, share_flip);
    assert_eq!(transform.angle(), 90.0);
    assert!(!transform.flipped(FlipAxis::Horizontal));
    assert_eq!(transform.target(center), position);
}

#[test]
fn subnormal_angle_frequency_rounds_to_disabled_before_snapping() {
    let frame = Point::new(100.0, 100.0);
    let mut transform = ViewTransform::default();
    transform.rotate(45.0, 1e-308, frame, frame);
    assert_eq!(transform.angle(), 45.0);
    assert_eq!(transform.target(frame), frame);
    assert_eq!(transform.map(frame, 0.0).apply(frame), frame);
}
