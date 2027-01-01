//! The probe controller: windows, panels, the layout model, the control channel.
//!
//! `Probe` holds the `lt-layout` [`Layout`] as the model and the live GPUI
//! windows as its realisation. Before any edit or dump it reads Kit's dock
//! state back into the model, so the two cannot drift; every operation logs
//! what it did to the event stream.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::StreamExt as _;
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::component::dock::{DockArea, DockEvent, DockSkin, panel_handle};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, ClipboardEntry, ClipboardItem, Context, Entity,
    Focusable as _, Global, Image, ImageFormat, Pixels, TitlebarOptions, Window, WindowBounds,
    WindowOptions, point, px, size,
};
use lt_layout::dock::DockTree;
use lt_layout::geometry::{Point, Rect, Size};
use lt_layout::monitors::{Monitor, MonitorId, PlacementPolicy, WindowPlacement, WindowState};
use lt_layout::persist::{self, Loaded};
use lt_layout::window::{
    Dock, DockSide, FloatingPanel, Reader, WindowContent, WindowId, WindowLayout,
};
use lt_layout::{Layout, PanelId};
use serde_json::{Value, json};

use crate::bridge::{self, layout_from_tree, placement, reader_from_state};
use crate::command::{Command, Field};
use crate::events::EventLog;
use crate::panels::{PanelKind, ProbePanel};
use crate::reader::{FloatView, ReaderView};

/// Application id the probe's windows carry.
pub const APP_ID: &str = "leafturn.spike-a";

/// Global handle to the controller, for callbacks that only have an `App`.
pub struct ProbeHandle(pub Entity<Probe>);

impl Global for ProbeHandle {}

/// Ask the controller to detach a panel once the current event finishes.
pub fn request_detach(id: &PanelId, window: &mut Window, cx: &mut App) {
    let Some(probe) = cx
        .try_global::<ProbeHandle>()
        .map(|handle| handle.0.clone())
    else {
        return;
    };
    let id = id.clone();
    window.defer(cx, move |_, cx| {
        probe.update(cx, |probe, cx| probe.detach(&id, cx));
    });
}

enum WindowView {
    Reader(Entity<ReaderView>),
    Float(#[allow(dead_code)] Entity<FloatView>),
}

struct OpenWindow {
    handle: AnyWindowHandle,
    area: Entity<DockArea>,
    view: WindowView,
}

/// The controller entity.
pub struct Probe {
    events: EventLog,
    layout: Layout,
    pool: BTreeMap<PanelId, Entity<ProbePanel>>,
    windows: BTreeMap<WindowId, OpenWindow>,
    sample_file: Option<PathBuf>,
    floats: u32,
}

fn id(text: &str) -> PanelId {
    PanelId::new(text).expect("the preset uses valid identifiers")
}

/// The built-in layout: viewer in the middle, bookshelf and page list on the
/// left, info below, settings on the right.
pub fn classic_layout(monitor: MonitorId) -> Layout {
    let tabs = |names: &[&str]| DockTree::tabs(names.iter().map(|name| id(name)));
    let dock = |tree, size| Dock {
        tree,
        size,
        open: true,
    };
    let mut reader = Reader::new(tabs(&["viewer"]));
    reader.docks = BTreeMap::from([
        (
            DockSide::Left,
            dock(tabs(&["bookshelf", "page-list"]), 260.0),
        ),
        (DockSide::Right, dock(tabs(&["settings"]), 300.0)),
        (DockSide::Bottom, dock(tabs(&["info"]), 120.0)),
    ]);
    Layout {
        windows: vec![WindowLayout {
            id: WindowId::new("main").expect("valid id"),
            placement: WindowPlacement {
                monitor,
                bounds: Rect::new(Point::new(0.0, 0.0), Size::new(1100.0, 720.0)),
                state: WindowState::Normal,
            },
            content: WindowContent::Reader(reader),
        }],
    }
}

/// The shown panel of the first tab group in document order.
fn active_panel(tree: &DockTree) -> Option<PanelId> {
    match tree {
        DockTree::Tabs { panels, active } => panels.get(*active).cloned(),
        DockTree::Split { slots, .. } => slots.first().and_then(|slot| active_panel(&slot.node)),
    }
}

/// GPUI's window bounds for a restored window state.
pub fn window_bounds_for(state: WindowState, bounds: Bounds<Pixels>) -> WindowBounds {
    match state {
        WindowState::Normal => WindowBounds::Windowed(bounds),
        WindowState::Maximized => WindowBounds::Maximized(bounds),
        WindowState::Fullscreen => WindowBounds::Fullscreen(bounds),
    }
}

/// The monitors GPUI reports, in the model's terms.
pub fn monitors(cx: &App) -> Vec<Monitor> {
    let primary = cx.primary_display().map(|display| display.id());
    cx.displays()
        .iter()
        .map(|display| {
            let bounds = display.bounds();
            Monitor {
                id: monitor_id(display.as_ref()),
                bounds: Rect::new(
                    Point::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    Size::new(f32::from(bounds.size.width), f32::from(bounds.size.height)),
                ),
                scale: 1.0,
                primary: Some(display.id()) == primary,
            }
        })
        .collect()
}

fn monitor_id(display: &dyn gpui_kit::PlatformDisplay) -> MonitorId {
    let name = display
        .uuid()
        .map(|uuid| uuid.to_string())
        .unwrap_or_else(|_| format!("display-{:?}", display.id()));
    MonitorId::new(name).expect("a display name is never empty")
}

fn window_info(window: &Window, cx: &App) -> Value {
    let bounds = window.bounds();
    let viewport = window.viewport_size();
    json!({
        "scale": window.scale_factor(),
        "bounds": {
            "x": f32::from(bounds.origin.x), "y": f32::from(bounds.origin.y),
            "w": f32::from(bounds.size.width), "h": f32::from(bounds.size.height),
        },
        "viewport": { "w": f32::from(viewport.width), "h": f32::from(viewport.height) },
        "active": window.is_window_active(),
        "display": window.display(cx).map(|d| monitor_id(d.as_ref()).as_str().to_owned()),
    })
}

/// Log bounds, scale and activation changes of a window.
fn observe_window<T: 'static>(
    events: &EventLog,
    label: String,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let (bounds_events, bounds_label) = (events.clone(), label.clone());
    cx.observe_window_bounds(window, move |_, window, cx| {
        bounds_events.emit(
            "window.bounds",
            json!({ "window": bounds_label, "info": window_info(window, cx) }),
        );
    })
    .detach();
    let (active_events, active_label) = (events.clone(), label);
    cx.observe_window_activation(window, move |_, window, cx| {
        active_events.emit(
            "window.activation",
            json!({ "window": active_label, "info": window_info(window, cx) }),
        );
    })
    .detach();
}

impl Probe {
    /// A controller with an empty model; call [`Self::open_layout`] next. The
    /// sample file is `None` when it could not be created safely, and then no
    /// drag tile is offered.
    pub fn new(events: EventLog, sample_file: Option<PathBuf>) -> Self {
        Self {
            events,
            layout: Layout {
                windows: Vec::new(),
            },
            pool: BTreeMap::new(),
            windows: BTreeMap::new(),
            sample_file,
            floats: 0,
        }
    }

    /// The layout model.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The open windows' identities, in model order.
    pub fn window_ids(&self) -> Vec<WindowId> {
        self.windows.keys().cloned().collect()
    }

    /// The panel entity for `panel`, if the pool has it.
    pub fn panel(&self, panel: &PanelId) -> Option<&Entity<ProbePanel>> {
        self.pool.get(panel)
    }

    /// The GPUI handle of an open window.
    pub fn window_handle(&self, window: &WindowId) -> Option<AnyWindowHandle> {
        self.windows.get(window).map(|open| open.handle)
    }

    /// The dock area of an open window.
    pub fn area(&self, window: &WindowId) -> Option<&Entity<DockArea>> {
        self.windows.get(window).map(|open| &open.area)
    }

    /// The reader view of an open reader window.
    pub fn reader_view(&self, window: &WindowId) -> Option<&Entity<ReaderView>> {
        match &self.windows.get(window)?.view {
            WindowView::Reader(view) => Some(view),
            WindowView::Float(_) => None,
        }
    }

    fn policy(cx: &App) -> PlacementPolicy {
        if cx.compositor_name() == "Wayland" {
            PlacementPolicy::SizeOnly
        } else {
            PlacementPolicy::Absolute
        }
    }

