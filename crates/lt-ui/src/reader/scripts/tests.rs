use gpui_kit::{TestApp, TestAppWindow};
use lt_script::{Outcome, ScriptError};

use super::*;
use crate::reader::{ReaderOptions, tests as reader_tests};

const TURN: &str = "-- @grant command\nnv.Command.NextPage:Execute()";
const SAY: &str = "-- @grant message\nnv.ShowMessage('reviewed')";

fn script(stem: &str, source: &str) -> Script {
    Script::new(stem, source).unwrap()
}

fn model(gate: Option<async_channel::Receiver<()>>) -> ScriptsModel {
    ScriptsModel::in_memory(ScriptHost::default(), Executor::InProcess(gate))
}

fn attach(window: &mut TestAppWindow<ReaderView>, model: ScriptsModel) -> Entity<ScriptsModel> {
    window.update(|view, window, cx| {
        let model = cx.new(|_| model);
        view.attach_scripts(model.clone(), window, cx);
        model
    })
}

fn reader(app: &mut TestApp) -> TestAppWindow<ReaderView> {
    app.open_window(|window, cx| {
        ReaderView::with_loader(
            "Sample".into(),
            ReaderOptions::default(),
            || Ok((5.try_into().unwrap(), reader_tests::listed(5))),
            window,
            cx,
        )
    })
}

fn runs(window: &mut TestAppWindow<ReaderView>) -> Vec<Run> {
    window.update(|view, _, _| view.take_script_runs())
}

#[test]
fn a_script_command_cannot_change_book_settings_while_the_book_is_opening() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        let mut options = ReaderOptions::default();
        options.strip.is_panorama = true;
        ReaderView::with_runner(
            "Opening".into(),
            options,
            window,
            cx,
            |commands, updates| async move {
                let _ = commands.recv().await;
                drop(updates);
            },
        )
    });
    let initial = window.read(|view, _| view.strip.orientation);
    let mut scripts = model(None);
    scripts.insert(script(
        "Orientation",
        "-- @grant command\nnv.Command['view.strip.orientation.toggle']:Execute()",
    ));
    scripts
        .approve("Orientation", BTreeSet::from([Grant::Command]))
        .unwrap();
    scripts.insert(script("OnPageEnd", SAY));
    scripts
        .approve("OnPageEnd", BTreeSet::from([Grant::Message]))
        .unwrap();
    attach(&mut window, scripts);
    window.simulate_keystroke("pageup");
    assert!(runs(&mut window).is_empty());
    window.update(|view, window, cx| {
        assert!(view.run_script_command("Orientation".into(), Vec::new(), window, cx));
    });
    assert!(matches!(
        runs(&mut window)[0].outcome,
        Outcome::Completed { .. }
    ));
    window.read(|view, _| {
        assert!(view.frame.is_none());
        assert_eq!(view.strip.orientation, initial);
    });
}

#[test]
fn opening_the_book_raises_one_callback_with_the_opened_book() {
    book_opened(false);
}

#[test]
fn a_remembered_zip_opens_to_scripts_after_its_preview_settles() {
    remembered_zip_opens_to_scripts(false);
}

#[test]
fn a_failed_turn_cannot_open_a_remembered_zip_to_scripts_at_the_preview_ordinal() {
    remembered_zip_opens_to_scripts(true);
}

