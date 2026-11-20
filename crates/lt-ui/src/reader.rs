//! The reader window. Page IO and preparation run on GPUI's background executor.

use std::{cell::RefCell, num::NonZeroUsize, rc::Rc, sync::Arc};

use gpui_kit::{
    AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Styled as _, Window, div, rgba,
};
use lt_core::{
    geom::Point,
    reading::{PageCursor, Turn},
};
use lt_raster::source::SpriteSource;
use lt_sched::Latest;
use lt_theme::{BackgroundMode, ColorToken, LengthToken, ReaderTheme};

use crate::page::{AtlasState, Camera, PageElement, PageModel, PageSettings};

/// A page prepared by the background loader.
pub struct LoadedPage {
    /// The archive member's display name.
    pub name: String,
    /// The image pyramid behind the stock atlas element.
    pub sprites: Arc<dyn SpriteSource>,
}

enum Update {
    Opened(NonZeroUsize),
    OpenFailed(String),
    Loaded(usize, Result<LoadedPage, String>),
}

struct VisiblePage {
    model: gpui_kit::Entity<PageModel>,
    atlas: Rc<RefCell<AtlasState>>,
}

/// A focusable single-book reading window.
pub struct ReaderView {
    title: String,
    theme: ReaderTheme,
    background_mode: BackgroundMode,
    focus: FocusHandle,
    requests: Latest<usize>,
    selection: Option<PageCursor>,
    visible: Option<VisiblePage>,
    status: Option<String>,
}

impl ReaderView {
    /// Opens a book and installs its loader. Both callbacks run off the
    /// foreground thread, and at most one page is decoded at a time.
    pub fn new<F>(
        title: String,
        open: impl FnOnce() -> Result<(NonZeroUsize, F), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: FnMut(usize) -> Result<LoadedPage, String> + Send + 'static,
    {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        window.set_window_title(&title);
        let (requests, demand) = Latest::channel();
        let (completed, updates) = async_channel::bounded(1);
        cx.background_spawn(async move {
            let (count, mut decode) = match open() {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = completed.send(Update::OpenFailed(error)).await;
                    return;
                }
            };
            if completed.send(Update::Opened(count)).await.is_err() {
                return;
            }
            while let Ok(index) = demand.recv().await {
                if completed
                    .send(Update::Loaded(index, decode(index)))
                    .await
                    .is_err()
                {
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
            theme: ReaderTheme::default(),
            background_mode: BackgroundMode::Themed,
            focus,
            requests,
            selection: None,
            visible: None,
            status: Some("Opening archive…".into()),
        }
    }

    /// Publish a validated theme prepared by the host outside the paint thread.
    pub fn set_theme(&mut self, theme: ReaderTheme, mode: BackgroundMode, cx: &mut Context<Self>) {
        self.theme = theme;
        self.background_mode = mode;
        cx.notify();
    }

    fn apply(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::Opened(count) => {
                self.selection = Some(PageCursor::new(count));
                self.request(0);
            }
            Update::OpenFailed(error) => self.status = Some(error),
            Update::Loaded(index, result) => {
                let Some(selection) = self.selection.filter(|cursor| cursor.index() == index)
                else {
                    return;
                };
                if let Some(page) = self.visible.take() {
                    page.atlas.borrow_mut().release(window);
                }
                let position = format!("{} — {}/{}", self.title, index + 1, selection.count());
                match result {
                    Ok(page) => {
                        let name = page.name.replace(char::is_control, "�");
                        window.set_window_title(&format!("{position} — {name}"));
                        let settings = PageSettings::default();
                        let model = cx.new(|_| PageModel::new(page.sprites, settings));
                        cx.observe(&model, |_, _, cx| cx.notify()).detach();
                        let atlas = Rc::new(RefCell::new(AtlasState::new(
                            window.window_handle().window_id().as_u64(),
                            settings,
                        )));
                        self.status = None;
                        self.visible = Some(VisiblePage { model, atlas });
                    }
                    Err(error) => {
                        window.set_window_title(&position);
                        self.status = Some(format!("Page {} — {error}", index + 1));
                    }
                }
            }
        }
        cx.notify();
    }

    fn request(&mut self, index: usize) {
        self.status = Some(if self.requests.request(index) {
            format!("Loading page {}…", index + 1)
        } else {
            "Page loader stopped".into()
        });
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let turn = match event.keystroke.key.as_str() {
            "left" | "pageup" => Turn::Previous,
            "right" | "pagedown" => Turn::Next,
            _ => return,
        };
        if let Some(cursor) = &mut self.selection
            && cursor.turn(turn)
        {
            let index = cursor.index();
            self.request(index);
            cx.notify();
        }
        cx.stop_propagation();
    }
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let paint = |bytes| rgba(u32::from_be_bytes(bytes));
        let mut root = div()
            .relative()
            .size_full()
            .bg(paint(self.theme.background(self.background_mode)))
            .text_color(paint(self.theme.color(ColorToken::OsdForeground)))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down));
        if let Some(page) = &self.visible {
            let pyramid = page.model.read(cx).source().pyramid();
            let width = f64::from(pyramid.width());
            let height = f64::from(pyramid.height());
            let viewport = window.viewport_size();
            let gutter = self.theme.length(LengthToken::ViewerGutter);
            let fit = |axis| (f64::from(f32::from(axis)) - 2.0 * gutter).max(1.0);
            let device_per_source = (fit(viewport.width) / width)
                .min(fit(viewport.height) / height)
                * f64::from(window.scale_factor());
            let camera = Camera {
                center: Point::new(width / 2.0, height / 2.0),
                device_per_source,
            };
            root = root.child(PageElement::new(
                page.model.clone(),
                page.atlas.clone(),
                camera,
            ));
        }
        if let Some(status) = &self.status {
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .justify_center()
                    .items_center()
                    .child(
                        div()
                            .bg(paint(self.theme.osd_background(self.background_mode)))
                            .p_3()
                            .child(status.clone()),
                    ),
            );
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestApp;
    use lt_core::pyramid::{Pyramid, TileGrid};
    use lt_raster::source::{Pattern, TestCard};
    use std::{sync::Mutex, time::Duration};

