//! The dockable panels: one entity per [`PanelKind`].
//!
//! A panel keeps its entity, and so whatever it shows, when it moves between
//! docks and windows. Its identity is the `lt-layout` panel id, written into
//! Kit's dump so a restore finds it again. The page view panel shows the
//! host's main view; the others are the shells the library, page and file
//! features fill in.

use gpui_kit::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
    component::{
        button::Button,
        dock::{BasePanel, Panel, PanelEvent, PanelInfo, PanelState},
        input::{Input, InputState},
    },
    div, px,
};
use lt_layout::{PanelId, PanelKind, reveal::FocusObservation};
use serde_json::json;

use super::host::DockHost;

/// The registry name every Leafturn panel dumps under.
pub const PANEL_NAME: &str = "leafturn.panel";

/// One dockable panel.
pub struct DockPanel {
    id: PanelId,
    kind: PanelKind,
    focus: FocusHandle,
    host: WeakEntity<DockHost>,
    /// The page view, for the viewer panel, and the handle that takes the
    /// keyboard for it.
    main: Option<(AnyView, FocusHandle)>,
    /// The filter box of a list panel, made when the panel is first drawn.
    filter: Option<Entity<InputState>>,
    /// Whether the panel is in a floating window, as the host last said.
    floating: bool,
    can_float: bool,
}

impl DockPanel {
    pub(super) fn new(
        kind: PanelKind,
        host: WeakEntity<DockHost>,
        main: Option<(AnyView, FocusHandle)>,
        can_float: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id: kind.id(),
            kind,
            focus: cx.focus_handle(),
            host,
            main: main.filter(|_| kind == PanelKind::Viewer),
            filter: None,
            floating: false,
            can_float,
        }
    }

    /// Whether the panel is in a floating window.
    pub fn is_floating(&self) -> bool {
        self.floating
    }

    /// Shows `main` in the page view panel, with `focus` taking the keyboard
    /// for it.
    pub(super) fn set_main(&mut self, main: AnyView, focus: FocusHandle, cx: &mut Context<Self>) {
        if self.kind == PanelKind::Viewer {
            self.main = Some((main, focus));
            cx.notify();
        }
    }

    /// Whether the page view panel shows `view`.
    pub(super) fn shows_main(&self, view: EntityId) -> bool {
        self.main
            .as_ref()
            .is_some_and(|(main, _)| main.entity_id() == view)
    }

    /// The host moved the panel into or out of a floating window: its
    /// toolbar offers the way back.
    pub(super) fn set_floating(&mut self, floating: bool, cx: &mut Context<Self>) {
        if self.floating != floating {
            self.floating = floating;
            cx.notify();
        }
    }

    /// The panel's identity.
    pub fn id(&self) -> &PanelId {
        &self.id
    }

    /// What the panel shows.
    pub fn kind(&self) -> PanelKind {
        self.kind
    }

    /// The filter box of a list panel, once the panel has been drawn.
    pub fn filter(&self) -> Option<&Entity<InputState>> {
        self.filter.as_ref()
    }

    /// Whether the panel lists entries a filter box narrows.
    fn has_filter(&self) -> bool {
        !matches!(
            self.kind,
            PanelKind::Viewer | PanelKind::FileInfo | PanelKind::Navigator
        )
    }

    /// What holds the keyboard inside the panel, for an auto-hide edge's
    /// focus lock. The logical focus is the window's focused element, which
    /// GPUI keeps while another window is active; keyboard focus also needs
    /// the window to be active.
    pub(super) fn focus_observation(&self, window: &Window, cx: &App) -> FocusObservation {
        let logical_within = self.focus_handle(cx).contains_focused(window, cx);
        let logical_text_input = self
            .filter
            .as_ref()
            .is_some_and(|filter| filter.read(cx).focus_handle(cx).is_focused(window));
        let active = window.is_window_active();
        FocusObservation {
            keyboard_within: logical_within && active,
            keyboard_text_input: logical_text_input && active,
            logical_within,
            logical_text_input,
        }
    }

    /// The words a panel shows until its feature fills it in.
    fn empty_text(&self) -> &'static str {
        match self.kind {
            PanelKind::Viewer => "No page view",
            PanelKind::Bookshelf => "Books and folders appear here.",
            PanelKind::FolderTree => "Folders appear here.",
            PanelKind::BookmarkList => "No bookmarks yet.",
            PanelKind::Playlists => "No playlists yet.",
            PanelKind::PageList => "Open a book to list its pages.",
            PanelKind::History => "No recent books.",
            PanelKind::FileInfo => "Open a book to see its page's file details.",
            PanelKind::Navigator => "Open a book to navigate its page.",
        }
    }

    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some((main, _)) = &self.main {
            return div().size_full().child(main.clone()).into_any_element();
        }
        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .text_size(px(13.0));
        if self.has_filter() {
            let filter = self
                .filter
                .get_or_insert_with(|| {
                    cx.new(|cx| InputState::new(window, cx).placeholder("Filter"))
                })
                .clone();
            body = body.child(Input::new(&filter));
        }
        if self.kind == PanelKind::FileInfo {
            // The sections NeeView's file information panel groups its
            // properties into, with the colour diagnostics Leafturn adds.
            body = body.children(
                ["File", "EXIF", "Colour profile (ICC)", "Colour diagnostics"].map(|section| {
                    div()
                        .flex()
                        .flex_col()
                        .child(div().child(section))
                        .child(div().opacity(0.7).child("—"))
                }),
            );
        }
        body.child(div().opacity(0.7).child(self.empty_text()))
            .into_any_element()
    }
}

