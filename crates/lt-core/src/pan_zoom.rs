//! Panning, zooming, view origins, movement limits and scroll-then-turn.
//!
//! Follows NeeView 46.3 (commit 686a433): `ViewTransformControl`,
//! `PageFrameBox`, `NScroll`, `FramePointMath`, `DragTransform`,
//! `ScrollAreaLimit`, `ScrollLock`, `RepeatLimiter` and `MouseWheelDelta`.
//!
//! Every length is in physical device pixels and every rectangle shares the
//! viewport's coordinates. A scroll delta is the movement of the *content*, so
//! a positive `x` shows more of the left side, exactly as upstream defines it.

use std::time::Duration;

use crate::{
    book_setting::ReadOrder,
    geom::{Point, Rect},
    reading::Turn,
    view_transform::{TransformCenter, TransformPreferences, ViewTransform},
};

/// A physical direction in the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Towards the top edge.
    Up,
    /// Towards the bottom edge.
    Down,
    /// Towards the left edge.
    Left,
    /// Towards the right edge.
    Right,
}

/// Pattern used by the scroll-then-turn command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollPattern {
    /// Traverse vertical lines.
    NType,
    /// Traverse horizontal lines.
    ZType,
    /// Traverse the viewport diagonally.
    Diagonal,
    /// Follow the vertical scroll axis.
    Vertical,
    /// Follow the horizontal scroll axis.
    Horizontal,
}

/// Where an N-type scroll may pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineBreakStop {
    /// Pause at a line break.
    Line,
    /// Pause at a page break.
    Page,
}

/// Placement along one axis, from the low edge (left or top) to the high edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// The left or top edge of the content meets the view's.
    Min,
    /// The centres meet.
    #[default]
    Center,
    /// The right or bottom edge of the content meets the view's.
    Max,
}

/// Placement on both axes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Alignment {
    /// Horizontal placement.
    pub horizontal: Align,
    /// Vertical placement.
    pub vertical: Align,
}

/// Horizontal position of a frame that has just been shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HorizontalOrigin {
    /// Centred.
    Center,
    /// Left edge.
    Left,
    /// Right edge.
    Right,
    /// The edge the reader approaches from, which depends on the turn.
    DirectionDependent,
    /// The binding side of the book.
    BindingDirectionDependent,
    /// Centred when the frame fits, otherwise left.
    CenterOrLeft,
    /// Centred when the frame fits, otherwise right.
    CenterOrRight,
    /// Centred when the frame fits, otherwise by turn direction.
    #[default]
    CenterOrDirectionDependent,
    /// Centred when the frame fits, otherwise at the binding side.
    CenterOrBindingDirectionDependent,
}

impl HorizontalOrigin {
    /// Whether a frame that fits the view is centred.
    #[must_use]
    pub const fn is_center(self) -> bool {
        matches!(
            self,
            Self::Center
                | Self::CenterOrLeft
                | Self::CenterOrRight
                | Self::CenterOrDirectionDependent
                | Self::CenterOrBindingDirectionDependent
        )
    }

    fn resolve(self, fits: bool, order: ReadOrder, turn: Turn) -> Align {
        let binding = if order == ReadOrder::LeftToRight {
            Align::Min
        } else {
            Align::Max
        };
        let reading = if order == ReadOrder::LeftToRight {
            sign(turn)
        } else {
            -sign(turn)
        };
        let direction = if reading < 0 { Align::Max } else { Align::Min };
        let centred = |otherwise| if fits { Align::Center } else { otherwise };
        match self {
            Self::Center => Align::Center,
            Self::Left => Align::Min,
            Self::Right => Align::Max,
            Self::DirectionDependent => direction,
            Self::BindingDirectionDependent => binding,
            Self::CenterOrLeft => centred(Align::Min),
            Self::CenterOrRight => centred(Align::Max),
            Self::CenterOrDirectionDependent => centred(direction),
            Self::CenterOrBindingDirectionDependent => centred(binding),
        }
    }
}

/// Vertical position of a frame that has just been shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VerticalOrigin {
    /// Centred.
    Center,
    /// Top edge.
    Top,
    /// Bottom edge.
    Bottom,
    /// The edge the reader approaches from, which depends on the turn.
    DirectionDependent,
    /// Centred when the frame fits, otherwise top.
    CenterOrTop,
    /// Centred when the frame fits, otherwise bottom.
    CenterOrBottom,
    /// Centred when the frame fits, otherwise by turn direction.
    #[default]
    CenterOrDirectionDependent,
}

impl VerticalOrigin {
    /// Whether a frame that fits the view is centred.
    #[must_use]
    pub const fn is_center(self) -> bool {
        matches!(
            self,
            Self::Center
                | Self::CenterOrTop
                | Self::CenterOrBottom
                | Self::CenterOrDirectionDependent
        )
    }

    fn resolve(self, fits: bool, turn: Turn) -> Align {
        let direction = if sign(turn) < 0 {
            Align::Max
        } else {
            Align::Min
        };
        let centred = |otherwise| if fits { Align::Center } else { otherwise };
        match self {
            Self::Center => Align::Center,
            Self::Top => Align::Min,
            Self::Bottom => Align::Max,
            Self::DirectionDependent => direction,
            Self::CenterOrTop => centred(Align::Min),
            Self::CenterOrBottom => centred(Align::Max),
            Self::CenterOrDirectionDependent => centred(direction),
        }
    }
}

fn sign(turn: Turn) -> i32 {
    match turn {
        Turn::Next => 1,
        Turn::Previous => -1,
    }
}

/// Where a frame sits when it appears (`ViewHorizontalOrigin`,
/// `ViewVerticalOrigin` and `ViewOriginCenterRatio`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewOrigin {
    /// Horizontal rule.
    pub horizontal: HorizontalOrigin,
    /// Vertical rule.
    pub vertical: VerticalOrigin,
    /// A frame counts as fitting while its size over the view's does not
    /// exceed this ratio.
    pub center_ratio: f64,
}

impl Default for ViewOrigin {
    fn default() -> Self {
        Self {
            horizontal: HorizontalOrigin::default(),
            vertical: VerticalOrigin::default(),
            center_ratio: 1.0,
        }
    }
}