fn remembered_zip_opens_to_scripts(failed_turn: bool) {
    use crate::reader::{FrameLoader, LoaderUpdate};
    use lt_core::spread::FrameAnchor;

    let mut app = TestApp::new();
    let (settle, wait_for_settlement) = async_channel::bounded(1);
    let mut scripts = model(None);
    scripts.insert(script(
        "OnBookLoaded",
        "assert(#nv.Book.Pages == 5)\nassert(nv.Book.ViewPages[1].Index == 3)",
    ));
    scripts.approve("OnBookLoaded", BTreeSet::new()).unwrap();
    let mut window = app.open_window(|window, cx| {
        let mut view = ReaderView::with_runner(
            "Remembered ZIP".into(),
            ReaderOptions::default(),
            window,
            cx,
            move |commands, updates| async move {
                let mut loader = FrameLoader {
                    count: 1.try_into().unwrap(),
                    decode: reader_tests::listed(5),
                    options: ReaderOptions::default(),
                    cache: VecDeque::new(),
                    sortable: false,
                    listing: None,
                };
                let mut preview = loader.load(FrameAnchor::at(0));
                preview.provisional = true;
                preview.intent = Some(0);
                updates.send(LoaderUpdate::frame(preview)).await.unwrap();
                wait_for_settlement.recv().await.unwrap();
                loader.count = 5.try_into().unwrap();
                let mut settled = loader.load(FrameAnchor::at(3));
                settled.intent = Some(0);
                updates.send(LoaderUpdate::frame(settled)).await.unwrap();
                if failed_turn {
                    let queued = commands.recv().await.unwrap();
                    let mut failed = loader.load(FrameAnchor::at(4));
                    failed.intent = Some(queued.intent);
                    for (_, page) in &mut failed.pages {
                        *page = Err("corrupt page".into());
                    }
                    updates.send(LoaderUpdate::frame(failed)).await.unwrap();
                    let recover = commands.recv().await.unwrap();
                    let mut recovered = loader.load(FrameAnchor::at(3));
                    recovered.intent = Some(recover.intent);
                    updates.send(LoaderUpdate::frame(recovered)).await.unwrap();
                }
                let _ = commands.recv().await;
            },
        );
        view.attach_scripts(cx.new(|_| scripts), window, cx);
        view
    });
    assert!(window.read(|view, _| view.provisional && view.frame_drawable));
    assert!(runs(&mut window).is_empty());

    if failed_turn {
        window.simulate_keystroke("pagedown");
    }
    settle.try_send(()).unwrap();
    app.run_until_parked();
    if failed_turn {
        window.read(|view, _| {
            assert!(!view.provisional && !view.frame_drawable);
            assert!(
                view.visible
                    .iter()
                    .flatten()
                    .any(|page| page.placement.index == 0)
            );
        });
        assert!(runs(&mut window).is_empty());
        window.simulate_keystroke("pageup");
        app.run_until_parked();
    }
    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].trigger, Trigger::Event(ScriptEvent::BookLoaded));
    assert!(matches!(recorded[0].outcome, Outcome::Completed { .. }));
}

#[test]
fn opening_a_strip_book_waits_for_its_first_visible_pages() {
    book_opened(true);
}

#[test]
fn opening_a_strip_book_waits_through_stale_and_overscan_frames() {
    delayed_strip_open(StripOpening::Refinement);
}

#[test]
fn a_late_strip_reply_cannot_open_a_book_that_switched_to_spreads() {
    delayed_strip_open(StripOpening::SwitchMode);
}

#[test]
fn moving_to_a_cached_strip_page_can_finish_opening_without_a_reply() {
    delayed_strip_open(StripOpening::CachedPage);
}

#[test]
fn a_busy_dispatch_does_not_open_the_book_against_an_empty_snapshot() {
    delayed_strip_open(StripOpening::BusySwitch);
}

enum StripOpening {
    Refinement,
    SwitchMode,
    CachedPage,
    BusySwitch,
}

