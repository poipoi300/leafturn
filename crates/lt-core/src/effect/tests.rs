use super::*;

/// NeeView 46.3's effect-unit initialisers, by upstream key.
fn upstream_defaults(kind: EffectType) -> Vec<(&'static str, ParamValue)> {
    use ParamValue::{Color, Number};
    let centre = ParamValue::Point(Point::new(0.5, 0.5));
    match kind {
        EffectType::Level => vec![
            ("Black", Number(0.0)),
            ("White", Number(1.0)),
            ("Center", Number(0.5)),
            ("Minimum", Number(0.0)),
            ("Maximum", Number(1.0)),
        ],
        EffectType::Hsv => vec![
            ("Hue", Number(0.0)),
            ("Saturation", Number(0.0)),
            ("Value", Number(0.0)),
        ],
        EffectType::ColorSelect => vec![
            ("Hue", Number(15.0)),
            ("Range", Number(0.1)),
            ("Curve", Number(0.1)),
        ],
        EffectType::Colorize => vec![
            ("Points", ParamValue::Points(colorize::default_points())),
            ("LuminanceWeight", Number(1.0)),
        ],
        EffectType::Blur => vec![("Radius", Number(5.0))],
        EffectType::Bloom => vec![
            ("BaseIntensity", Number(1.0)),
            ("BaseSaturation", Number(1.0)),
            ("BloomIntensity", Number(1.25)),
            ("BloomSaturation", Number(1.0)),
            ("Threshold", Number(0.25)),
        ],
        EffectType::Monochrome => vec![("Color", Color(Argb::parse("#FFFFFFFF").unwrap()))],
        EffectType::ColorTone => vec![
            ("DarkColor", Color(Argb::parse("#FF338000").unwrap())),
            ("LightColor", Color(Argb::parse("#FFFFE580").unwrap())),
            ("ToneAmount", Number(0.5)),
            ("Desaturation", Number(0.5)),
        ],
        EffectType::Sharpen => vec![("Amount", Number(2.0)), ("Height", Number(0.5))],
        EffectType::Embossed => vec![
            ("Color", Color(Argb::parse("#FF808080").unwrap())),
            ("Amount", Number(3.0)),
            ("Height", Number(1.0)),
        ],
        EffectType::Pixelate => vec![("Pixelation", Number(0.75))],
        EffectType::Magnify => vec![
            ("Center", centre),
            ("Amount", Number(0.5)),
            ("InnerRadius", Number(0.2)),
            ("OuterRadius", Number(0.4)),
        ],
        EffectType::Ripple => vec![
            ("Center", centre),
            ("Frequency", Number(40.0)),
            ("Magnitude", Number(0.1)),
            ("Phase", Number(10.0)),
        ],
        EffectType::Swirl => vec![("Center", centre), ("TwistAmount", Number(10.0))],
    }
}

/// NeeView 46.3's `PropertyRange` bounds, by upstream key.
fn upstream_range(kind: EffectType, key: &str) -> Option<(f64, f64)> {
    Some(match (kind, key) {
        (EffectType::Hsv | EffectType::ColorSelect, "Hue") => (0.0, 360.0),
        (EffectType::Hsv, _) => (-1.0, 1.0),
        (EffectType::ColorSelect, "Curve") => (0.0, 0.2),
        (EffectType::Blur, _) => (0.0, 100.0),
        (EffectType::Bloom, "Threshold") => (0.0, 1.0),
        (EffectType::Bloom | EffectType::Sharpen, "Amount" | "BaseIntensity")
        | (EffectType::Bloom, _) => (0.0, 4.0),
        (EffectType::Sharpen, "Height") => (0.0, 2.0),
        (EffectType::Embossed, "Amount") => (-5.0, 5.0),
        (EffectType::Embossed, "Height") => (0.0, 5.0),
        (EffectType::Ripple, "Frequency" | "Phase") => (0.0, 100.0),
        (EffectType::Swirl, "TwistAmount") => (-50.0, 50.0),
        // Level's centre is a number; the warps' centres are points.
        (EffectType::Level, _) => (0.0, 1.0),
        (_, "Center" | "Color" | "DarkColor" | "LightColor" | "Points") => return None,
        _ => (0.0, 1.0),
    })
}

