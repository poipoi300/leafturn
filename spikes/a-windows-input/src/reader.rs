//! The reader window's root view: dock area, reveal layer, key routing.
//!
//! The reveal layer is ours, not Kit's: a top bar and a right panel that sit
//! pinned, floating over the content, or hidden until the pointer reaches the
//! edge or a text field inside them has focus. Each edge is an
//! [`EdgeReveal`] fed from window events; one timer, set to the earliest
//! wakeup, drives the delayed show and hide.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui_kit::component::dock::DockArea;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseExitEvent, MouseMoveEvent, ParentElement, Pixels, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, Task, TestSupportExt as _, Window, div, px,
};
use lt_input::{Direction, FocusRing, RegionId, RegionSpec};
use lt_layout::geometry::{Edge, Point, Size};
use lt_layout::reveal::{
    EdgeReveal, FocusObservation, PointerState, RevealConfig, RevealMode, SidePanelHover,
};
use lt_layout::window::EdgeSetting;
use serde_json::json;

use crate::chords::chord_from_keystroke;
use crate::events::EventLog;

/// Height of the top bar when it shows.
const TOP_BAR_HEIGHT: f32 = 44.0;
/// Width of the right panel when it shows.
const RIGHT_PANEL_WIDTH: f32 = 260.0;

/// One reveal edge: its mode and its state machine.
struct RevealEdge {
    edge: Edge,
    setting: EdgeSetting,
    machine: EdgeReveal,
}

impl RevealEdge {
    fn new(edge: Edge, setting: EdgeSetting) -> Self {
        let machine = EdgeReveal::new(edge, setting.reveal, setting.mode == RevealMode::AutoHide);
        Self {
            edge,
            setting,
            machine,
        }
    }
}

/// The root view of a reader window.
pub struct ReaderView {
    area: Entity<DockArea>,
    events: EventLog,
    started: Instant,
    top: RevealEdge,
    right: RevealEdge,
    overlay_input: Entity<InputState>,
    ring: FocusRing,
    handles: BTreeMap<String, FocusHandle>,
    ring_names: Vec<String>,
    timer: Option<Task<()>>,
}

impl ReaderView {
    /// A view over `area`, with the given edge settings.
    pub fn new(
        area: Entity<DockArea>,
        events: EventLog,
        settings: &BTreeMap<Edge, EdgeSetting>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let overlay_input = cx.new(|cx| InputState::new(window, cx));
        let setting = |edge| {
            settings
                .get(&edge)
                .copied()
                .unwrap_or_else(|| default_setting(edge))
        };
        let view = Self {
            area,
            events,
            started: cx.background_executor().now(),
            top: RevealEdge::new(Edge::Top, setting(Edge::Top)),
            right: RevealEdge::new(Edge::Right, setting(Edge::Right)),
            overlay_input,
            ring: FocusRing::new(Vec::new()).expect("an empty ring is valid"),
            handles: BTreeMap::new(),
            ring_names: Vec::new(),
            timer: None,
        };
        let focus = view.overlay_input.read(cx).focus_handle(cx);
        cx.on_focus_in(&focus, window, |this, window, cx| {
            this.focus_changed(window, cx)
        })
        .detach();
        cx.on_focus_out(&focus, window, |this, _, window, cx| {
            this.focus_changed(window, cx)
        })
        .detach();
        view
    }

    /// The dock area this window shows.
    pub fn area(&self) -> &Entity<DockArea> {
        &self.area
    }

    /// The focus handle of the text input inside the right panel.
    pub fn overlay_focus(&self, cx: &App) -> FocusHandle {
        self.overlay_input.read(cx).focus_handle(cx)
    }

    /// The edge settings, for persisting the layout.
    pub fn edge_settings(&self) -> BTreeMap<Edge, EdgeSetting> {
        [&self.top, &self.right]
            .into_iter()
            .map(|e| (e.edge, e.setting))
            .collect()
    }

    /// Whether an edge's content is showing.
    pub fn is_visible(&self, edge: Edge) -> bool {
        match edge {
            Edge::Top => self.top.machine.is_visible(),
            Edge::Right => self.right.machine.is_visible(),
            Edge::Left | Edge::Bottom => false,
        }
    }

