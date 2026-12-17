use std::{
    cell::{Cell, RefCell},
    fs,
    path::Path,
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, point, px,
};
use lt_layout::{
    BarId, DockSide, DockTree, Edge, LayoutStore, MonitorId, Origin, PanelId, PanelKind, Preset,
    RevealMode, WindowId, WindowState, drag, persist::ACTIVE_FILE, window::Reader,
    workspace::MAIN_WINDOW,
};

use super::{DockHost, bridge::reader_from_state};

/// The page view: a focusable area that counts the clicks and wheel turns
/// that reach it.
struct Page {
    focus: FocusHandle,
    pointer: Rc<Cell<usize>>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (clicked, wheeled) = (Rc::clone(&self.pointer), Rc::clone(&self.pointer));
        div()
            .id("page")
            .track_focus(&self.focus)
            .size_full()
            .on_mouse_down(gpui_kit::MouseButton::Left, move |_, _, _| {
                clicked.set(clicked.get() + 1);
            })
            .on_scroll(move |_, _, _| wheeled.set(wheeled.get() + 1))
            .child("page")
    }
}

/// `AutoHideConfig`'s default hide delay.
const HIDE_DELAY: Duration = Duration::from_secs(1);

fn main_window() -> WindowId {
    WindowId::new(MAIN_WINDOW).unwrap()
}

fn host_in(cx: &mut TestAppContext, dir: &Path) -> Entity<DockHost> {
    host_counting(cx, dir).0
}

fn classic_host_in(cx: &mut TestAppContext, dir: &Path) -> Entity<DockHost> {
    LayoutStore::new(dir.join("layouts"))
        .set_active(Preset::NeeViewClassic)
        .unwrap();
    host_in(cx, dir)
}

/// A host, and how many clicks and wheel turns reached its page view.
fn host_counting(cx: &mut TestAppContext, dir: &Path) -> (Entity<DockHost>, Rc<Cell<usize>>) {
    let pointer = Rc::new(Cell::new(0));
    let counted = Rc::clone(&pointer);
    let host = cx.update(|cx| {
        gpui_kit::init(cx);
        let page = cx.new(|cx| Page {
            focus: cx.focus_handle(),
            pointer: counted,
        });
        let focus = page.read(cx).focus.clone();
        let store = LayoutStore::new(dir.join("layouts"));
        let host = cx.new(|cx| {
            DockHost::new(
                store,
                MonitorId::new("test").unwrap(),
                page.into(),
                focus,
                cx,
            )
        });
        host.update(cx, |host, cx| host.open(cx));
        host
    });
    draw_all(cx, &host);
    (host, pointer)
}

fn handle(cx: &TestAppContext, host: &Entity<DockHost>, window: &WindowId) -> AnyWindowHandle {
    cx.read(|cx| {
        host.read(cx)
            .window_handle(window)
            .expect("the window is open")
    })
}

fn draw_all(cx: &mut TestAppContext, host: &Entity<DockHost>) {
    cx.run_until_parked();
    let handles: Vec<_> = cx.read(|cx| {
        let host = host.read(cx);
        host.window_ids()
            .iter()
            .filter_map(|id| host.window_handle(id))
            .collect()
    });
    for handle in handles {
        cx.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }
    cx.run_until_parked();
}

fn update(
    cx: &mut TestAppContext,
    host: &Entity<DockHost>,
    change: impl FnOnce(&mut DockHost, &mut Context<DockHost>),
) {
    cx.update(|cx| host.update(cx, change));
    draw_all(cx, host);
}

fn reader(cx: &TestAppContext, host: &Entity<DockHost>) -> Reader {
    cx.read(|cx| {
        host.read(cx)
            .layout()
            .reader(&main_window())
            .unwrap()
            .clone()
    })
}

/// The main window's live Kit docks, read as the model.
fn live(cx: &TestAppContext, host: &Entity<DockHost>) -> Reader {
    cx.read(|cx| {
        let host = host.read(cx);
        let model = host.layout().reader(&main_window()).unwrap();
        let area = host.area(&main_window()).unwrap();
        reader_from_state(&area.read(cx).dump(cx), model).unwrap()
    })
}

/// Kit and the model agree on every tree of the main window.
fn assert_consistent(cx: &TestAppContext, host: &Entity<DockHost>) {
    let (model, live) = (reader(cx, host), live(cx, host));
    assert_eq!(live.center, model.center);
    let trees = |reader: &Reader| {
        reader
            .docks
            .iter()
            .map(|(side, dock)| (*side, dock.tree.clone(), dock.open))
            .collect::<Vec<_>>()
    };
    assert_eq!(trees(&live), trees(&model));
}

fn focused(
    cx: &mut TestAppContext,
    host: &Entity<DockHost>,
    window: &WindowId,
    panel: &PanelId,
) -> bool {
    let handle = handle(cx, host, window);
    let focus = cx.read(|cx| {
        host.read(cx)
            .panel(panel)
            .unwrap()
            .read(cx)
            .focus_handle(cx)
    });
    cx.update_window(handle, |_, window, cx| focus.contains_focused(window, cx))
        .unwrap()
}

#[gpui_kit::test]
fn the_workspace_opens_with_every_panel_and_kit_matches_the_model(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    cx.read(|cx| {
        let host = host.read(cx);
        assert_eq!(host.preset(), Preset::Reader);
        assert_eq!(host.window_state(), WindowState::Normal);
        assert!(matches!(host.origin(), Origin::Preset));
        assert_eq!(host.notice(), None);
        assert_eq!(host.window_ids(), [main_window()]);
        assert!(host.auto_hide_mode());
        for kind in PanelKind::ALL {
            let panel = host.panel(&kind.id()).unwrap().read(cx);
            assert_eq!((panel.kind(), panel.id()), (kind, &kind.id()));
        }
        // The page view panel hands the keyboard to the page view.
        let viewer = host.panel(&PanelKind::Viewer.id()).unwrap();
        assert_eq!(viewer.read(cx).focus_handle(cx), *host.main_focus());
    });
    assert_consistent(cx, &host);
    let model = reader(cx, &host);
    assert!(!model.docks.contains_key(&DockSide::Left));
    assert!(!model.docks[&DockSide::Right].open);
    // Nothing changed, so nothing was written.
    update(cx, &host, |host, cx| host.flush(cx));
    assert!(!dir.path().join("layouts").exists());
}

