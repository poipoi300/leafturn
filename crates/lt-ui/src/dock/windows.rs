//! The roots of the host's windows.
//!
//! A reader window lays its pinned bars around Kit's dock area and draws the
//! edges in overlay or auto-hide mode over it, revealed as [`EdgeChrome`]
//! decides. It hands `F6` and `Shift+F6` to the host, which cycles across
//! every window, tells the host when the window changes state, and tears a
//! tab dragged out of the window off into a floating window. A floating
//! window holds one panel in a dock area of its own.
//!
//! A window draws from the [`Snapshot`] the host last gave it, never from the
//! host itself: the host opens windows, which draw at once, while it is busy.

use std::{collections::BTreeMap, time::Duration};

use gpui_kit::{
    AnyElement, AnyView, App, AppContext as _, Context, DispatchPhase, DragMoveEvent, Entity,
    EntityId, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseExitEvent,
    MouseMoveEvent, ParentElement as _, Pixels, Point, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, WeakEntity,
    Window,
    base::{Root, Selectable as _},
    canvas,
    component::{
        ActiveTheme as _,
        button::Button,
        dock::{DockArea, DragPanel, PanelId as KitPanelId},
    },
    div, px, relative,
};
use lt_input::Direction;
use lt_layout::{
    Axis, Bar, BarId, BarItem, DockSide, DockTree, Edge, PanelId, PanelKind, Preset, RevealMode,
    WindowId, WindowState, drag,
    reveal::{FocusObservation, StateRequest},
    window::Reader,
};

use super::{chrome::EdgeChrome, host::DockHost, panels::DockPanel};

/// The thickness of a bar.
pub(super) const BAR: f32 = 32.0;

/// How long the host waits after the last change before it saves.
pub(super) const SAVE_DELAY: Duration = Duration::from_millis(500);

/// A bar being dragged to another edge.
#[derive(Clone)]
pub struct DraggedBar {
    /// The bar's window.
    pub window: WindowId,
    /// Which bar.
    pub bar: BarId,
}

impl Render for DraggedBar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .border_1()
            .rounded_md()
            .child(self.bar.as_str().to_owned())
    }
}

/// What the host tells a reader window to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// The window's part of the layout.
    pub reader: Reader,
    /// The workspace in use.
    pub preset: Preset,
    /// The panels on screen somewhere, for the bars' toggles.
    pub shown: Vec<PanelId>,
    /// Whether this window's state chooses the layout.
    pub main: bool,
    /// The window state whose layout is in use.
    pub state: WindowState,
}

/// `F6` goes forward and `Shift+F6` back; other keys are not the host's.
pub(super) fn f6_direction(event: &KeyDownEvent) -> Option<Direction> {
    let keystroke = &event.keystroke;
    let modifiers = keystroke.modifiers;
    let plain = !(modifiers.control || modifiers.alt || modifiers.platform || modifiers.function);
    (keystroke.key == "f6" && plain).then_some(if modifiers.shift {
        Direction::Backward
    } else {
        Direction::Forward
    })
}

/// Runs `change` on the host once the current event is over: it edits the
/// windows, this one included.
pub(super) fn defer_host(
    host: &WeakEntity<DockHost>,
    cx: &mut App,
    change: impl FnOnce(&mut DockHost, &mut Context<DockHost>) + 'static,
) {
    let host = host.clone();
    cx.defer(move |cx| {
        if let Some(host) = host.upgrade() {
            host.update(cx, change);
        }
    });
}

/// Hands `F6` and `Shift+F6` in the window `from` to the host.
fn cycle_on_f6(
    host: &WeakEntity<DockHost>,
    from: &WindowId,
    event: &KeyDownEvent,
    cx: &mut App,
) -> bool {
    let Some(direction) = f6_direction(event) else {
        return false;
    };
    let from = from.clone();
    defer_host(host, cx, move |host, cx| {
        host.cycle_focus(&from, direction, cx)
    });
    true
}

/// The state a window is shown in.
pub(super) fn window_state(window: &Window) -> WindowState {
    if window.is_fullscreen() {
        WindowState::Fullscreen
    } else if window.is_maximized() {
        WindowState::Maximized
    } else {
        WindowState::Normal
    }
}

/// A bar's button, in a box tests can find by `name`.
fn findable(name: String, button: Button) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("{name}-item")))
        .child(button)
        .test_support()
}

