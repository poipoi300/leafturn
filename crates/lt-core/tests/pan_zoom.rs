//! Source-derived expectations for panning, zooming and scroll-then-turn.
//!
//! Numbers follow NeeView 46.3's `ViewTransformControl`, `NScroll`,
//! `FramePointMath`, `ScrollAreaLimit`, `ScrollLock` and `DragTransform`.

use std::time::Duration;

use lt_core::{
    book_setting::ReadOrder,
    geom::{Point, Rect},
    pan_zoom::{
        Align, Alignment, Direction, Geometry, Glide, HorizontalOrigin, LineBreakStop,
        MovementConstraint, PageMoveType, PanZoom, ScrollLock, ScrollOutcome, ScrollPageParams,
        ScrollPattern, VerticalOrigin, ViewContext, ViewOrigin, WheelNotches, ZOOM_LIMITS, Zoom,
        align_shift, limit_content_move, n_scroll, snap_into_view, zoom_scale,
    },
    reading::{PageCursor, Turn},
    stretch::{StretchMode, StretchPolicy},
    view_transform::{PageMemory, TransformCenter, TransformPreferences, ViewTransform},
};

const VIEW: Rect = Rect::new(0.0, 0.0, 200.0, 100.0);

/// One frame in a view, drawn the way the reader places it: centred at the
/// view's centre, then zoomed and displaced.
struct Rig {
    preferences: TransformPreferences,
    order: ReadOrder,
    base: (f64, f64),
    transform: ViewTransform,
    state: PanZoom,
}

impl Rig {
    fn new(preferences: TransformPreferences, order: ReadOrder, base: (f64, f64)) -> Self {
        let mut rig = Self {
            preferences,
            order,
            base,
            transform: ViewTransform::default(),
            state: PanZoom::new(&preferences, Duration::ZERO),
        };
        rig.settle(Turn::Next);
        rig
    }

    fn geometry(&self) -> Geometry {
        geometry(VIEW, self.base, &self.transform)
    }

    fn settle(&mut self, turn: Turn) -> bool {
        let preferences = self.preferences;
        let context = ViewContext {
            preferences: &preferences,
            order: self.order,
            geometry: self.geometry(),
        };
        self.state.settle(context, turn, &mut self.transform)
    }

    fn pan(&mut self, direction: Direction, cross: bool) -> bool {
        let preferences = self.preferences;
        let context = ViewContext {
            preferences: &preferences,
            order: self.order,
            geometry: self.geometry(),
        };
        self.state
            .pan(context, &mut self.transform, direction, 0.25, cross)
    }

    fn drag(&mut self, delta: Point, remainder: &mut Point) -> bool {
        let geometry = self.geometry();
        self.state.drag(
            ViewContext {
                preferences: &self.preferences,
                order: self.order,
                geometry,
            },
            &mut self.transform,
            delta,
            remainder,
        )
    }

    fn zoom(&mut self, pointer: Point, zoom_in: bool) -> bool {
        let preferences = self.preferences;
        let context = ViewContext {
            preferences: &preferences,
            order: self.order,
            geometry: self.geometry(),
        };
        self.state.zoom(
            context,
            &mut self.transform,
            pointer,
            Zoom {
                fraction: 0.2,
                snap: true,
                zoom_in,
            },
        )
    }

    fn scroll(&mut self, turn: Turn, params: &ScrollPageParams, now: Duration) -> ScrollOutcome {
        let preferences = self.preferences;
        let context = ViewContext {
            preferences: &preferences,
            order: self.order,
            geometry: self.geometry(),
        };
        self.state
            .scroll_page(context, &mut self.transform, turn, params, now)
    }
}

fn geometry(view: Rect, base: (f64, f64), transform: &ViewTransform) -> Geometry {
    let (w, h) = (base.0 * transform.scale(), base.1 * transform.scale());
    let centre = view.center();
    let offset = transform.offset();
    let (x, y) = (centre.x + offset.x, centre.y + offset.y);
    Geometry {
        content: Rect::new(x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0),
        view,
    }
}

fn preferences(origin: ViewOrigin, movement: MovementConstraint) -> TransformPreferences {
    TransformPreferences {
        view_horizontal_origin: origin.horizontal,
        view_vertical_origin: origin.vertical,
        view_origin_center_ratio: origin.center_ratio,
        movement,
        ..TransformPreferences::default()
    }
}

#[test]
fn drag_keeps_the_frame_anchored_when_locked_and_discards_snapped_motion() {
    let mut remainder = Point::default();
    let mut fitted = Rig::new(
        TransformPreferences::default(),
        ReadOrder::LeftToRight,
        (200.0, 100.0),
    );
    assert!(!fitted.drag(Point::new(1.75, 0.75), &mut remainder));
    assert!(fitted.state.anchored());
    assert_eq!(remainder, Point::default());

    let mut snapped = Rig::new(
        preferences(ViewOrigin::default(), MovementConstraint::Snap),
        ReadOrder::LeftToRight,
        (100.0, 50.0),
    );
    assert!(snapped.zoom(VIEW.center(), true));
    assert_eq!(snapped.state.lock().locked(), (false, false));
    let before = snapped.transform.offset();
    for delta in [Point::new(0.75, -0.75), Point::new(2.75, -2.75)] {
        assert!(!snapped.drag(delta, &mut remainder));
        assert_eq!(snapped.transform.offset(), before);
        assert_eq!(remainder, Point::default());
    }
}

