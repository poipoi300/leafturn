use lt_core::effect::{
    Argb, ColorizePoint, Effect, EffectType, MAX_POINTS, MIN_POINTS, ParamValue,
};
use lt_core::geom::Point;

use super::*;

fn field(effect: &Effect, label: &str) -> Field {
    *fields(effect)
        .iter()
        .find(|field| field.label() == label)
        .unwrap_or_else(|| panic!("{} has no field {label}", effect.kind().name()))
}

#[test]
fn every_effect_lists_its_parameters_as_fields() {
    let counts: Vec<_> = EffectType::ALL
        .iter()
        .map(|kind| (kind.name(), fields(&kind.default_effect()).len()))
        .collect();
    assert_eq!(
        counts,
        [
            ("Level", 5),
            ("Hsv", 3),
            ("ColorSelect", 3),
            // Five default points, each with a colour and a strength, the
            // two point buttons and the luminance weight.
            ("Colorize", 13),
            ("Blur", 1),
            ("Bloom", 5),
            ("Monochrome", 1),
            ("ColorTone", 4),
            ("Sharpen", 2),
            ("Embossed", 3),
            ("Pixelate", 1),
            ("Magnify", 5),
            ("Ripple", 5),
            ("Swirl", 3),
        ]
    );
    let swirl = EffectType::Swirl.default_effect();
    let labels: Vec<_> = fields(&swirl).iter().map(|field| field.label()).collect();
    assert_eq!(labels, ["Center X", "Center Y", "Twist amount"]);
    // Every field fits the panel's focus handles.
    let mut colorize = EffectType::Colorize.default_effect();
    while change_field(&mut colorize, Field::AddPoint, Change::Press) {}
    assert_eq!(fields(&colorize).len(), MAX_FIELDS);
}

#[test]
fn numbers_step_from_the_nearest_step_within_their_bounds() {
    assert!((stepped(0.333, 0.01, 1) - 0.34).abs() < 1e-12);
    assert!((stepped(0.336, 0.01, -1) - 0.33).abs() < 1e-12);
    assert!((stepped(5.0, 1.0, -10) + 5.0).abs() < 1e-12);

    let mut blur = EffectType::Blur.default_effect();
    let radius = field(&blur, "Radius");
    assert_eq!(radius.range(), Some((0.0, 100.0, 1.0)));
    assert!(change_field(&mut blur, radius, Change::Step(PAGE_STEPS)));
    assert_eq!(number(&blur, radius), Some(15.0));
    assert!(change_field(&mut blur, radius, Change::Highest));
    assert!(
        !change_field(&mut blur, radius, Change::Step(1)),
        "at the top"
    );
    assert_eq!(number(&blur, radius), Some(100.0));
    assert!(change_field(&mut blur, radius, Change::Lowest));
    assert_eq!(number(&blur, radius), Some(0.0));
    assert!(!change_field(
        &mut blur,
        radius,
        Change::Color(Argb::new(255, 0, 0, 0))
    ));
    assert!(!change_field(&mut blur, radius, Change::Press));

    // Steps land on five decimal places, as upstream rounds every edit.
    let mut hsv = EffectType::Hsv.default_effect();
    let saturation = field(&hsv, "Saturation");
    for _ in 0..3 {
        change_field(&mut hsv, saturation, Change::Step(1));
    }
    assert_eq!(hsv.get("Saturation"), Some(ParamValue::Number(0.03)));

    // Moving Level's black point keeps its centre where it was relative to
    // the points, as upstream's setter does.
    let mut level = EffectType::Level.default_effect();
    let black = field(&level, "Black");
    assert!(change_field(&mut level, black, Change::Step(50)));
    assert_eq!(level.get("Black"), Some(ParamValue::Number(0.5)));
    assert_eq!(level.get("Center"), Some(ParamValue::Number(0.75)));
}

#[test]
fn points_move_one_coordinate_at_a_time() {
    let mut ripple = EffectType::Ripple.default_effect();
    let x = field(&ripple, "Center X");
    let y = field(&ripple, "Center Y");
    assert!(change_field(&mut ripple, x, Change::Step(-10)));
    assert!(change_field(&mut ripple, y, Change::Highest));
    assert_eq!(
        ripple.get("Center"),
        Some(ParamValue::Point(Point::new(0.4, 1.0)))
    );
    assert_eq!(number(&ripple, y), Some(1.0));
    assert!(
        !change_field(&mut ripple, y, Change::Step(1)),
        "at the edge"
    );
    assert_eq!(x.range(), Some((0.0, 1.0, COORDINATE_STEP)));
}

#[test]
fn colours_come_from_swatches_and_colorize_keeps_two_to_ten_points() {
    let mut tone = EffectType::ColorTone.default_effect();
    let dark = field(&tone, "Dark color");
    assert!(dark.is_color() && dark.range().is_none());
    assert_eq!(color_name(color(&tone, dark).unwrap()), "Moss");
    let red = SWATCHES[10].1;
    assert!(change_field(&mut tone, dark, Change::Color(red)));
    assert_eq!(tone.get("DarkColor"), Some(ParamValue::Color(red)));
    assert!(
        !change_field(&mut tone, dark, Change::Color(red)),
        "unchanged"
    );
    assert!(!change_field(&mut tone, dark, Change::Step(1)));
    assert_eq!(color_name(Argb::new(0x80, 1, 2, 3)), "#80010203");

    let mut colorize = EffectType::Colorize.default_effect();
    let first = field(&colorize, "Point 1 color");
    let strength = field(&colorize, "Point 1 strength");
    assert_eq!(color(&colorize, first), Some(Argb::new(0xFF, 0, 0, 0)));
    assert!(change_field(&mut colorize, first, Change::Color(red)));
    assert!(change_field(&mut colorize, strength, Change::Step(-5)));
    let ParamValue::Points(points) = colorize.get("Points").unwrap() else {
        unreachable!("Colorize has points");
    };
    assert_eq!(points[0], ColorizePoint::new(red, 2.5));
    assert!(change_field(&mut colorize, strength, Change::Highest));
    assert_eq!(number(&colorize, strength), Some(10.0));

    // Points are added after the last, with its colour, up to ten.
    let count = |effect: &Effect| fields(effect).len();
    let before = count(&colorize);
    assert!(change_field(&mut colorize, Field::AddPoint, Change::Press));
    assert_eq!(count(&colorize), before + 2);
    while change_field(&mut colorize, Field::AddPoint, Change::Press) {}
    assert_eq!(points_of(&colorize), MAX_POINTS);
    assert!(!change_field(
        &mut colorize,
        Field::AddPoint,
        Change::Step(1)
    ));
    while change_field(&mut colorize, Field::RemovePoint, Change::Press) {}
    assert_eq!(points_of(&colorize), MIN_POINTS);

    // A field that is not there changes nothing.
    assert!(!change_field(
        &mut colorize,
        Field::PointColor(5),
        Change::Color(red)
    ));
    assert!(!change_field(
        &mut colorize,
        Field::PointStrength(5),
        Change::Step(1)
    ));
    assert_eq!(number(&colorize, Field::PointStrength(5)), None);
    assert_eq!(color(&colorize, Field::PointColor(5)), None);
    let mut blur = EffectType::Blur.default_effect();
    assert!(!change_field(&mut blur, Field::AddPoint, Change::Press));
    assert!(!change_field(&mut blur, dark, Change::Color(red)));
    assert!(!change_field(
        &mut blur,
        field(&ripple_default(), "Center X"),
        Change::Step(1)
    ));
    assert_eq!(color(&blur, Field::PointColor(0)), None);
}

