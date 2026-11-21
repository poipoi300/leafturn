//! NeeView 46.3 frame auto-rotation and manual view transforms.

use std::{collections::HashMap, hash::Hash, time::Duration};

use crate::{
    book_setting::AutoRotate,
    geom::{Affine, Point, Rect},
    pan_zoom::{HorizontalOrigin, MovementConstraint, PageMoveType, VerticalOrigin, ViewOrigin},
};

/// Pivot for a manual view command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransformCenter {
    /// Centre of the viewport.
    #[default]
    View,
    /// Centre of the current frame.
    Target,
    /// Pointer position in the viewport.
    Cursor,
    /// Falls back to the viewport centre for rotation and flips.
    Auto,
}

impl TransformCenter {
    /// Resolves a pivot in physical device pixels.
    #[must_use]
    pub fn resolve(self, view: Rect, target: Point, cursor: Point) -> Point {
        match self {
            Self::View | Self::Auto => view.center(),
            Self::Target => target,
            Self::Cursor => cursor,
        }
    }
}

/// Determines when a directional auto-rotate mode applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoRotatePolicy {
    /// Match the viewing area's orientation.
    #[default]
    FitToViewArea,
    /// Turn portrait content.
    ToLandscape,
    /// Turn landscape content.
    ToPortrait,
}

/// View-level transform settings, shared by books.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformPreferences {
    /// Pivot of the rotate commands.
    pub rotate_center: TransformCenter,
    /// Pivot of the flip commands.
    pub flip_center: TransformCenter,
    /// Share the manual angle between frames.
    pub keep_angle: bool,
    /// Carry the shared manual angle into a different book.
    pub keep_angle_books: bool,
    /// Share the two flip flags between frames.
    pub keep_flip: bool,
    /// Carry the shared flip flags into a different book.
    pub keep_flip_books: bool,
    /// Rotation snap in degrees, with zero disabling it.
    pub angle_frequency: f64,
    /// Allow file, folder and archive placeholders to auto-rotate.
    pub allow_file_content_auto_rotate: bool,
    /// Refit after the navigator's quarter-turn buttons.
    pub rotate_stretch_enabled: bool,
    /// Orientation rule used by the non-forced modes.
    pub auto_rotate_policy: AutoRotatePolicy,
    /// Anchor of the zoom commands.
    pub scale_center: TransformCenter,
    /// Share the zoom between frames. Tracking the stretch is off meanwhile.
    pub keep_scale: bool,
    /// Carry the shared zoom into a different book.
    pub keep_scale_books: bool,
    /// Give each page its own zoom, angle and flips when they are not shared,
    /// and restore them when the page returns.
    pub keep_page_transform: bool,
    /// Horizontal position of a frame when it appears.
    pub view_horizontal_origin: HorizontalOrigin,
    /// Vertical position of a frame when it appears.
    pub view_vertical_origin: VerticalOrigin,
    /// A frame counts as fitting while its size over the view's does not
    /// exceed this ratio, in `[1, 2]`.
    pub view_origin_center_ratio: f64,
    /// How far content may leave the view.
    pub movement: MovementConstraint,
    /// Seconds a scroll command takes to glide.
    pub scroll_duration: f64,
    /// How a page change is presented.
    pub page_move_type: PageMoveType,
    /// Seconds a page change takes. Zero changes pages at once.
    pub page_move_duration: f64,
}

impl Default for TransformPreferences {
    fn default() -> Self {
        Self {
            rotate_center: TransformCenter::View,
            flip_center: TransformCenter::View,
            keep_angle: false,
            keep_angle_books: false,
            keep_flip: false,
            keep_flip_books: false,
            angle_frequency: 0.0,
            allow_file_content_auto_rotate: false,
            rotate_stretch_enabled: true,
            auto_rotate_policy: AutoRotatePolicy::FitToViewArea,
            scale_center: TransformCenter::View,
            keep_scale: false,
            keep_scale_books: false,
            keep_page_transform: false,
            view_horizontal_origin: HorizontalOrigin::default(),
            view_vertical_origin: VerticalOrigin::default(),
            view_origin_center_ratio: 1.0,
            movement: MovementConstraint::default(),
            scroll_duration: 0.2,
            page_move_type: PageMoveType::default(),
            page_move_duration: 0.0,
        }
    }
}

