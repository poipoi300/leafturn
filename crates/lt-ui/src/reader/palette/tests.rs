use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    EntityInputHandler as _, Modifiers, ScrollDelta, ScrollEvent, TestApp, TestAppWindow, point,
};
use lt_command::{Argument, ArgumentKind, Preset, ToggleMode};
use lt_core::{
    book_setting::{PageMode, PageSortMode, ReadOrder},
    page_order::{PageGeneration, PageHandle, PageListing, PageOrder},
    stretch::StretchMode,
};
use lt_input::{Assignment, InputRouter, Overrides, Slot};

use super::{search::PromptError, *};
use crate::reader::{
    LoadedPage, PageLoader, ReaderOptions, page_list,
    tests::{indices, page},
    theme::chrome_contrast::{BUILT_INS, contrast, over, theme},
};

const PAGES: usize = 5;
/// PLAN §8.4: the palette opens in under 30 ms with the whole roster.
/// `.config/nextest.toml` runs this test alone so parallel tests do not skew it.
const OPEN_BUDGET: Duration = Duration::from_millis(30);

/// The application side of the palette, recording what it is asked to run.
struct Recorder(Rc<RefCell<Vec<Invocation>>>);

impl CommandHost for Recorder {
    fn runs(&self, id: CommandId) -> bool {
        matches!(id, CommandId::OpenBook | CommandId::BookmarkToggle)
    }

    fn describe(&self, _: WindowId, state: &mut ReaderState, _: &App) {
        if let Some(book) = state.book.as_mut() {
            book.can_bookmark = true;
            book.bookmarked = true;
        }
    }

    fn run(&self, invocation: Invocation, _: AnyWindowHandle, _: &mut App) {
        self.0.borrow_mut().push(invocation);
    }
}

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

/// A book with a page list that can be sorted.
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

fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
}

/// A five-page book, with a page list and sorting when `listed`.
fn open(app: &mut TestApp, options: ReaderOptions, listed: bool) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(move |window, cx| {
        if listed {
            let generation = PageGeneration::fresh();
            let listing = Listing(PageOrder::new(generation, (0..5).collect()));
            ReaderView::with_loader(
                "Palette".into(),
                options,
                move || Ok((PAGES.try_into().unwrap(), Listed(listing))),
                window,
                cx,
            )
        } else {
            ReaderView::with_options(
                "Palette".into(),
                options,
                || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        }
    });
    settle(app, &mut window);
    window
}

#[test]
fn touch_palette_search_can_be_focused_across_a_44_pixel_target() {
    let mut app = TestApp::new();
    let mut window = open(
        &mut app,
        ReaderOptions {
            look: lt_settings::native::LookSettings {
                density: lt_theme::Density::Touch,
                ..Default::default()
            },
            ..ReaderOptions::default()
        },
        false,
    );
    window.simulate_keystroke("ctrl-shift-p");
    window.update(|view, window, cx| view.focus.focus(window, cx));
    window.draw();
    let (field, scale) = window.update(|_, window, _| {
        let scale = window.scale_factor();
        let panel = px(WIDTH).min(window.viewport_size().width - px(32.0));
        let search_width = (panel - px(26.0)).scale(scale);
        let field = window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                quad.border_widths.top == px(RING).scale(scale)
                    && quad.bounds.size.width == search_width
            })
            .expect("the command search field paints its outline")
            .bounds;
        (field, scale)
    });
    assert!(field.size.width >= px(44.0).scale(scale));
    assert!(field.size.height >= px(44.0).scale(scale));

    let edge = point(
        px(field.center().x.as_f32() / scale),
        px(field.top().as_f32() / scale + 1.0),
    );
    window.simulate_click(edge, MouseButton::Left);
    window.update(|view, window, cx| {
        assert!(
            view.palette
                .field()
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        );
    });
}

fn rows(window: &TestAppWindow<ReaderView>) -> (Vec<PaletteRow>, usize) {
    window.read(|view, _| {
        let (rows, cursor) = view.palette_rows();
        (rows.to_vec(), cursor)
    })
}

/// The first row the palette lists for `query`, typed into an open palette.
fn find(window: &mut TestAppWindow<ReaderView>, query: &str) -> PaletteRow {
    window.simulate_keystroke("ctrl-shift-p");
    assert!(window.read(|view, _| view.palette_open()));
    window.simulate_input(query);
    window.draw();
    rows(window)
        .0
        .first()
        .cloned()
        .expect("the query finds a command")
}