#[test]
fn zoom_and_pan_keep_configured_anchor_and_bounds() {
    use Align::{Center, Max, Min};
    use ReadOrder::{LeftToRight, RightToLeft};

    // Origins. A frame wider than the view starts at the edge the reader
    // approaches from, which depends on the book direction and the turn.
    let default = TransformPreferences::default();
    for (order, turn, left) in [
        (RightToLeft, Turn::Next, -200.0),
        (RightToLeft, Turn::Previous, 0.0),
        (LeftToRight, Turn::Next, 0.0),
        (LeftToRight, Turn::Previous, -200.0),
    ] {
        let mut rig = Rig::new(default, order, (400.0, 100.0));
        rig.state.begin_frame(&default);
        rig.transform.clear();
        assert!(rig.settle(turn));
        assert_eq!(rig.geometry().content.min.x, left, "{order:?} {turn:?}");
        assert_eq!(
            rig.geometry().content.min.y,
            0.0,
            "fits vertically: centred"
        );
    }
    // Taller than the view: top when moving forward, bottom going back.
    for (turn, top) in [(Turn::Next, 0.0), (Turn::Previous, -200.0)] {
        let mut rig = Rig::new(default, LeftToRight, (100.0, 300.0));
        rig.state.begin_frame(&default);
        rig.transform.clear();
        rig.settle(turn);
        assert_eq!(rig.geometry().content.min.y, top);
    }
    // Explicit and binding-dependent origins.
    let horizontal = |origin, order| {
        let preferences = preferences(
            ViewOrigin {
                horizontal: origin,
                ..ViewOrigin::default()
            },
            MovementConstraint::default(),
        );
        let rig = Rig::new(preferences, order, (100.0, 50.0));
        rig.geometry().content.min.x
    };
    // A frame half the view's width: centred = 50, left = 0, right = 100.
    assert_eq!(horizontal(HorizontalOrigin::Center, LeftToRight), 50.0);
    assert_eq!(horizontal(HorizontalOrigin::Left, LeftToRight), 0.0);
    assert_eq!(horizontal(HorizontalOrigin::Right, LeftToRight), 100.0);
    assert_eq!(
        horizontal(HorizontalOrigin::BindingDirectionDependent, LeftToRight),
        0.0
    );
    assert_eq!(
        horizontal(HorizontalOrigin::BindingDirectionDependent, RightToLeft),
        100.0
    );
    assert_eq!(
        horizontal(HorizontalOrigin::DirectionDependent, LeftToRight),
        0.0
    );
    assert_eq!(
        horizontal(HorizontalOrigin::DirectionDependent, RightToLeft),
        100.0
    );
    for origin in [
        HorizontalOrigin::CenterOrLeft,
        HorizontalOrigin::CenterOrRight,
        HorizontalOrigin::CenterOrDirectionDependent,
        HorizontalOrigin::CenterOrBindingDirectionDependent,
    ] {
        assert!(origin.is_center());
        assert_eq!(horizontal(origin, LeftToRight), 50.0, "{origin:?} fits");
    }
    assert!(!HorizontalOrigin::Left.is_center());
    let vertical = |origin| {
        let preferences = preferences(
            ViewOrigin {
                vertical: origin,
                ..ViewOrigin::default()
            },
            MovementConstraint::default(),
        );
        Rig::new(preferences, LeftToRight, (100.0, 50.0))
            .geometry()
            .content
            .min
            .y
    };
    // A frame half the view's height: centred = 25, top = 0, bottom = 50.
    assert_eq!(vertical(VerticalOrigin::Center), 25.0);
    assert_eq!(vertical(VerticalOrigin::Top), 0.0);
    assert_eq!(vertical(VerticalOrigin::Bottom), 50.0);
    assert_eq!(vertical(VerticalOrigin::DirectionDependent), 0.0);
    assert_eq!(vertical(VerticalOrigin::CenterOrTop), 25.0);
    assert_eq!(vertical(VerticalOrigin::CenterOrBottom), 25.0);
    assert!(VerticalOrigin::CenterOrBottom.is_center());
    assert!(!VerticalOrigin::Bottom.is_center());
    // The ratio widens what counts as fitting: 250 of 200 is not centred
    // at 1.0 but is at 1.5.
    let wide = |ratio| {
        let preferences = preferences(
            ViewOrigin {
                horizontal: HorizontalOrigin::CenterOrLeft,
                center_ratio: ratio,
                ..ViewOrigin::default()
            },
            MovementConstraint::default(),
        );
        Rig::new(preferences, LeftToRight, (250.0, 50.0))
            .geometry()
            .content
            .min
            .x
    };
    assert_eq!(wide(1.0), 0.0);
    assert_eq!(wide(1.5), -25.0);
    // The view-sized frame counts as fitting.
    let exact = Rig::new(default, RightToLeft, (200.0, 100.0));
    assert_eq!(exact.transform.offset(), Point::new(0.0, 0.0));
    let alignment = ViewOrigin::default().alignment(VIEW, VIEW, RightToLeft, Turn::Previous);
    assert_eq!(
        alignment,
        Alignment {
            horizontal: Center,
            vertical: Center
        }
    );
    assert_eq!(
        align_shift(
            Rect::new(10.0, 10.0, 60.0, 40.0),
            VIEW,
            Alignment {
                horizontal: Max,
                vertical: Min
            },
        ),
        Point::new(140.0, -10.0)
    );
    assert_eq!(
        align_shift(
            Rect::new(10.0, 10.0, 60.0, 40.0),
            VIEW,
            Alignment {
                horizontal: Min,
                vertical: Center
            },
        ),
        Point::new(-10.0, 25.0)
    );

    // The frame follows its origin until it is moved, including when the
    // view changes size.
    let mut rig = Rig::new(default, RightToLeft, (400.0, 300.0));
    assert!(rig.state.anchored());
    assert_eq!(rig.transform.offset(), Point::new(-100.0, 100.0));
    assert!(!rig.settle(Turn::Next), "already at the origin");
    assert!(rig.pan(Direction::Left, true));
    assert!(!rig.state.anchored());
    assert!(!rig.settle(Turn::Next), "a moved frame stays where it is");

    // Pans. Content moves with the pan, a quarter of the view per step,
    // and stops flush with the view's edge.
    let mut rig = Rig::new(default, RightToLeft, (400.0, 300.0));
    assert_eq!(rig.geometry().content, Rect::new(-200.0, 0.0, 200.0, 300.0));
    for step in 1..=4 {
        assert!(rig.pan(Direction::Left, false), "step {step}");
        assert_eq!(
            rig.geometry().content.min.x,
            -200.0 + 50.0 * f64::from(step)
        );
    }
    assert_eq!(rig.geometry().content.min.x, 0.0);
    let before = rig.transform.offset();
    assert!(!rig.pan(Direction::Left, false), "the edge blocks the pan");
    assert_eq!(rig.transform.offset(), before);
    // Cross-scrolling carries the blocked pan onto the other axis, in the
    // reading direction: a right-to-left book moves up.
    assert!(rig.pan(Direction::Left, true));
    assert_eq!(rig.geometry().content.min.y, -25.0);
    // Left to right moves down, which the top edge blocks.
    let mut ltr = Rig::new(default, LeftToRight, (400.0, 300.0));
    assert!(!ltr.pan(Direction::Left, true));
    assert!(ltr.pan(Direction::Down, true));
    assert_eq!(ltr.geometry().content.min.y, -25.0);
    // Down at the bottom moves across: left to right goes left.
    for _ in 0..7 {
        ltr.pan(Direction::Down, false);
    }
    assert_eq!(ltr.geometry().content.max.y, 100.0);
    assert!(ltr.pan(Direction::Down, true));
    assert_eq!(ltr.geometry().content.min.x, -50.0);
    // Up and right mirror down and left.
    assert!(ltr.pan(Direction::Up, true));
    assert_eq!(ltr.geometry().content.max.y, 125.0);
    for _ in 0..8 {
        ltr.pan(Direction::Up, false);
    }
    assert_eq!(ltr.geometry().content.min.y, 0.0);
    assert!(ltr.pan(Direction::Up, true));
    assert_eq!(ltr.geometry().content.min.x, 0.0);
    for _ in 0..8 {
        ltr.pan(Direction::Right, false);
    }
    assert_eq!(ltr.geometry().content.max.x, 200.0);
    assert!(ltr.pan(Direction::Right, true));
    assert_eq!(ltr.geometry().content.min.y, -25.0);

    // A frame that fits the view stays locked until it is zoomed.
    let mut fit = Rig::new(default, RightToLeft, (200.0, 100.0));
    assert_eq!(fit.state.lock().locked(), (true, true));
    assert!(!fit.pan(Direction::Left, true));
    assert!(!fit.pan(Direction::Down, true));
    let centre = VIEW.center();
    assert!(fit.zoom(centre, true));
    assert_eq!(fit.state.lock().locked(), (false, false));
    assert_eq!(fit.transform.scale(), 1.2);
    assert!(fit.pan(Direction::Left, false));
    assert_eq!(fit.geometry().content.min.x, -20.0 + 50.0_f64.min(20.0));

    // Without a lock, content smaller than the view moves inside it.
    let limited = preferences(ViewOrigin::default(), MovementConstraint::LimitToScreen);
    let mut small = Rig::new(limited, LeftToRight, (100.0, 50.0));
    assert!(small.pan(Direction::Left, false));
    assert_eq!(small.geometry().content.min.x, 100.0);
    assert!(!small.pan(Direction::Left, false));
    // With no constraint nothing limits a pan.
    let free = preferences(ViewOrigin::default(), MovementConstraint::None);
    let mut loose = Rig::new(free, LeftToRight, (100.0, 50.0));
    for _ in 0..3 {
        assert!(loose.pan(Direction::Left, false));
    }
    assert_eq!(loose.geometry().content.min.x, 200.0);
    assert!(!MovementConstraint::None.is_limited());
    assert!(MovementConstraint::LimitToScreen.is_limited());
    assert!(!MovementConstraint::LimitToScreen.locks_at_start());
    assert!(MovementConstraint::Snap.locks_at_start());

    // Snap returns small content to its origin side after every operation.
    let snapping = preferences(
        ViewOrigin {
            horizontal: HorizontalOrigin::Left,
            vertical: VerticalOrigin::Top,
            ..ViewOrigin::default()
        },
        MovementConstraint::Snap,
    );
    let mut snap = Rig::new(snapping, LeftToRight, (100.0, 50.0));
    assert_eq!(snap.geometry().content, Rect::new(0.0, 0.0, 100.0, 50.0));
    assert!(snap.zoom(centre, true));
    assert_eq!(snap.geometry().content.min, Point::new(0.0, 0.0));
    assert_eq!(snap.transform.scale(), 1.2);
    // A pan is held where the lock allows, then re-aligned.
    assert!(!snap.pan(Direction::Left, true));
    assert_eq!(snap.geometry().content.min, Point::new(0.0, 0.0));
    // Large content stays flush with the view after the correction.
    snap.transform.set_scale(3.0);
    snap.transform.shift(Point::new(40.0, 0.0));
    assert!(snap.zoom(centre, false));
    let content = snap.geometry().content;
    assert!(content.min.x <= 0.0 && content.max.x >= 200.0);

    // A rotation or flip that left small content off its side is brought back
    // by the same correction, and only under Snap.
    let mut flipped = Rig::new(snapping, LeftToRight, (100.0, 50.0));
    flipped.transform.shift(Point::new(60.0, 20.0));
    let moved = flipped.geometry();
    let before = flipped.transform.offset();
    let loose = ViewContext {
        preferences: &default,
        order: LeftToRight,
        geometry: moved,
    };
    flipped.state.snap(loose, &mut flipped.transform);
    assert_eq!(flipped.transform.offset(), before, "not under Snap");
    let tight = ViewContext {
        preferences: &snapping,
        ..loose
    };
    flipped.state.snap(tight, &mut flipped.transform);
    assert_eq!(flipped.geometry().content.min, Point::new(0.0, 0.0));

    // Zoom anchors. Content is wider than the view and right aligned
    // (right to left, next): content spans [-200, 200] by [0, 100].
    let zoomed = |centre: TransformCenter, pointer: Point| {
        let preferences = TransformPreferences {
            scale_center: centre,
            ..default
        };
        let mut rig = Rig::new(preferences, RightToLeft, (400.0, 100.0));
        assert!(rig.zoom(pointer, true));
        assert_eq!(rig.transform.scale(), 1.2);
        rig.transform.offset()
    };
    // The origin put the content at offset (-100, 0): its centre is at
    // (0, 50). Zooming about the view centre (100, 50) moves it by
    // (0 - 100) * 0.2 = -20 further.
    assert_eq!(
        zoomed(TransformCenter::View, Point::new(0.0, 0.0)),
        Point::new(-120.0, 0.0)
    );
    // Zooming about the target leaves its centre alone.
    assert_eq!(
        zoomed(TransformCenter::Target, Point::new(0.0, 0.0)),
        Point::new(-100.0, 0.0)
    );
    // Zooming about the cursor at (10, 0): (0 - 10, 50 - 0) * 0.2.
    let cursor = zoomed(TransformCenter::Cursor, Point::new(10.0, 0.0));
    assert!((cursor.x + 102.0).abs() < 1e-9 && (cursor.y - 10.0).abs() < 1e-9);
    // Auto keeps the edge the content is aligned to: the right edge.
    assert_eq!(
        zoomed(TransformCenter::Auto, Point::new(0.0, 0.0)),
        Point::new(-140.0, 0.0)
    );
    // Auto follows the content when it has moved: panned to the left edge
    // the centre rate falls to zero and the left edge anchors the zoom.
    let auto = TransformPreferences {
        scale_center: TransformCenter::Auto,
        ..default
    };
    let mut rig = Rig::new(auto, RightToLeft, (400.0, 100.0));
    for _ in 0..4 {
        rig.pan(Direction::Left, false);
    }
    assert_eq!(rig.geometry().content.min.x, 0.0);
    assert!(rig.zoom(Point::new(0.0, 0.0), true));
    assert_eq!(rig.geometry().content.min.x, 0.0);
    // Zoom steps snap at 100% from either side, or do not.
    assert_eq!(zoom_scale(1.0, 0.2, true, true), 1.2);
    assert_eq!(zoom_scale(0.8, 0.2, true, true), 0.96);
    assert_eq!(zoom_scale(0.96, 0.2, true, true), 1.0);
    assert!((zoom_scale(0.96, 0.2, false, true) - 1.152).abs() < 1e-12);
    assert_eq!(zoom_scale(1.1, 0.2, true, false), 1.0);
    assert!((zoom_scale(1.1, 0.2, false, false) - 1.1 / 1.2).abs() < 1e-12);
    assert_eq!(zoom_scale(1.2, 0.2, true, false), 1.0);
    // The scale is bounded, and a step that cannot change it reports so.
    assert_eq!(zoom_scale(ZOOM_LIMITS.1, 0.2, false, true), ZOOM_LIMITS.1);
    assert_eq!(zoom_scale(ZOOM_LIMITS.0, 0.2, false, false), ZOOM_LIMITS.0);
    let mut limit = Rig::new(default, LeftToRight, (400.0, 100.0));
    limit.transform.set_scale(ZOOM_LIMITS.0);
    assert!(!limit.zoom(centre, false));

    // Reset clears the transform and leaves the frame centred, as a cleared
    // transform map does upstream. The lock keeps its state.
    let mut rig = Rig::new(default, RightToLeft, (400.0, 300.0));
    rig.pan(Direction::Left, true);
    rig.zoom(centre, true);
    rig.transform.rotate(90.0, 0.0, centre, centre);
    let lock = rig.state.lock();
    rig.state.reset(&mut rig.transform);
    assert_eq!(rig.transform, ViewTransform::default());
    assert!(!rig.state.anchored());
    assert_eq!(rig.state.lock(), lock);
    assert_eq!(
        rig.geometry().content,
        Rect::new(-100.0, -100.0, 300.0, 200.0)
    );
    assert!(!rig.settle(Turn::Next), "reset does not follow the origin");
    rig.state.reanchor();
    assert!(rig.settle(Turn::Next));
    assert_eq!(rig.geometry().content.min.x, -200.0);
    rig.state.detach();
    assert!(!rig.state.anchored());
    rig.state.reanchor();
    assert!(rig.state.anchored());
    rig.state.unlock();
    assert_eq!(rig.state.lock().locked(), (false, false));

    // Stored displacements stay on whole device pixels: a pan of a third of
    // a pixel moves nothing, and two of them reach one pixel together only
    // after rounding each.
    let mut pixel = ViewTransform::default();
    assert!(!pixel.shift(Point::new(0.3744, -0.3744)));
    assert_eq!(pixel.offset(), Point::new(0.0, 0.0));
    assert!(pixel.shift(Point::new(0.5, 1.5)));
    assert_eq!(pixel.offset(), Point::new(0.0, 2.0), "ties go to even");
    for _ in 0..10 {
        pixel.shift(Point::new(0.3744, 0.0));
    }
    assert_eq!(pixel.offset().x, 0.0);

    // A resize snaps a moved frame back inside; an anchored one is left to
    // the origin instead.
    let mut rig = Rig::new(default, LeftToRight, (400.0, 300.0));
    rig.pan(Direction::Down, false);
    rig.transform.shift(Point::new(150.0, 0.0));
    let outside = rig.geometry();
    assert!(rig.state.resized(&mut rig.transform, outside));
    assert_eq!(rig.geometry().content.min.x, 0.0);
    let mut anchored = Rig::new(default, LeftToRight, (400.0, 300.0));
    let geometry = anchored.geometry();
    assert!(!anchored.state.resized(&mut anchored.transform, geometry));

    // Bounds helpers on their own.
    let content = Rect::new(-50.0, -20.0, 150.0, 80.0);
    assert_eq!(
        limit_content_move(content, VIEW, Point::new(80.0, -90.0)),
        Point::new(50.0, 0.0),
        "content already above the bottom edge cannot move further up"
    );
    assert_eq!(
        limit_content_move(
            Rect::new(-50.0, -20.0, 150.0, 180.0),
            VIEW,
            Point::new(80.0, -90.0)
        ),
        Point::new(50.0, -80.0)
    );
    assert_eq!(
        snap_into_view(Rect::new(-30.0, 10.0, 130.0, 60.0), VIEW),
        Point::new(30.0, 0.0)
    );
    assert_eq!(
        snap_into_view(Rect::new(80.0, 10.0, 280.0, 60.0), VIEW),
        Point::new(-80.0, 0.0),
        "an exactly view-wide frame still fits"
    );
    assert_eq!(
        snap_into_view(Rect::new(-10.0, 10.0, 300.0, 160.0), VIEW),
        Point::new(0.0, -10.0),
        "content overflowing both sides needs no move; tall content aligns its top"
    );
    let mut lock = ScrollLock::default();
    lock.update(Rect::new(0.0, 0.0, 200.0, 100.5), VIEW);
    assert_eq!(
        lock.locked(),
        (true, true),
        "a pixel of overflow is ignored"
    );
    lock.update(Rect::new(0.0, 0.0, 200.0, 102.0), VIEW);
    assert_eq!(lock.locked(), (true, false));
    assert_eq!(lock.limit(Point::new(5.0, 6.0)), Point::new(0.0, 6.0));
    lock.set(true);
    assert_eq!(lock.locked(), (true, true));

    // Retention of zoom, angle and flips on a turn and a book switch.
    let share_scale = TransformPreferences {
        keep_scale: true,
        ..default
    };
    let mut transform = ViewTransform::default();
    transform.set_scale(2.0);
    transform.rotate(90.0, 0.0, centre, centre);
    transform.change_frame(share_scale, false);
    assert_eq!(transform.scale(), 2.0, "shared zoom survives a turn");
    assert_eq!(transform.angle(), 0.0);
    transform.change_frame(share_scale, true);
    assert_eq!(transform.scale(), 1.0, "but not a book switch");
    transform.set_scale(2.0);
    transform.change_frame(
        TransformPreferences {
            keep_scale_books: true,
            ..share_scale
        },
        true,
    );
    assert_eq!(transform.scale(), 2.0, "unless books share it");
    transform.change_preferences(share_scale, default);
    assert_eq!(transform.scale(), 1.0, "changing the setting clears it");

    let paged = TransformPreferences {
        keep_page_transform: true,
        ..default
    };
    let mut memory = PageMemory::<u32>::default();
    let mut transform = ViewTransform::default();
    transform.set_scale(2.0);
    transform.rotate(90.0, 0.0, centre, centre);
    transform.flip(
        lt_core::view_transform::FlipAxis::Horizontal,
        true,
        centre,
        centre,
    );
    let first = transform;
    memory.leave(1, transform, paged);
    transform.change_frame(paged, false);
    memory.arrive(&2, &mut transform, paged);
    assert_eq!(
        transform,
        ViewTransform::default(),
        "a new page starts fresh"
    );
    memory.leave(2, transform, paged);
    memory.arrive(&1, &mut transform, paged);
    assert_eq!(transform.scale(), first.scale());
    assert_eq!(transform.angle(), first.angle());
    assert!(transform.flipped(lt_core::view_transform::FlipAxis::Horizontal));
    // Shared parts stay shared; only the others come back.
    let shared_angle = TransformPreferences {
        keep_angle: true,
        keep_flip: true,
        ..paged
    };
    let mut current = ViewTransform::default();
    current.rotate(45.0, 0.0, centre, centre);
    memory.arrive(&1, &mut current, shared_angle);
    assert_eq!(current.angle(), 45.0);
    assert_eq!(current.scale(), 2.0);
    // Without retention a returning page is not restored, and nothing is
    // stored.
    let mut plain = PageMemory::<u32>::default();
    plain.leave(1, first, default);
    let mut fresh = ViewTransform::default();
    plain.arrive(&1, &mut fresh, default);
    assert_eq!(fresh, ViewTransform::default());
    // Toggling a sharing setting forgets that part of every page.
    let mut partial = memory.clone();
    partial.clear_scale();
    let mut restored = ViewTransform::default();
    partial.arrive(&1, &mut restored, paged);
    assert_eq!(restored.scale(), 1.0);
    assert_eq!(restored.angle(), first.angle());
    partial.clear_angle();
    partial.clear_flip();
    let mut restored = ViewTransform::default();
    partial.arrive(&1, &mut restored, paged);
    assert_eq!(restored, ViewTransform::default());
    memory.clear();
    memory.arrive(&1, &mut fresh, paged);
    assert_eq!(fresh, ViewTransform::default());
}