#[test]
fn the_fourteen_types_keep_upstream_numbers_names_and_ledger_rows() {
    let names = [
        "Level",
        "Hsv",
        "ColorSelect",
        "Colorize",
        "Blur",
        "Bloom",
        "Monochrome",
        "ColorTone",
        "Sharpen",
        "Embossed",
        "Pixelate",
        "Magnify",
        "Ripple",
        "Swirl",
    ];
    for ((kind, name), value) in EffectType::ALL.into_iter().zip(names).zip(1..) {
        assert_eq!(kind.upstream_value(), value);
        assert_eq!(EffectType::from_upstream(i64::from(value)), Some(kind));
        assert_eq!(kind.name(), name);
        assert_eq!(EffectType::from_name(name), Some(kind));
        assert_eq!(kind.ledger_id(), format!("effect.{name}"));
        assert_eq!(kind.default_effect().kind(), kind);
        assert!(!kind.label().is_empty());
    }
    assert_eq!(EffectType::Hsv.label(), "HSV");
    assert_eq!(EffectType::ColorSelect.label(), "Color select");
    assert_eq!(EffectType::ColorTone.label(), "Color tone");
    assert_eq!(EffectType::Ripple.label(), "Ripple");
    for outside in [0, 15, -1, i64::MIN, i64::MAX] {
        assert_eq!(EffectType::from_upstream(outside), None, "{outside}");
    }
    assert_eq!(EffectType::from_name("level"), None);
}

#[test]
fn defaults_and_bounds_are_upstreams() {
    for kind in EffectType::ALL {
        let effect = kind.default_effect();
        assert!(effect.is_default());
        effect.validate().unwrap();
        let expected = upstream_defaults(kind);
        let keys: Vec<_> = kind.params().iter().map(|spec| spec.key).collect();
        assert_eq!(
            keys,
            expected.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            "{kind:?} keys in upstream order"
        );
        for (spec, (key, value)) in kind.params().iter().zip(expected) {
            assert_eq!(effect.get(key), Some(value), "{kind:?}.{key}");
            assert!(!spec.label.is_empty());
            match (spec.kind, upstream_range(kind, key)) {
                (ParamKind::Number { min, max, step }, Some(range)) => {
                    assert_eq!((min, max), range, "{kind:?}.{key}");
                    assert!(step > 0.0 && step <= (max - min) / 10.0, "{kind:?}.{key}");
                }
                (ParamKind::Number { .. }, None) => panic!("{kind:?}.{key} needs a range"),
                (_, range) => assert_eq!(range, None, "{kind:?}.{key}"),
            }
        }
        assert_eq!(effect.get("Nope"), None);
    }
}

#[test]
fn colours_read_and_write_upstreams_hex_forms() {
    let colour = Argb::parse("#80ff0010").unwrap();
    assert_eq!(colour, Argb::new(0x80, 0xFF, 0x00, 0x10));
    assert_eq!(colour.to_hex(), "#80FF0010");
    assert_eq!(colour.to_string(), "#80FF0010");
    assert_eq!(
        Argb::parse("#102030"),
        Some(Argb::new(0xFF, 0x10, 0x20, 0x30))
    );
    for bad in [
        "",
        "#",
        "FF102030",
        "#12345",
        "#1234567",
        "#GG102030",
        "#+1102030",
        "#１２３４５６",
    ] {
        assert_eq!(Argb::parse(bad), None, "{bad}");
    }
    assert_eq!(
        Argb::new(255, 255, 51, 0).unit(),
        [1.0, 0.2, 0.0, 1.0],
        "shader constants are straight channels over 255"
    );
}

#[test]
fn edits_round_to_five_places_ties_to_even() {
    assert_eq!(round5(0.123_456_7), 0.123_46);
    assert_eq!(round5(-0.123_454), -0.123_45);
    assert_eq!(round5(0.125), 0.125);
}