fn retype(window: &mut TestAppWindow<ReaderView>, text: &str) {
    // The field's Select All, which macOS spells with Cmd.
    window.simulate_keystroke(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    window.simulate_input(text);
    window.draw();
}

fn prompt(
    window: &TestAppWindow<ReaderView>,
) -> Option<(CommandId, Option<&'static str>, Option<String>)> {
    window.read(|view, _| {
        view.palette_prompt()
            .map(|(id, choice, error)| (id, choice, error.map(str::to_owned)))
    })
}

fn field(window: &mut TestAppWindow<ReaderView>) -> String {
    window.read(|view, cx| view.palette.field().read(cx).value().to_string())
}

fn top(query: &str) -> (CommandId, Field) {
    let hit = search::search(query, CommandId::all())[0];
    (hit.id, hit.field)
}

fn slot(command: CommandId) -> Slot {
    Slot {
        command,
        variant: 0,
    }
}

#[test]
fn palette_finds_commands_by_alias_and_executes_a_typed_action() {
    use CommandId::*;
    use Field::{Alias, Id, Title};

    // Old NeeView names, dotted IDs and titles, in any case and in pieces.
    // A title that matches as well as a NeeView name needs no alias beside it.
    assert_eq!(top("NextPage"), (NextPage, Title));
    assert_eq!(top("PrevPage"), (PreviousPage, Alias("PrevPage")));
    assert_eq!(
        top("setpagemodetwo"),
        (SetFacingPages, Alias("SetPageModeTwo"))
    );
    assert_eq!(
        top("ViewScaleStretch"),
        (RefitView, Alias("ViewScaleStretch"))
    );
    // NeeView's English display name, "Jump page", is a title.
    assert_eq!(top("JumpPage"), (JumpPage, Title));
    assert_eq!(top("page.mode.facing"), (SetFacingPages, Id));
    assert_eq!(top("Facing pages"), (SetFacingPages, Title));
    assert_eq!(
        top("page mode two"),
        (SetFacingPages, Alias("SetPageModeTwo"))
    );
    assert_eq!(top("pages facing"), (SetFacingPages, Title));
    assert_eq!(
        top("pages - facing"),
        (SetFacingPages, Title),
        "punctuation is ignored"
    );
    assert_eq!(top("reapply"), (RefitView, Title));
    // A retired NeeView name finds its successor.
    assert_eq!(
        top("ToggleVisibleThumbnailList").0,
        ToggleFilmstrip,
        "retired names stay searchable"
    );
    // The ranking is a function of the query alone, ties in roster order.
    let ranked = |query| -> Vec<CommandId> {
        search::search(query, CommandId::all())
            .into_iter()
            .map(|hit| hit.id)
            .collect()
    };
    assert_eq!(ranked("pg"), ranked("pg"));
    let all = ranked("");
    assert_eq!(all.len(), CommandId::all().len());
    assert!(all.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(ranked("zqzq").is_empty());
    // A name that has the letters only out of order is not a match.
    assert!(!ranked("page").contains(&OpenBook));

    // `cmd.None` is NeeView's unbound slot, the empty name: it resolves to no
    // command, so the palette has no row for it to find or run.
    assert_eq!(
        lt_command::resolve_neeview(""),
        Ok(lt_command::LegacyResolution::Unbound)
    );
    assert!(
        CommandId::all()
            .iter()
            .all(|spec| spec.aliases().all(|alias| !alias.is_empty()))
    );

    // The user's keymap: facing pages moves to Ctrl+Shift+2.
    let mut overrides = Overrides::new(Preset::default());
    let bind = |text: &str| Assignment {
        trigger: text.parse().unwrap(),
        argument: None,
    };
    overrides.set(slot(SetFacingPages), vec![bind("Ctrl+Shift+2")]);
    let options = ReaderOptions {
        input: InputRouter::new(lt_command::InputSettings::default(), &overrides).unwrap(),
        ..ReaderOptions::default()
    };
    let mut app = TestApp::new();
    let ran = Rc::new(RefCell::new(Vec::new()));
    let recorder = Recorder(ran.clone());
    app.update(|cx| install_command_host(recorder, cx));
    let mut window = open(&mut app, options, false);
    assert_eq!(window.read(|view, _| indices(view)), [0]);

    // Found by its old name, with its state and live shortcut.
    let facing = find(&mut window, "SetPageModeTwo");
    assert_eq!(facing.id, SetFacingPages);
    assert_eq!(facing.alias, Some("SetPageModeTwo"));
    assert_eq!(facing.availability, Ok(()));
    assert_eq!(facing.checked, Some(false));
    assert_eq!(facing.shortcuts(), "Ctrl+Shift+2");
    assert_eq!(facing.spoken(), "Facing pages, NeeView SetPageModeTwo, off");
    let next = window.read(|view, _| view.palette_rows().0.to_vec());
    assert!(next.iter().all(|row| row.id != CommandPalette));

    // Disabled commands say why and do not run.
    retype(&mut window, "PrevPage");
    let previous = rows(&window).0[0].clone();
    assert_eq!(previous.id, PreviousPage);
    assert_eq!(
        previous.availability,
        Err(Unavailable::Disabled(DisabledReason::PageBoundary))
    );
    assert!(previous.spoken().ends_with("unavailable: No page that way"));
    window.simulate_keystroke("enter");
    assert!(window.read(|view, _| view.palette_open()));
    assert_eq!(
        window.read(|view, _| view.palette_refusal().map(str::to_owned)),
        Some("Previous page — No page that way".into())
    );
    for (query, id, reason) in [
        ("CloseApplication", CloseApplication, Unavailable::NotYet),
        ("ToggleSortMode", TogglePageSort, Unavailable::NotHere),
        (
            "SetSortModeFileNameDescending",
            SortPagesByNameDescending,
            Unavailable::NotHere,
        ),
        (
            "ToggleVisiblePageList",
            TogglePageList,
            Unavailable::NotHere,
        ),
    ] {
        retype(&mut window, query);
        let row = rows(&window).0[0].clone();
        assert_eq!((row.id, row.availability), (id, Err(reason)), "{query}");
    }
    // Checked actions, and the application's commands through its host.
    retype(&mut window, "ToggleBookmark");
    let bookmark = rows(&window).0[0].clone();
    assert_eq!(
        (bookmark.id, bookmark.checked, bookmark.availability),
        (BookmarkToggle, Some(true), Ok(()))
    );
    assert_eq!(
        bookmark.shortcuts(),
        if cfg!(target_os = "macos") {
            "Meta+d, Ctrl+d"
        } else {
            "Ctrl+d"
        },
        "spelled as the Shortcuts page spells it"
    );
    retype(&mut window, "fit to window");
    assert_eq!(rows(&window).0[0].checked, Some(true));
    retype(&mut window, "LoadAs");
    window.simulate_keystroke("enter");
    assert!(!window.read(|view, _| view.palette_open()));
    app.run_until_parked();
    assert_eq!(
        ran.borrow().iter().map(|run| run.id()).collect::<Vec<_>>(),
        [OpenBook]
    );

    // A typed page number: refused until it is a page of the book.
    find(&mut window, "JumpPage");
    window.simulate_keystroke("enter");
    assert_eq!(prompt(&window), Some((JumpPage, None, None)));
    assert_eq!(field(&mut window), "1", "the jump starts at the page shown");
    window.simulate_keystroke("up");
    assert_eq!(
        field(&mut window),
        "2",
        "the arrows step like NeeView's dialog"
    );
    window.simulate_keystroke("end");
    assert_eq!(field(&mut window), "5");
    window.simulate_input("x");
    window.simulate_keystroke("enter");
    let refused = |error: PromptError| Some((JumpPage, None, Some(error.to_string())));
    assert_eq!(
        prompt(&window),
        refused(PromptError::NotANumber("x".into()))
    );
    for (typed, error) in [
        (
            "9",
            PromptError::OutOfRange {
                number: 9,
                count: 5,
            },
        ),
        (
            "0",
            PromptError::OutOfRange {
                number: 0,
                count: 5,
            },
        ),
        ("", PromptError::Empty),
    ] {
        retype(&mut window, typed);
        if typed.is_empty() {
            window.simulate_keystroke("backspace");
        }
        window.simulate_keystroke("enter");
        assert_eq!(prompt(&window), refused(error), "{typed:?}");
        assert!(window.read(|view, _| view.palette_open()));
    }
    assert_eq!(
        PromptError::OutOfRange {
            number: 9,
            count: 5
        }
        .to_string(),
        "Page 9 is not in this book. Enter 1 to 5."
    );
    retype(&mut window, "4");
    window.simulate_keystroke("enter");
    assert!(!window.read(|view, _| view.palette_open()));
    settle(&mut app, &mut window);
    assert_eq!(window.read(|view, _| indices(view)), [3]);

    // The real page-mode command, then its checkmark.
    find(&mut window, "SetPageModeTwo");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    window.read(|view, _| {
        assert_eq!(view.transforms.book.page_mode, PageMode::WidePage);
        assert_eq!(indices(view).len(), 2);
    });
    assert_eq!(find(&mut window, "SetPageModeTwo").checked, Some(true));
    window.simulate_keystroke("escape");

    // The filmstrip runs from the palette, and its auto-hide needs it shown.
    let strip = find(&mut window, "ToggleVisibleFilmStrip");
    assert_eq!(
        (strip.id, strip.availability, strip.checked),
        (CommandId::ToggleFilmstrip, Ok(()), Some(false))
    );
    retype(&mut window, "ToggleHideFilmStrip");
    assert_eq!(
        rows(&window).0[0].availability,
        Err(Unavailable::Disabled(DisabledReason::NoFilmstrip))
    );
    retype(&mut window, "ToggleVisibleFilmStrip");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(window.read(|view, _| view.filmstrip.visible));
    let hide = find(&mut window, "ToggleHideFilmStrip");
    assert_eq!(
        (hide.id, hide.availability),
        (CommandId::ToggleHideFilmstrip, Ok(()))
    );
    retype(&mut window, "ToggleVisibleFilmStrip");
    assert_eq!(rows(&window).0[0].checked, Some(true));
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(!window.read(|view, _| view.filmstrip.visible));

    // An enum value: the NeeView name starts the field at its value, the
    // arrows choose another, and a bad name is refused.
    find(&mut window, "SetBackgroundBlack");
    window.simulate_keystroke("enter");
    assert_eq!(prompt(&window), Some((SetBackground, Some("Black"), None)));
    assert_eq!(field(&mut window), "Black");
    window.simulate_keystroke("up");
    assert_eq!(prompt(&window), Some((SetBackground, Some("Themed"), None)));
    window.update(|view, window, cx| {
        let state = view.command_state(window, cx);
        let themed = SetBackground
            .spec()
            .invocation(Some(Argument::Background(Background::Themed)))
            .unwrap();
        assert_eq!(
            themed.checked(&state),
            Some(true),
            "the current canvas is marked"
        );
    });
    retype(&mut window, "purple");
    window.simulate_keystroke("enter");
    let (_, _, error) = prompt(&window).unwrap();
    assert_eq!(
        error.as_deref(),
        Some(
            "“purple” is not one of: Themed, Black, White, Auto, Checkerboard, \
             Dark checkerboard, Custom."
        )
    );
    retype(&mut window, "wh");
    assert_eq!(
        prompt(&window).unwrap().1,
        Some("White"),
        "typing moves the cursor"
    );
    window.simulate_keystroke("enter");
    assert!(!window.read(|view, _| view.palette_open()));
    assert_eq!(
        window.read(|view, _| view.appearance.background),
        BackgroundMode::White
    );
    // Found by its title, a choice starts at the current value.
    find(&mut window, "canvas background");
    window.simulate_keystroke("enter");
    assert_eq!(field(&mut window), "White");
    assert_eq!(prompt(&window), Some((SetBackground, Some("White"), None)));
    window.simulate_keystroke("escape");
    window.simulate_keystroke("escape");
    // Reading order and panning take named values too.
    find(&mut window, "SetBookReadOrderLeft");
    window.simulate_keystroke("enter");
    assert_eq!(field(&mut window), "Left to right");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(
        window.read(|view, _| view.transforms.book.read_order),
        ReadOrder::LeftToRight
    );
    find(&mut window, "ViewScrollDown");
    window.simulate_keystroke("enter");
    assert_eq!(prompt(&window).unwrap().1, Some("Down"));
    window.simulate_keystroke("escape");
    window.simulate_keystroke("escape");
    assert!(!window.read(|view, _| view.palette_open()));
}

#[test]
fn prompts_parse_every_value_their_commands_name() {
    use CommandId::{JumpPage, PanView, SetBackground, SetReadOrder};

    for id in [SetReadOrder, SetBackground, PanView] {
        let spec = id.spec();
        let ParameterSchema::Required(kind) = spec.parameters else {
            panic!("{id} asks for a value");
        };
        let ask = Ask::new(kind, 0).unwrap();
        // Every NeeView name that carries a value is a choice, by label and name.
        for source in spec.legacy {
            let argument = source.argument.unwrap();
            let label = ask.label(argument).unwrap();
            assert_eq!(ask.parse(label, spec), Ok(argument));
            assert_eq!(ask.parse(&source.name.to_lowercase(), spec), Ok(argument));
        }
        for choice in ask.choices() {
            assert!(spec.invocation(Some(choice.argument)).is_ok());
        }
    }
    let background = Ask::new(ArgumentKind::Background, 0).unwrap();
    assert_eq!(
        background.parse("  ", SetBackground.spec()),
        Err(PromptError::Empty)
    );
    assert_eq!(
        background.parse(".", SetBackground.spec()),
        Err(PromptError::Unknown {
            typed: ".".into(),
            choices: "Themed, Black, White, Auto, Checkerboard, Dark checkerboard, Custom".into()
        }),
        "punctuation names no choice"
    );
    // "SetBackground…" names six values, so it picks none.
    assert_eq!(
        background.parse("SetBackground", SetBackground.spec()),
        Err(PromptError::Ambiguous("SetBackground".into()))
    );
    assert_eq!(
        PromptError::Ambiguous("a".into()).to_string(),
        "“a” fits more than one choice. Type more of it."
    );
    assert_eq!(
        PromptError::Empty.to_string(),
        "Type a value, or press Escape to go back."
    );
    let page = Ask::new(ArgumentKind::PageNumber, 3).unwrap();
    assert_eq!(page.placeholder(), "Page number, 1 to 3");
    assert!(page.choices().is_empty());
    assert_eq!(
        page.parse("2", JumpPage.spec()),
        Ok(Argument::PageNumber(2))
    );
    assert_eq!(page.label(Argument::PageNumber(2)), None);
    assert_eq!(Ask::new(ArgumentKind::PageNumber, 0), None);
    assert_eq!(Ask::new(ArgumentKind::Toggle, 3), None);
}

#[test]
fn palette_restores_focus_without_dispatching_viewer_bindings_while_typing() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default(), true);
    let jump = CommandId::JumpPage
        .spec()
        .invocation(Some(Argument::PageNumber(3)))
        .unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_jump(jump, window, cx)));
    settle(&mut app, &mut window);
    let snapshot = |window: &TestAppWindow<ReaderView>| {
        window.read(|view, _| {
            (
                indices(view),
                view.sizing.selection.mode(),
                view.sort_mode,
                view.page_list.open,
                view.appearance.source(),
                view.appearance.background,
                view.transforms.book.page_mode,
                view.transforms.manual.angle(),
            )
        })
    };
    let before = snapshot(&window);
    assert_eq!(before.0, [2]);
    assert_eq!(before.1, StretchMode::Fit);

    // Opening with the whole roster stays inside the budget, the first time
    // too, when the field is made.
    let roster = CommandId::all().len() - 1;
    let mut opens = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        window.simulate_keystroke("ctrl-shift-p");
        window.draw();
        opens.push(start.elapsed());
        assert_eq!(rows(&window).0.len(), roster);
        window.simulate_keystroke("escape");
    }
    eprintln!("palette open latency over {roster} commands: {opens:?}");
    for (time, open) in opens.iter().enumerate() {
        assert!(*open <= OPEN_BUDGET, "open {time} took {open:?}");
    }

    // Typed text never reaches the viewer: no turn, stretch, sort, page list,
    // theme, canvas, page mode or rotation key runs.
    let canvas = window.update(|view, window, cx| {
        view.focus.focus(window, cx);
        view.focus.clone()
    });
    window.simulate_keystroke("ctrl-shift-p");
    assert!(window.update(|view, window, cx| view.typing(window, cx)));
    window.simulate_input("zfr0 12 ophst");
    for key in [
        "left", "right", "z", "f", "r", "o", "p", "s", "t", "1", "2", "0",
    ] {
        window.simulate_keystroke(key);
    }
    window.simulate_event(ScrollEvent {
        position: point(px(300.0), px(400.0)),
        delta: ScrollDelta::Lines(point(0.0, -9.0)),
        modifiers: Modifiers::default(),
        touch_phase: gpui_kit::TouchPhase::Moved,
        source: gpui_kit::ScrollSource::Pointer,
    });
    settle(&mut app, &mut window);
    assert_eq!(snapshot(&window), before, "nothing reached the viewer");
    assert!(window.read(|view, _| view.palette_open()));
    // Tab stays in the palette.
    window.simulate_keystroke("tab");
    assert!(window.update(|view, window, cx| view.typing(window, cx)));

    // The list, by keyboard.
    retype(&mut window, "");
    window.simulate_keystroke("backspace");
    let (all, cursor) = rows(&window);
    assert_eq!((all.len(), cursor), (roster, 0));
    let last = roster - 1;
    for (key, expected) in [
        ("down", 1),
        ("down", 2),
        ("up", 1),
        ("pagedown", 1 + VISIBLE_ROWS),
        ("pageup", 1),
        ("up", 0),
        ("up", 0),
        ("end", last),
        ("down", last),
        ("pagedown", last),
        ("home", 0),
    ] {
        window.simulate_keystroke(key);
        assert_eq!(rows(&window).1, expected, "{key}");
    }
    assert_eq!(snapshot(&window), before, "list keys are not viewer keys");

    // Readable states: what is on, what cannot run, and why.
    let row = |id: CommandId| all.iter().find(|row| row.id == id).unwrap().clone();
    let fit = row(CommandId::FitToWindow);
    assert_eq!((fit.checked, fit.shortcuts().as_str()), (Some(true), "f"));
    assert_eq!(fit.spoken(), "Fit to window, on");
    assert_eq!(row(CommandId::ActualSize).checked, Some(false));
    assert_eq!(row(CommandId::SortPagesByEntry).checked, Some(true));
    assert_eq!(row(CommandId::TogglePageList).checked, Some(false));
    assert_eq!(row(CommandId::NextPage).availability, Ok(()));
    let jump = row(CommandId::JumpPage);
    assert_eq!((jump.title(), jump.asks), ("Jump to page…".into(), true));
    assert_eq!(
        row(CommandId::OpenBook).availability,
        Err(Unavailable::NotYet),
        "without a host the application's commands wait"
    );
    let detail = window.read(|view, _| selection_detail(view.palette.session.as_ref().unwrap()));
    assert_eq!(detail, "book.open · NeeView LoadAs · Not available yet");

    // Escape closes and gives the keyboard back to the page.
    window.simulate_keystroke("escape");
    assert!(!window.read(|view, _| view.palette_open()));
    assert!(window.update(|_, window, _| canvas.is_focused(window)));

    // From the toolbar's sort button, and closed by its own shortcut.
    let sort = window.update(|view, window, cx| {
        view.sort_focus.focus(window, cx);
        view.sort_focus.clone()
    });
    window.simulate_keystroke("ctrl-shift-p");
    assert!(window.read(|view, _| view.palette_open()));
    window.simulate_keystroke("ctrl-shift-p");
    assert!(!window.read(|view, _| view.palette_open()));
    assert!(window.update(|_, window, _| sort.is_focused(window)));

    // From the page slider.
    let slider = window.update(|view, window, cx| {
        view.page_slider.focus.focus(window, cx);
        view.page_slider.focus.clone()
    });
    window.simulate_keystroke("ctrl-shift-p");
    assert!(window.read(|view, _| view.palette_open()));
    window.simulate_keystroke("escape");
    assert!(window.update(|_, window, _| slider.is_focused(window)));

    // From the page list, through a prompt and back.
    window.update(|view, window, cx| {
        assert!(view.dispatch_page_list(page_list::toggle(ToggleMode::On), window, cx));
    });
    let list = window.read(|view, _| view.page_list.focus.clone());
    assert!(window.update(|_, window, _| list.is_focused(window)));
    find(&mut window, "jump");
    window.simulate_keystroke("enter");
    assert!(prompt(&window).is_some());
    window.simulate_keystroke("escape");
    assert_eq!(prompt(&window), None, "Escape leaves the prompt first");
    assert_eq!(field(&mut window), "jump", "and brings the query back");
    window.simulate_keystroke("escape");
    assert!(!window.read(|view, _| view.palette_open()));
    assert!(window.update(|_, window, _| list.is_focused(window)));

    // A press outside the panel closes it too.
    window.simulate_keystroke("ctrl-shift-p");
    window.draw();
    window.simulate_click(point(px(4.0), px(400.0)), gpui_kit::MouseButton::Left);
    assert!(!window.read(|view, _| view.palette_open()));
    assert!(window.update(|_, window, _| list.is_focused(window)));
}