#[test]
fn scroll_and_page_move_durations_are_independent_and_follow_reduced_motion() {
    let defaults = TransformPreferences::default();
    assert_eq!(defaults.scroll_time(false), Duration::from_millis(200));
    assert_eq!(
        defaults.page_move(false),
        (PageMoveType::Scroll, Duration::ZERO)
    );
    let configured = TransformPreferences {
        scroll_duration: 0.0,
        page_move_duration: 0.3,
        page_move_type: PageMoveType::Fade,
        ..defaults
    };
    assert_eq!(configured.scroll_time(false), Duration::ZERO);
    assert_eq!(
        configured.page_move(false),
        (PageMoveType::Fade, Duration::from_millis(300))
    );
    let slower = TransformPreferences {
        scroll_duration: 0.9,
        ..configured
    };
    assert_eq!(slower.page_move(false), configured.page_move(false));
    assert_eq!(slower.scroll_time(false), Duration::from_millis(900));
    // A fade without a duration is not a fade.
    let instant = TransformPreferences {
        page_move_duration: 0.0,
        ..configured
    };
    assert_eq!(
        instant.page_move(false),
        (PageMoveType::Scroll, Duration::ZERO)
    );
    // Reduced motion removes both.
    assert_eq!(slower.scroll_time(true), Duration::ZERO);
    assert_eq!(
        slower.page_move(true),
        (PageMoveType::Scroll, Duration::ZERO)
    );
    for bad in [f64::NAN, -1.0, f64::INFINITY] {
        let broken = TransformPreferences {
            scroll_duration: bad,
            page_move_duration: bad,
            ..configured
        };
        assert_eq!(broken.scroll_time(false), Duration::ZERO);
        assert_eq!(broken.page_move(false).1, Duration::ZERO);
    }
}