#[gpui_kit::test]
fn every_preset_opens_and_a_switch_saves_the_layout_it_leaves(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    let store = LayoutStore::new(dir.path().join("layouts"));
    let navigator = PanelKind::Navigator.id();
    // Showing the navigator opens the closed right dock.
    update(cx, &host, |host, cx| host.toggle_panel(&navigator, cx));
    assert!(cx.read(|cx| host.read(cx).layout().is_shown(&navigator)));
    assert_consistent(cx, &host);

    for preset in [Preset::NeeViewClassic, Preset::Browser, Preset::Organiser] {
        update(cx, &host, |host, cx| host.switch_workspace(preset, cx));
        assert_eq!(cx.read(|cx| host.read(cx).preset()), preset);
        assert_eq!(
            reader(cx, &host),
            preset
                .layout(WindowState::Normal, MonitorId::new("test").unwrap())
                .layout
                .reader(&main_window())
                .unwrap()
                .clone()
        );
        assert_consistent(cx, &host);
    }
    // The layout left behind was saved, and coming back restores it.
    assert!(store.path(Preset::Reader, WindowState::Normal).exists());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Reader, cx)
    });
    cx.read(|cx| {
        let host = host.read(cx);
        assert!(host.origin().is_saved());
        assert!(host.layout().is_shown(&navigator));
    });
    assert_consistent(cx, &host);
    assert_eq!(store.active().value, Preset::Reader);
    // Switching to the workspace in use changes nothing.
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Reader, cx)
    });

    // A reset forgets the saved layouts and starts from the preset.
    update(cx, &host, |host, cx| host.reset_workspace(cx));
    assert!(!cx.read(|cx| host.read(cx).layout().is_shown(&navigator)));
    assert!(!store.path(Preset::Reader, WindowState::Normal).exists());
    assert!(cx.read(|cx| matches!(host.read(cx).origin(), Origin::Preset)));
}

#[gpui_kit::test]
fn a_workspace_switch_back_sees_edits_before_the_disk_write(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    let menu = BarId::new("menu").unwrap();
    cx.update(|cx| {
        host.update(cx, |host, cx| {
            host.move_bar(&main_window(), &menu, Edge::Bottom, cx);
            host.switch_workspace(Preset::Browser, cx);
            host.switch_workspace(Preset::Reader, cx);
            assert_eq!(
                host.layout()
                    .reader(&main_window())
                    .unwrap()
                    .bars
                    .edge_of(&menu),
                Some(Edge::Bottom)
            );
        });
    });
}

#[gpui_kit::test]
fn changing_the_primary_layout_id_keeps_the_native_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let store = LayoutStore::new(dir.path().join("layouts"));
    let mut preset = Preset::Browser.layout(WindowState::Normal, MonitorId::new("test").unwrap());
    let changed_id = WindowId::new("browser-main").unwrap();
    preset.layout.windows[0].id = changed_id.clone();
    store
        .save(Preset::Browser, WindowState::Normal, &preset)
        .unwrap();

    let host = host_in(cx, dir.path());
    let native = handle(cx, &host, &main_window());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Browser, cx)
    });
    assert_eq!(handle(cx, &host, &changed_id), native);
    assert!(!VisualTestContext::from_window(native, cx).simulate_close());
    cx.run_until_parked();
    assert!(cx.read(|cx| host.read(cx).window_ids().is_empty()));
}

#[gpui_kit::test]
fn closing_the_hosted_viewer_also_closes_companion_dock_windows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let store = LayoutStore::new(dir.path().join("layouts"));
    let mut preset = Preset::Reader.layout(WindowState::Normal, MonitorId::new("test").unwrap());
    let lt_layout::window::WindowContent::Reader(first) = &mut preset.layout.windows[0].content
    else {
        unreachable!()
    };
    let second = lt_layout::window::Reader {
        center: first.center.take(),
        docks: Default::default(),
        edges: Default::default(),
        bars: Default::default(),
    };
    let viewer = WindowId::new("viewer-window").unwrap();
    preset.layout.windows.push(lt_layout::window::WindowLayout {
        id: viewer.clone(),
        placement: preset.layout.windows[0].placement.clone(),
        content: lt_layout::window::WindowContent::Reader(second),
    });
    store
        .save(Preset::Reader, WindowState::Normal, &preset)
        .unwrap();

    let host = cx.update(|cx| {
        gpui_kit::init(cx);
        let host = cx.new(|cx| DockHost::for_reader(store, cx));
        host.update(cx, |host, cx| host.open(cx));
        host
    });
    draw_all(cx, &host);
    assert!(cx.read(|cx| host.read(cx).main_window() == Some(&viewer)));
    assert_eq!(cx.read(|cx| host.read(cx).window_ids().len()), 2);
    let main = handle(cx, &host, &viewer);
    assert!(!VisualTestContext::from_window(main, cx).simulate_close());
    cx.run_until_parked();
    assert!(cx.read(|cx| host.read(cx).window_ids().is_empty()));
}

#[gpui_kit::test]
fn reusing_a_companion_id_for_a_different_window_role_replaces_its_root(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let main = handle(cx, &host, &main_window());
    let tools = WindowId::new("float-1").unwrap();
    update(cx, &host, |host, cx| {
        host.detach_panel(&PanelKind::History.id(), None, cx);
    });
    let old_tools = handle(cx, &host, &tools);
    let mut browser = Preset::Browser.layout(WindowState::Normal, MonitorId::new("test").unwrap());
    browser
        .layout
        .windows
        .push(lt_layout::window::WindowLayout {
            id: tools.clone(),
            placement: browser.layout.windows[0].placement.clone(),
            content: lt_layout::window::WindowContent::Reader(lt_layout::window::Reader {
                center: None,
                docks: Default::default(),
                edges: Default::default(),
                bars: Default::default(),
            }),
        });
    LayoutStore::new(dir.path().join("layouts"))
        .save(Preset::Browser, WindowState::Normal, &browser)
        .unwrap();
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Browser, cx)
    });
    let replacement = handle(cx, &host, &tools);
    assert_ne!(replacement, old_tools);
    assert!(!VisualTestContext::from_window(replacement, cx).simulate_close());
    cx.run_until_parked();
    assert!(cx.read(|cx| host.read(cx).window_handle(&tools).is_none()));
    assert_eq!(handle(cx, &host, &main_window()), main);
}

