//! The controller of the docking windows.
//!
//! [`DockHost`] holds the layout of the active workspace in the window state
//! the main window is in, and realises it: a reader window per reader in the
//! layout, a floating window per floating panel. Kit owns the live docks, so
//! before any edit or save the host reads them back into the model. Every
//! edit is a model edit followed by `DockHost::apply`, which rebuilds the
//! docks from the model; the model is the only source of truth.
//!
//! Layouts are kept per workspace and window state in a [`LayoutStore`],
//! written in order on GPUI's background executor a moment after the last
//! change, and before the workspace or the window state changes.

use std::{
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui_kit::{
    AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, EntityId, FocusHandle,
    Focusable as _, PlatformDisplay, SharedString, Subscription, Task, TitlebarOptions, Window,
    WindowBounds, WindowKind, WindowOptions,
    component::dock::{DockArea, DockEvent, DockLayout, DockSkin, PanelId as KitPanelId},
    point, px, size,
};
use lt_input::{Direction, FocusRing, RegionId, RegionSpec};
use lt_layout::{
    BarId, DockSide, DockTree, Edge, FocusTarget, Layout, LayoutStore, MonitorId, Origin, PanelId,
    PanelKind, Place, Preset, Rect, Region, RevealMode, StateLayout, WindowId, WindowState, drag,
    monitors::{self, Monitor, PlacementPolicy, WindowPlacement},
    persist::StoreError,
    reveal::StateRequest,
    window::{WindowContent, WindowLayout},
};

use super::{
    bridge::{self, BridgeError},
    panels::DockPanel,
    windows::{DockWindow, FloatWindow, SAVE_DELAY, Snapshot, window_state},
};

/// The application id the host's windows carry.
pub const APP_ID: &str = lt_platform::APP_ID;

/// Told whether the window is in auto-hide mode (`Window.IsAutoHideIn*`),
/// whenever the layout changes; a host hands it to the page view.
pub type AutoHideHook = Rc<dyn Fn(bool, &mut App)>;

/// Gives the page view the keyboard as `F6` or `Shift+F6` enters it from
/// another panel, so a page view with regions of its own can start at the
/// matching end of them.
pub type EnterHook = Rc<dyn Fn(Direction, &mut Window, &mut App)>;

enum Root {
    Reader(Entity<DockWindow>),
    Float,
}

struct OpenWindow {
    handle: AnyWindowHandle,
    area: Entity<DockArea>,
    root: Root,
    _changes: Subscription,
}

struct EditedLayout {
    layout: StateLayout,
    write_failed: Arc<AtomicBool>,
}

/// What a window's dock area is built from.
struct Built {
    center: DockLayout,
    /// Each dock, its size, and whether Kit shows it: a dock on an edge in
    /// overlay or auto-hide mode is drawn by the reveal layer instead.
    docks: Vec<(DockSide, DockLayout, f32, bool)>,
}

fn build(
    content: &WindowContent,
    pool: &BTreeMap<PanelId, Entity<DockPanel>>,
    cx: &App,
) -> Result<Built, BridgeError> {
    match content {
        WindowContent::Reader(reader) => {
            let center = match &reader.center {
                Some(tree) => bridge::layout_from_tree(tree, pool, cx)?,
                None => DockLayout::tabs(),
            };
            let docks = reader
                .docks
                .iter()
                .map(|(side, dock)| {
                    let pinned = reader.edge(side.edge()).mode == RevealMode::Pinned;
                    Ok((
                        *side,
                        bridge::layout_from_tree(&dock.tree, pool, cx)?,
                        dock.size,
                        dock.open && pinned,
                    ))
                })
                .collect::<Result<_, BridgeError>>()?;
            Ok(Built { center, docks })
        }
        WindowContent::Panel(floating) => Ok(Built {
            center: bridge::layout_from_tree(&DockTree::tabs([floating.panel.clone()]), pool, cx)?,
            docks: Vec::new(),
        }),
    }
}

fn install(area: &mut DockArea, built: Built, window: &mut Window, cx: &mut Context<DockArea>) {
    area.set_center(built.center, window, cx);
    for side in DockSide::ALL {
        if !built.docks.iter().any(|(built, ..)| *built == side) {
            area.remove_dock(bridge::placement(side), window, cx);
        }
    }
    for (side, layout, size, open) in built.docks {
        let placement = bridge::placement(side);
        area.set_dock(placement, layout, window, cx);
        area.set_dock_size(placement, px(size), window, cx);
        if area.is_dock_open(placement) != open {
            area.toggle_dock(placement, window, cx);
        }
    }
}

/// Takes every panel out of a window's docks, so each can join another.
fn clear(open: &OpenWindow, cx: &mut App) {
    let area = open.area.clone();
    let _ = open.handle.update(cx, |_, window, cx| {
        area.update(cx, |area, cx| {
            area.set_center(DockLayout::tabs(), window, cx);
            for side in DockSide::ALL {
                area.remove_dock(bridge::placement(side), window, cx);
            }
        });
    });
}

/// The name the model gives a display.
pub(super) fn monitor_id(display: &dyn PlatformDisplay) -> Option<MonitorId> {
    let name = display.uuid().map_or_else(
        |_| format!("display-{:?}", display.id()),
        |uuid| uuid.to_string(),
    );
    MonitorId::new(name).ok()
}

/// The monitors GPUI reports, in the model's terms.
fn monitors(cx: &App) -> Vec<Monitor> {
    let primary = cx.primary_display().map(|display| display.id());
    cx.displays()
        .iter()
        .filter_map(|display| {
            let bounds = display.bounds();
            Some(Monitor {
                id: monitor_id(display.as_ref())?,
                bounds: Rect::new(
                    lt_layout::Point::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    lt_layout::Size::new(
                        f32::from(bounds.size.width),
                        f32::from(bounds.size.height),
                    ),
                ),
                scale: 1.0,
                primary: Some(display.id()) == primary,
            })
        })
        .collect()
}

/// GPUI's bounds for a saved placement, moved onto a monitor that exists
/// when the saved one is gone.
fn window_bounds(placement: &WindowPlacement, cx: &App) -> WindowBounds {
    let policy = if cx.compositor_name() == "Wayland" {
        PlacementPolicy::SizeOnly
    } else {
        PlacementPolicy::Absolute
    };
    let (origin, extent, state) = match monitors::restore(placement, &monitors(cx), policy) {
        Ok(restored) => (
            restored.origin.unwrap_or(placement.bounds.origin),
            restored.size,
            restored.state,
        ),
        Err(_) => (
            placement.bounds.origin,
            placement.bounds.size,
            placement.state,
        ),
    };
    let bounds = Bounds::new(
        point(px(origin.x), px(origin.y)),
        size(px(extent.width), px(extent.height)),
    );
    match state {
        WindowState::Normal => WindowBounds::Windowed(bounds),
        WindowState::Maximized => WindowBounds::Maximized(bounds),
        WindowState::Fullscreen => WindowBounds::Fullscreen(bounds),
    }
}

/// Runs `close` once the platform has its answer to a close request: the
/// host closes the window itself, after the request is over.
fn close_later(cx: &mut App, close: impl FnOnce(&mut App) + 'static) {
    cx.spawn(async move |cx| cx.update(close)).detach();
}

/// What the user should know about where a value came from, if anything.
pub(super) fn describe(origin: &Origin, what: &str) -> Option<String> {
    match origin {
        Origin::Saved | Origin::Preset => None,
        Origin::Unreadable { error } => Some(format!(
            "Could not read {what} ({error}); the workspace's preset is in use"
        )),
        Origin::Recovered { reason, backup } => Some(format!(
            "Could not use {what} ({reason}); it was kept as {} and the preset is in use",
            backup.display()
        )),
        Origin::Unrecovered { reason, error } => Some(format!(
            "Could not use {what} ({reason}) nor keep it aside ({error}); the preset is in use"
        )),
    }
}

/// The controller of the docking windows.
pub struct DockHost {
    store: LayoutStore,
    monitor: MonitorId,
    preset: Preset,
    state: WindowState,
    current: StateLayout,
    origin: Origin,
    /// The layout as the store last had it, so an unchanged layout is not
    /// written again.
    saved: Option<StateLayout>,
    /// Layouts changed during this session, including writes still queued.
    edited: BTreeMap<(Preset, WindowState), Option<EditedLayout>>,
    main_focus: FocusHandle,
    pool: BTreeMap<PanelId, Entity<DockPanel>>,
    windows: BTreeMap<WindowId, OpenWindow>,
    primary: Option<WindowId>,
    viewer_can_float: bool,
    floats: u32,
    /// Saves a moment after the last change.
    debounce: Option<Task<()>>,
    /// Closed when the tail of the serialized write queue finishes.
    writes: Option<async_channel::Receiver<()>>,
    auto_hide_hook: Option<AutoHideHook>,
    enter_hook: Option<EnterHook>,
    notice: Option<String>,
}

impl DockHost {
    /// A host for the workspace `store` remembers, in a normal window on
    /// `monitor`, with `main` as the page view and `main_focus` as the handle
    /// that takes the keyboard for it. Call [`Self::open`] next.
    pub fn new(
        store: LayoutStore,
        monitor: MonitorId,
        main: AnyView,
        main_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_view(store, monitor, Some((main, main_focus)), cx)
    }

    /// Opens the profile's workspace before the application creates its
    /// window-bound reader. The caller installs it with `set_main_view`.
    pub fn for_reader(store: LayoutStore, cx: &mut Context<Self>) -> Self {
        let monitor = cx
            .primary_display()
            .and_then(|display| monitor_id(display.as_ref()))
            .unwrap_or_else(|| MonitorId::new("primary").expect("valid monitor id"));
        Self::with_view(store, monitor, None, cx)
    }

    fn with_view(
        store: LayoutStore,
        monitor: MonitorId,
        main: Option<(AnyView, FocusHandle)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let active = store.active();
        let host = cx.weak_entity();
        let main_focus = main
            .as_ref()
            .map_or_else(|| cx.focus_handle(), |(_, focus)| focus.clone());
        let viewer_can_float = main.is_some();
        let pool = PanelKind::ALL
            .into_iter()
            .map(|kind| {
                let is_viewer = kind == PanelKind::Viewer;
                let view = main.clone().filter(|_| is_viewer);
                (
                    kind.id(),
                    cx.new(|cx| {
                        DockPanel::new(kind, host.clone(), view, !is_viewer || viewer_can_float, cx)
                    }),
                )
            })
            .collect();
        let mut this = Self {
            store,
            monitor,
            preset: active.value,
            state: WindowState::Normal,
            current: StateLayout {
                auto_hide: false,
                layout: Layout {
                    windows: Vec::new(),
                },
            },
            origin: Origin::Preset,
            saved: None,
            edited: BTreeMap::new(),
            main_focus,
            pool,
            windows: BTreeMap::new(),
            primary: None,
            viewer_can_float,
            floats: 0,
            debounce: None,
            writes: None,
            auto_hide_hook: None,
            enter_hook: None,
            notice: describe(&active.origin, "the workspace choice"),
        };
        this.load();
        this
    }

    /// The workspace in use.
    pub fn preset(&self) -> Preset {
        self.preset
    }

    /// The window state whose layout is in use.
    pub fn window_state(&self) -> WindowState {
        self.state
    }

    /// The layout in use.
    pub fn layout(&self) -> &Layout {
        &self.current.layout
    }

    /// Whether the window is in auto-hide mode in this layout.
    pub fn auto_hide_mode(&self) -> bool {
        self.current.auto_hide
    }

    /// Where the layout in use came from.
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The last thing the user should know: a layout that was recovered or
    /// could not be saved.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// A panel's entity.
    pub fn panel(&self, id: &PanelId) -> Option<&Entity<DockPanel>> {
        self.pool.get(id)
    }

    /// The handle that takes the keyboard for the page view.
    pub fn main_focus(&self) -> &FocusHandle {
        &self.main_focus
    }

    /// The reader window whose state chooses the layout.
    pub fn main_window(&self) -> Option<&WindowId> {
        if !self.viewer_can_float
            && let Some((window, Place::Region(_))) =
                self.current.layout.locate(&PanelKind::Viewer.id())
        {
            return Some(window);
        }
        self.current.layout.first_reader()
    }

    /// Whether `panel` is in a floating window.
    pub fn is_floating(&self, panel: &PanelId) -> bool {
        matches!(
            self.current.layout.locate(panel),
            Some((_, Place::Floating))
        )
    }

    /// The windows that are open, in id order.
    pub fn window_ids(&self) -> Vec<WindowId> {
        self.windows.keys().cloned().collect()
    }

    /// An open window's handle.
    pub fn window_handle(&self, id: &WindowId) -> Option<AnyWindowHandle> {
        self.windows.get(id).map(|open| open.handle)
    }

    /// Whether a native window belongs to this workspace.
    pub fn owns_window(&self, handle: AnyWindowHandle) -> bool {
        self.native_id(handle).is_some()
    }

    fn native_id(&self, handle: AnyWindowHandle) -> Option<WindowId> {
        self.windows
            .iter()
            .find_map(|(id, open)| (open.handle == handle).then(|| id.clone()))
    }

    /// An open window's dock area.
    pub fn area(&self, id: &WindowId) -> Option<&Entity<DockArea>> {
        self.windows.get(id).map(|open| &open.area)
    }

    /// An open reader window's root.
    pub fn dock_window(&self, id: &WindowId) -> Option<&Entity<DockWindow>> {
        match &self.windows.get(id)?.root {
            Root::Reader(root) => Some(root),
            Root::Float => None,
        }
    }

    /// Calls `hook` now and whenever the layout's auto-hide mode may have
    /// changed.
    pub fn on_auto_hide_mode(&mut self, hook: AutoHideHook, cx: &mut Context<Self>) {
        hook(self.current.auto_hide, cx);
        self.auto_hide_hook = Some(hook);
    }

    /// Puts `main` in the page view panel, with `focus` taking the keyboard
    /// for it: for a page view that has to be made in the window that shows
    /// it, once the host has opened that window.
    pub fn set_main_view(&mut self, main: AnyView, focus: FocusHandle, cx: &mut Context<Self>) {
        self.main_focus = focus.clone();
        if let Some(viewer) = self.pool.get(&PanelKind::Viewer.id()) {
            viewer.update(cx, |viewer, cx| viewer.set_main(main, focus.clone(), cx));
        }
        for open in self.windows.values() {
            if let Root::Reader(root) = &open.root {
                let focus = focus.clone();
                root.update(cx, |root, _| root.set_main_focus(focus));
            }
        }
        cx.notify();
    }

    /// Whether `view` is the page view the workspace shows now.
    pub fn shows_main(&self, view: EntityId, cx: &App) -> bool {
        self.pool
            .get(&PanelKind::Viewer.id())
            .is_some_and(|viewer| viewer.read(cx).shows_main(view))
    }

    /// Lets `hook` give the page view the keyboard when `F6` or `Shift+F6`
    /// enters it, instead of focusing its handle.
    pub fn on_enter_main_view(&mut self, hook: EnterHook) {
        self.enter_hook = Some(hook);
    }

    /// Opens the layout's windows.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        self.apply(cx);
    }

    /// Reads the layout of the workspace in the window state from the store,
    /// or the preset's.
    fn load(&mut self) {
        let (preset, state, monitor) = (self.preset, self.state, self.monitor.clone());
        let mut restored = match self.edited.get(&(preset, state)) {
            Some(Some(edited)) => lt_layout::persist::Restored {
                value: edited.layout.clone(),
                origin: Origin::Saved,
            },
            Some(None) => lt_layout::persist::Restored {
                value: preset.layout(state, monitor),
                origin: Origin::Preset,
            },
            None => self
                .store
                .load(preset, state, || preset.layout(state, monitor)),
        };
        // A window-bound reader cannot move its loader and rendering
        // resources into another OS window while it is live.
        if !self.viewer_can_float
            && let Some((window, Place::Floating)) =
                restored.value.layout.locate(&PanelKind::Viewer.id())
        {
            let window = window.clone();
            let _ = restored.value.layout.attach_panel(&window);
        }
        if let Some(notice) = describe(&restored.origin, "the saved layout") {
            self.notice = Some(notice);
        }
        self.saved = Some(restored.value.clone());
        self.current = restored.value;
        self.origin = restored.origin;
    }

    /// Makes the windows show the model: windows it lacks close, windows it
    /// adds open, and every dock area is rebuilt from it.
    fn apply(&mut self, cx: &mut Context<Self>) {
        // A layout just loaded, reset or saved is what the store has: once
        // its windows are up, where they actually opened is that layout too,
        // and nothing about it needs writing until something changes.
        let unchanged = self.saved.as_ref() == Some(&self.current);
        for open in self.windows.values() {
            clear(open, cx);
        }
        let main = self.main_window().cloned();
        if let (Some(previous), Some(next)) = (&self.primary, &main)
            && previous != next
            && let Some(open) = self.windows.remove(previous)
            && let Some(replaced) = self.windows.insert(next.clone(), open)
        {
            let _ = replaced
                .handle
                .update(cx, |_, window, _| window.remove_window());
        }
        self.primary = main;
        let wanted: Vec<WindowId> = self
            .current
            .layout
            .windows
            .iter()
            .map(|window| window.id.clone())
            .collect();
        let stale: Vec<WindowId> = self
            .windows
            .keys()
            .filter(|id| !wanted.contains(id))
            .cloned()
            .collect();
        for id in stale {
            if let Some(open) = self.windows.remove(&id) {
                let _ = open
                    .handle
                    .update(cx, |_, window, _| window.remove_window());
            }
        }
        let mut windows = self.current.layout.windows.clone();
        windows.sort_by_key(|window| Some(&window.id) != self.primary.as_ref());
        for window in windows {
            if let Err(error) = self.realise(&window, cx) {
                self.notice = Some(format!(
                    "Could not show the {} window: {error}",
                    window.id.as_str()
                ));
            }
            // A workspace without its primary window has nowhere to dock
            // its panels and cannot be handed to the application.
            if Some(&window.id) == self.primary.as_ref() && !self.windows.contains_key(&window.id) {
                break;
            }
        }
        self.publish(cx);
        if unchanged {
            self.sync(cx);
            self.saved = Some(self.current.clone());
        }
        if let Some(hook) = self.auto_hide_hook.clone() {
            hook(self.current.auto_hide, cx);
        }
        cx.notify();
    }

    /// What the reader window `window` draws.
    fn snapshot(&self, window: &WindowId) -> Option<Snapshot> {
        let layout = &self.current.layout;
        Some(Snapshot {
            reader: layout.reader(window)?.clone(),
            preset: self.preset,
            shown: layout
                .panels()
                .into_iter()
                .filter(|panel| layout.is_shown(panel))
                .cloned()
                .collect(),
            main: self.main_window() == Some(window),
            state: self.state,
        })
    }

    /// Tells every window and panel what the model now says.
    fn publish(&self, cx: &mut Context<Self>) {
        for (id, open) in &self.windows {
            if let (Root::Reader(root), Some(snapshot)) = (&open.root, self.snapshot(id)) {
                root.update(cx, |root, cx| root.show(id.clone(), snapshot, cx));
            }
        }
        for (id, panel) in &self.pool {
            let floating = self.is_floating(id);
            panel.update(cx, |panel, cx| panel.set_floating(floating, cx));
        }
    }

    /// Fills an open window's dock area from the model, or opens it.
    fn realise(
        &mut self,
        layout: &WindowLayout,
        cx: &mut Context<Self>,
    ) -> Result<(), BridgeError> {
        let built = build(&layout.content, &self.pool, cx)?;
        if let Some(open) = self.windows.get(&layout.id)
            && matches!(
                (&open.root, &layout.content),
                (Root::Reader(_), WindowContent::Reader(_))
                    | (Root::Float, WindowContent::Panel(_))
            )
        {
            let area = open.area.clone();
            let _ = open.handle.update(cx, |_, window, cx| {
                area.update(cx, |area, cx| install(area, built, window, cx));
            });
            return Ok(());
        }
        if let Some(open) = self.windows.remove(&layout.id) {
            let _ = open
                .handle
                .update(cx, |_, window, _| window.remove_window());
        }
        let options = WindowOptions {
            window_bounds: Some(window_bounds(&layout.placement, cx)),
            kind: match layout.content {
                WindowContent::Reader(_) => WindowKind::Normal,
                WindowContent::Panel(_) => WindowKind::Floating,
            },
            window_min_size: matches!(layout.content, WindowContent::Reader(_))
                .then(|| size(px(570.0), px(240.0))),
            inactive_frame_interval: crate::pacing::inactive_frame_interval(match layout.content {
                WindowContent::Reader(_) => crate::pacing::WindowRole::Reader,
                WindowContent::Panel(_) => crate::pacing::WindowRole::Companion,
            }),
            titlebar: Some(TitlebarOptions {
                title: Some(SharedString::from(match &layout.content {
                    WindowContent::Reader(_) => "Leafturn".to_owned(),
                    WindowContent::Panel(floating) => PanelKind::of(&floating.panel).map_or_else(
                        || floating.panel.as_str().to_owned(),
                        |kind| kind.title().to_owned(),
                    ),
                })),
                ..TitlebarOptions::default()
            }),
            app_id: Some(APP_ID.to_owned()),
            ..WindowOptions::default()
        };
        let (host, id) = (cx.weak_entity(), layout.id.clone());
        let label = SharedString::from(id.as_str().to_owned());
        let (panels, main_focus) = (self.pool.clone(), self.main_focus.clone());
        let snapshot = self.snapshot(&layout.id);
        let opened = match (&layout.content, snapshot) {
            (WindowContent::Reader(_), Some(snapshot)) => {
                gpui_kit::open_window(options, cx, |window, cx| {
                    let (area, _) = DockSkin::dock_area(label, Some(1), window, cx);
                    area.update(cx, |area, cx| install(area, built, window, cx));
                    // Closing a reader window saves the layout first; the
                    // host closes it.
                    let closing = host.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        let (host, handle) = (closing.clone(), window.window_handle());
                        close_later(cx, move |cx| {
                            let _ = host.update(cx, |host, cx| {
                                if let Some(id) = host.native_id(handle) {
                                    host.close_reader(&id, cx);
                                }
                            });
                        });
                        false
                    });
                    cx.new(|cx| {
                        let mut root =
                            DockWindow::new(host, id.clone(), area, panels, main_focus, snapshot);
                        root.watch_bounds(window, cx);
                        root
                    })
                })
                .map(|(handle, root)| {
                    let area = root.read(cx).area().clone();
                    (handle, area, Root::Reader(root))
                })
            }
            (_, _) => gpui_kit::open_window(options, cx, |window, cx| {
                let (area, _) = DockSkin::dock_area(label, Some(1), window, cx);
                area.update(cx, |area, cx| install(area, built, window, cx));
                // Closing a floating window docks its panel back.
                let (closing, panel_window) = (host.clone(), id.clone());
                window.on_window_should_close(cx, move |_, cx| {
                    let (host, window) = (closing.clone(), panel_window.clone());
                    close_later(cx, move |cx| {
                        let _ = host.update(cx, |host, cx| host.attach_window(&window, cx));
                    });
                    false
                });
                cx.new(|cx| {
                    let mut root = FloatWindow::new(host, id.clone(), area);
                    root.watch_bounds(window, cx);
                    root
                })
            })
            .map(|(handle, root)| {
                let area = root.read(cx).area().clone();
                (handle, area, Root::Float)
            }),
        };
        match opened {
            Ok((handle, area, root)) => {
                // Kit edits its docks itself too: a tab moved or a split
                // resized ends up in the model and on disk.
                let changes = cx.subscribe(&area, |host, _, event: &DockEvent, cx| {
                    if matches!(event, DockEvent::LayoutChanged) {
                        host.schedule_save(cx);
                    }
                });
                self.windows.insert(
                    layout.id.clone(),
                    OpenWindow {
                        handle,
                        area,
                        root,
                        _changes: changes,
                    },
                );
            }
            Err(error) => {
                self.notice = Some(format!(
                    "Could not open the {} window: {error}",
                    layout.id.as_str()
                ));
            }
        }
        Ok(())
    }

    /// Reads Kit's live docks, and where each normal window is and on which
    /// monitor, back into the model. A maximized or fullscreen window keeps
    /// the normal placement it returns to.
    pub fn sync(&mut self, cx: &mut Context<Self>) {
        let monitors = monitors(cx);
        for layout in &mut self.current.layout.windows {
            let Some(open) = self.windows.get(&layout.id) else {
                continue;
            };
            let placed = open.handle.update(cx, |_, window, cx| {
                let display = window
                    .display(cx)
                    .and_then(|display| monitor_id(display.as_ref()));
                (window.bounds(), window_state(window), display)
            });
            if let Ok((bounds, WindowState::Normal, display)) = placed {
                let bounds = Rect::new(
                    lt_layout::Point::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    lt_layout::Size::new(
                        f32::from(bounds.size.width).max(1.0),
                        f32::from(bounds.size.height).max(1.0),
                    ),
                );
                let placement = &mut layout.placement;
                placement.bounds = bounds;
                if let Some(monitor) = display.or_else(|| {
                    monitors::monitor_for(&bounds, &monitors).map(|monitor| monitor.id.clone())
                }) {
                    placement.monitor = monitor;
                }
            }
            let WindowContent::Reader(reader) = &mut layout.content else {
                continue;
            };
            match bridge::reader_from_state(&open.area.read(cx).dump(cx), reader) {
                Ok(live) => *reader = live,
                Err(error) => {
                    self.notice = Some(format!(
                        "Could not read the {} window's docks: {error}",
                        layout.id.as_str()
                    ));
                }
            }
        }
    }

    /// Saves a moment after the last change.
    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(SAVE_DELAY);
        self.debounce = Some(cx.spawn(async move |host, cx| {
            timer.await;
            let _ = host.update(cx, |host, cx| host.flush(cx));
        }));
    }

    /// Writes the layout now, unless the store already has it.
    pub fn flush(&mut self, cx: &mut Context<Self>) {
        self.debounce = None;
        self.sync(cx);
        let (preset, state) = (self.preset, self.state);
        let write_failed = self
            .edited
            .get(&(preset, state))
            .and_then(Option::as_ref)
            .is_some_and(|edited| edited.write_failed.load(Ordering::Relaxed));
        if !write_failed && self.saved.as_ref() == Some(&self.current) {
            return;
        }
        self.saved = Some(self.current.clone());
        let layout = self.current.clone();
        let write_failed = Arc::new(AtomicBool::new(false));
        self.edited.insert(
            (preset, state),
            Some(EditedLayout {
                layout: layout.clone(),
                write_failed: write_failed.clone(),
            }),
        );
        self.enqueue("save the layout", cx, move |store| {
            store.save(preset, state, &layout).inspect_err(|_| {
                write_failed.store(true, Ordering::Relaxed);
            })
        });
    }

    /// Captures the live layout and returns its pending writes for shutdown.
    pub fn finish_saving(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        self.flush(cx);
        let writes = self.writes.clone();
        async move {
            if let Some(writes) = writes {
                let _ = writes.recv().await;
            }
        }
    }

    /// Runs `job` on the store once the writes before it are done, on the
    /// background executor.
    fn enqueue(
        &mut self,
        what: &'static str,
        cx: &mut Context<Self>,
        job: impl FnOnce(LayoutStore) -> Result<(), StoreError> + Send + 'static,
    ) {
        let store = self.store.clone();
        let (done, waiting) = async_channel::bounded(1);
        let previous = self.writes.replace(waiting);
        // GPUI waits for shutdown observers on the foreground thread.
        let write = cx.background_spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.recv().await;
            }
            let result = job(store);
            drop(done);
            result
        });
        cx.spawn(async move |host, cx| {
            if let Err(error) = write.await {
                let _ = host.update(cx, |host, cx| {
                    host.notice = Some(format!("Could not {what}: {error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Switches to the layout of `state`, saving the one in use first. The
    /// main window reports its state as it changes.
    pub fn set_window_state(&mut self, state: WindowState, cx: &mut Context<Self>) {
        if state == self.state {
            return;
        }
        self.flush(cx);
        self.state = state;
        self.load();
        self.apply(cx);
    }

    /// Switches to the workspace `preset`, saving the layout in use first.
    pub fn switch_workspace(&mut self, preset: Preset, cx: &mut Context<Self>) {
        if preset == self.preset {
            return;
        }
        self.flush(cx);
        self.preset = preset;
        self.enqueue("remember the workspace", cx, move |store| {
            store.set_active(preset)
        });
        self.load();
        self.apply(cx);
    }

    /// Forgets the workspace's saved layouts and starts again from its
    /// preset. Backups stay.
    pub fn reset_workspace(&mut self, cx: &mut Context<Self>) {
        self.debounce = None;
        let preset = self.preset;
        self.enqueue("reset the workspace", cx, move |store| store.reset(preset));
        self.current = preset.layout(self.state, self.monitor.clone());
        for state in WindowState::ALL {
            self.edited.insert((preset, state), None);
        }
        self.saved = Some(self.current.clone());
        self.origin = Origin::Preset;
        self.apply(cx);
    }

    /// A new floating window's id.
    fn next_float(&mut self) -> WindowId {
        loop {
            self.floats += 1;
            let id = WindowId::new(format!("float-{}", self.floats)).expect("a valid identifier");
            if self.current.layout.window(&id).is_none() {
                return id;
            }
        }
    }

    /// Moves a docked panel, or the page view, into a floating window at
    /// `bounds`, or beside its window.
    pub fn detach_panel(&mut self, panel: &PanelId, bounds: Option<Rect>, cx: &mut Context<Self>) {
        if !self.viewer_can_float && *panel == PanelKind::Viewer.id() {
            return;
        }
        self.sync(cx);
        let Some(home) = self
            .current
            .layout
            .locate(panel)
            .and_then(|(window, place)| matches!(place, Place::Region(_)).then(|| window.clone()))
        else {
            self.notice = Some(format!("{} is not docked", panel.as_str()));
            return;
        };
        let home = self
            .current
            .layout
            .window(&home)
            .expect("a located panel's window exists")
            .placement
            .clone();
        let bounds = bounds.unwrap_or_else(|| {
            let origin = home.bounds.origin;
            Rect::new(
                lt_layout::Point::new(origin.x + 60.0, origin.y + 60.0),
                drag::FLOATING_SIZE,
            )
        });
        // The window goes where the tab was dropped, on whichever monitor
        // that is.
        let monitor = monitors::monitor_for(&bounds, &monitors(cx))
            .map_or(home.monitor, |monitor| monitor.id.clone());
        let placement = WindowPlacement {
            monitor,
            bounds,
            state: WindowState::Normal,
        };
        let id = self.next_float();
        let result = if *panel == PanelKind::Viewer.id() {
            self.current.layout.float_main_view(id, placement)
        } else {
            self.current.layout.detach_panel(panel, id, placement)
        };
        match result {
            Ok(()) => {
                self.apply(cx);
                self.schedule_save(cx);
            }
            Err(error) => {
                self.notice = Some(format!("Could not float {}: {error}", panel.as_str()));
            }
        }
    }

    /// Docks a floating panel back where it came from.
    pub fn attach_panel(&mut self, panel: &PanelId, cx: &mut Context<Self>) {
        let window = self
            .current
            .layout
            .locate(panel)
            .and_then(|(window, place)| (place == Place::Floating).then(|| window.clone()));
        match window {
            Some(window) => self.attach_window(&window, cx),
            None => self.notice = Some(format!("{} is not floating", panel.as_str())),
        }
    }

    /// The reader window `window` was closed: the layout is saved with it
    /// first, floating windows included, and the window closes. When it was
    /// the last reader window, its floating windows close with it.
    pub fn close_reader(&mut self, window: &WindowId, cx: &mut Context<Self>) {
        let Some(handle) = self.window_handle(window) else {
            return;
        };
        self.flush(cx);
        self.close_after_saving(handle, cx);
    }

    fn close_after_saving(&mut self, handle: AnyWindowHandle, cx: &mut Context<Self>) {
        let Some(id) = self.native_id(handle) else {
            return;
        };
        if self.debounce.is_some() {
            self.flush(cx);
        }
        if let Some(writes) = self.writes.clone().filter(|writes| !writes.is_closed()) {
            cx.spawn(async move |host, cx| {
                let _ = writes.recv().await;
                let _ = host.update(cx, |host, cx| host.close_after_saving(handle, cx));
            })
            .detach();
        } else {
            self.remove_reader(&id, cx);
        }
    }

    fn remove_reader(&mut self, window: &WindowId, cx: &mut Context<Self>) {
        let closes_workspace = !self.viewer_can_float && self.primary.as_ref() == Some(window);
        let others = self
            .windows
            .iter()
            .any(|(id, open)| id != window && matches!(open.root, Root::Reader(_)));
        let closing: Vec<WindowId> = if others && !closes_workspace {
            vec![window.clone()]
        } else {
            self.windows.keys().cloned().collect()
        };
        for id in closing {
            if let Some(open) = self.windows.remove(&id) {
                let _ = open
                    .handle
                    .update(cx, |_, window, _| window.remove_window());
            }
        }
        cx.notify();
    }

    /// Closes the floating window `window` and docks its panel back.
    pub fn attach_window(&mut self, window: &WindowId, cx: &mut Context<Self>) {
        self.sync(cx);
        match self.current.layout.attach_panel(window) {
            Ok(_) => {
                self.apply(cx);
                self.schedule_save(cx);
            }
            Err(error) => {
                self.notice = Some(format!("Could not dock {}: {error}", window.as_str()));
            }
        }
    }

    /// The tab Kit is dragging, `panel`, left its window: it floats at
    /// `bounds`.
    pub(super) fn tear_off(&mut self, panel: KitPanelId, bounds: Rect, cx: &mut Context<Self>) {
        let found = self
            .pool
            .iter()
            .find(|(_, entity)| KitPanelId::from(entity.entity_id()) == panel)
            .map(|(id, _)| id.clone());
        if let Some(panel) = found {
            self.detach_panel(&panel, Some(bounds), cx);
        }
    }

    /// Shows `panel` where it lives, or hides it: a dock closes, a floating
    /// panel docks back without showing. A panel on an auto-hide edge comes
    /// up once.
    pub fn toggle_panel(&mut self, panel: &PanelId, cx: &mut Context<Self>) {
        if !self.pool.contains_key(panel) {
            self.notice = Some(format!("There is no {} panel", panel.as_str()));
            return;
        }
        self.sync(cx);
        // A panel shown on an auto-hide edge that is down comes up, rather
        // than closing its dock unseen.
        if self.current.layout.is_shown(panel) && self.hidden_on_its_edge(panel, cx) {
            self.reveal(panel, cx);
            return;
        }
        let home = PanelKind::of(panel).map_or(Region::Left, PanelKind::home);
        match self.current.layout.toggle_panel(panel, home) {
            Ok(shown) => {
                self.apply(cx);
                if shown {
                    self.reveal(panel, cx);
                }
                self.schedule_save(cx);
            }
            Err(error) => {
                self.notice = Some(format!("Could not show {}: {error}", panel.as_str()));
            }
        }
    }

    /// Pins, overlays or auto-hides `edge` of the reader window `window`.
    pub fn set_edge_mode(
        &mut self,
        window: &WindowId,
        edge: Edge,
        mode: RevealMode,
        cx: &mut Context<Self>,
    ) {
        self.sync(cx);
        match self.current.layout.set_edge_mode(window, edge, mode) {
            Ok(()) => {
                self.apply(cx);
                self.schedule_save(cx);
            }
            Err(error) => self.notice = Some(format!("Could not change the edge: {error}")),
        }
    }

    /// Moves a bar of `window` to the inner side of `edge`.
    pub fn move_bar(&mut self, window: &WindowId, bar: &BarId, edge: Edge, cx: &mut Context<Self>) {
        self.sync(cx);
        match self.current.layout.move_bar(window, bar, edge, usize::MAX) {
            Ok(()) => {
                self.apply(cx);
                self.schedule_save(cx);
            }
            Err(error) => self.notice = Some(format!("Could not move the bar: {error}")),
        }
    }

    /// Whether `panel` is docked on an auto-hide edge that is down.
    fn hidden_on_its_edge(&self, panel: &PanelId, cx: &App) -> bool {
        let Some((window, Place::Region(region))) = self.current.layout.locate(panel) else {
            return false;
        };
        let Some(edge) = region.side().map(DockSide::edge) else {
            return false;
        };
        self.dock_window(window).is_some_and(|root| {
            let chrome = root.read(cx).chrome();
            chrome.auto_hides(edge) && !chrome.visible(edge)
        })
    }

    /// Brings the edge that docks `panel` up once, if it auto-hides.
    fn reveal(&self, panel: &PanelId, cx: &mut Context<Self>) {
        let Some((window, Place::Region(region))) = self.current.layout.locate(panel) else {
            return;
        };
        let (Some(edge), Some(open)) =
            (region.side().map(DockSide::edge), self.windows.get(window))
        else {
            return;
        };
        let Root::Reader(root) = &open.root else {
            return;
        };
        let root = root.clone();
        let _ = open.handle.update(cx, |_, window, cx| {
            root.update(cx, |root, cx| {
                if root.chrome().auto_hides(edge) {
                    root.reveal(edge, StateRequest::Enable, window, cx);
                }
            });
        });
    }

    /// `F6` and `Shift+F6` in the window `from`, outside its panels: the
    /// keyboard goes to the next or previous stop of the layout's focus
    /// order, in whichever window it is, wrapping around.
    pub fn cycle_focus(&mut self, from: &WindowId, direction: Direction, cx: &mut Context<Self>) {
        self.sync(cx);
        let order = self.current.layout.focus_order();
        let current = self.windows.get(from).and_then(|open| {
            let pool = &self.pool;
            open.handle
                .update(cx, |_, window, cx| {
                    order.iter().position(|target| {
                        &target.window == from
                            && pool.get(&target.panel).is_some_and(|panel| {
                                panel.read(cx).focus_handle(cx).contains_focused(window, cx)
                            })
                    })
                })
                .ok()
                .flatten()
        });
        self.cycle(&order, current, direction, cx);
    }

    /// `F6` and `Shift+F6` that `panel` handed on: the keyboard goes to the
    /// stop after or before it.
    pub fn cycle_from_panel(
        &mut self,
        panel: &PanelId,
        direction: Direction,
        cx: &mut Context<Self>,
    ) {
        self.sync(cx);
        let order = self.current.layout.focus_order();
        let current = order.iter().position(|target| &target.panel == panel);
        self.cycle(&order, current, direction, cx);
    }

    /// Moves the keyboard from the stop `current` of `order`, or onto an end
    /// of it when no stop has the keyboard.
    fn cycle(
        &mut self,
        order: &[FocusTarget],
        current: Option<usize>,
        direction: Direction,
        cx: &mut Context<Self>,
    ) {
        let Some(last) = order.len().checked_sub(1) else {
            return;
        };
        let region = |target: &FocusTarget| {
            RegionId::new(format!(
                "{}/{}",
                target.window.as_str(),
                target.panel.as_str()
            ))
            .expect("a stop's name is never empty")
        };
        let next = match current {
            Some(current) => {
                let mut ring = FocusRing::new(
                    order
                        .iter()
                        .map(|target| RegionSpec {
                            id: region(target),
                            scopes: PanelKind::of(&target.panel)
                                .map(|kind| vec![kind.scope()])
                                .unwrap_or_default(),
                            focusable: true,
                        })
                        .collect(),
                )
                .expect("a layout holds each panel once");
                ring.focus(&region(&order[current]))
                    .expect("the stop is in the ring");
                let id = ring
                    .cycle(direction)
                    .expect("the ring is not empty")
                    .clone();
                order
                    .iter()
                    .position(|target| region(target) == id)
                    .expect("the ring names a stop")
            }
            // Nothing in the ring has the keyboard: start at an end.
            None => match direction {
                Direction::Forward => 0,
                Direction::Backward => last,
            },
        };
        self.focus_target(&order[next], direction, cx);
    }

    /// Gives `target` the keyboard, raising its window and bringing an
    /// auto-hide edge up.
    fn focus_target(&self, target: &FocusTarget, direction: Direction, cx: &mut Context<Self>) {
        let (Some(open), Some(panel)) = (
            self.windows.get(&target.window),
            self.pool.get(&target.panel),
        ) else {
            return;
        };
        let focus = panel.read(cx).focus_handle(cx);
        let edge = match target.place {
            Place::Region(region) => region.side().map(DockSide::edge),
            Place::Floating => None,
        };
        let root = match &open.root {
            Root::Reader(root) => Some(root.clone()),
            Root::Float => None,
        };
        let enter = self
            .enter_hook
            .clone()
            .filter(|_| target.panel == PanelKind::Viewer.id());
        let _ = open.handle.update(cx, |_, window, cx| {
            if let (Some(edge), Some(root)) = (edge, root) {
                root.update(cx, |root, cx| {
                    if root.chrome().auto_hides(edge) {
                        root.reveal(edge, StateRequest::Enable, window, cx);
                    }
                });
            }
            window.activate_window();
            match enter {
                Some(enter) => enter(direction, window, cx),
                None => focus.focus(window, cx),
            }
        });
    }
}
