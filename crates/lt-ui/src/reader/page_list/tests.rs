use std::{borrow::Cow, fs, sync::Mutex};

use gpui_kit::{
    Bounds, MouseButton, TestApp, TestAppWindow, WindowBounds, WindowOptions, point, size,
};
use lt_core::{
    book_setting::PageSortMode,
    page_order::{PageGeneration, PageHandle, PageOrder},
};

use super::*;
use crate::reader::{
    LoadedPage, PageLoader, ReaderOptions, ThemeSource,
    tests::{indices, page},
};

#[derive(Clone)]
struct Listing {
    count: u32,
    generation: PageGeneration,
    order: PageOrder,
    labels: Arc<Mutex<Vec<usize>>>,
}

impl Listing {
    fn name(&self, slot: usize) -> String {
        if slot == 1 || slot == self.order.len() - 1 {
            "duplicate.png".into()
        } else {
            format!("page {:06}.png", self.order.len() - slot)
        }
    }
}

impl PageListing for Listing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        let slot = self.generation.slot(handle)?;
        self.labels.lock().unwrap().push(slot);
        Some(self.name(slot).into())
    }
}

struct Loader {
    listing: Listing,
    decodes: Arc<Mutex<Vec<usize>>>,
}

impl PageLoader for Loader {
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
        let handle = self.listing.order.request(index).unwrap().handle();
        let slot = self.listing.generation.slot(handle).unwrap();
        self.decodes.lock().unwrap().push(slot);
        let mut result = page(slot);
        result.name = self.listing.name(slot);
        Ok(result)
    }

    fn sort(&mut self, mode: PageSortMode, index: usize) -> Option<usize> {
        let listing = &self.listing;
        let handle = listing.order.request(index)?.handle();
        let mut order = PageOrder::new(listing.generation, (0..listing.count).collect());
        if mode == PageSortMode::FileName {
            order.reorder(|a, b| {
                listing
                    .name(*a as usize)
                    .cmp(&listing.name(*b as usize))
                    .then(a.cmp(b))
            });
        }
        self.listing.order = order;
        self.listing.order.ordinal(handle)
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.listing.clone()))
    }
}

fn open(
    app: &mut TestApp,
    count: u32,
    width: f32,
) -> (TestAppWindow<ReaderView>, Listing, Arc<Mutex<Vec<usize>>>) {
    let generation = PageGeneration::fresh();
    let listing = Listing {
        count,
        generation,
        order: PageOrder::new(generation, (0..count).collect()),
        labels: Arc::default(),
    };
    let decodes = Arc::new(Mutex::new(Vec::new()));
    let loader = Loader {
        listing: listing.clone(),
        decodes: decodes.clone(),
    };
    let window = app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(width), px(288.0)),
            ))),
            ..WindowOptions::default()
        },
        |window, cx| {
            ReaderView::with_loader(
                "Page list fixture".into(),
                ReaderOptions::default(),
                move || Ok((usize::try_from(count).unwrap().try_into().unwrap(), loader)),
                window,
                cx,
            )
        },
    );
    (window, listing, decodes)
}

fn jump(view: &mut ReaderView, number: usize, window: &mut Window, cx: &mut Context<ReaderView>) {
    let command = CommandId::JumpPage
        .spec()
        .invocation(Some(Argument::PageNumber(number)))
        .unwrap();
    assert!(view.dispatch_jump(command, window, cx));
}

fn selected(window: &TestAppWindow<ReaderView>, index: usize, handle: PageHandle) {
    window.read(|view, _| {
        assert_eq!(view.page_list.selected, index);
        assert_eq!(view.page_list.cursor, index);
        let order = view.page_list.listing.as_ref().unwrap().order();
        assert_eq!(order.request(index).unwrap().handle(), handle);
        assert_eq!(indices(view), [index]);
    });
}