#[test]
fn stored_values_must_match_kind_and_bounds() {
    let mut level = EffectType::Level.default_effect();
    level.set("Black", ParamValue::Number(0.25)).unwrap();
    assert_eq!(level.get("Black"), Some(ParamValue::Number(0.25)));
    assert_eq!(
        level.get("Center"),
        Some(ParamValue::Number(0.5)),
        "a stored value moves nothing else"
    );
    let unknown = level.set("Gamma", ParamValue::Number(1.0)).unwrap_err();
    assert_eq!(unknown.to_string(), "Level has no parameter Gamma");
    let wrong = level
        .set("Black", ParamValue::Color(Argb::new(0, 0, 0, 0)))
        .unwrap_err();
    assert_eq!(wrong, ParamError::WrongKind { key: "Black" });
    assert!(wrong.to_string().contains("wrong kind"));
    for bad in [-0.1, 1.5, f64::NAN, f64::INFINITY] {
        let error = level.set("White", ParamValue::Number(bad)).unwrap_err();
        assert!(matches!(error, ParamError::OutOfRange { key: "White", .. }));
        assert_eq!(error.to_string(), "White must be a number from 0 to 1");
    }
    assert_eq!(level.get("White"), Some(ParamValue::Number(1.0)));

    let mut swirl = EffectType::Swirl.default_effect();
    swirl
        .set("Center", ParamValue::Point(Point::new(0.0, 1.0)))
        .unwrap();
    assert!(
        swirl
            .set("Center", ParamValue::Point(Point::new(0.5, 1.01)))
            .is_err()
    );
    let mut tone = EffectType::ColorTone.default_effect();
    tone.set("LightColor", ParamValue::Color(Argb::new(1, 2, 3, 4)))
        .unwrap();
    assert_eq!(
        tone.get("LightColor"),
        Some(ParamValue::Color(Argb::new(1, 2, 3, 4)))
    );

    let mut colorize = EffectType::Colorize.default_effect();
    let point = ColorizePoint::new(Argb::new(255, 1, 2, 3), 2.0);
    let error = colorize
        .set("Points", ParamValue::Points(vec![point]))
        .unwrap_err();
    assert_eq!(error, ParamError::PointCount { count: 1 });
    assert_eq!(
        error.to_string(),
        "Points needs 2 to 10 control points, not 1"
    );
    assert!(
        colorize
            .set("Points", ParamValue::Points(vec![point; 11]))
            .is_err()
    );
    let strong = ColorizePoint::new(Argb::new(255, 1, 2, 3), 10.5);
    assert!(
        colorize
            .set("Points", ParamValue::Points(vec![point, strong]))
            .is_err()
    );
    colorize
        .set("Points", ParamValue::Points(vec![point, point]))
        .unwrap();
    assert!(!colorize.is_default());
}

#[test]
fn edits_clamp_round_and_follow_upstream_setters() {
    let mut blur = EffectType::Blur.default_effect();
    assert!(blur.edit("Radius", ParamValue::Number(250.0)));
    assert_eq!(blur.get("Radius"), Some(ParamValue::Number(100.0)));
    assert!(!blur.edit("Radius", ParamValue::Number(100.0)), "unchanged");
    assert!(blur.edit("Radius", ParamValue::Number(1.234_567)));
    assert_eq!(blur.get("Radius"), Some(ParamValue::Number(1.234_57)));
    assert!(!blur.edit("Radius", ParamValue::Number(f64::NAN)));
    assert!(!blur.edit("Sigma", ParamValue::Number(1.0)));
    assert!(!blur.edit("Radius", ParamValue::Point(Point::new(0.0, 0.0))));

    // Moving a point keeps the centre's place between the points.
    let mut level = EffectType::Level.default_effect();
    assert!(level.edit("Black", ParamValue::Number(0.2)));
    assert_eq!(level.get("Center"), Some(ParamValue::Number(0.6)));
    assert!(level.edit("White", ParamValue::Number(0.6)));
    assert_eq!(level.get("Center"), Some(ParamValue::Number(0.4)));
    assert!(!level.edit("White", ParamValue::Number(0.6)));
    // Points that meet take the centre with them; from there it goes
    // halfway between them.
    assert!(level.edit("White", ParamValue::Number(0.2)));
    assert_eq!(level.get("Center"), Some(ParamValue::Number(0.2)));
    assert!(level.edit("White", ParamValue::Number(1.0)));
    assert_eq!(level.get("Center"), Some(ParamValue::Number(0.6)));
    assert!(level.edit("Center", ParamValue::Number(0.9)));
    assert_eq!(level.get("Black"), Some(ParamValue::Number(0.2)));

    let mut ripple = EffectType::Ripple.default_effect();
    assert!(ripple.edit("Center", ParamValue::Point(Point::new(-1.0, 0.333_333_3))));
    assert_eq!(
        ripple.get("Center"),
        Some(ParamValue::Point(Point::new(0.0, 0.333_33)))
    );
    assert!(!ripple.edit("Center", ParamValue::Point(Point::new(f64::NAN, 0.5))));

    let mut mono = EffectType::Monochrome.default_effect();
    assert!(mono.edit("Color", ParamValue::Color(Argb::new(255, 255, 0, 0))));

    let mut colorize = EffectType::Colorize.default_effect();
    let point = ColorizePoint::new(Argb::new(255, 9, 9, 9), 12.0);
    assert!(colorize.edit("Points", ParamValue::Points(vec![point, point])));
    let Some(ParamValue::Points(points)) = colorize.get("Points") else {
        panic!("points");
    };
    assert_eq!(points[0].strength, 10.0, "strength clamps to the slider");
    assert!(!colorize.edit("Points", ParamValue::Points(vec![point])));
    let broken = ColorizePoint::new(Argb::new(255, 9, 9, 9), f64::NAN);
    assert!(!colorize.edit("Points", ParamValue::Points(vec![point, broken])));
}