#[test]
fn palette_colours_come_from_theme_tokens_and_pass_wcag() {
    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let colors = RowColors::new(&theme);
        assert_eq!(
            colors.current,
            paint(theme.color(ColorToken::ListCurrentBackground))
        );
        let ink = theme.color(ColorToken::OsdForeground);
        let surface = over(theme.osd_background(BackgroundMode::Themed), 1.0, [0.0; 3]);
        let selected = over(theme.color(ColorToken::ListCurrentBackground), 1.0, surface);
        for (fill, base) in [("surface", surface), ("selected row", selected)] {
            for (pair, fraction, minimum) in [
                ("title", 1.0, 4.5),
                ("shortcut, reason and detail", alpha::MUTED_TEXT, 4.5),
                ("field outline", alpha::HOVER_BORDER, 3.0),
            ] {
                let ratio = contrast(over(ink, fraction, base), base);
                assert!(
                    ratio >= minimum,
                    "{name} {pair} on {fill} is {ratio:.2}:1, needs {minimum}:1"
                );
            }
            let focus = over(theme.color(ColorToken::ListFocusBorder), 1.0, base);
            assert!(
                contrast(focus, base) >= 3.0 || contrast(focus, surface) >= 3.0,
                "{name} focus on {fill}"
            );
        }
    }
}