fn delayed_strip_open(opening: StripOpening) {
    use crate::reader::{Command, FrameLoader, LoaderUpdate};
    use lt_core::spread::FrameAnchor;

    let mut app = TestApp::new();
    let (show_visible, wait_for_visible) = async_channel::bounded(1);
    let (cache_page, cached_page) = async_channel::bounded(1);
    let (unblock, blocked) = async_channel::bounded(1);
    let busy_switch = matches!(opening, StripOpening::BusySwitch);
    let mut scripts = model(busy_switch.then_some(blocked));
    if busy_switch {
        scripts.insert(script("Hold", "return"));
        scripts.approve("Hold", BTreeSet::new()).unwrap();
    }
    for stem in ["OnBookLoaded", "OnPageEnd"] {
        scripts.insert(script(
            stem,
            "-- @grant message\nassert(nv.Book.ViewPages[1])\nnv.ShowMessage('visible')",
        ));
        scripts
            .approve(stem, BTreeSet::from([Grant::Message]))
            .unwrap();
    }
    let mut window = app.open_window(|window, cx| {
        let mut options = ReaderOptions::default();
        options.strip.is_panorama = true;
        let mut view = ReaderView::with_runner(
            "Opening strip".into(),
            options.clone(),
            window,
            cx,
            move |commands, updates| async move {
                let mut loader = FrameLoader {
                    count: 5.try_into().unwrap(),
                    decode: reader_tests::listed(5),
                    options,
                    cache: VecDeque::new(),
                    sortable: false,
                    listing: None,
                };
                let initial = loader.load(FrameAnchor::at(0));
                updates
                    .send(LoaderUpdate::frame(initial.clone()))
                    .await
                    .unwrap();
                let request = commands.recv().await.unwrap();
                let Command::StripWindow { demand, active, .. } = request.command else {
                    panic!("expected an opening strip request");
                };
                let mut visible =
                    loader.load_strip(demand.range(), FrameAnchor::at(active), &initial);
                visible.intent = Some(request.intent);
                let mut stale = visible.clone();
                stale.intent = Some(request.intent - 1);
                updates.send(LoaderUpdate::frame(stale)).await.unwrap();
                let mut overscan = visible.clone();
                overscan
                    .strip_pages
                    .retain(|(index, _)| !demand.visible(*index));
                cache_page
                    .try_send(overscan.strip_pages.first().map(|(index, _)| *index))
                    .unwrap();
                updates.send(LoaderUpdate::frame(overscan)).await.unwrap();
                if wait_for_visible.recv().await.is_ok() {
                    visible.refinement = true;
                    updates.send(LoaderUpdate::frame(visible)).await.unwrap();
                }
                while commands.recv().await.is_ok() {}
            },
        );
        view.attach_scripts(cx.new(|_| scripts), window, cx);
        view
    });

    window.simulate_keystroke("pageup");
    assert!(runs(&mut window).is_empty());
    if matches!(opening, StripOpening::CachedPage) {
        let index = cached_page.try_recv().unwrap().expect("overscan page");
        window.update(|view, window, cx| view.strip_jump_to(index, window, cx));
        assert_opened(runs(&mut window));
        return;
    }
    if busy_switch {
        let index = cached_page.try_recv().unwrap().expect("overscan page");
        window.update(|view, window, cx| {
            assert!(view.run_script_command("Hold".into(), Vec::new(), window, cx));
            view.strip_jump_to(index, window, cx);
        });
    }
    if matches!(opening, StripOpening::SwitchMode | StripOpening::BusySwitch) {
        window.update(|view, window, cx| {
            let toggle = lt_command::CommandId::ToggleStripMode
                .spec()
                .invocation(None)
                .unwrap();
            assert!(view.dispatch_registered(toggle, window, cx));
        });
    }
    if busy_switch {
        unblock.close();
    }
    show_visible.try_send(()).unwrap();
    app.run_until_parked();
    let recorded = runs(&mut window);
    if busy_switch {
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert_eq!(recorded[0].trigger, Trigger::Command("Hold".into()));
        assert_eq!(recorded[0].outcome, Outcome::Completed { operations: 0 });
        return;
    }
    if matches!(opening, StripOpening::SwitchMode) {
        assert!(recorded.is_empty(), "{recorded:?}");
        return;
    }
    assert_opened(recorded);
}

fn assert_opened(recorded: Vec<Run>) {
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].trigger, Trigger::Event(ScriptEvent::BookLoaded));
    assert_eq!(recorded[0].outcome, Outcome::Completed { operations: 1 });
}

fn book_opened(panorama: bool) {
    let mut app = TestApp::new();
    let mut scripts = model(None);
    scripts.insert(script(
        "OnBookLoaded",
        "-- @grant message\nassert(nv.Book.ViewPages[1].Index == 0)\nnv.ShowMessage(nv.Book.Path)",
    ));
    scripts
        .approve("OnBookLoaded", BTreeSet::from([Grant::Message]))
        .unwrap();
    let mut window = app.open_window(|window, cx| {
        let mut options = ReaderOptions::default();
        options.strip.is_panorama = panorama;
        let mut reader = ReaderView::with_loader(
            "Opened".into(),
            options,
            || Ok((3.try_into().unwrap(), reader_tests::listed(3))),
            window,
            cx,
        );
        reader.attach_scripts(cx.new(|_| scripts), window, cx);
        reader
    });
    window.draw();
    assert_eq!(
        runs(&mut window)
            .iter()
            .map(|run| &run.trigger)
            .collect::<Vec<_>>(),
        [&Trigger::Event(ScriptEvent::BookLoaded)]
    );
    window.read(|view, _| assert_eq!(view.notice.as_ref().unwrap().text.as_ref(), "Opened"));
    if panorama {
        window.update(|view, window, cx| {
            let viewport = view.viewport_rect(window);
            let sample = view.script_view_pages(viewport, cx);
            assert!(!sample.is_empty());
            let clipped = lt_core::geom::Rect::new(
                viewport.min.x,
                viewport.min.y,
                viewport.min.x,
                viewport.max.y,
            );
            assert!(view.script_view_pages(clipped, cx).is_empty());
            let snapshot = view.script_snapshot(sample);
            assert_eq!(snapshot.book.unwrap().view_pages[0].page.index, 0);
        });
    }
}

