use std::time::{Duration, Instant};

use gpui_kit::{Context, Window};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::{
    book_setting::BookSetting,
    geom::{Affine, Point, Rect},
    page_order::{PageHandle, PageRequest},
    pan_zoom::{Geometry, Glide, PanZoom, ViewContext},
    reading::Turn,
    spread::{PagePlacement, PagePortion},
    stretch::FittedPage,
    view_transform::{FlipAxis, PageMemory, TransformCenter, TransformPreferences, ViewTransform},
};
use lt_raster::compose::Filter;

use super::{LoadedFrame, ReaderOptions, ReaderView, compositor::Compositor};

/// Identity of a frame for per-page transform retention: its first page, and
/// which half of it a divided page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum FrameKey {
    Handle(PageHandle, PagePortion),
    Index(usize, PagePortion),
}

/// The frame as last placed, from which the content rectangle follows any
/// later pan or zoom without waiting for the next render.
#[derive(Clone, Copy)]
struct Placed {
    /// Bounds of the frame at the placed zoom and zero displacement.
    unmoved: Rect,
    centre: Point,
    scale: f64,
    canvas: Rect,
    /// The base scale in effect when the frame was laid out, which `unmoved`
    /// includes.
    base: f64,
}

pub(super) struct Transforms {
    pub preferences: TransformPreferences,
    pub manual: ViewTransform,
    pub book: BookSetting,
    pub filter: Filter,
    pub centres: Option<(Rect, Point)>,
    pub compositor: Compositor,
    /// Origin following, scroll lock and scroll pacing of the visible frame.
    pub pan_zoom: PanZoom,
    /// Zoom, angle and flips of pages the reader has left.
    pub memory: PageMemory<FrameKey>,
    /// Direction of the latest frame move, for the origin of the next frame.
    pub turn: Turn,
    /// Content and canvas as last placed. Commands act on this.
    pub geometry: Option<Geometry>,
    /// The canvas the last placement used, to detect a resize.
    pub canvas: Option<Rect>,
    /// How far the drawn offset lags behind the logical one after a scroll.
    pub glide: Glide,
    /// How far an incoming frame still has to slide.
    pub slide: Glide,
    /// A scroll asked for a turn that has not been published yet. Until it
    /// is, the visible frame is the one that ended, so nothing scrolls it.
    pub awaiting_turn: bool,
    /// A rotation or flip must be kept inside the view when next placed.
    snap_pending: bool,
    placed: Option<Placed>,
    epoch: Instant,
    frame_pages: Vec<(PagePlacement, Option<PageHandle>)>,
    frame_key: Option<FrameKey>,
}

impl Transforms {
    pub fn new(options: &ReaderOptions) -> Self {
        Self {
            preferences: options.transforms,
            manual: ViewTransform::default(),
            book: options.book.clone(),
            filter: Filter::Bilinear,
            centres: None,
            compositor: Compositor::default(),
            pan_zoom: PanZoom::new(&options.transforms, Duration::ZERO),
            memory: PageMemory::default(),
            turn: Turn::Next,
            geometry: None,
            canvas: None,
            glide: Glide::default(),
            slide: Glide::default(),
            awaiting_turn: false,
            snap_pending: false,
            placed: None,
            epoch: Instant::now(),
            frame_pages: Vec::new(),
            frame_key: None,
        }
    }

    /// Time since the reader opened, the clock of every glide and pause.
    pub fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// Moves the clock of every glide, slide and fade forward by `by`, so a
    /// test can stand part-way through a move.
    #[cfg(test)]
    pub fn advance(&mut self, by: Duration) {
        self.epoch = self.epoch.checked_sub(by).expect("the clock has room");
    }

    /// The frame's placements left to right, each with the listing's
    /// handle for its page, which survives a sort that moves it to another
    /// ordinal.
    pub fn frame_pages(&self) -> &[(PagePlacement, Option<PageHandle>)] {
        &self.frame_pages
    }