#[test]
fn book_commands_change_the_layout_once_and_the_reader_owns_what_it_lists() {
    use CommandId::{
        SetFacingPages, SetReadOrder, SetSinglePage, ToggleDividePages, TogglePageMode,
        ToggleReadOrder, ToggleWidePages,
    };

    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default(), false);
    let mut run = |id: CommandId, argument: Option<Argument>| {
        let invocation = id.spec().invocation(argument).unwrap();
        let ran =
            window.update(|view, window, cx| view.dispatch_registered(invocation, window, cx));
        settle(&mut app, &mut window);
        let book = window.read(|view, _| view.transforms.book.clone());
        (
            ran,
            book.page_mode,
            book.read_order,
            book.wide_page,
            book.divide_page,
        )
    };
    use PageMode::{SinglePage, WidePage};
    use ReadOrder::{LeftToRight, RightToLeft};
    assert_eq!(
        run(TogglePageMode, None),
        (true, WidePage, RightToLeft, true, false)
    );
    // Asking for the mode already shown changes nothing, and still answers.
    assert_eq!(
        run(SetFacingPages, None),
        (true, WidePage, RightToLeft, true, false)
    );
    // In facing mode, wide-page toggling runs and divide-page toggling is refused.
    assert_eq!(
        run(ToggleDividePages, None),
        (false, WidePage, RightToLeft, true, false)
    );
    assert_eq!(
        run(ToggleWidePages, None),
        (true, WidePage, RightToLeft, false, false)
    );
    let on = Some(Argument::Toggle(ToggleMode::On));
    assert_eq!(
        run(ToggleWidePages, on),
        (true, WidePage, RightToLeft, true, false)
    );
    assert_eq!(
        run(SetSinglePage, None),
        (true, SinglePage, RightToLeft, true, false)
    );
    // In single-page mode, wide-page toggling is refused and divide-page toggling runs.
    assert_eq!(
        run(ToggleWidePages, None),
        (false, SinglePage, RightToLeft, true, false)
    );
    assert_eq!(
        run(ToggleReadOrder, None),
        (true, SinglePage, LeftToRight, true, false)
    );
    let right = Some(Argument::ReadOrder(RightToLeft));
    assert_eq!(
        run(SetReadOrder, right),
        (true, SinglePage, RightToLeft, true, false)
    );
    assert_eq!(
        run(ToggleDividePages, None),
        (true, SinglePage, RightToLeft, true, true)
    );
    let off = Some(Argument::Toggle(ToggleMode::Off));
    assert_eq!(
        run(ToggleDividePages, off),
        (true, SinglePage, RightToLeft, true, false)
    );
    // A queued toggle behind a mode change that disables it is ignored on the loader side.
    let facing = SetFacingPages.spec().invocation(None).unwrap();
    let divide = ToggleDividePages.spec().invocation(None).unwrap();
    let single = SetSinglePage.spec().invocation(None).unwrap();
    let wide = ToggleWidePages.spec().invocation(None).unwrap();
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(facing, window, cx));
        assert!(view.dispatch_registered(divide, window, cx));
        assert!(view.dispatch_registered(single, window, cx));
        assert!(view.dispatch_registered(wide, window, cx));
    });
    settle(&mut app, &mut window);
    assert_eq!(
        window.read(|view, _| (
            view.transforms.book.page_mode,
            view.transforms.book.wide_page,
            view.transforms.book.divide_page,
        )),
        (SinglePage, true, false)
    );

    // What the palette says the reader runs is what its dispatcher takes.
    let state = window.update(|view, window, cx| view.command_state(window, cx));
    for spec in CommandId::all() {
        let argument = match spec.parameters {
            ParameterSchema::Required(kind) => Ask::new(kind, PAGES).map(|ask| match ask {
                Ask::Page { .. } => Argument::PageNumber(1),
                Ask::Choice(choices) => choices[0].argument,
            }),
            _ => None,
        };
        let invocation = spec.invocation(argument).unwrap();
        if !reader_runs(spec.id) {
            assert!(
                !window.update(|view, window, cx| view.dispatch_registered(invocation, window, cx)),
                "{} is not the reader's",
                spec.id
            );
        }
    }
    assert!(state.book.is_some());
    assert_eq!(state.window.unwrap().background, Some(Background::Themed));
    // Without a book the layout commands have nothing to change.
    let mut app = TestApp::new();
    let mut empty = app.open_window(|window, cx| {
        ReaderView::new(
            "Empty".into(),
            || {
                Err::<
                    (
                        std::num::NonZeroUsize,
                        fn(usize) -> Result<LoadedPage, String>,
                    ),
                    _,
                >("No book".to_owned())
            },
            window,
            cx,
        )
    });
    settle(&mut app, &mut empty);
    let facing = SetFacingPages.spec().invocation(None).unwrap();
    assert!(!empty.update(|view, window, cx| view.dispatch_book(facing, window, cx)));
    let settings = CommandId::OpenSettings.spec().invocation(None).unwrap();
    assert!(!empty.update(|view, window, cx| view.dispatch_book(settings, window, cx)));
    assert!(!empty.update(|view, window, cx| view.dispatch_palette(settings, window, cx)));
}

#[test]
fn every_reason_reads_as_its_own_sentence() {
    use DisabledReason::*;
    let reasons = [
        NoWindow,
        NoBook,
        Loading,
        NoPages,
        PageBoundary,
        PageOutOfRange,
        FolderGrantDenied,
        NoAdjacentBook,
        NoParent,
        CannotBookmark,
        NoLibrary,
        NoPlaylistMarks,
        AlreadyInFullscreenState,
        NoFilmstrip,
        LoupeInactive,
        NoEffectProfile,
        NoSlider,
        RequiresSinglePage,
        RequiresFacingPages,
    ]
    .map(Unavailable::Disabled)
    .into_iter()
    .chain([Unavailable::NotHere, Unavailable::NotYet]);
    let mut texts: Vec<&str> = reasons.map(Unavailable::text).collect();
    assert!(texts.iter().all(|text| !text.is_empty()));
    let count = texts.len();
    texts.sort_unstable();
    texts.dedup();
    assert_eq!(texts.len(), count);
}

#[test]
fn clicks_run_rows_and_choices_and_a_closed_palette_ignores_them() {
    let mut overrides = Overrides::new(Preset::default());
    // A palette bound to a key that types still takes that key as text.
    overrides.set(
        slot(CommandId::CommandPalette),
        vec![Assignment {
            trigger: "Q".parse().unwrap(),
            argument: None,
        }],
    );
    let options = ReaderOptions {
        input: InputRouter::new(lt_command::InputSettings::default(), &overrides).unwrap(),
        ..ReaderOptions::default()
    };
    let mut app = TestApp::new();
    let mut window = open(&mut app, options, false);
    let open = |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.palette_open());

    // Late clicks after the palette closed do nothing.
    window.update(|view, window, cx| {
        view.click_row(0, window, cx);
        view.click_choice(0, window, cx);
    });
    assert!(!open(&window));

    window.simulate_keystroke("q");
    assert!(open(&window));
    window.simulate_input("q");
    window.simulate_keystroke("q");
    assert!(open(&window), "typing the palette's key does not close it");
    assert_eq!(field(&mut window), "qq");

    // Focus that leaves the field still leaves the viewer out.
    window.update(|_, window, cx| window.blur(cx));
    window.simulate_keystroke("pagedown");
    settle(&mut app, &mut window);
    assert_eq!(window.read(|view, _| indices(view)), [0]);
    assert!(window.update(|view, window, cx| view.typing(window, cx)));
    window.update(|view, window, cx| {
        let field = view.palette.field().clone();
        field.update(cx, |field, cx| field.focus(window, cx));
    });

    // A click on a row asks or runs; a click on a choice runs it.
    retype(&mut window, "SetBackground");
    window.update(|view, window, cx| {
        view.click_choice(0, window, cx);
        let count = view.palette_rows().0.len();
        view.click_row(count, window, cx);
        assert!(view.palette_prompt().is_none());
        view.click_row(0, window, cx);
    });
    assert_eq!(prompt(&window).unwrap().0, CommandId::SetBackground);
    window.update(|view, window, cx| {
        // The list is not under the prompt.
        view.click_row(0, window, cx);
        view.click_choice(1, window, cx);
    });
    assert!(!open(&window));
    assert_eq!(
        window.read(|view, _| view.appearance.background),
        BackgroundMode::Black
    );
}

