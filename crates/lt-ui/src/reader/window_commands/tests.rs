use std::{borrow::Cow, cell::Cell, cell::RefCell, rc::Rc, sync::Arc};

use gpui_kit::{AnyWindowHandle, App, TestApp, TestAppWindow, WindowId, px, size};
use lt_command::{
    Argument, CommandId, DisabledReason, Invocation, ReaderState, ToggleMode, WindowState,
};
use lt_core::{
    book_setting::PageSortMode,
    page_order::{PageGeneration, PageHandle, PageListing, PageOrder},
};

use super::*;
use crate::reader::{
    CommandHost, LoadedPage, PageLoader, ReaderOptions, Unavailable, install_command_host,
    tests::{indices, page},
};

const PAGES: usize = 5;

#[derive(Clone)]
struct Listing(PageOrder);

impl PageListing for Listing {
    fn order(&self) -> &PageOrder {
        &self.0
    }

    fn label(&self, _: PageHandle) -> Option<Cow<'_, str>> {
        Some("page.png".into())
    }
}

struct Listed(Listing);

impl PageLoader for Listed {
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
        Ok(page(index))
    }

    fn sort(&mut self, _: PageSortMode, index: usize) -> Option<usize> {
        Some(index)
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.0.clone()))
    }
}

/// A window that maximizes the way a desktop's does, which GPUI's test window
/// cannot.
struct Desktop(Rc<Cell<bool>>);

impl Chrome for Desktop {
    fn maximized(&self, _: &Window) -> bool {
        self.0.get()
    }

    fn toggle_maximized(&mut self, _: &mut Window) {
        self.0.set(!self.0.get());
    }
}

/// The application side of the palette, recording what it is asked to run.
struct Application(Rc<RefCell<Vec<Invocation>>>);

impl CommandHost for Application {
    fn runs(&self, id: CommandId) -> bool {
        id == CommandId::CloseApplication
    }

    fn describe(&self, _: WindowId, _: &mut ReaderState, _: &App) {}

    fn run(&self, invocation: Invocation, _: AnyWindowHandle, _: &mut App) {
        self.0.borrow_mut().push(invocation);
    }
}

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

/// A five-page book with a page list, opened in a window that maximizes.
fn open(app: &mut TestApp) -> (TestAppWindow<ReaderView>, Rc<Cell<bool>>) {
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(|window, cx| {
        let listing = Listing(PageOrder::new(
            PageGeneration::fresh(),
            (0u32..).take(PAGES).collect(),
        ));
        ReaderView::with_loader(
            "Window".into(),
            ReaderOptions::default(),
            move || Ok((PAGES.try_into().unwrap(), Listed(listing))),
            window,
            cx,
        )
    });
    let maximized = Rc::new(Cell::new(false));
    let chrome = Rc::clone(&maximized);
    window.update(move |view, _, _| view.chrome = Box::new(Desktop(chrome)));
    settle(app, &mut window);
    (window, maximized)
}

fn invocation(id: CommandId, argument: Option<Argument>) -> Invocation {
    id.spec().invocation(argument).unwrap()
}

fn toggle(mode: ToggleMode) -> Invocation {
    invocation(CommandId::Fullscreen, Some(Argument::Toggle(mode)))
}

fn run(window: &mut TestAppWindow<ReaderView>, command: Invocation) -> bool {
    window.update(|view, window, cx| view.dispatch_registered(command, window, cx))
}

fn state(window: &mut TestAppWindow<ReaderView>) -> ReaderState {
    window.update(|view, window, cx| view.command_state(window, cx))
}

fn window_state(window: &mut TestAppWindow<ReaderView>) -> WindowState {
    state(window).window.expect("a reader window has a state")
}

/// What the reader has on screen: the frame's pages and its book position.
fn reading(window: &TestAppWindow<ReaderView>) -> (Vec<usize>, Option<usize>) {
    window.read(|view, _| (indices(view), view.frame.map(|(frame, _)| frame.first())))
}

/// Where the keyboard is.
fn keyboard(window: &mut TestAppWindow<ReaderView>) -> &'static str {
    window.update(|view, window, _| {
        if view.focus.is_focused(window) {
            "page"
        } else if view.page_slider.focus.is_focused(window) {
            "slider"
        } else if view.page_list.focus.is_focused(window) {
            "list"
        } else if view.palette_open() {
            "palette"
        } else {
            "elsewhere"
        }
    })
}