#[test]
fn sanitizing_forces_every_parameter_into_bounds() {
    let mut level = Level {
        black: f64::NAN,
        white: 7.0,
        center: -3.0,
        ..Level::default()
    };
    level.maximum = f64::NEG_INFINITY;
    let clean = Effect::Level(level).sanitized();
    clean.validate().unwrap();
    assert_eq!(
        clean,
        Effect::Level(Level {
            black: 0.0,
            white: 1.0,
            center: 0.0,
            minimum: 0.0,
            maximum: 1.0,
        })
    );
    let swirl = Effect::Swirl(Swirl {
        center: Point::new(f64::NAN, 4.0),
        twist_amount: 80.0,
    })
    .sanitized();
    assert_eq!(
        swirl,
        Effect::Swirl(Swirl {
            center: Point::new(0.5, 1.0),
            twist_amount: 50.0,
        })
    );
    let point = ColorizePoint::new(Argb::new(255, 1, 1, 1), f64::INFINITY);
    let few = Effect::Colorize(Colorize {
        points: vec![point],
        luminance_weight: 2.0,
    })
    .sanitized();
    assert_eq!(few, EffectType::Colorize.default_effect());
    let many = Effect::Colorize(Colorize {
        points: vec![point; 12],
        luminance_weight: 0.5,
    })
    .sanitized();
    let Effect::Colorize(many) = many else {
        panic!("colorize")
    };
    assert_eq!(many.points.len(), MAX_POINTS);
    assert!(many.points.iter().all(|point| point.strength == 1.0));
    assert_eq!(many.luminance_weight, 0.5);
}

#[test]
fn colorize_bakes_upstreams_gradient_bytes() {
    // Values from an independent IEEE-double port of
    // `ColorizeEffectTools.CreateLutBrush`.
    let lut = Colorize::default().lut().unwrap();
    for (x, rgba) in [
        (0, [0, 0, 0, 255]),
        (1, [0, 0, 0, 255]),
        (64, [29, 0, 51, 255]),
        (100, [72, 0, 124, 255]),
        (128, [141, 46, 110, 255]),
        (180, [226, 160, 138, 255]),
        (200, [241, 211, 172, 255]),
        (254, [240, 247, 253, 255]),
        (255, [240, 248, 255, 255]),
    ] {
        assert_eq!(lut[x], rgba, "entry {x}");
    }
    let two = [
        ColorizePoint::new(Argb::new(255, 10, 20, 30), 0.0),
        ColorizePoint::new(Argb::new(128, 250, 200, 100), 4.0),
    ];
    let lut = colorize_lut(&two).unwrap();
    assert_eq!(lut[0], [10, 20, 30, 255]);
    assert_eq!(lut[50], [132, 112, 65, 190]);
    assert_eq!(lut[128], [250, 200, 100, 128]);
    assert_eq!(lut[255], [250, 200, 100, 128]);
    // Zero strengths ease linearly, and a short list has no gradient.
    let flat = [
        ColorizePoint::new(Argb::new(255, 0, 0, 0), 0.0),
        ColorizePoint::new(Argb::new(255, 255, 255, 255), 0.0),
    ];
    assert_eq!(colorize_lut(&flat).unwrap()[51], [51, 51, 51, 255]);
    assert_eq!(colorize_lut(&two[..1]), None);
}