#[test]
fn an_open_palette_follows_the_keymap_and_the_book() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default(), false);
    let facing = |window: &TestAppWindow<ReaderView>| {
        rows(window)
            .0
            .into_iter()
            .find(|row| row.id == CommandId::SetFacingPages)
            .unwrap()
    };
    window.simulate_keystroke("ctrl-shift-p");
    assert_eq!(facing(&window).shortcuts(), "Ctrl+2");
    // The keymap changes under the open palette.
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        slot(CommandId::SetFacingPages),
        vec![Assignment {
            trigger: "Ctrl+Shift+2".parse().unwrap(),
            argument: None,
        }],
    );
    window.update(|view, window, cx| {
        view.use_shortcuts(&overrides, window, cx);
        view.restate_palette(window, cx);
    });
    assert_eq!(facing(&window).shortcuts(), "Ctrl+Shift+2");
    // So does the book: a frame that arrives restates the rows, keeping the
    // cursor, and a jump asked for meanwhile takes the new page count.
    window.simulate_keystroke("down");
    retype(&mut window, "JumpPage");
    window.simulate_keystroke("enter");
    window.simulate_input("8");
    window.simulate_keystroke("enter");
    let refused = PromptError::OutOfRange {
        number: 8,
        count: 5,
    }
    .to_string();
    assert_eq!(prompt(&window).unwrap().2, Some(refused));
    window.update(|view, window, cx| {
        let (frame, _) = view.frame.unwrap();
        view.frame = Some((frame, 8.try_into().unwrap()));
        view.restate_palette(window, cx);
    });
    window.simulate_keystroke("enter");
    assert!(
        !window.read(|view, _| view.palette_open()),
        "page 8 is now in the book"
    );
    // A palette bound to an editing key leaves that key to the field.
    let mut overrides = Overrides::new(Preset::default());
    overrides.set(
        slot(CommandId::CommandPalette),
        vec![
            Assignment {
                trigger: "Ctrl+Shift+P".parse().unwrap(),
                argument: None,
            },
            Assignment {
                trigger: "Delete".parse().unwrap(),
                argument: None,
            },
        ],
    );
    window.update(|view, window, cx| view.use_shortcuts(&overrides, window, cx));
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_keystroke("delete");
    assert!(window.read(|view, _| view.palette_open()));
}

/// A host that runs every command the reader does not.
struct Hosts(Rc<RefCell<Vec<Invocation>>>);

impl CommandHost for Hosts {
    fn runs(&self, id: CommandId) -> bool {
        !reader_runs(id)
    }

    fn describe(&self, _: WindowId, _: &mut ReaderState, _: &App) {}

    fn run(&self, invocation: Invocation, _: AnyWindowHandle, _: &mut App) {
        self.0.borrow_mut().push(invocation);
    }
}

#[test]
fn a_shortcut_the_reader_does_not_own_reaches_the_application_host() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let mut app = TestApp::new();
    app.update(|cx| install_command_host(Hosts(ran.clone()), cx));
    let mut window = open(&mut app, ReaderOptions::default(), false);
    let keymap = lt_input::Keymap::preset(Preset::default()).unwrap();
    let mut expected = Vec::new();
    for slot in keymap.slots() {
        for assignment in keymap.assignments(slot) {
            let binding = keymap.lookup(&assignment.trigger).unwrap();
            if binding.slot == slot && !reader_runs(slot.command) {
                expected.push(binding.invocation);
                assert!(
                    window.update(|view, window, cx| {
                        view.dispatch_registered(binding.invocation, window, cx)
                    }),
                    "{} has a shortcut nothing runs",
                    slot.command
                );
            }
        }
    }
    settle(&mut app, &mut window);
    // Closing the application and the in-book playlist moves are the hosted
    // commands with no shortcut. macOS gives open and bookmark a second
    // trigger each.
    let mut ids: Vec<_> = expected.iter().map(|invocation| invocation.id()).collect();
    ids.dedup();
    assert_eq!(
        ids,
        [
            CommandId::OpenBook,
            CommandId::ReloadBook,
            CommandId::CloseBook,
            CommandId::PreviousBook,
            CommandId::NextBook,
            CommandId::ParentBook,
            CommandId::BookmarkToggle,
            CommandId::PlaylistPageToggle,
        ]
    );
    assert_eq!(*ran.borrow(), expected);
}

/// What the window system's input method asks of the focused field, as GPUI's
/// platform input handler forwards it.
fn ime(
    window: &mut TestAppWindow<ReaderView>,
    call: impl FnOnce(&mut InputState, &mut Window, &mut Context<InputState>),
) {
    window.update(|view, window, cx| {
        let field = view.palette.field().clone();
        field.update(cx, |field, cx| call(field, window, cx));
    });
    window.draw();
}

fn preedit(window: &mut TestAppWindow<ReaderView>, text: &str) {
    ime(window, |field, window, cx| {
        field.replace_and_mark_text_in_range(None, text, None, window, cx);
    });
}

fn commit(window: &mut TestAppWindow<ReaderView>, text: &str) {
    ime(window, |field, window, cx| {
        field.replace_text_in_range(None, text, window, cx);
    });
}

/// The marked range, in UTF-16 units.
fn marked(window: &mut TestAppWindow<ReaderView>) -> Option<std::ops::Range<usize>> {
    window.update(|view, window, cx| {
        let field = view.palette.field().clone();
        field.update(cx, |field, cx| field.marked_text_range(window, cx))
    })
}

/// The text the palette searches for: what the field accepted.
fn query(window: &TestAppWindow<ReaderView>) -> String {
    window.read(|view, _| view.palette.session.as_ref().unwrap().query.clone())
}

fn context(window: &mut TestAppWindow<ReaderView>) -> lt_input::Context {
    window.update(|view, window, cx| view.scene(window, cx).context)
}

fn ids(window: &TestAppWindow<ReaderView>) -> Vec<CommandId> {
    rows(window).0.iter().map(|row| row.id).collect()
}

/// Everything a viewer command could change.
fn viewer(window: &TestAppWindow<ReaderView>) -> String {
    window.read(|view, _| {
        format!(
            "{:?}",
            (
                indices(view),
                view.sizing.selection.mode(),
                view.sort_mode,
                view.page_list.open,
                view.appearance.source(),
                view.appearance.background,
                view.transforms.book.page_mode,
                view.transforms.manual.angle(),
            )
        )
    })
}

/// A reader with the palette open on the query `ne`, a host that records what
/// it is asked to run, and a window that is not fullscreen.
fn composing_in_the_palette() -> (
    TestApp,
    TestAppWindow<ReaderView>,
    Rc<RefCell<Vec<Invocation>>>,
) {
    let mut app = TestApp::new();
    let ran = Rc::new(RefCell::new(Vec::new()));
    app.update(|cx| install_command_host(Recorder(ran.clone()), cx));
    let mut window = open(&mut app, ReaderOptions::default(), true);
    // Focus events reach a field only in the window the user is typing in.
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    assert!(window.update(|_, window, _| window.is_window_active()));
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("ne");
    window.draw();
    assert_eq!(
        (query(&window), field(&mut window)),
        ("ne".into(), "ne".into())
    );
    (app, window, ran)
}