fn fullscreen(window: &mut TestAppWindow<ReaderView>) -> bool {
    window.update(|_, window, _| window.is_fullscreen())
}

/// The window takes the size the platform gives a fullscreen or a normal one.
fn resize(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    let full = fullscreen(window);
    window.simulate_resize(if full {
        size(px(1920.0), px(1080.0))
    } else {
        size(px(900.0), px(600.0))
    });
    settle(app, window);
}

fn checked(window: &mut TestAppWindow<ReaderView>, id: CommandId) -> Option<bool> {
    let state = state(window);
    id.spec().checked(&state)
}

fn enabled(
    window: &mut TestAppWindow<ReaderView>,
    command: Invocation,
) -> Result<(), DisabledReason> {
    let state = state(window);
    command.enabled(&state)
}

#[test]
fn reader_window_commands_preserve_page_and_focus_across_fullscreen() {
    let mut app = TestApp::new();
    let (mut window, maximized) = open(&mut app);
    window.simulate_keystrokes("pagedown pagedown");
    settle(&mut app, &mut window);
    let page = reading(&window);
    assert_eq!(page.0, [2]);
    assert_eq!(keyboard(&mut window), "page");

    // Enter, with every state the registry reports following the window.
    let enter = toggle(ToggleMode::On);
    let leave = toggle(ToggleMode::Off);
    let flip = invocation(CommandId::Fullscreen, None);
    assert_eq!(enabled(&mut window, enter), Ok(()));
    assert_eq!(
        enabled(&mut window, leave),
        Err(DisabledReason::AlreadyInFullscreenState)
    );
    assert_eq!(checked(&mut window, CommandId::Fullscreen), Some(false));
    assert!(run(&mut window, enter));
    resize(&mut app, &mut window);
    assert!(fullscreen(&mut window));
    assert!(window_state(&mut window).fullscreen);
    assert_eq!(checked(&mut window, CommandId::Fullscreen), Some(true));
    assert_eq!(
        enabled(&mut window, enter),
        Err(DisabledReason::AlreadyInFullscreenState)
    );
    assert_eq!(enabled(&mut window, leave), Ok(()));
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );
    // Asking again changes nothing.
    assert!(run(&mut window, enter));
    assert!(fullscreen(&mut window));

    // Toggle leaves, and toggle enters again.
    assert!(run(&mut window, flip));
    resize(&mut app, &mut window);
    assert!(!fullscreen(&mut window));
    assert_eq!(checked(&mut window, CommandId::Fullscreen), Some(false));
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );
    assert!(run(&mut window, flip));
    resize(&mut app, &mut window);
    assert!(fullscreen(&mut window));
    assert!(run(&mut window, leave));
    resize(&mut app, &mut window);
    assert!(!fullscreen(&mut window));
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );

    // F11 is the keyboard's toggle, and Escape leaves.
    window.simulate_keystroke("f11");
    resize(&mut app, &mut window);
    assert!(fullscreen(&mut window));
    window.simulate_keystroke("escape");
    resize(&mut app, &mut window);
    assert!(!fullscreen(&mut window));
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );
    // Escape outside fullscreen leaves everything as it is.
    window.simulate_keystroke("escape");
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );
    assert!(!fullscreen(&mut window));
    // A held Escape does not leave and then enter again.
    assert!(run(&mut window, enter));
    window.update(|view, window, cx| {
        assert!(view.escape_fullscreen(true, window, cx));
        assert!(window.is_fullscreen());
    });
    window.simulate_keystroke("escape");
    assert!(!fullscreen(&mut window));

    // Escape belongs to a panel that has the keyboard: the slider hands it
    // back to the page first, and the next one leaves fullscreen.
    assert!(run(&mut window, enter));
    window.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    assert_eq!(keyboard(&mut window), "slider");
    resize(&mut app, &mut window);
    assert_eq!(
        keyboard(&mut window),
        "slider",
        "fullscreen keeps the keyboard"
    );
    window.simulate_keystroke("escape");
    assert!(fullscreen(&mut window));
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );
    window.simulate_keystroke("escape");
    assert!(!fullscreen(&mut window));
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );

    // The page list too, and the palette, which closes before anything else.
    assert!(run(&mut window, enter));
    assert!(run(
        &mut window,
        invocation(CommandId::TogglePageList, None)
    ));
    assert_eq!(keyboard(&mut window), "list");
    window.simulate_keystroke("escape");
    assert!(fullscreen(&mut window));
    assert_eq!(keyboard(&mut window), "page");
    window.simulate_keystroke("ctrl-shift-p");
    assert_eq!(keyboard(&mut window), "palette");
    window.simulate_keystroke("escape");
    assert!(!window.read(|view, _| view.palette_open()));
    assert!(fullscreen(&mut window), "Escape closed the palette only");
    assert_eq!(
        (reading(&window), keyboard(&mut window)),
        (page.clone(), "page")
    );
    window.simulate_keystroke("escape");
    assert!(!fullscreen(&mut window));
    assert_eq!(reading(&window), page);

    // Maximize: the checked state follows the window, and leaving
    // fullscreen by it ends up maximized, as NeeView's does.
    let maximize = invocation(CommandId::MaximizeWindow, None);
    assert_eq!(enabled(&mut window, maximize), Ok(()));
    assert_eq!(checked(&mut window, CommandId::MaximizeWindow), Some(false));
    assert!(run(&mut window, maximize));
    assert!(maximized.get());
    assert!(window_state(&mut window).maximized);
    assert_eq!(checked(&mut window, CommandId::MaximizeWindow), Some(true));
    assert!(run(&mut window, enter));
    assert!(
        !window_state(&mut window).maximized,
        "a fullscreen window is not maximized"
    );
    assert!(run(&mut window, maximize));
    assert!(!fullscreen(&mut window));
    assert!(maximized.get());
    assert_eq!(checked(&mut window, CommandId::MaximizeWindow), Some(true));
    // From fullscreen over an unmaximized window it maximizes too.
    assert!(run(&mut window, maximize));
    assert!(!maximized.get());
    assert!(run(&mut window, enter));
    assert!(run(&mut window, maximize));
    assert!(!fullscreen(&mut window));
    assert!(maximized.get());
    assert_eq!(reading(&window), page);
    assert_eq!(keyboard(&mut window), "page");
}