    /// Replace the focus regions F6 cycles. Each is a name, its binding
    /// scopes, and the handle to focus.
    pub fn set_regions(&mut self, regions: Vec<(String, Vec<String>, FocusHandle)>) {
        let current = self.ring.current().cloned();
        let mut specs = Vec::new();
        self.handles.clear();
        self.ring_names.clear();
        for (name, scopes, handle) in regions {
            let Ok(id) = RegionId::new(name.clone()) else {
                continue;
            };
            specs.push(RegionSpec {
                id,
                scopes,
                focusable: true,
            });
            self.ring_names.push(name.clone());
            self.handles.insert(name, handle);
        }
        self.ring = FocusRing::new(specs).expect("region names are unique by construction");
        // A rebuild (a dock resize, a tab change) must not move the ring away
        // from the region that still holds focus.
        if let Some(current) = current {
            let _ = self.ring.focus(&current);
        }
    }

    /// The region whose handle actually holds GPUI focus, as opposed to the one
    /// the ring last selected.
    pub fn actual_focus(&self, window: &Window, cx: &App) -> Option<String> {
        self.handles
            .iter()
            .find(|(_, handle)| handle.contains_focused(window, cx))
            .map(|(name, _)| name.clone())
    }

    /// The focus handle a region targets.
    pub fn region_handle(&self, name: &str) -> Option<FocusHandle> {
        self.handles.get(name).cloned()
    }

    /// The names of the focus regions, in cycling order.
    pub fn region_names(&self) -> Vec<String> {
        self.ring_names.clone()
    }

    /// The name of the focused region, if any.
    pub fn focused_region(&self) -> Option<String> {
        self.ring.current().map(|id| id.as_str().to_owned())
    }

    /// Move focus as F6 does and focus the new region's handle.
    pub fn cycle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ring.cycle(Direction::Forward).is_some() {
            self.focus_current(window, cx);
        }
    }

    /// Time since the view was created, on the executor's clock so tests can
    /// advance it.
    fn now(&self, cx: &App) -> Duration {
        cx.background_executor()
            .now()
            .saturating_duration_since(self.started)
    }

    /// What `edge` sees of the pointer: whether it is over that edge's own
    /// panel, and, for the top bar, whether it is over the revealed right
    /// panel so the conflict rule applies.
    fn pointer_state(
        &self,
        edge: Edge,
        position: Option<gpui_kit::Point<Pixels>>,
        window: &Window,
    ) -> PointerState {
        let bounds = window.bounds().size;
        let area = Size::new(f32::from(bounds.width), f32::from(bounds.height));
        let position = position.map(|p| Point::new(f32::from(p.x), f32::from(p.y)));
        let over_top = |p: Point| self.top.machine.is_visible() && p.y < TOP_BAR_HEIGHT;
        let over_right =
            |p: Point| self.right.machine.is_visible() && p.x > area.width - RIGHT_PANEL_WIDTH;
        let over_panel = position.is_some_and(|p| match edge {
            Edge::Top => over_top(p),
            Edge::Right => over_right(p),
            Edge::Left | Edge::Bottom => false,
        });
        let side_panel = position
            .filter(|p| edge == Edge::Top && over_right(*p))
            .map(|p| SidePanelHover {
                y: p.y,
                height: area.height,
            });
        PointerState {
            position,
            area,
            over_panel,
            side_panel,
        }
    }

    pub(crate) fn pointer(
        &mut self,
        position: Option<gpui_kit::Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let top = self.pointer_state(Edge::Top, position, window);
        let right = self.pointer_state(Edge::Right, position, window);
        let now = self.now(cx);
        let changes = [
            (Edge::Top, self.top.machine.pointer(now, &top)),
            (Edge::Right, self.right.machine.pointer(now, &right)),
        ];
        self.settled(&changes, cx);
    }

    pub(crate) fn focus_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .overlay_input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        let focus = FocusObservation {
            keyboard_within: focused,
            keyboard_text_input: focused,
            logical_within: focused,
            logical_text_input: focused,
        };
        let now = self.now(cx);
        let change = self.right.machine.focus(now, focus);
        self.events.emit(
            "reveal.focus",
            json!({ "edge": "right", "text_input_focused": focused }),
        );
        self.settled(&[(Edge::Right, change)], cx);
    }

    pub(crate) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = self.now(cx);
        let changes = [
            (Edge::Top, self.top.machine.key_down(now)),
            (Edge::Right, self.right.machine.key_down(now)),
        ];
        self.settled(&changes, cx);
        match chord_from_keystroke(&event.keystroke) {
            Ok(chord) => {
                self.events.emit(
                    "key.chord",
                    json!({
                        "chord": chord.to_string(),
                        "key": event.keystroke.key,
                        "key_char": event.keystroke.key_char,
                        "text_entry": chord.is_text_entry(),
                    }),
                );
                if self.ring.handle(&chord).is_some() {
                    self.focus_current(window, cx);
                }
            }
            Err(error) => {
                self.events.emit(
                    "key.unmapped",
                    json!({ "key": event.keystroke.key, "error": error.to_string() }),
                );
            }
        }
    }

    fn focus_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(region) = self.focused_region() else {
            return;
        };
        if let Some(handle) = self.handles.get(&region) {
            window.focus(handle, cx);
        }
        self.events.emit(
            "focus.cycle",
            json!({ "region": region, "scopes": self.ring.scope_chain() }),
        );
    }

    pub(crate) fn tick(&mut self, cx: &mut Context<Self>) {
        let now = self.now(cx);
        let changes = [
            (Edge::Top, self.top.machine.tick(now)),
            (Edge::Right, self.right.machine.tick(now)),
        ];
        self.settled(&changes, cx);
    }

    /// Log visibility flips, redraw, and arm one timer for the earliest wakeup.
    fn settled(&mut self, changes: &[(Edge, Option<bool>)], cx: &mut Context<Self>) {
        for (edge, change) in changes.iter().copied() {
            if let Some(visible) = change {
                self.events.emit(
                    "reveal.change",
                    json!({ "edge": format!("{edge:?}"), "visible": visible }),
                );
                cx.notify();
            }
        }
        let wakeup = [
            self.top.machine.next_wakeup(),
            self.right.machine.next_wakeup(),
        ]
        .into_iter()
        .flatten()
        .min();
        self.timer = wakeup.map(|due| {
            let wait = due.saturating_sub(self.now(cx));
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |this, cx| this.tick(cx)).ok();
            })
        });
    }

    fn top_bar(&self) -> gpui_kit::Stateful<gpui_kit::Div> {
        div()
            .id("reveal-top")
            .role(Role::Toolbar)
            .aria_label("Top bar")
            .h(px(TOP_BAR_HEIGHT))
            .w_full()
            .px_2()
            .border_b_1()
            .bg(gpui_kit::rgb(0x2b3a4a))
            .text_color(gpui_kit::white())
            .child("Top bar (auto-hide)")
    }

    fn right_panel(&self) -> gpui_kit::Stateful<gpui_kit::Div> {
        div()
            .id("reveal-right")
            .role(Role::Group)
            .aria_label("Right panel")
            .w(px(RIGHT_PANEL_WIDTH))
            .h_full()
            .p_2()
            .border_l_1()
            .bg(gpui_kit::rgb(0x2b3a4a))
            .text_color(gpui_kit::white())
            .flex()
            .flex_col()
            .gap_2()
            .child("Right panel (auto-hide)")
            .child(Input::new(&self.overlay_input))
    }
}