/// The dock side that shares `edge`, if any.
const fn edge_side(edge: Edge) -> Option<DockSide> {
    match edge {
        Edge::Left => Some(DockSide::Left),
        Edge::Right => Some(DockSide::Right),
        Edge::Bottom => Some(DockSide::Bottom),
        Edge::Top => None,
    }
}

/// The root of a reader window.
pub struct DockWindow {
    host: WeakEntity<DockHost>,
    id: WindowId,
    area: Entity<DockArea>,
    panels: BTreeMap<PanelId, Entity<DockPanel>>,
    main_focus: FocusHandle,
    snapshot: Snapshot,
    pub(super) chrome: EdgeChrome,
    _bounds: Option<Subscription>,
}

/// Saves the layout a moment after the window moved or was resized.
fn save_on_move<V: 'static>(
    host: &WeakEntity<DockHost>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Subscription {
    let host = host.clone();
    cx.observe_window_bounds(window, move |_, _, cx| {
        defer_host(&host, cx, DockHost::schedule_save);
    })
}

/// Whether the window whose root is `root` shows `view` as its page view:
/// as the root itself, or in the page view panel of a docking window.
pub fn shows_page_view(root: AnyView, view: EntityId, cx: &App) -> bool {
    if root.entity_id() == view {
        return true;
    }
    let root = root
        .downcast::<Root>()
        .map_or_else(|root| root, |root| root.read(cx).view().clone());
    root.downcast::<DockWindow>().is_ok_and(|window| {
        window
            .read(cx)
            .host
            .upgrade()
            .is_some_and(|host| host.read(cx).shows_main(view, cx))
    })
}

impl DockWindow {
    pub(super) fn new(
        host: WeakEntity<DockHost>,
        id: WindowId,
        area: Entity<DockArea>,
        panels: BTreeMap<PanelId, Entity<DockPanel>>,
        main_focus: FocusHandle,
        snapshot: Snapshot,
    ) -> Self {
        Self {
            host,
            id,
            area,
            panels,
            main_focus,
            snapshot,
            chrome: EdgeChrome::new(),
            _bounds: None,
        }
    }

    /// Saves the layout when the window moves or is resized.
    pub(super) fn watch_bounds(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._bounds = Some(save_on_move(&self.host, window, cx));
    }

    /// The page view's keyboard handle changed.
    pub(super) fn set_main_focus(&mut self, focus: FocusHandle) {
        self.main_focus = focus;
    }

    /// The reveal layer.
    pub fn chrome(&self) -> &EdgeChrome {
        &self.chrome
    }

    /// The window's dock area.
    pub fn area(&self) -> &Entity<DockArea> {
        &self.area
    }

    /// Draws from `snapshot` from now on.
    pub(super) fn show(&mut self, id: WindowId, snapshot: Snapshot, cx: &mut Context<Self>) {
        if self.id != id || self.snapshot != snapshot {
            self.id = id;
            self.snapshot = snapshot;
            cx.notify();
        }
    }

    /// Reveals `edge` once, for a command or the keyboard.
    pub(super) fn reveal(
        &mut self,
        edge: Edge,
        request: StateRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chrome.configure(&self.snapshot.reader);
        if self.chrome.request(edge, request) {
            cx.notify();
        }
        self.schedule_wake(window, cx);
    }

    fn pointer(
        &mut self,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.pointer(position, window.viewport_size()) {
            cx.notify();
        }
        self.schedule_wake(window, cx);
    }