#[test]
fn native_preedit_marks_the_field_and_commits_once_without_running_a_command() {
    let (app, mut window, ran) = composing_in_the_palette();
    let before = viewer(&window);
    let rows_for_ne = ids(&window);
    let windows = app.windows().len();

    // Each update replaces the last: the field shows the preedit as marked
    // text and the palette keeps searching for what was accepted.
    preedit(&mut window, "に");
    preedit(&mut window, "にほ");
    assert_eq!(field(&mut window), "neにほ");
    assert_eq!(marked(&mut window), Some(2..4));
    assert_eq!(query(&window), "ne", "a preedit is not a query");
    assert_eq!(ids(&window), rows_for_ne);
    assert_eq!(context(&mut window), lt_input::Context::Composing);
    assert!(window.update(|view, window, cx| view.typing(window, cx)));

    // The keys an engine reads reach nothing: not the candidate list, not
    // the palette's own shortcut, not a viewer or application binding, and
    // not Kit's own editing keys.
    for key in [
        "enter",
        "down",
        "up",
        "pagedown",
        "pageup",
        "home",
        "end",
        "tab",
        "shift-tab",
        "ctrl-shift-p",
        "ctrl-,",
        "f6",
        "f11",
        "space",
        "ctrl-o",
        "alt-x",
        // Kit's own editing keys act on the field beneath the preedit.
        "backspace",
        "delete",
        "left",
        "right",
        "shift-left",
        "secondary-a",
        "secondary-x",
        "secondary-v",
        "secondary-z",
        "secondary-y",
        // The reader's theme key.
        "ctrl-alt-shift-t",
    ] {
        window.simulate_keystroke(key);
        window.draw();
        assert!(
            window.read(|view, _| view.palette_open()),
            "{key} closed it"
        );
        assert_eq!(prompt(&window), None, "{key} asked for a value");
        assert_eq!(rows(&window).1, 0, "{key} moved the cursor");
    }
    assert_eq!(
        field(&mut window),
        "neにほ",
        "no key was typed beside the preedit"
    );
    assert_eq!(marked(&mut window), Some(2..4));
    assert_eq!(viewer(&window), before);
    assert_eq!(app.windows().len(), windows, "no settings window opened");
    assert!(ran.borrow().is_empty(), "the application ran nothing");

    // The commit lands once, clears the mark, and is the query.
    commit(&mut window, "日本");
    assert_eq!(field(&mut window), "ne日本");
    assert_eq!(marked(&mut window), None);
    assert_eq!(query(&window), "ne日本");
    assert_eq!(context(&mut window), lt_input::Context::TextInput);
    assert_eq!(
        ids(&window),
        search::search("ne日本", CommandId::all())
            .iter()
            .map(|hit| hit.id)
            .filter(|id| *id != CommandId::CommandPalette)
            .collect::<Vec<_>>()
    );
    window.simulate_input("x");
    assert_eq!(field(&mut window), "ne日本x", "typing is the field's again");
    assert_eq!(viewer(&window), before);
}

#[test]
fn unmark_accepts_the_preedit_in_place_once() {
    let (_app, mut window, _ran) = composing_in_the_palette();
    preedit(&mut window, "かな");
    ime(&mut window, |field, window, cx| {
        field.unmark_text(window, cx)
    });
    assert_eq!(field(&mut window), "neかな");
    assert_eq!(marked(&mut window), None);
    assert_eq!(query(&window), "neかな");
}

#[test]
fn every_cancel_clears_the_preedit_and_leaves_the_query() {
    let (_app, mut window, ran) = composing_in_the_palette();
    let before = viewer(&window);

    // The engine's own cancel is an empty preedit.
    preedit(&mut window, "かな");
    assert_eq!(field(&mut window), "neかな");
    preedit(&mut window, "");
    assert_eq!(field(&mut window), "ne");
    assert_eq!((marked(&mut window), query(&window)), (None, "ne".into()));

    // Escape that reaches the palette cancels the composition first: the
    // palette stays open, nothing is accepted and nothing runs.
    preedit(&mut window, "かな");
    window.simulate_keystroke("escape");
    window.draw();
    assert!(
        window.read(|view, _| view.palette_open()),
        "Escape closed it"
    );
    assert_eq!(field(&mut window), "ne");
    assert_eq!((marked(&mut window), query(&window)), (None, "ne".into()));
    assert_eq!(context(&mut window), lt_input::Context::TextInput);

    // With nothing marked Escape closes, as before.
    window.simulate_keystroke("escape");
    assert!(!window.read(|view, _| view.palette_open()));
    assert_eq!(viewer(&window), before);
    assert!(ran.borrow().is_empty());
}

#[test]
fn escape_cancels_a_composition_in_a_prompt_without_leaving_it() {
    let (_app, mut window, _ran) = composing_in_the_palette();
    retype(&mut window, "jump");
    window.simulate_keystroke("enter");
    assert!(prompt(&window).is_some());
    window.simulate_input("1");
    preedit(&mut window, "に");
    window.simulate_keystroke("enter");
    assert!(prompt(&window).is_some(), "Enter belongs to the engine");
    assert_eq!(prompt(&window).unwrap().2, None);
    window.simulate_keystroke("escape");
    assert!(
        prompt(&window).is_some(),
        "the first Escape cancels the preedit"
    );
    assert_eq!(
        (field(&mut window), marked(&mut window)),
        ("1".into(), None)
    );
    window.simulate_keystroke("escape");
    assert_eq!(prompt(&window), None, "the second leaves the prompt");
    assert!(window.read(|view, _| view.palette_open()));
}

#[test]
fn losing_focus_while_composing_drops_the_preedit_and_keeps_the_query() {
    let (mut app, mut window, ran) = composing_in_the_palette();
    let before = viewer(&window);

    // FocusMainView takes the keyboard from the field mid-composition.
    preedit(&mut window, "にほ");
    let focus = CommandId::FocusReader
        .spec()
        .invocation(Some(Argument::Focus {
            close_panels: false,
            toggle: false,
        }))
        .unwrap();
    window.update(|view, window, cx| assert!(view.dispatch_registered(focus, window, cx)));
    settle(&mut app, &mut window);
    assert_eq!(field(&mut window), "ne", "the preedit was never accepted");
    assert_eq!((marked(&mut window), query(&window)), (None, "ne".into()));
    assert!(window.read(|view, _| view.palette_open()));

    // A blur to any other holder does the same.
    window.update(|view, window, cx| view.close_palette(window, cx));
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("ne");
    preedit(&mut window, "にほ");
    window.update(|view, window, cx| view.sort_focus.focus(window, cx));
    settle(&mut app, &mut window);
    assert_eq!(
        (marked(&mut window), field(&mut window)),
        (None, "ne".into())
    );

    // Closing the palette mid-composition leaves nothing for the next one.
    window.update(|view, window, cx| view.palette.field().update(cx, |f, cx| f.focus(window, cx)));
    preedit(&mut window, "かな");
    window.update(|view, window, cx| view.close_palette(window, cx));
    assert_eq!(
        (marked(&mut window), field(&mut window)),
        (None, "ne".into())
    );
    window.simulate_keystroke("ctrl-shift-p");
    window.draw();
    assert_eq!(
        (field(&mut window), marked(&mut window)),
        (String::new(), None)
    );
    assert_eq!(query(&window), "");
    assert_eq!(viewer(&window), before);
    assert!(ran.borrow().is_empty());
}

#[test]
fn deactivating_the_reader_cancels_palette_preedit_before_the_next_draw() {
    let (mut app, mut window, ran) = composing_in_the_palette();
    let mut other = app.open_window(|_, _| gpui_kit::Empty);
    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    let before = viewer(&window);

    preedit(&mut window, "にほ");
    assert_eq!(marked(&mut window), Some(2..4));
    assert_eq!(query(&window), "ne");

    // TestApp redraws dirty windows after each update. Observe the mark after
    // activation callbacks but before that redraw can deliver Kit's Blur.
    let composing_on_deactivation = Rc::new(Cell::new(None));
    let observed = composing_on_deactivation.clone();
    let _activation = window.update(|_, window, cx| {
        cx.observe_window_activation(window, move |_, window, cx| {
            if !window.is_window_active() {
                let observed = observed.clone();
                cx.defer_in(window, move |view, window, cx| {
                    observed.set(Some(view.palette_composing(window, cx)));
                });
            }
        })
    });
    other.update(|_, window, _| window.activate_window());
    assert!(!window.update(|_, window, _| window.is_window_active()));
    assert_eq!(composing_on_deactivation.get(), Some(false));
    assert_eq!(marked(&mut window), None);
    assert_eq!(
        (field(&mut window), query(&window)),
        ("ne".into(), "ne".into())
    );

    window.update(|_, window, _| window.activate_window());
    settle(&mut app, &mut window);
    assert!(window.update(|view, window, cx| {
        let focus = view.palette.field().read(cx).focus_handle(cx);
        window.is_window_active() && focus.is_focused(window)
    }));
    assert_eq!(context(&mut window), lt_input::Context::TextInput);

    preedit(&mut window, "ひ");
    commit(&mut window, "火");
    assert_eq!(marked(&mut window), None);
    assert_eq!(query(&window), "ne火");
    window.simulate_input("x");
    assert_eq!(query(&window), "ne火x");
    assert_eq!(viewer(&window), before);
    assert!(ran.borrow().is_empty());
}

