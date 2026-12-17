use std::{borrow::Cow, num::NonZeroUsize, sync::Arc};

use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, PlatformInput, Render, Role, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Window, WindowHandle, accesskit::Live, div, point, px,
};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::{
    effect::EffectType,
    page_order::{PageGeneration, PageHandle, PageListing, PageOrder},
    spread::PagePortion,
};
use lt_input::Direction;

use super::{
    Announcer, Region, Shown, describe,
    tree::{AccessKitApp, Tree},
};
use crate::reader::{
    HistoryHost, LoadedPage, PageLoader, ReaderOptions, ReaderView, RecentBook,
    effects::Control,
    install_history_host,
    tests::{ScheduledTestBook, indices, page},
};

struct Panel;

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("panel-button")
            .role(Role::Button)
            .aria_label("Panel button")
            .size_full()
    }
}

struct Field(String);

impl Render for Field {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("field")
            .role(Role::TextInput)
            .aria_label(self.0.clone())
            .size_full()
    }
}

struct Dock {
    panel: Entity<Panel>,
    field: Entity<Field>,
    cached: bool,
}

impl Render for Dock {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let panel: AnyElement = if self.cached {
            self.panel
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element()
        } else {
            self.panel.clone().into_any_element()
        };
        div()
            .size_full()
            .flex()
            .child(div().w_1_2().h_full().child(panel))
            .child(div().w_1_2().h_full().child(self.field.clone()))
    }
}

/// Upstream reproduction: GPUI 0.3.12 rebuilds the AccessKit tree in
/// prepaint each frame, and `reuse_prepaint` replays a cached view's
/// hitboxes and dispatch nodes but not its accessibility nodes. A redraw that
/// does not invalidate the cached view drops its nodes from the tree, which
/// is how Kit's dock (`TabPanel` caches each panel) lost the viewer in
/// Spike A. The uncached control keeps them. When this fails, GPUI has fixed
/// the defect: drop the reader's rule against caching accessible views.
#[test]
fn gpui_drops_a_cached_views_nodes_on_a_partial_redraw() {
    for cached in [false, true] {
        let mut app = AccessKitApp::new();
        let window = app.open(|_, cx| Dock {
            panel: cx.new(|_| Panel),
            field: cx.new(|_| Field("a".into())),
            cached,
        });
        let before = app.tree(window).names(Role::Button);
        assert_eq!(before, ["Panel button"], "cached: {cached}");
        // Typing in the field redraws only the field's view.
        app.update_window(window, |dock, _, cx| {
            dock.field.update(cx, |field, cx| {
                field.0 = "ab".into();
                cx.notify();
            });
        });
        let after = app.tree(window);
        assert_eq!(after.names(Role::TextInput), ["ab"], "cached: {cached}");
        let expected: &[&str] = if cached { &[] } else { &["Panel button"] };
        assert_eq!(after.names(Role::Button), expected, "cached: {cached}");
    }
}

#[test]
fn the_announcer_speaks_once_for_each_settled_change_of_pages() {
    let count = NonZeroUsize::new(10).unwrap();
    let page = |index| Shown {
        index,
        portion: PagePortion::Whole,
        name: Some("p.png"),
        page: None,
    };
    let mut announcer = Announcer::default();
    announcer.settle();
    assert_eq!(announcer.spoken(), None, "nothing shown yet");
    announcer.show(count, &[page(0)], "first", false);
    assert_eq!(announcer.spoken(), None, "a book's first frame");
    announcer.show(count, &[page(1)], "second", false);
    assert_eq!(announcer.spoken(), Some("second"));
    // The same pages again, described anew once a failed page loads, are
    // not a change; the first sight of other pages is, refined or not.
    announcer.show(count, &[page(1)], "second, sharper", false);
    assert_eq!(announcer.spoken(), Some("second"));
    // A spread in either order is one frame.
    announcer.show(count, &[page(3), page(2)], "spread", false);
    announcer.show(count, &[page(2), page(3)], "spread again", false);
    assert_eq!(announcer.spoken(), Some("spread"));
    // A scrub waits to settle, and says only where it stops.
    announcer.show(count, &[page(5)], "passed", true);
    announcer.show(count, &[page(6)], "stopped", true);
    assert_eq!(announcer.spoken(), Some("spread"));
    announcer.settle();
    assert_eq!(announcer.spoken(), Some("stopped"));
    // A scrub back to where it started says nothing.
    announcer.show(count, &[page(4)], "passed", true);
    announcer.show(count, &[page(6)], "stopped", true);
    announcer.spoken = None;
    announcer.settle();
    assert_eq!(announcer.spoken(), None);
    // In a listed book a page is its occurrence: a sort that moves the
    // pages on screen is not a change, and one that puts another page in
    // the same place is.
    let generation = PageGeneration::fresh();
    let listed = |index, slot| Shown {
        page: Some(generation.handle(slot)),
        ..page(index)
    };
    announcer.show(count, &[listed(0, 0), listed(1, 9)], "a and z", false);
    announcer.show(
        count,
        &[listed(4, 0), listed(5, 9)],
        "a and z, sorted",
        false,
    );
    assert_eq!(announcer.spoken(), Some("a and z"));
    announcer.show(count, &[listed(4, 0), listed(5, 1)], "a and b", false);
    assert_eq!(announcer.spoken(), Some("a and b"));
}