#[test]
fn page_list_selects_the_requested_occurrence_and_follows_reader_turns() {
    let mut app = TestApp::new();
    let (mut window, listing, decodes) = open(&mut app, 100, 900.0);
    let handle = |slot| listing.generation.handle(slot);
    assert_eq!(listing.name(1), listing.name(99));

    window.simulate_keystroke("p");
    window.update(|view, window, _| {
        assert!(view.page_list.open);
        assert!(view.page_list.focus.is_focused(window));
    });
    window.simulate_keystrokes("down enter");
    selected(&window, 1, handle(1));
    window.update(|view, window, _| assert!(view.focus.is_focused(window)));

    // F6 passes the page slider on its way from the page to the list.
    window.simulate_keystrokes("f6 f6 end");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.page_list.selected, 1);
        assert_eq!(view.page_list.cursor, 99);
        assert_eq!(view.page_list.scroll.is_scrolled_to_end(), Some(true));
    });
    window.simulate_keystroke("enter");
    selected(&window, 99, handle(99));
    assert_eq!(*decodes.lock().unwrap(), [0, 1, 99]);

    window.simulate_keystroke("2");
    window.draw();
    selected(&window, 1, handle(99));
    window.read(|view, _| {
        assert!(view.page_list.scroll.0.borrow().base_handle.offset().y > px(-ROW_HEIGHT * 2.0));
    });
    window.simulate_keystroke("pageup");
    selected(&window, 0, handle(1));
    window.draw();
    window.read(|view, _| {
        assert_eq!(
            view.page_list.scroll.0.borrow().base_handle.offset().y,
            px(0.0)
        )
    });

    window.update(|view, window, cx| jump(view, 99, window, cx));
    window.simulate_keystroke("pagedown");
    selected(&window, 99, handle(0));
    window.draw();
    window.read(|view, _| assert_eq!(view.page_list.scroll.is_scrolled_to_end(), Some(true)));
    window.simulate_keystrokes("f6 f6 home up enter");
    selected(&window, 0, handle(1));
    window.simulate_keystrokes("f6 f6 escape");
    window.update(|view, window, _| {
        assert!(!view.page_list.open);
        assert!(view.focus.is_focused(window));
    });
}

#[test]
fn a_row_activation_queued_behind_sort_still_jumps_to_its_occurrence() {
    let mut app = TestApp::new();
    let (mut window, listing, _) = open(&mut app, 100, 900.0);
    window.simulate_keystroke("p");
    window.update(|view, window, cx| {
        let old = view
            .page_list
            .listing
            .as_ref()
            .unwrap()
            .order()
            .request(99)
            .unwrap();
        let sort = CommandId::SortPagesByName.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(sort, window, cx));
        view.activate_page(99, old, window, cx);
    });
    selected(&window, 1, listing.generation.handle(99));
}

#[test]
fn a_row_press_is_not_transferred_to_its_replacement_after_a_sort() {
    let mut app = TestApp::new();
    let (mut window, listing, _) = open(&mut app, 100, 900.0);
    window.simulate_keystrokes("p down enter");
    selected(&window, 1, listing.generation.handle(1));
    window.draw();
    let second_row = window.read(|view, _| {
        let bounds = view.page_list.scroll.0.borrow().base_handle.bounds();
        point(bounds.center().x, bounds.top() + px(ROW_HEIGHT * 1.5))
    });
    window.simulate_mouse_move(second_row);
    window.simulate_mouse_down(second_row, MouseButton::Left);
    window.update(|view, window, cx| {
        let sort = CommandId::SortPagesByName.spec().invocation(None).unwrap();
        assert!(view.dispatch_sort(sort, window, cx));
    });
    window.draw();
    window.simulate_mouse_up(second_row, MouseButton::Left);
    selected(&window, 0, listing.generation.handle(1));
    window.simulate_click(second_row, MouseButton::Left);
    selected(&window, 1, listing.generation.handle(99));
}