#[test]
fn the_gradient_reads_any_strength_as_one_within_range() {
    let points = |first: f64, second: f64| {
        [
            ColorizePoint::new(Argb::new(255, 10, 20, 30), first),
            ColorizePoint::new(Argb::new(255, 250, 200, 100), second),
            ColorizePoint::new(Argb::new(255, 0, 90, 180), 2.0),
        ]
    };
    for (given, read) in [
        (f64::INFINITY, MAX_STRENGTH),
        (f64::MAX, MAX_STRENGTH),
        (f64::NEG_INFINITY, 0.0),
        (-3.0, 0.0),
        (f64::NAN, 1.0),
    ] {
        assert_eq!(
            colorize_lut(&points(given, 4.0)),
            colorize_lut(&points(read, 4.0)),
            "first strength {given}"
        );
        assert_eq!(
            colorize_lut(&points(1.0, given)),
            colorize_lut(&points(1.0, read)),
            "second strength {given}"
        );
    }
    // Both infinite would make a span of infinity over infinity.
    assert_eq!(
        colorize_lut(&points(f64::INFINITY, f64::INFINITY)),
        colorize_lut(&points(MAX_STRENGTH, MAX_STRENGTH))
    );
}

#[test]
fn control_points_use_upstreams_text_form() {
    let point = ColorizePoint::parse("#FF4B0082, 1.5").unwrap();
    assert_eq!(
        point,
        ColorizePoint::new(Argb::new(255, 0x4B, 0, 0x82), 1.5)
    );
    assert_eq!(point.to_string(), "#FF4B0082,1.5");
    assert_eq!(
        ColorizePoint::new(Argb::new(255, 0, 0, 0), 3.0).to_string(),
        "#FF000000,3"
    );
    for bad in ["#FF4B0082", "#FF4B0082,x", "red,1", ""] {
        assert_eq!(ColorizePoint::parse(bad), None, "{bad}");
    }
}

fn stack_of(kinds: &[Option<EffectType>]) -> EffectStack {
    EffectStack {
        enabled: true,
        layers: kinds
            .iter()
            .map(|kind| EffectLayer {
                enabled: true,
                effect: kind.map(EffectType::default_effect),
            })
            .collect(),
    }
}

#[test]
fn the_chain_runs_enabled_layers_from_the_bottom_up() {
    let stack = EffectStack::default();
    assert!(!stack.enabled);
    assert_eq!(stack.layers, vec![EffectLayer::default()]);
    assert!(stack.chain().is_empty());

    let mut stack = stack_of(&[
        Some(EffectType::Blur),
        None,
        Some(EffectType::Level),
        Some(EffectType::Swirl),
    ]);
    let order: Vec<_> = stack.chain().passes().iter().map(Effect::kind).collect();
    assert_eq!(
        order,
        [EffectType::Swirl, EffectType::Level, EffectType::Blur],
        "the top layer runs last"
    );
    stack.layers[2].enabled = false;
    let order: Vec<_> = stack.chain().passes().iter().map(Effect::kind).collect();
    assert_eq!(order, [EffectType::Swirl, EffectType::Blur]);
    stack.enabled = false;
    assert!(stack.chain().is_empty());

    // Passes are sanitized however the stack was built.
    stack.enabled = true;
    stack.layers[0].effect = Some(Effect::Blur(Blur { radius: 1e9 }));
    assert_eq!(
        stack.chain().passes()[1],
        Effect::Blur(Blur { radius: 100.0 })
    );
    let chain = EffectChain::new([Effect::Pixelate(Pixelate {
        pixelation: f64::NAN,
    })]);
    assert_eq!(chain.passes(), [EffectType::Pixelate.default_effect()]);
    assert_eq!(stack.layers[1].kind(), None);
}

#[test]
fn layers_add_move_and_remove_within_upstream_limits() {
    let mut cache = EffectCache::default();
    let mut stack = stack_of(&[Some(EffectType::Hsv)]);
    assert!(!stack.can_remove(0), "the last layer stays");
    assert!(!stack.remove(0, &mut cache));
    for _ in 1..MAX_LAYERS {
        assert!(stack.add());
    }
    assert!(!stack.can_add());
    assert!(!stack.add());
    assert_eq!(stack.layers.len(), MAX_LAYERS);
    assert_eq!(stack.layers[MAX_LAYERS - 1].kind(), Some(EffectType::Hsv));
    assert_eq!(
        stack.layers[0],
        EffectLayer::default(),
        "new layers go on top"
    );

    assert!(!stack.can_move_up(0));
    assert!(!stack.move_up(0));
    assert!(!stack.move_up(MAX_LAYERS));
    assert!(!stack.can_move_down(MAX_LAYERS - 1));
    assert!(!stack.move_down(MAX_LAYERS - 1));
    assert!(stack.move_up(MAX_LAYERS - 1));
    assert_eq!(stack.layers[MAX_LAYERS - 2].kind(), Some(EffectType::Hsv));
    assert!(stack.move_down(MAX_LAYERS - 2));
    assert_eq!(stack.layers[MAX_LAYERS - 1].kind(), Some(EffectType::Hsv));

    // Removing a layer remembers a changed effect.
    let index = MAX_LAYERS - 1;
    let Some(Effect::Hsv(hsv)) = &mut stack.layers[index].effect else {
        panic!("hsv")
    };
    hsv.hue = 90.0;
    assert!(stack.remove(index, &mut cache));
    assert!(!stack.remove(MAX_LAYERS, &mut cache));
    assert_eq!(
        cache.get(EffectType::Hsv).get("Hue"),
        Some(ParamValue::Number(90.0))
    );
    assert!(
        stack.remove(0, &mut cache),
        "an empty layer leaves nothing behind"
    );
    assert_eq!(cache.entries().count(), 1);
    stack.validate().unwrap();
}