impl ViewOrigin {
    /// The placement of `content` in `view` after a move in `turn`'s direction.
    #[must_use]
    pub fn alignment(self, content: Rect, view: Rect, order: ReadOrder, turn: Turn) -> Alignment {
        // The 0.01 keeps an exactly view-sized frame on the fitting side.
        let fits = |content: f64, view: f64| content / (view + 0.01) <= self.center_ratio;
        Alignment {
            horizontal: self
                .horizontal
                .resolve(fits(content.width(), view.width()), order, turn),
            vertical: self
                .vertical
                .resolve(fits(content.height(), view.height()), turn),
        }
    }
}

/// How far the content may leave the view (`MovementConstraint`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum MovementConstraint {
    /// No limits.
    None,
    /// The content stays inside the view's edges.
    LimitToScreen,
    /// Limits, and an axis stays locked until the content outgrows the view.
    #[default]
    LockUntilResized,
    /// As above, and every operation snaps the content back into the view.
    Snap,
}

impl MovementConstraint {
    /// Whether scroll commands are limited to the view.
    #[must_use]
    pub fn is_limited(self) -> bool {
        self >= Self::LimitToScreen
    }

    /// Whether a new frame starts with both axes locked.
    #[must_use]
    pub fn locks_at_start(self) -> bool {
        self >= Self::LockUntilResized
    }
}

/// How a page change is presented (`PageMoveType`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageMoveType {
    /// Slide to the new frame.
    #[default]
    Scroll,
    /// Fade to the new frame.
    Fade,
}

/// The content and view rectangles of the active frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// Bounds of the transformed frame, including its offset.
    pub content: Rect,
    /// The canvas the frame is shown in.
    pub view: Rect,
}

/// The settings and geometry a view operation reads.
#[derive(Clone, Copy, Debug)]
pub struct ViewContext<'a> {
    /// View-level preferences.
    pub preferences: &'a TransformPreferences,
    /// Reading direction of the book.
    pub order: ReadOrder,
    /// Content and view rectangles.
    pub geometry: Geometry,
}

impl Geometry {
    fn moved(self, delta: Point) -> Self {
        Self {
            content: self.content.translate(delta.x, delta.y),
            ..self
        }
    }
}

/// How much of the content lies beyond each edge of the view. The low edges
/// are non-positive and the high edges non-negative.
#[derive(Clone, Copy, Debug)]
struct Over {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Over {
    fn new(content: Rect, view: Rect) -> Self {
        let low = |content: f64, view: f64| if content < view { content - view } else { 0.0 };
        let high = |content: f64, view: f64| if content > view { content - view } else { 0.0 };
        Self {
            left: low(content.min.x, view.min.x),
            top: low(content.min.y, view.min.y),
            right: high(content.max.x, view.max.x),
            bottom: high(content.max.y, view.max.y),
        }
    }

    fn width(self) -> f64 {
        self.right - self.left
    }

    fn height(self) -> f64 {
        self.bottom - self.top
    }
}

/// Per-axis lock that holds a frame still until it outgrows the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollLock {
    x: bool,
    y: bool,
}

impl Default for ScrollLock {
    fn default() -> Self {
        Self { x: true, y: true }
    }
}

impl ScrollLock {
    /// Locks or unlocks both axes.
    pub fn set(&mut self, locked: bool) {
        self.x = locked;
        self.y = locked;
    }

    /// Unlocks both axes, as a zoom or rotation does.
    pub fn unlock(&mut self) {
        self.set(false);
    }

    /// Whether the horizontal and vertical axes are locked.
    #[must_use]
    pub const fn locked(self) -> (bool, bool) {
        (self.x, self.y)
    }

    /// Unlocks an axis once more than a pixel of content lies beyond it.
    pub fn update(&mut self, content: Rect, view: Rect) {
        const MARGIN: f64 = 1.1;
        let over = Over::new(content, view);
        if self.x && (over.left + MARGIN < 0.0 || over.right - MARGIN > 0.0) {
            self.x = false;
        }
        if self.y && (over.top + MARGIN < 0.0 || over.bottom - MARGIN > 0.0) {
            self.y = false;
        }
    }

    /// Zeroes the movement along locked axes.
    #[must_use]
    pub fn limit(self, delta: Point) -> Point {
        Point::new(
            if self.x { 0.0 } else { delta.x },
            if self.y { 0.0 } else { delta.y },
        )
    }
}

/// Clamps a content movement so the content never leaves the view. Content
/// smaller than the view may still travel anywhere inside it.
#[must_use]
pub fn limit_content_move(content: Rect, view: Rect, delta: Point) -> Point {
    let axis = |delta: f64, c0: f64, c1: f64, v0: f64, v1: f64| {
        let margin = if c1 - c0 < v1 - v0 {
            (v1 - v0) - (c1 - c0)
        } else {
            0.0
        };
        if delta < 0.0 && c1 + delta < v1 - margin {
            (v1 - margin - c1).min(0.0)
        } else if delta > 0.0 && c0 + delta > v0 + margin {
            (v0 + margin - c0).max(0.0)
        } else {
            delta
        }
    };
    Point::new(
        axis(
            delta.x,
            content.min.x,
            content.max.x,
            view.min.x,
            view.max.x,
        ),
        axis(
            delta.y,
            content.min.y,
            content.max.y,
            view.min.y,
            view.max.y,
        ),
    )
}

/// The movement that brings content back inside the view after a resize.
#[must_use]
pub fn snap_into_view(content: Rect, view: Rect) -> Point {
    let axis = |c0: f64, c1: f64, v0: f64, v1: f64| {
        let fits = c1 - c0 <= (v1 - v0) + 1.0;
        if fits {
            if c0 < v0 {
                v0 - c0
            } else if c1 > v1 {
                v1 - c1
            } else {
                0.0
            }
        } else if c0 > v0 {
            v0 - c0
        } else if c1 < v1 {
            v1 - c1
        } else {
            0.0
        }
    };
    Point::new(
        axis(content.min.x, content.max.x, view.min.x, view.max.x),
        axis(content.min.y, content.max.y, view.min.y, view.max.y),
    )
}