impl TransformPreferences {
    /// Where a frame sits when it appears.
    #[must_use]
    pub const fn origin(self) -> ViewOrigin {
        ViewOrigin {
            horizontal: self.view_horizontal_origin,
            vertical: self.view_vertical_origin,
            center_ratio: self.view_origin_center_ratio,
        }
    }

    /// Time a scroll command glides. Reduced motion draws the result at once.
    #[must_use]
    pub fn scroll_time(self, reduced_motion: bool) -> Duration {
        seconds(self.scroll_duration, reduced_motion)
    }

    /// How a page change is presented, and for how long. A change with no
    /// duration is always immediate, and reduced motion removes the duration.
    #[must_use]
    pub fn page_move(self, reduced_motion: bool) -> (PageMoveType, Duration) {
        let time = seconds(self.page_move_duration, reduced_motion);
        let kind = if time.is_zero() {
            PageMoveType::Scroll
        } else {
            self.page_move_type
        };
        (kind, time)
    }

    /// Frame auto-rotation in clockwise degrees. Only NeeView's placeholder
    /// content reports `file_content`. A decoded still is bitmap content.
    #[must_use]
    pub fn automatic_angle(
        self,
        mode: AutoRotate,
        content: Rect,
        view: Rect,
        wide_ratio: f64,
        file_content: bool,
    ) -> f64 {
        if file_content && !self.allow_file_content_auto_rotate {
            return 0.0;
        }
        let landscape = content.width() > content.height() * wide_ratio;
        let mismatch = match self.auto_rotate_policy {
            AutoRotatePolicy::FitToViewArea => landscape != (view.width() >= view.height()),
            AutoRotatePolicy::ToLandscape => !landscape,
            AutoRotatePolicy::ToPortrait => landscape,
        };
        match mode {
            AutoRotate::ForcedLeft => -90.0,
            AutoRotate::ForcedRight => 90.0,
            AutoRotate::Left if mismatch => -90.0,
            AutoRotate::Right if mismatch => 90.0,
            _ => 0.0,
        }
    }
}

/// Axis of a flip in view coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlipAxis {
    /// Exchange left and right.
    Horizontal,
    /// Exchange top and bottom.
    Vertical,
}

/// Manual zoom, angle and flip state, plus the displacement local to this
/// frame. The zoom is relative to the frame's stretch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewTransform {
    scale: f64,
    angle: f64,
    horizontal: bool,
    vertical: bool,
    offset: Point,
}

impl Default for ViewTransform {
    fn default() -> Self {
        Self {
            scale: 1.0,
            angle: 0.0,
            horizontal: false,
            vertical: false,
            offset: Point::new(0.0, 0.0),
        }
    }
}

impl ViewTransform {
    /// Zoom relative to the frame's stretch.
    #[must_use]
    pub const fn scale(self) -> f64 {
        self.scale
    }

    /// Sets the zoom. The caller moves the frame to keep its zoom centre.
    pub fn set_scale(&mut self, scale: f64) {
        self.scale = scale;
    }

    /// Displacement from the frame's centred position.
    #[must_use]
    pub const fn offset(self) -> Point {
        self.offset
    }

    /// The same state at another displacement, for drawing mid-glide.
    #[must_use]
    pub const fn with_offset(self, offset: Point) -> Self {
        Self { offset, ..self }
    }

    /// Moves the frame by `delta`, keeping the stored displacement on whole
    /// device pixels as NeeView does, and returns whether it moved.
    pub fn shift(&mut self, delta: Point) -> bool {
        let before = self.offset;
        self.offset = Point::new(
            (before.x + delta.x).round_ties_even(),
            (before.y + delta.y).round_ties_even(),
        );
        self.offset != before
    }

    /// Clears the zoom, angle, flips and displacement.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Stored manual angle in clockwise degrees.
    #[must_use]
    pub const fn angle(self) -> f64 {
        self.angle
    }