#[gpui_kit::test]
fn each_window_state_has_its_own_layout_and_auto_hide_mode(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let modes = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&modes);
    update(cx, &host, |host, cx| {
        host.on_auto_hide_mode(Rc::new(move |mode, _| seen.borrow_mut().push(mode)), cx);
    });
    let history = PanelKind::History.id();
    update(cx, &host, |host, cx| host.toggle_panel(&history, cx));
    // The main window going fullscreen switches to the fullscreen layout,
    // whose edges all auto-hide.
    let main = handle(cx, &host, &main_window());
    cx.update_window(main, |_, window, _| window.toggle_fullscreen())
        .unwrap();
    draw_all(cx, &host);
    draw_all(cx, &host);
    cx.read(|cx| {
        let host = host.read(cx);
        assert_eq!(host.window_state(), WindowState::Fullscreen);
        assert!(host.auto_hide_mode());
        let reader = host.layout().reader(&main_window()).unwrap();
        for edge in Edge::ALL {
            assert_eq!(reader.edge(edge).mode, RevealMode::AutoHide, "{edge:?}");
        }
    });
    assert_eq!(*modes.borrow(), [false, false, true]);
    assert_consistent(cx, &host);
    // Back to normal, the normal layout comes back as it was left.
    cx.update_window(main, |_, window, _| window.toggle_fullscreen())
        .unwrap();
    draw_all(cx, &host);
    draw_all(cx, &host);
    cx.read(|cx| {
        let host = host.read(cx);
        assert_eq!(host.window_state(), WindowState::Normal);
        assert!(!host.auto_hide_mode());
        assert!(host.origin().is_saved());
    });
    assert_eq!(modes.borrow().last(), Some(&false));
    // A state the host is already in changes nothing.
    update(cx, &host, |host, cx| {
        host.set_window_state(WindowState::Normal, cx)
    });
    assert_eq!(
        cx.read(|cx| host.read(cx).window_state()),
        WindowState::Normal
    );
}

#[gpui_kit::test]
fn a_corrupt_layout_is_kept_as_bak_and_the_preset_opens(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let store = LayoutStore::new(dir.path().join("layouts"));
    let path = store.path(Preset::Reader, WindowState::Normal);
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(&path, "schema = 1\nwindows = \"broken\"\n").unwrap();
    fs::write(store.dir().join(ACTIVE_FILE), "nonsense").unwrap();
    let host = host_in(cx, dir.path());
    cx.read(|cx| {
        let host = host.read(cx);
        assert_eq!(host.preset(), Preset::Reader);
        assert!(matches!(host.origin(), Origin::Recovered { .. }));
        let notice = host.notice().unwrap();
        assert!(notice.contains(".bak"), "{notice}");
        assert_eq!(host.window_ids(), [main_window()]);
    });
    assert_eq!(
        fs::read_to_string(LayoutStore::backup_path(&path)).unwrap(),
        "schema = 1\nwindows = \"broken\"\n"
    );
    assert!(LayoutStore::backup_path(&store.dir().join(ACTIVE_FILE)).exists());
    assert_consistent(cx, &host);
}

#[gpui_kit::test]
fn panels_and_the_page_view_float_and_dock_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let bookshelf = PanelKind::Bookshelf.id();
    update(cx, &host, |host, cx| {
        host.detach_panel(&bookshelf, None, cx)
    });
    let float = WindowId::new("float-1").unwrap();
    cx.read(|cx| {
        let host = host.read(cx);
        assert_eq!(host.window_ids(), [float.clone(), main_window()]);
        assert!(host.is_floating(&bookshelf));
        assert!(host.dock_window(&float).is_none());
        let area = host.area(&float).unwrap().read(cx).dump(cx);
        assert_eq!(area.center.children.len(), 1);
    });
    assert_consistent(cx, &host);
    assert!(
        !reader(cx, &host).docks[&DockSide::Left]
            .tree
            .contains(&bookshelf)
    );
    // Floating it again, or docking a docked panel, is refused.
    update(cx, &host, |host, cx| {
        host.detach_panel(&bookshelf, None, cx)
    });
    assert!(cx.read(|cx| host.read(cx).notice().unwrap().contains("not docked")));
    let history = PanelKind::History.id();
    update(cx, &host, |host, cx| host.attach_panel(&history, cx));
    assert!(cx.read(|cx| host.read(cx).notice().unwrap().contains("not floating")));
    update(cx, &host, |host, cx| host.attach_window(&main_window(), cx));
    assert!(cx.read(|cx| host.read(cx).notice().unwrap().contains("Could not dock")));

    update(cx, &host, |host, cx| host.attach_panel(&bookshelf, cx));
    assert_eq!(cx.read(|cx| host.read(cx).window_ids()), [main_window()]);
    assert!(
        reader(cx, &host).docks[&DockSide::Left]
            .tree
            .contains(&bookshelf)
    );
    assert_consistent(cx, &host);

    // The page view floats too, leaving the content area empty.
    let viewer = PanelKind::Viewer.id();
    update(cx, &host, |host, cx| host.detach_panel(&viewer, None, cx));
    assert_eq!(reader(cx, &host).center, None);
    assert_eq!(live(cx, &host).center, None);
    assert!(cx.read(|cx| host.read(cx).is_floating(&viewer)));
    update(cx, &host, |host, cx| host.toggle_panel(&viewer, cx));
    assert_eq!(reader(cx, &host).center, Some(DockTree::tabs([viewer])));
    assert_consistent(cx, &host);
    // Every change was saved.
    let store = LayoutStore::new(dir.path().join("layouts"));
    cx.executor().advance_clock(Duration::from_secs(1));
    draw_all(cx, &host);
    assert!(
        store
            .path(Preset::NeeViewClassic, WindowState::Normal)
            .exists()
    );
}

#[gpui_kit::test]
fn a_tab_dragged_out_of_the_window_tears_off_where_the_pointer_is(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let page_list = PanelKind::PageList.id();
    let (root, kit) = cx.read(|cx| {
        let host = host.read(cx);
        let entity = host.panel(&page_list).unwrap();
        (
            host.dock_window(&main_window()).unwrap().clone(),
            gpui_kit::component::dock::PanelId::from(entity.entity_id()),
        )
    });
    let main = handle(cx, &host, &main_window());
    let origin = cx
        .update_window(main, |_, window, _| window.bounds().origin)
        .unwrap();
    // A drag that grazes the edge stays in the dock.
    cx.update_window(main, |_, window, cx| {
        root.update(cx, |root, cx| {
            root.drag_moved(
                kit,
                point(px(-drag::TEAR_OFF_MARGIN), px(300.0)),
                window,
                cx,
            );
        });
    })
    .unwrap();
    draw_all(cx, &host);
    assert_eq!(cx.read(|cx| host.read(cx).window_ids()).len(), 1);
    // Past it, the tab leaves for a window under the pointer.
    cx.update_window(main, |_, window, cx| {
        root.update(cx, |root, cx| {
            root.drag_moved(kit, point(px(-100.0), px(300.0)), window, cx);
        });
    })
    .unwrap();
    draw_all(cx, &host);
    let float = WindowId::new("float-1").unwrap();
    cx.read(|cx| {
        let host = host.read(cx);
        assert!(host.is_floating(&page_list));
        let bounds = host.layout().window(&float).unwrap().placement.bounds;
        let expected = drag::torn_off_bounds(
            lt_layout::Point::new(f32::from(origin.x), f32::from(origin.y)),
            lt_layout::Point::new(-100.0, 300.0),
            drag::FLOATING_SIZE,
        );
        assert_eq!(bounds.size, expected.size);
    });
    assert_consistent(cx, &host);
}