/// The movement that places `content` at an alignment inside `view`.
#[must_use]
pub fn align_shift(content: Rect, view: Rect, alignment: Alignment) -> Point {
    let axis = |align: Align, c0: f64, c1: f64, v0: f64, v1: f64| match align {
        Align::Min => v0 - c0,
        Align::Max => v1 - c1,
        Align::Center => 0.5 * ((v0 + v1) - (c0 + c1)),
    };
    Point::new(
        axis(
            alignment.horizontal,
            content.min.x,
            content.max.x,
            view.min.x,
            view.max.x,
        ),
        axis(
            alignment.vertical,
            content.min.y,
            content.max.y,
            view.min.y,
            view.max.y,
        ),
    )
}

/// The Snap constraint's correction: small content takes its origin
/// alignment and large content stays flush with the view.
fn snap_shift(content: Rect, view: Rect, small: Alignment) -> Point {
    let axis = |small: Align, c0: f64, c1: f64, v0: f64, v1: f64| {
        if c1 - c0 < v1 - v0 {
            match small {
                Align::Min => v0 - c0,
                Align::Max => v1 - c1,
                Align::Center => 0.5 * ((v0 + v1) - (c0 + c1)),
            }
        } else if c0 > v0 {
            v0 - c0
        } else if c1 < v1 {
            v1 - c1
        } else {
            0.0
        }
    };
    Point::new(
        axis(
            small.horizontal,
            content.min.x,
            content.max.x,
            view.min.x,
            view.max.x,
        ),
        axis(
            small.vertical,
            content.min.y,
            content.max.y,
            view.min.y,
            view.max.y,
        ),
    )
}

/// The zoom centre that follows the frame's origin (`AutoCenterContext`).
///
/// The rates are fractions of the range the content centre can travel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoCentre {
    x: f64,
    y: f64,
}

impl Default for AutoCentre {
    fn default() -> Self {
        Self { x: 0.5, y: 0.5 }
    }
}

impl AutoCentre {
    /// Starts from a frame's origin. Upstream seeds a right or bottom origin
    /// with the opposite edge on the horizontal axis only, so this follows it.
    fn reset(&mut self, alignment: Alignment) {
        self.x = match alignment.horizontal {
            Align::Max => 0.0,
            Align::Min => 1.0,
            Align::Center => 0.5,
        };
        self.y = match alignment.vertical {
            Align::Min => 0.0,
            Align::Max => 1.0,
            Align::Center => 0.5,
        };
    }

    fn point(&mut self, content: Rect, view: Rect) -> Point {
        let rate = |content: Rect, view: Rect, x: bool| {
            let (c0, c1, v0, v1) = if x {
                (content.min.x, content.max.x, view.min.x, view.max.x)
            } else {
                (content.min.y, content.max.y, view.min.y, view.max.y)
            };
            let half = 0.5 * (c1 - c0);
            let (a, b) = (v0 + half, v1 - half);
            ((b - a).abs() > 0.01).then(|| (0.5 * (c0 + c1) - a) / (b - a))
        };
        if let Some(rate) = rate(content, view, true) {
            self.x = rate;
        }
        if let Some(rate) = rate(content, view, false) {
            self.y = rate;
        }
        Point::new(
            view.min.x + view.width() * self.x,
            view.min.y + view.height() * self.y,
        )
    }
}

/// Which edge of an [`OverlapBand`] separates already-read content from newly
/// revealed content after a smart-scroll step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlapEdge {
    /// Bottom of the newly revealed region borders the top of the overlap band.
    Top,
    /// Newly revealed content lies below the bottom edge of the overlap band.
    Bottom,
    /// Newly revealed content lies to the left of the overlap band.
    Left,
    /// Newly revealed content lies to the right of the overlap band.
    Right,
}

/// The viewport region that remained visible across an N-type smart-scroll step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlapBand {
    /// Overlap rectangle in viewport device coordinates.
    pub rect: Rect,
    /// The edge of `rect` bordering the newly revealed content.
    pub frontier: OverlapEdge,
}

/// The step of a scroll-then-turn command.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollStep {
    /// Movement of the content. Zero means the frame's end was reached.
    pub delta: Point,
    pattern: ScrollPattern,
}

impl ScrollStep {
    /// Whether the content has nowhere left to scroll.
    #[must_use]
    pub fn is_terminated(self) -> bool {
        self.delta.x == 0.0 && self.delta.y == 0.0
    }

    /// Whether this step jumps to the start of the next line.
    #[must_use]
    pub fn is_line_break(self) -> bool {
        self.is_terminated()
            || (self.pattern != ScrollPattern::Diagonal
                && self.delta.x != 0.0
                && self.delta.y != 0.0)
    }

    /// Computes the viewport overlap band retained after applying this step to
    /// `content` inside `view`.
    ///
    /// Returns `None` when the step is terminated, jumps across a line break
    /// (both axes moved), moves at least one full viewport extent (no overlap),
    /// or has non-finite geometry.
    #[must_use]
    pub fn overlap_band(self, content: Rect, view: Rect) -> Option<OverlapBand> {
        let dx = self.delta.x;
        let dy = self.delta.y;
        if self.is_terminated()
            || !dx.is_finite()
            || !dy.is_finite()
            || !view.width().is_finite()
            || !view.height().is_finite()
            || view.is_empty()
        {
            return None;
        }
        // Only single-axis viewport advances define a linear reading overlap band.
        let frontier = match (dx == 0.0, dy == 0.0) {
            (true, false) if dy < 0.0 => OverlapEdge::Bottom,
            (true, false) => OverlapEdge::Top,
            (false, true) if dx < 0.0 => OverlapEdge::Right,
            (false, true) => OverlapEdge::Left,
            _ => return None,
        };
        let retained = view
            .intersect(&view.translate(dx, dy))
            .intersect(&content.translate(dx, dy));
        if retained.is_empty() || retained.width() < 0.5 || retained.height() < 0.5 {
            return None;
        }
        Some(OverlapBand {
            rect: retained,
            frontier,
        })
    }
}