/// Floats a docked panel, or docks a floating one, once the click is over.
pub(super) fn float_or_dock(
    host: &WeakEntity<DockHost>,
    panel: &PanelId,
    floating: bool,
    cx: &mut App,
) {
    let panel = panel.clone();
    super::windows::defer_host(host, cx, move |host, cx| {
        if floating {
            host.attach_panel(&panel, cx);
        } else {
            host.detach_panel(&panel, None, cx);
        }
    });
}

impl BasePanel for DockPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    // Panels are shown and hidden, never closed: their state lives on.
    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }

    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(PANEL_NAME);
        state.info = PanelInfo::panel(json!({ "id": self.id.as_str() }));
        state
    }
}

impl Panel for DockPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        SharedString::from(self.kind.title())
    }

    /// Float a docked panel into a window of its own, or dock a floating one
    /// back where it came from.
    fn toolbar_buttons(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Vec<Button>> {
        if !self.can_float {
            return None;
        }
        let (host, floating, id) = (self.host.clone(), self.floating, self.id.clone());
        let (name, label) = if floating {
            ("dock", "Dock")
        } else {
            ("float", "Float")
        };
        let button = Button::new(SharedString::from(format!("{name}-{}", id.as_str())))
            .label(label)
            .tooltip(if floating {
                "Dock this panel back in the reader window"
            } else {
                "Move this panel into a window of its own"
            })
            .on_click(move |_, _, cx| float_or_dock(&host, &id, floating, cx));
        Some(vec![button])
    }
}

impl EventEmitter<PanelEvent> for DockPanel {}

impl Focusable for DockPanel {
    /// The page view panel hands the keyboard to the page view itself.
    fn focus_handle(&self, _: &App) -> FocusHandle {
        match &self.main {
            Some((_, focus)) => focus.clone(),
            None => self.focus.clone(),
        }
    }
}

impl Render for DockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body(window, cx);
        let root = div()
            .id(SharedString::from(format!("panel-{}", self.id.as_str())))
            .role(Role::Group)
            .aria_label(self.kind.title())
            .size_full()
            .min_w(px(0.0))
            .overflow_hidden();
        // The page view tracks its own keyboard focus.
        let root = if self.main.is_some() {
            root
        } else {
            root.track_focus(&self.focus)
        };
        // `F6` from anywhere inside the panel, the page view's included once
        // it hands the key on, moves to the next panel.
        let (host, id) = (self.host.clone(), self.id.clone());
        root.on_key_down(move |event: &KeyDownEvent, _, cx| {
            let Some(direction) = super::windows::f6_direction(event) else {
                return;
            };
            cx.stop_propagation();
            if event.is_held {
                return;
            }
            let panel = id.clone();
            super::windows::defer_host(&host, cx, move |host, cx| {
                host.cycle_from_panel(&panel, direction, cx);
            });
        })
        .child(body)
    }
}
