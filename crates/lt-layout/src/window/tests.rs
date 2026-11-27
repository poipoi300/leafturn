use super::*;
use crate::bars::Bar;
use crate::dock::Axis;
use crate::geometry::{Point, Rect, Size};
use crate::monitors::{Fallback, MonitorId, WindowState};

fn panel(text: &str) -> PanelId {
    PanelId::new(text).unwrap()
}

fn window_id(text: &str) -> WindowId {
    WindowId::new(text).unwrap()
}

fn placement(monitor: &str) -> WindowPlacement {
    WindowPlacement {
        monitor: MonitorId::new(monitor).unwrap(),
        bounds: Rect::new(Point::new(100.0, 100.0), Size::new(800.0, 600.0)),
        state: WindowState::Normal,
    }
}

fn reader(center: DockTree, docks: &[(DockSide, DockTree)]) -> Reader {
    let mut reader = Reader::new(center);
    reader.docks = docks
        .iter()
        .map(|(side, tree)| {
            (
                *side,
                Dock {
                    tree: tree.clone(),
                    size: 240.0,
                    open: true,
                },
            )
        })
        .collect();
    reader
}

fn main_window(reader: Reader) -> WindowLayout {
    WindowLayout {
        id: window_id("main"),
        placement: placement("DP-1"),
        content: WindowContent::Reader(reader),
    }
}

fn classic() -> Layout {
    let center = DockTree::tabs([panel("viewer")]);
    let left = DockTree::tabs([panel("bookshelf"), panel("page-list")]);
    let bottom = DockTree::tabs([panel("info")]);
    Layout {
        windows: vec![main_window(reader(
            center,
            &[(DockSide::Left, left), (DockSide::Bottom, bottom)],
        ))],
    }
}

fn main_reader(layout: &Layout) -> &Reader {
    layout.reader(&window_id("main")).expect("main is a reader")
}

fn main_reader_mut(layout: &mut Layout) -> &mut Reader {
    layout.reader_mut(&window_id("main")).unwrap()
}

fn with_compare(layout: &mut Layout) {
    main_reader_mut(layout).center = Some(DockTree::split(
        Axis::Horizontal,
        [
            DockTree::tabs([panel("viewer")]),
            DockTree::tabs([panel("compare")]),
        ],
    ));
}

#[test]
fn a_classic_layout_is_valid_and_lists_panels_in_a_stable_order() {
    let layout = classic();
    assert_eq!(layout.validate(), Ok(()));
    let names: Vec<_> = layout.panels().iter().map(|p| p.as_str()).collect();
    assert_eq!(names, ["viewer", "bookshelf", "page-list", "info"]);
    assert_eq!(layout.first_reader(), Some(&window_id("main")));
}

#[test]
fn detaching_a_tab_opens_a_floating_window_that_remembers_its_home() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("page-list"), window_id("float-1"), placement("DP-1"))
        .unwrap();
    assert_eq!(layout.validate(), Ok(()));
    let floating = layout.window(&window_id("float-1")).unwrap();
    assert_eq!(
        floating.content,
        WindowContent::Panel(FloatingPanel {
            panel: panel("page-list"),
            home: Home {
                window: window_id("main"),
                region: Region::Left
            },
        })
    );
    let left = &main_reader(&layout).docks[&DockSide::Left].tree;
    assert_eq!(left, &DockTree::tabs([panel("bookshelf")]));
    assert_eq!(
        layout.locate(&panel("page-list")),
        Some((&window_id("float-1"), Place::Floating))
    );
}

#[test]
fn detaching_the_only_panel_of_a_dock_removes_the_dock() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("info"), window_id("float-1"), placement("DP-1"))
        .unwrap();
    assert!(!main_reader(&layout).docks.contains_key(&DockSide::Bottom));
    assert_eq!(layout.validate(), Ok(()));
}

#[test]
fn the_last_content_panel_cannot_be_detached() {
    let mut layout = classic();
    let error = layout
        .detach_panel(&panel("viewer"), window_id("float-1"), placement("DP-1"))
        .unwrap_err();
    assert_eq!(error, LayoutError::LastCenterPanel("viewer".into()));
    assert_eq!(layout, classic());
}