    /// Open every window of `layout`, placing each on the monitors that exist.
    pub fn open_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        let monitors = monitors(cx);
        let plan = match layout.restore_placements(&monitors, Self::policy(cx)) {
            Ok(plan) => plan,
            Err(error) => {
                self.events.emit(
                    "layout.restore.failed",
                    json!({ "error": error.to_string() }),
                );
                return;
            }
        };
        self.layout = layout;
        for (window_id, placed) in plan {
            self.events.emit(
                "layout.restore.plan",
                json!({
                    "window": window_id.as_str(),
                    "monitor": placed.monitor.as_str(),
                    "origin": placed.origin.map(|p| [p.x, p.y]),
                    "size": [placed.size.width, placed.size.height],
                    "fallback": placed.fallback.as_ref().map(|f| format!("{f:?}")),
                }),
            );
            let Some(window_layout) = self.layout.window(&window_id).cloned() else {
                continue;
            };
            let origin = placed.origin.unwrap_or(Point::new(0.0, 0.0));
            let bounds = Bounds::new(
                point(px(origin.x), px(origin.y)),
                size(px(placed.size.width), px(placed.size.height)),
            );
            match window_layout.content {
                WindowContent::Reader(reader) => {
                    self.open_reader(&window_id, &reader, bounds, placed.state, cx)
                }
                WindowContent::Panel(floating) => {
                    self.open_float(&window_id, &floating, bounds, placed.state, cx)
                }
            }
        }
    }

    fn panel_entity(&mut self, panel: &PanelId, cx: &mut App) -> Option<Entity<ProbePanel>> {
        if let Some(existing) = self.pool.get(panel) {
            return Some(existing.clone());
        }
        let created = ProbePanel::new(
            panel.clone(),
            self.sample_file.clone(),
            self.events.clone(),
            cx,
        )?;
        self.pool.insert(panel.clone(), created.clone());
        Some(created)
    }

    fn window_options(title: &str, bounds: Bounds<Pixels>, state: WindowState) -> WindowOptions {
        WindowOptions {
            window_bounds: Some(window_bounds_for(state, bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.to_owned().into()),
                ..Default::default()
            }),
            app_id: Some(APP_ID.to_owned()),
            ..Default::default()
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the spike's windows carry its own app id, not Leafturn's"
    )]
    fn open_reader(
        &mut self,
        window_id: &WindowId,
        reader: &Reader,
        bounds: Bounds<Pixels>,
        state: WindowState,
        cx: &mut Context<Self>,
    ) {
        for panel in reader.panels() {
            self.panel_entity(panel, cx);
        }
        let (events, pool, edges) = (self.events.clone(), self.pool.clone(), reader.edges.clone());
        let model = reader.clone();
        let label = window_id.as_str().to_owned();
        let title = format!("spike-a {label}");
        let opened = gpui_kit::open_window(
            Self::window_options(&title, bounds, state),
            cx,
            move |window, cx| {
                let area = cx.new(|cx| {
                    DockArea::new(label.clone(), Some(1), window, cx)
                        .with_renderer(DockSkin::new(cx))
                });
                apply_reader(&area, &model, &pool, window, cx);
                cx.new(|cx| {
                    observe_window(&events, label.clone(), window, cx);
                    ReaderView::new(area.clone(), events.clone(), &edges, window, cx)
                })
            },
        );
        match opened {
            Ok((handle, view)) => {
                let area = view.read(cx).area().clone();
                self.refresh_regions(&view, &area, cx);
                // Kit selecting another tab on its own (a click) changes the
                // shown panel without the controller's help.
                let followed = window_id.clone();
                cx.subscribe(&area, move |probe, area, event: &DockEvent, cx| {
                    if matches!(event, DockEvent::LayoutChanged)
                        && let Some(view) = probe.reader_view(&followed).cloned()
                    {
                        probe.refresh_regions(&view, &area, cx);
                    }
                })
                .detach();
                self.windows.insert(
                    window_id.clone(),
                    OpenWindow {
                        handle,
                        area,
                        view: WindowView::Reader(view),
                    },
                );
                self.events.emit(
                    "window.opened",
                    json!({ "window": window_id.as_str(), "kind": "reader" }),
                );
            }
            Err(error) => self
                .events
                .emit("window.open_failed", json!({ "error": error.to_string() })),
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the spike's windows carry its own app id, not Leafturn's"
    )]
    fn open_float(
        &mut self,
        window_id: &WindowId,
        floating: &FloatingPanel,
        bounds: Bounds<Pixels>,
        state: WindowState,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.panel_entity(&floating.panel, cx) else {
            return;
        };
        let (events, label) = (self.events.clone(), window_id.as_str().to_owned());
        let title = format!("spike-a {label}: {}", floating.panel.as_str());
        let opened = gpui_kit::open_window(
            Self::window_options(&title, bounds, state),
            cx,
            move |window, cx| {
                let area = cx.new(|cx| {
                    DockArea::new(label.clone(), Some(1), window, cx)
                        .with_renderer(DockSkin::new(cx))
                });
                let layout = gpui_kit::component::dock::DockLayout::tabs()
                    .panel_view(panel_handle(panel), cx);
                area.update(cx, |area, cx| area.set_center(layout, window, cx));
                cx.new(|cx| {
                    observe_window(&events, label.clone(), window, cx);
                    FloatView::new(area)
                })
            },
        );
        match opened {
            Ok((handle, view)) => {
                let area = view.read(cx).area().clone();
                self.windows.insert(
                    window_id.clone(),
                    OpenWindow {
                        handle,
                        area,
                        view: WindowView::Float(view),
                    },
                );
                self.events.emit(
                    "window.opened",
                    json!({ "window": window_id.as_str(), "kind": "float" }),
                );
            }
            Err(error) => self
                .events
                .emit("window.open_failed", json!({ "error": error.to_string() })),
        }
    }

    /// Tell a reader view which handles F6 cycles: the shown tab of each region
    /// of *that window*, read from its live dock so a tab Kit selected by
    /// itself is followed, and never a panel mounted in another window.
    fn refresh_regions(
        &self,
        view: &Entity<ReaderView>,
        area: &Entity<DockArea>,
        cx: &mut Context<Self>,
    ) {
        let Ok(live) = reader_from_state(&area.read(cx).dump(cx)) else {
            return;
        };
        let first = |tree: Option<&DockTree>| tree.and_then(active_panel);
        let candidates = [
            ("content", first(live.center.as_ref())),
            (
                "dock.left",
                first(live.docks.get(&DockSide::Left).map(|dock| &dock.tree)),
            ),
            (
                "dock.right",
                first(live.docks.get(&DockSide::Right).map(|dock| &dock.tree)),
            ),
        ];
        let regions: Vec<_> = candidates
            .into_iter()
            .filter_map(|(name, panel)| {
                let panel = panel?;
                let handle = self.pool.get(&panel)?.read(cx).focus_handle(cx);
                let scopes = match name {
                    "content" => vec!["viewer".to_owned()],
                    _ => vec![format!("panel.{}", panel.as_str()), "panel".to_owned()],
                };
                Some((name.to_owned(), scopes, handle))
            })
            .collect();
        view.update(cx, |view, _| view.set_regions(regions));
    }

    /// Rebuild every reader's focus ring after panels moved between windows.
    fn refresh_all_regions(&self, cx: &mut Context<Self>) {
        for open in self.windows.values() {
            if let WindowView::Reader(view) = &open.view {
                self.refresh_regions(view, &open.area, cx);
            }
        }
    }

    /// Read every window's live state back into the model.
    pub fn sync(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<WindowId> = self.windows.keys().cloned().collect();
        for window_id in ids {
            let Some(open) = self.windows.get(&window_id) else {
                continue;
            };
            let handle = open.handle;
            let live_placement = handle
                .update(cx, |_, window, cx| placement_of(window, cx))
                .ok();
            let reader = match &open.view {
                WindowView::Reader(view) => {
                    let state = open.area.read(cx).dump(cx);
                    let edges = view.read(cx).edge_settings();
                    match reader_from_state(&state) {
                        Ok(mut reader) => {
                            reader.edges = edges;
                            Some(reader)
                        }
                        Err(error) => {
                            self.events.emit(
                                "sync.error",
                                json!({ "window": window_id.as_str(), "error": error.to_string() }),
                            );
                            None
                        }
                    }
                }
                WindowView::Float(_) => None,
            };
            if let Some(window_layout) = self.layout.windows.iter_mut().find(|w| w.id == window_id)
            {
                if let Some((monitor, bounds, state)) = live_placement {
                    window_layout.placement.bounds = bounds;
                    window_layout.placement.state = state;
                    match monitor {
                        Some(monitor) => window_layout.placement.monitor = monitor,
                        None => self.events.emit(
                            "sync.display_unknown",
                            json!({ "window": window_id.as_str(), "kept": window_layout.placement.monitor.as_str() }),
                        ),
                    }
                }
                if let (Some(reader), WindowContent::Reader(current)) =
                    (reader, &mut window_layout.content)
                {
                    *current = reader;
                }
            }
        }
    }

    /// Move a panel from its reader window into a new floating window.
    pub fn detach(&mut self, panel: &PanelId, cx: &mut Context<Self>) {
        self.sync(cx);
        self.floats += 1;
        let window_id = WindowId::new(format!("float-{}", self.floats)).expect("valid id");
        let source = self.layout.windows.iter().find_map(|w| match &w.content {
            WindowContent::Reader(r) if r.region_of(panel).is_some() => {
                Some((w.id.clone(), w.placement.clone()))
            }
            _ => None,
        });
        let Some((source_id, source_placement)) = source else {
            self.events.emit(
                "detach.refused",
                json!({ "panel": panel.as_str(), "reason": "not in a reader window" }),
            );
            return;
        };
        let mut placement = source_placement;
        placement.bounds = Rect::new(
            Point::new(
                placement.bounds.origin.x + 60.0,
                placement.bounds.origin.y + 60.0,
            ),
            Size::new(420.0, 360.0),
        );
        placement.state = WindowState::Normal;
        if let Err(error) = self
            .layout
            .detach_panel(panel, window_id.clone(), placement)
        {
            self.events.emit(
                "detach.refused",
                json!({ "panel": panel.as_str(), "reason": error.to_string() }),
            );
            return;
        }
        let Some(entity) = self.pool.get(panel).cloned() else {
            return;
        };
        if let Some(open) = self.windows.get(&source_id) {
            let area = open.area.clone();
            let _ = open.handle.update(cx, |_, window, cx| {
                area.update(cx, |area, cx| area.remove_panel(entity.clone(), window, cx));
            });
        }
        let Some(window_layout) = self.layout.window(&window_id).cloned() else {
            return;
        };
        let WindowContent::Panel(floating) = window_layout.content else {
            return;
        };
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(420.0), px(360.0)));
        self.open_float(&window_id, &floating, bounds, WindowState::Normal, cx);
        self.events.emit("panel.detached", json!({ "panel": panel.as_str(), "window": window_id.as_str(), "from": source_id.as_str() }));
        self.refresh_all_regions(cx);
        self.verify_consistency("detach", cx);
    }

    /// Put a floating window's panel back where it came from.
    pub fn attach(&mut self, window_id: &WindowId, cx: &mut Context<Self>) {
        self.sync(cx);
        let attached = match self.layout.attach_panel(window_id) {
            Ok(attached) => attached,
            Err(error) => {
                self.events.emit(
                    "attach.refused",
                    json!({ "window": window_id.as_str(), "reason": error.to_string() }),
                );
                return;
            }
        };
        let Some(float) = self.windows.remove(window_id) else {
            return;
        };
        let Some(panel) = self
            .layout
            .panels()
            .into_iter()
            .find(|p| self.panel_in_window(&attached.window, p))
            .cloned()
        else {
            return;
        };
        let _ = panel;
        let moved = self.moved_panel(&float, cx);
        let Some(entity) = moved else { return };
        let area = float.area.clone();
        let _ = float.handle.update(cx, |_, window, cx| {
            area.update(cx, |area, cx| area.remove_panel(entity.clone(), window, cx));
            window.remove_window();
        });
        if let Some(open) = self.windows.get(&attached.window) {
            let target = open.area.clone();
            let region = attached.region;
            let size = match region {
                lt_layout::Region::Center => None,
                _ => Some(px(lt_layout::window::DEFAULT_DOCK_SIZE)),
            };
            let kit_placement = match region {
                lt_layout::Region::Center => gpui_kit::component::dock::DockPlacement::Center,
                lt_layout::Region::Left => placement(DockSide::Left),
                lt_layout::Region::Right => placement(DockSide::Right),
                lt_layout::Region::Bottom => placement(DockSide::Bottom),
            };
            let _ = open.handle.update(cx, |_, window, cx| {
                target.update(cx, |area, cx| {
                    area.add_panel_view(
                        panel_handle(entity.clone()),
                        kit_placement,
                        size,
                        window,
                        cx,
                    );
                });
            });
        }
        self.events.emit("panel.attached", json!({ "window": window_id.as_str(), "into": attached.window.as_str(), "region": format!("{:?}", attached.region) }));
        self.refresh_all_regions(cx);
        self.verify_consistency("attach", cx);
    }

    fn panel_in_window(&self, window: &WindowId, panel: &PanelId) -> bool {
        self.layout
            .window(window)
            .is_some_and(|w| match &w.content {
                WindowContent::Reader(r) => r.region_of(panel).is_some(),
                WindowContent::Panel(f) => &f.panel == panel,
            })
    }

    /// The panel entity a floating window hosts, read from its dock.
    fn moved_panel(&self, float: &OpenWindow, cx: &App) -> Option<Entity<ProbePanel>> {
        let state = float.area.read(cx).dump(cx);
        let reader = reader_from_state(&state).ok()?;
        let panel = reader.panels().into_iter().next()?.clone();
        self.pool.get(&panel).cloned()
    }

    /// Check that the model and Kit's live state agree, and log the result.
    fn verify_consistency(&mut self, after: &str, cx: &mut Context<Self>) {
        let mut mismatches = Vec::new();
        for window_layout in &self.layout.windows {
            let name = window_layout.id.as_str();
            let Some(open) = self.windows.get(&window_layout.id) else {
                mismatches.push(format!("{name}: not open"));
                continue;
            };
            let live = reader_from_state(&open.area.read(cx).dump(cx));
            match (&window_layout.content, &open.view, live) {
                (WindowContent::Reader(model), WindowView::Reader(_), Ok(live)) => {
                    let trees = |reader: &Reader| {
                        reader
                            .docks
                            .iter()
                            .map(|(side, dock)| (*side, dock.tree.clone()))
                            .collect::<Vec<_>>()
                    };
                    if live.center != model.center || trees(&live) != trees(model) {
                        mismatches.push(format!("{name}: dock differs from the model"));
                    }
                }
                (WindowContent::Panel(floating), WindowView::Float(_), Ok(live)) => {
                    if live.panels() != [&floating.panel] || !live.docks.is_empty() {
                        mismatches.push(format!("{name}: does not host exactly its panel"));
                    }
                }
                (_, _, Err(error)) => mismatches.push(format!("{name}: {error}")),
                _ => mismatches.push(format!("{name}: window kind differs from the model")),
            }
        }
        for open_id in self.windows.keys() {
            if self.layout.window(open_id).is_none() {
                mismatches.push(format!("{}: open but not in the model", open_id.as_str()));
            }
        }
        let panels = self.layout.panels().len();
        self.events.emit(
            "layout.consistent",
            json!({ "after": after, "ok": mismatches.is_empty(), "mismatches": mismatches, "panels": panels }),
        );
    }

    /// Write the layout as TOML.
    pub fn dump_layout(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.sync(cx);
        match persist::dump(&self.layout) {
            Ok(text) => match std::fs::write(path, &text) {
                Ok(()) => self.events.emit(
                    "layout.dumped",
                    json!({ "path": path.display().to_string(), "bytes": text.len() }),
                ),
                Err(error) => self
                    .events
                    .emit("layout.dump_failed", json!({ "error": error.to_string() })),
            },
            Err(error) => self
                .events
                .emit("layout.dump_failed", json!({ "error": error.to_string() })),
        }
    }

    /// Close every window and rebuild them from a layout file.
    pub fn restore_layout(&mut self, path: &Path, cx: &mut Context<Self>) {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                self.events.emit(
                    "layout.restore.failed",
                    json!({ "error": error.to_string() }),
                );
                return;
            }
        };
        let layout = match persist::load_or_preset(&text, || classic_layout(first_monitor(cx))) {
            Loaded::Restored(layout) => layout,
            Loaded::Fallback { reason, preset } => {
                self.events.emit(
                    "layout.restore.fallback",
                    json!({ "reason": reason.to_string() }),
                );
                preset
            }
        };
        // Open the new windows before closing the old ones: GPUI quits the
        // application the moment the last window closes.
        let previous = std::mem::take(&mut self.windows);
        self.open_layout(layout, cx);
        for open in previous.into_values() {
            let _ = open
                .handle
                .update(cx, |_, window, _| window.remove_window());
        }
        self.events
            .emit("layout.restored", json!({ "windows": self.windows.len() }));
    }

    /// Log the state of every window.
    pub fn snapshot(&mut self, cx: &mut Context<Self>) {
        let displays = monitors(cx).len();
        for (window_id, open) in &self.windows {
            let reader = match &open.view {
                WindowView::Reader(view) => Some(view.clone()),
                WindowView::Float(_) => None,
            };
            let observed = open
                .handle
                .update(cx, |_, window, cx| {
                    let actual = reader
                        .as_ref()
                        .and_then(|view| view.read(cx).actual_focus(window, cx));
                    (window_info(window, cx), actual)
                })
                .ok();
            let (region, top, right) = match &open.view {
                WindowView::Reader(view) => {
                    let view = view.read(cx);
                    (
                        view.focused_region(),
                        Some(view.is_visible(lt_layout::Edge::Top)),
                        Some(view.is_visible(lt_layout::Edge::Right)),
                    )
                }
                WindowView::Float(_) => (None, None, None),
            };
            self.events.emit(
                "snapshot",
                json!({
                    "window": window_id.as_str(),
                    "info": observed.as_ref().map(|(info, _)| info),
                    "focused_region": region,
                    "actual_focus": observed.as_ref().and_then(|(_, actual)| actual.clone()),
                    "top_visible": top,
                    "right_visible": right,
                    "compositor": cx.compositor_name(),
                    "displays": displays,
                }),
            );
        }
        for (panel_id, panel) in &self.pool {
            let panel = panel.read(cx);
            if panel.kind() == PanelKind::Settings {
                let field = panel.probe_field().read(cx);
                self.events.emit(
                    "snapshot.field",
                    json!({
                        "panel": panel_id.as_str(),
                        "probe_text": field.text(),
                        "probe_marked": field.marked().map(|r| [r.start, r.end]),
                        "kit_text": panel.kit_input().map(|i| i.read(cx).value().to_string()),
                    }),
                );
            }
        }
    }

    fn clipboard_write_image(&self, cx: &mut Context<Self>) {
        let bytes = test_image_png();
        let digest = fnv1a(&bytes);
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
            ImageFormat::Png,
            bytes.clone(),
        )));
        self.events.emit(
            "clipboard.wrote_image",
            json!({ "bytes": bytes.len(), "fnv1a": digest }),
        );
    }

    fn clipboard_read(&self, cx: &mut Context<Self>) {
        let entries: Vec<Value> = match cx.read_from_clipboard() {
            None => Vec::new(),
            Some(item) => item
                .entries()
                .iter()
                .map(|entry| match entry {
                    ClipboardEntry::String(text) => json!({ "kind": "text", "text": text.text() }),
                    ClipboardEntry::Image(image) => json!({
                        "kind": "image",
                        "format": format!("{:?}", image.format),
                        "bytes": image.bytes().len(),
                        "fnv1a": fnv1a(image.bytes()),
                    }),
                    ClipboardEntry::ExternalPaths(paths) => json!({
                        "kind": "paths",
                        "paths": paths.paths().iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    }),
                })
                .collect(),
        };
        self.events
            .emit("clipboard.read", json!({ "entries": entries }));
    }

    fn focus_field(&self, field: Field, cx: &mut Context<Self>) {
        let Some(panel) = self.pool.get(&id("settings")) else {
            return;
        };
        let Some(open) = self
            .windows
            .values()
            .find(|open| matches!(open.view, WindowView::Reader(_)))
        else {
            return;
        };
        let panel = panel.clone();
        let _ = open.handle.update(cx, |_, window, cx| {
            let handle = match field {
                Field::Probe => panel.read(cx).probe_field().read(cx).focus_handle(cx),
                Field::Kit => match panel.read(cx).kit_input() {
                    Some(input) => input.read(cx).focus_handle(cx),
                    None => return,
                },
            };
            window.focus(&handle, cx);
        });
        self.events
            .emit("focus.field", json!({ "field": format!("{field:?}") }));
    }

    /// Run one control command and log its outcome.
    pub fn execute(&mut self, command: Command, cx: &mut Context<Self>) {
        self.events.emit(
            "command.begin",
            json!({ "command": format!("{command:?}") }),
        );
        match command {
            Command::Snapshot => self.snapshot(cx),
            Command::OpenWindow => self.open_second_reader(cx),
            Command::Detach(name) => match PanelId::new(name.clone()) {
                Ok(panel) => self.detach(&panel, cx),
                Err(error) => self
                    .events
                    .emit("command.error", json!({ "error": error.to_string() })),
            },
            Command::Attach(name) => match WindowId::new(name) {
                Ok(window) => self.attach(&window, cx),
                Err(error) => self
                    .events
                    .emit("command.error", json!({ "error": error.to_string() })),
            },
            Command::DumpLayout(path) => self.dump_layout(&path, cx),
            Command::RestoreLayout(path) => self.restore_layout(&path, cx),
            Command::ClipboardWriteText(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                self.events
                    .emit("clipboard.wrote_text", json!({ "text": text }));
            }
            Command::ClipboardWriteImage => self.clipboard_write_image(cx),
            Command::ClipboardRead => self.clipboard_read(cx),
            Command::FocusCycle => {
                if let Some(view) = self.windows.values().find_map(|open| match &open.view {
                    WindowView::Reader(view) => Some((open.handle, view.clone())),
                    WindowView::Float(_) => None,
                }) {
                    let (handle, view) = view;
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| view.cycle_focus(window, cx))
                    });
                }
            }
            Command::FocusField(field) => self.focus_field(field, cx),
            Command::Quit => cx.quit(),
        }
        self.events.emit("command.end", json!({}));
    }

    fn open_second_reader(&mut self, cx: &mut Context<Self>) {
        let window_id = WindowId::new("second").expect("valid id");
        if self.windows.contains_key(&window_id) {
            return;
        }
        let tabs = |names: &[&str]| DockTree::tabs(names.iter().map(|name| id(name)));
        let reader = Reader::new(tabs(&["compare"]));
        let monitor = first_monitor(cx);
        self.layout.windows.push(WindowLayout {
            id: window_id.clone(),
            placement: WindowPlacement {
                monitor,
                bounds: Rect::new(Point::new(40.0, 40.0), Size::new(640.0, 480.0)),
                state: WindowState::Normal,
            },
            content: WindowContent::Reader(reader.clone()),
        });
        let bounds = Bounds::new(point(px(40.0), px(40.0)), size(px(640.0), px(480.0)));
        self.open_reader(&window_id, &reader, bounds, WindowState::Normal, cx);
    }
}

