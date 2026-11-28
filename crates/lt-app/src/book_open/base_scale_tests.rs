//! A base scale a drag settled on is what the library remembers of the book,
//! even when the book is reopened before the outgoing reader's loader has
//! heard of it. The loader is a task that runs only when the app parks, so a
//! test that does not park between the drag and the reopening is the case of
//! a loader that is slow.

use std::time::Duration;

use gpui_kit::{
    AppContext as _, InputEvent as _, Modifiers, MouseButton, TestAppContext, VisualTestContext,
    point, px,
};
use lt_core::book_setting::SelectMode;
use lt_input::{DragActionId, DragKeymap};
use lt_ui::reader::ReaderView;

use super::ReaderLaunch;

fn alt() -> Modifiers {
    Modifiers {
        alt: true,
        ..Modifiers::default()
    }
}

fn wait_for(
    app: &mut TestAppContext,
    window: gpui_kit::WindowHandle<ReaderView>,
    mut until: impl FnMut() -> bool,
) {
    for _ in 0..10_000 {
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
        if until() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the reader did not settle");
}

/// Drags the base scale from 1 to 2 in a book opened under `RestoreOrDefault`
/// while its loader is held up, reopens the book at once, and returns the base
/// scale it opens at. `escape` puts the drag back instead of finishing it.
fn reopened_after_a_drag(escape: bool) -> f64 {
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("library.sqlite3");
    let book = directory.path().join("sample.cbz");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kill-test/sample.cbz"),
        &book,
    )
    .unwrap();
    let args = crate::arguments()
        .try_get_matches_from([
            "lt-app".as_ref(),
            "--library".as_ref(),
            library.as_os_str(),
            book.as_os_str(),
        ])
        .unwrap();
    let launch = ReaderLaunch::from_args(&args).unwrap();
    assert_eq!(
        launch.settings.book_policy.base_scale,
        SelectMode::RestoreOrDefault
    );
    let books = launch.library().unwrap();
    let root = book.canonicalize().unwrap();
    let mut app = TestAppContext::single();
    let window = app.update(|cx| {
        launch.bind_open(cx);
        crate::open_window(book.clone(), launch.clone(), cx).unwrap()
    });
    app.update_window(window.into(), |_, window, _| window.activate_window())
        .unwrap();
    let mut keys = DragKeymap::new();
    keys.bind(
        DragActionId::BaseScaleSlider,
        "Alt+MiddleButton".parse().unwrap(),
    );
    window
        .update(&mut app, |reader, window, cx| {
            reader.set_drag_keymap(keys, window, cx)
        })
        .unwrap();
    // The first frame settled, so the loader has reported where it stands.
    wait_for(&mut app, window, || books.recall(&root).is_some());
    assert_eq!(books.recall(&root).unwrap().setting.base_scale, 1.0);

    let mut visual = VisualTestContext::from_window(window.into(), &app);
    let from = point(px(300.0), px(300.0));
    visual.simulate_mouse_down(from, MouseButton::Middle, alt());
    visual.simulate_mouse_move(point(px(400.0), px(300.0)), MouseButton::Middle, alt());
    let dragged = window
        .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
        .unwrap();
    assert_eq!(dragged, 2.0, "the drag is under way");
    if escape {
        app.simulate_keystrokes(window.into(), "escape");
    }
    // The release is delivered without parking the app. The loader is a
    // task that runs only when the app parks, so it has not heard of the
    // drag when the window is asked to reopen the book, as when it is slow.
    let release = gpui_kit::MouseUpEvent {
        position: point(px(400.0), px(300.0)),
        button: MouseButton::Middle,
        modifiers: alt(),
        click_count: 1,
    };
    app.update_window(window.into(), |_, window, cx| {
        window.dispatch_event(release.to_platform_input(), cx);
    })
    .unwrap();
    let recalled = books.recall(&root).unwrap().setting.base_scale;
    assert_eq!(
        recalled,
        if escape { 1.0 } else { 2.0 },
        "the library has it before the loader can say"
    );
    app.update(|cx| launch.clone().replace(book.clone(), window, cx).unwrap());
    wait_for(&mut app, window, || {
        visual
            .window_title()
            .is_some_and(|title| title.contains(" — page "))
    });
    let opened = window
        .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
        .unwrap();
    app.update(|cx| cx.shutdown());
    opened
}