#[test]
fn the_viewport_names_single_pages_spreads_halves_and_failed_pages() {
    let count = NonZeroUsize::new(10).unwrap();
    let shown = |index, portion, name| Shown {
        index,
        portion,
        name,
        page: None,
    };
    assert_eq!(describe(count, &[]), None);
    assert_eq!(
        describe(count, &[shown(2, PagePortion::Whole, Some("c.png"))]).unwrap(),
        "Page 3 of 10, c.png"
    );
    // A right-to-left spread lists its pages in book order.
    assert_eq!(
        describe(
            count,
            &[
                shown(3, PagePortion::Whole, Some("d.png")),
                shown(2, PagePortion::Whole, None),
            ]
        )
        .unwrap(),
        "Pages 3 and 4 of 10, not loaded and d.png"
    );
    assert_eq!(
        describe(count, &[shown(4, PagePortion::Right, Some("wide\n.png"))]).unwrap(),
        "Page 5 of 10, wide�.png, right half"
    );
    assert_eq!(
        describe(count, &[shown(4, PagePortion::Left, Some("wide.png"))]).unwrap(),
        "Page 5 of 10, wide.png, left half"
    );
}

/// A book with a page list, named `001.png` on.
#[derive(Clone)]
struct Listed {
    generation: PageGeneration,
    order: PageOrder,
    damaged: Option<usize>,
}

impl Listed {
    fn new(count: u32) -> Self {
        let generation = PageGeneration::fresh();
        Self {
            generation,
            order: PageOrder::new(generation, (0..count).collect()),
            damaged: None,
        }
    }

    fn name(slot: usize) -> String {
        format!("{:03}.png", slot + 1)
    }
}

impl PageListing for Listed {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        Some(Self::name(self.generation.slot(handle)?).into())
    }
}

impl PageLoader for Listed {
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
        if self.damaged == Some(index) {
            return Err("damaged page".into());
        }
        let mut loaded = page(index);
        loaded.name = Self::name(index);
        Ok(loaded)
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.clone()))
    }
}

/// A library with one earlier book.
struct Shelf;

impl HistoryHost for Shelf {
    fn recent(&self, _: &App) -> Result<Vec<RecentBook>, String> {
        Ok(vec![RecentBook {
            key: 1,
            name: "Earlier.cbz".into(),
            path: None,
            page: Some("004.png".into()),
            unreachable: None,
        }])
    }

    fn reopen(&self, _: &RecentBook, _: AnyWindowHandle, _: &mut App) -> Result<(), String> {
        Err("the tests reopen nothing".into())
    }
}

fn on(id: CommandId) -> Invocation {
    id.spec()
        .invocation(Some(Argument::Toggle(ToggleMode::On)))
        .expect("panels take a toggle")
}

/// A five-page listed reader with every region on screen and the keyboard
/// on the page.
fn every_region(app: &mut AccessKitApp) -> WindowHandle<ReaderView> {
    app.update(|cx| install_history_host(Shelf, cx));
    let window = app.open(|window, cx| {
        ReaderView::with_loader(
            "Regions".into(),
            ReaderOptions::default(),
            || Ok((5.try_into().unwrap(), Listed::new(5))),
            window,
            cx,
        )
    });
    app.update_window(window, |view, window, cx| {
        for id in [
            CommandId::ToggleFilmstrip,
            CommandId::TogglePageList,
            CommandId::ToggleHistory,
        ] {
            assert!(view.dispatch_registered(on(id), window, cx), "{id:?}");
        }
        view.focus.focus(window, cx);
    });
    window
}

