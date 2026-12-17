//! Luau ports of NeeView 46.3 `SampleScripts/` patterns, compared on the
//! effects they commit, the values they read back and the grants they need.

use lt_command::{Argument, CommandId, ScriptEvent};
use lt_script::{
    Call, CancelToken, Grant, Limits, Operation, Outcome, Refusal, Scalar, Script, ScriptError,
    ScriptHost, Setting, Trigger,
};

use crate::common::{
    CUSTOM_SIZE_ASPECT_RATIOS, PAGE_END_ACTIONS, Reader, probe, probe_approved, probe_in, snapshot,
    snapshot_values, snapshot_with,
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
    let path = "Archive.Media.Volume";
    let loud = snapshot_values(&[(path, Scalar::Number(0.98))]);
    assert_eq!(
        probe_in(loud, source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 2 },
            vec![
                set(path, Scalar::Number(1.03)),
                set(path, Scalar::Number(1.0)),
            ]
        )
    );
    assert_eq!(
        probe(source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 1 },
            vec![set(path, Scalar::Number(0.55))]
        )
    );
    // 0.55 + 0.05 is 0.6000000000000001 in f64; NeeView's setter rounds to 0.6.
    let mid = snapshot_values(&[(path, Scalar::Number(0.55))]);
    assert_eq!(
        probe_in(mid, source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 1 },
            vec![set(path, Scalar::Number(0.6))]
        )
    );
    let read_back = format!(
        "{source}\nassert(nv.Config.Archive.Media.Volume == 0.6)\n\
         assert(tostring(nv.Config.Archive.Media.Volume) == '0.6')\n"
    );
    assert_eq!(
        probe_in(
            snapshot_values(&[(path, Scalar::Number(0.55))]),
            &read_back,
            Vec::new(),
            Limits::default()
        ),
        (
            Outcome::Completed { operations: 1 },
            vec![set(path, Scalar::Number(0.6))]
        )
    );
    // Raw 0.950004 + 0.05 = 1.000004 > 1.0, but read-back rounding yields 1.0 so
    // the script does not emit a second clamping write.
    let near_max = snapshot_values(&[(path, Scalar::Number(0.950_004))]);
    assert_eq!(
        probe_in(near_max, source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 1 },
            vec![set(path, Scalar::Number(1.0))]
        )
    );
    // Two steps from 0.9: raw 0.9 + 0.05 + 0.05 = 1.0000000000000002 would trigger
    // a spurious clamp write without rounding on each write.
    let two_steps = "-- @grant config\n\
        nv.Config.Archive.Media.Volume += 0.05\n\
        assert(nv.Config.Archive.Media.Volume == 0.95)\n\
        nv.Config.Archive.Media.Volume += 0.05\n\
        if nv.Config.Archive.Media.Volume > 1.0 then\n\
            nv.Config.Archive.Media.Volume = 1.0\n\
        end\n";
    assert_eq!(
        probe_in(
            snapshot_values(&[(path, Scalar::Number(0.9))]),
            two_steps,
            Vec::new(),
            Limits::default()
        ),
        (
            Outcome::Completed { operations: 2 },
            vec![
                set(path, Scalar::Number(0.95)),
                set(path, Scalar::Number(1.0)),
            ]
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
        (0.6, vec![set(path, Scalar::Number(0.55))]),
        (0.5, vec![set(path, Scalar::Number(0.45))]),
        (0.05, vec![zero.clone()]),
        (0.025, vec![set(path, Scalar::Number(-0.025)), zero]),
    ] {
        let state = snapshot_values(&[(path, Scalar::Number(volume))]);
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
    let path = "SlideShow.SlideShowInterval";
    assert_eq!(
        probe(source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 2 },
            vec![
                set(path, Scalar::Number(4.0)),
                Operation::Message("Slideshow Interval = 4 sec.".to_owned()),
            ]
        )
    );
    for (interval, expected, message) in [
        (1.0, 0.1, "Slideshow Interval = 0.1 sec."),
        (0.5, 0.1, "Slideshow Interval = 0.1 sec."),
        (1.15, 0.15, "Slideshow Interval = 0.15 sec."),
    ] {
        let state = snapshot_values(&[(path, Scalar::Number(interval))]);
        assert_eq!(
            probe_in(state, source, Vec::new(), Limits::default()),
            (
                Outcome::Completed { operations: 2 },
                vec![
                    set(path, Scalar::Number(expected)),
                    Operation::Message(message.to_owned()),
                ]
            ),
            "interval {interval}"
        );
    }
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
        let state = snapshot_values(&[(path, Scalar::Number(interval))]);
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
fn base_scale_steps_write_the_book_setting_only_while_base_scaling_is_on() {
    let up = include_str!("../fixtures/luau/BaseScaleUp.luau");
    let down = include_str!("../fixtures/luau/BaseScaleDown.luau");
    let path = "BookSetting.BaseScale";
    // NeeView rounds BaseScale to five decimal places without clamping, so 0.1
    // steps down to 0 and 0.7 + 0.1 rounds cleanly to 0.8.
    for (source, scale, next) in [
        (up, 1.5, 1.6),
        (up, 0.7, 0.8),
        (down, 1.5, 1.4),
        (down, 0.3, 0.2),
        (down, 0.1, 0.0),
    ] {
        assert_grants(source, [Grant::Config]);
        for enabled in [true, false] {
            let state = snapshot_values(&[
                (path, Scalar::Number(scale)),
                ("View.IsBaseScaleEnabled", Scalar::Bool(enabled)),
            ]);
            let expected = if enabled {
                vec![set(path, Scalar::Number(next))]
            } else {
                Vec::new()
            };
            assert_eq!(
                probe_in(state, source, Vec::new(), Limits::default()),
                (
                    Outcome::Completed {
                        operations: expected.len(),
                    },
                    expected,
                ),
                "scale {scale}, enabled {enabled}"
            );
        }
    }
}

#[test]
fn resetting_the_base_scale_ignores_whether_base_scaling_is_on() {
    let source = include_str!("../fixtures/luau/ResetBaseScale.luau");
    assert_grants(source, [Grant::Config]);
    let path = "BookSetting.BaseScale";
    for enabled in [true, false] {
        let state = snapshot_values(&[
            (path, Scalar::Number(1.7)),
            ("View.IsBaseScaleEnabled", Scalar::Bool(enabled)),
        ]);
        assert_eq!(
            probe_in(state, source, Vec::new(), Limits::default()),
            (
                Outcome::Completed { operations: 1 },
                vec![set(path, Scalar::Number(1.0))]
            ),
            "enabled {enabled}"
        );
    }
}

#[test]
fn the_unsharp_mask_switches_only_while_the_resize_filter_is_on() {
    let source = include_str!("../fixtures/luau/ToggleUnsharpMask.luau");
    assert_grants(source, [Grant::Config, Grant::Message]);
    let filter = "ImageResizeFilter.IsEnabled";
    let mask = "ImageResizeFilter.IsUnsharpMaskEnabled";
    let message = |text: &str| Operation::Message(text.to_owned());
    for (filtering, masking, expected) in [
        (
            true,
            false,
            vec![set(mask, Scalar::Bool(true)), message("UnsharpMask ON")],
        ),
        (
            true,
            true,
            vec![set(mask, Scalar::Bool(false)), message("UnsharpMask OFF")],
        ),
        (false, true, vec![message("ResizeFilter is not active")]),
    ] {
        let state = || {
            snapshot_with(&[
                (filter, Setting::Bool(filtering)),
                (mask, Setting::Bool(masking)),
            ])
        };
        assert_eq!(
            probe_in(state(), source, Vec::new(), Limits::default()),
            (
                Outcome::Completed {
                    operations: expected.len(),
                },
                expected,
            ),
            "filter {filtering}, mask {masking}"
        );
        // A review without `config` still lets the warning through.
        let (outcome, operations) = probe_approved(
            state(),
            source,
            Vec::new(),
            Limits::default(),
            [Grant::Message].into(),
        );
        if filtering {
            let reason = failure(outcome);
            assert!(reason.contains("needs the `config` grant"), "{reason}");
            assert!(operations.is_empty());
        } else {
            assert_eq!(
                (outcome, operations),
                (
                    Outcome::Completed { operations: 1 },
                    vec![message("ResizeFilter is not active")]
                )
            );
        }
    }
}

#[test]
fn the_aspect_ratio_cycles_through_every_member_while_custom_size_is_on() {
    let source = include_str!("../fixtures/luau/ToggleAcpectRatio.luau");
    assert_grants(source, [Grant::Config, Grant::Message]);
    let path = "ImageCustomSize.AspectRatio";
    let ratio = |value| Setting::Enum {
        value,
        members: CUSTOM_SIZE_ASPECT_RATIOS,
    };
    let following = CUSTOM_SIZE_ASPECT_RATIOS.iter().cycle().skip(1);
    for (&current, &next) in CUSTOM_SIZE_ASPECT_RATIOS.iter().zip(following) {
        let state = snapshot_with(&[
            ("ImageCustomSize.IsEnabled", Setting::Bool(true)),
            (path, ratio(current)),
        ]);
        assert_eq!(
            probe_in(state, source, Vec::new(), Limits::default()),
            (
                Outcome::Completed { operations: 2 },
                vec![
                    set(path, Scalar::Text(next.to_owned())),
                    Operation::Message(next.to_owned()),
                ]
            ),
            "from {current}"
        );
    }
    // NeeView has no such member; the cycle starts again, as upstream's
    // indexOf of -1 does.
    let state = snapshot_with(&[
        ("ImageCustomSize.IsEnabled", Setting::Bool(true)),
        (path, ratio("Ratio_5_4")),
    ]);
    assert_eq!(
        probe_in(state, source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 2 },
            vec![
                set(path, Scalar::Text("None".to_owned())),
                Operation::Message("None".to_owned()),
            ]
        )
    );
    let state = snapshot_with(&[(path, ratio("Ratio_4_3"))]);
    assert_eq!(
        probe_in(state, source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 1 },
            vec![Operation::Message("CustomSize is not active".to_owned())]
        )
    );
}