    /// Follows the pointer anywhere in the window, over whatever is drawn
    /// there: a panel's content may take the pointer from the elements
    /// below it, but the edges must still see it.
    fn pointer_tracker(&self, cx: &Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                let moved = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = moved.update(cx, |this, cx| {
                            this.pointer(Some(event.position), window, cx);
                        });
                    }
                });
                let left = this.clone();
                window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = left.update(cx, |this, cx| this.pointer(None, window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }

    /// Sets a wake-up for the earliest pending show or hide, unless one is
    /// already set for it.
    fn schedule_wake(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let due = self.chrome.next_wakeup();
        if due == self.chrome.due {
            return;
        }
        self.chrome.due = due;
        let now = self.chrome.now();
        self.chrome.wake = due.map(|due| {
            let timer = cx.background_executor().timer(due.saturating_sub(now));
            cx.spawn_in(window, async move |this, cx| {
                timer.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    // The timer never fires early, so the deadline has passed.
                    let now = this.chrome.now().max(due);
                    this.chrome.due = None;
                    if this.chrome.tick(now) {
                        cx.notify();
                    }
                    this.schedule_wake(window, cx);
                });
            })
        });
    }

    /// A tab dragged to `position` tears off into a floating window once it
    /// is far enough outside this one.
    pub(super) fn drag_moved(
        &mut self,
        panel: KitPanelId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let size = window.viewport_size();
        let pointer = lt_layout::Point::new(f32::from(position.x), f32::from(position.y));
        let area = lt_layout::Size::new(f32::from(size.width), f32::from(size.height));
        if !drag::tears_off(pointer, area) {
            return;
        }
        cx.stop_active_drag(window);
        let origin = window.bounds().origin;
        let origin = lt_layout::Point::new(f32::from(origin.x), f32::from(origin.y));
        let bounds = drag::torn_off_bounds(origin, pointer, drag::FLOATING_SIZE);
        defer_host(&self.host, cx, move |host, cx| {
            host.tear_off(panel, bounds, cx)
        });
    }

    /// The dock the reveal layer draws on `edge`: an open dock there, if the
    /// edge is not pinned.
    fn overlaid_tree(&self, edge: Edge) -> Option<&DockTree> {
        let reader = &self.snapshot.reader;
        if reader.edge(edge).mode == RevealMode::Pinned {
            return None;
        }
        reader
            .docks
            .get(&edge_side(edge)?)
            .filter(|dock| dock.open)
            .map(|dock| &dock.tree)
    }

    /// The panels the reveal layer draws on `edge`: the shown tab of every
    /// tab group of its dock.
    fn overlaid_panels(&self, edge: Edge) -> Vec<&Entity<DockPanel>> {
        self.overlaid_tree(edge)
            .map(|tree| {
                tree.active_panels()
                    .into_iter()
                    .filter_map(|panel| self.panels.get(panel))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Lays a dock tree out as the reveal layer draws it: a split's slots
    /// along its axis in proportion to their weights, each tab group as its
    /// shown panel.
    fn tree_element(&self, tree: &DockTree) -> AnyElement {
        match tree {
            DockTree::Tabs { .. } => {
                let panel = tree.active_panel().and_then(|panel| self.panels.get(panel));
                div()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .border_1()
                    .children(panel.cloned())
                    .into_any_element()
            }
            DockTree::Split { axis, slots } => {
                let total: f32 = slots.iter().map(|slot| slot.weight).sum();
                let split = div().size_full().flex();
                let split = match axis {
                    Axis::Horizontal => split.flex_row(),
                    Axis::Vertical => split.flex_col(),
                };
                split
                    .children(slots.iter().map(|slot| {
                        let share = relative(slot.weight / total);
                        let cell = div()
                            .min_w_0()
                            .min_h_0()
                            .child(self.tree_element(&slot.node));
                        match axis {
                            Axis::Horizontal => cell.h_full().w(share),
                            Axis::Vertical => cell.w_full().h(share),
                        }
                    }))
                    .into_any_element()
            }
        }
    }

    /// Feeds the focus inside each overlaid dock to its edge. When an edge
    /// hid around the keyboard, the keyboard goes back to the page, once the
    /// frame is drawn, if this window shows it.
    fn follow_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let observed: Vec<_> = Edge::ALL
            .into_iter()
            .map(|edge| {
                let focus = self.overlaid_panels(edge).into_iter().fold(
                    FocusObservation::default(),
                    |seen, panel| {
                        let focus = panel.read(cx).focus_observation(window, cx);
                        FocusObservation {
                            keyboard_within: seen.keyboard_within || focus.keyboard_within,
                            keyboard_text_input: seen.keyboard_text_input
                                || focus.keyboard_text_input,
                            logical_within: seen.logical_within || focus.logical_within,
                            logical_text_input: seen.logical_text_input || focus.logical_text_input,
                        }
                    },
                );
                (edge, focus)
            })
            .collect();
        let mut stranded = false;
        for (edge, focus) in observed {
            self.chrome.focus(edge, focus);
            stranded |= focus.logical_within && !self.chrome.visible(edge);
        }
        let shows_page = self
            .snapshot
            .reader
            .center
            .as_ref()
            .is_some_and(|center| center.contains(&PanelKind::Viewer.id()));
        if stranded && shows_page {
            cx.defer_in(window, |this, window, cx| this.main_focus.focus(window, cx));
        }
    }

    /// The buttons of one bar, and the grip that drags it to another edge.
    fn bar(&self, bar: &Bar, vertical: bool) -> AnyElement {
        let grip = div()
            .id(SharedString::from(format!("bar-grip-{}", bar.id.as_str())))
            .role(Role::Button)
            .aria_label(format!("Move the {} bar", bar.id.as_str()))
            .flex_shrink_0()
            .w(px(if vertical { BAR } else { 8.0 }))
            .h(px(if vertical { 8.0 } else { BAR }))
            .on_drag(
                DraggedBar {
                    window: self.id.clone(),
                    bar: bar.id.clone(),
                },
                |dragged, _, _, cx| cx.new(|_| dragged.clone()),
            )
            .test_support();
        let mut row = div()
            .id(SharedString::from(format!("bar-{}", bar.id.as_str())))
            .role(Role::Toolbar)
            .aria_label(bar.id.as_str().to_owned())
            .flex()
            .gap_1()
            .child(grip);
        row = if vertical {
            row.flex_col()
        } else {
            row.flex_row()
        };
        for item in &bar.items {
            row = match item {
                BarItem::Workspaces => row.children(Preset::ALL.map(|preset| {
                    let host = self.host.clone();
                    let name = format!("workspace-{}", preset.id());
                    let button = Button::new(SharedString::from(name.clone()))
                        .label(preset.title())
                        .selected(preset == self.snapshot.preset)
                        .on_click(move |_, _, cx| {
                            defer_host(&host, cx, move |host, cx| {
                                host.switch_workspace(preset, cx);
                            });
                        });
                    findable(name, button)
                })),
                BarItem::Panel(panel) => {
                    let title = PanelKind::of(panel)
                        .map_or_else(|| panel.as_str().to_owned(), |kind| kind.title().to_owned());
                    let (host, toggled) = (self.host.clone(), panel.clone());
                    let name = format!("bar-panel-{}-{}", bar.id.as_str(), panel.as_str());
                    let button = Button::new(SharedString::from(name.clone()))
                        .label(title)
                        .selected(self.snapshot.shown.contains(panel))
                        .on_click(move |_, _, cx| {
                            let panel = toggled.clone();
                            defer_host(&host, cx, move |host, cx| host.toggle_panel(&panel, cx));
                        });
                    row.child(findable(name, button))
                }
            };
        }
        row.into_any_element()
    }

    /// The bars on `edge`, side by side across it.
    fn bars(&self, edge: Edge) -> Option<AnyElement> {
        let bars = self.snapshot.reader.bars.on(edge);
        if bars.is_empty() {
            return None;
        }
        let vertical = matches!(edge, Edge::Left | Edge::Right);
        let strip = div()
            .id(SharedString::from(format!("bars-{edge:?}")))
            .flex()
            .gap_2()
            .p_1()
            .children(bars.iter().map(|bar| self.bar(bar, vertical)));
        Some(if vertical {
            strip.flex_col().h_full().into_any_element()
        } else {
            strip.flex_row().w_full().into_any_element()
        })
    }

    /// The bars and the shown panel of an edge in overlay or auto-hide mode,
    /// over the content, while the edge is up.
    fn overlay(&self, edge: Edge, cx: &App) -> Option<AnyElement> {
        let drawn = self.chrome.drawn(edge);
        drawn.set(None);
        let reader = &self.snapshot.reader;
        if reader.edge(edge).mode == RevealMode::Pinned || !self.chrome.visible(edge) {
            return None;
        }
        let bars = self.bars(edge);
        let tree = self.overlaid_tree(edge);
        if bars.is_none() && tree.is_none() {
            return None;
        }
        let dock_depth = edge_side(edge)
            .and_then(|side| reader.docks.get(&side))
            .filter(|_| tree.is_some())
            .map_or(0.0, |dock| dock.size);
        let depth = bars.as_ref().map_or(0.0, |_| BAR + 8.0) + dock_depth;
        // The layer takes the pointer from the page under it.
        let layer = div()
            .id(SharedString::from(format!("edge-{edge:?}")))
            .absolute()
            .occlude()
            .flex()
            .bg(cx.theme().background)
            .child(
                canvas(
                    move |bounds, _, _| drawn.set(Some(bounds)),
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            );
        let layer = match edge {
            Edge::Left => layer.left_0().top_0().bottom_0().w(px(depth)).flex_row(),
            Edge::Right => layer
                .right_0()
                .top_0()
                .bottom_0()
                .w(px(depth))
                .flex_row_reverse(),
            Edge::Top => layer.left_0().right_0().top_0().h(px(depth)).flex_col(),
            Edge::Bottom => layer
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(depth))
                .flex_col_reverse(),
        };
        Some(
            layer
                .children(bars)
                .children(tree.map(|tree| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .size_full()
                        .child(self.tree_element(tree))
                }))
                .into_any_element(),
        )
    }

    /// Strips at every edge that take a dropped bar while one is dragged.
    fn drop_zones(&self, cx: &App) -> Vec<AnyElement> {
        if !cx.has_active_drag() {
            return Vec::new();
        }
        Edge::ALL
            .into_iter()
            .map(|edge| {
                let host = self.host.clone();
                let zone = div()
                    .id(SharedString::from(format!("bar-drop-{edge:?}")))
                    .absolute()
                    .drag_over::<DraggedBar>(|style, _, _, cx| {
                        style.bg(cx.theme().accent.opacity(0.5))
                    })
                    .on_drop(move |dragged: &DraggedBar, _, cx| {
                        let dragged = dragged.clone();
                        defer_host(&host, cx, move |host, cx| {
                            host.move_bar(&dragged.window, &dragged.bar, edge, cx);
                        });
                    });
                match edge {
                    Edge::Left => zone.left_0().top_0().bottom_0().w(px(BAR)),
                    Edge::Right => zone.right_0().top_0().bottom_0().w(px(BAR)),
                    Edge::Top => zone.top_0().left_0().right_0().h(px(BAR)),
                    Edge::Bottom => zone.bottom_0().left_0().right_0().h(px(BAR)),
                }
                .into_any_element()
            })
            .collect()
    }
}