/// The roles of the reader's controls, each of which needs a name.
const CONTROLS: [Role; 8] = [
    Role::Button,
    Role::Group,
    Role::Image,
    Role::ListBox,
    Role::ListBoxOption,
    Role::Slider,
    Role::TextInput,
    Role::Toolbar,
];

fn assert_named(tree: &Tree, when: &str) {
    for node in &tree.0 {
        if CONTROLS.contains(&node.role) {
            assert!(
                node.name.as_deref().is_some_and(|name| !name.is_empty()),
                "{when}: unnamed {:?} in {:#?}",
                node.role,
                tree.0
            );
        }
    }
}

/// The controls, without what says where the reader is: the window's title,
/// the page's name, the announcement and the slider's preview of the page
/// under its thumb, which shows while the slider has the keyboard.
fn controls(tree: &Tree) -> Vec<(Role, Option<String>)> {
    tree.0
        .iter()
        .filter(|node| {
            !matches!(node.role, Role::Window | Role::Image | Role::Tooltip)
                && node.live == Live::Off
        })
        .map(|node| (node.role, node.name.clone()))
        .collect()
}

#[test]
fn reader_controls_keep_accessible_names_after_partial_redraw() {
    let mut app = AccessKitApp::new();
    let window = every_region(&mut app);
    let before = app.tree(window);
    assert_named(&before, "opened");
    assert_eq!(before.names(Role::Image), ["Page 1 of 5, 001.png"]);
    assert_eq!(
        before.focused().name.as_deref(),
        Some("Page 1 of 5, 001.png")
    );
    assert_eq!(before.names(Role::Toolbar), ["Toolbar"]);
    for name in [
        "System theme",
        "Light theme",
        "Dark theme",
        "Page list",
        "Settings",
    ] {
        assert!(
            before.names(Role::Button).iter().any(|n| n == name),
            "{name}"
        );
    }
    assert_eq!(before.names(Role::Slider), ["Page"]);
    assert_eq!(
        before.names(Role::ListBox),
        ["Filmstrip", "Page list", "Recent books"]
    );
    assert!(
        before
            .names(Role::ListBoxOption)
            .contains(&"003.png, page 3 of 5".to_owned())
    );
    assert!(
        before
            .names(Role::ListBoxOption)
            .contains(&"Earlier.cbz, saved at 004.png".to_owned())
    );
    let live = before
        .0
        .iter()
        .find(|node| node.live == Live::Polite)
        .expect("the live region is in the tree from the start");
    assert_eq!((live.role, live.name.as_deref()), (Role::Status, None));

    // A page's tiles refining redraws the frame from its model alone.
    let model = app.update(|cx| {
        let view = window.read(cx).unwrap();
        view.visible_page(0).unwrap().model.clone()
    });
    let updates = app.updates(window);
    app.update(|cx| model.update(cx, |_, cx| cx.notify()));
    app.frame();
    assert!(app.updates(window) > updates, "the refinement drew a frame");
    let refined = app.tree(window);
    assert_eq!(refined.outline(), before.outline(), "after a refinement");

    // Typing in the palette redraws its field.
    app.update_window(window, |view, window, cx| {
        let palette = CommandId::CommandPalette.spec().invocation(None).unwrap();
        assert!(view.dispatch_registered(palette, window, cx));
    });
    let opened = app.tree(window);
    app.keys(window, "x");
    let typed = app.tree(window);
    assert_named(&typed, "typing in the palette");
    for control in controls(&before) {
        assert!(
            controls(&typed).contains(&control),
            "{control:?} left the tree while the palette field redrew"
        );
    }
    assert_eq!(typed.names(Role::Image), opened.names(Role::Image));
    app.keys(window, "escape");
    assert_eq!(
        app.tree(window).outline(),
        before.outline(),
        "palette closed"
    );

    // A page turn renames the page and leaves every control as it was.
    app.keys(window, "pagedown");
    let turned = app.tree(window);
    assert_eq!(turned.names(Role::Image), ["Page 2 of 5, 002.png"]);
    assert_eq!(controls(&turned), controls(&before), "after a turn");

    // Focus moves between regions; the tree only follows it. A list reports
    // the row under its cursor as the focus.
    for (key, focused) in [
        ("f6", "Page"),
        ("f6", "002.png, page 2 of 5"),
        ("f6", "002.png, page 2 of 5"),
        ("f6", "Earlier.cbz, saved at 004.png"),
        ("f6", "System theme"),
        ("f6", "Page 2 of 5, 002.png"),
    ] {
        app.keys(window, key);
        let tree = app.tree(window);
        assert_eq!(tree.focused().name.as_deref(), Some(focused), "{key}");
        assert_eq!(controls(&tree), controls(&turned), "focus on {focused}");
        assert_named(&tree, focused);
    }
}