#[test]
fn glides_ease_out_and_restart_from_the_drawn_position() {
    let ms = Duration::from_millis;
    let mut glide = Glide::default();
    assert!(!glide.is_active(ms(0)));
    glide.glide(Point::new(100.0, -40.0), ms(1000), ms(200));
    // Quadratic ease-out leaves (1 - t)² of the distance.
    assert_eq!(glide.residual(ms(1000)), Point::new(100.0, -40.0));
    assert_eq!(glide.residual(ms(1100)), Point::new(25.0, -10.0));
    assert!(glide.is_active(ms(1199)));
    assert_eq!(glide.residual(ms(1200)), Point::new(0.0, 0.0));
    assert!(!glide.is_active(ms(1200)));
    // A second scroll adds to what is still undrawn and restarts the clock.
    glide.glide(Point::new(10.0, 0.0), ms(1100), ms(200));
    assert_eq!(glide.residual(ms(1100)), Point::new(35.0, -10.0));
    // Only the horizontal target changed, so the vertical glide keeps its
    // own clock and ends on time.
    assert_eq!(glide.residual(ms(1200)), Point::new(8.75, 0.0));
    let mid = glide.residual(ms(1150));
    assert!((mid.x - 35.0 * 0.5625).abs() < 1e-9 && (mid.y + 40.0 * 0.0625).abs() < 1e-9);
    // No duration, or a cancel, draws the logical position at once.
    glide.glide(Point::new(5.0, 5.0), ms(1150), Duration::ZERO);
    assert_eq!(glide.residual(ms(1150)), Point::new(0.0, 0.0));
    glide.glide(Point::new(5.0, 5.0), ms(1150), ms(100));
    glide.cancel();
    assert!(!glide.is_active(ms(1150)));
}

