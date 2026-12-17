use std::collections::BTreeSet;
use std::fs;

use gpui_kit::{AppContext as _, TestApp, TestAppWindow};
use lt_command::ScriptEvent;
use lt_script::registry::Review;
use lt_script::{Grant, Outcome, ReviewError, Run, Script, Trigger};

use super::super::test_profile::Profile;
use super::super::{Executor, ReaderView, ScriptsModel};
use super::{Listed, ReviewState};
use crate::reader::{ReaderOptions, tests as reader_tests};

const SAY: &str = "-- @name Say hello\n-- @grant message\nnv.ShowMessage('hello')\n";
const SAY_AGAIN: &str = "-- @name Say hello\n-- @grant message\nnv.ShowMessage('again')\n";
const SAY_AND_TURN: &str = "-- @grant message, command\nnv.ShowMessage('hello')\n";

fn state(app: &mut TestApp, model: &gpui_kit::Entity<ScriptsModel>, stem: &str) -> ReviewState {
    app.read(|cx| model.read(cx).state(stem))
}

fn digest(app: &mut TestApp, model: &gpui_kit::Entity<ScriptsModel>, stem: &str) -> [u8; 32] {
    app.read(|cx| model.read(cx).script(stem).unwrap().digest())
}

fn rescan(app: &mut TestApp, model: &gpui_kit::Entity<ScriptsModel>) {
    app.update(|cx| model.update(cx, |model, cx| model.rescan(cx)));
    app.run_until_parked();
}

fn reader(app: &mut TestApp, model: &gpui_kit::Entity<ScriptsModel>) -> TestAppWindow<ReaderView> {
    let model = model.clone();
    app.open_window(move |window, cx| {
        let mut view = ReaderView::with_loader(
            "Profile".into(),
            ReaderOptions::default(),
            || Ok((3.try_into().unwrap(), reader_tests::listed(3))),
            window,
            cx,
        );
        view.attach_scripts(model, window, cx);
        view
    })
}

fn triggers(window: &mut TestAppWindow<ReaderView>) -> Vec<(Trigger, Outcome)> {
    window.update(|view, _, _| {
        view.take_script_runs()
            .into_iter()
            .map(
                |Run {
                     trigger, outcome, ..
                 }| (trigger, outcome),
            )
            .collect()
    })
}

#[test]
fn a_profile_script_starts_unreviewed_and_its_approval_lasts_to_the_next_start() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    profile.write("Broken", "if then");
    fs::write(profile.folder().join("notes.txt"), "").unwrap();
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    app.read(|cx| {
        let model = model.read(cx);
        assert!(model.loaded());
        assert_eq!(model.folder(), Some(profile.folder().as_path()));
        assert_eq!(model.reviews_file(), Some(profile.reviews().as_path()));
        assert_eq!(model.omitted(), 0);
        assert_eq!(model.problem(), None);
        let names: Vec<_> = model
            .files()
            .iter()
            .map(|listed| listed.name.as_str())
            .collect();
        assert_eq!(names, ["Broken.luau", "Say.luau"]);
        let Listed { problem, .. } = &model.files()[0];
        assert!(
            problem.as_deref().unwrap().contains("syntax error"),
            "{problem:?}"
        );
        assert!(model.gate("Say").unwrap().is_err());
    });
    assert!(matches!(
        state(&mut app, &model, "Broken"),
        ReviewState::Unloadable(_)
    ));
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    let shown = digest(&mut app, &model, "Say");
    app.update(|cx| model.update(cx, |model, cx| model.approve_shown("Say", shown, cx)))
        .unwrap();
    let message = BTreeSet::from([Grant::Message]);
    assert_eq!(
        state(&mut app, &model, "Say"),
        ReviewState::Approved(message.clone())
    );
    app.run_until_parked();
    assert_eq!(profile.saved(), ["Say"]);
    assert_eq!(
        app.read(|cx| model.read(cx).save_error().map(str::to_owned)),
        None
    );

    let mut next = TestApp::new();
    let model = profile.start(&mut next);
    assert_eq!(
        state(&mut next, &model, "Say"),
        ReviewState::Approved(message)
    );
}

#[test]
fn approving_refuses_a_file_that_changed_after_it_was_shown() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    let shown = digest(&mut app, &model, "Say");
    profile.write("Say", SAY_AGAIN);
    rescan(&mut app, &model);
    let refused =
        app.update(|cx| model.update(cx, |model, cx| model.approve_shown("Say", shown, cx)));
    assert_eq!(refused, Err(ReviewError::Stale));
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    let gone =
        app.update(|cx| model.update(cx, |model, cx| model.approve_shown("Gone", shown, cx)));
    assert_eq!(gone, Err(ReviewError::Unknown("Gone".to_owned())));
    app.run_until_parked();
    assert!(profile.saved().is_empty());
}