#[test]
fn a_panel_slid_over_the_page_list_keeps_its_clicks() {
    // At the 570 px minimum the Effects panel slides 38 px over the page
    // list's left edge.
    let mut app = TestApp::new();
    let (mut window, listing, _) = open(&mut app, 100, 570.0);
    window.simulate_keystroke("p");
    window.draw();
    window.update(|view, window, cx| view.show_effects_panel(true, window, cx));
    window.draw();
    let covered = window.read(|view, _| {
        let bounds = view.page_list.scroll.0.borrow().base_handle.bounds();
        // Inside the page list, left of the Effects panel's right edge.
        assert!(bounds.left() < px(290.0) && px(290.0) < px(312.0));
        point(px(290.0), bounds.top() + px(ROW_HEIGHT * 1.5))
    });
    window.simulate_mouse_move(covered);
    window.simulate_click(covered, MouseButton::Left);
    selected(&window, 0, listing.generation.handle(0));

    // With the Effects panel away, the same click reaches the row.
    window.update(|view, window, cx| view.show_effects_panel(false, window, cx));
    window.draw();
    window.simulate_mouse_move(covered);
    window.simulate_click(covered, MouseButton::Left);
    selected(&window, 1, listing.generation.handle(1));
}

#[test]
fn a_large_page_list_only_requests_viewport_rows_and_leaves_decoding_idle() {
    let mut app = TestApp::new();
    let (mut window, listing, decodes) = open(&mut app, 100_000, 900.0);
    window.simulate_keystroke("p");
    window.draw();
    let panel_pointer = point(px(725.0), px(140.0));
    for expected_area in [0..200, 900..1100, 1900..2100] {
        if expected_area.start > 0 {
            window.simulate_scroll(panel_pointer, point(px(0.0), px(-32_000.0)));
        }
        listing.labels.lock().unwrap().clear();
        window.draw();
        let labels = listing.labels.lock().unwrap();
        // UniformList measures row zero before laying out the visible range.
        assert!(
            labels.iter().any(|slot| expected_area.contains(slot)),
            "{labels:?}"
        );
        assert!(
            labels
                .iter()
                .all(|slot| *slot == 0 || expected_area.contains(slot)),
            "{labels:?}"
        );
        assert!(labels.len() <= 10, "{} metadata requests", labels.len());
    }
    assert_eq!(*decodes.lock().unwrap(), [0]);

    window.simulate_keystrokes("end down pageup pagedown");
    window.draw();
    window.read(|view, _| assert_eq!(view.page_list.cursor, 99_999));
    window.simulate_keystroke("space");
    assert_eq!(*decodes.lock().unwrap(), [0, 99_999]);
    window.simulate_keystrokes("f6 home");
    window.draw();
    window.simulate_click(panel_pointer, MouseButton::Left);
    assert!(decodes.lock().unwrap().last().is_some_and(|&slot| slot < 5));
}

#[test]
fn the_pages_button_fits_across_the_compact_toolbar_breakpoint() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("reader.json");
    fs::write(&file, include_bytes!("../../../data/reader-themes.json")).unwrap();
    for width in [570.0, 680.0, 799.0, 800.0] {
        let mut app = TestApp::new();
        let (mut window, _, _) = open(&mut app, 3, width);
        window.update(|view, window, cx| {
            view.select_theme(ThemeSource::File(file.clone()), window, cx);
            view.select_theme(ThemeSource::Safe, window, cx);
        });
        window.simulate_keystroke("2");
        window.draw();
        // Pages sits left of the settings icon at the toolbar's end.
        let (pad, gap) = if width < 800.0 {
            (8.0, 6.0)
        } else {
            (20.0, 16.0)
        };
        let pages = point(px(width - pad - 30.0 - gap - 14.0), px(24.0));
        window.simulate_mouse_move(pages);
        window.simulate_click(pages, MouseButton::Left);
        window.read(|view, _| assert!(view.page_list.open, "Pages at {width}px"));
    }
}