#[test]
fn focus_main_view_returns_the_keyboard_to_the_page_without_moving_it() {
    let mut app = TestApp::new();
    let (mut window, _) = open(&mut app);
    window.simulate_keystrokes("pagedown");
    settle(&mut app, &mut window);
    let page = reading(&window);
    let focus = invocation(CommandId::FocusReader, None);
    let keep = |close_panels, toggle| {
        invocation(
            CommandId::FocusReader,
            Some(Argument::Focus {
                close_panels,
                toggle,
            }),
        )
    };
    assert_eq!(enabled(&mut window, focus), Ok(()));
    assert_eq!(checked(&mut window, CommandId::FocusReader), None);

    // From the slider and the list, and back, as the toggle asks.
    window.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    assert!(run(&mut window, focus));
    assert_eq!(keyboard(&mut window), "page");
    assert!(run(&mut window, focus));
    assert_eq!(keyboard(&mut window), "slider", "the toggle gives it back");
    assert!(run(&mut window, focus));
    assert!(run(&mut window, focus));
    assert_eq!(keyboard(&mut window), "slider");
    window.update(|view, window, cx| view.focus.focus(window, cx));
    assert!(run(&mut window, focus));
    assert_eq!(keyboard(&mut window), "page", "nothing was remembered");
    assert!(run(
        &mut window,
        invocation(CommandId::TogglePageList, None)
    ));
    assert_eq!(keyboard(&mut window), "list");
    assert!(run(&mut window, focus));
    assert_eq!(keyboard(&mut window), "page");
    assert!(
        window.read(|view, _| view.page_list.open),
        "the panel stays open unless asked"
    );

    // Without the toggle it only takes the keyboard, and can close the panel.
    window.update(|view, window, cx| view.page_list.focus(window, cx));
    assert!(run(&mut window, keep(false, false)));
    assert_eq!(keyboard(&mut window), "page");
    assert!(run(&mut window, keep(false, false)));
    assert_eq!(keyboard(&mut window), "page");
    assert!(window.read(|view, _| view.page_list.open));
    window.update(|view, window, cx| view.page_list.focus(window, cx));
    assert!(run(&mut window, keep(true, false)));
    assert_eq!(keyboard(&mut window), "page");
    assert!(!window.read(|view, _| view.page_list.open));
    assert_eq!(reading(&window), page);

    // A remembered place that is gone is not given back.
    window.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    assert!(run(&mut window, focus));
    window.update(|view, _, _| view.focus_return = None);
    assert!(run(&mut window, focus));
    assert_eq!(keyboard(&mut window), "page");

    // The palette runs it for the window it was opened from, and the page
    // has the keyboard when the palette closes.
    window.update(|view, window, cx| view.page_slider.focus.focus(window, cx));
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("FocusMainView");
    window.draw();
    let row = window.read(|view, _| view.palette_rows().0[0].clone());
    assert_eq!((row.id, row.availability), (CommandId::FocusReader, Ok(())));
    window.simulate_keystroke("enter");
    assert!(!window.read(|view, _| view.palette_open()));
    assert_eq!(keyboard(&mut window), "page");
    assert_eq!(reading(&window), page);
}