fn pressed(x: f32, y: f32) -> PlatformInput {
    PlatformInput::MouseDown(MouseDownEvent {
        button: MouseButton::Left,
        position: point(px(x), px(y)),
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    })
}

fn dragged(x: f32, y: f32) -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position: point(px(x), px(y)),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    })
}

fn released(x: f32, y: f32) -> PlatformInput {
    PlatformInput::MouseUp(MouseUpEvent {
        button: MouseButton::Left,
        position: point(px(x), px(y)),
        modifiers: Modifiers::default(),
        click_count: 1,
    })
}

#[test]
fn reader_announces_each_completed_page_change_once() {
    let mut app = AccessKitApp::new();
    let window = app.open(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Announcements".into(),
            ReaderOptions::default(),
            lt_sched::still::Limits::default(),
            || Ok((5.try_into().unwrap(), ScheduledTestBook::default())),
            window,
            cx,
        )
    });
    // Opening is not a change: the focused page says where the book opened.
    assert!(app.announcements(window).is_empty());
    assert_eq!(
        app.tree(window).focused().name.as_deref(),
        Some("Page 1 of 5, page 0")
    );

    // A turn shows a preview, then refines it to detail: one announcement.
    app.keys(window, "pagedown");
    let refined = app.update(|cx| {
        let view = window.read(cx).unwrap();
        (indices(view), view.detailed)
    });
    assert_eq!(refined, (vec![1], true), "the turn ended on detail");
    assert_eq!(app.announcements(window), ["Page 2 of 5, page 1"]);

    // A frame for a command a later one replaced says nothing.
    app.update_window(window, |view, window, cx| {
        let mut stale = view.fallback.clone().expect("the turn kept its preview");
        stale.intent = Some(view.intent - 1);
        stale.anchor = 3;
        stale.pages[0].0.index = 3;
        stale.pages[0].1 = Ok(page(3));
        view.apply(Ok(stale), window, cx);
    });
    assert_eq!(app.announcements(window), ["Page 2 of 5, page 1"]);

    // A sharper copy of the page on screen says nothing either.
    app.update_window(window, |view, window, cx| {
        let mut sharper = view.fallback.clone().expect("the turn kept its preview");
        sharper.intent = Some(view.intent);
        sharper.refinement = true;
        view.apply(Ok(sharper), window, cx);
    });
    assert_eq!(app.announcements(window), ["Page 2 of 5, page 1"]);

    // Back to the first page, then a turn the book's start refuses.
    app.keys(window, "pageup pageup");
    assert_eq!(
        app.announcements(window),
        ["Page 2 of 5, page 1", "Page 1 of 5, page 0"]
    );
    assert_eq!(
        app.update(|cx| window
            .read(cx)
            .unwrap()
            .notice
            .as_ref()
            .map(|n| n.text.clone()))
            .as_deref(),
        Some("First page")
    );

    // A slider drag passes pages without a word and announces where it ends.
    // The book reads right to left, NeeView's default, so its end is at the
    // slider's left.
    let track = app
        .update(|cx| window.read(cx).unwrap().page_slider.track.get())
        .expect("the slider is laid out");
    let y = f32::from(track.center().y);
    let at = |fraction: f32| f32::from(track.left()) + f32::from(track.size.width) * fraction;
    app.input(window, pressed(at(0.5), y));
    app.input(window, dragged(at(0.25), y));
    app.input(window, dragged(at(0.0), y));
    assert_eq!(app.announcements(window).len(), 2, "nothing while dragging");
    assert_eq!(app.update(|cx| indices(window.read(cx).unwrap())), [4]);
    app.input(window, released(at(0.0), y));
    assert_eq!(
        app.announcements(window),
        [
            "Page 2 of 5, page 1",
            "Page 1 of 5, page 0",
            "Page 5 of 5, page 4"
        ]
    );
    // A drag that comes back to where it began changed nothing.
    app.input(window, pressed(at(0.5), y));
    app.input(window, dragged(at(0.0), y));
    app.input(window, released(at(0.0), y));
    assert_eq!(app.announcements(window).len(), 3);
    // A drag let go before its page arrives waits for it: the page it was
    // passing says nothing, and the page that arrives speaks once.
    app.input(window, pressed(at(0.5), y));
    let at_release = app.update(|cx| {
        cx.update_window(window.into(), |_, window, cx| {
            window.dispatch_event(dragged(at(1.0), y), cx);
            window.dispatch_event(released(at(1.0), y), cx);
        })
        .unwrap();
        let view = window.read(cx).unwrap();
        (
            indices(view),
            view.settled(),
            view.announcer.spoken().map(str::to_owned),
        )
    });
    assert_eq!(
        at_release,
        (vec![2], false, Some("Page 5 of 5, page 4".to_owned())),
        "released on the way to the first page"
    );
    app.frame();
    assert_eq!(app.update(|cx| indices(window.read(cx).unwrap())), [0]);
    assert_eq!(
        app.announcements(window)[3..],
        ["Page 1 of 5, page 0"],
        "the page that arrived after the drag"
    );

    // The live region stayed one polite node throughout.
    let tree = app.tree(window);
    let live: Vec<_> = tree
        .0
        .iter()
        .filter(|node| node.live != Live::Off)
        .collect();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].live, Live::Polite);
    assert_eq!(live[0].name.as_deref(), Some("Page 1 of 5, page 0"));
}