#[gpui_kit::test]
fn an_auto_hide_edge_reveals_its_panel_and_a_focused_filter_holds_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Reader, cx)
    });
    let main = handle(cx, &host, &main_window());
    let root = cx.read(|cx| host.read(cx).dock_window(&main_window()).unwrap().clone());
    let visible = |cx: &TestAppContext, edge| cx.read(|cx| root.read(cx).chrome().visible(edge));
    let size = cx
        .update_window(main, |_, window, _| window.viewport_size())
        .unwrap();
    let mut vcx = VisualTestContext::from_window(main, cx);
    // Every edge starts hidden; the top one comes up at its edge and goes
    // after the hide delay.
    for edge in Edge::ALL {
        assert!(!visible(&vcx, edge), "{edge:?}");
    }
    vcx.simulate_mouse_move(point(size.width / 2.0, px(1.0)), None, Modifiers::default());
    draw_all(&mut vcx, &host);
    assert!(visible(&vcx, Edge::Top));
    vcx.simulate_mouse_move(
        point(size.width / 2.0, size.height / 2.0),
        None,
        Modifiers::default(),
    );
    vcx.executor().advance_clock(HIDE_DELAY / 2);
    assert!(visible(&vcx, Edge::Top));
    vcx.executor().advance_clock(HIDE_DELAY);
    draw_all(&mut vcx, &host);
    assert!(!visible(&vcx, Edge::Top));

    // Showing the page list opens the right dock over the page, once.
    let page_list = PanelKind::PageList.id();
    update(&mut vcx, &host, |host, cx| {
        host.toggle_panel(&page_list, cx)
    });
    assert!(visible(&vcx, Edge::Right));
    assert!(reader(&vcx, &host).docks[&DockSide::Right].open);
    // Kit keeps the dock closed: the reveal layer draws it.
    let kit_open = |cx: &TestAppContext| {
        cx.read(|cx| {
            let area = host.read(cx).area(&main_window()).unwrap();
            area.read(cx)
                .is_dock_open(gpui_kit::component::dock::DockPlacement::Right)
        })
    };
    assert!(!kit_open(&vcx));
    // Hovering the revealed panel keeps it, and the top edge stays down
    // unless the pointer is on its outermost pixel.
    let panel_at = point(size.width - px(40.0), px(5.0));
    vcx.simulate_mouse_move(panel_at, None, Modifiers::default());
    draw_all(&mut vcx, &host);
    vcx.executor().advance_clock(HIDE_DELAY * 2);
    draw_all(&mut vcx, &host);
    assert!(visible(&vcx, Edge::Right));
    assert!(!visible(&vcx, Edge::Top));
    vcx.simulate_mouse_move(
        point(size.width - px(40.0), px(0.5)),
        None,
        Modifiers::default(),
    );
    draw_all(&mut vcx, &host);
    assert!(visible(&vcx, Edge::Top));

    // A focused filter box holds the panel up after the pointer leaves.
    let filter = vcx.read(|cx| {
        host.read(cx)
            .panel(&page_list)
            .unwrap()
            .read(cx)
            .filter()
            .cloned()
            .expect("the page list was drawn")
    });
    vcx.update(|window, cx| filter.update(cx, |filter, cx| filter.focus(window, cx)));
    vcx.simulate_mouse_move(
        point(size.width / 2.0, size.height / 2.0),
        None,
        Modifiers::default(),
    );
    draw_all(&mut vcx, &host);
    vcx.executor().advance_clock(HIDE_DELAY * 3);
    draw_all(&mut vcx, &host);
    assert!(visible(&vcx, Edge::Right));
    // The keyboard back on the page lets it go.
    let page = vcx.read(|cx| host.read(cx).main_focus().clone());
    vcx.update(|window, cx| page.focus(window, cx));
    draw_all(&mut vcx, &host);
    vcx.executor().advance_clock(HIDE_DELAY * 2);
    draw_all(&mut vcx, &host);
    assert!(!visible(&vcx, Edge::Right));
    // A pointer that leaves the window from an edge lets it go too.
    vcx.simulate_mouse_move(point(size.width / 2.0, px(1.0)), None, Modifiers::default());
    draw_all(&mut vcx, &host);
    assert!(visible(&vcx, Edge::Top));
    vcx.simulate_event(gpui_kit::MouseExitEvent {
        position: point(size.width / 2.0, px(1.0)),
        pressed_button: None,
        modifiers: Modifiers::default(),
    });
    vcx.executor().advance_clock(HIDE_DELAY * 2);
    draw_all(&mut vcx, &host);
    assert!(!visible(&vcx, Edge::Top));

    // Pinning an edge shows it for good.
    update(&mut vcx, &host, |host, cx| {
        host.set_edge_mode(&main_window(), Edge::Right, RevealMode::Pinned, cx);
    });
    assert!(visible(&vcx, Edge::Right));
    assert!(kit_open(&vcx));
    assert_consistent(&vcx, &host);
    update(&mut vcx, &host, |host, cx| {
        host.set_edge_mode(
            &WindowId::new("nowhere").unwrap(),
            Edge::Right,
            RevealMode::Pinned,
            cx,
        );
    });
    assert!(vcx.read(|cx| host.read(cx).notice().unwrap().contains("edge")));
}