#[test]
fn one_of_several_content_panels_can_be_detached() {
    let mut layout = classic();
    with_compare(&mut layout);
    layout
        .detach_panel(&panel("compare"), window_id("float-1"), placement("DP-1"))
        .unwrap();
    assert_eq!(
        main_reader(&layout).center,
        Some(DockTree::tabs([panel("viewer")]))
    );
}

#[test]
fn detach_refuses_an_unknown_panel_and_a_taken_window_id() {
    let mut layout = classic();
    let unknown = layout.detach_panel(&panel("nope"), window_id("f"), placement("DP-1"));
    assert_eq!(unknown, Err(LayoutError::UnknownPanel("nope".into())));
    let taken = layout.detach_panel(&panel("info"), window_id("main"), placement("DP-1"));
    assert_eq!(taken, Err(LayoutError::DuplicateWindow("main".into())));
    assert_eq!(layout, classic());
}

#[test]
fn detach_refuses_unusable_bounds_without_touching_the_layout() {
    let mut layout = classic();
    let mut placement = placement("DP-1");
    placement.bounds.size.height = f32::INFINITY;
    let result = layout.detach_panel(&panel("info"), window_id("f"), placement);
    assert_eq!(result, Err(LayoutError::BadBounds("f".into())));
    assert_eq!(layout, classic());
}

#[test]
fn a_panel_already_floating_cannot_be_detached_again() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    let again = layout.detach_panel(&panel("info"), window_id("f2"), placement("DP-1"));
    assert_eq!(again, Err(LayoutError::UnknownPanel("info".into())));
}

#[test]
fn attaching_returns_the_panel_to_its_dock_and_closes_the_window() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("page-list"), window_id("f1"), placement("DP-1"))
        .unwrap();
    let attached = layout.attach_panel(&window_id("f1")).unwrap();
    assert_eq!(
        attached,
        Attached {
            window: window_id("main"),
            region: Region::Left
        }
    );
    assert!(layout.window(&window_id("f1")).is_none());
    assert_eq!(layout.validate(), Ok(()));
    let left = &main_reader(&layout).docks[&DockSide::Left].tree;
    assert_eq!(
        left,
        &DockTree::Tabs {
            panels: vec![panel("bookshelf"), panel("page-list")],
            active: 1
        }
    );
}

#[test]
fn attaching_recreates_a_dock_that_was_removed_and_opens_a_closed_one() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    layout.attach_panel(&window_id("f1")).unwrap();
    let bottom = &main_reader(&layout).docks[&DockSide::Bottom];
    assert_eq!((bottom.size, bottom.open), (DEFAULT_DOCK_SIZE, true));

    layout
        .detach_panel(&panel("page-list"), window_id("f2"), placement("DP-1"))
        .unwrap();
    main_reader_mut(&mut layout)
        .docks
        .get_mut(&DockSide::Left)
        .unwrap()
        .open = false;
    layout.attach_panel(&window_id("f2")).unwrap();
    assert!(main_reader(&layout).docks[&DockSide::Left].open);
}

#[test]
fn a_centre_panel_returns_to_the_content_area() {
    let mut layout = classic();
    with_compare(&mut layout);
    layout
        .detach_panel(&panel("compare"), window_id("f1"), placement("DP-1"))
        .unwrap();
    layout.attach_panel(&window_id("f1")).unwrap();
    let center = main_reader(&layout).center.as_ref().unwrap();
    assert!(center.contains(&panel("compare")));
}

#[test]
fn attaching_falls_back_to_the_first_reader_when_the_home_window_is_gone() {
    let mut layout = classic();
    layout.windows.push(WindowLayout {
        id: window_id("f1"),
        placement: placement("DP-1"),
        content: WindowContent::Panel(FloatingPanel {
            panel: panel("log"),
            home: Home {
                window: window_id("closed"),
                region: Region::Right,
            },
        }),
    });
    let attached = layout.attach_panel(&window_id("f1")).unwrap();
    assert_eq!(
        attached,
        Attached {
            window: window_id("main"),
            region: Region::Right
        }
    );
    assert!(main_reader(&layout).docks.contains_key(&DockSide::Right));
}

#[test]
fn attach_refuses_unknown_and_non_floating_windows() {
    let mut layout = classic();
    assert_eq!(
        layout.attach_panel(&window_id("zz")),
        Err(LayoutError::UnknownWindow("zz".into()))
    );
    assert_eq!(
        layout.attach_panel(&window_id("main")),
        Err(LayoutError::NotFloating("main".into()))
    );
}