#[test]
fn a_finished_base_scale_drag_is_recalled_by_an_immediate_reopen() {
    assert_eq!(reopened_after_a_drag(false), 2.0);
}

#[test]
fn a_base_scale_drag_that_escape_put_back_is_not() {
    assert_eq!(reopened_after_a_drag(true), 1.0);
}

#[test]
fn reloading_while_a_base_scale_drag_is_held_keeps_the_dragged_scale() {
    for via_command in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite3");
        let book = directory.path().join("sample.cbz");
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/kill-test/sample.cbz"),
            &book,
        )
        .unwrap();
        let args = crate::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--library".as_ref(),
                library.as_os_str(),
                book.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        assert_eq!(
            launch.settings.book_policy.base_scale,
            SelectMode::RestoreOrDefault
        );
        let books = launch.library().unwrap();
        let root = book.canonicalize().unwrap();
        let mut app = TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            crate::open_window(book.clone(), launch.clone(), cx).unwrap()
        });
        app.update_window(window.into(), |_, window, _| window.activate_window())
            .unwrap();
        let mut keys = DragKeymap::new();
        keys.bind(
            DragActionId::BaseScaleSlider,
            "Alt+MiddleButton".parse().unwrap(),
        );
        window
            .update(&mut app, |reader, window, cx| {
                reader.set_drag_keymap(keys, window, cx)
            })
            .unwrap();
        wait_for(&mut app, window, || books.recall(&root).is_some());
        assert_eq!(books.recall(&root).unwrap().setting.base_scale, 1.0);

        let mut visual = VisualTestContext::from_window(window.into(), &app);
        let from = point(px(300.0), px(300.0));
        visual.simulate_mouse_down(from, MouseButton::Middle, alt());
        visual.simulate_mouse_move(point(px(400.0), px(300.0)), MouseButton::Middle, alt());
        let dragged = window
            .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
            .unwrap();
        assert_eq!(dragged, 2.0, "the drag is still held");

        // Trigger reload or direct replacement without releasing the drag button.
        if via_command {
            let reload = lt_command::CommandId::ReloadBook
                .spec()
                .invocation(None)
                .unwrap();
            let ran = window
                .update(&mut app, |reader, window, cx| {
                    reader.dispatch_registered(reload, window, cx)
                })
                .unwrap();
            assert!(ran, "book.reload ran through the hosted command path");
            // `dispatch_hosted` defers execution to the next app pass.
            app.run_until_parked();
        } else {
            app.update(|cx| launch.clone().replace(book.clone(), window, cx).unwrap());
        }
        assert_eq!(
            books.recall(&root).unwrap().setting.base_scale,
            2.0,
            "the journal recorded the held drag before replacement (via_command={via_command})"
        );
        wait_for(&mut app, window, || {
            visual
                .window_title()
                .is_some_and(|title| title.contains(" — page "))
        });
        let opened = window
            .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
            .unwrap();
        app.update(|cx| cx.shutdown());
        assert_eq!(
            opened, 2.0,
            "the reloaded book keeps the held base scale (via_command={via_command})"
        );
    }
}

