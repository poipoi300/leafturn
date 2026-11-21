//! The reader window. Frame preparation runs on GPUI's background executor.

use std::{cell::RefCell, collections::VecDeque, num::NonZeroUsize, rc::Rc, sync::Arc};

use gpui_kit::{
    Animation, AnimationExt as _, AppContext as _, Context, ElementId, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgba,
};
use lt_command::Invocation;
use lt_core::{
    book_setting::{BookSetting, PageMode},
    geom::Rect,
    reading::Turn,
    spread::{FittedPage, FrameAnchor, FrameConfig, PageFrame, PagePlacement, TurnUnit, fit_frame},
};
use lt_raster::source::SpriteSource;
use lt_theme::LengthToken;

use crate::page::{AtlasState, Camera, PageElement, PageModel, PageSettings, logical_bounds};

mod theme;

pub use theme::ThemeSource;

/// A page prepared by the background loader.
#[derive(Clone)]
pub struct LoadedPage {
    /// Physical pixel width divided by height after orientation.
    pub pixel_aspect: f64,
    /// The archive member's display name.
    pub name: String,
    /// The oriented image pyramid behind the stock atlas element.
    pub sprites: Arc<dyn SpriteSource>,
}

/// Initial reader settings for one book.
#[derive(Clone, Debug, Default)]
pub struct ReaderOptions {
    /// Page mode, reading direction and per-book spread settings.
    pub book: BookSetting,
    /// Book-wide sizing policy.
    pub frames: FrameConfig,
    /// The step for ordinary next and previous keys.
    pub turn_unit: TurnUnit,
}

enum Command {
    Turn(Turn, TurnUnit),
    TogglePageMode,
}

type PageResult = Result<LoadedPage, String>;

/// Background page access for a reader, optionally with a provisional first listing.
pub trait PageLoader: Send + 'static {
    /// Loads a page at its ordinal in the current listing.
    ///
    /// # Errors
    ///
    /// Returns the error to display for this page.
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String>;

    /// Publishes the complete listing after the initial frame. Returns the
    /// final count and where the provisional first page now appears.
    ///
    /// # Errors
    ///
    /// Returns a book-level error when the listing fails.
    fn finish_listing(&mut self) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }
}

impl<F: FnMut(usize) -> PageResult + Send + 'static> PageLoader for F {
    fn decode(&mut self, index: usize) -> PageResult {
        self(index)
    }
}

// NeeView's PageContent.DefaultSize is the initial fallback for a page
// whose decoder supplies no dimensions.
const FAILED_PAGE_SIZE: (u32, u32) = (480, 640);
const TOOLBAR_HEIGHT: f32 = 48.0;

struct LoadedFrame {
    frame: PageFrame,
    count: NonZeroUsize,
    pages: Vec<(PagePlacement, PageResult)>,
}

struct FrameLoader<F> {
    count: NonZeroUsize,
    options: ReaderOptions,
    decode: F,
    cache: VecDeque<(usize, PageResult)>,
}

impl<F: PageLoader> FrameLoader<F> {
    fn load(&mut self, anchor: FrameAnchor) -> LoadedFrame {
        let Self {
            count,
            options,
            decode,
            cache,
        } = self;
        let mut decode = |index| decode.decode(index);
        let frame =
            PageFrame::resolve_display(anchor, *count, &options.book, options.frames, |index| {
                let dimensions = match cached_page(cache, &mut decode, index) {
                    Ok(page) => {
                        let pyramid = page.sprites.pyramid();
                        (
                            f64::from(pyramid.width()) * page.pixel_aspect,
                            f64::from(pyramid.height()),
                        )
                    }
                    Err(_) => (f64::from(FAILED_PAGE_SIZE.0), f64::from(FAILED_PAGE_SIZE.1)),
                };
                Some(dimensions)
            })
            .expect("reader anchors stay in the book");
        let pages = frame
            .placements(options.book.read_order)
            .map(|placement| {
                (
                    placement,
                    cached_page(cache, &mut decode, placement.index).clone(),
                )
            })
            .collect();
        cache.retain(|(_, page)| page.is_ok());
        LoadedFrame {
            frame,
            count: *count,
            pages,
        }
    }