#[test]
fn attaching_without_any_reader_window_is_an_error() {
    let mut layout = Layout {
        windows: vec![WindowLayout {
            id: window_id("f1"),
            placement: placement("DP-1"),
            content: WindowContent::Panel(FloatingPanel {
                panel: panel("log"),
                home: Home {
                    window: window_id("gone"),
                    region: Region::Left,
                },
            }),
        }],
    };
    assert_eq!(
        layout.attach_panel(&window_id("f1")),
        Err(LayoutError::NoReaderWindow)
    );
    assert_eq!(layout.first_reader(), None);
}

#[test]
fn detach_then_attach_is_the_identity_for_a_single_tab_dock_panel() {
    let before = classic();
    let mut layout = before.clone();
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    layout.attach_panel(&window_id("f1")).unwrap();
    let mut expected = before;
    main_reader_mut(&mut expected)
        .docks
        .get_mut(&DockSide::Bottom)
        .unwrap()
        .size = DEFAULT_DOCK_SIZE;
    assert_eq!(layout, expected);
}

#[test]
fn the_page_view_floats_and_leaves_the_content_area_empty_until_it_returns() {
    let mut layout = classic();
    layout
        .float_main_view(window_id("main-view"), placement("DP-1"))
        .unwrap();
    assert_eq!(layout.validate(), Ok(()));
    assert_eq!(main_reader(&layout).center, None);
    assert_eq!(layout.main_view_window(), Some(&window_id("main-view")));
    assert!(layout.is_shown(&panel("viewer")));
    assert_eq!(
        layout.float_main_view(window_id("again"), placement("DP-1")),
        Err(LayoutError::MainViewFloating("main-view".into()))
    );
    let regions: Vec<_> = main_reader(&layout).regions().collect();
    assert_eq!(regions, [Region::Left, Region::Bottom]);

    let attached = layout.attach_panel(&window_id("main-view")).unwrap();
    assert_eq!(attached.region, Region::Center);
    assert_eq!(layout, classic());
    assert_eq!(layout.main_view_window(), None);
}

#[test]
fn a_floating_page_view_survives_a_toml_round_trip_without_a_centre_table() {
    let mut layout = classic();
    layout
        .float_main_view(window_id("main-view"), placement("DP-1"))
        .unwrap();
    let text = toml::to_string(&layout).unwrap();
    assert!(!text.contains("[windows.content.center]"), "{text}");
    assert_eq!(toml::from_str::<Layout>(&text).unwrap(), layout);
}

#[test]
fn floating_the_page_view_needs_it_in_a_reader_window() {
    let mut layout = classic();
    main_reader_mut(&mut layout).center = Some(DockTree::tabs([panel("compare")]));
    assert_eq!(
        layout.float_main_view(window_id("f"), placement("DP-1")),
        Err(LayoutError::UnknownPanel("viewer".into()))
    );
}

#[test]
fn docking_moves_a_panel_between_docks_and_shows_it() {
    let mut layout = classic();
    layout
        .dock_panel(&panel("bookshelf"), &window_id("main"), Region::Right)
        .unwrap();
    assert_eq!(layout.validate(), Ok(()));
    let reader = main_reader(&layout);
    assert_eq!(
        reader.docks[&DockSide::Left].tree,
        DockTree::tabs([panel("page-list")])
    );
    let right = &reader.docks[&DockSide::Right];
    assert_eq!(right.tree, DockTree::tabs([panel("bookshelf")]));
    assert!(right.open);
    assert_eq!(
        layout.locate(&panel("bookshelf")),
        Some((&window_id("main"), Place::Region(Region::Right)))
    );
}

#[test]
fn docking_a_floating_panel_closes_its_window() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    layout
        .dock_panel(&panel("info"), &window_id("main"), Region::Left)
        .unwrap();
    assert!(layout.window(&window_id("f1")).is_none());
    let left = &main_reader(&layout).docks[&DockSide::Left].tree;
    assert!(left.is_shown(&panel("info")));
    assert_eq!(layout.validate(), Ok(()));
}