#[test]
fn page_list_row_states_resolve_from_theme_tokens() {
    use gpui_kit::{Bounds, Quad, ScaledPixels};
    use lt_theme::BackgroundMode;

    use crate::reader::theme::chrome_contrast::{BUILT_INS, contrast, over, theme};

    /// GPUI may split a rounded, outlined quad into clipped pieces. They all
    /// carry the row's colours.
    fn row(quads: &[Quad], top: ScaledPixels, height: ScaledPixels) -> Option<Quad> {
        let matches = |bounds: Bounds<ScaledPixels>| {
            (bounds.origin.y - top).0.abs() < 0.5 && (bounds.size.height - height).0.abs() < 0.5
        };
        let mut pieces = quads.iter().filter(|quad| matches(quad.bounds));
        let quad = *pieces.next()?;
        for piece in pieces {
            assert_eq!(piece.background, quad.background);
            assert_eq!(piece.border_color, quad.border_color);
        }
        Some(quad)
    }

    for (name, choice) in BUILT_INS {
        let theme = theme(choice);
        let colors = RowColors::new(&theme);
        for (state, painted, token) in [
            ("current", colors.current, ColorToken::ListCurrentBackground),
            (
                "indicator",
                colors.indicator,
                ColorToken::ListCurrentIndicator,
            ),
            ("focus", colors.focus, ColorToken::ListFocusBorder),
            ("hover", colors.hover, ColorToken::ListHoverBackground),
            ("pressed", colors.pressed, ColorToken::ListPressedBackground),
        ] {
            assert_eq!(painted, paint(theme.color(token)), "{name} {state}");
        }

        let ink = theme.color(ColorToken::OsdForeground);
        for mode in [
            BackgroundMode::Themed,
            BackgroundMode::Black,
            BackgroundMode::White,
        ] {
            let surface = over(theme.osd_background(mode), 1.0, [0.0; 3]);
            let fill = |token| over(theme.color(token), 1.0, surface);
            let backgrounds = [
                ("list background", surface),
                ("current fill", fill(ColorToken::ListCurrentBackground)),
                ("hover fill", fill(ColorToken::ListHoverBackground)),
                ("pressed fill", fill(ColorToken::ListPressedBackground)),
            ];
            for (i, (first, a)) in backgrounds.iter().enumerate() {
                for (second, b) in &backgrounds[i + 1..] {
                    assert_ne!(a, b, "{name} {mode:?}: {first} matches {second}");
                }
            }
            // WCAG 1.4.11 for the marks and 1.4.3 for the text, on every
            // background a row can have.
            for (background, base) in backgrounds {
                for (pair, color, minimum) in [
                    (
                        "focus outline",
                        theme.color(ColorToken::ListFocusBorder),
                        3.0,
                    ),
                    (
                        "current indicator",
                        theme.color(ColorToken::ListCurrentIndicator),
                        3.0,
                    ),
                    ("text", ink, 4.5),
                ] {
                    let ratio = contrast(over(color, 1.0, base), base);
                    assert!(
                        ratio >= minimum,
                        "{name} {mode:?}: {pair} on {background} is {ratio:.2}:1, needs {minimum}:1"
                    );
                }
                let muted = contrast(over(ink, alpha::MUTED_TEXT, base), base);
                assert!(
                    muted >= 4.5,
                    "{name} {mode:?}: page numbers on {background} are {muted:.2}:1"
                );
            }
        }
    }

    // Each token differs from the ink here, so ink painted in place of a token fails.
    let custom = lt_theme::ThemeSet::load(
        br##"{"themes":[{"mode":"dark","colors":{"background":"#121417","foreground":"#E6E9EC"},
        "leafturn":{"osd.background":"#1D2023","list.current.background":"#7FB0FF33",
        "list.current.indicator":"#7FB0FF","list.focus.border":"#D0A860",
        "list.hover.background":"#60D0A022","list.pressed.background":"#D060A044"}}]}"##,
    )
    .expect("custom row colours pass the lint")
    .variants()[0]
        .clone();
    let mut cases = vec![("Custom", custom)];
    cases.extend(BUILT_INS.map(|(name, choice)| (name, theme(choice))));
    for (name, theme) in cases {
        let colors = RowColors::new(&theme);
        let mut app = TestApp::new();
        let (mut window, _, _) = open(&mut app, 20, 900.0);
        window.update(|view, _, cx| {
            view.appearance.theme = theme;
            cx.notify();
        });
        window.simulate_keystrokes("p down down");
        window.draw();
        let (list_top, center, scale) = window.update(|view, window, _| {
            let bounds = view.page_list.scroll.0.borrow().base_handle.bounds();
            (bounds.top(), bounds.center().x, window.scale_factor())
        });
        // The fixture window shows rows 0 to 5.
        let row_top = |index: usize| list_top + px(ROW_HEIGHT * index as f32);
        let row_center = |index: usize| point(center, row_top(index) + px(ROW_HEIGHT / 2.0));
        let painted = |window: &mut TestAppWindow<ReaderView>, index: usize| {
            window.draw();
            let quads = window.update(|_, window, _| window.painted_quads());
            let quad = row(
                &quads,
                row_top(index).scale(scale),
                px(ROW_HEIGHT).scale(scale),
            );
            let quad = quad.unwrap_or_else(|| panic!("row {index} paints no state"));
            (quad, quads)
        };
        let fill = |quad: Quad| quad.background.as_solid();
        let border = px(ROW_BORDER).scale(scale);

        window.simulate_mouse_move(row_center(3));
        let (current, quads) = painted(&mut window, 0);
        assert_eq!(fill(current), Some(colors.current), "{name}");
        assert_eq!(
            current.border_color.a, 0.0,
            "{name}: only focus outlines a row"
        );
        let bar = quads
            .iter()
            .find(|quad| {
                fill(**quad) == Some(colors.indicator)
                    && current.bounds.contains(&quad.bounds.origin)
            })
            .expect("the current row paints its indicator");
        assert_eq!(bar.bounds.size.width, px(3.0).scale(scale), "{name}");

        let (focused, _) = painted(&mut window, 2);
        assert_eq!(focused.border_color, colors.focus, "{name}");
        assert_eq!(focused.border_widths.left, border, "{name}");
        assert_eq!(fill(focused).map(|fill| fill.a), Some(0.0), "{name}");

        let (hovered, _) = painted(&mut window, 3);
        assert_eq!(fill(hovered), Some(colors.hover), "{name}");
        assert_eq!(hovered.border_color.a, 0.0, "{name}");

        window.simulate_mouse_move(row_center(4));
        window.simulate_mouse_down(row_center(4), MouseButton::Left);
        let (pressed, _) = painted(&mut window, 4);
        assert_eq!(fill(pressed), Some(colors.pressed), "{name}");
        window.draw();
        let quads = window.update(|_, window, _| window.painted_quads());
        let resting = row(&quads, row_top(3).scale(scale), px(ROW_HEIGHT).scale(scale));
        assert!(
            resting.is_none_or(|quad| fill(quad).is_some_and(|fill| fill.a == 0.0)),
            "{name}: a row left by the pointer keeps no fill"
        );
        // Release away from the rows, so no row is activated.
        window.simulate_mouse_up(point(px(20.0), px(150.0)), MouseButton::Left);

        // The current page keeps its fill under the pointer and shows a press.
        window.simulate_mouse_move(row_center(0));
        let (hovered_current, _) = painted(&mut window, 0);
        assert_eq!(fill(hovered_current), Some(colors.current), "{name}");
        window.simulate_mouse_down(row_center(0), MouseButton::Left);
        let (pressed_current, _) = painted(&mut window, 0);
        assert_eq!(fill(pressed_current), Some(colors.pressed), "{name}");
    }
}