fn first_monitor(cx: &App) -> MonitorId {
    monitors(cx)
        .into_iter()
        .next()
        .map(|m| m.id)
        .unwrap_or_else(|| MonitorId::new("display-0").expect("non-empty"))
}

/// The placement GPUI reports for a window, in the model's terms. The monitor is
/// `None` when GPUI cannot say which one the window is on, which happens on
/// Wayland after the output the window was on is unplugged.
fn placement_of(window: &Window, cx: &App) -> (Option<MonitorId>, Rect, WindowState) {
    let bounds = window.bounds();
    let state = match window.window_bounds() {
        WindowBounds::Windowed(_) => WindowState::Normal,
        WindowBounds::Maximized(_) => WindowState::Maximized,
        WindowBounds::Fullscreen(_) => WindowState::Fullscreen,
    };
    let rect = Rect::new(
        Point::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
        Size::new(
            f32::from(bounds.size.width).max(1.0),
            f32::from(bounds.size.height).max(1.0),
        ),
    );
    let monitor = window
        .display(cx)
        .map(|display| monitor_id(display.as_ref()));
    (monitor, rect, state)
}

/// Install a model reader into a dock area.
pub fn apply_reader(
    area: &Entity<DockArea>,
    reader: &Reader,
    pool: &BTreeMap<PanelId, Entity<ProbePanel>>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(center) = &reader.center {
        match layout_from_tree(center, pool, cx) {
            Ok(layout) => area.update(cx, |area, cx| area.set_center(layout, window, cx)),
            Err(error) => eprintln!("cannot build the centre: {error}"),
        }
    }
    for (side, dock) in &reader.docks {
        match layout_from_tree(&dock.tree, pool, cx) {
            Ok(layout) => area.update(cx, |area, cx| {
                let kit = bridge::placement(*side);
                area.set_dock(kit, layout, window, cx);
                area.set_dock_size(kit, px(dock.size), window, cx);
                if area.is_dock_open(kit) != dock.open {
                    area.toggle_dock(kit, window, cx);
                }
            }),
            Err(error) => eprintln!("cannot build the {side:?} dock: {error}"),
        }
    }
}