#[test]
fn strip_announces_an_uncached_page_when_it_finishes_loading() {
    let mut app = AccessKitApp::new();
    let window = app.open(|window, cx| {
        ReaderView::with_loader(
            "Long strip".into(),
            ReaderOptions::default(),
            || {
                let mut book = Listed::new(200);
                book.damaged = Some(24);
                Ok((200.try_into().unwrap(), book))
            },
            window,
            cx,
        )
    });
    app.update_window(window, |view, window, cx| {
        let strip = CommandId::ToggleStripMode.spec().invocation(None).unwrap();
        assert!(view.dispatch_registered(strip, window, cx));
    });
    assert!(app.announcements(window).is_empty());

    let pending = app.update_window(window, |view, window, cx| {
        view.strip_jump_to(199, window, cx);
        assert!(
            view.strip_file_info(cx).is_empty(),
            "the new page is pending"
        );
        (
            view.viewport_name.clone(),
            view.announcer.spoken().map(str::to_owned),
        )
    });
    assert_eq!(pending, (Some("Page 1 of 200, 001.png".into()), None));
    assert_eq!(
        app.tree(window).names(Role::Image),
        ["Page 200 of 200, 200.png"]
    );
    assert_eq!(app.announcements(window), ["Page 200 of 200, 200.png"]);

    let track = app
        .update(|cx| window.read(cx).unwrap().page_slider.track.get())
        .expect("the slider is laid out");
    let x = f32::from(track.right()) - 1.0;
    let y = f32::from(track.center().y);
    app.input(window, pressed(x, y));
    assert_eq!(
        app.tree(window).names(Role::Image),
        ["Page 1 of 200, 001.png"]
    );
    assert_eq!(app.announcements(window), ["Page 200 of 200, 200.png"]);

    let announced_at_release = app.update_window(window, |view, window, cx| {
        view.strip_jump_to(24, window, cx);
        assert!(view.strip_file_info(cx).is_empty());
        // The scheduled loader can answer for the strip window as soon
        // as a neighboring page resolves, before the destination loads.
        view.completed_intent = view.intent;
        assert!(view.settled());
        view.end_drag(window, cx);
        view.announcer.spoken().map(str::to_owned)
    });
    assert_eq!(
        announced_at_release.as_deref(),
        Some("Page 200 of 200, 200.png")
    );
    assert_eq!(
        app.tree(window).names(Role::Image),
        ["Page 25 of 200, not loaded"]
    );
    assert_eq!(
        app.announcements(window),
        ["Page 200 of 200, 200.png", "Page 25 of 200, not loaded"]
    );
}