    fn command(&mut self, frame: PageFrame, command: Command) -> Option<FrameAnchor> {
        match command {
            Command::Turn(turn, unit) => frame.step(turn, unit, self.count),
            Command::TogglePageMode => {
                self.options.book.page_mode = match self.options.book.page_mode {
                    PageMode::SinglePage => PageMode::WidePage,
                    PageMode::WidePage => PageMode::SinglePage,
                };
                Some(frame.restart())
            }
        }
    }
}

fn cached_page<'a>(
    cache: &'a mut VecDeque<(usize, PageResult)>,
    decode: &mut impl FnMut(usize) -> PageResult,
    index: usize,
) -> &'a PageResult {
    let slot = cache.iter().position(|(key, _)| *key == index);
    let entry = if let Some(slot) = slot {
        cache.remove(slot).expect("slot is in cache")
    } else {
        // Composition consults at most the anchor and one neighbor. Keep
        // their results so a split half or the next frame can reuse the source.
        if cache.len() == 2 {
            cache.pop_front();
        }
        (index, decode(index))
    };
    cache.push_back(entry);
    &cache.back().expect("the requested page was inserted").1
}

struct VisiblePage {
    placement: PagePlacement,
    model: gpui_kit::Entity<PageModel>,
    atlas: Rc<RefCell<AtlasState>>,
}

#[derive(Clone, Copy)]
struct PageGeometry {
    /// Crop in oriented level-0 pixels, for tile selection and the camera.
    source: Rect,
    /// Physical extent of the crop, for fitting facing pages together.
    display: Rect,
}

impl VisiblePage {
    fn geometry(&self, config: FrameConfig, cx: &gpui_kit::App) -> PageGeometry {
        let model = self.model.read(cx);
        let pyramid = model.source().pyramid();
        let source = self
            .placement
            .portion
            .source_rect(pyramid.width(), pyramid.height(), config);
        PageGeometry {
            source,
            display: Rect::from_size(
                source.width() * model.settings().pixel_aspect,
                source.height(),
            ),
        }
    }

    fn element(&self, source: Rect, fitted: FittedPage, device_scale: f64) -> impl IntoElement {
        let bounds = logical_bounds(fitted.destination, 1.0);
        let camera = Camera {
            center: source.center(),
            device_per_source: fitted.scale * device_scale,
        };
        div()
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .child(PageElement::new(
                self.model.clone(),
                self.atlas.clone(),
                camera,
            ))
    }
}

/// A focusable single-book reading window.
pub struct ReaderView {
    title: String,
    appearance: theme::Appearance,
    focus: FocusHandle,
    commands: async_channel::Sender<Command>,
    frames: FrameConfig,
    turn_unit: TurnUnit,
    visible: Vec<Option<VisiblePage>>,
    status: Option<String>,
    progress: String,
    frame_revision: u64,
}