#[test]
fn docking_where_a_panel_already_is_shows_it_and_opens_its_dock() {
    let mut layout = classic();
    main_reader_mut(&mut layout)
        .docks
        .get_mut(&DockSide::Left)
        .unwrap()
        .open = false;
    layout
        .dock_panel(&panel("page-list"), &window_id("main"), Region::Left)
        .unwrap();
    let left = &main_reader(&layout).docks[&DockSide::Left];
    assert!(left.open && left.tree.is_shown(&panel("page-list")));
    layout
        .dock_panel(&panel("viewer"), &window_id("main"), Region::Center)
        .unwrap();
    assert_eq!(
        main_reader(&layout).center,
        Some(DockTree::tabs([panel("viewer")]))
    );
}

#[test]
fn docking_refuses_unknown_targets_and_emptying_a_content_area() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    let before = layout.clone();
    assert_eq!(
        layout.dock_panel(&panel("bookshelf"), &window_id("zz"), Region::Left),
        Err(LayoutError::UnknownWindow("zz".into()))
    );
    assert_eq!(
        layout.dock_panel(&panel("bookshelf"), &window_id("f1"), Region::Left),
        Err(LayoutError::NotReader("f1".into()))
    );
    assert_eq!(
        layout.dock_panel(&panel("nope"), &window_id("main"), Region::Left),
        Err(LayoutError::UnknownPanel("nope".into()))
    );
    assert_eq!(
        layout.dock_panel(&panel("viewer"), &window_id("main"), Region::Left),
        Err(LayoutError::LastCenterPanel("viewer".into()))
    );
    assert_eq!(layout, before);
}

#[test]
fn showing_a_hidden_tab_selects_it_and_opens_its_dock() {
    let mut layout = classic();
    main_reader_mut(&mut layout)
        .docks
        .get_mut(&DockSide::Left)
        .unwrap()
        .open = false;
    assert!(!layout.is_shown(&panel("bookshelf")));
    let shown = layout
        .show_panel(&panel("page-list"), Region::Right)
        .unwrap();
    assert_eq!(shown, (window_id("main"), Place::Region(Region::Left)));
    assert!(layout.is_shown(&panel("page-list")));
    assert!(!layout.is_shown(&panel("bookshelf")));
}

#[test]
fn showing_an_absent_panel_puts_it_in_its_home_of_the_first_reader() {
    let mut layout = classic();
    let shown = layout
        .show_panel(&panel("navigator"), Region::Right)
        .unwrap();
    assert_eq!(shown, (window_id("main"), Place::Region(Region::Right)));
    let right = &main_reader(&layout).docks[&DockSide::Right];
    assert_eq!(right.tree, DockTree::tabs([panel("navigator")]));
    assert!(right.open);
    let mut empty = Layout { windows: vec![] };
    assert_eq!(
        empty.show_panel(&panel("navigator"), Region::Right),
        Err(LayoutError::NoReaderWindow)
    );
}

#[test]
fn showing_a_floating_or_centre_panel_changes_nothing() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    let before = layout.clone();
    assert_eq!(
        layout.show_panel(&panel("info"), Region::Bottom),
        Ok((window_id("f1"), Place::Floating))
    );
    assert_eq!(
        layout.show_panel(&panel("viewer"), Region::Center),
        Ok((window_id("main"), Place::Region(Region::Center)))
    );
    assert_eq!(layout, before);
}

#[test]
fn hiding_closes_the_dock_that_shows_a_panel() {
    let mut layout = classic();
    assert_eq!(layout.hide_panel(&panel("bookshelf")), Ok(true));
    assert!(!main_reader(&layout).docks[&DockSide::Left].open);
    assert_eq!(layout.hide_panel(&panel("bookshelf")), Ok(false));
    assert_eq!(layout.hide_panel(&panel("page-list")), Ok(false));
    assert_eq!(layout.hide_panel(&panel("viewer")), Ok(false));
    assert_eq!(layout.hide_panel(&panel("nope")), Ok(false));
}