#[test]
fn switching_a_layers_type_uses_the_cache_like_upstream() {
    let mut cache = EffectCache::default();
    let mut stack = stack_of(&[Some(EffectType::Blur), None]);
    let Some(Effect::Blur(blur)) = &mut stack.layers[0].effect else {
        panic!("blur")
    };
    blur.radius = 12.0;
    stack.layers[0].enabled = false;
    assert!(
        !stack.set_kind(0, Some(EffectType::Blur), &mut cache),
        "same type"
    );
    assert!(!stack.set_kind(5, Some(EffectType::Blur), &mut cache));
    assert!(stack.set_kind(0, Some(EffectType::Level), &mut cache));
    assert!(stack.layers[0].enabled, "a new type switches the layer on");
    assert_eq!(
        stack.layers[0].effect,
        Some(EffectType::Level.default_effect())
    );
    // Back to blur: the radius returns from the cache.
    assert!(stack.set_kind(0, Some(EffectType::Blur), &mut cache));
    assert_eq!(
        stack.layers[0].effect,
        Some(Effect::Blur(Blur { radius: 12.0 }))
    );
    // A second blur layer starts from the defaults.
    assert!(stack.set_kind(1, Some(EffectType::Blur), &mut cache));
    assert_eq!(
        stack.layers[1].effect,
        Some(EffectType::Blur.default_effect())
    );
    // Clearing a layer remembers its effect too.
    assert!(stack.set_kind(0, None, &mut cache));
    assert_eq!(stack.layers[0].effect, None);
    assert_eq!(
        cache.get(EffectType::Blur),
        Effect::Blur(Blur { radius: 12.0 })
    );

    assert!(!stack.reset(1), "defaults already");
    let Some(Effect::Blur(blur)) = &mut stack.layers[1].effect else {
        panic!("blur")
    };
    blur.radius = 3.0;
    assert!(stack.reset(1));
    assert_eq!(
        stack.layers[1].effect,
        Some(EffectType::Blur.default_effect())
    );
    assert!(!stack.reset(0), "no effect to reset");
    assert!(!stack.reset(9));

    // Storing defaults forgets the type.
    cache.store(EffectType::Blur.default_effect());
    assert_eq!(cache.entries().count(), 0);
}

#[test]
fn stacks_validate_layer_counts_and_parameters() {
    let mut stack = stack_of(&[]);
    assert_eq!(stack.validate(), Err(StackError::LayerCount(0)));
    assert_eq!(
        StackError::LayerCount(0).to_string(),
        "an effect stack has 1 to 10 layers, not 0"
    );
    stack = stack_of(&[None; 11]);
    assert_eq!(stack.validate(), Err(StackError::LayerCount(11)));
    stack = stack_of(&[None, Some(EffectType::Blur)]);
    stack.layers[1].effect = Some(Effect::Blur(Blur { radius: -1.0 }));
    let error = stack.validate().unwrap_err();
    assert!(matches!(error, StackError::Param { layer: 1, .. }));
    assert_eq!(
        error.to_string(),
        "layer 2: Radius must be a number from 0 to 100"
    );
}

