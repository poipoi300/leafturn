use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use gpui_kit::base::test_support::texts;
use gpui_kit::{TestApp, TestAppWindow};
use lt_settings::native::SettingsFile;
use lt_settings::neeview::apply::ProfileTarget;
use lt_settings::neeview::report::DeclineCategory;
use lt_theme::{BackgroundMode, ColorToken, ThemeType};

use crate::reader::theme::{
    alpha, built_in_theme,
    chrome_contrast::{BUILT_INS, contrast, over, theme},
};

use super::*;

fn sample_neeview_dir(root: &std::path::Path) {
    fs::write(
        root.join("UserSetting.json"),
        r#"{
  "Format": "NeeView/46.3.0",
  "Config": {
    "BookSettingPolicy": {
      "Page": "RestoreOrDefaultReset",
      "PageMode": "Continue",
      "BookReadOrder": "RestoreOrContinue"
    },
    "Theme": { "ThemeType": "Light" },
    "Susie": { "IsEnabled": true }
  },
  "Commands": {
    "NextPage": { "ShortCutKey": "Right,Space" }
  },
  "ContextMenu": { "Children": [] }
}"#,
    )
    .unwrap();
    fs::write(
        root.join("History.json"),
        r#"{
  "Format": "NeeView.History/46.3.0",
  "Items": [
    {
      "Path": "D:\\Manga\\Vol 01.zip",
      "LastAccessTime": "2026-08-14T22:31:07.0000000+09:00",
      "Page": "001.jpg",
      "Props": "WidePage"
    },
    {
      "Path": "\\\\NAS\\Comics\\Vol 02.cbz",
      "LastAccessTime": "2026-08-13T08:00:00.0000000+09:00",
      "Page": "005.jpg",
      "Props": "IsWide"
    },
    {
      "Path": "relative/Vol 03.cbz",
      "LastAccessTime": "2026-08-12T08:00:00.0000000+09:00"
    }
  ],
  "BookshelfSearchHistory": ["manga"]
}"#,
    )
    .unwrap();
    fs::write(root.join("Cache.db"), b"DO_NOT_READ").unwrap();
}

fn open_wizard(
    app: &mut TestApp,
    target: ProfileTarget,
) -> (
    TestAppWindow<ImportWizardView>,
    Rc<RefCell<Vec<ImportWizardEvent>>>,
) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&events);
    app.update(gpui_kit::init);
    let mut window = app.open_window(move |window, cx| {
        let controller = ImportWizardController::new(target);
        ImportWizardView::new(
            controller,
            built_in_theme(ThemeType::Dark, true),
            window,
            cx,
        )
    });
    let root = window.root();
    app.update(|cx| {
        cx.subscribe(&root, move |_, event: &ImportWizardEvent, _| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });
    window.draw();
    (window, events)
}