#[test]
fn a_listing_error_does_not_release_a_script_turn_before_its_answer() {
    use crate::reader::{FrameLoader, LoaderUpdate};
    use lt_core::spread::FrameAnchor;

    let mut app = TestApp::new();
    let mut scripts = model(None);
    scripts.insert(script("OnBookLoaded", TURN));
    scripts
        .approve("OnBookLoaded", BTreeSet::from([Grant::Command]))
        .unwrap();
    scripts.insert(script("OnPageChanged", SAY));
    scripts
        .approve("OnPageChanged", BTreeSet::from([Grant::Message]))
        .unwrap();
    let mut window = app.open_window(|window, cx| {
        let mut view = ReaderView::with_runner(
            "Provisional book".into(),
            ReaderOptions::default(),
            window,
            cx,
            |commands, updates| async move {
                let mut loader = FrameLoader {
                    count: 5.try_into().unwrap(),
                    decode: reader_tests::listed(5),
                    options: ReaderOptions::default(),
                    cache: VecDeque::new(),
                    sortable: false,
                    listing: None,
                };
                updates
                    .send(LoaderUpdate::frame(loader.load(FrameAnchor::at(0))))
                    .await
                    .unwrap();
                let turn = commands.recv().await.unwrap();
                updates
                    .send(LoaderUpdate::Error("listing failed".into()))
                    .await
                    .unwrap();
                let mut landed = loader.load(FrameAnchor::at(1));
                landed.answers = Some(turn.intent);
                updates.send(LoaderUpdate::frame(landed)).await.unwrap();
                let _ = commands.recv().await;
            },
        );
        view.attach_scripts(cx.new(|_| scripts), window, cx);
        view
    });
    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!(
        recorded[1].trigger,
        Trigger::Event(ScriptEvent::PageChanged)
    );
    assert_eq!(recorded[1].chain, [Trigger::Event(ScriptEvent::BookLoaded)]);
}

#[test]
fn a_page_turn_runs_against_its_frame_and_applies_one_ordered_batch() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let mut scripts = model(None);
    scripts.insert(script(
        "OnPageChanged",
        r#"
-- @grant config, command, message
assert(nv.Book.Path == "Sample")
assert(#nv.Book.Pages == 5)
local page = nv.Book.ViewPages[1]
assert(page.Index == 1 and page.Width == 400 and page.Height == 560)
nv.Config.Background.BackgroundType = "White"
nv.Command.ToggleBackground:Execute()
nv.ShowMessage("first")
nv.ShowToast("last")
    "#,
    ));
    scripts
        .approve(
            "OnPageChanged",
            BTreeSet::from([Grant::Config, Grant::Command, Grant::Message]),
        )
        .unwrap();
    attach(&mut window, scripts);

    window.simulate_keystroke("pagedown");

    window.read(|view, _| {
        assert_eq!(reader_tests::indices(view), [1]);
        assert_eq!(view.appearance.background, lt_theme::BackgroundMode::Auto);
        assert_eq!(view.notice.as_ref().unwrap().text.as_ref(), "last");
    });
    assert_eq!(
        runs(&mut window)[0].outcome,
        Outcome::Completed { operations: 4 }
    );
}

#[test]
fn unreviewed_and_changed_source_cannot_affect_live_pages() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let mut scripts = model(None);
    scripts.insert(script("OnPageChanged", SAY));
    let model = attach(&mut window, scripts);

    window.simulate_keystroke("pagedown");
    assert_eq!(
        runs(&mut window)[0].outcome,
        Outcome::Refused(Refusal::Unreviewed)
    );

    window.update(|_, _, cx| {
        model.update(cx, |model, _| {
            model
                .approve("OnPageChanged", BTreeSet::from([Grant::Message]))
                .unwrap();
            model.insert(script(
                "OnPageChanged",
                "-- @grant message\nnv.ShowMessage('changed')",
            ));
        })
    });
    window.simulate_keystroke("pagedown");
    assert_eq!(
        runs(&mut window)[0].outcome,
        Outcome::Refused(Refusal::Changed)
    );
    window.read(|view, _| assert!(view.notice.is_none()));
}