// The direction is process-wide: this relies on nextest running each test in
// its own process.
#[test]
fn a_right_to_left_interface_puts_the_current_page_mark_on_the_right() {
    use lt_i18n::UiDirection;

    let mut app = TestApp::new();
    let (mut window, _, _) = open(&mut app, 20, 900.0);
    window.simulate_keystrokes("p");
    let mark = |window: &mut TestAppWindow<ReaderView>| {
        window.draw();
        let indicator = window.read(|view, _| RowColors::new(&view.appearance.theme).indicator);
        let (center, scale) = window.update(|view, window, _| {
            let bounds = view.page_list.scroll.0.borrow().base_handle.bounds();
            (bounds.center().x, window.scale_factor())
        });
        let quads = window.update(|_, window, _| window.painted_quads());
        let bar = quads
            .iter()
            .find(|quad| {
                quad.background.as_solid() == Some(indicator)
                    && quad.bounds.size.width == px(3.0).scale(scale)
            })
            .expect("the current row paints its indicator");
        bar.bounds.origin.x > center.scale(scale)
    };
    assert!(
        !mark(&mut window),
        "left to right, the mark leads on the left"
    );
    window.update(|_, _, cx| {
        assert!(crate::i18n::set_ui_direction(
            Some(UiDirection::RightToLeft),
            cx
        ));
    });
    assert!(
        mark(&mut window),
        "right to left, the mark leads on the right"
    );
}

