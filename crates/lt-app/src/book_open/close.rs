//! `app.close` (`CloseApplication`): leaves the program in an orderly way.
//!
//! NeeView closes its main window, which saves the book where it stands. A
//! page turn may still be being prepared when the command arrives, and the
//! position the reader reports is that of the page that settled. So the close
//! waits, a little, for every reader window to settle, and then writes the
//! reading memory before the program quits. Quitting does the same through
//! the application's quit hook, which stays as the path for a window closed
//! by its title bar.

use std::time::Duration;

use gpui_kit::{App, AsyncApp};

use super::{ReaderLaunch, ReaderWindow};

/// How often a close looks again at the windows it waits for.
const POLL: Duration = Duration::from_millis(20);

/// The longest a close waits for a page turn that never settles, such as one
/// whose page cannot be read. The position written is then the last that
/// settled.
const SETTLE_LIMIT: Duration = Duration::from_secs(3);

impl ReaderLaunch {
    /// Runs `app.close`: waits for the readers to settle, writes the
    /// reading memory and quits.
    pub(super) fn close_application(&self, cx: &mut App) {
        for handle in cx.windows() {
            if let Some(window) = ReaderWindow::from_window(handle, cx) {
                let _ = window.update(cx, |reader, window, cx| {
                    if let Some(base_scale) = reader.commit_active_drag(window, cx) {
                        crate::adjacent::ActiveBooks::set_base_scale(
                            window.window_handle().window_id(),
                            base_scale,
                            cx,
                        );
                    }
                });
            }
        }
        let library = self.library.clone();
        cx.spawn(async move |cx| {
            let mut waited = Duration::ZERO;
            while waited < SETTLE_LIMIT && !settled(cx) {
                cx.background_executor().timer(POLL).await;
                waited += POLL;
            }
            cx.update(crate::reader_window::finish_workspace).await;
            cx.update(|cx| {
                if let Some(library) = library {
                    library.flush();
                }
                cx.quit();
            });
        })
        .detach();
    }
}