    /// Follows a newly published frame, returning whether it is a different
    /// frame from the visible one.
    pub fn apply_frame(&mut self, loaded: &LoadedFrame, window: &mut Window) -> bool {
        let frame_pages: Vec<_> = loaded
            .pages
            .iter()
            .map(|(placement, _)| {
                let handle = loaded
                    .listing
                    .as_ref()
                    .and_then(|listing| listing.order().request(placement.index))
                    .map(PageRequest::handle);
                (*placement, handle)
            })
            .collect();
        // Sorting changes ordinals without necessarily changing the frame.
        let same_frame = if loaded.settled_same_page
            && self.frame_pages.len() == frame_pages.len()
            && self
                .frame_pages
                .iter()
                .zip(&frame_pages)
                .all(|((old, _), (new, _))| old.portion == new.portion)
        {
            true
        } else {
            self.frame_pages.len() == frame_pages.len()
                && self.frame_pages.iter().zip(&frame_pages).all(
                    |((old, old_handle), (new, new_handle))| {
                        old.portion == new.portion
                            && match (old_handle, new_handle) {
                                (Some(old), Some(new)) => old == new,
                                (None, None) => old.index == new.index,
                                _ => false,
                            }
                    },
                )
        };
        // The first page in book order, not the leftmost on screen: a
        // right-to-left spread paints its pages in the other order.
        let key = frame_pages
            .iter()
            .min_by_key(|(placement, _)| placement.index)
            .map(|(placement, handle)| match handle {
                Some(handle) => FrameKey::Handle(*handle, placement.portion),
                None => FrameKey::Index(placement.index, placement.portion),
            });
        self.frame_pages = frame_pages;
        if !same_frame {
            let preferences = self.preferences;
            if let Some(left) = self.frame_key.take() {
                self.memory.leave(left, self.manual, preferences);
            }
            self.manual.change_frame(preferences, false);
            if let Some(key) = key {
                self.memory.arrive(&key, &mut self.manual, preferences);
            }
            self.frame_key = key;
            self.pan_zoom.begin_frame(&preferences);
            self.glide.cancel();
            self.slide.cancel();
            self.placed = None;
            self.geometry = None;
            self.canvas = None;
            self.centres = None;
            self.compositor.clear(window);
        } else {
            if loaded.settled_same_page {
                self.frame_key = key;
            }
            // A new publication can change the sampled source even when the
            // page occurrence stays the same. Keep its last presented pixels.
            self.compositor.source_changed();
        }
        !same_frame
    }

    /// Whether a glide is still moving what is drawn.
    pub fn is_gliding(&self) -> bool {
        let now = self.now();
        self.glide.is_active(now) || self.slide.is_active(now)
    }

    /// The content rectangle after the commands since the last placement.
    pub fn refresh_geometry(&mut self) {
        let (Some(placed), Some(_)) = (self.placed, self.geometry) else {
            return;
        };
        let rate = self.manual.scale() / placed.scale;
        let offset = self.manual.offset();
        let c = placed.centre;
        let about = |v: f64, c: f64| c + (v - c) * rate;
        let content = Rect::new(
            about(placed.unmoved.min.x, c.x) + offset.x,
            about(placed.unmoved.min.y, c.y) + offset.y,
            about(placed.unmoved.max.x, c.x) + offset.x,
            about(placed.unmoved.max.y, c.y) + offset.y,
        );
        self.geometry = Some(Geometry {
            content,
            view: placed.canvas,
        });
    }

    /// Lays the placed frame out at base scale `to` without waiting for the
    /// next render: its bounds scale about the frame's centre, as the page
    /// does when the stretch is applied, and the content rectangle follows.
    /// `to` is the effective base scale, 1 while the base scale is off.
    pub fn rebase(&mut self, to: f64) {
        let Some(placed) = self.placed.as_mut() else {
            return;
        };
        let rate = to / placed.base;
        if !rate.is_finite() || rate <= 0.0 {
            return;
        }
        let c = placed.centre;
        let about = |v: f64, c: f64| c + (v - c) * rate;
        placed.unmoved = Rect::new(
            about(placed.unmoved.min.x, c.x),
            about(placed.unmoved.min.y, c.y),
            about(placed.unmoved.max.x, c.x),
            about(placed.unmoved.max.y, c.y),
        );
        placed.base = to;
        self.refresh_geometry();
    }