/// An edge with no saved setting: auto-hide with NeeView's defaults.
pub fn default_setting(_edge: Edge) -> EdgeSetting {
    EdgeSetting {
        mode: RevealMode::AutoHide,
        reveal: RevealConfig::default(),
    }
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title: SharedString = format!(
            "scale {:.2}  {}x{}",
            window.scale_factor(),
            f32::from(window.bounds().size.width),
            f32::from(window.bounds().size.height)
        )
        .into();
        let mut root = div()
            .id("reader-root")
            .test_support()
            .role(Role::Window)
            .aria_label("Reader")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                this.pointer(Some(event.position), window, cx);
            }))
            .on_mouse_exit(cx.listener(|this, _: &MouseExitEvent, window, cx| {
                this.pointer(None, window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.key_down(event, window, cx);
            }));
        if self.top.setting.mode == RevealMode::Pinned {
            root = root.child(self.top_bar());
        }
        let mut body = div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_row()
            .child(div().flex_1().child(self.area.clone()));
        if self.right.setting.mode == RevealMode::Pinned {
            body = body.child(self.right_panel());
        }
        root = root.child(div().px_2().child(title)).child(body);
        if self.top.setting.mode != RevealMode::Pinned && self.top.machine.is_visible() {
            root = root.child(self.top_bar().absolute().top_0().left_0().occlude());
        }
        if self.right.setting.mode != RevealMode::Pinned && self.right.machine.is_visible() {
            root = root.child(self.right_panel().absolute().top_0().right_0().occlude());
        }
        root
    }
}

/// The root view of a floating panel window.
pub struct FloatView {
    area: Entity<DockArea>,
}

impl FloatView {
    /// A view over `area`.
    pub fn new(area: Entity<DockArea>) -> Self {
        Self { area }
    }

    /// The dock area this window shows.
    pub fn area(&self) -> &Entity<DockArea> {
        &self.area
    }
}

impl Render for FloatView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        div()
            .id("float-root")
            .role(Role::Window)
            .aria_label("Floating panel")
            .size_full()
            .child(self.area.clone())
    }
}