#[test]
fn a_turn_to_a_page_that_fails_is_named_and_announced() {
    let mut app = AccessKitApp::new();
    let window = app.open(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Damaged".into(),
            ReaderOptions::default(),
            lt_sched::still::Limits::default(),
            || Ok((4.try_into().unwrap(), ScheduledTestBook::damaged(2))),
            window,
            cx,
        )
    });
    // The page that fails keeps the last pixels up, and the reader says
    // where it is.
    app.keys(window, "pagedown pagedown");
    assert_eq!(
        app.tree(window).names(Role::Image),
        ["Page 3 of 4, not loaded"]
    );
    app.keys(window, "pageup");
    assert_eq!(
        app.announcements(window),
        [
            "Page 2 of 4, page 1",
            "Page 3 of 4, not loaded",
            "Page 2 of 4, page 1"
        ]
    );
}

#[test]
fn f6_visits_the_regions_on_screen_and_escape_returns_to_the_page() {
    let mut app = AccessKitApp::new();
    let window = every_region(&mut app);
    let region = |app: &mut AccessKitApp| {
        app.update_window(window, |view, window, _| view.focused_region(window))
    };
    let forward = [
        Region::Slider,
        Region::Filmstrip,
        Region::PageList,
        Region::History,
        Region::Toolbar,
        Region::Page,
    ];
    for expected in forward {
        app.keys(window, "f6");
        assert_eq!(region(&mut app), Some(expected));
    }
    for expected in forward.iter().rev().skip(1).chain([&Region::Page]) {
        app.keys(window, "shift-f6");
        assert_eq!(region(&mut app), Some(*expected));
    }

    // Hidden regions drop out of the ring.
    app.update_window(window, |view, window, cx| {
        let hide = |id: CommandId| {
            id.spec()
                .invocation(Some(Argument::Toggle(ToggleMode::Off)))
                .unwrap()
        };
        assert!(view.dispatch_registered(hide(CommandId::TogglePageList), window, cx));
        assert!(view.dispatch_registered(hide(CommandId::TogglePageSlider), window, cx));
        assert!(view.dispatch_registered(hide(CommandId::ToggleFilmstrip), window, cx));
        view.focus.focus(window, cx);
    });
    for expected in [Region::History, Region::Toolbar, Region::Page] {
        app.keys(window, "f6");
        assert_eq!(region(&mut app), Some(expected));
    }
    // Outside every region, as in a menu the toolbar opened, the keyboard
    // counts as on the toolbar: F6 goes to the page, Shift+F6 to the last
    // region.
    for (direction, expected) in [
        (Direction::Forward, Region::Page),
        (Direction::Backward, Region::History),
    ] {
        app.update_window(window, |_, window, cx| window.blur(cx));
        assert_eq!(region(&mut app), None);
        app.update_window(window, |view, window, cx| {
            view.cycle_region(direction, window, cx);
        });
        assert_eq!(region(&mut app), Some(expected), "{direction:?}");
    }
    app.keys(window, "f6");
    assert_eq!(region(&mut app), Some(Region::Toolbar));
    app.keys(window, "f6");
    assert_eq!(region(&mut app), Some(Region::Page));

    // Escape gives the keyboard back to the page from the toolbar and the
    // panels, and the reading cursor stays put.
    app.keys(window, "pagedown");
    let at = app.update(|cx| indices(window.read(cx).unwrap()));
    for steps in ["shift-f6", "f6"] {
        app.keys(window, steps);
        assert_ne!(region(&mut app), Some(Region::Page), "{steps}");
        app.keys(window, "escape");
        assert_eq!(region(&mut app), Some(Region::Page), "escape after {steps}");
        assert_eq!(app.update(|cx| indices(window.read(cx).unwrap())), at);
    }
    // The page shows its ring when the keyboard arrives, and puts it away
    // when the keyboard reads.
    let ring = |app: &mut AccessKitApp| app.update(|cx| window.read(cx).unwrap().page_ring);
    assert!(ring(&mut app));
    app.keys(window, "pagedown");
    assert!(!ring(&mut app));
    app.keys(window, "shift-f6 f6");
    assert!(ring(&mut app));

    // Escape closed the recent books on the way; `window.focus.reader`
    // brings the keyboard back from the toolbar without a turn.
    app.keys(window, "f6");
    assert_eq!(region(&mut app), Some(Region::Toolbar));
    let at = app.update(|cx| indices(window.read(cx).unwrap()));
    app.update_window(window, |view, window, cx| {
        let focus = CommandId::FocusReader
            .spec()
            .invocation(Some(Argument::Focus {
                close_panels: false,
                toggle: false,
            }))
            .unwrap();
        assert!(view.dispatch_registered(focus, window, cx));
    });
    assert_eq!(region(&mut app), Some(Region::Page));
    assert_eq!(app.update(|cx| indices(window.read(cx).unwrap())), at);
    assert_eq!(
        app.tree(window).focused().name.as_deref(),
        Some("Page 3 of 5, 003.png")
    );
}