#[test]
fn wheel_rotation_becomes_whole_notches_and_forgets_stale_remainders() {
    let ms = Duration::from_millis;
    let mut wheel = WheelNotches::default();
    assert_eq!(wheel.count(120, ms(5000)), 1);
    assert_eq!(wheel.count(60, ms(5100)), 0);
    assert_eq!(wheel.count(60, ms(5200)), 1);
    assert_eq!(wheel.count(-300, ms(5300)), -2);
    assert_eq!(wheel.count(-60, ms(5400)), -1, "the -60 remainder carries");
    // After a second of rest the remainder is dropped.
    assert_eq!(wheel.count(100, ms(5500)), 0);
    assert_eq!(wheel.count(100, ms(6600)), 0);
    assert_eq!(wheel.count(20, ms(6700)), 1);
    assert!(wheel.count(i32::MAX, ms(6800)) > 0);
}

fn params(pattern: ScrollPattern) -> ScrollPageParams {
    ScrollPageParams {
        pattern,
        fraction: 1.0,
        end_margin: 10.0,
        stop: Duration::ZERO,
        stop_at: LineBreakStop::Line,
    }
}

/// A book of frames read through scroll-then-turn only.
struct Book {
    rig: Rig,
    cursor: PageCursor,
    sizes: Vec<(f64, f64)>,
    now: Duration,
}