#[test]
fn revocation_during_a_run_refuses_its_effects() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let (allow, blocked) = async_channel::bounded(1);
    let mut scripts = model(Some(blocked));
    scripts.insert(script("OnPageChanged", SAY));
    scripts
        .approve("OnPageChanged", BTreeSet::from([Grant::Message]))
        .unwrap();
    let model = attach(&mut window, scripts);

    window.simulate_keystroke("pagedown");
    window.update(|view, _, cx| {
        assert_eq!(reader_tests::indices(view), [1]);
        assert!(view.scripts.active.as_ref().unwrap().worker.is_some());
        assert!(model.update(cx, |model, _| model.revoke("OnPageChanged")));
    });
    allow.try_send(()).unwrap();
    app.run_until_parked();

    assert_eq!(
        runs(&mut window)[0].outcome,
        Outcome::Refused(Refusal::Unreviewed)
    );
    window.read(|view, _| assert!(view.notice.is_none()));
}

#[test]
fn cancelling_a_blocked_dispatch_drops_its_queue_and_can_run_again() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let (allow, blocked) = async_channel::bounded(1);
    let mut scripts = model(Some(blocked));
    scripts.insert(script("OnPageChanged", SAY));
    scripts
        .approve("OnPageChanged", BTreeSet::from([Grant::Message]))
        .unwrap();
    attach(&mut window, scripts);
    window.simulate_keystrokes("pagedown pagedown");
    window.update(|view, _, _| {
        assert_eq!(reader_tests::indices(view), [2]);
        assert_eq!(view.scripts.queued.len(), 1);
        let token = view.scripts.active.as_ref().unwrap().cancel.clone();
        view.cancel_scripts();
        assert!(token.is_cancelled());
    });
    allow.close();
    app.run_until_parked();
    assert!(runs(&mut window).is_empty());
    window.read(|view, _| assert!(view.notice.is_none()));

    window.simulate_keystroke("pagedown");
    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].outcome, Outcome::Completed { operations: 1 });
}

#[test]
fn a_script_owned_turn_waits_for_pixels_and_does_not_reenter_the_handler() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let mut scripts = model(None);
    for stem in ["Step", "OnPageChanged"] {
        scripts.insert(script(stem, TURN));
        scripts
            .approve(stem, BTreeSet::from([Grant::Command]))
            .unwrap();
    }
    attach(&mut window, scripts);
    window.update(|view, window, cx| {
        assert!(view.run_script_command("Step".into(), Vec::new(), window, cx));
    });
    window.read(|view, _| assert_eq!(reader_tests::indices(view), [2]));
    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 3, "{recorded:?}");
    assert_eq!(recorded[1].chain, [Trigger::Command("Step".into())]);
    assert_eq!(recorded[2].outcome, Outcome::Suppressed);
    assert_eq!(
        recorded[2].chain,
        [Trigger::Command("Step".into()), page_changed().trigger]
    );

    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(reader_tests::indices(view), [4]));
    let recorded = runs(&mut window);
    assert!(recorded[0].chain.is_empty());
    assert_eq!(recorded[1].outcome, Outcome::Suppressed);
}

#[test]
fn a_batch_can_queue_two_turns_while_the_scheduled_reader_loads() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_scheduled_loader(
            "Scheduled".into(),
            ReaderOptions::default(),
            lt_sched::still::Limits::default(),
            || {
                Ok((
                    5.try_into().unwrap(),
                    reader_tests::ScheduledTestBook::default(),
                ))
            },
            window,
            cx,
        )
    });
    let mut scripts = model(None);
    scripts.insert(script(
        "Step",
        "-- @grant command\nnv.Command.NextPage:Execute()\nnv.Command.NextPage:Execute()",
    ));
    scripts
        .approve("Step", BTreeSet::from([Grant::Command]))
        .unwrap();
    attach(&mut window, scripts);
    window.update(|view, window, cx| {
        assert!(view.run_script_command("Step".into(), Vec::new(), window, cx));
    });
    window.read(|view, _| assert_eq!(reader_tests::indices(view), [2]));
}