    /// Whether the given flip is active.
    #[must_use]
    pub const fn flipped(self, axis: FlipAxis) -> bool {
        match axis {
            FlipAxis::Horizontal => self.horizontal,
            FlipAxis::Vertical => self.vertical,
        }
    }

    /// Current centre of the frame.
    #[must_use]
    pub fn target(self, frame: Point) -> Point {
        Point::new(frame.x + self.offset.x, frame.y + self.offset.y)
    }

    /// Manual rotation as a view-space operation, with NeeView's minimum
    /// command increment followed by absolute-angle snapping.
    pub fn rotate(&mut self, degrees: f64, snap: f64, frame: Point, pivot: Point) {
        // NeeView's ViewConfig uses five decimal places. Above this range
        // f64 has no fractional steps of that precision.
        let snap = if (0.0..1e11).contains(&snap) {
            (snap * 100_000.0).round_ties_even() / 100_000.0
        } else {
            snap
        };
        let delta = degrees.abs().max(snap).copysign(degrees);
        let angle = normalize(self.angle + if degrees == 0.0 { 0.0 } else { delta });
        let angle = if snap > 0.0 {
            ((angle + snap * 0.5) / snap).floor() * snap
        } else {
            angle
        };
        self.set_angle(angle, frame, pivot);
    }

    /// Navigator rotation truncates to a quarter-turn after applying the step.
    pub fn rotate_quarter(&mut self, degrees: f64, frame: Point) {
        let angle = ((normalize(self.angle + degrees) + 180.0) / 90.0).trunc() * 90.0 - 180.0;
        self.set_angle(angle, frame, self.target(frame));
    }

    fn set_angle(&mut self, angle: f64, frame: Point, pivot: Point) {
        self.move_target(frame, about(pivot, rotation(angle - self.angle)));
        self.angle = angle;
    }

    /// Change a flip about the pivot. Reflect the manual angle as well, so
    /// the command mirrors the image along the corresponding viewport axis.
    pub fn flip(&mut self, axis: FlipAxis, enabled: bool, frame: Point, pivot: Point) {
        if self.flipped(axis) == enabled {
            return;
        }
        let reflection = match axis {
            FlipAxis::Horizontal => {
                self.horizontal = enabled;
                self.angle = -normalize(self.angle);
                Affine::scale(-1.0, 1.0)
            }
            FlipAxis::Vertical => {
                self.vertical = enabled;
                self.angle = 90.0 - normalize(self.angle + 90.0);
                Affine::scale(1.0, -1.0)
            }
        };
        self.move_target(frame, about(pivot, reflection));
    }

    fn move_target(&mut self, frame: Point, map: Affine) {
        let target = map.apply(self.target(frame));
        self.offset = Point::new(
            (target.x - frame.x).round_ties_even(),
            (target.y - frame.y).round_ties_even(),
        );
    }

    /// Switching a page-sharing preference clears its corresponding state.
    pub fn change_preferences(
        &mut self,
        previous: TransformPreferences,
        next: TransformPreferences,
    ) {
        if previous.keep_scale != next.keep_scale {
            self.scale = 1.0;
        }
        if previous.keep_angle != next.keep_angle {
            self.angle = 0.0;
        }
        if previous.keep_flip != next.keep_flip {
            self.horizontal = false;
            self.vertical = false;
        }
    }

    /// Returns the frame to its normal centre without changing its orientation.
    pub fn recenter(&mut self) {
        self.offset = Point::new(0.0, 0.0);
    }

    /// Clears or carries the stored flags when changing page frames or books.
    pub fn change_frame(&mut self, preferences: TransformPreferences, new_book: bool) {
        if !preferences.keep_scale || (new_book && !preferences.keep_scale_books) {
            self.scale = 1.0;
        }
        if !preferences.keep_angle || (new_book && !preferences.keep_angle_books) {
            self.angle = 0.0;
        }
        if !preferences.keep_flip || (new_book && !preferences.keep_flip_books) {
            self.horizontal = false;
            self.vertical = false;
        }
        self.recenter();
    }