#[test]
fn legacy_script_guidance_is_visible_with_omission_details_on_review() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let scripts = source.join("Scripts");
    fs::create_dir_all(&scripts).unwrap();
    let settings_path = source.join("UserSetting.json");
    let settings = r#"{
        "Format": "NeeView/46.3.0",
        "Commands": { "Script_OnPageChanged": { "Marker\n\u202e": "sample" } }
    }"#;
    fs::write(&settings_path, settings).unwrap();
    let script = format!(
        "// Synthetic\nnv.Args[nv.ShowMessage('PRIVATE_MESSAGE')]\nnv.MoveFile(a, b)\n\
         nv.Config.View[lookup('PRIVATE_INDEX')] = 1\n{}",
        "nv.Book.Path\n".repeat(190)
    );
    let path = scripts.join("OnPageChanged.nvjs");
    fs::write(&path, &script).unwrap();
    fs::write(scripts.join("TooBig.nvjs"), vec![b' '; (1 << 20) + 1]).unwrap();
    fs::write(scripts.join("...nvjs"), "").unwrap();
    for index in 1..30 {
        fs::write(scripts.join(format!("Z{index:02}.nvjs")), "").unwrap();
    }
    let target = dir.path().join("profile");
    let mut app = TestApp::new();
    let (mut window, _) = open_wizard(&mut app, ProfileTarget::single(&target));
    window.update(|view, window, cx| {
        view.begin(window, cx);
        view.set_source(source.to_str().unwrap(), window, cx);
        view.preview(window, cx).unwrap();
    });
    window.draw();
    window.update(|view, window, _| {
        assert_eq!(view.step(), WizardStep::Review);
        let painted = texts(window);
        for expected in [
            "Legacy script porting guidance",
            "Scripts/OnPageChanged.nvjs",
            "the OnPageChanged event",
            "line 2: nv.ShowMessage -> nv.ShowMessage [message]",
            "line 3: nv.MoveFile -> no replacement",
            "files grant",
            "grants for a port: message",
            "line 4: nv.Config.View[…] -> no replacement [config]",
            "Scripts/...nvjs: rename needed",
            "Rename the Luau port",
            "170 findings not listed",
            "8 scripts not listed",
            "Analysis omitted: decoded script is too large",
            r"Commands.Script_OnPageChanged.Marker\n\u{202e}",
        ] {
            assert!(
                painted.iter().any(|item| item.text().contains(expected)),
                "{expected}"
            );
        }
        assert!(!painted.iter().any(|item| item.text().contains("PRIVATE_")));
        assert!(!painted.iter().any(|item| item.text().contains('\u{202e}')));
        assert!(!painted.iter().any(|item| item.text().contains("Z22.nvjs")));
    });
    assert!(!target.exists());
    assert_eq!(fs::read_to_string(&path).unwrap(), script);
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), settings);
}

#[test]
fn wizard_walks_welcome_source_mapping_review_apply_and_idempotent_rerun() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("neeview-source");
    fs::create_dir(&source).unwrap();
    sample_neeview_dir(&source);

    let profile_dir = dir.path().join("leafturn-profile");
    let target = ProfileTarget::single(&profile_dir);

    let work = source.parent().unwrap();
    let manga_rule = format!(r"D:\Manga={}", work.join("mnt-manga").display());
    let comics_rule = format!(r"\\NAS\Comics={}", work.join("mnt-comics").display());
    let extra_rule = format!(r"E:\Extra={}", work.join("mnt-extra").display());

    let mut app = TestApp::new();
    let (mut window, events) = open_wizard(&mut app, target.clone());

    assert_eq!(window.read(|v, _| v.step()), WizardStep::Welcome);
    assert_eq!(WizardStep::Welcome.title(), "Import from NeeView");
    assert_eq!(WizardStep::Welcome.number(), 1);

    // Advance via keyboard Enter on the focused Start Import button.
    window.simulate_keystroke("enter");
    window.draw();
    assert_eq!(window.read(|v, _| v.step()), WizardStep::SourceAndMapping);

    // Reject empty or malformed mapping rules cleanly without advancing.
    window.update(|view, _, cx| {
        assert!(view.add_rule("", cx).is_err());
        assert!(view.add_rule("not-a-rule", cx).is_err());
        assert!(view.controller().error().is_some());
    });
    window.draw();

    // Configure source path and Windows drive + UNC mappings.
    window.update(|view, window, cx| {
        view.set_source(source.to_str().unwrap(), window, cx);
        view.add_rule(&manga_rule, cx).unwrap();
        view.add_rule(&comics_rule, cx).unwrap();
        view.add_rule(&extra_rule, cx).unwrap();
        view.remove_rule(2, cx);
        assert_eq!(view.controller().path_rules().len(), 2);
    });
    window.draw();

    // Run dry-run preview -> advances to Review step.
    window.update(|view, window, cx| view.preview(window, cx).unwrap());
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.step(), WizardStep::Review);
        let plan = view.controller().plan().expect("dry-run plan staged");
        assert!(plan.report.unresolved_roots.is_empty());
        assert!(
            plan.report
                .declined
                .iter()
                .any(|d| d.category == DeclineCategory::Susie)
        );
        assert!(
            plan.report
                .declined
                .iter()
                .any(|d| d.category == DeclineCategory::CacheOrBinary)
        );
    });

    window.update(|view, window, _| {
        let plan = view.controller().plan().unwrap();
        let [path] = plan.report.unresolvable.as_slice() else {
            panic!("expected one unresolvable path");
        };
        let painted = texts(window);
        for expected in ["Unresolvable paths", path.as_str()] {
            assert!(
                painted.iter().any(|item| item.text() == expected),
                "{expected}"
            );
        }
    });

    // The review is focused for keyboard scrolling. Ctrl+Enter applies.
    window.simulate_keystroke("pagedown");
    window.simulate_keystroke("ctrl-enter");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.step(), WizardStep::Complete);
        let report = view
            .controller()
            .apply_report()
            .expect("apply report recorded");
        assert!(!report.is_noop());
        assert!(report.settings_written);
        assert!(report.workspace_written);
        assert!(report.catalog_written);
    });
    assert_eq!(events.borrow().len(), 1);
    assert!(matches!(
        &events.borrow()[0],
        ImportWizardEvent::Completed(report) if !report.is_noop()
    ));

    // Verify settings.toml landed with Light theme and imported BookSettingPolicy.
    let loaded = SettingsFile::new(target.settings_path()).load().unwrap();
    assert_eq!(loaded.settings().theme, ThemeType::Light);

    // Second wizard run on the same source & rules is a strict idempotent no-op.
    let (mut second_window, second_events) = open_wizard(&mut app, target);
    second_window.update(|view, window, cx| {
        view.begin(window, cx);
        view.set_source(source.to_str().unwrap(), window, cx);
        view.add_rule(&manga_rule, cx).unwrap();
        view.add_rule(&comics_rule, cx).unwrap();
        view.preview(window, cx).unwrap();
        view.confirm_apply(window, cx).unwrap();
    });
    second_window.draw();
    assert!(matches!(
        &second_events.borrow()[0],
        ImportWizardEvent::Completed(report) if report.is_noop() && !report.workspace_written
    ));
}