#[test]
fn a_changed_file_needs_a_new_review_and_withdrawing_forgets_the_old_one() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    profile.approve("Say", SAY);
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    assert!(matches!(
        state(&mut app, &model, "Say"),
        ReviewState::Approved(_)
    ));
    profile.write("Say", SAY_AGAIN);
    rescan(&mut app, &model);
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Changed);
    assert!(app.read(|cx| model.read(cx).gate("Say").unwrap().is_err()));
    profile.write("Say", SAY_AND_TURN);
    rescan(&mut app, &model);
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::MoreGrants);
    // Putting the reviewed text back restores the review.
    profile.write("Say", SAY);
    rescan(&mut app, &model);
    assert!(matches!(
        state(&mut app, &model, "Say"),
        ReviewState::Approved(_)
    ));
    app.update(|cx| model.update(cx, |model, cx| model.withdraw("Say", cx)));
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    app.run_until_parked();
    assert!(profile.saved().is_empty());
}

#[test]
fn the_review_of_a_deleted_file_is_forgotten() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    profile.approve("Say", SAY);
    profile.approve("Gone", SAY);
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    app.run_until_parked();
    assert_eq!(profile.saved(), ["Say"]);
    fs::remove_file(profile.folder().join("Say.luau")).unwrap();
    rescan(&mut app, &model);
    assert!(app.read(|cx| model.read(cx).files().is_empty()));
    assert!(app.read(|cx| model.read(cx).gate("Say").is_none()));
    assert!(profile.saved().is_empty());
    // Coming back does not bring the review back.
    profile.write("Say", SAY);
    rescan(&mut app, &model);
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
}

#[test]
fn an_unreadable_review_file_reviews_nothing_and_says_why() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    fs::write(
        profile.reviews(),
        vec![b' '; lt_script::registry::MAX_STORE_BYTES + 1],
    )
    .unwrap();
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    let problem = app.read(|cx| model.read(cx).problem().map(str::to_owned));
    assert!(problem.unwrap().contains("script-reviews.json"));
    let shown = digest(&mut app, &model, "Say");
    app.update(|cx| model.update(cx, |model, cx| model.approve_shown("Say", shown, cx)))
        .unwrap();
    app.run_until_parked();
    let failure = app.read(|cx| model.read(cx).save_error().map(str::to_owned));
    assert!(failure.is_some(), "the oversized file is not overwritten");
    // The approval stands for this session; a scan of the file that still
    // cannot be read does not undo it.
    rescan(&mut app, &model);
    assert!(matches!(
        state(&mut app, &model, "Say"),
        ReviewState::Approved(_)
    ));
    // Once the file can be written, the next scan saves it.
    fs::remove_file(profile.reviews()).unwrap();
    rescan(&mut app, &model);
    assert_eq!(profile.saved(), ["Say"]);
    assert_eq!(
        app.read(|cx| model.read(cx).save_error().map(str::to_owned)),
        None
    );
    profile.write("Other", "local other = 1\n");
    rescan(&mut app, &model);
    let other = digest(&mut app, &model, "Other");
    app.update(|cx| model.update(cx, |model, cx| model.approve_shown("Other", other, cx)))
        .unwrap();
    app.run_until_parked();
    assert_eq!(profile.saved(), ["Other", "Say"]);
    assert_eq!(
        app.read(|cx| model.read(cx).save_error().map(str::to_owned)),
        None
    );
}

#[test]
fn a_scan_that_read_the_file_before_a_withdrawal_was_saved_does_not_undo_it() {
    let profile = Profile::new();
    profile.write("Say", SAY);
    profile.approve("Say", SAY);
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    app.update(|cx| model.update(cx, |model, cx| model.withdraw("Say", cx)));
    // The scan's copy of the file still has the approval.
    finish_scan(&mut app, &model, &[("Say", SAY)]);
    assert_eq!(state(&mut app, &model, "Say"), ReviewState::Unreviewed);
    assert!(profile.saved().is_empty());
    // An approval made in this session holds the same way.
    let shown = digest(&mut app, &model, "Say");
    app.update(|cx| model.update(cx, |model, cx| model.approve_shown("Say", shown, cx)))
        .unwrap();
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.finish_scan(
                Ok(super::Prepared {
                    files: vec![(
                        Listed {
                            name: "Say.luau".to_owned(),
                            stem: "Say".to_owned(),
                            problem: None,
                        },
                        Some(Script::new("Say", SAY).unwrap()),
                    )],
                    omitted: 0,
                }),
                Ok(lt_script::registry::Reviews::default()),
                cx,
            );
        });
    });
    assert!(matches!(
        state(&mut app, &model, "Say"),
        ReviewState::Approved(_)
    ));
}

#[test]
fn a_scan_asked_for_during_another_runs_after_it() {
    let profile = Profile::new();
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.rescan(cx);
            model.rescan(cx);
            assert!(model.listing.rescan_again);
        });
    });
    app.run_until_parked();
    app.read(|cx| {
        let listing = &model.read(cx).listing;
        assert!(!listing.rescan_again);
        assert!(listing.scanning.is_none());
    });
}