impl Render for DockWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The host keeps one layout for each window state.
        let state = window_state(window);
        if self.snapshot.main && self.snapshot.state != state {
            defer_host(&self.host, cx, move |host, cx| {
                host.set_window_state(state, cx)
            });
        }
        self.chrome.configure(&self.snapshot.reader);
        self.follow_focus(window, cx);
        let pinned = |edge: Edge| self.snapshot.reader.edge(edge).mode == RevealMode::Pinned;
        let strip = |edge: Edge| pinned(edge).then(|| self.bars(edge)).flatten();
        let middle = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row()
            .children(strip(Edge::Left))
            .child(div().flex_1().min_w_0().h_full().child(self.area.clone()))
            .children(strip(Edge::Right));
        let overlays: Vec<_> = Edge::ALL
            .into_iter()
            .filter_map(|edge| self.overlay(edge, cx))
            .collect();
        let (host, id) = (self.host.clone(), self.id.clone());
        let element = div()
            .id("dock-window")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(|this, _: &KeyDownEvent, window, cx| {
                this.chrome.key_down();
                this.schedule_wake(window, cx);
            }))
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if cycle_on_f6(&host, &id, event, cx) {
                    cx.stop_propagation();
                }
            })
            .child(self.pointer_tracker(cx))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DragPanel>, window, cx| {
                    let panel = event.drag(cx).panel();
                    this.drag_moved(panel, event.event.position, window, cx);
                }),
            )
            .children(strip(Edge::Top))
            .child(middle)
            .children(strip(Edge::Bottom))
            .children(overlays)
            .children(self.drop_zones(cx));
        self.schedule_wake(window, cx);
        element
    }
}

/// The root of a floating window: one panel in a dock area of its own.
pub struct FloatWindow {
    host: WeakEntity<DockHost>,
    id: WindowId,
    area: Entity<DockArea>,
    _bounds: Option<Subscription>,
}

impl FloatWindow {
    pub(super) fn new(host: WeakEntity<DockHost>, id: WindowId, area: Entity<DockArea>) -> Self {
        Self {
            host,
            id,
            area,
            _bounds: None,
        }
    }

    /// Saves the layout when the window moves or is resized.
    pub(super) fn watch_bounds(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._bounds = Some(save_on_move(&self.host, window, cx));
    }

    /// The window's dock area.
    pub fn area(&self) -> &Entity<DockArea> {
        &self.area
    }
}

impl Render for FloatWindow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (host, id) = (self.host.clone(), self.id.clone());
        div()
            .id("float-window")
            .size(relative(1.0))
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if cycle_on_f6(&host, &id, event, cx) {
                    cx.stop_propagation();
                }
            })
            .child(self.area.clone())
    }
}