impl Book {
    fn new(order: ReadOrder, sizes: &[(f64, f64)]) -> Self {
        Self {
            rig: Rig::new(TransformPreferences::default(), order, sizes[0]),
            cursor: PageCursor::new(sizes.len().try_into().unwrap()),
            sizes: sizes.to_vec(),
            now: Duration::from_secs(10),
        }
    }

    /// Runs one command. A turn enters the neighbouring frame at its origin,
    /// as the reader does, and a turn past the book's end changes nothing.
    fn press(&mut self, turn: Turn, params: &ScrollPageParams) -> ScrollOutcome {
        self.now += Duration::from_secs(1);
        let outcome = self.rig.scroll(turn, params, self.now);
        if outcome == ScrollOutcome::Turn && self.cursor.turn(turn) {
            let preferences = self.rig.preferences;
            self.rig.base = self.sizes[self.cursor.index()];
            self.rig.transform.change_frame(preferences, false);
            self.rig.state.begin_frame(&preferences);
            self.rig.settle(turn);
        }
        outcome
    }

    fn content(&self) -> Rect {
        self.rig.geometry().content
    }
}

#[test]
fn smart_scroll_turns_only_after_reaching_the_page_edge() {
    use ReadOrder::{LeftToRight, RightToLeft};
    use ScrollOutcome::{Scrolled, Turn as Turned};

    let n_type = params(ScrollPattern::NType);
    // One oversized page, left to right. The view is 200 x 100 and the page
    // 400 x 300: two downward steps, a line break back to the top one
    // screen over, two more steps, then the turn.
    let mut book = Book::new(
        LeftToRight,
        &[(400.0, 300.0), (100.0, 100.0), (400.0, 300.0)],
    );
    assert_eq!(book.content(), Rect::new(0.0, 0.0, 400.0, 300.0));
    let mut seen = Vec::new();
    for _ in 0..5 {
        let before = book.content();
        assert_eq!(book.press(Turn::Next, &n_type), Scrolled);
        let after = book.content();
        seen.push((after.min.x - before.min.x, after.min.y - before.min.y));
        assert_eq!(book.cursor.index(), 0, "no turn while content remains");
    }
    assert_eq!(
        seen,
        [
            (0.0, -100.0),
            (0.0, -100.0),
            (-200.0, 200.0),
            (0.0, -100.0),
            (0.0, -100.0),
        ]
    );
    assert_eq!(book.content(), Rect::new(-200.0, -200.0, 200.0, 100.0));
    assert_eq!(book.press(Turn::Next, &n_type), Turned);
    assert_eq!(book.cursor.index(), 1);
    // A page that fits turns at the first step.
    assert_eq!(book.press(Turn::Next, &n_type), Turned);
    assert_eq!(book.cursor.index(), 2);
    // The last page scrolls to its end; the turn past it changes nothing.
    for _ in 0..5 {
        assert_eq!(book.press(Turn::Next, &n_type), Scrolled);
    }
    let end = book.content();
    assert_eq!(book.press(Turn::Next, &n_type), Turned);
    assert_eq!(book.cursor.index(), 2);
    assert_eq!(book.content(), end, "the last boundary keeps the view");

    // Reverse direction comes back through the page from its far corner
    // to the top left, then enters the previous page at its end.
    let mut back = Book::new(LeftToRight, &[(400.0, 300.0), (400.0, 300.0)]);
    for _ in 0..6 {
        back.press(Turn::Next, &n_type);
    }
    assert_eq!(back.cursor.index(), 1);
    assert_eq!(back.content(), Rect::new(0.0, 0.0, 400.0, 300.0));
    // Entering a frame from the front starts at its top left, so scroll
    // forward to the far corner first.
    for _ in 0..5 {
        back.press(Turn::Next, &n_type);
    }
    assert_eq!(back.content(), Rect::new(-200.0, -200.0, 200.0, 100.0));
    let mut moves = Vec::new();
    for _ in 0..5 {
        let before = back.content();
        assert_eq!(back.press(Turn::Previous, &n_type), Scrolled);
        let after = back.content();
        moves.push((after.min.x - before.min.x, after.min.y - before.min.y));
        assert_eq!(back.cursor.index(), 1);
    }
    assert_eq!(
        moves,
        [
            (0.0, 100.0),
            (0.0, 100.0),
            (200.0, -200.0),
            (0.0, 100.0),
            (0.0, 100.0),
        ]
    );
    assert_eq!(back.content(), Rect::new(0.0, 0.0, 400.0, 300.0));
    assert_eq!(back.press(Turn::Previous, &n_type), Turned);
    assert_eq!(back.cursor.index(), 0);
    // Page 0 is entered at its end: right and bottom edges flush.
    assert_eq!(back.content(), Rect::new(-200.0, -200.0, 200.0, 100.0));
    // The first boundary: scroll back to the top left, then nothing turns.
    for _ in 0..5 {
        assert_eq!(back.press(Turn::Previous, &n_type), Scrolled);
    }
    assert_eq!(back.press(Turn::Previous, &n_type), Turned);
    assert_eq!(back.cursor.index(), 0);
    assert_eq!(back.content(), Rect::new(0.0, 0.0, 400.0, 300.0));

    // Right to left sweeps the line the other way.
    let mut rtl = Book::new(RightToLeft, &[(400.0, 300.0)]);
    assert_eq!(rtl.content(), Rect::new(-200.0, 0.0, 200.0, 300.0));
    rtl.press(Turn::Next, &n_type);
    rtl.press(Turn::Next, &n_type);
    let before = rtl.content();
    assert_eq!(rtl.press(Turn::Next, &n_type), Scrolled);
    let after = rtl.content();
    assert_eq!(
        (after.min.x - before.min.x, after.min.y - before.min.y),
        (200.0, 200.0)
    );

    // A step below the fraction leaves the previous screen partly visible:
    // half a view per step gives four steps down 200 pixels of overflow.
    let half = ScrollPageParams {
        fraction: 0.5,
        ..n_type
    };
    let mut overlap = Book::new(LeftToRight, &[(200.0, 300.0), (200.0, 100.0)]);
    for _ in 0..4 {
        let before = overlap.content();
        assert_eq!(overlap.press(Turn::Next, &half), Scrolled);
        assert_eq!(overlap.content().min.y, before.min.y - 50.0);
    }
    assert_eq!(overlap.press(Turn::Next, &half), Turned);

    // The end margin forgives a few pixels: four of 104 do not scroll.
    let mut margin = Book::new(LeftToRight, &[(200.0, 104.0), (200.0, 100.0)]);
    assert_eq!(margin.press(Turn::Next, &n_type), Turned);
    assert_eq!(margin.cursor.index(), 1);
    let strict = ScrollPageParams {
        end_margin: 1.0,
        ..n_type
    };
    let mut exact = Book::new(LeftToRight, &[(200.0, 104.0), (200.0, 100.0)]);
    assert_eq!(exact.press(Turn::Next, &strict), Scrolled);
    assert_eq!(exact.content().max.y, 100.0);
    assert_eq!(exact.press(Turn::Next, &strict), Turned);

    // A facing view is one surface: both pages of the spread are crossed
    // before the turn. Two 200 x 300 pages overlap by four pixels.
    let canvas = Rect::new(0.0, 0.0, 300.0, 100.0);
    let spread = StretchPolicy {
        mode: StretchMode::ActualSize,
        ..StretchPolicy::default()
    }
    .measure(
        Rect::from_size(200.0, 300.0),
        Some(Rect::from_size(200.0, 300.0)),
        canvas,
        0.0,
        4.0,
    )
    .unwrap();
    let (left, right) = spread.place(1.0, 1.0);
    let right = right.unwrap();
    let surface = left.destination.union(&right.destination);
    assert_eq!(surface.width(), 396.0, "the overlap shortens the spread");
    let mut position = surface.translate(-surface.min.x, -surface.min.y);
    let mut steps = Vec::new();
    loop {
        let step = n_scroll(Turn::Next, LeftToRight, &n_type, position, canvas);
        if step.is_terminated() {
            break;
        }
        position = position.translate(step.delta.x, step.delta.y);
        steps.push((step.delta.x, step.delta.y, step.is_line_break()));
        assert!(steps.len() < 20);
    }
    assert_eq!(
        steps,
        [
            (0.0, -100.0, false),
            (0.0, -100.0, false),
            (-96.0, 200.0, true),
            (0.0, -100.0, false),
            (0.0, -100.0, false),
        ]
    );
    assert_eq!(position, Rect::new(-96.0, -200.0, 300.0, 100.0));

    // The other traversal patterns turn at their own ends.
    let horizontal = params(ScrollPattern::Horizontal);
    let mut book = Book::new(LeftToRight, &[(400.0, 300.0), (100.0, 100.0)]);
    assert_eq!(book.press(Turn::Next, &horizontal), Scrolled);
    assert_eq!(book.press(Turn::Next, &horizontal), Turned);
    assert_eq!(book.cursor.index(), 1);
    let vertical = params(ScrollPattern::Vertical);
    let mut book = Book::new(LeftToRight, &[(400.0, 300.0), (100.0, 100.0)]);
    assert_eq!(book.press(Turn::Next, &vertical), Scrolled);
    assert_eq!(book.press(Turn::Next, &vertical), Scrolled);
    assert_eq!(book.press(Turn::Next, &vertical), Turned);
    let diagonal = params(ScrollPattern::Diagonal);
    let step = n_scroll(
        Turn::Next,
        LeftToRight,
        &diagonal,
        Rect::new(0.0, 0.0, 400.0, 300.0),
        VIEW,
    );
    assert_eq!(step.delta, Point::new(-200.0, -100.0));
    assert!(!step.is_line_break(), "a diagonal step is never a break");
    let z_type = params(ScrollPattern::ZType);
    let mut book = Book::new(LeftToRight, &[(400.0, 300.0), (100.0, 100.0)]);
    let mut moves = Vec::new();
    while book.press(Turn::Next, &z_type) == Scrolled {
        moves.push(book.content().min);
        assert!(moves.len() < 20);
    }
    assert_eq!(
        moves,
        [
            Point::new(-200.0, 0.0),
            Point::new(0.0, -100.0),
            Point::new(-200.0, -100.0),
            Point::new(0.0, -200.0),
            Point::new(-200.0, -200.0),
        ]
    );
    // Z-type from the far corner goes back the other way, line by line.
    let step = n_scroll(
        Turn::Previous,
        LeftToRight,
        &z_type,
        Rect::new(-200.0, -200.0, 200.0, 100.0),
        VIEW,
    );
    assert_eq!(step.delta, Point::new(200.0, 0.0));
    let step = n_scroll(
        Turn::Next,
        RightToLeft,
        &z_type,
        Rect::new(-200.0, 0.0, 200.0, 300.0),
        VIEW,
    );
    assert_eq!(step.delta, Point::new(200.0, 0.0));
    let step = n_scroll(
        Turn::Next,
        RightToLeft,
        &z_type,
        Rect::new(0.0, 0.0, 400.0, 300.0),
        VIEW,
    );
    assert_eq!(
        step.delta,
        Point::new(-200.0, -100.0),
        "a right-to-left line break returns to the right edge"
    );
    // Content wider than the view with no vertical overflow scrolls a
    // vertical line break horizontally.
    let step = n_scroll(
        Turn::Next,
        LeftToRight,
        &n_type,
        Rect::new(0.0, 0.0, 400.0, 100.0),
        VIEW,
    );
    assert_eq!(step.delta, Point::new(-200.0, 0.0));
    assert!(!step.is_line_break());
    let step = n_scroll(
        Turn::Previous,
        LeftToRight,
        &z_type,
        Rect::new(-200.0, -200.0, 200.0, 100.0),
        VIEW,
    );
    assert_eq!(step.delta, Point::new(200.0, 0.0));
}

