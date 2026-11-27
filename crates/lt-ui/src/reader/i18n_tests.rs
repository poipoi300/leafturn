//! Switching the interface language and direction in an open reader.

use gpui_kit::{Element as _, FlexDirection, TestApp, TestAppWindow, px};
use lt_command::CommandId;
use lt_core::book_setting::ReadOrder;
use lt_i18n::{Language, UiDirection};

use super::tests::page;
use super::*;
use crate::i18n;

const PAGES: usize = 3;

fn open(app: &mut TestApp) -> TestAppWindow<ReaderView> {
    app.update(|cx| cx.set_reduce_motion(true));
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Languages".into(),
            ReaderOptions::default(),
            || Ok((PAGES.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    for _ in 0..3 {
        app.run_until_parked();
        window.draw();
    }
    window
}

/// The palette's first row for `query`, typed into a freshly opened palette.
fn first_row(window: &mut TestAppWindow<ReaderView>, query: &str) -> PaletteRow {
    if window.read(|view, _| view.palette_open()) {
        window.simulate_keystroke("escape");
    }
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input(query);
    window.draw();
    window.read(|view, _| view.palette_rows().0.first().cloned().expect("a match"))
}

fn label(element: impl IntoElement) -> String {
    let element = element.into_element();
    let mut node = Default::default();
    element.write_a11y_info(&mut node);
    node.label().unwrap_or_default().to_owned()
}

fn toolbar_direction(window: &mut TestAppWindow<ReaderView>) -> Option<FlexDirection> {
    window.update(|view, _, cx| {
        let mut toolbar = view
            .appearance
            .toolbar("Book", "1 / 3", px(900.0), None, cx);
        toolbar.style().flex_direction
    })
}

// The interface language is process-wide: this relies on nextest running
// each test in its own process.
#[test]
fn switching_language_relabels_the_open_reader_and_direction_mirrors_only_the_chrome() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    assert_eq!(first_row(&mut window, "next page").title(), "Next page");
    assert_eq!(
        window.update(|view, _, cx| label(view.settings_button(cx))),
        "Settings"
    );

    window.update(|_, _, cx| assert!(i18n::set_ui_language(Language::Japanese, cx)));
    window.draw();
    // The open palette relabels its rows on the next frame.
    window.read(|view, _| {
        assert_eq!(view.palette_rows().0[0].title(), "次のページに進む");
    });
    // A Japanese title, Leafturn's English title and NeeView's name all find it.
    for query in ["次のページに進む", "next page", "NextPage"] {
        let row = first_row(&mut window, query);
        assert_eq!(row.id, CommandId::NextPage, "{query}");
        assert_eq!(row.title(), "次のページに進む");
    }
    // So does NeeView's English display name, which Leafturn's title is not.
    let close = first_row(&mut window, "Exit application");
    assert_eq!(close.id, CommandId::CloseApplication);
    assert_eq!(close.title(), "アプリを終了する");
    let previous = first_row(&mut window, "PrevPage");
    assert_eq!(previous.id, CommandId::PreviousPage);
    assert_eq!(previous.alias, Some("PrevPage"));
    assert_eq!(previous.title(), "前のページに戻る");
    // Leafturn's own commands keep their English titles.
    let left = first_row(&mut window, "turn left");
    assert_eq!(left.id, CommandId::PageLeft);
    assert_eq!(left.title(), "Turn left");
    window.simulate_keystroke("escape");
    window.update(|view, _, cx| {
        assert_eq!(label(view.settings_button(cx)), "設定");
        let names: Vec<String> = (0..3)
            .map(|index| label(view.appearance.segment(index, cx)))
            .collect();
        assert_eq!(names, ["System theme", "ライト", "ダーク"]);
        assert_eq!(view.appearance.tooltip(theme::Choice::Dark), "ダーク");
    });

    // The book reads right to left; the Japanese chrome still runs left to right.
    assert_eq!(
        window.read(|view, _| view.transforms.book.read_order),
        ReadOrder::RightToLeft
    );
    assert_eq!(toolbar_direction(&mut window), None);
    window.update(|_, _, cx| {
        assert!(i18n::set_ui_direction(Some(UiDirection::RightToLeft), cx));
    });
    window.draw();
    assert_eq!(
        toolbar_direction(&mut window),
        Some(FlexDirection::RowReverse)
    );
    // Mirroring the chrome leaves the book's reading order alone.
    assert_eq!(
        window.read(|view, _| view.transforms.book.read_order),
        ReadOrder::RightToLeft
    );

    window.update(|_, _, cx| {
        assert!(i18n::set_ui_direction(None, cx));
        assert!(i18n::set_ui_language(Language::English, cx));
    });
    window.draw();
    assert_eq!(toolbar_direction(&mut window), None);
    assert_eq!(
        window.update(|view, _, cx| label(view.settings_button(cx))),
        "Settings"
    );
}

// The interface language is process-wide: this relies on nextest running
// each test in its own process.
#[test]
fn an_open_palette_follows_a_language_switch() {
    let mut app = TestApp::new();
    let mut window = open(&mut app);
    window.simulate_keystroke("ctrl-shift-p");
    window.simulate_input("次のページ");
    window.draw();
    assert_eq!(
        window.read(|view, _| view.palette_heading()),
        Some("Command palette")
    );
    let first = |window: &TestAppWindow<ReaderView>| {
        window.read(|view, _| view.palette_rows().0.first().map(|row| row.id))
    };
    assert_ne!(first(&window), Some(CommandId::NextPage));

    // The typed query ranks again by the Japanese names on the next frame.
    window.update(|_, _, cx| assert!(i18n::set_ui_language(Language::Japanese, cx)));
    window.draw();
    assert_eq!(first(&window), Some(CommandId::NextPage));

    // A command's value prompt is headed by its Japanese title.
    window.simulate_keystroke("escape");
    let jump = first_row(&mut window, "JumpPage");
    assert_eq!(jump.id, CommandId::JumpPage);
    window.simulate_keystroke("enter");
    window.draw();
    window.read(|view, _| {
        assert_eq!(
            view.palette_prompt().map(|(id, ..)| id),
            Some(CommandId::JumpPage)
        );
        assert_eq!(view.palette_heading(), Some("指定ページに移動"));
    });
    window.update(|_, _, cx| assert!(i18n::set_ui_language(Language::English, cx)));
    window.draw();
    assert_eq!(
        window.read(|view, _| view.palette_heading()),
        Some("Jump to page")
    );
}