#[test]
fn profiles_are_created_named_and_numbered_like_upstream() {
    let mut profiles = EffectProfiles::default();
    assert_eq!(profiles.profiles.len(), 1);
    assert_eq!(profiles.profiles[0].id, DEFAULT_PROFILE_ID);
    assert_eq!(profiles.profiles[0].display_name(), "Default");
    profiles.validate().unwrap();

    let first = profiles.create().unwrap();
    let second = profiles.create().unwrap();
    assert_eq!((first, second), (1, 2));
    assert_eq!(profiles.id_counter, 2);
    assert_eq!(profiles.get(first).unwrap().name, "Profile 1");
    assert_eq!(profiles.get(second).unwrap().name, "Profile 2");
    assert_eq!(profiles.get(second).unwrap().display_name(), "Profile 2");

    // A copy takes the source's effects and a numbered name.
    profiles.get_mut(first).unwrap().effects.enabled = true;
    let copy = profiles.duplicate(first).unwrap();
    assert_eq!(profiles.get(copy).unwrap().name, "Profile 3");
    assert!(profiles.get(copy).unwrap().effects.enabled);
    let of_default = profiles.duplicate(DEFAULT_PROFILE_ID).unwrap();
    assert_eq!(profiles.get(of_default).unwrap().name, "Default 2");
    assert_eq!(profiles.duplicate(99), None);

    // Renames are numbered when the name is taken; the default stays.
    assert!(!profiles.can_rename(DEFAULT_PROFILE_ID));
    assert!(!profiles.rename(DEFAULT_PROFILE_ID, "Mine"));
    assert!(!profiles.rename(99, "Mine"));
    assert!(profiles.rename(first, "Night 7"));
    assert!(profiles.rename(second, "Night 7"));
    assert_eq!(profiles.get(second).unwrap().name, "Night 8");
    assert!(profiles.rename(copy, "Default"));
    assert_eq!(profiles.get(copy).unwrap().name, "Default 3");
    assert!(profiles.rename(of_default, "Two  words"));
    assert!(profiles.rename(second, "Two  words"));
    assert_eq!(profiles.get(second).unwrap().name, "Two  words 2");
    assert!(profiles.rename(first, "Two "));
    assert!(profiles.rename(second, "Two "));
    assert_eq!(profiles.get(second).unwrap().name, "Two  2");

    // Ids continue from the counter and skip ids in use.
    profiles.id_counter = 0;
    let next = profiles.create().unwrap();
    assert_eq!(next, 5);
    profiles.id_counter = 0xFFFF + 7;
    let wrapped = profiles.create().unwrap();
    assert_eq!(wrapped, 8, "the counter is kept modulo 65535");
    assert_eq!(profiles.id_counter, 8);
    profiles.validate().unwrap();
}

#[test]
fn new_profiles_never_take_the_default_profiles_id() {
    // A counter below zero would count up through the default profile's id.
    for counter in [-1, -7, i32::MIN, i32::MAX] {
        let mut profiles = EffectProfiles {
            id_counter: counter,
            profiles: vec![EffectProfile {
                id: 1,
                name: "Mine".into(),
                effects: EffectStack::default(),
            }],
        };
        profiles.validate().unwrap();
        let id = profiles.create().unwrap();
        assert!((1..=0xFFFF).contains(&id), "{counter}: {id}");
        assert_ne!(id, DEFAULT_PROFILE_ID);
        assert!((0..0xFFFF).contains(&profiles.id_counter));
        profiles.validate().unwrap();
    }
    // Ids count up from 1, skip those in use and start over past 65535.
    let mut profiles = EffectProfiles {
        id_counter: -1,
        profiles: vec![EffectProfile {
            id: 1,
            name: "Mine".into(),
            effects: EffectStack::default(),
        }],
    };
    assert_eq!(profiles.create(), Some(2));
    profiles.id_counter = 0xFFFF - 1;
    assert_eq!(profiles.create(), Some(0xFFFF));
    assert_eq!(profiles.id_counter, 0);
    assert_eq!(profiles.create(), Some(3), "1 and 2 are in use");
    // A copy takes an id the same way.
    profiles.id_counter = -5;
    let copy = profiles.duplicate(1).unwrap();
    assert!((1..=0xFFFF).contains(&copy));
}

#[test]
fn a_collection_keeps_at_most_max_profiles() {
    let mut profiles = EffectProfiles::default();
    while profiles.can_create() {
        profiles.create().unwrap();
    }
    assert_eq!(profiles.profiles.len(), MAX_PROFILES);
    profiles.validate().unwrap();
    assert_eq!(profiles.create(), None);
    assert_eq!(profiles.duplicate(DEFAULT_PROFILE_ID), None);
    assert_eq!(profiles.profiles.len(), MAX_PROFILES);
    // Deleting one makes room again.
    assert!(profiles.delete(1, 1).is_some());
    assert!(profiles.can_create());
    assert!(profiles.create().is_some());

    profiles.profiles.push(EffectProfile {
        id: 1000,
        name: "One too many".into(),
        effects: EffectStack::default(),
    });
    let error = profiles.validate().unwrap_err();
    assert_eq!(error, ProfileError::TooMany(MAX_PROFILES + 1));
    assert_eq!(
        error.to_string(),
        "there are 65 effect profiles, and at most 64 are kept"
    );
}