#[gpui_kit::test]
fn f6_cycles_through_the_page_the_docks_and_floating_panels(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let history = PanelKind::History.id();
    update(cx, &host, |host, cx| host.detach_panel(&history, None, cx));
    let float = WindowId::new("float-1").unwrap();
    let viewer = PanelKind::Viewer.id();
    let shelf = reader(cx, &host).docks[&DockSide::Left]
        .tree
        .active_panel()
        .unwrap()
        .clone();
    let main = handle(cx, &host, &main_window());
    let float_handle = handle(cx, &host, &float);
    // Nothing in the ring has the keyboard: F6 starts at the first stop and
    // Shift+F6 at the last.
    update(cx, &host, |host, cx| {
        host.cycle_focus(&main_window(), lt_input::Direction::Backward, cx);
    });
    assert!(focused(cx, &host, &float, &history));
    update(cx, &host, |host, cx| {
        host.cycle_focus(&float, lt_input::Direction::Forward, cx);
    });
    assert!(focused(cx, &host, &main_window(), &viewer));
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &main_window(), &shelf));
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &float, &history));
    // From the floating window it wraps back to the page, and Shift+F6
    // goes the other way.
    cx.simulate_keystrokes(float_handle, "f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &main_window(), &viewer));
    cx.simulate_keystrokes(main, "shift-f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &float, &history));
    // Another key is not the host's.
    cx.simulate_keystrokes(float_handle, "ctrl-f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &float, &history));

    // F6 into an auto-hide edge brings it up.
    update(cx, &host, |host, cx| host.attach_panel(&history, cx));
    update(cx, &host, |host, cx| {
        host.set_edge_mode(&main_window(), Edge::Left, RevealMode::AutoHide, cx);
    });
    let root = cx.read(|cx| host.read(cx).dock_window(&main_window()).unwrap().clone());
    assert!(!cx.read(|cx| root.read(cx).chrome().visible(Edge::Left)));
    let page = cx.read(|cx| host.read(cx).main_focus().clone());
    cx.update_window(main, |_, window, cx| page.focus(window, cx))
        .unwrap();
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert!(cx.read(|cx| root.read(cx).chrome().visible(Edge::Left)));
    let left = reader(cx, &host).docks[&DockSide::Left]
        .tree
        .active_panel()
        .unwrap()
        .clone();
    assert!(focused(cx, &host, &main_window(), &left));
}

#[gpui_kit::test]
fn a_bar_moves_to_another_edge_and_bad_moves_are_reported(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    let menu = BarId::new("menu").unwrap();
    update(cx, &host, |host, cx| {
        host.move_bar(&main_window(), &menu, Edge::Bottom, cx)
    });
    let bars = reader(cx, &host).bars;
    assert_eq!(bars.edge_of(&menu), Some(Edge::Bottom));
    update(cx, &host, |host, cx| {
        host.move_bar(
            &main_window(),
            &BarId::new("nothing").unwrap(),
            Edge::Top,
            cx,
        );
    });
    assert!(cx.read(|cx| host.read(cx).notice().unwrap().contains("bar")));
}

/// Where the findable element `name` was last drawn in `window`.
fn bounds_of(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    name: &str,
) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    let id = gpui_kit::ElementId::Name(name.to_owned().into());
    cx.update_window(window, |_, window, _| {
        gpui_kit::base::test_support::find(window, &[], &id)
            .unwrap_or_else(|| panic!("{name} is drawn"))
            .bounds()
    })
    .unwrap()
}

#[gpui_kit::test]
fn the_bars_switch_workspaces_and_toggle_panels(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let main = handle(cx, &host, &main_window());
    let bookshelf = PanelKind::Bookshelf.id();
    // A launcher hides the panel it shows, and shows it again.
    let launcher = bounds_of(cx, main, "bar-panel-side-left-bookshelf-item");
    let mut vcx = VisualTestContext::from_window(main, cx);
    vcx.simulate_click(launcher.center(), Modifiers::default());
    draw_all(&mut vcx, &host);
    assert!(!vcx.read(|cx| host.read(cx).layout().is_shown(&bookshelf)));
    vcx.simulate_click(launcher.center(), Modifiers::default());
    draw_all(&mut vcx, &host);
    assert!(vcx.read(|cx| host.read(cx).layout().is_shown(&bookshelf)));

    // The workspace switcher on the menu bar.
    let reader_button = bounds_of(&mut vcx, main, "workspace-reader-item");
    vcx.simulate_click(reader_button.center(), Modifiers::default());
    draw_all(&mut vcx, &host);
    assert_eq!(vcx.read(|cx| host.read(cx).preset()), Preset::Reader);
    // The Reader's menu bar hides at the top edge until the pointer is there.
    let size = vcx
        .update_window(main, |_, window, _| window.viewport_size())
        .unwrap();
    vcx.simulate_mouse_move(point(size.width / 2.0, px(1.0)), None, Modifiers::default());
    draw_all(&mut vcx, &host);
    let classic = bounds_of(&mut vcx, main, "workspace-neeview-classic-item");
    vcx.simulate_click(classic.center(), Modifiers::default());
    draw_all(&mut vcx, &host);
    assert_eq!(
        vcx.read(|cx| host.read(cx).preset()),
        Preset::NeeViewClassic
    );
}

#[gpui_kit::test]
fn a_bar_dragged_to_another_edge_moves_there(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let main = handle(cx, &host, &main_window());
    let grip = bounds_of(cx, main, "bar-grip-menu").center();
    let size = cx
        .update_window(main, |_, window, _| window.viewport_size())
        .unwrap();
    let mut vcx = VisualTestContext::from_window(main, cx);
    let left = Some(gpui_kit::MouseButton::Left);
    vcx.simulate_mouse_move(grip, None, Modifiers::default());
    vcx.simulate_mouse_down(grip, gpui_kit::MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(grip + point(px(0.0), px(40.0)), left, Modifiers::default());
    draw_all(&mut vcx, &host);
    let bottom = point(size.width / 2.0, size.height - px(8.0));
    vcx.simulate_mouse_move(bottom, left, Modifiers::default());
    draw_all(&mut vcx, &host);
    vcx.simulate_mouse_up(bottom, gpui_kit::MouseButton::Left, Modifiers::default());
    draw_all(&mut vcx, &host);
    let menu = BarId::new("menu").unwrap();
    assert_eq!(reader(&vcx, &host).bars.edge_of(&menu), Some(Edge::Bottom));
}

#[gpui_kit::test]
fn a_kit_tab_dragged_out_of_the_window_tears_off(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let main = handle(cx, &host, &main_window());
    let area = cx.read(|cx| {
        host.read(cx)
            .area(&main_window())
            .unwrap()
            .read(cx)
            .bounds()
    });
    // The left dock's first tab, at the top left of the dock area.
    let tab = area.origin + point(px(30.0), px(14.0));
    let mut vcx = VisualTestContext::from_window(main, cx);
    let left = Some(gpui_kit::MouseButton::Left);
    vcx.simulate_mouse_move(tab, None, Modifiers::default());
    vcx.simulate_mouse_down(tab, gpui_kit::MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(tab + point(px(20.0), px(20.0)), left, Modifiers::default());
    draw_all(&mut vcx, &host);
    vcx.simulate_mouse_move(point(px(-120.0), px(300.0)), left, Modifiers::default());
    draw_all(&mut vcx, &host);
    let floating: Vec<_> = vcx.read(|cx| {
        let host = host.read(cx);
        PanelKind::ALL
            .into_iter()
            .filter(|kind| host.is_floating(&kind.id()))
            .collect()
    });
    assert_eq!(floating.len(), 1, "{floating:?}");
    assert_eq!(vcx.read(|cx| host.read(cx).window_ids()).len(), 2);
    assert!(!vcx.read(|cx| cx.has_active_drag()));
}

#[gpui_kit::test]
fn the_toolbar_floats_and_docks_a_panel(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let bookshelf = PanelKind::Bookshelf.id();
    let weak = host.downgrade();
    let floating = |cx: &TestAppContext| {
        cx.read(|cx| {
            host.read(cx)
                .panel(&bookshelf)
                .unwrap()
                .read(cx)
                .is_floating()
        })
    };
    cx.update(|cx| super::panels::float_or_dock(&weak, &bookshelf, false, cx));
    draw_all(cx, &host);
    assert!(floating(cx));
    cx.update(|cx| super::panels::float_or_dock(&weak, &bookshelf, true, cx));
    draw_all(cx, &host);
    assert!(!floating(cx));
    assert_eq!(cx.read(|cx| host.read(cx).window_ids()), [main_window()]);
}

#[gpui_kit::test]
fn unreadable_files_unknown_panels_and_failed_saves_are_reported(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    // A file where the layout directory should be: nothing can be read from
    // it or written into it, and it is left alone.
    fs::write(dir.path().join("layouts"), "not a directory").unwrap();
    let host = host_in(cx, dir.path());
    cx.read(|cx| {
        let host = host.read(cx);
        assert!(matches!(host.origin(), Origin::Unreadable { .. }));
        assert!(host.notice().unwrap().contains("Could not read"));
        assert_eq!(host.preset(), Preset::Reader);
    });
    update(cx, &host, |host, cx| {
        host.toggle_panel(&PanelId::new("telescope").unwrap(), cx)
    });
    assert!(cx.read(|cx| {
        host.read(cx)
            .notice()
            .unwrap()
            .contains("no telescope panel")
    }));
    // A tab that is none of the host's tears nothing off.
    let stranger = gpui_kit::component::dock::PanelId::from(host.entity_id());
    update(cx, &host, |host, cx| {
        let bounds = lt_layout::Rect::new(lt_layout::Point::new(0.0, 0.0), drag::FLOATING_SIZE);
        host.tear_off(stranger, bounds, cx);
    });
    assert_eq!(cx.read(|cx| host.read(cx).window_ids()).len(), 1);
    // The save fails and says so, and the next change tries again.
    update(cx, &host, |host, cx| {
        host.toggle_panel(&PanelKind::Navigator.id(), cx);
        host.flush(cx);
    });
    assert!(cx.read(|cx| host.read(cx).notice().unwrap().contains("Could not save")));
    assert_eq!(
        fs::read_to_string(dir.path().join("layouts")).unwrap(),
        "not a directory"
    );
}

/// A reader made in the main window and hosted as the page view, handing
/// `F6` on at its ends and entering at the matching end.
fn host_reader(
    cx: &mut TestAppContext,
    host: &Entity<DockHost>,
) -> Entity<crate::reader::ReaderView> {
    let main = handle(cx, host, &main_window());
    let reader = cx
        .update_window(main, |_, window, cx| {
            cx.new(|cx| {
                crate::reader::ReaderView::new(
                    "Hosted".into(),
                    || {
                        Ok((3.try_into().unwrap(), |index| {
                            Ok(crate::reader::tests::picture(index, 400, 560))
                        }))
                    },
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    update(cx, host, |host, cx| {
        let focus = reader.read(cx).page_focus();
        reader.update(cx, |reader, _| reader.set_dock_hosted());
        let entering = reader.clone();
        host.on_enter_main_view(Rc::new(move |direction, window, cx| {
            entering.update(cx, |reader, cx| reader.enter_regions(direction, window, cx));
        }));
        host.set_main_view(reader.clone().into(), focus, cx);
    });
    reader
}

#[gpui_kit::test]
fn a_reader_view_fits_inside_pinned_left_and_bottom_docks(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Browser, cx)
    });
    let reader = host_reader(cx, &host);
    draw_all(cx, &host);
    let main = handle(cx, &host, &main_window());
    cx.update_window(main, |_, window, cx| {
        let viewport = reader.read(cx).viewport_rect(window);
        let scale = f64::from(window.scale_factor());
        let height = f64::from(f32::from(window.viewport_size().height)) * scale;
        assert!(viewport.min.x >= 360.0 * scale, "{viewport:?}");
        assert!(viewport.max.y <= height - 180.0 * scale, "{viewport:?}");
        assert!(
            viewport.width() > 0.0 && viewport.height() > 0.0,
            "{viewport:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn f6_leaves_a_hosted_reader_at_its_ends_and_enters_it_at_the_matching_end(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let reader = host_reader(cx, &host);
    let main = handle(cx, &host, &main_window());
    let shelf = reader_tree_active(cx, &host, DockSide::Left);
    let page = cx.read(|cx| reader.read(cx).page_focus());
    let region = |cx: &mut TestAppContext| {
        cx.update_window(main, |_, window, cx| {
            reader.read(cx).focused_region_name(window)
        })
        .unwrap()
    };
    cx.update_window(main, |_, window, cx| page.focus(window, cx))
        .unwrap();
    draw_all(cx, &host);
    // Inside the reader F6 moves through its regions; past the last one it
    // goes on to the next panel instead of wrapping.
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert_eq!(region(cx), Some("slider"));
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &main_window(), &shelf));
    // Shift+F6 comes back in at the reader's last region, and leaves past
    // its first.
    cx.simulate_keystrokes(main, "shift-f6");
    draw_all(cx, &host);
    assert_eq!(region(cx), Some("slider"));
    cx.simulate_keystrokes(main, "shift-f6 shift-f6");
    draw_all(cx, &host);
    assert_eq!(region(cx), Some("toolbar"));
    cx.simulate_keystrokes(main, "shift-f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &main_window(), &shelf));
    // F6 enters at the first region.
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert_eq!(region(cx), Some("toolbar"));
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert_eq!(region(cx), Some("page"));
}

fn reader_tree_active(cx: &TestAppContext, host: &Entity<DockHost>, side: DockSide) -> PanelId {
    reader(cx, host).docks[&side]
        .tree
        .active_panel()
        .unwrap()
        .clone()
}

/// Whether `edge` of the main window is up.
fn edge_up(cx: &TestAppContext, host: &Entity<DockHost>, edge: Edge) -> bool {
    cx.read(|cx| {
        host.read(cx)
            .dock_window(&main_window())
            .unwrap()
            .read(cx)
            .chrome()
            .visible(edge)
    })
}

/// Gives the page view the keyboard.
fn focus_page(cx: &mut TestAppContext, host: &Entity<DockHost>) {
    let main = handle(cx, host, &main_window());
    let page = cx.read(|cx| host.read(cx).main_focus().clone());
    cx.update_window(main, |_, window, cx| page.focus(window, cx))
        .unwrap();
    draw_all(cx, host);
}

#[gpui_kit::test]
fn a_split_dock_on_a_revealed_edge_shows_every_slot_to_the_keyboard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Browser, cx)
    });
    let main = handle(cx, &host, &main_window());
    cx.update_window(main, |_, window, _| window.toggle_fullscreen())
        .unwrap();
    draw_all(cx, &host);
    draw_all(cx, &host);
    assert_eq!(
        cx.read(|cx| host.read(cx).window_state()),
        WindowState::Fullscreen
    );
    // Both slots of the left split are stops, and both are drawn when the
    // edge comes up: the keyboard reaches the bookshelf below the tree.
    let (tree, shelf) = (PanelKind::FolderTree.id(), PanelKind::Bookshelf.id());
    let order: Vec<PanelId> = cx.read(|cx| {
        host.read(cx)
            .layout()
            .focus_order()
            .into_iter()
            .map(|target| target.panel)
            .collect()
    });
    assert_eq!(
        order[..3],
        [PanelKind::Viewer.id(), tree.clone(), shelf.clone()]
    );
    focus_page(cx, &host);
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert!(edge_up(cx, &host, Edge::Left));
    assert!(focused(cx, &host, &main_window(), &tree));
    cx.simulate_keystrokes(main, "f6");
    draw_all(cx, &host);
    assert!(focused(cx, &host, &main_window(), &shelf));
    // Once the edge hides around the keyboard, the keyboard goes back to the
    // page.
    cx.executor().advance_clock(HIDE_DELAY * 2);
    draw_all(cx, &host);
    assert!(!edge_up(cx, &host, Edge::Left));
    assert!(focused(cx, &host, &main_window(), &PanelKind::Viewer.id()));

    // In Organiser the playlists sit below the bookmarks on the right, and a
    // filter focused there holds the edge up.
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Organiser, cx)
    });
    let (bookmarks, playlists) = (PanelKind::BookmarkList.id(), PanelKind::Playlists.id());
    update(cx, &host, |host, cx| {
        host.cycle_from_panel(&bookmarks, lt_input::Direction::Forward, cx);
    });
    assert!(edge_up(cx, &host, Edge::Right));
    assert!(focused(cx, &host, &main_window(), &playlists));
    let filter = cx.read(|cx| {
        host.read(cx)
            .panel(&playlists)
            .unwrap()
            .read(cx)
            .filter()
            .cloned()
            .expect("the playlists panel was drawn")
    });
    cx.update_window(main, |_, window, cx| {
        filter.update(cx, |filter, cx| filter.focus(window, cx));
    })
    .unwrap();
    draw_all(cx, &host);
    cx.executor().advance_clock(HIDE_DELAY * 3);
    draw_all(cx, &host);
    assert!(edge_up(cx, &host, Edge::Right));
}