fn ripple_default() -> Effect {
    EffectType::Ripple.default_effect()
}

fn points_of(effect: &Effect) -> usize {
    points(effect).len()
}

#[test]
fn numbers_show_the_decimals_of_their_step() {
    assert_eq!(format_number(5.0, 1.0), "5");
    assert_eq!(format_number(0.5, 0.01), "0.50");
    assert_eq!(format_number(0.105, 0.005), "0.105");
    assert_eq!(format_number(1.25, 0.05), "1.25");
    assert_eq!(format_number(-0.0, 0.01), "0.00");
    // An imported value between steps shows its own decimals.
    assert_eq!(format_number(0.12345, 0.01), "0.12345");
    // A step finer than upstream's five places shows five.
    assert_eq!(format_number(0.5, 0.000_001), "0.50000");
}

#[test]
fn choice_keys_wrap_and_number_keys_step() {
    assert_eq!(cycle("right", Some(0), 3), Some(1));
    assert_eq!(cycle("down", Some(2), 3), Some(0));
    assert_eq!(cycle("left", Some(0), 3), Some(2));
    assert_eq!(cycle("up", Some(2), 3), Some(1));
    assert_eq!(cycle("home", Some(2), 3), Some(0));
    assert_eq!(cycle("end", Some(0), 3), Some(2));
    assert_eq!(cycle("right", None, 3), Some(0));
    assert_eq!(cycle("left", None, 3), Some(2));
    assert_eq!(cycle("x", Some(1), 3), None);
    assert_eq!(cycle("right", None, 0), None);

    assert_eq!(number_change("left"), Some(Change::Step(-1)));
    assert_eq!(number_change("up"), Some(Change::Step(1)));
    assert_eq!(number_change("pagedown"), Some(Change::Step(-PAGE_STEPS)));
    assert_eq!(number_change("pageup"), Some(Change::Step(PAGE_STEPS)));
    assert_eq!(number_change("home"), Some(Change::Lowest));
    assert_eq!(number_change("end"), Some(Change::Highest));
    assert_eq!(number_change("space"), None);

    assert_eq!(kind_label(None), "None");
    assert_eq!(kind_label(Some(EffectType::ColorSelect)), "Color select");
    assert_eq!(kinds().count(), 15);
}

#[test]
fn a_custom_colour_is_the_last_choice_of_its_group_and_the_keyboard_reaches_it() {
    let custom = Argb::new(0xFF, 0x12, 0x34, 0x56);
    assert_eq!(palette(None).len(), SWATCHES.len());
    assert_eq!(palette(Some(SWATCHES[3].1)).len(), SWATCHES.len());
    let choices = palette(Some(custom));
    assert_eq!(choices.len(), SWATCHES.len() + 1);
    assert_eq!(
        choices[SWATCHES.len()],
        ("Custom #FF123456".to_owned(), custom)
    );

    // The group's range includes the custom swatch: End stops on it rather
    // than jumping to Magenta, and the arrows wrap around it.
    let last = Some(choices.len() - 1);
    assert_eq!(cycle("end", last, choices.len()), last);
    assert_eq!(cycle("left", last, choices.len()), Some(SWATCHES.len() - 1));
    assert_eq!(cycle("right", last, choices.len()), Some(0));
    assert_eq!(
        cycle("end", Some(2), SWATCHES.len()),
        Some(SWATCHES.len() - 1)
    );
}

#[test]
fn a_colour_group_shows_one_ring_for_the_keyboard() {
    use super::panel::{group_ring, swatch_ring};

    let some = Some(SWATCHES[0].1);
    // The group draws its own ring only when no swatch is checked to carry
    // it; a checked swatch, built in or custom, carries it otherwise.
    assert!(group_ring(true, None));
    assert!(!group_ring(false, None));
    assert!(!group_ring(true, some));
    assert!(!group_ring(true, Some(Argb::new(0xFF, 1, 2, 3))));
    // A swatch is ringed when it is checked and the group has the keyboard:
    // being checked alone is not the keyboard's place.
    assert!(swatch_ring(true, true));
    assert!(!swatch_ring(true, false));
    assert!(!swatch_ring(false, true));
}

mod reader {
    use std::{
        num::NonZeroUsize,
        path::Path,
        sync::{Arc, Mutex},
    };

    use gpui_kit::{Entity, KeyUpEvent, Keystroke, Role, TestApp, TestAppWindow};
    use lt_command::{Argument, CommandId, ToggleMode};
    use lt_core::{
        book_setting::BookSetting,
        effect::{EffectLayer, EffectProfile, EffectProfiles, EffectStack, EffectType},
    };
    use lt_settings::native::{NativeSettings, SettingsFile};