/// The inputs of one scroll-then-turn step besides geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollPageParams {
    /// Traversal pattern.
    pub pattern: ScrollPattern,
    /// Fraction of the view per step, in `[0.1, 1]`.
    pub fraction: f64,
    /// Remaining distance, in device pixels, below which an edge is reached.
    pub end_margin: f64,
    /// Minimum time between line breaks.
    pub stop: Duration,
    /// Which breaks wait for `stop`.
    pub stop_at: LineBreakStop,
}

const SCROLL_COUNT_THRESHOLD: f64 = 0.9;

fn snap_zero(value: f64) -> f64 {
    if -1.0 < value && value < 1.0 {
        0.0
    } else {
        value
    }
}

fn snap_vector(v: Point, margin: f64) -> Point {
    if v.x * v.x + v.y * v.y < margin * margin {
        Point::new(0.0, 0.0)
    } else {
        v
    }
}

/// Splits `distance` into the fewest equal steps no longer than `step`.
fn split(distance: f64, step: f64) -> f64 {
    let n = (distance / step + SCROLL_COUNT_THRESHOLD).floor();
    if n > 1.0 { distance / n } else { distance }
}

struct Lines {
    over: Over,
    width: f64,
    height: f64,
}

impl Lines {
    fn to_top(&self, rate: f64) -> f64 {
        if self.over.top < 0.0 {
            split(self.over.top.abs(), self.height * rate)
        } else {
            0.0
        }
    }

    fn to_bottom(&self, rate: f64) -> f64 {
        if self.over.bottom > 0.0 {
            -split(self.over.bottom.abs(), self.height * rate)
        } else {
            0.0
        }
    }

    fn to_left(&self, rate: f64) -> f64 {
        if self.over.left < 0.0 {
            split(self.over.left.abs(), self.width * rate)
        } else {
            0.0
        }
    }

    fn to_right(&self, rate: f64) -> f64 {
        if self.over.right > 0.0 {
            -split(self.over.right.abs(), self.width * rate)
        } else {
            0.0
        }
    }

    fn horizontal(&self, forward: bool, rate: f64) -> f64 {
        snap_zero(if forward {
            self.to_right(rate)
        } else {
            self.to_left(rate)
        })
    }

    fn vertical(&self, next: bool, rate: f64) -> f64 {
        snap_zero(if next {
            self.to_bottom(rate)
        } else {
            self.to_top(rate)
        })
    }

    /// Starts the next horizontal line: down (or up), then back to the start.
    fn new_line_horizontal(&self, next: bool, forward: bool, rate: f64) -> Point {
        let rate_y = if self.over.width() > 0.0 { 1.0 } else { rate };
        let y = snap_zero(if next {
            self.to_bottom(rate_y)
        } else {
            self.to_top(rate_y)
        });
        let x = if y == 0.0 {
            0.0
        } else if forward {
            snap_zero(self.over.left.abs())
        } else {
            snap_zero(-self.over.right.abs())
        };
        Point::new(x, y)
    }

    /// Starts the next vertical line: across, then back to the start.
    fn new_line_vertical(&self, next: bool, forward: bool, rate: f64) -> Point {
        let rate_x = if self.over.height() > 0.0 { 1.0 } else { rate };
        let x = snap_zero(if forward {
            self.to_right(rate_x)
        } else {
            self.to_left(rate_x)
        });
        let y = if x == 0.0 {
            0.0
        } else if next {
            snap_zero(self.over.top.abs())
        } else {
            snap_zero(-self.over.bottom.abs())
        };
        Point::new(x, y)
    }
}

/// One step of NeeView's scroll traversal towards the next or previous frame.
#[must_use]
pub fn n_scroll(
    turn: Turn,
    order: ReadOrder,
    params: &ScrollPageParams,
    content: Rect,
    view: Rect,
) -> ScrollStep {
    let lines = Lines {
        over: Over::new(content, view),
        width: view.width(),
        height: view.height(),
    };
    let next = turn == Turn::Next;
    // Left to right moves a next step towards the right edge.
    let forward = next == (order == ReadOrder::LeftToRight);
    let rate = params.fraction;
    let margin = params.end_margin;
    let delta = match params.pattern {
        ScrollPattern::NType => {
            let delta = snap_vector(Point::new(0.0, lines.vertical(next, rate)), margin);
            if delta.y == 0.0 {
                snap_vector(lines.new_line_vertical(next, forward, rate), margin)
            } else {
                delta
            }
        }
        ScrollPattern::ZType => {
            let delta = snap_vector(Point::new(lines.horizontal(forward, rate), 0.0), margin);
            if delta.x == 0.0 {
                snap_vector(lines.new_line_horizontal(next, forward, rate), margin)
            } else {
                delta
            }
        }
        ScrollPattern::Diagonal => snap_vector(
            Point::new(lines.horizontal(forward, rate), lines.vertical(next, rate)),
            margin,
        ),
        ScrollPattern::Horizontal => {
            snap_vector(Point::new(lines.horizontal(forward, rate), 0.0), margin)
        }
        ScrollPattern::Vertical => snap_vector(Point::new(0.0, lines.vertical(next, rate)), margin),
    };
    ScrollStep {
        delta,
        pattern: params.pattern,
    }
}

/// Limits how fast a held scroll crosses line and page breaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepeatLimiter {
    last: Duration,
}

impl RepeatLimiter {
    /// Starts the clock at `now`.
    #[must_use]
    pub const fn new(now: Duration) -> Self {
        Self { last: now }
    }

    fn is_limited(self, now: Duration, stop: Duration) -> bool {
        !stop.is_zero() && now.saturating_sub(self.last) < stop
    }

    fn reset(&mut self, now: Duration) {
        self.last = now;
    }
}

/// Converts wheel rotation into whole notches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelNotches {
    delta: i32,
    last: Option<Duration>,
}

impl WheelNotches {
    /// Rotation that counts as one notch.
    pub const NOTCH: i32 = 120;
    const RESET: Duration = Duration::from_millis(1000);