#[test]
fn a_composition_beside_a_palette_chord_does_not_close_it_but_the_chord_does_afterwards() {
    let (_app, mut window, _ran) = composing_in_the_palette();
    preedit(&mut window, "か");
    window.simulate_keystroke("ctrl-shift-p");
    assert!(window.read(|view, _| view.palette_open()));
    preedit(&mut window, "");
    window.simulate_keystroke("ctrl-shift-p");
    assert!(!window.read(|view, _| view.palette_open()));
}

#[test]
fn cancelling_over_a_selection_tells_the_palette_what_the_field_holds() {
    let (_app, mut window, _ran) = composing_in_the_palette();
    // The preedit replaces the selected query, as typing over it would.
    window.simulate_keystroke("secondary-a");
    preedit(&mut window, "に");
    assert_eq!(field(&mut window), "に");
    window.simulate_keystroke("escape");
    window.draw();
    assert_eq!(
        (field(&mut window), marked(&mut window)),
        (String::new(), None)
    );
    assert_eq!(
        query(&window),
        "",
        "the palette searches for what the field holds"
    );
    // Nothing is left over to be undone or committed by the next composition.
    preedit(&mut window, "か");
    commit(&mut window, "火");
    assert_eq!(
        (field(&mut window), query(&window)),
        ("火".into(), "火".into())
    );
}

#[test]
fn a_click_on_a_row_ends_the_composition_and_a_closed_palette_keeps_none() {
    let (_app, mut window, _ran) = composing_in_the_palette();
    let blocked = rows(&window)
        .0
        .iter()
        .position(|row| row.availability.is_err())
        .expect("a query with an unavailable row");
    preedit(&mut window, "に");
    window.update(|view, window, cx| view.click_row(blocked, window, cx));
    window.draw();
    assert!(window.read(|view, _| view.palette_open()));
    assert_eq!(
        (marked(&mut window), field(&mut window)),
        (None, "ne".into())
    );
    assert_eq!(query(&window), "ne");

    // Closing the palette mid-composition leaves no mark behind.
    preedit(&mut window, "か");
    window.update(|view, window, cx| view.close_palette(window, cx));
    assert_eq!(
        (marked(&mut window), field(&mut window)),
        (None, "ne".into())
    );
}

#[test]
fn text_the_platform_delivers_as_a_keystroke_commits_the_preedit_once() {
    // Wayland hands a one-character commit from the engine to the app as a
    // plain keystroke, and an XKB dead key or Compose sequence arrives as the
    // finished character, while the preedit is still marked.
    for (preedit_text, delivered, shown) in
        [("a", "a", "nea"), ("^", "ê", "neê"), ("1", "1", "ne1")]
    {
        let (_app, mut window, _ran) = composing_in_the_palette();
        preedit(&mut window, preedit_text);
        assert_eq!(marked(&mut window), Some(2..3));
        window.simulate_keystroke(delivered);
        window.draw();
        assert_eq!(field(&mut window), shown);
        assert_eq!((marked(&mut window), query(&window)), (None, shown.into()));
    }
}

#[test]
fn rows_list_the_key_sequences_that_run_a_command_unless_a_trigger_took_their_prefix() {
    let mut app = TestApp::new();
    let mut window = open(&mut app, ReaderOptions::default(), false);
    let quick = find(&mut window, "quick open");
    assert_eq!(quick.id, CommandId::QuickOpen);
    assert_eq!(quick.shortcuts(), "Ctrl+g, Ctrl+k o");
    assert_eq!(quick.sequences.len(), 1);
    window.simulate_keystroke("escape");
    let settings = find(&mut window, "app.settings");
    assert_eq!(settings.shortcuts(), "Ctrl+OemComma, Ctrl+k s");
    window.simulate_keystroke("escape");

    // A trigger on Ctrl+K means the sequences under it never start, so the
    // palette stops advertising them.
    let mut overrides = Overrides::new(lt_command::Preset::default());
    overrides.set(
        slot(CommandId::ZoomIn),
        vec![Assignment {
            trigger: "Ctrl+K".parse().unwrap(),
            argument: None,
        }],
    );
    window.update(|view, window, cx| view.use_shortcuts(&overrides, window, cx));
    let quick = find(&mut window, "quick open");
    assert_eq!(quick.shortcuts(), "Ctrl+g");
    assert!(quick.sequences.is_empty());
    window.simulate_keystroke("escape");
    let zoom = find(&mut window, "zoom in");
    assert!(zoom.shortcuts().contains("Ctrl+k"), "{}", zoom.shortcuts());
}

// The language is process-wide: this relies on nextest running each test in
// its own process.
#[test]
fn neeview_english_names_find_commands_in_every_language() {
    let cases = [
        ("Exit application", "app.close"),
        ("Toggle full screen", "window.fullscreen"),
        ("Left rotate", "view.rotate.left"),
        ("Two pages", "page.mode.facing"),
    ];
    for language in lt_i18n::Language::ALL {
        lt_i18n::set_ui_language(language);
        for (query, dotted) in cases {
            let (id, field) = top(query);
            assert_eq!(id.as_str(), dotted, "{language:?} {query}");
            assert_eq!(field, Field::Title, "{language:?} {query}");
        }
    }
    lt_i18n::set_ui_language(lt_i18n::Language::English);
    // A command NeeView has no counterpart for is still found by its own title.
    assert_eq!(top("Command palette").0, CommandId::CommandPalette);
}