    /// Places the frame in the canvas: follows the origin while the frame is
    /// anchored, keeps a resized frame in view, records the geometry commands
    /// act on, and returns the map to draw, which lags behind the logical
    /// offset while a glide runs.
    pub fn place(
        &mut self,
        centre: Point,
        automatic: f64,
        canvas: Rect,
        base: f64,
        fits: [Option<FittedPage>; 2],
    ) -> Affine {
        let preferences = self.preferences;
        let order = self.book.read_order;
        let flat = self
            .manual
            .with_offset(Point::default())
            .map(centre, automatic);
        let unmoved = fits
            .into_iter()
            .flatten()
            .map(|fitted| flat.map_rect_bounds(&fitted.destination))
            .reduce(|left, right| left.union(&right))
            .unwrap_or(canvas);
        let geometry = |manual: &ViewTransform| {
            let offset = manual.offset();
            Geometry {
                content: unmoved.translate(offset.x, offset.y),
                view: canvas,
            }
        };
        self.placed = Some(Placed {
            unmoved,
            centre,
            scale: self.manual.scale(),
            canvas,
            base,
        });
        let context = ViewContext {
            preferences: &preferences,
            order,
            geometry: geometry(&self.manual),
        };
        if self.pan_zoom.settle(context, self.turn, &mut self.manual) {
            self.glide.cancel();
        }
        if std::mem::take(&mut self.snap_pending) {
            let context = ViewContext {
                geometry: geometry(&self.manual),
                ..context
            };
            self.pan_zoom.snap(context, &mut self.manual);
        }
        let resized = self.canvas.replace(canvas).is_some_and(|old| old != canvas);
        let snapped = resized && {
            let moved = geometry(&self.manual);
            self.pan_zoom.resized(&mut self.manual, moved)
        };
        if snapped {
            self.glide.cancel();
        }
        self.geometry = (!self.awaiting_turn).then(|| geometry(&self.manual));
        let now = self.now();
        let (lag, slide) = (self.glide.residual(now), self.slide.residual(now));
        let offset = self.manual.offset();
        self.manual
            .with_offset(Point::new(
                offset.x - lag.x - slide.x,
                offset.y - lag.y - slide.y,
            ))
            .map(centre, automatic)
    }

    /// A reset replaces a Snap that a rotation or flip left to the next
    /// placement, as upstream adjusts at the flip and clears afterwards.
    pub fn discard_pending_snap(&mut self) {
        self.snap_pending = false;
    }

    /// A rotation or flip moved the frame. Fitting again follows the origin,
    /// and anything else leaves the frame where the pivot put it.
    pub fn turned(&mut self, refit: bool) {
        self.glide.cancel();
        self.snap_pending = true;
        self.pan_zoom.unlock();
        if refit {
            self.manual.recenter();
            self.pan_zoom.reanchor();
        } else {
            self.pan_zoom.detach();
        }
    }

    fn pivot(&self, which: TransformCenter, view: Rect, frame: Point, window: &Window) -> Point {
        let to_device = |v| f64::from(f32::from(v)) * f64::from(window.scale_factor());
        let mouse = window.mouse_position();
        let cursor = Point::new(to_device(mouse.x), to_device(mouse.y));
        which.resolve(view, self.manual.target(frame), cursor)
    }
}

impl ReaderView {
    /// Active book settings after the reader's page mode and sorting commands.
    #[must_use]
    pub fn book_setting(&self) -> &BookSetting {
        &self.transforms.book
    }

    /// The zoom, angle, flips and pan the reader's view commands have set,
    /// relative to the page's stretch.
    #[must_use]
    pub const fn view_transform(&self) -> ViewTransform {
        self.transforms.manual
    }