#[test]
fn hello_world_greets_with_a_message_and_ignores_binding_tags_in_the_header() {
    let source = include_str!("../fixtures/luau/HelloWorld.luau");
    let script = Script::new("HelloWorld", source).unwrap();
    assert_eq!(script.header().name.as_deref(), Some("Hello, World!"));
    assert_eq!(
        script.header().description.as_deref(),
        Some("Greets the reader.")
    );
    assert_eq!(script.header().grants, [Grant::Message].into());
    assert_eq!(
        probe(source, Vec::new(), Limits::default()),
        (
            Outcome::Completed { operations: 1 },
            vec![Operation::Message("Hello, World!".to_owned())]
        )
    );
}

#[test]
fn dump_args_shows_the_first_argument_whatever_its_type() {
    let source = include_str!("../fixtures/luau/DumpArgs.luau");
    assert_grants(source, [Grant::Message]);
    for (args, shown) in [
        (
            vec![Scalar::Text("cover.png".to_owned()), Scalar::Bool(true)],
            "cover.png",
        ),
        (vec![Scalar::Bool(true), Scalar::Integer(2)], "true"),
        (vec![Scalar::Number(1.5)], "1.5"),
        (vec![Scalar::Integer(2)], "2"),
    ] {
        assert_eq!(
            probe(source, args, Limits::default()),
            (
                Outcome::Completed { operations: 1 },
                vec![Operation::Message(format!("Argument[0]={shown}"))]
            ),
            "{shown}"
        );
    }
    assert_eq!(
        probe(source, Vec::new(), Limits::default()),
        (Outcome::Completed { operations: 0 }, Vec::new())
    );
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