#[test]
fn hiding_a_floating_panel_returns_it_home_unshown() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("page-list"), window_id("f1"), placement("DP-1"))
        .unwrap();
    assert_eq!(layout.hide_panel(&panel("page-list")), Ok(true));
    assert!(layout.window(&window_id("f1")).is_none());
    let left = &main_reader(&layout).docks[&DockSide::Left];
    assert!(left.tree.contains(&panel("page-list")));
    assert!(left.tree.is_shown(&panel("bookshelf")));
    assert!(!layout.is_shown(&panel("page-list")));

    layout
        .detach_panel(&panel("info"), window_id("f2"), placement("DP-1"))
        .unwrap();
    layout.hide_panel(&panel("info")).unwrap();
    let bottom = &main_reader(&layout).docks[&DockSide::Bottom];
    assert!(
        !bottom.open,
        "a recreated dock for a hidden panel stays closed"
    );
    assert_eq!(layout.validate(), Ok(()));
}

#[test]
fn toggling_alternates_between_shown_and_hidden() {
    let mut layout = classic();
    assert_eq!(
        layout.toggle_panel(&panel("bookshelf"), Region::Left),
        Ok(false)
    );
    assert_eq!(
        layout.toggle_panel(&panel("bookshelf"), Region::Left),
        Ok(true)
    );
    assert_eq!(
        layout.toggle_panel(&panel("page-list"), Region::Left),
        Ok(true)
    );
    assert!(layout.is_shown(&panel("page-list")));
    assert_eq!(
        layout.toggle_panel(&panel("viewer"), Region::Center),
        Ok(true)
    );
    assert_eq!(
        layout.toggle_panel(&panel("navigator"), Region::Right),
        Ok(true)
    );
    assert!(layout.is_shown(&panel("navigator")));
}

#[test]
fn tabs_activate_and_reorder_through_the_layout() {
    let mut layout = classic();
    layout.activate_panel(&panel("page-list")).unwrap();
    assert!(layout.is_shown(&panel("page-list")));
    layout.move_tab(&panel("page-list"), 0).unwrap();
    assert_eq!(
        main_reader(&layout).docks[&DockSide::Left].tree,
        DockTree::Tabs {
            panels: vec![panel("page-list"), panel("bookshelf")],
            active: 0
        }
    );
    assert_eq!(
        layout.activate_panel(&panel("nope")),
        Err(LayoutError::UnknownPanel("nope".into()))
    );
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    assert_eq!(
        layout.move_tab(&panel("info"), 0),
        Err(LayoutError::UnknownPanel("info".into()))
    );
}

#[test]
fn edge_modes_are_stored_only_when_they_differ_from_pinned() {
    let mut layout = classic();
    let main = window_id("main");
    layout
        .set_edge_mode(&main, Edge::Left, RevealMode::AutoHide)
        .unwrap();
    assert_eq!(
        main_reader(&layout).edge(Edge::Left).mode,
        RevealMode::AutoHide
    );
    assert_eq!(main_reader(&layout).edge(Edge::Top), EdgeSetting::default());
    layout
        .set_edge_mode(&main, Edge::Left, RevealMode::Pinned)
        .unwrap();
    assert!(main_reader(&layout).edges.is_empty());
    let delayed = EdgeSetting {
        mode: RevealMode::Overlay,
        reveal: RevealConfig {
            hide_delay_secs: 2.0,
            ..RevealConfig::default()
        },
    };
    main_reader_mut(&mut layout)
        .edges
        .insert(Edge::Top, delayed);
    layout
        .set_edge_mode(&main, Edge::Top, RevealMode::Pinned)
        .unwrap();
    assert_eq!(
        main_reader(&layout).edge(Edge::Top).reveal.hide_delay_secs,
        2.0
    );
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    assert_eq!(
        layout.set_edge_mode(&window_id("f1"), Edge::Top, RevealMode::Overlay),
        Err(LayoutError::NotReader("f1".into()))
    );
    assert_eq!(
        layout.set_edge_mode(&window_id("zz"), Edge::Top, RevealMode::Overlay),
        Err(LayoutError::UnknownWindow("zz".into()))
    );
}