    /// View map about the original frame centre, in display coordinates.
    /// Auto-rotation is intrinsic to the frame and precedes the manual flip.
    #[must_use]
    pub fn map(self, frame: Point, automatic: f64) -> Affine {
        let sx = if self.horizontal { -1.0 } else { 1.0 };
        let sy = if self.vertical { -1.0 } else { 1.0 };
        about(
            frame,
            rotation(automatic)
                .then(Affine::scale(sx, sy))
                .then(rotation(self.angle)),
        )
        .then(Affine::translate(self.offset.x, self.offset.y))
    }
}

fn seconds(value: f64, reduced_motion: bool) -> Duration {
    if reduced_motion {
        Duration::ZERO
    } else {
        Duration::try_from_secs_f64(value).unwrap_or_default()
    }
}

/// The parts of a page's transform that retention can restore.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PageSnapshot {
    scale: f64,
    angle: f64,
    horizontal: bool,
    vertical: bool,
}

/// Per-page transforms kept while `keep_page_transform` is set, for the
/// parts that are not already shared between frames. One memory serves one
/// open book.
#[derive(Clone, Debug)]
pub struct PageMemory<K> {
    pages: HashMap<K, PageSnapshot>,
}

impl<K> Default for PageMemory<K> {
    fn default() -> Self {
        Self {
            pages: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash> PageMemory<K> {
    /// Remembers the page being left.
    pub fn leave(&mut self, page: K, transform: ViewTransform, preferences: TransformPreferences) {
        if preferences.keep_page_transform {
            self.pages.insert(
                page,
                PageSnapshot {
                    scale: transform.scale,
                    angle: transform.angle,
                    horizontal: transform.horizontal,
                    vertical: transform.vertical,
                },
            );
        }
    }

    /// Restores a returning page's own zoom, angle and flips, except for the
    /// parts shared between frames, which keep their current value. Call it
    /// after [`ViewTransform::change_frame`].
    pub fn arrive(
        &self,
        page: &K,
        transform: &mut ViewTransform,
        preferences: TransformPreferences,
    ) {
        let Some(snapshot) = self
            .pages
            .get(page)
            .filter(|_| preferences.keep_page_transform)
        else {
            return;
        };
        if !preferences.keep_scale {
            transform.scale = snapshot.scale;
        }
        if !preferences.keep_angle {
            transform.angle = snapshot.angle;
        }
        if !preferences.keep_flip {
            transform.horizontal = snapshot.horizontal;
            transform.vertical = snapshot.vertical;
        }
    }

    /// Forgets every page's own zoom, as toggling zoom sharing does.
    pub fn clear_scale(&mut self) {
        for snapshot in self.pages.values_mut() {
            snapshot.scale = 1.0;
        }
    }

    /// Forgets every page's own angle, as toggling angle sharing does.
    pub fn clear_angle(&mut self) {
        for snapshot in self.pages.values_mut() {
            snapshot.angle = 0.0;
        }
    }

    /// Forgets every page's own flips, as toggling flip sharing does.
    pub fn clear_flip(&mut self) {
        for snapshot in self.pages.values_mut() {
            snapshot.horizontal = false;
            snapshot.vertical = false;
        }
    }

    /// Forgets every page, as `ViewReset` does.
    pub fn clear(&mut self) {
        self.pages.clear();
    }
}

fn normalize(angle: f64) -> f64 {
    (angle + 180.0).rem_euclid(360.0) - 180.0
}

/// An exact cardinal rotation where possible, for consistent texel ties.
#[must_use]
pub fn rotation(degrees: f64) -> Affine {
    match degrees.rem_euclid(360.0) {
        0.0 => Affine::IDENTITY,
        90.0 => Affine {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            ..Affine::IDENTITY
        },
        180.0 => Affine::scale(-1.0, -1.0),
        270.0 => Affine {
            a: 0.0,
            b: -1.0,
            c: 1.0,
            d: 0.0,
            ..Affine::IDENTITY
        },
        _ => Affine::rotate(degrees.to_radians()),
    }
}

fn about(point: Point, map: Affine) -> Affine {
    Affine::translate(-point.x, -point.y)
        .then(map)
        .then(Affine::translate(point.x, point.y))
}