#[derive(Clone)]
struct OutlinedListing {
    generation: PageGeneration,
    order: PageOrder,
    outline: Arc<[lt_core::page_order::OutlineItem]>,
}

impl PageListing for OutlinedListing {
    fn order(&self) -> &PageOrder {
        &self.order
    }

    fn label(&self, handle: PageHandle) -> Option<Cow<'_, str>> {
        let slot = self.generation.slot(handle)?;
        Some(Cow::Owned(format!("{:03}.png", slot + 1)))
    }

    fn outline(&self) -> &[lt_core::page_order::OutlineItem] {
        &self.outline
    }
}

struct OutlinedLoader {
    listing: OutlinedListing,
}

impl PageLoader for OutlinedLoader {
    fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
        let handle = self.listing.order.request(index).unwrap().handle();
        let slot = self.listing.generation.slot(handle).unwrap();
        let mut loaded = page(slot);
        loaded.name = format!("{:03}.png", slot + 1);
        Ok(loaded)
    }

    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.listing.clone()))
    }
}

fn open_outlined(
    app: &mut TestApp,
    count: u32,
    outline: Vec<lt_core::page_order::OutlineItem>,
    generation: PageGeneration,
) -> TestAppWindow<ReaderView> {
    let listing = OutlinedListing {
        generation,
        order: PageOrder::new(generation, (0..count).collect()),
        outline: Arc::from(outline),
    };
    let loader = OutlinedLoader { listing };
    app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(900.0), px(400.0)),
            ))),
            ..WindowOptions::default()
        },
        |window, cx| {
            ReaderView::with_loader(
                "Outlined PDF fixture".into(),
                ReaderOptions::default(),
                move || Ok((usize::try_from(count).unwrap().try_into().unwrap(), loader)),
                window,
                cx,
            )
        },
    )
}

#[test]
fn page_list_outline_lists_bookmarks_jumps_to_pages_and_ignores_unlinked_headers() {
    use lt_core::page_order::OutlineItem;

    let mut app = TestApp::new();
    let generation = PageGeneration::fresh();
    let outline = vec![
        OutlineItem {
            title: "Front matter".into(),
            depth: 0,
            page: None,
        },
        OutlineItem {
            title: "Chapter 1\nIntro".into(),
            depth: 0,
            page: Some(generation.handle(0)),
        },
        OutlineItem {
            title: "Section 1.1".into(),
            depth: 1,
            page: Some(generation.handle(2)),
        },
        OutlineItem {
            title: "Chapter 2".into(),
            depth: 0,
            page: Some(generation.handle(5)),
        },
        OutlineItem {
            title: "External link".into(),
            depth: 1,
            page: None,
        },
    ];
    let mut window = open_outlined(&mut app, 10, outline, generation);

    // Open page list, switch to Outline with Right arrow.
    window.simulate_keystroke("p");
    window.draw();
    window.read(|view, _| {
        assert!(view.page_list.open);
        assert_eq!(view.page_list.tab, PageListTab::Pages);
        assert_eq!(view.page_list.active_outline, Some(1));
    });

    window.simulate_keystroke("right");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.page_list.tab, PageListTab::Outline);
        assert_eq!(view.page_list.outline_cursor, 1);
    });

    // Moving up to the unlinked Front matter header and pressing Enter is a safe no-op.
    window.simulate_keystrokes("up enter");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.page_list.outline_cursor, 0);
        assert_eq!(indices(view), [0]);
    });

    // Move down to Chapter 2 (outline index 3 -> page 5) and activate it.
    window.simulate_keystrokes("down down down enter");
    window.draw();
    window.read(|view, _| {
        assert_eq!(indices(view), [5]);
        assert_eq!(view.page_list.selected, 5);
        assert_eq!(view.page_list.active_outline, Some(3));
    });

    // Returning focus to the page list keeps outline mode and reveals active_outline (not page index).
    window.simulate_keystrokes("f6 f6");
    window.draw();
    window.update(|view, window, _| {
        assert!(view.page_list.focus.is_focused(window));
        assert_eq!(view.page_list.tab, PageListTab::Outline);
        assert_eq!(view.page_list.outline_cursor, 3);
    });

    // Home/End/PageUp/PageDown and Left arrow back to Pages tab.
    window.simulate_keystrokes("end pageup pagedown home left");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.page_list.tab, PageListTab::Pages);
        assert_eq!(view.page_list.cursor, 5);
    });

    // Switching to a book without an outline resets tab to Pages and clears active_outline.
    let plain_gen = PageGeneration::fresh();
    let plain: Arc<dyn PageListing> = Arc::new(OutlinedListing {
        generation: plain_gen,
        order: PageOrder::new(plain_gen, (0..3).collect()),
        outline: Arc::from([]),
    });
    window.update(|view, _, _| {
        view.page_list.select_tab(PageListTab::Outline);
        view.page_list.follow(Some(plain), 1);
        assert_eq!(view.page_list.tab, PageListTab::Pages);
        assert_eq!(view.page_list.active_outline, None);
        assert_eq!(view.page_list.outline_cursor, 0);
    });
}