#[test]
fn replacing_before_the_first_frame_keeps_the_recalled_base_scale() {
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("library.sqlite3");
    let book = directory.path().join("sample.cbz");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kill-test/sample.cbz"),
        &book,
    )
    .unwrap();
    let args = crate::arguments()
        .try_get_matches_from([
            "lt-app".as_ref(),
            "--library".as_ref(),
            library.as_os_str(),
            book.as_os_str(),
        ])
        .unwrap();
    let launch = ReaderLaunch::from_args(&args).unwrap();
    let books = launch.library().unwrap();
    let root = book.canonicalize().unwrap();

    // First session: commit base_scale 2.0 into the library.
    let mut app = TestAppContext::single();
    let window = app.update(|cx| {
        launch.bind_open(cx);
        crate::open_window(book.clone(), launch.clone(), cx).unwrap()
    });
    app.update_window(window.into(), |_, window, _| window.activate_window())
        .unwrap();
    let mut keys = DragKeymap::new();
    keys.bind(
        DragActionId::BaseScaleSlider,
        "Alt+MiddleButton".parse().unwrap(),
    );
    window
        .update(&mut app, |reader, window, cx| {
            reader.set_drag_keymap(keys, window, cx)
        })
        .unwrap();
    wait_for(&mut app, window, || books.recall(&root).is_some());
    let mut visual = VisualTestContext::from_window(window.into(), &app);
    visual.simulate_mouse_down(point(px(300.0), px(300.0)), MouseButton::Middle, alt());
    visual.simulate_mouse_move(point(px(400.0), px(300.0)), MouseButton::Middle, alt());
    visual.simulate_mouse_up(point(px(400.0), px(300.0)), MouseButton::Middle, alt());
    assert_eq!(books.recall(&root).unwrap().setting.base_scale, 2.0);

    // Second open: simulate the exact window between the loader journaling the
    // recalled 2.0 (scheduled.rs) and the first frame reaching ReaderView
    // (whose book_setting is still the default 1.0).
    let window2 = app.update(|cx| crate::open_window(book.clone(), launch.clone(), cx).unwrap());
    app.update(|cx| {
        crate::adjacent::ActiveBooks::seed_reading_from(
            window.window_id(),
            window2.window_id(),
            cx,
        );
    });
    let before_frame = window2
        .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
        .unwrap();
    assert_eq!(
        before_frame, 1.0,
        "reader has not yet applied the first frame"
    );
    app.update(|cx| launch.clone().replace(book.clone(), window2, cx).unwrap());
    assert_eq!(
        books.recall(&root).unwrap().setting.base_scale,
        2.0,
        "replacing before the first frame did not overwrite recalled 2.0 with 1.0"
    );
    let mut visual2 = VisualTestContext::from_window(window2.into(), &app);
    wait_for(&mut app, window2, || {
        visual2
            .window_title()
            .is_some_and(|title| title.contains(" — page "))
    });
    let opened = window2
        .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
        .unwrap();
    app.update(|cx| cx.shutdown());
    assert_eq!(opened, 2.0);
}

#[test]
fn next_book_at_the_last_book_does_not_commit_a_held_base_scale_drag() {
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("library.sqlite3");
    let book = directory.path().join("sample.cbz");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kill-test/sample.cbz"),
        &book,
    )
    .unwrap();
    let args = crate::arguments()
        .try_get_matches_from([
            "lt-app".as_ref(),
            "--library".as_ref(),
            library.as_os_str(),
            book.as_os_str(),
        ])
        .unwrap();
    let launch = ReaderLaunch::from_args(&args).unwrap();
    let books = launch.library().unwrap();
    let root = book.canonicalize().unwrap();
    let mut app = TestAppContext::single();
    let window = app.update(|cx| {
        launch.bind_open(cx);
        crate::open_window(book.clone(), launch.clone(), cx).unwrap()
    });
    app.update_window(window.into(), |_, window, _| window.activate_window())
        .unwrap();
    let mut keys = DragKeymap::new();
    keys.bind(
        DragActionId::BaseScaleSlider,
        "Alt+MiddleButton".parse().unwrap(),
    );
    window
        .update(&mut app, |reader, window, cx| {
            reader.set_drag_keymap(keys, window, cx)
        })
        .unwrap();
    wait_for(&mut app, window, || books.recall(&root).is_some());

    let mut visual = VisualTestContext::from_window(window.into(), &app);
    visual.simulate_mouse_down(point(px(300.0), px(300.0)), MouseButton::Middle, alt());
    visual.simulate_mouse_move(point(px(400.0), px(300.0)), MouseButton::Middle, alt());
    assert_eq!(
        window
            .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
            .unwrap(),
        2.0
    );

    // Invoke NextBook when there is no next book: the reader stays open, so the
    // held drag stays active and Escape still restores 1.0.
    let next = lt_command::CommandId::NextBook
        .spec()
        .invocation(None)
        .unwrap();
    let ran = window
        .update(&mut app, |reader, window, cx| {
            reader.dispatch_registered(next, window, cx)
        })
        .unwrap();
    assert!(ran);
    app.run_until_parked();
    assert_eq!(
        window
            .update(&mut app, |reader, _, _| reader.active_drag_action())
            .unwrap(),
        Some(DragActionId::BaseScaleSlider),
        "no-op NextBook left the active drag alone"
    );
    app.simulate_keystrokes(window.into(), "escape");
    assert_eq!(
        window
            .update(&mut app, |reader, _, _| reader.book_setting().base_scale)
            .unwrap(),
        1.0,
        "Escape still restored the base scale"
    );
    assert_eq!(books.recall(&root).unwrap().setting.base_scale, 1.0);
    app.update(|cx| cx.shutdown());
}