#[gpui_kit::test]
fn a_revealed_edge_takes_clicks_and_the_wheel_from_the_page(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (host, pointer) = host_counting(cx, dir.path());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Reader, cx)
    });
    let page_list = PanelKind::PageList.id();
    update(cx, &host, |host, cx| host.toggle_panel(&page_list, cx));
    assert!(edge_up(cx, &host, Edge::Right));
    let main = handle(cx, &host, &main_window());
    let size = cx
        .update_window(main, |_, window, _| window.viewport_size())
        .unwrap();
    let over_panel = point(size.width - px(60.0), size.height / 2.0);
    let mut vcx = VisualTestContext::from_window(main, cx);
    vcx.simulate_click(over_panel, Modifiers::default());
    vcx.simulate_event(gpui_kit::ScrollEvent {
        position: over_panel,
        delta: gpui_kit::ScrollDelta::Lines(point(0.0, 1.0)),
        ..Default::default()
    });
    draw_all(&mut vcx, &host);
    assert!(edge_up(&vcx, &host, Edge::Right));
    assert_eq!(pointer.get(), 0);
    // The page itself still takes them.
    let on_page = point(size.width / 3.0, size.height / 2.0);
    vcx.simulate_click(on_page, Modifiers::default());
    assert_eq!(pointer.get(), 1);
}