#[test]
fn f6_visits_the_effects_panel_and_the_reader_command_closes_it() {
    let mut app = AccessKitApp::new();
    let window = every_region(&mut app);
    let region = |app: &mut AccessKitApp| {
        app.update_window(window, |view, window, _| view.focused_region(window))
    };
    app.update_window(window, |view, window, cx| {
        assert!(view.dispatch_registered(on(CommandId::ToggleEffectsPanel), window, cx));
    });
    assert_eq!(
        region(&mut app),
        Some(Region::Effects),
        "it has the keyboard"
    );

    // The panel is a stop of its own: F6 goes on past it and Shift+F6 comes
    // back, all the way round.
    app.keys(window, "f6");
    assert_eq!(region(&mut app), Some(Region::Toolbar));
    app.keys(window, "shift-f6");
    assert_eq!(region(&mut app), Some(Region::Effects));
    let expected = [
        Region::Toolbar,
        Region::Page,
        Region::Slider,
        Region::Filmstrip,
        Region::PageList,
        Region::History,
        Region::Effects,
    ];
    let mut visited = Vec::new();
    for _ in 0..expected.len() {
        app.keys(window, "f6");
        visited.push(region(&mut app).expect("the keyboard stays on a region"));
    }
    assert_eq!(visited, expected);

    // Only the controls the panel draws are on screen: with no effect on the
    // layer it has no fields, and with a Blur, one.
    app.update_window(window, |view, window, cx| {
        let enabled = view.effects.focus(Control::Enabled).clone();
        let field = |view: &ReaderView, index| view.effects.focus(Control::Field(index)).clone();
        assert!(view.on_screen(&enabled));
        assert!(
            !view.on_screen(&field(view, 0)),
            "an empty layer has no fields"
        );
        view.set_effect_kind(Some(EffectType::Blur), window, cx);
        assert!(view.on_screen(&field(view, 0)));
        assert!(!view.on_screen(&field(view, 1)), "Blur has one field");
        view.show_effects_panel(false, window, cx);
        assert!(!view.on_screen(&enabled), "a closed panel draws nothing");
        assert!(!view.on_screen(&field(view, 0)));
        // Other focus handles are not the panel's to hide.
        assert!(view.on_screen(&view.focus));
    });

    // The keyboard goes back from the page to the control it came from, but
    // not to one the panel no longer draws.
    let toggle = || {
        CommandId::FocusReader
            .spec()
            .invocation(Some(Argument::Focus {
                close_panels: false,
                toggle: true,
            }))
            .unwrap()
    };
    app.update_window(window, |view, window, cx| {
        view.show_effects_panel(true, window, cx);
        view.effects.focus(Control::Field(0)).focus(window, cx);
        assert!(view.dispatch_registered(toggle(), window, cx));
    });
    assert_eq!(region(&mut app), Some(Region::Page));
    app.update_window(window, |view, window, cx| {
        view.show_effects_panel(false, window, cx);
        assert!(view.dispatch_registered(toggle(), window, cx));
    });
    assert_eq!(
        region(&mut app),
        Some(Region::Page),
        "the closed panel's control does not take the keyboard back"
    );

    // `window.focus.reader` with the panels closed takes the Effects panel
    // too, and the page keeps the keyboard.
    app.update_window(window, |view, window, cx| {
        view.show_effects_panel(true, window, cx);
        let close = CommandId::FocusReader
            .spec()
            .invocation(Some(Argument::Focus {
                close_panels: true,
                toggle: false,
            }))
            .unwrap();
        assert!(view.dispatch_registered(close, window, cx));
        assert!(!view.effects.open);
        assert!(!view.page_list.open && !view.history.open);
    });
    assert_eq!(region(&mut app), Some(Region::Page));
}
