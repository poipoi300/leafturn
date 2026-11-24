//! The book and bookmark commands answer to the keys the shortcut editor
//! gives them, and to no fixed key of their own.

use std::path::Path;

use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext, WindowHandle};
use lt_command::{CommandId, Preset};
use lt_input::{Resolution, Trigger, editor::first_slot};
use lt_ui::reader::{ReaderView, settings::SettingsModel};

use super::{ReaderLaunch, tests::series};

fn trigger(text: &str) -> Trigger {
    text.parse().unwrap()
}

/// Moves `command` from every key it has to `new` through the editor the
/// settings window uses, which every open reader follows.
fn rebind(app: &mut TestAppContext, command: CommandId, new: &str) {
    let model = app.update(|cx| SettingsModel::global(cx).unwrap());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model
                .edit_shortcuts(
                    |editor| {
                        let slot = first_slot(command);
                        for old in editor.shortcut(slot).triggers {
                            editor.unbind(slot, old).unwrap();
                        }
                        editor
                            .bind(slot, trigger(new), Resolution::Refuse)
                            .map_err(|error| error.to_string())
                    },
                    cx,
                )
                .unwrap();
        });
    });
}

fn settle(app: &mut TestAppContext, window: WindowHandle<ReaderView>) {
    app.run_until_parked();
    app.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
}

fn press(app: &mut TestAppContext, window: WindowHandle<ReaderView>, keys: &str) {
    app.simulate_keystrokes(window.into(), keys);
    settle(app, window);
}

#[test]
fn rebound_book_next_and_bookmark_toggle_run_from_their_new_keys_only() {
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("library.sqlite");
    let series = series(directory.path());
    let (vol_2, vol_10) = (series.join("Vol 2.cbz"), series.join("Vol 10.cbz"));
    let args = crate::arguments()
        .try_get_matches_from([
            "lt-app".as_ref(),
            "--library".as_ref(),
            library.as_os_str(),
            vol_2.as_os_str(),
        ])
        .unwrap();
    let launch = ReaderLaunch::from_args(&args).unwrap();
    let books = launch.library().unwrap();
    let mut app = TestAppContext::single();
    let window = app.update(|cx| {
        launch.bind_open(cx);
        crate::open_window(vol_2.clone(), launch.clone(), cx).unwrap()
    });
    app.run_until_parked();
    app.update_window(window.into(), |_, window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let mut visual = VisualTestContext::from_window(window.into(), &app);
    let bookmarked = |path: &Path| books.is_bookmarked(&path.canonicalize().unwrap());
    assert!(visual.window_title().unwrap().contains("Vol 2.cbz"));

    // Out of the box the preset's keys run them.
    press(&mut app, window, "secondary-d");
    assert!(bookmarked(&vol_2));
    press(&mut app, window, "secondary-d");
    assert!(!bookmarked(&vol_2));

    rebind(&mut app, CommandId::NextBook, "Ctrl+J");
    rebind(&mut app, CommandId::BookmarkToggle, "Ctrl+B");

    // The old keys do nothing now.
    press(&mut app, window, "alt-pagedown");
    assert!(visual.window_title().unwrap().contains("Vol 2.cbz"));
    press(&mut app, window, "secondary-d");
    assert!(!bookmarked(&vol_2));

    // The new keys run the commands in the reader.
    press(&mut app, window, "ctrl-b");
    assert!(bookmarked(&vol_2));
    press(&mut app, window, "ctrl-j");
    assert!(visual.window_title().unwrap().contains("Vol 10.cbz"));
    press(&mut app, window, "ctrl-b");
    assert!(bookmarked(&vol_10));

    // A text field owns typing: with the palette open, the keys run nothing.
    press(&mut app, window, "ctrl-shift-p");
    press(&mut app, window, "ctrl-b");
    press(&mut app, window, "ctrl-j");
    assert!(bookmarked(&vol_10) && bookmarked(&vol_2));
    assert!(visual.window_title().unwrap().contains("Vol 10.cbz"));
    press(&mut app, window, "escape");
    app.update(|cx| cx.shutdown());
}

#[test]
fn every_default_shortcut_of_the_roster_reaches_a_dispatcher() {
    let host = super::palette::PaletteCommands(ReaderLaunch::default());
    let mut orphans = Vec::new();
    for preset in Preset::ALL {
        let keymap = lt_input::Keymap::preset(preset).unwrap();
        for slot in keymap.slots() {
            let runs = lt_ui::reader::ReaderView::runs(slot.command)
                || lt_ui::reader::CommandHost::runs(&host, slot.command);
            for assignment in keymap.default_assignments(slot) {
                let wins = keymap
                    .lookup(&assignment.trigger)
                    .is_some_and(|binding| binding.slot == slot);
                if wins && !runs {
                    orphans.push((preset, slot.command, assignment.trigger.to_string()));
                }
            }
        }
    }
    assert!(
        orphans.is_empty(),
        "default shortcuts the reader never runs: {orphans:?}"
    );
}