const SAMPLE_BYTES: &[u8] = b"PK probe sample";

/// A fresh, private (mode 0700 on Unix) directory under the temp dir, created
/// exclusively under a random name, for the fixtures of one probe process.
pub fn private_fixture_dir() -> std::io::Result<PathBuf> {
    use std::hash::{BuildHasher, Hasher};
    for _ in 0..16 {
        let random = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let dir = std::env::temp_dir().join(format!("spike-a-{random:016x}"));
        #[cfg(unix)]
        let created =
            std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
                .create(&dir);
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&dir);
        match created {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no unused private fixture directory name found",
    ))
}

/// `FILE_FLAG_OPEN_REPARSE_POINT` from the Win32 headers.
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Open an existing file for reading without following a symlink and without
/// blocking on a FIFO, then judge the *opened* file: the check and the open
/// cannot be separated by a swap of the path.
fn open_regular_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    // Windows follows a link unless the reparse point itself is opened; the
    // opened handle's metadata then reports it as a symlink, which is refused.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path)?;
    if file.metadata()?.file_type().is_file() {
        Ok(file)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} is not a regular file", path.display()),
        ))
    }
}

/// Create the drag-out sample file. An existing file is accepted only when it
/// is this probe's own earlier sample; anything else is never overwritten.
pub fn write_sample(path: &Path) -> std::io::Result<()> {
    use std::io::{ErrorKind, Read, Write};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => file.write_all(SAMPLE_BYTES),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let foreign = || {
                std::io::Error::new(
                    ErrorKind::AlreadyExists,
                    format!("{} exists and is not a probe sample", path.display()),
                )
            };
            let mut found = Vec::new();
            open_regular_file(path)
                .map_err(|_| foreign())?
                .take(SAMPLE_BYTES.len() as u64 + 1)
                .read_to_end(&mut found)?;
            if found == SAMPLE_BYTES {
                Ok(())
            } else {
                Err(foreign())
            }
        }
        Err(error) => Err(error),
    }
}