    /// [`Self::count`] for a fractional rotation, rounded to a whole unit.
    pub fn count_scaled(&mut self, delta: f64, now: Duration) -> i32 {
        // The clamp keeps the value within `i32`, so the cast is exact.
        #[allow(clippy::cast_possible_truncation)]
        let units = delta.round().clamp(-1.0e9, 1.0e9) as i32;
        self.count(units, now)
    }

    /// Adds `delta` (positive for a wheel turned away from the user) and
    /// returns the whole notches completed, keeping the remainder. Rotation
    /// left over from more than a second ago is dropped.
    pub fn count(&mut self, delta: i32, now: Duration) -> i32 {
        if self
            .last
            .is_none_or(|last| now.saturating_sub(last) > Self::RESET)
        {
            self.delta = 0;
        }
        self.delta = self.delta.saturating_add(delta);
        let count = self.delta / Self::NOTCH;
        self.delta -= count * Self::NOTCH;
        self.last = Some(now);
        count
    }
}

/// The smallest and largest view scale. Device coordinates reach GPUI as
/// `f32`, which loses whole pixels beyond this range.
pub const ZOOM_LIMITS: (f64, f64) = (1.0 / 1024.0, 1024.0);

/// A relative zoom step. Zooming in multiplies by `1 + fraction`, and
/// zooming out divides. Crossing 100% stops there when `snap` is set.
#[must_use]
pub fn zoom_scale(start: f64, fraction: f64, snap: bool, zoom_in: bool) -> f64 {
    let scale = if zoom_in {
        let scale = start * (1.0 + fraction);
        if snap && start < 0.99 && scale > 0.99 {
            1.0
        } else {
            scale
        }
    } else {
        let scale = start / (1.0 + fraction);
        if snap && start > 1.01 && scale < 1.01 {
            1.0
        } else {
            scale
        }
    };
    scale.clamp(ZOOM_LIMITS.0, ZOOM_LIMITS.1)
}

/// A zoom command.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    /// Relative change in scale.
    pub fraction: f64,
    /// Stop at 100% when crossing it.
    pub snap: bool,
    /// Zoom in rather than out.
    pub zoom_in: bool,
}

/// The result of a scroll-then-turn command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollOutcome {
    /// The frame scrolled and stays current.
    Scrolled,
    /// The frame's end was reached: turn.
    Turn,
    /// A held scroll was paused at a break, so nothing happened.
    Held,
}

/// Position state of the active frame: which parts follow its origin, the
/// movement lock and the scroll pacing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanZoom {
    lock: ScrollLock,
    anchored: bool,
    alignment: Alignment,
    auto: AutoCentre,
    limiter: RepeatLimiter,
}

impl PanZoom {
    /// Starts anchored to the origin with the constraint's initial lock.
    #[must_use]
    pub fn new(preferences: &TransformPreferences, now: Duration) -> Self {
        let mut state = Self {
            lock: ScrollLock::default(),
            anchored: true,
            alignment: Alignment::default(),
            auto: AutoCentre::default(),
            limiter: RepeatLimiter::new(now),
        };
        state.begin_frame(preferences);
        state
    }

    /// A new frame is shown: follow its origin and reset the lock.
    pub fn begin_frame(&mut self, preferences: &TransformPreferences) {
        self.lock.set(preferences.movement.locks_at_start());
        self.anchored = true;
    }

    /// Whether the frame follows its origin until the user moves it.
    #[must_use]
    pub const fn anchored(&self) -> bool {
        self.anchored
    }

    /// The movement lock.
    #[must_use]
    pub const fn lock(&self) -> ScrollLock {
        self.lock
    }

    /// The view or the frame was changed by something other than a pan or
    /// zoom, so the frame no longer follows its origin.
    pub fn detach(&mut self) {
        self.anchored = false;
    }

    /// Follow the origin again, as after a refit or a reset.
    pub fn reanchor(&mut self) {
        self.anchored = true;
    }

    /// The zoom or rotation unlocked the frame.
    pub fn unlock(&mut self) {
        self.lock.unlock();
    }

    /// Places an anchored frame at its origin and returns whether it moved.
    /// `geometry.content` must include the transform's current offset.
    pub fn settle(
        &mut self,
        context: ViewContext,
        turn: Turn,
        transform: &mut ViewTransform,
    ) -> bool {
        if !self.anchored {
            return false;
        }
        let ViewContext {
            preferences,
            order,
            geometry,
        } = context;
        let alignment =
            preferences
                .origin()
                .alignment(geometry.content, geometry.view, order, turn);
        self.alignment = alignment;
        self.auto.reset(alignment);
        let shift = align_shift(geometry.content, geometry.view, alignment);
        transform.shift(shift)
    }

    /// Moves a detached frame back inside the view after the view changed.
    pub fn resized(&mut self, transform: &mut ViewTransform, geometry: Geometry) -> bool {
        !self.anchored && transform.shift(snap_into_view(geometry.content, geometry.view))
    }

    fn revise(
        &mut self,
        preferences: &TransformPreferences,
        geometry: Geometry,
        delta: Point,
    ) -> Point {
        if !preferences.movement.is_limited() {
            return delta;
        }
        self.lock.update(geometry.content, geometry.view);
        let delta = self.lock.limit(delta);
        limit_content_move(geometry.content, geometry.view, delta)
    }

    /// The Snap constraint keeps every operation's result inside the view.
    fn adjust(
        &self,
        preferences: &TransformPreferences,
        transform: &mut ViewTransform,
        geometry: Geometry,
    ) {
        if preferences.movement != MovementConstraint::Snap {
            return;
        }
        let small = Alignment {
            horizontal: if preferences.view_horizontal_origin.is_center() {
                Align::Center
            } else {
                self.alignment.horizontal
            },
            vertical: if preferences.view_vertical_origin.is_center() {
                Align::Center
            } else {
                self.alignment.vertical
            },
        };
        transform.shift(snap_shift(geometry.content, geometry.view, small));
    }

