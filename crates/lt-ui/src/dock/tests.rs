use std::{cell::RefCell, fs, path::Path, rc::Rc, time::Duration};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, point, px,
};
use lt_layout::{
    BarId, DockSide, DockTree, Edge, LayoutStore, MonitorId, Origin, PanelId, PanelKind, Preset,
    RevealMode, WindowId, WindowState, drag, window::Reader, workspace::MAIN_WINDOW,
};

use super::{DockHost, bridge::reader_from_state};

/// The page view: a focusable area.
struct Page {
    focus: FocusHandle,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("page")
            .track_focus(&self.focus)
            .size_full()
            .child("page")
    }
}

/// `AutoHideConfig`'s default hide delay.
const HIDE_DELAY: Duration = Duration::from_secs(1);

fn main_window() -> WindowId {
    WindowId::new(MAIN_WINDOW).unwrap()
}

fn host_in(cx: &mut TestAppContext, dir: &Path) -> Entity<DockHost> {
    let host = cx.update(|cx| {
        gpui_kit::init(cx);
        let page = cx.new(|cx| Page {
            focus: cx.focus_handle(),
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
    host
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
        assert_eq!(host.preset(), Preset::NeeViewClassic);
        assert_eq!(host.window_state(), WindowState::Normal);
        assert!(matches!(host.origin(), Origin::Preset));
        assert_eq!(host.notice(), None);
        assert_eq!(host.window_ids(), [main_window()]);
        assert!(!host.auto_hide_mode());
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
    assert!(model.docks[&DockSide::Left].open);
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

    for preset in [Preset::Reader, Preset::Browser, Preset::Organiser] {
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
    assert!(
        store
            .path(Preset::NeeViewClassic, WindowState::Normal)
            .exists()
    );
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::NeeViewClassic, cx)
    });
    cx.read(|cx| {
        let host = host.read(cx);
        assert!(host.origin().is_saved());
        assert!(host.layout().is_shown(&navigator));
    });
    assert_consistent(cx, &host);
    assert_eq!(store.active().value, Preset::NeeViewClassic);
    // Switching to the workspace in use changes nothing.
    update(cx, &host, |host, cx| {
        host.switch_workspace(Preset::NeeViewClassic, cx)
    });

    // A reset forgets the saved layouts and starts from the preset.
    update(cx, &host, |host, cx| host.reset_workspace(cx));
    assert!(!cx.read(|cx| host.read(cx).layout().is_shown(&navigator)));
    assert!(
        !store
            .path(Preset::NeeViewClassic, WindowState::Normal)
            .exists()
    );
    assert!(cx.read(|cx| matches!(host.read(cx).origin(), Origin::Preset)));
}

#[gpui_kit::test]
fn each_window_state_has_its_own_layout_and_auto_hide_mode(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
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
    let path = store.path(Preset::NeeViewClassic, WindowState::Normal);
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(&path, "schema = 1\nwindows = \"broken\"\n").unwrap();
    fs::write(store.dir().join("workspace.toml"), "nonsense").unwrap();
    let host = host_in(cx, dir.path());
    cx.read(|cx| {
        let host = host.read(cx);
        assert_eq!(host.preset(), Preset::NeeViewClassic);
        assert!(matches!(host.origin(), Origin::Recovered { .. }));
        let notice = host.notice().unwrap();
        assert!(notice.contains(".bak"), "{notice}");
        assert_eq!(host.window_ids(), [main_window()]);
    });
    assert_eq!(
        fs::read_to_string(LayoutStore::backup_path(&path)).unwrap(),
        "schema = 1\nwindows = \"broken\"\n"
    );
    assert!(LayoutStore::backup_path(&store.dir().join("workspace.toml")).exists());
    assert_consistent(cx, &host);
}

#[gpui_kit::test]
fn panels_and_the_page_view_float_and_dock_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(cx, dir.path());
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
    let host = host_in(cx, dir.path());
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
    let host = host_in(cx, dir.path());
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
    let host = host_in(cx, dir.path());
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
    let host = host_in(cx, dir.path());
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
    let host = host_in(cx, dir.path());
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
    let host = host_in(cx, dir.path());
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
    let host = host_in(cx, dir.path());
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
        assert_eq!(host.preset(), Preset::NeeViewClassic);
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