#[test]
fn the_startup_hook_runs_once_when_it_was_approved_before_the_start() {
    let profile = Profile::new();
    let hook = "-- @grant message\nnv.ShowMessage('started')\n";
    profile.write(ScriptEvent::Startup.stem(), hook);
    profile.approve(ScriptEvent::Startup.stem(), hook);
    let mut app = TestApp::new();
    let model = app.update(|cx| profile.install(cx));
    // Both windows attach before the scan finishes.
    let mut first = reader(&mut app, &model);
    let mut second = reader(&mut app, &model);
    app.run_until_parked();
    let startup = Trigger::Event(ScriptEvent::Startup);
    let ran: Vec<_> = triggers(&mut first)
        .into_iter()
        .chain(triggers(&mut second))
        .filter(|(trigger, _)| *trigger == startup)
        .collect();
    assert_eq!(
        ran,
        [(startup.clone(), Outcome::Completed { operations: 1 })]
    );
    // A later window, or a later scan, does not run it again.
    rescan(&mut app, &model);
    let mut third = reader(&mut app, &model);
    app.run_until_parked();
    for window in [&mut first, &mut second, &mut third] {
        assert!(
            triggers(window)
                .iter()
                .all(|(trigger, _)| *trigger != startup)
        );
    }
}

#[test]
fn approving_the_startup_hook_during_a_session_waits_for_the_next_start() {
    let profile = Profile::new();
    let hook = "-- @grant message\nnv.ShowMessage('started')\n";
    profile.write(ScriptEvent::Startup.stem(), hook);
    let mut app = TestApp::new();
    let model = profile.start(&mut app);
    let mut window = reader(&mut app, &model);
    let shown = digest(&mut app, &model, ScriptEvent::Startup.stem());
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.approve_shown(ScriptEvent::Startup.stem(), shown, cx)
        })
    })
    .unwrap();
    rescan(&mut app, &model);
    let startup = Trigger::Event(ScriptEvent::Startup);
    assert!(
        triggers(&mut window)
            .iter()
            .all(|(trigger, _)| *trigger != startup)
    );
}

/// A registry whose first scan has not finished, and the way to finish it
/// with `scripts`, each approved as saved.
fn unscanned(app: &mut TestApp) -> gpui_kit::Entity<ScriptsModel> {
    app.update(|cx| {
        cx.new(|_| ScriptsModel {
            host: lt_script::ScriptHost::default(),
            executor: Executor::InProcess(None),
            profile: None,
            listing: super::Listing::default(),
        })
    })
}

fn finish_scan(
    app: &mut TestApp,
    model: &gpui_kit::Entity<ScriptsModel>,
    scripts: &[(&str, &str)],
) {
    let mut reviews = lt_script::registry::Reviews::default();
    let files = scripts
        .iter()
        .map(|(stem, text)| {
            let script = Script::new(*stem, *text).unwrap();
            reviews.insert(
                (*stem).to_owned(),
                Review {
                    digest: script.digest(),
                    grants: script.header().grants.clone(),
                },
            );
            let listed = Listed {
                name: format!("{stem}.luau"),
                stem: (*stem).to_owned(),
                problem: None,
            };
            (listed, Some(script))
        })
        .collect();
    let prepared = super::Prepared { files, omitted: 0 };
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.finish_scan(Ok(prepared), Ok(reviews), cx)
        });
    });
    app.run_until_parked();
}

#[test]
fn a_book_opened_before_the_scripts_load_still_reaches_its_handler() {
    let mut app = TestApp::new();
    let model = unscanned(&mut app);
    let mut window = reader(&mut app, &model);
    window.draw();
    app.run_until_parked();
    window.draw();
    window.read(|view, _| assert!(view.frame.is_some(), "the book opened first"));
    assert!(
        triggers(&mut window).is_empty(),
        "nothing runs before the scan"
    );
    finish_scan(
        &mut app,
        &model,
        &[("OnBookLoaded", "assert(#nv.Book.Pages == 3)\n")],
    );
    assert_eq!(
        triggers(&mut window),
        [(
            Trigger::Event(ScriptEvent::BookLoaded),
            Outcome::Completed { operations: 0 }
        )]
    );
}

#[test]
fn a_command_queued_before_the_scripts_load_runs_once_they_do() {
    let mut app = TestApp::new();
    let model = unscanned(&mut app);
    let mut window = reader(&mut app, &model);
    window.draw();
    app.run_until_parked();
    window.draw();
    window.update(|view, window, cx| {
        assert!(view.run_script_command("Say".into(), Vec::new(), window, cx));
    });
    app.run_until_parked();
    assert!(
        triggers(&mut window).is_empty(),
        "nothing runs before the scan"
    );
    finish_scan(&mut app, &model, &[("Say", SAY)]);
    let say = Trigger::Command("Say".to_owned());
    assert_eq!(
        triggers(&mut window),
        [(say, Outcome::Completed { operations: 1 })]
    );
    // Once loaded, an unknown script is refused at once.
    window.update(|view, window, cx| {
        assert!(!view.run_script_command("Missing".into(), Vec::new(), window, cx));
    });
}