#[test]
fn page_list_outline_handles_twenty_thousand_entries_and_rtl_layout() {
    use lt_core::page_order::OutlineItem;
    use lt_i18n::UiDirection;

    let mut app = TestApp::new();
    let generation = PageGeneration::fresh();
    let outline: Vec<_> = (0..20_000_u32)
        .map(|i| OutlineItem {
            title: format!("Section {i}"),
            depth: u8::try_from(i % 10).unwrap(),
            page: Some(generation.handle(i)),
        })
        .collect();
    let mut window = open_outlined(&mut app, 20_000, outline, generation);

    window.simulate_keystroke("p");
    window.simulate_keystroke("right");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.page_list.tab, PageListTab::Outline);
        assert_eq!(view.page_list.active_outline, Some(0));
    });

    // Switch to RTL and verify outline renders cleanly with mirrored indicator and Left selects Outline.
    window.update(|_, _, cx| {
        assert!(crate::i18n::set_ui_direction(
            Some(UiDirection::RightToLeft),
            cx
        ));
    });
    window.draw();
    window.simulate_keystroke("right");
    window.read(|view, _| assert_eq!(view.page_list.tab, PageListTab::Pages));
    window.simulate_keystroke("left");
    window.draw();
    window.read(|view, _| assert_eq!(view.page_list.tab, PageListTab::Outline));
    window.update(|_, _, cx| {
        let _ = crate::i18n::set_ui_direction(None, cx);
    });
}

