use gpui_kit::{Context, Window};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::{
    book_setting::BookSetting,
    geom::{Point, Rect},
    page_order::{PageHandle, PageRequest},
    spread::PagePlacement,
    view_transform::{FlipAxis, TransformCenter, TransformPreferences, ViewTransform},
};
use lt_raster::compose::Filter;

use super::{LoadedFrame, ReaderOptions, ReaderView, compositor::Compositor};

pub(super) struct Transforms {
    pub preferences: TransformPreferences,
    pub manual: ViewTransform,
    pub book: BookSetting,
    pub filter: Filter,
    pub centres: Option<(Rect, Point)>,
    pub compositor: Compositor,
    frame_pages: Vec<(PagePlacement, Option<PageHandle>)>,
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
            frame_pages: Vec::new(),
        }
    }

    pub fn apply_frame(&mut self, loaded: &LoadedFrame, window: &mut Window) {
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
        let same_frame = self.frame_pages.len() == frame_pages.len()
            && self.frame_pages.iter().zip(&frame_pages).all(
                |((old, old_handle), (new, new_handle))| {
                    old.portion == new.portion
                        && match (old_handle, new_handle) {
                            (Some(old), Some(new)) => old == new,
                            (None, None) => old.index == new.index,
                            _ => false,
                        }
                },
            );
        self.frame_pages = frame_pages;
        if !same_frame {
            self.manual.change_frame(self.preferences, false);
            self.centres = None;
            self.compositor.clear(window);
        } else {
            // A new publication can change the sampled source even when the
            // page occurrence stays the same. Keep its last presented pixels.
            self.compositor.source_changed();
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

    /// Releases the outgoing book's atlas images and returns its settings and
    /// manual state for the replacement reader in the same window.
    pub fn release_book(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (BookSetting, ViewTransform) {
        let id = window.window_handle().window_id().as_u64();
        self.transforms.compositor.clear(window);
        for page in self.visible.drain(..).flatten() {
            page.model.update(cx, |model, _| {
                model.release_window(id);
                model.pause_tiles();
            });
            page.atlas.borrow_mut().release(window);
        }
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
                if stretch {
                    transforms.manual.recenter();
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
                transforms.manual.flip(axis, enabled, frame, pivot);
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
        let transforms = &mut self.transforms;
        transforms
            .manual
            .change_preferences(transforms.preferences, preferences);
        transforms.preferences = preferences;
        cx.notify();
    }

    pub(super) fn transform_key(
        &mut self,
        key: &str,
        shift: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let id = match key {
            "{" | "}" | "[" | "]" if shift || matches!(key, "{" | "}") => {
                let Some((_, frame)) = self.transforms.centres else {
                    return false;
                };
                let step = if matches!(key, "[" | "{") {
                    -90.0
                } else {
                    90.0
                };
                self.transforms.manual.rotate_quarter(step, frame);
                if self.transforms.preferences.rotate_stretch_enabled {
                    self.transforms.manual.recenter();
                    self.sizing.refit_requested = true;
                }
                cx.notify();
                return true;
            }
            "[" if !shift => CommandId::RotateLeft,
            "]" if !shift => CommandId::RotateRight,
            "h" if !shift => CommandId::FlipHorizontal,
            "v" if !shift => CommandId::FlipVertical,
            "n" if !shift => {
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
        self.dispatch_transform(
            id.spec()
                .invocation(None)
                .expect("transform command defaults"),
            window,
            cx,
        )
    }
}