#[test]
fn held_scrolls_wait_at_line_and_page_breaks() {
    let ms = Duration::from_millis;
    let preferences = TransformPreferences::default();
    for (stop_at, line_break_waits) in [(LineBreakStop::Line, true), (LineBreakStop::Page, false)] {
        let held = ScrollPageParams {
            stop: ms(300),
            stop_at,
            ..params(ScrollPattern::NType)
        };
        let mut rig = Rig::new(preferences, ReadOrder::LeftToRight, (400.0, 300.0));
        let mut now = ms(10_000);
        // The first two steps are not line breaks: they never wait.
        for _ in 0..2 {
            assert_eq!(rig.scroll(Turn::Next, &held, now), ScrollOutcome::Scrolled);
            now += ms(10);
        }
        // The third jumps to the next line. Arriving 10 ms after the last
        // command it waits under Line, and goes ahead under Page.
        let outcome = rig.scroll(Turn::Next, &held, now);
        if line_break_waits {
            assert_eq!(outcome, ScrollOutcome::Held);
            // Every command restarts the pause, so a held wheel keeps waiting.
            now += ms(100);
            assert_eq!(rig.scroll(Turn::Next, &held, now), ScrollOutcome::Held);
            now += ms(300);
            assert_eq!(rig.scroll(Turn::Next, &held, now), ScrollOutcome::Scrolled);
        } else {
            assert_eq!(outcome, ScrollOutcome::Scrolled);
        }
        // Two more steps down, then the page's end: it waits under both.
        for _ in 0..2 {
            now += ms(10);
            assert_eq!(rig.scroll(Turn::Next, &held, now), ScrollOutcome::Scrolled);
        }
        now += ms(10);
        assert_eq!(rig.scroll(Turn::Next, &held, now), ScrollOutcome::Held);
        now += ms(400);
        assert_eq!(rig.scroll(Turn::Next, &held, now), ScrollOutcome::Turn);
    }
}

