//! The panels the probe docks: viewer, bookshelf, page list, info, settings.
//!
//! One type serves all five so a panel can move between windows as the same
//! entity. What it draws depends on its [`PanelKind`]; its identity is the
//! `lt-layout` panel id, stored in the dump so a restore can find it again.

use std::path::PathBuf;

use gpui_kit::component::ElementExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent, PanelInfo, PanelState};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, ExternalDragPayload, ExternalPaths,
    FileDragPaths, FocusHandle, Focusable, InteractiveElement, IntoElement, ParentElement, Render,
    Role, SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div, px,
};
use lt_layout::PanelId;
use serde_json::json;

use crate::events::EventLog;
use crate::field::ProbeField;
use crate::pattern::{BoundsAt, PaintedAt, log_bounds, test_pattern};

/// The registry name every probe panel dumps under.
pub const PANEL_NAME: &str = "leafturn.probe";

/// What a panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKind {
    /// The content area: test pattern and drop target.
    Viewer,
    /// A list with a draggable file tile.
    Bookshelf,
    /// A list of pages.
    PageList,
    /// Scale, viewport and focus readout.
    Info,
    /// Two text fields for the IME scenario.
    Settings,
}

impl PanelKind {
    /// The kind a panel id stands for, for a restore that only knows ids.
    pub fn of(id: &PanelId) -> Option<Self> {
        match id.as_str() {
            "viewer" | "compare" => Some(Self::Viewer),
            "bookshelf" => Some(Self::Bookshelf),
            "page-list" => Some(Self::PageList),
            "info" => Some(Self::Info),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    /// The tab title.
    pub fn title(self) -> &'static str {
        match self {
            Self::Viewer => "Viewer",
            Self::Bookshelf => "Bookshelf",
            Self::PageList => "Page list",
            Self::Info => "Info",
            Self::Settings => "Settings",
        }
    }
}

/// A file tile that can be dragged to another window or application.
#[derive(Clone)]
struct DraggedFile(PathBuf);

struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px_2().border_1().child(self.0.clone())
    }
}

/// One dockable probe panel.
pub struct ProbePanel {
    id: PanelId,
    kind: PanelKind,
    focus: FocusHandle,
    events: EventLog,
    sample_file: Option<PathBuf>,
    probe_field: Entity<ProbeField>,
    kit_input: Option<Entity<InputState>>,
    last_drop: Vec<PathBuf>,
    painted: PaintedAt,
    painted_offset: PaintedAt,
    tile_at: BoundsAt,
    page_at: BoundsAt,
}

impl ProbePanel {
    /// A panel for `id`, which must be one [`PanelKind::of`] knows.
    pub fn new(
        id: PanelId,
        sample_file: Option<PathBuf>,
        events: EventLog,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let kind = PanelKind::of(&id)?;
        let field_events = events.clone();
        let probe_field = cx.new(|cx| ProbeField::new("probe", field_events, cx));
        Some(cx.new(|cx| Self {
            id,
            kind,
            focus: cx.focus_handle(),
            events,
            sample_file,
            probe_field,
            kit_input: None,
            last_drop: Vec::new(),
            painted: PaintedAt::default(),
            painted_offset: PaintedAt::default(),
            tile_at: BoundsAt::default(),
            page_at: BoundsAt::default(),
        }))
    }

    /// The panel's identity.
    pub fn id(&self) -> &PanelId {
        &self.id
    }

    /// What the panel shows.
    pub fn kind(&self) -> PanelKind {
        self.kind
    }

    /// The instrumented IME field.
    pub fn probe_field(&self) -> &Entity<ProbeField> {
        &self.probe_field
    }

    /// Kit's text input, once the panel has been drawn.
    pub fn kit_input(&self) -> Option<&Entity<InputState>> {
        self.kit_input.as_ref()
    }

    /// The paths of the last drop onto this panel.
    pub fn last_drop(&self) -> &[PathBuf] {
        &self.last_drop
    }

    /// Record a drop as the platform would deliver it.
    pub fn accept_drop(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.last_drop = paths.paths().to_vec();
        self.events.emit(
            "drop.received",
            json!({
                "panel": self.id.as_str(),
                "paths": self.last_drop.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            }),
        );
        cx.notify();
    }