impl ReaderView {
    /// Opens a book with the default reading settings.
    pub fn new<F>(
        title: String,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: FnMut(usize) -> Result<LoadedPage, String> + Send + 'static,
    {
        Self::with_options(title, ReaderOptions::default(), open, window, cx)
    }

    /// Opens a book and installs its loader. Both callbacks run off the
    /// foreground thread, and at most one page is decoded at a time.
    pub fn with_options<F>(
        title: String,
        options: ReaderOptions,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: FnMut(usize) -> Result<LoadedPage, String> + Send + 'static,
    {
        Self::with_loader(title, options, open, window, cx)
    }

    /// Opens a reader with a loader that can publish a completed listing.
    pub fn with_loader<F>(
        title: String,
        options: ReaderOptions,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: PageLoader,
    {
        let focus = cx.focus_handle().tab_stop(true);
        focus.focus(window, cx);
        window.set_window_title(&title);
        let frames = options.frames;
        let turn_unit = options.turn_unit;
        let (commands, input) = async_channel::unbounded();
        let (completed, updates) = async_channel::bounded(1);
        cx.background_spawn(async move {
            let (count, decode) = match open() {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = completed.send(Err(error)).await;
                    return;
                }
            };
            let mut loader = FrameLoader {
                count,
                decode,
                options,
                cache: VecDeque::new(),
            };
            let preview = loader.load(FrameAnchor::at(0));
            let mut frame = preview.frame;
            if completed.send(Ok(preview)).await.is_err() {
                return;
            }
            match loader.decode.finish_listing() {
                Ok(Some((count, index))) => {
                    loader.count = count;
                    loader.cache.clear();
                    let loaded = loader.load(FrameAnchor::at(index));
                    frame = loaded.frame;
                    if completed.send(Ok(loaded)).await.is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    loader.cache.clear();
                    if completed.send(Err(error)).await.is_err() {
                        return;
                    }
                }
            }
            loop {
                // Every step uses the result of the previous command. This matters
                // when a shift or a direction change regroups a spread.
                let Ok(command) = input.recv().await else {
                    return;
                };
                let Some(next) = loader.command(frame, command) else {
                    continue;
                };
                let loaded = loader.load(next);
                frame = loaded.frame;
                if completed.send(Ok(loaded)).await.is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(update) = updates.recv().await {
                if view
                    .update_in(cx, |view, window, cx| view.apply(update, window, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
        Self {
            title,
            appearance: theme::Appearance::new(cx),
            focus,
            commands,
            frames,
            turn_unit,
            visible: Vec::new(),
            status: Some("Opening archive…".into()),
            progress: String::new(),
            frame_revision: 0,
        }
    }

    /// Select a built-in theme or watch and validate a theme file.
    pub fn select_theme(
        &mut self,
        source: ThemeSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance.set_source(source, window, cx);
    }

    /// Dispatch a registered black or white canvas command.
    pub fn dispatch_background(&mut self, command: Invocation, cx: &mut Context<Self>) -> bool {
        let handled = self.appearance.run_background_command(command);
        if handled {
            cx.notify();
        }
        handled
    }

    fn apply(
        &mut self,
        update: Result<LoadedFrame, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loaded = match update {
            Ok(loaded) => loaded,
            Err(error) => {
                self.status = Some(error);
                cx.notify();
                return;
            }
        };
        let first = loaded.frame.first();
        let last = loaded.frame.last();
        let range = if first == last {
            (first + 1).to_string()
        } else {
            format!("{}–{}", first + 1, last + 1)
        };
        self.progress = format!("{range}/{}", loaded.count);
        let mut title = format!("{} — {}", self.title, self.progress);
        let mut previous = std::mem::take(&mut self.visible);
        if !previous.is_empty() {
            self.frame_revision += 1;
        }
        self.status = None;
        let id = window.window_handle().window_id().as_u64();
        let defaults = PageSettings::default();
        let settings =
            if loaded.pages.len() == 2 && loaded.pages.iter().all(|(_, page)| page.is_ok()) {
                PageSettings {
                    cpu_bytes: defaults.cpu_bytes / 2,
                    atlas_bytes: defaults.atlas_bytes / 2,
                    upload_bytes_per_frame: defaults.upload_bytes_per_frame / 2,
                    max_in_flight: defaults.max_in_flight / 2,
                    ..defaults
                }
            } else {
                defaults
            };
        for (placement, result) in loaded.pages {
            let page = match result {
                Ok(page) => page,
                Err(error) => {
                    self.status = Some(format!("Page {} — {error}", placement.index + 1));
                    self.visible.push(None);
                    continue;
                }
            };
            if placement.index == first {
                title.push_str(" — ");
                title.push_str(&page.name.replace(char::is_control, "�"));
            }
            let settings = PageSettings {
                pixel_aspect: page.pixel_aspect,
                ..settings
            };
            let retained = previous.iter().position(|p| {
                p.as_ref().is_some_and(|p| {
                    let model = p.model.read(cx);
                    p.placement.index == placement.index
                        && model.settings() == settings
                        && Arc::ptr_eq(model.source(), &page.sprites)
                })
            });
            let visible = if let Some(retained) = retained {
                let mut page = previous
                    .swap_remove(retained)
                    .expect("retained slot has a model");
                page.placement = placement;
                page
            } else {
                let model = cx.new(|_| PageModel::new(page.sprites, settings));
                cx.observe(&model, |_, _, cx| cx.notify()).detach();
                let atlas = Rc::new(RefCell::new(AtlasState::new(id, settings)));
                VisiblePage {
                    placement,
                    model,
                    atlas,
                }
            };
            self.visible.push(Some(visible));
        }
        for page in previous.into_iter().flatten() {
            page.model.update(cx, |model, _| model.release_window(id));
            page.atlas.borrow_mut().release(window);
        }
        window.set_window_title(&title);
        cx.notify();
    }

    fn visible_page(&self, slot: usize) -> Option<&VisiblePage> {
        self.visible.get(slot).and_then(Option::as_ref)
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if key == "t"
            && modifiers.control
            && modifiers.alt
            && modifiers.shift
            && !modifiers.platform
        {
            if !event.is_held {
                self.select_theme(ThemeSource::Safe, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        match key {
            "tab" => {
                if modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            }
            "t" if !event.is_held && !modifiers.shift => self.appearance.toggle(window, cx),
            _ => {
                self.navigation_key(key, event, cx);
                return;
            }
        }
        cx.stop_propagation();
    }

    fn navigation_key(&self, key: &str, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let unit = if modifiers.shift {
            TurnUnit::Page
        } else {
            self.turn_unit
        };
        let command = match key {
            "left" | "pageup" => Command::Turn(Turn::Previous, unit),
            "right" | "pagedown" => Command::Turn(Turn::Next, unit),
            "s" if !event.is_held && !modifiers.shift => Command::TogglePageMode,
            _ => return,
        };
        let _ = self.commands.try_send(command);
        cx.stop_propagation();
    }

    fn transition(&self, cx: &Context<Self>) -> std::time::Duration {
        self.appearance.theme.transition(cx.reduce_motion())
    }
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = &self.appearance;
        let theme = &appearance.theme;
        let ink = appearance.foreground();
        let mut root = div()
            .id("reader")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgba(u32::from_be_bytes(
                theme.background(appearance.background),
            )))
            .text_color(ink)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down));
        let size = window.viewport_size();
        let viewport = Rect::new(
            0.0,
            f64::from(TOOLBAR_HEIGHT),
            f64::from(f32::from(size.width)),
            f64::from(f32::from(size.height)),
        );
        let pages = [self.visible_page(0), self.visible_page(1)];
        let [left, right] = pages.map(|page| page.map(|page| page.geometry(self.frames, cx)));
        if (left.is_some() || right.is_some()) && !viewport.is_empty() {
            let gutter = theme.length(LengthToken::ViewerGutter);
            let center = viewport.center();
            let half_width = (viewport.width() * 0.5 - gutter).max(0.5);
            let half_height = (viewport.height() * 0.5 - gutter).max(0.5);
            let padded = Rect::new(
                center.x - half_width,
                center.y - half_height,
                center.x + half_width,
                center.y + half_height,
            );
            let (width, height) = FAILED_PAGE_SIZE;
            let failed = Rect::from_size(f64::from(width), f64::from(height));
            let (left_fit, right_fit) = fit_frame(
                left.map_or(failed, |page| page.display),
                (self.visible.len() == 2).then_some(right.map_or(failed, |page| page.display)),
                padded,
            );
            let scale = f64::from(window.scale_factor());
            let mut content = div().absolute().inset_0();
            for (page, geometry, fit) in [
                (pages[0], left, Some(left_fit)),
                (pages[1], right, right_fit),
            ] {
                if let (Some(page), Some(geometry), Some(fit)) = (page, geometry, fit) {
                    content = content.child(page.element(geometry.source, fit, scale));
                }
            }
            let transition = self.transition(cx);
            root = if self.frame_revision > 0 && !transition.is_zero() {
                root.child(content.with_animation(
                    ElementId::NamedInteger("page-turn".into(), self.frame_revision),
                    Animation::new(transition),
                    |page, progress| page.opacity(0.92 + 0.08 * progress),
                ))
            } else {
                root.child(content)
            };
        }
        if let Some(error) = &appearance.diagnostic {
            root = root.child(theme_diagnostic(error, ink, appearance.surface()));
        }
        if let Some(status) = &self.status {
            root = root.child(
                div()
                    .absolute()
                    .top(px(TOOLBAR_HEIGHT))
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .flex()
                    .justify_center()
                    .items_center()
                    .child(div().bg(appearance.surface()).p_3().child(status.clone())),
            );
        }
        root.child(appearance.toolbar(&self.title, &self.progress, cx))
    }
}

fn theme_diagnostic(error: &str, ink: Hsla, surface: Hsla) -> impl IntoElement {
    let message = gpui_kit::SharedString::from(format!("{error} · Kept the last valid theme"));
    div()
        .id("theme-diagnostic")
        .role(Role::Alert)
        .aria_label(message.clone())
        .absolute()
        .bottom_4()
        .left_4()
        .right_4()
        .rounded_md()
        .bg(surface)
        .border_1()
        .border_color(ink.opacity(0.48))
        .px_4()
        .py_3()
        .text_size(px(14.0))
        .child(message)
}

#[cfg(test)]
mod tests;
