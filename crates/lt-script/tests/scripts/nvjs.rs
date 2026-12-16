//! The report-only `.nvjs` importer on scripts shaped like NeeView's
//! samples: what runs each one, what a Luau port replaces line by line, the
//! grants it declares, and which lines need a decision.

use lt_command::ScriptEvent;
use lt_script::nvjs_report::Report;
use lt_script::{Grant, Trigger};

fn report(name: &str, source: &str) -> Report {
    // A backup names folder entries with a backslash; the path stays as found.
    let path = format!("Scripts\\{name}.nvjs");
    let report = Report::new(path.clone(), source);
    assert_eq!(report.path, path);
    report
}

/// Line, member as written, and its replacement, for each finding.
fn lines(report: &Report) -> Vec<(usize, &str, Option<&str>)> {
    report
        .findings
        .iter()
        .map(|finding| {
            (
                finding.line,
                finding.member.as_str(),
                finding.replacement.as_deref(),
            )
        })
        .collect()
}

#[test]
fn a_page_change_script_needs_a_decision_for_its_file_check() {
    let report = report(
        "OnPageChanged",
        include_str!("../fixtures/nvjs/OnPageChanged.nvjs"),
    );
    assert_eq!(report.trigger, Trigger::Event(ScriptEvent::PageChanged));
    assert_eq!(
        lines(&report),
        [
            (5, "nv.Book.ViewPages[0]", Some("nv.Book.ViewPages[1]")),
            (6, "System.IO.File.Exists", None),
            (
                10,
                "nv.Config.Background.BackgroundType",
                Some("nv.Config.Background.BackgroundType")
            ),
        ]
    );
    assert_eq!(report.grants(), [Grant::Config].into());
    assert!(!report.portable());
    assert!(report.guide().contains("does not run it again"));
}

#[test]
fn a_book_loaded_script_reports_what_scripts_cannot_change_yet() {
    let report = report(
        "OnBookLoaded",
        include_str!("../fixtures/nvjs/OnBookLoaded.nvjs"),
    );
    assert_eq!(report.trigger, Trigger::Event(ScriptEvent::BookLoaded));
    assert_eq!(
        lines(&report),
        [
            (4, "nv.Book.Path", Some("nv.Book.Path")),
            (5, "nv.Command.NextScrollPage.Parameter", None),
            (6, "nv.Command.NextPage.ShortCutKey", None),
            (7, "nv.Book.IsNew", Some("nv.Book.IsNew")),
            (8, "nv.Book.Config", None),
        ]
    );
    assert!(report.grants().is_empty());
}

#[test]
fn startup_is_reported_as_a_command_not_the_startup_event() {
    let report = report("Startup", include_str!("../fixtures/nvjs/Startup.nvjs"));
    assert_eq!(report.trigger, Trigger::Command("Startup".to_owned()));
    assert_eq!(
        lines(&report),
        [
            (4, "nv.Command.FocusMainView.Patch", None),
            (
                5,
                "nv.Config.ImageCustomSize.Size",
                Some("nv.Config.ImageCustomSize.Size")
            ),
            (
                6,
                "nv.Config.ImageCustomSize.IsEnabled",
                Some("nv.Config.ImageCustomSize.IsEnabled")
            ),
        ]
    );
    assert_eq!(report.grants(), [Grant::Config].into());
    assert!(report.guide().contains("not the OnStartup event"));
    let patch_note = report.findings[0].note.as_deref().unwrap();
    assert!(patch_note.contains("complete parameter table to :Execute(...)"));
    assert!(patch_note.contains("SDK definitions"));
}

#[test]
fn a_volume_step_ports_with_the_config_and_message_grants() {
    let report = report(
        "VolumeStep",
        include_str!("../fixtures/nvjs/VolumeStep.nvjs"),
    );
    assert_eq!(report.trigger, Trigger::Command("VolumeStep".to_owned()));
    assert_eq!(
        lines(&report),
        [
            (5, "nv.Args.length", Some("#nv.Args")),
            (5, "nv.Args[0]", Some("nv.Args[1]")),
            (
                6,
                "nv.Config.Archive.Media.Volume",
                Some("nv.Config.Archive.Media.Volume")
            ),
            (
                7,
                "nv.Config.Archive.Media.Volume",
                Some("nv.Config.Archive.Media.Volume")
            ),
            (
                7,
                "nv.Config.Archive.Media.Volume",
                Some("nv.Config.Archive.Media.Volume")
            ),
            (8, "nv.ShowMessage", Some("nv.ShowMessage")),
            (
                8,
                "nv.Config.Archive.Media.Volume",
                Some("nv.Config.Archive.Media.Volume")
            ),
        ]
    );
    assert_eq!(report.grants(), [Grant::Config, Grant::Message].into());
    assert!(report.portable());
}

#[test]
fn file_moves_programs_dialogs_and_engine_globals_have_no_replacement() {
    let report = report("Transfer", include_str!("../fixtures/nvjs/Transfer.nvjs"));
    assert_eq!(
        lines(&report),
        [
            (4, "nv.ShowDialog", None),
            (5, "nv.Book.Path", Some("nv.Book.Path")),
            (
                6,
                "nv.Command.NextBook.Execute",
                Some("nv.Command.NextBook:Execute()")
            ),
            (7, "nv.MoveFile", None),
            (9, "system", None),
            (
                9,
                "nv.Book.ViewPages[0].Path",
                Some("nv.Book.ViewPages[1].Path")
            ),
            (10, "log", None),
            (11, "sleep", None),
            (12, "include", None),
        ]
    );
    assert_eq!(report.grants(), [Grant::Command].into());
    assert!(!report.portable());
    let text = report.to_string();
    assert!(text.starts_with("Scripts\\Transfer.nvjs: run by the Script_Transfer command\n"));
    assert!(text.contains(
        "line 6: nv.Command.NextBook.Execute -> nv.Command.NextBook:Execute() [command]"
    ));
}

#[test]
fn saving_settings_other_programs_and_the_bookshelf_have_no_replacement_yet() {
    let report = report("Elsewhere", include_str!("../fixtures/nvjs/Elsewhere.nvjs"));
    assert_eq!(
        lines(&report),
        [
            (4, "nv.Command.SaveSetting.Execute", None),
            (10, "nv.Command.OpenExternalApp.Patch", None),
            (11, "nv.ShowToast", Some("nv.ShowToast")),
            (11, "nv.Book.Path", Some("nv.Book.Path")),
            (12, "nv.Bookshelf", None),
            (13, "nv.Bookshelf", None),
            (
                13,
                "nv.Config.Bookshelf.Home",
                Some("nv.Config.Bookshelf.Home")
            ),
        ]
    );
    assert_eq!(report.grants(), [Grant::Message].into());
    assert!(!report.portable());
    let text = report.to_string();
    assert!(text.contains(
        "line 10: nv.Command.OpenExternalApp.Patch -> no replacement \
         (`OpenExternalApp` has no Leafturn action until the library beta)"
    ));
    assert!(text.contains("line 12: nv.Bookshelf -> no replacement (panel and collection accessors arrive with their panels)"));
}