    use super::*;
    use crate::reader::{
        DecodeJob, DecodeUrgency, DetailHint, Quality, ReaderOptions, ReaderView, ScheduledBook,
        Shown,
        accessibility::tree::AccessKitApp,
        settings::SettingsModel,
        tests::{ScheduledTestBook, indices, page},
    };

    /// The default profile, off with an empty layer; "Mono", on with a
    /// Monochrome layer; and "Soft", off with a Blur under an empty layer.
    pub(super) fn profiles() -> EffectProfiles {
        let layer = |kind: EffectType| EffectLayer {
            enabled: true,
            effect: Some(kind.default_effect()),
        };
        EffectProfiles {
            id_counter: 2,
            profiles: vec![
                EffectProfile::default(),
                EffectProfile {
                    id: 1,
                    name: "Mono".into(),
                    effects: EffectStack {
                        enabled: true,
                        layers: vec![layer(EffectType::Monochrome)],
                    },
                },
                EffectProfile {
                    id: 2,
                    name: "Soft".into(),
                    effects: EffectStack {
                        enabled: false,
                        layers: vec![EffectLayer::default(), layer(EffectType::Blur)],
                    },
                },
            ],
        }
    }

    fn settings() -> NativeSettings {
        NativeSettings {
            effect_profiles: profiles(),
            ..NativeSettings::default()
        }
    }

    fn install(app: &mut TestApp, file: Option<&Path>) -> Entity<SettingsModel> {
        app.update(|cx| SettingsModel::install(settings(), file.map(Path::to_path_buf), cx))
    }

    fn options(profile: i32) -> ReaderOptions {
        ReaderOptions {
            book: BookSetting {
                effect_profile_id: profile,
                ..BookSetting::default()
            },
            ..ReaderOptions::default()
        }
    }