#[test]
fn the_default_profile_has_no_name_of_its_own() {
    let mut profiles = EffectProfiles::default();
    profiles.profiles[0].name = "Renamed".into();
    let error = profiles.validate().unwrap_err();
    assert_eq!(error, ProfileError::NamedDefault);
    assert_eq!(
        error.to_string(),
        "the default effect profile (id 0) has no name"
    );
    // Another profile may have any id, and any name.
    profiles.profiles[0].id = 5;
    profiles.validate().unwrap();
}

#[test]
fn stepping_profiles_survives_any_offset() {
    let mut profiles = EffectProfiles::default();
    for _ in 0..4 {
        profiles.create().unwrap();
    }
    let len = i128::try_from(profiles.profiles.len()).unwrap();
    for offset in [
        isize::MAX,
        isize::MIN,
        isize::MAX - 1,
        isize::MIN + 1,
        7,
        -7,
    ] {
        for (position, profile) in profiles.profiles.clone().iter().enumerate() {
            let expected = (i128::try_from(position).unwrap() + i128::try_from(offset).unwrap())
                .rem_euclid(len);
            let expected = profiles.profiles[usize::try_from(expected).unwrap()].id;
            assert_eq!(
                profiles.step(profile.id, offset),
                Some(expected),
                "{offset}"
            );
        }
    }
}

#[test]
fn deleting_and_stepping_profiles_follows_upstream() {
    let mut profiles = EffectProfiles::default();
    assert!(!profiles.can_delete(DEFAULT_PROFILE_ID));
    let a = profiles.create().unwrap();
    let b = profiles.create().unwrap();
    let c = profiles.create().unwrap();
    assert_eq!(profiles.step(DEFAULT_PROFILE_ID, 1), Some(a));
    assert_eq!(profiles.step(DEFAULT_PROFILE_ID, -1), Some(c), "wraps");
    assert_eq!(profiles.step(c, 1), Some(DEFAULT_PROFILE_ID));
    assert_eq!(profiles.step(99, 1), None);

    assert_eq!(profiles.delete(DEFAULT_PROFILE_ID, a), None);
    assert_eq!(profiles.delete(99, a), None);
    assert_eq!(
        profiles.delete(b, a),
        Some(a),
        "another profile stays in use"
    );
    assert_eq!(profiles.delete(a, a), Some(c), "the next one takes over");
    assert_eq!(
        profiles.delete(c, c),
        Some(DEFAULT_PROFILE_ID),
        "or the previous one"
    );
    assert_eq!(profiles.profiles.len(), 1);
    assert!(!profiles.can_delete(DEFAULT_PROFILE_ID));
}

#[test]
fn resolving_a_profile_falls_back_like_upstream() {
    let mut profiles = EffectProfiles::default();
    let made = profiles.create().unwrap();
    assert_eq!(profiles.resolve(made).id, made);
    assert_eq!(
        profiles.resolve(42).id,
        DEFAULT_PROFILE_ID,
        "the first profile"
    );
    profiles.profiles.clear();
    assert_eq!(profiles.validate(), Err(ProfileError::Empty));
    assert_eq!(profiles.resolve(42).id, DEFAULT_PROFILE_ID, "a new default");
    assert_eq!(profiles.profiles.len(), 1);
    profiles.resolve(0).effects.enabled = true;
    assert!(profiles.get(0).unwrap().effects.enabled);
}

#[test]
fn profile_collections_validate_ids_and_stacks() {
    let mut profiles = EffectProfiles::default();
    profiles.profiles.push(EffectProfile::default());
    assert_eq!(profiles.validate(), Err(ProfileError::DuplicateId(0)));
    assert_eq!(
        ProfileError::DuplicateId(0).to_string(),
        "two effect profiles have id 0"
    );
    profiles.profiles[1].id = 3;
    profiles.profiles[1].effects.layers.clear();
    let error = profiles.validate().unwrap_err();
    assert_eq!(
        error.to_string(),
        "effect profile 3: an effect stack has 1 to 10 layers, not 0"
    );
    assert_eq!(
        ProfileError::Empty.to_string(),
        "there must be at least one effect profile"
    );
}