#[test]
fn a_single_page_script_turn_can_step_within_the_last_spread() {
    use lt_core::book_setting::{BookSetting, PageMode, ReadOrder};
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::with_loader(
            "Facing".into(),
            ReaderOptions {
                book: BookSetting {
                    page_mode: PageMode::WidePage,
                    read_order: ReadOrder::LeftToRight,
                    ..BookSetting::default()
                },
                ..ReaderOptions::default()
            },
            || Ok((2.try_into().unwrap(), reader_tests::listed(2))),
            window,
            cx,
        )
    });
    window.read(|view, _| assert_eq!(reader_tests::indices(view), [0, 1]));
    let mut scripts = model(None);
    scripts.insert(script(
        "Step",
        "-- @grant command\nnv.Command.NextOnePage:Execute()",
    ));
    scripts
        .approve("Step", BTreeSet::from([Grant::Command]))
        .unwrap();
    attach(&mut window, scripts);
    window.update(|view, window, cx| {
        assert!(view.run_script_command("Step".into(), Vec::new(), window, cx));
    });
    window.read(|view, _| assert_eq!(reader_tests::indices(view), [1]));
}

#[test]
fn a_script_owned_strip_step_keeps_page_changes_in_its_dispatch() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        let mut options = ReaderOptions::default();
        options.strip.is_panorama = true;
        options.strip.orientation = lt_core::strip::StripOrientation::Vertical;
        options.transforms.scroll_duration = 1.0;
        ReaderView::with_options(
            "Strip".into(),
            options,
            || {
                Ok((120.try_into().unwrap(), |index| {
                    Ok(reader_tests::picture(index, 400, 100))
                }))
            },
            window,
            cx,
        )
    });
    window.draw();
    let mut scripts = model(None);
    for stem in ["Step", "OnPageChanged"] {
        scripts.insert(script(stem, TURN));
        scripts
            .approve(stem, BTreeSet::from([Grant::Command]))
            .unwrap();
    }
    attach(&mut window, scripts);
    window.update(|view, window, cx| {
        assert!(view.run_script_command("Step".into(), Vec::new(), window, cx));
    });
    window.update(|view, window, cx| {
        view.transforms.advance(std::time::Duration::from_secs(2));
        view.sync_strip_window(window, cx);
    });

    window.read(|view, _| assert!(view.strip_active_page() > 0));
    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 3, "{recorded:?}");
    assert_eq!(recorded[1].chain, [Trigger::Command("Step".into())]);
    assert_eq!(recorded[2].outcome, Outcome::Suppressed);
}

#[test]
fn invalid_live_setting_discards_effects_before_the_first_operation() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let mut scripts = model(None);
    scripts.insert(script("OnPageChanged",
        "-- @grant message, config\nnv.ShowMessage('pending')\nnv.Config.BookSetting.BaseScale = 1e10"));
    scripts
        .approve(
            "OnPageChanged",
            BTreeSet::from([Grant::Config, Grant::Message]),
        )
        .unwrap();
    attach(&mut window, scripts);
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert!(view.notice.is_none()));
    assert!(matches!(
        runs(&mut window)[0].outcome,
        Outcome::Failed(ScriptError::Runtime(_))
    ));
}

#[test]
fn a_later_callback_sees_the_applied_reader_settings() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let mut scripts = model(None);
    scripts.insert(script(
        "Step",
        r#"
-- @grant config, command
nv.Config.BookSetting.BaseScale = 1.234567
assert(nv.Config.BookSetting.BaseScale == 1.23457)
nv.Config.View.IsBaseScaleEnabled = true
nv.Config.Book.PageEndAction = "Loop"
nv.Config.SlideShow.SlideShowInterval = 0.2
assert(nv.Config.SlideShow.SlideShowInterval == 0.5)
nv.Command.NextPage:Execute()
    "#,
    ));
    scripts
        .approve("Step", BTreeSet::from([Grant::Config, Grant::Command]))
        .unwrap();
    scripts.insert(script(
        "OnPageChanged",
        r#"
-- @grant message
assert(nv.Book.ViewPages[1].Index == 1)
assert(nv.Config.BookSetting.BaseScale == 1.23457)
assert(nv.Config.View.IsBaseScaleEnabled)
assert(nv.Config.Book.PageEndAction == "Loop")
assert(nv.Config.SlideShow.SlideShowInterval == 0.5)
nv.ShowMessage("applied")
    "#,
    ));
    scripts
        .approve("OnPageChanged", BTreeSet::from([Grant::Message]))
        .unwrap();
    attach(&mut window, scripts);

    window.update(|view, window, cx| {
        assert!(view.run_script_command("Step".into(), Vec::new(), window, cx));
    });

    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].outcome, Outcome::Completed { operations: 1 });
    window.read(|view, _| assert_eq!(view.notice.as_ref().unwrap().text.as_ref(), "applied"));
}