    fn reader(app: &mut TestApp, profile: i32) -> TestAppWindow<ReaderView> {
        let mut window = app.open_window(move |window, cx| {
            ReaderView::with_options(
                "Effects".into(),
                options(profile),
                || Ok((3.try_into().unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        });
        window.draw();
        window
    }

    fn run(
        window: &mut TestAppWindow<ReaderView>,
        id: CommandId,
        argument: Option<Argument>,
    ) -> bool {
        let command = id.spec().invocation(argument).unwrap();
        let handled =
            window.update(|view, window, cx| view.dispatch_registered(command, window, cx));
        window.draw();
        handled
    }

    fn toggle(mode: ToggleMode) -> Option<Argument> {
        Some(Argument::Toggle(mode))
    }

    fn notice(window: &TestAppWindow<ReaderView>) -> Option<String> {
        window.read(|view, _| view.notice.as_ref().map(|notice| notice.text.to_string()))
    }

    fn profile(window: &TestAppWindow<ReaderView>) -> (i32, i32) {
        window.read(|view, _| {
            (
                view.effects.profile_id(),
                view.transforms.book.effect_profile_id,
            )
        })
    }

    fn model_profiles(window: &TestAppWindow<ReaderView>) -> EffectProfiles {
        window.read(|_, cx| {
            SettingsModel::global(cx)
                .unwrap()
                .read(cx)
                .settings()
                .effect_profiles
                .clone()
        })
    }

    fn stack(window: &TestAppWindow<ReaderView>) -> EffectStack {
        window.read(|view, _| view.effects.profile().effects.clone())
    }

    fn focus(window: &mut TestAppWindow<ReaderView>, control: Control) {
        window.update(|view, window, cx| view.effects.focus(control).focus(window, cx));
        window.draw();
    }

    fn focused(window: &mut TestAppWindow<ReaderView>, control: Control) -> bool {
        window.update(|view, window, _| view.effects.focus(control).is_focused(window))
    }

    /// Presses and releases `key`, as activating the focused control does.
    fn press(window: &mut TestAppWindow<ReaderView>, key: &'static str) {
        window.simulate_keystroke(key);
        window.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse(key).unwrap(),
        });
        window.draw();
    }

    #[test]
    fn effect_commands_switch_and_choose_the_profile_and_say_so() {
        let mut app = TestApp::new();
        install(&mut app, None);
        let mut window = reader(&mut app, 1);
        let other = reader(&mut app, 0);
        assert_eq!(profile(&window), (1, 1));
        window.read(|view, _| {
            assert!(view.window_state().effects_enabled);
            assert_eq!(view.effects.chain().passes().len(), 1);
        });
        window.update(|view, window, cx| {
            assert_eq!(view.command_state(window, cx).effect_profiles, [0, 1, 2]);
        });

        // The switch belongs to the profile, so every reader using it follows.
        assert!(run(
            &mut window,
            CommandId::ToggleEffects,
            toggle(ToggleMode::Toggle)
        ));
        assert_eq!(notice(&window).as_deref(), Some("Effects off"));
        assert!(!model_profiles(&window).get(1).unwrap().effects.enabled);
        other.read(|view, _| {
            assert!(!view.effects.profiles.get(1).unwrap().effects.enabled);
            assert!(!view.window_state().effects_enabled, "it uses the default");
        });
        assert!(run(
            &mut window,
            CommandId::ToggleEffects,
            toggle(ToggleMode::On)
        ));
        assert_eq!(notice(&window).as_deref(), Some("Effects on"));
        assert!(run(
            &mut window,
            CommandId::ToggleEffects,
            toggle(ToggleMode::On)
        ));
        assert!(window.read(|view, _| view.window_state().effects_enabled));

        // The profile commands step through the list, wrapping at its ends,
        // and the book records the profile it uses.
        assert!(run(&mut window, CommandId::NextEffectProfile, None));
        assert_eq!(profile(&window), (2, 2));
        assert_eq!(notice(&window).as_deref(), Some("Effect profile: Soft"));
        assert!(run(&mut window, CommandId::NextEffectProfile, None));
        assert_eq!(profile(&window), (0, 0));
        assert_eq!(notice(&window).as_deref(), Some("Effect profile: Default"));
        assert!(run(&mut window, CommandId::PreviousEffectProfile, None));
        assert_eq!(profile(&window), (2, 2));
        assert!(run(
            &mut window,
            CommandId::SetEffectProfile,
            Some(Argument::EffectProfile(1))
        ));
        assert_eq!(profile(&window), (1, 1));
        assert_eq!(notice(&window).as_deref(), Some("Effect profile: Mono"));
        assert!(!run(
            &mut window,
            CommandId::SetEffectProfile,
            Some(Argument::EffectProfile(9))
        ));
        assert_eq!(profile(&window), (1, 1));
        assert_eq!(profile(&other), (0, 0), "each reader keeps its own");
        // The profile is the reader's, whatever the loader reports later.
        window.simulate_keystroke("pagedown");
        window.draw();
        assert_eq!(profile(&window), (1, 1));
        assert_ne!(window.read(|view, _| indices(view)), [0]);
    }

    #[test]
    fn the_effects_panel_command_toggles_with_the_keyboard_in_and_out_of_it() {
        let mut app = TestApp::new();
        install(&mut app, None);
        let mut window = reader(&mut app, 1);
        assert!(run(
            &mut window,
            CommandId::ToggleEffectsPanel,
            toggle(ToggleMode::Toggle)
        ));
        window.read(|view, _| {
            assert!(view.effects.open);
            assert!(view.window_state().effects_panel_visible);
        });
        assert!(focused(&mut window, Control::Enabled));
        // Already open: On changes nothing.
        assert!(run(
            &mut window,
            CommandId::ToggleEffectsPanel,
            toggle(ToggleMode::On)
        ));
        assert!(focused(&mut window, Control::Enabled));

        // Escape anywhere in the panel closes it and gives the page the
        // keyboard back.
        focus(&mut window, Control::Layers);
        window.simulate_keystroke("escape");
        window.draw();
        window.update(|view, window, _| {
            assert!(!view.effects.open);
            assert!(view.focus.is_focused(window));
        });
        // E, NeeView's key for the panel, reopens it.
        window.simulate_keystroke("e");
        window.draw();
        assert!(window.read(|view, _| view.effects.open));
        assert!(run(
            &mut window,
            CommandId::ToggleEffectsPanel,
            toggle(ToggleMode::Off)
        ));
        assert!(!window.read(|view, _| view.effects.open));
    }

    #[test]
    fn a_host_without_settings_gets_effects_for_the_session() {
        let mut app = TestApp::new();
        let mut window = reader(&mut app, 5);
        // No settings yet: the book keeps the profile it asked for, and the
        // default profile shows.
        assert_eq!(profile(&window), (5, 5));
        window.read(|view, cx| {
            assert!(SettingsModel::global(cx).is_none());
            assert_eq!(view.effect_profile_ids(), [0]);
            assert!(view.effects.chain().is_empty());
        });
        assert!(!run(&mut window, CommandId::NextEffectProfile, None));
        assert!(run(
            &mut window,
            CommandId::ToggleEffects,
            toggle(ToggleMode::Toggle)
        ));
        // The switch made the session's settings, which have no profile 5.
        assert_eq!(profile(&window), (0, 0));
        assert!(model_profiles(&window).get(0).unwrap().effects.enabled);
        assert_eq!(notice(&window).as_deref(), Some("Effects on"));
    }

    #[test]
    fn panel_edits_profiles_and_layers_for_every_reader_and_saves_them() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.toml");
        let mut app = TestApp::new();
        install(&mut app, Some(&path));
        let mut window = reader(&mut app, 2);
        let mut other = reader(&mut app, 2);
        assert!(run(
            &mut window,
            CommandId::ToggleEffectsPanel,
            toggle(ToggleMode::On)
        ));

        // Profiles: a new one, a copy of it, and deleting the copy.
        window.update(|view, window, cx| view.new_effect_profile(window, cx));
        assert_eq!(profile(&window), (3, 3));
        assert_eq!(
            window.read(|view, _| view.effects.profile().name.clone()),
            "Profile 1"
        );
        window.update(|view, window, cx| view.copy_effect_profile(window, cx));
        assert_eq!(profile(&window), (4, 4));
        assert_eq!(
            window.read(|view, _| view.effects.profile().name.clone()),
            "Profile 2"
        );
        window.update(|view, window, cx| view.delete_effect_profile(window, cx));
        assert_eq!(
            profile(&window),
            (3, 3),
            "the previous one, as the copy was last"
        );
        // The default profile cannot be deleted.
        window.update(|view, window, cx| {
            view.select_effect_profile(0, cx);
            view.delete_effect_profile(window, cx);
        });
        assert_eq!(profile(&window), (0, 0));
        assert_eq!(model_profiles(&window).profiles.len(), 4);

        // Deleting the profile another reader uses moves it to the first.
        window.update(|view, _, cx| view.select_effect_profile(2, cx));
        window.update(|view, window, cx| view.delete_effect_profile(window, cx));
        assert_eq!(profile(&window), (3, 3), "the next one");
        other.draw();
        assert_eq!(profile(&other), (0, 0));

        // Layers: add one on top, give it an effect, edit and reset it, and
        // move, switch and remove it.
        window.update(|view, window, cx| view.add_effect_layer(window, cx));
        assert_eq!(stack(&window).layers.len(), 2);
        assert_eq!(window.read(|view, _| view.effects.layer()), 0);
        window.update(|view, window, cx| {
            view.set_effect_kind(Some(EffectType::Blur), window, cx);
        });
        let radius = field(&EffectType::Blur.default_effect(), "Radius");
        window.update(|view, window, cx| {
            view.change_effect_field(radius, Change::Step(3), window, cx);
        });
        let effect = |window: &TestAppWindow<ReaderView>, index: usize| {
            stack(window).layers[index].effect.clone()
        };
        assert_eq!(number(&effect(&window, 0).unwrap(), radius), Some(8.0));
        window.update(|view, window, cx| view.reset_effect_layer(window, cx));
        assert_eq!(number(&effect(&window, 0).unwrap(), radius), Some(5.0));
        window.update(|view, window, cx| view.move_effect_layer(false, window, cx));
        assert_eq!(window.read(|view, _| view.effects.layer()), 1);
        assert_eq!(effect(&window, 0), None);
        window.update(|view, window, cx| view.move_effect_layer(true, window, cx));
        assert_eq!(window.read(|view, _| view.effects.layer()), 0);
        window.update(|view, window, cx| view.move_effect_layer(true, window, cx));
        assert_eq!(
            window.read(|view, _| view.effects.layer()),
            0,
            "already on top"
        );
        window.update(|view, window, cx| view.toggle_effect_layer(0, window, cx));
        assert!(!stack(&window).layers[0].enabled);
        // The type the layer had comes back with its parameters.
        window.update(|view, window, cx| {
            view.change_effect_field(radius, Change::Step(1), window, cx);
            view.set_effect_kind(None, window, cx);
            view.set_effect_kind(Some(EffectType::Blur), window, cx);
        });
        assert_eq!(number(&effect(&window, 0).unwrap(), radius), Some(6.0));
        assert!(
            stack(&window).layers[0].enabled,
            "a new effect switches it on"
        );
        window.update(|view, window, cx| view.remove_effect_layer(window, cx));
        window.update(|view, window, cx| view.remove_effect_layer(window, cx));
        assert_eq!(stack(&window).layers.len(), 1, "the last layer stays");
        for _ in 0..12 {
            window.update(|view, window, cx| view.add_effect_layer(window, cx));
        }
        assert_eq!(stack(&window).layers.len(), lt_core::effect::MAX_LAYERS);
        window.update(|view, window, cx| view.set_effects_enabled(true, window, cx));
        window.update(|view, _, cx| view.select_effect_layer(20, cx));
        assert_eq!(window.read(|view, _| view.effects.layer()), 9);

        // Every edit reached the other reader and the file.
        other.draw();
        assert_eq!(
            other.read(|view, _| view.effects.profiles.clone()),
            model_profiles(&window)
        );
        app.run_until_parked();
        let saved = SettingsFile::new(&path).load().unwrap();
        assert_eq!(saved.settings().effect_profiles, model_profiles(&window));
    }