    fn viewer_body(&mut self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let drop_summary = match self.last_drop.as_slice() {
            [] => "no drop yet".to_owned(),
            paths => paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        };
        div()
            .id("page")
            .test_support()
            .role(Role::Image)
            .aria_label("page 1 of 3, sample.cbz")
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .on_prepaint(log_bounds(
                self.events.clone(),
                "viewer",
                self.page_at.clone(),
            ))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.border_2())
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.accept_drop(paths, cx)))
            .child(test_pattern(
                "aligned",
                self.events.clone(),
                self.painted.clone(),
            ))
            .child(div().ml(px(1.0)).child(test_pattern(
                "offset",
                self.events.clone(),
                self.painted_offset.clone(),
            )))
            .child(div().child(format!("last drop: {drop_summary}")))
            .child(div().child("日本語のテキスト Text crispness: Hamburgefonstiv 0123456789"))
            .into_any_element()
    }

    fn bookshelf_body(&mut self) -> gpui_kit::AnyElement {
        let Some(path) = self.sample_file.clone() else {
            return Self::list_body("Books", &["no sample file: drag-out disabled"]);
        };
        let name: SharedString = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into();
        let preview_name = name.clone();
        let (tile_events, tile_at) = (self.events.clone(), self.tile_at.clone());
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .child("Books")
            .child(
                div()
                    .id("file-tile")
                    .role(Role::ListItem)
                    .aria_label(format!("file {name}"))
                    .px_2()
                    .border_1()
                    .child(format!("drag me: {name}"))
                    .on_prepaint(log_bounds(tile_events, "file-tile", tile_at))
                    .on_drag(DraggedFile(path), move |_, _, _, cx| {
                        cx.new(|_| DragPreview(preview_name.clone()))
                    })
                    .external_drag_payload(|dragged: &DraggedFile, _, _| {
                        Some(ExternalDragPayload::Files(FileDragPaths::new([(
                            dragged.0.clone(),
                            false,
                        )])))
                    }),
            )
            .child("Second book.cbz")
            .child("Third book.zip")
            .into_any_element()
    }

    fn list_body(title: &'static str, rows: &[&str]) -> gpui_kit::AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .p_2()
            .child(title)
            .children(rows.iter().map(|row| div().child(row.to_string())))
            .into_any_element()
    }

    fn info_body(&mut self, window: &mut Window) -> gpui_kit::AnyElement {
        let viewport = window.viewport_size();
        div()
            .size_full()
            .flex()
            .flex_col()
            .p_2()
            .child(format!("scale factor {:.3}", window.scale_factor()))
            .child(format!(
                "viewport {:.0} x {:.0}",
                f32::from(viewport.width),
                f32::from(viewport.height)
            ))
            .child(format!("window active {}", window.is_window_active()))
            .into_any_element()
    }

    fn settings_body(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let input = self
            .kit_input
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
            .clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .child("Probe field (logs input-method calls)")
            .child(self.probe_field.clone())
            .child("Kit input")
            .child(Input::new(&input))
            .into_any_element()
    }
}

impl BasePanel for ProbePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(PANEL_NAME);
        state.info = PanelInfo::panel(json!({ "id": self.id.as_str() }));
        state
    }
}

impl Panel for ProbePanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        SharedString::from(self.kind.title())
    }

    fn toolbar_buttons(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Vec<Button>> {
        let id = self.id.clone();
        Some(vec![
            Button::new(SharedString::from(format!("detach-{}", id.as_str())))
                .label("Detach")
                .on_click(move |_, window, cx| crate::app::request_detach(&id, window, cx)),
        ])
    }
}

impl EventEmitter<PanelEvent> for ProbePanel {}

impl Focusable for ProbePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ProbePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.kind {
            PanelKind::Viewer => self.viewer_body(cx),
            PanelKind::Bookshelf => self.bookshelf_body(),
            PanelKind::PageList => Self::list_body("Pages", &["page 1", "page 2", "page 3"]),
            PanelKind::Info => self.info_body(window),
            PanelKind::Settings => self.settings_body(window, cx),
        };
        div()
            .id(SharedString::from(format!("panel-{}", self.id.as_str())))
            .test_support()
            .role(Role::Group)
            .aria_label(self.kind.title())
            .track_focus(&self.focus)
            .size_full()
            .min_w(px(0.0))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> PanelId {
        PanelId::new(text).unwrap()
    }

    #[test]
    fn known_ids_map_to_kinds_and_unknown_ones_do_not() {
        assert_eq!(PanelKind::of(&id("viewer")), Some(PanelKind::Viewer));
        assert_eq!(PanelKind::of(&id("compare")), Some(PanelKind::Viewer));
        assert_eq!(PanelKind::of(&id("bookshelf")), Some(PanelKind::Bookshelf));
        assert_eq!(PanelKind::of(&id("page-list")), Some(PanelKind::PageList));
        assert_eq!(PanelKind::of(&id("info")), Some(PanelKind::Info));
        assert_eq!(PanelKind::of(&id("settings")), Some(PanelKind::Settings));
        assert_eq!(PanelKind::of(&id("nope")), None);
    }

    #[test]
    fn every_kind_has_a_title() {
        for kind in [
            PanelKind::Viewer,
            PanelKind::Bookshelf,
            PanelKind::PageList,
            PanelKind::Info,
            PanelKind::Settings,
        ] {
            assert!(!kind.title().is_empty());
        }
    }
}