    fn move_by(
        &mut self,
        preferences: &TransformPreferences,
        transform: &mut ViewTransform,
        geometry: &mut Geometry,
        delta: Point,
    ) {
        self.anchored = false;
        let delta = self.revise(preferences, *geometry, delta);
        transform.shift(delta);
        *geometry = geometry.moved(delta);
        let before = transform.offset();
        self.adjust(preferences, transform, *geometry);
        let after = transform.offset();
        *geometry = geometry.moved(Point::new(after.x - before.x, after.y - before.y));
    }

    /// A pan command (`ViewScroll*`). With `cross`, a pan blocked on its own
    /// axis moves along the other axis instead, in reading direction.
    /// Returns whether the frame moved.
    pub fn pan(
        &mut self,
        context: ViewContext,
        transform: &mut ViewTransform,
        direction: Direction,
        fraction: f64,
        cross: bool,
    ) -> bool {
        let ViewContext {
            preferences,
            order,
            mut geometry,
        } = context;
        let (w, h) = (
            geometry.view.width() * fraction,
            geometry.view.height() * fraction,
        );
        let reading = if order == ReadOrder::LeftToRight {
            1.0
        } else {
            -1.0
        };
        let start = transform.offset();
        let (primary, secondary, horizontal) = match direction {
            Direction::Left => (Point::new(w, 0.0), Point::new(0.0, h * reading), true),
            Direction::Right => (Point::new(-w, 0.0), Point::new(0.0, -h * reading), true),
            Direction::Down => (Point::new(0.0, -h), Point::new(-w * reading, 0.0), false),
            Direction::Up => (Point::new(0.0, h), Point::new(w * reading, 0.0), false),
        };
        self.move_by(preferences, transform, &mut geometry, primary);
        let now = transform.offset();
        let blocked = if horizontal {
            now.x == start.x
        } else {
            now.y == start.y
        };
        if cross && blocked {
            self.move_by(preferences, transform, &mut geometry, secondary);
        }
        transform.offset() != start
    }

    /// Moves the frame by a pointer delta in device pixels, without
    /// cross-scroll. Carries subpixel motion until the next drag event.
    pub fn drag(
        &mut self,
        context: ViewContext,
        transform: &mut ViewTransform,
        delta: Point,
        remainder: &mut Point,
    ) -> bool {
        let ViewContext {
            preferences,
            geometry,
            ..
        } = context;
        let accumulated = Point::new(delta.x + remainder.x, delta.y + remainder.y);
        let allowed = self.revise(preferences, geometry, accumulated);
        // Round towards zero so a fractional clamp never crosses the wall.
        let whole = Point::new(allowed.x.trunc(), allowed.y.trunc());
        let before = transform.offset();
        transform.shift(whole);
        self.adjust(preferences, transform, geometry.moved(whole));
        let after = transform.offset();
        let applied = Point::new(after.x - before.x, after.y - before.y);
        let carry = |accumulated, allowed, whole, applied| {
            if accumulated == allowed && applied == whole {
                allowed - whole
            } else {
                0.0
            }
        };
        let mut next_remainder = Point::new(
            carry(accumulated.x, allowed.x, whole.x, applied.x),
            carry(accumulated.y, allowed.y, whole.y, applied.y),
        );
        // Keep a fraction only where it can become a whole step. A gap
        // smaller than one device pixel or a snap back cannot use it.
        if preferences.movement.is_limited() && next_remainder != Point::default() {
            let at = geometry.moved(applied);
            let unit = Point::new(next_remainder.x.signum(), next_remainder.y.signum());
            let mut probe_state = *self;
            let step = probe_state.revise(preferences, at, unit);
            let step = Point::new(step.x.trunc(), step.y.trunc());
            let mut probe = *transform;
            probe.shift(step);
            self.adjust(preferences, &mut probe, at.moved(step));
            if probe.offset().x - after.x != unit.x {
                next_remainder.x = 0.0;
            }
            if probe.offset().y - after.y != unit.y {
                next_remainder.y = 0.0;
            }
        }
        *remainder = next_remainder;
        let changed = after != before;
        self.anchored &= !changed;
        changed
    }

    /// Where a zoom about [`TransformCenter::Auto`] would hold the content
    /// still in `geometry`, which includes where the frame's origin left the
    /// centre on an axis that has no room to travel. Nothing changes, so the
    /// answer is the one the next [`Self::zoom`] uses.
    #[must_use]
    pub fn auto_zoom_centre(&self, geometry: Geometry) -> Point {
        let mut auto = self.auto;
        auto.point(geometry.content, geometry.view)
    }

    /// [`Self::auto_zoom_centre`], remembering the answer as [`Self::zoom`]
    /// does, for a zoom that is not one: the next zoom or auto centre on an
    /// axis with no room to travel then holds the same point.
    pub fn hold_auto_zoom_centre(&mut self, geometry: Geometry) -> Point {
        self.auto.point(geometry.content, geometry.view)
    }

    /// A zoom command. `pointer` is the cursor in view coordinates. Returns
    /// whether the scale changed.
    pub fn zoom(
        &mut self,
        context: ViewContext,
        transform: &mut ViewTransform,
        pointer: Point,
        zoom: Zoom,
    ) -> bool {
        let ViewContext {
            preferences,
            geometry,
            ..
        } = context;
        let start = transform.scale();
        let scale = zoom_scale(start, zoom.fraction, zoom.snap, zoom.zoom_in);
        if scale == start {
            return false;
        }
        let centre = match preferences.scale_center {
            TransformCenter::View => geometry.view.center(),
            TransformCenter::Target => geometry.content.center(),
            TransformCenter::Cursor => pointer,
            TransformCenter::Auto => self.auto.point(geometry.content, geometry.view),
        };
        let rate = scale / start;
        let target = geometry.content.center();
        transform.set_scale(scale);
        transform.shift(Point::new(
            (target.x - centre.x) * (rate - 1.0),
            (target.y - centre.y) * (rate - 1.0),
        ));
        self.lock.unlock();
        self.anchored = false;
        let content = Rect::new(
            centre.x + (geometry.content.min.x - centre.x) * rate,
            centre.y + (geometry.content.min.y - centre.y) * rate,
            centre.x + (geometry.content.max.x - centre.x) * rate,
            centre.y + (geometry.content.max.y - centre.y) * rate,
        );
        self.adjust(
            preferences,
            transform,
            Geometry {
                content,
                view: geometry.view,
            },
        );
        true
    }

