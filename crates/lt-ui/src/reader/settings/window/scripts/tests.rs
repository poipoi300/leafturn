use gpui_kit::{Entity, KeyUpEvent, Keystroke, TestApp, TestAppWindow};
use lt_script::registry::Store;
use lt_settings::native::NativeSettings;

use super::super::{Section, SettingsWindow};
use crate::reader::scripts::test_profile::Profile;
use crate::reader::scripts::{ReviewState, ScriptsModel};
use crate::reader::settings::SettingsModel;
use crate::reader::{ReaderOptions, ReaderView, tests::page};

const SAY: &str = "-- @name Say \u{202e}olleh\n-- @description Shows a message.\n\
-- @grant message\nnv.ShowMessage('hello')\n";

/// A settings window over `profile`'s registry, or over none.
fn open(
    app: &mut TestApp,
    profile: Option<&Profile>,
) -> (Option<Entity<ScriptsModel>>, TestAppWindow<SettingsWindow>) {
    let (settings, scripts) = app.update(|cx| {
        gpui_kit::init(cx);
        let settings = SettingsModel::install(NativeSettings::default(), None, cx);
        let scripts = profile.map(|profile| profile.install(cx));
        (settings, scripts)
    });
    app.run_until_parked();
    let reader = app.open_window(|window, cx| {
        ReaderView::with_options(
            "Scripts".into(),
            ReaderOptions::default(),
            || Ok((1.try_into().unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    let root = reader.root();
    let mut window =
        app.open_window(move |window, cx| SettingsWindow::new(settings, &root, window, cx));
    window.update(|view, window, cx| view.select_page(Section::Scripts, window, cx));
    app.run_until_parked();
    window.draw();
    (scripts, window)
}

fn state(app: &mut TestApp, model: &Entity<ScriptsModel>, stem: &str) -> ReviewState {
    app.read(|cx| model.read(cx).state(stem))
}

/// Enter pressed and released on what has the keyboard.
fn press_enter(window: &mut TestAppWindow<SettingsWindow>) {
    window.simulate_keystroke("enter");
    window.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
}

fn notice(window: &TestAppWindow<SettingsWindow>) -> String {
    window.read(|view, _| view.scripts.review.notice.clone().unwrap_or_default())
}

#[test]
fn the_page_approves_the_text_it_shows_from_the_keyboard_and_saves_it() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    let mut app = TestApp::new();
    let (model, mut window) = open(&mut app, Some(&profile));
    let model = model.unwrap();
    window.read(|view, cx| {
        assert_eq!(view.page(), Section::Scripts);
        assert_eq!(view.scripts.review.selected.as_deref(), Some("Say"));
        assert_eq!(
            view.saved_line(cx),
            format!("Approvals are saved to {}", profile.reviews().display())
        );
        assert_eq!(view.save_failure(cx), None);
        // The source as Luau reads it, one entry per line, hidden
        // characters spelled out.
        let (_, lines) = view.scripts.review.drawn.as_ref().unwrap();
        let lines: Vec<&str> = lines.iter().map(AsRef::as_ref).collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "-- @name Say <U+202E>olleh");
    });
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    window.update(|view, window, cx| view.scripts.review.approve.focus(window, cx));
    window.draw();
    press_enter(&mut window);
    app.run_until_parked();
    window.draw();
    assert!(matches!(
        state(&mut app, &model, "Say"),
        ReviewState::Approved(_)
    ));
    assert!(
        notice(&window).starts_with("Approved Say"),
        "{}",
        notice(&window)
    );
    let saved = Store::new(profile.reviews()).load().unwrap();
    assert_eq!(saved.stems().collect::<Vec<_>>(), ["Say"]);

    // Withdrawing is offered once it is approved.
    window.update(|view, window, cx| view.scripts.review.withdraw.focus(window, cx));
    window.draw();
    press_enter(&mut window);
    app.run_until_parked();
    window.draw();
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    assert!(
        notice(&window).starts_with("Withdrew"),
        "{}",
        notice(&window)
    );
    assert!(
        Store::new(profile.reviews())
            .load()
            .unwrap()
            .stems()
            .next()
            .is_none()
    );
}

#[test]
fn approving_a_file_that_changed_after_the_page_drew_it_approves_nothing() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    profile.write("Other", "local other = 1\n");
    let mut app = TestApp::new();
    let (model, mut window) = open(&mut app, Some(&profile));
    let model = model.unwrap();
    window.update(|view, _, cx| view.select_script("Say", cx));
    window.draw();
    let shown = app.read(|cx| model.read(cx).script("Say").unwrap().digest());
    profile.write(
        "Say",
        "-- @grant message, command\nnv.ShowMessage('changed')\n",
    );
    app.update(|cx| model.update(cx, |model, cx| model.rescan(cx)));
    app.run_until_parked();
    window.update(|view, _, cx| view.approve_script(shown, cx));
    app.run_until_parked();
    window.draw();
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    assert!(notice(&window).contains("changed after this page showed it"));
    assert!(
        Store::new(profile.reviews())
            .load()
            .unwrap()
            .stems()
            .next()
            .is_none()
    );
}

#[test]
fn opening_the_page_reads_the_folder_again() {
    let profile = Profile::new();
    let mut app = TestApp::new();
    let (model, mut window) = open(&mut app, Some(&profile));
    let model = model.unwrap();
    assert!(app.read(|cx| model.read(cx).files().is_empty()));
    profile.write("Say", SAY);
    window.update(|view, window, cx| {
        view.select_page(Section::Shortcuts, window, cx);
        view.select_page(Section::Scripts, window, cx);
    });
    app.run_until_parked();
    window.draw();
    window.read(|view, _| assert_eq!(view.scripts.review.selected.as_deref(), Some("Say")));
}

#[test]
fn without_a_registry_the_page_says_scripts_are_unavailable() {
    let mut app = TestApp::new();
    let (_, window) = open(&mut app, None);
    window.read(|view, cx| {
        assert_eq!(view.saved_line(cx), "Scripts are not available");
        assert_eq!(view.save_failure(cx), None);
        assert_eq!(view.scripts.review.selected, None);
    });
}