#[gpui_kit::test]
fn toggling_a_panel_on_a_hidden_auto_hide_edge_brings_it_up(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Reader, cx)
    });
    let page_list = PanelKind::PageList.id();
    update(cx, &host, |host, cx| host.toggle_panel(&page_list, cx));
    assert!(edge_up(cx, &host, Edge::Right));
    cx.executor().advance_clock(HIDE_DELAY * 2);
    draw_all(cx, &host);
    assert!(!edge_up(cx, &host, Edge::Right));
    // Shown but out of sight, the panel comes up rather than going away.
    update(cx, &host, |host, cx| host.toggle_panel(&page_list, cx));
    assert!(edge_up(cx, &host, Edge::Right));
    assert!(reader(cx, &host).docks[&DockSide::Right].open);
    // In sight, the toggle puts it away.
    update(cx, &host, |host, cx| host.toggle_panel(&page_list, cx));
    assert!(!reader(cx, &host).docks[&DockSide::Right].open);
}

#[gpui_kit::test]
fn a_key_press_keeps_a_revealed_edge_up(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Reader, cx)
    });
    focus_page(cx, &host);
    let main = handle(cx, &host, &main_window());
    let size = cx
        .update_window(main, |_, window, _| window.viewport_size())
        .unwrap();
    let mut vcx = VisualTestContext::from_window(main, cx);
    vcx.simulate_mouse_move(point(size.width / 2.0, px(1.0)), None, Modifiers::default());
    vcx.simulate_mouse_move(
        point(size.width / 2.0, size.height / 2.0),
        None,
        Modifiers::default(),
    );
    draw_all(&mut vcx, &host);
    assert!(edge_up(&vcx, &host, Edge::Top));
    // Typing just before the hide delay runs out starts it again.
    vcx.executor().advance_clock(HIDE_DELAY * 4 / 5);
    vcx.simulate_keystrokes("x");
    vcx.executor().advance_clock(HIDE_DELAY / 2);
    draw_all(&mut vcx, &host);
    assert!(edge_up(&vcx, &host, Edge::Top));
    vcx.executor().advance_clock(HIDE_DELAY);
    draw_all(&mut vcx, &host);
    assert!(!edge_up(&vcx, &host, Edge::Top));
}