#[test]
fn a_page_end_handler_receives_the_turn_direction() {
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let mut scripts = model(None);
    scripts.insert(script(
        "OnPageEnd",
        "-- @grant message\nnv.ShowMessage('direction ' .. tostring(nv.Args[1]))",
    ));
    scripts
        .approve("OnPageEnd", BTreeSet::from([Grant::Message]))
        .unwrap();
    attach(&mut window, scripts);
    window.simulate_keystroke("pageup");
    window.read(|view, _| {
        assert_eq!(reader_tests::indices(view), [0]);
        assert_eq!(view.notice.as_ref().unwrap().text.as_ref(), "direction -1");
    });
    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].trigger, Trigger::Event(ScriptEvent::PageEnd));
}

#[cfg(target_os = "linux")]
#[test]
fn a_supervised_live_handler_discards_worker_failure() {
    use lt_script::{Limits, ScriptWorker};
    use std::{path::PathBuf, time::Duration};

    let program = std::env::var_os("LT_SCRIPT_WORKER")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .unwrap()
                .ancestors()
                .skip(1)
                .take(5)
                .map(|directory| directory.join("lt-script-worker"))
                .find(|path| path.is_file())
        });
    // Every load and run starts a worker process, which takes as long as the
    // machine lets it, so the time budget only bounds a hung worker. The
    // failing handler instead overruns its batch, which no load can change.
    let time = Duration::from_secs(60);
    let limits = Limits {
        time,
        operations: 2,
        ..Limits::default()
    };
    let scratch = tempfile::tempdir().unwrap();
    let (worker, first, healthy) = if let Some(program) = program {
        let worker = ScriptWorker::new(program).unwrap();
        let cancel = CancelToken::new();
        let overrun = worker
            .load(
                "OnPageChanged",
                "-- @grant message\nfor _ = 1, 3 do nv.ShowMessage('pending') end",
                time,
                &cancel,
            )
            .unwrap();
        let healthy = worker
            .load(
                "OnPageChanged",
                "-- @grant message\nnv.ShowMessage('reviewed ' .. tostring(nv.Book.ViewPages[1].Index))",
                time,
                &cancel,
            )
            .unwrap();
        (worker, overrun, Some(healthy))
    } else {
        // A crate-only build may have no worker. Exercise launch refusal
        // in that case. The workspace build supplies the real executable.
        let worker = ScriptWorker::new(scratch.path().join("missing-worker")).unwrap();
        (worker, script("OnPageChanged", SAY), None)
    };
    let mut scripts = ScriptsModel::supervised(worker, limits);
    scripts.insert(first);
    scripts
        .approve("OnPageChanged", BTreeSet::from([Grant::Message]))
        .unwrap();
    let mut app = TestApp::new();
    let mut window = reader(&mut app);
    let scripts = attach(&mut window, scripts);

    window.simulate_keystroke("pagedown");
    let recorded = runs(&mut window);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    window.read(|view, _| {
        assert_eq!(reader_tests::indices(view), [1]);
        assert!(view.notice.is_none());
    });
    let Some(healthy) = healthy else {
        assert!(matches!(
            recorded[0].outcome,
            Outcome::Failed(ScriptError::Worker(_))
        ));
        return;
    };
    assert_eq!(
        recorded[0].outcome,
        Outcome::Failed(ScriptError::BatchLimit)
    );

    window.update(|_, _, cx| {
        scripts.update(cx, |scripts, _| {
            scripts.insert(healthy);
            scripts
                .approve("OnPageChanged", BTreeSet::from([Grant::Message]))
                .unwrap();
        })
    });
    window.simulate_keystroke("pagedown");
    assert_eq!(
        runs(&mut window)[0].outcome,
        Outcome::Completed { operations: 1 }
    );
    window.read(|view, _| assert_eq!(view.notice.as_ref().unwrap().text.as_ref(), "reviewed 2"));
}