    #[test]
    fn panel_keys_edit_without_reaching_the_viewer() {
        let mut app = TestApp::new();
        install(&mut app, None);
        let mut window = reader(&mut app, 1);
        // On a middle page, a key that reached the viewer would turn it
        // either way.
        assert!(run(&mut window, CommandId::NextPage, None));
        assert_eq!(window.read(|view, _| indices(view)), [1]);
        assert!(run(
            &mut window,
            CommandId::ToggleEffectsPanel,
            toggle(ToggleMode::On)
        ));

        // Enter and Space activate the focused control and never turn the
        // page.
        press(&mut window, "space");
        assert!(!stack(&window).enabled, "the switch flipped");
        focus(&mut window, Control::AddLayer);
        press(&mut window, "enter");
        assert_eq!(stack(&window).layers.len(), 2);
        assert_eq!(window.read(|view, _| indices(view)), [1]);

        // The profile list: the arrows choose, wrapping at either end.
        focus(&mut window, Control::Profiles);
        window.simulate_keystroke("right");
        assert_eq!(profile(&window), (2, 2));
        window.simulate_keystroke("down");
        assert_eq!(profile(&window), (0, 0));
        window.simulate_keystroke("end");
        assert_eq!(profile(&window), (2, 2));
        window.simulate_keystroke("x");
        assert_eq!(profile(&window), (2, 2));

        // The layer list: Up and Down choose, Space switches.
        focus(&mut window, Control::Layers);
        window.simulate_keystroke("down");
        assert_eq!(window.read(|view, _| view.effects.layer()), 1);
        window.simulate_keystroke("down");
        assert_eq!(window.read(|view, _| view.effects.layer()), 1);
        window.simulate_keystroke("space");
        assert!(!stack(&window).layers[1].enabled);
        window.simulate_keystroke("home");
        window.simulate_keystroke("end");
        window.simulate_keystroke("up");
        assert_eq!(window.read(|view, _| view.effects.layer()), 0);

        // The effect list: the arrows choose the type.
        focus(&mut window, Control::Kind);
        window.simulate_keystroke("right");
        assert_eq!(stack(&window).layers[0].kind(), Some(EffectType::Level));
        window.simulate_keystroke("left");
        assert_eq!(stack(&window).layers[0].kind(), None);
        window.simulate_keystroke("end");
        assert_eq!(stack(&window).layers[0].kind(), Some(EffectType::Swirl));

        // A number: the arrows step, Page Up and Down take ten steps, Home
        // and End go to the ends.
        window.update(|view, window, cx| {
            view.set_effect_kind(Some(EffectType::Blur), window, cx);
        });
        window.draw();
        let radius = || field(&EffectType::Blur.default_effect(), "Radius");
        let value = |window: &TestAppWindow<ReaderView>| {
            number(&stack(window).layers[0].effect.clone().unwrap(), radius())
        };
        focus(&mut window, Control::Field(0));
        for (key, expected) in [
            ("up", 6.0),
            ("pageup", 16.0),
            ("left", 15.0),
            ("pagedown", 5.0),
            ("end", 100.0),
            ("home", 0.0),
        ] {
            window.simulate_keystroke(key);
            assert_eq!(value(&window), Some(expected), "{key}");
        }
        window.simulate_keystroke("x");
        assert_eq!(value(&window), Some(0.0));

        // A colour: the arrows choose a swatch.
        window.update(|view, window, cx| {
            view.set_effect_kind(Some(EffectType::Monochrome), window, cx);
        });
        window.draw();
        focus(&mut window, Control::Field(0));
        let shade = |window: &TestAppWindow<ReaderView>| {
            let effect = stack(window).layers[0].effect.clone().unwrap();
            color(&effect, field(&effect, "Color")).map(color_name)
        };
        window.simulate_keystroke("right");
        assert_eq!(shade(&window).as_deref(), Some("Gray"));
        window.simulate_keystroke("left");
        window.simulate_keystroke("left");
        assert_eq!(shade(&window).as_deref(), Some("Magenta"));
        window.simulate_keystroke("home");
        assert_eq!(shade(&window).as_deref(), Some("White"));
        assert_eq!(
            window.read(|view, _| indices(view)),
            [1],
            "no key the panel used turned the page"
        );

        // A key the colour list does not use goes on to the viewer.
        window.simulate_keystroke("pageup");
        window.draw();
        assert_eq!(shade(&window).as_deref(), Some("White"));
        assert_eq!(window.read(|view, _| indices(view)), [0]);
    }

