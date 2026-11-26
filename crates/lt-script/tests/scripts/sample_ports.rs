//! Luau ports of NeeView 46.3 `SampleScripts/` patterns, compared on the
//! effects they commit, the values they read back and the grants they need.

use lt_command::{ScriptEvent, resolve_neeview};
use lt_script::{
    Call, CancelToken, Grant, Limits, Operation, Outcome, Refusal, Scalar, Script, ScriptError,
    ScriptHost, Setting, Trigger,
};

use crate::common::{PAGE_END_ACTIONS, Reader, probe, probe_in, snapshot, snapshot_with};

fn set(path: &str, value: Scalar) -> Operation {
    Operation::SetConfig {
        path: path.to_owned(),
        value,
    }
}

fn failure(outcome: Outcome) -> String {
    match outcome {
        Outcome::Failed(ScriptError::Runtime(message)) => message,
        other => panic!("expected a script error, got {other:?}"),
    }
}

#[test]
fn a_volume_step_reads_its_own_write_to_clamp_it() {
    let source = include_str!("../fixtures/luau/MediaVolumeUp.luau");
    let loud = snapshot_with(&[("Archive.Media.Volume", Setting::Number(0.98))]);
    assert_eq!(
        probe_in(loud, source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 2 },
            vec![
                set("Archive.Media.Volume", Scalar::Number(0.98 + 0.05)),
                set("Archive.Media.Volume", Scalar::Number(1.0)),
            ]
        )
    );
    assert_eq!(
        probe(source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 1 },
            vec![set("Archive.Media.Volume", Scalar::Number(0.5 + 0.05))]
        )
    );
}

#[test]
fn page_end_action_cycles_its_members_and_reports_the_new_one() {
    let source = include_str!("../fixtures/luau/TogglePageEndAction.luau");
    for (current, next) in [("Loop", "NextBook"), ("Dialog", "None"), ("None", "Loop")] {
        let setting = Setting::Enum {
            value: current,
            members: PAGE_END_ACTIONS,
        };
        let state = snapshot_with(&[("Book.PageEndAction", setting)]);
        assert_eq!(
            probe_in(state, source, Vec::new(), Limits::default()),
            (
                Outcome::Completed { operations: 2 },
                vec![
                    set("Book.PageEndAction", Scalar::Text(next.to_owned())),
                    Operation::Message(format!("PageEnd: {next}")),
                ]
            )
        );
    }
}

#[test]
fn a_slideshow_interval_reads_back_as_neeview_prints_it() {
    let source = include_str!("../fixtures/luau/SlideshowSpeedUp.luau");
    assert_eq!(
        probe(source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 2 },
            vec![
                set("SlideShow.SlideShowInterval", Scalar::Number(4.0)),
                Operation::Message("Slideshow Interval = 4 sec.".to_owned()),
            ]
        )
    );
}

#[test]
fn a_custom_width_step_comes_from_the_arguments() {
    let source = include_str!("../fixtures/luau/IncreaseCustomWidth.luau");
    for (args, size) in [
        (vec![Scalar::Text("32".to_owned())], "544,512"),
        (Vec::new(), "522,512"),
    ] {
        assert_eq!(
            probe(source, args, Limits::default()),
            (
                Outcome::Completed { operations: 1 },
                vec![set("ImageCustomSize.Size", Scalar::Text(size.to_owned()))]
            )
        );
    }
    let (outcome, operations) = probe(
        source,
        vec![Scalar::Text("wide".to_owned())],
        Limits::default(),
    );
    assert!(failure(outcome).contains("the argument is a number of pixels"));
    assert!(operations.is_empty());
}

#[test]
fn a_toggle_writes_the_opposite_of_what_it_reads() {
    let source = "-- @grant config\nnv.Config.View.IsBaseScaleEnabled = not nv.Config.View.IsBaseScaleEnabled\n";
    assert_eq!(
        probe(source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 1 },
            vec![set("View.IsBaseScaleEnabled", Scalar::Bool(false))]
        )
    );
}

#[test]
fn a_command_without_an_action_discards_the_command_queued_before_it() {
    let source = include_str!("../fixtures/luau/ToggleFullScreenAndMediaPlay.luau");
    let (outcome, operations) = probe(source, Vec::new(), Limits::default());
    let message = failure(outcome);
    assert!(
        message.contains("`ToggleMediaPlay` has no Leafturn action until Phase 3"),
        "{message}"
    );
    assert!(operations.is_empty());
}

#[test]
fn a_denied_grant_fails_the_run_and_discards_what_it_queued() {
    let mut host = ScriptHost::default();
    let source = include_str!("../fixtures/luau/TogglePageEndAction.luau");
    host.insert(Script::new("TogglePageEndAction", source).unwrap());
    host.approve("TogglePageEndAction", [Grant::Config].into())
        .unwrap();
    let mut reader = Reader::new(snapshot());
    let call = Call::new(Trigger::Command("TogglePageEndAction".to_owned()));
    let runs = host.dispatch(call, &mut reader, &CancelToken::new());
    let message = failure(runs[0].outcome.clone());
    assert!(
        message.contains(
            "nv.ShowMessage needs the `message` grant, which this script's review does not allow"
        ),
        "{message}"
    );
    assert!(reader.batches.is_empty());
}

#[test]
fn startup_is_a_command_and_startup_hooks_stay_disabled_until_reviewed() {
    let source = include_str!("../fixtures/luau/Startup.luau");
    let command = Script::new("Startup", source).unwrap();
    let hook = Script::new("OnStartup", source).unwrap();
    assert_eq!(command.event(), None);
    assert_eq!(hook.event(), Some(ScriptEvent::Startup));

    let mut host = ScriptHost::default();
    host.insert(command);
    host.insert(hook);
    let mut reader = Reader::new(snapshot());
    let cancel = CancelToken::new();
    let start = || Call::new(Trigger::Event(ScriptEvent::Startup));
    let run_command = || Call::new(Trigger::Command("Startup".to_owned()));
    let outcome = |runs: Vec<lt_script::Run>| {
        assert_eq!(runs.len(), 1);
        runs[0].outcome.clone()
    };

    assert_eq!(
        outcome(host.dispatch(start(), &mut reader, &cancel)),
        Outcome::Refused(Refusal::Unreviewed)
    );
    assert_eq!(
        outcome(host.dispatch(run_command(), &mut reader, &cancel)),
        Outcome::Refused(Refusal::Unreviewed)
    );
    host.approve("Startup", [Grant::Command, Grant::Config].into())
        .unwrap();
    assert_eq!(
        outcome(host.dispatch(run_command(), &mut reader, &cancel)),
        Outcome::Completed { operations: 3 }
    );
    // Approving the command approves nothing else.
    assert_eq!(
        outcome(host.dispatch(start(), &mut reader, &cancel)),
        Outcome::Refused(Refusal::Unreviewed)
    );
    let focus = resolve_neeview("FocusMainView")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(reader.batches.len(), 1);
    assert_eq!(
        reader.batches[0].trigger,
        Trigger::Command("Startup".to_owned())
    );
    assert_eq!(
        reader.batches[0].operations,
        [
            Operation::Execute(focus),
            set("ImageCustomSize.Size", Scalar::Text("512,512".to_owned())),
            set("ImageCustomSize.IsEnabled", Scalar::Bool(true)),
        ]
    );
}