    /// `ViewReset`: clear the zoom, angle, flips and displacement. Upstream
    /// clears its transform map and leaves the frame where a zero
    /// displacement puts it, centred, without following the origin or
    /// touching the lock.
    pub fn reset(&mut self, transform: &mut ViewTransform) {
        transform.clear();
        self.anchored = false;
    }

    /// Keeps the result of a rotation or flip inside the view under the Snap
    /// constraint, as upstream's `AdjustPosition` does after each of them.
    pub fn snap(&self, context: ViewContext, transform: &mut ViewTransform) {
        self.adjust(context.preferences, transform, context.geometry);
    }

    /// Scroll-then-turn on a frame with nothing to scroll, such as one whose
    /// pages failed to load. It ends at once, but waits for the same pause
    /// between page breaks as any frame's end does.
    pub fn scroll_failed(&mut self, params: &ScrollPageParams, now: Duration) -> ScrollOutcome {
        let limited = self.limiter.is_limited(now, params.stop);
        self.limiter.reset(now);
        if limited {
            ScrollOutcome::Held
        } else {
            ScrollOutcome::Turn
        }
    }

    /// Scroll-then-turn (`NextScrollPage` and `PrevScrollPage`).
    pub fn scroll_page(
        &mut self,
        context: ViewContext,
        transform: &mut ViewTransform,
        turn: Turn,
        params: &ScrollPageParams,
        now: Duration,
    ) -> ScrollOutcome {
        self.scroll_page_with_overlap(context, transform, turn, params, now)
            .0
    }

    /// Scroll-then-turn returning both the outcome and the overlap band
    /// retained on screen when an axial scroll step advances with overlap.
    pub fn scroll_page_with_overlap(
        &mut self,
        context: ViewContext,
        transform: &mut ViewTransform,
        turn: Turn,
        params: &ScrollPageParams,
        now: Duration,
    ) -> (ScrollOutcome, Option<OverlapBand>) {
        let ViewContext {
            order, geometry, ..
        } = context;
        let limited = self.limiter.is_limited(now, params.stop);
        self.limiter.reset(now);
        let step = n_scroll(turn, order, params, geometry.content, geometry.view);
        if step.is_line_break()
            && limited
            && (step.is_terminated() || params.stop_at == LineBreakStop::Line)
        {
            return (ScrollOutcome::Held, None);
        }
        if step.is_terminated() {
            return (ScrollOutcome::Turn, None);
        }
        let overlap = step.overlap_band(geometry.content, geometry.view);
        self.anchored = false;
        transform.shift(step.delta);
        (ScrollOutcome::Scrolled, overlap)
    }
}

/// One axis of a [`Glide`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Lane {
    residual: f64,
    start: Duration,
    length: Duration,
}

impl Lane {
    fn fraction(self, now: Duration) -> Option<f64> {
        let elapsed = now.saturating_sub(self.start);
        (elapsed < self.length).then(|| elapsed.as_secs_f64() / self.length.as_secs_f64())
    }

    fn residual(self, now: Duration) -> f64 {
        // Quadratic ease-out leaves (1 - t)² of the distance.
        self.fraction(now)
            .map_or(0.0, |t| self.residual * (1.0 - t) * (1.0 - t))
    }

    fn glide(&mut self, delta: f64, now: Duration, length: Duration) {
        if delta == 0.0 {
            return;
        }
        let lag = self.residual(now);
        *self = if length.is_zero() {
            Self::default()
        } else {
            Self {
                residual: lag + delta,
                start: now,
                length,
            }
        };
    }
}

/// A displayed position that eases towards its logical one.
///
/// A glide hides the gap between the content's logical offset, which changes
/// at once, and where it is drawn. NeeView eases quadratically out and
/// restarts from the drawn position, on the axes whose target changed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Glide {
    x: Lane,
    y: Lane,
}

impl Glide {
    /// How far the drawn position lags behind the logical one.
    #[must_use]
    pub fn residual(self, now: Duration) -> Point {
        Point::new(self.x.residual(now), self.y.residual(now))
    }

    /// Whether the drawn position still moves.
    #[must_use]
    pub fn is_active(self, now: Duration) -> bool {
        self.x.fraction(now).is_some() || self.y.fraction(now).is_some()
    }

    /// The logical position moved by `delta` at `now`. A zero `length` draws
    /// the new position at once.
    pub fn glide(&mut self, delta: Point, now: Duration, length: Duration) {
        self.x.glide(delta.x, now, length);
        self.y.glide(delta.y, now, length);
    }