    #[test]
    fn colour_keys_reach_a_custom_swatch_and_leave_it() {
        let mut app = TestApp::new();
        install(&mut app, None);
        let mut window = reader(&mut app, 1);
        assert!(run(
            &mut window,
            CommandId::ToggleEffectsPanel,
            toggle(ToggleMode::On)
        ));
        let effect =
            |window: &TestAppWindow<ReaderView>| stack(window).layers[0].effect.clone().unwrap();
        let color_field = field(&effect(&window), "Color");
        let shade = |window: &TestAppWindow<ReaderView>| {
            let effect = effect(window);
            color(&effect, field(&effect, "Color")).unwrap()
        };
        let custom = Argb::new(0xFF, 0x12, 0x34, 0x56);
        window.update(|view, window, cx| {
            view.change_effect_field(color_field, Change::Color(custom), window, cx);
        });
        window.draw();
        focus(&mut window, Control::Field(0));

        // End stays on the custom swatch, the last of 17.
        window.simulate_keystroke("end");
        assert_eq!(shade(&window), custom);
        // Left goes to Magenta, and the custom swatch goes with its colour.
        window.simulate_keystroke("left");
        assert_eq!(color_name(shade(&window)), "Magenta");
        window.simulate_keystroke("end");
        assert_eq!(color_name(shade(&window)), "Magenta", "16 swatches again");
        window.simulate_keystroke("home");
        assert_eq!(color_name(shade(&window)), "White");
    }

    #[test]
    fn the_profile_list_stops_growing_at_its_limit() {
        let mut app = TestApp::new();
        install(&mut app, None);
        let mut window = reader(&mut app, 1);
        for _ in 0..lt_core::effect::MAX_PROFILES + 5 {
            window.update(|view, window, cx| view.new_effect_profile(window, cx));
        }
        let full = model_profiles(&window);
        assert_eq!(full.profiles.len(), lt_core::effect::MAX_PROFILES);
        full.validate().unwrap();
        // A copy is refused too, and the book keeps the profile it had.
        let before = window.read(|view, _| view.effects.profile_id());
        window.update(|view, window, cx| view.copy_effect_profile(window, cx));
        assert_eq!(model_profiles(&window), full);
        assert_eq!(window.read(|view, _| view.effects.profile_id()), before);
        // The buttons draw as unavailable without a panic.
        assert!(run(
            &mut window,
            CommandId::ToggleEffectsPanel,
            toggle(ToggleMode::On)
        ));
        window.draw();
        assert!(!full.can_create());
        // Deleting one makes room, and a new profile fits again.
        window.update(|view, window, cx| view.delete_effect_profile(window, cx));
        assert!(model_profiles(&window).can_create());
        window.update(|view, window, cx| view.new_effect_profile(window, cx));
        assert_eq!(
            model_profiles(&window).profiles.len(),
            lt_core::effect::MAX_PROFILES
        );
    }

    #[test]
    fn the_panel_reads_as_named_controls() {
        let mut app = AccessKitApp::new();
        app.update(|cx| SettingsModel::install(settings(), None, cx));
        let window = app.open(|window, cx| {
            ReaderView::with_options(
                "Effects".into(),
                options(2),
                || Ok((3.try_into().unwrap(), |index| Ok(page(index)))),
                window,
                cx,
            )
        });
        app.update_window(window, |view, window, cx| {
            let open = CommandId::ToggleEffectsPanel
                .spec()
                .invocation(Some(Argument::Toggle(ToggleMode::On)))
                .unwrap();
            assert!(view.dispatch_registered(open, window, cx));
            view.select_effect_layer(1, cx);
        });
        let tree = app.tree(window);
        assert_eq!(tree.focused().name.as_deref(), Some("Effects"));
        assert_eq!(tree.focused().role, Role::Switch);
        assert_eq!(tree.names(Role::Switch), ["Effects", "Layer"]);
        assert_eq!(tree.names(Role::RadioGroup), ["Effect profile", "Effect"]);
        assert_eq!(
            tree.names(Role::ListBoxOption),
            ["None, top, on", "Blur, bottom, on"]
        );
        assert_eq!(tree.names(Role::SpinButton), ["Radius"]);
        let buttons = tree.names(Role::Button);
        for name in [
            "New",
            "Duplicate",
            "Delete",
            "Add",
            "Up",
            "Down",
            "Remove",
            "Reset",
            "Decrease Radius",
            "Increase Radius",
        ] {
            assert!(
                buttons.iter().any(|button| button == name),
                "{name}: {buttons:?}"
            );
        }
        // The profiles, then the effect types, None first.
        let choices = tree.names(Role::RadioButton);
        let at = choices.iter().position(|name| name == "Default").unwrap();
        let expected: Vec<String> = ["Default", "Mono", "Soft"]
            .into_iter()
            .chain(kinds().map(kind_label))
            .map(str::to_owned)
            .collect();
        assert_eq!(choices[at..at + expected.len()], expected);

        // Colours list their swatches by name; Colorize lists its points.
        app.update_window(window, |view, window, cx| {
            view.set_effect_kind(Some(EffectType::Colorize), window, cx);
        });
        let tree = app.tree(window);
        let groups = tree.names(Role::RadioGroup);
        assert!(groups.contains(&"Point 5 color".to_owned()), "{groups:?}");
        assert!(
            tree.names(Role::RadioButton)
                .contains(&"Alice blue".to_owned())
        );
        let spins = tree.names(Role::SpinButton);
        assert_eq!(spins.first().map(String::as_str), Some("Point 1 strength"));
        assert_eq!(spins.last().map(String::as_str), Some("Luminance weight"));
        let buttons = tree.names(Role::Button);
        assert!(buttons.contains(&"Add point".to_owned()));
        assert!(buttons.contains(&"Remove point".to_owned()));
    }