#[test]
fn a_frame_with_nothing_to_scroll_still_waits_between_page_breaks() {
    let ms = Duration::from_millis;
    let held = ScrollPageParams {
        stop: ms(300),
        ..params(ScrollPattern::NType)
    };
    let mut state = PanZoom::new(&TransformPreferences::default(), Duration::ZERO);
    assert_eq!(state.scroll_failed(&held, ms(10_000)), ScrollOutcome::Turn);
    assert_eq!(state.scroll_failed(&held, ms(10_042)), ScrollOutcome::Held);
    // Every command restarts the pause.
    assert_eq!(state.scroll_failed(&held, ms(10_300)), ScrollOutcome::Held);
    assert_eq!(state.scroll_failed(&held, ms(10_700)), ScrollOutcome::Turn);
    // With no pause configured nothing waits.
    let free = params(ScrollPattern::NType);
    assert_eq!(state.scroll_failed(&free, ms(10_701)), ScrollOutcome::Turn);
}

#[test]
fn zoom_and_scroll_commands_are_pure_functions_of_their_inputs() {
    // The same inputs produce the same state, so a replay reproduces a read.
    let run = || {
        let mut rig = Rig::new(
            TransformPreferences::default(),
            ReadOrder::RightToLeft,
            (400.0, 300.0),
        );
        rig.pan(Direction::Left, true);
        rig.zoom(Point::new(30.0, 20.0), true);
        rig.scroll(
            Turn::Next,
            &params(ScrollPattern::NType),
            Duration::from_secs(9),
        );
        rig.transform
    };
    assert_eq!(run(), run());
}