/// Whether every reader window has answered the page commands it was given.
fn settled(cx: &AsyncApp) -> bool {
    cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|handle| ReaderWindow::from_window(handle, cx))
            .all(|window| window.read(cx).map_or(true, |reader| reader.settled()))
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};
    use lt_catalog::{journal::JournalConfig, store::SavedOccurrence};
    use lt_command::{CommandId, Invocation};

    use super::*;
    use crate::remember::Library;

    fn invocation(id: CommandId) -> Invocation {
        id.spec().invocation(None).unwrap()
    }

    #[test]
    fn opening_regression_close_flushes_the_last_position_in_an_unchanged_strip() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite3");
        let book = directory.path().join("strip");
        std::fs::create_dir(&book).unwrap();
        for index in 1..=3 {
            image::RgbaImage::from_pixel(800, 20, image::Rgba([40, 80, 120, 255]))
                .save(book.join(format!("{index}.png")))
                .unwrap();
        }
        let args = crate::arguments()
            .try_get_matches_from(["lt-app".as_ref(), book.as_os_str()])
            .unwrap();
        let mut launch = ReaderLaunch::from_args(&args).unwrap();
        launch.settings.strip.is_panorama = true;
        launch.settings.strip.orientation = lt_core::strip::StripOrientation::Vertical;
        launch.settings.strip.gap = 0.0;
        let hour = Duration::from_secs(3600);
        launch.library = Library::open_with(
            &library,
            JournalConfig {
                quiet: hour,
                ceiling: hour,
                save_history: true,
            },
        );
        let journal = launch.library().unwrap().handle();
        let mut app = TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            crate::open_window(book.clone(), launch.clone(), cx).unwrap()
        });
        app.update_window(window.into(), |_, window, _| {
            window.activate_window();
        })
        .unwrap();
        for _ in 0..10_000 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
            let ready = window
                .update(&mut app, |reader, _, _| {
                    reader.strip_resident_count() == 3 && reader.settled()
                })
                .unwrap();
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let commits = journal.commits();
        window
            .update(&mut app, |reader, window, cx| {
                assert_eq!(
                    reader.strip_resident_count(),
                    3,
                    "extent: {}, visible: {:?}, status: {:?}, settled: {}",
                    reader.strip_total_extent(),
                    reader.strip_visible_indices(),
                    reader.status_message(),
                    reader.settled()
                );
                assert_eq!(reader.strip_active_page(), 0);
                assert_eq!(reader.strip_visible_indices(), [0, 1, 2]);
                assert!(reader.settled());
                for number in [2, 3] {
                    let jump = CommandId::JumpPage
                        .spec()
                        .invocation(Some(lt_command::Argument::PageNumber(number)))
                        .unwrap();
                    assert!(reader.dispatch_registered(jump, window, cx));
                }
                assert_eq!(reader.strip_active_page(), 2);
                assert!(reader.strip_scroll_offset().abs() < f64::EPSILON);
                assert!(
                    !reader.settled(),
                    "the final strip position needs an answer"
                );
                assert!(reader.dispatch_registered(
                    invocation(CommandId::CloseApplication),
                    window,
                    cx,
                ));
            })
            .unwrap();
        for _ in 0..10_000 {
            app.run_until_parked();
            app.executor().advance_clock(POLL);
            if journal.commits() > commits {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(journal.commits() > commits, "the close wrote the memory");
        assert_eq!(journal.failed_writes(), 0);
        let reader = Library::open(&library, true).unwrap();
        let memory = reader.recall(&book).unwrap();
        assert_eq!(memory.setting.page, "3.png");
        assert!(matches!(memory.occurrence, Some(SavedOccurrence::Exact(_))));
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn close_command_flushes_the_readers_current_position() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite3");
        let book = directory.path().join("sample.cbz");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz"),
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
        let mut launch = ReaderLaunch::from_args(&args).unwrap();
        // Nothing waiting is written before the close writes it.
        let hour = Duration::from_secs(3600);
        drop(launch.library.take());
        launch.library = Library::open_with(
            &library,
            JournalConfig {
                quiet: hour,
                ceiling: hour,
                save_history: true,
            },
        );
        let journal = launch.library().unwrap().handle();
        let mut app = TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            crate::open_window(book.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), &app);
        // Wait for the first page, so the turn below is a pending one.
        for _ in 0..10_000 {
            app.run_until_parked();
            if visual
                .window_title()
                .is_some_and(|title| title.ends_with(" — page 10.png"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let title = visual.window_title().unwrap();
        assert!(title.ends_with(" — page 10.png"), "{title}");
        let commits = journal.commits();
        // The turn and the close arrive together: the page is still being
        // prepared when the registered command reaches the application.
        window
            .update(&mut app, |reader, window, cx| {
                let next = invocation(CommandId::NextPage);
                assert!(reader.dispatch_registered(next, window, cx));
                assert!(!reader.settled(), "the turn is still pending");
                let close = invocation(CommandId::CloseApplication);
                assert!(reader.dispatch_registered(close, window, cx));
            })
            .unwrap();
        // The memory waits out an hour, so only the close can write it.
        for _ in 0..10_000 {
            app.run_until_parked();
            app.executor().advance_clock(POLL);
            if journal.commits() > commits {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(journal.commits() > commits, "the close wrote the memory");
        assert_eq!(journal.failed_writes(), 0);
        // Another process reading the library sees the page that settled.
        let reader = Library::open(&library, true).unwrap();
        let memory = reader.recall(&book).unwrap();
        assert_eq!(memory.setting.page, "chapter/page 2.PNG");
        assert!(matches!(memory.occurrence, Some(SavedOccurrence::Exact(_))));
        app.update(|cx| cx.shutdown());
    }
}