    /// A book that records the effect profile each settled frame reports.
    struct RememberingBook {
        pages: ScheduledTestBook,
        initial: Option<BookSetting>,
        shown: Arc<Mutex<Vec<(usize, i32)>>>,
    }

    impl ScheduledBook for RememberingBook {
        fn initial_settings(&mut self) -> Option<BookSetting> {
            self.initial.take()
        }

        fn shown(&mut self, shown: Shown<'_>) {
            self.shown
                .lock()
                .unwrap()
                .push((shown.index, shown.setting.effect_profile_id));
        }

        fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
            Ok(None)
        }

        fn job(
            &self,
            index: usize,
            quality: Quality,
            detail: Option<DetailHint>,
            urgency: DecodeUrgency,
            limits: lt_sched::still::Limits,
        ) -> Result<DecodeJob, String> {
            self.pages.job(index, quality, detail, urgency, limits)
        }
    }

    fn settle(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>) {
        for _ in 0..3 {
            app.run_until_parked();
            window.draw();
        }
    }

    #[test]
    fn opening_regression_uses_recalled_scale_and_profile() {
        let select = |id| {
            CommandId::SetEffectProfile
                .spec()
                .invocation(Some(Argument::EffectProfile(id)))
                .unwrap()
        };
        let enable_effects = CommandId::ToggleEffects
            .spec()
            .invocation(toggle(ToggleMode::On))
            .unwrap();
        for (recalled, choice, enabled, expected_profile) in [
            (1, None, true, 1),
            (1, Some(select(0)), true, 0),
            (1, Some(select(2)), true, 2),
            (1, Some(enable_effects), true, 0),
            (1, None, false, 1),
            (8, None, true, 0),
        ] {
            let mut app = TestApp::new();
            install(&mut app, None);
            let shown = Arc::new(Mutex::new(Vec::new()));
            let book = RememberingBook {
                pages: ScheduledTestBook::default(),
                initial: Some(BookSetting {
                    base_scale: 1.5,
                    effect_profile_id: recalled,
                    ..BookSetting::default()
                }),
                shown: Arc::clone(&shown),
            };
            let mut window = app.open_window(move |window, cx| {
                // The provisional profile is missing. Resolving it before
                // recall must not replace the recalled profile in the loader.
                let mut options = options(7);
                options.stretch.base_scale_enabled = enabled;
                options.stretch.policy.mode = lt_core::stretch::StretchMode::ActualSize;
                let mut view = ReaderView::with_scheduled_loader(
                    "Recalled settings".into(),
                    options,
                    lt_sched::still::Limits::default(),
                    move || Ok((3.try_into().unwrap(), book)),
                    window,
                    cx,
                );
                assert!(view.frame.is_none());
                if let Some(command) = choice {
                    assert!(view.dispatch_registered(command, window, cx));
                }
                view
            });
            settle(&mut app, &mut window);
            window.read(|view, _| {
                assert!((view.book_setting().base_scale - 1.5).abs() < f64::EPSILON);
                let expected = if enabled { 1.5 } else { 1.0 };
                assert!(
                    (view.sizing.base_scale(view.book_setting()) - expected).abs() < f64::EPSILON
                );
                if choice == Some(enable_effects) {
                    assert!(view.effects.enabled());
                }
                if !view.effects.enabled() {
                    let drawn = view.visible_page(0).unwrap().drawn.unwrap();
                    assert!((drawn.view.source_to_device.mean_scale() - expected).abs() < 1e-6);
                }
            });
            assert_eq!(profile(&window), (expected_profile, expected_profile));
            assert_eq!(shown.lock().unwrap().last(), Some(&(0, expected_profile)));
        }
    }

    #[test]
    fn the_book_remembers_its_profile_with_the_page_it_shows() {
        let mut app = TestApp::new();
        install(&mut app, None);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let book = RememberingBook {
            pages: ScheduledTestBook::default(),
            initial: None,
            shown: Arc::clone(&shown),
        };
        // The book asks for a profile that no longer exists, so it gets the
        // first, and remembers that.
        let mut window = app.open_window(move |window, cx| {
            ReaderView::with_scheduled_loader(
                "Remembered".into(),
                options(7),
                lt_sched::still::Limits {
                    prefetch: 0,
                    ..Default::default()
                },
                move || Ok((3.try_into().unwrap(), book)),
                window,
                cx,
            )
        });
        settle(&mut app, &mut window);
        assert_eq!(profile(&window), (0, 0));
        assert_eq!(shown.lock().unwrap().last(), Some(&(0, 0)));

        // A new profile is reported for the same page, without a new frame.
        let frames = window.read(|view, _| view.frame_revision);
        assert!(run(
            &mut window,
            CommandId::SetEffectProfile,
            Some(Argument::EffectProfile(2))
        ));
        settle(&mut app, &mut window);
        assert_eq!(shown.lock().unwrap().last(), Some(&(0, 2)));
        assert_eq!(window.read(|view, _| view.frame_revision), frames);
        assert_eq!(profile(&window), (2, 2));
        // The next page keeps it.
        window.simulate_keystroke("pagedown");
        settle(&mut app, &mut window);
        let last = *shown.lock().unwrap().last().unwrap();
        assert_ne!(last.0, 0);
        assert_eq!(last.1, 2);
    }
}

fn reader_profiles() -> lt_core::effect::EffectProfiles {
    reader::profiles()
}

mod display {
    use std::{num::NonZeroUsize, sync::Arc, time::Duration};

    use gpui_kit::{AppContext as _, HeadlessAppContext, NoopTextSystem, px, size};
    use lt_core::{book_setting::BookSetting, effect::EffectProfiles};
    use lt_raster::{
        effect::{RenderScale, apply_chain},
        image::Bgra8Image,
        source::LevelSprites,
    };
    use lt_settings::native::NativeSettings;

    use super::*;
    use crate::reader::{LoadedPage, ReaderOptions, ReaderView, settings::SettingsModel};

    const PAGE: [u8; 4] = [231, 47, 66, 255];

