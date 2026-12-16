//! Luau ports of NeeView 46.3 `SampleScripts/` patterns, compared on the
//! effects they commit, the values they read back and the grants they need.

use lt_command::{Argument, CommandId, ScriptEvent};
use lt_script::{
    Call, CancelToken, Grant, Limits, Operation, Outcome, Refusal, Scalar, Script, ScriptError,
    ScriptHost, Setting, Trigger,
};

use crate::common::{
    CUSTOM_SIZE_ASPECT_RATIOS, PAGE_END_ACTIONS, Reader, probe, probe_in, snapshot, snapshot_with,
};

fn set(path: &str, value: Scalar) -> Operation {
    Operation::SetConfig {
        path: path.to_owned(),
        value,
    }
}

fn assert_grants<const N: usize>(source: &str, grants: [Grant; N]) {
    let script = Script::new("Probe", source).unwrap();
    assert_eq!(script.header().grants, grants.into());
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
    assert_grants(source, [Grant::Config]);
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
fn volume_down_only_writes_a_clamp_after_crossing_zero() {
    let source = include_str!("../fixtures/luau/MediaVolumeDown.luau");
    assert_grants(source, [Grant::Config]);
    let path = "Archive.Media.Volume";
    let zero = set(path, Scalar::Number(0.0));
    for (volume, expected) in [
        (0.5, vec![set(path, Scalar::Number(0.45))]),
        (0.05, vec![zero.clone()]),
        (0.025, vec![set(path, Scalar::Number(-0.025)), zero]),
    ] {
        let state = snapshot_with(&[(path, Setting::Number(volume))]);
        assert_eq!(
            probe_in(state, source, Vec::new(), Limits::default()),
            (
                Outcome::Completed {
                    operations: expected.len(),
                },
                expected,
            ),
            "volume {volume}"
        );
    }
}

#[test]
fn page_end_action_cycles_its_members_and_reports_the_new_one() {
    let source = include_str!("../fixtures/luau/TogglePageEndAction.luau");
    assert_grants(source, [Grant::Config, Grant::Message]);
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
    assert_grants(source, [Grant::Config, Grant::Message]);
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
fn slowing_the_slideshow_reports_the_interval_it_just_wrote() {
    let source = include_str!("../fixtures/luau/SlideshowSpeedDown.luau");
    assert_grants(source, [Grant::Config, Grant::Message]);
    let path = "SlideShow.SlideShowInterval";
    for (interval, next, message) in [
        (5.0, 6.0, "Slideshow Interval = 6 sec."),
        (5.25, 6.25, "Slideshow Interval = 6.25 sec."),
    ] {
        let state = snapshot_with(&[(path, Setting::Number(interval))]);
        assert_eq!(
            probe_in(state, source, Vec::new(), Limits::default()),
            (
                Outcome::Completed { operations: 2 },
                vec![
                    set(path, Scalar::Number(next)),
                    Operation::Message(message.to_owned()),
                ]
            ),
            "interval {interval}"
        );
    }
}

#[test]
fn a_custom_width_step_comes_from_the_arguments() {
    let source = include_str!("../fixtures/luau/IncreaseCustomWidth.luau");
    assert_grants(source, [Grant::Config]);
    for (args, size) in [
        (vec![Scalar::Text("32".to_owned())], "288,256"),
        (Vec::new(), "266,256"),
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
fn base_scale_toggle_writes_the_opposite_of_either_snapshot_value() {
    let source = include_str!("../fixtures/luau/ToggleIsBaseScaleEnabled.luau");
    assert_grants(source, [Grant::Config]);
    let path = "View.IsBaseScaleEnabled";
    for enabled in [false, true] {
        let state = snapshot_with(&[(path, Setting::Bool(enabled))]);
        assert_eq!(
            probe_in(state, source, Vec::new(), Limits::default()),
            (
                Outcome::Completed { operations: 1 },
                vec![set(path, Scalar::Bool(!enabled))]
            ),
            "enabled {enabled}"
        );
    }
}

#[test]
fn a_command_without_an_action_discards_the_command_queued_before_it() {
    let source = include_str!("../fixtures/luau/ToggleFullScreenAndMediaPlay.luau");
    assert_grants(source, [Grant::Command]);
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
    let grants = [Grant::Command, Grant::Config];
    let command = Script::new("Startup", source).unwrap();
    let hook = Script::new("OnStartup", source).unwrap();
    assert_eq!(command.header().grants, grants.into());
    assert_eq!(command.event(), None);
    assert_eq!(hook.event(), Some(ScriptEvent::Startup));

    let mut host = ScriptHost::default();
    host.insert(command);
    host.insert(hook);
    // A uniform custom size, which the layout turns off.
    let mut reader = Reader::new(snapshot_with(&[(
        "ImageCustomSize.AspectRatio",
        Setting::Enum {
            value: "Origin",
            members: CUSTOM_SIZE_ASPECT_RATIOS,
        },
    )]));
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
    host.approve("Startup", grants.into()).unwrap();
    assert_eq!(
        outcome(host.dispatch(run_command(), &mut reader, &cancel)),
        Outcome::Completed { operations: 4 }
    );
    // Approving the command approves nothing else.
    assert_eq!(
        outcome(host.dispatch(start(), &mut reader, &cancel)),
        Outcome::Refused(Refusal::Unreviewed)
    );
    let focus = CommandId::FocusReader
        .spec()
        .invocation(Some(Argument::Focus {
            close_panels: true,
            toggle: true,
        }))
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
            set(
                "ImageCustomSize.AspectRatio",
                Scalar::Text("None".to_owned())
            ),
            set("ImageCustomSize.IsEnabled", Scalar::Bool(true)),
        ]
    );
}