// The language is process-wide: this relies on nextest running each test in
// its own process.
#[test]
fn neeview_names_of_fixed_argument_commands_find_their_action() {
    use Field::Alias;
    let english = [
        (
            "Image colored background",
            "view.background.set",
            "SetBackgroundAuto",
        ),
        ("Full screen OFF", "window.fullscreen", "CancelFullScreen"),
        ("Left to right", "reading.order.set", "SetBookReadOrderLeft"),
    ];
    let japanese = [
        (
            "背景を黒色にする",
            "view.background.set",
            "SetBackgroundBlack",
        ),
        (
            "フルスクリーン解除",
            "window.fullscreen",
            "CancelFullScreen",
        ),
    ];
    let check = |cases: &[(&str, &str, &'static str)]| {
        for &(query, dotted, alias) in cases {
            let (id, field) = top(query);
            assert_eq!((id.as_str(), field), (dotted, Alias(alias)), "{query}");
        }
    };
    check(&english);
    // Another language's names wait until it is the interface language.
    for (query, ..) in japanese {
        assert!(
            search::search(query, CommandId::all()).is_empty(),
            "{query}"
        );
    }
    lt_i18n::set_ui_language(lt_i18n::Language::Japanese);
    check(&english);
    check(&japanese);
    lt_i18n::set_ui_language(lt_i18n::Language::English);
}

// The direction is process-wide: this relies on nextest running each test in
// its own process.
#[test]
fn a_right_to_left_interface_mirrors_palette_rows() {
    use gpui_kit::FlexDirection;
    use lt_i18n::UiDirection;

    let row = PaletteRow {
        id: CommandId::NextPage,
        alias: None,
        availability: Ok(()),
        checked: None,
        bindings: Vec::new(),
        sequences: Vec::new(),
        asks: false,
    };
    let theme = theme(BUILT_INS[0].1);
    let colors = RowColors::new(&theme);
    let ink = paint(theme.color(ColorToken::OsdForeground));
    let direction = |row: &PaletteRow| {
        command_row(row, (0, 1), false, ink, (colors, 36.0))
            .style()
            .flex_direction
    };
    assert_eq!(direction(&row), None);
    lt_i18n::set_ui_direction(Some(UiDirection::RightToLeft));
    assert_eq!(direction(&row), Some(FlexDirection::RowReverse));
    lt_i18n::set_ui_direction(None);
}

#[test]
fn page_setting_commands_change_spreads_direction_and_wide_handling_from_the_palette() {
    use CommandId::{
        SetFacingPages, SetReadOrder, SetSinglePage, ToggleDividePages, ToggleReadOrder,
        ToggleWidePages,
    };
    use lt_core::spread::PagePortion;

    let placements = |window: &TestAppWindow<ReaderView>| {
        window.read(|view, _| {
            view.visible
                .iter()
                .flatten()
                .map(|p| (p.placement.index, p.placement.portion))
                .collect::<Vec<_>>()
        })
    };
    let book =
        |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.transforms.book.clone());
    let revision = |window: &TestAppWindow<ReaderView>| window.read(|view, _| view.frame_revision);

    let mut app = TestApp::new();
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "PageSettings".into(),
            ReaderOptions::default(),
            || {
                // Page 0 is landscape (wide); pages 1–3 are portrait.
                Ok((4.try_into().unwrap(), |index| {
                    Ok(if index == 0 {
                        crate::reader::tests::picture(0, 800, 560)
                    } else {
                        page(index)
                    })
                }))
            },
            window,
            cx,
        )
    });
    settle(&mut app, &mut window);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);

    // `SetPageModeOne`: found by alias, checked while single-page, no-op if already active.
    let single = find(&mut window, "SetPageModeOne");
    assert_eq!(single.id, SetSinglePage);
    assert_eq!(single.alias, Some("SetPageModeOne"));
    assert_eq!(single.availability, Ok(()));
    assert_eq!(single.checked, Some(true));
    assert_eq!(single.shortcuts(), "Ctrl+1");
    let before = revision(&window);
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(revision(&window), before);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);

    // `ToggleIsSupportedDividePage`: splits wide page 0 into RTL halves in single-page mode.
    let divide = find(&mut window, "ToggleIsSupportedDividePage");
    assert_eq!(divide.id, ToggleDividePages);
    assert_eq!(divide.alias, Some("ToggleIsSupportedDividePage"));
    assert_eq!(divide.availability, Ok(()));
    assert_eq!(divide.checked, Some(false));
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(book(&window).divide_page);
    assert_eq!(
        placements(&window),
        [(0, PagePortion::Right)],
        "RTL starts on the right half of a divided wide page"
    );
    window.simulate_keystroke("pagedown");
    settle(&mut app, &mut window);
    assert_eq!(placements(&window), [(0, PagePortion::Left)]);
    window.simulate_keystroke("pagedown");
    settle(&mut app, &mut window);
    assert_eq!(placements(&window), [(1, PagePortion::Whole)]);
    window.simulate_keystroke("pageup");
    settle(&mut app, &mut window);
    window.simulate_keystroke("pageup");
    settle(&mut app, &mut window);
    assert_eq!(placements(&window), [(0, PagePortion::Right)]);
    assert_eq!(
        find(&mut window, "ToggleIsSupportedDividePage").checked,
        Some(true)
    );
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(!book(&window).divide_page);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);

    // `ToggleIsSupportedWidePage` is disabled in single-page mode, matching NeeView.
    let wide_blocked = find(&mut window, "ToggleIsSupportedWidePage");
    assert_eq!(wide_blocked.id, ToggleWidePages);
    assert_eq!(
        wide_blocked.availability,
        Err(Unavailable::Disabled(DisabledReason::RequiresFacingPages))
    );
    window.simulate_keystroke("enter");
    assert!(window.read(|view, _| view.palette_open()));
    assert_eq!(
        window.read(|view, _| view.palette_refusal().map(str::to_owned)),
        Some("Toggle wide pages — Only in facing-page mode".into())
    );
    assert!(book(&window).wide_page);
    window.simulate_keystroke("escape");

    // `SetPageModeTwo` + `ToggleIsSupportedWidePage`: wide page 0 stands alone when wide_page
    // is on, and pairs with page 1 once wide_page is toggled off.
    let facing = find(&mut window, "SetPageModeTwo");
    assert_eq!(facing.id, SetFacingPages);
    assert_eq!(facing.checked, Some(false));
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).page_mode, PageMode::WidePage);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);
    assert_eq!(find(&mut window, "SetPageModeOne").checked, Some(false));
    window.simulate_keystroke("escape");

    // `ToggleIsSupportedDividePage` is disabled in facing mode, matching NeeView.
    let divide_blocked = find(&mut window, "ToggleIsSupportedDividePage");
    assert_eq!(divide_blocked.id, ToggleDividePages);
    assert_eq!(
        divide_blocked.availability,
        Err(Unavailable::Disabled(DisabledReason::RequiresSinglePage))
    );
    window.simulate_keystroke("enter");
    assert!(window.read(|view, _| view.palette_open()));
    assert_eq!(
        window.read(|view, _| view.palette_refusal().map(str::to_owned)),
        Some("Toggle divided pages — Only in single-page mode".into())
    );
    assert!(!book(&window).divide_page);
    window.simulate_keystroke("escape");

    let wide = find(&mut window, "ToggleIsSupportedWidePage");
    assert_eq!(wide.id, ToggleWidePages);
    assert_eq!(wide.alias, Some("ToggleIsSupportedWidePage"));
    assert_eq!(wide.availability, Ok(()));
    assert_eq!(wide.checked, Some(true));
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(!book(&window).wide_page);
    assert_eq!(
        placements(&window),
        [(1, PagePortion::Whole), (0, PagePortion::Whole)],
        "wide page 0 pairs with page 1 in RTL physical order once wide-as-two is off"
    );
    assert_eq!(
        find(&mut window, "ToggleIsSupportedWidePage").checked,
        Some(false)
    );
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert!(book(&window).wide_page);
    assert_eq!(placements(&window), [(0, PagePortion::Whole)]);

    // Advance onto portrait spread (pages 1 and 2) to verify reading-order commands.
    window.simulate_keystroke("pagedown");
    settle(&mut app, &mut window);
    assert_eq!(window.read(|view, _| indices(view)), [2, 1]);

    // `ToggleBookReadOrder`: flips RTL -> LTR -> RTL and reverses physical spread sides.
    let toggle_order = find(&mut window, "ToggleBookReadOrder");
    assert_eq!(toggle_order.id, ToggleReadOrder);
    assert_eq!(toggle_order.alias, Some("ToggleBookReadOrder"));
    assert_eq!(toggle_order.availability, Ok(()));
    assert_eq!(toggle_order.checked, None);
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::LeftToRight);
    assert_eq!(window.read(|view, _| indices(view)), [1, 2]);
    find(&mut window, "ToggleBookReadOrder");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::RightToLeft);
    assert_eq!(window.read(|view, _| indices(view)), [2, 1]);

    // `SetBookReadOrderLeft`: pre-fills "Left to right" prompt, switches to LTR, idempotent.
    let set_ltr = find(&mut window, "SetBookReadOrderLeft");
    assert_eq!(set_ltr.id, SetReadOrder);
    assert_eq!(set_ltr.alias, Some("SetBookReadOrderLeft"));
    assert!(set_ltr.asks);
    assert_eq!(set_ltr.availability, Ok(()));
    window.simulate_keystroke("enter");
    assert_eq!(field(&mut window), "Left to right");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::LeftToRight);
    assert_eq!(window.read(|view, _| indices(view)), [1, 2]);
    window.update(|view, window, cx| {
        let state = view.command_state(window, cx);
        let ltr = SetReadOrder
            .spec()
            .invocation(Some(Argument::ReadOrder(ReadOrder::LeftToRight)))
            .unwrap();
        let rtl = SetReadOrder
            .spec()
            .invocation(Some(Argument::ReadOrder(ReadOrder::RightToLeft)))
            .unwrap();
        assert_eq!(ltr.checked(&state), Some(true));
        assert_eq!(rtl.checked(&state), Some(false));
    });
    let before = revision(&window);
    find(&mut window, "SetBookReadOrderLeft");
    window.simulate_keystroke("enter");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(revision(&window), before);

    // `SetBookReadOrderRight`: pre-fills "Right to left" prompt, switches to RTL, idempotent.
    let set_rtl = find(&mut window, "SetBookReadOrderRight");
    assert_eq!(set_rtl.id, SetReadOrder);
    assert_eq!(set_rtl.alias, Some("SetBookReadOrderRight"));
    assert!(set_rtl.asks);
    assert_eq!(set_rtl.availability, Ok(()));
    window.simulate_keystroke("enter");
    assert_eq!(field(&mut window), "Right to left");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).read_order, ReadOrder::RightToLeft);
    assert_eq!(window.read(|view, _| indices(view)), [2, 1]);
    window.update(|view, window, cx| {
        let state = view.command_state(window, cx);
        let rtl = SetReadOrder
            .spec()
            .invocation(Some(Argument::ReadOrder(ReadOrder::RightToLeft)))
            .unwrap();
        let ltr = SetReadOrder
            .spec()
            .invocation(Some(Argument::ReadOrder(ReadOrder::LeftToRight)))
            .unwrap();
        assert_eq!(rtl.checked(&state), Some(true));
        assert_eq!(ltr.checked(&state), Some(false));
    });
    let before = revision(&window);
    find(&mut window, "SetBookReadOrderRight");
    window.simulate_keystroke("enter");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(revision(&window), before);

    // `SetPageModeOne` from facing spread [2, 1] restarts at lowest visible ordinal [1].
    find(&mut window, "SetPageModeOne");
    window.simulate_keystroke("enter");
    settle(&mut app, &mut window);
    assert_eq!(book(&window).page_mode, PageMode::SinglePage);
    assert_eq!(window.read(|view, _| indices(view)), [1]);
    assert_eq!(find(&mut window, "SetPageModeOne").checked, Some(true));
    window.simulate_keystroke("escape");
}