#[test]
fn bars_move_through_the_layout_and_errors_name_the_window() {
    let mut layout = classic();
    let side = BarId::new("side").unwrap();
    let menu = BarId::new("menu").unwrap();
    main_reader_mut(&mut layout).bars = Bars::new()
        .with(
            Edge::Left,
            Bar::new(side.clone(), [BarItem::Panel(panel("bookshelf"))]),
        )
        .with(Edge::Top, Bar::new(menu.clone(), [BarItem::Workspaces]));
    let main = window_id("main");
    layout.move_bar(&main, &side, Edge::Right, 0).unwrap();
    assert_eq!(main_reader(&layout).bars.edge_of(&side), Some(Edge::Right));
    layout
        .move_bar_item(&main, &BarItem::Workspaces, &side, 0)
        .unwrap();
    assert_eq!(
        main_reader(&layout).bars.bar(&side).unwrap().items[0],
        BarItem::Workspaces
    );
    let error = layout
        .move_bar(&main, &BarId::new("nope").unwrap(), Edge::Top, 0)
        .unwrap_err();
    assert_eq!(
        error,
        LayoutError::BadBars {
            window: "main".into(),
            source: BarError::UnknownBar("nope".into())
        }
    );
    assert!(error.to_string().contains("main"));
    assert!(matches!(
        layout.move_bar_item(&main, &BarItem::Panel(panel("nope")), &menu, 0),
        Err(LayoutError::BadBars { .. })
    ));
    assert!(matches!(
        layout.move_bar(&window_id("zz"), &side, Edge::Top, 0),
        Err(LayoutError::UnknownWindow(_))
    ));
    assert!(matches!(
        layout.move_bar_item(&window_id("zz"), &BarItem::Workspaces, &side, 0),
        Err(LayoutError::UnknownWindow(_))
    ));
}

#[test]
fn the_focus_order_visits_content_open_docks_auto_hide_docks_then_floats() {
    let mut layout = classic();
    let target = |window: &str, place, name: &str| FocusTarget {
        window: window_id(window),
        place,
        panel: panel(name),
    };
    assert_eq!(
        layout.focus_order(),
        [
            target("main", Place::Region(Region::Center), "viewer"),
            target("main", Place::Region(Region::Left), "bookshelf"),
            target("main", Place::Region(Region::Bottom), "info"),
        ]
    );
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-1"))
        .unwrap();
    main_reader_mut(&mut layout)
        .docks
        .get_mut(&DockSide::Left)
        .unwrap()
        .open = false;
    assert_eq!(
        layout.focus_order(),
        [
            target("main", Place::Region(Region::Center), "viewer"),
            target("f1", Place::Floating, "info"),
        ]
    );
    layout
        .set_edge_mode(&window_id("main"), Edge::Left, RevealMode::AutoHide)
        .unwrap();
    assert_eq!(
        layout.focus_order()[1],
        target("main", Place::Region(Region::Left), "bookshelf")
    );
    // Every tab group of a split is a stop, in document order.
    main_reader_mut(&mut layout)
        .docks
        .get_mut(&DockSide::Left)
        .unwrap()
        .tree = DockTree::split(
        Axis::Vertical,
        [
            DockTree::tabs([panel("bookshelf")]),
            DockTree::tabs([panel("page-list")]),
        ],
    );
    assert_eq!(
        layout.focus_order()[1..3],
        [
            target("main", Place::Region(Region::Left), "bookshelf"),
            target("main", Place::Region(Region::Left), "page-list"),
        ]
    );
}

#[test]
fn validation_rejects_each_broken_invariant() {
    let mut layout = classic();
    layout.windows.push(layout.windows[0].clone());
    assert_eq!(
        layout.validate(),
        Err(LayoutError::DuplicateWindow("main".into()))
    );

    let mut layout = classic();
    let mut copy = layout.windows[0].clone();
    copy.id = window_id("second");
    layout.windows.push(copy);
    assert_eq!(
        layout.validate(),
        Err(LayoutError::DuplicatePanel("viewer".into()))
    );

    let layout = Layout { windows: vec![] };
    assert_eq!(layout.validate(), Err(LayoutError::NoReaderWindow));

    let mut layout = classic();
    layout.windows[0].placement.bounds.size.width = 0.0;
    assert_eq!(
        layout.validate(),
        Err(LayoutError::BadBounds("main".into()))
    );

    let mut layout = classic();
    main_reader_mut(&mut layout)
        .docks
        .get_mut(&DockSide::Left)
        .unwrap()
        .size = f32::NAN;
    assert_eq!(
        layout.validate(),
        Err(LayoutError::BadDockSize("main".into()))
    );

    let mut layout = classic();
    main_reader_mut(&mut layout).center = Some(DockTree::tabs([]));
    let error = layout.validate().unwrap_err();
    assert!(matches!(
        error,
        LayoutError::BadTree {
            region: Region::Center,
            ..
        }
    ));
    assert!(error.to_string().contains("empty"));

    let mut layout = classic();
    let reveal = RevealConfig {
        hide_delay_secs: -1.0,
        ..RevealConfig::default()
    };
    main_reader_mut(&mut layout).edges.insert(
        Edge::Left,
        EdgeSetting {
            mode: RevealMode::AutoHide,
            reveal,
        },
    );
    let error = layout.validate().unwrap_err();
    assert!(matches!(
        error,
        LayoutError::BadReveal {
            edge: Edge::Left,
            ..
        }
    ));

    let mut layout = classic();
    let menu = BarId::new("menu").unwrap();
    main_reader_mut(&mut layout).bars = Bars::new()
        .with(Edge::Top, Bar::new(menu.clone(), []))
        .with(Edge::Bottom, Bar::new(menu, []));
    assert_eq!(
        layout.validate(),
        Err(LayoutError::BadBars {
            window: "main".into(),
            source: BarError::DuplicateBar("menu".into())
        })
    );
}