#[test]
fn escape_navigates_back_and_skips_from_welcome() {
    let dir = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(dir.path().join("unused-profile"));
    let mut app = TestApp::new();
    let (mut window, events) = open_wizard(&mut app, target.clone());

    // Welcome -> SourceAndMapping -> Escape back to Welcome -> Escape skips.
    window.update(|view, window, cx| view.begin(window, cx));
    window.draw();
    assert_eq!(window.read(|v, _| v.step()), WizardStep::SourceAndMapping);

    window.simulate_keystroke("escape");
    window.draw();
    assert_eq!(window.read(|v, _| v.step()), WizardStep::Welcome);

    window.simulate_keystroke("escape");
    window.draw();
    assert!(window.read(|v, _| v.controller().is_skipped()));
    assert_eq!(events.borrow().as_slice(), &[ImportWizardEvent::Skipped]);
    assert!(!target.settings_path().exists());
    assert!(!target.needs_first_run_import());
}

#[test]
fn wizard_reports_source_errors_and_can_retry_after_a_blocked_apply() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("neeview-source");
    let target = ProfileTarget::single(dir.path().join("leafturn-profile"));
    let mut app = TestApp::new();
    let (mut window, events) = open_wizard(&mut app, target.clone());

    window.simulate_keystroke("enter");
    window.draw();
    window.update(|view, window, cx| {
        let error = view.preview(window, cx).unwrap_err();
        assert!(error.contains("Choose a NeeView profile folder or .nvzip backup"));
        assert_eq!(view.controller().error(), Some(error.as_str()));
        view.set_source(source.to_str().unwrap(), window, cx);
        assert!(view.controller().error().is_none());

        let error = view.preview(window, cx).unwrap_err();
        assert!(error.contains("cannot read"), "{error}");
        assert!(error.contains(source.to_str().unwrap()), "{error}");
        assert_eq!(view.step(), WizardStep::SourceAndMapping);
    });

    fs::create_dir(&source).unwrap();
    fs::write(source.join("UserSetting.json"), "{broken").unwrap();
    window.update(|view, window, cx| {
        let error = view.preview(window, cx).unwrap_err();
        assert!(error.starts_with("UserSetting.json:"), "{error}");
        assert!(view.controller().plan().is_none());
    });

    sample_neeview_dir(&source);
    window.update(|view, window, cx| view.preview(window, cx).unwrap());
    window.draw();
    fs::create_dir(&target.data_dir).unwrap();
    let corrupt_state = b"{broken";
    fs::write(target.import_state_path(), corrupt_state).unwrap();
    window.simulate_keystroke("ctrl-enter");
    window.read(|view, _| {
        assert_eq!(view.step(), WizardStep::Review);
        assert!(view.controller().apply_report().is_none());
        let error = view.controller().error().unwrap();
        assert!(error.contains("existing neeview-import-state.json could not be read safely"));
    });
    assert_eq!(fs::read(target.import_state_path()).unwrap(), corrupt_state);
    assert!(!target.settings_path().exists());
    assert!(!target.library_path().exists());
    assert!(events.borrow().is_empty());

    fs::write(
        target.import_state_path(),
        br#"{"schema_version":1,"sources":[],"search_histories":{}}"#,
    )
    .unwrap();
    window.simulate_keystroke("escape");
    window.draw();
    window.read(|view, _| {
        assert_eq!(view.step(), WizardStep::SourceAndMapping);
        assert!(view.controller().error().is_none());
    });
    window.simulate_keystroke("ctrl-enter");
    window.draw();
    assert_eq!(window.read(|view, _| view.step()), WizardStep::Review);
    window.simulate_keystroke("ctrl-enter");
    assert_eq!(window.read(|view, _| view.step()), WizardStep::Complete);
    assert!(matches!(
        events.borrow().as_slice(),
        [ImportWizardEvent::Completed(report)] if report.settings_written && report.catalog_written
    ));
}