#[test]
fn page_list_outline_accessibility_clicks_non_monotonic_and_empty_titles() {
    use gpui_kit::{Modifiers, MouseDownEvent, MouseUpEvent, PlatformInput, Role};
    use lt_core::page_order::OutlineItem;

    use crate::reader::accessibility::tree::AccessKitApp;

    let mut app = AccessKitApp::new();
    let generation = PageGeneration::fresh();
    let outline = vec![
        OutlineItem {
            title: "   \n\t ".into(),
            depth: 0,
            page: None,
        },
        OutlineItem {
            title: "Chapter 2 (later page first)".into(),
            depth: 0,
            page: Some(generation.handle(5)),
        },
        OutlineItem {
            title: "   ".into(),
            depth: 1,
            page: Some(generation.handle(3)),
        },
        OutlineItem {
            title: "Prologue (earlier page later)".into(),
            depth: 0,
            page: Some(generation.handle(1)),
        },
        OutlineItem {
            title: "Nested heading".into(),
            depth: 2,
            page: None,
        },
    ];
    let listing = OutlinedListing {
        generation,
        order: PageOrder::new(generation, (0..8).collect()),
        outline: Arc::from(outline),
    };
    let loader = OutlinedLoader { listing };
    let window = app.open(|window, cx| {
        ReaderView::with_loader(
            "Outlined a11y PDF".into(),
            ReaderOptions::default(),
            move || Ok((8_usize.try_into().unwrap(), loader)),
            window,
            cx,
        )
    });

    // Open PageList and click the Outline tab button.
    app.update_window(window, |view, window, cx| {
        let toggle = CommandId::TogglePageList
            .spec()
            .invocation(Some(Argument::Toggle(ToggleMode::On)))
            .unwrap();
        assert!(view.dispatch_registered(toggle, window, cx));
    });
    app.click(window, Role::Button, "Outline (5)");
    let tree = app.tree(window);
    assert_eq!(tree.names(Role::ListBox), ["Outline"]);
    let options: Vec<_> = tree
        .0
        .iter()
        .filter(|node| node.role == Role::ListBoxOption)
        .collect();
    assert_eq!(options.len(), 5);
    assert!(
        options
            .iter()
            .all(|node| node.name.as_deref().is_some_and(|name| !name.is_empty())),
        "every outline option must have a non-empty accessible name: {options:?}"
    );
    assert_eq!(options[0].name.as_deref(), Some("Untitled"));
    assert_eq!(options[0].description.as_deref(), Some("Heading"));
    assert_eq!(options[0].selected, None);
    assert!(!options[0].clickable);
    assert_eq!(options[2].name.as_deref(), Some("Page 4"));
    assert_eq!(options[2].description.as_deref(), Some("Level 2"));
    assert_eq!(options[2].selected, Some(false));
    assert!(options[2].clickable);
    assert_eq!(options[4].description.as_deref(), Some("Heading, level 3"));
    assert_eq!(tree.focused().name.as_deref(), Some("Untitled"));

    // Pointer-click the linked option at its AccessKit bounds to jump to page 4.
    app.click(window, Role::ListBoxOption, "Page 4");
    app.update_window(window, |view, _, _| {
        assert_eq!(indices(view), [3]);
        // Non-monotonic outline: both Prologue (page 1) and Page 4 (page 3) <= 3; Page 4 is closest.
        assert_eq!(view.page_list.active_outline, Some(2));
    });

    // Pointer-click the Prologue row using its recorded AccessKit bounds -> jumps to page 2 (index 1).
    let click_bounds = |app: &mut AccessKitApp, role: Role, name: &str| {
        let tree = app.tree(window);
        let bounds = tree
            .0
            .iter()
            .find(|node| node.role == role && node.name.as_deref() == Some(name))
            .and_then(|node| node.bounds)
            .expect("target node has bounds");
        #[expect(
            clippy::cast_possible_truncation,
            reason = "test window bounds fit f32"
        )]
        let center = point(
            px(((bounds.x0 + bounds.x1) * 0.5) as f32),
            px(((bounds.y0 + bounds.y1) * 0.5) as f32),
        );
        app.input(
            window,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: center,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
        );
        app.input(
            window,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: center,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        );
    };
    click_bounds(
        &mut app,
        Role::ListBoxOption,
        "Prologue (earlier page later), page 2",
    );
    app.update_window(window, |view, _, _| {
        assert_eq!(indices(view), [1]);
        assert_eq!(view.page_list.active_outline, Some(3));
    });

    // Pointer-clicking an unlinked heading leaves the current page unchanged.
    click_bounds(&mut app, Role::ListBoxOption, "Untitled");
    app.update_window(window, |view, _, _| {
        assert_eq!(indices(view), [1]);
    });

    // Pointer-clicking the Pages tab button switches back to Pages.
    let pages_tab = crate::i18n::PAGES.shared();
    click_bounds(&mut app, Role::Button, pages_tab.as_ref());
    app.update_window(window, |view, _, _| {
        assert_eq!(view.page_list.tab, PageListTab::Pages);
    });

    // An all-unlinked outline keeps active_outline = None and reveals index 0 on follow().
    let unlinked_gen = PageGeneration::fresh();
    let unlinked: Arc<dyn PageListing> = Arc::new(OutlinedListing {
        generation: unlinked_gen,
        order: PageOrder::new(unlinked_gen, (0..3).collect()),
        outline: Arc::from([OutlineItem {
            title: "Section header only".into(),
            depth: 0,
            page: None,
        }]),
    });
    app.update_window(window, |view, _, _| {
        view.page_list.follow(Some(unlinked), 1);
        assert_eq!(view.page_list.active_outline, None);
        assert_eq!(view.page_list.outline_cursor, 0);
    });
}