    /// Releases the outgoing book's atlas images and returns its settings and
    /// manual state for the replacement reader in the same window.
    pub fn release_book(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (BookSetting, ViewTransform) {
        let id = window.window_handle().window_id().as_u64();
        self.loupe.exit();
        self.pinch.reset();
        self.stop_slideshow_for_close();
        #[cfg(any(target_os = "linux", test))]
        self.detach_scripts();
        self.clear_overlap_cue();
        self.release_strip_pages(window, cx);
        self.transforms.compositor.clear(window);
        self.fade = None;
        self.clear_outgoing(window, cx);
        for page in self.visible.drain(..).flatten() {
            page.model.update(cx, |model, _| {
                model.release_window(id);
                model.pause_tiles();
            });
            page.atlas.borrow_mut().release(window);
        }
        self.thumbnails.follow(None, window);
        // A repeated canvas tile belongs to this window's atlas.
        self.appearance.tiles.release(window);
        (self.transforms.book.clone(), self.transforms.manual)
    }

    /// Carries the outgoing manual transform according to the book retention
    /// settings of this reader.
    pub fn inherit_book_transform(&mut self, mut previous: ViewTransform) {
        previous.change_frame(self.transforms.preferences, true);
        self.transforms.manual = previous;
    }

    /// Applies a registered rotate or flip invocation to the visible frame.
    pub fn dispatch_transform(
        &mut self,
        command: Invocation,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.pause_slideshow_on_interaction(window, cx);
        self.clear_overlap_cue();
        let transforms = &mut self.transforms;
        let Some((view, frame)) = transforms.centres else {
            return false;
        };
        let preferences = transforms.preferences;
        match command.id() {
            CommandId::RotateLeft | CommandId::RotateRight => {
                let Some(Argument::Rotate { degrees, stretch }) = command.argument() else {
                    unreachable!("rotate invocations have a default angle");
                };
                let pivot = transforms.pivot(preferences.rotate_center, view, frame, window);
                let sign = if command.id() == CommandId::RotateLeft {
                    -1.0
                } else {
                    1.0
                };
                transforms.manual.rotate(
                    sign * f64::from(degrees.clamp(0, 180)),
                    preferences.angle_frequency,
                    frame,
                    pivot,
                );
                transforms.turned(stretch);
                if stretch {
                    self.sizing.refit_requested = true;
                }
            }
            CommandId::FlipHorizontal | CommandId::FlipVertical => {
                let Some(Argument::Toggle(mode)) = command.argument() else {
                    unreachable!("flip invocations take a toggle mode");
                };
                let axis = if command.id() == CommandId::FlipHorizontal {
                    FlipAxis::Horizontal
                } else {
                    FlipAxis::Vertical
                };
                let enabled = match mode {
                    ToggleMode::Toggle => !transforms.manual.flipped(axis),
                    ToggleMode::On => true,
                    ToggleMode::Off => false,
                };
                let pivot = transforms.pivot(preferences.flip_center, view, frame, window);
                let changed = enabled != transforms.manual.flipped(axis);
                transforms.manual.flip(axis, enabled, frame, pivot);
                if changed {
                    transforms.turned(false);
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Updates the active view preferences. Changes to sharing clear the
    /// corresponding manual state, as when toggling those settings upstream.
    pub fn set_transform_preferences(
        &mut self,
        preferences: TransformPreferences,
        cx: &mut Context<Self>,
    ) {
        self.pinch.cancel();
        let transforms = &mut self.transforms;
        let previous = transforms.preferences;
        transforms.manual.change_preferences(previous, preferences);
        if previous.keep_scale != preferences.keep_scale {
            transforms.memory.clear_scale();
        }
        if previous.keep_angle != preferences.keep_angle {
            transforms.memory.clear_angle();
        }
        if previous.keep_flip != preferences.keep_flip {
            transforms.memory.clear_flip();
        }
        transforms.preferences = preferences;
        cx.notify();
    }

    /// The two transform keys that have no roster command, and so no entry in
    /// the keymap: a quarter turn, which NeeView's navigator makes with a
    /// shifted bracket, and the switch between nearest-neighbour and bilinear
    /// sampling, which has two keys. The keymap has already declined the key. Every roster command
    /// runs from the keymap alone.
    pub(super) fn transform_key(
        &mut self,
        key: &str,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // The window system names a shifted bracket by the brace on one
        // platform and by the bracket with Shift held on another.
        let step = match (key, shift) {
            ("{", _) | ("[", true) => -90.0,
            ("}", _) | ("]", true) => 90.0,
            // N, and Shift+S for the schemes that give N to something else. A
            // bound key belongs to its command, even when that ran nowhere.
            ("n", false) | ("s", true)
                if self.input.keymap().lookup(&sampling_key(shift)).is_some() =>
            {
                return false;
            }
            ("n", false) | ("s", true) => {
                self.transforms.filter = if self.transforms.filter == Filter::Nearest {
                    Filter::Bilinear
                } else {
                    Filter::Nearest
                };
                cx.notify();
                return true;
            }
            _ => return false,
        };
        let Some((_, frame)) = self.transforms.centres else {
            return false;
        };
        self.pinch.cancel();
        // The turn ends a drag that is moving the view, keeping its work, so a
        // later update or Escape cannot put the old angle back over it.
        if self.input.end_drag(lt_input::DragCancel::Command) {
            self.flush_drag_events(window, cx);
        }
        self.transforms.manual.rotate_quarter(step, frame);
        let stretch = self.transforms.preferences.rotate_stretch_enabled;
        self.transforms.turned(stretch);
        if stretch {
            self.sizing.refit_requested = true;
        }
        cx.notify();
        true
    }
}

/// The sampling switch's key as a trigger: Shift+S, or N.
fn sampling_key(shift: bool) -> lt_input::Trigger {
    if shift { "Shift+S" } else { "N" }
        .parse()
        .expect("the sampling keys are keys")
}