#[test]
fn the_palette_runs_the_window_commands_and_hands_close_to_the_application() {
    let mut app = TestApp::new();
    let ran = Rc::new(RefCell::new(Vec::new()));
    app.update(|cx| install_command_host(Application(Rc::clone(&ran)), cx));
    let (mut window, maximized) = open(&mut app);
    // Every one is listed as available, fullscreen with its reason after it.
    for (query, id) in [
        ("ToggleFullScreen", CommandId::Fullscreen),
        ("SetFullScreen", CommandId::Fullscreen),
        ("ToggleWindowMaximize", CommandId::MaximizeWindow),
        ("FocusMainView", CommandId::FocusReader),
        ("CloseApplication", CommandId::CloseApplication),
    ] {
        window.simulate_keystroke("ctrl-shift-p");
        window.simulate_input(query);
        window.draw();
        let row = window.read(|view, _| view.palette_rows().0[0].clone());
        assert_eq!(row.id, id, "{query}");
        assert_eq!(row.availability, Ok(()), "{query}");
        assert_ne!(
            row.availability,
            Err(Unavailable::NotYet),
            "{query} has no owner"
        );
        window.simulate_keystroke("escape");
    }

    // Fullscreen from the palette shows as checked.
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("ToggleFullScreen");
    window.draw();
    window.simulate_keystroke("enter");
    app.run_until_parked();
    assert!(fullscreen(&mut window));
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("ToggleFullScreen");
    window.draw();
    let row = window.read(|view, _| view.palette_rows().0[0].clone());
    assert_eq!(row.checked, Some(true));
    window.simulate_keystroke("escape");
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("ToggleWindowMaximize");
    window.draw();
    window.simulate_keystroke("enter");
    assert!(maximized.get());
    assert!(!fullscreen(&mut window));

    // Closing is the application's: the palette hands it over when the
    // window is free, and so does a trigger a user binds to it.
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("CloseApplication");
    window.draw();
    window.simulate_keystroke("enter");
    app.run_until_parked();
    let close = invocation(CommandId::CloseApplication, None);
    assert_eq!(*ran.borrow(), [close]);
    assert!(run(&mut window, close));
    app.run_until_parked();
    assert_eq!(*ran.borrow(), [close, close]);
    // Another application command is not run from the keymap.
    let reload = invocation(CommandId::ReloadBook, None);
    assert!(!run(&mut window, reload));
    app.run_until_parked();
    assert_eq!(ran.borrow().len(), 2);
}

#[test]
fn close_without_a_host_does_nothing_and_a_turn_in_flight_is_unsettled() {
    let mut app = TestApp::new();
    let (mut window, _) = open(&mut app);
    let close = invocation(CommandId::CloseApplication, None);
    assert!(!run(&mut window, close), "no application runs it");
    assert!(window.read(|view, _| view.settled()));
    window.update(|view, window, cx| {
        let next = invocation(CommandId::NextPage, Some(Argument::Reversible(false)));
        assert!(view.dispatch_registered(next, window, cx));
        assert!(!view.settled(), "the turn is still being prepared");
    });
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.settled()));
}