#[test]
fn a_broken_dock_tree_is_reported_with_its_window_and_region() {
    let mut layout = classic();
    main_reader_mut(&mut layout)
        .docks
        .get_mut(&DockSide::Bottom)
        .unwrap()
        .tree = DockTree::tabs([]);
    match layout.validate().unwrap_err() {
        LayoutError::BadTree {
            window,
            region,
            source,
        } => {
            assert_eq!((window.as_str(), region), ("main", Region::Bottom));
            assert_eq!(source, InvalidTree::EmptyTabs);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn placements_fall_back_per_window_when_a_monitor_disappears() {
    let mut layout = classic();
    layout
        .detach_panel(&panel("info"), window_id("f1"), placement("DP-2"))
        .unwrap();
    let monitors = [Monitor {
        id: MonitorId::new("DP-1").unwrap(),
        bounds: Rect::new(Point::new(0.0, 0.0), Size::new(1920.0, 1080.0)),
        scale: 1.0,
        primary: true,
    }];
    let placed = layout
        .restore_placements(&monitors, PlacementPolicy::Absolute)
        .unwrap();
    assert_eq!(placed[0].1.fallback, None);
    assert_eq!(placed[1].0, window_id("f1"));
    assert_eq!(
        placed[1].1.fallback,
        Some(Fallback::MonitorMissing(MonitorId::new("DP-2").unwrap()))
    );
    assert_eq!(
        layout.restore_placements(&[], PlacementPolicy::Absolute),
        Err(RestoreError::NoMonitors)
    );
}

#[test]
fn window_ids_follow_the_identifier_rules() {
    assert!(WindowId::new("float-1").is_ok());
    assert!(WindowId::new("Float 1").is_err());
    assert_eq!(String::from(window_id("a")), "a");
}

#[test]
fn dock_sides_map_onto_regions_and_edges() {
    assert_eq!(Region::from(DockSide::Left), Region::Left);
    assert_eq!(Region::from(DockSide::Right), Region::Right);
    assert_eq!(Region::from(DockSide::Bottom), Region::Bottom);
    for side in DockSide::ALL {
        assert_eq!(Region::from(side).side(), Some(side));
    }
    assert_eq!(Region::Center.side(), None);
    assert_eq!(DockSide::Left.edge(), Edge::Left);
    assert_eq!(DockSide::Right.edge(), Edge::Right);
    assert_eq!(DockSide::Bottom.edge(), Edge::Bottom);
}

#[test]
fn a_reader_reports_regions_and_trees_and_a_missing_tree_is_none() {
    let reader = main_reader(&classic()).clone();
    assert_eq!(reader.region_of(&panel("info")), Some(Region::Bottom));
    assert_eq!(reader.region_of(&panel("nope")), None);
    assert!(reader.tree(Region::Right).is_none());
    assert_eq!(reader.panels().len(), 4);
    let mut bare = Reader::new(DockTree::tabs([panel("viewer")]));
    bare.center = None;
    assert!(bare.tree(Region::Center).is_none());
    assert!(bare.panels().is_empty());
    let mut taken = bare.clone();
    assert_eq!(taken.take(&panel("viewer"), Region::Center, false), Ok(()));
    assert_eq!(taken, bare);
}