/// A 16 by 16 RGBA gradient as PNG bytes.
pub fn test_image_png() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 16, 16);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        let pixels: Vec<u8> = (0..16u8)
            .flat_map(|y| (0..16u8).flat_map(move |x| [x * 16, y * 16, 128, 255]))
            .collect();
        writer.write_image_data(&pixels).expect("PNG data");
    }
    bytes
}

/// FNV-1a, a short stable digest for comparing clipboard payloads in logs.
pub fn fnv1a(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// Read control lines from `path` forever and send them to `tx`.
///
/// A FIFO yields end-of-file whenever its writer closes, so the file is
/// reopened until the receiver is gone.
pub fn forward_control_lines(path: PathBuf, tx: UnboundedSender<String>) {
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        loop {
            let Ok(file) = std::fs::File::open(&path) else {
                return;
            };
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                if tx.unbounded_send(line).is_err() {
                    return;
                }
            }
        }
    });
}

/// Start the probe: open the layout, process activations, listen for commands.
pub fn start(args: crate::args::Args, events: EventLog, cx: &mut App) {
    let sample = match args
        .fixtures
        .clone()
        .map_or_else(private_fixture_dir, Ok)
        .map(|fixtures| fixtures.join("sample.cbz"))
        .and_then(|sample| write_sample(&sample).map(|()| sample))
    {
        Ok(sample) => Some(sample),
        Err(error) => {
            events.emit("fixtures.failed", json!({ "error": error.to_string() }));
            None
        }
    };
    let base = std::env::current_dir().unwrap_or_default();
    let queue = lt_platform::ActivationQueue::from_strings(&args.files, &base);
    events.emit(
        "activation.queue",
        json!({
            "paths": queue.paths().iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "rejected": queue.rejected().iter().map(|(s, e)| json!([s, e.to_string()])).collect::<Vec<_>>(),
        }),
    );
    events.emit(
        "app.start",
        json!({ "compositor": cx.compositor_name(), "displays": monitors(cx).len() }),
    );

    let probe = cx.new(|_| Probe::new(events.clone(), sample));
    cx.set_global(ProbeHandle(probe.clone()));
    probe.update(cx, |probe, cx| {
        let layout = match &args.restore {
            Some(path) => {
                let text = std::fs::read_to_string(path).unwrap_or_default();
                match persist::load_or_preset(&text, || classic_layout(first_monitor(cx))) {
                    Loaded::Restored(layout) => layout,
                    Loaded::Fallback { reason, preset } => {
                        probe.events.emit(
                            "layout.restore.fallback",
                            json!({ "reason": reason.to_string() }),
                        );
                        preset
                    }
                }
            }
            None => classic_layout(first_monitor(cx)),
        };
        probe.open_layout(layout, cx);
    });

    if let Some(path) = args.control {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        forward_control_lines(path, tx);
        cx.spawn(async move |cx| {
            while let Some(line) = rx.next().await {
                let outcome = line.parse::<Command>();
                cx.update(|cx| match outcome {
                    Ok(command) => probe.update(cx, |probe, cx| probe.execute(command, cx)),
                    Err(error) => events.emit(
                        "command.error",
                        json!({ "line": line, "error": error.to_string() }),
                    ),
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preset_layout_is_valid_and_has_the_expected_panels() {
        let layout = classic_layout(MonitorId::new("M").unwrap());
        assert_eq!(layout.validate(), Ok(()));
        let names: Vec<_> = layout.panels().iter().map(|p| p.as_str()).collect();
        assert_eq!(
            names,
            ["viewer", "bookshelf", "page-list", "settings", "info"]
        );
    }

    #[test]
    fn the_test_image_is_a_valid_png_of_the_stated_size() {
        let bytes = test_image_png();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
        let reader = decoder.read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (16, 16));
    }

    #[test]
    fn the_digest_is_stable_and_sensitive_to_every_byte() {
        assert_eq!(fnv1a(b""), "cbf29ce484222325");
        assert_ne!(fnv1a(b"ab"), fnv1a(b"ba"));
        assert_eq!(fnv1a(b"a"), fnv1a(b"a"));
    }

    use std::time::Duration;

    use gpui_kit::{TestAppContext, WindowBounds, point};
    use lt_layout::Edge;

    fn window_id(text: &str) -> WindowId {
        WindowId::new(text).unwrap()
    }

    fn setup(cx: &mut TestAppContext) -> (Entity<Probe>, EventLog) {
        let events = EventLog::in_memory();
        let probe = cx.update(|cx| {
            gpui_kit::init(cx);
            let probe = cx.new(|_| {
                Probe::new(
                    events.clone(),
                    Some(std::env::temp_dir().join("sample.cbz")),
                )
            });
            cx.set_global(ProbeHandle(probe.clone()));
            probe
        });
        (probe, events)
    }

    fn open_classic(cx: &mut TestAppContext, probe: &Entity<Probe>) {
        cx.update(|cx| {
            probe.update(cx, |probe, cx| {
                let layout = classic_layout(first_monitor(cx));
                probe.open_layout(layout, cx);
            });
        });
        draw_all(cx, probe);
    }

    fn draw_all(cx: &mut TestAppContext, probe: &Entity<Probe>) {
        let handles: Vec<AnyWindowHandle> = cx.read(|cx| {
            let probe = probe.read(cx);
            probe
                .window_ids()
                .iter()
                .filter_map(|id| probe.window_handle(id))
                .collect()
        });
        for handle in handles {
            cx.update_window(handle, |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
        }
        cx.run_until_parked();
    }

    fn run(cx: &mut TestAppContext, probe: &Entity<Probe>, command: Command) {
        cx.update(|cx| probe.update(cx, |probe, cx| probe.execute(command, cx)));
        draw_all(cx, probe);
    }

    fn window_count(cx: &TestAppContext, probe: &Entity<Probe>) -> usize {
        cx.read(|cx| probe.read(cx).window_ids().len())
    }

    #[gpui_kit::test]
    fn the_classic_layout_opens_one_window_whose_dock_matches_the_model(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        assert_eq!(window_count(cx, &probe), 1);
        assert_eq!(events.events_of("window.opened").len(), 1);
        cx.read(|cx| {
            let probe = probe.read(cx);
            let area = probe.area(&window_id("main")).unwrap();
            let live = reader_from_state(&area.read(cx).dump(cx)).unwrap();
            let WindowContent::Reader(model) =
                &probe.layout().window(&window_id("main")).unwrap().content
            else {
                panic!("main is a reader");
            };
            assert_eq!(live.center, model.center);
            for (side, dock) in &model.docks {
                assert_eq!(live.docks[side].tree, dock.tree);
            }
        });
    }

    #[gpui_kit::test]
    fn detaching_opens_a_floating_window_and_attaching_closes_it(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::Detach("page-list".into()));
        assert_eq!(window_count(cx, &probe), 2);
        assert_eq!(events.events_of("panel.detached").len(), 1);
        assert_eq!(
            events.events_of("layout.consistent").last().unwrap()["data"]["ok"],
            true
        );

        run(cx, &probe, Command::Attach("float-1".into()));
        assert_eq!(window_count(cx, &probe), 1);
        assert_eq!(events.events_of("panel.attached").len(), 1);
        assert_eq!(
            events.events_of("layout.consistent").last().unwrap()["data"]["ok"],
            true
        );
        cx.read(|cx| {
            let probe = probe.read(cx);
            let state = probe.area(&window_id("main")).unwrap().read(cx).dump(cx);
            let reader = reader_from_state(&state).unwrap();
            let left = &reader.docks[&DockSide::Left].tree;
            assert!(left.contains(&id("page-list")));
        });
    }

    #[gpui_kit::test]
    fn a_panel_dragged_out_of_the_centre_dock_or_unknown_is_refused(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::Detach("viewer".into()));
        run(cx, &probe, Command::Detach("compare".into()));
        run(cx, &probe, Command::Attach("float-9".into()));
        run(cx, &probe, Command::Attach("main".into()));
        run(cx, &probe, Command::Detach("Bad Id".into()));
        run(cx, &probe, Command::Attach("Bad Id".into()));
        assert_eq!(window_count(cx, &probe), 1);
        assert_eq!(events.events_of("detach.refused").len(), 2);
        assert_eq!(events.events_of("attach.refused").len(), 2);
        assert_eq!(events.events_of("command.error").len(), 2);
    }

    #[gpui_kit::test]
    fn the_detach_button_defers_to_the_controller(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        let handle = cx.read(|cx| probe.read(cx).window_handle(&window_id("main")).unwrap());
        cx.update_window(handle, |_, window, cx| {
            request_detach(&id("info"), window, cx)
        })
        .unwrap();
        draw_all(cx, &probe);
        assert_eq!(events.events_of("panel.detached").len(), 1);
        cx.update(|cx| {
            cx.remove_global::<ProbeHandle>();
        });
        let handle = cx.read(|cx| probe.read(cx).window_handle(&window_id("main")).unwrap());
        cx.update_window(handle, |_, window, cx| {
            request_detach(&id("settings"), window, cx)
        })
        .unwrap();
        draw_all(cx, &probe);
        assert_eq!(events.events_of("panel.detached").len(), 1);
    }

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("spike-a-app-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    type Shape = (WindowId, Vec<PanelId>, Vec<(DockSide, DockTree)>);

    fn shapes(layout: &Layout) -> Vec<Shape> {
        layout
            .windows
            .iter()
            .map(|window| match &window.content {
                WindowContent::Reader(reader) => (
                    window.id.clone(),
                    reader
                        .center
                        .iter()
                        .flat_map(DockTree::panels)
                        .cloned()
                        .collect(),
                    reader
                        .docks
                        .iter()
                        .map(|(side, dock)| (*side, dock.tree.clone()))
                        .collect(),
                ),
                WindowContent::Panel(floating) => {
                    (window.id.clone(), vec![floating.panel.clone()], Vec::new())
                }
            })
            .collect()
    }

    #[gpui_kit::test]
    fn a_dumped_layout_restores_the_saved_windows_after_the_live_layout_changed(
        cx: &mut TestAppContext,
    ) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::Detach("bookshelf".into()));
        let path = temp_file("restore.toml");
        run(cx, &probe, Command::DumpLayout(path.clone()));
        assert_eq!(events.events_of("layout.dumped").len(), 1);
        let saved = cx.read(|cx| shapes(probe.read(cx).layout()));
        assert_eq!(saved.len(), 2);

        run(cx, &probe, Command::Attach("float-1".into()));
        assert_eq!(window_count(cx, &probe), 1);
        run(cx, &probe, Command::RestoreLayout(path));
        assert_eq!(window_count(cx, &probe), 2);
        assert_eq!(events.events_of("layout.restored").len(), 1);
        let restored = cx.read(|cx| shapes(probe.read(cx).layout()));
        assert_eq!(restored, saved);
        run(cx, &probe, Command::Snapshot);
        assert!(events.events_of("sync.error").is_empty());
    }

    #[test]
    fn restored_window_state_maps_to_gpui_window_bounds() {
        let bounds = Bounds::new(point(px(1.0), px(2.0)), size(px(300.0), px(200.0)));
        assert_eq!(
            window_bounds_for(WindowState::Normal, bounds),
            WindowBounds::Windowed(bounds)
        );
        assert_eq!(
            window_bounds_for(WindowState::Maximized, bounds),
            WindowBounds::Maximized(bounds)
        );
        assert_eq!(
            window_bounds_for(WindowState::Fullscreen, bounds),
            WindowBounds::Fullscreen(bounds)
        );
    }

    #[gpui_kit::test]
    fn the_consistency_check_reports_every_kind_of_drift(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        cx.update(|cx| {
            probe.update(cx, |probe, cx| {
                probe.verify_consistency("clean", cx);
                if let WindowContent::Reader(reader) = &mut probe.layout.windows[0].content {
                    reader.center = Some(DockTree::tabs([id("compare")]));
                }
                probe.verify_consistency("dock", cx);
                probe.layout.windows[0].id = window_id("renamed");
                probe.verify_consistency("name", cx);
            });
        });
        let reports = events.events_of("layout.consistent");
        assert_eq!(reports[0]["data"]["ok"], true);
        let dock = reports[1]["data"]["mismatches"][0].as_str().unwrap();
        assert!(dock.contains("dock differs"), "{dock}");
        let all = reports[2]["data"]["mismatches"].to_string();
        assert!(
            all.contains("not open") && all.contains("open but not in the model"),
            "{all}"
        );
    }

    #[gpui_kit::test]
    fn the_consistency_check_catches_a_floating_window_hosting_the_wrong_panel(
        cx: &mut TestAppContext,
    ) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::Detach("info".into()));
        cx.update(|cx| {
            probe.update(cx, |probe, cx| {
                for window in &mut probe.layout.windows {
                    if let WindowContent::Panel(floating) = &mut window.content {
                        floating.panel = id("settings");
                    }
                }
                probe.verify_consistency("float", cx);
            });
        });
        let report = events.events_of("layout.consistent").pop().unwrap();
        assert_eq!(report["data"]["ok"], false);
        assert!(
            report["data"]["mismatches"]
                .to_string()
                .contains("does not host exactly")
        );
    }

    #[test]
    fn the_active_panel_of_a_tree_is_the_shown_tab_of_its_first_group() {
        let tabs = DockTree::Tabs {
            panels: vec![id("a"), id("b")],
            active: 1,
        };
        assert_eq!(active_panel(&tabs), Some(id("b")));
        let split = DockTree::split(
            lt_layout::Axis::Horizontal,
            [tabs, DockTree::tabs([id("c")])],
        );
        assert_eq!(active_panel(&split), Some(id("b")));
        assert_eq!(
            active_panel(&DockTree::Tabs {
                panels: vec![],
                active: 0
            }),
            None
        );
    }

    #[gpui_kit::test]
    fn a_reattached_panel_that_became_the_active_tab_is_the_focus_target(cx: &mut TestAppContext) {
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::Detach("bookshelf".into()));
        run(cx, &probe, Command::Attach("float-1".into()));
        cx.read(|cx| {
            let probe = probe.read(cx);
            let view = probe.reader_view(&window_id("main")).unwrap().read(cx);
            let wanted = probe
                .panel(&id("bookshelf"))
                .unwrap()
                .read(cx)
                .focus_handle(cx);
            assert_eq!(view.region_handle("dock.left"), Some(wanted));
        });
    }

    #[gpui_kit::test]
    fn selecting_a_tab_directly_in_kit_retargets_f6(cx: &mut TestAppContext) {
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        let (handle, view) = reader(cx, &probe);
        let (area, page_list) = cx.read(|cx| {
            let probe = probe.read(cx);
            let area = probe.area(&window_id("main")).unwrap().clone();
            (area, probe.panel(&id("page-list")).unwrap().clone())
        });
        let before = cx.read(|cx| view.read(cx).region_handle("dock.left").unwrap());
        let wanted = cx.read(|cx| page_list.read(cx).focus_handle(cx));
        assert_ne!(before, wanted, "Bookshelf is shown first");
        cx.update_window(handle, |_, window, cx| {
            let panel = gpui_kit::component::dock::PanelId::from(page_list.entity_id());
            area.update(cx, |area, cx| area.select_panel(panel, window, cx));
        })
        .unwrap();
        draw_all(cx, &probe);
        let after = cx.read(|cx| view.read(cx).region_handle("dock.left").unwrap());
        assert_eq!(after, wanted);
    }

    #[gpui_kit::test]
    fn resizing_a_dock_keeps_the_ring_on_the_focused_region(cx: &mut TestAppContext) {
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        let (handle, view) = reader(cx, &probe);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |view, cx| view.cycle_focus(window, cx));
        })
        .unwrap();
        assert_eq!(
            cx.read(|cx| view.read(cx).focused_region()),
            Some("dock.left".into())
        );
        let area = cx.read(|cx| probe.read(cx).area(&window_id("main")).unwrap().clone());
        cx.update_window(handle, |_, window, cx| {
            area.update(cx, |area, cx| {
                area.set_dock_size(
                    gpui_kit::component::dock::DockPlacement::Left,
                    px(333.0),
                    window,
                    cx,
                )
            });
        })
        .unwrap();
        draw_all(cx, &probe);
        assert_eq!(
            cx.read(|cx| view.read(cx).focused_region()),
            Some("dock.left".into()),
            "the rebuilt ring must stay on the region that holds focus"
        );
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.cycle_focus(window, cx));
        })
        .unwrap();
        assert_eq!(
            cx.read(|cx| view.read(cx).focused_region()),
            Some("dock.right".into())
        );
    }

    #[gpui_kit::test]
    fn each_reader_cycles_focus_only_through_its_own_panels(cx: &mut TestAppContext) {
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::OpenWindow);
        run(cx, &probe, Command::Detach("bookshelf".into()));
        let main = cx.read(|cx| {
            probe
                .read(cx)
                .reader_view(&window_id("main"))
                .unwrap()
                .read(cx)
                .region_names()
        });
        assert_eq!(main, ["content", "dock.left", "dock.right"]);
        let second = cx.read(|cx| {
            probe
                .read(cx)
                .reader_view(&window_id("second"))
                .unwrap()
                .read(cx)
                .region_names()
        });
        assert_eq!(second, ["content"]);
    }

    #[gpui_kit::test]
    fn a_missing_monitor_falls_back_and_is_reported(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        let path = temp_file("ghost.toml");
        run(cx, &probe, Command::DumpLayout(path.clone()));
        let text = std::fs::read_to_string(&path).unwrap();
        let ghost: String = text
            .lines()
            .map(|line| {
                if line.starts_with("monitor = ") {
                    "monitor = \"ghost\""
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, ghost).unwrap();
        run(cx, &probe, Command::RestoreLayout(path));
        let plans = events.events_of("layout.restore.plan");
        let fallback = plans.last().unwrap()["data"]["fallback"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(fallback.contains("MonitorMissing"), "{fallback}");
        assert_eq!(window_count(cx, &probe), 1);
    }

    #[gpui_kit::test]
    fn an_unreadable_or_corrupt_layout_file_is_reported(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        run(
            cx,
            &probe,
            Command::RestoreLayout(temp_file("missing.toml")),
        );
        assert_eq!(events.events_of("layout.restore.failed").len(), 1);
        let corrupt = temp_file("corrupt.toml");
        std::fs::write(&corrupt, "not = = toml").unwrap();
        run(cx, &probe, Command::RestoreLayout(corrupt));
        assert_eq!(events.events_of("layout.restore.fallback").len(), 1);
        assert_eq!(window_count(cx, &probe), 1);
        let unwritable = temp_file("no-such-dir/layout.toml");
        run(cx, &probe, Command::DumpLayout(unwritable));
        assert_eq!(events.events_of("layout.dump_failed").len(), 1);
    }

    #[gpui_kit::test]
    fn commands_for_windows_focus_and_clipboard_log_their_outcome(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::OpenWindow);
        run(cx, &probe, Command::OpenWindow);
        assert_eq!(window_count(cx, &probe), 2);
        run(cx, &probe, Command::Snapshot);
        assert_eq!(events.events_of("snapshot").len(), 2);
        assert_eq!(events.events_of("snapshot.field").len(), 1);

        run(cx, &probe, Command::FocusField(Field::Probe));
        run(cx, &probe, Command::FocusField(Field::Kit));
        run(cx, &probe, Command::FocusCycle);
        assert_eq!(events.events_of("focus.field").len(), 2);
        assert!(!events.events_of("focus.cycle").is_empty());

        run(cx, &probe, Command::ClipboardWriteText("日本語".into()));
        run(cx, &probe, Command::ClipboardRead);
        run(cx, &probe, Command::ClipboardWriteImage);
        run(cx, &probe, Command::ClipboardRead);
        let reads = events.events_of("clipboard.read");
        assert_eq!(reads[0]["data"]["entries"][0]["text"], "日本語");
        assert_eq!(reads[1]["data"]["entries"][0]["kind"], "image");
        assert_eq!(
            reads[1]["data"]["entries"][0]["fnv1a"],
            events.events_of("clipboard.wrote_image")[0]["data"]["fnv1a"]
        );
    }

    #[gpui_kit::test]
    fn start_queues_activations_and_opens_the_requested_layout(cx: &mut TestAppContext) {
        let events = EventLog::in_memory();
        let fixtures = temp_file("fixtures");
        let args = crate::args::Args {
            files: vec!["a.cbz".into(), "http://x/y".into()],
            fixtures: Some(fixtures.clone()),
            ..Default::default()
        };
        let log = events.clone();
        cx.update(|cx| {
            gpui_kit::init(cx);
            start(args, log, cx);
        });
        cx.run_until_parked();
        assert!(fixtures.join("sample.cbz").exists());
        let queue = &events.events_of("activation.queue")[0]["data"];
        assert_eq!(queue["paths"].as_array().unwrap().len(), 1);
        assert_eq!(queue["rejected"].as_array().unwrap().len(), 1);
        assert_eq!(events.events_of("window.opened").len(), 1);
    }

    #[gpui_kit::test]
    fn start_restores_a_layout_file_and_falls_back_on_a_corrupt_one(cx: &mut TestAppContext) {
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        let path = temp_file("start-restore.toml");
        run(cx, &probe, Command::DumpLayout(path.clone()));
        for (file, expect_fallback) in [(path, false), (temp_file("start-missing.toml"), true)] {
            let events = EventLog::in_memory();
            let args = crate::args::Args {
                restore: Some(file),
                ..Default::default()
            };
            let log = events.clone();
            cx.update(|cx| start(args, log, cx));
            cx.run_until_parked();
            assert_eq!(
                !events.events_of("layout.restore.fallback").is_empty(),
                expect_fallback
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn control_lines_are_forwarded_in_order_from_a_fifo() {
        let fifo = temp_file("control.fifo");
        let _ = std::fs::remove_file(&fifo);
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        forward_control_lines(fifo.clone(), tx);
        std::fs::write(&fifo, "snapshot\nquit\n").unwrap();
        let first = futures::executor::block_on(rx.next()).unwrap();
        let second = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!((first.as_str(), second.as_str()), ("snapshot", "quit"));
    }

    #[test]
    fn a_missing_control_path_ends_the_forwarder_quietly() {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<String>();
        forward_control_lines(temp_file("absent/none"), tx);
        assert!(futures::executor::block_on(rx.next()).is_none());
    }

    #[gpui_kit::test]
    fn windows_report_their_placement_and_monitor_after_sync(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        cx.update(|cx| probe.update(cx, |probe, cx| probe.sync(cx)));
        assert!(events.events_of("sync.error").is_empty());
        let monitors = cx.read(monitors);
        assert!(!monitors.is_empty());
    }

    fn reader(cx: &TestAppContext, probe: &Entity<Probe>) -> (AnyWindowHandle, Entity<ReaderView>) {
        cx.read(|cx| {
            let probe = probe.read(cx);
            let id = window_id("main");
            (
                probe.window_handle(&id).unwrap(),
                probe.reader_view(&id).unwrap().clone(),
            )
        })
    }

    fn move_pointer(cx: &mut TestAppContext, probe: &Entity<Probe>, x: f32, y: f32) {
        let (handle, view) = reader(cx, probe);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.pointer(Some(point(px(x), px(y))), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn visible(cx: &TestAppContext, probe: &Entity<Probe>, edge: Edge) -> bool {
        let (_, view) = reader(cx, probe);
        cx.read(|cx| view.read(cx).is_visible(edge))
    }

    #[gpui_kit::test]
    fn the_top_bar_reveals_on_the_edge_and_hides_after_the_delay(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        assert!(!visible(cx, &probe, Edge::Top));
        move_pointer(cx, &probe, 500.0, 5.0);
        assert!(visible(cx, &probe, Edge::Top));
        move_pointer(cx, &probe, 500.0, 400.0);
        assert!(visible(cx, &probe, Edge::Top), "the hide is delayed");
        cx.executor().advance_clock(Duration::from_millis(900));
        cx.run_until_parked();
        assert!(visible(cx, &probe, Edge::Top));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        assert!(!visible(cx, &probe, Edge::Top));
        draw_all(cx, &probe);
        let flips: Vec<_> = events
            .events_of("reveal.change")
            .iter()
            .map(|e| e["data"]["visible"].clone())
            .collect();
        assert_eq!(flips, [serde_json::json!(true), serde_json::json!(false)]);
    }

    #[gpui_kit::test]
    fn a_pointer_that_leaves_the_window_hides_the_edge(cx: &mut TestAppContext) {
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        move_pointer(cx, &probe, 1095.0, 300.0);
        assert!(visible(cx, &probe, Edge::Right));
        draw_all(cx, &probe);
        let (handle, view) = reader(cx, &probe);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.pointer(None, window, cx));
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        assert!(!visible(cx, &probe, Edge::Right));
    }

    #[gpui_kit::test]
    fn a_focused_text_input_in_the_right_panel_keeps_it_visible(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        move_pointer(cx, &probe, 1095.0, 300.0);
        draw_all(cx, &probe);
        let (handle, view) = reader(cx, &probe);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            let focus = view.read(cx).overlay_focus(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
        draw_all(cx, &probe);
        move_pointer(cx, &probe, 300.0, 300.0);
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert!(
            visible(cx, &probe, Edge::Right),
            "text input focus locks the panel"
        );
        assert!(!events.events_of("reveal.focus").is_empty());

        cx.update_window(handle, |_, window, cx| window.blur(cx))
            .unwrap();
        draw_all(cx, &probe);
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        assert!(!visible(cx, &probe, Edge::Right));
    }

    #[gpui_kit::test]
    fn keys_are_normalised_and_f6_moves_focus_through_the_ring(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        run(cx, &probe, Command::FocusField(Field::Probe));
        let (handle, _) = reader(cx, &probe);
        cx.simulate_keystrokes(handle, "ctrl-shift-right f6 f6");
        cx.run_until_parked();
        let chords: Vec<String> = events
            .events_of("key.chord")
            .iter()
            .map(|e| e["data"]["chord"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(chords, ["Ctrl+Shift+Right", "F6", "F6"]);
        assert_eq!(events.events_of("focus.cycle").len(), 2);
    }

    #[gpui_kit::test]
    fn an_unnameable_key_is_logged_as_unmapped(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        let (handle, view) = reader(cx, &probe);
        let keystroke = gpui_kit::Keystroke {
            key: "dead-key".into(),
            ..gpui_kit::Keystroke::parse("a").unwrap()
        };
        let event = gpui_kit::KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        };
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.key_down(&event, window, cx));
        })
        .unwrap();
        assert_eq!(events.events_of("key.unmapped").len(), 1);
    }

    #[gpui_kit::test]
    fn pinned_and_overlay_edges_are_always_visible_and_survive_a_dump(cx: &mut TestAppContext) {
        let (probe, _) = setup(cx);
        let mut layout = cx.read(|cx| classic_layout(first_monitor(cx)));
        if let WindowContent::Reader(reader) = &mut layout.windows[0].content {
            let setting = |mode| lt_layout::window::EdgeSetting {
                mode,
                ..Default::default()
            };
            reader
                .edges
                .insert(Edge::Top, setting(lt_layout::RevealMode::Pinned));
            reader
                .edges
                .insert(Edge::Right, setting(lt_layout::RevealMode::Overlay));
        }
        cx.update(|cx| probe.update(cx, |probe, cx| probe.open_layout(layout, cx)));
        draw_all(cx, &probe);
        assert!(visible(cx, &probe, Edge::Top));
        assert!(visible(cx, &probe, Edge::Right));
        let path = temp_file("edges.toml");
        run(cx, &probe, Command::DumpLayout(path.clone()));
        let text = std::fs::read_to_string(path).unwrap();
        assert!(
            text.contains("pinned") && text.contains("overlay"),
            "{text}"
        );
    }

    #[gpui_kit::test]
    fn a_file_drop_reaches_the_viewer_and_is_logged(cx: &mut TestAppContext) {
        let (probe, events) = setup(cx);
        open_classic(cx, &probe);
        let (handle, _) = reader(cx, &probe);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let paths = gpui_kit::ExternalPaths(smallvec::smallvec![PathBuf::from("/tmp/a b.cbz")]);
        let over = point(px(500.0), px(200.0));
        vcx.simulate_event(gpui_kit::FileDropEvent::Entered {
            position: over,
            paths,
        });
        vcx.simulate_event(gpui_kit::FileDropEvent::Pending { position: over });
        vcx.simulate_event(gpui_kit::FileDropEvent::Submit { position: over });
        vcx.run_until_parked();
        let drops = events.events_of("drop.received");
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0]["data"]["paths"][0], "/tmp/a b.cbz");
    }

    #[gpui_kit::test]
    fn the_accessibility_tree_names_the_viewport_and_the_panels(cx: &mut TestAppContext) {
        use gpui_kit::test::TestQueryExt as _;
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        let (handle, _) = reader(cx, &probe);
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
            let images = window.find_all_by_role(gpui_kit::Role::Image);
            assert_eq!(images.len(), 1);
            assert_eq!(images[0].label(), Some("page 1 of 3, sample.cbz"));
            assert!(window.try_find_by_label("Reader").is_some());
            assert!(window.try_find_by_label("Bookshelf").is_some());
        })
        .unwrap();
    }

    #[test]
    fn the_sample_file_is_created_once_and_never_overwritten() {
        let dir = temp_file("samples");
        let _ = std::fs::remove_dir_all(&dir);
        let sample = dir.join("sample.cbz");
        write_sample(&sample).unwrap();
        write_sample(&sample).unwrap();
        assert_eq!(std::fs::read(&sample).unwrap(), SAMPLE_BYTES);
        let foreign = dir.join("foreign.cbz");
        std::fs::write(&foreign, b"someone else's data").unwrap();
        let error = write_sample(&foreign).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&foreign).unwrap(), b"someone else's data");
        let longer = dir.join("longer.cbz");
        let mut padded = SAMPLE_BYTES.to_vec();
        padded.extend_from_slice(b" and more");
        std::fs::write(&longer, padded).unwrap();
        assert!(write_sample(&longer).is_err());
    }

    #[test]
    fn each_default_fixture_dir_is_new_and_private() {
        let first = private_fixture_dir().unwrap();
        let second = private_fixture_dir().unwrap();
        assert_ne!(first, second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [&first, &second] {
                assert_eq!(
                    std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        std::fs::remove_dir(first).unwrap();
        std::fs::remove_dir(second).unwrap();
    }

    #[test]
    fn the_opened_file_is_what_gets_judged_a_directory_is_not_a_sample() {
        let dir = temp_file("opened-judged");
        std::fs::create_dir_all(&dir).unwrap();
        // Unix opens the directory and the file-type check refuses it; Windows
        // refuses the open itself. Either way it must be an error.
        assert!(open_regular_file(&dir).is_err());
        assert!(open_regular_file(&dir.join("absent")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_symlink_to_a_sample_is_refused_on_windows_too() {
        let dir = temp_file("windows-link");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.cbz");
        write_sample(&target).unwrap();
        let link = dir.join("link.cbz");
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &link) {
            // Creating a symlink needs a privilege some accounts lack.
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "{error}"
            );
            return;
        }
        assert!(
            open_regular_file(&link).is_err(),
            "the link must not be followed"
        );
        assert!(write_sample(&link).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused_at_open_time_and_a_fifo_never_blocks_the_open() {
        let dir = temp_file("nofollow");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.cbz");
        write_sample(&target).unwrap();
        let link = dir.join("link.cbz");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(
            open_regular_file(&link).is_err(),
            "O_NOFOLLOW must fail on the link itself"
        );
        let fifo = dir.join("fifo.cbz");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let error = open_regular_file(&fifo).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    }

    #[cfg(unix)]
    #[test]
    fn the_sample_path_is_never_opened_when_it_is_a_fifo_or_a_symlink() {
        let dir = temp_file("special");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("fifo.cbz");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            write_sample(&fifo).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        let target = dir.join("real.cbz");
        write_sample(&target).unwrap();
        let link = dir.join("link.cbz");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            write_sample(&link).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
    }

    #[gpui_kit::test]
    fn an_unusable_sample_path_disables_the_drag_tile_instead_of_exposing_it(
        cx: &mut TestAppContext,
    ) {
        let events = EventLog::in_memory();
        let fixtures = temp_file("blocked-fixtures");
        let _ = std::fs::remove_dir_all(&fixtures);
        std::fs::create_dir_all(&fixtures).unwrap();
        std::fs::write(fixtures.join("sample.cbz"), b"not ours").unwrap();
        let args = crate::args::Args {
            fixtures: Some(fixtures.clone()),
            ..Default::default()
        };
        let log = events.clone();
        cx.update(|cx| {
            gpui_kit::init(cx);
            start(args, log, cx);
        });
        cx.run_until_parked();
        assert_eq!(events.events_of("fixtures.failed").len(), 1);
        let tiles = events
            .events_of("element.bounds")
            .iter()
            .filter(|event| event["data"]["name"] == "file-tile")
            .count();
        assert_eq!(tiles, 0);
        assert_eq!(
            std::fs::read(fixtures.join("sample.cbz")).unwrap(),
            b"not ours"
        );
    }

    #[gpui_kit::test]
    fn hovering_the_revealed_right_panel_does_not_reveal_the_top_bar_below_the_edge_pixel(
        cx: &mut TestAppContext,
    ) {
        let (probe, _) = setup(cx);
        open_classic(cx, &probe);
        move_pointer(cx, &probe, 1095.0, 300.0);
        assert!(visible(cx, &probe, Edge::Right));
        move_pointer(cx, &probe, 1095.0, 20.0);
        assert!(
            !visible(cx, &probe, Edge::Top),
            "AllowPixel suppresses the top zone over the panel"
        );
        move_pointer(cx, &probe, 1095.0, 1.0);
        assert!(
            visible(cx, &probe, Edge::Top),
            "the outermost pixel row still reveals it"
        );
    }
}