    /// Draws the logical position at once.
    pub fn cancel(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod auto_centre_tests {
    use super::*;

    #[test]
    fn the_auto_centre_keeps_the_edge_an_exact_fit_axis_was_placed_at() {
        let view = Rect::new(0.0, 0.0, 400.0, 300.0);
        let preferences = TransformPreferences {
            view_horizontal_origin: HorizontalOrigin::Right,
            view_vertical_origin: VerticalOrigin::Bottom,
            ..TransformPreferences::default()
        };
        let mut pan_zoom = PanZoom::new(&preferences, Duration::ZERO);
        // As wide as the view and half as tall, so only the vertical axis can
        // travel, and the frame is placed at the origin.
        let geometry = Geometry {
            content: Rect::new(0.0, 0.0, 400.0, 150.0),
            view,
        };
        let mut transform = ViewTransform::default();
        pan_zoom.settle(
            ViewContext {
                preferences: &preferences,
                order: ReadOrder::LeftToRight,
                geometry,
            },
            Turn::Next,
            &mut transform,
        );
        let placed = Geometry {
            content: geometry
                .content
                .translate(transform.offset().x, transform.offset().y),
            view,
        };
        let before = pan_zoom;
        let centre = pan_zoom.auto_zoom_centre(placed);
        assert_eq!(pan_zoom, before, "asking changes nothing");
        // The exact-fit horizontal axis keeps its placement edge, not the middle.
        assert_ne!(centre.x, view.center().x);
        assert!((0.0..=view.max.x).contains(&centre.x));
        // The vertical axis follows the content centre's place in its range.
        let rate = (placed.content.center().y - 75.0) / (300.0 - 150.0);
        assert!((centre.y - view.height() * rate).abs() < 1e-9);
        // And a zoom holds that same point.
        let mut zoomed = ViewTransform::default();
        pan_zoom.zoom(
            ViewContext {
                preferences: &TransformPreferences {
                    scale_center: TransformCenter::Auto,
                    ..preferences
                },
                order: ReadOrder::LeftToRight,
                geometry: placed,
            },
            &mut zoomed,
            Point::default(),
            Zoom {
                fraction: 1.0,
                snap: false,
                zoom_in: true,
            },
        );
        // Doubling about `centre` moves the content centre away from it by its
        // distance to it.
        assert_eq!(
            zoomed.offset().x,
            (placed.content.center().x - centre.x).round_ties_even()
        );
    }
}

#[cfg(test)]
mod overlap_tests {
    use super::*;

    fn params(pattern: ScrollPattern, fraction: f64) -> ScrollPageParams {
        ScrollPageParams {
            pattern,
            fraction,
            end_margin: 10.0,
            stop: Duration::ZERO,
            stop_at: LineBreakStop::Line,
        }
    }

    #[test]
    fn n_type_vertical_advance_computes_exact_overlap_band_and_frontier() {
        let view = Rect::new(0.0, 0.0, 800.0, 1000.0);
        // Tall portrait page centred horizontally (width 600, height 2200).
        let content = Rect::new(100.0, 0.0, 700.0, 2200.0);
        let step = n_scroll(
            Turn::Next,
            ReadOrder::RightToLeft,
            &params(ScrollPattern::NType, 1.0),
            content,
            view,
        );
        // Remaining 1200 px split into 2 equal steps of 600 px -> 400 px overlap at top.
        assert_eq!(step.delta, Point::new(0.0, -600.0));
        let band = step.overlap_band(content, view).expect("has overlap");
        assert_eq!(band.rect, Rect::new(100.0, 0.0, 700.0, 400.0));
        assert_eq!(band.frontier, OverlapEdge::Bottom);

        // Scrolling back up from bottom produces overlap at the bottom with Top frontier.
        let scrolled = content.translate(0.0, -600.0);
        let back = n_scroll(
            Turn::Previous,
            ReadOrder::RightToLeft,
            &params(ScrollPattern::NType, 1.0),
            scrolled,
            view,
        );
        assert_eq!(back.delta, Point::new(0.0, 600.0));
        let back_band = back.overlap_band(scrolled, view).expect("has overlap");
        assert_eq!(back_band.rect, Rect::new(100.0, 600.0, 700.0, 1000.0));
        assert_eq!(back_band.frontier, OverlapEdge::Top);
    }

    #[test]
    fn horizontal_overlap_and_line_breaks_and_zero_overlap_behave_cleanly() {
        let view = Rect::new(0.0, 0.0, 800.0, 600.0);
        let wide = Rect::new(0.0, 0.0, 1400.0, 600.0);
        // Horizontal step right of -600 leaves 200 px overlap on the left.
        let right = n_scroll(
            Turn::Next,
            ReadOrder::LeftToRight,
            &params(ScrollPattern::ZType, 1.0),
            wide,
            view,
        );
        assert_eq!(right.delta, Point::new(-600.0, 0.0));
        let band = right.overlap_band(wide, view).expect("left overlap");
        assert_eq!(band.rect, Rect::new(0.0, 0.0, 200.0, 600.0));
        assert_eq!(band.frontier, OverlapEdge::Right);

        // Step left from shifted content leaves overlap on the right.
        let shifted = wide.translate(-600.0, 0.0);
        let left = n_scroll(
            Turn::Previous,
            ReadOrder::LeftToRight,
            &params(ScrollPattern::ZType, 1.0),
            shifted,
            view,
        );
        assert_eq!(left.delta, Point::new(600.0, 0.0));
        let band = left.overlap_band(shifted, view).expect("right overlap");
        assert_eq!(band.rect, Rect::new(600.0, 0.0, 800.0, 600.0));
        assert_eq!(band.frontier, OverlapEdge::Left);

        // Line break (both axes move) returns None.
        let at_bottom_right = Rect::new(-800.0, -1000.0, 800.0, 600.0);
        let line_break = n_scroll(
            Turn::Next,
            ReadOrder::RightToLeft,
            &params(ScrollPattern::NType, 0.8),
            at_bottom_right,
            view,
        );
        assert!(line_break.is_line_break());
        assert_eq!(line_break.overlap_band(at_bottom_right, view), None);

        // Full-viewport jump (delta = -height) has zero overlap -> None.
        let exact = Rect::new(0.0, 0.0, 800.0, 1200.0);
        let full = n_scroll(
            Turn::Next,
            ReadOrder::LeftToRight,
            &params(ScrollPattern::NType, 1.0),
            exact,
            view,
        );
        assert_eq!(full.delta, Point::new(0.0, -600.0));
        assert_eq!(full.overlap_band(exact, view), None);

        // PanZoom::scroll_page_with_overlap propagates the band and updates transform.
        let prefs = TransformPreferences::default();
        let mut pz = PanZoom::new(&prefs, Duration::ZERO);
        let mut transform = ViewTransform::default();
        let tall = Rect::new(0.0, 0.0, 800.0, 1000.0);
        let (outcome, band) = pz.scroll_page_with_overlap(
            ViewContext {
                preferences: &prefs,
                order: ReadOrder::LeftToRight,
                geometry: Geometry {
                    content: tall,
                    view,
                },
            },
            &mut transform,
            Turn::Next,
            &params(ScrollPattern::NType, 1.0),
            Duration::from_secs(1),
        );
        assert_eq!(outcome, ScrollOutcome::Scrolled);
        assert_eq!(
            band,
            Some(OverlapBand {
                rect: Rect::new(0.0, 0.0, 800.0, 200.0),
                frontier: OverlapEdge::Bottom,
            })
        );
    }
}