    /// The page's colour as the CPU oracle runs `profiles`' first effects
    /// over it, as RGBA.
    fn oracle(profiles: &EffectProfiles, id: i32) -> [u8; 4] {
        let chain = profiles.get(id).unwrap().effects.chain();
        let [r, g, b, a] = PAGE;
        let image = Bgra8Image::filled(1, 1, [b, g, r, a]);
        let out = apply_chain(&chain, &image, RenderScale::UNIT, NonZeroUsize::MIN);
        let [b, g, r, a] = out.pixel(0, 0);
        [r, g, b, a]
    }

    fn headless() -> HeadlessAppContext {
        HeadlessAppContext::with_platform(Arc::new(NoopTextSystem::new()), Arc::new(()), || {
            if cfg!(target_os = "linux") {
                gpui_kit::platform::current_headless_renderer()
            } else {
                Ok(None)
            }
        })
    }

    /// Opens a one-page reader of a red page, `width` × `height` logical
    /// pixels at scale 1, whose book uses effect profile `profile`.
    fn open_reader(
        app: &mut HeadlessAppContext,
        (width, height): (f32, f32),
        profile: i32,
    ) -> gpui_kit::WindowHandle<ReaderView> {
        app.open_window(size(px(width), px(height)), |window, cx| {
            window.set_scale_factor(1.0);
            cx.new(|cx| {
                let mut view = ReaderView::with_options(
                    "Effects".into(),
                    ReaderOptions {
                        book: BookSetting {
                            effect_profile_id: profile,
                            ..BookSetting::default()
                        },
                        ..ReaderOptions::default()
                    },
                    || {
                        Ok((NonZeroUsize::MIN, |_| {
                            Ok(LoadedPage {
                                animation: None,
                                video: None,
                                vector: None,
                                pixel_aspect: 1.0,
                                name: "Red".into(),
                                sprites: Arc::new(LevelSprites::from_rgba(
                                    64,
                                    48,
                                    PAGE.repeat(64 * 48),
                                    1,
                                )),
                            })
                        }))
                    },
                    window,
                    cx,
                );
                view.page_slider.visible = false;
                view
            })
        })
        .unwrap()
    }

    fn draw(app: &mut HeadlessAppContext, window: gpui_kit::WindowHandle<ReaderView>) {
        for _ in 0..4 {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
    }

    #[test]
    fn effects_show_over_the_whole_view_as_the_cpu_oracle_renders_them() {
        let mut app = headless();
        let mut profiles = super::reader_profiles();
        // Mono shows a Level layer that crushes the page's shadows over its
        // Monochrome, so the order the passes run in shows too.
        let mut level = EffectType::Level.default_effect();
        assert!(level.edit("Black", lt_core::effect::ParamValue::Number(0.3)));
        profiles.profiles[1].effects.add();
        profiles.profiles[1].effects.layers[0].effect = Some(level);
        let expected = oracle(&profiles, 1);
        assert_ne!(expected, PAGE);
        app.update(|cx| {
            cx.set_reduce_motion(true);
            SettingsModel::install(
                NativeSettings {
                    effect_profiles: profiles,
                    ..NativeSettings::default()
                },
                None,
                cx,
            );
        });
        let window = open_reader(&mut app, (320.0, 240.0), 1);
        draw(&mut app, window);
        app.advance_clock(Duration::from_millis(120));
        draw(&mut app, window);

        // The composite spans the whole canvas, margins and all, not just
        // the page, at full resolution.
        let (extent, settled, gutter) = app.update(|cx| {
            let view = window.read(cx).unwrap();
            (
                view.transforms.compositor.extent(),
                view.transforms.compositor.presented().1,
                view.appearance
                    .theme
                    .length(lt_theme::LengthToken::ViewerGutter)
                    + view.sizing.preferences.margin,
            )
        });
        let extent = extent.expect("effects composite the view");
        let canvas = (320.0 - 2.0 * gutter, 192.0 - 2.0 * gutter);
        assert_eq!((extent.width(), extent.height()), canvas);
        assert!(canvas.0 > canvas.1 * 64.0 / 48.0, "wider than the page");
        assert!(settled);
        if !cfg!(target_os = "linux") {
            return;
        }
        let screenshot = app
            .capture_screenshot(window.into())
            .expect("Linux headless pixel readback");
        for (x, y) in [(159, 143), (160, 144), (161, 145)] {
            assert_eq!(screenshot.get_pixel(x, y).0, expected, "at {x},{y}");
        }

        // Switched off, the page shows as it is.
        window
            .update(&mut app, |view, window, cx| {
                view.set_effects_enabled(false, window, cx);
            })
            .unwrap();
        draw(&mut app, window);
        app.advance_clock(Duration::from_millis(120));
        draw(&mut app, window);
        let screenshot = app
            .capture_screenshot(window.into())
            .expect("Linux headless pixel readback");
        assert_eq!(screenshot.get_pixel(160, 144).0, PAGE);
    }

    /// The window's minimum width, `window_min_size` in `lt-app`.
    const MINIMUM_WIDTH: f32 = 570.0;

    #[test]
    fn the_effects_panel_stays_on_screen_beside_the_history_panel_at_the_minimum_width() {
        if !cfg!(target_os = "linux") {
            return;
        }
        let mut app = headless();
        app.update(|cx| {
            cx.set_reduce_motion(true);
            SettingsModel::install(NativeSettings::default(), None, cx);
        });
        let window = open_reader(&mut app, (MINIMUM_WIDTH, 400.0), 0);
        draw(&mut app, window);
        window
            .update(&mut app, |view, _, _| {
                view.history.open = true;
                view.effects.open = true;
            })
            .unwrap();
        draw(&mut app, window);
        app.advance_clock(Duration::from_millis(120));
        draw(&mut app, window);
        let screenshot = app
            .capture_screenshot(window.into())
            .expect("Linux headless pixel readback");
        // Docked past the history panel, the Effects panel would start 38 px
        // left of the window and its edge line would be out of sight. Slid
        // in, its edge line is the window's first column.
        let y = 200;
        let edge = screenshot.get_pixel(0, y).0;
        let inside = screenshot.get_pixel(1, y).0;
        assert_ne!(edge, inside, "the panel's left edge is on screen");
        assert_eq!(
            screenshot.get_pixel(5, y).0,
            inside,
            "and its surface follows it"
        );
    }
}