    fn page(index: usize) -> LoadedPage {
        LoadedPage {
            name: format!("page {index}"),
            sprites: Arc::new(TestCard::new(
                Pyramid::new(400, 560, TileGrid::DEFAULT),
                Pattern::Scene,
                Duration::ZERO,
            )),
        }
    }

    #[test]
    fn keys_turn_the_selected_page_and_ignore_outdated_completions() {
        let mut app = TestApp::new();
        let selected = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&selected);
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Sample".into(),
                move || {
                    Ok((2.try_into().unwrap(), move |index| {
                        record.lock().unwrap().push(index);
                        Ok(page(index))
                    }))
                },
                window,
                cx,
            )
        });
        window.read(|view, _| {
            assert_eq!(view.selection.unwrap().index(), 0);
            assert!(view.visible.is_some());
            assert!(view.status.is_none());
        });
        window.simulate_keystrokes("pageup right pagedown escape");
        window.read(|view, _| {
            assert_eq!(view.selection.unwrap().index(), 1);
            assert!(view.visible.is_some());
        });
        let keep = window.read(|view, _| view.visible.as_ref().unwrap().model.clone());
        window.update(|view, window, cx| {
            let set = lt_theme::ThemeSet::load(br#"{"themes":[{"mode":"dark"}]}"#).unwrap();
            view.set_theme(set.variants()[0].clone(), BackgroundMode::White, cx);
            assert_eq!(view.theme.background(view.background_mode), [255; 4]);
            view.apply(Update::Loaded(0, Ok(page(0))), window, cx);
            assert_eq!(view.visible.as_ref().unwrap().model, keep);
        });
        window.simulate_keystroke("left");
        assert_eq!(*selected.lock().unwrap(), [0, 1, 0]);
    }

    #[test]
    fn an_open_or_decode_error_is_visible_and_page_turns_can_recover() {
        let mut app = TestApp::new();
        let failed = app.open_window(|window, cx| {
            ReaderView::new(
                "Missing".into(),
                || {
                    Err::<(NonZeroUsize, fn(usize) -> Result<LoadedPage, String>), _>(
                        "could not open".into(),
                    )
                },
                window,
                cx,
            )
        });
        failed.read(|view, _| assert_eq!(view.status.as_deref(), Some("could not open")));
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Sample".into(),
                || {
                    Ok((2.try_into().unwrap(), |index| {
                        if index == 0 {
                            Err("damaged image".into())
                        } else {
                            Ok(page(index))
                        }
                    }))
                },
                window,
                cx,
            )
        });
        window.read(|view, _| {
            assert_eq!(view.status.as_deref(), Some("Page 1 — damaged image"));
            assert!(view.visible.is_none());
        });
        window.simulate_keystroke("pagedown");
        window.read(|view, _| {
            assert!(view.visible.is_some());
            assert!(view.status.is_none());
        });
    }
}