#[test]
fn wizard_dismissal_failure_keeps_the_wizard_open_until_the_data_path_is_usable() {
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("blocked-data");
    fs::write(&blocked, "existing file").unwrap();
    let target = ProfileTarget::new(dir.path().join("config"), &blocked);
    let mut app = TestApp::new();
    let (mut window, events) = open_wizard(&mut app, target.clone());

    window.simulate_keystroke("escape");
    window.read(|view, _| {
        assert_eq!(view.step(), WizardStep::Welcome);
        assert!(!view.controller().is_skipped());
        let error = view.controller().error().unwrap();
        assert!(error.starts_with("Could not save the import dismissal:"));
    });
    assert_eq!(fs::read_to_string(&blocked).unwrap(), "existing file");
    assert!(events.borrow().is_empty());

    fs::rename(&blocked, dir.path().join("saved-file")).unwrap();
    window.simulate_keystroke("escape");
    assert_eq!(events.borrow().as_slice(), &[ImportWizardEvent::Skipped]);
    assert!(!target.needs_first_run_import());
}

#[test]
fn wizard_theme_tokens_meet_wcag_contrast_across_all_built_in_themes() {
    for (name, choice) in BUILT_INS {
        let reader_theme = theme(choice);
        let ink = reader_theme.color(ColorToken::OsdForeground);
        let surface = over(
            reader_theme.osd_background(BackgroundMode::Themed),
            1.0,
            [0.0; 3],
        );
        let primary_fill = over(ink, alpha::SELECTED_FILL, surface);
        for (fill_name, base) in [("surface", surface), ("primary button fill", primary_fill)] {
            for (label, opacity, minimum) in [
                ("body text", 1.0, 4.5),
                ("muted text", alpha::MUTED_TEXT, 4.5),
                ("control boundary", alpha::HOVER_BORDER, 3.0),
            ] {
                let ratio = contrast(over(ink, opacity, base), base);
                assert!(
                    ratio >= minimum,
                    "{name}: {label} on {fill_name} is {ratio:.2}:1 (needs {minimum}:1)"
                );
            }
        }
    }
}

#[test]
fn the_wizard_window_carries_leafturns_app_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = crate::reader::AccessKitApp::new();
    let window = app.update(|cx| {
        ImportWizardView::open(
            ProfileTarget::single(dir.path()),
            ImportWizardView::default_theme(),
            cx,
        )
        .unwrap()
    });
    assert_eq!(
        app.app_id(window.into()).as_deref(),
        Some(lt_platform::APP_ID),
        "the desktop groups and names the wizard as Leafturn"
    );
}