#[gpui_kit::test]
fn windows_remember_their_monitor_and_a_resize_is_saved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let history = PanelKind::History.id();
    let dropped = lt_layout::Rect::new(
        lt_layout::Point::new(100.0, 120.0),
        lt_layout::Size::new(420.0, 360.0),
    );
    update(cx, &host, |host, cx| {
        host.detach_panel(&history, Some(dropped), cx)
    });
    // The host was told about a monitor named `test`; the window went to
    // the display GPUI has, and both windows say so once read back.
    let display =
        cx.update(|cx| super::host::monitor_id(cx.primary_display().unwrap().as_ref()).unwrap());
    let float = WindowId::new("float-1").unwrap();
    update(cx, &host, |host, cx| host.sync(cx));
    cx.read(|cx| {
        let layout = host.read(cx).layout();
        assert_eq!(layout.window(&float).unwrap().placement.monitor, display);
        assert_eq!(
            layout.window(&main_window()).unwrap().placement.monitor,
            display
        );
    });
    // A resize is saved a moment later, without any other change.
    update(cx, &host, |host, cx| host.flush(cx));
    let float_handle = handle(cx, &host, &float);
    let mut vcx = VisualTestContext::from_window(float_handle, cx);
    vcx.simulate_resize(gpui_kit::size(px(500.0), px(400.0)));
    vcx.executor().advance_clock(super::windows::SAVE_DELAY * 2);
    draw_all(&mut vcx, &host);
    let store = LayoutStore::new(dir.path().join("layouts"));
    let saved = store.load(Preset::NeeViewClassic, WindowState::Normal, || {
        unreachable!("the layout was saved")
    });
    let size = saved
        .value
        .layout
        .window(&float)
        .unwrap()
        .placement
        .bounds
        .size;
    assert_eq!((size.width, size.height), (500.0, 400.0));
}

#[gpui_kit::test]
fn closing_windows_saves_the_layout_and_the_last_reader_takes_its_floats(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let history = PanelKind::History.id();
    let float = WindowId::new("float-1").unwrap();
    // Closing a floating window docks its panel back.
    update(cx, &host, |host, cx| host.detach_panel(&history, None, cx));
    let mut vcx = VisualTestContext::from_window(handle(cx, &host, &float), cx);
    assert!(!vcx.simulate_close());
    vcx.run_until_parked();
    draw_all(&mut vcx, &host);
    assert!(!vcx.read(|cx| host.read(cx).is_floating(&history)));
    // Closing the reader window saves the layout, its floating window
    // included, and closes both.
    update(&mut vcx, &host, |host, cx| {
        host.detach_panel(&history, None, cx)
    });
    let mut vcx = VisualTestContext::from_window(handle(&vcx, &host, &main_window()), &vcx);
    assert!(!vcx.simulate_close());
    vcx.run_until_parked();
    assert!(vcx.read(|cx| host.read(cx).window_ids().is_empty()));
    let store = LayoutStore::new(dir.path().join("layouts"));
    let saved = store.load(Preset::NeeViewClassic, WindowState::Normal, || {
        unreachable!("the layout was saved")
    });
    assert!(
        saved
            .value
            .layout
            .window(&WindowId::new("float-2").unwrap())
            .is_some()
    );
}

#[gpui_kit::test]
fn close_persists_a_dock_change_accepted_while_waiting_for_a_write(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    let history = PanelKind::History.id();
    cx.update(|cx| {
        host.update(cx, |host, cx| {
            host.detach_panel(&history, None, cx);
            host.close_reader(&main_window(), cx);
            host.attach_panel(&history, cx);
            assert!(!host.is_floating(&history));
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| host.read(cx).window_ids().is_empty()));
    let store = LayoutStore::new(dir.path().join("layouts"));
    let saved = store.load(Preset::NeeViewClassic, WindowState::Normal, || {
        panic!("the layout must be saved before removing the window")
    });
    assert!(matches!(
        saved.value.layout.locate(&history),
        Some((_, lt_layout::Place::Region(_)))
    ));
}

#[gpui_kit::test]
fn returning_to_a_workspace_retries_its_failed_layout_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layouts");
    fs::write(&path, "temporarily blocks layout writes").unwrap();
    let host = host_in(cx, dir.path());
    let menu = BarId::new("menu").unwrap();
    update(cx, &host, |host, cx| {
        host.move_bar(&main_window(), &menu, Edge::Bottom, cx);
        host.switch_workspace(Preset::Browser, cx);
    });
    fs::remove_file(&path).unwrap();
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::Reader, cx);
        host.flush(cx);
    });
    let store = LayoutStore::new(path);
    let saved = store.load(Preset::Reader, WindowState::Normal, || {
        panic!("the failed save is retried after storage recovers")
    });
    assert_eq!(
        saved
            .value
            .layout
            .reader(&main_window())
            .unwrap()
            .bars
            .edge_of(&menu),
        Some(Edge::Bottom)
    );
}

#[gpui_kit::test]
fn a_reset_is_not_undone_by_the_next_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
    let navigator = PanelKind::Navigator.id();
    update(cx, &host, |host, cx| host.toggle_panel(&navigator, cx));
    update(cx, &host, |host, cx| host.flush(cx));
    let path =
        LayoutStore::new(dir.path().join("layouts")).path(Preset::Reader, WindowState::Normal);
    assert!(path.exists());
    update(cx, &host, |host, cx| host.reset_workspace(cx));
    cx.executor().advance_clock(super::windows::SAVE_DELAY * 4);
    draw_all(cx, &host);
    update(cx, &host, |host, cx| host.flush(cx));
    assert!(!path.exists());
    assert!(!reader(cx, &host).docks[&DockSide::Right].open);
}

#[gpui_kit::test]
fn unusable_bounds_missing_panels_and_unmovable_files_are_reported(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = classic_host_in(cx, dir.path());
    // A tab torn off to nowhere stays docked.
    let history = PanelKind::History.id();
    let nowhere = lt_layout::Rect::new(
        lt_layout::Point::new(f32::NAN, 0.0),
        lt_layout::Size::new(420.0, 360.0),
    );
    update(cx, &host, |host, cx| {
        host.detach_panel(&history, Some(nowhere), cx)
    });
    cx.read(|cx| {
        let host = host.read(cx);
        assert!(!host.is_floating(&history));
        assert!(
            host.notice()
                .unwrap()
                .starts_with("Could not float history")
        );
    });
    // A tree naming a panel the host lacks cannot be built.
    let built = cx.read(|cx| {
        super::bridge::layout_from_tree(
            &DockTree::tabs([PanelKind::Viewer.id()]),
            &std::collections::BTreeMap::new(),
            cx,
        )
        .map(drop)
    });
    assert!(matches!(
        built,
        Err(super::bridge::BridgeError::MissingPanel(panel)) if panel == "viewer"
    ));
    // A file that could be neither used nor kept aside is named.
    let unmoved = Origin::Unrecovered {
        reason: lt_layout::persist::LoadError::Workspace("no page view".into()),
        error: std::io::Error::other("read-only"),
    };
    let notice = super::host::describe(&unmoved, "the saved layout").unwrap();
    assert!(notice.contains("no page view") && notice.contains("read-only"));
    // A page view panel with no page view says so.
    let window = cx.add_window(|_, cx| {
        super::panels::DockPanel::new(
            PanelKind::Viewer,
            gpui_kit::WeakEntity::new_invalid(),
            None,
            true,
            cx,
        )
    });
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    let kind = window.read_with(cx, |panel, _| panel.kind()).unwrap();
    assert_eq!(kind, PanelKind::Viewer);
}
